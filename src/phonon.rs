//! Pure-permissive Phonon TTS adapter built on Gradium's `ptts` Rust runtime (ADR 0030).
//!
//! Zero network crates (`ptts` compiled with `default-features = false, features = ["hf"]`).
//! Every model weight, tokenizer, config, and speaker embedding is loaded strictly from
//! grant-scoped CAS (`whisperbook-wire::Store`) via temporary symlinks carrying the expected
//! file extensions (`.json`, `.gguf`, `.safetensors`), keeping zero duplicate bytes on disk.

use super::*;
use ptts::{
    checkpoint::read_config,
    preprocess::Lang,
    synth::{DeviceKind, Quant, SpeechOptions, Synth},
};

pub const PROFILE_EN: &str = "phonon-31m-en-v2";
pub const PROFILE_FR: &str = "phonon-40m-fr-v2";
pub const PACK_ID_EN: &str = "phonon-31m-en-q8-2026-10-20";
pub const PACK_ID_FR: &str = "phonon-40m-fr-q8-2026-10-20";
pub const RUNTIME_VERSION: &str = "0.9.0";
pub const SAMPLE_RATE: u32 = 24_000;

pub fn is_profile(profile_id: &str) -> bool {
    matches!(profile_id, PROFILE_EN | PROFILE_FR)
}

pub fn languages_for_profile(profile_id: &str) -> &'static [&'static str] {
    match profile_id {
        PROFILE_EN => &["en"],
        PROFILE_FR => &["fr"],
        _ => &[],
    }
}

pub fn pack_for_profile(profile_id: &str) -> Result<Value> {
    let raw = match profile_id {
        PROFILE_EN => include_str!("../models/phonon-31m-en-q8-2026-10-20.json"),
        PROFILE_FR => include_str!("../models/phonon-40m-fr-q8-2026-10-20.json"),
        _ => {
            return Err(WireError::unsupported(format!(
                "unknown Phonon profile: {profile_id}"
            )))
        }
    };
    serde_json::from_str(raw)
        .map_err(|e| WireError::unavailable(format!("invalid embedded Phonon pack manifest: {e}")))
}

pub fn assets_for_profile(profile_id: &str) -> Result<Vec<ArtifactRef>> {
    let descriptor = pack_for_profile(profile_id)?;
    descriptor["files"]
        .as_array()
        .ok_or_else(|| WireError::unavailable("Phonon manifest missing files array"))?
        .iter()
        .map(|f| {
            serde_json::from_value(f["artifact"].clone())
                .map_err(|e| WireError::unavailable(format!("invalid Phonon artifact ref: {e}")))
        })
        .collect()
}

