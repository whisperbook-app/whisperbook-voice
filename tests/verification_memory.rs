//! Every operation checks the whole reference closure of its payload. For a long book that
//! closure is tens of megabytes of JSON (on a 2,390-page PDF: reading book 25 MB, mentions
//! 16 MB, raw book 15 MB, cast candidates 14 MB). The check must not hold the closure as
//! decoded `serde_json::Value` trees, which cost many times their bytes. voice.prepare and
//! voice.synthesize need one block of the reading book: they find it in the book's bytes, and
//! the block texts a process keeps are read from the bytes one block at a time, so the whole
//! book is never decoded either, before or after its files have settled. This binary counts
//! the heap with its own allocator, so it holds this one test. All text is synthetic.
use serde_json::{json, Value};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};
use whisperbook_voice::*;

struct Counting;
static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Relaxed) + layout.size();
            PEAK.fetch_max(now, Relaxed);
        }
        pointer
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        CURRENT.fetch_sub(layout.size(), Relaxed);
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let moved = unsafe { System.realloc(pointer, layout, size) };
        if !moved.is_null() {
            if size >= layout.size() {
                let now = CURRENT.fetch_add(size - layout.size(), Relaxed) + size - layout.size();
                PEAK.fetch_max(now, Relaxed);
            } else {
                CURRENT.fetch_sub(layout.size() - size, Relaxed);
            }
        }
        moved
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The heap this closure needs above what was live before it, at its peak.
fn peak_above_start<T>(run: impl FnOnce() -> T) -> (usize, T) {
    let start = CURRENT.load(Relaxed);
    PEAK.store(start, Relaxed);
    let out = run();
    (PEAK.load(Relaxed) - start, out)
}

