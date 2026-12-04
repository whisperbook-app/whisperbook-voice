#!/usr/bin/env python3
"""Validate whisperbook-voice v2.0 CLI outputs against Contracts v2.0 JSON Schemas."""
import hashlib
import json
import pathlib
import subprocess
import sys
import tempfile

from jsonschema import Draft202012Validator
from referencing import Registry, Resource


def load_registry(contracts_dir: pathlib.Path) -> Registry:
    reg = Registry()
    for p in sorted((contracts_dir / "schemas").rglob("*.json")):
        schema = json.loads(p.read_text(encoding="utf-8"))
        reg = reg.with_resource(schema["$id"], Resource.from_contents(schema))
    return reg


def validate(reg: Registry, contracts_dir: pathlib.Path, rel_schema: str, instance: dict) -> None:
    schema = json.loads((contracts_dir / "schemas" / rel_schema).read_text(encoding="utf-8"))
    validator = Draft202012Validator(schema, registry=reg)
    errors = sorted(validator.iter_errors(instance), key=lambda e: list(e.path))
    if errors:
        msgs = "\n".join(f"  {list(e.path)}: {e.message}" for e in errors)
        raise AssertionError(f"Schema {rel_schema} failed:\n{msgs}")


def run_cli(binary: pathlib.Path, args: list[str], stdin_data: str | None = None, expect_ok: bool = True) -> str:
    proc = subprocess.run(
        [str(binary), *args],
        input=stdin_data,
        text=True,
        capture_output=True,
        check=False,
    )
    if expect_ok and proc.returncode != 0:
        raise AssertionError(f"CLI {args} exited {proc.returncode}:\nstdout={proc.stdout}\nstderr={proc.stderr}")
    return proc.stdout


def canonical_put(store: pathlib.Path, schema_id: str, obj: dict) -> dict:
    raw = json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    return put_bytes(store, schema_id, "application/json", raw)


