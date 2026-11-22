//! What this process has already verified, kept from one invocation to the next.
//!
//! A host prepares a book one passage at a time: `voice.prepare`, `voice.synthesize` and
//! `voice.timing` for each, every call naming the same script and so the same closure. On
//! a 2,390-page PDF that closure is about 80 MB of JSON (reading book 25 MB, mentions
//! 16 MB, raw book 15 MB, cast candidates 14 MB) and the 145 MB model pack. Reading,
//! hashing and scanning it again on every call was most of a passage's preparation
//! (measured on a phone, whisperbook-speaker-model phase 4): the speech model itself was
//! an eighth of it.
//!
//! Two things are kept, both bounded and both only while each file is the same file:
//! - the artifacts verified completely, with their direct references (`record`, `closure`);
//! - the block texts of the reading books `voice.prepare` reads one block from (`BlockTexts`).
//!
//! A grant is never kept: the store checks every member of a closure against the
//! invocation at hand before it trusts anything here.
use super::ArtifactRef;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// What an artifact's file was when its bytes were verified: device, inode, length, and
/// modification and change times. A later read trusts that verification only while the
/// file is still this file.
pub(super) type Fingerprint = [u64; 7];

/// How long a file must have been left unchanged before this process takes it as verified.
/// A filesystem stamps a file from a clock that ticks: on Linux two writes inside one tick
/// (1 to 10 ms) leave the same times. Two seconds also cover a filesystem that keeps whole
/// seconds. The Conductor applies the same rule.
pub(super) const SETTLED: std::time::Duration = std::time::Duration::from_secs(2);

/// The fingerprint of a regular file that is not a symlink and has [`SETTLED`]. `None`
/// where there is no such file, for a file changed within [`SETTLED`], and on targets
/// without these fields, where nothing is ever trusted.
pub(super) fn file_fingerprint(path: &Path) -> Option<Fingerprint> {
    #[cfg(unix)]
    {
        // The clock is read first: a change made while the file is examined carries a
        // later time, so it is never taken as settled.
        let now = now()?;
        let metadata = std::fs::symlink_metadata(path).ok()?;
        let file = metadata
            .file_type()
            .is_file()
            .then(|| super::fingerprint(&metadata))?;
        settled(&file, now).then_some(file)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// The time since the epoch, read before a file is examined.
pub(super) fn now() -> Option<std::time::Duration> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
}

/// A file whose last change, the later of its modification and change times, is at least
/// [`SETTLED`] before `now`. A time in the future is not settled.
pub(super) fn settled(file: &Fingerprint, now: std::time::Duration) -> bool {
    let at =
        |seconds: u64, nanos: u64| i128::from(seconds as i64) * 1_000_000_000 + i128::from(nanos);
    let last = at(file[3], file[4]).max(at(file[5], file[6]));
    now.as_nanos() as i128 - last >= SETTLED.as_nanos() as i128
}

type Key = (PathBuf, ArtifactRef);

/// Artifacts this process verified completely (grant aside): bytes, length, digest and,
/// for JSON, the schema envelope, the canonical form and every reference inside, each of
/// those verified the same way. Kept per store root, with the file each was read from.
struct Verified {
    entries: HashMap<Key, (Fingerprint, Arc<[ArtifactRef]>)>,
    order: VecDeque<Key>,
}
/// A long book's closure is about 420 artifacts, and each passage adds five.
const VERIFIED_ENTRIES: usize = 16 * 1024;
static VERIFIED: Mutex<Option<Verified>> = Mutex::new(None);
impl Verified {
    fn insert(&mut self, key: Key, value: (Fingerprint, Arc<[ArtifactRef]>), limit: usize) {
        if self.entries.insert(key.clone(), value).is_none() {
            self.order.push_back(key);
            while self.order.len() > limit {
                if let Some(old) = self.order.pop_front() {
                    self.entries.remove(&old);
                }
            }
        }
    }
}
fn verified<T>(f: impl FnOnce(&mut Verified) -> T) -> T {
    let mut guard = VERIFIED.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(|| Verified {
        entries: HashMap::new(),
        order: VecDeque::new(),
    }))
}

/// Records an artifact whose bytes, and whose references' whole closures, were verified
/// while its file was `file`.
pub(super) fn record(root: &Path, r: &ArtifactRef, file: Fingerprint, refs: Vec<ArtifactRef>) {
    let key = (root.to_path_buf(), r.clone());
    verified(|v| v.insert(key, (file, refs.into()), VERIFIED_ENTRIES));
}

/// The file `r` was verified from, if this process verified it.
pub(super) fn known(root: &Path, r: &ArtifactRef) -> Option<Fingerprint> {
    verified(|v| {
        v.entries
            .get(&(root.to_path_buf(), r.clone()))
            .map(|(file, _)| *file)
    })
}

/// `r` and every artifact its closure reaches, each with the file it was verified from.
/// `None` unless this process verified all of them.
pub(super) fn closure(root: &Path, r: &ArtifactRef) -> Option<Vec<(ArtifactRef, Fingerprint)>> {
    verified(|v| {
        let mut members = vec![];
        let mut seen = HashSet::new();
        let mut stack = vec![r.clone()];
        while let Some(member) = stack.pop() {
            if !seen.insert(member.clone()) {
                continue;
            }
            let (file, refs) = v.entries.get(&(root.to_path_buf(), member.clone()))?;
            stack.extend(refs.iter().cloned());
            members.push((member, *file));
        }
        Some(members)
    })
}

