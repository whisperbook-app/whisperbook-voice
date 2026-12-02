# Journal

Dated notes and history for whisperbook-voice; newest sections at the end.

## 2026-11-27: former README

### whisperbook-voice

Independent Rust Voice processor, version 1.1.0 (MIT; third-party model/runtime notices below). Implements the five v1
Voice operations through a library, CLI and C ABI. It has no sibling runtime or
host-database dependency. Portable artifact and event shapes follow the
Whisperbook contracts v1 agreement.

```sh
cargo build --locked
cargo test --locked
cargo clippy --all-targets -- -D warnings
target/debug/whisperbook-voice describe
target/debug/whisperbook-voice execute --store /host/artifacts < invocation.json
```

Execution accepts one JSON invocation on stdin and flushes NDJSON events on
stdout; diagnostics go to stderr. The host provides `--store`, outside portable
requests. `STORE/objects/SHA256` contains exact raw media or RFC 8785 canonical
JSON. Reads require full-reference input grants, and an operation checks only
the references it dereferences (the Script, its reading_book, voice_assignment,
voice_library and pronunciations for `voice.prepare`; capability token
`grants.dereferenced.v1`); a larger grant set, such as the transitive closure,
is valid, and artifacts the operation never opens (mentions, chapter slices,
segmentation or attribution) are neither required nor read. Writes use synced temporary files and atomic no-clobber publication;
existing unequal bytes or symlink objects are rejected.

#### Operations

| Operation | Payload | Behavior |
| --- | --- | --- |
| `voice.suggest` | `{cast_candidates,voice_library}` | Stable compatible-voice rotation by candidate ID; first library voice reserved for narrator. |
| `voice.prepare` | `{script,utterance_id}` | Verify frozen text/range/voice/assets; produce RenderRequest and intended RealizedTextMap. |
| `voice.synthesize` | `{render_request}` | Verify current pinned profile and exact preparation; emit committed PCM chunks and a fresh TakeManifest with WAV audio. |
| `voice.timing` | `{take,render_request}` | Exact utterance bounds for a single sentence; typed unsupported for multiple sentences. A terminator ends a sentence only where whitespace and then more text that does not go on in lower case follow it, so web addresses, domains, e-mail addresses, decimals, glued ellipses and recognized EN/FR title abbreviations stay within one sentence. |
| `voice.export` | `{script,takes,timings,format:"wav"}` | Exactly ordered explicit takes, frozen script pauses, timing digest validation, WAV and manifest. |

Fields holding artifacts contain complete v1 ArtifactRefs, never paths. Each
operation uses `operation_version:1`, `execution_profile.adapter_id:
"whisperbook-voice"`, `adapter_version:"1.1.0"`. Every dereferenced artifact must be
in `input_artifacts`; the ambient store is not a grant. `required_features` is
empty unless explicitly requesting `diagnostic.audio` under `diagnostic-v1`.
Use the same synthesis features in prepare, synthesize and export.

#### Explicit engines

* `supertonic3-v1`, library `engine_id:"supertonic3"`: actual offline neural
  speech through the sherpa-onnx 2.0.1 C ABI and ONNX Runtime CPU provider.
  The pinned INT8 pack has ten presets (`"0"`–`"9"`: F1–F5 then M1–M5),
  supports exact `en` and `fr` tags in this adapter, and produces mono 44.1 kHz
  PCM. It neither invokes a sibling project nor uses Python at runtime. See
  [pack provenance](../models/README.md) and the installation instructions below.
* `system-say-v1`, library `engine_id:"system-say"`: actual macOS `/usr/bin/say`
  speech. Select an installed voice by `preset_id` (e.g. `Samantha` for EN,
  `Thomas` for FR), with its explicit Apple system license in the immutable voice
  library. These voices are OS assets, not bundled permissively licensed models.
  Native executable SHA and OS build participate in the state pin. OS-managed
  voice assets are not independently redistributed or guaranteed reproducible.
* `external-native-v1`, library `engine_id:"external-native"`: trusted host
  registration of a native model process, including ONNX implementations.
  No weights, model packs, interpreters or processes are silently downloaded.
* `android-system-tts-v1`, library `engine_id:"android-system-tts"`: Rust prepare
  and timing support. The Android host performs actual native synthesis in its
  isolated worker and publishes the same exact audio/take contracts. Requires
  `settings.platform_voice_fingerprint` and `settings.system_engine_version`.
  Rust synthesis returns typed unsupported for this profile.
* `diagnostic-v1`, library `engine_id:"diagnostic"`: 250 ms test tone, explicitly
  diagnostic in result provenance and quality observations. Never speech or
  narration quality evidence.

Non-neural profile settings are closed: optional `sample_rate` (integer 8000–48000, default
22050), `rate_wpm` (integer 80–400, default 175), `voice_binding_version` (nonempty
string, default `"1"`), `variant_id` (nonempty string, default `"initial"`), plus the
two Android state fields. Unknown profiles, settings and required features fail.
The neural profile instead accepts `sample_rate` (44100 only), `num_steps`
(integer 1–50, default 5), `num_threads` (integer 1–8, default 2), `speed`
(number 0.5–2.0, default 1.0), `seed` (integer 0–2147483647, default 42),
`voice_binding_version`, and `variant_id`. It rejects `rate_wpm`; neural `speed`
is the actual model speed control. Explicit settings are retained in the render
alongside resolved defaults. Steps, speed, seed, language, speaker, assets,
runtime bytes and regeneration variant all participate in synthesis identity.
EN/FR typography normalization replaces curly quotes, apostrophes, ellipses and
nonbreaking/line whitespace, and removes soft hyphens, zero-width spaces and BOMs
for native engines, with per-character half-open UTF-8
reading-block and submitted-engine-text ranges. Diagnostic text stays verbatim.
Maps describe intended input text, never observed spoken words. macOS speech
control markup `[[...]]` is rejected.

#### Install the neural pack

The host explicitly provisions models and runtime; synthesis performs no network
access. Fetch the published model archive named in [models/README.md] and a
supported sherpa runtime. On Apple Silicon, from this independent repository:

```sh
python3 scripts/fetch-runtime.py --platform mac-arm64 --output .cache/runtime
tar -xjf .cache/runtime/sherpa-onnx-v2.0.1-osx-arm64-shared-lib.tar.bz2 -C .cache/runtime
cargo build --release --locked
target/release/whisperbook-voice install-supertonic3 \
  --store /host/artifacts --models /host/models/sherpa-onnx-supertonic-3-tts-int8-2026-05-11 \
  --runtime .cache/runtime/sherpa-onnx-v2.0.1-osx-arm64-shared-lib/lib/libsherpa-onnx-c-api.dylib \
  --dependency .cache/runtime/sherpa-onnx-v2.0.1-osx-arm64-shared-lib/lib/libonnxruntime.dylib
target/release/whisperbook-voice supertonic3-pack
```

Installation verifies every model's known digest and length, publishes the raw
bytes as content-addressed objects, and writes the trusted host-local
`STORE/profiles/supertonic3-v1.json`. Its output includes the exact execution
profile and seven full model references. Those references must be present in
the immutable voice library and every invocation's grants. Portable artifacts
never carry runtime or model paths.

