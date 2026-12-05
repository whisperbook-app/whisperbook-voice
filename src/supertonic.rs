//! Private Supertonic 3 adapter (Contracts v2.0).
//!
//! Host paths never cross the artifact boundary, `num_threads` comes strictly
//! from advisory `runtime_hints` (never `semantic_settings`), and `identity()`
//! emits logical-only provenance (no OS-specific `.dylib`/`.so` filenames).

use super::*;
use libloading::{Library, Symbol};
use std::{
    ffi::{c_char, c_void, CStr, CString},
    time::Instant,
};

pub const PROFILE: &str = "supertonic3-v2";
pub const PACK_ID: &str = "supertonic3-int8-2026-05-11";

pub fn pack() -> Value {
    serde_json::from_str(include_str!("../models/supertonic3-int8-2026-05-11.json")).unwrap()
}

pub fn assets() -> Vec<ArtifactRef> {
    pack()["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| serde_json::from_value(f["artifact"].clone()).unwrap())
        .collect()
}

#[derive(Clone, Copy)]
pub(super) struct Options {
    pub steps: i32,
    pub threads: i32,
    pub speed: f32,
    pub seed: i32,
}

pub(super) fn options(p: &ExecutionProfile) -> Result<Options> {
    let m = &p.semantic_settings;
    if m.keys().any(|k| {
        ![
            "sample_rate",
            "num_steps",
            "speed",
            "seed",
            "voice_binding_version",
            "variant_id",
            "text_normalization",
            "encoding",
            "timing_granularity",
            "mastering",
        ]
        .contains(&k.as_str())
    }) {
        return Err(WireError::unsupported(
            "Supertonic semantic_settings allow only sample_rate, num_steps, speed, seed, voice_binding_version, variant_id, text_normalization, encoding, timing_granularity, mastering (put num_threads in runtime_hints)",
        ));
    }
    let integer = |key: &str, default: i64, min: i64, max: i64| -> Result<i32> {
        let v = m
            .get(key)
            .map(|v| {
                v.as_i64()
                    .ok_or_else(|| WireError::invalid_input(format!("{key} must be integer")))
            })
            .transpose()?
            .unwrap_or(default);
        if !(min..=max).contains(&v) {
            return Err(WireError::invalid_input(format!("{key} out of range")));
        }
        Ok(v as i32)
    };
    integer("sample_rate", 44100, 44100, 44100)?;
    let speed = m
        .get("speed")
        .map(|v| {
            v.as_f64()
                .ok_or_else(|| WireError::invalid_input("speed must be number"))
        })
        .transpose()?
        .unwrap_or(1.0);
    if !speed.is_finite() || !(0.5..=2.0).contains(&speed) {
        return Err(WireError::invalid_input("speed must be 0.5–2.0"));
    }
    let threads = p
        .runtime_hints
        .as_ref()
        .and_then(|h| h.num_threads)
        .unwrap_or(2)
        .clamp(1, 16) as i32;
    Ok(Options {
        steps: integer("num_steps", 5, 1, 50)?,
        threads,
        speed: speed as f32,
        seed: integer("seed", 42, 0, i32::MAX as i64)?,
    })
}

pub(super) fn validate_assets(p: &ExecutionProfile) -> Result<()> {
    if p.model_assets != assets() {
        return Err(WireError::conflict(format!(
            "expected exact ordered seven model assets from {PACK_ID}"
        )));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeFile {
    path: PathBuf,
    sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    runtime_version: String,
    library: PathBuf,
    runtime_files: Vec<RuntimeFile>,
}

fn config(store_root: &Path) -> Result<Config> {
    let bytes = fs::read(store_root.join("profiles").join(format!("{PROFILE}.json")))
        .map_err(|_| {
            WireError::unsupported(
                "Supertonic 3 runtime is not configured; host must install its model pack and sherpa-onnx 2.0.1 runtime",
            )
        })?;
    let cfg: Config =
        serde_json::from_slice(&bytes).map_err(|e| WireError::invalid_input(e.to_string()))?;
    if cfg.runtime_version != "2.0.1" || !cfg.library.is_absolute() || cfg.runtime_files.is_empty()
    {
        return Err(WireError::invalid_input(
            "expected pinned sherpa-onnx 2.0.1 runtime files and absolute host library",
        ));
    }
    if !cfg.runtime_files.iter().any(|f| f.path == cfg.library) {
        return Err(WireError::invalid_input(
            "C API library must be in pinned runtime_files",
        ));
    }
    let mut names = HashSet::new();
    for f in &cfg.runtime_files {
        let name = f
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| WireError::invalid_input("runtime basename is invalid"))?;
        if !f.path.is_absolute() || !names.insert(name.to_owned()) || f.sha256.len() != 64 {
            return Err(WireError::invalid_input(
                "runtime files must be distinct absolute files with exact digests",
            ));
        }
        if fs::symlink_metadata(&f.path)?.file_type().is_symlink() {
            return Err(WireError::integrity_failure("runtime symlink rejected"));
        }
        if file_digest(&f.path)? != f.sha256 {
            return Err(WireError::conflict(format!(
                "pinned runtime changed: {name}"
            )));
        }
    }
    if !names.iter().any(|n| n.starts_with("libonnxruntime.")) {
        return Err(WireError::invalid_input(
            "ONNX Runtime dependency must be explicitly pinned",
        ));
    }
    Ok(cfg)
}

/// Logical-only provenance for cross-platform cache stability (macOS/Linux/Android match).
/// Still verifies host runtime files on disk to reject tampering.
pub(super) fn identity(store: &Store, p: &ExecutionProfile) -> Result<Value> {
    options(p)?;
    validate_assets(p)?;
    let cfg = config(store.root())?;
    Ok(json!({
        "runtime": "sherpa-onnx",
        "runtime_version": cfg.runtime_version,
        "pack_id": PACK_ID,
        "provider": "cpu",
        "pcm_conversion": "finite-clamp-round-s16le-v2",
        "config_bridge": "c-api-2.0.1-v2"
    }))
}

/// Host-only installation. No downloads; verifies the known pack before publishing objects.
pub fn install(
    store_root: &Path,
    model_directory: &Path,
    library: &Path,
    dependencies: &[PathBuf],
) -> Result<Value> {
    let store = Store::unrestricted(store_root, StoreLimits::default());
    let descriptor = pack();
    let mut source = Vec::new();
    for f in descriptor["files"].as_array().unwrap() {
        let expected: ArtifactRef = serde_json::from_value(f["artifact"].clone()).unwrap();
        let src_path = model_directory.join(f["filename"].as_str().unwrap());
        let len = fs::metadata(&src_path)?.len();
        if len != expected.byte_length || file_digest(&src_path)? != expected.sha256 {
            return Err(WireError::integrity_failure(format!(
                "pack mismatch: {}",
                f["filename"]
            )));
        }
        source.push((expected, src_path));
    }
    let mut runtime_files = vec![];
    for path in std::iter::once(library.to_path_buf()).chain(dependencies.iter().cloned()) {
        let path = fs::canonicalize(path)?;
        runtime_files.push(RuntimeFile {
            sha256: file_digest(&path)?,
            path,
        });
    }
    let library = fs::canonicalize(library)?;
    let cfg = Config {
        runtime_version: "2.0.1".into(),
        library,
        runtime_files,
    };
    for (r, src_path) in source {
        store.put_binary_file(&r.schema_id, r.schema_version, &r.media_type, &src_path)?;
    }
    let profiles_dir = store_root.join("profiles");
    fs::create_dir_all(&profiles_dir)?;
    let config_path = profiles_dir.join(format!("{PROFILE}.json"));
    let mut tmp = tempfile::NamedTempFile::new_in(&profiles_dir)?;
    tmp.write_all(&serde_json::to_vec_pretty(&cfg)?)?;
    tmp.as_file().sync_all()?;
    tmp.persist(&config_path)
        .map_err(|e| WireError::from(e.error))?;
    config(store_root)?;
    Ok(json!({
        "pack_id": PACK_ID,
        "model_assets": assets(),
        "profile": {
            "profile_id": PROFILE,
            "adapter_id": ADAPTER,
            "adapter_version": VERSION,
            "model_assets": assets(),
            "semantic_settings": {
                "sample_rate": 44100,
                "num_steps": 5,
                "speed": 1.0,
                "seed": 42,
                "encoding": "opus",
                "text_normalization": reading::PROFILE
            },
            "runtime_hints": {
                "num_threads": 2,
                "accelerator": "cpu"
            }
        },
        "license": descriptor["license"]
    }))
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

extern "C" {
    fn wb_supertonic_create(
        create: Create,
        paths: *const *const c_char,
        threads: i32,
    ) -> *const Handle;
    fn wb_supertonic_generate(
        generate: Generate,
        tts: *const Handle,
        text: *const c_char,
        extra: *const c_char,
        sid: i32,
        steps: i32,
        speed: f32,
        callback: Option<Callback>,
        arg: *mut c_void,
    ) -> *const Audio;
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
                "neural engine deadline exceeded",
            ));
        }
        if self.frames > self.max_audio_frames {
            return Err(WireError::resource_exhausted(
                "neural audio frame limit exceeded",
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

fn cstring(s: &str) -> Result<CString> {
    CString::new(s)
        .map_err(|_| WireError::invalid_input("embedded NUL is not supported by neural C ABI"))
}

type Destroy = unsafe extern "C" fn(*const Handle);
type DestroyAudio = unsafe extern "C" fn(*const Audio);

struct Engine {
    key: String,
    handle: *const Handle,
    destroy: Destroy,
    generate: Generate,
    destroy_audio: DestroyAudio,
    _library: Library,
    _dependencies: Vec<Library>,
    _stage: tempfile::TempDir,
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

impl Engine {
    unsafe fn load(key: String, store: &Store, cfg: &Config, threads: i32) -> Result<Self> {
        let work = store.root().join("engine-work");
        fs::create_dir_all(&work)?;
        let stage = tempfile::tempdir_in(work)?;
        let descriptor = pack();
        let mut paths = vec![];
        for (asset, file) in assets()
            .into_iter()
            .zip(descriptor["files"].as_array().unwrap())
        {
            let verified = store.verify_binary_stream(&asset)?;
            let original = fs::canonicalize(verified)?;
            let staged = stage.path().join(file["filename"].as_str().unwrap());
            #[cfg(unix)]
            std::os::unix::fs::symlink(original, &staged)?;
            #[cfg(not(unix))]
            fs::copy(original, &staged)?;
            paths.push(cstring(staged.to_str().ok_or_else(|| {
                WireError::invalid_input("model path must be UTF-8")
            })?)?);
        }
        let raw_paths: Vec<_> = paths.iter().map(|p| p.as_ptr()).collect();
        let mut dependencies = vec![];
        for file in &cfg.runtime_files {
            if file.path != cfg.library {
                dependencies.push(Library::new(&file.path).map_err(|e| {
                    WireError::unavailable(format!("runtime dependency load failed: {e}"))
                })?);
            }
        }
        let library = Library::new(&cfg.library)
            .map_err(|e| WireError::unavailable(format!("sherpa runtime load failed: {e}")))?;
        let version: Symbol<unsafe extern "C" fn() -> *const c_char> = library
            .get(b"SherpaOnnxGetVersionStr\0")
            .map_err(|e| WireError::unavailable(e.to_string()))?;
        let version = CStr::from_ptr(version())
            .to_str()
            .map_err(|e| WireError::unavailable(e.to_string()))?;
        if version != "2.0.1" {
            return Err(WireError::conflict(format!(
                "expected sherpa-onnx 2.0.1, got {version}"
            )));
        }
        let create: Symbol<Create> = library
            .get(b"SherpaOnnxCreateOfflineTts\0")
            .map_err(|e| WireError::unavailable(e.to_string()))?;
        let destroy: Destroy = *library
            .get(b"SherpaOnnxDestroyOfflineTts\0")
            .map_err(|e| WireError::unavailable(e.to_string()))?;
        let generate: Generate = *library
            .get(b"SherpaOnnxOfflineTtsGenerateWithConfig\0")
            .map_err(|e| WireError::unavailable(e.to_string()))?;
        let destroy_audio: DestroyAudio = *library
            .get(b"SherpaOnnxDestroyOfflineTtsGeneratedAudio\0")
            .map_err(|e| WireError::unavailable(e.to_string()))?;
        let handle = wb_supertonic_create(*create, raw_paths.as_ptr(), threads);
        if handle.is_null() {
            return Err(WireError::unavailable(
                "sherpa could not initialize the verified Supertonic pack",
            ));
        }
        Ok(Self {
            key,
            handle,
            destroy,
            generate,
            destroy_audio,
            _library: library,
            _dependencies: dependencies,
            _stage: stage,
            _paths: paths,
        })
    }
}

fn engines() -> &'static Mutex<Option<Engine>> {
    static ENGINE: OnceLock<Mutex<Option<Engine>>> = OnceLock::new();
    ENGINE.get_or_init(|| Mutex::new(None))
}

pub fn release_models() -> Result<()> {
    *engines()
        .lock()
        .map_err(|_| WireError::unavailable("neural engine cache lock poisoned"))? = None;
    Ok(())
}

fn pcm16(samples: &[f32]) -> Result<Vec<i16>> {
    if samples.iter().any(|x| !x.is_finite()) {
        return Err(WireError::unavailable(
            "neural output contains non-finite samples",
        ));
    }
    Ok(samples
        .iter()
        .map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16)
        .collect())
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
    let opts = options(profile)?;
    validate_assets(profile)?;
    let cfg = config(store.root())?;
    let sid: i32 = preset_id
        .parse()
        .map_err(|_| WireError::unsupported("Supertonic preset_id must be numeric 0–9"))?;
    if !(0..10).contains(&sid) {
        return Err(WireError::unsupported(
            "Supertonic preset_id must be numeric 0–9",
        ));
    }
    if !["en", "fr"].contains(&language) {
        return Err(WireError::unsupported(
            "Supertonic adapter supports exact en/fr language tags",
        ));
    }
    let tail_ms = if ends_sentence(engine_text) {
        SENTENCE_END_PAUSE_MS
    } else {
        TRIM_MARGIN_MS
    };
    if engine_text.len() > 4096 {
        return Err(WireError::resource_exhausted(
            "Supertonic utterance limited to 4096 UTF-8 bytes",
        ));
    }
    let text_c = cstring(engine_text)?;
    let extra = cstring(&json!({ "lang": language, "seed": opts.seed }).to_string())?;
    for asset in assets() {
        store.verify_binary_stream(&asset)?;
    }
    let key = sha(&canonical(&json!({
        "store": fs::canonicalize(store.root())?,
        "runtime": cfg,
        "model_assets": profile.model_assets,
        "num_threads": opts.threads
    }))?);
    let mut state = Progress {
        cancel,
        started: Instant::now(),
        max_engine_ms: DEFAULT_MAX_ENGINE_MS,
        max_audio_frames: DEFAULT_MAX_TAKE_FRAMES,
        frames: 0,
        failure: None,
    };
    state.check()?;
    let mut cache = engines()
        .lock()
        .map_err(|_| WireError::unavailable("neural engine cache lock poisoned"))?;
    if cache.as_ref().map(|e| e.key.as_str()) != Some(key.as_str()) {
        *cache = None;
        *cache = Some(unsafe { Engine::load(key, store, &cfg, opts.threads)? });
    }
    state.check()?;
    let engine = cache.as_mut().unwrap();
    let eff_speed = speed_override.unwrap_or(opts.speed).clamp(0.5, 2.0);
    unsafe {
        let audio = wb_supertonic_generate(
            engine.generate,
            engine.handle,
            text_c.as_ptr(),
            extra.as_ptr(),
            sid,
            opts.steps,
            eff_speed,
            Some(progress),
            &mut state as *mut _ as *mut c_void,
        );
        let result = (|| {
            if let Some(e) = state.failure.take() {
                return Err(e);
            }
            state.check()?;
            if audio.is_null() {
                return Err(WireError::unavailable("Supertonic returned no speech"));
            }
            let a = &*audio;
            if a.sample_rate != 44100 || a.n <= 0 || a.samples.is_null() {
                return Err(WireError::unavailable(
                    "Supertonic must return nonempty mono 44.1kHz speech",
                ));
            }
            if a.n as usize > DEFAULT_MAX_TAKE_FRAMES {
                return Err(WireError::resource_exhausted(
                    "neural output exceeds per-take audio frame limit",
                ));
            }
            let samples = std::slice::from_raw_parts(a.samples, a.n as usize);
            pcm16(samples).map(|pcm| fit_silence(&pcm, a.sample_rate as u32, tail_ms))
        })();
        if !audio.is_null() {
            (engine.destroy_audio)(audio);
        }
        result
    }
}

/// Silence kept before the first and after the last sound of a take.
pub(crate) const TRIM_MARGIN_MS: u32 = 40;
/// Relative amplitude threshold for speech detection.
pub(crate) const TRIM_THRESHOLD: f64 = 0.01;
/// Trailing pause preserved after sentence-ending takes.
pub(crate) const SENTENCE_END_PAUSE_MS: u32 = 400;

pub(crate) fn fit_silence(pcm: &[i16], rate: u32, tail_ms: u32) -> Vec<i16> {
    let Some((first, last)) = sound_bounds(pcm) else {
        return pcm.to_vec();
    };
    let start = first.saturating_sub(frames_in(rate, TRIM_MARGIN_MS));
    let end = last + 1 + frames_in(rate, tail_ms);
    let mut fitted = pcm[start..end.min(pcm.len())].to_vec();
    fitted.resize(end - start, 0);
    fitted
}

pub(crate) fn speech_end(pcm: &[i16], rate: u32) -> usize {
    sound_bounds(pcm).map_or(pcm.len(), |(_, last)| {
        (last + 1 + frames_in(rate, TRIM_MARGIN_MS)).min(pcm.len())
    })
}

fn sound_bounds(pcm: &[i16]) -> Option<(usize, usize)> {
    let peak = pcm.iter().map(|s| i32::from(*s).abs()).max().unwrap_or(0);
    if peak == 0 {
        return None;
    }
    let loud = |s: &i16| f64::from(i32::from(*s).abs()) > TRIM_THRESHOLD * f64::from(peak);
    Some((pcm.iter().position(loud)?, pcm.iter().rposition(loud)?))
}

fn frames_in(rate: u32, ms: u32) -> usize {
    (u64::from(rate) * u64::from(ms) / 1000) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use whisperbook_wire::RuntimeHints;

    #[test]
    fn logical_identity_ignores_os_library_filenames_and_runtime_hints() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::unrestricted(dir.path().join("store"), StoreLimits::default());
        fs::create_dir_all(store.root().join("profiles")).unwrap();
        let config_path = store
            .root()
            .join("profiles")
            .join(format!("{PROFILE}.json"));

        let mut ids = vec![];
        for (subdir, libs) in [
            (
                "mac",
                ["libsherpa-onnx-c-api.dylib", "libonnxruntime.dylib"],
            ),
            ("android", ["libsherpa-onnx-c-api.so", "libonnxruntime.so"]),
        ] {
            let root = dir.path().join(subdir);
            fs::create_dir(&root).unwrap();
            let runtime_files: Vec<_> = libs
                .into_iter()
                .map(|name| {
                    let path = root.join(name);
                    fs::write(&path, format!("bytes-for-{subdir}-{name}")).unwrap();
                    RuntimeFile {
                        sha256: file_digest(&path).unwrap(),
                        path,
                    }
                })
                .collect();
            let cfg = Config {
                runtime_version: "2.0.1".into(),
                library: runtime_files[0].path.clone(),
                runtime_files,
            };
            fs::write(&config_path, serde_json::to_vec(&cfg).unwrap()).unwrap();
            let p = ExecutionProfile {
                profile_id: PROFILE.into(),
                adapter_id: ADAPTER.into(),
                adapter_version: VERSION.into(),
                model_assets: assets(),
                semantic_settings: serde_json::Map::new(),
                runtime_hints: Some(RuntimeHints {
                    num_threads: Some(if subdir == "mac" { 2 } else { 6 }),
                    ..Default::default()
                }),
            };
            ids.push(identity(&store, &p).unwrap());
        }
        assert_eq!(ids[0], ids[1]);
    }

    #[test]
    fn num_threads_is_rejected_in_semantic_settings() {
        let mut settings = serde_json::Map::new();
        settings.insert("num_threads".into(), json!(4));
        let p = ExecutionProfile {
            profile_id: PROFILE.into(),
            adapter_id: ADAPTER.into(),
            adapter_version: VERSION.into(),
            model_assets: assets(),
            semantic_settings: settings,
            runtime_hints: None,
        };
        assert!(options(&p).is_err());
    }
}