def put_bytes(store: pathlib.Path, schema_id: str, media_type: str, raw: bytes) -> dict:
    digest = hashlib.sha256(raw).hexdigest()
    objs = store / "objects"
    objs.mkdir(parents=True, exist_ok=True)
    (objs / digest).write_bytes(raw)
    return {
        "schema_id": schema_id,
        "schema_version": 2,
        "sha256": digest,
        "media_type": media_type,
        "byte_length": len(raw),
    }


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: validate_contracts.py <whisperbook-contracts-dir>", file=sys.stderr)
        return 2
    contracts = pathlib.Path(sys.argv[1]).resolve()
    repo = pathlib.Path(__file__).resolve().parent.parent
    binary = repo / "target" / "release" / "whisperbook-voice"
    if not binary.exists():
        binary = repo / "target" / "debug" / "whisperbook-voice"
    if not binary.exists():
        raise AssertionError(f"whisperbook-voice binary not found under {repo / 'target'}")

    reg = load_registry(contracts)

    # 1. Validate describe()
    caps = json.loads(run_cli(binary, ["describe"]))
    validate(reg, contracts, "capabilities.schema.json", caps)
    assert caps["wire_version"] == "2.0.0"
    assert caps["adapter_version"] == "2.0.0"
    op_ids = {o["operation_id"] for o in caps["operations"]}
    assert op_ids == {
        "voice.suggest",
        "voice.prepare",
        "voice.synthesize",
        "voice.timing",
        "voice.render",
        "voice.preview",
        "voice.export",
    }, op_ids

    with tempfile.TemporaryDirectory() as tmp:
        store = pathlib.Path(tmp)
        grants: list[dict] = []

        def add_json(schema_id: str, obj: dict, rel_schema: str | None = None) -> dict:
            if rel_schema:
                validate(reg, contracts, rel_schema, obj)
            ref = canonical_put(store, schema_id, obj)
            grants.append(ref)
            return ref

        src_ref = put_bytes(store, "whisperbook.source_snapshot", "text/plain", b"hello")
        grants.append(src_ref)
        raw_book_ref = add_json(
            "whisperbook.raw_book",
            {
                "schema_id": "whisperbook.raw_book",
                "schema_version": 2,
                "source_snapshot": src_ref,
                "source_format": "txt",
                "chapters": [],
                "blocks": [],
                "coverage": {"status": "complete"},
            },
        )

        t0 = "Wait for what? MM. Debienne paid $25 in 1984."
        t1 = "Bonjour, dit Élodie."
        rb_ref = add_json(
            "whisperbook.reading_book",
            {
                "schema_id": "whisperbook.reading_book",
                "schema_version": 2,
                "raw_book": raw_book_ref,
                "title": "Demo Book",
                "author": "Test Author",
                "language": "en",
                "chapters": [
                    {"chapter_id": "ch-1", "title": "Chapter 1", "block_ids": ["b-0", "b-1"]},
                ],
                "blocks": [
                    {
                        "block_id": "b-0",
                        "text": t0,
                        "role": "narration",
                        "source_ranges": [{"start": 0, "end": len(t0.encode("utf-8"))}],
                    },
                    {
                        "block_id": "b-1",
                        "text": t1,
                        "role": "dialogue",
                        "language": "fr",
                        "source_ranges": [{"start": 0, "end": len(t1.encode("utf-8"))}],
                    },
                ],
                "coverage": {"status": "complete"},
                "source_map": [],
            },
            "artifacts/reading_book.schema.json",
        )
        slice_ref = add_json(
            "whisperbook.chapter_slice",
            {
                "schema_id": "whisperbook.chapter_slice",
                "schema_version": 2,
                "chapter_id": "ch-1",
                "title": "Chapter 1",
                "language": "en",
                "extent": "chapter",
                "blocks": [
                    {"block_id": "b-0", "text": t0, "role": "narration"},
                    {"block_id": "b-1", "text": t1, "role": "dialogue", "language": "fr"},
                ],
            },
            "artifacts/chapter_slice.schema.json",
        )
        seg_ref = add_json(
            "whisperbook.segmentation",
            {
                "schema_id": "whisperbook.segmentation",
                "schema_version": 2,
                "chapter_slice": slice_ref,
                "chapter_id": "ch-1",
                "spans": [],
            },
            "artifacts/segmentation.schema.json",
        )
        cast_ref = add_json(
            "whisperbook.cast_candidates",
            {
                "schema_id": "whisperbook.cast_candidates",
                "schema_version": 2,
                "mention_sets": [],
                "base_cast": None,
                "storyteller_gender": "female",
                "candidates": [
                    {"candidate_id": "elodie", "labels": ["Élodie"], "evidence": [], "gender": "female"},
                ],
            },
            "artifacts/cast_candidates.schema.json",
        )
        attr_ref = add_json(
            "whisperbook.attribution",
            {
                "schema_id": "whisperbook.attribution",
                "schema_version": 2,
                "chapter_slice": slice_ref,
                "segmentation": seg_ref,
                "cast_candidates": cast_ref,
                "chapter_id": "ch-1",
                "decisions": [],
            },
            "artifacts/attribution.schema.json",
        )
        lib_ref = add_json(
            "whisperbook.voice_library",
            {
                "schema_id": "whisperbook.voice_library",
                "schema_version": 2,
                "voices": [
                    {
                        "voice_id": "v-en-f",
                        "engine_id": "diagnostic",
                        "preset_id": "0",
                        "language": "en",
                        "license": "MIT",
                        "model_assets": [],
                        "gender": "female",
                    },
                    {
                        "voice_id": "v-fr-f",
                        "engine_id": "diagnostic",
                        "preset_id": "1",
                        "language": "fr",
                        "license": "MIT",
                        "model_assets": [],
                        "gender": "female",
                    },
                ],
            },
            "artifacts/voice_library.schema.json",
        )
        pron_ref = add_json(
            "whisperbook.pronunciation_intents",
            {
                "schema_id": "whisperbook.pronunciation_intents",
                "schema_version": 2,
                "entries": [
                    {
                        "intent_id": "p1",
                        "written": "Élodie",
                        "spoken": "Ay-lo-dee",
                        "language": "fr",
                        "scope": "book",
                    }
                ],
            },
            "artifacts/pronunciation_intents.schema.json",
        )

        def call_op(op_id: str, payload: dict, op_schema: str, extra_settings: dict | None = None) -> list[dict]:
            validate(reg, contracts, op_schema, payload)
            inv = {
                "execution_id": f"exec-{op_id}",
                "attempt_id": "attempt-1",
                "request": {
                    "operation_id": op_id,
                    "operation_version": 2,
                    "payload": payload,
                    "input_artifacts": grants,
                    "required_features": ["diagnostic.audio"],
                    "execution_profile": {
                        "profile_id": "diagnostic-v2",
                        "adapter_id": "whisperbook-voice",
                        "adapter_version": "2.0.0",
                        "model_assets": [],
                        "semantic_settings": extra_settings or {},
                        "runtime_hints": {"num_threads": 2, "accelerator": "cpu"},
                    },
                },
            }
            validate(reg, contracts, "invocation.schema.json", inv)
            out = run_cli(binary, ["execute", "--store", str(store)], json.dumps(inv))
            events = [json.loads(line) for line in out.strip().splitlines()]
            assert len(events) >= 2
            for ev in events:
                validate(reg, contracts, "event.schema.json", ev)
            term = events[-1]
            assert term["type"] == "completed", term
            validate(reg, contracts, "result.schema.json", term["result"])
            refs = term["result"]["output_refs"]
            for ref in refs:
                grants.append(ref)
                if ref["media_type"] == "application/json":
                    short = ref["schema_id"].split(".")[1]
                    obj = json.loads((store / "objects" / ref["sha256"]).read_text(encoding="utf-8"))
                    validate(reg, contracts, f"artifacts/{short}.schema.json", obj)
            return refs

        # 2. voice.suggest
        assign_refs = call_op(
            "voice.suggest",
            {"cast_candidates": cast_ref, "voice_library": lib_ref},
            "operations/voice.suggest.schema.json",
        )
        assign_ref = assign_refs[0]

        script_ref = add_json(
            "whisperbook.script",
            {
                "schema_id": "whisperbook.script",
                "schema_version": 2,
                "reading_book": rb_ref,
                "segmentation": seg_ref,
                "attribution": attr_ref,
                "voice_assignment": assign_ref,
                "pronunciations": pron_ref,
                "chapter_id": "ch-1",
                "utterances": [
                    {
                        "utterance_id": "u-0",
                        "block_id": "b-0",
                        "range": {"start": 0, "end": len(t0.encode("utf-8"))},
                        "text": t0,
                        "speaker_kind": "narrator",
                        "voice_id": "v-en-f",
                        "pause_after_ms": 200,
                        "language": "en",
                    },
                    {
                        "utterance_id": "u-1",
                        "block_id": "b-1",
                        "range": {"start": 0, "end": len(t1.encode("utf-8"))},
                        "text": t1,
                        "speaker_kind": "candidate",
                        "candidate_id": "elodie",
                        "voice_id": "v-fr-f",
                        "pause_after_ms": 150,
                        "language": "en",
                        "read_as": "fr",
                    },
                ],
            },
            "artifacts/script.schema.json",
        )

        # 3. voice.prepare -> voice.synthesize -> voice.timing on u-0
        prep_refs = call_op(
            "voice.prepare",
            {"script": script_ref, "utterance_id": "u-0"},
            "operations/voice.prepare.schema.json",
        )
        synth_refs = call_op(
            "voice.synthesize",
            {"render_request": prep_refs[0]},
            "operations/voice.synthesize.schema.json",
        )
        tim_refs = call_op(
            "voice.timing",
            {"take": synth_refs[0], "render_request": prep_refs[0]},
            "operations/voice.timing.schema.json",
        )

        # 4. voice.render (composite + mastering + inline timing) on u-1
        render_refs = call_op(
            "voice.render",
            {
                "script": script_ref,
                "utterance_id": "u-1",
                "return_timing": True,
                "mastering": {"target_lufs": -16.0, "trim_ms": 20, "fade_ms": 5},
            },
            "operations/voice.render.schema.json",
            {"timing_granularity": "word"},
        )
        take1 = next(r for r in render_refs if r["schema_id"] == "whisperbook.take")
        tim1 = next(r for r in render_refs if r["schema_id"] == "whisperbook.timing")

        # 5. voice.preview
        call_op(
            "voice.preview",
            {
                "voice_library": lib_ref,
                "voice_id": "v-en-f",
                "text": "Sample voice audition.",
                "language": "en",
                "speed": 1.25,
                "format": "opus",
            },
            "operations/voice.preview.schema.json",
        )

        # 6. voice.export in m4b, opus, and wav
        for fmt in ("m4b", "opus", "wav"):
            call_op(
                "voice.export",
                {
                    "scripts": [script_ref],
                    "takes": [synth_refs[0], take1],
                    "timings": [tim_refs[0], tim1],
                    "format": fmt,
                    "metadata": {"title": "Demo Book", "author": "Test Author"},
                },
                "operations/voice.export.schema.json",
            )

    print("whisperbook-voice Contracts v2.0 validation PASSED")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
