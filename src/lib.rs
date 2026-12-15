//! Independent artifact-scoped local speech processor (Contracts v2.1).
//!
//! Pure-protocol boundary (ADR 0023): depends only on `whisperbook-wire`.
//! Default build is 100% MIT/Apache-2.0 permissive (ADR 0024); optional GPL-3.0
//! Piper/eSpeak-ng French VITS support is gated behind `--features piper`.

pub mod codec;
pub mod mastering;
#[cfg(feature = "phonon")]
pub mod phonon;
#[cfg(feature = "piper")]
pub mod piper;
pub mod reading;
pub mod supertonic;

pub use whisperbook_wire as wire;
pub use whisperbook_wire::{
    Accelerator, ArtifactRef, AudioDurability, AudioEncoding, ByteRange, Capabilities,
    CommercialUse, Coverage, CoverageStatus, Event, ExecutionProfile, ExecutionResult, Gender,
    Invocation, LicenceAppliesTo, LicenceInfo, Limits, MasteringOptions, OperationCapability,
    PackAxis, PackAxisValue, PackDefinition, ProfileEntry, Provenance, QualityObservation,
    QualitySeverity, Request, RuntimeHints, SampleRange, SchemaVersions, SpeakerKind, Store,
    StoreLimits, SynthesisContext, SynthesisIdentity, SynthesisVoiceBinding, TimingInterval,
    TransportKind, WireError, ARTIFACT_SCHEMA_VERSION, OPERATION_VERSION, WIRE_VERSION,
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::{c_char, c_void},
    fs,
    io::{BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    time::SystemTime,
};
use whisperbook_wire::{
    cabi::{
        free_c_string, into_c_string, run_cabi_call, run_cabi_call_with_events, ExecutionContext,
        WbCancelCallback, WbEventCallback,
    },
    control::{CancellationToken, CollectingSink, EventEmitter},
    jcs::{canonical_bytes, sha256_hex, DEFAULT_MAX_JSON_BYTES},
    strict_json::from_str_strict,
};

pub const ADAPTER: &str = "whisperbook-voice";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const DEFAULT_MAX_TEXT_BYTES: usize = 65_536;
const DEFAULT_MAX_TAKE_FRAMES: usize = 48_000 * 60 * 10; // 10 min per single utterance take
const DEFAULT_MAX_ENGINE_MS: u64 = 120_000;
const MAX_PAUSE_MS: u64 = 60_000;

pub type Result<T> = std::result::Result<T, WireError>;

/// Release process-local warm neural models when the host worker becomes idle.
#[no_mangle]
pub extern "C" fn wb_voice_release_models() {
    let _ = supertonic::release_models();
    #[cfg(feature = "phonon")]
    let _ = phonon::release_models();
    #[cfg(feature = "piper")]
    let _ = piper::release_models();
}

/// Return canonical Contracts v2.0 capabilities JSON. Free with `wb_voice_free`.
#[no_mangle]
pub extern "C" fn wb_voice_describe() -> *mut c_char {
    match canonical_bytes(&describe(), DEFAULT_MAX_JSON_BYTES)
        .and_then(|b| String::from_utf8(b).map_err(|e| WireError::unavailable(e.to_string())))
    {
        Ok(s) => into_c_string(s),
        Err(e) => into_c_string(json!({"error": e.message}).to_string()),
    }
}

/// Execute one Contracts v2.0 invocation synchronously via the uniform C ABI.
///
/// # Safety
/// `invocation_json` and `store_path` must be valid NUL-terminated UTF-8 strings (or null).
#[no_mangle]
pub unsafe extern "C" fn wb_voice_call(
    invocation_json: *const c_char,
    store_path: *const c_char,
) -> *mut c_char {
    run_cabi_call(invocation_json, store_path, execute_context)
}

/// Execute one Contracts v2.0 invocation with live event streaming and cooperative cancellation.
///
/// # Safety
/// Pointers and callbacks must remain valid for the synchronous duration of this call.
#[no_mangle]
pub unsafe extern "C" fn wb_voice_call_with_events(
    invocation_json: *const c_char,
    store_path: *const c_char,
    event_cb: Option<WbEventCallback>,
    cancel_cb: Option<WbCancelCallback>,
    user_data: *mut c_void,
) -> *mut c_char {
    run_cabi_call_with_events(
        invocation_json,
        store_path,
        event_cb,
        cancel_cb,
        user_data,
        execute_context,
    )
}

/// Free a C string returned by `wb_voice_describe`, `wb_voice_call`, or `wb_voice_call_with_events`.
///
/// # Safety
/// `ptr` must be null or previously returned by this library and freed at most once.
#[no_mangle]
pub unsafe extern "C" fn wb_voice_free(ptr: *mut c_char) {
    free_c_string(ptr);
}

pub fn sha(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

pub fn canonical(value: &Value) -> Result<Vec<u8>> {
    canonical_bytes(value, DEFAULT_MAX_JSON_BYTES)
}

fn engine_languages(engine: &str) -> &'static [&'static str] {
    match engine {
        "piper-vits" => &["fr"],
        "supertonic3" | "phonon" | "diagnostic" | "system-say" | "external-native"
        | "android-system-tts" => &["en", "fr"],
        _ => &[],
    }
}

fn language_listed(languages: &[&str], tag: &str) -> bool {
    languages
        .iter()
        .any(|listed| listed.eq_ignore_ascii_case(tag))
}

fn engine_for_profile(p: &ExecutionProfile) -> Result<&'static str> {
    match p.profile_id.as_str() {
        "diagnostic-v2" => Ok("diagnostic"),
        "system-say-v2" => {
            if !cfg!(target_os = "macos") {
                return Err(WireError::unsupported("system-say-v2 requires macOS"));
            }
            Ok("system-say")
        }
        "external-native-v2" => Ok("external-native"),
        supertonic::PROFILE => Ok("supertonic3"),
        #[cfg(feature = "phonon")]
        phonon::PROFILE_EN | phonon::PROFILE_FR => Ok("phonon"),
        #[cfg(not(feature = "phonon"))]
        "phonon-31m-en-v2" | "phonon-40m-fr-v2" => Err(WireError::unsupported(
            "Phonon profiles require building whisperbook-voice with --features phonon",
        )),
        #[cfg(feature = "piper")]
        piper::PROFILE => Ok("piper-vits"),
        #[cfg(not(feature = "piper"))]
        "piper-fr-v2" => Err(WireError::unsupported(
            "piper-fr-v2 is excluded from the MIT default build (ADR 0024); rebuild with --features piper or use supertonic3-v2",
        )),
        "android-system-tts-v2" => Ok("android-system-tts"),
        _ => Err(WireError::unsupported(format!(
            "unknown execution profile: {}",
            p.profile_id
        ))),
    }
}

fn default_encoding() -> &'static str {
    if codec::opus_available() {
        "opus"
    } else {
        "wav"
    }
}

fn labels_en_fr(en: &str, fr: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    m.insert("en".into(), en.into());
    m.insert("fr".into(), fr.into());
    m
}

/// Advertise Contracts v2.0 Voice capabilities (7 operations, pack options, licences, runtime hints).
pub fn describe() -> Capabilities {
    let encoding_axis = PackAxis {
        axis_id: "encoding".into(),
        labels: labels_en_fr("Audio encoding", "Encodage audio"),
        values: vec![
            PackAxisValue {
                value: "opus".into(),
                labels: labels_en_fr("Opus (compact)", "Opus (compact)"),
            },
            PackAxisValue {
                value: "wav".into(),
                labels: labels_en_fr("WAV (uncompressed)", "WAV (non compressé)"),
            },
        ],
    };

    let supertonic_pack = PackDefinition {
        pack_id: "supertonic3".into(),
        labels: labels_en_fr("Supertonic 3 Neural Voices", "Voix neuronales Supertonic 3"),
        axes: vec![encoding_axis.clone()],
    };
    let supertonic_licences = vec![
        LicenceInfo {
            name: "OpenRAIL-M (Supertonic 3 weights)".into(),
            spdx: None,
            applies_to: LicenceAppliesTo::Model,
            commercial_use: CommercialUse::Allowed,
            acceptance_required: false,
            text: None,
            permissive_fallback: None,
        },
        LicenceInfo {
            name: "Apache-2.0 (sherpa-onnx runtime)".into(),
            spdx: Some("Apache-2.0".into()),
            applies_to: LicenceAppliesTo::Runtime,
            commercial_use: CommercialUse::Allowed,
            acceptance_required: false,
            text: None,
            permissive_fallback: None,
        },
    ];

    let mit_licence = vec![LicenceInfo {
        name: "MIT".into(),
        spdx: Some("MIT".into()),
        applies_to: LicenceAppliesTo::Runtime,
        commercial_use: CommercialUse::Allowed,
        acceptance_required: false,
        text: None,
        permissive_fallback: None,
    }];

    let base_features = |op: &str, profile_id: &str| -> Vec<String> {
        let mut f = vec!["grants.dereferenced".to_string()];
        if codec::opus_available() {
            f.push("audio.opus".into());
            f.push("export.m4b".into());
        }
        f.push("audio.mastering".into());
        if matches!(op, "voice.prepare" | "voice.render") {
            f.push("block.language".into());
            f.push("pronunciation.intents".into());
            f.push("voice.style_blend".into());
        }
        if matches!(op, "voice.timing" | "voice.render") {
            f.push("timing.inline".into());
            f.push("timing.word_estimate".into());
        }
        if profile_id == "diagnostic-v2" {
            f.push("diagnostic.audio".into());
        }
        f
    };

    let op_specs: [(&str, &[&str], &[&str]); 7] = [
        (
            "voice.suggest",
            &["cast_candidates", "voice_library"],
            &["voice_assignment"],
        ),
        (
            "voice.prepare",
            &[
                "script",
                "voice_library",
                "reading_book",
                "pronunciation_intents",
            ],
            &["render_request", "realized_text_map"],
        ),
        (
            "voice.synthesize",
            &["render_request"],
            &["take", "audio_bytes"],
        ),
        (
            "voice.timing",
            &["take", "render_request", "audio_bytes"],
            &["timing"],
        ),
        (
            "voice.render",
            &[
                "script",
                "voice_library",
                "reading_book",
                "pronunciation_intents",
            ],
            &[
                "render_request",
                "realized_text_map",
                "take",
                "audio_bytes",
                "timing",
            ],
        ),
        (
            "voice.preview",
            &["voice_library"],
            &["preview_audio", "audio_bytes"],
        ),
        (
            "voice.export",
            &["script", "take", "timing", "audio_bytes", "cover_image"],
            &["export_manifest", "audio_bytes"],
        ),
    ];

    let operations = op_specs
        .into_iter()
        .map(|(op_id, inputs, outputs)| {
            let mut profiles: Vec<ProfileEntry> = Vec::new();

            // Supertonic 3 (opus & wav pack options)
            for enc in ["opus", "wav"] {
                let mut sem = Map::new();
                sem.insert("sample_rate".into(), json!(44100));
                sem.insert("num_steps".into(), json!(5));
                sem.insert("speed".into(), json!(1.0));
                sem.insert("seed".into(), json!(42));
                sem.insert("encoding".into(), json!(enc));
                sem.insert("text_normalization".into(), json!(reading::PROFILE));
                let mut opt_vals = BTreeMap::new();
                opt_vals.insert("encoding".into(), enc.into());
                profiles.push(ProfileEntry {
                    profile_id: supertonic::PROFILE.into(),
                    adapter_id: ADAPTER.into(),
                    adapter_version: VERSION.into(),
                    model_assets: supertonic::assets(),
                    semantic_settings: sem,
                    default_runtime_hints: Some(RuntimeHints {
                        num_threads: Some(2),
                        accelerator: Some(Accelerator::Cpu),
                        ..Default::default()
                    }),
                    languages: Some(vec!["en".into(), "fr".into()]),
                    features: Some(base_features(op_id, supertonic::PROFILE)),
                    pack: Some(supertonic_pack.clone()),
                    option_values: Some(opt_vals),
                    licences: Some(supertonic_licences.clone()),
                });
            }

            // Pure-permissive Phonon TTS via Gradium `ptts` Rust runtime (ADR 0030)
            #[cfg(feature = "phonon")]
            {
                let phonon_en_pack = PackDefinition {
                    pack_id: phonon::PACK_ID_EN.into(),
                    labels: labels_en_fr("Phonon English (31M q8)", "Phonon anglais (31M q8)"),
                    axes: vec![encoding_axis.clone()],
                };
                let phonon_en_licences = vec![
                    LicenceInfo {
                        name: "Apache-2.0 (Phonon 31M EN weights & voices)".into(),
                        spdx: Some("Apache-2.0".into()),
                        applies_to: LicenceAppliesTo::Model,
                        commercial_use: CommercialUse::Allowed,
                        acceptance_required: false,
                        text: None,
                        permissive_fallback: None,
                    },
                    LicenceInfo {
                        name: "MIT OR Apache-2.0 (ptts runtime)".into(),
                        spdx: Some("Apache-2.0".into()),
                        applies_to: LicenceAppliesTo::Runtime,
                        commercial_use: CommercialUse::Allowed,
                        acceptance_required: false,
                        text: None,
                        permissive_fallback: None,
                    },
                ];
                let phonon_fr_pack = PackDefinition {
                    pack_id: phonon::PACK_ID_FR.into(),
                    labels: labels_en_fr(
                        "Phonon French (40M q8, CC BY-NC)",
                        "Phonon français (40M q8, CC BY-NC)",
                    ),
                    axes: vec![encoding_axis.clone()],
                };
                let phonon_fr_licences = vec![
                    LicenceInfo {
                        name: "CC BY-NC 4.0 (Phonon 40M FR weights)".into(),
                        spdx: Some("CC-BY-NC-4.0".into()),
                        applies_to: LicenceAppliesTo::Model,
                        commercial_use: CommercialUse::Blocked,
                        acceptance_required: true,
                        text: None,
                        permissive_fallback: Some(supertonic::PROFILE.into()),
                    },
                    LicenceInfo {
                        name: "MIT OR Apache-2.0 (ptts runtime & voices)".into(),
                        spdx: Some("Apache-2.0".into()),
                        applies_to: LicenceAppliesTo::Runtime,
                        commercial_use: CommercialUse::Allowed,
                        acceptance_required: false,
                        text: None,
                        permissive_fallback: None,
                    },
                ];
                for (prof_id, langs, pack_def, lics) in [
                    (
                        phonon::PROFILE_EN,
                        vec!["en".to_string()],
                        phonon_en_pack,
                        phonon_en_licences,
                    ),
                    (
                        phonon::PROFILE_FR,
                        vec!["fr".to_string()],
                        phonon_fr_pack,
                        phonon_fr_licences,
                    ),
                ] {
                    let assets = phonon::assets_for_profile(prof_id).unwrap_or_default();
                    for enc in ["opus", "wav"] {
                        let mut sem = Map::new();
                        sem.insert("sample_rate".into(), json!(phonon::SAMPLE_RATE));
                        sem.insert("temperature".into(), json!(0.3));
                        sem.insert("seed".into(), json!(42));
                        sem.insert("encoding".into(), json!(enc));
                        sem.insert("text_normalization".into(), json!(reading::PROFILE));
                        let mut opt_vals = BTreeMap::new();
                        opt_vals.insert("encoding".into(), enc.into());
                        profiles.push(ProfileEntry {
                            profile_id: prof_id.into(),
                            adapter_id: ADAPTER.into(),
                            adapter_version: VERSION.into(),
                            model_assets: assets.clone(),
                            semantic_settings: sem,
                            default_runtime_hints: Some(RuntimeHints {
                                num_threads: Some(4),
                                accelerator: Some(Accelerator::Cpu),
                                ..Default::default()
                            }),
                            languages: Some(langs.clone()),
                            features: Some(base_features(op_id, prof_id)),
                            pack: Some(pack_def.clone()),
                            option_values: Some(opt_vals),
                            licences: Some(lics.clone()),
                        });
                    }
                }
            }

            // Optional GPL-3.0 Piper French VITS (only when built with `--features piper`)
            #[cfg(feature = "piper")]
            {
                let piper_pack = PackDefinition {
                    pack_id: "piper-fr".into(),
                    labels: labels_en_fr(
                        "Piper French VITS Voices (GPL-3.0)",
                        "Voix françaises Piper VITS (GPL-3.0)",
                    ),
                    axes: vec![encoding_axis.clone()],
                };
                let piper_licences = vec![
                    LicenceInfo {
                        name: "CC-BY-4.0 (Piper Siwis/Tom weights)".into(),
                        spdx: Some("CC-BY-4.0".into()),
                        applies_to: LicenceAppliesTo::Voice,
                        commercial_use: CommercialUse::Allowed,
                        acceptance_required: false,
                        text: None,
                        permissive_fallback: Some(supertonic::PROFILE.into()),
                    },
                    LicenceInfo {
                        name: "GPL-3.0-or-later (eSpeak-ng phonemizer)".into(),
                        spdx: Some("GPL-3.0-or-later".into()),
                        applies_to: LicenceAppliesTo::Runtime,
                        commercial_use: CommercialUse::Allowed,
                        acceptance_required: true,
                        text: None,
                        permissive_fallback: Some(supertonic::PROFILE.into()),
                    },
                ];
                for enc in ["opus", "wav"] {
                    let mut sem = Map::new();
                    sem.insert("sample_rate".into(), json!(44100));
                    sem.insert("speed".into(), json!(1.0));
                    sem.insert("output_resampler".into(), json!(piper::RESAMPLER));
                    sem.insert("encoding".into(), json!(enc));
                    sem.insert("text_normalization".into(), json!(reading::PROFILE));
                    let mut opt_vals = BTreeMap::new();
                    opt_vals.insert("encoding".into(), enc.into());
                    profiles.push(ProfileEntry {
                        profile_id: piper::PROFILE.into(),
                        adapter_id: ADAPTER.into(),
                        adapter_version: VERSION.into(),
                        model_assets: piper::assets(),
                        semantic_settings: sem,
                        default_runtime_hints: Some(RuntimeHints {
                            num_threads: Some(2),
                            accelerator: Some(Accelerator::Cpu),
                            ..Default::default()
                        }),
                        languages: Some(vec!["fr".into()]),
                        features: Some(base_features(op_id, piper::PROFILE)),
                        pack: Some(piper_pack.clone()),
                        option_values: Some(opt_vals),
                        licences: Some(piper_licences.clone()),
                    });
                }
            }

            // Diagnostic protocol profile
            profiles.push(ProfileEntry {
                profile_id: "diagnostic-v2".into(),
                adapter_id: ADAPTER.into(),
                adapter_version: VERSION.into(),
                model_assets: vec![],
                semantic_settings: Map::new(),
                default_runtime_hints: None,
                languages: Some(vec!["en".into(), "fr".into()]),
                features: Some(base_features(op_id, "diagnostic-v2")),
                pack: None,
                option_values: None,
                licences: Some(mit_licence.clone()),
            });

            // macOS system speech profile
            if cfg!(target_os = "macos") {
                profiles.push(ProfileEntry {
                    profile_id: "system-say-v2".into(),
                    adapter_id: ADAPTER.into(),
                    adapter_version: VERSION.into(),
                    model_assets: vec![],
                    semantic_settings: Map::new(),
                    default_runtime_hints: None,
                    languages: Some(vec!["en".into(), "fr".into()]),
                    features: Some(base_features(op_id, "system-say-v2")),
                    pack: None,
                    option_values: None,
                    licences: Some(vec![LicenceInfo {
                        name: "Apple macOS System Voices".into(),
                        spdx: None,
                        applies_to: LicenceAppliesTo::Voice,
                        commercial_use: CommercialUse::Unknown,
                        acceptance_required: false,
                        text: None,
                        permissive_fallback: Some(supertonic::PROFILE.into()),
                    }]),
                });
            }

            // External native plugin profile
            profiles.push(ProfileEntry {
                profile_id: "external-native-v2".into(),
                adapter_id: ADAPTER.into(),
                adapter_version: VERSION.into(),
                model_assets: vec![],
                semantic_settings: Map::new(),
                default_runtime_hints: None,
                languages: Some(vec!["en".into(), "fr".into()]),
                features: Some(base_features(op_id, "external-native-v2")),
                pack: None,
                option_values: None,
                licences: None,
            });

            // Android host TTS preparation & timing profile
            if matches!(op_id, "voice.prepare" | "voice.timing") {
                let mut sem = Map::new();
                sem.insert(
                    "platform_voice_fingerprint".into(),
                    json!("host must supply installed voice fingerprint"),
                );
                sem.insert(
                    "system_engine_version".into(),
                    json!("host must supply installed engine version"),
                );
                profiles.push(ProfileEntry {
                    profile_id: "android-system-tts-v2".into(),
                    adapter_id: ADAPTER.into(),
                    adapter_version: VERSION.into(),
                    model_assets: vec![],
                    semantic_settings: sem,
                    default_runtime_hints: None,
                    languages: Some(vec!["en".into(), "fr".into()]),
                    features: Some(base_features(op_id, "android-system-tts-v2")),
                    pack: None,
                    option_values: None,
                    licences: None,
                });
            }

            let mut op_features: BTreeSet<String> = BTreeSet::new();
            for p in &profiles {
                if let Some(fs) = &p.features {
                    op_features.extend(fs.iter().cloned());
                }
            }

            OperationCapability {
                operation_id: op_id.into(),
                operation_versions: vec![OPERATION_VERSION],
                input_schema_versions: inputs
                    .iter()
                    .map(|name| SchemaVersions {
                        schema_id: format!("whisperbook.{name}"),
                        versions: vec![ARTIFACT_SCHEMA_VERSION],
                    })
                    .collect(),
                output_schema_versions: outputs
                    .iter()
                    .map(|name| SchemaVersions {
                        schema_id: format!("whisperbook.{name}"),
                        versions: vec![ARTIFACT_SCHEMA_VERSION],
                    })
                    .collect(),
                features: op_features.into_iter().collect(),
                languages: vec!["en".into(), "fr".into()],
                media_types: vec![
                    "application/json".into(),
                    "audio/ogg".into(),
                    "audio/mp4".into(),
                    "audio/wav".into(),
                    "audio/pcm".into(),
                ],
                profiles,
            }
        })
        .collect();

    Capabilities {
        wire_version: WIRE_VERSION.into(),
        adapter_id: ADAPTER.into(),
        adapter_version: VERSION.into(),
        transport: Some(TransportKind::InProcess),
        operations,
        diagnostic: false,
    }
}

