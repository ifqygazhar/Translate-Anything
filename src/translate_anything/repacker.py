"""Lossless repacker for structured scripts and fixed-slot binary containers."""

from __future__ import annotations

import gzip
import json
import re
import shutil
import subprocess
import tempfile
from pathlib import Path
from typing import Any

from .codecs import GlyphTableCodec
from .models import OccurrenceRecord, ProjectConfig, TextUnit
from .validator import validate_batches

JSON_PATH_TOKEN_RE = re.compile(r'\."((?:\\.|[^"\\])*)"|\.([A-Za-z_][A-Za-z0-9_]*)|\[(\d+)\]')


def _parse_json_path(path_expr: str) -> list[str | int]:
    if not path_expr.startswith("$"):
        raise ValueError(f"Invalid JSON path expression: {path_expr!r}")
    steps: list[str | int] = []
    for m in JSON_PATH_TOKEN_RE.finditer(path_expr[1:]):
        if m.group(1) is not None:
            steps.append(json.loads(f'"{m.group(1)}"'))
        elif m.group(2) is not None:
            steps.append(m.group(2))
        else:
            steps.append(int(m.group(3)))
    return steps


def _set_json_path(root: Any, path_expr: str, value: str) -> None:
    steps = _parse_json_path(path_expr)
    if not steps:
        raise ValueError("Cannot overwrite root node directly without key steps")
    cur = root
    for step in steps[:-1]:
        cur = cur[step]
    cur[steps[-1]] = value


def _format_po_msgstr(text: str) -> str:
    if "\n" not in text:
        return f"msgstr {json.dumps(text, ensure_ascii=False)}\n"
    parts = text.splitlines(keepends=True)
    lines = ['msgstr ""\n']
    for p in parts:
        lines.append(f"{json.dumps(p, ensure_ascii=False)}\n")
    return "".join(lines)


def _replace_po_msgstr_in_block(raw_block: str, new_msgstr: str) -> str:
    lines = raw_block.splitlines(keepends=True)
    out: list[str] = []
    in_msgstr = False
    replaced = False
    for ln in lines:
        s = ln.strip()
        if s.startswith("msgstr "):
            in_msgstr = True
            if not replaced:
                out.append(_format_po_msgstr(new_msgstr))
                replaced = True
            continue
        if in_msgstr and s.startswith('"') and s.endswith('"'):
            continue
        in_msgstr = False
        out.append(ln)
    if not replaced:
        out.append(_format_po_msgstr(new_msgstr))
    return "".join(out)


