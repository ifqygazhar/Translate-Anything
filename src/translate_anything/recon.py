"""Binary, archive, and engine reconnaissance module (`probe`)."""

from __future__ import annotations

import gzip
import json
import re
import struct
import zipfile
from pathlib import Path
from typing import Any

SKIP_DIRS = {".git", ".hg", ".svn", "node_modules", ".venv", "venv", "__pycache__", ".pytest_cache", "dist", "build"}

PSP_GAME_ID_RE = re.compile(rb"\b([A-Z]{4}-\d{5})\b")
PRINTABLE_ASCII_RUN_RE = re.compile(rb"[\x20-\x7e]{5,}")
UTF16LE_ASCII_RUN_RE = re.compile(rb"(?:[\x20-\x7e]\x00){5,}")

ELF_MACHINES = {
    0x03: "x86",
    0x08: "MIPS",
    0x14: "PowerPC",
    0x28: "ARM",
    0x3E: "x86_64",
    0xB7: "AArch64",
    0xF3: "RISC-V",
}

RPGMAKER_DB_FILES = {
    "Actors.json",
    "Classes.json",
    "Skills.json",
    "Items.json",
    "Weapons.json",
    "Armors.json",
    "Enemies.json",
    "Troops.json",
    "States.json",
    "CommonEvents.json",
    "System.json",
    "MapInfos.json",
}


def _find_embedded_gzip_streams(data: bytes, max_hits: int = 32) -> list[int]:
    """Scan binary buffer for plausible embedded gzip streams (e.g., Persona 2 event.bin)."""
    offsets: list[int] = []
    pos = 0
    while len(offsets) < max_hits:
        idx = data.find(b"\x1f\x8b\x08", pos)
        if idx == -1 or idx + 10 > len(data):
            break
        flg = data[idx + 3]
        # Reserved gzip header flag bits 5..7 must be zero
        if (flg & 0xE0) == 0:
            offsets.append(idx)
        pos = idx + 3
    return offsets


def _guess_text_encoding(sample: bytes) -> dict[str, Any]:
    if not sample:
        return {"encoding": "utf-8", "ascii_runs": 0, "utf16le_runs": 0}

    if sample.startswith(b"\xff\xfe"):
        return {"encoding": "utf-16le", "bom": True, "ascii_runs": 0, "utf16le_runs": len(UTF16LE_ASCII_RUN_RE.findall(sample))}
    if sample.startswith(b"\xfe\xff"):
        return {"encoding": "utf-16be", "bom": True, "ascii_runs": 0, "utf16le_runs": 0}
    if sample.startswith(b"\xef\xbb\xbf"):
        return {"encoding": "utf-8-sig", "bom": True, "ascii_runs": len(PRINTABLE_ASCII_RUN_RE.findall(sample)), "utf16le_runs": 0}

    ascii_runs = len(PRINTABLE_ASCII_RUN_RE.findall(sample))
    utf16le_runs = len(UTF16LE_ASCII_RUN_RE.findall(sample))

    # Check if clean UTF-8 text
    if b"\x00" not in sample:
        try:
            decoded = sample.decode("utf-8")
            printable_ratio = sum(1 for c in decoded if c.isprintable() or c in "\r\n\t") / max(len(decoded), 1)
            if printable_ratio > 0.90:
                return {"encoding": "utf-8", "ascii_runs": ascii_runs, "utf16le_runs": utf16le_runs}
        except UnicodeDecodeError:
            pass
        try:
            decoded_sjis = sample.decode("shift_jis")
            cjk_count = sum(1 for c in decoded_sjis if "\u3040" <= c <= "\u9fff")
            if cjk_count >= 5:
                return {"encoding": "shift_jis", "ascii_runs": ascii_runs, "utf16le_runs": utf16le_runs}
        except UnicodeDecodeError:
            pass

    if utf16le_runs > ascii_runs and utf16le_runs >= 3:
        return {"encoding": "utf-16le", "ascii_runs": ascii_runs, "utf16le_runs": utf16le_runs}
    if ascii_runs >= 3:
        return {"encoding": "ascii_or_custom_tbl", "ascii_runs": ascii_runs, "utf16le_runs": utf16le_runs}
    return {"encoding": "binary_or_custom_tbl", "ascii_runs": ascii_runs, "utf16le_runs": utf16le_runs}


