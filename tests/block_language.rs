//! `reading.block_language.v1`: Script version 2 carries one language per utterance and
//! voice.prepare copies it to the render request. Fixtures under tests/fixtures are copies of
//! the contract's examples/block-language files. Only the artifacts voice.prepare dereferences
//! (script, reading_book, voice_assignment, voice_library) exist in the stores below: the
//! segmentation, attribution, cast_candidates and raw_book references inside them stay absent,
//! which must not matter.
use serde_json::{json, Value};
use std::{io::Write, path::Path, process::Stdio};
use whisperbook_voice::*;

const FEATURE: &str = "reading.block_language.v1";
const GRANTS: &str = "grants.dereferenced.v1";
const SCRIPT: &str = include_str!("fixtures/block-language/script.json");
const READING: &str = include_str!("fixtures/block-language/reading_book.json");
const LIBRARY: &str = include_str!("fixtures/block-language/voice_library.json");
const ASSIGNMENT: &str = include_str!("fixtures/block-language/voice_assignment.json");
const REQUEST: &str = include_str!("fixtures/block-language/voice.prepare.json");
const READ_AS_SCRIPT: &str = include_str!("fixtures/block-language/read-as/script.json");
const KEY_CASE: &str = include_str!("fixtures/utterance-language-change.json");
const READ_AS_KEY_CASE: &str = include_str!("fixtures/text-language-retag-read-as.json");
const BASELINE_KEY_CASE: &str = include_str!("fixtures/baseline.json");

struct World {
    dir: tempfile::TempDir,
    grants: Vec<ArtifactRef>,
    script: ArtifactRef,
    profile: ExecutionProfile,
}

fn profile(id: &str) -> ExecutionProfile {
    ExecutionProfile {
        profile_id: id.into(),
        adapter_id: ADAPTER.into(),
        adapter_version: VERSION.into(),
        model_assets: vec![],
        settings: json!({}),
    }
}

impl World {
    /// `engine`/`profile_id`/`preset` describe the voice library; `edit` may change the Script.
    fn new(
        engine: &str,
        profile_id: &str,
        preset: &str,
        edit: impl FnOnce(&mut Value, &mut Value),
    ) -> Self {
        Self::from_script(SCRIPT, engine, profile_id, preset, edit)
    }
    fn from_script(
        script: &str,
        engine: &str,
        profile_id: &str,
        preset: &str,
        edit: impl FnOnce(&mut Value, &mut Value),
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path(), vec![]).unwrap();
        let mut grants = vec![];
        let mut put = |v: &Value| {
            let r = store.put_json(v).unwrap();
            grants.push(r.clone());
            r
        };
        let reading = put(&serde_json::from_str::<Value>(READING).unwrap());
        let mut library: Value = serde_json::from_str(LIBRARY).unwrap();
        for voice in library["voices"].as_array_mut().unwrap() {
            voice["engine_id"] = json!(engine);
            voice["preset_id"] = json!(preset);
            voice["license"] = json!("synthetic test fixture");
        }
        let mut script: Value = serde_json::from_str(script).unwrap();
        edit(&mut script, &mut library);
        let library = put(&library);
        let mut assignment: Value = serde_json::from_str(ASSIGNMENT).unwrap();
        assignment["voice_library"] = json!(library);
        let assignment = put(&assignment);
        script["reading_book"] = json!(reading);
        script["voice_assignment"] = json!(assignment);
        let script = put(&script);
        Self {
            dir,
            grants,
            script,
            profile: profile(profile_id),
        }
    }
    fn diagnostic() -> Self {
        Self::new("diagnostic", "diagnostic-v1", "440hz", |_, _| {})
    }
    fn invocation(&self, op: &str, payload: Value, features: &[&str]) -> Invocation {
        Invocation {
            execution_id: "exec".into(),
            attempt_id: "attempt".into(),
            request: Request {
                operation_id: op.into(),
                operation_version: 1,
                payload,
                input_artifacts: self.grants.clone(),
                required_features: features.iter().map(|f| f.to_string()).collect(),
                execution_profile: self.profile.clone(),
            },
        }
    }
    fn run(&mut self, op: &str, payload: Value, features: &[&str]) -> (Result<()>, Vec<Value>) {
        let inv = self.invocation(op, payload, features);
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
    fn get(&self, r: &Value) -> Value {
        Store::new(self.dir.path(), self.grants.clone())
            .unwrap()
            .read_json(&serde_json::from_value(r.clone()).unwrap())
            .unwrap()
    }
    fn prepare(&mut self, id: &str) -> (Value, Value) {
        let (r, events) = self.run(
            "voice.prepare",
            json!({"script":self.script,"utterance_id":id}),
            &[FEATURE],
        );
        r.unwrap();
        (
            self.artifact(&events, "render_request"),
            self.artifact(&events, "realized_text_map"),
        )
    }
    fn artifact(&self, events: &[Value], schema: &str) -> Value {
        let r = events
            .iter()
            .filter(|e| e["type"] == "artifact")
            .map(|e| e["artifact"].clone())
            .find(|a| a["schema_id"] == format!("whisperbook.{schema}"))
            .unwrap();
        r
    }
    fn objects(&self) -> usize {
        std::fs::read_dir(self.dir.path().join("objects"))
            .unwrap()
            .count()
    }
}

