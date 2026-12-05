//! Optional French Piper/VITS adapter (gated behind Cargo feature `piper`, ADR 0024).
//!
//! Legacy sherpa-onnx 1.13.8 supplies its own GPL-3.0 eSpeak-ng phonemizer.
//! v2 fixes:
//! - 2-slot LRU engine cache so Siwis + Tom dialogue alternation never thrashes ONNX loads.
//! - Settled stage-directory fingerprint cache so synthesis does not re-hash 359 eSpeak-ng
//!   files on every utterance.
//! - Logical-only provenance in `identity()` and `num_threads` strictly via `runtime_hints`.

use super::*;
use libloading::{Library, Symbol};
use sha2::{Digest, Sha256};
use std::{
    ffi::{c_char, c_void, CStr, CString},
    path::Component,
    time::Instant,
};

pub const PROFILE: &str = "piper-fr-v2";
pub const RESAMPLER: &str = "linear-2x-v1";
const RUNTIME: &str = "1.13.8";
const MAX_ENTRIES: usize = 2048;
const MAX_EXPANDED: u64 = 256 * 1024 * 1024;
const MAX_CACHED_ENGINES: usize = 2;

pub fn pack() -> Value {
    serde_json::from_str(include_str!("../models/piper-fr-siwis-tom-v1.json")).unwrap()
}

#[derive(Clone, Deserialize)]
struct FileSpec {
    path: String,
    size_bytes: u64,
    sha256: String,
}

#[derive(Clone, Deserialize)]
struct Voice {
    preset_id: String,
    speaker_id: i32,
    sample_rate: u32,
    archive: ArtifactRef,
    archive_filename: String,
    root_directory: String,
    model_file: String,
    tokens_file: String,
    files: Vec<FileSpec>,
}

fn voices() -> Vec<Voice> {
    serde_json::from_value(pack()["voices"].clone()).unwrap()
}

fn voice(preset: &str) -> Result<Voice> {
    voices()
        .into_iter()
        .find(|v| v.preset_id == preset)
        .ok_or_else(|| WireError::unsupported("Piper presets are siwis or tom"))
}

pub fn assets() -> Vec<ArtifactRef> {
    voices().into_iter().map(|v| v.archive).collect()
}

