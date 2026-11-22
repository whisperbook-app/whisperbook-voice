//! A process verifies a book's files once, not on every call. These tests share the
//! process's caches with every other test of this binary, so each uses its own store
//! and counts only that store's files. All text is synthetic.
use super::*;
use crate::{execute, ExecutionProfile, Invocation, Limits, Request, Store, ADAPTER, VERSION};
use serde_json::{json, Value};
use std::fs;

fn profile() -> ExecutionProfile {
    ExecutionProfile {
        profile_id: "diagnostic-v1".into(),
        adapter_id: ADAPTER.into(),
        adapter_version: VERSION.into(),
        model_assets: vec![],
        settings: json!({}),
    }
}

/// One operation with these grants: its output references, or its error's code.
fn call(
    root: &Path,
    grants: &[ArtifactRef],
    op: &str,
    payload: Value,
) -> Result<Vec<ArtifactRef>, String> {
    let invocation = Invocation {
        execution_id: "exec".into(),
        attempt_id: "1".into(),
        request: Request {
            operation_id: op.into(),
            operation_version: 1,
            payload,
            input_artifacts: grants.to_vec(),
            required_features: vec![],
            execution_profile: profile(),
        },
    };
    let mut events = vec![];
    execute(&invocation, root, Limits::default(), |e| events.push(e)).map_err(|e| e.code)?;
    Ok(events
        .iter()
        .filter(|e| e["type"] == "artifact")
        .map(|e| serde_json::from_value(e["artifact"].clone()).unwrap())
        .collect())
}
fn find(outputs: &[ArtifactRef], id: &str) -> ArtifactRef {
    outputs
        .iter()
        .find(|r| r.schema_id == format!("whisperbook.{id}"))
        .unwrap()
        .clone()
}
fn sentence(i: usize) -> String {
    format!("Sentence number {i} of the synthetic fixture.")
}

/// A book of `blocks` one-sentence blocks whose script reads the first `utterances`.
struct Book {
    dir: tempfile::TempDir,
    grants: Vec<ArtifactRef>,
    raw: ArtifactRef,
    reading: ArtifactRef,
    script: ArtifactRef,
    utterances: usize,
}
impl Book {
    /// A book whose files have settled, as a book imported earlier has.
    fn new(blocks: usize, utterances: usize) -> Self {
        let book = Self::fresh(blocks, utterances);
        settle();
        book
    }
    /// A book used as soon as its files are written.
    fn fresh(blocks: usize, utterances: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path(), vec![]).unwrap();
        let mut grants = vec![];
        let mut put = |id: &str, mut v: Value| {
            v["schema_id"] = json!(format!("whisperbook.{id}"));
            v["schema_version"] = json!(1);
            let r = store.put_json(&v).unwrap();
            grants.push(r.clone());
            r
        };
        let block_list = |prefix: &str| {
            (0..blocks)
                .map(|i| json!({"block_id":format!("{prefix}{i}"),"text":sentence(i)}))
                .collect::<Vec<_>>()
        };
        let raw = put(
            "raw_book",
            json!({"language":"en","blocks":block_list("r")}),
        );
        let reading = put(
            "reading_book",
            json!({"language":"en","raw_book":raw,"blocks":block_list("b")}),
        );
        let library = put(
            "voice_library",
            json!({"voices":[{"voice_id":"v","engine_id":"diagnostic","preset_id":"tone","language":"en","license":"synthetic test fixture","model_assets":[]}]}),
        );
        let assignment = put(
            "voice_assignment",
            json!({"voice_library":library,"assignments":[],"narrator_voice_id":"v"}),
        );
        let lines = (0..utterances)
            .map(|i| json!({"utterance_id":format!("u{i}"),"block_id":format!("b{i}"),"range":{"start":0,"end":sentence(i).len()},"text":sentence(i),"speaker_kind":"narrator","voice_id":"v","pause_after_ms":50}))
            .collect::<Vec<_>>();
        let script = put(
            "script",
            json!({"reading_book":reading,"voice_assignment":assignment,"chapter_id":"ch","utterances":lines}),
        );
        drop(put);
        Self {
            dir,
            grants,
            raw,
            reading,
            script,
            utterances,
        }
    }
    fn root(&self) -> &Path {
        self.dir.path()
    }
    fn object(&self, r: &ArtifactRef) -> PathBuf {
        self.root().join("objects").join(&r.sha256)
    }
    fn prepare(&mut self, utterance: usize) -> Result<Vec<ArtifactRef>, String> {
        let outputs = call(
            self.root(),
            &self.grants,
            "voice.prepare",
            json!({"script":self.script,"utterance_id":format!("u{utterance}")}),
        )?;
        self.grants.extend(outputs.iter().cloned());
        Ok(outputs)
    }
    /// Prepares, synthesizes and times one passage, as a host does: what its audio is
    /// made from and the audio, which do not depend on the take's random id.
    fn passage(&mut self, utterance: usize, forget_first: bool) -> Vec<ArtifactRef> {
        let step = |book: &mut Self, op: &str, payload: Value| {
            if forget_first {
                forget_root(book.root());
            }
            let outputs = call(book.root(), &book.grants, op, payload).unwrap();
            book.grants.extend(outputs.iter().cloned());
            outputs
        };
        let prepared = step(
            self,
            "voice.prepare",
            json!({"script":self.script,"utterance_id":format!("u{utterance}")}),
        );
        let render = find(&prepared, "render_request");
        let made = step(self, "voice.synthesize", json!({"render_request":render}));
        let take = find(&made, "take");
        let audio = find(&made, "audio_bytes");
        let timed = step(
            self,
            "voice.timing",
            json!({"take":take,"render_request":render}),
        );
        assert_eq!(timed.len(), 1);
        vec![render, find(&prepared, "realized_text_map"), audio]
    }
}

