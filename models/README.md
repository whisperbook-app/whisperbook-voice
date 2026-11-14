# Supertonic 3 pack provenance

`supertonic3-int8-2026-05-11.json` is a release descriptor: fixed role/filename
mapping and exact full ArtifactRefs for seven runtime inputs. It is not itself
a portable input artifact. All seven inputs use `application/octet-stream`,
including `tts.json`, because those are exact upstream bytes rather than a
Whisperbook JSON envelope. The installer and adapter reject substituted assets.

The INT8 export is published as
[sherpa-onnx-supertonic-3-tts-int8-2026-05-11.tar.bz2](https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/sherpa-onnx-supertonic-3-tts-int8-2026-05-11.tar.bz2).
Extract it into a host model directory and invoke the explicit installer from
the repository README. Known individual hashes and byte lengths are pinned in
the descriptor and verified before publication. This repository contains no
weights or downloaded runtime binaries.

The original weights are licensed under OpenRAIL-M. The exact notice is
preserved as `SUPERTONIC3-WEIGHTS-LICENSE` (SHA256
`0d944a9110fed9a9602d60e0423a272903e7bd21ab060490774efc77c2275e9f`), obtained from
the [archived upstream model at revision aafc6e32416a594460b32413efc49d7fe4ce6d46](https://huggingface.co/supertone-oss-archive/supertonic-3/blob/aafc6e32416a594460b32413efc49d7fe4ce6d46/LICENSE).
The export's accompanying MIT code notice does not replace the weight license.
The adapter records that distinction; no permissive-weight claim is made.

The native runtime is [sherpa-onnx v2.0.1](https://github.com/k2-fsa/sherpa-onnx/releases/tag/v2.0.1),
source commit `af2d8d81dbfa61c4cea4c568da78f3982edca005`. The vendored public C
header in `native/` has SHA256
`5698f38ba09ad2bdf085c56a6cbbd7741acf15e25f4ce5c7097b9702cadf437f`;
its Apache-2.0 notice is in `native/SHERPA-ONNX-LICENSE`. The C shim only builds
configuration structs against that header and passes them to runtime symbols
loaded by the private Rust adapter. Runtime binaries are pinned by the fetch
script and again by exact installed-file hashes in host configuration.