// ---------------------------------------------------------------------------
// File hashing helpers for host runtime configs (not artifact objects)
// ---------------------------------------------------------------------------

#[cfg(all(unix, feature = "piper"))]
pub(crate) fn file_stat_fingerprint(metadata: &fs::Metadata) -> [u64; 7] {
    use std::os::unix::fs::MetadataExt;
    [
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime() as u64,
        metadata.mtime_nsec() as u64,
        metadata.ctime() as u64,
        metadata.ctime_nsec() as u64,
    ]
}

fn open_nofollow(path: &Path) -> Result<fs::File> {
    if fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(WireError::integrity_failure("symlink file rejected"));
    }
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path).map_err(|e| {
        #[cfg(unix)]
        if e.raw_os_error() == Some(libc::ELOOP) {
            return WireError::integrity_failure("symlink file rejected");
        }
        WireError::from(e)
    })?;
    if !file.metadata()?.file_type().is_file() {
        return Err(WireError::integrity_failure("expected regular file"));
    }
    Ok(file)
}

pub(crate) fn file_digest(path: &Path) -> Result<String> {
    let mut file = open_nofollow(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(codec::hex_lower(&hasher.finalize()))
}

// ---------------------------------------------------------------------------
// JSON & Store helpers
// ---------------------------------------------------------------------------

fn s<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| WireError::invalid_input(format!("{k} must be a string")))
}

fn a<'a>(v: &'a Value, k: &str) -> Result<&'a Vec<Value>> {
    v.get(k)
        .and_then(Value::as_array)
        .ok_or_else(|| WireError::invalid_input(format!("{k} must be an array")))
}

fn reference(v: &Value) -> Result<ArtifactRef> {
    let r: ArtifactRef = serde_json::from_value(v.clone())
        .map_err(|e| WireError::invalid_input(format!("invalid artifact_ref: {e}")))?;
    r.validate_format()?;
    Ok(r)
}

fn shape_required_optional(v: &Value, required: &[&str], optional: &[&str]) -> Result<()> {
    let m = v
        .as_object()
        .ok_or_else(|| WireError::invalid_input("expected JSON object"))?;
    for req in required {
        if !m.contains_key(*req) {
            return Err(WireError::invalid_input(format!(
                "missing required field '{req}'"
            )));
        }
    }
    for key in m.keys() {
        if !required.contains(&key.as_str()) && !optional.contains(&key.as_str()) {
            return Err(WireError::invalid_input(format!(
                "unexpected field '{key}'"
            )));
        }
    }
    Ok(())
}

fn artifact_v2(short_id: &str, mut fields: Value) -> Value {
    fields["schema_id"] = json!(format!("whisperbook.{short_id}"));
    fields["schema_version"] = json!(ARTIFACT_SCHEMA_VERSION);
    fields
}

fn read_typed(store: &Store, v: &Value, short_id: &str) -> Result<std::sync::Arc<Value>> {
    let r = reference(v)?;
    let expected = format!("whisperbook.{short_id}");
    store.read_json_value(&r, &expected, &[ARTIFACT_SCHEMA_VERSION])
}

fn verify_json_ref(
    store: &Store,
    val: &Value,
    expected_schema: &str,
    seen: &mut HashSet<ArtifactRef>,
    cancel: &CancellationToken,
) -> Result<std::sync::Arc<Value>> {
    let r = reference(val)?;
    cancel.check()?;
    store.authorize(&r)?;
    seen.insert(r.clone());
    store.read_json_value(&r, expected_schema, &[ARTIFACT_SCHEMA_VERSION])
}

fn verify_prepare_set(
    store: &Store,
    script_val: &Value,
    extra_pronunciations: Option<&Value>,
    seen: &mut HashSet<ArtifactRef>,
    cancel: &CancellationToken,
) -> Result<()> {
    let script = verify_json_ref(store, script_val, "whisperbook.script", seen, cancel)?;
    let rb = script
        .get("reading_book")
        .ok_or_else(|| WireError::invalid_input("script missing reading_book"))?;
    let _ = verify_json_ref(store, rb, "whisperbook.reading_book", seen, cancel)?;
    let va_val = script
        .get("voice_assignment")
        .ok_or_else(|| WireError::invalid_input("script missing voice_assignment"))?;
    let va = verify_json_ref(store, va_val, "whisperbook.voice_assignment", seen, cancel)?;
    let lib_val = va
        .get("voice_library")
        .ok_or_else(|| WireError::invalid_input("voice_assignment missing voice_library"))?;
    let _ = verify_json_ref(store, lib_val, "whisperbook.voice_library", seen, cancel)?;
    if let Some(pron) = script.get("pronunciations").filter(|v| !v.is_null()) {
        let _ = verify_json_ref(
            store,
            pron,
            "whisperbook.pronunciation_intents",
            seen,
            cancel,
        )?;
    }
    if let Some(pron) = extra_pronunciations.filter(|v| !v.is_null()) {
        let _ = verify_json_ref(
            store,
            pron,
            "whisperbook.pronunciation_intents",
            seen,
            cancel,
        )?;
    }
    Ok(())
}

/// Process-local stat signature `(byte_len, mtime, inode)` for large (>= 1 MiB) model assets
/// already cryptographically verified by `Store::verify_binary_stream`, avoiding re-hashing
/// 145+ MB of ONNX weights on every utterance while catching any on-disk change immediately.
type VerifiedModelMap = HashMap<(PathBuf, String), (u64, Option<SystemTime>, u64)>;

fn verify_model_assets(
    store: &Store,
    model_assets: &[ArtifactRef],
    limits: Option<&Limits>,
    cancel: &CancellationToken,
) -> Result<()> {
    static VERIFIED: OnceLock<Mutex<VerifiedModelMap>> = OnceLock::new();
    let explicit_input_limit = limits.and_then(|l| l.max_input_bytes).is_some();
    let root_key = fs::canonicalize(store.root()).unwrap_or_else(|_| store.root().to_path_buf());

    for asset in model_assets {
        cancel.check()?;
        store.authorize(asset)?;
        if !explicit_input_limit && asset.byte_length >= 1024 * 1024 {
            let path = store.root().join("objects").join(&asset.sha256);
            if let Ok(meta) = fs::symlink_metadata(&path) {
                if !meta.file_type().is_symlink() && meta.len() == asset.byte_length {
                    let sig = (meta.len(), meta.modified().ok(), file_inode(&meta));
                    let key = (root_key.clone(), asset.sha256.clone());
                    if let Ok(guard) = VERIFIED.get_or_init(Default::default).lock() {
                        if guard.get(&key) == Some(&sig) {
                            continue;
                        }
                    }
                    store.verify_binary_stream(asset)?;
                    if let Ok(mut guard) = VERIFIED.get_or_init(Default::default).lock() {
                        if guard.len() >= 128 {
                            guard.clear();
                        }
                        guard.insert(key, sig);
                    }
                    continue;
                }
            }
        }
        store.verify_binary_stream(asset)?;
    }
    Ok(())
}

#[cfg(unix)]
fn file_inode(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.ino()
}

#[cfg(not(unix))]
fn file_inode(_meta: &fs::Metadata) -> u64 {
    0
}

