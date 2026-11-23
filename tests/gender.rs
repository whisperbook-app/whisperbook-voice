//! voice.suggest over cast_candidates and voice_library version 2 (whisperbook-contracts
//! `cast.candidate_gender.v1`): the contract's vectors, the 1.1 bytes for version-1
//! inputs, and the versions this release refuses.
use serde_json::{json, Value};
use whisperbook_voice::*;

struct Suggest {
    dir: tempfile::TempDir,
    grants: Vec<ArtifactRef>,
    profile: ExecutionProfile,
}
impl Suggest {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            grants: vec![],
            profile: ExecutionProfile {
                profile_id: "diagnostic-v1".into(),
                adapter_id: ADAPTER.into(),
                adapter_version: VERSION.into(),
                model_assets: vec![],
                settings: json!({}),
            },
        }
    }
    fn put(&mut self, v: &Value) -> ArtifactRef {
        let r = Store::new(self.dir.path(), self.grants.clone())
            .unwrap()
            .put_json(v)
            .unwrap();
        self.grants.push(r.clone());
        r
    }
    fn get(&self, r: &ArtifactRef) -> Value {
        Store::new(self.dir.path(), self.grants.clone())
            .unwrap()
            .read_json(r)
            .unwrap()
    }
    fn run(&mut self, cast: &Value, library: &Value) -> std::result::Result<Value, Value> {
        let cast = self.put(cast);
        let library = self.put(library);
        let inv = Invocation {
            execution_id: "exec".into(),
            attempt_id: "attempt".into(),
            request: Request {
                operation_id: "voice.suggest".into(),
                operation_version: 1,
                payload: json!({"cast_candidates":cast,"voice_library":library}),
                input_artifacts: self.grants.clone(),
                required_features: vec![],
                execution_profile: self.profile.clone(),
            },
        };
        let mut events = vec![];
        let result = execute(&inv, self.dir.path(), Limits::default(), |e| events.push(e));
        let last = events.last().unwrap().clone();
        if result.is_err() {
            return Err(last);
        }
        let output = events
            .iter()
            .find(|e| {
                e["type"] == "artifact"
                    && e["artifact"]["schema_id"] == "whisperbook.voice_assignment"
            })
            .unwrap();
        let output: ArtifactRef = serde_json::from_value(output["artifact"].clone()).unwrap();
        self.grants.push(output.clone());
        Ok(self.get(&output))
    }
}

fn vectors() -> Value {
    serde_json::from_str(include_str!("fixtures/candidate-gender.json")).unwrap()
}
fn library(voices: &[Value], version: u32) -> Value {
    json!({"schema_id":"whisperbook.voice_library","schema_version":version,"voices":voices.iter().map(|v| {
        let mut voice = json!({"voice_id":v["voice_id"],"engine_id":v.get("engine_id").cloned().unwrap_or(json!("diagnostic-tone")),
            "preset_id":v["voice_id"],"language":"en","license":"synthetic test fixture","model_assets":[]});
        if version == 2 {
            voice["gender"] = v["gender"].clone();
        }
        voice
    }).collect::<Vec<_>>()})
}
fn candidates(case: &Value, version: u32) -> Value {
    let mut ids: Vec<(&String, &Value)> = case["candidates"].as_object().unwrap().iter().collect();
    ids.sort_by(|a, b| a.0.cmp(b.0));
    let mut cast = json!({"schema_id":"whisperbook.cast_candidates","schema_version":version,"mention_sets":[],"base_cast":null,
        "candidates":ids.iter().map(|(id, g)| {
            let mut c = json!({"candidate_id":id,"labels":[id],"evidence":[]});
            if version == 2 {
                c["gender"] = (*g).clone();
            }
            c
        }).collect::<Vec<_>>()});
    if version == 2 {
        cast["storyteller_gender"] = case["storyteller_gender"].clone();
    }
    cast
}
fn voices_of(v: &Value, case: &Value) -> Vec<Value> {
    match &case["voices"] {
        Value::String(name) => v[name.as_str()].as_array().unwrap().clone(),
        list => list.as_array().unwrap().clone(),
    }
}
fn assignments(suggestion: &Value) -> Value {
    Value::Object(
        suggestion["assignments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| {
                (
                    a["candidate_id"].as_str().unwrap().to_string(),
                    a["voice_id"].clone(),
                )
            })
            .collect(),
    )
}