#[test]
fn a_books_files_are_read_and_checked_once_for_all_its_passages() {
    let mut book = Book::new(300, 4);
    for utterance in 0..book.utterances {
        book.passage(utterance, false);
    }
    // Twelve calls named the same script. Each large file of its closure was read for
    // its references and hashed by the first call, and by none of the others.
    for (name, r) in [("raw book", &book.raw), ("reading book", &book.reading)] {
        for what in ["walked", "hashed"] {
            assert_eq!(noted(&book.object(r), what), 1, "the {name} is {what} once");
        }
    }
    // The reading book was never decoded with its checks again; its block texts were
    // read from it once.
    assert_eq!(noted(&book.object(&book.reading), "decoded"), 0);
    assert_eq!(noted(&book.object(&book.reading), "indexed"), 1);
}

#[test]
fn what_the_process_keeps_changes_no_output() {
    let mut kept = Book::new(40, 3);
    let mut fresh = Book::new(40, 3);
    for utterance in 0..3 {
        assert_eq!(
            kept.passage(utterance, false),
            fresh.passage(utterance, true),
            "passage {utterance}"
        );
    }
    // With nothing kept, every call hashed the book again.
    assert!(noted(&fresh.object(&fresh.reading), "hashed") >= 9);
}

#[test]
fn a_kept_closure_still_needs_every_grant() {
    let mut book = Book::new(20, 2);
    book.prepare(0).unwrap();
    let payload = json!({"script":book.script,"utterance_id":"u1"});
    // The reading book is named by the script; the raw book only by the reading book.
    for missing in [&book.reading, &book.raw, &book.script] {
        let grants: Vec<_> = book
            .grants
            .iter()
            .filter(|r| *r != missing)
            .cloned()
            .collect();
        assert_eq!(
            call(book.root(), &grants, "voice.prepare", payload.clone()).unwrap_err(),
            "undeclared_artifact"
        );
    }
    // Refusing changed nothing that is kept: with every grant the call passes, unread.
    let hashed = noted(&book.object(&book.reading), "hashed");
    book.prepare(1).unwrap();
    assert_eq!(noted(&book.object(&book.reading), "hashed"), hashed);
}

/// Waits until every file written so far has settled.
fn settle() {
    std::thread::sleep(SETTLED + std::time::Duration::from_millis(150));
}

