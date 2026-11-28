//! Artifact-scoped Voice v1 processor. JSON DTOs are intentionally independent of sibling runtimes.
mod canonical_check;
pub mod piper;
pub mod reading;
pub mod supertonic;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
};

pub const ADAPTER: &str = "whisperbook-voice";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const LEGACY_VERSION: &str = "0.1.0";
pub const TYPOGRAPHY_VERSION: &str = "1.0.0";
/// Earlier labels this release runs as its own. Two different builds were labelled 1.1.0
/// (`936928d`, which the app shipped, and this line up to 1.2.0), and 1.1.1 is that shipped
/// build with the timing fix. Books pinned to either run as this release. Since 1.3.0 that
/// includes the trimmed Supertonic takes and passage timing: the app is not public and keeps no
/// compatibility with earlier books (owner, 2026-11-28).
pub const PRIOR_VERSIONS: [&str; 2] = ["1.1.0", "1.1.1"];
/// Whether a pin selects this release's behaviour (its own label or one of [`PRIOR_VERSIONS`]).
fn current(adapter_version: &str) -> bool {
    adapter_version == VERSION || PRIOR_VERSIONS.contains(&adapter_version)
}
/// Feature token: Script version 2 carries one language per utterance and that
/// language, not the voice-library entry's, becomes the render language.
pub const BLOCK_LANGUAGE: &str = "reading.block_language.v1";
/// Capability token (never a required feature): every operation accepts a grant set that
/// contains its dereferenced set, and checks nothing beyond it.
pub const GRANTS_DEREFERENCED: &str = "grants.dereferenced.v1";
const ENGINES: [&str; 6] = [
    "diagnostic",
    "system-say",
    "external-native",
    "android-system-tts",
    "supertonic3",
    "piper-vits",
];
/// The engine behind an advertised profile id: the one table `describe` and `engine` share.
fn profile_engine(profile_id: &str) -> Option<&'static str> {
    match profile_id {
        "diagnostic-v1" => Some("diagnostic"),
        "system-say-v1" => Some("system-say"),
        "external-native-v1" => Some("external-native"),
        "android-system-tts-v1" => Some("android-system-tts"),
        supertonic::PROFILE => Some("supertonic3"),
        piper::PROFILE => Some("piper-vits"),
        _ => None,
    }
}
/// Exact language tags each engine can speak. Every profile entry of `describe` lists the
/// tags of its engine from this table, and the per-utterance language check reads it too.
pub(crate) fn engine_languages(engine: &str) -> &'static [&'static str] {
    match engine {
        "piper-vits" => &["fr"],
        "supertonic3" | "diagnostic" | "system-say" | "external-native" | "android-system-tts" => {
            &["en", "fr"]
        }
        _ => &[],
    }
}
/// Tags compare exactly and ASCII case-insensitively: no primary-subtag or region fallback.
pub(crate) fn language_listed<S: AsRef<str>>(languages: &[S], tag: &str) -> bool {
    languages
        .iter()
        .any(|listed| listed.as_ref().eq_ignore_ascii_case(tag))
}
/// Operation features an entry honours; `describe` lists them per entry and the request gate
/// checks them. Only the current adapter version (and the pins it runs as its own) reads block languages; the diagnostic tone
/// is a feature of the diagnostic profile alone.
fn entry_features(operation: &str, profile_id: &str, adapter_version: &str) -> Vec<&'static str> {
    let mut features = vec![];
    if profile_id == "diagnostic-v1" {
        features.push("diagnostic.audio");
    }
    if operation == "voice.prepare" && current(adapter_version) {
        features.push(BLOCK_LANGUAGE);
    }
    features.push(GRANTS_DEREFERENCED);
    features
}
fn advertised_languages() -> Vec<&'static str> {
    let all: BTreeSet<_> = ENGINES
        .iter()
        .flat_map(|e| engine_languages(e).iter().copied())
        .collect();
    all.into_iter().collect()
}
/// Release the bounded warm neural engine when the host worker becomes idle.
#[no_mangle]
pub extern "C" fn wb_voice_release_models() {
    let _ = supertonic::release_models();
    let _ = piper::release_models();
}
pub type Result<T> = std::result::Result<T, Error>;
#[derive(Debug, Clone, Serialize)]
pub struct Error {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for Error {}
fn err(code: &str, msg: impl Into<String>) -> Error {
    Error {
        code: code.into(),
        message: msg.into(),
        retryable: false,
    }
}
fn wire_error(error: &Error) -> Value {
    let code = if error.code.starts_with("unsupported") {
        "unsupported"
    } else {
        match error.code.as_str() {
            "cancelled" => "cancelled",
            "limit_exceeded" => "resource_exhausted",
            "profile_drift" | "stale_timing" | "stale_revision" => "conflict",
            "artifact_integrity" | "artifact_collision" => "integrity_failure",
            "io_error" | "synthesis_failed" | "audio_quality" | "internal_error" => "unavailable",
            _ => "invalid_input",
        }
    };
    json!({"code":code,"message":format!("{}: {}",error.code,error.message),"retryable":error.retryable})
}
fn io(e: impl std::fmt::Display) -> Error {
    err("io_error", e.to_string())
}
pub fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
pub fn canonical(value: &Value) -> Result<Vec<u8>> {
    serde_jcs::to_vec(value).map_err(io)
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRef {
    pub schema_id: String,
    pub schema_version: u32,
    pub sha256: String,
    pub media_type: String,
    pub byte_length: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionProfile {
    pub profile_id: String,
    pub adapter_id: String,
    pub adapter_version: String,
    pub model_assets: Vec<ArtifactRef>,
    pub settings: Value,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub operation_id: String,
    pub operation_version: u32,
    pub payload: Value,
    pub input_artifacts: Vec<ArtifactRef>,
    pub required_features: Vec<String>,
    pub execution_profile: ExecutionProfile,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invocation {
    pub execution_id: String,
    pub attempt_id: String,
    pub request: Request,
}

#[cfg(not(target_os = "android"))]
fn publish_noclobber(tmp: tempfile::NamedTempFile, path: &Path) -> std::io::Result<()> {
    tmp.persist_noclobber(path).map(|_| ()).map_err(|e| e.error)
}
#[cfg(target_os = "android")]
fn publish_noclobber(tmp: tempfile::NamedTempFile, path: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let source = std::ffi::CString::new(tmp.path().as_os_str().as_bytes())?;
    let destination = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // Android app-data SELinux commonly forbids hard links. Kernel no-replace rename
    // preserves atomic publication without opening an overwrite race.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            destination.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Artifact versions this adapter reads (and advertises in `input_schema_versions`). Only
/// artifacts it opens appear; version 2 exists for the block-language pair, the Script and the
/// reading_book. Anything else it never dereferences, so no version of it is a concern here.
fn accepted_versions(schema_id: &str) -> &'static [u64] {
    match schema_id {
        "whisperbook.script" | "whisperbook.reading_book" => &[1, 2],
        _ => &[1],
    }
}

/// Host-local store; no paths occur in portable requests. Input grants match full tuples.
pub struct Store {
    root: PathBuf,
    grants: HashSet<ArtifactRef>,
}
impl Store {
    pub fn new(root: impl AsRef<Path>, grants: Vec<ArtifactRef>) -> Result<Self> {
        fs::create_dir_all(root.as_ref().join("objects")).map_err(io)?;
        Ok(Self {
            root: root.as_ref().into(),
            grants: grants.into_iter().collect(),
        })
    }
    pub fn read(&self, r: &ArtifactRef) -> Result<Vec<u8>> {
        if !self.grants.contains(r) {
            return Err(err(
                "undeclared_artifact",
                "Artifact lacks explicit full-reference grant",
            ));
        }
        self.read_verified(r)
    }
    fn object_path(&self, r: &ArtifactRef) -> Result<PathBuf> {
        // Decided from the reference alone, before any byte is read.
        if !accepted_versions(&r.schema_id).contains(&u64::from(r.schema_version)) {
            return Err(err(
                "unsupported_version",
                format!(
                    "Artifact {} version {} is not advertised",
                    r.schema_id, r.schema_version
                ),
            ));
        }
        if r.sha256.len() != 64
            || !r
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(err("invalid_artifact", "Invalid reference digest"));
        }
        let path = self.root.join("objects").join(&r.sha256);
        if fs::symlink_metadata(&path)
            .map_err(io)?
            .file_type()
            .is_symlink()
        {
            return Err(err("invalid_artifact", "Symlink object rejected"));
        }
        Ok(path)
    }
    fn verify(&self, r: &ArtifactRef) -> Result<()> {
        if !self.grants.contains(r) {
            return Err(err(
                "undeclared_artifact",
                "Artifact lacks explicit full-reference grant",
            ));
        }
        let path = self.object_path(r)?;
        if fs::metadata(&path).map_err(io)?.len() != r.byte_length
            || file_digest(&path)? != r.sha256
        {
            return Err(err("artifact_integrity", "Length or digest mismatch"));
        }
        Ok(())
    }
    fn read_verified(&self, r: &ArtifactRef) -> Result<Vec<u8>> {
        let b = fs::read(self.object_path(r)?).map_err(io)?;
        if b.len() as u64 != r.byte_length || sha(&b) != r.sha256 {
            return Err(err("artifact_integrity", "Length or digest mismatch"));
        }
        Ok(b)
    }
    pub fn read_json(&self, r: &ArtifactRef) -> Result<Value> {
        if r.media_type != "application/json" {
            return Err(err(
                "invalid_artifact",
                "JSON reference must declare application/json",
            ));
        }
        let b = self.read(r)?;
        let v: Value = serde_json::from_slice(&b).map_err(io)?;
        let allowed = accepted_versions(&r.schema_id);
        if v["schema_id"] != r.schema_id
            || !v["schema_version"]
                .as_u64()
                .is_some_and(|n| allowed.contains(&n) && n == u64::from(r.schema_version))
        {
            return Err(err("artifact_integrity", "Schema envelope mismatch"));
        }
        if canonical(&v)? != b {
            return Err(err(
                "invalid_artifact",
                "JSON input is not RFC8785 canonical",
            ));
        }
        Ok(v)
    }
    /// The bytes of a JSON artifact that passes `read_json`'s checks, made on the bytes
    /// without decoding them into a `Value`. `None` when the canonical check cannot accept
    /// them: the caller then decodes, so its result and errors are `read_json`'s.
    fn canonical_bytes(&self, r: &ArtifactRef) -> Result<Option<Vec<u8>>> {
        if r.media_type != "application/json" {
            return Ok(None);
        }
        let b = self.read(r)?;
        Ok(canonical_check::envelope(&b)
            .is_some_and(|e| e.names(r))
            .then_some(b))
    }
    pub fn put(&self, schema: &str, media: &str, b: &[u8]) -> Result<ArtifactRef> {
        self.put_versioned(schema, 1, media, b)
    }
    fn put_versioned(
        &self,
        schema: &str,
        version: u32,
        media: &str,
        b: &[u8],
    ) -> Result<ArtifactRef> {
        let r = ArtifactRef {
            schema_id: schema.into(),
            schema_version: version,
            sha256: sha(b),
            media_type: media.into(),
            byte_length: b.len() as u64,
        };
        let path = self.root.join("objects").join(&r.sha256);
        let mut tmp = tempfile::NamedTempFile::new_in(self.root.join("objects")).map_err(io)?;
        tmp.write_all(b).map_err(io)?;
        tmp.as_file().sync_all().map_err(io)?;
        match publish_noclobber(tmp, &path) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if fs::symlink_metadata(&path)
                    .map_err(io)?
                    .file_type()
                    .is_symlink()
                {
                    return Err(err("invalid_artifact", "Symlink object rejected"));
                }
                if fs::read(path).map_err(io)? != b {
                    return Err(err(
                        "artifact_collision",
                        "Refusing existing unequal object",
                    ));
                }
            }
            Err(e) => return Err(io(e)),
        }
        fs::File::open(self.root.join("objects"))
            .and_then(|d| d.sync_all())
            .map_err(io)?;
        Ok(r)
    }
    pub fn put_json(&self, v: &Value) -> Result<ArtifactRef> {
        let version = v["schema_version"].as_u64().unwrap_or(1) as u32;
        self.put_versioned(
            s(v, "schema_id")?,
            version,
            "application/json",
            &canonical(v)?,
        )
    }
}
/// References nested in a granted artifact that this operation does not open are neither
/// granted nor checked: only the dereferenced set of docs/payloads.md is.
fn verify_script_set(store: &Store, script: &Value) -> Result<()> {
    let script_value = typed(store, script, "script")?;
    // The whole book is only checked here, never decoded: it is the largest artifact.
    checked(store, &script_value["reading_book"], "reading_book")?;
    let assignment = typed(store, &script_value["voice_assignment"], "voice_assignment")?;
    typed(store, &assignment["voice_library"], "voice_library")?;
    if let Some(pronunciations) = script_value.get("pronunciations") {
        typed(store, pronunciations, "pronunciation_intents")?;
    }
    Ok(())
}
fn verify_dereferenced(store: &Store, req: &Request) -> Result<()> {
    let p = &req.payload;
    for asset in &req.execution_profile.model_assets {
        store.verify(asset)?;
    }
    // A malformed payload is reported by the operation's own shape check, not here.
    let field = |key: &str| p.get(key).filter(|v| !v.is_null());
    match req.operation_id.as_str() {
        "voice.suggest" => {
            for key in ["cast_candidates", "voice_library"] {
                if let Some(r) = field(key) {
                    typed(store, r, key)?;
                }
            }
        }
        "voice.prepare" => {
            if let Some(script) = field("script") {
                verify_script_set(store, script)?;
            }
        }
        "voice.synthesize" => {
            if let Some(r) = field("render_request") {
                let render = typed(store, r, "render_request")?;
                verify_script_set(store, &render["script"])?;
            }
        }
        "voice.timing" => {
            if let Some(t) = field("take") {
                let take = typed(store, t, "take")?;
                store.verify(&reference(&take["audio"])?)?;
            }
            if let Some(r) = field("render_request") {
                typed(store, r, "render_request")?;
            }
        }
        "voice.export" => {
            if let Some(script) = field("script") {
                verify_script_set(store, script)?;
            }
            for t in p["takes"].as_array().into_iter().flatten() {
                let take = typed(store, t, "take")?;
                store.verify(&reference(&take["audio"])?)?;
                typed(store, &take["render_request"], "render_request")?;
            }
            for t in p["timings"].as_array().into_iter().flatten() {
                typed(store, t, "timing")?;
            }
        }
        _ => {}
    }
    Ok(())
}
fn s<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .ok_or_else(|| err("invalid_request", format!("{k} must be a string")))
}
fn a<'a>(v: &'a Value, k: &str) -> Result<&'a Vec<Value>> {
    v[k].as_array()
        .ok_or_else(|| err("invalid_request", format!("{k} must be an array")))
}
fn reference(v: &Value) -> Result<ArtifactRef> {
    serde_json::from_value(v.clone()).map_err(|e| err("invalid_request", e.to_string()))
}
fn shape(v: &Value, keys: &[&str]) -> Result<()> {
    let m = v
        .as_object()
        .ok_or_else(|| err("invalid_request", "Expected object"))?;
    if m.len() != keys.len() || keys.iter().any(|k| !m.contains_key(*k)) {
        return Err(err("invalid_request", format!("Expected exactly {keys:?}")));
    }
    Ok(())
}
fn artifact(id: &str, fields: Value) -> Value {
    let mut v = fields;
    v["schema_id"] = json!(format!("whisperbook.{id}"));
    v["schema_version"] = json!(1);
    v
}
fn typed(store: &Store, r: &Value, id: &str) -> Result<Value> {
    let r = reference(r)?;
    if r.schema_id != format!("whisperbook.{id}") {
        return Err(err("invalid_artifact", format!("Expected {id}")));
    }
    store.read_json(&r)
}
/// The bytes of the artifact `typed` would decode, after the same checks, or `None` when
/// they need the decoding path to decide; errors that come first are `typed`'s own.
fn typed_bytes(store: &Store, r: &Value, id: &str) -> Result<Option<Vec<u8>>> {
    match reference(r) {
        Ok(r) if r.schema_id == format!("whisperbook.{id}") => store.canonical_bytes(&r),
        _ => Ok(None),
    }
}
/// `typed`'s checks, with its result and errors, without decoding the artifact.
fn checked(store: &Store, r: &Value, id: &str) -> Result<()> {
    if typed_bytes(store, r, id)?.is_none() {
        typed(store, r, id)?;
    }
    Ok(())
}
/// The block `block_id` names in a reading book, the first such as the decoded book lists it.
/// The book's bytes are checked as `typed` checks them, and only its blocks are decoded, one
/// at a time, so the whole book is never held as a `Value` (about ten times its bytes). A
/// book this cannot read so goes the decoding path, whose result and errors are the reference.
fn reading_block(store: &Store, r: &Value, block_id: &Value) -> Result<Value> {
    if let Some(block) =
        typed_bytes(store, r, "reading_book")?.and_then(|bytes| find_block(&bytes, block_id))
    {
        return Ok(block);
    }
    let reading = typed(store, r, "reading_book")?;
    a(&reading, "blocks")?
        .iter()
        .find(|b| b["block_id"] == *block_id)
        .cloned()
        .ok_or_else(|| err("invalid_range", "Unknown script block"))
}
/// The first element of a JSON object's `blocks` array whose `block_id` is `block_id`. `None`
/// when there is no such element, no such array, or the bytes do not decode.
fn find_block(bytes: &[u8], block_id: &Value) -> Option<Value> {
    use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
    struct Book<'a>(&'a Value);
    impl<'de> Visitor<'de> for Book<'_> {
        type Value = Option<Value>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a reading book")
        }
        fn visit_map<A: MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut found = None;
            while let Some(key) = map.next_key::<String>()? {
                if key == "blocks" {
                    found = map.next_value_seed(Blocks(self.0))?;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(found)
        }
    }
    struct Blocks<'a>(&'a Value);
    impl<'de> DeserializeSeed<'de> for Blocks<'_> {
        type Value = Option<Value>;
        fn deserialize<D: Deserializer<'de>>(
            self,
            d: D,
        ) -> std::result::Result<Self::Value, D::Error> {
            d.deserialize_seq(self)
        }
    }
    impl<'de> Visitor<'de> for Blocks<'_> {
        type Value = Option<Value>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("an array of blocks")
        }
        fn visit_seq<A: SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut found = None;
            while found.is_none() {
                match seq.next_element::<Value>()? {
                    Some(block) if block["block_id"] == *self.0 => found = Some(block),
                    Some(_) => {}
                    None => return Ok(None),
                }
            }
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(found)
        }
    }
    let mut d = serde_json::Deserializer::from_slice(bytes);
    let found = (&mut d).deserialize_map(Book(block_id)).ok()?;
    d.end().ok()?;
    found
}

