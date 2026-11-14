//! `reading.block_language.v1`: Script version 2 carries one language per utterance and
//! voice.prepare copies it to the render request. Fixtures under tests/fixtures are copies of
//! the contract's examples/block-language files; placeholder (all-zero) references are replaced
//! by real stub artifacts so the closure can be verified.
use serde_json::{json, Value};
use std::{io::Write, path::Path, process::Stdio};
use whisperbook_voice::*;

const FEATURE: &str = "reading.block_language.v1";
const SCRIPT: &str = include_str!("fixtures/block-language/script.json");
const READING: &str = include_str!("fixtures/block-language/reading_book.json");
const LIBRARY: &str = include_str!("fixtures/block-language/voice_library.json");
const REQUEST: &str = include_str!("fixtures/block-language/voice.prepare.json");
const KEY_CASE: &str = include_str!("fixtures/utterance-language-change.json");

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
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path(), vec![]).unwrap();
        let mut grants = vec![];
        let mut put = |v: &Value| {
            let r = store.put_json(v).unwrap();
            grants.push(r.clone());
            r
        };
        let raw = put(&json!({"schema_id":"whisperbook.raw_book","schema_version":1}));
        let segmentation = put(&json!({"schema_id":"whisperbook.segmentation","schema_version":2}));
        let attribution = put(&json!({"schema_id":"whisperbook.attribution","schema_version":2}));
        let mut reading: Value = serde_json::from_str(READING).unwrap();
        reading["raw_book"] = json!(raw);
        let reading = put(&reading);
        let mut library: Value = serde_json::from_str(LIBRARY).unwrap();
        for voice in library["voices"].as_array_mut().unwrap() {
            voice["engine_id"] = json!(engine);
            voice["preset_id"] = json!(preset);
            voice["license"] = json!("synthetic test fixture");
        }
        let mut script: Value = serde_json::from_str(SCRIPT).unwrap();
        edit(&mut script, &mut library);
        let library = put(&library);
        let cast = put(
            &json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[],"candidates":[]}),
        );
        let assignment = put(
            &json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,"voice_library":library,"cast_candidates":cast,"assignments":[],"narrator_voice_id":"narratrice"}),
        );
        script["reading_book"] = json!(reading);
        script["segmentation"] = json!(segmentation);
        script["attribution"] = json!(attribution);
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
        assert_eq!(op["languages"], json!(["en", "fr"]));
        let script = op["input_schema_versions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["schema_id"] == "whisperbook.script");
        if id == "voice.prepare" || id == "voice.export" {
            assert_eq!(script.unwrap()["versions"], json!([1, 2]));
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
    assert_eq!(render["utterance_id"], "u4");
    assert_eq!(render["voice_id"], "inconnu");
    assert_eq!(render["engine_text"], "Is this the train to Calais?");
    // The library entry for "inconnu" says fr; the utterance says en and wins.
    assert_eq!(render["language"], "en");
    assert!(render.get("context").is_none());
    assert_eq!(w.get(&map)["utterance_id"], "u4");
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
    let (fr, _) = w.prepare("u1");
    let (en, _) = w.prepare("u2");
    let (fr, en) = (w.get(&fr), w.get(&en));
    // Both utterances use different voices of the same engine whose library language is fr.
    assert_eq!(
        (fr["language"].clone(), en["language"].clone()),
        (json!("fr"), json!("en"))
    );
    assert_eq!(fr["engine_id"], en["engine_id"]);
    // Same voice, different utterance languages.
    let (u3, _) = w.prepare("u3");
    let (u4, _) = w.prepare("u4");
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
        let (render, _) = w.prepare("u4");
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

#[test]
fn conformance_case_utterance_language_change() {
    let case: Value = serde_json::from_str(KEY_CASE).unwrap();
    let profile: ExecutionProfile =
        serde_json::from_value(case["execution_profile"].clone()).unwrap();
    let features: Vec<String> = serde_json::from_value(case["required_features"].clone()).unwrap();
    let projection =
        synthesis_projection(&case["render_request_content"], &profile, &features).unwrap();
    assert_eq!(projection, case["projection"]);
    assert_eq!(
        sha(&canonical(&projection).unwrap()),
        case["derivation_key"]
    );
    let mut other = case["render_request_content"].clone();
    other["language"] = json!("fr");
    let other = synthesis_projection(&other, &profile, &features).unwrap();
    assert_ne!(sha(&canonical(&other).unwrap()), case["derivation_key"]);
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
    let (render, _) = w.prepare("u1");
    assert_eq!(w.get(&render)["language"], "fr");
    let before = w.objects();
    let (result, events) = w.run(
        "voice.prepare",
        json!({"script":w.script,"utterance_id":"u4"}),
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
    for language in ["de", "en-GB", "EN", ""] {
        let mut w = World::new("diagnostic", "diagnostic-v1", "440hz", |script, _| {
            script["utterances"][3]["language"] = json!(language)
        });
        let before = w.objects();
        let (result, events) = w.run(
            "voice.prepare",
            json!({"script":w.script,"utterance_id":"u4"}),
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
fn script_v2_without_the_feature_is_unsupported() {
    let mut w = World::diagnostic();
    let (result, events) = w.run(
        "voice.prepare",
        json!({"script":w.script,"utterance_id":"u1"}),
        &[],
    );
    assert_eq!(result.unwrap_err().code, "unsupported_feature");
    assert_eq!(events.last().unwrap()["error"]["code"], "unsupported");
    // Only voice.prepare advertises the token.
    let (result, _) = w.run("voice.timing", json!({}), &[FEATURE]);
    assert_eq!(result.unwrap_err().code, "unsupported_feature");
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
        json!({"script":w.script,"utterance_id":"u1"}),
        &[FEATURE],
    );
    assert_eq!(result.unwrap_err().code, "invalid_request");
}

#[test]
fn v2_render_synthesizes_and_exports_with_its_language() {
    let mut w = World::diagnostic();
    let mut takes = vec![];
    for id in ["u1", "u2", "u3", "u4", "u5"] {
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
                execution_profile: profile("diagnostic-v1"),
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
            w.profile = serde_json::from_value(p.clone()).unwrap();
            let (r, _) = w.run(
                "voice.prepare",
                json!({"script":w.script,"utterance_id":"u1"}),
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
        json!({"script":w.script,"utterance_id":"u1"}),
        &[FEATURE],
    );
    assert_eq!(r.unwrap_err().code, "unsupported_settings");
}