For Android arm64, the official `android` archive has
`libsherpa-onnx-c-api.so` and `libonnxruntime.so`; package both as native
libraries. No additional C++ library is required by that particular release.
Cross-compiling Voice also requires an NDK C compiler for the small private
configuration bridge (`CC_aarch64_linux_android`). The host installs model
objects from the exact seven-file descriptor and writes this host-only shape:

```json
{
  "runtime_version": "2.0.1",
  "library": "/host/native/libsherpa-onnx-c-api.so",
  "runtime_files": [
    {"path":"/host/native/libsherpa-onnx-c-api.so","sha256":"<exact file digest>"},
    {"path":"/host/native/libonnxruntime.so","sha256":"<exact file digest>"}
  ]
}
```

Runtime files and model objects are verified before use. A bounded verification
cache avoids repeatedly reading unchanged large files; inode, size, modification
time and change time invalidate cached hashes on Unix. Every request still needs
its full-reference grants. A single serialized warm engine is retained per
process and replaced when runtime, models, store or thread count changes. The
host can release it explicitly with `wb_voice_release_models()`; process exit
also reclaims it. Hosts must retain the Voice shared library across calls to
benefit from this cache. Private temporary filenames satisfy sherpa's `.bin`
requirement while pointing only to verified granted objects.

The native graph runs synchronously and buffers a whole utterance. Upstream
does not honor callback cancellation inside the graph. Voice checks limits
before/after and at callbacks, and suppresses audio publication on failure;
the host must terminate its isolated worker to enforce a hard deadline or prompt
cancellation. The adapter caps neural utterances at 4096 UTF-8 bytes. Fixed
seed is an identity/control input, not a cross-device deterministic-output claim.

#### Native model process registration

The host, not an invocation, installs `STORE/profiles/external-native-v1.json`:

```json
{
  "executable": "/host/bin/pinned-native-tts",
  "executable_sha256": "<64 lowercase hex>",
  "args": ["--threads", "2"],
  "license": "Verified model and adapter license identifier",
  "languages": ["en", "fr"],
  "preset_ids": ["speaker-1"],
  "model_sha256": ["<granted immutable model object digest>"]
}
```

The registration must match exact granted `execution_profile.model_assets` and
voice-library assets. Arguments cannot contain paths; model files arrive only
through granted native stdin descriptors. Executable path is excluded from
content identity; executable digest and path-free configuration are included.
No request supplies an executable, shell command or ambient model path.

The process receives one host-local JSON object on stdin:

```json
{"protocol":"whisperbook-native-speech-v1","text":"Bonjour !","language":"fr","preset_id":"speaker-1","sample_rate":22050,"rate_wpm":175,"model_assets":[{"sha256":"...","path":"/host/store/objects/..."}]}
```

It writes only a mono PCM16 WAV with exactly the requested rate to stdout and
logs to stderr. The host-local descriptors contain paths; they are never stored
in portable artifacts. The engine is monitored for cancellation, deadline
(default 120 s), and bounded output. Registration is an adapter boundary; no
particular ONNX model is bundled or claimed tested. The protocol test uses a
compiled synthetic audio fixture and an explicitly silent failure case, neither
is speech-quality evidence.

#### Identity and timelines

Render settings contain resolved output settings, `engine_state_sha256`, a
`profile_hash` helper, and `effective_key`. The synthesis projection contains
operation/version, engine text/language, actual engine/preset/model binding,
exact execution profile, output settings (excluding helper `profile_hash` and
`effective_key`), explicit context (currently empty), regeneration variant and
sorted unique required features. It excludes script/map provenance refs,
script-local utterance IDs and logical voice IDs. Display or unrelated chapter
changes therefore preserve reusable effective speech work. Explicit regeneration
changes identity. Every synthesis attempt still produces a fresh random take ID,
even when exact audio bytes happen to match.

Current native engines buffer a complete utterance before delivering durable
200 ms PCM chunks. This is a streaming event interface, not a claim of realtime
or incremental model inference. Chunks are committed before their event, use
per-channel sample frames, and concatenate byte-for-byte to the final WAV PCM.
There is no late trimming, gain or timeline-changing encoding. One request is one
utterance; batching does not fuse utterances. Export appends explicit script
pauses and requires matching sample rates; it never silently resamples or picks
a take. A prior-script take can be reused when its effective speech identity
matches the frozen export's ordered desired utterance. Optional timing refs must
bind exact take/audio/render digests and validated text/frame ranges. Timing is
coarse utterance-boundary information with confidence zero: no speech alignment
confidence is calibrated or claimed. It is not forced alignment, phoneme accuracy
or word timing. Opus is unsupported. Nonempty explicit pronunciation intents or
synthesis context, and any explicit constraints artifact, return typed
`unsupported`; this adapter never silently ignores those requested semantics.
Empty pronunciation entries and empty context are accepted. Export additionally
validates confidence/granularity/method and monotonic UTF-8 text ranges alongside
monotonic audio intervals.

#### Host integration and verification

`execute` exposes cancellation and limits to Rust hosts. `execute_json` handles
the JSON boundary. `include/whisperbook_voice.h` declares synchronous
`wb_voice_call(store_path, invocation_json)` returning allocated NDJSON (or, for
`{"action":"describe"}`, the capability document as one line; the store path is
then unused) and `wb_voice_free`, plus idle `wb_voice_release_models`; Cargo builds rlib, staticlib and cdylib. C ABI uses default
limits; hosts terminate an isolated worker for hard cancellation. Malformed
JSON returns typed failure events with original identifiers when recoverable,
otherwise explicit `invalid-execution` / `invalid-attempt` sentinel IDs.

Protocol tests cover UTF-8 EN/FR maps, rates/ranges, unsupported semantics,
transitive grants/integrity, no-clobber storage, pinned native-process drift and
timeouts, cancellation, chunk/WAV parity, fresh take IDs, forged render rejection,
stale timing, frozen exports, identity reuse and C ABI failures. The explicit
macOS speech smoke is run separately:

```sh
VOICE_SMOKE_OUTPUT=/host/review/audio cargo test --locked actual_system_speech_en_fr -- --ignored
```

The smoke verifies nonempty actual EN/FR PCM, not subjective narration quality.
macOS voice asset access can be blocked by sandboxing; empty outputs are rejected
even if `say` returns status zero. No application adoption, publishing, commits
or pushes occur through this processor.

Actual neural inference is tested separately with explicitly installed assets:

```sh
VOICE_NEURAL_MODELS=/host/models/sherpa-onnx-supertonic-3-tts-int8-2026-05-11 \
VOICE_NEURAL_RUNTIME=/host/runtime/libsherpa-onnx-c-api.dylib \
VOICE_NEURAL_DEPENDENCY=/host/runtime/libonnxruntime.dylib \
VOICE_SMOKE_OUTPUT=/host/review/audio \
  cargo test --release --locked actual_supertonic_speech_en_fr -- --ignored
```

