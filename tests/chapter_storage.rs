//! What one prepared chapter stores in Voice, counted on disk. Until 1.1.4, voice.synthesize
//! also stored each 0.2 s of a passage as its own audio/pcm object, named only in an
//! audio_chunk event; no take, timing or later operation names one. This prepares one
//! synthetic chapter (voice.prepare, voice.synthesize and voice.timing for every passage)
//! with macOS `say` at 44.1 kHz, the rate of the phone's neural voices, and sorts every object
//! the store gained. All text is synthetic.
//!
//!     cargo test --release --locked --test chapter_storage -- --ignored --nocapture
//!
//! `CHAPTER_PASSAGES` sets the number of passages (default 150). Each is one sentence, as Cast
//! keeps them and as voice.timing requires.
#![cfg(target_os = "macos")]
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    time::Instant,
};
use whisperbook_voice::*;

fn obj(id: &str, mut v: Value) -> Value {
    v["schema_id"] = json!(format!("whisperbook.{id}"));
    v["schema_version"] = json!(1);
    v
}
fn chapter(passages: usize) -> Vec<String> {
    const WHO: [&str; 8] = [
        "The keeper",
        "Her brother",
        "The old pilot",
        "A tired clerk",
        "The youngest child",
        "Their neighbour",
        "The ferryman",
        "A quiet visitor",
    ];
    const DID: [&str; 8] = [
        "walked slowly along",
        "looked back at",
        "waited beside",
        "counted the lamps on",
        "spoke softly about",
        "climbed towards",
        "forgot the way to",
        "wrote a letter about",
    ];
    const WHAT: [&str; 8] = [
        "the harbour wall",
        "the narrow bridge",
        "the empty station",
        "the orchard gate",
        "the grey lighthouse",
        "the market square",
        "the frozen canal",
        "the upper road",
    ];
    const WHEN: [&str; 6] = [
        "before the evening bell",
        "while the rain kept falling",
        "long after the others had gone",
        "as the tide turned",
        "without a word to anyone",
        "in the first light of morning",
    ];
    let mut seed = 0x2545_f491_u64;
    let mut next = |n: usize| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % n
    };
    // Distinct sentences, so every passage has its own take and audio.
    assert!(passages <= WHO.len() * DID.len() * WHAT.len() * WHEN.len());
    let mut seen = HashSet::new();
    let mut texts = vec![];
    while texts.len() < passages {
        let text = format!(
            "{} {} {} {}.",
            WHO[next(8)],
            DID[next(8)],
            WHAT[next(8)],
            WHEN[next(6)]
        );
        if seen.insert(text.clone()) {
            texts.push(text);
        }
    }
    texts
}
fn sizes(root: &Path) -> HashMap<String, u64> {
    std::fs::read_dir(root.join("objects"))
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.file_name().into_string().unwrap(),
                e.metadata().unwrap().len(),
            )
        })
        .collect()
}

