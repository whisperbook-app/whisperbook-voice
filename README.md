# whisperbook-voice

Rust Voice processor (version 1.3.0) that implements the five Whisperbook v1 Voice operations through a library, a CLI and a C ABI.

```mermaid
flowchart LR
    host["Host app"] -->|"one JSON invocation (stdin)"| cli["CLI execute / C ABI wb_voice_call"]
    cli --> ops["Voice operation"]
    ops <-->|"granted ArtifactRefs only"| store[("STORE/objects/SHA256")]
    ops --> eng["Engine profile"]
    cli -->|"NDJSON events (stdout)"| host
```

```mermaid
flowchart LR
    s["voice.suggest"] --> p["voice.prepare"] --> y["voice.synthesize"] --> t["voice.timing"] --> x["voice.export"]
    p -.->|"RenderRequest + RealizedTextMap"| y
    y -.->|"PCM chunks + TakeManifest (WAV)"| t
    x -.->|"ordered takes + script pauses"| wav["WAV + manifest"]
```

| Operation | Payload | Output |
| --- | --- | --- |
| `voice.suggest` | `{cast_candidates,voice_library}` | Stable voice rotation; first library voice reserved for narrator |
| `voice.prepare` | `{script,utterance_id}` | RenderRequest and intended RealizedTextMap |
| `voice.synthesize` | `{render_request}` | Committed PCM chunks, TakeManifest with WAV |
| `voice.timing` | `{take,render_request}` | Utterance bounds; for a passage of several sentences, estimated per-sentence bounds (`sentence-share-estimate`, confidence 0) |
| `voice.export` | `{script,takes,timings,format:"wav"}` | Ordered WAV and manifest |

| Engine profile | `engine_id` | Runtime |
| --- | --- | --- |
| `supertonic3-v1` | `supertonic3` | sherpa-onnx 2.0.1, INT8, ten presets, EN/FR, 44.1 kHz |
| `piper-fr-v1` | `piper-vits` | sherpa-onnx 1.13.8, FR voices `siwis` and `tom` |
| `system-say-v1` | `system-say` | macOS `/usr/bin/say` |
| `external-native-v1` | `external-native` | Host-registered native model process |
| `android-system-tts-v1` | `android-system-tts` | Prepare and timing in Rust; Android host synthesizes |
| `diagnostic-v1` | `diagnostic` | 250 ms test tone, never speech |

## Build and test

```sh
cargo build --locked
cargo test --locked
cargo clippy --all-targets -- -D warnings
target/debug/whisperbook-voice describe
target/debug/whisperbook-voice execute --store /host/artifacts < invocation.json
```

Models and runtimes are provisioned explicitly by the host; synthesis never downloads anything. Install steps for the neural packs (`install-supertonic3`, `install-piper-fr`), the real-model tests (`--ignored`) and the contracts conformance runner are in the journal.

## Docs

- [models/README.md](models/README.md): Supertonic pack provenance
- [models/piper-fr-siwis-tom-v1.json](models/piper-fr-siwis-tom-v1.json) and [native/piper-sources.json](native/piper-sources.json): Piper pins and notices
- [include/whisperbook_voice.h](include/whisperbook_voice.h): C ABI

MIT licensed (see [LICENSE](LICENSE)); model and runtime notices are in `models/` and `native/`.

History and detailed notes: [docs/journal.md](docs/journal.md)