/// Verify ONLY the exact operation-specific dereferenced grant set (Contracts v2.1 `grants.dereferenced`),
/// never traversing unreferenced ancestor artifacts (`raw_book`, `source_bytes`, `mention_sets`,
/// `segmentations`, `chapter_slices`) and never stream-hashing unused neural `model_assets`.
fn verify_operation_inputs(
    store: &Store,
    operation_id: &str,
    payload: &Value,
    model_assets: &[ArtifactRef],
    limits: Option<&Limits>,
    cancel: &CancellationToken,
) -> Result<()> {
    let mut seen: HashSet<ArtifactRef> = HashSet::new();
    match operation_id {
        "voice.suggest" => {
            let cast = payload
                .get("cast_candidates")
                .ok_or_else(|| WireError::invalid_input("missing cast_candidates"))?;
            let lib = payload
                .get("voice_library")
                .ok_or_else(|| WireError::invalid_input("missing voice_library"))?;
            let _ = verify_json_ref(
                store,
                cast,
                "whisperbook.cast_candidates",
                &mut seen,
                cancel,
            )?;
            let _ = verify_json_ref(store, lib, "whisperbook.voice_library", &mut seen, cancel)?;
            for asset in model_assets {
                store.authorize(asset)?;
            }
        }
        "voice.prepare" => {
            let script = payload
                .get("script")
                .ok_or_else(|| WireError::invalid_input("missing script"))?;
            verify_prepare_set(
                store,
                script,
                payload.get("pronunciations"),
                &mut seen,
                cancel,
            )?;
            for asset in model_assets {
                store.authorize(asset)?;
            }
        }
        "voice.render" => {
            let script = payload
                .get("script")
                .ok_or_else(|| WireError::invalid_input("missing script"))?;
            verify_prepare_set(
                store,
                script,
                payload.get("pronunciations"),
                &mut seen,
                cancel,
            )?;
            verify_model_assets(store, model_assets, limits, cancel)?;
        }
        "voice.synthesize" => {
            let rr_val = payload
                .get("render_request")
                .ok_or_else(|| WireError::invalid_input("missing render_request"))?;
            let rr = verify_json_ref(
                store,
                rr_val,
                "whisperbook.render_request",
                &mut seen,
                cancel,
            )?;
            let script = rr
                .get("script")
                .ok_or_else(|| WireError::invalid_input("render_request missing script"))?;
            verify_prepare_set(store, script, rr.get("pronunciations"), &mut seen, cancel)?;
            verify_model_assets(store, model_assets, limits, cancel)?;
        }
        "voice.timing" => {
            let take_val = payload
                .get("take")
                .ok_or_else(|| WireError::invalid_input("missing take"))?;
            let rr_val = payload
                .get("render_request")
                .ok_or_else(|| WireError::invalid_input("missing render_request"))?;
            let take = verify_json_ref(store, take_val, "whisperbook.take", &mut seen, cancel)?;
            let _ = verify_json_ref(
                store,
                rr_val,
                "whisperbook.render_request",
                &mut seen,
                cancel,
            )?;
            let audio_ref = reference(
                take.get("audio")
                    .ok_or_else(|| WireError::invalid_input("take missing audio"))?,
            )?;
            store.authorize(&audio_ref)?;
            for asset in model_assets {
                store.authorize(asset)?;
            }
        }
        "voice.preview" => {
            let lib = payload
                .get("voice_library")
                .ok_or_else(|| WireError::invalid_input("missing voice_library"))?;
            let _ = verify_json_ref(store, lib, "whisperbook.voice_library", &mut seen, cancel)?;
            verify_model_assets(store, model_assets, limits, cancel)?;
        }
        "voice.export" => {
            let scripts = payload
                .get("scripts")
                .and_then(Value::as_array)
                .ok_or_else(|| WireError::invalid_input("missing scripts array"))?;
            for s_val in scripts {
                verify_prepare_set(store, s_val, None, &mut seen, cancel)?;
            }
            let takes = payload
                .get("takes")
                .and_then(Value::as_array)
                .ok_or_else(|| WireError::invalid_input("missing takes array"))?;
            for t_val in takes {
                let take = verify_json_ref(store, t_val, "whisperbook.take", &mut seen, cancel)?;
                let rr_val = take
                    .get("render_request")
                    .ok_or_else(|| WireError::invalid_input("take missing render_request"))?;
                let rr = verify_json_ref(
                    store,
                    rr_val,
                    "whisperbook.render_request",
                    &mut seen,
                    cancel,
                )?;
                if let Some(pron) = rr.get("pronunciations").filter(|v| !v.is_null()) {
                    let _ = verify_json_ref(
                        store,
                        pron,
                        "whisperbook.pronunciation_intents",
                        &mut seen,
                        cancel,
                    )?;
                }
                let audio_ref = reference(
                    take.get("audio")
                        .ok_or_else(|| WireError::invalid_input("take missing audio"))?,
                )?;
                store.authorize(&audio_ref)?;
            }
            if let Some(timings) = payload.get("timings").and_then(Value::as_array) {
                for tm in timings {
                    let _ = verify_json_ref(store, tm, "whisperbook.timing", &mut seen, cancel)?;
                }
            }
            if let Some(cover) = payload
                .get("metadata")
                .and_then(|m| m.get("cover"))
                .filter(|v| !v.is_null())
            {
                let cover_ref = reference(cover)?;
                store.authorize(&cover_ref)?;
            }
            for asset in model_assets {
                store.authorize(asset)?;
            }
        }
        other => {
            return Err(WireError::unsupported(format!(
                "unknown voice operation: {other}"
            )));
        }
    }
    Ok(())
}

/// Process-local bounded block-text index for verified `reading_book` artifacts so repeated
/// per-utterance `voice.render` calls avoid scanning blocks linearly on large novels.
type BookIndexCache = HashMap<(PathBuf, String), std::sync::Arc<HashMap<String, String>>>;

fn block_text(store: &Store, reading_book_ref_val: &Value, block_id: &str) -> Result<String> {
    static CACHE: OnceLock<Mutex<BookIndexCache>> = OnceLock::new();
    let r = reference(reading_book_ref_val)?;
    if r.schema_id != "whisperbook.reading_book" {
        return Err(WireError::invalid_input(
            "expected whisperbook.reading_book",
        ));
    }
    store.authorize(&r)?;
    let root_key = fs::canonicalize(store.root()).unwrap_or_else(|_| store.root().to_path_buf());
    let cache_key = (root_key, r.sha256.clone());

    if let Ok(guard) = CACHE.get_or_init(Default::default).lock() {
        if let Some(index) = guard.get(&cache_key) {
            return index
                .get(block_id)
                .cloned()
                .ok_or_else(|| WireError::invalid_input("unknown script block_id"));
        }
    }

    let book = store.read_json_value(&r, "whisperbook.reading_book", &[ARTIFACT_SCHEMA_VERSION])?;
    let mut index = HashMap::new();
    for b in a(&book, "blocks")? {
        if let (Some(id), Some(text)) = (b["block_id"].as_str(), b["text"].as_str()) {
            index
                .entry(id.to_owned())
                .or_insert_with(|| text.to_owned());
        }
    }
    let result = index
        .get(block_id)
        .cloned()
        .ok_or_else(|| WireError::invalid_input("unknown script block_id"));

    let arc = std::sync::Arc::new(index);
    if let Ok(mut guard) = CACHE.get_or_init(Default::default).lock() {
        if guard.len() >= 16 {
            guard.clear();
        }
        guard.insert(cache_key, arc);
    }
    result
}

// ---------------------------------------------------------------------------
// Profile Settings & Provenance
// ---------------------------------------------------------------------------

struct ParsedSettings {
    sample_rate: u32,
    rate_wpm: u32,
    voice_binding_version: String,
    variant_id: String,
    encoding: String,
    timing_granularity: String,
    text_normalization: Option<String>,
    mastering: Option<MasteringOptions>,
}

fn parse_settings(p: &ExecutionProfile) -> Result<ParsedSettings> {
    let m = &p.semantic_settings;
    let eng = engine_for_profile(p)?;
    let neural = matches!(eng, "supertonic3" | "piper-vits" | "phonon");
    if eng == "supertonic3" {
        supertonic::options(p)?;
    } else if eng == "phonon" {
        #[cfg(feature = "phonon")]
        phonon::options(p)?;
    } else if eng == "piper-vits" {
        #[cfg(feature = "piper")]
        piper::options(p)?;
    } else if m.keys().any(|k| {
        ![
            "sample_rate",
            "rate_wpm",
            "voice_binding_version",
            "variant_id",
            "platform_voice_fingerprint",
            "system_engine_version",
            "text_normalization",
            "encoding",
            "timing_granularity",
            "mastering",
        ]
        .contains(&k.as_str())
    }) {
        return Err(WireError::unsupported(
            "unknown semantic setting in profile",
        ));
    }

    let text_normalization = match m.get("text_normalization") {
        None => None,
        Some(v) => {
            let pol = v
                .as_str()
                .ok_or_else(|| WireError::invalid_input("text_normalization must be string"))?;
            if pol != reading::PROFILE {
                return Err(WireError::unsupported(format!(
                    "text_normalization must be {}",
                    reading::PROFILE
                )));
            }
            if eng == "diagnostic" {
                return Err(WireError::unsupported(
                    "diagnostic-v2 does not accept text_normalization",
                ));
            }
            Some(pol.to_string())
        }
    };

    let integer = |key: &str, default: u64, min: u64, max: u64| -> Result<u32> {
        let x = match m.get(key) {
            None => default,
            Some(v) => v
                .as_u64()
                .ok_or_else(|| WireError::invalid_input(format!("{key} must be integer")))?,
        };
        if x < min || x > max {
            return Err(WireError::invalid_input(format!("{key} out of range")));
        }
        Ok(x as u32)
    };

    let sample_rate = integer(
        "sample_rate",
        if eng == "phonon" {
            24000
        } else if neural {
            44100
        } else {
            22050
        },
        8000,
        48000,
    )?;
    let rate_wpm = integer("rate_wpm", 175, 80, 400)?;
    let voice_binding_version = m
        .get("voice_binding_version")
        .map(|v| {
            v.as_str().filter(|s| !s.is_empty()).ok_or_else(|| {
                WireError::invalid_input("voice_binding_version must be nonempty string")
            })
        })
        .transpose()?
        .unwrap_or("2")
        .to_owned();
    let variant_id = m
        .get("variant_id")
        .map(|v| {
            v.as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| WireError::invalid_input("variant_id must be nonempty string"))
        })
        .transpose()?
        .unwrap_or("initial")
        .to_owned();

    let encoding = match m.get("encoding") {
        None => default_encoding().to_string(),
        Some(v) => {
            let enc = v
                .as_str()
                .ok_or_else(|| WireError::invalid_input("encoding must be string"))?;
            if !matches!(enc, "opus" | "wav") {
                return Err(WireError::unsupported(format!(
                    "unsupported take encoding: {enc} (expected opus or wav)"
                )));
            }
            enc.to_string()
        }
    };

    let timing_granularity = match m.get("timing_granularity") {
        None => "sentence".to_string(),
        Some(v) => {
            let g = v
                .as_str()
                .ok_or_else(|| WireError::invalid_input("timing_granularity must be string"))?;
            if !matches!(g, "sentence" | "word") {
                return Err(WireError::unsupported(
                    "timing_granularity must be sentence or word",
                ));
            }
            g.to_string()
        }
    };

    let mastering = match m.get("mastering") {
        None => None,
        Some(v) => {
            let opts: MasteringOptions = serde_json::from_value(v.clone())
                .map_err(|e| WireError::invalid_input(format!("invalid mastering options: {e}")))?;
            validate_mastering(&opts)?;
            Some(opts)
        }
    };

    Ok(ParsedSettings {
        sample_rate,
        rate_wpm,
        voice_binding_version,
        variant_id,
        encoding,
        timing_granularity,
        text_normalization,
        mastering,
    })
}

fn validate_mastering(opts: &MasteringOptions) -> Result<()> {
    if let Some(target) = opts.target_lufs {
        if !target.is_finite() || !(-36.0..=-6.0).contains(&target) {
            return Err(WireError::invalid_input(
                "mastering.target_lufs must be finite in -36.0..=-6.0",
            ));
        }
    }
    if let Some(trim) = opts.trim_ms {
        if trim > 5_000 {
            return Err(WireError::invalid_input(
                "mastering.trim_ms exceeds 5000 ms",
            ));
        }
    }
    if let Some(fade) = opts.fade_ms {
        if fade > 1_000 {
            return Err(WireError::invalid_input(
                "mastering.fade_ms exceeds 1000 ms",
            ));
        }
    }
    Ok(())
}

fn external_config(store: &Store) -> Result<Value> {
    let path = store.root().join("profiles/external-native-v2.json");
    let b = fs::read(path)
        .map_err(|_| WireError::unsupported("no host external-native-v2 registration"))?;
    let cfg: Value =
        serde_json::from_slice(&b).map_err(|e| WireError::invalid_input(e.to_string()))?;
    shape_required_optional(
        &cfg,
        &[
            "executable",
            "executable_sha256",
            "args",
            "license",
            "languages",
            "preset_ids",
            "model_sha256",
        ],
        &[],
    )?;
    let exe = Path::new(s(&cfg, "executable")?);
    if !exe.is_absolute() {
        return Err(WireError::invalid_input(
            "executable path must be host absolute",
        ));
    }
    if file_digest(exe)? != s(&cfg, "executable_sha256")? {
        return Err(WireError::conflict("native executable digest changed"));
    }
    for key in ["args", "languages", "preset_ids", "model_sha256"] {
        if a(&cfg, key)?.iter().any(|v| !v.is_string()) {
            return Err(WireError::invalid_input(
                "host profile arrays must contain strings",
            ));
        }
    }
    if a(&cfg, "args")?
        .iter()
        .any(|v| v.as_str().unwrap().contains(['/', '\\']))
    {
        return Err(WireError::invalid_input(
            "native arguments cannot contain host paths",
        ));
    }
    if s(&cfg, "license")?.is_empty() {
        return Err(WireError::invalid_input("license provenance required"));
    }
    Ok(cfg)
}

/// Logical profile provenance hash (excludes `runtime_hints` and OS-specific library filenames).
fn profile_hash(store: &Store, p: &ExecutionProfile) -> Result<String> {
    let eng = engine_for_profile(p)?;
    let source = match eng {
        "system-say" => {
            let os = String::from_utf8_lossy(
                &Command::new("/usr/bin/sw_vers")
                    .arg("-buildVersion")
                    .output()?
                    .stdout,
            )
            .trim()
            .to_string();
            json!({
                "executable_sha256": file_digest(Path::new("/usr/bin/say"))?,
                "os": os
            })
        }
        "android-system-tts" => {
            let fp = p
                .semantic_settings
                .get("platform_voice_fingerprint")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    WireError::invalid_input("platform_voice_fingerprint must be a string")
                })?;
            let ver = p
                .semantic_settings
                .get("system_engine_version")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    WireError::invalid_input("system_engine_version must be a string")
                })?;
            json!({
                "platform_voice_fingerprint": fp,
                "system_engine_version": ver
            })
        }
        "external-native" => {
            let mut c = external_config(store)?;
            c.as_object_mut().unwrap().remove("executable");
            c
        }
        "supertonic3" => supertonic::identity(store, p)?,
        #[cfg(feature = "phonon")]
        "phonon" => phonon::identity(p)?,
        #[cfg(feature = "piper")]
        "piper-vits" => piper::identity(store, p)?,
        _ => json!({ "diagnostic_version": 2 }),
    };
    let semantic = speech_semantic_profile(p);
    Ok(sha(&canonical(&json!({
        "profile": semantic,
        "source": source
    }))?))
}

/// Strip timing-only keys (`timing_granularity`) from the speech synthesis profile so
/// toggling word vs sentence timing never invalidates cached audio takes or exports.
fn speech_semantic_profile(p: &ExecutionProfile) -> whisperbook_wire::SemanticExecutionProfile {
    let mut sem = p.to_semantic();
    sem.semantic_settings.remove("timing_granularity");
    sem
}

/// Normative Contracts v2.0 synthesis cache identity (`synthesis-identity.schema.json`).
pub fn synthesis_identity(
    render: &Value,
    profile: &ExecutionProfile,
    required_features: &[String],
) -> Result<SynthesisIdentity> {
    let mut output_settings = render
        .get("semantic_settings")
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| WireError::invalid_input("render semantic_settings must be object"))?;
    output_settings.remove("profile_hash");
    output_settings.remove("effective_key");
    if let Some(m) = render.get("mastering") {
        output_settings.insert("mastering".into(), m.clone());
    }

    let model_assets = a(render, "model_assets")?
        .iter()
        .map(reference)
        .collect::<Result<Vec<_>>>()?;

    let pronunciation_digest = match render.get("pronunciations") {
        Some(v) if !v.is_null() => Some(reference(v)?.sha256),
        _ => None,
    };

    let context: Vec<SynthesisContext> = match render.get("context") {
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| WireError::invalid_input(format!("invalid render context: {e}")))?,
        None => Vec::new(),
    };

    let features: BTreeSet<String> = required_features.iter().cloned().collect();

    Ok(SynthesisIdentity {
        operation_id: "voice.synthesize".into(),
        operation_version: OPERATION_VERSION,
        engine_text: s(render, "engine_text")?.to_string(),
        language: s(render, "language")?.to_string(),
        voice_binding: SynthesisVoiceBinding {
            engine_id: s(render, "engine_id")?.to_string(),
            preset_id: s(render, "preset_id")?.to_string(),
            model_assets,
        },
        execution_profile: speech_semantic_profile(profile),
        output_settings,
        pronunciation_digest,
        context,
        variant_id: s(render, "variant_id")?.to_string(),
        required_features: features.into_iter().collect(),
    })
}

// ---------------------------------------------------------------------------
// Operation 1: voice.suggest (graph-coloring co-occurrence voice assignment)
// ---------------------------------------------------------------------------

fn gender_str(v: &Value) -> &str {
    match v.get("gender").and_then(Value::as_str) {
        Some(g @ ("female" | "male")) => g,
        _ => "unknown",
    }
}

