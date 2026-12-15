//! Contracts v2.0 `voice.suggest` gender matching and chapter co-occurrence graph coloring tests.

use serde_json::{json, Map, Value};
use whisperbook_voice::wire::control::CancellationToken;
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
                profile_id: "diagnostic-v2".into(),
                adapter_id: ADAPTER.into(),
                adapter_version: VERSION.into(),
                model_assets: vec![],
                semantic_settings: Map::new(),
                runtime_hints: None,
            },
        }
    }

    fn put(&mut self, schema_id: &str, v: &Value) -> ArtifactRef {
        let store = Store::unrestricted(self.dir.path(), StoreLimits::default());
        let r = store.put_json(schema_id, v).unwrap();
        self.grants.push(r.clone());
        r
    }

    fn get(&self, r: &ArtifactRef) -> Value {
        let store = Store::unrestricted(self.dir.path(), StoreLimits::default());
        (*store
            .read_json_value(r, &r.schema_id, &[ARTIFACT_SCHEMA_VERSION])
            .unwrap())
        .clone()
    }

    fn run(&mut self, cast: &Value, library: &Value) -> std::result::Result<Value, Box<Event>> {
        let cast_ref = self.put("whisperbook.cast_candidates", cast);
        let lib_ref = self.put("whisperbook.voice_library", library);
        let inv = Invocation {
            execution_id: "exec-suggest".into(),
            attempt_id: "attempt-1".into(),
            request: Request {
                operation_id: "voice.suggest".into(),
                operation_version: OPERATION_VERSION,
                payload: json!({
                    "cast_candidates": cast_ref,
                    "voice_library": lib_ref
                }),
                input_artifacts: self.grants.clone(),
                required_features: vec!["diagnostic.audio".into()],
                execution_profile: self.profile.clone(),
            },
            limits: None,
        };
        let (events, result) = execute(&inv, self.dir.path(), CancellationToken::new());
        let last = events.last().unwrap().clone();
        if result.is_err() {
            return Err(Box::new(last));
        }
        let out_ref = events
            .iter()
            .find_map(|e| match e {
                Event::Artifact { artifact, .. }
                    if artifact.schema_id == "whisperbook.voice_assignment" =>
                {
                    Some(artifact.clone())
                }
                _ => None,
            })
            .unwrap();
        self.grants.push(out_ref.clone());
        Ok(self.get(&out_ref))
    }
}

fn vectors() -> Value {
    serde_json::from_str(include_str!("fixtures/candidate-gender.json")).unwrap()
}

fn library(voices: &[Value]) -> Value {
    json!({
        "schema_id": "whisperbook.voice_library",
        "schema_version": 2,
        "voices": voices.iter().map(|v| {
            json!({
                "voice_id": v["voice_id"],
                "engine_id": v.get("engine_id").cloned().unwrap_or(json!("diagnostic")),
                "preset_id": v["voice_id"],
                "language": "en",
                "license": "synthetic test fixture",
                "model_assets": [],
                "gender": v["gender"]
            })
        }).collect::<Vec<_>>()
    })
}

fn candidates(case: &Value) -> Value {
    let mut ids: Vec<(&String, &Value)> = case["candidates"].as_object().unwrap().iter().collect();
    ids.sort_by(|a, b| a.0.cmp(b.0));
    json!({
        "schema_id": "whisperbook.cast_candidates",
        "schema_version": 2,
        "mention_sets": [],
        "base_cast": null,
        "storyteller_gender": case["storyteller_gender"],
        "candidates": ids.iter().map(|(id, g)| {
            json!({
                "candidate_id": id,
                "labels": [id],
                "evidence": [],
                "gender": *g
            })
        }).collect::<Vec<_>>()
    })
}

fn voices_of(v: &Value, case: &Value) -> Vec<Value> {
    match &case["voices"] {
        Value::String(name) => v[name.as_str()].as_array().unwrap().clone(),
        list => list.as_array().unwrap().clone(),
    }
}