pub(super) fn validate_assets(profile: &ExecutionProfile) -> Result<()> {
    if profile.model_assets != assets() {
        return Err(WireError::conflict(
            "Piper requires the exact ordered Siwis and Tom archive assets",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct Options {
    pub threads: i32,
    pub speed: f32,
}

pub(super) fn options(profile: &ExecutionProfile) -> Result<Options> {
    let settings = &profile.semantic_settings;
    if settings.keys().any(|key| {
        ![
            "sample_rate",
            "speed",
            "output_resampler",
            "voice_binding_version",
            "variant_id",
            "text_normalization",
            "encoding",
            "timing_granularity",
            "mastering",
        ]
        .contains(&key.as_str())
    }) {
        return Err(WireError::unsupported(
            "Piper semantic_settings allow sample_rate, speed, output_resampler, voice_binding_version, variant_id, text_normalization, encoding, timing_granularity, mastering (put num_threads in runtime_hints)",
        ));
    }
    if settings
        .get("sample_rate")
        .is_some_and(|v| v.as_u64() != Some(44100))
        || settings
            .get("output_resampler")
            .is_some_and(|v| v != RESAMPLER)
    {
        return Err(WireError::unsupported(
            "Piper canonical output is 44100Hz with linear-2x-v1 resampling",
        ));
    }
    let speed = settings
        .get("speed")
        .map_or(Some(1.0), Value::as_f64)
        .filter(|n| n.is_finite() && (0.5..=2.0).contains(n))
        .ok_or_else(|| WireError::invalid_input("speed must be 0.5–2.0"))?;
    let threads = profile
        .runtime_hints
        .as_ref()
        .and_then(|h| h.num_threads)
        .unwrap_or(2)
        .clamp(1, 16) as i32;
    Ok(Options {
        threads,
        speed: speed as f32,
    })
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeFile {
    path: PathBuf,
    sha256: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    runtime_version: String,
    library: PathBuf,
    runtime_files: Vec<RuntimeFile>,
}

fn config(store_root: &Path) -> Result<Config> {
    let bytes =
        fs::read(store_root.join("profiles").join(format!("{PROFILE}.json"))).map_err(|_| {
            WireError::unsupported(
                "Piper requires the pinned sherpa-onnx 1.13.8 phonemizer runtime configuration",
            )
        })?;
    let config: Config =
        serde_json::from_slice(&bytes).map_err(|e| WireError::invalid_input(e.to_string()))?;
    if config.runtime_version != RUNTIME
        || !config.library.is_absolute()
        || !config
            .runtime_files
            .iter()
            .any(|f| f.path == config.library)
    {
        return Err(WireError::invalid_input(
            "expected pinned absolute Piper 1.13.8 runtime files including its C API library",
        ));
    }
    let mut names = HashSet::new();
    for file in &config.runtime_files {
        let name = file
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| WireError::invalid_input("invalid runtime basename"))?;
        if !file.path.is_absolute()
            || !names.insert(name.to_owned())
            || file.sha256.len() != 64
            || !file
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(WireError::invalid_input(
                "runtime files must be distinct absolute files with exact 64-hex digests",
            ));
        }
        let actual = file_digest(&file.path)?;
        if actual != file.sha256 {
            return Err(WireError::conflict(
                "Piper runtime bytes or file identities changed",
            ));
        }
    }
    if !names.iter().any(|n| n.starts_with("libonnxruntime.")) {
        return Err(WireError::invalid_input(
            "ONNX Runtime dependency must be explicitly pinned",
        ));
    }
    Ok(config)
}

pub(super) fn identity(store: &Store, profile: &ExecutionProfile) -> Result<Value> {
    options(profile)?;
    validate_assets(profile)?;
    let _ = config(store.root())?;
    Ok(json!({
        "pack_id": pack()["pack_id"],
        "runtime": "sherpa-onnx",
        "runtime_version": RUNTIME,
        "bridge_version": 2,
        "noise_scale": 0.667,
        "noise_scale_w": 0.8,
        "length_scale": 1.0,
        "output_resampler": RESAMPLER
    }))
}

pub fn install(
    store_root: &Path,
    archive_directory: &Path,
    library: &Path,
    dependencies: &[PathBuf],
) -> Result<Value> {
    let store = Store::unrestricted(store_root, StoreLimits::default());
    for voice in voices() {
        let src_path = archive_directory.join(&voice.archive_filename);
        let len = fs::metadata(&src_path)?.len();
        if len != voice.archive.byte_length || file_digest(&src_path)? != voice.archive.sha256 {
            return Err(WireError::integrity_failure(format!(
                "Piper archive mismatch: {}",
                voice.archive_filename
            )));
        }
        store.put_binary_file(
            &voice.archive.schema_id,
            voice.archive.schema_version,
            &voice.archive.media_type,
            &src_path,
        )?;
    }
    let mut runtime_files = vec![];
    for path in std::iter::once(library.to_path_buf()).chain(dependencies.iter().cloned()) {
        let path = fs::canonicalize(path)?;
        runtime_files.push(RuntimeFile {
            sha256: file_digest(&path)?,
            path,
        });
    }
    let cfg = Config {
        runtime_version: RUNTIME.into(),
        library: fs::canonicalize(library)?,
        runtime_files,
    };
    let directory = store_root.join("profiles");
    fs::create_dir_all(&directory)?;
    let mut temp = tempfile::NamedTempFile::new_in(&directory)?;
    temp.write_all(&serde_json::to_vec_pretty(&cfg)?)?;
    temp.as_file().sync_all()?;
    temp.persist(directory.join(format!("{PROFILE}.json")))
        .map_err(|e| WireError::from(e.error))?;
    let mut sem = serde_json::Map::new();
    sem.insert("sample_rate".into(), json!(44100));
    sem.insert("speed".into(), json!(1.0));
    sem.insert("output_resampler".into(), json!(RESAMPLER));
    sem.insert("encoding".into(), json!("opus"));
    sem.insert("text_normalization".into(), json!(reading::PROFILE));
    let profile = ExecutionProfile {
        profile_id: PROFILE.into(),
        adapter_id: ADAPTER.into(),
        adapter_version: VERSION.into(),
        model_assets: assets(),
        semantic_settings: sem,
        runtime_hints: Some(whisperbook_wire::RuntimeHints {
            num_threads: Some(2),
            accelerator: Some(whisperbook_wire::Accelerator::Cpu),
            ..Default::default()
        }),
    };
    identity(&store, &profile)?;
    Ok(json!({
        "pack_id": pack()["pack_id"],
        "model_assets": assets(),
        "profile": profile
    }))
}

fn safe_path(raw: &str) -> Result<&str> {
    let path = raw.trim_end_matches('/');
    if path.is_empty()
        || path.contains('\\')
        || path
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == "..")
        || Path::new(path)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(WireError::invalid_input("unsafe Piper archive member path"));
    }
    Ok(path)
}

fn extract<R: Read>(
    compressed: R,
    directory: &Path,
    voice: &Voice,
    cancel: &CancellationToken,
) -> Result<()> {
    let expected = voice
        .files
        .iter()
        .map(|f| (format!("{}/{}", voice.root_directory, f.path), f))
        .collect::<HashMap<_, _>>();
    let mut directories = HashSet::new();
    for path in expected.keys() {
        let mut p = Path::new(path).parent();
        while let Some(parent) = p {
            if !parent.as_os_str().is_empty() {
                directories.insert(parent.to_string_lossy().into_owned());
            }
            p = parent.parent();
        }
    }
    let decoder = bzip2::read::MultiBzDecoder::new(compressed).take(MAX_EXPANDED + 1);
    let mut archive = tar::Archive::new(decoder);
    let mut seen = HashSet::new();
    let mut files = HashSet::new();
    let mut expanded = 0_u64;
    for (count, entry) in archive.entries()?.enumerate() {
        cancel.check()?;
        if count >= MAX_ENTRIES {
            return Err(WireError::resource_exhausted(
                "Piper archive member limit exceeded",
            ));
        }
        let mut entry = entry.map_err(|e| WireError::invalid_input(e.to_string()))?;
        let raw = entry.path_bytes();
        let raw = std::str::from_utf8(&raw)
            .map_err(|_| WireError::invalid_input("archive member name is not UTF-8"))?;
        let path = safe_path(raw)?.to_owned();
        if !seen.insert(path.clone()) {
            return Err(WireError::invalid_input("duplicate Piper archive member"));
        }
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            if !directories.contains(&path) || entry.size() != 0 {
                return Err(WireError::invalid_input("unexpected Piper directory"));
            }
            fs::create_dir_all(directory.join(path))?;
            continue;
        }
        if !kind.is_file() {
            return Err(WireError::invalid_input(
                "Piper archive links and special members are rejected",
            ));
        }
        let expected = expected.get(&path).ok_or_else(|| {
            WireError::invalid_input("archive member is outside the pinned Piper allowlist")
        })?;
        expanded = expanded
            .checked_add(entry.size())
            .filter(|n| *n <= MAX_EXPANDED)
            .ok_or_else(|| {
                WireError::resource_exhausted("Piper archive expanded-size limit exceeded")
            })?;
        if entry.size() != expected.size_bytes {
            return Err(WireError::integrity_failure(
                "Piper interior file length differs from pinned descriptor",
            ));
        }
        let output = directory.join(&path);
        fs::create_dir_all(output.parent().unwrap())?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output)?;
        let mut hasher = Sha256::new();
        let mut buffer = [0_u8; 65536];
        let mut written = 0;
        loop {
            cancel.check()?;
            let n = entry.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            written += n as u64;
            hasher.update(&buffer[..n]);
            file.write_all(&buffer[..n])?;
        }
        if written != expected.size_bytes || codec::hex_lower(&hasher.finalize()) != expected.sha256
        {
            return Err(WireError::integrity_failure(
                "Piper interior file digest differs from pinned descriptor",
            ));
        }
        file.sync_all()?;
        files.insert(path);
    }
    if files.len() != expected.len() {
        return Err(WireError::integrity_failure(
            "Piper archive is missing required pinned files",
        ));
    }
    let mut remaining = archive.into_inner();
    let mut buffer = [0_u8; 65536];
    loop {
        cancel.check()?;
        let n = remaining.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        if buffer[..n].iter().any(|b| *b != 0) {
            return Err(WireError::invalid_input(
                "nonzero trailing Piper archive data",
            ));
        }
    }
    if remaining.limit() == 0 {
        return Err(WireError::resource_exhausted(
            "Piper decompressed archive limit exceeded",
        ));
    }
    Ok(())
}