fn artifact_events(events: &[Value]) -> usize {
    events.iter().filter(|e| e["type"] == "artifact").count()
}

#[test]
fn describe_advertises_the_feature_and_exact_versions() {
    let d = describe();
    assert_eq!(d["wire_version"], "1.2.0");
    for op in d["operations"].as_array().unwrap() {
        let id = op["operation_id"].as_str().unwrap();
        let features = op["features"].as_array().unwrap();
        assert_eq!(features.contains(&json!(FEATURE)), id == "voice.prepare");
        assert!(features.contains(&json!(GRANTS)), "{id}");
        assert_eq!(op["languages"], json!(["en", "fr"]));
        let script = op["input_schema_versions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["schema_id"] == "whisperbook.script");
        if id != "voice.suggest" && id != "voice.timing" {
            assert_eq!(script.unwrap()["versions"], json!([1, 2]), "{id}");
        }
        // Everything dereferenced is advertised: voice.prepare reads the reading_book too.
        let inputs: Vec<_> = op["input_schema_versions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["schema_id"].as_str().unwrap())
            .collect();
        if id == "voice.prepare" {
            for needed in [
                "script",
                "reading_book",
                "voice_assignment",
                "voice_library",
            ] {
                assert!(inputs.contains(&format!("whisperbook.{needed}").as_str()));
            }
        }
        if id == "voice.prepare" {
            for out in op["output_schema_versions"].as_array().unwrap() {
                assert_eq!(out["versions"], json!([1]), "{out}");
            }
        }
    }
}

#[test]
fn contract_example_request_prepares_with_the_utterance_language() {
    let mut w = World::diagnostic();
    let example: Value = serde_json::from_str(REQUEST).unwrap();
    let request = &example["request"];
    assert_eq!(request["required_features"], json!([FEATURE]));
    assert_eq!(request["payload"]["script"]["schema_version"], 2);
    let id = request["payload"]["utterance_id"].as_str().unwrap();
    let (render, map) = w.prepare(id);
    let render = w.get(&render);
    assert_eq!(render["schema_version"], 1);
    assert_eq!(render["script"], json!(w.script));
    assert_eq!(render["script"]["schema_version"], 2);
    assert_eq!(render["utterance_id"], "u-s4");
    assert_eq!(render["voice_id"], "hugo");
    assert_eq!(render["engine_text"], "Is this the train to Calais?");
    // The library entry for "hugo" says fr; the utterance says en and wins (no read_as).
    assert_eq!(render["language"], "en");
    assert!(render.get("context").is_none());
    assert_eq!(w.get(&map)["utterance_id"], "u-s4");
    let keys: std::collections::BTreeSet<_> = render
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    for required in [
        "schema_id",
        "schema_version",
        "script",
        "realized_text_map",
        "utterance_id",
        "engine_text",
        "voice_id",
        "engine_id",
        "preset_id",
        "language",
        "model_assets",
        "settings",
        "variant_id",
    ] {
        assert!(keys.contains(required), "{required}");
    }
}

#[test]
fn two_utterances_two_languages_one_multilingual_voice() {
    let mut w = World::diagnostic();
    let (fr, _) = w.prepare("u-s1");
    let (en, _) = w.prepare("u-s2");
    let (fr, en) = (w.get(&fr), w.get(&en));
    // Both utterances use different voices of the same engine whose library language is fr.
    assert_eq!(
        (fr["language"].clone(), en["language"].clone()),
        (json!("fr"), json!("en"))
    );
    assert_eq!(fr["engine_id"], en["engine_id"]);
    // Same voice, different utterance languages.
    let (u3, _) = w.prepare("u-s3");
    let (u4, _) = w.prepare("u-s4");
    assert_eq!(w.get(&u3)["voice_id"], "narratrice");
    assert_eq!(w.get(&u3)["language"], "fr");
    assert_eq!(w.get(&u4)["language"], "en");
}

#[test]
fn retagging_only_the_language_changes_the_synthesis_key() {
    let key = |language: &str| {
        let mut w = World::new("diagnostic", "diagnostic-v1", "440hz", |script, _| {
            script["utterances"][3]["language"] = json!(language)
        });
        let (render, _) = w.prepare("u-s4");
        let render = w.get(&render);
        (
            render["settings"]["effective_key"].clone(),
            render["engine_text"].clone(),
        )
    };
    let (en, en_text) = key("en");
    let (fr, fr_text) = key("fr");
    assert_eq!(en_text, fr_text, "diagnostic text is language independent");
    assert_ne!(en, fr);
}

/// Contract derivation-key case: the projection and key must reproduce, and the render
/// language the case implies from its Script utterance must be the one it keys.
fn key_case(source: &str) -> (Value, String) {
    let case: Value = serde_json::from_str(source).unwrap();
    let profile: ExecutionProfile =
        serde_json::from_value(case["execution_profile"].clone()).unwrap();
    let features: Vec<String> = serde_json::from_value(case["required_features"].clone()).unwrap();
    let projection =
        synthesis_projection(&case["render_request_content"], &profile, &features).unwrap();
    assert_eq!(projection, case["projection"], "{}", case["id"]);
    let key = sha(&canonical(&projection).unwrap());
    assert_eq!(key, case["derivation_key"], "{}", case["id"]);
    if let Some(utterance) = case.get("script_utterance") {
        let render = utterance.get("read_as").unwrap_or(&utterance["language"]);
        assert_eq!(*render, case["render_request_content"]["language"]);
    }
    (case, key)
}

#[test]
fn conformance_case_utterance_language_change() {
    let (case, key) = key_case(KEY_CASE);
    let (_, baseline) = key_case(BASELINE_KEY_CASE);
    assert_ne!(
        key, baseline,
        "no read_as: the text language is the render language"
    );
    let profile: ExecutionProfile =
        serde_json::from_value(case["execution_profile"].clone()).unwrap();
    let features: Vec<String> = serde_json::from_value(case["required_features"].clone()).unwrap();
    let mut other = case["render_request_content"].clone();
    other["language"] = json!("fr");
    let other = synthesis_projection(&other, &profile, &features).unwrap();
    assert_ne!(sha(&canonical(&other).unwrap()), case["derivation_key"]);
}

#[test]
fn conformance_case_text_language_retag_read_as_keeps_the_key() {
    // The text is retagged en, read_as pins the render language fr: the key is the baseline's.
    let (case, key) = key_case(READ_AS_KEY_CASE);
    let (_, baseline) = key_case(BASELINE_KEY_CASE);
    assert_eq!(case["expected_relation"], "same");
    assert_eq!(
        case["script_utterance"],
        json!({"language":"en","read_as":"fr"})
    );
    assert_eq!(key, baseline);
}

#[test]
fn retagging_the_text_language_under_read_as_leaves_the_prepared_key_alone() {
    // End to end through voice.prepare on the contract's read-as Script: u-s4 is English
    // text read as French. Retag its text language and the effective key does not move; drop
    // read_as and the render language (and so the key) becomes the text language.
    let key = |edit: fn(&mut Value)| {
        let mut w = World::from_script(
            READ_AS_SCRIPT,
            "diagnostic",
            "diagnostic-v1",
            "440hz",
            |script, _| edit(&mut script["utterances"][3]),
        );
        let (render, _) = w.prepare("u-s4");
        let render = w.get(&render);
        (
            render["language"].clone(),
            render["settings"]["effective_key"].clone(),
        )
    };
    let (language, original) = key(|u| assert_eq!(u["read_as"], "fr"));
    assert_eq!(language, "fr");
    let (_, retagged) = key(|u| u["language"] = json!("fr"));
    assert_eq!(
        retagged, original,
        "text tag en -> fr, render language fr either way"
    );
    let (language, without) = key(|u| {
        u.as_object_mut().unwrap().remove("read_as");
    });
    assert_eq!(language, "en");
    assert_ne!(without, original);
}

/// A host-registered single-language native engine: only French is advertised.
fn french_only_native() -> World {
    let w = World::new("external-native", "external-native-v1", "p", |_, _| {});
    let exe = Path::new("/bin/sh");
    let digest = sha(&std::fs::read(exe).unwrap());
    std::fs::create_dir_all(w.dir.path().join("profiles")).unwrap();
    std::fs::write(
        w.dir.path().join("profiles/external-native-v1.json"),
        json!({"executable":exe,"executable_sha256":digest,"args":[],"license":"MIT","languages":["fr"],"preset_ids":["p"],"model_sha256":[]}).to_string(),
    )
    .unwrap();
    w
}

#[test]
fn single_language_voice_is_unsupported_for_a_foreign_utterance() {
    let mut w = french_only_native();
    let (render, _) = w.prepare("u-s1");
    assert_eq!(w.get(&render)["language"], "fr");
    let before = w.objects();
    let (result, events) = w.run(
        "voice.prepare",
        json!({"script":w.script,"utterance_id":"u-s4"}),
        &[FEATURE],
    );
    let error = result.unwrap_err();
    assert_eq!(error.code, "unsupported_language");
    assert_eq!(events.last().unwrap()["type"], "failed");
    assert_eq!(events.last().unwrap()["error"]["code"], "unsupported");
    assert_eq!(
        artifact_events(&events),
        0,
        "no render request, no fallback"
    );
    assert_eq!(
        w.objects(),
        before,
        "nothing was written for the English utterance"
    );
}

#[test]
fn a_foreign_language_tag_is_not_matched_loosely() {
    for language in ["de", "en-GB", "en-", " en", "e", ""] {
        let mut w = World::new("diagnostic", "diagnostic-v1", "440hz", |script, _| {
            script["utterances"][3]["language"] = json!(language)
        });
        let before = w.objects();
        let (result, events) = w.run(
            "voice.prepare",
            json!({"script":w.script,"utterance_id":"u-s4"}),
            &[FEATURE],
        );
        let code = result.unwrap_err().code;
        assert!(
            code == "unsupported_language" || code == "invalid_request",
            "{language}: {code}"
        );
        assert_eq!(artifact_events(&events), 0);
        assert_eq!(w.objects(), before);
    }
}

#[test]
fn script_v2_without_the_feature_is_invalid_input() {
    let mut w = World::diagnostic();
    let before = w.objects();
    let (result, events) = w.run(
        "voice.prepare",
        json!({"script":w.script,"utterance_id":"u-s1"}),
        &[],
    );
    assert_eq!(result.unwrap_err().code, "invalid_request");
    assert_eq!(events.last().unwrap()["type"], "failed");
    assert_eq!(events.last().unwrap()["error"]["code"], "invalid_input");
    assert_eq!(w.objects(), before);
    // The schema is checked first: even a request that also lacks everything else.
    let (result, events) = w.run(
        "voice.prepare",
        json!({"script":w.script,"utterance_id":"u-s1"}),
        &["no.such.feature"],
    );
    assert!(result.is_err());
    assert_eq!(events.last().unwrap()["error"]["code"], "invalid_input");
    // Only voice.prepare advertises the token: elsewhere it is an unsupported feature.
    let (result, events) = w.run("voice.timing", json!({}), &[FEATURE]);
    assert_eq!(result.unwrap_err().code, "unsupported_feature");
    assert_eq!(events.last().unwrap()["error"]["code"], "unsupported");
    // The grants token is a capability, never a required feature.
    let (result, events) = w.run(
        "voice.prepare",
        json!({"script":w.script,"utterance_id":"u-s1"}),
        &[FEATURE, GRANTS],
    );
    assert_eq!(result.unwrap_err().code, "unsupported_feature");
    assert_eq!(events.last().unwrap()["error"]["code"], "unsupported");
}

#[test]
fn a_prior_version_entry_does_not_honour_the_block_language_feature() {
    for version in [LEGACY_VERSION, TYPOGRAPHY_VERSION] {
        let mut w = World::diagnostic();
        w.profile.adapter_version = version.into();
        let (result, events) = w.run(
            "voice.prepare",
            json!({"script":w.script,"utterance_id":"u-s1"}),
            &[FEATURE],
        );
        assert_eq!(result.unwrap_err().code, "unsupported_feature", "{version}");
        assert_eq!(events.last().unwrap()["error"]["code"], "unsupported");
    }
}

#[test]
fn script_v2_utterance_without_language_is_invalid() {
    let mut w = World::new("diagnostic", "diagnostic-v1", "440hz", |script, _| {
        script["utterances"][0]
            .as_object_mut()
            .unwrap()
            .remove("language");
    });
    let (result, _) = w.run(
        "voice.prepare",
        json!({"script":w.script,"utterance_id":"u-s1"}),
        &[FEATURE],
    );
    assert_eq!(result.unwrap_err().code, "invalid_request");
}

#[test]
fn v2_render_synthesizes_and_exports_with_its_language() {
    let mut w = World::diagnostic();
    let mut takes = vec![];
    for id in [
        "u-s1", "u-s2", "u-s3", "u-s4", "u-s5", "u-s6a", "u-s6b", "u-s6c",
    ] {
        let (render, _) = w.prepare(id);
        let (result, events) = w.run("voice.synthesize", json!({"render_request":render}), &[]);
        result.unwrap();
        takes.push(w.artifact(&events, "take"));
    }
    let (result, events) = w.run(
        "voice.export",
        json!({"script":w.script,"takes":takes,"timings":[],"format":"wav"}),
        &[],
    );
    result.unwrap();
    assert_eq!(events.last().unwrap()["type"], "completed");
}

#[test]
fn script_v1_without_the_feature_is_unchanged() {
    // Digests produced by the pre-change implementation for this exact v1 input.
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path(), vec![]).unwrap();
    let mut grants = vec![];
    let mut put = |v: Value| {
        let r = store.put_json(&v).unwrap();
        grants.push(r.clone());
        r
    };
    let obj = |id: &str, v: Value| {
        let mut v = v;
        v["schema_id"] = json!(format!("whisperbook.{id}"));
        v["schema_version"] = json!(1);
        v
    };
    let text = "« Bonjour… ». Hello.";
    let reading = put(obj(
        "reading_book",
        json!({"language":"fr","blocks":[{"block_id":"b","text":text}]}),
    ));
    let library = put(obj(
        "voice_library",
        json!({"voices":[{"voice_id":"v","engine_id":"diagnostic","preset_id":"440hz","language":"fr","license":"x","model_assets":[]}]}),
    ));
    let cast = put(obj(
        "cast_candidates",
        json!({"mention_sets":[],"candidates":[]}),
    ));
    let assignment = put(obj(
        "voice_assignment",
        json!({"voice_library":library,"cast_candidates":cast,"assignments":[],"narrator_voice_id":"v"}),
    ));
    let script = put(obj(
        "script",
        json!({"reading_book":reading,"voice_assignment":assignment,"chapter_id":"ch","utterances":[{"utterance_id":"u","block_id":"b","range":{"start":0,"end":text.len()},"text":text,"speaker_kind":"narrator","voice_id":"v","pause_after_ms":50,"language":"en"}]}),
    ));
    let mut hashes = vec![];
    for features in [vec![], vec!["diagnostic.audio".to_string()]] {
        let inv = Invocation {
            execution_id: "e".into(),
            attempt_id: "a".into(),
            request: Request {
                operation_id: "voice.prepare".into(),
                operation_version: 1,
                payload: json!({"script":script,"utterance_id":"u"}),
                input_artifacts: grants.clone(),
                required_features: features,
                // The render request records its profile. The digests were made under 1.1.0, so a
                // book pinned to 1.1.0 must still get exactly these bytes.
                execution_profile: ExecutionProfile {
                    adapter_version: PRIOR_VERSIONS[0].into(),
                    ..profile("diagnostic-v1")
                },
            },
        };
        let mut out = vec![];
        execute(&inv, dir.path(), Limits::default(), |e| out.push(e)).unwrap();
        let refs: Vec<_> = out
            .iter()
            .filter(|e| e["type"] == "artifact")
            .map(|e| e["artifact"]["sha256"].as_str().unwrap().to_owned())
            .collect();
        hashes.push(refs);
    }
    // A stray v1-script utterance language is ignored: the render language is the voice's (fr).
    let render = hashes[0][0].clone();
    let bytes = std::fs::read(dir.path().join("objects").join(&render)).unwrap();
    let render: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(render["language"], "fr");
    assert_eq!(hashes[0], GOLDEN_NO_FEATURES);
    assert_eq!(hashes[1], GOLDEN_DIAGNOSTIC);
}
const GOLDEN_NO_FEATURES: [&str; 2] = [
    "1606c0f414e91f17d0605865227462b95fa9b8dfc4b4b99d7981fd4eb7d25372",
    "538ee517b51d376b64a31ba8d84d18b33529a20a5c97fee0b9e27bf4961c9544",
];
const GOLDEN_DIAGNOSTIC: [&str; 2] = [
    "6501b2d4b3cc27193c3016c92f20f99a46a7e76958e45db3b9833b0328760995",
    "538ee517b51d376b64a31ba8d84d18b33529a20a5c97fee0b9e27bf4961c9544",
];

#[test]
fn cli_describe_and_execute_carry_the_feature() {
    let bin = env!("CARGO_BIN_EXE_whisperbook-voice");
    let out = std::process::Command::new(bin)
        .arg("describe")
        .output()
        .unwrap();
    let described: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(described["operations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| o["operation_id"] == "voice.prepare"
            && o["features"].as_array().unwrap().contains(&json!(FEATURE))));

    let w = World::diagnostic();
    let example: Value = serde_json::from_str(REQUEST).unwrap();
    let mut request = example["request"].clone();
    request["payload"]["script"] = json!(w.script);
    request["input_artifacts"] = json!(w.grants);
    request["execution_profile"] = json!(w.profile);
    let invocation = json!({"execution_id":example["execution_id"],"attempt_id":example["attempt_id"],"request":request});
    let mut child = std::process::Command::new(bin)
        .args(["execute", "--store"])
        .arg(w.dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(invocation.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let events: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(events.last().unwrap()["type"], "completed", "{events:?}");
    let render = events
        .iter()
        .find(|e| e["artifact"]["schema_id"] == "whisperbook.render_request")
        .unwrap();
    let path = w
        .dir
        .path()
        .join("objects")
        .join(render["artifact"]["sha256"].as_str().unwrap());
    let render: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(render["language"], "en");
}

/// The execution_profile an advertised entry selects: `languages` and `features` are
/// capability-only and never part of a request.
fn entry_profile(entry: &Value) -> ExecutionProfile {
    let mut p = entry.clone();
    let p = p.as_object_mut().unwrap();
    p.remove("languages");
    p.remove("features");
    serde_json::from_value(Value::Object(p.clone())).unwrap()
}

#[test]
fn describe_advertises_exactly_the_accepted_reading_policies() {
    let d = describe();
    let mut seen = 0;
    for op in d["operations"].as_array().unwrap() {
        for p in op["profiles"].as_array().unwrap() {
            let Some(value) = p["settings"].get("text_normalization") else {
                continue;
            };
            seen += 1;
            let id = p["profile_id"].as_str().unwrap();
            let advertised: Vec<_> = op["profiles"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|q| q["profile_id"] == id && q["adapter_version"] == p["adapter_version"])
                .filter_map(|q| q["settings"].get("text_normalization").cloned())
                .collect();
            assert_eq!(
                advertised,
                json!(reading::POLICIES).as_array().unwrap().clone()
            );
            // Advertised values pass the settings gate; anything else is rejected there.
            let mut w = World::diagnostic();
            w.profile = entry_profile(p);
            let (r, _) = w.run(
                "voice.prepare",
                json!({"script":w.script,"utterance_id":"u-s1"}),
                &[FEATURE],
            );
            assert_ne!(r.unwrap_err().code, "unsupported_settings", "{value}");
        }
    }
    assert!(seen >= 12);
    let mut w = World::diagnostic();
    w.profile = serde_json::from_value(json!({"profile_id":"supertonic3-v1","adapter_id":ADAPTER,"adapter_version":VERSION,"model_assets":[],"settings":{"text_normalization":"enfr-reading-v3"}})).unwrap();
    let (r, _) = w.run(
        "voice.prepare",
        json!({"script":w.script,"utterance_id":"u-s1"}),
        &[FEATURE],
    );
    assert_eq!(r.unwrap_err().code, "unsupported_settings");
}

fn entries<'a>(d: &'a Value, op: &str) -> &'a Vec<Value> {
    d["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["operation_id"] == op)
        .unwrap()["profiles"]
        .as_array()
        .unwrap()
}

#[test]
fn every_profile_entry_lists_its_languages_and_features() {
    let d = describe();
    for op in d["operations"].as_array().unwrap() {
        let id = op["operation_id"].as_str().unwrap();
        let operation_features = op["features"].as_array().unwrap();
        let operation_languages = op["languages"].as_array().unwrap();
        for p in op["profiles"].as_array().unwrap() {
            let name = format!("{id} {} {}", p["profile_id"], p["adapter_version"]);
            let languages = p["languages"]
                .as_array()
                .unwrap_or_else(|| panic!("{name}"));
            let features = p["features"].as_array().unwrap_or_else(|| panic!("{name}"));
            // Subsets of the operation's languages and features.
            assert!(!languages.is_empty());
            assert!(
                languages.iter().all(|l| operation_languages.contains(l)),
                "{name}"
            );
            assert!(
                features.iter().all(|f| operation_features.contains(f)),
                "{name}"
            );
            let expected: Value = if p["profile_id"] == "piper-fr-v1" {
                json!(["fr"])
            } else {
                json!(["en", "fr"])
            };
            assert_eq!(p["languages"], expected, "{name}");
            // Features follow the entry, not the operation: versions before 1.1.0 do not claim
            // the block-language feature, only the diagnostic profile claims the tone.
            let version = p["adapter_version"].as_str().unwrap();
            assert_eq!(
                features.contains(&json!(FEATURE)),
                id == "voice.prepare" && (version == VERSION || PRIOR_VERSIONS.contains(&version)),
                "{name}"
            );
            assert_eq!(
                features.contains(&json!("diagnostic.audio")),
                p["profile_id"] == "diagnostic-v1",
                "{name}"
            );
            assert!(features.contains(&json!(GRANTS)), "{name}");
        }
    }
    let piper: Vec<_> = entries(&d, "voice.prepare")
        .iter()
        .filter(|p| p["profile_id"] == "piper-fr-v1")
        .collect();
    assert!(!piper.is_empty());
    // A request's profile is an entry without the capability-only keys.
    assert_eq!(entry_profile(piper[0]).profile_id, "piper-fr-v1");
}

#[test]
fn the_languages_an_entry_lists_are_what_the_request_check_accepts() {
    // One table feeds describe and the check: for the engines that run in this test, every
    // tag is accepted exactly when (ASCII case-insensitively) the entry lists it.
    let d = describe();
    for tag in ["en", "EN", "fr", "Fr", "de", "fr-FR", "en-GB", "f", ""] {
        let listed = |entry: &Value| {
            entry["languages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|l| l.as_str().unwrap().eq_ignore_ascii_case(tag))
        };
        let diagnostic = entries(&d, "voice.prepare")
            .iter()
            .find(|p| p["profile_id"] == "diagnostic-v1" && p["adapter_version"] == VERSION)
            .unwrap();
        let mut w = World::new("diagnostic", "diagnostic-v1", "440hz", |script, _| {
            script["utterances"][3]["language"] = json!(tag)
        });
        let (result, _) = w.run(
            "voice.prepare",
            json!({"script":w.script,"utterance_id":"u-s4"}),
            &[FEATURE],
        );
        assert_eq!(result.is_ok(), listed(diagnostic), "{tag:?}");
        if let Err(e) = result {
            assert!(
                ["unsupported_language", "invalid_request"].contains(&e.code.as_str()),
                "{tag:?}: {}",
                e.code
            );
        }
    }
}

#[test]
fn language_tags_match_ascii_case_insensitively_and_the_render_language_is_copied_verbatim() {
    let mut w = World::new("diagnostic", "diagnostic-v1", "440hz", |script, _| {
        script["utterances"][3]["language"] = json!("EN")
    });
    let (render, _) = w.prepare("u-s4");
    // Accepted as "en", never rewritten: the request key follows the tag as written.
    assert_eq!(w.get(&render)["language"], "EN");
}

fn read_as_world(engine: &str, profile_id: &str, preset: &str) -> World {
    World::from_script(READ_AS_SCRIPT, engine, profile_id, preset, |_, _| {})
}

#[test]
fn read_as_is_the_render_language_and_the_text_language_stays_in_the_script() {
    let example: Value = serde_json::from_str(include_str!(
        "fixtures/block-language/read-as/voice.prepare.json"
    ))
    .unwrap();
    assert_eq!(example["request"]["required_features"], json!([FEATURE]));
    let mut w = read_as_world("diagnostic", "diagnostic-v1", "440hz");
    for (id, text_language, render_language) in [
        ("u-s1", "fr", "fr"),
        ("u-s2", "en", "fr"),
        ("u-s4", "en", "fr"),
        ("u-s6a", "fr", "fr"),
        ("u-s6b", "en", "fr"),
    ] {
        let script = w.get(&json!(w.script));
        let utterance = script["utterances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["utterance_id"] == id)
            .unwrap()
            .clone();
        assert_eq!(utterance["language"], text_language, "{id}");
        let (render, _) = w.prepare(id);
        assert_eq!(w.get(&render)["language"], render_language, "{id}");
    }
}

#[test]
fn a_voice_that_cannot_speak_the_text_reads_it_as_the_book_language_but_never_falls_back() {
    // Single-language native engine (French): English text without read_as is refused ...
    let mut w = french_only_native();
    let (result, _) = w.run(
        "voice.prepare",
        json!({"script":w.script,"utterance_id":"u-s4"}),
        &[FEATURE],
    );
    assert_eq!(result.unwrap_err().code, "unsupported_language");
    // ... the same utterance with read_as fr is prepared and keyed as French.
    let mut w = World::from_script(
        READ_AS_SCRIPT,
        "external-native",
        "external-native-v1",
        "p",
        |_, _| {},
    );
    let exe = Path::new("/bin/sh");
    std::fs::create_dir_all(w.dir.path().join("profiles")).unwrap();
    std::fs::write(
        w.dir.path().join("profiles/external-native-v1.json"),
        json!({"executable":exe,"executable_sha256":sha(&std::fs::read(exe).unwrap()),"args":[],"license":"MIT","languages":["fr"],"preset_ids":["p"],"model_sha256":[]}).to_string(),
    )
    .unwrap();
    let (render, _) = w.prepare("u-s4");
    assert_eq!(w.get(&render)["language"], "fr");
    // A read_as the profile does not advertise is unsupported: Voice does not choose another.
    let mut w = World::from_script(
        READ_AS_SCRIPT,
        "diagnostic",
        "diagnostic-v1",
        "440hz",
        |script, _| script["utterances"][3]["read_as"] = json!("de"),
    );
    let before = w.objects();
    let (result, events) = w.run(
        "voice.prepare",
        json!({"script":w.script,"utterance_id":"u-s4"}),
        &[FEATURE],
    );
    assert_eq!(result.unwrap_err().code, "unsupported_language");
    assert_eq!(events.last().unwrap()["error"]["code"], "unsupported");
    assert_eq!(w.objects(), before);
}

#[test]
fn read_as_must_be_a_nonempty_string() {
    for bad in [json!(""), json!(7), json!(null)] {
        let mut w = World::from_script(
            READ_AS_SCRIPT,
            "diagnostic",
            "diagnostic-v1",
            "440hz",
            |script, _| script["utterances"][3]["read_as"] = bad.clone(),
        );
        let (result, events) = w.run(
            "voice.prepare",
            json!({"script":w.script,"utterance_id":"u-s4"}),
            &[FEATURE],
        );
        assert_eq!(result.unwrap_err().code, "invalid_request", "{bad}");
        assert_eq!(events.last().unwrap()["error"]["code"], "invalid_input");
    }
}

#[test]
fn read_as_script_synthesizes_with_the_render_language_and_exports() {
    let mut w = read_as_world("diagnostic", "diagnostic-v1", "440hz");
    let mut takes = vec![];
    for id in [
        "u-s1", "u-s2", "u-s3", "u-s4", "u-s5", "u-s6a", "u-s6b", "u-s6c",
    ] {
        let (render, _) = w.prepare(id);
        let (result, events) = w.run("voice.synthesize", json!({"render_request":render}), &[]);
        result.unwrap();
        takes.push(w.artifact(&events, "take"));
    }
    let (result, _) = w.run(
        "voice.export",
        json!({"script":w.script,"takes":takes,"timings":[],"format":"wav"}),
        &[],
    );
    result.unwrap();
}

#[test]
fn c_entry_point_answers_describe_without_a_store() {
    let call = |store: Option<&str>, input: &str| unsafe {
        let store = store.map(|s| std::ffi::CString::new(s).unwrap());
        let input = std::ffi::CString::new(input).unwrap();
        let ptr = wb_voice_call(
            store.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            input.as_ptr(),
        );
        let text = std::ffi::CStr::from_ptr(ptr).to_str().unwrap().to_owned();
        wb_voice_free(ptr);
        text
    };
    let expected = describe();
    // The store path is unused: a nonexistent one, an empty one and a null one all work, and
    // nothing is created there.
    let missing = tempfile::tempdir().unwrap().path().join("not-created");
    for store in [Some(missing.to_str().unwrap()), Some(""), None] {
        let text = call(store, r#"{"action":"describe"}"#);
        assert_eq!(text.matches('\n').count(), 1, "one line");
        assert!(text.ends_with('\n'));
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), expected);
    }
    assert!(!missing.exists());
    // Other fields are ignored.
    let text = call(
        None,
        r#"{"action":"describe","schema_version":1,"store_path":"/x","extra":[1]}"#,
    );
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), expected);
    // The document is the CLI's: it validates as a capabilities document and names the tokens.
    assert_eq!(expected["wire_version"], "1.2.0");
    // Anything else behaves as before: an invocation is executed, anything unparseable fails.
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().to_str().unwrap();
    for input in [
        r#"{"action":"describe-not"}"#,
        "{",
        r#"{"execution_id":"e","attempt_id":"a"}"#,
    ] {
        let text = call(Some(store), input);
        let event: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(event["type"], "failed", "{input}");
        assert_eq!(event["error"]["code"], "invalid_input");
    }
    let w = World::diagnostic();
    let invocation = json!({"execution_id":"e","attempt_id":"a","request":{"operation_id":"voice.prepare","operation_version":1,"payload":{"script":w.script,"utterance_id":"u-s1"},"input_artifacts":w.grants,"required_features":[FEATURE],"execution_profile":w.profile}});
    let text = call(w.dir.path().to_str(), &invocation.to_string());
    let events: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(events.last().unwrap()["type"], "completed", "{events:?}");
    // A null store is still refused for an invocation.
    let text = call(None, &invocation.to_string());
    assert_eq!(
        serde_json::from_str::<Value>(text.trim()).unwrap()["type"],
        "failed"
    );
}
