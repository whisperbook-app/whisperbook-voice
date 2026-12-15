//! Comprehensive Contracts v2.0 integration suite for `whisperbook-voice`:
//! - All 7 operations: suggest, prepare, synthesize, timing, render, preview, export
//! - Opus (`audio/ogg`) + WAV (`audio/wav`) + multi-chapter streaming M4B (`audio/mp4`)
//! - Loudness mastering (-16 LUFS, trim, fades, loudness_lufs)
//! - `read_as` override, `pronunciation_intents`, `style_blend`
//! - `runtime_hints` cache-identity invariance, grant enforcement, C ABI streaming & cancel
//! - MIT default build license isolation (piper-fr-v2 rejected unless `--features piper`)

use serde_json::{json, Map, Value};
use std::ffi::{CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use whisperbook_voice::wire::control::CancellationToken;
use whisperbook_voice::*;

struct Harness {
    dir: tempfile::TempDir,
    grants: Vec<ArtifactRef>,
}

impl Harness {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            grants: Vec::new(),
        }
    }

    fn put_json(&mut self, schema_id: &str, v: &Value) -> ArtifactRef {
        let store = Store::unrestricted(self.dir.path(), StoreLimits::default());
        let r = store.put_json(schema_id, v).unwrap();
        self.grants.push(r.clone());
        r
    }

    fn put_bytes(&mut self, schema_id: &str, media_type: &str, bytes: &[u8]) -> ArtifactRef {
        let store = Store::unrestricted(self.dir.path(), StoreLimits::default());
        let r = store
            .put_bytes(schema_id, ARTIFACT_SCHEMA_VERSION, media_type, bytes)
            .unwrap();
        self.grants.push(r.clone());
        r
    }

    fn read_json(&self, r: &ArtifactRef) -> Value {
        let store = Store::unrestricted(self.dir.path(), StoreLimits::default());
        (*store
            .read_json_value(r, &r.schema_id, &[ARTIFACT_SCHEMA_VERSION])
            .unwrap())
        .clone()
    }

    fn read_bytes(&self, r: &ArtifactRef) -> Vec<u8> {
        let store = Store::unrestricted(self.dir.path(), StoreLimits::default());
        (*store.read_bytes(r).unwrap()).clone()
    }

    fn run(
        &mut self,
        op: &str,
        payload: Value,
        profile: ExecutionProfile,
        features: Vec<String>,
        limits: Option<Limits>,
    ) -> (Vec<Event>, Result<Vec<ArtifactRef>>) {
        let inv = Invocation {
            execution_id: format!("exec-{op}"),
            attempt_id: "attempt-1".into(),
            request: Request {
                operation_id: op.into(),
                operation_version: OPERATION_VERSION,
                payload,
                input_artifacts: self.grants.clone(),
                required_features: features,
                execution_profile: profile,
            },
            limits,
        };
        let (events, res) = execute(&inv, self.dir.path(), CancellationToken::new());
        let out = res.map(|()| {
            let refs: Vec<ArtifactRef> = events
                .iter()
                .filter_map(|e| match e {
                    Event::Artifact { artifact, .. } => Some(artifact.clone()),
                    _ => None,
                })
                .collect();
            self.grants.extend(refs.iter().cloned());
            refs
        });
        (events, out)
    }

    fn diagnostic_profile(&self, settings: Map<String, Value>) -> ExecutionProfile {
        ExecutionProfile {
            profile_id: "diagnostic-v2".into(),
            adapter_id: ADAPTER.into(),
            adapter_version: VERSION.into(),
            model_assets: vec![],
            semantic_settings: settings,
            runtime_hints: None,
        }
    }

    fn build_two_chapter_fixture(
        &mut self,
        pronunciations: Option<ArtifactRef>,
        with_style_blend: bool,
    ) -> (ArtifactRef, ArtifactRef, ArtifactRef) {
        let raw_ref = self.put_bytes("whisperbook.source_snapshot", "text/plain", b"book");
        let reading_book = self.put_json(
            "whisperbook.reading_book",
            &json!({
                "schema_id": "whisperbook.reading_book",
                "schema_version": 2,
                "source_snapshot": raw_ref,
                "title": "The Phantom",
                "author": "Gaston Leroux",
                "language": "en",
                "chapters": [
                    { "chapter_id": "ch-1", "title": "Chapter I: The Opera", "block_ids": ["b-0", "b-1"] },
                    { "chapter_id": "ch-2", "title": "Chapitre II : La Loge", "block_ids": ["b-2"] }
                ],
                "blocks": [
                    { "block_id": "b-0", "text": "Wait for what? MM. Debienne arrived in 1984 with $25.", "role": "narration" },
                    { "block_id": "b-1", "text": "Bonjour, dit Aethelred.", "role": "dialogue", "language": "fr" },
                    { "block_id": "b-2", "text": "Chapitre IV commence maintenant.", "role": "narration", "language": "fr" }
                ]
            }),
        );
        let slice_1 = self.put_json(
            "whisperbook.chapter_slice",
            &json!({
                "schema_id": "whisperbook.chapter_slice",
                "schema_version": 2,
                "chapter_id": "ch-1",
                "title": "Chapter I: The Opera",
                "language": "en",
                "extent": "chapter",
                "blocks": []
            }),
        );
        let seg_1 = self.put_json(
            "whisperbook.segmentation",
            &json!({
                "schema_id": "whisperbook.segmentation",
                "schema_version": 2,
                "chapter_slice": slice_1,
                "chapter_id": "ch-1",
                "spans": []
            }),
        );
        let cast_ref = self.put_json(
            "whisperbook.cast_candidates",
            &json!({
                "schema_id": "whisperbook.cast_candidates",
                "schema_version": 2,
                "mention_sets": [],
                "base_cast": null,
                "storyteller_gender": "female",
                "candidates": []
            }),
        );
        let attr_1 = self.put_json(
            "whisperbook.attribution",
            &json!({
                "schema_id": "whisperbook.attribution",
                "schema_version": 2,
                "chapter_slice": slice_1,
                "segmentation": seg_1,
                "cast_candidates": cast_ref,
                "chapter_id": "ch-1",
                "decisions": []
            }),
        );

        let mut voice_narr = json!({
            "voice_id": "v-narr",
            "engine_id": "diagnostic",
            "preset_id": "0",
            "language": "en",
            "license": "MIT",
            "model_assets": [],
            "gender": "female"
        });
        if with_style_blend {
            voice_narr["style_blend"] = json!([
                { "preset_id": "0", "weight": 0.7 },
                { "preset_id": "3", "weight": 0.3 }
            ]);
        }
        let voice_lib = self.put_json(
            "whisperbook.voice_library",
            &json!({
                "schema_id": "whisperbook.voice_library",
                "schema_version": 2,
                "voices": [
                    voice_narr,
                    {
                        "voice_id": "v-fr",
                        "engine_id": "diagnostic",
                        "preset_id": "1",
                        "language": "fr",
                        "license": "MIT",
                        "model_assets": [],
                        "gender": "male"
                    }
                ]
            }),
        );
        let voice_assign = self.put_json(
            "whisperbook.voice_assignment",
            &json!({
                "schema_id": "whisperbook.voice_assignment",
                "schema_version": 2,
                "cast_candidates": cast_ref,
                "voice_library": voice_lib,
                "assignments": [],
                "narrator_voice_id": "v-narr"
            }),
        );

        let t0 = "Wait for what? MM. Debienne arrived in 1984 with $25.";
        let t1 = "Bonjour, dit Aethelred.";
        let t2 = "Chapitre IV commence maintenant.";
        let mut s1_doc = json!({
            "schema_id": "whisperbook.script",
            "schema_version": 2,
            "reading_book": reading_book,
            "segmentation": seg_1,
            "attribution": attr_1,
            "voice_assignment": voice_assign,
            "chapter_id": "ch-1",
            "utterances": [
                {
                    "utterance_id": "u-0",
                    "block_id": "b-0",
                    "range": { "start": 0, "end": t0.len() },
                    "text": t0,
                    "speaker_kind": "narrator",
                    "voice_id": "v-narr",
                    "pause_after_ms": 200,
                    "language": "en"
                },
                {
                    "utterance_id": "u-1",
                    "block_id": "b-1",
                    "range": { "start": 0, "end": t1.len() },
                    "text": t1,
                    "speaker_kind": "narrator",
                    "voice_id": "v-fr",
                    "pause_after_ms": 150,
                    "language": "en",
                    "read_as": "fr"
                }
            ]
        });
        if let Some(pr) = pronunciations.clone() {
            s1_doc["pronunciations"] = json!(pr);
        }
        let s1 = self.put_json("whisperbook.script", &s1_doc);

        let s2 = self.put_json(
            "whisperbook.script",
            &json!({
                "schema_id": "whisperbook.script",
                "schema_version": 2,
                "reading_book": reading_book,
                "segmentation": seg_1,
                "attribution": attr_1,
                "voice_assignment": voice_assign,
                "chapter_id": "ch-2",
                "utterances": [
                    {
                        "utterance_id": "u-2",
                        "block_id": "b-2",
                        "range": { "start": 0, "end": t2.len() },
                        "text": t2,
                        "speaker_kind": "narrator",
                        "voice_id": "v-fr",
                        "pause_after_ms": 100,
                        "language": "fr"
                    }
                ]
            }),
        );
        (voice_lib, s1, s2)
    }
}