#[derive(Clone)]
pub struct Limits {
    pub max_text_bytes: usize,
    pub max_audio_frames: usize,
    pub max_engine_ms: u64,
    pub cancelled: Arc<AtomicBool>,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_text_bytes: 65536,
            max_audio_frames: 44100 * 60 * 10,
            max_engine_ms: 120_000,
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }
}
impl Limits {
    fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            Err(err("cancelled", "Execution cancelled"))
        } else {
            Ok(())
        }
    }
}

/// Artifact schemas an operation dereferences besides its payload (see the contract's
/// dereferenced set); advertised with their accepted versions as `input_schema_versions`.
fn input_schemas(operation: &str) -> Vec<&'static str> {
    const SCRIPT_SET: [&str; 5] = [
        "script",
        "reading_book",
        "voice_assignment",
        "voice_library",
        "pronunciation_intents",
    ];
    match operation {
        "voice.suggest" => vec!["cast_candidates", "voice_library"],
        "voice.prepare" => SCRIPT_SET.to_vec(),
        "voice.synthesize" => [&["render_request"][..], &SCRIPT_SET].concat(),
        "voice.timing" => vec!["take", "render_request", "audio_bytes"],
        _ => [
            &["take", "timing", "render_request", "audio_bytes"][..],
            &SCRIPT_SET,
        ]
        .concat(),
    }
}
pub fn describe() -> Value {
    let profile = |id: &str| json!({"profile_id":id,"adapter_id":ADAPTER,"adapter_version":VERSION,"model_assets":[],"settings":{}});
    let operations=[("voice.suggest",vec!["voice_assignment"]),("voice.prepare",vec!["render_request","realized_text_map"]),("voice.synthesize",vec!["take","audio_bytes"]),("voice.timing",vec!["timing"]),("voice.export",vec!["export_manifest","audio_bytes"])].into_iter().map(|(id,outputs)|{
  let schema=|name:&str|json!({"schema_id":format!("whisperbook.{name}"),"versions":accepted_versions(&format!("whisperbook.{name}"))});
  let mut neural=profile(supertonic::PROFILE);neural["model_assets"]=json!(supertonic::assets());neural["settings"]=json!({"sample_rate":44100,"num_steps":5,"num_threads":2,"speed":1.0,"seed":42,"text_normalization":reading::PROFILE});
  let mut profiles=vec![neural,profile("diagnostic-v1")];if cfg!(target_os="macos"){profiles.push(profile("system-say-v1"));}profiles.push(profile("external-native-v1"));
  if id=="voice.prepare" || id=="voice.timing"{let mut p=profile("android-system-tts-v1");p["settings"]=json!({"platform_voice_fingerprint":"host must supply installed voice fingerprint","system_engine_version":"host must supply installed engine version"});profiles.push(p);}
  let prior=profiles.iter().flat_map(|p|[LEGACY_VERSION,TYPOGRAPHY_VERSION].map(|version|{let mut p=p.clone();p["adapter_version"]=json!(version);p["settings"].as_object_mut().unwrap().remove("text_normalization");p})).collect::<Vec<_>>();profiles.extend(prior);
  let mut french=profile(piper::PROFILE);french["model_assets"]=json!(piper::assets());french["settings"]=json!({"sample_rate":44100,"num_threads":2,"speed":1.0,"output_resampler":piper::RESAMPLER,"text_normalization":reading::PROFILE});profiles.push(french);
  // Each accepted non-default reading policy is its own exact profile; the default entries above are unchanged.
  let variants=profiles.iter().filter(|p|p["settings"].get("text_normalization").is_some()).flat_map(|p|reading::POLICIES.iter().skip(1).map(|policy|{let mut p=p.clone();p["settings"]["text_normalization"]=json!(policy);p}).collect::<Vec<_>>()).collect::<Vec<_>>();profiles.extend(variants);
  // Books pinned to an earlier label this release runs as its own find their exact entry.
  let pinned=profiles.iter().filter(|p|p["adapter_version"]==VERSION).flat_map(|p|PRIOR_VERSIONS.map(|version|{let mut p=p.clone();p["adapter_version"]=json!(version);p})).collect::<Vec<_>>();profiles.extend(pinned);
  // Capability-only claims of each entry: the languages its engine speaks and the features it honours.
  for p in &mut profiles{let profile_id=p["profile_id"].as_str().unwrap().to_owned();let version=p["adapter_version"].as_str().unwrap().to_owned();p["languages"]=json!(profile_engine(&profile_id).map(engine_languages).unwrap_or(&[]));p["features"]=json!(entry_features(id,&profile_id,&version));}
  let features=if id=="voice.prepare"{json!(["diagnostic.audio",BLOCK_LANGUAGE,GRANTS_DEREFERENCED])}else{json!(["diagnostic.audio",GRANTS_DEREFERENCED])};
  json!({"operation_id":id,"operation_versions":[1],"input_schema_versions":input_schemas(id).into_iter().map(schema).collect::<Vec<_>>(),"output_schema_versions":outputs.into_iter().map(schema).collect::<Vec<_>>(),"features":features,"languages":advertised_languages(),"media_types":["application/json","audio/wav","audio/pcm"],"profiles":profiles})
 }).collect::<Vec<_>>();
    json!({"wire_version":"1.2.0","adapter_id":ADAPTER,"adapter_version":VERSION,"operations":operations,"diagnostic":false})
}