#[derive(Clone, PartialEq, Eq)]
struct StageStamp {
    archive_sha: String,
    model_stat: [u64; 7],
    root_mtime: (i64, i64),
}

fn verified_stages() -> &'static Mutex<HashMap<PathBuf, StageStamp>> {
    static STAGES: OnceLock<Mutex<HashMap<PathBuf, StageStamp>>> = OnceLock::new();
    STAGES.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(unix)]
fn stage_stamp(directory: &Path, voice: &Voice) -> Option<StageStamp> {
    use std::os::unix::fs::MetadataExt;
    let dir_meta = fs::symlink_metadata(directory).ok()?;
    if !dir_meta.file_type().is_dir() {
        return None;
    }
    let model_path = directory
        .join(&voice.root_directory)
        .join(&voice.model_file);
    let model_meta = fs::symlink_metadata(model_path).ok()?;
    if !model_meta.file_type().is_file() {
        return None;
    }
    Some(StageStamp {
        archive_sha: voice.archive.sha256.clone(),
        model_stat: file_stat_fingerprint(&model_meta),
        root_mtime: (dir_meta.mtime(), dir_meta.mtime_nsec()),
    })
}

#[cfg(not(unix))]
fn stage_stamp(_directory: &Path, _voice: &Voice) -> Option<StageStamp> {
    None
}

