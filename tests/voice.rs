use serde_json::{json, Value};
use whisperbook_voice::*;

struct Fixture {
    dir: tempfile::TempDir,
    grants: Vec<ArtifactRef>,
    script: ArtifactRef,
    profile: ExecutionProfile,
}
fn obj(id: &str, v: Value) -> Value {
    let mut v = v;
    v["schema_id"] = json!(format!("whisperbook.{id}"));
    v["schema_version"] = json!(1);
    v
}
impl Fixture {
    fn neural(text: &str, language: &str) -> Self {
        let mut f = Self::new("supertonic3", text, language, "0");
        let models = std::env::var("VOICE_NEURAL_MODELS").expect("set VOICE_NEURAL_MODELS");
        let runtime = std::env::var("VOICE_NEURAL_RUNTIME").expect("set VOICE_NEURAL_RUNTIME");
        let dependency =
            std::env::var("VOICE_NEURAL_DEPENDENCY").expect("set VOICE_NEURAL_DEPENDENCY");
        supertonic::install(
            f.dir.path(),
            models.as_ref(),
            runtime.as_ref(),
            &[dependency.into()],
        )
        .unwrap();
        let mut script = f.get(&f.script);
        let assignment_ref: ArtifactRef =
            serde_json::from_value(script["voice_assignment"].clone()).unwrap();
        let mut assignment = f.get(&assignment_ref);
        let library_ref: ArtifactRef =
            serde_json::from_value(assignment["voice_library"].clone()).unwrap();
        let mut library = f.get(&library_ref);
        let assets = supertonic::assets();
        f.grants.extend(assets.clone());
        f.profile.model_assets = assets.clone();
        f.profile.settings =
            json!({"sample_rate":44100,"num_steps":5,"num_threads":2,"speed":1.0,"seed":42});
        library["voices"][0]["model_assets"] = json!(assets);
        library["voices"][0]["license"] = supertonic::pack()["license"].clone();
        let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
        let library = store.put_json(&library).unwrap();
        f.grants.push(library.clone());
        assignment["voice_library"] = json!(library);
        let assignment = store.put_json(&assignment).unwrap();
        f.grants.push(assignment.clone());
        script["voice_assignment"] = json!(assignment);
        f.script = store.put_json(&script).unwrap();
        f.grants.push(f.script.clone());
        f
    }
    fn piper(text: &str, preset: &str) -> Self {
        let mut f = Self::new("piper-vits", text, "fr", preset);
        let archives = std::env::var("VOICE_PIPER_ARCHIVES").expect("set VOICE_PIPER_ARCHIVES");
        let runtime = std::env::var("VOICE_PIPER_RUNTIME").expect("set VOICE_PIPER_RUNTIME");
        let dependency =
            std::env::var("VOICE_PIPER_DEPENDENCY").expect("set VOICE_PIPER_DEPENDENCY");
        let installed = piper::install(
            f.dir.path(),
            archives.as_ref(),
            runtime.as_ref(),
            &[dependency.into()],
        )
        .unwrap();
        f.profile = serde_json::from_value(installed["profile"].clone()).unwrap();
        f.grants.extend(piper::assets());
        f.rewrite_piper(text, preset);
        f
    }
    fn rewrite_piper(&mut self, text: &str, preset: &str) {
        let mut script = self.get(&self.script);
        let mut reading =
            self.get(&serde_json::from_value(script["reading_book"].clone()).unwrap());
        reading["blocks"][0]["text"] = json!(text);
        let mut assignment =
            self.get(&serde_json::from_value(script["voice_assignment"].clone()).unwrap());
        let mut library =
            self.get(&serde_json::from_value(assignment["voice_library"].clone()).unwrap());
        library["voices"][0]["preset_id"] = json!(preset);
        library["voices"][0]["model_assets"] = json!(piper::assets());
        library["voices"][0]["license"] = piper::pack()["voices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["preset_id"] == preset)
            .unwrap()["license"]
            .clone();
        let store = Store::new(self.dir.path(), self.grants.clone()).unwrap();
        let reading = store.put_json(&reading).unwrap();
        self.grants.push(reading.clone());
        let library = store.put_json(&library).unwrap();
        self.grants.push(library.clone());
        assignment["voice_library"] = json!(library);
        let assignment = store.put_json(&assignment).unwrap();
        self.grants.push(assignment.clone());
        script["reading_book"] = json!(reading);
        script["voice_assignment"] = json!(assignment);
        script["utterances"][0]["text"] = json!(text);
        script["utterances"][0]["range"]["end"] = json!(text.len());
        self.script = store.put_json(&script).unwrap();
        self.grants.push(self.script.clone());
    }
    fn new(engine: &str, text: &str, language: &str, preset: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path(), vec![]).unwrap();
        let mut grants = vec![];
        let mut put = |v: Value| {
            let r = store.put_json(&v).unwrap();
            grants.push(r.clone());
            r
        };
        let reading = put(obj(
            "reading_book",
            json!({"language":language,"blocks":[{"block_id":"b","text":text}]}),
        ));
        let library = put(obj(
            "voice_library",
            json!({"voices":[{"voice_id":"v","engine_id":engine,"preset_id":preset,"language":language,"license":if engine=="system-say"{"Apple system license"}else{"synthetic test fixture"},"model_assets":[]}]}),
        ));
        let cast = put(obj(
            "cast_candidates",
            json!({"mention_sets":[],"candidates":[{"candidate_id":"c","labels":["Alice"],"evidence":[]}]}),
        ));
        let assignment = put(obj(
            "voice_assignment",
            json!({"voice_library":library,"cast_candidates":cast,"assignments":[],"narrator_voice_id":"v"}),
        ));
        let script = put(obj(
            "script",
            json!({"reading_book":reading,"voice_assignment":assignment,"chapter_id":"ch","utterances":[{"utterance_id":"u","block_id":"b","range":{"start":0,"end":text.len()},"text":text,"speaker_kind":"narrator","voice_id":"v","pause_after_ms":50}]}),
        ));
        let profile = ExecutionProfile {
            profile_id: format!("{engine}-v1"),
            adapter_id: ADAPTER.into(),
            adapter_version: VERSION.into(),
            model_assets: vec![],
            settings: json!({}),
        };
        Self {
            dir,
            grants,
            script,
            profile,
        }
    }
    fn run(&mut self, op: &str, payload: Value) -> (Result<()>, Vec<Value>) {
        let inv = Invocation {
            execution_id: "exec".into(),
            attempt_id: uuid::Uuid::new_v4().to_string(),
            request: Request {
                operation_id: op.into(),
                operation_version: 1,
                payload,
                input_artifacts: self.grants.clone(),
                required_features: vec![],
                execution_profile: self.profile.clone(),
            },
        };
        let mut events = vec![];
        let result = execute(&inv, self.dir.path(), Limits::default(), |e| events.push(e));
        for e in &events {
            if e["type"] == "artifact" {
                self.grants
                    .push(serde_json::from_value(e["artifact"].clone()).unwrap());
            }
        }
        (result, events)
    }
    fn prepared(&mut self) -> ArtifactRef {
        let (r, events) = self.run(
            "voice.prepare",
            json!({"script":self.script,"utterance_id":"u"}),
        );
        r.unwrap();
        output(&events, "render_request")
    }
    fn get(&self, r: &ArtifactRef) -> Value {
        Store::new(self.dir.path(), self.grants.clone())
            .unwrap()
            .read_json(r)
            .unwrap()
    }
    fn synth(&mut self, r: &ArtifactRef) -> (ArtifactRef, Vec<Value>) {
        let (ok, events) = self.run("voice.synthesize", json!({"render_request":r}));
        ok.unwrap();
        (output(&events, "take"), events)
    }
}

