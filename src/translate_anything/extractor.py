"""Lossless text extraction, deduplication, and batch generator."""

from __future__ import annotations

import json
import re
import shutil
from pathlib import Path
from typing import Any

from .codecs import HEX_ISLAND_RE, GlyphTableCodec
from .models import OccurrenceRecord, ProjectConfig, TextUnit
from .recon import RPGMAKER_DB_FILES, SKIP_DIRS

NON_TRANSLATABLE_JSON_KEYS = {
    "id",
    "uid",
    "uuid",
    "code",
    "key",
    "slug",
    "type",
    "icon",
    "image",
    "img",
    "sprite",
    "avatar",
    "audio",
    "bgm",
    "bgs",
    "me",
    "se",
    "sound",
    "voice",
    "faceName",
    "characterName",
    "battlerName",
    "tilesetName",
    "battleback1Name",
    "battleback2Name",
    "parallaxName",
    "animationId",
    "switchId",
    "variableId",
    "script",
    "note",
    "meta",
    "version",
    "url",
    "href",
    "src",
    "path",
    "file",
    "filename",
    "color",
    "font",
}

ASSET_LIKE_VALUE_RE = re.compile(
    r"^(?:https?://|/|[\w./-]+\.(?:png|jpg|jpeg|webp|gif|svg|ogg|wav|mp3|mp4|webm|json|js|ts|bin|bnp|cpk)|#[0-9A-Fa-f]{3,8}|[0-9_.:+-]+)$"
)

# Ren'Py dialogue line: optional speaker identifier followed by double-quoted string
RENPY_DIALOGUE_RE = re.compile(
    r'^(?P<indent>\s*)(?:(?P<speaker>[A-Za-z_][A-Za-z0-9_]*)\s+)?(?P<quote>"(?:\\.|[^"\\])*")(?P<tail>\s*(?:if\s+.*|with\s+.*|#.*|:)?)$'
)
RENPY_SKIP_PREFIXES = (
    "define ",
    "default ",
    "image ",
    "label ",
    "jump ",
    "call ",
    "scene ",
    "show ",
    "hide ",
    "play ",
    "stop ",
    "queue ",
    "voice ",
    "window ",
    "python",
    "init ",
    "transform ",
    "style ",
    "screen ",
    "translate ",
    "old ",
    "$",
    "#",
)

# Script .msg formats: `[msg id [speaker]]\nbody[end]` OR `id:\nbody[end]`
MSG_BRACKET_BLOCK_RE = re.compile(r"(\[(?:msg|sel)\s+[^\r\n]*\]\r?\n?)(.*?)(\[end\])", re.DOTALL)
MSG_COLON_BLOCK_RE = re.compile(r"(^[A-Za-z0-9_.-]+:\r?\n)(.*?)(\[end\])", re.MULTILINE | re.DOTALL)


def split_subruns(text: str, token_regex: str) -> list[tuple[bool, str]]:
    """Split string into `(is_token, segment)` preserving both config tokens and `<XXXX>` hex islands."""
    combined = re.compile(f"(?:{HEX_ISLAND_RE.pattern}|{token_regex})")
    out: list[tuple[bool, str]] = []
    pos = 0
    for m in combined.finditer(text):
        if m.start() > pos:
            out.append((False, text[pos : m.start()]))
        out.append((True, m.group(0)))
        pos = m.end()
    if pos < len(text):
        out.append((False, text[pos:]))
    return out


def compute_per_run_max_bytes(text: str, codec: GlyphTableCodec, token_regex: str) -> list[int]:
    """Compute exact byte capacity of every text sub-run between control tokens."""
    segments = split_subruns(text, token_regex)
    return [len(codec.encode(seg)) for is_tok, seg in segments if not is_tok]


def _is_translatable_string(val: str) -> bool:
    stripped = val.strip()
    if not stripped:
        return False
    if ASSET_LIKE_VALUE_RE.fullmatch(stripped):
        return False
    return any(ch.isalpha() or "\u3040" <= ch <= "\u9fff" or "\uac00" <= ch <= "\ud7af" for ch in stripped)