fn verify_stage(directory: &Path, voice: &Voice) -> Result<()> {
    if let Some(stamp) = stage_stamp(directory, voice) {
        if let Ok(cache) = verified_stages().lock() {
            if cache.get(directory) == Some(&stamp) {
                return Ok(());
            }
        }
    }
    if !fs::symlink_metadata(directory)?.file_type().is_dir() {
        return Err(WireError::integrity_failure(
            "Piper cache root is not a directory",
        ));
    }
    let expected = voice
        .files
        .iter()
        .map(|f| (PathBuf::from(&voice.root_directory).join(&f.path), f))
        .collect::<HashMap<_, _>>();
    let mut stack = vec![directory.to_path_buf()];
    let mut seen = 0;
    while let Some(parent) = stack.pop() {
        for entry in fs::read_dir(parent)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                return Err(WireError::integrity_failure(
                    "Piper cache contains a symlink",
                ));
            }
            if kind.is_dir() {
                let path = entry.path();
                let relative = path
                    .strip_prefix(directory)
                    .map_err(|e| WireError::unavailable(e.to_string()))?;
                if !expected.keys().any(|file| file.starts_with(relative)) {
                    return Err(WireError::integrity_failure(
                        "unexpected Piper cache directory",
                    ));
                }
                stack.push(entry.path());
                continue;
            }
            let path = entry.path();
            let relative = path
                .strip_prefix(directory)
                .map_err(|e| WireError::unavailable(e.to_string()))?;
            let expected = expected
                .get(relative)
                .ok_or_else(|| WireError::integrity_failure("unexpected Piper cache file"))?;
            if !kind.is_file()
                || entry.metadata()?.len() != expected.size_bytes
                || file_digest(&path)? != expected.sha256
            {
                return Err(WireError::integrity_failure(
                    "Piper cache file differs from pinned content",
                ));
            }
            seen += 1;
        }
    }
    if seen != expected.len() {
        return Err(WireError::integrity_failure("incomplete Piper cache"));
    }
    if let Some(stamp) = stage_stamp(directory, voice) {
        if let Ok(mut cache) = verified_stages().lock() {
            cache.insert(directory.to_path_buf(), stamp);
        }
    }
    Ok(())
}