#[test]
fn voice_render_composite_with_pronunciations_mastering_inline_timing_and_multi_chapter_m4b_export()
{
    let mut h = Harness::new();
    let pron = h.put_json(
        "whisperbook.pronunciation_intents",
        &json!({
            "schema_id": "whisperbook.pronunciation_intents",
            "schema_version": 2,
            "entries": [
                {
                    "intent_id": "p-aethelred",
                    "written": "Aethelred",
                    "spoken": "Ételrède",
                    "language": "fr",
                    "scope": "book"
                }
            ]
        }),
    );
    let (_lib, s1, s2) = h.build_two_chapter_fixture(Some(pron.clone()), true);

    let mut settings = Map::new();
    settings.insert("timing_granularity".into(), json!("word"));
    let profile = h.diagnostic_profile(settings);

    // 1. Composite voice.render on u-0 with mastering + return_timing=true
    let (_ev0, out0) = h.run(
        "voice.render",
        json!({
            "script": s1,
            "utterance_id": "u-0",
            "return_timing": true,
            "mastering": { "target_lufs": -16.0, "trim_ms": 20, "fade_ms": 5 }
        }),
        profile.clone(),
        vec!["diagnostic.audio".into()],
        None,
    );
    let out0 = out0.unwrap();
    assert_eq!(out0.len(), 5); // render_request, realized_text_map, take, audio_bytes, timing
    let rr0 = h.read_json(&out0[0]);
    let take0 = h.read_json(&out0[2]);
    let timing0 = h.read_json(&out0[4]);
    assert!(rr0["engine_text"]
        .as_str()
        .unwrap()
        .contains("Messieurs Debienne"));
    assert!(rr0["engine_text"]
        .as_str()
        .unwrap()
        .contains("twenty-five dollars"));
    assert_eq!(
        take0["encoding"],
        if codec::opus_available() {
            "opus"
        } else {
            "wav"
        }
    );
    assert!(take0["loudness_lufs"].as_f64().unwrap() > -18.0);
    assert!(take0["loudness_lufs"].as_f64().unwrap() < -14.0);
    assert_eq!(take0["inline_timing"]["granularity"], "word");
    assert_eq!(timing0["granularity"], "word");
    assert!(timing0["intervals"].as_array().unwrap().len() >= 8);

    // 2. Composite voice.render on u-1 verifies read_as="fr" AND pronunciation_intents!
    let (_ev1, out1) = h.run(
        "voice.render",
        json!({
            "script": s1,
            "utterance_id": "u-1",
            "return_timing": true
        }),
        profile.clone(),
        vec!["diagnostic.audio".into()],
        None,
    );
    let out1 = out1.unwrap();
    let rr1 = h.read_json(&out1[0]);
    assert_eq!(rr1["language"], "fr");
    assert_eq!(rr1["engine_text"], "Bonjour, dit Ételrède.");

    // 3. Separate prepare -> synthesize -> timing on ch-2 u-2
    let (_ev2p, prep2) = h.run(
        "voice.prepare",
        json!({ "script": s2, "utterance_id": "u-2" }),
        profile.clone(),
        vec!["diagnostic.audio".into()],
        None,
    );
    let prep2 = prep2.unwrap();
    let (_ev2s, synth2) = h.run(
        "voice.synthesize",
        json!({ "render_request": prep2[0] }),
        profile.clone(),
        vec!["diagnostic.audio".into()],
        None,
    );
    let synth2 = synth2.unwrap();
    let (_ev2t, tim2) = h.run(
        "voice.timing",
        json!({ "take": synth2[0], "render_request": prep2[0] }),
        profile.clone(),
        vec!["diagnostic.audio".into()],
        None,
    );
    let tim2 = tim2.unwrap();

    // 4. Multi-chapter export in WAV, Ogg/Opus, and M4B with title, author, and cover!
    let png: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, b'I', b'D', b'A', b'T', 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];
    let cover_ref = h.put_bytes("whisperbook.cover_image", "image/png", png);

    let formats: Vec<&str> = if codec::opus_available() {
        vec!["wav", "opus", "m4b"]
    } else {
        vec!["wav"]
    };
    for fmt in formats {
        let (_ev, exp) = h.run(
            "voice.export",
            json!({
                "scripts": [s1, s2],
                "takes": [out0[2], out1[2], synth2[0]],
                "timings": [out0[4], out1[4], tim2[0]],
                "format": fmt,
                "metadata": {
                    "title": "The Phantom",
                    "author": "Gaston Leroux",
                    "cover": cover_ref
                }
            }),
            profile.clone(),
            vec!["diagnostic.audio".into()],
            None,
        );
        let exp = exp.unwrap();
        let manifest = h.read_json(&exp[0]);
        assert_eq!(manifest["format"], fmt);
        assert_eq!(manifest["title"], "The Phantom");
        assert_eq!(manifest["author"], "Gaston Leroux");
        assert_eq!(manifest["chapters"].as_array().unwrap().len(), 2);
        assert_eq!(manifest["chapters"][0]["title"], "Chapter I: The Opera");
        assert_eq!(manifest["chapters"][1]["title"], "Chapitre II : La Loge");
        assert!(manifest["chapters"][1]["start_ms"].as_u64().unwrap() > 0);
        let raw_audio = h.read_bytes(&exp[1]);
        match fmt {
            "wav" => assert!(raw_audio.starts_with(b"RIFF")),
            "opus" => assert!(raw_audio.starts_with(b"OggS")),
            "m4b" => assert_eq!(&raw_audio[4..12], b"ftypM4B "),
            _ => unreachable!(),
        }
    }
}