This runs English and French model inference, verifies exact chunk/WAV PCM
parity, distinct take IDs, warm session reuse, idle release and frozen export,
and writes two WAVs plus measured JSON. No listening or narration-quality
judgment is inferred from those checks. Unit tests additionally verify runtime
drift, runtime inclusion in synthesis identity, setting bounds and that cached
hash verification never bypasses grants or same-size content mutations.

An optional schema-based CLI runner reads only the normative contracts corpus
and schema documents (no sibling runtime imports):

```sh
python -m pip install -r tests/requirements.txt
python tests/conformance_cli.py /path/to/whisperbook-contracts
```

It validates capabilities, every emitted event, and every JSON output artifact
across the authored EN/FR prepare → synthesize → timing → export paths. Android
publication uses kernel `renameat2(RENAME_NOREPLACE)` because app-data SELinux can
forbid hard links; unsupported kernels fail safely without replacing objects.
Wire errors use the normative category enum and preserve the precise internal
reason as a message prefix.

#### Signal checks and host retries

Synthesis measures the exact final PCM: duration, normalized peak/RMS, fraction
of samples at or below magnitude 32 (approximately -60 dBFS), and fraction at or
above magnitude 32760. Integer magnitudes widen before absolute value so negative
full scale is safe. Neural non-finite samples fail before conversion; finite
out-of-range float samples saturate, and published PCM is measured afterwards.
No gain, trimming or silence removal changes the emitted timeline.

Non-diagnostic speech below 50 ms or with peak magnitude at most 3 fails before
any chunk/take publication. The existing wire category is `unavailable`,
`retryable:true`, and the precise message starts `audio_quality:`. These are
conservative signal guards, not a phonetic or intelligibility assessment.
`quality_observations` contains measured values under `audio_signal_measurements`.
More than 98% silence or 1% near-full-scale samples emits `mostly_silent_audio`
or `near_full_scale_audio`. The duration screen runs on the submitted engine
text (written-out numbers count at spoken length), including short lines, and
emits `implausible_duration` when audio seconds exceed characters/7 + 1 (run-on)
or characters per second exceed 28 (dropped words). Duration is first
scaled by the request's effective speed (`speed`, or `rate_wpm`/175), so the
bounds describe normal speed.
These warnings identify takes for review; the artifact bytes remain available.
The host owns adoption policy: retry a flagged/failed utterance once with an
explicit new regeneration variant and retain a visible failure if the retry
is still flagged. Voice never hides a retry, alters a seed or claims acceptable
narration quality. Default frame limits allow ten minutes at 44.1 kHz; hosts
can set stricter budgets. Export checks its aggregate frame budget before
appending any take or pause.

`voice.suggest` sorts immutable candidate IDs and rotates through compatible
voices from the frozen library, reserving its first voice for the narrator when
alternatives exist. Compatibility uses engine, primary EN/FR language tag and
exact model assets. More candidates than distinct presets reuse voices. This
is a stable proposal, not personality or gender inference; the host freezes
accepted assignments. A passage voice replacement changes only that passage's
effective speech work; unaffected takes remain reusable in ordered exports.

#### Existing book profiles

The 1.1.0 runtime explicitly accepts and advertises `adapter_version:1.1.0`,
`1.0.0`, and legacy `0.1.0` execution profiles for their supported engines. A started book keeps its pinned
profile. Legacy preparation retains the original typography-v1 transformations
(including soft hyphens, zero-width characters and the original apostrophe
handling); legacy suggestions retain the original input-order, first-voice
proposal. Current profiles use typography-v2 and compatible voice rotation.
Switching a book to the new profile is a host/user choice, not a silent runtime
migration. Frozen legacy renders and exact PCM takes remain usable with their
original profile and effective synthesis identity. The completion provenance
reports the actual runtime version separately from the requested pinned profile.
Signal guards may reject corrupt or unusable new output but never rewrite
previously selected audio.

To run real model coverage across all ten presets in both EN and FR, use the
same explicit asset/runtime environment as the neural smoke above and select
`actual_supertonic_all_presets_en_fr -- --ignored`. The test writes twenty WAVs
and `all-presets-smoke.json` with signal measurements, elapsed synthesis time
and exact chunk/WAV parity. It makes no subjective quality claim.

#### Explicit EN/FR reading normalization

Voice 1.1.0 speech profiles may opt into
`settings.text_normalization:"enfr-reading-v1"`. The setting is explicit and
participates in profile/effective identity. Profiles 0.1.0 and 1.0.0 reject it
and retain their previous typography behavior; 1.1.0 without the setting also
keeps typography-v2. Diagnostic input stays verbatim and rejects the setting.

`enfr-reading-v2` is the same policy plus dialogue dashes: a leading `— ` or
`– ` is dropped and a spaced mid-sentence ` — ` becomes `, ` (a single space
after existing punctuation), in EN and FR. It is selected only by setting
`text_normalization:"enfr-reading-v2"` on a 1.1.0 speech profile and is recorded
as the `realization_version`; `enfr-reading-v1` output is unchanged.

The reading policy expands bounded unsigned 64-bit integers and signed forms,
years as cardinals, English comma-grouped thousands, EN/FR space/NBSP/thin-space
groups, decimal fractions digit by digit, and percentages. French comma
decimals and unambiguous decimal periods use `virgule`; English uses `point`.
French includes `cent/cents`, `quatre-vingt/quatre-vingts`, `mille` and plural
scale nouns. For example `12 400 en 2026` becomes
`douze mille quatre cents en deux mille vingt-six`. Common titles include
EN Mr/Mrs/Ms/Dr/Prof and FR M./Mme/Mmes/Mlle/Mlles/Dr/Pr/Prof.

Numeric dates, times, IDs, leading zeros, ranges, overflow, unsupported forms
and ambiguous French `12.400` remain verbatim and emit
`ambiguous_numeric_text` in existing quality observations. Ambiguous abbreviations
such as `St.` remain unchanged with `ambiguous_abbreviation`. This is intended
reading text, not proof of what a model spoke. A whole expansion maps its whole
original UTF-8 range to the whole engine-text range; digit-to-sample alignment
is never manufactured.

#### French Piper voices

`piper-fr-v1` (`engine_id:"piper-vits"`, adapter 1.1.0) uses the pinned Siwis
and Tom converted Piper archives in
[the descriptor](../models/piper-fr-siwis-tom-v1.json). Presets `siwis` and `tom`
each use native speaker ID 0. Both exact archive references are required in the
profile, voice binding and invocation grants. The model cards are preserved as
[PIPER-SIWIS-MODEL-CARD](../models/PIPER-SIWIS-MODEL-CARD) and
[PIPER-TOM-MODEL-CARD](../models/PIPER-TOM-MODEL-CARD); they respectively report
CC-BY-4.0 and AGPLv3 dataset/model provenance. No permissive-weight assumption
is made for either voice.