fn stage(store: &Store, voice: &Voice, cancel: &CancellationToken) -> Result<PathBuf> {
    let archive_path = store.verify_binary_stream(&voice.archive)?;
    let parent = store.root().join("piper-work");
    fs::create_dir_all(&parent)?;
    if !fs::symlink_metadata(&parent)?.file_type().is_dir() {
        return Err(WireError::integrity_failure(
            "Piper staging parent must be a real directory",
        ));
    }
    let destination = parent.join(&voice.archive.sha256);
    if destination.exists() {
        verify_stage(&destination, voice)?;
        return Ok(destination.join(&voice.root_directory));
    }
    let temp = tempfile::tempdir_in(&parent)?;
    extract(fs::File::open(archive_path)?, temp.path(), voice, cancel)?;
    verify_stage(temp.path(), voice)?;
    match fs::rename(temp.path(), &destination) {
        Ok(()) => {}
        Err(_) if destination.exists() => {
            verify_stage(&destination, voice)?;
        }
        Err(e) => return Err(WireError::from(e)),
    }
    fs::File::open(parent)?.sync_all()?;
    Ok(destination.join(&voice.root_directory))
}

type Handle = c_void;
type Create = unsafe extern "C" fn(*const c_void) -> *const Handle;
type Callback = unsafe extern "C" fn(*const f32, i32, f32, *mut c_void) -> i32;
type Generate = unsafe extern "C" fn(
    *const Handle,
    *const c_char,
    *const c_void,
    Option<Callback>,
    *mut c_void,
) -> *const Audio;

#[repr(C)]
struct Audio {
    samples: *const f32,
    n: i32,
    sample_rate: i32,
}

type Destroy = unsafe extern "C" fn(*const Handle);
type DestroyAudio = unsafe extern "C" fn(*const Audio);

extern "C" {
    fn wb_piper_create(
        create: Create,
        model: *const c_char,
        tokens: *const c_char,
        data: *const c_char,
        threads: i32,
    ) -> *const Handle;
    fn wb_piper_generate(
        generate: Generate,
        tts: *const Handle,
        text: *const c_char,
        sid: i32,
        speed: f32,
        callback: Option<Callback>,
        arg: *mut c_void,
    ) -> *const Audio;
}

struct Engine {
    last_used: u64,
    handle: *const Handle,
    destroy: Destroy,
    destroy_audio: DestroyAudio,
    generate: Generate,
    _library: Library,
    _dependencies: Vec<Library>,
    _paths: Vec<CString>,
}

unsafe impl Send for Engine {}

impl Drop for Engine {
    fn drop(&mut self) {
        unsafe {
            (self.destroy)(self.handle);
        }
    }
}

struct EnginePool {
    tick: u64,
    entries: HashMap<String, Engine>,
}

fn engines() -> &'static Mutex<EnginePool> {
    static POOL: OnceLock<Mutex<EnginePool>> = OnceLock::new();
    POOL.get_or_init(|| {
        Mutex::new(EnginePool {
            tick: 0,
            entries: HashMap::new(),
        })
    })
}

pub fn release_models() -> Result<()> {
    engines()
        .lock()
        .map_err(|_| WireError::unavailable("Piper cache lock poisoned"))?
        .entries
        .clear();
    if let Ok(mut stages) = verified_stages().lock() {
        stages.clear();
    }
    Ok(())
}

fn cstring(text: &str) -> Result<CString> {
    CString::new(text)
        .map_err(|_| WireError::invalid_input("Piper text and paths cannot contain NUL"))
}