#[test]
fn voice_preview_auditions_without_script_and_honors_speed_and_format() {
    let mut h = Harness::new();
    let (lib, _, _) = h.build_two_chapter_fixture(None, false);
    let profile = h.diagnostic_profile(Map::new());

    let (_, slow) = h.run(
        "voice.preview",
        json!({
            "voice_library": lib,
            "voice_id": "v-narr",
            "text": "Hello listener!",
            "language": "en",
            "speed": 1.0,
            "format": "wav"
        }),
        profile.clone(),
        vec!["diagnostic.audio".into()],
        None,
    );
    let slow = slow.unwrap();
    let slow_doc = h.read_json(&slow[0]);

    let (_, fast) = h.run(
        "voice.preview",
        json!({
            "voice_library": lib,
            "voice_id": "v-narr",
            "text": "Hello listener!",
            "language": "en",
            "speed": 2.0,
            "format": "wav"
        }),
        profile,
        vec!["diagnostic.audio".into()],
        None,
    );
    let fast = fast.unwrap();
    let fast_doc = h.read_json(&fast[0]);

    assert_eq!(slow_doc["encoding"], "wav");
    assert!(
        fast_doc["sample_frames"].as_u64().unwrap() < slow_doc["sample_frames"].as_u64().unwrap(),
        "2.0x preview should be shorter than 1.0x preview"
    );
}