def compress_gzip_for_slot(payload: bytes, max_slot_bytes: int) -> bytes:
    """Compress payload into a fixed gzip slot, falling back to `7z -mx=9` and NEVER silently skipping."""
    std_gz = gzip.compress(payload, compresslevel=9, mtime=0)
    if len(std_gz) <= max_slot_bytes:
        return std_gz

    seven_zip = shutil.which("7z") or shutil.which("7za")
    if seven_zip:
        with tempfile.TemporaryDirectory() as tmpdir:
            raw_p = Path(tmpdir) / "slot.bin"
            gz_p = Path(tmpdir) / "slot.bin.gz"
            raw_p.write_bytes(payload)
            subprocess.run(
                [seven_zip, "a", "-tgzip", "-mx=9", "-mpass=15", "-mfb=258", str(gz_p), str(raw_p)],
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            ultra_gz = gz_p.read_bytes()
            if len(ultra_gz) <= max_slot_bytes:
                return ultra_gz
            raise OverflowError(
                f"Compressed gzip size ({len(ultra_gz)}B even with 7z ultra) exceeds slot limit ({max_slot_bytes}B)"
            )

    raise OverflowError(
        f"Compressed gzip size ({len(std_gz)}B) exceeds slot limit ({max_slot_bytes}B) and `7z` is not installed"
    )


def _load_translated_units(proj: Path) -> dict[str, TextUnit]:
    unit_map: dict[str, TextUnit] = {}
    for bpath in sorted((proj / "translated").glob("batch_*.json")):
        for raw in json.loads(bpath.read_text(encoding="utf-8")):
            unit = TextUnit.from_dict(raw)
            unit_map[unit.id] = unit
    return unit_map


def repack_project(
    project_dir: str | Path,
    output_path: str | Path | None = None,
    force: bool = False,
    external_repack_cmd: str | None = None,
) -> dict[str, Any]:
    """Rebuild localized files/binaries from `translated/batch_*.json` with strict pre-flight validation."""
    proj = Path(project_dir).resolve()
    cfg_path = proj / "translate_anything.json"
    if not cfg_path.exists():
        raise FileNotFoundError(f"Missing translate_anything.json in {proj}")

    if not force:
        val_report = validate_batches(proj, strict=True)
        if not val_report["passed"]:
            sample_err = val_report["issues"][0] if val_report["issues"] else {}
            raise ValueError(
                f"Pre-repack strict validation failed with {val_report['error_count']} error(s). "
                f"First error: {sample_err}. Fix errors or pass force=True."
            )

    config = ProjectConfig.from_dict(json.loads(cfg_path.read_text(encoding="utf-8")))
    glyph_path = (proj / config.glyph_table_path).resolve() if config.glyph_table_path else None
    codec = GlyphTableCodec(encoding=config.encoding, table_path=glyph_path)

    extracted_dir = proj / "extracted"
    manifest = json.loads((extracted_dir / "sources_manifest.json").read_text(encoding="utf-8"))
    raw_occurrences = json.loads((extracted_dir / "occurrences.json").read_text(encoding="utf-8"))
    occurrences = [OccurrenceRecord(**o) for o in raw_occurrences]
    unit_map = _load_translated_units(proj)

    occ_by_file: dict[str, list[OccurrenceRecord]] = {}
    for occ in occurrences:
        occ_by_file.setdefault(occ.file, []).append(occ)

    input_is_dir: bool = manifest["input_is_dir"]
    sources: list[dict[str, Any]] = manifest["sources"]

    if output_path is not None:
        out_root = Path(output_path).resolve()
    else:
        out_root = (proj / "repacked").resolve()

    rebuilt_files = 0
    patched_occurrences = 0

    for src_meta in sources:
        rel_file = src_meta["rel_file"]
        src_abs = Path(src_meta["source_abs"])
        fmt = src_meta["format"]
        file_occs = occ_by_file.get(rel_file, [])

        if input_is_dir or len(sources) > 1 or (out_root.exists() and out_root.is_dir()):
            dest_file = out_root / rel_file
        else:
            dest_file = out_root
        dest_file.parent.mkdir(parents=True, exist_ok=True)

        if fmt == "passthrough":
            shutil.copy2(src_abs, dest_file)
            rebuilt_files += 1
            continue

        if fmt == "json":
            data = json.loads(src_abs.read_text(encoding="utf-8"))
            for occ in file_occs:
                unit = unit_map.get(occ.unit_id)
                if unit and unit.translated_text:
                    _set_json_path(data, occ.key, unit.translated_text)
                    patched_occurrences += 1
            dest_file.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

        elif fmt == "po":
            ast_path = extracted_dir / "ast" / f"{rel_file}.ast.json"
            blocks = json.loads(ast_path.read_text(encoding="utf-8"))
            key_to_text = {
                occ.key: unit_map[occ.unit_id].translated_text
                for occ in file_occs
                if occ.unit_id in unit_map and unit_map[occ.unit_id].translated_text
            }
            out_chunks: list[str] = []
            for blk in blocks:
                if blk["type"] == "entry" and blk["key"] in key_to_text:
                    out_chunks.append(_replace_po_msgstr_in_block(blk["raw"], key_to_text[blk["key"]]))
                    patched_occurrences += 1
                else:
                    out_chunks.append(blk["raw"])
            dest_file.write_text("".join(out_chunks), encoding="utf-8")

        elif fmt == "srt":
            ast_path = extracted_dir / "ast" / f"{rel_file}.ast.json"
            cues = json.loads(ast_path.read_text(encoding="utf-8"))
            key_to_text = {
                occ.key: unit_map[occ.unit_id].translated_text
                for occ in file_occs
                if occ.unit_id in unit_map and unit_map[occ.unit_id].translated_text
            }
            out_chunks = []
            for cue in cues:
                if cue["type"] == "cue":
                    body = key_to_text.get(cue["key"], cue["text"])
                    if cue["key"] in key_to_text:
                        patched_occurrences += 1
                    out_chunks.append(f"{cue['index_line']}\n{cue['time_line']}\n{body}")
                else:
                    out_chunks.append(cue["raw"])
            dest_file.write_text("".join(out_chunks), encoding="utf-8")

        elif fmt == "rpy":
            ast_path = extracted_dir / "ast" / f"{rel_file}.ast.json"
            records = json.loads(ast_path.read_text(encoding="utf-8"))
            key_to_text = {
                occ.key: unit_map[occ.unit_id].translated_text
                for occ in file_occs
                if occ.unit_id in unit_map and unit_map[occ.unit_id].translated_text
            }
            out_chunks = []
            for rec in records:
                if rec["type"] == "dialogue" and rec["key"] in key_to_text:
                    spk = f"{rec['speaker']} " if rec["speaker"] else ""
                    quoted = json.dumps(key_to_text[rec["key"]], ensure_ascii=False)
                    out_chunks.append(f"{rec['indent']}{spk}{quoted}{rec['tail']}{rec['eol']}")
                    patched_occurrences += 1
                else:
                    out_chunks.append(rec["raw"])
            dest_file.write_text("".join(out_chunks), encoding="utf-8")

        elif fmt == "msg":
            ast_path = extracted_dir / "ast" / f"{rel_file}.ast.json"
            msg_ast = json.loads(ast_path.read_text(encoding="utf-8"))
            key_to_text = {
                occ.key: unit_map[occ.unit_id].translated_text
                for occ in file_occs
                if occ.unit_id in unit_map and unit_map[occ.unit_id].translated_text
            }
            out_chunks = []
            for seg in msg_ast["segments"]:
                if seg["type"] == "msg":
                    body = key_to_text.get(seg["key"], seg["body"])
                    if seg["key"] in key_to_text:
                        patched_occurrences += 1
                    out_chunks.append(f"{seg['header']}{body}{seg['footer']}")
                else:
                    out_chunks.append(seg["raw"])
            dest_file.write_text("".join(out_chunks), encoding="utf-8")

        elif fmt == "binary_fixed":
            buf = bytearray(src_abs.read_bytes())
            for occ in file_occs:
                unit = unit_map.get(occ.unit_id)
                if not unit or not unit.translated_text:
                    continue
                assert occ.offset is not None and occ.raw_len is not None
                encoded = codec.encode(unit.translated_text)
                if len(encoded) > occ.raw_len:
                    raise OverflowError(
                        f"Binary slot overflow in {rel_file} [{occ.key}] at 0x{occ.offset:X}: "
                        f"{len(encoded)}B > {occ.raw_len}B"
                    )
                pad_unit = bytes.fromhex(occ.pad_byte_hex)
                rem = occ.raw_len - len(encoded)
                if rem % len(pad_unit) != 0:
                    padding = (pad_unit * ((rem // len(pad_unit)) + 1))[:rem]
                else:
                    padding = pad_unit * (rem // len(pad_unit))
                buf[occ.offset : occ.offset + occ.raw_len] = encoded + padding
                patched_occurrences += 1
            dest_file.write_bytes(bytes(buf))

        rebuilt_files += 1

    ext_cmd_result: dict[str, Any] | None = None
    if external_repack_cmd:
        proc = subprocess.run(
            external_repack_cmd,
            shell=True,
            cwd=str(proj),
            capture_output=True,
            text=True,
        )
        ext_cmd_result = {
            "command": external_repack_cmd,
            "returncode": proc.returncode,
            "stdout_tail": proc.stdout[-2000:],
            "stderr_tail": proc.stderr[-2000:],
        }
        if proc.returncode != 0:
            raise RuntimeError(f"External repack command failed (exit {proc.returncode}): {proc.stderr[-500:]}")

    return {
        "project_dir": str(proj),
        "output_path": str(out_root),
        "rebuilt_files": rebuilt_files,
        "patched_occurrences": patched_occurrences,
        "external_repack": ext_cmd_result,
    }
