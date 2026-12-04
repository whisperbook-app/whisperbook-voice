//! Private Supertonic 3 adapter. Host paths never cross the artifact boundary.
use super::*;
use libloading::{Library, Symbol};
use std::{
    ffi::{c_char, c_void, CStr, CString},
    time::Instant,
};

pub const PROFILE: &str = "supertonic3-v1";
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
    let m = p
        .settings
        .as_object()
        .ok_or_else(|| err("invalid_request", "settings must be object"))?;
    if m.keys().any(|k| {
        ![
            "sample_rate",
            "num_steps",
            "num_threads",
            "speed",
            "seed",
            "voice_binding_version",
            "variant_id",
            "text_normalization",
        ]
        .contains(&k.as_str())
    }) {
        return Err(err("unsupported_settings", "Supertonic settings: sample_rate, num_steps, num_threads, speed, seed, voice_binding_version, variant_id, text_normalization"));
    }
    let integer = |key: &str, default: i64, min: i64, max: i64| -> Result<i32> {
        let v = m
            .get(key)
            .map(|v| {
                v.as_i64()
                    .ok_or_else(|| err("invalid_request", format!("{key} must be integer")))
            })
            .transpose()?
            .unwrap_or(default);
        if !(min..=max).contains(&v) {
            return Err(err("invalid_request", format!("{key} out of range")));
        }
        Ok(v as i32)
    };
    integer("sample_rate", 44100, 44100, 44100)?;
    let speed = m
        .get("speed")
        .map(|v| {
            v.as_f64()
                .ok_or_else(|| err("invalid_request", "speed must be number"))
        })
        .transpose()?
        .unwrap_or(1.0);
    if !speed.is_finite() || !(0.5..=2.0).contains(&speed) {
        return Err(err("invalid_request", "speed must be 0.5–2.0"));
    }
    Ok(Options {
        steps: integer("num_steps", 5, 1, 50)?,
        threads: integer("num_threads", 2, 1, 8)?,
        speed: speed as f32,
        seed: integer("seed", 42, 0, i32::MAX as i64)?,
    })
}