Piper requires a separately loaded sherpa-onnx **1.13.8** C API: that runtime
contains the eSpeak phonemizer which sherpa 2.0.1 no longer provides for raw
Piper text. Supertonic keeps its 2.0.1 ABI and runtime. Each bridge compiles
against its own vendored header and each dynamic library loads locally; the
legacy C API can be named `libsherpa-onnx-piper.so` on Android alongside the
current Supertonic C API and shared ONNX Runtime. Exact source/runtime pins and
notices are in [native/piper-sources.json](../native/piper-sources.json), including
the embedded GPL-3.0-or-later eSpeak component and MIT phonemizer wrapper.
The legacy runtime is not described as Apache-only.

```sh
target/release/whisperbook-voice piper-fr-pack
target/release/whisperbook-voice install-piper-fr \
  --store /host/artifacts --archives /host/piper-archives \
  --runtime /host/runtime/libsherpa-onnx-piper.dylib \
  --dependency /host/runtime/libonnxruntime.dylib
```

The installer accepts the two official archive filenames from the descriptor,
verifies their exact bytes and writes host-only `STORE/profiles/piper-fr-v1.json`
with runtime version 1.13.8 and the same pinned `library`/`runtime_files` shape as
the Supertonic host configuration. Provisioning is explicit; synthesis never
downloads models. An archive remains one granted immutable model asset. Voice
extracts to a private temporary directory, allowing only the pinned interior
files and directories, checking every file length/digest, rejecting traversal,
links, duplicates and special entries, and bounding member count and expanded
bytes. A SHA-keyed staged directory is published atomically and verified before
reuse. Idle model release keeps the verified disk cache for later startup.

Piper settings are `sample_rate:44100`, `num_threads` (1–8, default 2), `speed`
(0.5–2.0, default 1.0), `output_resampler:"linear-2x-v1"`, plus the existing
voice binding/regeneration fields and explicit text normalization. Seed, steps
and WPM settings are unsupported. VITS noise scales 0.667/0.8 and length scale
1.0 are pinned private bridge parameters and included in source identity.
A variant marks explicit regeneration; no unsupported RNG control is claimed.

Tom produces native 44.1 kHz audio. Siwis produces native 22.05 kHz; before any
publication, the versioned private 2× linear resampler retains each original
sample at even positions, interpolates adjacent values at odd positions and
repeats the final value to preserve duration. Both publish canonical mono
44.1 kHz PCM16, so mixed-voice exports share one rate. Chunks equal the final
postprocessed WAV exactly. This conversion is not a claim of added bandwidth
or improved perceptual quality. A single serialized Piper engine protects the
legacy phonemizer's global state across voice changes.

The focused real-model test is `actual_piper_reading_profile_roundtrip`, supplied
with `VOICE_PIPER_ARCHIVES`, `VOICE_PIPER_RUNTIME`, `VOICE_PIPER_DEPENDENCY` and
`VOICE_SMOKE_OUTPUT`. It covers both voices, numbers/years/percentages, exact
chunk/WAV and export/pause parity, timing, verified archive staging and reuse
after idle release. Supplying the existing `VOICE_NEURAL_*` environment also
keeps a Supertonic model loaded while both French voices run. These are host
model checks; they do not establish app end-to-end behavior or intelligibility.

## 2026-12-01: the 1.4.0 line merged into main

Until 2026-12-01 the 1.4.0 release line lived on `release/1.1`, cut from main on 2026-11-14. It was merged into main with its code unchanged. Main's own work after the split (block languages, per-utterance language, `read_as`, dereferenced grants) never shipped and is kept as the tag `archive/voice-reading-v2`; the "former README" section above describes that line. The 1.4.0 line's README follows, as it stood on `release/1.1`.

### whisperbook-voice

Independent Rust Voice processor, version 1.4.0 (MIT; third-party model/runtime notices below). Implements the five v1
Voice operations through a library, CLI and C ABI. It has no sibling runtime or
host-database dependency. Portable artifact and event shapes follow the
Whisperbook contracts v1 agreement.

**About.** This is a personal, experimental project, built with substantial help
from AI coding agents (Claude Code and Codex); commits made with Claude Code carry
`Co-Authored-By` trailers. Where the docs mention "the owner", they mean the
maintainer.

**Licences.** The code in this repository is MIT. The speech it can produce is
not all permissive:

| Component | Licence |
| --- | --- |
| French Piper path: eSpeak-ng, inside the sherpa-onnx 1.13.8 runtime | GPL-3.0-or-later |
| French Piper voice Tom | AGPL-3.0 |
| French Piper voice Siwis | CC-BY-4.0 (attribution required) |
| Supertonic 3 weights | OpenRAIL-M (use-restricted) |
| sherpa-onnx C API headers vendored in `native/` | Apache-2.0 |