pub fn pack_id_for_profile(profile_id: &str) -> Result<&'static str> {
    match profile_id {
        PROFILE_EN => Ok(PACK_ID_EN),
        PROFILE_FR => Ok(PACK_ID_FR),
        _ => Err(WireError::unsupported(format!(
            "unknown Phonon profile: {profile_id}"
        ))),
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Options {
    pub temperature: f32,
    pub seed: u64,
    pub threads: usize,
}

pub(super) fn options(p: &ExecutionProfile) -> Result<Options> {
    let m = &p.semantic_settings;
    if m.keys().any(|k| {
        ![
            "sample_rate",
            "temperature",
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
            "Phonon semantic_settings allow only sample_rate, temperature, seed, voice_binding_version, variant_id, text_normalization, encoding, timing_granularity, mastering (put num_threads in runtime_hints)",
        ));
    }

    let sample_rate = m
        .get("sample_rate")
        .map(|v| {
            v.as_u64()
                .ok_or_else(|| WireError::invalid_input("sample_rate must be integer"))
        })
        .transpose()?
        .unwrap_or(u64::from(SAMPLE_RATE));
    if sample_rate != u64::from(SAMPLE_RATE) {
        return Err(WireError::invalid_input("Phonon sample_rate must be 24000"));
    }

    let temperature = m
        .get("temperature")
        .map(|v| {
            v.as_f64()
                .ok_or_else(|| WireError::invalid_input("temperature must be number"))
        })
        .transpose()?
        .unwrap_or(0.3);
    if !temperature.is_finite() || !(0.0..=1.5).contains(&temperature) {
        return Err(WireError::invalid_input("temperature must be in 0.0–1.5"));
    }

    let seed = m
        .get("seed")
        .map(|v| {
            v.as_u64()
                .ok_or_else(|| WireError::invalid_input("seed must be non-negative integer"))
        })
        .transpose()?
        .unwrap_or(42);

    let threads = p
        .runtime_hints
        .as_ref()
        .and_then(|h| h.num_threads)
        .unwrap_or(4)
        .clamp(1, 16) as usize;

    Ok(Options {
        temperature: temperature as f32,
        seed,
        threads,
    })
}

pub(super) fn validate_assets(p: &ExecutionProfile) -> Result<()> {
    let expected = assets_for_profile(&p.profile_id)?;
    let pack_id = pack_id_for_profile(&p.profile_id)?;
    if p.model_assets != expected {
        return Err(WireError::conflict(format!(
            "expected exact ordered model assets from {pack_id}"
        )));
    }
    Ok(())
}

pub(super) fn validate_preset(p: &ExecutionProfile, preset_id: &str) -> Result<()> {
    let descriptor = pack_for_profile(&p.profile_id)?;
    let presets = descriptor["preset_ids"]
        .as_array()
        .ok_or_else(|| WireError::unavailable("Phonon manifest missing preset_ids"))?;
    if !presets.iter().any(|v| v.as_str() == Some(preset_id)) {
        return Err(WireError::unsupported(format!(
            "unsupported Phonon preset_id '{preset_id}' for {}",
            p.profile_id
        )));
    }
    Ok(())
}

/// Logical-only provenance for cross-platform cache stability (macOS/Linux/Android match).
pub(super) fn identity(p: &ExecutionProfile) -> Result<Value> {
    options(p)?;
    validate_assets(p)?;
    let pack_id = pack_id_for_profile(&p.profile_id)?;
    Ok(json!({
        "runtime": "ptts",
        "runtime_version": RUNTIME_VERSION,
        "pack_id": pack_id,
        "quant": "q8_0",
        "provider": "cpu",
        "pcm_conversion": "finite-clamp-round-s16le-v2",
    }))
}

/// Host-only installation: verifies exact pinned SHA-256 digests and commits files via
/// O(1)-RAM streaming CAS writes (`Store::put_binary_file`, ADR 0029). Never downloads.
pub fn install(
    profile_id: &str,
    store_root: &Path,
    model_directory: &Path,
    voices_directory: Option<&Path>,
) -> Result<Value> {
    let store = Store::unrestricted(store_root, StoreLimits::default());
    let descriptor = pack_for_profile(profile_id)?;
    let files = descriptor["files"]
        .as_array()
        .ok_or_else(|| WireError::unavailable("Phonon manifest missing files array"))?;
    let mut refs = Vec::with_capacity(files.len());
    for f in files {
        let expected: ArtifactRef = serde_json::from_value(f["artifact"].clone())
            .map_err(|e| WireError::unavailable(format!("invalid Phonon artifact ref: {e}")))?;
        let filename = f["filename"]
            .as_str()
            .ok_or_else(|| WireError::unavailable("Phonon file missing filename"))?;
        let source_filename = f.get("source_filename").and_then(|v| v.as_str());
        let candidates: Vec<PathBuf> = [
            Some(model_directory.join(filename)),
            source_filename.map(|sf| model_directory.join(sf)),
            voices_directory.map(|vd| vd.join(filename)),
            voices_directory.and_then(|vd| source_filename.map(|sf| vd.join(sf))),
        ]
        .into_iter()
        .flatten()
        .collect();
        let src = candidates
            .into_iter()
            .find(|p| p.is_file())
            .ok_or_else(|| {
                WireError::invalid_input(format!(
                    "missing Phonon pack file '{filename}' in supplied local directory"
                ))
            })?;
        let resolved_src = fs::canonicalize(&src)?;
        let actual = store.put_binary_file(
            &expected.schema_id,
            expected.schema_version,
            &expected.media_type,
            &resolved_src,
        )?;
        if actual != expected {
            return Err(WireError::conflict(format!(
                "Phonon file '{filename}' digest/length mismatch against pinned manifest"
            )));
        }
        refs.push(actual);
    }
    Ok(json!({
        "pack_id": descriptor["pack_id"],
        "profile_id": profile_id,
        "model_assets": refs,
    }))
}

struct CachedEngine {
    key: String,
    synth: Synth,
    _stage: tempfile::TempDir,
}

static ENGINE_CACHE: OnceLock<Mutex<Option<CachedEngine>>> = OnceLock::new();

fn engines() -> &'static Mutex<Option<CachedEngine>> {
    ENGINE_CACHE.get_or_init(|| Mutex::new(None))
}