fn suggest(store: &Store, payload: &Value) -> Result<Vec<ArtifactRef>> {
    shape_required_optional(payload, &["cast_candidates", "voice_library"], &[])?;
    let cast = read_typed(store, &payload["cast_candidates"], "cast_candidates")?;
    let lib = read_typed(store, &payload["voice_library"], "voice_library")?;
    let voices = a(&lib, "voices")?;
    let first = voices
        .first()
        .ok_or_else(|| WireError::unsupported("empty voice library"))?;
    let primary_lang = s(first, "language")?.split('-').next().unwrap_or("");

    let mut voice_ids = HashSet::new();
    let mut compatible: Vec<(&str, &str)> = Vec::new();
    for voice in voices {
        let id = s(voice, "voice_id")?;
        if id.is_empty() || !voice_ids.insert(id) {
            return Err(WireError::invalid_input(
                "voice_id values must be nonempty and unique",
            ));
        }
        // Validate v2 required gender field on voice_library entries.
        let g = voice
            .get("gender")
            .and_then(Value::as_str)
            .filter(|g| matches!(*g, "female" | "male" | "unknown"))
            .ok_or_else(|| {
                WireError::invalid_input("voice_library v2 requires gender on every voice")
            })?;
        if voice["engine_id"] == first["engine_id"]
            && s(voice, "language")?.split('-').next() == Some(primary_lang)
            && voice["model_assets"] == first["model_assets"]
        {
            compatible.push((id, g));
        }
    }

    struct CandInfo<'a> {
        id: &'a str,
        gender: &'a str,
        chapters: HashSet<String>,
        mention_count: usize,
    }

    let mut cands: Vec<CandInfo<'_>> = Vec::new();
    let mut seen_cids = HashSet::new();
    for c in a(&cast, "candidates")? {
        let id = s(c, "candidate_id")?;
        if id.is_empty() || !seen_cids.insert(id) {
            return Err(WireError::invalid_input(
                "candidate_id values must be nonempty and unique",
            ));
        }
        let mut chapters = HashSet::new();
        let mut mention_count = 0usize;
        if let Some(ev) = c.get("evidence").and_then(Value::as_array) {
            mention_count = ev.len();
            for item in ev {
                if let Some(sha) = item
                    .get("mentions")
                    .and_then(|m| m.get("sha256"))
                    .and_then(Value::as_str)
                {
                    chapters.insert(sha.to_owned());
                }
            }
        }
        cands.push(CandInfo {
            id,
            gender: gender_str(c),
            chapters,
            mention_count,
        });
    }
    cands.sort_unstable_by(|x, y| x.id.cmp(y.id));

    let storyteller = cast
        .get("storyteller_gender")
        .and_then(Value::as_str)
        .filter(|g| matches!(*g, "female" | "male"))
        .unwrap_or("unknown");
    let narrator = compatible
        .iter()
        .find(|(_, g)| storyteller != "unknown" && *g == storyteller)
        .map(|(id, _)| *id)
        .unwrap_or_else(|| compatible[0].0);

    let all: Vec<&str> = compatible.iter().map(|(id, _)| *id).collect();
    let non_narrator: Vec<&str> = all.iter().copied().filter(|id| *id != narrator).collect();
    let fallback_pool: Vec<&str> = if non_narrator.is_empty() {
        all.clone()
    } else {
        non_narrator.clone()
    };

    // Build chapter co-occurrence weights between candidate indices.
    let n = cands.len();
    let mut cooccur: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    for i in 0..n {
        for j in (i + 1)..n {
            let shared = cands[i]
                .chapters
                .iter()
                .filter(|ch| cands[j].chapters.contains(*ch))
                .count();
            if shared > 0 {
                cooccur[i].push((j, shared));
                cooccur[j].push((i, shared));
            }
        }
    }

    // Order assignment priority: higher co-occurrence degree first, then more mentions, then id.
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a_idx, &b_idx| {
        let deg_a = cooccur[a_idx].len();
        let deg_b = cooccur[b_idx].len();
        deg_b
            .cmp(&deg_a)
            .then_with(|| cands[b_idx].mention_count.cmp(&cands[a_idx].mention_count))
            .then_with(|| cands[a_idx].id.cmp(cands[b_idx].id))
    });

    fn voices_of<'a>(ids: &[&'a str], compatible: &[(&str, &str)], wanted: &str) -> Vec<&'a str> {
        ids.iter()
            .copied()
            .filter(|id| compatible.iter().any(|(v, g)| v == id && *g == wanted))
            .collect()
    }

    let mut assigned: Vec<Option<&str>> = vec![None; n];
    let mut group_usage: HashMap<(&str, &str), usize> = HashMap::new();

    for idx in order {
        let g = cands[idx].gender;
        let (pool_tag, pool): (&str, Vec<&str>) = if matches!(g, "female" | "male") {
            let own = voices_of(&fallback_pool, &compatible, g);
            if !own.is_empty() {
                (g, own)
            } else {
                let own_all = voices_of(&all, &compatible, g);
                if !own_all.is_empty() {
                    (g, own_all)
                } else {
                    ("fallback", fallback_pool.clone())
                }
            }
        } else {
            ("fallback", fallback_pool.clone())
        };

        // Pick voice minimizing weighted chapter co-occurrence conflict with already-assigned
        // neighbors, breaking ties by lowest usage within this voice pool (reproducing the
        // exact normative round-robin rule when no co-occurrence evidence is present), then
        // original library order.
        let best_voice = pool
            .iter()
            .copied()
            .enumerate()
            .min_by_key(|&(pos, vid)| {
                let conflict_weight: usize = cooccur[idx]
                    .iter()
                    .filter(|&&(nbr, _)| assigned[nbr] == Some(vid))
                    .map(|&(_, w)| w)
                    .sum();
                let count = group_usage.get(&(pool_tag, vid)).copied().unwrap_or(0);
                (conflict_weight, count, pos)
            })
            .map(|(_, vid)| vid)
            .unwrap_or(narrator);

        assigned[idx] = Some(best_voice);
        *group_usage.entry((pool_tag, best_voice)).or_insert(0) += 1;
    }

    let assignments: Vec<Value> = cands
        .iter()
        .enumerate()
        .map(|(i, c)| {
            json!({
                "speaker_kind": "candidate",
                "candidate_id": c.id,
                "voice_id": assigned[i].unwrap_or(narrator)
            })
        })
        .collect();

    let doc = artifact_v2(
        "voice_assignment",
        json!({
            "cast_candidates": payload["cast_candidates"],
            "voice_library": payload["voice_library"],
            "assignments": assignments,
            "narrator_voice_id": narrator
        }),
    );
    Ok(vec![store.put_json("whisperbook.voice_assignment", &doc)?])
}

// ---------------------------------------------------------------------------
// Operation 2: voice.prepare (with read_as, pronunciations, style_blend, mastering)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StyleBlendEntry {
    preset_id: String,
    weight: f64,
}

fn parse_and_validate_style_blend(
    voice: &Value,
    engine: &str,
) -> Result<Option<Vec<StyleBlendEntry>>> {
    let Some(raw) = voice.get("style_blend") else {
        return Ok(None);
    };
    let mut entries: Vec<StyleBlendEntry> = serde_json::from_value(raw.clone())
        .map_err(|e| WireError::invalid_input(format!("invalid style_blend: {e}")))?;
    if entries.is_empty() {
        return Err(WireError::invalid_input("style_blend must be non-empty"));
    }
    let mut sum = 0.0_f64;
    for entry in &entries {
        if entry.preset_id.is_empty()
            || !entry.weight.is_finite()
            || entry.weight <= 0.0
            || entry.weight > 1.0
        {
            return Err(WireError::invalid_input(
                "style_blend weights must be finite in (0, 1] with nonempty preset_id",
            ));
        }
        if engine == "supertonic3" {
            let sid: i32 = entry.preset_id.parse().map_err(|_| {
                WireError::unsupported("Supertonic style_blend preset_id must be numeric 0–9")
            })?;
            if !(0..10).contains(&sid) {
                return Err(WireError::unsupported(
                    "Supertonic style_blend preset_id must be numeric 0–9",
                ));
            }
        }
        sum += entry.weight;
    }
    if sum <= 0.0 || !sum.is_finite() {
        return Err(WireError::invalid_input(
            "style_blend weights must sum to a positive finite value",
        ));
    }
    // Canonicalize order by preset_id and normalize weights to sum to 1.0 for cache stability.
    entries.sort_by(|a, b| a.preset_id.cmp(&b.preset_id));
    for e in &mut entries {
        e.weight = (e.weight / sum * 1_000_000.0).round() / 1_000_000.0;
    }
    Ok(Some(entries))
}

fn load_pronunciations(
    store: &Store,
    pron_ref: Option<&Value>,
) -> Result<(Option<ArtifactRef>, Vec<reading::PronunciationEntry>)> {
    let Some(v) = pron_ref else {
        return Ok((None, Vec::new()));
    };
    if v.is_null() {
        return Ok((None, Vec::new()));
    }
    let r = reference(v)?;
    let doc = store.read_json_value(
        &r,
        "whisperbook.pronunciation_intents",
        &[ARTIFACT_SCHEMA_VERSION],
    )?;
    let entries: Vec<reading::PronunciationEntry> = serde_json::from_value(doc["entries"].clone())
        .map_err(|e| {
            WireError::invalid_input(format!("invalid pronunciation_intents entries: {e}"))
        })?;
    for entry in &entries {
        if entry.intent_id.is_empty()
            || entry.written.is_empty()
            || entry.language.is_empty()
            || (entry.spoken.is_none() && entry.ipa.is_none())
        {
            return Err(WireError::invalid_input(
                "pronunciation intent must specify non-empty intent_id, written, language, and spoken or ipa",
            ));
        }
        if entry.scope == reading::PronunciationScope::Anchor && entry.anchor.is_none() {
            return Err(WireError::invalid_input(
                "anchor-scoped pronunciation intent requires anchor",
            ));
        }
    }
    Ok((Some(r), entries))
}

struct PreparedRender {
    render_ref: ArtifactRef,
    map_ref: ArtifactRef,
    render_doc: Value,
    warnings: Vec<QualityObservation>,
}