No model weights or runtime binaries are committed. Notices are in
[models/](models) and [native/](native); see [French Piper voices](#french-piper-voices)
and [models/README.md](models/README.md).

```sh
cargo build --locked
cargo test --locked
cargo clippy --all-targets -- -D warnings
target/debug/whisperbook-voice describe
target/debug/whisperbook-voice execute --store /host/artifacts < invocation.json
```

Execution accepts one JSON invocation on stdin and flushes NDJSON events on
stdout; diagnostics go to stderr. The host provides `--store`, outside portable
requests. `STORE/objects/SHA256` contains exact raw media or RFC 8785 canonical
JSON. Reads require full-reference input grants, including every transitive
reference. Every operation checks the whole reference closure of its payload
(grant, length, SHA-256, schema envelope and canonical bytes of each artifact);
a referenced JSON artifact is checked from its bytes, one artifact at a time,
without being decoded, so a long book's closure is never held as decoded trees.
A worker process makes that check once per artifact: an artifact it verified,
with its whole closure, is taken as verified by its later invocations while each
file is the same file (device, inode, length, modification and change times; one
`stat` each). Every member must still be granted to the invocation at hand, and
a changed or replaced file is read and checked in full. `voice.prepare` reads one
block of the reading book; the block texts of a verified book are read once and
kept the same way, for two books within 128 MiB. Both read the book's bytes one block
at a time and never decode the whole book; bytes that do not read so are decoded
whole, with the same result and errors.
Writes use synced temporary files and atomic no-clobber publication;
existing unequal bytes or symlink objects are rejected.

#### Operations

| Operation | Payload | Behavior |
| --- | --- | --- |
| `voice.suggest` | `{cast_candidates,voice_library}` | Stable compatible-voice rotation by candidate ID; first library voice reserved for narrator. With version-2 inputs (genders), the narrator and characters get voices of their gender. |
| `voice.prepare` | `{script,utterance_id}` | Verify frozen text/range/voice/assets; produce RenderRequest and intended RealizedTextMap. |
| `voice.synthesize` | `{render_request}` | Verify current pinned profile and exact preparation; store the passage once as WAV audio named by a fresh TakeManifest. |
| `voice.timing` | `{take,render_request}` | Exact utterance bounds for a single sentence; for a passage of several sentences, one estimated interval per sentence (`method:"sentence-share-estimate"`, `confidence:0`), frames shared by each sentence's characters. A terminator ends a sentence only where whitespace and then more text that does not go on in lower case follow it, so web addresses, domains, e-mail addresses, decimals, glued ellipses and recognized EN/FR title abbreviations stay within one sentence. |
| `voice.export` | `{script,takes,timings,format:"wav"}` | Exactly ordered explicit takes, frozen script pauses, timing digest validation, WAV and manifest. |

Fields holding artifacts contain complete v1 ArtifactRefs, never paths. Each
operation uses `operation_version:1`, `execution_profile.adapter_id:
"whisperbook-voice"`, `adapter_version:"1.4.0"` (or `"1.3.0"`, `"1.1.2"`, `"1.1.1"` or `"1.1.0"`, run identically). All transitive artifacts must be
in `input_artifacts`; the ambient store is not a grant. `required_features` is
empty unless explicitly requesting `diagnostic.audio` under `diagnostic-v1`.
Use the same synthesis features in prepare, synthesize and export.

#### Explicit engines

* `supertonic3-v1`, library `engine_id:"supertonic3"`: actual offline neural
  speech through the sherpa-onnx 2.0.1 C ABI and ONNX Runtime CPU provider.
  The pinned INT8 pack has ten presets (`"0"`–`"9"`: F1–F5 then M1–M5),
  supports exact `en` and `fr` tags in this adapter, and produces mono 44.1 kHz
  PCM. It neither invokes a sibling project nor uses Python at runtime. See
  [pack provenance](models/README.md) and the installation instructions below.
* `system-say-v1`, library `engine_id:"system-say"`: actual macOS `/usr/bin/say`
  speech. Select an installed voice by `preset_id` (e.g. `Samantha` for EN,
  `Thomas` for FR), with its explicit Apple system license in the immutable voice
  library. These voices are OS assets, not bundled permissively licensed models.
  Native executable SHA and OS build participate in the state pin. OS-managed
  voice assets are not independently redistributed or guaranteed reproducible.
* `external-native-v1`, library `engine_id:"external-native"`: trusted host
  registration of a native model process, including ONNX implementations.
  No weights, model packs, interpreters or processes are silently downloaded.
* `android-system-tts-v1`, library `engine_id:"android-system-tts"`: Rust prepare
  and timing support. The Android host performs actual native synthesis in its
  isolated worker and publishes the same exact audio/take contracts. Requires
  `settings.platform_voice_fingerprint` and `settings.system_engine_version`.
  Rust synthesis returns typed unsupported for this profile.
* `diagnostic-v1`, library `engine_id:"diagnostic"`: 250 ms test tone, explicitly
  diagnostic in result provenance and quality observations. Never speech or
  narration quality evidence.

Non-neural profile settings are closed: optional `sample_rate` (integer 8000–48000, default
22050), `rate_wpm` (integer 80–400, default 175), `voice_binding_version` (nonempty
string, default `"1"`), `variant_id` (nonempty string, default `"initial"`), plus the
two Android state fields. Unknown profiles, settings and required features fail.
The neural profile instead accepts `sample_rate` (44100 only), `num_steps`
(integer 1–50, default 5), `num_threads` (integer 1–8, default 2), `speed`
(number 0.5–2.0, default 1.0), `seed` (integer 0–2147483647, default 42),
`voice_binding_version`, and `variant_id`. It rejects `rate_wpm`; neural `speed`
is the actual model speed control. Explicit settings are retained in the render
alongside resolved defaults. Steps, speed, seed, language, speaker, assets,
runtime bytes and regeneration variant all participate in synthesis identity.
EN/FR typography normalization replaces curly quotes, apostrophes, ellipses and
nonbreaking/line whitespace, and removes soft hyphens, zero-width spaces and BOMs
for native engines, with per-character half-open UTF-8
reading-block and submitted-engine-text ranges. Diagnostic text stays verbatim.
Maps describe intended input text, never observed spoken words. macOS speech
control markup `[[...]]` is rejected.

#### Install the neural pack

The host explicitly provisions models and runtime; synthesis performs no network
access. Fetch the published model archive named in [models/README.md] and a
supported sherpa runtime. On Apple Silicon, from this independent repository:

```sh
python3 scripts/fetch-runtime.py --platform mac-arm64 --output .cache/runtime
tar -xjf .cache/runtime/sherpa-onnx-v2.0.1-osx-arm64-shared-lib.tar.bz2 -C .cache/runtime
cargo build --release --locked
target/release/whisperbook-voice install-supertonic3 \
  --store /host/artifacts --models /host/models/sherpa-onnx-supertonic-3-tts-int8-2026-05-11 \
  --runtime .cache/runtime/sherpa-onnx-v2.0.1-osx-arm64-shared-lib/lib/libsherpa-onnx-c-api.dylib \
  --dependency .cache/runtime/sherpa-onnx-v2.0.1-osx-arm64-shared-lib/lib/libonnxruntime.dylib
target/release/whisperbook-voice supertonic3-pack
```

Installation verifies every model's known digest and length, publishes the raw
bytes as content-addressed objects, and writes the trusted host-local
`STORE/profiles/supertonic3-v1.json`. Its output includes the exact execution
profile and seven full model references. Those references must be present in
the immutable voice library and every invocation's grants. Portable artifacts
never carry runtime or model paths.

For Android arm64, the official `android` archive has
`libsherpa-onnx-c-api.so` and `libonnxruntime.so`; package both as native
libraries. No additional C++ library is required by that particular release.
Cross-compiling Voice also requires an NDK C compiler for the small private
configuration bridge (`CC_aarch64_linux_android`). The host installs model
objects from the exact seven-file descriptor and writes this host-only shape:

```json
{
  "runtime_version": "2.0.1",
  "library": "/host/native/libsherpa-onnx-c-api.so",
  "runtime_files": [
    {"path":"/host/native/libsherpa-onnx-c-api.so","sha256":"<exact file digest>"},
    {"path":"/host/native/libonnxruntime.so","sha256":"<exact file digest>"}
  ]
}
```

Runtime files and model objects are verified before use. A bounded verification
cache avoids repeatedly reading unchanged large files; inode, size, modification
time and change time invalidate cached hashes on Unix. Every request still needs
its full-reference grants. A single serialized warm engine is retained per
process and replaced when runtime, models, store or thread count changes. The
host can release it explicitly with `wb_voice_release_models()`; process exit
also reclaims it. Hosts must retain the Voice shared library across calls to
benefit from this cache. Private temporary filenames satisfy sherpa's `.bin`
requirement while pointing only to verified granted objects.

The native graph runs synchronously and buffers a whole utterance. Upstream
does not honor callback cancellation inside the graph. Voice checks limits
before/after and at callbacks, and suppresses audio publication on failure;
the host must terminate its isolated worker to enforce a hard deadline or prompt
cancellation. The adapter caps neural utterances at 4096 UTF-8 bytes. Fixed
seed is an identity/control input, not a cross-device deterministic-output claim.

#### Native model process registration

The host, not an invocation, installs `STORE/profiles/external-native-v1.json`:

```json
{
  "executable": "/host/bin/pinned-native-tts",
  "executable_sha256": "<64 lowercase hex>",
  "args": ["--threads", "2"],
  "license": "Verified model and adapter license identifier",
  "languages": ["en", "fr"],
  "preset_ids": ["speaker-1"],
  "model_sha256": ["<granted immutable model object digest>"]
}
```

The registration must match exact granted `execution_profile.model_assets` and
voice-library assets. Arguments cannot contain paths; model files arrive only
through granted native stdin descriptors. Executable path is excluded from
content identity; executable digest and path-free configuration are included.
No request supplies an executable, shell command or ambient model path.

The process receives one host-local JSON object on stdin:

```json
{"protocol":"whisperbook-native-speech-v1","text":"Bonjour !","language":"fr","preset_id":"speaker-1","sample_rate":22050,"rate_wpm":175,"model_assets":[{"sha256":"...","path":"/host/store/objects/..."}]}
```

It writes only a mono PCM16 WAV with exactly the requested rate to stdout and
logs to stderr. The host-local descriptors contain paths; they are never stored
in portable artifacts. The engine is monitored for cancellation, deadline
(default 120 s), and bounded output. Registration is an adapter boundary; no
particular ONNX model is bundled or claimed tested. The protocol test uses a
compiled synthetic audio fixture and an explicitly silent failure case, neither
is speech-quality evidence.

#### Identity and timelines

Render settings contain resolved output settings, `engine_state_sha256`, a
`profile_hash` helper, and `effective_key`. The synthesis projection contains
operation/version, engine text/language, actual engine/preset/model binding,
exact execution profile, output settings (excluding helper `profile_hash` and
`effective_key`), explicit context (currently empty), regeneration variant and
sorted unique required features. It excludes script/map provenance refs,
script-local utterance IDs and logical voice IDs. Display or unrelated chapter
changes therefore preserve reusable effective speech work. Explicit regeneration
changes identity. Every synthesis attempt still produces a fresh random take ID,
even when exact audio bytes happen to match.

Current native engines buffer a complete utterance, and the take's WAV is its only
stored audio. Until 1.1.4, synthesize also stored every 200 ms of that PCM as its own
`audio/pcm` object and announced it in an `audio_chunk` event. No host read them (the
C ABI returns all events when the call ends, and hosts take the completed result), no
take named them, and they doubled each passage's bytes; see "Stored audio" below.
`audio_chunk` stays an optional contract event; this adapter no longer emits it.
There is no late trimming, gain or timeline-changing encoding. One request is one
utterance; batching does not fuse utterances. Export appends explicit script
pauses and requires matching sample rates; it never silently resamples or picks
a take. A prior-script take can be reused when its effective speech identity
matches the frozen export's ordered desired utterance. Optional timing refs must
bind exact take/audio/render digests and validated text/frame ranges. Timing is
coarse utterance-boundary information with confidence zero: no speech alignment
confidence is calibrated or claimed. It is not forced alignment, phoneme accuracy
or word timing. Opus is unsupported. Nonempty explicit pronunciation intents or
synthesis context, and any explicit constraints artifact, return typed
`unsupported`; this adapter never silently ignores those requested semantics.
Empty pronunciation entries and empty context are accepted. Export additionally
validates confidence/granularity/method and monotonic UTF-8 text ranges alongside
monotonic audio intervals.

#### Stored audio

From 1.1.4 a synthesized passage adds two objects to the store: its take and its WAV.
Before, it also added one `audio/pcm` object per 200 ms, named only by an `audio_chunk`
event. On the owner's phone about 90,000 of them (17,640 bytes each, 200 ms at 44.1 kHz)
had built up; only Android's mark-and-sweep after a book is deleted removed them.

`tests/chapter_storage.rs` measures one prepared chapter on the host: 150 distinct
synthetic one-sentence passages (575.7 s of speech) through `voice.prepare`,
`voice.synthesize` and `voice.timing`, with macOS `say` (Samantha) at 44.1 kHz:

| Objects the store gained | 1.1.2 | 1.1.4 |
| --- | --- | --- |
| 200 ms `audio/pcm` chunks | 2,556 objects, 43,739,764 bytes | none |
| Take WAVs | 150, 50,784,916 bytes | 150, 50,784,916 bytes |
| Takes, render requests, realized text maps, timings | 600, 1,294,086 bytes | 600, 1,294,086 bytes |
| Total | 3,306 objects, 95,818,766 bytes | 750 objects, 52,079,002 bytes |

The chunks were 45.6% of the chapter's Voice bytes and 77.3% of its objects. They are
less than the WAVs' PCM because identical chunks, such as silence, share one object.
Every other object is byte-for-byte the same. Each object is also two `fsync`s; total
synthesize time was 146.1 s on 1.1.2 and 122.4 s on 1.1.4, one run each with `say`'s
own time included, so not a benchmark. The share counts Voice's objects only, not the
Conductor's, Cast's or Document's for the same chapter.

```sh
cargo test --release --locked --test chapter_storage -- --ignored --nocapture
```

#### Host integration and verification

`execute` exposes cancellation and limits to Rust hosts. `execute_json` handles
the JSON boundary. `include/whisperbook_voice.h` declares synchronous
`wb_voice_call(store_path, invocation_json)` returning allocated NDJSON and
`wb_voice_free`, plus idle `wb_voice_release_models`; Cargo builds rlib, staticlib and cdylib. C ABI uses default
limits; hosts terminate an isolated worker for hard cancellation. Malformed
JSON returns typed failure events with original identifiers when recoverable,
otherwise explicit `invalid-execution` / `invalid-attempt` sentinel IDs.

Protocol tests cover UTF-8 EN/FR maps, rates/ranges, unsupported semantics,
transitive grants/integrity, no-clobber storage, pinned native-process drift and
timeouts, cancellation, audio stored once per take, fresh take IDs, forged render rejection,
stale timing, frozen exports, identity reuse and C ABI failures. The explicit
macOS speech smoke is run separately:

```sh
VOICE_SMOKE_OUTPUT=/host/review/audio cargo test --locked actual_system_speech_en_fr -- --ignored
```

The smoke verifies nonempty actual EN/FR PCM, not subjective narration quality.
macOS voice asset access can be blocked by sandboxing; empty outputs are rejected
even if `say` returns status zero. No application adoption, publishing, commits
or pushes occur through this processor.

Actual neural inference is tested separately with explicitly installed assets:

```sh
VOICE_NEURAL_MODELS=/host/models/sherpa-onnx-supertonic-3-tts-int8-2026-05-11 \
VOICE_NEURAL_RUNTIME=/host/runtime/libsherpa-onnx-c-api.dylib \
VOICE_NEURAL_DEPENDENCY=/host/runtime/libonnxruntime.dylib \
VOICE_SMOKE_OUTPUT=/host/review/audio \
  cargo test --release --locked actual_supertonic_speech_en_fr -- --ignored
```

This runs English and French model inference, verifies that no chunk is
announced, distinct take IDs, warm session reuse, idle release and frozen export,
and writes two WAVs plus measured JSON. No listening or narration-quality
judgment is inferred from those checks. Unit tests additionally verify runtime
drift, runtime inclusion in synthesis identity, setting bounds and that cached
hash verification never bypasses grants or same-size content mutations.

An optional schema-based CLI runner reads only the normative contracts corpus
and schema documents (no sibling runtime imports):

```sh
python -m pip install -r tests/requirements.txt
python tests/conformance_cli.py /path/to/whisperbook-contracts
```

It validates capabilities, every emitted event, and every JSON output artifact
across the authored EN/FR prepare → synthesize → timing → export paths. Android
publication uses kernel `renameat2(RENAME_NOREPLACE)` because app-data SELinux can
forbid hard links; unsupported kernels fail safely without replacing objects.
Wire errors use the normative category enum and preserve the precise internal
reason as a message prefix.

#### Signal checks and host retries

Synthesis measures the exact final PCM: duration, normalized peak/RMS, fraction
of samples at or below magnitude 32 (approximately -60 dBFS), and fraction at or
above magnitude 32760. Integer magnitudes widen before absolute value so negative
full scale is safe. Neural non-finite samples fail before conversion; finite
out-of-range float samples saturate, and published PCM is measured afterwards.
No gain, trimming or silence removal changes the emitted timeline.

Non-diagnostic speech below 50 ms or with peak magnitude at most 3 fails before
any take publication. The existing wire category is `unavailable`,
`retryable:true`, and the precise message starts `audio_quality:`. These are
conservative signal guards, not a phonetic or intelligibility assessment.
`quality_observations` contains measured values under `audio_signal_measurements`.
More than 98% silence or 1% near-full-scale samples emits `mostly_silent_audio`
or `near_full_scale_audio`; a broad duration screen outside 1–100 alphanumeric
characters/second for at least 20 characters emits `implausible_duration`.
These warnings identify takes for review; the artifact bytes remain available.
The host owns adoption policy: retry a flagged/failed utterance once with an
explicit new regeneration variant and retain a visible failure if the retry
is still flagged. Voice never hides a retry, alters a seed or claims acceptable
narration quality. Default frame limits allow ten minutes at 44.1 kHz; hosts
can set stricter budgets. Export checks its aggregate frame budget before
appending any take or pause.

`voice.suggest` sorts immutable candidate IDs and rotates through compatible
voices from the frozen library, reserving its first voice for the narrator when
alternatives exist. Compatibility uses engine, primary EN/FR language tag and
exact model assets. More candidates than distinct presets reuse voices. This
is a stable proposal, not personality inference; the host freezes accepted
assignments. Voice infers no gender itself: with cast_candidates version 2
(Cast's `cast.candidate_gender.v1`) and voice_library version 2 (the host
states each voice's gender), it follows whisperbook-contracts protocol.md,
"Voices by gender": the narrator takes the first voice of the storyteller's
gender, women and men take the other voices of their own gender in turn, and
everyone else the other voices in turn. Every gender unknown, as with
version-1 inputs, is the rotation above, byte for byte. Legacy `0.1.0`
profiles ignore genders. `tests/gender.rs` runs the contract's vectors. A passage voice replacement changes only that passage's
effective speech work; unaffected takes remain reusable in ordered exports.

#### Existing book profiles

1.4.0 (2026-11-30): a Supertonic take whose text ends a sentence (a terminator, then only
closing quotes, brackets or spaces) keeps 400 ms after its last sample above 1 % of its peak,
Supertonic's own trailing silence first and digital silence after it; any other take keeps
40 ms, as in 1.3.0. With 40 ms at both ends, a sentence that ended where one take gave way to
the next had about 80 ms of pause, as after a comma, while Supertonic pauses 200 to 480 ms at a
period inside a take (owner: "no stop at dots"). `voice.timing` shares a passage's frames over
its speech (up to 40 ms after its last sound) and gives the pause to its last sentence. Every
pin below, 1.3.0 included, runs as 1.4.0, so a book pinned 1.3.0 gets the pause on its next
takes.

1.3.0 (2026-11-29) follows 1.1.5 for the Conductor's passages (one speaker's consecutive
sentences in a paragraph, one take): a Supertonic take keeps 40 ms before its first and after
its last sample above 1 % of its own peak (Supertonic padded each take with about 0.2 s before
and up to 0.4 s after; 28 % of one measured Amber passage), and `voice.timing` times a take of
several sentences one sentence at a time, cut where Cast cuts, as an estimate. A one-sentence
take is timed as before. Every pin below runs as 1.3.0, with both: no compatibility is kept with
earlier books. The 1.2.0 label belongs to another line (`fix/main-verify-memory-1.2.0`).

The 1.4.0 runtime explicitly accepts and advertises `adapter_version:1.4.0`, `1.3.0`, `1.1.2`,
`1.1.1`, `1.1.0`, `1.0.0`, and legacy `0.1.0` execution profiles for their supported engines.
1.1.1 fixes 1.1.0 without changing any of its outputs: it times single sentences 1.1.0
refused (web addresses, domains, e-mail addresses, glued ellipses) and checks references
from their bytes. 1.1.2 changes no output of 1.1.1: it reads the reading book's blocks
from its bytes. 1.1.3 changes no output for version-1 inputs: it also reads
cast_candidates and voice_library version 2 (below). 1.1.4 writes the same artifacts as 1.1.2
and no longer stores 200 ms chunks. 1.1.5 is both, on the 1.1.4 line; 1.1.3 and 1.1.4 were
separate branches (`feature/gendered-voices`, `fix/no-chunk-objects`). A profile pinned
`1.1.0`, `1.1.1` or `1.1.2` therefore runs as one pinned `1.1.5`, and all four are advertised
with the same settings. Three different builds were labelled
1.1.1 (`cbfbb7f`, `2098948`, `91c9036`). A started book keeps its pinned
profile. Legacy preparation retains the original typography-v1 transformations
(including soft hyphens, zero-width characters and the original apostrophe
handling); legacy suggestions retain the original input-order, first-voice
proposal. Current profiles use typography-v2 and compatible voice rotation.
Switching a book to the new profile is a host/user choice, not a silent runtime
migration. Frozen legacy renders and exact PCM takes remain usable with their
original profile and effective synthesis identity. The completion provenance
reports the actual runtime version separately from the requested pinned profile.
Signal guards may reject corrupt or unusable new output but never rewrite
previously selected audio.

To run real model coverage across all ten presets in both EN and FR, use the
same explicit asset/runtime environment as the neural smoke above and select
`actual_supertonic_all_presets_en_fr -- --ignored`. The test writes twenty WAVs
and `all-presets-smoke.json` with signal measurements, elapsed synthesis time
and that no chunk is announced. It makes no subjective quality claim.

#### Explicit EN/FR reading normalization

Voice 1.1.0 to 1.1.5 speech profiles may opt into
`settings.text_normalization:"enfr-reading-v1"`. The setting is explicit and
participates in profile/effective identity. Profiles 0.1.0 and 1.0.0 reject it
and retain their previous typography behavior; 1.1.0 to 1.1.5 without the setting also
keeps typography-v2. Diagnostic input stays verbatim and rejects the setting.

The reading policy expands bounded unsigned 64-bit integers and signed forms,
years as cardinals, English comma-grouped thousands, EN/FR space/NBSP/thin-space
groups, decimal fractions digit by digit, and percentages. French comma
decimals and unambiguous decimal periods use `virgule`; English uses `point`.
French includes `cent/cents`, `quatre-vingt/quatre-vingts`, `mille` and plural
scale nouns. For example `12 400 en 2026` becomes
`douze mille quatre cents en deux mille vingt-six`. Common titles include
EN Mr/Mrs/Ms/Dr/Prof and FR M./Mme/Mmes/Mlle/Mlles/Dr/Pr/Prof.

Numeric dates, times, IDs, leading zeros, ranges, overflow, unsupported forms
and ambiguous French `12.400` remain verbatim and emit
`ambiguous_numeric_text` in existing quality observations. Ambiguous abbreviations
such as `St.` remain unchanged with `ambiguous_abbreviation`. This is intended
reading text, not proof of what a model spoke. A whole expansion maps its whole
original UTF-8 range to the whole engine-text range; digit-to-sample alignment
is never manufactured.

#### French Piper voices

`piper-fr-v1` (`engine_id:"piper-vits"`, adapter 1.1.0 to 1.1.5) uses the pinned Siwis
and Tom converted Piper archives in
[the descriptor](models/piper-fr-siwis-tom-v1.json). Presets `siwis` and `tom`
each use native speaker ID 0. Both exact archive references are required in the
profile, voice binding and invocation grants. The model cards are preserved as
[PIPER-SIWIS-MODEL-CARD](models/PIPER-SIWIS-MODEL-CARD) and
[PIPER-TOM-MODEL-CARD](models/PIPER-TOM-MODEL-CARD); they respectively report
CC-BY-4.0 and AGPLv3 dataset/model provenance. No permissive-weight assumption
is made for either voice.

Piper requires a separately loaded sherpa-onnx **1.13.8** C API: that runtime
contains the eSpeak phonemizer which sherpa 2.0.1 no longer provides for raw
Piper text. Supertonic keeps its 2.0.1 ABI and runtime. Each bridge compiles
against its own vendored header and each dynamic library loads locally; the
legacy C API can be named `libsherpa-onnx-piper.so` on Android alongside the
current Supertonic C API and shared ONNX Runtime. Exact source/runtime pins and
notices are in [native/piper-sources.json](native/piper-sources.json), including
the embedded GPL-3.0-or-later eSpeak component and MIT phonemizer wrapper.
The legacy runtime is not described as Apache-only.

```sh
target/release/whisperbook-voice piper-fr-pack
target/release/whisperbook-voice install-piper-fr \
  --store /host/artifacts --archives /host/piper-archives \
  --runtime /host/runtime/libsherpa-onnx-piper.dylib \
  --dependency /host/runtime/libonnxruntime.dylib
```

The installer accepts the two official archive filenames from the descriptor,
verifies their exact bytes and writes host-only `STORE/profiles/piper-fr-v1.json`
with runtime version 1.13.8 and the same pinned `library`/`runtime_files` shape as
the Supertonic host configuration. Provisioning is explicit; synthesis never
downloads models. An archive remains one granted immutable model asset. Voice
extracts to a private temporary directory, allowing only the pinned interior
files and directories, checking every file length/digest, rejecting traversal,
links, duplicates and special entries, and bounding member count and expanded
bytes. A SHA-keyed staged directory is published atomically and verified before
reuse. Idle model release keeps the verified disk cache for later startup.

Piper settings are `sample_rate:44100`, `num_threads` (1–8, default 2), `speed`
(0.5–2.0, default 1.0), `output_resampler:"linear-2x-v1"`, plus the existing
voice binding/regeneration fields and explicit text normalization. Seed, steps
and WPM settings are unsupported. VITS noise scales 0.667/0.8 and length scale
1.0 are pinned private bridge parameters and included in source identity.
A variant marks explicit regeneration; no unsupported RNG control is claimed.

Tom produces native 44.1 kHz audio. Siwis produces native 22.05 kHz; before any
publication, the versioned private 2× linear resampler retains each original
sample at even positions, interpolates adjacent values at odd positions and
repeats the final value to preserve duration. Both publish canonical mono
44.1 kHz PCM16, so mixed-voice exports share one rate. Chunks equal the final
postprocessed WAV exactly. This conversion is not a claim of added bandwidth
or improved perceptual quality. A single serialized Piper engine protects the
legacy phonemizer's global state across voice changes.

The focused real-model test is `actual_piper_reading_profile_roundtrip`, supplied
with `VOICE_PIPER_ARCHIVES`, `VOICE_PIPER_RUNTIME`, `VOICE_PIPER_DEPENDENCY` and
`VOICE_SMOKE_OUTPUT`. It covers both voices, numbers/years/percentages, no announced
chunk, export/pause parity, timing, verified archive staging and reuse
after idle release. Supplying the existing `VOICE_NEURAL_*` environment also
keeps a Supertonic model loaded while both French voices run. These are host
model checks; they do not establish app end-to-end behavior or intelligibility.

## 2026-12-02: 1.5.0, French titles in English text (`enfr-reading-v2`)

The owner heard Supertonic spell "MM." and "M." as letters in a blind listening test of *The Phantom of the Opera*, chapter 1 (rune-whisperbook `docs/research/2026-12-02-elevenreader-listening-test.md`, finding 4). Voice's English reading left French titles as written. Through sherpa-onnx 2.0.1, Whisper heard "MM. Debienne" as "M.M., Debbie Yen" and "M. Faure" as "M4". With v2 it hears "messieurs" and "monsieur".

- **The rule.** `enfr-reading-v2` is v1 plus this rule, for English text only:
  - a French title before a name is read as the French word: MM. → Messieurs, M. → Monsieur, Mme → Madame, Mmes → Mesdames, Mlle → Mademoiselle, Mlles → Mesdemoiselles;
  - the name is a capitalised word of two letters or more, after an optional particle (de, du, des, d', la, le);
  - an initial stays as written: the "M." of "J. M. Barrie", "M. X", "M.A.". So does a title with no name after it.
- **v1 and French are unchanged.** v1 output stays byte-for-byte as before. French text reads the same under both policies.
- **Why a new policy rather than a v1 change.** The policy is recorded as each realised text's `realization_version`, so changing v1 would make one name mean two readings.
- **The name.** An unshipped v2 with dialogue dashes is kept in the tag `archive/voice-reading-v2`. No app build bundled it, so no book is pinned to it.
- **How the app picks it up.** `describe` now lists a v2 entry beside each v1 entry of `supertonic3-v1` and `piper-fr-v1`, at this release and at every prior version. whisperbook-android's `VoiceReadingPolicy` pins v2 for a new book when every operation that lists the book's profile at its adapter version advertises v2. A book that already exists keeps its policy.
- **1.4.0 joins `PRIOR_VERSIONS`.** Books pinned 1.4.0, the app's pin, run unchanged.

Tests: 89 passed, 7 ignored. That is 4 new unit tests (titles read, initials kept, v1 and French unchanged, contiguous maps) and 1 new integration test (describe advertises v2 as the app reads it; prepare reads the titles under v2 and not v1, and refuses v2 at the legacy versions and an unknown policy). `cargo fmt --check` is clean. `cargo clippy --all-targets -- -D warnings` reports the same two errors as main before this change, `trim_silence` unused and a manual `unwrap_or` in `suggest`, and none new.
