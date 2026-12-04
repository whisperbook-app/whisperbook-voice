//! Private French Piper/VITS adapter. Legacy sherpa 1.13.8 supplies its own
//! phonemizer; its C layout and dynamic library never mix with Supertonic 2.0.1.
use super::*;
use libloading::{Library, Symbol};
use std::{
    ffi::{c_char, c_void, CStr, CString},
    path::Component,
    time::Instant,
};

pub const PROFILE: &str = "piper-fr-v1";
pub const RESAMPLER: &str = "linear-2x-v1";
const RUNTIME: &str = "1.13.8";
const MAX_ENTRIES: usize = 2048;
const MAX_EXPANDED: u64 = 256 * 1024 * 1024;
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
        .ok_or_else(|| err("unsupported_voice", "Piper presets are siwis or tom"))
}
pub fn assets() -> Vec<ArtifactRef> {
    voices().into_iter().map(|v| v.archive).collect()
}
pub(super) fn validate_assets(profile: &ExecutionProfile) -> Result<()> {
    if profile.model_assets != assets() {
        return Err(err(
            "profile_drift",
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
    let settings = profile
        .settings
        .as_object()
        .ok_or_else(|| err("invalid_request", "settings must be object"))?;
    if settings.keys().any(|key| {
        ![
            "sample_rate",
            "num_threads",
            "speed",
            "output_resampler",
            "voice_binding_version",
            "variant_id",
            "text_normalization",
        ]
        .contains(&key.as_str())
    }) {
        return Err(err("unsupported_settings","Piper settings: sample_rate, num_threads, speed, output_resampler, voice_binding_version, variant_id, text_normalization; no seed or step control"));
    }
    if settings
        .get("sample_rate")
        .is_some_and(|v| v.as_u64() != Some(44100))
        || settings
            .get("output_resampler")
            .is_some_and(|v| v != RESAMPLER)
    {
        return Err(err(
            "unsupported_settings",
            "Piper canonical output is 44100Hz with linear-2x-v1 resampling",
        ));
    }
    let threads = settings
        .get("num_threads")
        .map_or(Some(2), Value::as_i64)
        .filter(|n| (1..=8).contains(n))
        .ok_or_else(|| err("invalid_request", "num_threads must be integer 1–8"))?;
    let speed = settings
        .get("speed")
        .map_or(Some(1.0), Value::as_f64)
        .filter(|n| n.is_finite() && (0.5..=2.0).contains(n))
        .ok_or_else(|| err("invalid_request", "speed must be 0.5–2.0"))?;
    Ok(Options {
        threads: threads as i32,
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
fn config(store: &Store) -> Result<Config> {
    let bytes =
        fs::read(store.root.join("profiles").join(format!("{PROFILE}.json"))).map_err(|_| {
            err(
                "unsupported_profile",
                "Piper requires the pinned sherpa-onnx 1.13.8 phonemizer runtime configuration",
            )
        })?;
    let config: Config =
        serde_json::from_slice(&bytes).map_err(|e| err("invalid_profile", e.to_string()))?;
    if config.runtime_version != RUNTIME
        || !config.library.is_absolute()
        || !config
            .runtime_files
            .iter()
            .any(|f| f.path == config.library)
    {
        return Err(err(
            "invalid_profile",
            "Expected pinned absolute Piper 1.13.8 runtime files including its C API library",
        ));
    }
    let mut names = HashSet::new();
    for file in &config.runtime_files {
        let name = file
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| err("invalid_profile", "Invalid runtime basename"))?;
        if !file.path.is_absolute()
            || !names.insert(name.to_owned())
            || file.sha256.len() != 64
            || !file
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(err(
                "invalid_profile",
                "Runtime files must be distinct absolute files with exact 64-hex digests",
            ));
        }
        let actual = file_digest(&file.path).map_err(|e| {
            if e.code == "invalid_artifact" {
                err(
                    "invalid_profile",
                    "Runtime symlink or non-regular file rejected",
                )
            } else {
                e
            }
        })?;
        if actual != file.sha256 {
            return Err(err(
                "profile_drift",
                "Piper runtime bytes or file identities changed",
            ));
        }
    }
    if !names.iter().any(|n| n.starts_with("libonnxruntime.")) {
        return Err(err(
            "invalid_profile",
            "ONNX Runtime dependency must be explicitly pinned",
        ));
    }
    Ok(config)
}
pub(super) fn identity(store: &Store, profile: &ExecutionProfile) -> Result<Value> {
    validate_assets(profile)?;
    let config = config(store)?;
    let mut files = config
        .runtime_files
        .iter()
        .map(|f| json!({"name":f.path.file_name().unwrap().to_str().unwrap(),"sha256":f.sha256}))
        .collect::<Vec<_>>();
    files.sort_by_key(|f| f["name"].as_str().unwrap().to_owned());
    Ok(
        json!({"pack_id":pack()["pack_id"],"runtime_version":RUNTIME,"runtime_files":files,"bridge_version":1,"noise_scale":0.667,"noise_scale_w":0.8,"length_scale":1.0,"output_resampler":RESAMPLER}),
    )
}
pub fn install(
    store_root: &Path,
    archive_directory: &Path,
    library: &Path,
    dependencies: &[PathBuf],
) -> Result<Value> {
    let store = Store::new(store_root, vec![])?;
    for voice in voices() {
        let bytes = fs::read(archive_directory.join(&voice.archive_filename)).map_err(io)?;
        if bytes.len() as u64 != voice.archive.byte_length || sha(&bytes) != voice.archive.sha256 {
            return Err(err(
                "artifact_integrity",
                format!("Piper archive mismatch: {}", voice.archive_filename),
            ));
        }
        store.put(&voice.archive.schema_id, &voice.archive.media_type, &bytes)?;
    }
    let mut runtime_files = vec![];
    for path in std::iter::once(library.to_path_buf()).chain(dependencies.iter().cloned()) {
        let path = fs::canonicalize(path).map_err(io)?;
        runtime_files.push(RuntimeFile {
            sha256: file_digest(&path)?,
            path,
        });
    }
    let config = Config {
        runtime_version: RUNTIME.into(),
        library: fs::canonicalize(library).map_err(io)?,
        runtime_files,
    };
    let directory = store.root.join("profiles");
    fs::create_dir_all(&directory).map_err(io)?;
    let mut temp = tempfile::NamedTempFile::new_in(&directory).map_err(io)?;
    temp.write_all(&serde_json::to_vec_pretty(&config).map_err(io)?)
        .map_err(io)?;
    temp.as_file().sync_all().map_err(io)?;
    temp.persist(directory.join(format!("{PROFILE}.json")))
        .map_err(|e| io(e.error))?;
    let profile = ExecutionProfile {
        profile_id: PROFILE.into(),
        adapter_id: ADAPTER.into(),
        adapter_version: VERSION.into(),
        model_assets: assets(),
        settings: json!({"sample_rate":44100,"num_threads":2,"speed":1.0,"output_resampler":RESAMPLER,"text_normalization":reading::PROFILE}),
    };
    identity(&store, &profile)?;
    Ok(json!({"pack_id":pack()["pack_id"],"model_assets":assets(),"profile":profile}))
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
        return Err(err("invalid_artifact", "Unsafe Piper archive member path"));
    }
    Ok(path)
}
fn extract<R: Read>(compressed: R, directory: &Path, voice: &Voice, limits: &Limits) -> Result<()> {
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
    for (count, entry) in archive.entries().map_err(io)?.enumerate() {
        limits.check()?;
        if count >= MAX_ENTRIES {
            return Err(err("limit_exceeded", "Piper archive member limit exceeded"));
        }
        let mut entry = entry.map_err(|e| err("invalid_artifact", e.to_string()))?;
        let raw = entry.path_bytes();
        let raw = std::str::from_utf8(&raw)
            .map_err(|_| err("invalid_artifact", "Archive member name is not UTF-8"))?;
        let path = safe_path(raw)?.to_owned();
        if !seen.insert(path.clone()) {
            return Err(err("invalid_artifact", "Duplicate Piper archive member"));
        }
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            if !directories.contains(&path) || entry.size() != 0 {
                return Err(err("invalid_artifact", "Unexpected Piper directory"));
            }
            fs::create_dir_all(directory.join(path)).map_err(io)?;
            continue;
        }
        if !kind.is_file() {
            return Err(err(
                "invalid_artifact",
                "Piper archive links and special members are rejected",
            ));
        }
        let expected = expected.get(&path).ok_or_else(|| {
            err(
                "invalid_artifact",
                "Archive member is outside the pinned Piper file allowlist",
            )
        })?;
        expanded = expanded
            .checked_add(entry.size())
            .filter(|n| *n <= MAX_EXPANDED)
            .ok_or_else(|| {
                err(
                    "limit_exceeded",
                    "Piper archive expanded-size limit exceeded",
                )
            })?;
        if entry.size() != expected.size_bytes {
            return Err(err(
                "artifact_integrity",
                "Piper interior file length differs from pinned descriptor",
            ));
        }
        let output = directory.join(&path);
        fs::create_dir_all(output.parent().unwrap()).map_err(io)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output)
            .map_err(io)?;
        let mut hasher = Sha256::new();
        let mut buffer = [0_u8; 65536];
        let mut written = 0;
        loop {
            limits.check()?;
            let n = entry.read(&mut buffer).map_err(io)?;
            if n == 0 {
                break;
            }
            written += n as u64;
            hasher.update(&buffer[..n]);
            file.write_all(&buffer[..n]).map_err(io)?;
        }
        if written != expected.size_bytes || hex::encode(hasher.finalize()) != expected.sha256 {
            return Err(err(
                "artifact_integrity",
                "Piper interior file digest differs from pinned descriptor",
            ));
        }
        file.sync_all().map_err(io)?;
        files.insert(path);
    }
    if files.len() != expected.len() {
        return Err(err(
            "artifact_integrity",
            "Piper archive is missing required pinned files",
        ));
    }
    let mut remaining = archive.into_inner();
    let mut buffer = [0_u8; 65536];
    loop {
        limits.check()?;
        let n = remaining.read(&mut buffer).map_err(io)?;
        if n == 0 {
            break;
        }
        if buffer[..n].iter().any(|b| *b != 0) {
            return Err(err(
                "invalid_artifact",
                "Nonzero trailing Piper archive data",
            ));
        }
    }
    if remaining.limit() == 0 {
        return Err(err(
            "limit_exceeded",
            "Piper decompressed archive limit exceeded",
        ));
    }
    Ok(())
}
fn verify_stage(directory: &Path, voice: &Voice) -> Result<()> {
    if !fs::symlink_metadata(directory)
        .map_err(io)?
        .file_type()
        .is_dir()
    {
        return Err(err(
            "artifact_integrity",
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
        for entry in fs::read_dir(parent).map_err(io)? {
            let entry = entry.map_err(io)?;
            let kind = entry.file_type().map_err(io)?;
            if kind.is_symlink() {
                return Err(err("artifact_integrity", "Piper cache contains a symlink"));
            }
            if kind.is_dir() {
                let path = entry.path();
                let relative = path.strip_prefix(directory).map_err(io)?;
                if !expected.keys().any(|file| file.starts_with(relative)) {
                    return Err(err(
                        "artifact_integrity",
                        "Unexpected Piper cache directory",
                    ));
                }
                stack.push(entry.path());
                continue;
            }
            let path = entry.path();
            let relative = path.strip_prefix(directory).map_err(io)?;
            let expected = expected
                .get(relative)
                .ok_or_else(|| err("artifact_integrity", "Unexpected Piper cache file"))?;
            if !kind.is_file()
                || entry.metadata().map_err(io)?.len() != expected.size_bytes
                || file_digest(&path)? != expected.sha256
            {
                return Err(err(
                    "artifact_integrity",
                    "Piper cache file differs from pinned content",
                ));
            }
            seen += 1;
        }
    }
    if seen != expected.len() {
        return Err(err("artifact_integrity", "Incomplete Piper cache"));
    }
    Ok(())
}
fn stage(store: &Store, voice: &Voice, limits: &Limits) -> Result<PathBuf> {
    store.verify(&voice.archive)?;
    let parent = store.root.join("piper-work");
    fs::create_dir_all(&parent).map_err(io)?;
    if !fs::symlink_metadata(&parent)
        .map_err(io)?
        .file_type()
        .is_dir()
    {
        return Err(err(
            "artifact_integrity",
            "Piper staging parent must be a real directory",
        ));
    }
    let destination = parent.join(&voice.archive.sha256);
    if destination.exists() {
        verify_stage(&destination, voice)?;
        return Ok(destination.join(&voice.root_directory));
    }
    let temp = tempfile::tempdir_in(&parent).map_err(io)?;
    extract(
        fs::File::open(store.object_path(&voice.archive)?).map_err(io)?,
        temp.path(),
        voice,
        limits,
    )?;
    verify_stage(temp.path(), voice)?;
    match fs::rename(temp.path(), &destination) {
        Ok(()) => {}
        Err(e) if destination.exists() => {
            verify_stage(&destination, voice)?;
            let _ = e;
        }
        Err(e) => return Err(io(e)),
    }
    fs::File::open(parent)
        .and_then(|f| f.sync_all())
        .map_err(io)?;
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
    key: String,
    handle: *const Handle,
    destroy: Destroy,
    destroy_audio: DestroyAudio,
    generate: Generate,
    _library: Library,
    _dependencies: Vec<Library>,
    _paths: Vec<CString>,
}
// The sole Mutex covers creation, generation and destruction, including the
// old phonemizer's global state. A second Piper model is never active in parallel.
unsafe impl Send for Engine {}
impl Drop for Engine {
    fn drop(&mut self) {
        unsafe {
            (self.destroy)(self.handle);
        }
    }
}
fn engines() -> &'static Mutex<Option<Engine>> {
    static ENGINE: OnceLock<Mutex<Option<Engine>>> = OnceLock::new();
    ENGINE.get_or_init(|| Mutex::new(None))
}
pub fn release_models() -> Result<()> {
    *engines()
        .lock()
        .map_err(|_| err("internal_error", "Piper cache lock poisoned"))? = None;
    Ok(())
}
fn cstring(text: &str) -> Result<CString> {
    CString::new(text)
        .map_err(|_| err("invalid_request", "Piper text and paths cannot contain NUL"))
}
impl Engine {
    unsafe fn load(
        key: String,
        config: &Config,
        root: &Path,
        voice: &Voice,
        options: Options,
    ) -> Result<Self> {
        let mut dependencies = vec![];
        for file in &config.runtime_files {
            if file.path != config.library {
                dependencies.push(
                    Library::new(&file.path).map_err(|e| err("synthesis_failed", e.to_string()))?,
                );
            }
        }
        let library =
            Library::new(&config.library).map_err(|e| err("synthesis_failed", e.to_string()))?;
        let version: Symbol<unsafe extern "C" fn() -> *const c_char> =
            library.get(b"SherpaOnnxGetVersionStr\0").map_err(io)?;
        if CStr::from_ptr(version()).to_str().map_err(io)? != RUNTIME {
            return Err(err(
                "profile_drift",
                "Piper requires its separate sherpa-onnx 1.13.8 C ABI",
            ));
        }
        let create: Symbol<Create> = library.get(b"SherpaOnnxCreateOfflineTts\0").map_err(io)?;
        let destroy: Destroy = *library.get(b"SherpaOnnxDestroyOfflineTts\0").map_err(io)?;
        let destroy_audio: DestroyAudio = *library
            .get(b"SherpaOnnxDestroyOfflineTtsGeneratedAudio\0")
            .map_err(io)?;
        let generate: Generate = *library
            .get(b"SherpaOnnxOfflineTtsGenerateWithConfig\0")
            .map_err(io)?;
        let paths = [
            root.join(&voice.model_file),
            root.join(&voice.tokens_file),
            root.join("espeak-ng-data"),
        ]
        .iter()
        .map(|p| {
            cstring(
                p.to_str()
                    .ok_or_else(|| err("invalid_profile", "Model path must be UTF-8"))?,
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
            return Err(err(
                "synthesis_failed",
                "Piper failed to load the pinned model and phonemizer data",
            ));
        }
        Ok(Self {
            key,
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
    limits: &'a Limits,
    started: Instant,
    frames: usize,
    failure: Option<Error>,
}
impl Progress<'_> {
    fn check(&self) -> Result<()> {
        self.limits.check()?;
        if self.started.elapsed().as_millis() > self.limits.max_engine_ms as u128 {
            return Err(err(
                "limit_exceeded",
                "Piper engine deadline exceeded; host worker enforces hard termination",
            ));
        }
        if self.frames > self.limits.max_audio_frames {
            return Err(err("limit_exceeded", "Piper audio frame limit exceeded"));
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
        return Err(err(
            "invalid_audio",
            "Piper output contains non-finite samples",
        ));
    }
    let multiplier = match rate {
        22050 => 2,
        44100 => 1,
        _ => return Err(err("invalid_audio", "Unexpected Piper native sample rate")),
    };
    let frames = samples
        .len()
        .checked_mul(multiplier)
        .filter(|n| *n <= max_frames)
        .ok_or_else(|| {
            err(
                "limit_exceeded",
                "Piper canonical output frame limit exceeded",
            )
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
    render: &Value,
    profile: &ExecutionProfile,
    limits: &Limits,
) -> Result<Vec<i16>> {
    validate_assets(profile)?;
    let options = options(profile)?;
    let config = config(store)?;
    let voice = voice(s(render, "preset_id")?)?;
    if s(render, "language")? != "fr" {
        return Err(err(
            "unsupported_language",
            "Piper profile supports exact fr language tag",
        ));
    }
    let text = cstring(s(render, "engine_text")?)?;
    let mut state = Progress {
        limits,
        started: Instant::now(),
        frames: 0,
        failure: None,
    };
    state.check()?;
    let root = stage(store, &voice, limits)?;
    let key = sha(&canonical(
        &json!({"store":fs::canonicalize(&store.root).map_err(io)?,"runtime":config,"archive":voice.archive,"num_threads":options.threads}),
    )?);
    let mut cache = engines()
        .lock()
        .map_err(|_| err("internal_error", "Piper engine cache lock poisoned"))?;
    if cache.as_ref().map(|e| e.key.as_str()) != Some(key.as_str()) {
        *cache = None;
        *cache = Some(unsafe { Engine::load(key, &config, &root, &voice, options)? });
    }
    state.check()?;
    let engine = cache.as_mut().unwrap();
    unsafe {
        let audio = wb_piper_generate(
            engine.generate,
            engine.handle,
            text.as_ptr(),
            voice.speaker_id,
            options.speed,
            Some(progress),
            &mut state as *mut _ as *mut c_void,
        );
        let result = (|| {
            if let Some(error) = state.failure.take() {
                return Err(error);
            }
            state.check()?;
            if audio.is_null() {
                return Err(err("synthesis_failed", "Piper returned no audio"));
            }
            let audio = &*audio;
            if audio.n <= 0
                || audio.samples.is_null()
                || audio.sample_rate != voice.sample_rate as i32
            {
                return Err(err(
                    "invalid_audio",
                    "Piper returned invalid audio metadata",
                ));
            }
            let multiplier = if voice.sample_rate == 22050 { 2 } else { 1 };
            if audio.n as usize > limits.max_audio_frames / multiplier {
                return Err(err(
                    "limit_exceeded",
                    "Piper canonical frame limit exceeded",
                ));
            }
            convert(
                std::slice::from_raw_parts(audio.samples, audio.n as usize),
                voice.sample_rate,
                limits.max_audio_frames,
            )
        })();
        if !audio.is_null() {
            (engine.destroy_audio)(audio);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Voice {
        Voice {
            preset_id: "test".into(),
            speaker_id: 0,
            sample_rate: 22050,
            archive: ArtifactRef {
                schema_id: "whisperbook.model_asset".into(),
                schema_version: 1,
                sha256: "0".repeat(64),
                media_type: "application/octet-stream".into(),
                byte_length: 0,
            },
            archive_filename: "test.tar.bz2".into(),
            root_directory: "root".into(),
            model_file: "model.onnx".into(),
            tokens_file: "tokens.txt".into(),
            files: vec![
                FileSpec {
                    path: "model.onnx".into(),
                    size_bytes: 5,
                    sha256: sha(b"model"),
                },
                FileSpec {
                    path: "tokens.txt".into(),
                    size_bytes: 6,
                    sha256: sha(b"tokens"),
                },
                FileSpec {
                    path: "espeak-ng-data/data".into(),
                    size_bytes: 4,
                    sha256: sha(b"data"),
                },
            ],
        }
    }
    fn entries() -> Vec<(String, tar::EntryType, Vec<u8>)> {
        vec![
            (
                "root/model.onnx".into(),
                tar::EntryType::Regular,
                b"model".to_vec(),
            ),
            (
                "root/tokens.txt".into(),
                tar::EntryType::Regular,
                b"tokens".to_vec(),
            ),
            (
                "root/espeak-ng-data/data".into(),
                tar::EntryType::Regular,
                b"data".to_vec(),
            ),
        ]
    }
    fn compress(bytes: &[u8]) -> Vec<u8> {
        let mut output = vec![];
        bzip2::read::BzEncoder::new(bytes, bzip2::Compression::fast())
            .read_to_end(&mut output)
            .unwrap();
        output
    }
    fn archive(entries: Vec<(String, tar::EntryType, Vec<u8>)>) -> Vec<u8> {
        let mut builder = tar::Builder::new(vec![]);
        for (name, kind, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o600);
            header.set_size(data.len() as u64);
            header.set_entry_type(kind);
            // Raw names deliberately bypass Builder::append_path's path protection
            // so traversal tests exercise our own extraction boundary.
            header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            if kind.is_symlink() || kind.is_hard_link() {
                header.set_link_name("outside").unwrap();
            }
            header.set_cksum();
            builder.append(&header, data.as_slice()).unwrap();
        }
        let tar = builder.into_inner().unwrap();
        compress(&tar)
    }
    #[test]
    fn pinned_archive_extracts_and_cache_rejects_mutation() {
        let directory = tempfile::tempdir().unwrap();
        let voice = fixture();
        let bytes = archive(entries());
        extract(
            bytes.as_slice(),
            directory.path(),
            &voice,
            &Limits::default(),
        )
        .unwrap();
        verify_stage(directory.path(), &voice).unwrap();
        fs::write(directory.path().join("root/tokens.txt"), b"badbad").unwrap();
        assert_eq!(
            verify_stage(directory.path(), &voice).unwrap_err().code,
            "artifact_integrity"
        );
    }
    #[test]
    fn archive_rejects_paths_links_duplicates_unknown_and_missing_members() {
        for path in [
            "../escape",
            "/absolute",
            "root/../model.onnx",
            "root\\model.onnx",
            "root//model.onnx",
            "root/./model.onnx",
        ] {
            let mut input = entries();
            input[0].0 = path.into();
            let bytes = archive(input);
            let directory = tempfile::tempdir().unwrap();
            assert!(
                extract(
                    bytes.as_slice(),
                    directory.path(),
                    &fixture(),
                    &Limits::default()
                )
                .is_err(),
                "{path}"
            );
        }
        for kind in [
            tar::EntryType::Symlink,
            tar::EntryType::Link,
            tar::EntryType::Fifo,
        ] {
            let mut input = entries();
            input[0].1 = kind;
            let bytes = archive(input);
            let directory = tempfile::tempdir().unwrap();
            assert!(extract(
                bytes.as_slice(),
                directory.path(),
                &fixture(),
                &Limits::default()
            )
            .is_err());
        }
        for extra in [
            Some(entries()[0].clone()),
            Some(("root/unknown".into(), tar::EntryType::Regular, vec![])),
            None,
        ] {
            let mut input = entries();
            if let Some(extra) = extra {
                input.push(extra);
            } else {
                input.pop();
            }
            let bytes = archive(input);
            let directory = tempfile::tempdir().unwrap();
            assert!(extract(
                bytes.as_slice(),
                directory.path(),
                &fixture(),
                &Limits::default()
            )
            .is_err());
        }
    }
    #[test]
    fn archive_checks_interior_digest_and_expansion_budget_before_reading_body() {
        let mut input = entries();
        input[0].2 = b"other".to_vec();
        let bytes = archive(input);
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(
            extract(
                bytes.as_slice(),
                directory.path(),
                &fixture(),
                &Limits::default()
            )
            .unwrap_err()
            .code,
            "artifact_integrity"
        );
        let mut header = tar::Header::new_gnu();
        header.set_path("root/model.onnx").unwrap();
        header.set_mode(0o600);
        header.set_size(MAX_EXPANDED + 1);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        let bytes = compress(header.as_bytes());
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(
            extract(
                bytes.as_slice(),
                directory.path(),
                &fixture(),
                &Limits::default()
            )
            .unwrap_err()
            .code,
            "limit_exceeded"
        );
    }
    #[test]
    fn resampling_is_bounded_finite_and_preserves_even_samples_and_duration() {
        assert_eq!(
            convert(&[-1.0, 0.0, 1.0], 22050, 6).unwrap(),
            [-32767, -16384, 0, 16384, 32767, 32767]
        );
        assert_eq!(
            convert(&[-1.0, 0.0, 1.0], 44100, 3).unwrap(),
            [-32767, 0, 32767]
        );
        assert_eq!(
            convert(&[1.0], 22050, 1).unwrap_err().code,
            "limit_exceeded"
        );
        assert_eq!(
            convert(&[f32::NAN], 22050, 2).unwrap_err().code,
            "invalid_audio"
        );
        assert_eq!(
            convert(&[f32::MAX, -f32::MAX], 22050, 4).unwrap(),
            [32767, 0, -32767, -32767]
        );
    }
    #[test]
    fn piper_settings_do_not_advertise_unsupported_seed_or_steps() {
        let mut profile = ExecutionProfile {
            profile_id: PROFILE.into(),
            adapter_id: ADAPTER.into(),
            adapter_version: VERSION.into(),
            model_assets: assets(),
            settings: json!({}),
        };
        options(&profile).unwrap();
        for settings in [
            json!({"seed":42}),
            json!({"num_steps":5}),
            json!({"rate_wpm":175}),
            json!({"sample_rate":22050}),
            json!({"output_resampler":"unknown"}),
            json!({"speed":0}),
            json!({"num_threads":0}),
        ] {
            profile.settings = settings;
            assert!(options(&profile).is_err());
        }
    }
}
