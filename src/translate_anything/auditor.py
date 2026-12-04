"""Post-build binary & output auditor + gap batch extractor/merger."""

from __future__ import annotations

import gzip
import json
import re
import struct
import zipfile
from pathlib import Path
from typing import Any

from .codecs import GlyphTableCodec
from .extractor import split_subruns
from .models import AuditReport, ProjectConfig, TextUnit
from .recon import SKIP_DIRS, _find_embedded_gzip_streams, _probe_iso9660
from .validator import detect_source_language_leak, validate_unit

BINARY_HUECO_RE = re.compile(r"[A-Za-z0-9!?.,'\"] {6,}[A-Za-z0-9!?.,'\"]")


def _verify_elf_bounds(path: Path) -> tuple[bool, dict[str, Any]]:
    data = path.read_bytes()
    if len(data) < 52 or not data.startswith(b"\x7fELF"):
        return False, {"error": "Invalid ELF magic or truncated header"}
    is_32 = data[4] == 1
    endian = "<" if data[5] == 1 else ">"
    if is_32:
        e_phoff = struct.unpack_from(f"{endian}I", data, 28)[0]
        e_phentsize = struct.unpack_from(f"{endian}H", data, 42)[0]
        e_phnum = struct.unpack_from(f"{endian}H", data, 44)[0]
        for i in range(e_phnum):
            off = e_phoff + i * e_phentsize
            if off + 20 > len(data):
                return False, {"error": f"Program header {i} truncated"}
            p_offset, _, _, p_filesz = struct.unpack_from(f"{endian}IIII", data, off + 4)
            if p_offset + p_filesz > len(data):
                return False, {"error": f"PH[{i}] (0x{p_offset:X}+0x{p_filesz:X}) exceeds file size {len(data)}"}
    return True, {"file_size": len(data), "elf_valid": True}


def _verify_iso_deep(path: Path, iso_info: dict[str, Any]) -> tuple[bool, dict[str, Any]]:
    ok = bool(iso_info.get("size_matches_pvd"))
    details = {
        "pvd_sectors": iso_info["pvd_sectors"],
        "expected_bytes": iso_info["expected_bytes"],
        "actual_bytes": iso_info["actual_bytes"],
        "size_matches_pvd": ok,
        "game_id": iso_info.get("game_id"),
    }
    try:
        import pycdlib  # type: ignore[import-not-found]

        iso = pycdlib.PyCdlib()
        iso.open(str(path))
        root_children = [c.file_identifier().decode("ascii", errors="ignore") for c in iso.list_children(iso_path="/")]
        iso.close()
        details["pycdlib_verified"] = True
        details["root_entries"] = root_children
    except ImportError:
        details["pycdlib_verified"] = "skipped_not_installed"
    except Exception as exc:
        ok = False
        details["pycdlib_error"] = str(exc)
    return ok, details


def _collect_distinctive_uninjected_probes(
    proj: Path,
    config: ProjectConfig,
    codec: GlyphTableCodec,
    max_probes: int = 250,
) -> list[tuple[str, str, bytes]]:
    """Build `(unit_id, plain_src, encoded_bytes)` probes to catch silently skipped files in built binaries."""
    probes: list[tuple[str, str, bytes]] = []
    tdir = proj / "translated"
    if not tdir.exists():
        return probes

    for bpath in sorted(tdir.glob("batch_*.json")):
        for raw in json.loads(bpath.read_text(encoding="utf-8")):
            unit = TextUnit.from_dict(raw)
            if not unit.translated_text or unit.translated_text.strip() == unit.source_text.strip():
                continue
            src_plain = "".join(seg for is_tok, seg in split_subruns(unit.source_text, config.token_regex) if not is_tok).strip()
            dst_plain = "".join(
                seg for is_tok, seg in split_subruns(unit.translated_text, config.token_regex) if not is_tok
            ).strip()
            # Pick distinctive multi-word lines that changed completely in translation
            if len(src_plain) >= 16 and "\n" not in src_plain and src_plain not in dst_plain:
                try:
                    enc = codec.encode(src_plain)
                except Exception:
                    continue
                if len(enc) >= 12:
                    probes.append((unit.id, src_plain, enc))
                    if len(probes) >= max_probes:
                        return probes
    return probes