/// A file is taken as verified only once its last change is two seconds old: a filesystem
/// stamps files from a clock that ticks, and a rewrite inside the tick of the last change
/// would keep the same times. As the Conductor does (its `SETTLED`).
#[test]
fn a_file_changed_within_two_seconds_is_checked_again() {
    let mut book = Book::fresh(20, 3);
    book.prepare(0).unwrap();
    let path = book.object(&book.raw);
    let hashed = noted(&path, "hashed");
    book.prepare(1).unwrap();
    assert!(
        noted(&path, "hashed") > hashed,
        "a fresh file is hashed again"
    );
    settle();
    book.prepare(1).unwrap();
    let hashed = noted(&path, "hashed");
    book.prepare(2).unwrap();
    assert_eq!(noted(&path, "hashed"), hashed, "a settled file is kept");
}

#[test]
fn a_changed_file_is_checked_again() {
    let mut book = Book::new(20, 3);
    book.prepare(0).unwrap();
    for (member, r) in [
        ("raw book", book.raw.clone()),
        ("reading book", book.reading.clone()),
    ] {
        let path = book.object(&r);
        let original = fs::read(&path).unwrap();
        // The same length, one letter changed.
        let mut tampered = original.clone();
        let at = tampered.iter().position(|b| *b == b'S').unwrap();
        tampered[at] = b'Z';
        fs::write(&path, &tampered).unwrap();
        assert_eq!(
            book.prepare(1).unwrap_err(),
            "artifact_integrity",
            "a changed {member} is refused"
        );
        // Still refused: a failed check keeps nothing.
        assert_eq!(book.prepare(1).unwrap_err(), "artifact_integrity");
        let hashed = noted(&path, "hashed");
        fs::write(&path, &original).unwrap();
        book.prepare(1).unwrap();
        assert!(
            noted(&path, "hashed") > hashed,
            "the restored {member} is hashed again"
        );
        // And kept again, once the restored file has settled.
        settle();
        book.prepare(1).unwrap();
        let hashed = noted(&path, "hashed");
        book.prepare(2).unwrap();
        assert_eq!(noted(&path, "hashed"), hashed);
    }
    // The reading book's texts were read again from the restored file.
    assert_eq!(noted(&book.object(&book.reading), "indexed"), 2);
}

#[test]
fn a_symlinked_object_is_never_trusted() {
    let mut book = Book::new(20, 2);
    book.prepare(0).unwrap();
    let path = book.object(&book.raw);
    let moved = book.root().join("moved");
    fs::rename(&path, &moved).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&moved, &path).unwrap();
        assert_eq!(book.prepare(1).unwrap_err(), "invalid_artifact");
        fs::remove_file(&path).unwrap();
    }
    fs::rename(&moved, &path).unwrap();
    book.prepare(1).unwrap();
}

/// The blocks a search of the decoded book and the kept texts must agree on.
fn awkward_blocks() -> Vec<Value> {
    vec![
        json!({"block_id":"a","text":"first a"}),
        json!({"block_id":"a","text":"second a"}),
        json!({"block_id":"no-text"}),
        json!({"block_id":"number-text","text":7}),
        json!({"block_id":"null-text","text":null}),
        json!({"block_id":"then-text","text":8}),
        json!({"block_id":"then-text","text":"never reached"}),
        json!({"block_id":5,"text":"numbered"}),
        json!({"text":"no id"}),
        json!("not an object"),
        json!(null),
        json!({"block_id":"","text":"empty id"}),
        json!({"block_id":"é","text":"accent"}),
    ]
}

#[test]
fn kept_texts_answer_as_a_search_of_the_decoded_book() {
    let blocks = awkward_blocks();
    let texts = BlockTexts::new(&blocks);
    for id in [
        "a",
        "no-text",
        "number-text",
        "null-text",
        "then-text",
        "5",
        "",
        "é",
        "missing",
        "not an object",
    ] {
        let searched = blocks
            .iter()
            .find(|b| b["block_id"] == json!(id))
            .map(|b| b["text"].as_str());
        assert_eq!(texts.get(id), searched, "block {id:?}");
    }
}