def _probe_iso9660(path: Path, size: int) -> dict[str, Any] | None:
    if size < 0x8800:
        return None
    with path.open("rb") as f:
        f.seek(0x8000)
        pvd = f.read(2048)
        if len(pvd) < 2048 or pvd[0] != 1 or pvd[1:6] != b"CD001":
            return None

        system_id = pvd[8:40].decode("ascii", errors="replace").strip()
        volume_id = pvd[40:72].decode("ascii", errors="replace").strip()
        volume_space_size = struct.unpack_from("<I", pvd, 80)[0]
        logical_block_size = struct.unpack_from("<H", pvd, 128)[0] or 2048
        expected_bytes = volume_space_size * logical_block_size
        size_matches_pvd = size == expected_bytes

        # Scan first 2 MB for PSP markers (PSP_GAME, UMD_DATA.BIN, CPK, ~PSP)
        f.seek(0)
        head_chunk = f.read(min(size, 2 * 1024 * 1024))

    is_psp = b"PSP_GAME" in head_chunk or system_id == "PSP GAME"
    game_id_match = PSP_GAME_ID_RE.search(head_chunk)
    game_id = game_id_match.group(1).decode("ascii") if game_id_match else None

    warnings: list[str] = []
    if not size_matches_pvd:
        warnings.append(
            f"ISO size ({size} bytes) != PVD sectors * {logical_block_size} ({expected_bytes} bytes). "
            "Dump may be truncated or corrupt; prefer a clean Redump ISO."
        )

    return {
        "format": "psp_iso" if is_psp else "iso9660",
        "system_id": system_id,
        "volume_id": volume_id,
        "game_id": game_id,
        "pvd_sectors": volume_space_size,
        "logical_block_size": logical_block_size,
        "expected_bytes": expected_bytes,
        "actual_bytes": size,
        "size_matches_pvd": size_matches_pvd,
        "recommended_adapter": "psp_iso_binary" if is_psp else None,
        "warnings": warnings,
    }


def probe_file(path: Path) -> dict[str, Any]:
    """Inspect a single file and return format, encoding heuristics, and patching notes."""
    size = path.stat().st_size
    ext = path.suffix.lower()

    iso_info = _probe_iso9660(path, size)
    if iso_info is not None:
        return {"path": str(path), "type": "file", "size": size, **iso_info}

    with path.open("rb") as f:
        head = f.read(min(size, 262144))

    warnings: list[str] = []
    details: dict[str, Any] = {}
    fmt = "unknown"
    recommended_adapter: str | None = None

    if head.startswith(b"~PSP"):
        fmt = "psp_prx_encrypted"
        mod_name = head[0x0A:0x22].split(b"\x00", 1)[0].decode("ascii", errors="replace")
        dec_size = struct.unpack_from("<I", head, 0x2C)[0] if len(head) >= 0x30 else None
        tag = f"0x{struct.unpack_from('<I', head, 0xD0)[0]:08X}" if len(head) >= 0xD4 else None
        details = {"module_name": mod_name, "decrypted_size": dec_size, "kirk_tag": tag}
        recommended_adapter = "psp_iso_binary"
        warnings.append(
            f"Encrypted ~PSP binary (tag={tag}). Decrypt to ELF before string/pointer patching; "
            "PPSSPP and CFW boot plain decrypted ELF directly."
        )
    elif head.startswith(b"\x00PBP") and len(head) >= 0x28:
        fmt = "psp_pbp"
        data_psp_off = struct.unpack_from("<I", head, 0x20)[0]
        details = {"data_psp_offset": data_psp_off}
        recommended_adapter = "psp_iso_binary"
    elif head.startswith(b"\x7fELF") and len(head) >= 20:
        fmt = "elf_binary"
        ei_class = "ELF32" if head[4] == 1 else "ELF64"
        endian = "little" if head[5] == 1 else "big"
        e_machine = struct.unpack_from("<H" if endian == "little" else ">H", head, 18)[0]
        details = {
            "elf_class": ei_class,
            "endian": endian,
            "machine": ELF_MACHINES.get(e_machine, f"0x{e_machine:04X}"),
            **_guess_text_encoding(head),
        }
        recommended_adapter = "psp_iso_binary" if e_machine == 0x08 else None
    elif head.startswith(b"CPK "):
        fmt = "criware_cpk"
        recommended_adapter = "psp_iso_binary"
    elif head.startswith(b"MZ") and len(head) >= 0x40:
        pe_off = struct.unpack_from("<I", head, 0x3C)[0]
        if pe_off + 4 <= len(head) and head[pe_off : pe_off + 4] == b"PE\x00\x00":
            fmt = "pe_executable"
        else:
            fmt = "dos_mz_executable"
        details = _guess_text_encoding(head)
    elif head.startswith(b"PK\x03\x04"):
        fmt = "zip_container"
        try:
            with zipfile.ZipFile(path, "r") as zf:
                names = zf.namelist()[:200]
                if "AndroidManifest.xml" in names or "resources.arsc" in names:
                    fmt = "android_apk"
                elif any(n.endswith(".rpy") or n.endswith(".rpyc") for n in names):
                    fmt = "renpy_zip"
                    recommended_adapter = "renpy"
                details = {"entry_sample_count": len(names), "sample_entries": names[:10]}
        except zipfile.BadZipFile:
            warnings.append("Invalid or encrypted ZIP header.")
    elif head.startswith((b"RPA-3.0 ", b"RPA-2.0 ")):
        fmt = "renpy_rpa_archive"
        recommended_adapter = "renpy"
    elif head.startswith(b"UnityFS"):
        fmt = "unity_asset_bundle"
        recommended_adapter = "unity_i18n"
    elif ext == ".asar" or (len(head) >= 16 and head[:4] == b"\x04\x00\x00\x00" and b'"files"' in head[:64]):
        fmt = "electron_asar"
    elif head.startswith(b"\x1f\x8b\x08"):
        fmt = "gzip_file"
        try:
            decomp = gzip.decompress(head[:65536])
            details = {"decompressed_sample_encoding": _guess_text_encoding(decomp)}
        except Exception:
            details = {"note": "Full file required for gzip stream decompression"}
    elif ext == ".rpy":
        fmt = "renpy_rpy"
        recommended_adapter = "renpy"
        details = _guess_text_encoding(head)
    elif ext in {".po", ".pot"}:
        fmt = "gettext_po"
        recommended_adapter = "gettext_po"
        details = _guess_text_encoding(head)
    elif ext in {".srt", ".vtt"}:
        fmt = "srt_subtitles"
        recommended_adapter = "srt_subtitles"
        details = _guess_text_encoding(head)
    elif ext == ".msg":
        fmt = "script_msg"
        details = _guess_text_encoding(head)
    elif ext == ".json" or ext.endswith(".binspec.json"):
        if path.name.endswith(".binspec.json"):
            fmt = "binary_spec_json"
            recommended_adapter = "psp_iso_binary"
        elif path.name in RPGMAKER_DB_FILES or re.fullmatch(r"Map\d{3,4}\.json", path.name):
            fmt = "rpgmaker_mv_mz_json"
            recommended_adapter = "rpgmaker_mv_mz"
        else:
            fmt = "json"
            recommended_adapter = "unity_i18n"
        details = _guess_text_encoding(head)
    elif ext in {".yaml", ".yml", ".xml", ".csv", ".txt", ".md"}:
        fmt = f"text_{ext.lstrip('.')}"
        details = _guess_text_encoding(head)
    else:
        gz_streams = _find_embedded_gzip_streams(head)
        enc_guess = _guess_text_encoding(head)
        if gz_streams:
            fmt = "binary_with_embedded_gzip"
            details = {"embedded_gzip_sample_offsets": gz_streams, **enc_guess}
            warnings.append(
                "Detected embedded gzip streams inside binary container. Ensure repacker falls back to "
                "ultra-compression (`7z -tgzip -mx=9 -mpass=15 -mfb=258`) and NEVER silently skips oversized slots."
            )
        else:
            fmt = "binary_raw"
            details = enc_guess

    return {
        "path": str(path),
        "type": "file",
        "size": size,
        "format": fmt,
        "recommended_adapter": recommended_adapter,
        "details": details,
        "warnings": warnings,
    }


