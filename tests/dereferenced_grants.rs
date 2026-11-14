//! `grants.dereferenced.v1`: a request is checked against the references the operation reads,
//! not the transitive closure of its payload. `tests/fixtures/dereferenced-grants.json` is a copy
//! of the contract vector: real artifacts shaped like a slice-mode book (chapter slices,
//! segmentation / mentions / attribution version 2, cast_candidates whose mention_sets name
//! version-2 mentions, Scripts version 2) that this processor never opens.
use serde_json::{json, Value};
use std::collections::HashMap;
use whisperbook_voice::*;

const FEATURE: &str = "reading.block_language.v1";
const VECTORS: &str = include_str!("fixtures/dereferenced-grants.json");

/// Where the artifacts outside the dereferenced set live.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Rest {
    /// Present in the store, never granted.
    StoredNotGranted,
    /// Present and granted: the 1.1.0 transitive closure, a valid superset.
    StoredAndGranted,
    /// Not in the store at all.
    Absent,
}

struct Book {
    dir: tempfile::TempDir,
    /// The exact dereferenced set of voice.prepare (and the base for the other operations).
    script_set: Vec<ArtifactRef>,
    script: ArtifactRef,
    library: ArtifactRef,
    cast_candidates: ArtifactRef,
    /// Everything else of the vector, as granted for this mode.
    rest: Vec<ArtifactRef>,
    rest_in_store: Vec<ArtifactRef>,
}

fn profile() -> ExecutionProfile {
    ExecutionProfile {
        profile_id: "diagnostic-v1".into(),
        adapter_id: ADAPTER.into(),
        adapter_version: VERSION.into(),
        model_assets: vec![],
        settings: json!({}),
    }
}

impl Book {
    fn new(rest: Rest) -> Self {
        let vectors: Value = serde_json::from_str(VECTORS).unwrap();
        let artifacts = vectors["artifacts"].as_array().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path(), vec![]).unwrap();
        let find = |schema: &str, version: u64| -> Value {
            artifacts
                .iter()
                .find(|a| a["schema_id"] == schema && a["schema_version"] == version)
                .unwrap()
                .clone()
        };
        // The vector's voice.prepare case names its Script by digest.
        let case = vectors["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["request"]["operation_id"] == "voice.prepare")
            .unwrap();
        let named = case["request"]["payload"]["script"]["sha256"]
            .as_str()
            .unwrap();
        let mut script = artifacts
            .iter()
            .filter(|a| a["schema_id"] == "whisperbook.script")
            .find(|a| sha(&canonical(a).unwrap()) == named)
            .unwrap()
            .clone();
        let reading = store
            .put_json(&find("whisperbook.reading_book", 2))
            .unwrap();
        // The vector's voices are an "example-neural" engine; this processor has the tone.
        let mut library = find("whisperbook.voice_library", 1);
        for voice in library["voices"].as_array_mut().unwrap() {
            voice["engine_id"] = json!("diagnostic");
            voice["preset_id"] = json!("440hz");
        }
        let library = store.put_json(&library).unwrap();
        let mut assignment = find("whisperbook.voice_assignment", 1);
        let cast = artifacts
            .iter()
            .find(|a| a["schema_id"] == "whisperbook.cast_candidates")
            .unwrap();
        assignment["voice_library"] = json!(library);
        let assignment = store.put_json(&assignment).unwrap();
        script["reading_book"] = json!(reading);
        script["voice_assignment"] = json!(assignment);
        let script_ref = store.put_json(&script).unwrap();
        // Everything the contract vector holds, minus what the rewrite above replaced.
        let mut by_sha = HashMap::new();
        for a in artifacts {
            let bytes = canonical(a).unwrap();
            let r = ArtifactRef {
                schema_id: a["schema_id"].as_str().unwrap().into(),
                schema_version: a["schema_version"].as_u64().unwrap() as u32,
                sha256: sha(&bytes),
                media_type: "application/json".into(),
                byte_length: bytes.len() as u64,
            };
            by_sha.insert(r.sha256.clone(), r);
        }
        let cast_candidates = by_sha[&sha(&canonical(cast).unwrap())].clone();
        let dereferenced = [&reading, &library, &assignment, &script_ref];
        let others: Vec<ArtifactRef> = by_sha
            .values()
            .filter(|r| !dereferenced.contains(r))
            .cloned()
            .collect();
        let in_store = match rest {
            Rest::Absent => {
                // Only what suggest reads: the candidates; their mentions stay absent.
                vec![cast_candidates.clone()]
            }
            _ => others.clone(),
        };
        for r in &in_store {
            let value = artifacts
                .iter()
                .find(|a| sha(&canonical(a).unwrap()) == r.sha256)
                .unwrap();
            store.put_json(value).unwrap();
        }
        Self {
            dir,
            script_set: vec![script_ref.clone(), reading, assignment, library.clone()],
            script: script_ref,
            library,
            cast_candidates,
            rest: if rest == Rest::StoredAndGranted {
                others
            } else {
                vec![]
            },
            rest_in_store: in_store,
        }
    }
    fn run(
        &self,
        op: &str,
        payload: Value,
        grants: Vec<ArtifactRef>,
        features: &[&str],
    ) -> (Result<()>, Vec<Value>) {
        let inv = Invocation {
            execution_id: "exec".into(),
            attempt_id: "attempt".into(),
            request: Request {
                operation_id: op.into(),
                operation_version: 1,
                payload,
                input_artifacts: grants,
                required_features: features.iter().map(|f| f.to_string()).collect(),
                execution_profile: profile(),
            },
        };
        let mut events = vec![];
        let result = execute(&inv, self.dir.path(), Limits::default(), |e| events.push(e));
        (result, events)
    }
    fn grants(&self, exact: &[ArtifactRef]) -> Vec<ArtifactRef> {
        exact.iter().chain(&self.rest).cloned().collect()
    }
    fn outputs(&self, events: &[Value], schema: &str) -> ArtifactRef {
        let r = events
            .iter()
            .filter(|e| e["type"] == "artifact")
            .map(|e| e["artifact"].clone())
            .find(|a| a["schema_id"] == format!("whisperbook.{schema}"))
            .unwrap();
        serde_json::from_value(r).unwrap()
    }
    fn read(&self, r: &ArtifactRef) -> Value {
        serde_json::from_slice(
            &std::fs::read(self.dir.path().join("objects").join(&r.sha256)).unwrap(),
        )
        .unwrap()
    }
}