pub(super) fn validate_assets(p: &ExecutionProfile) -> Result<()> {
    if p.model_assets != assets() {
        return Err(err(
            "profile_drift",
            format!("Expected exact ordered seven model assets from {PACK_ID}"),
        ));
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

fn config(store: &Store) -> Result<Config> {
    let bytes = fs::read(store.root.join("profiles").join(format!("{PROFILE}.json")))
        .map_err(|_| err("unsupported_profile", "Supertonic 3 runtime is not configured; host must install its model pack and sherpa-onnx 2.0.1 runtime"))?;
    let cfg: Config =
        serde_json::from_slice(&bytes).map_err(|e| err("invalid_profile", e.to_string()))?;
    if cfg.runtime_version != "2.0.1" || !cfg.library.is_absolute() || cfg.runtime_files.is_empty()
    {
        return Err(err(
            "invalid_profile",
            "Expected pinned sherpa-onnx 2.0.1 runtime files and absolute host library",
        ));
    }
    if !cfg.runtime_files.iter().any(|f| f.path == cfg.library) {
        return Err(err(
            "invalid_profile",
            "C API library must be in pinned runtime_files",
        ));
    }
    let mut names = HashSet::new();
    for f in &cfg.runtime_files {
        let name = f
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| err("invalid_profile", "Runtime basename is invalid"))?;
        if !f.path.is_absolute() || !names.insert(name.to_owned()) || f.sha256.len() != 64 {
            return Err(err(
                "invalid_profile",
                "Runtime files must be distinct absolute files with exact digests",
            ));
        }
        if fs::symlink_metadata(&f.path)
            .map_err(io)?
            .file_type()
            .is_symlink()
        {
            return Err(err("invalid_profile", "Runtime symlink rejected"));
        }
        if executable_digest(&f.path)? != f.sha256 {
            return Err(err(
                "profile_drift",
                format!("Pinned runtime changed: {name}"),
            ));
        }
    }
    if !names.iter().any(|n| n.starts_with("libonnxruntime.")) {
        return Err(err(
            "invalid_profile",
            "ONNX Runtime dependency must be explicitly pinned",
        ));
    }
    Ok(cfg)
}

pub(super) fn identity(store: &Store, p: &ExecutionProfile) -> Result<Value> {
    options(p)?;
    validate_assets(p)?;
    let cfg = config(store)?;
    let mut files: Vec<_> = cfg
        .runtime_files
        .iter()
        .map(|f| json!({"name":f.path.file_name().unwrap().to_str().unwrap(),"sha256":f.sha256}))
        .collect();
    files.sort_by_key(|f| f["name"].as_str().unwrap().to_owned());
    Ok(
        json!({"runtime":"sherpa-onnx","runtime_version":cfg.runtime_version,"runtime_files":files,"pack_id":PACK_ID,"provider":"cpu","pcm_conversion":"finite-clamp-round-s16le-v1","config_bridge":"c-api-2.0.1-v1"}),
    )
}

/// Host-only installation. No downloads; verifies the known pack before publishing objects.
pub fn install(
    store_root: &Path,
    model_directory: &Path,
    library: &Path,
    dependencies: &[PathBuf],
) -> Result<Value> {
    let store = Store::new(store_root, vec![])?;
    let pack = pack();
    let mut source = Vec::new();
    for f in pack["files"].as_array().unwrap() {
        let expected: ArtifactRef = serde_json::from_value(f["artifact"].clone()).unwrap();
        let bytes = fs::read(model_directory.join(f["filename"].as_str().unwrap())).map_err(io)?;
        if bytes.len() as u64 != expected.byte_length || sha(&bytes) != expected.sha256 {
            return Err(err(
                "artifact_integrity",
                format!("Pack mismatch: {}", f["filename"]),
            ));
        }
        source.push((expected, bytes));
    }
    let mut runtime_files = vec![];
    for path in std::iter::once(library.to_path_buf()).chain(dependencies.iter().cloned()) {
        // canonicalize only trusted host inputs, never a portable request.
        let path = fs::canonicalize(path).map_err(io)?;
        runtime_files.push(RuntimeFile {
            sha256: executable_digest(&path)?,
            path,
        });
    }
    let library = fs::canonicalize(library).map_err(io)?;
    let cfg = Config {
        runtime_version: "2.0.1".into(),
        library,
        runtime_files,
    };
    for (r, bytes) in source {
        store.put(&r.schema_id, &r.media_type, &bytes)?;
    }
    fs::create_dir_all(store.root.join("profiles")).map_err(io)?;
    let config_path = store.root.join("profiles").join(format!("{PROFILE}.json"));
    let mut tmp = tempfile::NamedTempFile::new_in(store.root.join("profiles")).map_err(io)?;
    tmp.write_all(&serde_json::to_vec_pretty(&cfg).map_err(io)?)
        .map_err(io)?;
    tmp.as_file().sync_all().map_err(io)?;
    tmp.persist(&config_path).map_err(|e| io(e.error))?;
    config(&store)?;
    Ok(
        json!({"pack_id":PACK_ID,"model_assets":assets(),"profile":{"profile_id":PROFILE,"adapter_id":ADAPTER,"adapter_version":VERSION,"model_assets":assets(),"settings":{"sample_rate":44100,"num_steps":5,"num_threads":2,"speed":1.0,"seed":42,"text_normalization":reading::PROFILE}},"license":pack["license"]}),
    )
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
                "Neural engine deadline exceeded; host worker enforces hard termination",
            ));
        }
        if self.frames > self.limits.max_audio_frames {
            return Err(err("limit_exceeded", "Neural audio frame limit exceeded"));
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
    CString::new(s).map_err(|_| {
        err(
            "invalid_request",
            "Embedded NUL is not supported by neural C ABI",
        )
    })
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
// Sherpa/ONNX sessions can move across threads. A single process-local Mutex
// serializes all access, including generation and destruction, to this handle.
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
        // sherpa's Unicode/voice loader requires .bin suffixes. These private
        // fixed filenames point only to already granted and verified objects.
        let work = store.root.join("engine-work");
        fs::create_dir_all(&work).map_err(io)?;
        let stage = tempfile::tempdir_in(work).map_err(io)?;
        let descriptor = pack();
        let mut paths = vec![];
        for (asset, file) in assets()
            .into_iter()
            .zip(descriptor["files"].as_array().unwrap())
        {
            let original =
                fs::canonicalize(store.root.join("objects").join(asset.sha256)).map_err(io)?;
            let staged = stage.path().join(file["filename"].as_str().unwrap());
            #[cfg(unix)]
            std::os::unix::fs::symlink(original, &staged).map_err(io)?;
            #[cfg(not(unix))]
            fs::copy(original, &staged).map_err(io)?;
            paths.push(cstring(staged.to_str().ok_or_else(|| {
                err("invalid_profile", "Model path must be UTF-8")
            })?)?);
        }
        let raw_paths: Vec<_> = paths.iter().map(|p| p.as_ptr()).collect();
        let mut dependencies = vec![];
        for file in &cfg.runtime_files {
            if file.path != cfg.library {
                dependencies.push(Library::new(&file.path).map_err(|e| {
                    err(
                        "synthesis_failed",
                        format!("Runtime dependency load failed: {e}"),
                    )
                })?);
            }
        }
        let library = Library::new(&cfg.library).map_err(|e| {
            err(
                "synthesis_failed",
                format!("Sherpa runtime load failed: {e}"),
            )
        })?;
        let version: Symbol<unsafe extern "C" fn() -> *const c_char> =
            library.get(b"SherpaOnnxGetVersionStr\0").map_err(io)?;
        let version = CStr::from_ptr(version()).to_str().map_err(io)?;
        if version != "2.0.1" {
            return Err(err(
                "profile_drift",
                format!("Expected sherpa-onnx 2.0.1, got {version}"),
            ));
        }
        let create: Symbol<Create> = library.get(b"SherpaOnnxCreateOfflineTts\0").map_err(io)?;
        let destroy: Destroy = *library.get(b"SherpaOnnxDestroyOfflineTts\0").map_err(io)?;
        let generate: Generate = *library
            .get(b"SherpaOnnxOfflineTtsGenerateWithConfig\0")
            .map_err(io)?;
        let destroy_audio: DestroyAudio = *library
            .get(b"SherpaOnnxDestroyOfflineTtsGeneratedAudio\0")
            .map_err(io)?;
        let handle = wb_supertonic_create(*create, raw_paths.as_ptr(), threads);
        if handle.is_null() {
            return Err(err(
                "synthesis_failed",
                "Sherpa could not initialize the verified Supertonic pack",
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
/// Explicit idle release; active calls finish before their model is unloaded.
pub fn release_models() -> Result<()> {
    *engines()
        .lock()
        .map_err(|_| err("internal_error", "Neural engine cache lock poisoned"))? = None;
    Ok(())
}

fn pcm16(samples: &[f32]) -> Result<Vec<i16>> {
    if samples.iter().any(|x| !x.is_finite()) {
        return Err(err(
            "invalid_audio",
            "Neural output contains non-finite samples",
        ));
    }
    // Check every sample before any conversion; Rust's saturating casts must
    // never silently turn NaN into a valid-looking zero sample.
    Ok(samples
        .iter()
        .map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16)
        .collect())
}

pub(super) fn synthesize(
    store: &Store,
    render: &Value,
    profile: &ExecutionProfile,
    limits: &Limits,
) -> Result<Vec<i16>> {
    let opts = options(profile)?;
    validate_assets(profile)?;
    let cfg = config(store)?;
    let sid: i32 = s(render, "preset_id")?.parse().map_err(|_| {
        err(
            "unsupported_voice",
            "Supertonic preset_id must be numeric 0–9",
        )
    })?;
    if !(0..10).contains(&sid) {
        return Err(err(
            "unsupported_voice",
            "Supertonic preset_id must be numeric 0–9",
        ));
    }
    let language = s(render, "language")?;
    if !["en", "fr"].contains(&language) {
        return Err(err(
            "unsupported_language",
            "Supertonic adapter supports exact en/fr language tags",
        ));
    }
    let text = s(render, "engine_text")?;
    let tail_ms = if ends_sentence(text) {
        SENTENCE_END_PAUSE_MS
    } else {
        TRIM_MARGIN_MS
    };
    if text.len() > 4096 {
        return Err(err("limit_exceeded", "Supertonic utterance limited to 4096 UTF-8 bytes; host should split longer reading blocks"));
    }
    let text = cstring(text)?;
    let extra = cstring(&json!({"lang":language,"seed":opts.seed}).to_string())?;
    for asset in assets() {
        store.verify(&asset)?;
    }
    let key = sha(&canonical(
        &json!({"store":fs::canonicalize(&store.root).map_err(io)?,"runtime":cfg,"model_assets":profile.model_assets,"num_threads":opts.threads}),
    )?);
    let mut state = Progress {
        limits,
        started: Instant::now(),
        frames: 0,
        failure: None,
    };
    state.check()?;
    let mut cache = engines()
        .lock()
        .map_err(|_| err("internal_error", "Neural engine cache lock poisoned"))?;
    if cache.as_ref().map(|e| e.key.as_str()) != Some(key.as_str()) {
        // Bound memory to one engine; release the prior model before loading another.
        *cache = None;
        *cache = Some(unsafe { Engine::load(key, store, &cfg, opts.threads)? });
    }
    state.check()?;
    let engine = cache.as_mut().unwrap();
    unsafe {
        let audio = wb_supertonic_generate(
            engine.generate,
            engine.handle,
            text.as_ptr(),
            extra.as_ptr(),
            sid,
            opts.steps,
            opts.speed,
            Some(progress),
            &mut state as *mut _ as *mut c_void,
        );
        let result = (|| {
            if let Some(e) = state.failure.take() {
                return Err(e);
            }
            state.check()?;
            if audio.is_null() {
                return Err(err("synthesis_failed", "Supertonic returned no speech"));
            }
            let a = &*audio;
            if a.sample_rate != 44100 || a.n <= 0 || a.samples.is_null() {
                return Err(err(
                    "invalid_audio",
                    "Supertonic must return nonempty mono 44.1kHz speech",
                ));
            }
            if a.n as usize > limits.max_audio_frames {
                return Err(err(
                    "limit_exceeded",
                    "Neural output exceeds audio frame limit",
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
/// A sample is sound when it is louder than this share of the take's own peak.
pub(crate) const TRIM_THRESHOLD: f64 = 0.01;

/// Supertonic pads each take with about 0.2 s before the speech and up to 0.4 s after it, 28 %
/// of the time of one measured passage. The take keeps [`TRIM_MARGIN_MS`] around its sound; an
/// empty or silent take is returned whole, for the speech guard to judge.
pub(crate) fn trim_silence(pcm: &[i16], rate: u32) -> &[i16] {
    let Some((first, last)) = sound_bounds(pcm) else {
        return pcm;
    };
    let margin = frames_in(rate, TRIM_MARGIN_MS);
    &pcm[first.saturating_sub(margin)..(last + 1 + margin).min(pcm.len())]
}

/// Silence after the last sound of a take whose text ends a sentence: about the pause
/// Supertonic makes at a period inside a take (median 290 ms between two short sentences,
/// 400 to 480 ms in the owner's Amber passages), so that a sentence ending where one take
/// gives way to the next is heard like one inside a take. The next take's own 40 ms lead
/// comes before its speech.
pub(crate) const SENTENCE_END_PAUSE_MS: u32 = 400;

/// The take cut to [`TRIM_MARGIN_MS`] before its first sound and `tail_ms` after its last:
/// Supertonic's own trailing silence is kept up to `tail_ms` and digital silence makes up the
/// rest. An empty or silent take is returned whole, for the speech guard to judge.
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

/// The frame where a take's speech ends: [`TRIM_MARGIN_MS`] after its last sound, or the
/// take's end. What follows is the pause before the next take.
pub(crate) fn speech_end(pcm: &[i16], rate: u32) -> usize {
    sound_bounds(pcm).map_or(pcm.len(), |(_, last)| {
        (last + 1 + frames_in(rate, TRIM_MARGIN_MS)).min(pcm.len())
    })
}

/// The first and last samples louder than [`TRIM_THRESHOLD`] of the take's own peak.
fn sound_bounds(pcm: &[i16]) -> Option<(usize, usize)> {
    let peak = pcm.iter().map(|s| i32::from(*s).abs()).max().unwrap_or(0);
    let loud = |s: &i16| f64::from(i32::from(*s).abs()) > TRIM_THRESHOLD * f64::from(peak);
    Some((pcm.iter().position(loud)?, pcm.iter().rposition(loud)?))
}

fn frames_in(rate: u32, ms: u32) -> usize {
    (u64::from(rate) * u64::from(ms) / 1000) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    const RATE: u32 = 44100;
    const MARGIN: usize = 1764; // 40 ms at 44.1 kHz
    /// `seconds` of silence, then of a square tone at `amplitude`, and so on.
    fn take(parts: &[(f64, i16)]) -> Vec<i16> {
        let mut pcm = vec![];
        for (seconds, amplitude) in parts {
            let n = (seconds * f64::from(RATE)).round() as usize;
            pcm.extend((0..n).map(|i| if i % 2 == 0 { *amplitude } else { -amplitude }));
        }
        pcm
    }
    #[test]
    fn silence_around_speech_is_cut_to_40_ms() {
        let pcm = take(&[(0.3, 0), (1.0, 10000), (0.4, 0)]);
        assert_eq!(trim_silence(&pcm, RATE).len(), 44100 + 2 * MARGIN);
    }
    #[test]
    fn a_soft_ending_above_one_percent_of_the_peak_is_kept() {
        let pcm = take(&[(1.0, 10000), (0.2, 150), (0.4, 0)]);
        assert_eq!(trim_silence(&pcm, RATE).len(), 44100 + 8820 + MARGIN);
    }
    #[test]
    fn a_quiet_take_is_trimmed_by_its_own_peak() {
        let pcm = take(&[(0.3, 0), (1.0, 100), (0.4, 0)]);
        assert_eq!(trim_silence(&pcm, RATE).len(), 44100 + 2 * MARGIN);
    }
    const PAUSE: usize = 17640; // 400 ms at 44.1 kHz
    #[test]
    fn a_take_that_ends_a_sentence_keeps_a_sentence_pause_after_its_speech() {
        // Supertonic's own tail is kept up to the pause and silence makes up the rest; a
        // longer tail is cut to it.
        for tail in [0.1, 0.6] {
            let pcm = take(&[(0.3, 0), (1.0, 10000), (tail, 0)]);
            let fitted = fit_silence(&pcm, RATE, SENTENCE_END_PAUSE_MS);
            assert_eq!(fitted.len(), MARGIN + 44100 + PAUSE, "tail {tail}");
            assert!(fitted[MARGIN + 44100..].iter().all(|s| *s == 0));
        }
    }
    #[test]
    fn a_take_cut_mid_sentence_keeps_40_ms_after_its_speech() {
        let pcm = take(&[(0.3, 0), (1.0, 10000), (0.4, 0)]);
        assert_eq!(
            fit_silence(&pcm, RATE, TRIM_MARGIN_MS),
            trim_silence(&pcm, RATE)
        );
    }
    #[test]
    fn a_silent_take_is_not_padded() {
        assert_eq!(
            fit_silence(&[0; 1000], RATE, SENTENCE_END_PAUSE_MS).len(),
            1000
        );
        assert!(fit_silence(&[], RATE, SENTENCE_END_PAUSE_MS).is_empty());
    }
    #[test]
    fn speech_ends_40_ms_after_the_last_sound() {
        let pcm = take(&[(0.3, 0), (1.0, 10000), (0.4, 0)]);
        assert_eq!(speech_end(&pcm, RATE), 13230 + 44100 + MARGIN);
        assert_eq!(speech_end(&[0; 1000], RATE), 1000);
    }
    #[test]
    fn a_silent_or_empty_take_is_returned_unchanged() {
        assert!(trim_silence(&[], RATE).is_empty());
        assert_eq!(trim_silence(&[0; 1000], RATE).len(), 1000);
    }
    #[test]
    fn margins_never_reach_past_the_take() {
        let mut pcm = vec![0; 100];
        pcm.extend(take(&[(0.5, 10000)]));
        let trimmed = trim_silence(&pcm, RATE);
        assert_eq!(trimmed.len(), pcm.len());
        assert_eq!(trimmed.as_ptr(), pcm.as_ptr());
    }
    #[test]
    fn float_audio_rejects_nonfinite_before_cast_and_saturates_safely() {
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(pcm16(&[0.1, invalid]).unwrap_err().code, "invalid_audio");
        }
        assert_eq!(
            pcm16(&[-f32::MAX, -1.0, 0.0, 1.0, f32::MAX]).unwrap(),
            [-32767, -32767, 0, 32767, 32767]
        );
    }
    fn profile() -> ExecutionProfile {
        ExecutionProfile {
            profile_id: PROFILE.into(),
            adapter_id: ADAPTER.into(),
            adapter_version: VERSION.into(),
            model_assets: assets(),
            settings: json!({}),
        }
    }
    #[test]
    fn neural_settings_reject_unsupported_or_unbounded_values() {
        let mut p = profile();
        for settings in [
            json!({"rate_wpm":175}),
            json!({"sample_rate":22050}),
            json!({"num_steps":0}),
            json!({"num_threads":9}),
            json!({"speed":0.0}),
            json!({"seed":-1}),
            json!({"effective_key":"forged"}),
        ] {
            p.settings = settings;
            assert!(options(&p).is_err());
        }
    }
    #[test]
    fn runtime_drift_is_rejected_and_host_paths_do_not_affect_identity() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("store"), vec![]).unwrap();
        assert_eq!(
            identity(&store, &profile()).unwrap_err().code,
            "unsupported_profile"
        );
        fs::create_dir_all(store.root.join("profiles")).unwrap();
        let config_path = store.root.join("profiles").join(format!("{PROFILE}.json"));
        let mut identities = vec![];
        for location in ["a", "b"] {
            let root = dir.path().join(location);
            fs::create_dir(&root).unwrap();
            let runtime_files: Vec<_> = ["libsherpa-onnx-c-api.so", "libonnxruntime.so"]
                .into_iter()
                .map(|name| {
                    let path = root.join(name);
                    fs::write(&path, name).unwrap();
                    RuntimeFile {
                        path,
                        sha256: sha(name.as_bytes()),
                    }
                })
                .collect();
            let cfg = Config {
                runtime_version: "2.0.1".into(),
                library: runtime_files[0].path.clone(),
                runtime_files,
            };
            fs::write(&config_path, serde_json::to_vec(&cfg).unwrap()).unwrap();
            identities.push(identity(&store, &profile()).unwrap());
        }
        assert_eq!(identities[0], identities[1]);
        fs::write(dir.path().join("b/libonnxruntime.so"), "changed runtime").unwrap();
        assert_eq!(
            identity(&store, &profile()).unwrap_err().code,
            "profile_drift"
        );
        let mut cfg: Config = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
        for file in &mut cfg.runtime_files {
            file.sha256 = executable_digest(&file.path).unwrap();
        }
        fs::write(&config_path, serde_json::to_vec(&cfg).unwrap()).unwrap();
        let updated = identity(&store, &profile()).unwrap();
        assert_ne!(updated, identities[0]);
        let key = |state: &Value| {
            let render = json!({"engine_id":"supertonic3","preset_id":"0","language":"en","engine_text":"Hello.","model_assets":assets(),"settings":{"engine_state_sha256":sha(&canonical(state).unwrap())}});
            sha(&canonical(&synthesis_projection(&render, &profile(), &[]).unwrap()).unwrap())
        };
        assert_ne!(
            key(&updated),
            key(&identities[0]),
            "Runtime hash survives synthesis projection helper removal"
        );
        let mut wrong = profile();
        wrong.model_assets.reverse();
        assert_eq!(validate_assets(&wrong).unwrap_err().code, "profile_drift");
    }
    #[test]
    fn cached_verification_never_bypasses_grants_or_same_length_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path(), vec![]).unwrap();
        let object = store
            .put(
                "whisperbook.model_asset",
                "application/octet-stream",
                b"original",
            )
            .unwrap();
        let authorized = Store::new(dir.path(), vec![object.clone()]).unwrap();
        authorized.verify(&object).unwrap();
        assert_eq!(
            store.verify(&object).unwrap_err().code,
            "undeclared_artifact"
        );
        fs::write(dir.path().join("objects").join(&object.sha256), b"tampered").unwrap();
        assert_eq!(
            authorized.verify(&object).unwrap_err().code,
            "artifact_integrity"
        );
    }
}