#[test]
fn runtime_hints_do_not_change_prepare_render_request_or_effective_key() {
    let mut h = Harness::new();
    let (_lib, s1, _s2) = h.build_two_chapter_fixture(None, false);

    let mut p1 = h.diagnostic_profile(Map::new());
    p1.runtime_hints = Some(RuntimeHints {
        num_threads: Some(1),
        accelerator: Some(Accelerator::Cpu),
        ..Default::default()
    });
    let mut p2 = h.diagnostic_profile(Map::new());
    p2.runtime_hints = Some(RuntimeHints {
        num_threads: Some(8),
        accelerator: Some(Accelerator::Npu),
        ..Default::default()
    });

    let (_, out1) = h.run(
        "voice.prepare",
        json!({ "script": s1, "utterance_id": "u-0" }),
        p1,
        vec!["diagnostic.audio".into()],
        None,
    );
    let (_, out2) = h.run(
        "voice.prepare",
        json!({ "script": s1, "utterance_id": "u-0" }),
        p2,
        vec!["diagnostic.audio".into()],
        None,
    );
    assert_eq!(out1.unwrap()[0], out2.unwrap()[0]);
}

#[test]
fn cabi_streaming_callbacks_cancellation_and_mit_piper_rejection() {
    // 1. wb_voice_describe returns valid Contracts v2.0 Capabilities JSON.
    let desc_ptr = wb_voice_describe();
    let desc_str = unsafe { CStr::from_ptr(desc_ptr) }
        .to_str()
        .unwrap()
        .to_owned();
    unsafe { wb_voice_free(desc_ptr) };
    let caps: Capabilities = serde_json::from_str(&desc_str).unwrap();
    assert_eq!(caps.wire_version, WIRE_VERSION);
    assert_eq!(caps.operations.len(), 7);

    // 2. wb_voice_call_with_events streams live events and honors cancel callback.
    let mut h = Harness::new();
    let (lib, _, _) = h.build_two_chapter_fixture(None, false);
    let inv = Invocation {
        execution_id: "cabi-exec".into(),
        attempt_id: "cabi-att".into(),
        request: Request {
            operation_id: "voice.preview".into(),
            operation_version: OPERATION_VERSION,
            payload: json!({
                "voice_library": lib,
                "voice_id": "v-narr",
                "text": "Quick test.",
                "language": "en",
                "format": "wav"
            }),
            input_artifacts: h.grants.clone(),
            required_features: vec!["diagnostic.audio".into()],
            execution_profile: h.diagnostic_profile(Map::new()),
        },
        limits: None,
    };

    static SEEN_EVENTS: AtomicUsize = AtomicUsize::new(0);
    static SHOULD_CANCEL: AtomicBool = AtomicBool::new(false);
    unsafe extern "C" fn on_event(_json: *const std::ffi::c_char, _ud: *mut std::ffi::c_void) {
        SEEN_EVENTS.fetch_add(1, Ordering::SeqCst);
    }
    unsafe extern "C" fn on_cancel(_ud: *mut std::ffi::c_void) -> bool {
        SHOULD_CANCEL.load(Ordering::SeqCst)
    }

    let inv_c = CString::new(serde_json::to_string(&inv).unwrap()).unwrap();
    let store_c = CString::new(h.dir.path().to_str().unwrap()).unwrap();

    SEEN_EVENTS.store(0, Ordering::SeqCst);
    SHOULD_CANCEL.store(false, Ordering::SeqCst);
    let out_ptr = unsafe {
        wb_voice_call_with_events(
            inv_c.as_ptr(),
            store_c.as_ptr(),
            Some(on_event),
            Some(on_cancel),
            std::ptr::null_mut(),
        )
    };
    let out_str = unsafe { CStr::from_ptr(out_ptr) }
        .to_str()
        .unwrap()
        .to_owned();
    unsafe { wb_voice_free(out_ptr) };
    let events: Vec<Event> = serde_json::from_str(&out_str).unwrap();
    assert_eq!(SEEN_EVENTS.load(Ordering::SeqCst), events.len());
    assert!(matches!(events.last(), Some(Event::Completed { .. })));

    // Now test pre-cancelled invocation.
    SHOULD_CANCEL.store(true, Ordering::SeqCst);
    let cancel_ptr = unsafe {
        wb_voice_call_with_events(
            inv_c.as_ptr(),
            store_c.as_ptr(),
            Some(on_event),
            Some(on_cancel),
            std::ptr::null_mut(),
        )
    };
    let cancel_str = unsafe { CStr::from_ptr(cancel_ptr) }
        .to_str()
        .unwrap()
        .to_owned();
    unsafe { wb_voice_free(cancel_ptr) };
    let cancel_events: Vec<Event> = serde_json::from_str(&cancel_str).unwrap();
    assert!(matches!(
        cancel_events.last(),
        Some(Event::Cancelled { .. })
    ));

    // 3. Default MIT build rejects piper-fr-v2 with Unsupported.
    #[cfg(not(feature = "piper"))]
    {
        let piper_profile = ExecutionProfile {
            profile_id: "piper-fr-v2".into(),
            adapter_id: ADAPTER.into(),
            adapter_version: VERSION.into(),
            model_assets: vec![],
            semantic_settings: Map::new(),
            runtime_hints: None,
        };
        let (_, res) = h.run(
            "voice.preview",
            json!({
                "voice_library": lib,
                "voice_id": "v-fr",
                "text": "Bonjour.",
                "language": "fr"
            }),
            piper_profile,
            vec![],
            None,
        );
        assert_eq!(
            res.unwrap_err().code,
            whisperbook_wire::ErrorCode::Unsupported
        );
    }
}