/// Normalizes typography for the selected engine, preserving auditable UTF-8 byte maps.
pub fn normalize(text: &str, engine: &str, base: usize) -> Result<(String, Vec<Value>)> {
    normalize_revision(text, engine, base, false)
}
fn normalize_revision(
    text: &str,
    engine: &str,
    base: usize,
    legacy: bool,
) -> Result<(String, Vec<Value>)> {
    if ![
        "system-say",
        "external-native",
        "diagnostic",
        "android-system-tts",
        "supertonic3",
        "piper-vits",
    ]
    .contains(&engine)
    {
        return Err(err("unsupported_profile", "Unknown engine"));
    }
    let mut out = String::new();
    let mut segments = vec![];
    for (i, c) in text.char_indices() {
        let start = out.len();
        if engine == "diagnostic" {
            out.push(c)
        } else {
            match c {
                '\u{a0}' | '\u{202f}' | '\n' | '\r' | '\t' => out.push(' '),
                '\u{2028}' | '\u{2029}' if !legacy => out.push(' '),
                '\u{ad}' | '\u{200b}' | '\u{feff}' if !legacy => {}
                '“' | '”' | '«' | '»' => out.push('"'),
                '’' => out.push('\''),
                '‘' | 'ʼ' if !legacy => out.push('\''),
                '…' => out.push_str("..."),
                _ => out.push(c),
            }
        }
        segments.push(json!({"reading_range":{"start":base+i,"end":base+i+c.len_utf8()},"engine_range":{"start":start,"end":out.len()}}));
    }
    Ok((out, segments))
}
fn settings(p: &ExecutionProfile) -> Result<(u32, u32, String, String)> {
    let m = p
        .settings
        .as_object()
        .ok_or_else(|| err("invalid_request", "settings must be object"))?;
    reading_enabled(p)?;
    let neural = [supertonic::PROFILE, piper::PROFILE].contains(&p.profile_id.as_str());
    if p.profile_id == supertonic::PROFILE {
        supertonic::options(p)?;
    } else if p.profile_id == piper::PROFILE {
        piper::options(p)?;
    } else if m.keys().any(|k| {
        ![
            "sample_rate",
            "rate_wpm",
            "voice_binding_version",
            "variant_id",
            "platform_voice_fingerprint",
            "system_engine_version",
            "text_normalization",
        ]
        .contains(&k.as_str())
    }) {
        return Err(err("unsupported_settings", "Unknown profile setting"));
    }
    let integer = |key: &str, default: u64, min: u64, max: u64| -> Result<u32> {
        let x = match m.get(key) {
            None => default,
            Some(v) => v
                .as_u64()
                .ok_or_else(|| err("invalid_request", format!("{key} must be integer")))?,
        };
        if x < min || x > max {
            return Err(err("invalid_request", format!("{key} out of range")));
        }
        Ok(x as u32)
    };
    let rate = integer(
        "sample_rate",
        if neural { 44100 } else { 22050 },
        8000,
        48000,
    )?;
    let speed = integer("rate_wpm", 175, 80, 400)?;
    let binding = m
        .get("voice_binding_version")
        .map(|v| {
            v.as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| err("invalid_request", "binding version must be nonempty string"))
        })
        .transpose()?
        .unwrap_or("1")
        .to_owned();
    let variant = m
        .get("variant_id")
        .map(|v| {
            v.as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| err("invalid_request", "variant id must be nonempty string"))
        })
        .transpose()?
        .unwrap_or("initial")
        .to_owned();
    Ok((rate, speed, binding, variant))
}
fn reading_enabled(p: &ExecutionProfile) -> Result<Option<&'static str>> {
    match p.settings.get("text_normalization") {
        None => Ok(None),
        Some(value) if current(&p.adapter_version) && p.profile_id != "diagnostic-v1" && reading::POLICIES.iter().any(|policy| value == policy) => Ok(reading::POLICIES.iter().copied().find(|policy| value == policy)),
        Some(_) => Err(err("unsupported_settings", "text_normalization requires adapter 1.1.0 or later, a speech profile and the explicit enfr-reading-v1 or enfr-reading-v2 policy")),
    }
}
fn engine(p: &ExecutionProfile) -> Result<&'static str> {
    let engine = profile_engine(p.profile_id.as_str())
        .ok_or_else(|| err("unsupported_profile", "Unknown execution profile"))?;
    match engine {
        "system-say" if !cfg!(target_os = "macos") => {
            Err(err("unsupported_profile", "system-say requires macOS"))
        }
        "piper-vits" if !current(&p.adapter_version) => {
            Err(err("unsupported_profile", "Unknown execution profile"))
        }
        _ => Ok(engine),
    }
}
fn executable_digest(path: &Path) -> Result<String> {
    file_digest(path)
}