def _extract_rpgmaker_event_list(
    cmd_list: list[Any],
    base_path: str,
    raw_items: list[dict[str, Any]],
    rel_file: str,
) -> None:
    for idx, cmd in enumerate(cmd_list):
        if not isinstance(cmd, dict):
            continue
        code = cmd.get("code")
        params = cmd.get("parameters")
        if not isinstance(params, list):
            continue
        # 401: Show Text line, 405: Show Scrolling Text line, 101 (param 4 in MZ): Speaker Name
        if code in (401, 405) and len(params) >= 1 and isinstance(params[0], str) and _is_translatable_string(params[0]):
            raw_items.append(
                {
                    "category": "rpgmaker_dialogue",
                    "file": rel_file,
                    "key": f"{base_path}[{idx}].parameters[0]",
                    "text": params[0],
                }
            )
        elif code == 101 and len(params) >= 5 and isinstance(params[4], str) and _is_translatable_string(params[4]):
            raw_items.append(
                {
                    "category": "rpgmaker_speaker",
                    "file": rel_file,
                    "key": f"{base_path}[{idx}].parameters[4]",
                    "text": params[4],
                }
            )
        elif code == 102 and len(params) >= 1 and isinstance(params[0], list):
            for c_idx, choice in enumerate(params[0]):
                if isinstance(choice, str) and _is_translatable_string(choice):
                    raw_items.append(
                        {
                            "category": "rpgmaker_choice",
                            "file": rel_file,
                            "key": f"{base_path}[{idx}].parameters[0][{c_idx}]",
                            "text": choice,
                        }
                    )
        elif code == 402 and len(params) >= 2 and isinstance(params[1], str) and _is_translatable_string(params[1]):
            raw_items.append(
                {
                    "category": "rpgmaker_choice",
                    "file": rel_file,
                    "key": f"{base_path}[{idx}].parameters[1]",
                    "text": params[1],
                }
            )


def _walk_json(
    node: Any,
    path_expr: str,
    rel_file: str,
    is_rpgmaker: bool,
    raw_items: list[dict[str, Any]],
) -> None:
    if isinstance(node, dict):
        if is_rpgmaker and "list" in node and isinstance(node["list"], list):
            _extract_rpgmaker_event_list(node["list"], f"{path_expr}.list", raw_items, rel_file)
        for k, v in node.items():
            if is_rpgmaker and k == "list":
                continue
            if k in NON_TRANSLATABLE_JSON_KEYS:
                continue
            child_expr = f"{path_expr}.{json.dumps(k)}"
            if isinstance(v, str):
                if _is_translatable_string(v):
                    raw_items.append(
                        {
                            "category": "rpgmaker_db" if is_rpgmaker else "json_i18n",
                            "file": rel_file,
                            "key": child_expr,
                            "text": v,
                        }
                    )
            elif isinstance(v, (dict, list)):
                _walk_json(v, child_expr, rel_file, is_rpgmaker, raw_items)
    elif isinstance(node, list):
        for idx, item in enumerate(node):
            child_expr = f"{path_expr}[{idx}]"
            if isinstance(item, str):
                if _is_translatable_string(item):
                    raw_items.append(
                        {
                            "category": "rpgmaker_db" if is_rpgmaker else "json_i18n",
                            "file": rel_file,
                            "key": child_expr,
                            "text": item,
                        }
                    )
            elif isinstance(item, (dict, list)):
                _walk_json(item, child_expr, rel_file, is_rpgmaker, raw_items)