#[test]
fn dereferenced_grants_work_without_raw_book_or_mentions_and_large_model_budget_is_isolated() {
    let mut h = Harness::new();
    let (lib, s1, _) = h.build_two_chapter_fixture(None, false);

    // 1. Build a `cast_candidates` referencing an ungranted, non-existent `mention_set` —
    // proves `voice.suggest` obeys `grants.dereferenced` and never walks 200+ mention/slice closures!
    let ghost_mention = ArtifactRef {
        schema_id: "whisperbook.mention_set".into(),
        schema_version: ARTIFACT_SCHEMA_VERSION,
        sha256: "a".repeat(64),
        byte_length: 1_000_000,
        media_type: "application/json".into(),
    };
    let cast_ref = h.put_json(
        "whisperbook.cast_candidates",
        &json!({
            "schema_id": "whisperbook.cast_candidates",
            "schema_version": 2,
            "mention_sets": [ghost_mention],
            "candidates": [{
                "candidate_id": "cand-alice",
                "display_name": "Alice",
                "aliases": ["Alice"],
                "gender": "female",
                "evidence": []
            }]
        }),
    );

    // Invoke `voice.suggest` with ONLY `[cast_ref, lib]` (no mention_sets, no segmentations, no slices).
    let inv_suggest = Invocation {
        execution_id: "deref-suggest".into(),
        attempt_id: "1".into(),
        request: Request {
            operation_id: "voice.suggest".into(),
            operation_version: OPERATION_VERSION,
            payload: json!({
                "cast_candidates": cast_ref,
                "voice_library": lib,
            }),
            input_artifacts: vec![cast_ref.clone(), lib.clone()],
            required_features: vec![],
            execution_profile: h.diagnostic_profile(Map::new()),
        },
        limits: None,
    };
    let (events, res) = execute(&inv_suggest, h.dir.path(), CancellationToken::new());
    assert!(
        res.is_ok(),
        "voice.suggest failed with dereferenced grants: {res:?}"
    );
    assert!(matches!(events.last(), Some(Event::Completed { .. })));

    // 2. Invoke `voice.render` with ONLY the minimal dereferenced prepare set
    // `[script, reading_book, voice_assignment, voice_library]` — NO `raw_book` or `source_snapshot`!
    let store_all = Store::unrestricted(h.dir.path(), StoreLimits::default());
    let script_doc = store_all
        .read_json_value(&s1, "whisperbook.script", &[ARTIFACT_SCHEMA_VERSION])
        .unwrap();
    let rb_ref: ArtifactRef = serde_json::from_value(script_doc["reading_book"].clone()).unwrap();
    let va_ref: ArtifactRef =
        serde_json::from_value(script_doc["voice_assignment"].clone()).unwrap();
    let deref_render_grants = vec![s1.clone(), rb_ref.clone(), va_ref.clone(), lib.clone()];

    let inv_render = Invocation {
        execution_id: "deref-render".into(),
        attempt_id: "1".into(),
        request: Request {
            operation_id: "voice.render".into(),
            operation_version: OPERATION_VERSION,
            payload: json!({
                "script": s1,
                "utterance_id": "u-0",
                "return_timing": true
            }),
            input_artifacts: deref_render_grants,
            required_features: vec!["diagnostic.audio".into()],
            execution_profile: h.diagnostic_profile(Map::new()),
        },
        limits: None,
    };
    let (render_events, render_res) = execute(&inv_render, h.dir.path(), CancellationToken::new());
    assert!(
        render_res.is_ok(),
        "voice.render failed with dereferenced grants: {render_res:?}"
    );
    assert!(matches!(
        render_events.last(),
        Some(Event::Completed { .. })
    ));

    // 3. Verify `put_binary_file` + `verify_binary_stream` supports model assets exceeding
    // both the 32 MiB object cap and the old 128 MiB input cap under default StoreLimits!
    let tmp_model_dir = tempfile::tempdir().unwrap();
    let model_path = tmp_model_dir.path().join("large.onnx");
    {
        let f = std::fs::File::create(&model_path).unwrap();
        f.set_len(70 * 1024 * 1024).unwrap(); // 70 MiB > 32 MiB object cap
    }
    let m1 = store_all
        .put_binary_file(
            "whisperbook.model_asset",
            ARTIFACT_SCHEMA_VERSION,
            "application/octet-stream",
            &model_path,
        )
        .unwrap();
    let model_path_2 = tmp_model_dir.path().join("large2.onnx");
    {
        let mut f = std::fs::File::create(&model_path_2).unwrap();
        use std::io::Write;
        f.write_all(&[1u8]).unwrap();
        f.set_len(75 * 1024 * 1024).unwrap(); // 75 MiB -> 145 MiB total > old 128 MiB cap!
    }
    let m2 = store_all
        .put_binary_file(
            "whisperbook.model_asset",
            ARTIFACT_SCHEMA_VERSION,
            "application/octet-stream",
            &model_path_2,
        )
        .unwrap();
    let granted_models = Store::granted(
        h.dir.path(),
        &[m1.clone(), m2.clone()],
        StoreLimits::default(),
    );
    assert!(granted_models.verify_binary_stream(&m1).is_ok());
    assert!(granted_models.verify_binary_stream(&m2).is_ok());
}