#[cfg(unix)]
fn fingerprint(metadata: &fs::Metadata) -> [u64; 7] {
    use std::os::unix::fs::MetadataExt;
    [
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime() as u64,
        metadata.mtime_nsec() as u64,
        metadata.ctime() as u64,
        metadata.ctime_nsec() as u64,
    ]
}
/// Bounded process-local verification cache. A grant is checked separately on
/// every call; inode/size/mtime/ctime drift triggers a fresh streaming hash.
fn file_digest(path: &Path) -> Result<String> {
    #[cfg(unix)]
    let before = fingerprint(&fs::metadata(path).map_err(io)?);
    #[cfg(unix)]
    type HashCache = HashMap<PathBuf, ([u64; 7], String)>;
    #[cfg(unix)]
    static VERIFIED: OnceLock<Mutex<HashCache>> = OnceLock::new();
    #[cfg(unix)]
    {
        let cache = VERIFIED
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .map_err(|_| err("internal_error", "Verification cache lock poisoned"))?;
        if let Some((stat, digest)) = cache.get(path) {
            if *stat == before {
                return Ok(digest.clone());
            }
        }
    }
    let mut file = fs::File::open(path).map_err(io)?;
    let mut buffer = [0u8; 65536];
    let mut hasher = Sha256::new();
    loop {
        let n = file.read(&mut buffer).map_err(io)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    let digest = hex::encode(hasher.finalize());
    #[cfg(unix)]
    {
        let after = fingerprint(&fs::metadata(path).map_err(io)?);
        if before != after {
            return Err(err("artifact_integrity", "File changed while hashing"));
        }
        let mut cache = VERIFIED
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .map_err(|_| err("internal_error", "Verification cache lock poisoned"))?;
        if cache.len() >= 128 {
            cache.clear();
        }
        cache.insert(path.to_path_buf(), (after, digest.clone()));
    }
    Ok(digest)
}
fn external_config(store: &Store) -> Result<Value> {
    let path = store.root.join("profiles/external-native-v1.json");
    let b = fs::read(path).map_err(|_| {
        err(
            "unsupported_profile",
            "No host external-native-v1 registration",
        )
    })?;
    let cfg: Value = serde_json::from_slice(&b).map_err(io)?;
    shape(
        &cfg,
        &[
            "executable",
            "executable_sha256",
            "args",
            "license",
            "languages",
            "preset_ids",
            "model_sha256",
        ],
    )?;
    let exe = Path::new(s(&cfg, "executable")?);
    if !exe.is_absolute() {
        return Err(err(
            "invalid_profile",
            "Executable path must be host absolute",
        ));
    }
    if executable_digest(exe)? != s(&cfg, "executable_sha256")? {
        return Err(err("profile_drift", "Native executable digest changed"));
    }
    for key in ["args", "languages", "preset_ids", "model_sha256"] {
        if a(&cfg, key)?.iter().any(|v| !v.is_string()) {
            return Err(err(
                "invalid_profile",
                "Host profile arrays must contain strings",
            ));
        }
    }
    if a(&cfg, "args")?
        .iter()
        .any(|v| v.as_str().unwrap().contains(['/', '\\']))
    {
        return Err(err("invalid_profile","Native arguments cannot contain host paths; granted model paths arrive in native stdin only"));
    }
    if s(&cfg, "license")?.is_empty() {
        return Err(err("invalid_profile", "License provenance required"));
    }
    Ok(cfg)
}
fn profile_hash(store: &Store, p: &ExecutionProfile) -> Result<String> {
    let e = engine(p)?;
    let source = match e {
        "system-say" => {
            json!({"executable_sha256":executable_digest(Path::new("/usr/bin/say"))?,"os":String::from_utf8_lossy(&Command::new("/usr/bin/sw_vers").arg("-buildVersion").output().map_err(io)?.stdout).trim()})
        }
        "android-system-tts" => {
            json!({"platform_voice_fingerprint":s(&p.settings,"platform_voice_fingerprint")?,"system_engine_version":s(&p.settings,"system_engine_version")?})
        }
        "external-native" => {
            let mut c = external_config(store)?;
            c.as_object_mut().unwrap().remove("executable");
            c
        }
        "supertonic3" => supertonic::identity(store, p)?,
        "piper-vits" => piper::identity(store, p)?,
        _ => json!({"diagnostic_version":1}),
    };
    Ok(sha(&canonical(&json!({"profile":p,"source":source}))?))
}

fn suggest(store: &Store, p: &Value, profile: &ExecutionProfile) -> Result<Vec<ArtifactRef>> {
    shape(p, &["cast_candidates", "voice_library"])?;
    let cast = typed(store, &p["cast_candidates"], "cast_candidates")?;
    let lib = typed(store, &p["voice_library"], "voice_library")?;
    let voices = a(&lib, "voices")?;
    let first = voices
        .first()
        .ok_or_else(|| err("unsupported_voice", "Empty voice library"))?;
    let voice_id = s(first, "voice_id")?;
    let language = s(first, "language")?.split('-').next().unwrap();
    let mut voice_ids = HashSet::new();
    let mut compatible = vec![];
    for voice in voices {
        let id = s(voice, "voice_id")?;
        if id.is_empty() || !voice_ids.insert(id) {
            return Err(err(
                "invalid_profile",
                "Voice IDs must be nonempty and unique",
            ));
        }
        if voice["engine_id"] == first["engine_id"]
            && s(voice, "language")?.split('-').next() == Some(language)
            && voice["model_assets"] == first["model_assets"]
        {
            compatible.push(id);
        }
    }
    let characters = if profile.adapter_version == LEGACY_VERSION {
        &compatible[..1]
    } else if compatible.len() > 1 {
        &compatible[1..]
    } else {
        &compatible[..]
    };
    let mut candidates = a(&cast, "candidates")?
        .iter()
        .map(|c| s(c, "candidate_id"))
        .collect::<Result<Vec<_>>>()?;
    if profile.adapter_version != LEGACY_VERSION {
        candidates.sort_unstable();
    }
    let mut unique = HashSet::new();
    if candidates
        .iter()
        .any(|id| id.is_empty() || !unique.insert(*id))
    {
        return Err(err(
            "invalid_request",
            "Candidate IDs must be nonempty and unique",
        ));
    }
    let assignments = candidates.iter().enumerate().map(|(i, id)| json!({"speaker_kind":"candidate","candidate_id":id,"voice_id":characters[i % characters.len()]})).collect::<Vec<_>>();
    Ok(vec![store.put_json(&artifact("voice_assignment",json!({"cast_candidates":p["cast_candidates"],"voice_library":p["voice_library"],"assignments":assignments,"narrator_voice_id":voice_id})))?])
}
/// Normative synthesis identity; provenance-only script/map/logical voice IDs are excluded.
pub fn synthesis_projection(
    render: &Value,
    profile: &ExecutionProfile,
    required_features: &[String],
) -> Result<Value> {
    let mut output_settings = render["settings"].clone();
    let settings = output_settings
        .as_object_mut()
        .ok_or_else(|| err("invalid_render", "Render settings must be object"))?;
    settings.remove("profile_hash");
    settings.remove("effective_key");
    let features: BTreeSet<_> = required_features.iter().cloned().collect();
    Ok(
        json!({"operation_id":"voice.synthesize","operation_version":1,"engine_text":render["engine_text"],"language":render["language"],"voice_binding":{"engine_id":render["engine_id"],"preset_id":render["preset_id"],"model_assets":render["model_assets"]},"execution_profile":profile,"output_settings":output_settings,"context":render.get("context").cloned().unwrap_or(json!([])),"variant_id":render["variant_id"],"required_features":features}),
    )
}
fn find_voice(store: &Store, script: &Value, u: &Value) -> Result<Value> {
    let assignment = typed(store, &script["voice_assignment"], "voice_assignment")?;
    let lib = typed(store, &assignment["voice_library"], "voice_library")?;
    a(&lib, "voices")?
        .iter()
        .find(|v| v["voice_id"] == u["voice_id"])
        .cloned()
        .ok_or_else(|| err("unsupported_voice", "Voice missing from immutable library"))
}
/// Whether this engine and voice may speak `language`. Tags match the engine's advertised
/// languages exactly and ASCII case-insensitively, with no prefix or region fallback.
/// Single-language voices (Piper, system voices) only speak their own tag; the voice-library
/// language describes the voice, not the text, so multilingual engines ignore it.
fn language_supported(store: &Store, engine: &str, voice: &Value, language: &str) -> Result<()> {
    let primary = |l: &str| l.split('-').next().unwrap_or("").to_owned();
    let mut ok = language_listed(engine_languages(engine), language);
    match engine {
        "piper-vits" => ok &= s(voice, "language")?.eq_ignore_ascii_case(language),
        "system-say" | "android-system-tts" => {
            ok &= primary(s(voice, "language")?).eq_ignore_ascii_case(&primary(language))
        }
        "external-native" => {
            ok &= language_listed(
                &a(&external_config(store)?, "languages")?
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>(),
                language,
            )
        }
        _ => {}
    }
    if ok {
        Ok(())
    } else {
        Err(err(
            "unsupported_language",
            format!("Engine or voice is not advertised for render language {language}"),
        ))
    }
}
fn prepare(
    store: &Store,
    p: &Value,
    profile: &ExecutionProfile,
    limits: &Limits,
    features: &[String],
) -> Result<Vec<ArtifactRef>> {
    shape(p, &["script", "utterance_id"])?;
    let script = typed(store, &p["script"], "script")?;
    if let Some(pronunciations) = script.get("pronunciations") {
        let intents = typed(store, pronunciations, "pronunciation_intents")?;
        if !a(&intents, "entries")?.is_empty() {
            return Err(err(
                "unsupported_semantics",
                "This Voice adapter cannot realize nonempty pronunciation intents",
            ));
        }
    }
    if let Some(context) = script.get("context") {
        let context = context
            .as_array()
            .ok_or_else(|| err("invalid_request", "Script context must be an array"))?;
        if !context.is_empty() {
            return Err(err(
                "unsupported_semantics",
                "This Voice adapter cannot realize explicit synthesis context",
            ));
        }
    }
    if script.get("constraints").is_some() {
        return Err(err(
            "unsupported_semantics",
            "This Voice adapter cannot interpret an explicit constraints artifact",
        ));
    }
    let id = s(p, "utterance_id")?;
    let legacy = profile.adapter_version == LEGACY_VERSION;
    let mut ids = HashSet::new();
    for utterance in a(&script, "utterances")? {
        let candidate = s(utterance, "utterance_id")?;
        if candidate.is_empty() || !ids.insert(candidate) {
            return Err(err(
                "invalid_request",
                "Script utterance IDs must be nonempty and unique",
            ));
        }
    }
    let u = a(&script, "utterances")?
        .iter()
        .find(|u| u["utterance_id"] == id)
        .ok_or_else(|| {
            err(
                "unknown_utterance",
                "Utterance is absent from frozen script",
            )
        })?;
    // Script version 2: the render language is `read_as` when present, else the utterance
    // `language` (the language of its text). It decides support before the text is read;
    // there is no fallback to the voice's language or to another language.
    let per_utterance = script["schema_version"] == 2;
    let utterance_language = if per_utterance {
        let nonempty = |key: &str| -> Result<Option<&str>> {
            match u.get(key) {
                None => Ok(None),
                Some(v) => v
                    .as_str()
                    .filter(|l| !l.is_empty())
                    .map(Some)
                    .ok_or_else(|| {
                        err(
                            "invalid_request",
                            format!("Script version 2 utterance {key} must be a nonempty string"),
                        )
                    }),
            }
        };
        let text_language = nonempty("language")?.ok_or_else(|| {
            err(
                "invalid_request",
                "Script version 2 requires a nonempty utterance language",
            )
        })?;
        let render_language = nonempty("read_as")?.unwrap_or(text_language);
        language_supported(
            store,
            engine(profile)?,
            &find_voice(store, &script, u)?,
            render_language,
        )?;
        Some(render_language)
    } else {
        None
    };
    let text = s(u, "text")?;
    if (if legacy {
        text.is_empty()
    } else {
        !text.chars().any(char::is_alphanumeric)
    }) || text.len() > limits.max_text_bytes
    {
        return Err(err("limit_exceeded", "Empty or oversized utterance"));
    }
    let block = reading_block(store, &script["reading_book"], &u["block_id"])?;
    let block_text = s(&block, "text")?;
    let start = u["range"]["start"]
        .as_u64()
        .ok_or_else(|| err("invalid_range", "Missing start"))? as usize;
    let end = u["range"]["end"]
        .as_u64()
        .ok_or_else(|| err("invalid_range", "Missing end"))? as usize;
    if start > end || block_text.get(start..end) != Some(text) {
        return Err(err(
            "invalid_range",
            "Utterance text differs from its UTF-8 reading range",
        ));
    }
    let voice = &find_voice(store, &script, u)?;
    let e = engine(profile)?;
    if s(voice, "engine_id")? != e {
        return Err(err(
            "unsupported_profile",
            "Voice engine does not match execution profile",
        ));
    }
    let voice_language = s(voice, "language")?;
    let language = utterance_language.unwrap_or(voice_language);
    if !per_utterance
        && !["en", "fr"]
            .iter()
            .any(|tag| language == *tag || language.starts_with(&format!("{tag}-")))
    {
        return Err(err(
            "unsupported_language",
            "Initial normalization supports EN/FR",
        ));
    }
    if s(voice, "license")?.is_empty() {
        return Err(err("invalid_profile", "Voice license provenance required"));
    }
    let assets = a(voice, "model_assets")?
        .iter()
        .map(reference)
        .collect::<Result<Vec<_>>>()?;
    if assets != profile.model_assets {
        return Err(err(
            "profile_drift",
            "Voice assets must match execution profile model assets",
        ));
    }
    let (rate, speed, binding, variant) = settings(profile)?;
    let hash = profile_hash(store, profile)?;
    if e == "supertonic3" {
        supertonic::validate_assets(profile)?;
        if !language_listed(engine_languages(e), language) {
            return Err(err(
                "unsupported_language",
                "Supertonic supports exact en/fr tags",
            ));
        }
        if !supertonic::pack()["preset_ids"]
            .as_array()
            .unwrap()
            .contains(&voice["preset_id"])
        {
            return Err(err(
                "unsupported_voice",
                "Supertonic preset_id must be numeric string 0–9",
            ));
        }
        if text.len() > 4096 {
            return Err(err(
                "limit_exceeded",
                "Supertonic utterance limited to 4096 UTF-8 bytes",
            ));
        }
        if text.contains('\0') {
            return Err(err(
                "invalid_request",
                "Embedded NUL is not supported by neural C ABI",
            ));
        }
    }
    if e == "piper-vits" {
        piper::validate_assets(profile)?;
        if !language_listed(engine_languages(e), language)
            || !piper::pack()["voices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["preset_id"] == voice["preset_id"])
        {
            return Err(err(
                "unsupported_voice",
                "Piper requires French and preset siwis or tom",
            ));
        }
        if text.len() > 4096 || text.contains('\0') {
            return Err(err(
                "limit_exceeded",
                "Piper source utterance must be at most 4096 UTF-8 bytes without NUL",
            ));
        }
    }
    if e == "external-native" {
        let cfg = external_config(store)?;
        if !a(&cfg, "languages")?.contains(&json!(language))
            || !a(&cfg, "preset_ids")?.contains(&voice["preset_id"])
        {
            return Err(err(
                "unsupported_voice",
                "Native profile does not support this language/preset",
            ));
        }
        let expected: BTreeSet<_> = a(&cfg, "model_sha256")?
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let actual: BTreeSet<_> = assets.iter().map(|r| r.sha256.clone()).collect();
        if expected != actual {
            return Err(err(
                "profile_drift",
                "Registered native model digests mismatch",
            ));
        }
    }
    let (engine_text, segments, realization) = if let Some(policy) = reading_enabled(profile)? {
        let normalized = reading::normalize_policy(text, language, start, e, policy)?;
        (normalized.text, normalized.segments, policy.to_owned())
    } else {
        let (text, segments) = normalize_revision(text, e, start, legacy)?;
        (
            text,
            segments,
            format!("{e}-typography-v{}", if legacy { 1 } else { 2 }),
        )
    };
    let map=store.put_json(&artifact("realized_text_map",json!({"script":p["script"],"utterance_id":id,"engine_text":engine_text,"segments":segments,"realization_version":realization})))?;
    let mut resolved_settings = profile.settings.clone();
    let resolved = resolved_settings.as_object_mut().unwrap();
    resolved.remove("variant_id");
    resolved.insert("sample_rate".into(), json!(rate));
    resolved.insert("voice_binding_version".into(), json!(binding));
    resolved.insert("engine_state_sha256".into(), json!(hash));
    resolved.insert("profile_hash".into(), json!(hash));
    if e == "supertonic3" {
        let options = supertonic::options(profile)?;
        // Retain explicit JSON values exactly for cross-adapter profile guards;
        // defaults are rendered explicitly as effective synthesis settings.
        resolved.entry("num_steps").or_insert(json!(options.steps));
        resolved
            .entry("num_threads")
            .or_insert(json!(options.threads));
        resolved.entry("speed").or_insert(json!(1.0));
        resolved.entry("seed").or_insert(json!(options.seed));
    } else if e == "piper-vits" {
        let options = piper::options(profile)?;
        resolved
            .entry("num_threads")
            .or_insert(json!(options.threads));
        resolved.entry("speed").or_insert(json!(1.0));
        resolved
            .entry("output_resampler")
            .or_insert(json!(piper::RESAMPLER));
    } else {
        resolved.insert("rate_wpm".into(), json!(speed));
    }
    let mut render = artifact(
        "render_request",
        json!({"script":p["script"],"realized_text_map":map,"utterance_id":id,"engine_text":engine_text,"voice_id":u["voice_id"],"engine_id":e,"preset_id":voice["preset_id"],"language":language,"model_assets":assets,"settings":resolved_settings,"variant_id":variant}),
    );
    // Only voice.prepare can carry the feature token; a synthesize request cannot, so
    // the helper key must equal the key of the request that will synthesize it.
    let key_features: Vec<String> = features
        .iter()
        .filter(|f| *f != BLOCK_LANGUAGE)
        .cloned()
        .collect();
    let key = sha(&canonical(&synthesis_projection(
        &render,
        profile,
        &key_features,
    )?)?);
    render["settings"]["effective_key"] = json!(key);
    let r = store.put_json(&render)?;
    Ok(vec![r, map])
}
fn wav(pcm: &[i16], rate: u32) -> Result<Vec<u8>> {
    let mut c = Cursor::new(Vec::new());
    {
        let mut w = hound::WavWriter::new(
            &mut c,
            hound::WavSpec {
                channels: 1,
                sample_rate: rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .map_err(io)?;
        for s in pcm {
            w.write_sample(*s).map_err(io)?;
        }
        w.finalize().map_err(io)?;
    }
    Ok(c.into_inner())
}

/// Signal measurements on the exact published PCM, not an intelligibility score.
#[derive(Debug, Clone, Serialize)]
pub struct AudioMeasurements {
    pub sample_frames: usize,
    pub duration_seconds: f64,
    pub peak: f64,
    pub rms: f64,
    pub silence_fraction: f64,
    pub clipping_fraction: f64,
}
pub fn measure_audio(pcm: &[i16], rate: u32) -> Result<AudioMeasurements> {
    if pcm.is_empty() || !(8000..=48000).contains(&rate) {
        return Err(err("invalid_audio", "Expected nonempty PCM at 8–48kHz"));
    }
    let mut peak = 0_i32;
    let mut squares = 0.0_f64;
    let mut silence = 0_usize;
    let mut clipping = 0_usize;
    for &sample in pcm {
        // Widen before abs: PCM's negative full scale is -32768.
        let magnitude = i32::from(sample).abs();
        peak = peak.max(magnitude);
        squares += (f64::from(sample) / 32768.0).powi(2);
        silence += usize::from(magnitude <= 32);
        clipping += usize::from(magnitude >= 32760);
    }
    let n = pcm.len() as f64;
    Ok(AudioMeasurements {
        sample_frames: pcm.len(),
        duration_seconds: n / f64::from(rate),
        peak: f64::from(peak) / 32768.0,
        rms: (squares / n).sqrt(),
        silence_fraction: silence as f64 / n,
        clipping_fraction: clipping as f64 / n,
    })
}
fn speech_guard(pcm: &[i16], rate: u32) -> Result<()> {
    let measured = measure_audio(pcm, rate)?;
    if measured.duration_seconds < 0.05 || measured.peak <= 3.0 / 32768.0 {
        return Err(Error {
            code: "audio_quality".into(),
            message: format!(
                "Speech output is under 50ms or near digital silence: {}",
                serde_json::to_string(&measured).map_err(io)?
            ),
            retryable: true,
        });
    }
    Ok(())
}
/// Per-take duration screen, calibrated on the voice-engine benchmark: a take
/// is too long above `chars / 7 + 1 s` (run-on) and too short above 28 chars/s
/// (dropped words). The allowance keeps very short lines from being flagged.
const DURATION_SLOW_CHARS_PER_SECOND: f64 = 7.0;
const DURATION_FAST_CHARS_PER_SECOND: f64 = 28.0;
const DURATION_ALLOWANCE_SECONDS: f64 = 1.0;
/// `speed_factor` is the effective speaking-rate multiplier of the request
/// (1.0 = normal); durations are rescaled so the bounds describe normal speed.
fn duration_screen(chars: usize, seconds: f64, speed_factor: f64) -> Option<&'static str> {
    if chars == 0 {
        return None;
    }
    let seconds = seconds * speed_factor;
    let chars = chars as f64;
    if seconds > chars / DURATION_SLOW_CHARS_PER_SECOND + DURATION_ALLOWANCE_SECONDS {
        Some("too long")
    } else if chars / seconds > DURATION_FAST_CHARS_PER_SECOND {
        Some("too short")
    } else {
        None
    }
}
const NORMAL_RATE_WPM: f64 = 175.0;
/// Effective speed multiplier of a render request: neural `speed`, else `rate_wpm / 175`.
fn speed_factor(render: &Value) -> Option<f64> {
    let settings = &render["settings"];
    settings["speed"]
        .as_f64()
        .or_else(|| settings["rate_wpm"].as_f64().map(|w| w / NORMAL_RATE_WPM))
        .filter(|f| f.is_finite() && *f > 0.0)
}
fn audio_observations(
    pcm: &[i16],
    rate: u32,
    text: &str,
    speed_factor: Option<f64>,
) -> Result<Vec<Value>> {
    let m = measure_audio(pcm, rate)?;
    let mut observations = vec![
        json!({"code":"audio_signal_measurements","severity":"info","message":format!("Exact PCM measurements (silence |sample| <= 32; near-full-scale |sample| >= 32760): {}. Signal checks do not assess intelligibility or narration quality.",serde_json::to_string(&m).map_err(io)?)}),
    ];
    if m.silence_fraction > 0.98 {
        observations.push(json!({"code":"mostly_silent_audio","severity":"warning","message":"More than 98% of PCM samples are below the documented silence threshold; review the take before export."}));
    }
    if m.clipping_fraction > 0.01 {
        observations.push(json!({"code":"near_full_scale_audio","severity":"warning","message":"More than 1% of PCM samples are near full scale; review the take for clipping before export."}));
    }
    if speed_factor.is_none() && !text.is_empty() {
        observations.push(json!({"code":"duration_screen_skipped","severity":"info","message":"The request carries no speed or rate_wpm setting, so the duration screen was not applied."}));
    }
    if let Some(finding) =
        speed_factor.and_then(|f| duration_screen(text.chars().count(), m.duration_seconds, f))
    {
        observations.push(json!({"code":"implausible_duration","severity":"warning","message":format!("Speech duration is {finding} for the {} characters of submitted engine text (screen: audio longer than characters/{DURATION_SLOW_CHARS_PER_SECOND} + {DURATION_ALLOWANCE_SECONDS} s, or more than {DURATION_FAST_CHARS_PER_SECOND} characters/second); review the take. This heuristic is not speech alignment.",text.chars().count())}));
    }
    Ok(observations)
}
fn decode_wav(bytes: &[u8]) -> Result<(Vec<i16>, u32)> {
    let mut r = hound::WavReader::new(Cursor::new(bytes))
        .map_err(|e| err("invalid_audio", e.to_string()))?;
    let spec = r.spec();
    if spec.channels != 1
        || spec.bits_per_sample != 16
        || spec.sample_format != hound::SampleFormat::Int
        || !(8000..=48000).contains(&spec.sample_rate)
    {
        return Err(err("invalid_audio", "Expected mono PCM16 WAV at 8–48kHz"));
    }
    let samples = r
        .samples::<i16>()
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(io)?;
    if samples.is_empty() {
        return Err(err("invalid_audio", "Empty audio"));
    }
    Ok((samples, spec.sample_rate))
}
fn wait_engine(child: &mut std::process::Child, output: &Path, limits: &Limits) -> Result<()> {
    let started = std::time::Instant::now();
    loop {
        let check = limits.check().and_then(|_| {
            if started.elapsed().as_millis() > limits.max_engine_ms as u128 {
                Err(err("limit_exceeded", "Native engine deadline exceeded"))
            } else if fs::metadata(output)
                .map(|m| m.len() > limits.max_audio_frames as u64 * 2 + 65536)
                .unwrap_or(false)
            {
                Err(err("limit_exceeded", "Native engine output limit exceeded"))
            } else {
                Ok(())
            }
        });
        if let Err(e) = check {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        if let Some(status) = child.try_wait().map_err(io)? {
            if status.success() {
                return Ok(());
            }
            return Err(err("synthesis_failed", "Native speech engine failed"));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
fn synth_pcm(
    store: &Store,
    r: &Value,
    profile: &ExecutionProfile,
    limits: &Limits,
) -> Result<Vec<i16>> {
    let (rate, speed, _, _) = settings(profile)?;
    let e = engine(profile)?;
    if r["engine_id"] != e
        || r["settings"]["sample_rate"] != rate
        || (!["supertonic3", "piper-vits"].contains(&e) && r["settings"]["rate_wpm"] != speed)
        || r["settings"]["voice_binding_version"] != settings(profile)?.2
        || r["settings"]["profile_hash"] != profile_hash(store, profile)?
    {
        return Err(err(
            "profile_drift",
            "Render profile differs from current execution profile",
        ));
    }
    let text = s(r, "engine_text")?;
    if text.len() > limits.max_text_bytes {
        return Err(err("limit_exceeded", "Text limit exceeded"));
    }
    limits.check()?;
    let pcm = match e {
        "supertonic3" => supertonic::synthesize(store, r, profile, limits)?,
        "piper-vits" => piper::synthesize(store, r, profile, limits)?,
        "diagnostic" => {
            let frames = (rate as usize / 4).max(1);
            (0..frames)
                .map(|i| {
                    ((i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 2500.0) as i16
                })
                .collect()
        }
        "system-say" => {
            let dir = tempfile::tempdir().map_err(io)?;
            let input = dir.path().join("text.txt");
            let output = dir.path().join("speech.wav");
            fs::write(&input, text).map_err(io)?;
            if text.contains("[[") {
                return Err(err(
                    "unsupported_text",
                    "System speech control markup is not accepted as semantic text",
                ));
            }
            let diagnostics = fs::File::create(dir.path().join("stderr.txt")).map_err(io)?;
            let mut child = Command::new("/usr/bin/say")
                .args([
                    "-v",
                    s(r, "preset_id")?,
                    "-r",
                    &speed.to_string(),
                    "--file-format=WAVE",
                    &format!("--data-format=LEI16@{rate}"),
                    "-f",
                ])
                .arg(&input)
                .arg("-o")
                .arg(&output)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::from(diagnostics))
                .spawn()
                .map_err(io)?;
            wait_engine(&mut child, &output, limits)?;
            let (pcm, got_rate) = decode_wav(&fs::read(output).map_err(io)?)?;
            if got_rate != rate {
                return Err(err(
                    "invalid_audio",
                    "Engine returned unexpected sample rate",
                ));
            }
            pcm
        }
        "external-native" => {
            let cfg = external_config(store)?;
            let mut command = Command::new(s(&cfg, "executable")?);
            for arg in a(&cfg, "args")? {
                command.arg(arg.as_str().unwrap());
            }
            let temp = tempfile::tempdir().map_err(io)?;
            let output = fs::File::create(temp.path().join("output.wav")).map_err(io)?;
            let diagnostics = fs::File::create(temp.path().join("stderr.txt")).map_err(io)?;
            let asset_paths = a(r, "model_assets")?
                .iter()
                .map(|v| {
                    let r = reference(v)?;
                    store.read(&r)?;
                    Ok(json!({"sha256":r.sha256,"path":store.root.join("objects").join(&r.sha256)}))
                })
                .collect::<Result<Vec<_>>>()?;
            let request = json!({"protocol":"whisperbook-native-speech-v1","text":text,"language":r["language"],"preset_id":r["preset_id"],"sample_rate":rate,"rate_wpm":speed,"model_assets":asset_paths});
            let request_path = temp.path().join("request.json");
            fs::write(&request_path, canonical(&request)?).map_err(io)?;
            let mut child = command
                .stdin(Stdio::from(fs::File::open(request_path).map_err(io)?))
                .stdout(Stdio::from(output))
                .stderr(Stdio::from(diagnostics))
                .spawn()
                .map_err(io)?;
            wait_engine(&mut child, &temp.path().join("output.wav"), limits)?;
            let bytes = fs::read(temp.path().join("output.wav")).map_err(io)?;
            let (pcm, got_rate) = decode_wav(&bytes)?;
            if got_rate != rate {
                return Err(err(
                    "invalid_audio",
                    "Native model rate differs from pinned rate",
                ));
            }
            pcm
        }
        "android-system-tts" => {
            return Err(err(
                "unsupported_operation",
                "Android host performs native TextToSpeech synthesis in its isolated worker",
            ))
        }
        _ => unreachable!(),
    };
    if pcm.len() > limits.max_audio_frames {
        return Err(err("limit_exceeded", "Audio frame limit exceeded"));
    }
    limits.check()?;
    Ok(pcm)
}
fn synthesize(
    store: &Store,
    p: &Value,
    profile: &ExecutionProfile,
    limits: &Limits,
    emit: &mut impl FnMut(Value),
    features: &[String],
) -> Result<Vec<ArtifactRef>> {
    shape(p, &["render_request"])?;
    let r = typed(store, &p["render_request"], "render_request")?;
    let expected = prepare(
        store,
        &json!({"script":r["script"],"utterance_id":r["utterance_id"]}),
        profile,
        limits,
        features,
    )?;
    if reference(&p["render_request"])? != expected[0] {
        return Err(err(
            "invalid_render",
            "Render does not match frozen script, voice library and current intended normalization",
        ));
    }
    let pcm = synth_pcm(store, &r, profile, limits)?;
    let rate = r["settings"]["sample_rate"].as_u64().unwrap() as u32;
    if r["engine_id"] != "diagnostic" {
        speech_guard(&pcm, rate)?;
    }
    // The engine's complete immutable PCM is the timeline. Commit each exact chunk before announcing it.
    let mut start = 0;
    for chunk in pcm.chunks((rate as usize / 5).max(1)) {
        limits.check()?;
        let bytes: Vec<u8> = chunk.iter().flat_map(|s| s.to_le_bytes()).collect();
        let audio = store.put("whisperbook.audio_bytes", "audio/pcm", &bytes)?;
        emit(
            json!({"type":"audio_chunk","audio":audio,"sample_range":{"sample_rate":rate,"start_frame":start,"end_frame":start+chunk.len()},"channels":1,"encoding":"pcm_s16le","durability":"committed"}),
        );
        start += chunk.len();
    }
    let audio = store.put("whisperbook.audio_bytes", "audio/wav", &wav(&pcm, rate)?)?;
    let take=store.put_json(&artifact("take",json!({"render_request":p["render_request"],"audio":audio,"take_id":uuid::Uuid::new_v4().to_string(),"sample_rate":rate,"channels":1,"sample_frames":pcm.len(),"encoding":"wav","variant_id":r["variant_id"]})))?;
    Ok(vec![take, audio])
}
fn validated_take(store: &Store, t: &Value, rref: &Value) -> Result<(Value, Vec<i16>, u32)> {
    let take = typed(store, t, "take")?;
    if take["render_request"] != *rref {
        return Err(err("stale_timing", "Take/render digest mismatch"));
    }
    let audio = reference(&take["audio"])?;
    let (pcm, rate) = decode_wav(&store.read(&audio)?)?;
    if take["sample_rate"] != rate
        || take["channels"] != 1
        || take["sample_frames"] != pcm.len() as u64
        || take["encoding"] != "wav"
    {
        return Err(err(
            "invalid_audio",
            "Take metadata differs from exact decoded audio",
        ));
    }
    Ok((take, pcm, rate))
}
const TERMINATORS: [char; 4] = ['.', '!', '?', '…'];
/// Closing quotes and brackets between a sentence end and the next sentence (French sets
/// them after a space).
const CLOSERS: [char; 8] = ['"', '\'', '»', '”', '’', ')', ']', '}'];
/// Opening quotes, brackets and dialogue dashes a sentence may start with.
const OPENERS: [char; 10] = ['"', '\'', '«', '“', '‘', '(', '[', '{', '—', '–'];

/// Whether `text` holds one sentence, so that one utterance-boundary interval times it
/// honestly. A terminator (`. ! ? …`) ends a sentence only where the independent Cast
/// adapter cuts one: where whitespace follows it, after any further terminators and closing
/// quotes (paired as Cast pairs them; never a bracket). So the periods of a web address, a domain, an e-mail address, a
/// decimal or a glued ellipsis end nothing. It is no end either after a title abbreviation
/// ("Dr. Smith"), or when the text after the whitespace goes on in lower case ("e.g. apples",
/// "He paused… then", "“Stop!” he cried"). Every text timed before is still timed.
#[cfg(test)]
fn single_sentence(text: &str) -> bool {
    sentence_cuts(text).is_empty()
}
/// Byte offsets where each sentence after the first starts in `text`, cut exactly where
/// [`single_sentence`] finds a sentence end: after the terminator, its closing quotes and the
/// whitespace that follows, at the next sentence's first character (an opening quote included).
fn sentence_cuts(text: &str) -> Vec<usize> {
    let closing = closing_quotes(text);
    let chars: Vec<_> = text.char_indices().collect();
    let mut cuts = vec![];
    let mut i = 0;
    while i < chars.len() {
        let (offset, c) = chars[i];
        i += 1;
        if !TERMINATORS.contains(&c) || (c == '.' && title_abbreviation(&text[..offset])) {
            continue;
        }
        while i < chars.len()
            && (TERMINATORS.contains(&chars[i].1) || closing.contains(&chars[i].0))
        {
            i += 1;
        }
        if i < chars.len() && !chars[i].1.is_whitespace() {
            continue;
        }
        let mut next = i;
        while next < chars.len()
            && (chars[next].1.is_whitespace()
                || CLOSERS.contains(&chars[next].1)
                || OPENERS.contains(&chars[next].1))
        {
            next += 1;
        }
        match chars.get(next) {
            None => break,
            Some((_, first)) if first.is_lowercase() => i = next,
            Some(_) => {
                let start = (i..chars.len())
                    .find(|&k| !chars[k].1.is_whitespace())
                    .map_or(text.len(), |k| chars[k].0);
                cuts.push(start);
                i = next;
            }
        }
    }
    cuts
}
/// One interval per sentence of a passage take: text ranges `[0,c1)`, `[c1,c2)`, …, `[ck,len)`,
/// and frame boundaries shared out by each sentence's character count over the take's `frames`.
/// An estimate, not an alignment: the timing that carries it says so.
fn passage_intervals(text: &str, cuts: &[usize], frames: u64) -> Vec<Value> {
    let total = text.chars().count().max(1) as u128;
    let frame_at =
        |byte: usize| (u128::from(frames) * text[..byte].chars().count() as u128 / total) as u64;
    let starts = std::iter::once(0).chain(cuts.iter().copied());
    let ends = cuts.iter().copied().chain(std::iter::once(text.len()));
    starts
        .zip(ends)
        .map(|(start, end)| {
            let end_frame = if end == text.len() { frames } else { frame_at(end) };
            json!({"text_range":{"start":start,"end":end},"start_frame":frame_at(start),"end_frame":end_frame})
        })
        .collect()
}
/// Byte offsets of the closing quotation marks of `text`, paired as the independent Cast
/// adapter pairs them (without importing its implementation): a mark closes the innermost
/// open quotation it ends, and an apostrophe between two letters or digits is no quote.
fn closing_quotes(text: &str) -> HashSet<usize> {
    let mut open = vec![];
    let mut closing = HashSet::new();
    for (offset, c) in text.char_indices() {
        if matches!(c, '\'' | '’') {
            let before = text[..offset].chars().next_back();
            let after = text[offset + c.len_utf8()..].chars().next();
            if before.is_some_and(char::is_alphanumeric) && after.is_some_and(char::is_alphanumeric)
            {
                continue;
            }
        }
        if open.last() == Some(&c) {
            open.pop();
            closing.insert(offset);
            continue;
        }
        open.push(match c {
            '“' => '”',
            '«' => '»',
            '"' => '"',
            '‘' => '’',
            '\'' => '\'',
            _ => continue,
        });
    }
    closing
}
/// Whether the word before a period is one of the EN/FR title abbreviations the independent
/// Cast adapter does not cut after (matched without importing its implementation).
fn title_abbreviation(before: &str) -> bool {
    let word = before
        .split_whitespace()
        .last()
        .unwrap_or("")
        .trim_start_matches(|c: char| !c.is_alphabetic())
        .to_lowercase();
    matches!(
        word.as_str(),
        "mr" | "mrs" | "ms" | "dr" | "mme" | "mlle" | "m" | "prof" | "st" | "etc"
    )
}

fn timing(store: &Store, p: &Value) -> Result<Vec<ArtifactRef>> {
    shape(p, &["take", "render_request"])?;
    let r = typed(store, &p["render_request"], "render_request")?;
    let (take, pcm, rate) = validated_take(store, &p["take"], &p["render_request"])?;
    let text = s(&r, "engine_text")?;
    let cuts = sentence_cuts(text);
    if !cuts.is_empty() {
        // A passage of several sentences: estimated sentence bounds, labelled as an estimate.
        return Ok(vec![store.put_json(&artifact("timing",json!({"take":p["take"],"audio":take["audio"],"render_request":p["render_request"],"sample_rate":rate,"method":"sentence-share-estimate","confidence":0.0,"granularity":"sentence","intervals":passage_intervals(text,&cuts,pcm.len() as u64)})))?]);
    }
    Ok(vec![store.put_json(&artifact("timing",json!({"take":p["take"],"audio":take["audio"],"render_request":p["render_request"],"sample_rate":rate,"method":"utterance-boundary","confidence":0.0,"granularity":"sentence","intervals":[{"text_range":{"start":0,"end":text.len()},"start_frame":0,"end_frame":pcm.len()}]})))?])
}
fn export(
    store: &Store,
    p: &Value,
    limits: &Limits,
    profile: &ExecutionProfile,
    features: &[String],
) -> Result<Vec<ArtifactRef>> {
    shape(p, &["script", "takes", "timings", "format"])?;
    if s(p, "format")? != "wav" {
        return Err(err(
            "unsupported_format",
            "Only canonical PCM16 WAV export implemented",
        ));
    }
    let script = typed(store, &p["script"], "script")?;
    let takes = a(p, "takes")?;
    let timings = a(p, "timings")?;
    let utterances = a(&script, "utterances")?;
    if takes.len() != utterances.len() {
        return Err(err(
            "invalid_export",
            "Exactly one ordered take per frozen script utterance required",
        ));
    }
    let mut output = vec![];
    let mut rate = None;
    let mut expected = HashSet::new();
    let mut utterance_ids = HashSet::new();
    for (i, t) in takes.iter().enumerate() {
        limits.check()?;
        if !utterance_ids.insert(s(&utterances[i], "utterance_id")?) {
            return Err(err("invalid_export", "Duplicate script utterance ID"));
        }
        let take = typed(store, t, "take")?;
        let render = typed(store, &take["render_request"], "render_request")?;
        let desired = prepare(
            store,
            &json!({"script":p["script"],"utterance_id":utterances[i]["utterance_id"]}),
            profile,
            limits,
            features,
        )?;
        let desired_render = store.read_verified(&desired[0])?;
        let desired_render: Value = serde_json::from_slice(&desired_render).map_err(io)?;
        if render["settings"]["effective_key"] != desired_render["settings"]["effective_key"] {
            return Err(err(
                "stale_revision",
                "Take does not match effective speech request for frozen ordered script",
            ));
        }
        let (_, pcm, hz) = validated_take(store, t, &take["render_request"])?;
        if rate.is_some_and(|r| r != hz) {
            return Err(err(
                "unsupported_format",
                "Resampling mixed takes is not implemented",
            ));
        }
        rate = Some(hz);
        let pause = utterances[i]["pause_after_ms"]
            .as_u64()
            .ok_or_else(|| err("invalid_export", "Pause must be unsigned milliseconds"))?;
        if pause > 60000 {
            return Err(err("limit_exceeded", "Pause exceeds 60 seconds"));
        }
        let silence = (pause * hz as u64 / 1000) as usize;
        let next_len = output
            .len()
            .checked_add(pcm.len())
            .and_then(|n| n.checked_add(silence))
            .filter(|n| *n <= limits.max_audio_frames)
            .ok_or_else(|| err("limit_exceeded", "Export frame limit exceeded"))?;
        output.extend(pcm);
        output.resize(next_len, 0);
        expected.insert(reference(t)?);
    }
    for tref in timings {
        let timing = typed(store, tref, "timing")?;
        let tr = reference(&timing["take"])?;
        if !expected.contains(&tr) {
            return Err(err(
                "stale_timing",
                "Timing references a take outside frozen export",
            ));
        }
        let (take, pcm, hz) = validated_take(store, &timing["take"], &timing["render_request"])?;
        if timing["audio"] != take["audio"] || timing["sample_rate"] != hz {
            return Err(err("stale_timing", "Timing audio digest/rate mismatch"));
        }
        let render = typed(store, &take["render_request"], "render_request")?;
        let text = s(&render, "engine_text")?;
        let confidence = timing["confidence"]
            .as_f64()
            .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
            .ok_or_else(|| {
                err(
                    "invalid_timing",
                    "Timing confidence must be a finite number in 0..1",
                )
            })?;
        if !["sentence", "word"].contains(&s(&timing, "granularity")?)
            || s(&timing, "method")?.is_empty()
        {
            return Err(err(
                "invalid_timing",
                "Unsupported timing granularity or missing method",
            ));
        }
        if (render["engine_id"] == "diagnostic" || timing["method"] == "utterance-boundary")
            && confidence != 0.0
        {
            return Err(err("invalid_timing","Diagnostic or unaligned boundary timing must not claim calibrated speech confidence"));
        }
        let mut last = 0;
        let mut last_text_end = 0;
        for interval in a(&timing, "intervals")? {
            let start = interval["start_frame"]
                .as_u64()
                .ok_or_else(|| err("invalid_timing", "Invalid sample start"))?;
            let end = interval["end_frame"]
                .as_u64()
                .ok_or_else(|| err("invalid_timing", "Invalid sample end"))?;
            let ts = interval["text_range"]["start"]
                .as_u64()
                .ok_or_else(|| err("invalid_timing", "Invalid text start"))?
                as usize;
            let te = interval["text_range"]["end"]
                .as_u64()
                .ok_or_else(|| err("invalid_timing", "Invalid text end"))?
                as usize;
            if start < last
                || start > end
                || end > pcm.len() as u64
                || ts < last_text_end
                || ts > te
                || text.get(ts..te).is_none()
            {
                return Err(err(
                    "invalid_timing",
                    "Timing lies outside exact audio/text timeline",
                ));
            }
            last = end;
            last_text_end = te;
        }
    }
    let audio = store.put(
        "whisperbook.audio_bytes",
        "audio/wav",
        &wav(
            &output,
            rate.ok_or_else(|| err("invalid_export", "Empty script"))?,
        )?,
    )?;
    let manifest = store.put_json(&artifact(
        "export_manifest",
        json!({"script":p["script"],"takes":takes,"timings":timings,"format":"wav","audio":audio}),
    ))?;
    Ok(vec![manifest, audio])
}

/// Emits protocol events as they become durable. Caller owns stdout/log routing and cancellation.
pub fn execute(
    invocation: &Invocation,
    root: impl AsRef<Path>,
    limits: Limits,
    mut emit: impl FnMut(Value),
) -> Result<()> {
    let mut sequence = 0_u64;
    let mut event = |mut v: Value| {
        v["execution_id"] = json!(invocation.execution_id);
        v["attempt_id"] = json!(invocation.attempt_id);
        v["sequence"] = json!(sequence);
        sequence += 1;
        emit(v);
    };
    let req = &invocation.request;
    let run = || -> Result<(Store, Vec<ArtifactRef>)> {
        // The request schema comes first: a version-2 Script is only valid with its token.
        if req.operation_id == "voice.prepare"
            && req.payload["script"]["schema_version"] == 2
            && !req.required_features.iter().any(|f| f == BLOCK_LANGUAGE)
        {
            return Err(err(
                "invalid_request",
                "Script version 2 requires reading.block_language.v1",
            ));
        }
        if req.operation_version != 1 {
            return Err(err("unsupported_version", "Operation version must be 1"));
        }
        if req.execution_profile.adapter_id != ADAPTER
            || !(current(&req.execution_profile.adapter_version)
                || [LEGACY_VERSION, TYPOGRAPHY_VERSION]
                    .contains(&req.execution_profile.adapter_version.as_str()))
        {
            return Err(err(
                "unsupported_profile",
                "Adapter identity/version mismatch",
            ));
        }
        // A required feature must be honoured by the request's own profile entry; the
        // dereferenced-grants token is a capability only and is never required.
        let accepted = |f: &str| {
            f != GRANTS_DEREFERENCED
                && entry_features(
                    &req.operation_id,
                    &req.execution_profile.profile_id,
                    &req.execution_profile.adapter_version,
                )
                .contains(&f)
        };
        if req.required_features.iter().any(|f| !accepted(f)) {
            return Err(err(
                "unsupported_feature",
                "Required feature is not honoured by this operation and profile entry",
            ));
        }
        settings(&req.execution_profile)?;
        engine(&req.execution_profile)?;
        limits.check()?;
        let store = Store::new(root, req.input_artifacts.clone())?;
        verify_dereferenced(&store, req)?;
        event(
            json!({"type":"progress","done":0,"total":1,"message":"Validated explicit artifact grants"}),
        );
        let output = match req.operation_id.as_str() {
            "voice.suggest" => suggest(&store, &req.payload, &req.execution_profile)?,
            "voice.prepare" => prepare(
                &store,
                &req.payload,
                &req.execution_profile,
                &limits,
                &req.required_features,
            )?,
            "voice.synthesize" => synthesize(
                &store,
                &req.payload,
                &req.execution_profile,
                &limits,
                &mut event,
                &req.required_features,
            )?,
            "voice.timing" => timing(&store, &req.payload)?,
            "voice.export" => export(
                &store,
                &req.payload,
                &limits,
                &req.execution_profile,
                &req.required_features,
            )?,
            _ => return Err(err("unsupported_operation", "Unknown voice operation")),
        };
        limits.check()?;
        Ok((store, output))
    };
    match run() {
        Ok((store, output)) => {
            for r in &output {
                store.read_verified(r)?;
                event(json!({"type":"artifact","artifact":r}));
            }
            let diagnostic = req.execution_profile.profile_id == "diagnostic-v1";
            let mut quality = vec![];
            if ["voice.prepare", "voice.synthesize"].contains(&req.operation_id.as_str())
                && reading_enabled(&req.execution_profile)?.is_some()
            {
                let render = if req.operation_id == "voice.prepare" {
                    let render = output
                        .iter()
                        .find(|r| r.schema_id == "whisperbook.render_request")
                        .unwrap();
                    serde_json::from_slice::<Value>(&store.read_verified(render)?).map_err(io)?
                } else {
                    typed(&store, &req.payload["render_request"], "render_request")?
                };
                let script = typed(&store, &render["script"], "script")?;
                let utterance = a(&script, "utterances")?
                    .iter()
                    .find(|u| u["utterance_id"] == render["utterance_id"])
                    .unwrap();
                quality.extend(
                    reading::normalize_policy(
                        s(utterance, "text")?,
                        s(&render, "language")?,
                        utterance["range"]["start"].as_u64().unwrap() as usize,
                        s(&render, "engine_id")?,
                        reading_enabled(&req.execution_profile)?.unwrap_or(reading::PROFILE),
                    )?
                    .warnings,
                );
            }
            if req.operation_id == "voice.synthesize" {
                if let Some(audio) = output.iter().find(|r| r.media_type == "audio/wav") {
                    let (pcm, rate) = decode_wav(&store.read_verified(audio)?)?;
                    let render = typed(&store, &req.payload["render_request"], "render_request")?;
                    if render["engine_id"] == "diagnostic" {
                        quality.extend(audio_observations(&pcm, rate, "", None)?);
                    } else {
                        quality.extend(audio_observations(
                            &pcm,
                            rate,
                            s(&render, "engine_text")?,
                            speed_factor(&render),
                        )?);
                    }
                }
            }
            if diagnostic {
                quality.push(json!({"code":"diagnostic_audio","message":"Protocol test tone; not speech or narration quality evidence","severity":"warning"}));
            }
            if req.operation_id == "voice.timing" {
                quality.push(json!({"code":"coarse_boundary","message":"Exact utterance bounds only; no observed word or internal sentence alignment","severity":"warning"}));
            }
            if req.execution_profile.profile_id == "system-say-v1" {
                quality.push(json!({"code":"system_voice_license","message":"Apple system speech assets under system license; no permissive model license claimed","severity":"info"}));
            }
            event(
                json!({"type":"completed","result":{"input_dependencies":req.input_artifacts,"output_refs":output,"coverage":{"status":"complete"},"implementation_provenance":{"adapter_id":ADAPTER,"adapter_version":VERSION,"execution_profile":req.execution_profile,"diagnostic":diagnostic},"quality_observations":quality}}),
            );
            Ok(())
        }
        Err(e) => {
            event(
                json!({"type":if e.code=="cancelled"{"cancelled"}else{"failed"},"error":wire_error(&e)}),
            );
            Err(e)
        }
    }
}

/// Parses the JSON boundary and emits a typed failure even for malformed envelopes.
/// Invalid/missing identifiers use explicit invalid-execution/invalid-attempt sentinel IDs.
pub fn execute_json(
    text: &str,
    root: impl AsRef<Path>,
    limits: Limits,
    mut emit: impl FnMut(Value),
) -> Result<()> {
    match serde_json::from_str::<Invocation>(text) {
        Ok(inv) => execute(&inv, root, limits, emit),
        Err(e) => {
            let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
            let id = |key: &str, fallback: &str| {
                v[key]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(fallback)
                    .to_owned()
            };
            let error = err("invalid_request", e.to_string());
            emit(
                json!({"execution_id":id("execution_id","invalid-execution"),"attempt_id":id("attempt_id","invalid-attempt"),"sequence":0,"type":"failed","error":wire_error(&error)}),
            );
            Err(error)
        }
    }
}

/// Execute through the portable C interface. Both inputs must be valid NUL-terminated UTF-8.
/// Returned NDJSON is allocated by this library and must be released with wb_voice_free.
/// An invocation that is a JSON object whose `action` is `"describe"` is answered with the
/// capability document of [`describe`] as one line of JSON; `store_path` may then be null
/// and is not used. Anything else is executed as an Invocation.
/// # Safety
/// Pointers must remain valid for this call; store_path must identify host-authorized storage.
#[no_mangle]
pub unsafe extern "C" fn wb_voice_call(
    store_path: *const std::ffi::c_char,
    invocation_json: *const std::ffi::c_char,
) -> *mut std::ffi::c_char {
    let result = std::panic::catch_unwind(|| {
        if invocation_json.is_null() {
            return Err("null input".to_string());
        }
        let text = unsafe { std::ffi::CStr::from_ptr(invocation_json) }
            .to_str()
            .map_err(|e| e.to_string())?;
        if serde_json::from_str::<Value>(text).is_ok_and(|v| v["action"] == "describe") {
            return Ok(format!("{}\n", describe()));
        }
        if store_path.is_null() {
            return Err("null input".to_string());
        }
        let path = unsafe { std::ffi::CStr::from_ptr(store_path) }
            .to_str()
            .map_err(|e| e.to_string())?;
        let mut output = String::new();
        let _ = execute_json(text, path, Limits::default(), |v| {
            output.push_str(&v.to_string());
            output.push('\n');
        });
        Ok(output)
    });
    let output = match result {
        Ok(Ok(output)) => output,
        Ok(Err(message)) => format!(
            "{}\n",
            json!({"execution_id":"invalid-execution","attempt_id":"invalid-attempt","sequence":0,"type":"failed","error":{"code":"invalid_input","message":message,"retryable":false}})
        ),
        Err(_) => format!(
            "{}\n",
            json!({"execution_id":"invalid-execution","attempt_id":"invalid-attempt","sequence":0,"type":"failed","error":{"code":"unavailable","message":"processor panic","retryable":false}})
        ),
    };
    std::ffi::CString::new(output).unwrap().into_raw()
}
/// # Safety
/// ptr must be null or a live pointer returned by wb_voice_call, released exactly once.
#[no_mangle]
pub unsafe extern "C" fn wb_voice_free(ptr: *mut std::ffi::c_char) {
    if !ptr.is_null() {
        drop(unsafe { std::ffi::CString::from_raw(ptr) });
    }
}

#[cfg(test)]
mod audio_quality_tests {
    use super::*;
    #[test]
    fn legacy_native_realization_retains_original_typography() {
        let text = "\u{feff}au\u{ad}jourd’hui\u{2028}lʼété";
        assert_eq!(
            normalize_revision(text, "supertonic3", 0, true).unwrap().0,
            "\u{feff}au\u{ad}jourd'hui\u{2028}lʼété"
        );
        assert_eq!(
            normalize_revision(text, "supertonic3", 0, false).unwrap().0,
            "aujourd'hui l'été"
        );
    }
    #[test]
    fn single_language_engines_do_not_fall_back_to_the_voice_language() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path(), vec![]).unwrap();
        let voice = json!({"language":"fr"});
        assert!(language_supported(&store, "piper-vits", &voice, "fr").is_ok());
        let e = language_supported(&store, "piper-vits", &voice, "en").unwrap_err();
        assert_eq!(e.code, "unsupported_language");
        assert!(language_supported(&store, "piper-vits", &json!({"language":"en"}), "en").is_err());
        assert!(language_supported(&store, "supertonic3", &voice, "en").is_ok());
        assert!(language_supported(&store, "supertonic3", &voice, "de").is_err());
        assert!(
            language_supported(&store, "system-say", &json!({"language":"fr-FR"}), "fr").is_ok()
        );
        assert!(language_supported(&store, "system-say", &voice, "en").is_err());
    }
    #[test]
    fn contract_capability_profile_vectors_hold_for_the_tag_matcher() {
        let vectors: Value =
            serde_json::from_str(include_str!("../tests/fixtures/capability-profiles.json"))
                .unwrap();
        for case in vectors["tag_cases"].as_array().unwrap() {
            let advertised: Vec<&str> = case["advertised"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t.as_str().unwrap())
                .collect();
            let matched = language_listed(&advertised, case["requested"].as_str().unwrap());
            assert_eq!(matched, case["expected"] == "match", "{}", case["id"]);
        }
        // Entry resolution: the identical execution_profile tuple, its languages else the operation's.
        let operation = &vectors["capabilities"]["operations"][0];
        for case in vectors["cases"].as_array().unwrap() {
            let entry = operation["profiles"].as_array().unwrap().iter().find(|e| {
                [
                    "profile_id",
                    "adapter_id",
                    "adapter_version",
                    "model_assets",
                    "settings",
                ]
                .iter()
                .all(|k| e[*k] == case["profile"][*k])
            });
            // No entry with that exact tuple: nothing is advertised, so the request is unsupported.
            let Some(entry) = entry else {
                assert_eq!(case["expected"], "unsupported", "{}", case["id"]);
                continue;
            };
            if let Some(language) = case["language"].as_str() {
                let languages = entry.get("languages").unwrap_or(&operation["languages"]);
                let languages: Vec<&str> = languages
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|l| l.as_str().unwrap())
                    .collect();
                let accepted = language_listed(&languages, language);
                assert_eq!(accepted, case["expected"] == "accept", "{}", case["id"]);
            }
        }
    }
    #[test]
    fn describe_entries_and_the_engine_check_share_one_language_table() {
        let d = describe();
        for op in d["operations"].as_array().unwrap() {
            for p in op["profiles"].as_array().unwrap() {
                let engine = profile_engine(p["profile_id"].as_str().unwrap()).unwrap();
                assert_eq!(p["languages"], json!(engine_languages(engine)));
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path(), vec![]).unwrap();
        for engine in ["supertonic3", "diagnostic", "piper-vits"] {
            for tag in [
                "en", "EN", "fr", "Fr", "de", "fr-FR", "en-GB", "zh-Hant", "",
            ] {
                let voice = json!({"language":tag});
                assert_eq!(
                    language_supported(&store, engine, &voice, tag).is_ok(),
                    language_listed(engine_languages(engine), tag),
                    "{engine} {tag}"
                );
            }
        }
    }
    #[test]
    fn duration_screen_flags_run_ons_and_dropped_words_but_not_short_lines() {
        assert_eq!(duration_screen(61, 19.5, 1.0), Some("too long"));
        assert_eq!(duration_screen(125, 3.0, 1.0), Some("too short"));
        for (chars, seconds) in [(8, 1.37), (117, 8.1), (35, 3.1), (19, 0.99)] {
            assert_eq!(
                duration_screen(chars, seconds, 1.0),
                None,
                "{chars}/{seconds}"
            );
        }
        let pcm = vec![500; 8000 * 20];
        let flagged = audio_observations(&pcm, 8000, &"a".repeat(61), Some(1.0)).unwrap();
        assert!(flagged.iter().any(|q| q["code"] == "implausible_duration"));
        let ok = audio_observations(&vec![500; 11000], 8000, "Attends.", Some(1.0)).unwrap();
        assert!(!ok.iter().any(|q| q["code"] == "implausible_duration"));
    }
    #[test]
    fn duration_screen_scales_with_speed_at_both_ends_of_each_range() {
        // 117 chars in 8.1 s is plausible at normal speed (14.4 chars/s).
        // neural speed 0.5..=2.0: slower speech takes proportionally longer.
        for speed in [0.5, 2.0] {
            assert_eq!(
                duration_screen(117, 8.1 / speed, speed),
                None,
                "speed {speed}"
            );
        }
        // rate_wpm 80..=400, normal 175.
        for wpm in [80.0, 400.0] {
            let factor = wpm / NORMAL_RATE_WPM;
            assert_eq!(
                duration_screen(117, 8.1 / factor, factor),
                None,
                "wpm {wpm}"
            );
        }
        // Without scaling the same slow takes would have been flagged.
        assert_eq!(duration_screen(35, 6.2, 1.0), Some("too long"));
        assert_eq!(duration_screen(35, 6.2, 0.5), None);
        // Real failures stay flagged under a non-default speed.
        assert_eq!(duration_screen(61, 19.5 / 0.5, 0.5), Some("too long"));
        assert_eq!(duration_screen(125, 3.0 / 2.0, 2.0), Some("too short"));
        // Factor extraction from the render request.
        assert_eq!(speed_factor(&json!({"settings":{"speed":0.5}})), Some(0.5));
        assert_eq!(
            speed_factor(&json!({"settings":{"rate_wpm":350}})),
            Some(2.0)
        );
        assert_eq!(speed_factor(&json!({"settings":{}})), None);
    }
    #[test]
    fn conservative_guards_and_review_warnings_do_not_modify_pcm() {
        for pcm in [vec![0; 8000], vec![3; 8000], vec![500; 399]] {
            let failure = speech_guard(&pcm, 8000).unwrap_err();
            assert_eq!(failure.code, "audio_quality");
            assert!(failure.retryable);
        }
        let clipped = vec![i16::MIN; 8000];
        speech_guard(&clipped, 8000).unwrap();
        let warnings = audio_observations(
            &clipped,
            8000,
            "A sufficiently long spoken sentence.",
            Some(1.0),
        )
        .unwrap();
        assert!(warnings
            .iter()
            .any(|q| q["code"] == "near_full_scale_audio"));
        assert_eq!(clipped[0], i16::MIN);
        let mut mostly_silent = vec![0; 8000];
        mostly_silent[4000] = 500;
        speech_guard(&mostly_silent, 8000).unwrap();
        assert!(audio_observations(&mostly_silent, 8000, "", None)
            .unwrap()
            .iter()
            .any(|q| q["code"] == "mostly_silent_audio"));
        let brief = vec![500; 800];
        assert!(audio_observations(&brief, 8000, &"a".repeat(30), Some(1.0))
            .unwrap()
            .iter()
            .any(|q| q["code"] == "implausible_duration"));
    }
}

#[cfg(test)]
mod sentence_tests {
    use super::{
        closing_quotes, passage_intervals, sentence_cuts, single_sentence, title_abbreviation,
        CLOSERS, OPENERS, TERMINATORS,
    };
    use serde_json::json;

    /// `single_sentence` as 1.2.0 shipped it, before sentence_cuts.
    fn single_sentence_1_2_0(text: &str) -> bool {
        let closing = closing_quotes(text);
        let chars: Vec<_> = text.char_indices().collect();
        let mut i = 0;
        while i < chars.len() {
            let (offset, c) = chars[i];
            i += 1;
            if !TERMINATORS.contains(&c) || (c == '.' && title_abbreviation(&text[..offset])) {
                continue;
            }
            while i < chars.len()
                && (TERMINATORS.contains(&chars[i].1) || closing.contains(&chars[i].0))
            {
                i += 1;
            }
            if i < chars.len() && !chars[i].1.is_whitespace() {
                continue;
            }
            let mut next = i;
            while next < chars.len()
                && (chars[next].1.is_whitespace()
                    || CLOSERS.contains(&chars[next].1)
                    || OPENERS.contains(&chars[next].1))
            {
                next += 1;
            }
            match chars.get(next) {
                None => break,
                Some((_, first)) if first.is_lowercase() => i = next,
                Some(_) => return false,
            }
        }
        true
    }

    /// Whether the independent Cast adapter's rules split `text`, as one block, into exactly
    /// one sentence: its cut rule (book mode), copied here so the two can be compared.
    fn cast_one_sentence(text: &str) -> bool {
        let closing = closing_quotes(text);
        let chars: Vec<_> = text.char_indices().collect();
        let is_closing = |index: usize| closing.contains(&chars[index].0);
        for (i, (pos, c)) in chars.iter().enumerate() {
            if !matches!(c, '.' | '!' | '?' | '…') {
                continue;
            }
            if *c == '.' {
                let word = text[..*pos]
                    .split_whitespace()
                    .next_back()
                    .unwrap_or("")
                    .to_lowercase();
                if matches!(
                    word.as_str(),
                    "mr" | "mrs" | "ms" | "dr" | "mme" | "mlle" | "m" | "prof" | "st" | "etc"
                ) {
                    continue;
                }
                if i > 0
                    && i + 1 < chars.len()
                    && chars[i - 1].1.is_ascii_digit()
                    && chars[i + 1].1.is_ascii_digit()
                {
                    continue;
                }
            }
            let mut j = i + 1;
            while j < chars.len() && (matches!(chars[j].1, '.' | '!' | '?' | '…') || is_closing(j))
            {
                j += 1;
            }
            if j < chars.len() && !chars[j].1.is_whitespace() {
                continue;
            }
            loop {
                while j < chars.len() && chars[j].1.is_whitespace() {
                    j += 1;
                }
                if j < chars.len() && is_closing(j) {
                    j += 1;
                } else {
                    break;
                }
            }
            // A cut before the end starts a second sentence.
            if j < chars.len() {
                return false;
            }
        }
        true
    }

    /// The decision before web addresses were timed, kept to check that every text it timed
    /// is still timed.
    fn single_sentence_before(text: &str) -> bool {
        let rest = text.trim_end_matches(|c: char| {
            c.is_whitespace() || ['"', '\'', '»', '”', '’', ')', ']', '}'].contains(&c)
        });
        let body = rest.trim_end_matches(['.', '!', '?', '…']);
        let chars: Vec<_> = body.char_indices().collect();
        for (i, (offset, c)) in chars.iter().enumerate() {
            if !matches!(c, '.' | '!' | '?' | '…') {
                continue;
            }
            if *c == '.' {
                let word = body[..*offset]
                    .split_whitespace()
                    .last()
                    .unwrap_or("")
                    .trim_start_matches(|c: char| !c.is_alphabetic())
                    .to_lowercase();
                if matches!(
                    word.as_str(),
                    "mr" | "mrs" | "ms" | "dr" | "mme" | "mlle" | "m" | "prof" | "st" | "etc"
                ) {
                    continue;
                }
                if i > 0
                    && i + 1 < chars.len()
                    && chars[i - 1].1.is_ascii_digit()
                    && chars[i + 1].1.is_ascii_digit()
                {
                    continue;
                }
            }
            return false;
        }
        true
    }

    #[test]
    fn every_text_1_1_0_timed_is_still_timed() {
        let pieces = [
            "a", "Bc", "dé", "É", "7", "3.14", "Mr", "mme", "St", "etc", "www", "x@y", " ", "  ",
            ".", "!", "?", "…", "...", "\"", "'", "«", "»", "“", "”", "’", "(", ")", "—", "\u{a0}",
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let (mut kept, mut gained) = (0, 0);
        for _ in 0..200_000 {
            let text: String = (0..1 + next() % 9)
                .map(|_| pieces[(next() % pieces.len() as u64) as usize])
                .collect();
            let (before, after) = (single_sentence_before(&text), single_sentence(&text));
            assert!(!before || after, "{text:?} was timed and is now refused");
            kept += usize::from(before);
            gained += usize::from(after && !before);
        }
        // Both kinds of text occur, so the check above is not vacuous.
        assert!(kept > 10_000 && gained > 10_000, "{kept} {gained}");
    }

    #[test]
    fn sentence_cuts_agree_with_single_sentence_on_every_case() {
        let pieces = [
            "a", "Bc", "dé", "É", "7", "3.14", "Mr", "mme", "St", "etc", "www", "x@y", " ", "  ",
            ".", "!", "?", "…", "...", "\"", "'", "«", "»", "“", "”", "‘", "’", "(", ")", "—",
            "l'a", "\u{a0}",
        ];
        let mut seed = 0x51f1_5e3a_77c1_9d03u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let (mut one, mut more) = (0, 0);
        for _ in 0..200_000 {
            let text: String = (0..1 + next() % 9)
                .map(|_| pieces[(next() % pieces.len() as u64) as usize])
                .collect();
            let cuts = sentence_cuts(&text);
            assert_eq!(cuts.is_empty(), single_sentence_1_2_0(&text), "{text:?}");
            assert_eq!(
                single_sentence(&text),
                single_sentence_1_2_0(&text),
                "{text:?}"
            );
            assert!(
                cuts.windows(2).all(|w| w[0] < w[1])
                    && cuts
                        .iter()
                        .all(|c| text.is_char_boundary(*c) && *c > 0 && *c < text.len()),
                "{text:?} {cuts:?}"
            );
            if cuts.is_empty() {
                one += 1
            } else {
                more += 1
            }
        }
        assert!(one > 10_000 && more > 2_000, "{one} {more}");
    }

    #[test]
    fn a_passage_is_timed_one_interval_per_sentence_by_character_share() {
        let text = "Wait for what? See what? Thing?";
        let cuts = sentence_cuts(text);
        assert_eq!(cuts, [15, 25]);
        assert_eq!(
            passage_intervals(text, &cuts, 31_000),
            [
                json!({"text_range":{"start":0,"end":15},"start_frame":0,"end_frame":15000}),
                json!({"text_range":{"start":15,"end":25},"start_frame":15000,"end_frame":25000}),
                json!({"text_range":{"start":25,"end":31},"start_frame":25000,"end_frame":31000}),
            ]
        );
    }

    #[test]
    fn passage_timing_cuts_where_cast_cuts() {
        let text = "“Dr. Smith came. He sat.” ";
        let cuts = sentence_cuts(text);
        assert_eq!(cuts.len(), 1);
        assert_eq!(&text[..cuts[0]], "“Dr. Smith came. ");
        let intervals = passage_intervals(text, &cuts, 26_000);
        assert_eq!(intervals.len(), 2);
        assert_eq!(
            intervals[1]["text_range"],
            json!({"start":cuts[0],"end":text.len()})
        );
        assert_eq!(intervals[1]["end_frame"], 26_000);
        assert!(sentence_cuts("“Stop!” he cried.").is_empty());
    }

    /// Cast makes the utterances Voice times. Whatever it keeps as one sentence, Voice times,
    /// so a book's preparation never stops at a sentence Cast handed over whole.
    #[test]
    fn every_text_cast_keeps_as_one_sentence_is_timed() {
        let pieces = [
            "a", "Bc", "dé", "É", "7", "3.14", "Mr", "mme", "St", "etc", "www", "x@y", " ", "  ",
            ".", "!", "?", "…", "...", "\"", "'", "«", "»", "“", "”", "‘", "’", "(", ")", "—",
            "l'a", "\u{a0}",
        ];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let (mut one, mut more) = (0, 0);
        for _ in 0..200_000 {
            let text: String = (0..1 + next() % 9)
                .map(|_| pieces[(next() % pieces.len() as u64) as usize])
                .collect();
            if cast_one_sentence(&text) {
                one += 1;
                assert!(
                    single_sentence(&text),
                    "Cast keeps {text:?} whole, Voice refuses it"
                );
            } else {
                more += 1;
            }
        }
        assert!(one > 10_000 && more > 5_000, "{one} {more}");
    }
}

#[cfg(test)]
mod reading_block_tests {
    use super::*;

    /// What prepare read before: the first block of the decoded book with this `block_id`.
    fn decoded(book: &Value, block_id: &Value) -> Option<Value> {
        book["blocks"]
            .as_array()?
            .iter()
            .find(|b| b["block_id"] == *block_id)
            .cloned()
    }

    #[test]
    fn the_block_found_in_the_bytes_is_the_decoded_books() {
        let ids = [
            json!("b0"),
            json!("b1"),
            json!("b9"),
            json!(1),
            json!(null),
            json!(["b0"]),
            json!({"x":"b0"}),
            json!("é"),
            json!("\"q"),
        ];
        let books = [
            json!({"schema_id":"whisperbook.reading_book","schema_version":1,"language":"en","blocks":[{"block_id":"b0","text":"First."},{"block_id":"b1","text":"Second.","language":"fr"}]}),
            // The first of two blocks with one id; an element that is not an object; ids of
            // other types, escapes and non-ASCII text.
            json!({"schema_id":"whisperbook.reading_book","schema_version":2,"blocks":[7,"b0",[],{"text":"No id."},{"block_id":1,"text":"Number."},{"block_id":"b1","text":"Once \"quoted\"\n."},{"block_id":"b1","text":"Twice."},{"block_id":"é","text":"Accent 😀."},{"block_id":"\"q","text":"Quote."},{"block_id":["b0"],"text":"Array id."},{"block_id":{"x":"b0"},"text":"Object id."}],"raw_book":{"schema_id":"whisperbook.raw_book","schema_version":1,"sha256":"0","byte_length":1,"media_type":"application/json"},"z":{"blocks":[{"block_id":"b9","text":"Nested, never read."}]}}),
            // No block is a match, an empty list, and no list at all.
            json!({"schema_id":"whisperbook.reading_book","schema_version":1,"blocks":[]}),
            json!({"schema_id":"whisperbook.reading_book","schema_version":1}),
            json!({"schema_id":"whisperbook.reading_book","schema_version":1,"blocks":{"block_id":"b0"}}),
            json!({"schema_id":"whisperbook.reading_book","schema_version":1,"blocks":"b0"}),
        ];
        for book in &books {
            let bytes = canonical(book).unwrap();
            for id in &ids {
                let expected = decoded(book, id);
                assert_eq!(find_block(&bytes, id), expected, "{id} in {book}");
            }
        }
    }

    #[test]
    fn bytes_that_do_not_decode_find_no_block() {
        for bytes in [
            &b""[..],
            b"[]",
            b"{\"blocks\":[{\"block_id\":\"b0\",\"text\":\"x\"}]",
            b"{\"blocks\":[{\"block_id\":\"b0\",\"text\":\"x\"}]} {}",
            b"{\"blocks\":[{\"block_id\":\"b0\",\"text\":\"x\"},]}",
            b"{\"blocks\":[{\"block_id\":\"b0\",\"text\":\"x\"}],\"z\":}",
        ] {
            assert_eq!(
                find_block(bytes, &json!("b0")),
                None,
                "{}",
                String::from_utf8_lossy(bytes)
            );
        }
    }
}