/// Forgets one artifact, so the next read verifies it in full.
pub(super) fn forget(root: &Path, r: &ArtifactRef) {
    let key = (root.to_path_buf(), r.clone());
    verified(|v| {
        if v.entries.remove(&key).is_some() {
            v.order.retain(|kept| *kept != key);
        }
    });
}

/// The texts of a reading book's blocks, by block id: what `voice.prepare` needs from a
/// book it would otherwise decode whole, twice per passage, to read one block.
pub(super) struct BlockTexts {
    /// The first block with each string id, as a search of the decoded book finds it; its
    /// text when that is a string.
    texts: HashMap<Box<str>, Option<Box<str>>>,
    bytes: usize,
}
impl BlockTexts {
    pub(super) fn new(blocks: &[serde_json::Value]) -> Self {
        let mut texts = Self {
            texts: HashMap::new(),
            bytes: 0,
        };
        for block in blocks {
            texts.add(block);
        }
        texts
    }
    /// The same texts, read from a reading book's bytes one block at a time, so the book is
    /// never held decoded. `None` where `new` over the decoded book must decide: bytes that
    /// do not decode, or no `blocks` array.
    pub(super) fn from_bytes(book: &[u8]) -> Option<Self> {
        let mut texts = Self {
            texts: HashMap::new(),
            bytes: 0,
        };
        super::blocks_of(book, |block| {
            texts.add(&block);
            true
        })?;
        Some(texts)
    }
    fn add(&mut self, block: &serde_json::Value) {
        if let Some(id) = block["block_id"].as_str() {
            let bytes = &mut self.bytes;
            self.texts.entry(Box::from(id)).or_insert_with(|| {
                let text = block["text"].as_str();
                *bytes += id.len() + text.map_or(0, str::len) + 64;
                text.map(Box::from)
            });
        }
    }
    /// The block with this id: `None` when the book has none, `Some(None)` when its text
    /// is not a string.
    pub(super) fn get(&self, block_id: &str) -> Option<Option<&str>> {
        self.texts.get(block_id).map(|text| text.as_deref())
    }
}

struct Reading {
    key: Key,
    file: Fingerprint,
    texts: Arc<BlockTexts>,
}
/// A worker prepares one book at a time; a second is kept across a change of book.
const READINGS: usize = if cfg!(test) { 64 } else { 2 };
/// The omnibus that prompted this holds 4.7 MB of text in 40,000 blocks.
const READING_BYTES: usize = 128 << 20;
static READING_TEXTS: Mutex<VecDeque<Reading>> = Mutex::new(VecDeque::new());

/// Held while a reading book's block texts are looked up and, if absent, read.
pub(super) fn reading_turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(|e| e.into_inner())
}

/// The block texts kept for a reading book, if they were read from `file`.
pub(super) fn reading(root: &Path, r: &ArtifactRef, file: Fingerprint) -> Option<Arc<BlockTexts>> {
    let readings = READING_TEXTS.lock().unwrap_or_else(|e| e.into_inner());
    readings
        .iter()
        .find(|kept| kept.file == file && kept.key.0 == root && kept.key.1 == *r)
        .map(|kept| kept.texts.clone())
}

/// Keeps a reading book's block texts, the most recent books within the bounds.
pub(super) fn keep_reading(
    root: &Path,
    r: &ArtifactRef,
    file: Fingerprint,
    texts: &Arc<BlockTexts>,
) {
    let mut readings = READING_TEXTS.lock().unwrap_or_else(|e| e.into_inner());
    admit(
        &mut readings,
        Reading {
            key: (root.to_path_buf(), r.clone()),
            file,
            texts: texts.clone(),
        },
        READINGS,
        READING_BYTES,
    );
}
fn admit(readings: &mut VecDeque<Reading>, new: Reading, books: usize, bytes: usize) {
    readings.retain(|kept| kept.key != new.key);
    if new.texts.bytes > bytes {
        return;
    }
    readings.push_back(new);
    while readings.len() > books
        || readings.iter().map(|kept| kept.texts.bytes).sum::<usize>() > bytes
    {
        readings.pop_front();
    }
}

/// Test only: what this process did to each object file, counted per path.
#[cfg(test)]
static NOTED: Mutex<Option<HashMap<(PathBuf, &'static str), usize>>> = Mutex::new(None);
#[cfg(test)]
pub(super) fn note(path: &Path, what: &'static str) {
    *NOTED
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .entry((path.to_path_buf(), what))
        .or_default() += 1;
}
#[cfg(test)]
pub(super) fn noted(path: &Path, what: &'static str) -> usize {
    NOTED
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|noted| noted.get(&(path.to_path_buf(), what)).copied())
        .unwrap_or(0)
}
/// Test only: forgets everything kept for one store, as a new process would start.
#[cfg(test)]
pub(super) fn forget_root(root: &Path) {
    verified(|v| {
        v.entries.retain(|(kept, _), _| kept != root);
        v.order.retain(|(kept, _)| kept != root);
    });
    READING_TEXTS
        .lock()
        .unwrap()
        .retain(|kept| kept.key.0 != root);
}

#[cfg(test)]
#[path = "verified_tests.rs"]
mod tests;