pub fn release_models() -> Result<()> {
    let mut cache = engines()
        .lock()
        .map_err(|_| WireError::unavailable("Phonon engine cache lock poisoned"))?;
    *cache = None;
    Ok(())
}

fn lang_for_profile(profile_id: &str) -> Result<Lang> {
    match profile_id {
        PROFILE_EN => Ok(Lang::En),
        PROFILE_FR => Ok(Lang::Fr),
        _ => Err(WireError::unsupported(format!(
            "unsupported Phonon profile language: {profile_id}"
        ))),
    }
}

fn load_engine(
    key: String,
    store: &Store,
    profile: &ExecutionProfile,
    _threads: usize,
) -> Result<CachedEngine> {
    let descriptor = pack_for_profile(&profile.profile_id)?;
    let files = descriptor["files"]
        .as_array()
        .ok_or_else(|| WireError::unavailable("Phonon manifest missing files array"))?;
    let expected = assets_for_profile(&profile.profile_id)?;

    let work = store.root().join("engine-work");
    fs::create_dir_all(&work)?;
    let stage = tempfile::tempdir_in(work)?;

    let mut config_path: Option<PathBuf> = None;
    let mut weights_path: Option<PathBuf> = None;
    let mut tokenizer_path: Option<PathBuf> = None;
    let mut voice_paths: Vec<(String, PathBuf)> = Vec::new();

    for (asset, file_spec) in expected.iter().zip(files.iter()) {
        let verified = store.verify_binary_stream(asset)?;
        let original = fs::canonicalize(verified)?;
        let filename = file_spec["filename"]
            .as_str()
            .ok_or_else(|| WireError::unavailable("Phonon file missing filename"))?;
        let staged = stage.path().join(filename);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&original, &staged)?;
        #[cfg(not(unix))]
        fs::copy(&original, &staged)?;

        match file_spec["role"].as_str().unwrap_or("") {
            "config" => config_path = Some(staged),
            "weights" => weights_path = Some(staged),
            "tokenizer" => tokenizer_path = Some(staged),
            "voice" | "voice_default" => {
                let vid = file_spec["voice_id"].as_str().unwrap_or("default");
                voice_paths.push((vid.to_owned(), staged));
            }
            _ => {}
        }
    }

    let cfg_path = config_path
        .ok_or_else(|| WireError::unavailable("Phonon pack missing config.json role"))?;
    let w_path =
        weights_path.ok_or_else(|| WireError::unavailable("Phonon pack missing weights role"))?;
    let tok_path = tokenizer_path
        .ok_or_else(|| WireError::unavailable("Phonon pack missing tokenizer role"))?;

    let cfg = read_config(&cfg_path)
        .map_err(|e| WireError::unavailable(format!("Phonon config load failed: {e}")))?;
    let lang = lang_for_profile(&profile.profile_id)?;
    let mut builder = Synth::builder(cfg, &w_path, lang)
        .tokenizer_file(&tok_path)
        .device(DeviceKind::Cpu)
        .quant(Quant::Q80);
    for (voice_id, path) in &voice_paths {
        builder = builder.add_voice(voice_id.as_str(), path);
    }
    let synth = builder
        .build()
        .map_err(|e| WireError::unavailable(format!("Phonon runtime init failed: {e}")))?;

    Ok(CachedEngine {
        key,
        synth,
        _stage: stage,
    })
}