fn prepare_inner(
    store: &Store,
    script_ref_val: &Value,
    utterance_id: &str,
    pronunciations_override: Option<&Value>,
    mastering_override: Option<&MasteringOptions>,
    profile: &ExecutionProfile,
    features: &[String],
) -> Result<PreparedRender> {
    let script = read_typed(store, script_ref_val, "script")?;
    let mut ids = HashSet::new();
    for u in a(&script, "utterances")? {
        let cid = s(u, "utterance_id")?;
        if cid.is_empty() || !ids.insert(cid) {
            return Err(WireError::invalid_input(
                "script utterance_ids must be nonempty and unique",
            ));
        }
    }
    let u = a(&script, "utterances")?
        .iter()
        .find(|u| u["utterance_id"] == utterance_id)
        .ok_or_else(|| WireError::invalid_input("utterance_id is absent from frozen script"))?;

    let text = s(u, "text")?;
    if !text.chars().any(char::is_alphanumeric) || text.len() > DEFAULT_MAX_TEXT_BYTES {
        return Err(WireError::resource_exhausted(
            "empty, non-alphanumeric, or oversized utterance",
        ));
    }

    let btext = block_text(store, &script["reading_book"], s(u, "block_id")?)?;
    let start = u["range"]["start"]
        .as_u64()
        .ok_or_else(|| WireError::invalid_input("missing range.start"))? as usize;
    let end = u["range"]["end"]
        .as_u64()
        .ok_or_else(|| WireError::invalid_input("missing range.end"))? as usize;
    if start > end || btext.get(start..end) != Some(text) {
        return Err(WireError::invalid_input(
            "utterance text differs from its UTF-8 reading range",
        ));
    }

    let assignment = read_typed(store, &script["voice_assignment"], "voice_assignment")?;
    let lib = read_typed(store, &assignment["voice_library"], "voice_library")?;
    let voice = a(&lib, "voices")?
        .iter()
        .find(|v| v["voice_id"] == u["voice_id"])
        .ok_or_else(|| WireError::unsupported("voice missing from immutable voice_library"))?;

    let eng = engine_for_profile(profile)?;
    if s(voice, "engine_id")? != eng {
        return Err(WireError::unsupported(
            "voice engine_id does not match execution profile",
        ));
    }

    // Utterance `read_as` overrides utterance `language` (no silent fallback!).
    let utterance_lang = u
        .get("read_as")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(s(u, "language")?);
    let voice_lang = s(voice, "language")?;
    let effective_lang = utterance_lang;
    let supported = engine_languages(eng);
    if !language_listed(supported, effective_lang)
        && !effective_lang
            .split('-')
            .next()
            .is_some_and(|p| language_listed(supported, p))
    {
        return Err(WireError::unsupported(format!(
            "engine {eng} does not support language '{effective_lang}'"
        )));
    }
    // Check voice primary language matches effective language for single-language voices.
    let v_primary = voice_lang.split('-').next().unwrap_or(voice_lang);
    let u_primary = effective_lang.split('-').next().unwrap_or(effective_lang);
    if eng == "piper-vits" && (!effective_lang.eq_ignore_ascii_case("fr") || v_primary != "fr") {
        return Err(WireError::unsupported(
            "Piper profile supports exact fr language tag only",
        ));
    }
    if eng == "supertonic3" && !language_listed(&["en", "fr"], effective_lang) {
        return Err(WireError::unsupported(
            "Supertonic supports exact en/fr language tags",
        ));
    }
    #[cfg(feature = "phonon")]
    if eng == "phonon"
        && !language_listed(
            phonon::languages_for_profile(&profile.profile_id),
            effective_lang,
        )
    {
        return Err(WireError::unsupported(format!(
            "Phonon profile {} does not support language '{effective_lang}'",
            profile.profile_id
        )));
    }
    if eng != "supertonic3" && eng != "diagnostic" && !v_primary.eq_ignore_ascii_case(u_primary) {
        return Err(WireError::unsupported(format!(
            "voice language '{voice_lang}' does not match utterance language '{effective_lang}'"
        )));
    }

    if s(voice, "license")?.is_empty() {
        return Err(WireError::invalid_input(
            "voice license provenance required",
        ));
    }

    let model_assets = a(voice, "model_assets")?
        .iter()
        .map(reference)
        .collect::<Result<Vec<_>>>()?;
    if model_assets != profile.model_assets {
        return Err(WireError::conflict(
            "voice model_assets must match execution_profile model_assets",
        ));
    }

    let style_blend = parse_and_validate_style_blend(voice, eng)?;
    let parsed = parse_settings(profile)?;
    let hash = profile_hash(store, profile)?;

    if eng == "supertonic3" {
        supertonic::validate_assets(profile)?;
        if !supertonic::pack()["preset_ids"]
            .as_array()
            .unwrap()
            .contains(&voice["preset_id"])
        {
            return Err(WireError::unsupported(
                "Supertonic preset_id must be numeric string 0–9",
            ));
        }
        if text.len() > 4096 || text.contains('\0') {
            return Err(WireError::resource_exhausted(
                "Supertonic utterance limited to 4096 UTF-8 bytes without NUL",
            ));
        }
    }
    #[cfg(feature = "phonon")]
    if eng == "phonon" {
        phonon::validate_assets(profile)?;
        let preset = voice["preset_id"]
            .as_str()
            .ok_or_else(|| WireError::invalid_input("voice preset_id must be string"))?;
        phonon::validate_preset(profile, preset)?;
        if text.len() > 4096 || text.contains('\0') {
            return Err(WireError::resource_exhausted(
                "Phonon utterance limited to 4096 UTF-8 bytes without NUL",
            ));
        }
    }
    #[cfg(feature = "piper")]
    if eng == "piper-vits" {
        piper::validate_assets(profile)?;
        if !piper::pack()["voices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["preset_id"] == voice["preset_id"])
        {
            return Err(WireError::unsupported("Piper requires preset siwis or tom"));
        }
        if text.len() > 4096 || text.contains('\0') {
            return Err(WireError::resource_exhausted(
                "Piper utterance limited to 4096 UTF-8 bytes without NUL",
            ));
        }
    }
    if eng == "external-native" {
        let cfg = external_config(store)?;
        if !a(&cfg, "languages")?.contains(&json!(effective_lang))
            || !a(&cfg, "preset_ids")?.contains(&voice["preset_id"])
        {
            return Err(WireError::unsupported(
                "external-native profile does not support this language/preset",
            ));
        }
        let expected: BTreeSet<_> = a(&cfg, "model_sha256")?
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let actual: BTreeSet<_> = model_assets.iter().map(|r| r.sha256.clone()).collect();
        if expected != actual {
            return Err(WireError::conflict(
                "registered external-native model digests mismatch",
            ));
        }
    }

    let pron_source = pronunciations_override.or_else(|| script.get("pronunciations"));
    let (pron_ref, pron_entries) = load_pronunciations(store, pron_source)?;

    let (engine_text, segments, realization_version, mut warnings) =
        if parsed.text_normalization.is_some() || !pron_entries.is_empty() {
            let norm = reading::normalize(text, effective_lang, start, eng, &pron_entries)?;
            (
                norm.text,
                norm.segments,
                reading::PROFILE.to_string(),
                norm.warnings,
            )
        } else {
            let (out, segs) = reading::normalize_typography(text, eng, start)?;
            (out, segs, format!("{eng}-typography-v2"), Vec::new())
        };

    if let Some(blend) = &style_blend {
        if blend.len() > 1 {
            warnings.push(QualityObservation {
                code: "style_blend_projected".into(),
                severity: QualitySeverity::Info,
                message: format!(
                    "Voice '{}' defines a {}-way style_blend; recorded in synthesis identity.",
                    s(voice, "voice_id")?,
                    blend.len()
                ),
            });
        }
    }

    let map_doc = artifact_v2(
        "realized_text_map",
        json!({
            "script": script_ref_val,
            "utterance_id": utterance_id,
            "engine_text": engine_text,
            "segments": segments,
            "realization_version": realization_version
        }),
    );
    let map_ref = store.put_json("whisperbook.realized_text_map", &map_doc)?;

    let mut resolved = profile.semantic_settings.clone();
    resolved.remove("variant_id");
    resolved.remove("mastering");
    resolved.remove("timing_granularity");
    resolved.insert("sample_rate".into(), json!(parsed.sample_rate));
    resolved.insert(
        "voice_binding_version".into(),
        json!(parsed.voice_binding_version),
    );
    resolved.insert("encoding".into(), json!(parsed.encoding));
    resolved.insert("engine_state_sha256".into(), json!(hash));
    resolved.insert("profile_hash".into(), json!(hash));
    if let Some(blend) = &style_blend {
        resolved.insert("style_blend".into(), json!(blend));
    }

    if eng == "supertonic3" {
        let opts = supertonic::options(profile)?;
        resolved.entry("num_steps").or_insert(json!(opts.steps));
        resolved.entry("speed").or_insert(json!(1.0));
        resolved.entry("seed").or_insert(json!(opts.seed));
    } else if eng == "phonon" {
        #[cfg(feature = "phonon")]
        {
            let opts = phonon::options(profile)?;
            resolved
                .entry("temperature")
                .or_insert(json!(f64::from(opts.temperature)));
            resolved.entry("seed").or_insert(json!(opts.seed));
        }
    } else if eng == "piper-vits" {
        #[cfg(feature = "piper")]
        {
            resolved.entry("speed").or_insert(json!(1.0));
            resolved
                .entry("output_resampler")
                .or_insert(json!(piper::RESAMPLER));
        }
    } else {
        resolved.insert("rate_wpm".into(), json!(parsed.rate_wpm));
    }

    let effective_mastering = mastering_override.cloned().or(parsed.mastering);
    if let Some(m) = &effective_mastering {
        validate_mastering(m)?;
    }

    let mut render = artifact_v2(
        "render_request",
        json!({
            "script": script_ref_val,
            "realized_text_map": map_ref,
            "utterance_id": utterance_id,
            "engine_text": engine_text,
            "voice_id": u["voice_id"],
            "engine_id": eng,
            "preset_id": voice["preset_id"],
            "language": effective_lang,
            "model_assets": model_assets,
            "semantic_settings": resolved,
            "variant_id": parsed.variant_id
        }),
    );
    if let Some(pr) = pron_ref {
        render["pronunciations"] = json!(pr);
    }
    if let Some(m) = &effective_mastering {
        render["mastering"] = json!(m);
    }

    let ident = synthesis_identity(&render, profile, features)?;
    let key = whisperbook_wire::synthesis_key(&ident)?;
    render["semantic_settings"]["effective_key"] = json!(key);

    let render_ref = store.put_json("whisperbook.render_request", &render)?;
    Ok(PreparedRender {
        render_ref,
        map_ref,
        render_doc: render,
        warnings,
    })
}

fn prepare(
    store: &Store,
    payload: &Value,
    profile: &ExecutionProfile,
    features: &[String],
) -> Result<(Vec<ArtifactRef>, Vec<QualityObservation>)> {
    shape_required_optional(payload, &["script", "utterance_id"], &[])?;
    let prep = prepare_inner(
        store,
        &payload["script"],
        s(payload, "utterance_id")?,
        None,
        None,
        profile,
        features,
    )?;
    Ok((vec![prep.render_ref, prep.map_ref], prep.warnings))
}

// ---------------------------------------------------------------------------
// Audio quality measurements & speed-scaled duration screen
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct AudioMeasurements {
    pub sample_frames: usize,
    pub duration_seconds: f64,
    pub peak: f64,
    pub rms: f64,
    pub loudness_lufs: f64,
    pub silence_fraction: f64,
    pub clipping_fraction: f64,
}

pub fn measure_audio(pcm: &[i16], rate: u32) -> Result<AudioMeasurements> {
    if pcm.is_empty() || !(8000..=48000).contains(&rate) {
        return Err(WireError::invalid_input(
            "expected nonempty PCM at 8000–48000 Hz",
        ));
    }
    let mut peak = 0_i32;
    let mut squares = 0.0_f64;
    let mut silence = 0_usize;
    let mut clipping = 0_usize;
    for &sample in pcm {
        let magnitude = i32::from(sample).abs();
        peak = peak.max(magnitude);
        squares += (f64::from(sample) / 32768.0).powi(2);
        silence += usize::from(magnitude <= 32);
        clipping += usize::from(magnitude >= 32760);
    }
    let n = pcm.len() as f64;
    Ok(AudioMeasurements {
        sample_frames: pcm.len(),
        duration_seconds: n / f64::from(rate),
        peak: f64::from(peak) / 32768.0,
        rms: (squares / n).sqrt(),
        loudness_lufs: mastering::measure_lufs(pcm, rate),
        silence_fraction: silence as f64 / n,
        clipping_fraction: clipping as f64 / n,
    })
}

fn speech_guard(pcm: &[i16], rate: u32) -> Result<()> {
    let measured = measure_audio(pcm, rate)?;
    if measured.duration_seconds < 0.05 || measured.peak <= 3.0 / 32768.0 {
        return Err(WireError::unavailable(format!(
            "speech output is under 50ms or near digital silence: {}",
            serde_json::to_string(&measured)?
        ))
        .with_retryable(true));
    }
    Ok(())
}

const DURATION_SLOW_CHARS_PER_SECOND: f64 = 7.0;
const DURATION_FAST_CHARS_PER_SECOND: f64 = 28.0;
const DURATION_ALLOWANCE_SECONDS: f64 = 1.0;
const NORMAL_RATE_WPM: f64 = 175.0;

/// Speed-scaled per-take duration screen (rescaled to 1.0x so fast/slow takes aren't false-flagged).
fn duration_screen(chars: usize, seconds: f64, speed_factor: f64) -> Option<&'static str> {
    if chars == 0 {
        return None;
    }
    let scaled = seconds * speed_factor;
    let chars = chars as f64;
    if scaled > chars / DURATION_SLOW_CHARS_PER_SECOND + DURATION_ALLOWANCE_SECONDS {
        Some("too long")
    } else if scaled > 0.0 && chars / scaled > DURATION_FAST_CHARS_PER_SECOND {
        Some("too short")
    } else {
        None
    }
}

fn render_speed_factor(render: &Value) -> Option<f64> {
    let settings = &render["semantic_settings"];
    settings["speed"]
        .as_f64()
        .or_else(|| settings["rate_wpm"].as_f64().map(|w| w / NORMAL_RATE_WPM))
        .filter(|f| f.is_finite() && *f > 0.0)
}

fn audio_observations(
    pcm: &[i16],
    rate: u32,
    text: &str,
    speed_factor: Option<f64>,
) -> Result<Vec<QualityObservation>> {
    let m = measure_audio(pcm, rate)?;
    let mut obs = vec![QualityObservation {
        code: "audio_signal_measurements".into(),
        severity: QualitySeverity::Info,
        message: format!(
            "Exact PCM measurements (silence |sample| <= 32; near-full-scale |sample| >= 32760): {}.",
            serde_json::to_string(&m)?
        ),
    }];
    if m.silence_fraction > 0.98 {
        obs.push(QualityObservation {
            code: "mostly_silent_audio".into(),
            severity: QualitySeverity::Warning,
            message:
                "More than 98% of PCM samples are near silence; review the take before export."
                    .into(),
        });
    }
    if m.clipping_fraction > 0.01 {
        obs.push(QualityObservation {
            code: "near_full_scale_audio".into(),
            severity: QualitySeverity::Warning,
            message:
                "More than 1% of PCM samples are near full scale; review the take for clipping."
                    .into(),
        });
    }
    if !text.is_empty() {
        if let Some(finding) =
            speed_factor.and_then(|f| duration_screen(text.chars().count(), m.duration_seconds, f))
        {
            obs.push(QualityObservation {
                code: "implausible_duration".into(),
                severity: QualitySeverity::Warning,
                message: format!(
                    "Speech duration is {finding} for {} characters at speed factor {:.2}x; review the take.",
                    text.chars().count(),
                    speed_factor.unwrap_or(1.0)
                ),
            });
        }
    }
    Ok(obs)
}

// ---------------------------------------------------------------------------
// Core PCM Synthesis Engine Dispatch
// ---------------------------------------------------------------------------