def _scan_text_surface(
    label: str,
    text: str,
    config: ProjectConfig,
    leak_samples: list[dict[str, Any]],
) -> tuple[int, int]:
    """Return `(hueco_count, leak_count)` for a decoded text surface."""
    huecos = len(BINARY_HUECO_RE.findall(text))
    leaks = 0
    for line_no, ln in enumerate(text.splitlines(), start=1):
        clean_ln = "".join(seg for is_tok, seg in split_subruns(ln, config.token_regex) if not is_tok).strip()
        if not clean_ln:
            continue
        leak_reason = detect_source_language_leak(clean_ln, config.source_lang, config.target_lang)
        if leak_reason:
            leaks += 1
            if len(leak_samples) < 25:
                leak_samples.append(
                    {
                        "file": label,
                        "location": f"line {line_no}",
                        "reason": leak_reason,
                        "snippet": clean_ln[:120],
                    }
                )
    return huecos, leaks


def audit_output(project_dir: str | Path, target_path: str | Path | None = None) -> AuditReport:
    """Audit repacked output directory/binary/ISO directly for structural integrity, blank gaps, and source leaks."""
    proj = Path(project_dir).resolve()
    cfg_path = proj / "translate_anything.json"
    if not cfg_path.exists():
        raise FileNotFoundError(f"Missing translate_anything.json in {proj}")

    config = ProjectConfig.from_dict(json.loads(cfg_path.read_text(encoding="utf-8")))
    glyph_path = (proj / config.glyph_table_path).resolve() if config.glyph_table_path else None
    codec = GlyphTableCodec(encoding=config.encoding, table_path=glyph_path)

    target = Path(target_path).resolve() if target_path is not None else (proj / "repacked").resolve()
    if not target.exists():
        raise FileNotFoundError(f"Audit target does not exist: {target}")

    probes = _collect_distinctive_uninjected_probes(proj, config, codec)
    leak_samples: list[dict[str, Any]] = []
    total_huecos = 0
    total_leaks = 0
    checked_files = 0
    integrity_ok = True
    integrity_details: dict[str, Any] = {}
    container_type = "directory" if target.is_dir() else "file"

    if target.is_file():
        size = target.stat().st_size
        iso_info = _probe_iso9660(target, size)
        if iso_info is not None:
            container_type = iso_info["format"]
            integrity_ok, integrity_details = _verify_iso_deep(target, iso_info)
            checked_files = 1
            # Scan ISO in 4 MB chunks for uninjected translated strings
            if probes:
                with target.open("rb") as f:
                    overlap = b""
                    offset = 0
                    while True:
                        chunk = f.read(4 * 1024 * 1024)
                        if not chunk:
                            break
                        window = overlap + chunk
                        for uid, src_plain, enc_bytes in probes:
                            pos = window.find(enc_bytes)
                            if pos != -1:
                                total_leaks += 1
                                if len(leak_samples) < 25:
                                    leak_samples.append(
                                        {
                                            "file": target.name,
                                            "location": f"0x{offset - len(overlap) + pos:X}",
                                            "reason": f"Uninjected source text from {uid} still present in ISO",
                                            "snippet": src_plain[:120],
                                        }
                                    )
                        overlap = chunk[-512:]
                        offset += len(chunk)
            passed = integrity_ok and total_huecos == 0 and total_leaks == 0
            return AuditReport(
                target_path=str(target),
                container_type=container_type,
                integrity_ok=integrity_ok,
                integrity_details=integrity_details,
                mid_text_blank_gaps=total_huecos,
                source_leak_count=total_leaks,
                source_leak_samples=leak_samples,
                checked_files=checked_files,
                passed=passed,
            )

    files_to_check = [target] if target.is_file() else [
        p for p in sorted(target.rglob("*")) if p.is_file() and not any(part in SKIP_DIRS for part in p.parts)
    ]

    for fpath in files_to_check:
        checked_files += 1
        rel_name = fpath.name if target.is_file() else str(fpath.relative_to(target))
        ext = fpath.suffix.lower()
        raw_bytes = fpath.read_bytes()

        if raw_bytes.startswith(b"\x7fELF"):
            if target.is_file():
                container_type = "elf_binary"
            elf_ok, elf_det = _verify_elf_bounds(fpath)
            if not elf_ok:
                integrity_ok = False
                integrity_details[rel_name] = elf_det
        elif raw_bytes.startswith(b"PK\x03\x04"):
            if target.is_file():
                container_type = "zip_container"
            try:
                with zipfile.ZipFile(fpath, "r") as zf:
                    bad_entry = zf.testzip()
                    if bad_entry is not None:
                        integrity_ok = False
                        integrity_details[rel_name] = f"CRC failure in {bad_entry}"
            except zipfile.BadZipFile as exc:
                integrity_ok = False
                integrity_details[rel_name] = str(exc)

        if ext == ".json":
            try:
                parsed = json.loads(raw_bytes.decode("utf-8"))
            except Exception as exc:
                integrity_ok = False
                integrity_details[rel_name] = f"Invalid JSON: {exc}"
                continue
            # Scan string values inside JSON
            flat_strings: list[str] = []

            def _collect_vals(n: Any) -> None:
                if isinstance(n, str):
                    flat_strings.append(n)
                elif isinstance(n, dict):
                    for k, v in n.items():
                        if k not in {"id", "code", "key", "file", "path", "url", "image", "icon"}:
                            _collect_vals(v)
                elif isinstance(n, list):
                    for item in n:
                        _collect_vals(item)

            _collect_vals(parsed)
            h, l_cnt = _scan_text_surface(rel_name, "\n".join(flat_strings), config, leak_samples)
            total_huecos += h
            total_leaks += l_cnt

        elif ext in {".srt", ".rpy", ".msg"}:
            txt = raw_bytes.decode("utf-8", errors="replace")
            if ext == ".srt" and txt.strip() and "-->" not in txt:
                integrity_ok = False
                integrity_details[rel_name] = "Missing SRT timestamp arrows `-->`"
            h, l_cnt = _scan_text_surface(rel_name, txt, config, leak_samples)
            total_huecos += h
            total_leaks += l_cnt

        elif ext in {".po", ".pot"}:
            txt = raw_bytes.decode("utf-8", errors="replace")
            # Audit only `msgstr` lines in PO files (since `msgid` intentionally keeps source text!)
            msgstr_vals: list[str] = []
            in_msgstr = False
            for ln in txt.splitlines():
                s = ln.strip()
                if s.startswith("msgstr "):
                    in_msgstr = True
                    msgstr_vals.append(json.loads(s[7:].strip()))
                elif in_msgstr and s.startswith('"') and s.endswith('"'):
                    msgstr_vals.append(json.loads(s))
                else:
                    in_msgstr = False
            h, l_cnt = _scan_text_surface(rel_name, "\n".join(msgstr_vals), config, leak_samples)
            total_huecos += h
            total_leaks += l_cnt

        else:
            # Binary file: check uninjected source probes, embedded gzip streams, and decoded glyph runs
            for uid, src_plain, enc_bytes in probes:
                pos = raw_bytes.find(enc_bytes)
                if pos != -1:
                    total_leaks += 1
                    if len(leak_samples) < 25:
                        leak_samples.append(
                            {
                                "file": rel_name,
                                "location": f"0x{pos:X}",
                                "reason": f"Uninjected source text from {uid} still present in binary",
                                "snippet": src_plain[:120],
                            }
                        )

            decoded_bin = codec.decode(raw_bytes)
            # Strip `<XX>`/`<XXXX>` hex islands to inspect contiguous text runs for blank holes and leaks
            plain_runs = re.split(r"(?:<(?:[0-9A-Fa-f]{2}|[0-9A-Fa-f]{4})>)+", decoded_bin)
            filtered_runs = [r for r in plain_runs if len(r.strip()) >= 6]
            h, l_cnt = _scan_text_surface(rel_name, "\n".join(filtered_runs), config, leak_samples)
            total_huecos += h
            total_leaks += l_cnt

            # Also inspect embedded gzip streams (e.g., compressed event scripts)
            for gz_off in _find_embedded_gzip_streams(raw_bytes, max_hits=64):
                try:
                    dobj = gzip.GzipFile(fileobj=__import__("io").BytesIO(raw_bytes[gz_off:]))
                    decomp = dobj.read()
                except Exception:
                    continue
                for uid, src_plain, enc_bytes in probes:
                    if enc_bytes in decomp:
                        total_leaks += 1
                        if len(leak_samples) < 25:
                            leak_samples.append(
                                {
                                    "file": f"{rel_name}@gzip_0x{gz_off:X}",
                                    "location": f"gzip_0x{gz_off:X}",
                                    "reason": f"Uninjected source text from {uid} inside embedded gzip stream",
                                    "snippet": src_plain[:120],
                                }
                            )

    if not integrity_details:
        integrity_details = {"status": "ok", "checked_files": checked_files}

    passed = integrity_ok and total_huecos == 0 and total_leaks == 0
    return AuditReport(
        target_path=str(target),
        container_type=container_type,
        integrity_ok=integrity_ok,
        integrity_details=integrity_details,
        mid_text_blank_gaps=total_huecos,
        source_leak_count=total_leaks,
        source_leak_samples=leak_samples,
        checked_files=checked_files,
        passed=passed,
    )