#[test]
#[ignore = "Actual neural EN/FR inference; requires the pinned pack and sherpa-onnx runtime"]
fn actual_supertonic_speech_en_fr() {
    let output_dir = std::env::var("VOICE_SMOKE_OUTPUT").unwrap_or_else(|_| "smoke-output".into());
    std::fs::create_dir_all(&output_dir).unwrap();
    let mut report = vec![];
    for (language, text) in [
        ("en", "The morning light fell across the open book."),
        ("fr", "La lumière du matin éclairait les pages du livre."),
    ] {
        let mut f = Fixture::neural(text, language);
        let started = std::time::Instant::now();
        let render = f.prepared();
        let render_json = f.get(&render);
        assert_eq!(render_json["engine_id"], "supertonic3");
        assert_eq!(render_json["settings"]["sample_rate"], 44100);
        for setting in ["sample_rate", "num_steps", "num_threads", "speed", "seed"] {
            assert_eq!(
                canonical(&render_json["settings"][setting]).unwrap(),
                canonical(&f.profile.settings[setting]).unwrap()
            );
        }
        let (take, events) = f.synth(&render);
        let elapsed = started.elapsed().as_millis();
        let engine_work = f.dir.path().join("engine-work");
        let stage_names = || {
            std::fs::read_dir(&engine_work)
                .unwrap()
                .map(|v| v.unwrap().file_name())
                .collect::<Vec<_>>()
        };
        let stage_before = stage_names();
        let warm_started = std::time::Instant::now();
        let (warm_take, _) = f.synth(&render);
        let warm_ms = warm_started.elapsed().as_millis();
        assert_eq!(
            stage_before,
            stage_names(),
            "Warm utterances reuse the same private model session"
        );
        assert_ne!(f.get(&take)["take_id"], f.get(&warm_take)["take_id"]);
        let take_json = f.get(&take);
        let audio: ArtifactRef = serde_json::from_value(take_json["audio"].clone()).unwrap();
        let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
        let wav_bytes = store.read(&audio).unwrap();
        let mut reader = hound::WavReader::new(std::io::Cursor::new(&wav_bytes)).unwrap();
        let pcm: Vec<i16> = reader.samples::<i16>().map(|v| v.unwrap()).collect();
        assert_eq!(reader.spec().sample_rate, 44100);
        assert!(pcm.len() > 44100 && pcm.iter().any(|x| i32::from(*x).abs() > 100));
        assert!(!events.iter().any(|e| e["type"] == "audio_chunk"));
        f.run(
            "voice.export",
            json!({"script":f.script,"takes":[take],"timings":[],"format":"wav"}),
        )
        .0
        .unwrap();
        let wav_path =
            std::path::Path::new(&output_dir).join(format!("supertonic3-{language}.wav"));
        std::fs::write(wav_path, wav_bytes).unwrap();
        let measurements = measure_audio(&pcm, 44100).unwrap();
        report.push(json!({"measurements":measurements,"quality_observations":events.last().unwrap()["result"]["quality_observations"],"language":language,"text":text,"preset_id":"0","sample_rate":44100,"sample_frames":pcm.len(),"duration_seconds":pcm.len() as f64/44100.0,"prepare_and_synthesis_ms":elapsed,"warm_synthesis_ms":warm_ms,"warm_session_reused":true,"audio_sha256":audio.sha256,"model_pack":supertonic::PACK_ID,"runtime":"sherpa-onnx2.0.1","settings":f.profile.settings,"audio_chunk_events":0,"subjective_quality":"not assessed"}));
        wb_voice_release_models();
        assert!(
            stage_names().is_empty(),
            "Idle release removes private staging files"
        );
    }
    std::fs::write(
        std::path::Path::new(&output_dir).join("supertonic3-smoke.json"),
        serde_json::to_vec_pretty(&report).unwrap(),
    )
    .unwrap();
}
fn output(events: &[Value], id: &str) -> ArtifactRef {
    let id = format!("whisperbook.{id}");
    serde_json::from_value(
        events
            .iter()
            .find(|e| e["type"] == "artifact" && e["artifact"]["schema_id"] == id)
            .unwrap()["artifact"]
            .clone(),
    )
    .unwrap()
}