fn wait_engine(
    child: &mut std::process::Child,
    output: &Path,
    cancel: &CancellationToken,
) -> Result<()> {
    let started = std::time::Instant::now();
    loop {
        let check = cancel.check().and_then(|_| {
            if started.elapsed().as_millis() > u128::from(DEFAULT_MAX_ENGINE_MS) {
                Err(WireError::resource_exhausted(
                    "native engine deadline exceeded",
                ))
            } else if fs::metadata(output)
                .map(|m| m.len() > DEFAULT_MAX_TAKE_FRAMES as u64 * 2 + 65536)
                .unwrap_or(false)
            {
                Err(WireError::resource_exhausted(
                    "native engine output limit exceeded",
                ))
            } else {
                Ok(())
            }
        });
        if let Err(e) = check {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        if let Some(status) = child.try_wait()? {
            if status.success() {
                return Ok(());
            }
            return Err(WireError::unavailable("native speech engine failed"));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn diagnostic_pcm(
    rate: u32,
    speed: f64,
    preset_id: &str,
    style_blend: Option<&[StyleBlendEntry]>,
) -> Vec<i16> {
    let base_frames = ((f64::from(rate) * 0.25) / speed.clamp(0.5, 3.0)).round() as usize;
    let frames = base_frames.max((rate as usize / 20).max(1));
    let preset_freq = |pid: &str| -> f64 {
        let h: u32 = pid.bytes().fold(0u32, |acc, b| {
            acc.wrapping_mul(31).wrapping_add(u32::from(b))
        });
        330.0 + f64::from(h % 220)
    };
    if let Some(blend) = style_blend {
        if !blend.is_empty() {
            let freqs: Vec<(f64, f64)> = blend
                .iter()
                .map(|e| (preset_freq(&e.preset_id), e.weight))
                .collect();
            return (0..frames)
                .map(|i| {
                    let t = i as f64 * std::f64::consts::TAU / f64::from(rate);
                    let sum: f64 = freqs.iter().map(|(f, w)| (t * f).sin() * w).sum();
                    (sum * 3500.0).round().clamp(-32767.0, 32767.0) as i16
                })
                .collect();
        }
    }
    let freq = preset_freq(preset_id);
    (0..frames)
        .map(|i| {
            ((i as f64 * freq * std::f64::consts::TAU / f64::from(rate)).sin() * 3500.0).round()
                as i16
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn synth_raw_pcm(
    store: &Store,
    preset_id: &str,
    language: &str,
    engine_text: &str,
    model_assets: &[ArtifactRef],
    style_blend: Option<&[StyleBlendEntry]>,
    speed_override: Option<f64>,
    profile: &ExecutionProfile,
    cancel: &CancellationToken,
) -> Result<(Vec<i16>, u32)> {
    let parsed = parse_settings(profile)?;
    let eng = engine_for_profile(profile)?;
    if engine_text.len() > DEFAULT_MAX_TEXT_BYTES {
        return Err(WireError::resource_exhausted("text limit exceeded"));
    }
    cancel.check()?;

    // Select highest-weight preset when style_blend is active on sherpa engines.
    let active_preset = style_blend
        .and_then(|entries| {
            entries
                .iter()
                .max_by(|a, b| a.weight.total_cmp(&b.weight))
                .map(|e| e.preset_id.as_str())
        })
        .unwrap_or(preset_id);

    let rate = parsed.sample_rate;
    let pcm = match eng {
        "supertonic3" => supertonic::synthesize(
            store,
            active_preset,
            language,
            engine_text,
            profile,
            speed_override.map(|s| s as f32),
            cancel,
        )?,
        #[cfg(feature = "phonon")]
        "phonon" => phonon::synthesize(
            store,
            active_preset,
            language,
            engine_text,
            profile,
            speed_override.map(|s| s as f32),
            cancel,
        )?,
        #[cfg(feature = "piper")]
        "piper-vits" => piper::synthesize(
            store,
            active_preset,
            language,
            engine_text,
            profile,
            speed_override.map(|s| s as f32),
            cancel,
        )?,
        "diagnostic" => {
            let sp = speed_override.unwrap_or(f64::from(parsed.rate_wpm) / NORMAL_RATE_WPM);
            diagnostic_pcm(rate, sp, active_preset, style_blend)
        }
        "system-say" => {
            if engine_text.contains("[[") {
                return Err(WireError::unsupported(
                    "system speech control markup is not accepted as semantic text",
                ));
            }
            let dir = tempfile::tempdir()?;
            let input = dir.path().join("text.txt");
            let output = dir.path().join("speech.wav");
            fs::write(&input, engine_text)?;
            let diagnostics = fs::File::create(dir.path().join("stderr.txt"))?;
            let wpm = speed_override
                .map(|s| (NORMAL_RATE_WPM * s).round().clamp(80.0, 525.0) as u32)
                .unwrap_or(parsed.rate_wpm);
            let mut child = Command::new("/usr/bin/say")
                .args([
                    "-v",
                    active_preset,
                    "-r",
                    &wpm.to_string(),
                    "--file-format=WAVE",
                    &format!("--data-format=LEI16@{rate}"),
                    "-f",
                ])
                .arg(&input)
                .arg("-o")
                .arg(&output)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::from(diagnostics))
                .spawn()?;
            wait_engine(&mut child, &output, cancel)?;
            let (pcm, got_rate) = codec::decode_wav(&fs::read(output)?)?;
            if got_rate != rate {
                return Err(WireError::unavailable(
                    "system-say returned unexpected sample rate",
                ));
            }
            pcm
        }
        "external-native" => {
            let cfg = external_config(store)?;
            let mut command = Command::new(s(&cfg, "executable")?);
            for arg in a(&cfg, "args")? {
                command.arg(arg.as_str().unwrap());
            }
            let temp = tempfile::tempdir()?;
            let output = fs::File::create(temp.path().join("output.wav"))?;
            let diagnostics = fs::File::create(temp.path().join("stderr.txt"))?;
            let asset_paths = model_assets
                .iter()
                .map(|r| {
                    let path = store.verify_binary_stream(r)?;
                    Ok(json!({ "sha256": r.sha256, "path": path }))
                })
                .collect::<Result<Vec<_>>>()?;
            let wpm = speed_override
                .map(|s| (NORMAL_RATE_WPM * s).round().clamp(80.0, 525.0) as u32)
                .unwrap_or(parsed.rate_wpm);
            let req = json!({
                "protocol": "whisperbook-native-speech-v2",
                "text": engine_text,
                "language": language,
                "preset_id": active_preset,
                "sample_rate": rate,
                "rate_wpm": wpm,
                "model_assets": asset_paths
            });
            let request_path = temp.path().join("request.json");
            fs::write(&request_path, canonical(&req)?)?;
            let mut child = command
                .stdin(Stdio::from(fs::File::open(request_path)?))
                .stdout(Stdio::from(output))
                .stderr(Stdio::from(diagnostics))
                .spawn()?;
            wait_engine(&mut child, &temp.path().join("output.wav"), cancel)?;
            let bytes = fs::read(temp.path().join("output.wav"))?;
            let (pcm, got_rate) = codec::decode_wav(&bytes)?;
            if got_rate != rate {
                return Err(WireError::unavailable(
                    "external-native returned unexpected sample rate",
                ));
            }
            pcm
        }
        "android-system-tts" => {
            return Err(WireError::unsupported(
                "Android host performs native TextToSpeech synthesis in its isolated worker",
            ));
        }
        _ => unreachable!(),
    };
    if pcm.len() > DEFAULT_MAX_TAKE_FRAMES {
        return Err(WireError::resource_exhausted("audio frame limit exceeded"));
    }
    cancel.check()?;
    Ok((pcm, rate))
}

struct EncodedTakeAudio {
    audio_ref: ArtifactRef,
    pcm_final: Vec<i16>,
    sample_rate: u32,
    sample_frames: usize,
    encoding: String,
    pre_skip_frames: Option<u16>,
    loudness_lufs: f64,
}

fn master_and_encode_take(
    store: &Store,
    raw_pcm: &[i16],
    raw_rate: u32,
    engine_id: &str,
    engine_text: &str,
    mastering_opts: Option<&MasteringOptions>,
    encoding: &str,
) -> Result<EncodedTakeAudio> {
    let preserve_tail =
        if matches!(engine_id, "supertonic3" | "phonon") && ends_sentence(engine_text) {
            Some(u64::from(supertonic::SENTENCE_END_PAUSE_MS))
        } else {
            None
        };

    let (mastered_pcm, lufs) = if let Some(opts) = mastering_opts {
        mastering::master_pcm(raw_pcm, raw_rate, opts, preserve_tail)
    } else if engine_id != "diagnostic" {
        let def = mastering::default_speech_mastering();
        mastering::master_pcm(raw_pcm, raw_rate, &def, preserve_tail)
    } else {
        let lufs = mastering::measure_lufs(raw_pcm, raw_rate);
        (raw_pcm.to_vec(), lufs)
    };

    match encoding {
        "opus" => {
            let encoded = codec::encode_ogg_opus(&mastered_pcm, raw_rate)?;
            let audio_ref = store.put_bytes(
                "whisperbook.audio_bytes",
                ARTIFACT_SCHEMA_VERSION,
                "audio/ogg",
                &encoded.bytes,
            )?;
            let pcm_48k =
                codec::resample_mono_i16(&mastered_pcm, raw_rate, codec::OPUS_SAMPLE_RATE);
            Ok(EncodedTakeAudio {
                audio_ref,
                pcm_final: pcm_48k,
                sample_rate: encoded.sample_rate,
                sample_frames: encoded.sample_frames,
                encoding: "opus".into(),
                pre_skip_frames: Some(encoded.pre_skip_frames),
                loudness_lufs: lufs,
            })
        }
        "wav" => {
            let wav_bytes = codec::encode_wav(&mastered_pcm, raw_rate)?;
            let audio_ref = store.put_bytes(
                "whisperbook.audio_bytes",
                ARTIFACT_SCHEMA_VERSION,
                "audio/wav",
                &wav_bytes,
            )?;
            let sample_frames = mastered_pcm.len();
            Ok(EncodedTakeAudio {
                audio_ref,
                pcm_final: mastered_pcm,
                sample_rate: raw_rate,
                sample_frames,
                encoding: "wav".into(),
                pre_skip_frames: None,
                loudness_lufs: lufs,
            })
        }
        other => Err(WireError::unsupported(format!(
            "unsupported take encoding: {other}"
        ))),
    }
}

fn synth_take_from_render(
    store: &Store,
    render_ref: &ArtifactRef,
    render: &Value,
    profile: &ExecutionProfile,
    include_inline_timing: bool,
    cancel: &CancellationToken,
) -> Result<(
    ArtifactRef,
    ArtifactRef,
    Option<ArtifactRef>,
    Vec<QualityObservation>,
)> {
    let parsed = parse_settings(profile)?;
    let eng = engine_for_profile(profile)?;
    if render["engine_id"] != eng
        || render["semantic_settings"]["sample_rate"] != parsed.sample_rate
        || (!matches!(eng, "supertonic3" | "piper-vits" | "phonon")
            && render["semantic_settings"]["rate_wpm"] != parsed.rate_wpm)
        || render["semantic_settings"]["voice_binding_version"] != parsed.voice_binding_version
        || render["semantic_settings"]["profile_hash"] != profile_hash(store, profile)?
    {
        return Err(WireError::conflict(
            "render_request profile differs from current execution_profile",
        ));
    }

    let model_assets = a(render, "model_assets")?
        .iter()
        .map(reference)
        .collect::<Result<Vec<_>>>()?;
    let style_blend: Option<Vec<StyleBlendEntry>> = render["semantic_settings"]
        .get("style_blend")
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()
        .map_err(|e| WireError::invalid_input(format!("invalid style_blend: {e}")))?;
    let mastering_opts: Option<MasteringOptions> = render
        .get("mastering")
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()
        .map_err(|e| WireError::invalid_input(format!("invalid mastering options: {e}")))?;

    let engine_text = s(render, "engine_text")?;
    let (raw_pcm, raw_rate) = synth_raw_pcm(
        store,
        s(render, "preset_id")?,
        s(render, "language")?,
        engine_text,
        &model_assets,
        style_blend.as_deref(),
        None,
        profile,
        cancel,
    )?;

    if eng != "diagnostic" {
        speech_guard(&raw_pcm, raw_rate)?;
    }

    let encoding = render["semantic_settings"]["encoding"]
        .as_str()
        .unwrap_or(&parsed.encoding);
    let encoded = master_and_encode_take(
        store,
        &raw_pcm,
        raw_rate,
        eng,
        engine_text,
        mastering_opts.as_ref(),
        encoding,
    )?;

    let mut observations = if eng == "diagnostic" {
        audio_observations(&encoded.pcm_final, encoded.sample_rate, "", None)?
    } else {
        audio_observations(
            &encoded.pcm_final,
            encoded.sample_rate,
            engine_text,
            render_speed_factor(render),
        )?
    };

    let computed_timing = if include_inline_timing {
        Some(compute_timing(
            engine_text,
            &encoded.pcm_final,
            encoded.sample_rate,
            &parsed.timing_granularity,
        ))
    } else {
        None
    };

    let mut take_doc = artifact_v2(
        "take",
        json!({
            "render_request": render_ref,
            "audio": encoded.audio_ref,
            "take_id": uuid::Uuid::new_v4().to_string(),
            "sample_rate": encoded.sample_rate,
            "channels": 1,
            "sample_frames": encoded.sample_frames,
            "encoding": encoded.encoding,
            "loudness_lufs": (encoded.loudness_lufs * 1000.0).round() / 1000.0,
            "variant_id": render["variant_id"]
        }),
    );
    if let Some(pre_skip) = encoded.pre_skip_frames {
        take_doc["pre_skip_frames"] = json!(pre_skip);
    }
    if let Some(t) = &computed_timing {
        take_doc["inline_timing"] = json!({
            "method": t.method,
            "confidence": t.confidence,
            "granularity": t.granularity,
            "intervals": t.intervals
        });
    }
    let take_ref = store.put_json("whisperbook.take", &take_doc)?;

    let timing_ref = if let Some(t) = computed_timing {
        let timing_doc = artifact_v2(
            "timing",
            json!({
                "take": take_ref,
                "audio": encoded.audio_ref,
                "render_request": render_ref,
                "sample_rate": encoded.sample_rate,
                "method": t.method,
                "confidence": t.confidence,
                "granularity": t.granularity,
                "intervals": t.intervals
            }),
        );
        observations.push(QualityObservation {
            code: "coarse_boundary".into(),
            severity: QualitySeverity::Warning,
            message: "Timing intervals are utterance/proportional estimates, not observed forced alignment.".into(),
        });
        Some(store.put_json("whisperbook.timing", &timing_doc)?)
    } else {
        None
    };

    Ok((take_ref, encoded.audio_ref, timing_ref, observations))
}

// ---------------------------------------------------------------------------
// Operation 3: voice.synthesize
// ---------------------------------------------------------------------------

fn synthesize(
    store: &Store,
    payload: &Value,
    profile: &ExecutionProfile,
    features: &[String],
    cancel: &CancellationToken,
) -> Result<(Vec<ArtifactRef>, Vec<QualityObservation>)> {
    shape_required_optional(payload, &["render_request"], &[])?;
    let render_ref = reference(&payload["render_request"])?;
    let render = read_typed(store, &payload["render_request"], "render_request")?;
    let mastering_opt: Option<MasteringOptions> = render
        .get("mastering")
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()
        .map_err(|e| WireError::invalid_input(format!("invalid mastering options: {e}")))?;

    let expected = prepare_inner(
        store,
        &render["script"],
        s(&render, "utterance_id")?,
        render.get("pronunciations"),
        mastering_opt.as_ref(),
        profile,
        features,
    )?;
    if render_ref != expected.render_ref {
        return Err(WireError::invalid_input(
            "render_request does not match frozen script, voice_library, and current intended normalization",
        ));
    }

    let (take_ref, audio_ref, _, mut obs) =
        synth_take_from_render(store, &render_ref, &render, profile, false, cancel)?;
    let mut all_obs = expected.warnings;
    all_obs.append(&mut obs);
    Ok((vec![take_ref, audio_ref], all_obs))
}

// ---------------------------------------------------------------------------
// Operation 4: voice.timing (supports both Opus & WAV, sentence & word granularity)
// ---------------------------------------------------------------------------

const TERMINATORS: [char; 4] = ['.', '!', '?', '…'];
const CLOSERS: [char; 8] = ['"', '\'', '»', '”', '’', ')', ']', '}'];
const OPENERS: [char; 10] = ['"', '\'', '«', '“', '‘', '(', '[', '{', '—', '–'];

fn closing_quotes(text: &str) -> HashSet<usize> {
    let mut open = vec![];
    let mut closing = HashSet::new();
    for (offset, c) in text.char_indices() {
        if matches!(c, '\'' | '’') {
            let before = text[..offset].chars().next_back();
            let after = text[offset + c.len_utf8()..].chars().next();
            if before.is_some_and(char::is_alphanumeric) && after.is_some_and(char::is_alphanumeric)
            {
                continue;
            }
        }
        if open.last() == Some(&c) {
            open.pop();
            closing.insert(offset);
            continue;
        }
        open.push(match c {
            '“' => '”',
            '«' => '»',
            '"' => '"',
            '‘' => '’',
            '\'' => '\'',
            _ => continue,
        });
    }
    closing
}

fn title_abbreviation(before: &str) -> bool {
    let word = before
        .split_whitespace()
        .next_back()
        .unwrap_or("")
        .trim_start_matches(|c: char| !c.is_alphabetic())
        .to_lowercase();
    matches!(
        word.as_str(),
        "mr" | "mrs" | "ms" | "dr" | "mme" | "mlle" | "m" | "prof" | "st" | "etc"
    )
}

fn sentence_cuts(text: &str) -> Vec<usize> {
    let closing = closing_quotes(text);
    let chars: Vec<_> = text.char_indices().collect();
    let mut cuts = vec![];
    let mut i = 0;
    while i < chars.len() {
        let (offset, c) = chars[i];
        i += 1;
        if !TERMINATORS.contains(&c) || (c == '.' && title_abbreviation(&text[..offset])) {
            continue;
        }
        while i < chars.len()
            && (TERMINATORS.contains(&chars[i].1) || closing.contains(&chars[i].0))
        {
            i += 1;
        }
        if i < chars.len() && !chars[i].1.is_whitespace() {
            continue;
        }
        let mut next = i;
        while next < chars.len()
            && (chars[next].1.is_whitespace()
                || CLOSERS.contains(&chars[next].1)
                || OPENERS.contains(&chars[next].1))
        {
            next += 1;
        }
        match chars.get(next) {
            None => break,
            Some((_, first)) if first.is_lowercase() => i = next,
            Some(_) => {
                let start = (i..chars.len())
                    .find(|&k| !chars[k].1.is_whitespace())
                    .map_or(text.len(), |k| chars[k].0);
                cuts.push(start);
                i = next;
            }
        }
    }
    cuts
}

pub(crate) fn ends_sentence(text: &str) -> bool {
    text.trim_end_matches(|c: char| c.is_whitespace() || CLOSERS.contains(&c))
        .ends_with(TERMINATORS)
}

fn passage_intervals(text: &str, cuts: &[usize], speech: u64, frames: u64) -> Vec<TimingInterval> {
    let total = text.chars().count().max(1) as u128;
    let frame_at =
        |byte: usize| (u128::from(speech) * text[..byte].chars().count() as u128 / total) as u64;
    let starts = std::iter::once(0).chain(cuts.iter().copied());
    let ends = cuts.iter().copied().chain(std::iter::once(text.len()));
    starts
        .zip(ends)
        .map(|(start, end)| {
            let end_frame = if end == text.len() {
                frames
            } else {
                frame_at(end)
            };
            TimingInterval {
                text_range: ByteRange {
                    start: start as u64,
                    end: end as u64,
                },
                start_frame: frame_at(start),
                end_frame,
            }
        })
        .collect()
}

fn word_intervals(text: &str, speech: u64, frames: u64) -> Vec<TimingInterval> {
    let mut words: Vec<(usize, usize)> = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, ch) in text.char_indices() {
        if ch.is_whitespace() {
            if let Some(s) = start.take() {
                words.push((s, idx));
            }
        } else if start.is_none() {
            start = Some(idx);
        }
    }
    if let Some(s) = start {
        words.push((s, text.len()));
    }
    if words.is_empty() {
        return vec![TimingInterval {
            text_range: ByteRange {
                start: 0,
                end: text.len() as u64,
            },
            start_frame: 0,
            end_frame: frames,
        }];
    }
    let total_weight: u128 = words
        .iter()
        .map(|&(s, e)| text[s..e].chars().count().max(1) as u128)
        .sum::<u128>()
        .max(1);
    let mut acc = 0u128;
    let mut out = Vec::with_capacity(words.len());
    let last_idx = words.len() - 1;
    for (i, (ws, we)) in words.into_iter().enumerate() {
        let sf = (u128::from(speech) * acc / total_weight) as u64;
        acc += text[ws..we].chars().count().max(1) as u128;
        let ef = if i == last_idx {
            frames
        } else {
            (u128::from(speech) * acc / total_weight) as u64
        };
        out.push(TimingInterval {
            text_range: ByteRange {
                start: ws as u64,
                end: we as u64,
            },
            start_frame: sf,
            end_frame: ef.max(sf),
        });
    }
    out
}

struct ComputedTiming {
    method: &'static str,
    confidence: f64,
    granularity: &'static str,
    intervals: Vec<TimingInterval>,
}

fn compute_timing(text: &str, pcm: &[i16], rate: u32, granularity: &str) -> ComputedTiming {
    let frames = pcm.len() as u64;
    let speech = supertonic::speech_end(pcm, rate) as u64;
    if granularity == "word" {
        return ComputedTiming {
            method: "word-share-estimate",
            confidence: 0.0,
            granularity: "word",
            intervals: word_intervals(text, speech, frames),
        };
    }
    let cuts = sentence_cuts(text);
    if !cuts.is_empty() {
        ComputedTiming {
            method: "sentence-share-estimate",
            confidence: 0.0,
            granularity: "sentence",
            intervals: passage_intervals(text, &cuts, speech, frames),
        }
    } else {
        ComputedTiming {
            method: "utterance-boundary",
            confidence: 0.0,
            granularity: "sentence",
            intervals: vec![TimingInterval {
                text_range: ByteRange {
                    start: 0,
                    end: text.len() as u64,
                },
                start_frame: 0,
                end_frame: frames,
            }],
        }
    }
}

fn decode_validated_take(
    store: &Store,
    take_ref_val: &Value,
    render_ref_val: &Value,
) -> Result<(std::sync::Arc<Value>, Vec<i16>, u32)> {
    let take = read_typed(store, take_ref_val, "take")?;
    if take["render_request"] != *render_ref_val {
        return Err(WireError::conflict("take/render_request digest mismatch"));
    }
    let audio_ref = reference(&take["audio"])?;
    let audio_bytes = store.read_bytes(&audio_ref)?;
    let enc = s(&take, "encoding")?;
    let (pcm, rate, pre_skip_opt) = match enc {
        "wav" => {
            let (pcm, rate) = codec::decode_wav(&audio_bytes)?;
            (pcm, rate, None)
        }
        "opus" => {
            let (pcm, rate, pre_skip) = codec::decode_ogg_opus(&audio_bytes)?;
            (pcm, rate, Some(pre_skip))
        }
        other => {
            return Err(WireError::unsupported(format!(
                "unsupported take encoding for decode: {other}"
            )));
        }
    };
    if take["sample_rate"] != rate
        || take["channels"] != 1
        || take["sample_frames"] != pcm.len() as u64
    {
        return Err(WireError::invalid_input(
            "take metadata differs from exact decoded audio",
        ));
    }
    if let Some(ps) = pre_skip_opt {
        if let Some(decl) = take.get("pre_skip_frames").and_then(Value::as_u64) {
            if decl != u64::from(ps) {
                return Err(WireError::invalid_input(
                    "take pre_skip_frames differs from OpusHead",
                ));
            }
        }
    }
    Ok((take, pcm, rate))
}

fn timing(
    store: &Store,
    payload: &Value,
    profile: &ExecutionProfile,
) -> Result<(Vec<ArtifactRef>, Vec<QualityObservation>)> {
    shape_required_optional(payload, &["take", "render_request"], &[])?;
    let parsed = parse_settings(profile)?;
    let render = read_typed(store, &payload["render_request"], "render_request")?;
    let (take, pcm, rate) =
        decode_validated_take(store, &payload["take"], &payload["render_request"])?;
    let text = s(&render, "engine_text")?;
    let computed = compute_timing(text, &pcm, rate, &parsed.timing_granularity);
    let doc = artifact_v2(
        "timing",
        json!({
            "take": payload["take"],
            "audio": take["audio"],
            "render_request": payload["render_request"],
            "sample_rate": rate,
            "method": computed.method,
            "confidence": computed.confidence,
            "granularity": computed.granularity,
            "intervals": computed.intervals
        }),
    );
    let ref_out = store.put_json("whisperbook.timing", &doc)?;
    let obs = vec![QualityObservation {
        code: "coarse_boundary".into(),
        severity: QualitySeverity::Warning,
        message:
            "Timing intervals are utterance/proportional estimates, not observed forced alignment."
                .into(),
    }];
    Ok((vec![ref_out], obs))
}

// ---------------------------------------------------------------------------
// Operation 5: voice.render (composite prepare + synthesize + optional inline timing)
// ---------------------------------------------------------------------------

fn render_composite(
    store: &Store,
    payload: &Value,
    profile: &ExecutionProfile,
    features: &[String],
    cancel: &CancellationToken,
) -> Result<(Vec<ArtifactRef>, Vec<QualityObservation>)> {
    shape_required_optional(
        payload,
        &["script", "utterance_id"],
        &["pronunciations", "return_timing", "mastering"],
    )?;
    let return_timing = match payload.get("return_timing") {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| WireError::invalid_input("return_timing must be boolean"))?,
    };
    let mastering_opt: Option<MasteringOptions> = match payload.get("mastering") {
        None => None,
        Some(v) => {
            let m: MasteringOptions = serde_json::from_value(v.clone())
                .map_err(|e| WireError::invalid_input(format!("invalid mastering: {e}")))?;
            validate_mastering(&m)?;
            Some(m)
        }
    };

    let prep = prepare_inner(
        store,
        &payload["script"],
        s(payload, "utterance_id")?,
        payload.get("pronunciations"),
        mastering_opt.as_ref(),
        profile,
        features,
    )?;

    let (take_ref, audio_ref, timing_ref, mut synth_obs) = synth_take_from_render(
        store,
        &prep.render_ref,
        &prep.render_doc,
        profile,
        return_timing,
        cancel,
    )?;

    let mut outputs = vec![prep.render_ref, prep.map_ref, take_ref, audio_ref];
    if let Some(tr) = timing_ref {
        outputs.push(tr);
    }
    let mut obs = prep.warnings;
    obs.append(&mut synth_obs);
    Ok((outputs, obs))
}

// ---------------------------------------------------------------------------
// Operation 6: voice.preview (lightweight ephemeral audition)
// ---------------------------------------------------------------------------

fn preview(
    store: &Store,
    payload: &Value,
    profile: &ExecutionProfile,
    cancel: &CancellationToken,
) -> Result<(Vec<ArtifactRef>, Vec<QualityObservation>)> {
    shape_required_optional(
        payload,
        &["voice_library", "voice_id", "text", "language"],
        &["speed", "format"],
    )?;
    let lib = read_typed(store, &payload["voice_library"], "voice_library")?;
    let voice_id = s(payload, "voice_id")?;
    let text = s(payload, "text")?;
    let language = s(payload, "language")?;
    if text.is_empty() || text.chars().count() > 512 {
        return Err(WireError::invalid_input(
            "preview text must be 1..=512 characters",
        ));
    }
    let speed = match payload.get("speed") {
        None => None,
        Some(v) => {
            let sp = v
                .as_f64()
                .ok_or_else(|| WireError::invalid_input("speed must be a number"))?;
            if !sp.is_finite() || !(0.5..=3.0).contains(&sp) {
                return Err(WireError::invalid_input("preview speed must be 0.5..=3.0"));
            }
            Some(sp)
        }
    };
    let format = match payload.get("format") {
        None => default_encoding(),
        Some(v) => {
            let f = v
                .as_str()
                .ok_or_else(|| WireError::invalid_input("format must be string"))?;
            if !matches!(f, "opus" | "wav") {
                return Err(WireError::unsupported("preview format must be opus or wav"));
            }
            f
        }
    };

    let voice = a(&lib, "voices")?
        .iter()
        .find(|v| v["voice_id"] == voice_id)
        .ok_or_else(|| WireError::unsupported("voice_id missing from voice_library"))?;

    let eng = engine_for_profile(profile)?;
    if s(voice, "engine_id")? != eng {
        return Err(WireError::unsupported(
            "voice engine_id does not match execution_profile",
        ));
    }
    let supported = engine_languages(eng);
    if !language_listed(supported, language)
        && !language
            .split('-')
            .next()
            .is_some_and(|p| language_listed(supported, p))
    {
        return Err(WireError::unsupported(format!(
            "engine {eng} does not support language '{language}'"
        )));
    }
    let model_assets = a(voice, "model_assets")?
        .iter()
        .map(reference)
        .collect::<Result<Vec<_>>>()?;
    if model_assets != profile.model_assets {
        return Err(WireError::conflict(
            "voice model_assets must match execution_profile model_assets",
        ));
    }
    let style_blend = parse_and_validate_style_blend(voice, eng)?;

    let engine_text = if eng == "diagnostic" {
        text.to_string()
    } else {
        reading::normalize(text, language, 0, eng, &[])?.text
    };

    let (raw_pcm, raw_rate) = synth_raw_pcm(
        store,
        s(voice, "preset_id")?,
        language,
        &engine_text,
        &model_assets,
        style_blend.as_deref(),
        speed,
        profile,
        cancel,
    )?;

    if eng != "diagnostic" {
        speech_guard(&raw_pcm, raw_rate)?;
    }

    let encoded =
        master_and_encode_take(store, &raw_pcm, raw_rate, eng, &engine_text, None, format)?;

    let preview_doc = artifact_v2(
        "preview_audio",
        json!({
            "voice_id": voice_id,
            "language": language,
            "text": text,
            "encoding": encoded.encoding,
            "sample_rate": encoded.sample_rate,
            "channels": 1,
            "sample_frames": encoded.sample_frames,
            "audio": encoded.audio_ref
        }),
    );
    let preview_ref = store.put_json("whisperbook.preview_audio", &preview_doc)?;
    Ok((vec![preview_ref, encoded.audio_ref], Vec::new()))
}

// ---------------------------------------------------------------------------
// Operation 7: voice.export (streaming multi-chapter M4B / Opus / WAV, no 10m ceiling)
// ---------------------------------------------------------------------------

fn lookup_chapter_title(store: &Store, reading_book_ref: &Value, chapter_id: &str) -> String {
    if let Ok(book) = read_typed(store, reading_book_ref, "reading_book") {
        if let Some(chapters) = book.get("chapters").and_then(Value::as_array) {
            if let Some(ch) = chapters.iter().find(|c| c["chapter_id"] == chapter_id) {
                if let Some(title) = ch["title"].as_str().filter(|t| !t.is_empty()) {
                    return title.to_string();
                }
            }
        }
    }
    chapter_id.to_string()
}

fn validate_timings(
    store: &Store,
    timings: &[Value],
    expected_takes: &HashMap<ArtifactRef, (u64, u32, String, String, ArtifactRef)>,
    cancel: &CancellationToken,
) -> Result<()> {
    for tref in timings {
        cancel.check()?;
        let timing = read_typed(store, tref, "timing")?;
        let tr = reference(&timing["take"])?;
        let Some((frames, hz, engine_id, text, audio_ref)) = expected_takes.get(&tr) else {
            return Err(WireError::conflict(
                "timing references a take outside frozen export",
            ));
        };
        if reference(&timing["audio"])? != *audio_ref || timing["sample_rate"] != *hz {
            return Err(WireError::conflict("timing audio digest/rate mismatch"));
        }
        let confidence = timing["confidence"]
            .as_f64()
            .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
            .ok_or_else(|| WireError::invalid_input("timing confidence must be finite in 0..=1"))?;
        let gran = s(&timing, "granularity")?;
        let method = s(&timing, "method")?;
        if !matches!(gran, "sentence" | "word") || method.is_empty() {
            return Err(WireError::invalid_input(
                "unsupported timing granularity or missing method",
            ));
        }
        if (engine_id == "diagnostic" || method == "utterance-boundary") && confidence != 0.0 {
            return Err(WireError::invalid_input(
                "diagnostic or unaligned boundary timing must not claim calibrated confidence",
            ));
        }
        let mut last_frame = 0u64;
        let mut last_text_end = 0usize;
        for interval in a(&timing, "intervals")? {
            let start = interval["start_frame"]
                .as_u64()
                .ok_or_else(|| WireError::invalid_input("invalid start_frame"))?;
            let end = interval["end_frame"]
                .as_u64()
                .ok_or_else(|| WireError::invalid_input("invalid end_frame"))?;
            let ts = interval["text_range"]["start"]
                .as_u64()
                .ok_or_else(|| WireError::invalid_input("invalid text_range.start"))?
                as usize;
            let te = interval["text_range"]["end"]
                .as_u64()
                .ok_or_else(|| WireError::invalid_input("invalid text_range.end"))?
                as usize;
            if start < last_frame
                || start > end
                || end > *frames
                || ts < last_text_end
                || ts > te
                || text.get(ts..te).is_none()
            {
                return Err(WireError::invalid_input(
                    "timing interval lies outside exact audio/text timeline",
                ));
            }
            last_frame = end;
            last_text_end = te;
        }
    }
    Ok(())
}

fn export_audiobook(
    store: &Store,
    payload: &Value,
    profile: &ExecutionProfile,
    features: &[String],
    invocation_limits: Option<&Limits>,
    cancel: &CancellationToken,
) -> Result<(Vec<ArtifactRef>, Vec<QualityObservation>)> {
    shape_required_optional(
        payload,
        &["scripts", "takes", "timings", "format"],
        &["metadata"],
    )?;
    let format = s(payload, "format")?;
    if !matches!(format, "m4b" | "opus" | "wav") {
        return Err(WireError::unsupported(format!(
            "unsupported export format: {format} (expected m4b, opus, or wav)"
        )));
    }

    let script_refs = a(payload, "scripts")?;
    if script_refs.is_empty() {
        return Err(WireError::invalid_input(
            "scripts must contain at least 1 script",
        ));
    }
    let takes = a(payload, "takes")?;
    let timings = a(payload, "timings")?;

    // Optional audiobook metadata (title, author, cover).
    let mut meta_title: Option<String> = None;
    let mut meta_author: Option<String> = None;
    let mut meta_cover_ref: Option<ArtifactRef> = None;
    let mut meta_cover_bytes: Option<Vec<u8>> = None;
    if let Some(meta) = payload.get("metadata") {
        shape_required_optional(meta, &[], &["title", "author", "cover"])?;
        if let Some(t) = meta.get("title") {
            let title = t
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| WireError::invalid_input("metadata.title must be nonempty"))?;
            meta_title = Some(title.to_string());
        }
        if let Some(au) = meta.get("author") {
            let author = au
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| WireError::invalid_input("metadata.author must be nonempty"))?;
            meta_author = Some(author.to_string());
        }
        if let Some(cv) = meta.get("cover") {
            let r = reference(cv)?;
            if r.schema_id != "whisperbook.cover_image" {
                return Err(WireError::invalid_input(
                    "metadata.cover must be whisperbook.cover_image",
                ));
            }
            let bytes = store.read_bytes(&r)?;
            meta_cover_bytes = Some((*bytes).clone());
            meta_cover_ref = Some(r);
        }
    }

    // Load scripts and verify total utterance count matches takes count.
    let mut scripts_loaded = Vec::with_capacity(script_refs.len());
    let mut total_utterances = 0usize;
    for sref in script_refs {
        let script = read_typed(store, sref, "script")?;
        let utterances = a(&script, "utterances")?;
        total_utterances += utterances.len();
        scripts_loaded.push((sref, script));
    }
    if total_utterances == 0 {
        return Err(WireError::invalid_input(
            "cannot export empty audiobook (0 utterances)",
        ));
    }
    if takes.len() != total_utterances {
        return Err(WireError::invalid_input(format!(
            "expected exactly {total_utterances} ordered takes across scripts, got {}",
            takes.len()
        )));
    }

    let max_out_bytes = invocation_limits.and_then(|l| l.max_output_bytes);
    let work_dir = store.root().join("export-work");
    fs::create_dir_all(&work_dir)?;

    enum StreamSink {
        M4b(codec::StreamingM4bMuxer),
        Opus {
            encoder: codec::OpusStreamEncoder,
            muxer: codec::OggOpusWriter<codec::HashingFileWriter<BufWriter<fs::File>>>,
            tmp: tempfile::NamedTempFile,
        },
        Wav(Option<codec::StreamingWavWriter>),
    }

    let mut sink = match format {
        "m4b" => StreamSink::M4b(codec::StreamingM4bMuxer::new(&work_dir)?),
        "opus" => {
            let encoder = codec::OpusStreamEncoder::new(codec::OPUS_DEFAULT_BITRATE)?;
            let pre_skip = encoder.pre_skip();
            let tmp = tempfile::NamedTempFile::new_in(store.root().join("objects"))?;
            let writer =
                codec::HashingFileWriter::new(BufWriter::new(tmp.reopen()?), max_out_bytes);
            let mut muxer = codec::OggOpusWriter::new(writer, 0x5742_4558);
            muxer.write_headers(pre_skip, codec::OPUS_SAMPLE_RATE)?;
            StreamSink::Opus {
                encoder,
                muxer,
                tmp,
            }
        }
        "wav" => StreamSink::Wav(None),
        _ => unreachable!(),
    };

    let mut expected_takes: HashMap<ArtifactRef, (u64, u32, String, String, ArtifactRef)> =
        HashMap::new();
    let mut chapters: Vec<codec::ChapterMarker> = Vec::with_capacity(scripts_loaded.len());
    let mut take_cursor = 0usize;
    let mut timeline_samples: u64 = 0;
    let mut timeline_rate: u32 = if matches!(format, "m4b" | "opus") {
        codec::OPUS_SAMPLE_RATE
    } else {
        0
    };

    for (script_ref_val, script) in &scripts_loaded {
        let chapter_id = s(script, "chapter_id")?.to_string();
        let chapter_title = lookup_chapter_title(store, &script["reading_book"], &chapter_id);
        let chapter_start_samples = timeline_samples;

        let mut seen_uids = HashSet::new();
        for u in a(script, "utterances")? {
            cancel.check()?;
            let uid = s(u, "utterance_id")?;
            if !seen_uids.insert(uid) {
                return Err(WireError::invalid_input("duplicate script utterance_id"));
            }
            let take_ref_val = &takes[take_cursor];
            take_cursor += 1;

            let take_ref = reference(take_ref_val)?;
            let take = read_typed(store, take_ref_val, "take")?;
            let render = read_typed(store, &take["render_request"], "render_request")?;

            let mastering_opt: Option<MasteringOptions> = render
                .get("mastering")
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()
                .map_err(|e| WireError::invalid_input(format!("invalid mastering: {e}")))?;

            let desired = prepare_inner(
                store,
                script_ref_val,
                uid,
                render.get("pronunciations"),
                mastering_opt.as_ref(),
                profile,
                features,
            )?;
            if render["semantic_settings"]["effective_key"]
                != desired.render_doc["semantic_settings"]["effective_key"]
            {
                return Err(WireError::conflict(
                    "take does not match effective speech request for frozen ordered script",
                ));
            }

            let (_, pcm, hz) = decode_validated_take(store, take_ref_val, &take["render_request"])?;
            let audio_ref = reference(&take["audio"])?;
            expected_takes.insert(
                take_ref,
                (
                    pcm.len() as u64,
                    hz,
                    s(&render, "engine_id")?.to_string(),
                    s(&render, "engine_text")?.to_string(),
                    audio_ref,
                ),
            );

            let pause_ms = u["pause_after_ms"].as_u64().ok_or_else(|| {
                WireError::invalid_input("pause_after_ms must be unsigned integer")
            })?;
            if pause_ms > MAX_PAUSE_MS {
                return Err(WireError::resource_exhausted(
                    "pause_after_ms exceeds 60 seconds",
                ));
            }

            match &mut sink {
                StreamSink::M4b(muxer) => {
                    let pcm_48k = codec::resample_mono_i16(&pcm, hz, codec::OPUS_SAMPLE_RATE);
                    let silence_48k =
                        (pause_ms * u64::from(codec::OPUS_SAMPLE_RATE) / 1000) as usize;
                    muxer.push_pcm_48k(&pcm_48k)?;
                    if silence_48k > 0 {
                        muxer.push_silence_48k(silence_48k)?;
                    }
                    timeline_samples =
                        timeline_samples.saturating_add(pcm_48k.len() as u64 + silence_48k as u64);
                }
                StreamSink::Opus { encoder, muxer, .. } => {
                    let pcm_48k = codec::resample_mono_i16(&pcm, hz, codec::OPUS_SAMPLE_RATE);
                    let silence_48k =
                        (pause_ms * u64::from(codec::OPUS_SAMPLE_RATE) / 1000) as usize;
                    encoder.push_pcm_48k(&pcm_48k, |pkt| muxer.push_packet(pkt))?;
                    if silence_48k > 0 {
                        encoder.push_silence_48k(silence_48k, |pkt| muxer.push_packet(pkt))?;
                    }
                    timeline_samples =
                        timeline_samples.saturating_add(pcm_48k.len() as u64 + silence_48k as u64);
                }
                StreamSink::Wav(writer_opt) => {
                    if writer_opt.is_none() {
                        timeline_rate = hz;
                        *writer_opt = Some(codec::StreamingWavWriter::new(&work_dir, hz)?);
                    }
                    let writer = writer_opt.as_mut().unwrap();
                    let target_hz = writer.sample_rate();
                    let pcm_aligned = codec::resample_mono_i16(&pcm, hz, target_hz);
                    let silence = (pause_ms * u64::from(target_hz) / 1000) as usize;
                    writer.push_pcm(&pcm_aligned)?;
                    if silence > 0 {
                        writer.push_silence(silence)?;
                    }
                    timeline_samples =
                        timeline_samples.saturating_add(pcm_aligned.len() as u64 + silence as u64);
                }
            }
        }

        let start_ms = if timeline_rate > 0 {
            chapter_start_samples * 1000 / u64::from(timeline_rate)
        } else {
            0
        };
        let end_ms = if timeline_rate > 0 {
            timeline_samples * 1000 / u64::from(timeline_rate)
        } else {
            0
        };
        chapters.push(codec::ChapterMarker {
            chapter_id,
            title: chapter_title,
            start_ms,
            end_ms,
        });
    }

    // Validate all supplied timing artifacts against the verified takes.
    validate_timings(store, timings, &expected_takes, cancel)?;

    // Finalize streaming output directly into store/objects/.
    let audio_ref = match sink {
        StreamSink::M4b(muxer) => {
            fs::create_dir_all(store.root().join("objects"))?;
            let tmp = tempfile::NamedTempFile::new_in(store.root().join("objects"))?;
            let mut hasher =
                codec::HashingFileWriter::new(BufWriter::new(tmp.reopen()?), max_out_bytes);
            let m4b_meta = codec::M4bMetadata {
                title: meta_title.as_deref(),
                author: meta_author.as_deref(),
                cover_bytes: meta_cover_bytes.as_deref(),
            };
            muxer.finish_into(&mut hasher, &chapters, &m4b_meta)?;
            let (_, sha_hex, byte_len) = hasher.finish()?;
            codec::commit_streamed_object(
                store.root(),
                tmp,
                "whisperbook.audio_bytes",
                ARTIFACT_SCHEMA_VERSION,
                "audio/mp4",
                sha_hex,
                byte_len,
            )?
        }
        StreamSink::Opus {
            encoder,
            mut muxer,
            tmp,
        } => {
            let (pre_skip, total_48k) = encoder.finish(|pkt| muxer.push_packet(pkt))?;
            let final_granule = u64::from(pre_skip).saturating_add(total_48k);
            let hasher = muxer.finish(final_granule)?;
            let (_, sha_hex, byte_len) = hasher.finish()?;
            codec::commit_streamed_object(
                store.root(),
                tmp,
                "whisperbook.audio_bytes",
                ARTIFACT_SCHEMA_VERSION,
                "audio/ogg",
                sha_hex,
                byte_len,
            )?
        }
        StreamSink::Wav(writer_opt) => {
            let writer = writer_opt.ok_or_else(|| WireError::invalid_input("empty WAV export"))?;
            writer.commit(
                store.root(),
                "whisperbook.audio_bytes",
                ARTIFACT_SCHEMA_VERSION,
                max_out_bytes,
            )?
        }
    };

    let chapter_entries: Vec<Value> = chapters
        .iter()
        .map(|c| {
            json!({
                "chapter_id": c.chapter_id,
                "title": c.title,
                "start_ms": c.start_ms,
                "end_ms": c.end_ms
            })
        })
        .collect();

    let mut manifest = artifact_v2(
        "export_manifest",
        json!({
            "scripts": script_refs,
            "takes": takes,
            "timings": timings,
            "format": format,
            "audio": audio_ref,
            "chapters": chapter_entries
        }),
    );
    if let Some(title) = meta_title {
        manifest["title"] = json!(title);
    }
    if let Some(author) = meta_author {
        manifest["author"] = json!(author);
    }
    if let Some(cover) = meta_cover_ref {
        manifest["cover"] = json!(cover);
    }

    let manifest_ref = store.put_json("whisperbook.export_manifest", &manifest)?;
    Ok((vec![manifest_ref, audio_ref], Vec::new()))
}

// ---------------------------------------------------------------------------
// Top-level Contracts v2.0 Execution Entry Points
// ---------------------------------------------------------------------------

fn validate_required_features(
    op: &str,
    profile: &ExecutionProfile,
    features: &[String],
) -> Result<()> {
    let caps = describe();
    let op_cap = caps
        .operations
        .iter()
        .find(|o| o.operation_id == op)
        .ok_or_else(|| WireError::unsupported(format!("unknown voice operation: {op}")))?;
    let supported: HashSet<&str> = op_cap
        .profiles
        .iter()
        .filter(|p| p.profile_id == profile.profile_id)
        .flat_map(|p| p.features.iter().flatten().map(String::as_str))
        .collect();
    for feat in features {
        if !supported.contains(feat.as_str()) {
            return Err(WireError::unsupported(format!(
                "feature '{feat}' is not supported by {op} on profile '{}'",
                profile.profile_id
            )));
        }
    }
    Ok(())
}

/// Core Contracts v2.0 execution handler used by CLI, C ABI, and Rust callers.
pub fn execute_context(ctx: &mut ExecutionContext<'_>) -> Result<()> {
    let req = &ctx.invocation.request;
    if req.operation_version != OPERATION_VERSION {
        return Err(WireError::unsupported(format!(
            "operation_version must be {OPERATION_VERSION}, got {}",
            req.operation_version
        )));
    }
    if req.execution_profile.adapter_id != ADAPTER
        || req.execution_profile.adapter_version != VERSION
    {
        return Err(WireError::unsupported(
            "adapter_id or adapter_version mismatch",
        ));
    }

    let _eng = engine_for_profile(&req.execution_profile)?;
    parse_settings(&req.execution_profile)?;
    validate_required_features(
        &req.operation_id,
        &req.execution_profile,
        &req.required_features,
    )?;
    ctx.cancel.check()?;

    // Verify exact operation-specific dereferenced grant set (Contracts v2.1 `grants.dereferenced`).
    verify_operation_inputs(
        &ctx.store,
        &req.operation_id,
        &req.payload,
        &req.execution_profile.model_assets,
        ctx.invocation.limits.as_ref(),
        &ctx.cancel,
    )?;

    ctx.emitter
        .progress(0, 1, Some("Validated explicit artifact grants".to_string()))?;

    let (outputs, mut quality) = match req.operation_id.as_str() {
        "voice.suggest" => (suggest(&ctx.store, &req.payload)?, Vec::new()),
        "voice.prepare" => prepare(
            &ctx.store,
            &req.payload,
            &req.execution_profile,
            &req.required_features,
        )?,
        "voice.synthesize" => synthesize(
            &ctx.store,
            &req.payload,
            &req.execution_profile,
            &req.required_features,
            &ctx.cancel,
        )?,
        "voice.timing" => timing(&ctx.store, &req.payload, &req.execution_profile)?,
        "voice.render" => render_composite(
            &ctx.store,
            &req.payload,
            &req.execution_profile,
            &req.required_features,
            &ctx.cancel,
        )?,
        "voice.preview" => preview(
            &ctx.store,
            &req.payload,
            &req.execution_profile,
            &ctx.cancel,
        )?,
        "voice.export" => export_audiobook(
            &ctx.store,
            &req.payload,
            &req.execution_profile,
            &req.required_features,
            ctx.invocation.limits.as_ref(),
            &ctx.cancel,
        )?,
        other => {
            return Err(WireError::unsupported(format!(
                "unknown voice operation: {other}"
            )))
        }
    };

    ctx.cancel.check()?;

    for r in &outputs {
        ctx.emitter.artifact(r.clone())?;
    }

    let diagnostic = req.execution_profile.profile_id == "diagnostic-v2";
    if diagnostic {
        quality.push(QualityObservation {
            code: "diagnostic_audio".into(),
            severity: QualitySeverity::Warning,
            message: "Protocol test tone; not speech or narration quality evidence.".into(),
        });
    }
    if req.execution_profile.profile_id == "system-say-v2" {
        quality.push(QualityObservation {
            code: "system_voice_license".into(),
            severity: QualitySeverity::Info,
            message: "Apple system speech assets under system license; no permissive model license claimed.".into(),
        });
    }

    ctx.emitter.completed(ExecutionResult {
        input_dependencies: req.input_artifacts.clone(),
        output_refs: outputs,
        coverage: Coverage {
            status: CoverageStatus::Complete,
            source_ranges: None,
            missing_ranges: None,
        },
        implementation_provenance: Provenance {
            adapter_id: ADAPTER.into(),
            adapter_version: VERSION.into(),
            execution_profile: req.execution_profile.to_semantic(),
            diagnostic,
        },
        quality_observations: quality,
    })?;
    Ok(())
}

/// Convenience Rust entry point executing one typed [`Invocation`] and returning all [`Event`]s.
pub fn execute(
    invocation: &Invocation,
    store_root: impl AsRef<Path>,
    cancel: CancellationToken,
) -> (Vec<Event>, Result<()>) {
    let limits = StoreLimits::from_invocation_limits(invocation.limits.as_ref());
    let store = Store::granted(
        store_root.as_ref(),
        &invocation.request.input_artifacts,
        limits,
    );
    let mut sink = CollectingSink::new();
    let exec_id = invocation.execution_id.clone();
    let attempt_id = invocation.attempt_id.clone();
    let res = {
        let mut ctx = ExecutionContext {
            invocation: invocation.clone(),
            store,
            cancel,
            emitter: EventEmitter::new(&mut sink, exec_id, attempt_id),
        };
        let r = match ctx.cancel.check() {
            Ok(()) => execute_context(&mut ctx),
            Err(e) => Err(e),
        };
        if let Err(err) = &r {
            if !ctx.emitter.has_terminal() {
                let _ = ctx.emitter.terminal_error(err);
            }
        }
        r
    };
    (sink.into_events(), res)
}

/// Parse strict Contracts v2.0 JSON invocation and execute against `store_root`.
pub fn execute_json(
    raw: &str,
    store_root: impl AsRef<Path>,
    cancel: CancellationToken,
) -> (Vec<Event>, Result<()>) {
    match from_str_strict::<Invocation>(raw) {
        Ok(inv) => execute(&inv, store_root, cancel),
        Err(err) => {
            let mut sink = CollectingSink::new();
            let mut emitter = EventEmitter::new(&mut sink, "unknown", "unknown");
            let _ = emitter.terminal_error(&err);
            (sink.into_events(), Err(err))
        }
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn sentence_cuts_and_word_intervals_are_exact_and_monotonic() {
        let text = "Wait for what? See what? Thing?";
        let cuts = sentence_cuts(text);
        assert_eq!(cuts, [15, 25]);
        let s_ivs = passage_intervals(text, &cuts, 31_000, 40_000);
        assert_eq!(s_ivs.len(), 3);
        assert_eq!(s_ivs[0].start_frame, 0);
        assert_eq!(s_ivs[2].end_frame, 40_000);

        let w_ivs = word_intervals(text, 31_000, 40_000);
        assert_eq!(w_ivs.len(), 6);
        assert_eq!(
            &text[w_ivs[0].text_range.start as usize..w_ivs[0].text_range.end as usize],
            "Wait"
        );
        assert_eq!(w_ivs.last().unwrap().end_frame, 40_000);
        for pair in w_ivs.windows(2) {
            assert!(pair[0].end_frame <= pair[1].start_frame);
            assert!(pair[0].text_range.end <= pair[1].text_range.start);
        }
    }

    #[test]
    fn speed_scaled_duration_screen_handles_fast_narration() {
        // 40 chars in 1.5s at 2.0x speed => 3.0s normalized => 13.3 chars/s (normal!)
        assert_eq!(duration_screen(40, 1.5, 2.0), None);
        // 40 chars in 0.5s at 1.0x speed => 80 chars/s => too short
        assert_eq!(duration_screen(40, 0.5, 1.0), Some("too short"));
        // 14 chars in 5.0s at 1.0x speed => > 14/7 + 1 = 3.0s => too long
        assert_eq!(duration_screen(14, 5.0, 1.0), Some("too long"));
    }

    #[test]
    fn describe_is_v2_and_excludes_piper_in_default_build() {
        let caps = describe();
        assert_eq!(caps.wire_version, WIRE_VERSION);
        assert_eq!(caps.adapter_version, VERSION);
        assert_eq!(caps.operations.len(), 7);
        for op in &caps.operations {
            assert_eq!(op.operation_versions, vec![2]);
            #[cfg(not(feature = "piper"))]
            assert!(!op.profiles.iter().any(|p| p.profile_id.contains("piper")));
            #[cfg(feature = "piper")]
            assert!(op.profiles.iter().any(|p| p.profile_id == "piper-fr-v2"));
        }
    }
}
