<img src="docs/assets/repository-icon.png" width="112" height="112" alt="" align="right">

# Whisperbook Voice

Voice turns a planned Whisperbook script into speech, utterance timings and WAV output. Hosts select voices and provide the pinned runtime and model assets. The processor exposes its operations as a Rust library, CLI and C ABI.

## From character voices to exported audio

![Voice workflow from voice suggestions and a narration script through prepare, synthesize, and timing operations to an ordered WAV.](docs/assets/workflow.webp)

<details>
<summary>Workflow in text</summary>

1. **Suggest voices.** Read cast candidates and the host’s voice library.
2. **Plan the script.** Conductor applies accepted voice choices.
3. **Prepare an utterance.** Build a render request for the chosen engine.
4. **Synthesize a take.** Render PCM using host-provisioned assets.
5. **Derive timing.** Describe the utterance’s audio bounds.
6. **Export a WAV.** Assemble the ordered takes and manifest.

</details>

Engine profiles include Supertonic 3, French Piper, macOS `say`, external native engines and host-side Android TTS. The diagnostic profile generates a test tone. This is release 1.5.0. It adds the reading policy `enfr-reading-v2`, which reads French titles in English text, and still runs profiles pinned 1.4.0, the version the Android app pins. Earlier work on block languages, per-utterance language and `read_as` that never shipped is kept as the tag [archive/voice-reading-v2](https://github.com/whisperbook-app/whisperbook-voice/tree/archive/voice-reading-v2).

## Build and test

```sh
cargo build --locked
cargo test --locked
target/debug/whisperbook-voice describe
target/debug/whisperbook-voice execute --store /host/artifacts < invocation.json
```

See the [C header](include/whisperbook_voice.h) for native integration, [model manifests](models/) for pins and pack provenance, and the [journal](docs/journal.md) for installation and real-model checks. The host provisions models explicitly before synthesis.

## Licences

Voice is part of the experimental Whisperbook project, built with help from Claude Code and Codex. Source is [MIT licensed](LICENSE). Supertonic 3 weights use OpenRAIL-M. Piper's Siwis voice is CC BY 4.0, Tom is AGPL-3.0, and the French runtime includes eSpeak-ng (GPL-3.0-or-later). See [models](models/) and [native notices](native/) for the pins and third-party terms.