#[test]
fn bilingual_maps_preserve_utf8_boundaries_and_intent() {
    for (text, want) in [
        ("“Hello…”, she said.", "\"Hello...\", she said."),
        ("« L’été\u{202f}! »", "\" L'été ! \""),
        (
            "\u{feff}Au\u{ad}jourd’hui\u{2028}lʼété\u{200b}.",
            "Aujourd'hui l'été.",
        ),
    ] {
        let (realized, map) = normalize(text, "system-say", 7).unwrap();
        assert_eq!(realized, want);
        for segment in map {
            let r = &segment["reading_range"];
            let e = &segment["engine_range"];
            assert!(text
                .get(
                    r["start"].as_u64().unwrap() as usize - 7
                        ..r["end"].as_u64().unwrap() as usize - 7
                )
                .is_some());
            assert!(realized
                .get(e["start"].as_u64().unwrap() as usize..e["end"].as_u64().unwrap() as usize)
                .is_some());
        }
    }
}
#[test]
fn signal_measurements_handle_full_scale_negative_pcm_and_report_exact_metrics() {
    let measured = measure_audio(&[i16::MIN, 0, 32, 32767], 8000).unwrap();
    assert_eq!(measured.sample_frames, 4);
    assert_eq!(measured.duration_seconds, 0.0005);
    assert_eq!(measured.peak, 1.0);
    assert_eq!(measured.silence_fraction, 0.5);
    assert_eq!(measured.clipping_fraction, 0.5);
    assert!(measured.rms.is_finite() && measured.rms > 0.7);
    assert!(measure_audio(&[], 44100).is_err());
    assert!(measure_audio(&[0], 0).is_err());
    let mut f = Fixture::new("diagnostic", "Signal measurement.", "en", "tone");
    let render = f.prepared();
    let (_, events) = f.synth(&render);
    assert!(events.last().unwrap()["result"]["quality_observations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|q| q["code"] == "audio_signal_measurements"));
}
#[test]
fn synthesis_stores_only_its_take_and_wav_and_takes_have_attempt_identity() {
    let mut f = Fixture::new("diagnostic", "Bonjour le monde !", "fr", "tone");
    let render = f.prepared();
    let objects = |f: &Fixture| {
        std::fs::read_dir(f.dir.path().join("objects"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before = objects(&f);
    let (take, events) = f.synth(&render);
    let types: Vec<_> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["progress", "artifact", "artifact", "completed"]);
    for (seq, e) in events.iter().enumerate() {
        assert_eq!(e["sequence"], seq);
    }
    let take_json = f.get(&take);
    let audio: ArtifactRef = serde_json::from_value(take_json["audio"].clone()).unwrap();
    assert_eq!(audio.media_type, "audio/wav");
    // The passage's audio is stored once: the store gains its take and its WAV, nothing else.
    // Until 1.1.4 it also gained one audio/pcm object per 0.2 s, here two.
    let mut expected = vec![take.sha256.clone(), audio.sha256.clone()];
    expected.sort();
    assert_eq!(
        objects(&f).difference(&before).cloned().collect::<Vec<_>>(),
        expected
    );
    let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
    let wav = hound::WavReader::new(std::io::Cursor::new(store.read(&audio).unwrap())).unwrap();
    let rate = take_json["sample_rate"].as_u64().unwrap();
    assert_eq!(u64::from(wav.spec().sample_rate), rate);
    assert_eq!(take_json["sample_frames"], u64::from(wav.duration()));
    assert!(
        u64::from(wav.duration()) > rate / 5,
        "longer than one former chunk"
    );
    let (take2, _) = f.synth(&render);
    assert_ne!(f.get(&take)["take_id"], f.get(&take2)["take_id"]);
    assert_eq!(
        f.get(&take)["render_request"],
        f.get(&take2)["render_request"]
    );
    assert_eq!(
        events.last().unwrap()["result"]["implementation_provenance"]["diagnostic"],
        true
    );
}
#[test]
fn invalid_profile_rate_and_utf8_ranges_fail() {
    let mut f = Fixture::new("diagnostic", "Été.", "fr", "tone");
    for settings in [
        json!({"sample_rate":0}),
        json!({"rate_wpm":-1}),
        json!({"rate_wpm":1.5}),
        json!({"unknown":1}),
    ] {
        f.profile.settings = settings;
        assert!(f
            .run(
                "voice.prepare",
                json!({"script":f.script,"utterance_id":"u"})
            )
            .0
            .is_err());
    }
    f.profile.settings = json!({});
    let mut script = f.get(&f.script);
    script["utterances"][0]["range"]["start"] = json!(1);
    let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
    f.script = store.put_json(&script).unwrap();
    f.grants.push(f.script.clone());
    assert_eq!(
        f.run(
            "voice.prepare",
            json!({"script":f.script,"utterance_id":"u"})
        )
        .0
        .unwrap_err()
        .code,
        "invalid_range"
    );
    f.profile.profile_id = "imaginary".into();
    assert_eq!(
        f.run(
            "voice.prepare",
            json!({"script":f.script,"utterance_id":"u"})
        )
        .0
        .unwrap_err()
        .code,
        "unsupported_profile"
    );
}
#[test]
fn transitive_grants_hash_and_atomic_existing_objects() {
    let mut f = Fixture::new("diagnostic", "Hello.", "en", "tone");
    let script = f.script.clone();
    f.grants = vec![script.clone()];
    assert_eq!(
        f.run("voice.prepare", json!({"script":script,"utterance_id":"u"}))
            .0
            .unwrap_err()
            .code,
        "undeclared_artifact"
    );
    let store = Store::new(f.dir.path(), vec![]).unwrap();
    let r = store
        .put("whisperbook.audio_bytes", "audio/pcm", b"abc")
        .unwrap();
    assert_eq!(
        store
            .put("whisperbook.audio_bytes", "audio/pcm", b"abc")
            .unwrap(),
        r
    );
    std::fs::write(f.dir.path().join("objects").join(&r.sha256), b"bad").unwrap();
    assert_eq!(
        store
            .put("whisperbook.audio_bytes", "audio/pcm", b"abc")
            .unwrap_err()
            .code,
        "artifact_collision"
    );
    assert_eq!(
        std::fs::read(f.dir.path().join("objects").join(&r.sha256)).unwrap(),
        b"bad"
    );
}
#[test]
fn timing_and_frozen_export_reject_stale_audio() {
    let mut f = Fixture::new("diagnostic", "A single sentence.", "en", "tone");
    let render = f.prepared();
    let (take, _) = f.synth(&render);
    let (ok, events) = f.run("voice.timing", json!({"take":take,"render_request":render}));
    ok.unwrap();
    let timing = output(&events, "timing");
    let (ok, _) = f.run(
        "voice.export",
        json!({"script":f.script,"takes":[take],"timings":[timing],"format":"wav"}),
    );
    ok.unwrap();
    let mut stale = f.get(&timing);
    stale["audio"] = json!(render);
    let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
    let stale = store.put_json(&stale).unwrap();
    f.grants.push(stale.clone());
    assert_eq!(
        f.run(
            "voice.export",
            json!({"script":f.script,"takes":[take],"timings":[stale],"format":"wav"})
        )
        .0
        .unwrap_err()
        .code,
        "stale_timing"
    );
    let mut script = f.get(&f.script);
    script["utterances"][0]["voice_id"] = json!("missing");
    let changed = store.put_json(&script).unwrap();
    f.grants.push(changed.clone());
    assert_eq!(
        f.run(
            "voice.export",
            json!({"script":changed,"takes":[take],"timings":[],"format":"wav"})
        )
        .0
        .unwrap_err()
        .code,
        "unsupported_voice"
    );
}
#[test]
fn a_passage_take_is_timed_and_exported() {
    let mut f = Fixture::new("diagnostic", "One. Two. Three.", "en", "tone");
    let render = f.prepared();
    let (take, _) = f.synth(&render);
    let (ok, events) = f.run("voice.timing", json!({"take":take,"render_request":render}));
    ok.unwrap();
    let timing = output(&events, "timing");
    let t = f.get(&timing);
    // Estimated from the share of characters, and labelled so: never a measured alignment.
    assert_eq!(t["method"], "sentence-share-estimate");
    assert_eq!(t["confidence"], 0.0);
    assert_eq!(t["granularity"], "sentence");
    assert_eq!(t["intervals"].as_array().unwrap().len(), 3);
    let (ok, _) = f.run(
        "voice.export",
        json!({"script":f.script,"takes":[take],"timings":[timing],"format":"wav"}),
    );
    ok.unwrap();
}
#[test]
fn suggestion_uses_only_frozen_library() {
    let mut f = Fixture::new("diagnostic", "Hello.", "en", "tone");
    let script = f.get(&f.script);
    let assignment = f.get(&serde_json::from_value(script["voice_assignment"].clone()).unwrap());
    let (ok,events)=f.run("voice.suggest",json!({"cast_candidates":assignment["cast_candidates"],"voice_library":assignment["voice_library"]}));
    ok.unwrap();
    let v = f.get(&output(&events, "voice_assignment"));
    assert_eq!(v["narrator_voice_id"], "v");
    assert_eq!(v["assignments"][0]["candidate_id"], "c");
}
#[test]
fn android_prepare_has_pinned_native_state() {
    let mut f = Fixture::new("android-system-tts", "Bonjour !", "fr", "installed-fr");
    f.profile.settings = json!({"platform_voice_fingerprint":"fr-fr-x-system/offline","system_engine_version":"test-1","sample_rate":22050});
    let render = f.prepared();
    assert_eq!(f.get(&render)["engine_id"], "android-system-tts");
    assert_eq!(
        f.run("voice.synthesize", json!({"render_request":render}))
            .0
            .unwrap_err()
            .code,
        "unsupported_operation"
    );
}
#[test]
fn cancellation_emits_terminal_cancelled() {
    let f = Fixture::new("diagnostic", "Hello.", "en", "tone");
    let limits = Limits::default();
    limits
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let inv = Invocation {
        execution_id: "e".into(),
        attempt_id: "a".into(),
        request: Request {
            operation_id: "voice.prepare".into(),
            operation_version: 1,
            payload: json!({"script":f.script,"utterance_id":"u"}),
            input_artifacts: f.grants,
            required_features: vec![],
            execution_profile: f.profile,
        },
    };
    let mut events = vec![];
    assert!(execute(&inv, f.dir.path(), limits, |e| events.push(e)).is_err());
    assert_eq!(events.last().unwrap()["type"], "cancelled");
}
#[test]
#[cfg(target_os = "macos")]
#[ignore = "Explicit system-licensed EN/FR speech smoke; run with --ignored"]
fn actual_system_speech_en_fr() {
    let out = std::env::var_os("VOICE_SMOKE_OUTPUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("whisperbook-voice-speech"));
    std::fs::create_dir_all(&out).unwrap();
    for (lang, preset, text) in [
        (
            "en",
            "Samantha",
            "Hello. This is an actual local speech synthesis test.",
        ),
        (
            "fr",
            "Thomas",
            "Bonjour. Ceci est un test de synthèse vocale locale.",
        ),
    ] {
        let mut f = Fixture::new("system-say", text, lang, preset);
        let render = f.prepared();
        let (take, events) = f.synth(&render);
        let t = f.get(&take);
        let audio: ArtifactRef = serde_json::from_value(t["audio"].clone()).unwrap();
        let bytes = Store::new(f.dir.path(), f.grants.clone())
            .unwrap()
            .read(&audio)
            .unwrap();
        assert!(bytes.len() > 22050);
        let mut wav = hound::WavReader::new(std::io::Cursor::new(&bytes)).unwrap();
        assert!(wav
            .samples::<i16>()
            .any(|v| i32::from(v.unwrap()).abs() > 100));
        std::fs::write(out.join(format!("{lang}.wav")), bytes).unwrap();
        std::fs::write(
            out.join(format!("{lang}-events.ndjson")),
            events.iter().map(|e| format!("{e}\n")).collect::<String>(),
        )
        .unwrap();
        std::fs::write(
            out.join(format!("{lang}-take.json")),
            canonical(&t).unwrap(),
        )
        .unwrap();
        assert_eq!(
            events.last().unwrap()["result"]["implementation_provenance"]["diagnostic"],
            false
        );
    }
}

#[test]
fn external_native_is_pinned_and_enforces_process_deadlines() {
    let mut f = Fixture::new(
        "external-native",
        "Native adapter fixture.",
        "en",
        "fixture",
    );
    let mut bytes = std::io::Cursor::new(Vec::new());
    {
        let mut writer = hound::WavWriter::new(
            &mut bytes,
            hound::WavSpec {
                channels: 1,
                sample_rate: 22050,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for i in 0..2205 {
            writer
                .write_sample(if i % 2 == 0 { 500_i16 } else { -500_i16 })
                .unwrap();
        }
        writer.finalize().unwrap();
    }
    let source = f.dir.path().join("native_fixture.rs");
    let executable = f.dir.path().join("native-fixture");
    std::fs::write(
        &source,
        format!(
            "use std::io::Write; fn main() {{ let mut bytes = {:?}; if std::env::args().nth(1).is_some() {{ bytes[44..].fill(0); }} std::io::stdout().write_all(&bytes).unwrap(); }}",
            bytes.into_inner()
        ),
    )
    .unwrap();
    assert!(std::process::Command::new("rustc")
        .arg(&source)
        .arg("-o")
        .arg(&executable)
        .status()
        .unwrap()
        .success());
    let profiles = f.dir.path().join("profiles");
    std::fs::create_dir(&profiles).unwrap();
    let mut config = json!({"executable":executable,"executable_sha256":sha(&std::fs::read(&executable).unwrap()),"args":[],"license":"Synthetic audio adapter protocol fixture, not speech","languages":["en"],"preset_ids":["fixture"],"model_sha256":[]});
    std::fs::write(
        profiles.join("external-native-v1.json"),
        canonical(&config).unwrap(),
    )
    .unwrap();
    let render = f.prepared();
    let (take, _) = f.synth(&render);
    assert_eq!(f.get(&take)["sample_frames"], 2205);
    config["args"] = json!(["silent"]);
    std::fs::write(
        profiles.join("external-native-v1.json"),
        canonical(&config).unwrap(),
    )
    .unwrap();
    let silent_render = f.prepared();
    let (failed, events) = f.run("voice.synthesize", json!({"render_request":silent_render}));
    assert_eq!(failed.unwrap_err().code, "audio_quality");
    assert_eq!(events.last().unwrap()["error"]["code"], "unavailable");
    assert_eq!(events.last().unwrap()["error"]["retryable"], true);
    assert!(!events
        .iter()
        .any(|e| e["type"] == "audio_chunk" || e["type"] == "artifact"));
    config["args"] = json!([]);
    config["executable_sha256"] = json!("0".repeat(64));
    std::fs::write(
        profiles.join("external-native-v1.json"),
        canonical(&config).unwrap(),
    )
    .unwrap();
    assert_eq!(
        f.run("voice.synthesize", json!({"render_request":render}))
            .0
            .unwrap_err()
            .code,
        "profile_drift"
    );
    config["executable"] = json!("/bin/sleep");
    config["executable_sha256"] = json!(sha(&std::fs::read("/bin/sleep").unwrap()));
    config["args"] = json!(["3"]);
    std::fs::write(
        profiles.join("external-native-v1.json"),
        canonical(&config).unwrap(),
    )
    .unwrap();
    let render = f.prepared();
    let inv = Invocation {
        execution_id: "e".into(),
        attempt_id: "a".into(),
        request: Request {
            operation_id: "voice.synthesize".into(),
            operation_version: 1,
            payload: json!({"render_request":render}),
            input_artifacts: f.grants.clone(),
            required_features: vec![],
            execution_profile: f.profile.clone(),
        },
    };
    let limits = Limits {
        max_engine_ms: 30,
        ..Default::default()
    };
    let started = std::time::Instant::now();
    assert_eq!(
        execute(&inv, f.dir.path(), limits, |_| {})
            .unwrap_err()
            .code,
        "limit_exceeded"
    );
    assert!(started.elapsed().as_secs() < 2);
}
#[test]
fn forged_render_cannot_override_frozen_script() {
    let mut f = Fixture::new("diagnostic", "Original.", "en", "tone");
    let render = f.prepared();
    let mut forged = f.get(&render);
    forged["engine_text"] = json!("Different.");
    forged["settings"]
        .as_object_mut()
        .unwrap()
        .remove("effective_key");
    forged["settings"]["effective_key"] = json!(sha(&canonical(&forged).unwrap()));
    let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
    let r = store.put_json(&forged).unwrap();
    f.grants.push(r.clone());
    assert_eq!(
        f.run("voice.synthesize", json!({"render_request":r}))
            .0
            .unwrap_err()
            .code,
        "invalid_render"
    );
}

#[test]
fn effective_identity_reuses_across_provenance_and_logical_voice_renames() {
    let mut f = Fixture::new("diagnostic", "Same semantic sentence.", "en", "tone");
    let original = f.prepared();
    let original_json = f.get(&original);
    let (take, _) = f.synth(&original);
    let mut script = f.get(&f.script);
    let assignment_ref: ArtifactRef =
        serde_json::from_value(script["voice_assignment"].clone()).unwrap();
    let mut assignment = f.get(&assignment_ref);
    let library_ref: ArtifactRef =
        serde_json::from_value(assignment["voice_library"].clone()).unwrap();
    let mut library = f.get(&library_ref);
    library["voices"][0]["voice_id"] = json!("renamed-logical-voice");
    let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
    let library = store.put_json(&library).unwrap();
    f.grants.push(library.clone());
    assignment["voice_library"] = json!(library);
    assignment["narrator_voice_id"] = json!("renamed-logical-voice");
    let assignment = store.put_json(&assignment).unwrap();
    f.grants.push(assignment.clone());
    script["voice_assignment"] = json!(assignment);
    script["chapter_id"] = json!("unrelated-chapter-display-update");
    script["utterances"][0]["voice_id"] = json!("renamed-logical-voice");
    script["utterances"][0]["utterance_id"] = json!("renamed-script-local-id");
    f.script = store.put_json(&script).unwrap();
    f.grants.push(f.script.clone());
    let (ok, events) = f.run(
        "voice.prepare",
        json!({"script":f.script,"utterance_id":"renamed-script-local-id"}),
    );
    ok.unwrap();
    let new_render = output(&events, "render_request");
    assert_ne!(original, new_render);
    assert_eq!(
        original_json["settings"]["effective_key"],
        f.get(&new_render)["settings"]["effective_key"]
    );
    f.run(
        "voice.export",
        json!({"script":f.script,"takes":[take],"timings":[],"format":"wav"}),
    )
    .0
    .unwrap();
    f.profile.settings = json!({"variant_id":"explicit-regenerate-2"});
    let (ok, events) = f.run(
        "voice.prepare",
        json!({"script":f.script,"utterance_id":"renamed-script-local-id"}),
    );
    ok.unwrap();
    assert_ne!(
        original_json["settings"]["effective_key"],
        f.get(&output(&events, "render_request"))["settings"]["effective_key"]
    );
}
#[test]
fn malformed_json_and_c_abi_return_parseable_failure_events() {
    let dir = tempfile::tempdir().unwrap();
    let mut events = vec![];
    assert_eq!(
        execute_json("{", dir.path(), Limits::default(), |v| events.push(v))
            .unwrap_err()
            .code,
        "invalid_request"
    );
    assert_eq!(events[0]["sequence"], 0);
    assert_eq!(events[0]["type"], "failed");
    let path = std::ffi::CString::new(dir.path().to_str().unwrap()).unwrap();
    let input = std::ffi::CString::new("{\"execution_id\":\"e\",\"attempt_id\":\"a\"}").unwrap();
    unsafe {
        let ptr = wb_voice_call(path.as_ptr(), input.as_ptr());
        let text = std::ffi::CStr::from_ptr(ptr).to_str().unwrap();
        let event: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(event["execution_id"], "e");
        assert_eq!(event["type"], "failed");
        wb_voice_free(ptr);
    }
}

#[test]
fn explicit_unsupported_pronunciation_context_and_constraints_fail_honestly() {
    for field in ["pronunciations", "context", "constraints"] {
        let mut f = Fixture::new("diagnostic", "Original.", "en", "tone");
        let mut script = f.get(&f.script);
        let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
        let semantics=store.put_json(&obj("pronunciation_intents",json!({"entries":[{"intent_id":"p","written":"Original","spoken":"Different","language":"en"}]}))).unwrap();
        f.grants.push(semantics.clone());
        script[field] = if field == "context" {
            json!([semantics])
        } else {
            json!(semantics)
        };
        f.script = store.put_json(&script).unwrap();
        f.grants.push(f.script.clone());
        let (result, events) = f.run(
            "voice.prepare",
            json!({"script":f.script,"utterance_id":"u"}),
        );
        assert_eq!(result.unwrap_err().code, "unsupported_semantics");
        assert_eq!(events.last().unwrap()["error"]["code"], "unsupported");
        assert!(!events.iter().any(|e| e["type"] == "artifact"));
    }
    let mut f = Fixture::new("diagnostic", "Original.", "en", "tone");
    let mut script = f.get(&f.script);
    let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
    let empty = store
        .put_json(&obj("pronunciation_intents", json!({"entries":[]})))
        .unwrap();
    f.grants.push(empty.clone());
    script["pronunciations"] = json!(empty);
    script["context"] = json!([]);
    f.script = store.put_json(&script).unwrap();
    f.grants.push(f.script.clone());
    f.prepared();
}
#[test]
fn export_rejects_backwards_text_ranges_and_unjustified_boundary_confidence() {
    let mut f = Fixture::new("diagnostic", "A sentence.", "en", "tone");
    let render = f.prepared();
    let (take, _) = f.synth(&render);
    let (result, events) = f.run("voice.timing", json!({"take":take,"render_request":render}));
    result.unwrap();
    let timing_ref = output(&events, "timing");
    let timing = f.get(&timing_ref);
    assert_eq!(timing["confidence"], 0.0);
    let cases = [
        (
            "backwards_text",
            json!({"intervals":[{"text_range":{"start":5,"end":8},"start_frame":0,"end_frame":100},{"text_range":{"start":0,"end":3},"start_frame":100,"end_frame":200}]}),
        ),
        ("confidence", json!({"confidence":0.5})),
        ("negative_confidence", json!({"confidence":-0.1})),
        ("granularity", json!({"granularity":"phoneme"})),
    ];
    for (name, changes) in cases {
        let mut invalid = timing.clone();
        for (key, value) in changes.as_object().unwrap() {
            invalid[key] = value.clone();
        }
        let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
        let invalid = store.put_json(&invalid).unwrap();
        f.grants.push(invalid.clone());
        let (result, events) = f.run(
            "voice.export",
            json!({"script":f.script,"takes":[take],"timings":[invalid],"format":"wav"}),
        );
        assert_eq!(result.unwrap_err().code, "invalid_timing", "{name}");
        assert_eq!(events.last().unwrap()["error"]["code"], "invalid_input");
    }
}

#[test]
fn passage_voice_replacement_keeps_other_take_and_exports_exact_timeline() {
    let mut f = Fixture::new("diagnostic", "One.", "en", "tone");
    let first_render = f.prepared();
    let (first_take, _) = f.synth(&first_render);
    let mut script = f.get(&f.script);
    let assignment_ref: ArtifactRef =
        serde_json::from_value(script["voice_assignment"].clone()).unwrap();
    let mut assignment = f.get(&assignment_ref);
    let library_ref: ArtifactRef =
        serde_json::from_value(assignment["voice_library"].clone()).unwrap();
    let mut library = f.get(&library_ref);
    let mut voice = library["voices"][0].clone();
    voice["voice_id"] = json!("replacement");
    voice["preset_id"] = json!("second-test-preset");
    library["voices"].as_array_mut().unwrap().push(voice);
    let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
    let library_ref = store.put_json(&library).unwrap();
    f.grants.push(library_ref.clone());
    assignment["voice_library"] = json!(library_ref);
    let assignment_ref = store.put_json(&assignment).unwrap();
    f.grants.push(assignment_ref.clone());
    script["voice_assignment"] = json!(assignment_ref);
    let mut second = script["utterances"][0].clone();
    second["utterance_id"] = json!("u2");
    second["voice_id"] = json!("replacement");
    script["utterances"].as_array_mut().unwrap().push(second);
    f.script = store.put_json(&script).unwrap();
    f.grants.push(f.script.clone());
    let retained_render = f.prepared();
    assert_eq!(
        f.get(&first_render)["settings"]["effective_key"],
        f.get(&retained_render)["settings"]["effective_key"]
    );
    let (result, events) = f.run(
        "voice.prepare",
        json!({"script":f.script,"utterance_id":"u2"}),
    );
    result.unwrap();
    let second_render = output(&events, "render_request");
    assert_ne!(
        f.get(&first_render)["settings"]["effective_key"],
        f.get(&second_render)["settings"]["effective_key"]
    );
    let (second_take, _) = f.synth(&second_render);
    let (result, events) = f.run(
        "voice.export",
        json!({"script":f.script,"takes":[first_take,second_take],"timings":[],"format":"wav"}),
    );
    result.unwrap();
    let manifest = f.get(&output(&events, "export_manifest"));
    let audio: ArtifactRef = serde_json::from_value(manifest["audio"].clone()).unwrap();
    let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
    let mut reader =
        hound::WavReader::new(std::io::Cursor::new(store.read(&audio).unwrap())).unwrap();
    let exported: Vec<i16> = reader.samples::<i16>().map(|x| x.unwrap()).collect();
    let mut expected = Vec::new();
    for take in [first_take, second_take] {
        let take = f.get(&take);
        let audio: ArtifactRef = serde_json::from_value(take["audio"].clone()).unwrap();
        let mut reader =
            hound::WavReader::new(std::io::Cursor::new(store.read(&audio).unwrap())).unwrap();
        expected.extend(reader.samples::<i16>().map(|x| x.unwrap()));
        expected.resize(expected.len() + 22050 * 50 / 1000, 0);
    }
    assert_eq!(exported, expected);
}

#[test]
fn suggestion_distributes_compatible_voices_and_reserves_narrator() {
    let mut f = Fixture::new("diagnostic", "Hello.", "en", "tone");
    let script = f.get(&f.script);
    let assignment = f.get(&serde_json::from_value(script["voice_assignment"].clone()).unwrap());
    let library_ref: ArtifactRef =
        serde_json::from_value(assignment["voice_library"].clone()).unwrap();
    let mut library = f.get(&library_ref);
    for (id, language) in [
        ("character-1", "en-GB"),
        ("french", "fr"),
        ("character-2", "en"),
    ] {
        let mut voice = library["voices"][0].clone();
        voice["voice_id"] = json!(id);
        voice["language"] = json!(language);
        library["voices"].as_array_mut().unwrap().push(voice);
    }
    let mut cast = f.get(&serde_json::from_value(assignment["cast_candidates"].clone()).unwrap());
    cast["candidates"] = json!([{"candidate_id":"z"},{"candidate_id":"a"},{"candidate_id":"m"}]);
    let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
    let library_ref = store.put_json(&library).unwrap();
    let cast_ref = store.put_json(&cast).unwrap();
    f.grants.extend([library_ref.clone(), cast_ref.clone()]);
    let (result, events) = f.run(
        "voice.suggest",
        json!({"cast_candidates":cast_ref,"voice_library":library_ref}),
    );
    result.unwrap();
    let suggestion = f.get(&output(&events, "voice_assignment"));
    assert_eq!(suggestion["narrator_voice_id"], "v");
    assert_eq!(
        suggestion["assignments"],
        json!([
            {"speaker_kind":"candidate","candidate_id":"a","voice_id":"character-1"},
            {"speaker_kind":"candidate","candidate_id":"m","voice_id":"character-2"},
            {"speaker_kind":"candidate","candidate_id":"z","voice_id":"character-1"}
        ])
    );
    f.profile.adapter_version = LEGACY_VERSION.into();
    let (result, events) = f.run(
        "voice.suggest",
        json!({"cast_candidates":cast_ref,"voice_library":library_ref}),
    );
    result.unwrap();
    let legacy = f.get(&output(&events, "voice_assignment"));
    assert_eq!(legacy["assignments"][0]["candidate_id"], "z");
    assert!(legacy["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a["voice_id"] == "v"));
}

#[test]
fn duplicate_script_ids_and_bounded_export_fail_before_publication() {
    let mut f = Fixture::new("diagnostic", "A sentence.", "en", "tone");
    let render = f.prepared();
    let (take, _) = f.synth(&render);
    let invocation = Invocation {
        execution_id: "bounded-export".into(),
        attempt_id: "attempt".into(),
        request: Request {
            operation_id: "voice.export".into(),
            operation_version: 1,
            payload: json!({"script":f.script,"takes":[take],"timings":[],"format":"wav"}),
            input_artifacts: f.grants.clone(),
            required_features: vec![],
            execution_profile: f.profile.clone(),
        },
    };
    let mut events = Vec::new();
    let failure = execute(
        &invocation,
        f.dir.path(),
        Limits {
            max_audio_frames: 100,
            ..Default::default()
        },
        |e| events.push(e),
    )
    .unwrap_err();
    assert_eq!(failure.code, "limit_exceeded");
    assert!(!events.iter().any(|e| e["type"] == "artifact"));
    let mut script = f.get(&f.script);
    let duplicate = script["utterances"][0].clone();
    script["utterances"].as_array_mut().unwrap().push(duplicate);
    let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
    f.script = store.put_json(&script).unwrap();
    f.grants.push(f.script.clone());
    assert_eq!(
        f.run(
            "voice.prepare",
            json!({"script":f.script,"utterance_id":"u"})
        )
        .0
        .unwrap_err()
        .code,
        "invalid_request"
    );
}

#[test]
fn legacy_profile_preserves_realization_and_take_export_across_upgrade() {
    let mut f = Fixture::new("diagnostic", "Legacy unchanged.", "en", "tone");
    f.profile.adapter_version = LEGACY_VERSION.into();
    let render = f.prepared();
    let rendered = f.get(&render);
    let map_ref: ArtifactRef =
        serde_json::from_value(rendered["realized_text_map"].clone()).unwrap();
    assert_eq!(
        f.get(&map_ref)["realization_version"],
        "diagnostic-typography-v1"
    );
    let (take, _) = f.synth(&render);
    f.run(
        "voice.export",
        json!({"script":f.script,"takes":[take],"timings":[],"format":"wav"}),
    )
    .0
    .unwrap();
    assert!(describe()["operations"][0]["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["adapter_version"] == LEGACY_VERSION));
    f.profile.adapter_version = VERSION.into();
    let current = f.prepared();
    assert_ne!(
        rendered["settings"]["effective_key"],
        f.get(&current)["settings"]["effective_key"]
    );
}

#[test]
#[ignore = "Actual twenty neural EN/FR preset runs; requires pinned models and runtime"]
fn actual_supertonic_all_presets_en_fr() {
    let output_dir = std::env::var("VOICE_SMOKE_OUTPUT").unwrap_or_else(|_| "smoke-output".into());
    std::fs::create_dir_all(&output_dir).unwrap();
    let mut report = vec![];
    for (language, text) in [
        ("en", "The morning light fell across the open book."),
        ("fr", "La lumière du matin éclairait les pages du livre."),
    ] {
        let mut f = Fixture::neural(text, language);
        for preset in 0..10 {
            let mut script = f.get(&f.script);
            let assignment_ref: ArtifactRef =
                serde_json::from_value(script["voice_assignment"].clone()).unwrap();
            let mut assignment = f.get(&assignment_ref);
            let library_ref: ArtifactRef =
                serde_json::from_value(assignment["voice_library"].clone()).unwrap();
            let mut library = f.get(&library_ref);
            library["voices"][0]["preset_id"] = json!(preset.to_string());
            let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
            let library_ref = store.put_json(&library).unwrap();
            f.grants.push(library_ref.clone());
            assignment["voice_library"] = json!(library_ref);
            let assignment_ref = store.put_json(&assignment).unwrap();
            f.grants.push(assignment_ref.clone());
            script["voice_assignment"] = json!(assignment_ref);
            f.script = store.put_json(&script).unwrap();
            f.grants.push(f.script.clone());
            let render = f.prepared();
            let started = std::time::Instant::now();
            let (take, events) = f.synth(&render);
            let elapsed = started.elapsed().as_millis();
            let take = f.get(&take);
            let audio: ArtifactRef = serde_json::from_value(take["audio"].clone()).unwrap();
            let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
            let wav = store.read(&audio).unwrap();
            let mut reader = hound::WavReader::new(std::io::Cursor::new(&wav)).unwrap();
            let pcm = reader
                .samples::<i16>()
                .map(|x| x.unwrap())
                .collect::<Vec<_>>();
            let measurements = measure_audio(&pcm, reader.spec().sample_rate).unwrap();
            assert!(measurements.duration_seconds > 0.5 && measurements.duration_seconds < 60.0);
            assert!(!events.iter().any(|e| e["type"] == "audio_chunk"));
            std::fs::write(
                std::path::Path::new(&output_dir).join(format!("preset-{preset}-{language}.wav")),
                wav,
            )
            .unwrap();
            report.push(json!({"language":language,"preset_id":preset.to_string(),"text":text,"measurements":measurements,"synthesis_ms":elapsed,"audio_sha256":audio.sha256,"audio_chunk_events":0,"quality_observations":events.last().unwrap()["result"]["quality_observations"],"subjective_quality":"not assessed"}));
        }
        wb_voice_release_models();
    }
    std::fs::write(
        std::path::Path::new(&output_dir).join("all-presets-smoke.json"),
        serde_json::to_vec_pretty(&report).unwrap(),
    )
    .unwrap();
}

#[test]
fn abbreviation_and_decimal_utterances_have_exact_coarse_timing() {
    for (language, text) in [
        ("en", "Mr. Bond arrived."),
        ("en", "Mrs. Bond and Ms. Jones met Dr. Smith."),
        ("en", "Prof. Smith lives near St. Ives."),
        ("en", "The value is 3.14."),
        ("en", "The value is -3.14 and 2.71."),
        ("en", "\"Mr. Bond arrived.\""),
        ("fr", "Mme. Martin arrive."),
        ("fr", "M. Dupont et Mlle. Martin arrivent."),
        ("fr", "« Mme. Martin mesure 3.14 mètres. »"),
    ] {
        let mut f = Fixture::new("diagnostic", text, language, "tone");
        let render = f.prepared();
        let (take, _) = f.synth(&render);
        let (result, events) = f.run("voice.timing", json!({"take":take,"render_request":render}));
        result.unwrap_or_else(|e| panic!("{text:?}: {e}"));
        let timing = f.get(&output(&events, "timing"));
        assert_eq!(timing["method"], "utterance-boundary");
        assert_eq!(timing["confidence"], 0.0);
        assert_eq!(timing["intervals"][0]["start_frame"], 0);
        assert_eq!(
            timing["intervals"][0]["end_frame"],
            f.get(&take)["sample_frames"]
        );
        assert_eq!(timing["intervals"][0]["text_range"]["end"], text.len());
    }
    for text in [
        "First. Second.",
        "Mr. Bond arrived. Mrs. Bond left.",
        "The value is 3.14. Next value.",
        "Première phrase ! Deuxième phrase.",
        "Wait... Then continue.",
    ] {
        assert_eq!(timing_outcome(text, "en"), "passage", "{text}");
    }
}

/// The code voice.timing answers for `text` in `language`: "timed" when it times it as one
/// sentence covering the whole take, "passage" when it estimates one interval per sentence
/// that together tile the text and the take.
fn timing_outcome(text: &str, language: &str) -> String {
    let mut f = Fixture::new("diagnostic", text, language, "tone");
    let render = f.prepared();
    let (take, _) = f.synth(&render);
    let (result, events) = f.run("voice.timing", json!({"take":take,"render_request":render}));
    if let Err(e) = result {
        return e.code;
    }
    let timing = f.get(&output(&events, "timing"));
    assert_eq!(timing["granularity"], "sentence", "{text:?}");
    let intervals = timing["intervals"].as_array().unwrap();
    if intervals.len() > 1 {
        assert_eq!(timing["method"], "sentence-share-estimate", "{text:?}");
        assert_eq!(timing["confidence"], 0.0, "{text:?}");
        assert_eq!(intervals[0]["text_range"]["start"], 0, "{text:?}");
        for pair in intervals.windows(2) {
            assert_eq!(
                pair[0]["text_range"]["end"], pair[1]["text_range"]["start"],
                "{text:?}"
            );
            assert_eq!(pair[0]["end_frame"], pair[1]["start_frame"], "{text:?}");
        }
        let last = intervals.last().unwrap();
        assert_eq!(last["text_range"]["end"], text.len(), "{text:?}");
        assert_eq!(last["end_frame"], f.get(&take)["sample_frames"], "{text:?}");
        return "passage".into();
    }
    assert_eq!(
        timing["intervals"][0]["text_range"]["end"],
        text.len(),
        "{text:?}"
    );
    assert_eq!(
        timing["intervals"][0]["end_frame"],
        f.get(&take)["sample_frames"],
        "{text:?}"
    );
    "timed".into()
}

/// A terminator ends a sentence only where whitespace follows it, as Cast cuts sentences,
/// and only when the text after that whitespace does not go on in lower case. The period of
/// an address, a domain, an e-mail address, a decimal or a glued ellipsis ends nothing.
/// All text is synthetic.
#[test]
fn a_sentence_ends_only_where_whitespace_and_a_new_sentence_follow() {
    for (language, text) in [
        // Web addresses and domain names, alone (a front-matter line) or inside a sentence.
        ("en", "www.example.org"),
        ("en", "WWW.EXAMPLE.ORG"),
        ("en", "example.com"),
        ("en", "Visit www.example.org for news."),
        (
            "en",
            "See https://books.example.co.uk/a/b.html?x=1.5 today.",
        ),
        ("fr", "Rendez-vous sur exemple.fr."),
        ("en", "(www.example.org)"),
        // E-mail addresses.
        ("en", "reader@example.com"),
        ("en", "Write to first.last@mail.example.net."),
        // Abbreviations: a known title, or a period the sentence goes on after.
        ("en", "We met Dr. Smith at noon."),
        ("en", "Bring fruit, e.g. apples or pears."),
        ("en", "Bring fruit, i.e. apples, and so on, etc. and more."),
        ("en", "The U.S.A. delegation arrived."),
        // Decimals and dotted numbers.
        ("en", "It weighs 2.5 kg and costs 10.99."),
        ("en", "Version 1.2.3 is out."),
        ("en", "Only .5 remains."),
        // Ellipses: trailing, glued, or with the sentence going on in lower case.
        ("en", "And then..."),
        ("en", "And then\u{2026}"),
        ("en", "Well...maybe not."),
        ("en", "Wait\u{2026}what?"),
        ("en", "He paused... then went on."),
        ("en", "He paused\u{2026} then went on."),
        // Dialogue whose sentence goes on after the closing quote.
        ("en", "\u{201c}Stop!\u{201d} he cried."),
        ("fr", "\u{ab} Viens ! \u{bb} dit-elle."),
        ("fr", "Tu viens ?"),
        ("en", "\"Really?!\""),
        // Cast cuts after closing quotes, never after a closing bracket: one utterance.
        ("en", "(He left.) Then she came."),
        ("en", "He nodded (yes!) and left."),
    ] {
        assert_eq!(timing_outcome(text, language), "timed", "{text:?}");
    }
    for (language, text) in [
        ("en", "First. Second."),
        ("en", "Is it? Yes!"),
        ("en", "Visit example.com. Then leave."),
        ("en", "Write to reader@example.com. We reply."),
        ("en", "It costs 3.50. That is cheap."),
        ("en", "Wait... Then continue."),
        ("en", "Wait\u{2026} Then continue."),
        ("en", "He left. 5 people stayed."),
        ("en", "\u{201c}Stop!\u{201d} She ran."),
        ("en", "\"Go.\" \"Now,\" she said."),
        ("en", "He left. (Then she came.)"),
        ("fr", "Il part. \u{ab} Viens ! \u{bb} dit-elle."),
        ("fr", "Tu viens ? Oui."),
        ("fr", "Il part. \u{2014} Et toi ?"),
    ] {
        assert_eq!(timing_outcome(text, language), "passage", "{text:?}");
    }
}

#[test]
#[ignore = "Actual neural EN/FR abbreviation/decimal prepare→timing→export roundtrip"]
fn actual_supertonic_abbreviation_decimal_roundtrip_en_fr() {
    let output_dir = std::env::var("VOICE_SMOKE_OUTPUT").unwrap_or_else(|_| "smoke-output".into());
    std::fs::create_dir_all(&output_dir).unwrap();
    let mut report = vec![];
    for (language, text) in [
        ("en", "Mr. Bond measured 3.14 metres."),
        ("fr", "Mme. Martin mesure 3.14 mètres."),
    ] {
        let mut f = Fixture::neural(text, language);
        let render = f.prepared();
        let (take, events) = f.synth(&render);
        let (result, timing_events) =
            f.run("voice.timing", json!({"take":take,"render_request":render}));
        result.unwrap();
        let timing_ref = output(&timing_events, "timing");
        let timing = f.get(&timing_ref);
        let take_json = f.get(&take);
        assert_eq!(timing["intervals"][0]["start_frame"], 0);
        assert_eq!(
            timing["intervals"][0]["end_frame"],
            take_json["sample_frames"]
        );
        assert_eq!(timing["intervals"][0]["text_range"]["end"], text.len());
        assert_eq!(timing["confidence"], 0.0);
        let (result, export_events) = f.run(
            "voice.export",
            json!({"script":f.script,"takes":[take],"timings":[timing_ref],"format":"wav"}),
        );
        result.unwrap();
        let manifest = f.get(&output(&export_events, "export_manifest"));
        let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
        let audio: ArtifactRef = serde_json::from_value(take_json["audio"].clone()).unwrap();
        let bytes = store.read(&audio).unwrap();
        let mut reader = hound::WavReader::new(std::io::Cursor::new(&bytes)).unwrap();
        let pcm = reader
            .samples::<i16>()
            .map(|x| x.unwrap())
            .collect::<Vec<_>>();
        assert!(!events.iter().any(|e| e["type"] == "audio_chunk"));
        let exported: ArtifactRef = serde_json::from_value(manifest["audio"].clone()).unwrap();
        let export_bytes = store.read(&exported).unwrap();
        let mut export_reader = hound::WavReader::new(std::io::Cursor::new(&export_bytes)).unwrap();
        let exported_pcm = export_reader
            .samples::<i16>()
            .map(|x| x.unwrap())
            .collect::<Vec<_>>();
        let mut expected = pcm.clone();
        expected.resize(expected.len() + 44100 * 50 / 1000, 0);
        assert_eq!(exported_pcm, expected);
        std::fs::write(
            std::path::Path::new(&output_dir).join(format!("abbreviation-decimal-{language}.wav")),
            bytes,
        )
        .unwrap();
        report.push(json!({"language":language,"text":text,"measurements":measure_audio(&pcm,44100).unwrap(),"timing":timing,"audio_chunk_events":0,"export_pcm_plus_exact_pause":true,"subjective_quality":"not assessed"}));
        wb_voice_release_models();
    }
    std::fs::write(
        std::path::Path::new(&output_dir).join("abbreviation-decimal-roundtrip.json"),
        serde_json::to_vec_pretty(&report).unwrap(),
    )
    .unwrap();
}

#[test]
fn reading_normalization_is_explicit_versioned_and_flags_opaque_tokens() {
    let text = "Mme. Martin a lu 12 400 pages en 2026. ID 007";
    let mut f = Fixture::new("android-system-tts", text, "fr", "offline-fr");
    f.profile.settings = json!({"platform_voice_fingerprint":"fixture/offline","system_engine_version":"1","text_normalization":reading::PROFILE});
    let (result, events) = f.run(
        "voice.prepare",
        json!({"script":f.script,"utterance_id":"u"}),
    );
    result.unwrap();
    let render = f.get(&output(&events, "render_request"));
    assert_eq!(
        render["engine_text"],
        "madame Martin a lu douze mille quatre cents pages en deux mille vingt-six. ID 007"
    );
    let map = f.get(&serde_json::from_value(render["realized_text_map"].clone()).unwrap());
    assert_eq!(map["realization_version"], reading::PROFILE);
    assert!(events.last().unwrap()["result"]["quality_observations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|q| q["code"] == "ambiguous_numeric_text"));
    for version in [LEGACY_VERSION, TYPOGRAPHY_VERSION] {
        f.profile.adapter_version = version.into();
        assert_eq!(
            f.run(
                "voice.prepare",
                json!({"script":f.script,"utterance_id":"u"})
            )
            .0
            .unwrap_err()
            .code,
            "unsupported_settings"
        );
        f.profile
            .settings
            .as_object_mut()
            .unwrap()
            .remove("text_normalization");
        let render = f.prepared();
        assert_eq!(f.get(&render)["engine_text"], text);
        f.profile.settings["text_normalization"] = json!(reading::PROFILE);
    }
}

#[test]
#[ignore = "Actual French Piper Siwis/Tom and optional simultaneous Supertonic native model smoke"]
fn actual_piper_reading_profile_roundtrip() {
    let output_dir = std::env::var("VOICE_SMOKE_OUTPUT").unwrap_or_else(|_| "smoke-output".into());
    std::fs::create_dir_all(&output_dir).unwrap();
    let mut english = std::env::var_os("VOICE_NEURAL_MODELS")
        .map(|_| Fixture::neural("Dr. Jones has 12,400 pages in 2026.", "en"));
    if let Some(f) = english.as_mut() {
        f.profile.settings["text_normalization"] = json!(reading::PROFILE);
        let render = f.prepared();
        assert_eq!(
            f.get(&render)["engine_text"],
            "Doctor Jones has twelve thousand four hundred pages in two thousand twenty-six."
        );
        f.synth(&render);
    }
    let mut f = Fixture::piper("Mme. Martin a lu 12 400 pages en 2026.", "siwis");
    let mut report = vec![];
    for preset in ["siwis", "tom"] {
        for (case, text) in [
            ("year-thousands", "Mme. Martin a lu 12 400 pages en 2026."),
            ("decimal-percent", "La masse vaut 4,5 kg, soit 27 %."),
            (
                "years",
                "La première édition date de 1815 et la suivante de 1969.",
            ),
        ] {
            f.rewrite_piper(text, preset);
            let started = std::time::Instant::now();
            let render = f.prepared();
            let rendered = f.get(&render);
            assert!(!rendered["engine_text"]
                .as_str()
                .unwrap()
                .chars()
                .any(|c| c.is_ascii_digit()));
            assert_eq!(rendered["settings"]["output_resampler"], piper::RESAMPLER);
            let (take, events) = f.synth(&render);
            let elapsed = started.elapsed().as_millis();
            let take_json = f.get(&take);
            let (result, timing_events) =
                f.run("voice.timing", json!({"take":take,"render_request":render}));
            result.unwrap();
            let timing = output(&timing_events, "timing");
            let (result, exports) = f.run(
                "voice.export",
                json!({"script":f.script,"takes":[take],"timings":[timing],"format":"wav"}),
            );
            result.unwrap();
            let manifest = f.get(&output(&exports, "export_manifest"));
            let store = Store::new(f.dir.path(), f.grants.clone()).unwrap();
            let audio: ArtifactRef = serde_json::from_value(take_json["audio"].clone()).unwrap();
            let bytes = store.read(&audio).unwrap();
            let mut reader = hound::WavReader::new(std::io::Cursor::new(&bytes)).unwrap();
            assert_eq!(reader.spec().sample_rate, 44100);
            let pcm = reader
                .samples::<i16>()
                .map(|x| x.unwrap())
                .collect::<Vec<_>>();
            let measured = measure_audio(&pcm, 44100).unwrap();
            assert!(measured.duration_seconds > 0.2 && measured.duration_seconds < 60.0);
            assert!(!events.iter().any(|e| e["type"] == "audio_chunk"));
            let exported: ArtifactRef = serde_json::from_value(manifest["audio"].clone()).unwrap();
            let mut reader =
                hound::WavReader::new(std::io::Cursor::new(store.read(&exported).unwrap()))
                    .unwrap();
            let exported = reader
                .samples::<i16>()
                .map(|x| x.unwrap())
                .collect::<Vec<_>>();
            let mut expected = pcm.clone();
            expected.resize(expected.len() + 44100 * 50 / 1000, 0);
            assert_eq!(exported, expected);
            std::fs::write(
                std::path::Path::new(&output_dir).join(format!("piper-{preset}-{case}.wav")),
                bytes,
            )
            .unwrap();
            report.push(json!({"preset_id":preset,"source_text":text,"engine_text":rendered["engine_text"],"measurements":measured,"prepare_and_synthesis_ms":elapsed,"audio_sha256":audio.sha256,"audio_chunk_events":0,"export_pcm_plus_exact_pause":true,"simultaneous_supertonic_loaded":english.is_some(),"quality_observations":events.last().unwrap()["result"]["quality_observations"],"subjective_quality":"not assessed"}));
        }
    }
    wb_voice_release_models();
    // Reuse a persisted SHA-keyed staged archive after an idle engine release.
    f.rewrite_piper("Une reprise après libération du modèle.", "siwis");
    let render = f.prepared();
    f.synth(&render);
    wb_voice_release_models();
    std::fs::write(
        std::path::Path::new(&output_dir).join("piper-reading-roundtrip.json"),
        serde_json::to_vec_pretty(&report).unwrap(),
    )
    .unwrap();
}

/// enfr-reading-v2 reads French titles in English text ("MM. Debienne" → "Messieurs
/// Debienne"); v1 stays as it was. The app pins v2 for a new book only when every operation
/// that lists the book's profile at its adapter version advertises v2 for it
/// (whisperbook-android VoiceReadingPolicy), so describe advertises it beside v1 at this
/// release and at the 1.4.0 the app pins today.
#[test]
fn reading_v2_reads_french_titles_and_is_advertised_beside_v1() {
    for operation in describe()["operations"].as_array().unwrap() {
        let profiles = operation["profiles"].as_array().unwrap();
        for version in [VERSION, "1.4.0"] {
            for id in [supertonic::PROFILE, piper::PROFILE] {
                let named = |policy: &str| {
                    profiles.iter().any(|p| {
                        p["profile_id"] == id
                            && p["adapter_version"] == version
                            && p["settings"]["text_normalization"] == policy
                    })
                };
                assert!(
                    named(reading::PROFILE),
                    "{} {id} {version} v1",
                    operation["operation_id"]
                );
                assert!(
                    named(reading::PROFILE_V2),
                    "{} {id} {version} v2",
                    operation["operation_id"]
                );
            }
        }
        let mut seen = std::collections::HashSet::new();
        assert!(
            profiles.iter().all(|p| seen.insert(p.to_string())),
            "duplicate profile entries"
        );
    }
    let text = "MM. Debienne and M. de Chagny met Mme Giry.";
    let prepare = |policy: &str, version: &str| {
        let mut f = Fixture::new("android-system-tts", text, "en", "offline-en");
        f.profile.adapter_version = version.into();
        f.profile.settings = json!({"platform_voice_fingerprint":"fixture/offline","system_engine_version":"1","text_normalization":policy});
        let (result, events) = f.run(
            "voice.prepare",
            json!({"script":f.script,"utterance_id":"u"}),
        );
        result.map(|_| {
            let render = f.get(&output(&events, "render_request"));
            let map = f.get(&serde_json::from_value(render["realized_text_map"].clone()).unwrap());
            (
                render["engine_text"].clone(),
                map["realization_version"].clone(),
            )
        })
    };
    for version in [VERSION, "1.4.0"] {
        assert_eq!(
            prepare(reading::PROFILE_V2, version).unwrap(),
            (
                json!("Messieurs Debienne and Monsieur de Chagny met Madame Giry."),
                json!(reading::PROFILE_V2)
            )
        );
        assert_eq!(
            prepare(reading::PROFILE, version).unwrap(),
            (json!(text), json!(reading::PROFILE))
        );
    }
    for version in [LEGACY_VERSION, TYPOGRAPHY_VERSION] {
        assert_eq!(
            prepare(reading::PROFILE_V2, version).unwrap_err().code,
            "unsupported_settings"
        );
    }
    assert_eq!(
        prepare("enfr-reading-v9", VERSION).unwrap_err().code,
        "unsupported_settings"
    );
}

/// A book keeps its pinned profile, and every book started with the release labelled 1.1.0
/// is pinned "1.1.0". Such a profile runs on this release as one pinned to it: the same
/// preparation, reading normalization, synthesis and timing, and `describe` advertises it
/// with the same settings. Only the completion provenance names the runtime.
#[test]
fn profiles_pinned_to_the_prior_release_run_unchanged() {
    assert_eq!(
        PRIOR_VERSIONS,
        ["1.1.0", "1.1.1", "1.1.2", "1.3.0", "1.4.0"]
    );
    assert!(!PRIOR_VERSIONS.contains(&VERSION));
    let versions = [
        VERSION,
        PRIOR_VERSIONS[0],
        PRIOR_VERSIONS[1],
        PRIOR_VERSIONS[2],
        PRIOR_VERSIONS[3],
        PRIOR_VERSIONS[4],
    ];
    let text = "Mme. Martin a lu 12 400 pages sur www.exemple.fr en 2026.";
    let prepared = versions.map(|version| {
        let mut f = Fixture::new("android-system-tts", text, "fr", "offline-fr");
        f.profile.adapter_version = version.into();
        f.profile.settings = json!({"platform_voice_fingerprint":"fixture/offline","system_engine_version":"1","text_normalization":reading::PROFILE});
        let (result, events) = f.run(
            "voice.prepare",
            json!({"script":f.script,"utterance_id":"u"}),
        );
        result.unwrap_or_else(|e| panic!("{version}: {e}"));
        let provenance = &events.last().unwrap()["result"]["implementation_provenance"];
        assert_eq!(provenance["adapter_version"], VERSION);
        assert_eq!(provenance["execution_profile"]["adapter_version"], version);
        let render = f.get(&output(&events, "render_request"));
        let map = f.get(&serde_json::from_value(render["realized_text_map"].clone()).unwrap());
        (render["engine_text"].clone(), map["realization_version"].clone())
    });
    assert_eq!(prepared[0], prepared[1]);
    assert_eq!(prepared[0], prepared[2]);
    assert_eq!(prepared[0], prepared[3]);
    assert_eq!(prepared[0], prepared[4]);
    assert_eq!(prepared[0], prepared[5]);
    assert_eq!(prepared[0].1, reading::PROFILE);
    let timed = versions.map(|version| {
        let mut f = Fixture::new("diagnostic", "Visit www.example.org.", "en", "tone");
        f.profile.adapter_version = version.into();
        let render = f.prepared();
        let (take, _) = f.synth(&render);
        let (result, events) = f.run("voice.timing", json!({"take":take,"render_request":render}));
        result.unwrap_or_else(|e| panic!("{version}: {e}"));
        let timing = f.get(&output(&events, "timing"));
        (
            f.get(&take)["sample_frames"].clone(),
            timing["intervals"].clone(),
        )
    });
    assert_eq!(timed[0], timed[1]);
    assert_eq!(timed[0], timed[2]);
    assert_eq!(timed[0], timed[3]);
    for operation in describe()["operations"].as_array().unwrap() {
        let profiles = operation["profiles"].as_array().unwrap();
        let current: Vec<_> = profiles
            .iter()
            .filter(|p| p["adapter_version"] == VERSION)
            .collect();
        assert!(!current.is_empty());
        for profile in current {
            for version in PRIOR_VERSIONS {
                let mut prior = profile.clone();
                prior["adapter_version"] = json!(version);
                assert!(profiles.contains(&prior), "{prior}");
            }
        }
    }
}

#[test]
fn a_reading_book_that_fails_a_check_is_refused_as_when_decoded_whole() {
    // voice.prepare reads its block from the book's bytes; whatever that cannot accept goes
    // through decoding the whole book, so these refusals keep their codes and messages.
    let refused = |block_id: &str, bytes: Vec<u8>, version: u32, settled: bool| {
        let mut f = Fixture::new("diagnostic", "Hello.", "en", "tone");
        let store = Store::new(f.dir.path(), vec![]).unwrap();
        let mut reading = store
            .put("whisperbook.reading_book", "application/json", &bytes)
            .unwrap();
        reading.schema_version = version;
        let mut script = f.get(&f.script);
        script["reading_book"] = json!(reading);
        script["utterances"][0]["block_id"] = json!(block_id);
        f.script = store.put_json(&script).unwrap();
        f.grants.extend([reading, f.script.clone()]);
        if settled {
            std::thread::sleep(std::time::Duration::from_millis(2_300));
        }
        let (result, _) = f.run(
            "voice.prepare",
            json!({"script":f.script,"utterance_id":"u"}),
        );
        let e = result.unwrap_err();
        (e.code, e.message)
    };
    let book = |blocks: Value| {
        canonical(&json!({"schema_id":"whisperbook.reading_book","schema_version":1,"language":"en","blocks":blocks}))
            .unwrap()
    };
    let good = || book(json!([{"block_id":"b","text":"Hello."}]));
    let mut spaced = good();
    spaced.insert(1, b' ');
    let pair = |code: &str, message: &str| (code.to_owned(), message.to_owned());
    for settled in [false, true] {
        assert_eq!(
            refused("missing", good(), 1, settled),
            pair("invalid_range", "Unknown script block")
        );
        assert_eq!(
            refused(
                "b",
                book(json!({"block_id":"b","text":"Hello."})),
                1,
                settled
            ),
            pair("invalid_request", "blocks must be an array")
        );
        assert_eq!(
            refused("b", book(json!([{"block_id":"b","text":7}])), 1, settled),
            pair("invalid_request", "text must be a string")
        );
    }
    // Refused while the closure is checked, before any block is looked for.
    assert_eq!(
        refused("b", spaced, 1, false),
        pair("invalid_artifact", "JSON input is not RFC8785 canonical")
    );
    assert_eq!(
        refused("b", good(), 2, false),
        pair("invalid_artifact", "Invalid reference version or digest")
    );
    let second = canonical(&json!({"schema_id":"whisperbook.reading_book","schema_version":2,"language":"en","blocks":[{"block_id":"b","text":"Hello."}]})).unwrap();
    assert_eq!(
        refused("b", second, 1, false),
        pair("invalid_artifact", "Schema envelope mismatch")
    );
}