impl Engine {
    unsafe fn load(
        config: &Config,
        root: &Path,
        voice: &Voice,
        options: Options,
        tick: u64,
    ) -> Result<Self> {
        let mut dependencies = vec![];
        for file in &config.runtime_files {
            if file.path != config.library {
                dependencies.push(
                    Library::new(&file.path).map_err(|e| WireError::unavailable(e.to_string()))?,
                );
            }
        }
        let library =
            Library::new(&config.library).map_err(|e| WireError::unavailable(e.to_string()))?;
        let version: Symbol<unsafe extern "C" fn() -> *const c_char> = library
            .get(b"SherpaOnnxGetVersionStr\0")
            .map_err(|e| WireError::unavailable(e.to_string()))?;
        if CStr::from_ptr(version())
            .to_str()
            .map_err(|e| WireError::unavailable(e.to_string()))?
            != RUNTIME
        {
            return Err(WireError::conflict(
                "Piper requires its separate sherpa-onnx 1.13.8 C ABI",
            ));
        }
        let create: Symbol<Create> = library
            .get(b"SherpaOnnxCreateOfflineTts\0")
            .map_err(|e| WireError::unavailable(e.to_string()))?;
        let destroy: Destroy = *library
            .get(b"SherpaOnnxDestroyOfflineTts\0")
            .map_err(|e| WireError::unavailable(e.to_string()))?;
        let destroy_audio: DestroyAudio = *library
            .get(b"SherpaOnnxDestroyOfflineTtsGeneratedAudio\0")
            .map_err(|e| WireError::unavailable(e.to_string()))?;
        let generate: Generate = *library
            .get(b"SherpaOnnxOfflineTtsGenerateWithConfig\0")
            .map_err(|e| WireError::unavailable(e.to_string()))?;
        let paths = [
            root.join(&voice.model_file),
            root.join(&voice.tokens_file),
            root.join("espeak-ng-data"),
        ]
        .iter()
        .map(|p| {
            cstring(
                p.to_str()
                    .ok_or_else(|| WireError::invalid_input("model path must be UTF-8"))?,
            )
        })
        .collect::<Result<Vec<_>>>()?;
        let handle = wb_piper_create(
            *create,
            paths[0].as_ptr(),
            paths[1].as_ptr(),
            paths[2].as_ptr(),
            options.threads,
        );
        if handle.is_null() {
            return Err(WireError::unavailable(
                "Piper failed to load the pinned model and phonemizer data",
            ));
        }
        Ok(Self {
            last_used: tick,
            handle,
            destroy,
            destroy_audio,
            generate,
            _library: library,
            _dependencies: dependencies,
            _paths: paths,
        })
    }
}

struct Progress<'a> {
    cancel: &'a CancellationToken,
    started: Instant,
    max_engine_ms: u64,
    max_audio_frames: usize,
    frames: usize,
    failure: Option<WireError>,
}

impl Progress<'_> {
    fn check(&self) -> Result<()> {
        self.cancel.check()?;
        if self.started.elapsed().as_millis() > u128::from(self.max_engine_ms) {
            return Err(WireError::resource_exhausted(
                "Piper engine deadline exceeded",
            ));
        }
        if self.frames > self.max_audio_frames {
            return Err(WireError::resource_exhausted(
                "Piper audio frame limit exceeded",
            ));
        }
        Ok(())
    }
}

unsafe extern "C" fn progress(
    _samples: *const f32,
    n: i32,
    _fraction: f32,
    arg: *mut c_void,
) -> i32 {
    if arg.is_null() {
        return 0;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let state = &mut *(arg as *mut Progress<'_>);
        state.frames = state.frames.saturating_add(n.max(0) as usize);
        match state.check() {
            Ok(()) => 1,
            Err(e) => {
                state.failure = Some(e);
                0
            }
        }
    }))
    .unwrap_or(0)
}