fn assignments_map(suggestion: &Value) -> Value {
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
fn v2_gender_vectors_match_contract_rules() {
    let v = vectors();
    for case in v["suggest_cases"].as_array().unwrap() {
        let name = case["id"].as_str().unwrap();
        let mut s = Suggest::new();
        let got = s
            .run(&candidates(case), &library(&voices_of(&v, case)))
            .unwrap_or_else(|e| panic!("{name}: unexpected error {e:?}"));
        assert_eq!(
            got["narrator_voice_id"], case["narrator_voice_id"],
            "{name}"
        );
        assert_eq!(assignments_map(&got), case["assignments"], "{name}");
    }
}

#[test]
fn graph_coloring_separates_co_occurring_characters_into_distinct_voices() {
    let mut s = Suggest::new();
    let ch1_mentions = s.put(
        "whisperbook.mentions",
        &json!({
            "schema_id": "whisperbook.mentions",
            "schema_version": 2,
            "chapter_slice": {
                "schema_id": "whisperbook.chapter_slice",
                "schema_version": 2,
                "sha256": "1".repeat(64),
                "media_type": "application/json",
                "byte_length": 1
            },
            "segmentation": {
                "schema_id": "whisperbook.segmentation",
                "schema_version": 2,
                "sha256": "2".repeat(64),
                "media_type": "application/json",
                "byte_length": 1
            },
            "chapter_id": "ch-1",
            "mentions": []
        }),
    );
    // Note: grant the dummy referenced artifacts as bytes? No, keep mention_sets empty and put
    // real mention artifacts whose closure only contains valid granted objects.
    let slice_ref = s.put(
        "whisperbook.chapter_slice",
        &json!({
            "schema_id": "whisperbook.chapter_slice",
            "schema_version": 2,
            "chapter_id": "ch-1",
            "title": "Ch 1",
            "language": "en",
            "extent": "chapter",
            "blocks": []
        }),
    );
    let seg_ref = s.put(
        "whisperbook.segmentation",
        &json!({
            "schema_id": "whisperbook.segmentation",
            "schema_version": 2,
            "chapter_slice": slice_ref,
            "chapter_id": "ch-1",
            "spans": []
        }),
    );
    let m1 = s.put(
        "whisperbook.mentions",
        &json!({
            "schema_id": "whisperbook.mentions",
            "schema_version": 2,
            "chapter_slice": slice_ref,
            "segmentation": seg_ref,
            "chapter_id": "ch-1",
            "mentions": []
        }),
    );
    let m2 = s.put(
        "whisperbook.mentions",
        &json!({
            "schema_id": "whisperbook.mentions",
            "schema_version": 2,
            "chapter_slice": slice_ref,
            "segmentation": seg_ref,
            "chapter_id": "ch-2",
            "mentions": []
        }),
    );
    let _ = ch1_mentions; // unused dummy

    // 3 female characters with 2 female character voices (f1, f2) + narrator (m0):
    // Alice & Clara co-occur in ch-1 and ch-2 (weight 2), while Beth only appears in ch-2.
    // Graph coloring guarantees Alice and Clara NEVER share a voice!
    let cast = json!({
        "schema_id": "whisperbook.cast_candidates",
        "schema_version": 2,
        "mention_sets": [m1, m2],
        "base_cast": null,
        "storyteller_gender": "male",
        "candidates": [
            {
                "candidate_id": "alice",
                "labels": ["Alice"],
                "gender": "female",
                "evidence": [
                    {"mentions": m1, "mention_id": "m1"},
                    {"mentions": m2, "mention_id": "m2"}
                ]
            },
            {
                "candidate_id": "beth",
                "labels": ["Beth"],
                "gender": "female",
                "evidence": [
                    {"mentions": m2, "mention_id": "m3"}
                ]
            },
            {
                "candidate_id": "clara",
                "labels": ["Clara"],
                "gender": "female",
                "evidence": [
                    {"mentions": m1, "mention_id": "m4"},
                    {"mentions": m2, "mention_id": "m5"}
                ]
            }
        ]
    });
    let lib = library(&[
        json!({"voice_id": "m0", "gender": "male"}),
        json!({"voice_id": "f1", "gender": "female"}),
        json!({"voice_id": "f2", "gender": "female"}),
    ]);

    let got = s.run(&cast, &lib).unwrap();
    assert_eq!(got["narrator_voice_id"], "m0");
    let map = assignments_map(&got);
    assert_ne!(
        map["alice"], map["clara"],
        "strongly co-occurring characters must get distinct voices: {map}"
    );
}