#[test]
fn the_contract_vectors_hold() {
    let v = vectors();
    for case in v["suggest_cases"].as_array().unwrap() {
        let mut s = Suggest::new();
        let suggestion = s
            .run(&candidates(case, 2), &library(&voices_of(&v, case), 2))
            .unwrap_or_else(|e| panic!("{}: {e}", case["id"]));
        assert_eq!(
            suggestion["narrator_voice_id"], case["narrator_voice_id"],
            "{}",
            case["id"]
        );
        assert_eq!(
            assignments(&suggestion),
            case["assignments"],
            "{}",
            case["id"]
        );
        // Every candidate, in ascending id.
        let order: Vec<&str> = suggestion["assignments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["candidate_id"].as_str().unwrap())
            .collect();
        let mut sorted = order.clone();
        sorted.sort();
        assert_eq!(order, sorted);
    }
}

#[test]
fn version_1_inputs_keep_the_1_1_assignment() {
    let v = vectors();
    for case in v["suggest_cases"].as_array().unwrap() {
        let voices = voices_of(&v, case);
        // The 1.1 rule: the first voice narrates, the other compatible voices take turns.
        let compatible: Vec<&str> = voices
            .iter()
            .filter(|x| x.get("engine_id").is_none())
            .map(|x| x["voice_id"].as_str().unwrap())
            .collect();
        let characters = if compatible.len() > 1 {
            &compatible[1..]
        } else {
            &compatible[..]
        };
        let mut ids: Vec<&String> = case["candidates"].as_object().unwrap().keys().collect();
        ids.sort();
        let expected: Value = ids
            .iter()
            .enumerate()
            .map(|(i, id)| (id.to_string(), json!(characters[i % characters.len()])))
            .collect::<serde_json::Map<_, _>>()
            .into();
        // Without a gender on one side, every gender is unknown and the rule is the 1.1 one.
        for (cast_version, library_version) in [(1, 1), (2, 1), (1, 2)] {
            let mut s = Suggest::new();
            let suggestion = s
                .run(
                    &candidates(case, cast_version),
                    &library(&voices, library_version),
                )
                .unwrap();
            let label = format!("{} v{cast_version}/v{library_version}", case["id"]);
            assert_eq!(suggestion["narrator_voice_id"], compatible[0], "{label}");
            assert_eq!(assignments(&suggestion), expected, "{label}");
        }
    }
}

#[test]
fn version_1_bytes_are_those_of_1_1_2() {
    // The 1.1.2 output for the same inputs, written out: version-1 requests keep their bytes.
    let mut s = Suggest::new();
    let case = json!({"candidates":{"z":"unknown","a":"unknown","m":"unknown"},"storyteller_gender":"unknown"});
    let voices: Vec<Value> = ["v", "w", "x"]
        .iter()
        .map(|id| json!({"voice_id":id,"gender":"unknown"}))
        .collect();
    let suggestion = s.run(&candidates(&case, 1), &library(&voices, 1)).unwrap();
    assert_eq!(suggestion["schema_version"], 1);
    assert_eq!(suggestion["narrator_voice_id"], "v");
    assert_eq!(
        suggestion["assignments"],
        json!([
            {"speaker_kind":"candidate","candidate_id":"a","voice_id":"w"},
            {"speaker_kind":"candidate","candidate_id":"m","voice_id":"x"},
            {"speaker_kind":"candidate","candidate_id":"z","voice_id":"w"}
        ])
    );
}

#[test]
fn the_legacy_profile_still_reads_everyone_with_the_first_voice() {
    let v = vectors();
    let case = &v["suggest_cases"][0];
    let mut s = Suggest::new();
    s.profile.adapter_version = LEGACY_VERSION.into();
    let suggestion = s
        .run(&candidates(case, 2), &library(&voices_of(&v, case), 2))
        .unwrap();
    assert_eq!(suggestion["narrator_voice_id"], "0");
    assert!(suggestion["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a["voice_id"] == "0"));
}

#[test]
fn other_versions_are_refused_and_version_2_is_advertised() {
    let v = vectors();
    let case = &v["suggest_cases"][1];
    let voices = voices_of(&v, case);
    let mut s = Suggest::new();
    let mut cast = candidates(case, 2);
    cast["schema_version"] = json!(3);
    assert!(s.run(&cast, &library(&voices, 2)).is_err());
    let mut lib = library(&voices, 2);
    lib["schema_version"] = json!(3);
    assert!(s.run(&candidates(case, 2), &lib).is_err());
    assert!(known_version("whisperbook.cast_candidates", 2));
    assert!(known_version("whisperbook.voice_library", 2));
    assert!(!known_version("whisperbook.script", 2));
    let suggest = describe()["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["operation_id"] == "voice.suggest")
        .unwrap()
        .clone();
    for schema in suggest["input_schema_versions"].as_array().unwrap() {
        assert_eq!(schema["versions"], json!([1, 2]), "{schema}");
    }
}
