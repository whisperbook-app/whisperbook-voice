#!/usr/bin/env python3
"""Explicit, hash-pinned host provisioning; not called by inference."""
import argparse
import hashlib
import pathlib
import urllib.request

RELEASE = "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.1/"
RUNTIMES = {
    "mac-arm64": (
        "sherpa-onnx-v2.0.1-osx-arm64-shared-lib.tar.bz2",
        "e2d57ad9c83803d6c48f259caa66e44879bd4c4724c61f0d51a277b411bffb1d",
    ),
    "android-arm64": (
        "sherpa-onnx-v2.0.1-android.tar.bz2",
        "39003753ec293425ed56723ea9b972b98841a490af3311670c3060548d654330",
    ),
}


def file_sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", choices=RUNTIMES, required=True)
    parser.add_argument("--output", type=pathlib.Path, required=True)
    args = parser.parse_args()
    name, expected = RUNTIMES[args.platform]
    args.output.mkdir(parents=True, exist_ok=True)
    destination = args.output / name
    if not destination.exists():
        temporary = destination.with_suffix(destination.suffix + ".part")
        urllib.request.urlretrieve(RELEASE + name, temporary)
        if file_sha256(temporary) != expected:
            temporary.unlink(missing_ok=True)
            raise SystemExit("Downloaded runtime digest mismatch")
        temporary.replace(destination)
    digest = file_sha256(destination)
    if digest != expected:
        raise SystemExit("Existing runtime digest mismatch; no archive extracted")
    print(f"{digest}  {destination}")


if __name__ == "__main__":
    main()