#[test]
#[ignore = "Speaks a synthetic chapter with macOS say; run with --ignored --nocapture"]
fn a_prepared_chapter_stores_each_passage_once() {
    let passages: usize = std::env::var("CHAPTER_PASSAGES")
        .ok()
        .map(|n| n.parse().unwrap())
        .unwrap_or(150);
    let texts = chapter(passages);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let store = Store::new(root, vec![]).unwrap();
    let mut grants = vec![];
    let mut put = |v: Value| {
        let r = store.put_json(&v).unwrap();
        grants.push(r.clone());
        r
    };
    let blocks: Vec<_> = texts
        .iter()
        .enumerate()
        .map(|(i, t)| json!({"block_id":format!("b{i}"),"text":t}))
        .collect();
    let reading = put(obj(
        "reading_book",
        json!({"language":"en","blocks":blocks}),
    ));
    let library = put(obj(
        "voice_library",
        json!({"voices":[{"voice_id":"v","engine_id":"system-say","preset_id":"Samantha","language":"en","license":"Apple system license","model_assets":[]}]}),
    ));
    let cast = put(obj(
        "cast_candidates",
        json!({"mention_sets":[],"candidates":[]}),
    ));
    let assignment = put(obj(
        "voice_assignment",
        json!({"voice_library":library,"cast_candidates":cast,"assignments":[],"narrator_voice_id":"v"}),
    ));
    let utterances: Vec<_> = texts
        .iter()
        .enumerate()
        .map(|(i, t)| json!({"utterance_id":format!("u{i}"),"block_id":format!("b{i}"),"range":{"start":0,"end":t.len()},"text":t,"speaker_kind":"narrator","voice_id":"v","pause_after_ms":50}))
        .collect();
    let script = put(obj(
        "script",
        json!({"reading_book":reading,"voice_assignment":assignment,"chapter_id":"ch","utterances":utterances}),
    ));
    let profile = ExecutionProfile {
        profile_id: "system-say-v1".into(),
        adapter_id: ADAPTER.into(),
        adapter_version: VERSION.into(),
        model_assets: vec![],
        settings: json!({"sample_rate":44100}),
    };
    let before = sizes(root);
    // Objects an artifact event announces, and objects only an audio_chunk event names.
    let mut announced: HashMap<String, ArtifactRef> = HashMap::new();
    let mut chunks: HashSet<String> = HashSet::new();
    let mut run = |op: &str, payload: Value| -> Vec<ArtifactRef> {
        let invocation = Invocation {
            execution_id: "exec".into(),
            attempt_id: "1".into(),
            request: Request {
                operation_id: op.into(),
                operation_version: 1,
                payload,
                input_artifacts: grants.clone(),
                required_features: vec![],
                execution_profile: profile.clone(),
            },
        };
        let mut events = vec![];
        execute(&invocation, root, Limits::default(), |e| events.push(e))
            .unwrap_or_else(|e| panic!("{op}: {e}"));
        let mut outputs = vec![];
        for e in events {
            if e["type"] == "artifact" {
                let r: ArtifactRef = serde_json::from_value(e["artifact"].clone()).unwrap();
                announced.insert(r.sha256.clone(), r.clone());
                outputs.push(r);
            } else if e["type"] == "audio_chunk" {
                let r: ArtifactRef = serde_json::from_value(e["audio"].clone()).unwrap();
                chunks.insert(r.sha256);
            }
        }
        grants.extend(outputs.iter().cloned());
        outputs
    };
    let find = |outputs: &[ArtifactRef], id: &str| {
        outputs
            .iter()
            .find(|r| r.schema_id == format!("whisperbook.{id}"))
            .unwrap()
            .clone()
    };
    let mut frames = 0u64;
    let mut synthesis = std::time::Duration::ZERO;
    for i in 0..passages {
        let render = find(
            &run(
                "voice.prepare",
                json!({"script":script,"utterance_id":format!("u{i}")}),
            ),
            "render_request",
        );
        let started = Instant::now();
        let synthesized = run("voice.synthesize", json!({"render_request":render}));
        synthesis += started.elapsed();
        let take = find(&synthesized, "take");
        frames += find(&synthesized, "audio_bytes")
            .byte_length
            .saturating_sub(44)
            / 2;
        run("voice.timing", json!({"take":take,"render_request":render}));
    }
    let mut classes: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    for (name, len) in sizes(root) {
        if before.contains_key(&name) {
            continue;
        }
        let class = if let Some(r) = announced.get(&name) {
            match r.schema_id.as_str() {
                "whisperbook.audio_bytes" => "take WAVs",
                "whisperbook.render_request" => "render requests",
                "whisperbook.realized_text_map" => "realized text maps",
                "whisperbook.take" => "takes",
                "whisperbook.timing" => "timings",
                _ => "other announced artifacts",
            }
        } else if chunks.contains(&name) {
            "0.2 s audio/pcm chunks"
        } else {
            "objects nothing announces"
        };
        let entry = classes.entry(class).or_default();
        entry.0 += 1;
        entry.1 += len;
    }
    let (objects, bytes) = classes
        .values()
        .fold((0, 0), |(o, b), (n, l)| (o + n, b + l));
    let (chunk_objects, chunk_bytes) = classes
        .get("0.2 s audio/pcm chunks")
        .copied()
        .unwrap_or_default();
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "voice_version": VERSION,
            "passages": passages,
            "audio_seconds": frames as f64 / 44100.0,
            "objects_added": objects,
            "bytes_added": bytes,
            "by_class": classes.iter().map(|(k, (n, l))| (k.to_string(), json!({"objects":n,"bytes":l}))).collect::<serde_json::Map<_, _>>(),
            "chunk_share_of_bytes": chunk_bytes as f64 / bytes as f64,
            "chunk_share_of_objects": chunk_objects as f64 / objects as f64,
            "synthesize_seconds": synthesis.as_secs_f64(),
        }))
        .unwrap()
    );
    assert!(!classes.contains_key("objects nothing announces"));
    assert_eq!(chunk_objects, 0, "every passage's audio is stored once");
}