def extract_gaps(project_dir: str | Path, out_file: str | Path | None = None) -> dict[str, Any]:
    """Extract all untranslated, leaking, or overflowing units into a targeted `gaps_batch.json`."""
    proj = Path(project_dir).resolve()
    cfg_path = proj / "translate_anything.json"
    config = ProjectConfig.from_dict(json.loads(cfg_path.read_text(encoding="utf-8")))
    glyph_path = (proj / config.glyph_table_path).resolve() if config.glyph_table_path else None
    codec = GlyphTableCodec(encoding=config.encoding, table_path=glyph_path)

    gap_units: list[dict[str, Any]] = []
    for bpath in sorted((proj / "translated").glob("batch_*.json")):
        for raw in json.loads(bpath.read_text(encoding="utf-8")):
            unit = TextUnit.from_dict(raw)
            issues = validate_unit(unit, bpath.name, config, codec, strict=True)
            if issues:
                entry = unit.to_dict()
                entry["origin_batch"] = bpath.name
                entry["validation_errors"] = [f"{i.code}: {i.message}" for i in issues]
                gap_units.append(entry)

    dest = Path(out_file).resolve() if out_file else (proj / "translated" / "gaps_batch.json")
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text(json.dumps(gap_units, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return {
        "project_dir": str(proj),
        "gaps_file": str(dest),
        "gap_count": len(gap_units),
    }


def apply_gaps(project_dir: str | Path, gaps_file: str | Path | None = None) -> dict[str, Any]:
    """Merge repaired entries from `gaps_batch.json` back into `translated/batch_*.json`."""
    proj = Path(project_dir).resolve()
    src = Path(gaps_file).resolve() if gaps_file else (proj / "translated" / "gaps_batch.json")
    if not src.exists():
        raise FileNotFoundError(f"Gaps file not found: {src}")

    gaps_list = json.loads(src.read_text(encoding="utf-8"))
    fixes_by_id = {item["id"]: item["translated_text"] for item in gaps_list if item.get("translated_text")}

    updated = 0
    touched_batches = 0
    for bpath in sorted((proj / "translated").glob("batch_*.json")):
        raw_list = json.loads(bpath.read_text(encoding="utf-8"))
        changed = False
        for item in raw_list:
            uid = item["id"]
            if uid in fixes_by_id and item.get("translated_text") != fixes_by_id[uid]:
                item["translated_text"] = fixes_by_id[uid]
                updated += 1
                changed = True
        if changed:
            touched_batches += 1
            bpath.write_text(json.dumps(raw_list, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    return {
        "project_dir": str(proj),
        "gaps_file": str(src),
        "units_updated": updated,
        "batches_updated": touched_batches,
    }