#[test]
fn texts_read_from_the_bytes_are_the_decoded_books() {
    let book = |blocks: Value| {
        crate::canonical(&json!({"schema_id":"whisperbook.reading_book","schema_version":1,"language":"en","raw_book":{"sha256":"0","byte_length":1},"blocks":blocks,"z":{"blocks":[{"block_id":"a","text":"nested, never read"}]}}))
            .unwrap()
    };
    for blocks in [
        Value::Array(awkward_blocks()),
        json!([]),
        json!([{"block_id":"a","text":"Once \"quoted\"\nand 😀."}]),
    ] {
        let decoded = BlockTexts::new(blocks.as_array().unwrap());
        let read = BlockTexts::from_bytes(&book(blocks.clone())).unwrap();
        assert_eq!(read.texts, decoded.texts, "{blocks}");
        assert_eq!(read.bytes, decoded.bytes, "{blocks}");
    }
    // No array to read: the decoded book decides (`blocks must be an array`).
    for bytes in [
        crate::canonical(&json!({"schema_id":"whisperbook.reading_book","schema_version":1}))
            .unwrap(),
        book(json!({"block_id":"a","text":"x"})),
        book(json!("a")),
        b"{\"blocks\":[{\"block_id\":\"a\",\"text\":\"x\"}]".to_vec(),
        b"{\"blocks\":[{\"block_id\":\"a\",\"text\":\"x\"}]} {}".to_vec(),
        b"[]".to_vec(),
    ] {
        assert!(
            BlockTexts::from_bytes(&bytes).is_none(),
            "{}",
            String::from_utf8_lossy(&bytes)
        );
    }
}

#[test]
fn a_block_is_read_the_same_from_kept_texts_and_from_the_decoded_book() {
    let dir = tempfile::tempdir().unwrap();
    let writer = Store::new(dir.path(), vec![]).unwrap();
    let reading = writer
        .put_json(&json!({"schema_id":"whisperbook.reading_book","schema_version":1,"blocks":awkward_blocks()}))
        .unwrap();
    let other = writer
        .put_json(&json!({"schema_id":"whisperbook.raw_book","schema_version":1,"blocks":[]}))
        .unwrap();
    let store = Store::new(dir.path(), vec![reading.clone(), other.clone()]).unwrap();
    settle();
    let ids = [
        json!("a"),
        json!("no-text"),
        json!("number-text"),
        json!("then-text"),
        json!("missing"),
        json!(5),
        json!(null),
        json!(""),
    ];
    let read = |store: &Store| {
        ids.iter()
            .map(|id| {
                store
                    .block_text(&json!(reading), id)
                    .map_err(|e| (e.code, e.message))
            })
            .collect::<Vec<_>>()
    };
    // Nothing is kept yet: each block is searched in the decoded book.
    let decoded = read(&store);
    assert_eq!(
        noted(&dir.path().join("objects").join(&reading.sha256), "indexed"),
        0
    );
    assert_eq!(decoded[0], Ok("first a".to_owned()));
    assert_eq!(decoded[1].as_ref().unwrap_err().0, "invalid_request");
    assert_eq!(decoded[4].as_ref().unwrap_err().0, "invalid_range");
    assert_eq!(decoded[5], Ok("numbered".to_owned()));
    store
        .verify_tree(&reading, &mut Default::default())
        .unwrap();
    assert_eq!(read(&store), decoded);
    assert_eq!(
        noted(&dir.path().join("objects").join(&reading.sha256), "indexed"),
        1
    );
    // Another kind of artifact is refused before anything is read, as it was.
    assert_eq!(
        store
            .block_text(&json!(other), &json!("a"))
            .unwrap_err()
            .code,
        "invalid_artifact"
    );
    // Without the grant, kept texts are not read.
    let ungranted = Store::new(dir.path(), vec![]).unwrap();
    assert_eq!(
        ungranted
            .block_text(&json!(reading), &json!("a"))
            .unwrap_err()
            .code,
        "undeclared_artifact"
    );
}

#[test]
fn a_book_without_a_block_list_fails_as_before() {
    let dir = tempfile::tempdir().unwrap();
    let writer = Store::new(dir.path(), vec![]).unwrap();
    let reading = writer
        .put_json(
            &json!({"schema_id":"whisperbook.reading_book","schema_version":1,"blocks":"none"}),
        )
        .unwrap();
    let store = Store::new(dir.path(), vec![reading.clone()]).unwrap();
    let decoded = store.block_text(&json!(reading), &json!("a")).unwrap_err();
    store
        .verify_tree(&reading, &mut Default::default())
        .unwrap();
    let kept = store.block_text(&json!(reading), &json!("a")).unwrap_err();
    assert_eq!((kept.code, kept.message), (decoded.code, decoded.message));
}