fn convert(samples: &[f32], rate: u32, max_frames: usize) -> Result<Vec<i16>> {
    if samples.iter().any(|x| !x.is_finite()) {
        return Err(WireError::unavailable(
            "Piper output contains non-finite samples",
        ));
    }
    let multiplier = match rate {
        22050 => 2,
        44100 => 1,
        _ => {
            return Err(WireError::unavailable(
                "unexpected Piper native sample rate",
            ))
        }
    };
    let frames = samples
        .len()
        .checked_mul(multiplier)
        .filter(|n| *n <= max_frames)
        .ok_or_else(|| {
            WireError::resource_exhausted("Piper canonical output frame limit exceeded")
        })?;
    let quantize = |x: f64| (x.clamp(-1.0, 1.0) * 32767.0).round() as i16;
    let mut output = Vec::with_capacity(frames);
    for (i, &sample) in samples.iter().enumerate() {
        output.push(quantize(f64::from(sample)));
        if multiplier == 2 {
            let next = samples.get(i + 1).copied().unwrap_or(sample);
            output.push(quantize((f64::from(sample) + f64::from(next)) * 0.5));
        }
    }
    Ok(output)
}

pub(super) fn synthesize(
    store: &Store,
    preset_id: &str,
    language: &str,
    engine_text: &str,
    profile: &ExecutionProfile,
    speed_override: Option<f32>,
    cancel: &CancellationToken,
) -> Result<Vec<i16>> {
    validate_assets(profile)?;
    let opts = options(profile)?;
    let cfg = config(store.root())?;
    let voice = voice(preset_id)?;
    if language != "fr" {
        return Err(WireError::unsupported(
            "Piper profile supports exact fr language tag",
        ));
    }
    let text = cstring(engine_text)?;
    let mut state = Progress {
        cancel,
        started: Instant::now(),
        max_engine_ms: DEFAULT_MAX_ENGINE_MS,
        max_audio_frames: DEFAULT_MAX_TAKE_FRAMES,
        frames: 0,
        failure: None,
    };
    state.check()?;
    let root = stage(store, &voice, cancel)?;
    let key = sha(&canonical(&json!({
        "store": fs::canonicalize(store.root())?,
        "runtime": cfg,
        "archive": voice.archive,
        "num_threads": opts.threads
    }))?);
    let mut pool = engines()
        .lock()
        .map_err(|_| WireError::unavailable("Piper engine cache lock poisoned"))?;
    pool.tick = pool.tick.saturating_add(1);
    let tick = pool.tick;
    if !pool.entries.contains_key(&key) {
        if pool.entries.len() >= MAX_CACHED_ENGINES {
            if let Some(evict_key) = pool
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
            {
                pool.entries.remove(&evict_key);
            }
        }
        let loaded = unsafe { Engine::load(&cfg, &root, &voice, opts, tick)? };
        pool.entries.insert(key.clone(), loaded);
    }
    let engine = pool.entries.get_mut(&key).unwrap();
    engine.last_used = tick;
    state.check()?;
    let eff_speed = speed_override.unwrap_or(opts.speed).clamp(0.5, 2.0);
    unsafe {
        let audio = wb_piper_generate(
            engine.generate,
            engine.handle,
            text.as_ptr(),
            voice.speaker_id,
            eff_speed,
            Some(progress),
            &mut state as *mut _ as *mut c_void,
        );
        let result = (|| {
            if let Some(error) = state.failure.take() {
                return Err(error);
            }
            state.check()?;
            if audio.is_null() {
                return Err(WireError::unavailable("Piper returned no audio"));
            }
            let audio = &*audio;
            if audio.n <= 0
                || audio.samples.is_null()
                || audio.sample_rate != voice.sample_rate as i32
            {
                return Err(WireError::unavailable(
                    "Piper returned invalid audio metadata",
                ));
            }
            let multiplier = if voice.sample_rate == 22050 { 2 } else { 1 };
            if audio.n as usize > DEFAULT_MAX_TAKE_FRAMES / multiplier {
                return Err(WireError::resource_exhausted(
                    "Piper canonical frame limit exceeded",
                ));
            }
            convert(
                std::slice::from_raw_parts(audio.samples, audio.n as usize),
                voice.sample_rate,
                DEFAULT_MAX_TAKE_FRAMES,
            )
        })();
        if !audio.is_null() {
            (engine.destroy_audio)(audio);
        }
        result
    }
}
