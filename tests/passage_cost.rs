//! What one passage costs in Voice outside the speech model, on a closure the size of a
//! long book's (reading book 25 MB, mentions 16 MB, raw book 15 MB, cast candidates
//! 14 MB on a 2,390-page PDF). The diagnostic engine makes a 250 ms tone, so the times
//! are the checks, the decoding and the publications. All text is synthetic.
//!
//!     cargo test --release --locked --test passage_cost -- --ignored --nocapture
use serde_json::{json, Value};
use std::{path::Path, time::Instant};
use whisperbook_voice::*;

fn profile() -> ExecutionProfile {
    ExecutionProfile {
        profile_id: "diagnostic-v1".into(),
        adapter_id: ADAPTER.into(),
        adapter_version: VERSION.into(),
        model_assets: vec![],
        settings: json!({}),
    }
}
fn run(root: &Path, grants: &mut Vec<ArtifactRef>, op: &str, payload: Value) -> Vec<ArtifactRef> {
    let invocation = Invocation {
        execution_id: "exec".into(),
        attempt_id: "1".into(),
        request: Request {
            operation_id: op.into(),
            operation_version: 1,
            payload,
            input_artifacts: grants.clone(),
            required_features: vec![],
            execution_profile: profile(),
        },
    };
    let mut events = vec![];
    execute(&invocation, root, Limits::default(), |e| events.push(e))
        .unwrap_or_else(|e| panic!("{op}: {e}"));
    let outputs: Vec<ArtifactRef> = events
        .iter()
        .filter(|e| e["type"] == "artifact")
        .map(|e| serde_json::from_value(e["artifact"].clone()).unwrap())
        .collect();
    grants.extend(outputs.iter().cloned());
    outputs
}
fn find(outputs: &[ArtifactRef], id: &str) -> ArtifactRef {
    outputs
        .iter()
        .find(|r| r.schema_id == format!("whisperbook.{id}"))
        .unwrap()
        .clone()
}

#[test]
#[ignore = "Timing on a 70 MB synthetic closure; run in release with --ignored --nocapture"]
fn a_passage_of_a_long_book() {
    const BLOCKS: usize = 40_000;
    const PASSAGES: usize = 6;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path(), vec![]).unwrap();
    let mut grants = vec![];
    let mut sizes = vec![];
    let mut put = |id: &str, mut v: Value| {
        v["schema_id"] = json!(format!("whisperbook.{id}"));
        v["schema_version"] = json!(1);
        let r = store.put_json(&v).unwrap();
        sizes.push((id.to_owned(), r.byte_length));
        grants.push(r.clone());
        r
    };
    let sentence = |i: usize| {
        format!("Sentence number {i} of the synthetic fixture, long enough to stand for a line of a novel.")
    };
    // Padding stands for what a real block carries beside its text (source ranges, styles).
    let blocks = |prefix: &str, pad: usize| {
        (0..BLOCKS)
            .map(|i| json!({"block_id":format!("{prefix}{i}"),"text":sentence(i),"source":"x".repeat(pad)}))
            .collect::<Vec<_>>()
    };
    let raw = put(
        "raw_book",
        json!({"language":"en","blocks":blocks("r", 230)}),
    );
    let reading = put(
        "reading_book",
        json!({"language":"en","raw_book":raw,"blocks":blocks("b", 480)}),
    );
    let mentions = put(
        "mentions",
        json!({"reading_book":reading,"mentions":(0..4 * BLOCKS).map(|i| json!({"mention_id":format!("m{i}"),"block_id":format!("b{}", i / 4),"range":{"start":0,"end":8},"text":"Sentence"})).collect::<Vec<_>>()}),
    );
    let cast = put(
        "cast_candidates",
        json!({"mention_sets":[mentions],"candidates":(0..BLOCKS).map(|i| json!({"candidate_id":format!("c{i}"),"labels":["Alice"],"evidence":"e".repeat(280)})).collect::<Vec<_>>()}),
    );
    let library = put(
        "voice_library",
        json!({"voices":[{"voice_id":"v","engine_id":"diagnostic","preset_id":"tone","language":"en","license":"synthetic test fixture","model_assets":[]}]}),
    );
    let assignment = put(
        "voice_assignment",
        json!({"voice_library":library,"cast_candidates":cast,"assignments":[],"narrator_voice_id":"v"}),
    );
    // One window of a long book's script: 64 utterances.
    let script = put(
        "script",
        json!({"reading_book":reading,"voice_assignment":assignment,"chapter_id":"ch","utterances":(0..64).map(|i| json!({"utterance_id":format!("u{i}"),"block_id":format!("b{i}"),"range":{"start":0,"end":sentence(i).len()},"text":sentence(i),"speaker_kind":"narrator","voice_id":"v","pause_after_ms":50})).collect::<Vec<_>>()}),
    );
    drop(put);
    let closure: u64 = sizes.iter().map(|(_, bytes)| bytes).sum();
    println!("PASSAGE_COST closure_bytes={closure} members={sizes:?}");
    for passage in 0..PASSAGES {
        let mut clock = Instant::now();
        let mut lap = || {
            let ms = clock.elapsed().as_secs_f64() * 1000.0;
            clock = Instant::now();
            ms
        };
        let prepared = run(
            dir.path(),
            &mut grants,
            "voice.prepare",
            json!({"script":script,"utterance_id":format!("u{passage}")}),
        );
        let prepare = lap();
        let render = find(&prepared, "render_request");
        let made = run(
            dir.path(),
            &mut grants,
            "voice.synthesize",
            json!({"render_request":render}),
        );
        let synthesize = lap();
        run(
            dir.path(),
            &mut grants,
            "voice.timing",
            json!({"take":find(&made, "take"),"render_request":render}),
        );
        let timing = lap();
        println!(
            "PASSAGE_COST passage={passage} prepare_ms={prepare:.1} synthesize_ms={synthesize:.1} timing_ms={timing:.1} total_ms={:.1}",
            prepare + synthesize + timing
        );
        // What the audio is made from, and the audio: the same bytes in every release.
        println!(
            "PASSAGE_ARTIFACTS passage={passage} render={} map={} audio={}",
            render.sha256,
            find(&prepared, "realized_text_map").sha256,
            find(&made, "audio_bytes").sha256
        );
    }
}