fn artifact(n: usize) -> ArtifactRef {
    ArtifactRef {
        schema_id: "whisperbook.test".into(),
        schema_version: 1,
        sha256: format!("{n:064x}"),
        media_type: "application/json".into(),
        byte_length: 1,
    }
}

#[test]
fn the_same_bytes_under_another_reference_are_not_kept() {
    let root = tempfile::tempdir().unwrap();
    let r = artifact(1);
    record(root.path(), &r, [1; 7], vec![]);
    assert_eq!(known(root.path(), &r), Some([1; 7]));
    for other in [
        ArtifactRef {
            schema_id: "whisperbook.other".into(),
            ..r.clone()
        },
        ArtifactRef {
            media_type: "audio/wav".into(),
            ..r.clone()
        },
        ArtifactRef {
            byte_length: 2,
            ..r.clone()
        },
    ] {
        assert_eq!(known(root.path(), &other), None);
        assert!(closure(root.path(), &other).is_none());
    }
    // Nor under another store.
    let elsewhere = tempfile::tempdir().unwrap();
    assert_eq!(known(elsewhere.path(), &r), None);
}

#[test]
fn a_closure_is_kept_only_when_every_member_is() {
    let root = tempfile::tempdir().unwrap();
    let (top, middle, leaf) = (artifact(1), artifact(2), artifact(3));
    record(
        root.path(),
        &top,
        [1; 7],
        vec![middle.clone(), leaf.clone()],
    );
    record(root.path(), &middle, [2; 7], vec![leaf.clone()]);
    assert!(closure(root.path(), &top).is_none(), "the leaf is unknown");
    record(root.path(), &leaf, [3; 7], vec![]);
    let mut members = closure(root.path(), &top).unwrap();
    members.sort_by_key(|(_, file)| *file);
    assert_eq!(
        members,
        vec![
            (top.clone(), [1; 7]),
            (middle.clone(), [2; 7]),
            (leaf, [3; 7])
        ]
    );
    forget(root.path(), &middle);
    assert!(closure(root.path(), &top).is_none());
}

#[test]
fn the_oldest_verified_artifacts_leave_first() {
    let root = PathBuf::from("/bounded");
    let mut kept = Verified {
        entries: HashMap::new(),
        order: VecDeque::new(),
    };
    for n in 0..5 {
        kept.insert(
            (root.clone(), artifact(n)),
            ([n as u64; 7], vec![].into()),
            3,
        );
    }
    // Recording one again neither duplicates it nor moves it.
    kept.insert((root.clone(), artifact(3)), ([9; 7], vec![].into()), 3);
    assert_eq!(kept.entries.len(), 3);
    assert_eq!(kept.order.len(), 3);
    for n in 0..2 {
        assert!(!kept.entries.contains_key(&(root.clone(), artifact(n))));
    }
    assert_eq!(kept.entries[&(root.clone(), artifact(3))].0, [9; 7]);
}

#[test]
fn kept_readings_are_bounded_in_books_and_bytes() {
    let reading = |n: usize, text: &str| Reading {
        key: (PathBuf::from("/bounded"), artifact(n)),
        file: [n as u64; 7],
        texts: Arc::new(BlockTexts::new(&[json!({"block_id":"b","text":text})])),
    };
    let size = reading(0, "text").texts.bytes;
    let mut kept = VecDeque::new();
    let names = |kept: &VecDeque<Reading>| kept.iter().map(|r| r.file[0]).collect::<Vec<_>>();
    for n in 0..3 {
        admit(&mut kept, reading(n, "text"), 2, 10 * size);
    }
    assert_eq!(names(&kept), [1, 2], "two books: the oldest left");
    admit(&mut kept, reading(1, "text"), 2, 10 * size);
    assert_eq!(names(&kept), [2, 1], "a book read again is the newest");
    admit(&mut kept, reading(3, "text"), 2, size + size / 2);
    assert_eq!(names(&kept), [3], "the bytes bound holds one of this size");
    admit(
        &mut kept,
        reading(4, &"long ".repeat(100)),
        2,
        size + size / 2,
    );
    assert_eq!(names(&kept), [3], "a book over the bound is not kept");
}