def probe_target(target_path: str | Path, max_files: int = 2000) -> dict[str, Any]:
    """Probe a file or project directory and summarize formats, encodings, and recommended adapters."""
    path = Path(target_path).resolve()
    if not path.exists():
        raise FileNotFoundError(f"Target path does not exist: {path}")

    if path.is_file():
        return probe_file(path)

    format_counts: dict[str, int] = {}
    adapter_votes: dict[str, int] = {}
    warnings: list[str] = []
    sampled_files: list[dict[str, Any]] = []
    total_files = 0
    total_bytes = 0

    for root_file in sorted(path.rglob("*")):
        if any(part in SKIP_DIRS for part in root_file.parts):
            continue
        if not root_file.is_file():
            continue
        total_files += 1
        if total_files > max_files:
            warnings.append(f"Directory scan capped at {max_files} files.")
            break
        info = probe_file(root_file)
        total_bytes += info.get("size", 0)
        fmt = info["format"]
        format_counts[fmt] = format_counts.get(fmt, 0) + 1
        rec = info.get("recommended_adapter")
        if rec:
            adapter_votes[rec] = adapter_votes.get(rec, 0) + 1
        for w in info.get("warnings", []):
            warnings.append(f"{root_file.relative_to(path)}: {w}")
        if len(sampled_files) < 25:
            rel_info = dict(info)
            rel_info["path"] = str(root_file.relative_to(path))
            sampled_files.append(rel_info)

    recommended_adapter = max(adapter_votes, key=adapter_votes.get) if adapter_votes else None
    return {
        "path": str(path),
        "type": "directory",
        "total_files_scanned": min(total_files, max_files),
        "total_bytes": total_bytes,
        "format_counts": format_counts,
        "recommended_adapter": recommended_adapter,
        "warnings": warnings[:50],
        "sample_files": sampled_files,
    }