/// A book whose closure holds `blocks` synthetic sentences in each of its raw book, reading
/// book and mentions, prepared and synthesized for one utterance, from its last block.
struct Book {
    dir: tempfile::TempDir,
    grants: Vec<ArtifactRef>,
    cast: ArtifactRef,
    library: ArtifactRef,
    script: ArtifactRef,
    render: ArtifactRef,
    take: ArtifactRef,
    sizes: Vec<u64>,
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
fn run(root: &Path, grants: &mut Vec<ArtifactRef>, op: &str, payload: Value) -> Vec<ArtifactRef> {
    let inv = Invocation {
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
    execute(&inv, root, Limits::default(), |e| events.push(e))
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
impl Book {
    fn new(blocks: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path(), vec![]).unwrap();
        let mut grants = vec![];
        let mut sizes = vec![];
        let mut put = |id: &str, mut v: Value| {
            v["schema_id"] = json!(format!("whisperbook.{id}"));
            v["schema_version"] = json!(1);
            let r = store.put_json(&v).unwrap();
            sizes.push(r.byte_length);
            grants.push(r.clone());
            r
        };
        let sentence = |i: usize| format!("Sentence number {i} of the synthetic fixture.");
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
        let mentions = put(
            "mentions",
            json!({"reading_book":reading,"mentions":(0..blocks).map(|i| json!({"mention_id":format!("m{i}"),"block_id":format!("b{i}"),"range":{"start":0,"end":8},"text":"Sentence"})).collect::<Vec<_>>()}),
        );
        let cast = put(
            "cast_candidates",
            json!({"mention_sets":[mentions],"candidates":[{"candidate_id":"c","labels":["Alice"],"evidence":[]}]}),
        );
        let library = put(
            "voice_library",
            json!({"voices":[{"voice_id":"v","engine_id":"diagnostic","preset_id":"tone","language":"en","license":"synthetic test fixture","model_assets":[]}]}),
        );
        let assignment = put(
            "voice_assignment",
            json!({"voice_library":library,"cast_candidates":cast,"assignments":[],"narrator_voice_id":"v"}),
        );
        let last = blocks - 1;
        let text = sentence(last);
        let script = put(
            "script",
            json!({"reading_book":reading,"voice_assignment":assignment,"chapter_id":"ch","utterances":[{"utterance_id":"u","block_id":format!("b{last}"),"range":{"start":0,"end":text.len()},"text":text,"speaker_kind":"narrator","voice_id":"v","pause_after_ms":50}]}),
        );
        drop(put);
        let render = find(
            &run(
                dir.path(),
                &mut grants,
                "voice.prepare",
                json!({"script":script,"utterance_id":"u"}),
            ),
            "render_request",
        );
        let take = find(
            &run(
                dir.path(),
                &mut grants,
                "voice.synthesize",
                json!({"render_request":render}),
            ),
            "take",
        );
        Self {
            dir,
            grants,
            cast,
            library,
            script,
            render,
            take,
            sizes,
        }
    }
    /// The heap voice.prepare and voice.synthesize need above the start, at their peaks.
    fn passage_peaks(&mut self) -> (usize, usize) {
        let root = self.dir.path().to_path_buf();
        let mut grants = self.grants.clone();
        let prepare = json!({"script":self.script,"utterance_id":"u"});
        let synthesize = json!({"render_request":self.render});
        let (prepare, _) = peak_above_start(|| run(&root, &mut grants, "voice.prepare", prepare));
        let (synthesize, _) =
            peak_above_start(|| run(&root, &mut grants, "voice.synthesize", synthesize));
        (prepare, synthesize)
    }
    fn largest(&self) -> usize {
        *self.sizes.iter().max().unwrap() as usize
    }
    fn closure(&self) -> usize {
        self.sizes.iter().sum::<u64>() as usize
    }
    /// The heap voice.timing and voice.suggest need above the start, at their peaks.
    fn peaks(&mut self) -> (usize, usize) {
        let root = self.dir.path().to_path_buf();
        let mut grants = self.grants.clone();
        let timing = json!({"take":self.take,"render_request":self.render});
        let suggest = json!({"cast_candidates":self.cast,"voice_library":self.library});
        let (timing, _) = peak_above_start(|| run(&root, &mut grants, "voice.timing", timing));
        let (suggest, _) = peak_above_start(|| run(&root, &mut grants, "voice.suggest", suggest));
        (timing, suggest)
    }
}

#[test]
fn no_operation_holds_a_long_books_decoded_trees() {
    let mut control = Book::new(1);
    let mut book = Book::new(12_000);
    let (largest, closure) = (book.largest(), book.closure());
    // Files written a moment ago: each call verifies them in full.
    let (control_fresh_prepare, control_fresh_synthesize) = control.passage_peaks();
    let (fresh_prepare, fresh_synthesize) = book.passage_peaks();
    // Settled files, as a book imported earlier has: the first prepare reads and keeps the
    // block texts.
    std::thread::sleep(std::time::Duration::from_millis(2_300));
    let (control_timing, control_suggest) = control.peaks();
    let (control_prepare, control_synthesize) = control.passage_peaks();
    let (timing, suggest) = book.peaks();
    let (prepare, synthesize) = book.passage_peaks();
    println!(
        "VERIFICATION_MEMORY closure_bytes={closure} largest_artifact_bytes={largest} control_timing={control_timing} timing={timing} control_suggest={control_suggest} suggest={suggest} control_fresh_prepare={control_fresh_prepare} fresh_prepare={fresh_prepare} control_fresh_synthesize={control_fresh_synthesize} fresh_synthesize={fresh_synthesize} control_prepare={control_prepare} prepare={prepare} control_synthesize={control_synthesize} synthesize={synthesize}"
    );
    // An operation may hold an artifact's bytes and what it keeps of them (2× the largest),
    // never a decoded tree of the closure or of the reading book, about ten times its bytes.
    for (op, peak, control) in [
        ("voice.timing", timing, control_timing),
        ("voice.suggest", suggest, control_suggest),
        (
            "voice.prepare, fresh files",
            fresh_prepare,
            control_fresh_prepare,
        ),
        (
            "voice.synthesize, fresh files",
            fresh_synthesize,
            control_fresh_synthesize,
        ),
        ("voice.prepare, settled files", prepare, control_prepare),
        (
            "voice.synthesize, settled files",
            synthesize,
            control_synthesize,
        ),
    ] {
        assert!(
            peak < control + 2 * largest,
            "{op} peaked {peak} bytes above the start, its one-block control {control}; the closure is {closure} bytes, its largest artifact {largest}"
        );
    }
}