#[test]
fn contract_vector_voice_prepare_grants_are_exactly_the_dereferenced_set() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let case = vectors["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["request"]["operation_id"] == "voice.prepare")
        .unwrap();
    let schemas: Vec<_> = case["request"]["input_artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["schema_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        schemas,
        [
            "whisperbook.script",
            "whisperbook.reading_book",
            "whisperbook.voice_assignment",
            "whisperbook.voice_library"
        ]
    );
    // And the processor advertises that version-2 Scripts and reading_books are readable.
    let described = describe();
    let prepare = described["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["operation_id"] == "voice.prepare")
        .unwrap();
    assert!(prepare["features"]
        .as_array()
        .unwrap()
        .contains(&json!("grants.dereferenced.v1")));
    for schema in &schemas {
        let versions = prepare["input_schema_versions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["schema_id"] == *schema)
            .unwrap();
        assert!(
            versions["versions"].as_array().unwrap().contains(&json!(1)),
            "{schema}"
        );
    }
}

#[test]
fn prepare_reads_only_its_dereferenced_set_whatever_the_rest_of_the_closure_is() {
    for mode in [Rest::StoredNotGranted, Rest::StoredAndGranted, Rest::Absent] {
        let book = Book::new(mode);
        let grants = book.grants(&book.script_set);
        assert_eq!(
            grants.len(),
            4 + if mode == Rest::StoredAndGranted {
                book.rest.len()
            } else {
                0
            }
        );
        let (result, events) = book.run(
            "voice.prepare",
            json!({"script":book.script,"utterance_id":"u-s4"}),
            grants,
            &[FEATURE],
        );
        result.unwrap_or_else(|e| panic!("{mode:?}: {e}"));
        assert_eq!(events.last().unwrap()["type"], "completed", "{mode:?}");
        // The contract's read-as Script: English text of u-s4, read as French.
        let render = book.read(&book.outputs(&events, "render_request"));
        assert_eq!(render["language"], "fr", "{mode:?}");
        assert_eq!(render["voice_id"], "hugo");
        assert_eq!(render["engine_text"], "Is this the train to Calais?");
        // The Script's analysis references travel by value, unverified.
        assert_eq!(render["script"], json!(book.script));
    }
}

#[test]
fn suggest_reads_its_payload_not_the_mention_closure_behind_the_candidates() {
    for mode in [Rest::StoredNotGranted, Rest::StoredAndGranted, Rest::Absent] {
        let book = Book::new(mode);
        let exact = vec![book.cast_candidates.clone(), book.library.clone()];
        let (result, events) = book.run(
            "voice.suggest",
            json!({"cast_candidates":book.cast_candidates,"voice_library":book.library}),
            book.grants(&exact),
            &[],
        );
        result.unwrap_or_else(|e| panic!("{mode:?}: {e}"));
        let assignment = book.read(&book.outputs(&events, "voice_assignment"));
        assert_eq!(assignment["narrator_voice_id"], "narratrice");
        assert_eq!(assignment["assignments"].as_array().unwrap().len(), 2);
    }
}

#[test]
fn an_unreadable_artifact_outside_the_set_cannot_fail_a_request() {
    let book = Book::new(Rest::StoredNotGranted);
    // Replace every stored non-dereferenced object by bytes that are not even JSON.
    for r in book
        .rest_in_store
        .iter()
        .filter(|r| r.sha256 != book.cast_candidates.sha256)
    {
        std::fs::write(
            book.dir.path().join("objects").join(&r.sha256),
            b"\xff not json",
        )
        .unwrap();
    }
    let (result, _) = book.run(
        "voice.prepare",
        json!({"script":book.script,"utterance_id":"u-s2"}),
        book.script_set.clone(),
        &[FEATURE],
    );
    result.unwrap();
    let exact = vec![book.cast_candidates.clone(), book.library.clone()];
    let (result, _) = book.run(
        "voice.suggest",
        json!({"cast_candidates":book.cast_candidates,"voice_library":book.library}),
        exact,
        &[],
    );
    result.unwrap();
}

#[test]
fn the_dereferenced_set_is_still_required_and_verified() {
    let book = Book::new(Rest::StoredNotGranted);
    // A dereferenced reference without a grant is invalid_input.
    for missing in 1..4 {
        let mut grants = book.script_set.clone();
        grants.remove(missing);
        let (result, events) = book.run(
            "voice.prepare",
            json!({"script":book.script,"utterance_id":"u-s4"}),
            grants,
            &[FEATURE],
        );
        assert_eq!(result.unwrap_err().code, "undeclared_artifact", "{missing}");
        assert_eq!(events.last().unwrap()["error"]["code"], "invalid_input");
    }
    // Existing bytes that differ from the reference are integrity_failure.
    let library = &book.library;
    std::fs::write(book.dir.path().join("objects").join(&library.sha256), b"{}").unwrap();
    let (result, events) = book.run(
        "voice.prepare",
        json!({"script":book.script,"utterance_id":"u-s4"}),
        book.script_set.clone(),
        &[FEATURE],
    );
    assert_eq!(result.unwrap_err().code, "artifact_integrity");
    assert_eq!(events.last().unwrap()["error"]["code"], "integrity_failure");
    // An absent granted dereferenced object is unavailable, not invalid.
    std::fs::remove_file(book.dir.path().join("objects").join(&library.sha256)).unwrap();
    let (result, events) = book.run(
        "voice.prepare",
        json!({"script":book.script,"utterance_id":"u-s4"}),
        book.script_set.clone(),
        &[FEATURE],
    );
    assert_eq!(result.unwrap_err().code, "io_error");
    assert_eq!(events.last().unwrap()["error"]["code"], "unavailable");
}

#[test]
fn an_unadvertised_version_is_unsupported_decided_from_the_reference() {
    let book = Book::new(Rest::Absent);
    let mut library = book.library.clone();
    library.schema_version = 2;
    // Granted, but the bytes are never needed: the reference alone decides.
    let (result, events) = book.run(
        "voice.suggest",
        json!({"cast_candidates":book.cast_candidates,"voice_library":library}),
        vec![book.cast_candidates.clone(), library],
        &[],
    );
    assert_eq!(result.unwrap_err().code, "unsupported_version");
    assert_eq!(events.last().unwrap()["error"]["code"], "unsupported");
}

#[test]
fn every_operation_runs_on_exactly_its_dereferenced_grants() {
    let book = Book::new(Rest::StoredNotGranted);
    let script_ids: Vec<String> = book.read(&book.script)["utterances"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["utterance_id"].as_str().unwrap().to_owned())
        .collect();
    let (mut takes, mut grants) = (vec![], book.script_set.clone());
    for id in &script_ids {
        let (result, events) = book.run(
            "voice.prepare",
            json!({"script":book.script,"utterance_id":id}),
            book.script_set.clone(),
            &[FEATURE],
        );
        result.unwrap();
        let render = book.outputs(&events, "render_request");
        // voice.synthesize: render_request and the voice.prepare set of its script.
        let mut synth_grants = book.script_set.clone();
        synth_grants.push(render.clone());
        let (result, events) = book.run(
            "voice.synthesize",
            json!({"render_request":render}),
            synth_grants,
            &[],
        );
        result.unwrap();
        let take = book.outputs(&events, "take");
        let audio =
            serde_json::from_value::<ArtifactRef>(book.read(&take)["audio"].clone()).unwrap();
        // voice.timing: take, render_request and the take's audio.
        let (result, _) = book.run(
            "voice.timing",
            json!({"take":take,"render_request":render}),
            vec![take.clone(), render.clone(), audio.clone()],
            &[],
        );
        // Single-sentence only; a refusal for lack of timing is not a grants matter.
        if let Err(e) = result {
            assert_eq!(e.code, "unsupported_timing", "{id}");
        }
        grants.extend([take.clone(), render, audio]);
        takes.push(take);
    }
    // voice.export: the script set, each take with its render_request and audio.
    let (result, events) = book.run(
        "voice.export",
        json!({"script":book.script,"takes":takes,"timings":[],"format":"wav"}),
        grants,
        &[],
    );
    result.unwrap();
    assert_eq!(events.last().unwrap()["type"], "completed");
}