def _extract_po_file(file_path: Path, rel_file: str, raw_items: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Parse Gettext .po file into structured blocks for lossless rebuild."""
    lines = file_path.read_text(encoding="utf-8").splitlines(keepends=True)
    blocks: list[dict[str, Any]] = []
    cur_lines: list[str] = []

    def flush_block(block_lines: list[str], idx: int) -> None:
        raw_block = "".join(block_lines)
        if not raw_block.strip():
            blocks.append({"type": "raw", "raw": raw_block})
            return
        msgid_parts: list[str] = []
        msgstr_parts: list[str] = []
        state: str | None = None
        has_msgid = False
        has_msgstr = False
        for ln in block_lines:
            s = ln.strip()
            if s.startswith("msgid "):
                has_msgid = True
                state = "msgid"
                msgid_parts.append(json.loads(s[6:].strip()))
            elif s.startswith("msgstr "):
                has_msgstr = True
                state = "msgstr"
                msgstr_parts.append(json.loads(s[7:].strip()))
            elif s.startswith('"') and s.endswith('"') and state in {"msgid", "msgstr"}:
                val = json.loads(s)
                if state == "msgid":
                    msgid_parts.append(val)
                else:
                    msgstr_parts.append(val)
            else:
                state = None
        msgid_val = "".join(msgid_parts)
        msgstr_val = "".join(msgstr_parts)
        if has_msgid and has_msgstr and msgid_val != "":
            key = f"entry_{idx:05d}"
            blocks.append(
                {
                    "type": "entry",
                    "key": key,
                    "raw": raw_block,
                    "msgid": msgid_val,
                    "msgstr": msgstr_val,
                }
            )
            raw_items.append(
                {
                    "category": "gettext_po",
                    "file": rel_file,
                    "key": key,
                    "text": msgid_val,
                    "existing_translation": msgstr_val if msgstr_val != msgid_val else "",
                }
            )
        else:
            blocks.append({"type": "raw", "raw": raw_block})

    b_idx = 0
    for ln in lines:
        if ln.strip() == "" and cur_lines:
            flush_block(cur_lines, b_idx)
            b_idx += 1
            cur_lines = [ln]
            flush_block(cur_lines, b_idx)
            b_idx += 1
            cur_lines = []
        else:
            cur_lines.append(ln)
    if cur_lines:
        flush_block(cur_lines, b_idx)

    return blocks


def _extract_srt_file(file_path: Path, rel_file: str, raw_items: list[dict[str, Any]]) -> list[dict[str, Any]]:
    content = file_path.read_text(encoding="utf-8-sig")
    raw_cues = re.split(r"(\r?\n\r?\n+)", content)
    cues_meta: list[dict[str, Any]] = []
    cue_num = 0
    for part in raw_cues:
        if not part.strip():
            cues_meta.append({"type": "sep", "raw": part})
            continue
        lines = part.splitlines()
        if len(lines) >= 2 and "-->" in lines[1]:
            cue_num += 1
            key = f"cue_{cue_num:05d}"
            text_body = "\n".join(lines[2:])
            cues_meta.append(
                {
                    "type": "cue",
                    "key": key,
                    "index_line": lines[0],
                    "time_line": lines[1],
                    "text": text_body,
                }
            )
            if _is_translatable_string(text_body):
                raw_items.append(
                    {
                        "category": "srt_subtitle",
                        "file": rel_file,
                        "key": key,
                        "text": text_body,
                    }
                )
        else:
            cues_meta.append({"type": "sep", "raw": part})
    return cues_meta


def _extract_rpy_file(file_path: Path, rel_file: str, raw_items: list[dict[str, Any]]) -> list[dict[str, Any]]:
    lines = file_path.read_text(encoding="utf-8").splitlines(keepends=True)
    line_records: list[dict[str, Any]] = []
    for idx, line in enumerate(lines):
        stripped = line.lstrip()
        if not stripped or stripped.startswith(RENPY_SKIP_PREFIXES):
            line_records.append({"type": "raw", "raw": line})
            continue
        m = RENPY_DIALOGUE_RE.match(line.rstrip("\r\n"))
        if m:
            eol = line[len(line.rstrip("\r\n")) :]
            unquoted = json.loads(m.group("quote"))
            if _is_translatable_string(unquoted):
                key = f"line_{idx + 1:05d}"
                speaker = m.group("speaker") or ""
                line_records.append(
                    {
                        "type": "dialogue",
                        "key": key,
                        "indent": m.group("indent"),
                        "speaker": speaker,
                        "tail": m.group("tail"),
                        "eol": eol,
                        "text": unquoted,
                    }
                )
                raw_items.append(
                    {
                        "category": "renpy_dialogue",
                        "file": rel_file,
                        "key": key,
                        "text": unquoted,
                        "notes": f"speaker={speaker}" if speaker else "",
                    }
                )
                continue
        line_records.append({"type": "raw", "raw": line})
    return line_records


def _extract_msg_file(file_path: Path, rel_file: str, raw_items: list[dict[str, Any]]) -> dict[str, Any]:
    content = file_path.read_text(encoding="utf-8")
    pattern = MSG_BRACKET_BLOCK_RE if MSG_BRACKET_BLOCK_RE.search(content) else MSG_COLON_BLOCK_RE
    segments: list[dict[str, Any]] = []
    pos = 0
    idx = 0
    for m in pattern.finditer(content):
        if m.start() > pos:
            segments.append({"type": "raw", "raw": content[pos : m.start()]})
        idx += 1
        header, body, footer = m.group(1), m.group(2), m.group(3)
        key = header.strip().splitlines()[0].strip("[] :") or f"msg_{idx:05d}"
        segments.append({"type": "msg", "key": key, "header": header, "body": body, "footer": footer})
        if _is_translatable_string(body):
            raw_items.append(
                {
                    "category": "script_msg",
                    "file": rel_file,
                    "key": key,
                    "text": body,
                }
            )
        pos = m.end()
    if pos < len(content):
        segments.append({"type": "raw", "raw": content[pos:]})
    return {"segments": segments}


def _extract_binspec_file(
    spec_path: Path,
    base_dir: Path,
    codec: GlyphTableCodec,
    token_regex: str,
    raw_items: list[dict[str, Any]],
) -> list[dict[str, Any]]:
    """Extract fixed-slot binary strings from a `.binspec.json` descriptor."""
    spec_data = json.loads(spec_path.read_text(encoding="utf-8"))
    files_list = spec_data if isinstance(spec_data, list) else [spec_data]
    manifest_records: list[dict[str, Any]] = []

    for fdesc in files_list:
        bin_rel = fdesc["file"]
        bin_path = (spec_path.parent / bin_rel).resolve()
        raw_bytes = bin_path.read_bytes()
        rel_key = str(bin_path.relative_to(base_dir)) if bin_path.is_relative_to(base_dir) else bin_path.name
        manifest_records.append({"rel_file": rel_key, "source_abs": str(bin_path), "format": "binary_fixed"})

        for entry in fdesc.get("entries", []):
            entry_id = entry["id"]
            offset = int(entry["offset"])
            raw_len = int(entry["raw_len"])
            pad_hex = entry.get("pad_byte_hex", "00")
            pad_bytes = bytes.fromhex(pad_hex)
            slot_bytes = raw_bytes[offset : offset + raw_len]

            # Strip trailing pad_bytes cleanly aligned to pad unit length
            plen = len(pad_bytes)
            trimmed = slot_bytes
            while len(trimmed) >= plen and trimmed[-plen:] == pad_bytes:
                trimmed = trimmed[:-plen]

            decoded_text = codec.decode(trimmed)
            per_run = compute_per_run_max_bytes(decoded_text, codec, token_regex)
            # Trailing pad bytes at the tail of the fixed slot are always available to the final text sub-run
            if per_run:
                spare = raw_len - len(trimmed)
                per_run[-1] += spare

            raw_items.append(
                {
                    "category": "binary_fixed",
                    "file": rel_key,
                    "key": entry_id,
                    "text": decoded_text,
                    "offset": offset,
                    "raw_len": raw_len,
                    "max_bytes": raw_len,
                    "per_run_max_bytes": per_run,
                    "pad_byte_hex": pad_hex,
                }
            )
    return manifest_records


def _scan_raw_binary_file(
    bin_path: Path,
    rel_file: str,
    codec: GlyphTableCodec,
    token_regex: str,
    raw_items: list[dict[str, Any]],
    min_chars: int = 4,
) -> None:
    """Auto-scan null-padded printable ASCII or UTF-16LE slots in a raw binary file."""
    data = bin_path.read_bytes()
    if codec.encoding == "utf-16le":
        pattern = re.compile(rb"(?:[\x20-\x7e]\x00){" + str(min_chars).encode("ascii") + rb",}(?:\x00\x00)+")
        pad_hex = "0000"
        term_len = 2
    else:
        pattern = re.compile(rb"[\x20-\x7e]{" + str(min_chars).encode("ascii") + rb",}\x00+")
        pad_hex = "00"
        term_len = 1

    for idx, m in enumerate(pattern.finditer(data)):
        slot_start = m.start()
        # Reserve at least 1 null terminator at end of slot so C-strings stay terminated!
        usable_len = (m.end() - m.start()) - term_len
        if usable_len <= 0:
            continue
        raw_slot = data[slot_start : slot_start + usable_len]
        pad_b = bytes.fromhex(pad_hex)
        trimmed = raw_slot
        while len(trimmed) >= len(pad_b) and trimmed[-len(pad_b) :] == pad_b:
            trimmed = trimmed[: -len(pad_b)]
        text = codec.decode(trimmed)
        if not _is_translatable_string(text):
            continue
        per_run = compute_per_run_max_bytes(text, codec, token_regex)
        if per_run:
            per_run[-1] += usable_len - len(trimmed)
        raw_items.append(
            {
                "category": "binary_fixed",
                "file": rel_file,
                "key": f"off_0x{slot_start:06X}_{idx:04d}",
                "text": text,
                "offset": slot_start,
                "raw_len": usable_len,
                "max_bytes": usable_len,
                "per_run_max_bytes": per_run,
                "pad_byte_hex": pad_hex,
            }
        )


def extract_project(project_dir: str | Path, input_path: str | Path) -> dict[str, Any]:
    """Extract strings from `input_path` into deduplicated `batches/batch_NNN.json` + `extracted/` metadata."""
    proj = Path(project_dir).resolve()
    cfg_path = proj / "translate_anything.json"
    if not cfg_path.exists():
        raise FileNotFoundError(f"Missing translate_anything.json in {proj}. Run `init` first.")

    config = ProjectConfig.from_dict(json.loads(cfg_path.read_text(encoding="utf-8")))
    glyph_path = (proj / config.glyph_table_path).resolve() if config.glyph_table_path else None
    codec = GlyphTableCodec(encoding=config.encoding, table_path=glyph_path)

    src_target = Path(input_path).resolve()
    if not src_target.exists():
        raise FileNotFoundError(f"Input path not found: {src_target}")

    extracted_dir = proj / "extracted"
    ast_dir = extracted_dir / "ast"
    batches_dir = proj / "batches"
    translated_dir = proj / "translated"
    for d in (extracted_dir, ast_dir, batches_dir, translated_dir):
        d.mkdir(parents=True, exist_ok=True)

    # Clear stale batch files before writing fresh extraction
    for old_batch in batches_dir.glob("batch_*.json"):
        old_batch.unlink()

    files_to_process: list[Path] = []
    base_dir = src_target if src_target.is_dir() else src_target.parent
    if src_target.is_file():
        files_to_process.append(src_target)
    else:
        for p in sorted(src_target.rglob("*")):
            if any(part in SKIP_DIRS for part in p.parts):
                continue
            if p.is_file():
                files_to_process.append(p)

    raw_items: list[dict[str, Any]] = []
    sources_manifest: list[dict[str, Any]] = []

    for fpath in files_to_process:
        rel_file = str(fpath.relative_to(base_dir))
        ext = fpath.suffix.lower()

        if fpath.name.endswith(".binspec.json"):
            bin_records = _extract_binspec_file(fpath, base_dir, codec, config.token_regex, raw_items)
            for rec in bin_records:
                sources_manifest.append(rec)
        elif ext == ".json":
            data = json.loads(fpath.read_text(encoding="utf-8"))
            is_rpgm = fpath.name in RPGMAKER_DB_FILES or bool(re.fullmatch(r"Map\d{3,4}\.json", fpath.name))
            _walk_json(data, "$", rel_file, is_rpgm, raw_items)
            sources_manifest.append({"rel_file": rel_file, "source_abs": str(fpath), "format": "json"})
        elif ext in {".po", ".pot"}:
            blocks = _extract_po_file(fpath, rel_file, raw_items)
            ast_file = ast_dir / f"{rel_file}.ast.json"
            ast_file.parent.mkdir(parents=True, exist_ok=True)
            ast_file.write_text(json.dumps(blocks, ensure_ascii=False, indent=2), encoding="utf-8")
            sources_manifest.append({"rel_file": rel_file, "source_abs": str(fpath), "format": "po"})
        elif ext == ".srt":
            cues = _extract_srt_file(fpath, rel_file, raw_items)
            ast_file = ast_dir / f"{rel_file}.ast.json"
            ast_file.parent.mkdir(parents=True, exist_ok=True)
            ast_file.write_text(json.dumps(cues, ensure_ascii=False, indent=2), encoding="utf-8")
            sources_manifest.append({"rel_file": rel_file, "source_abs": str(fpath), "format": "srt"})
        elif ext == ".rpy":
            records = _extract_rpy_file(fpath, rel_file, raw_items)
            ast_file = ast_dir / f"{rel_file}.ast.json"
            ast_file.parent.mkdir(parents=True, exist_ok=True)
            ast_file.write_text(json.dumps(records, ensure_ascii=False, indent=2), encoding="utf-8")
            sources_manifest.append({"rel_file": rel_file, "source_abs": str(fpath), "format": "rpy"})
        elif ext == ".msg":
            msg_ast = _extract_msg_file(fpath, rel_file, raw_items)
            ast_file = ast_dir / f"{rel_file}.ast.json"
            ast_file.parent.mkdir(parents=True, exist_ok=True)
            ast_file.write_text(json.dumps(msg_ast, ensure_ascii=False, indent=2), encoding="utf-8")
            sources_manifest.append({"rel_file": rel_file, "source_abs": str(fpath), "format": "msg"})
        elif ext in {".bin", ".dat", ".elf", ".ovl"}:
            # Skip if already handled via a .binspec.json in the same extraction run
            if any(Path(m["source_abs"]).resolve() == fpath.resolve() for m in sources_manifest):
                continue
            _scan_raw_binary_file(fpath, rel_file, codec, config.token_regex, raw_items)
            sources_manifest.append({"rel_file": rel_file, "source_abs": str(fpath), "format": "binary_fixed"})
        else:
            # Copy passthrough files marker when input is a directory so repacker mirrors full directory cleanly
            if src_target.is_dir():
                sources_manifest.append({"rel_file": rel_file, "source_abs": str(fpath), "format": "passthrough"})

    # Deduplicate while preserving tightest `max_bytes` and `per_run_max_bytes` constraints!
    # Two occurrences share a unit ONLY if `(source_text, per_run_shape)` match; `max_bytes` takes the minimum slot size!
    dedup_map: dict[tuple[str, int], TextUnit] = {}
    occurrences: list[OccurrenceRecord] = []

    for idx, item in enumerate(raw_items):
        src_text = item["text"]
        per_run = item.get("per_run_max_bytes")
        run_count = len(per_run) if per_run is not None else -1
        dedup_key = (src_text, run_count)

        prev_txt = raw_items[idx - 1]["text"][:120] if idx > 0 and raw_items[idx - 1]["file"] == item["file"] else ""
        next_txt = (
            raw_items[idx + 1]["text"][:120]
            if idx + 1 < len(raw_items) and raw_items[idx + 1]["file"] == item["file"]
            else ""
        )

        if dedup_key not in dedup_map:
            unit_id = f"u_{len(dedup_map) + 1:05d}"
            dedup_map[dedup_key] = TextUnit(
                id=unit_id,
                category=item["category"],
                sample_file=item["file"],
                sample_key=item["key"],
                count=1,
                source_text=src_text,
                translated_text=item.get("existing_translation", ""),
                max_bytes=item.get("max_bytes"),
                per_run_max_bytes=list(per_run) if per_run is not None else None,
                context_prev=prev_txt,
                context_next=next_txt,
                notes=item.get("notes", ""),
            )
        else:
            unit = dedup_map[dedup_key]
            unit.count += 1
            cand_max = item.get("max_bytes")
            if cand_max is not None:
                unit.max_bytes = cand_max if unit.max_bytes is None else min(unit.max_bytes, cand_max)
            if per_run is not None:
                if unit.per_run_max_bytes is None:
                    unit.per_run_max_bytes = list(per_run)
                else:
                    unit.per_run_max_bytes = [min(a, b) for a, b in zip(unit.per_run_max_bytes, per_run)]

        occurrences.append(
            OccurrenceRecord(
                file=item["file"],
                key=item["key"],
                unit_id=dedup_map[dedup_key].id,
                offset=item.get("offset"),
                raw_len=item.get("raw_len"),
                pad_byte_hex=item.get("pad_byte_hex", "00"),
            )
        )

    units = list(dedup_map.values())
    batch_size = max(1, config.batch_size)
    batch_manifest: list[dict[str, Any]] = []

    for b_idx in range(0, len(units), batch_size):
        chunk = units[b_idx : b_idx + batch_size]
        batch_name = f"batch_{(b_idx // batch_size) + 1:03d}.json"
        batch_path = batches_dir / batch_name
        payload = [u.to_dict() for u in chunk]
        batch_path.write_text(json.dumps(payload, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        # Seed `translated/batch_NNN.json` only if it does not already exist so existing translations are never wiped
        trans_path = translated_dir / batch_name
        if not trans_path.exists():
            shutil.copy2(batch_path, trans_path)
        batch_manifest.append(
            {
                "batch": batch_name,
                "unit_count": len(chunk),
                "first_id": chunk[0].id,
                "last_id": chunk[-1].id,
            }
        )

    (extracted_dir / "occurrences.json").write_text(
        json.dumps([o.to_dict() for o in occurrences], ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    (extracted_dir / "sources_manifest.json").write_text(
        json.dumps(
            {
                "input_path": str(src_target),
                "input_is_dir": src_target.is_dir(),
                "base_dir": str(base_dir),
                "sources": sources_manifest,
            },
            ensure_ascii=False,
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    (extracted_dir / "batches_manifest.json").write_text(
        json.dumps(batch_manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )

    return {
        "project_dir": str(proj),
        "input_path": str(src_target),
        "total_occurrences": len(occurrences),
        "unique_units": len(units),
        "batches_created": len(batch_manifest),
        "sources_count": len(sources_manifest),
    }