fn pcm16(samples: &[f32]) -> Result<Vec<i16>> {
    let mut out = Vec::with_capacity(samples.len());
    for &sample in samples {
        if !sample.is_finite() {
            return Err(WireError::unavailable(
                "Phonon produced non-finite PCM sample",
            ));
        }
        out.push((sample.clamp(-1.0, 1.0) * 32767.0).round() as i16);
    }
    Ok(out)
}

pub(super) fn synthesize(
    store: &Store,
    preset_id: &str,
    language: &str,
    text: &str,
    profile: &ExecutionProfile,
    _speed_override: Option<f32>,
    cancel: &CancellationToken,
) -> Result<Vec<i16>> {
    let opts = options(profile)?;
    validate_assets(profile)?;
    validate_preset(profile, preset_id)?;
    if !language_listed(languages_for_profile(&profile.profile_id), language) {
        return Err(WireError::unsupported(format!(
            "Phonon profile {} does not support language '{language}'",
            profile.profile_id
        )));
    }
    if text.len() > 4096 || text.contains('\0') {
        return Err(WireError::resource_exhausted(
            "Phonon utterance limited to 4096 UTF-8 bytes without NUL",
        ));
    }
    let tail_ms = if ends_sentence(text) {
        supertonic::SENTENCE_END_PAUSE_MS
    } else {
        supertonic::TRIM_MARGIN_MS
    };
    cancel.check()?;

    for asset in &profile.model_assets {
        store.verify_binary_stream(asset)?;
    }

    let key = sha(&canonical(&json!({
        "store": fs::canonicalize(store.root())?,
        "profile_id": profile.profile_id,
        "model_assets": profile.model_assets,
        "num_threads": opts.threads,
    }))?);

    let mut cache = engines()
        .lock()
        .map_err(|_| WireError::unavailable("Phonon engine cache lock poisoned"))?;
    if cache.as_ref().map(|e| e.key.as_str()) != Some(key.as_str()) {
        *cache = None;
        *cache = Some(load_engine(key, store, profile, opts.threads)?);
    }
    cancel.check()?;

    let cached = cache.as_ref().unwrap();
    let speech_opts = SpeechOptions::default()
        .voice(preset_id)
        .temperature(opts.temperature)
        .seed(opts.seed);
    let samples = cached
        .synth
        .say_with(text, &speech_opts)
        .map_err(|e| WireError::unavailable(format!("Phonon synthesis failed: {e}")))?;
    cancel.check()?;

    let rate = cached.synth.sample_rate();
    if rate != SAMPLE_RATE || samples.is_empty() {
        return Err(WireError::unavailable(
            "Phonon must return nonempty mono 24kHz speech",
        ));
    }
    if samples.len() > DEFAULT_MAX_TAKE_FRAMES {
        return Err(WireError::resource_exhausted(
            "Phonon output exceeds per-take audio frame limit",
        ));
    }
    let pcm = pcm16(&samples)?;
    Ok(supertonic::fit_silence(&pcm, rate, tail_ms))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile_for(profile_id: &str) -> ExecutionProfile {
        let mut sem = Map::new();
        sem.insert("sample_rate".into(), json!(SAMPLE_RATE));
        sem.insert("temperature".into(), json!(0.3));
        sem.insert("seed".into(), json!(42));
        ExecutionProfile {
            profile_id: profile_id.into(),
            adapter_id: ADAPTER.into(),
            adapter_version: VERSION.into(),
            model_assets: assets_for_profile(profile_id).unwrap(),
            semantic_settings: sem,
            runtime_hints: Some(RuntimeHints {
                num_threads: Some(4),
                accelerator: Some(Accelerator::Cpu),
                ..Default::default()
            }),
        }
    }

    #[test]
    fn manifests_and_options_validate_offline() {
        for (prof, lang, preset) in [(PROFILE_EN, "en", "hadley"), (PROFILE_FR, "fr", "lucien")] {
            let p = profile_for(prof);
            assert_eq!(languages_for_profile(prof), &[lang]);
            assert_eq!(assets_for_profile(prof).unwrap().len(), 5);
            validate_assets(&p).unwrap();
            validate_preset(&p, preset).unwrap();
            validate_preset(&p, "default").unwrap();
            assert!(validate_preset(&p, "nonexistent").is_err());

            let opts = options(&p).unwrap();
            assert_eq!(opts.seed, 42);
            assert_eq!(opts.threads, 4);
            let id = identity(&p).unwrap();
            assert_eq!(id["runtime"], "ptts");
            assert_eq!(id["runtime_version"], RUNTIME_VERSION);
        }

        // Reject num_threads in semantic_settings (must live in runtime_hints).
        let mut bad = profile_for(PROFILE_EN);
        bad.semantic_settings.insert("num_threads".into(), json!(4));
        assert!(options(&bad).is_err());

        // Reject wrong sample_rate or out-of-range temperature.
        let mut bad_sr = profile_for(PROFILE_EN);
        bad_sr
            .semantic_settings
            .insert("sample_rate".into(), json!(44100));
        assert!(options(&bad_sr).is_err());

        let mut bad_temp = profile_for(PROFILE_EN);
        bad_temp
            .semantic_settings
            .insert("temperature".into(), json!(2.5));
        assert!(options(&bad_temp).is_err());
    }

    #[test]
    fn describe_advertises_both_phonon_profiles_with_correct_licences() {
        let caps = describe();
        let render = caps
            .operations
            .iter()
            .find(|op| op.operation_id == "voice.render")
            .unwrap();
        let en = render
            .profiles
            .iter()
            .find(|p| p.profile_id == PROFILE_EN)
            .expect("phonon-31m-en-v2 advertised");
        assert_eq!(en.languages.as_deref(), Some(&["en".to_string()][..]));
        assert!(en
            .licences
            .as_ref()
            .unwrap()
            .iter()
            .all(|l| !l.acceptance_required && l.commercial_use == CommercialUse::Allowed));

        let fr = render
            .profiles
            .iter()
            .find(|p| p.profile_id == PROFILE_FR)
            .expect("phonon-40m-fr-v2 advertised");
        assert_eq!(fr.languages.as_deref(), Some(&["fr".to_string()][..]));
        assert!(fr
            .licences
            .as_ref()
            .unwrap()
            .iter()
            .any(|l| l.acceptance_required && l.commercial_use == CommercialUse::Blocked));
    }

    #[test]
    fn real_local_cache_synthesis_if_present() {
        let cache = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rune-whisperbook/bench/voice-engines/.cache/hf");
        let en_dir = cache.join(
            "models--gradium--phonon-31m-en/snapshots/0a1604157a6c659480e779361a61f809451d0d49",
        );
        let voices_dir = cache.join(
            "models--gradium--phonon-voices/snapshots/a0637bef1714e5a42545a52932fedd71ed9ed522",
        );
        if !en_dir.join("model.q8.gguf").is_file() || !voices_dir.is_dir() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let store_root = tmp.path().join("store");
        install(PROFILE_EN, &store_root, &en_dir, Some(&voices_dir)).unwrap();
        let profile = profile_for(PROFILE_EN);
        let store = Store::granted(&store_root, &profile.model_assets, StoreLimits::default());
        let cancel = CancellationToken::default();
        let pcm = synthesize(
            &store,
            "hadley",
            "en",
            "Hello from Whisperbook.",
            &profile,
            None,
            &cancel,
        )
        .unwrap();
        // Expect >= 0.4s of non-silent 24 kHz audio.
        assert!(
            pcm.len() >= (SAMPLE_RATE as usize) * 4 / 10,
            "pcm len={}",
            pcm.len()
        );
        let peak = pcm.iter().map(|s| i32::from(*s).abs()).max().unwrap_or(0);
        assert!(peak > 500, "expected audible waveform, peak={peak}");
        release_models().unwrap();
    }
}
