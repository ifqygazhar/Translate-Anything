"""Strict multi-layer validator for zero-overflow and zero-leak localization."""

from __future__ import annotations

import json
import re
from pathlib import Path
from typing import Any

from .codecs import HEX_ISLAND_RE, GlyphTableCodec
from .extractor import split_subruns
from .models import ProjectConfig, TextUnit, ValidationIssue

TYPOGRAPHIC_REPLACEMENTS = {
    "\u201c": '"',
    "\u201d": '"',
    "\u2018": "'",
    "\u2019": "'",
    "\u2014": "-",
    "\u2013": "-",
    "\u2026": "...",
    "\u00a0": " ",
}

VARIABLE_NAME_TOKEN_RE = re.compile(
    r"^(\[(?:tatsuya|maya|ulala|katsuya|baofu|naoya|hero|player|name|first|last)[^\]]*\]|\{[A-Za-z0-9_]+\}|%[sd]|\$\{[^}]+\})$",
    re.IGNORECASE,
)

ESCAPED_LITERAL_BRACKET_RE = re.compile(r"\\\[[^\]]*\]")
MID_SENTENCE_GAP_RE = re.compile(r"[A-Za-z0-9!?.,'\"] {4,}[A-Za-z0-9!?.,'\"]")
WORD_RE = re.compile(r"[A-Za-z\u00C0-\u024F\u0400-\u04FF']+")

SCRIPT_DETECTORS: dict[str, re.Pattern[str]] = {
    "ja": re.compile(r"[\u3040-\u309F\u30A0-\u30FF]"),  # Hiragana & Katakana
    "ko": re.compile(r"[\uAC00-\uD7AF]"),  # Hangul
    "zh": re.compile(r"[\u4E00-\u9FFF]"),  # Hanzi
    "ru": re.compile(r"[\u0400-\u04FF]"),  # Cyrillic
    "ar": re.compile(r"[\u0600-\u06FF]"),  # Arabic
    "th": re.compile(r"[\u0E00-\u0E7F]"),  # Thai
    "hi": re.compile(r"[\u0900-\u097F]"),  # Devanagari
}

# High-signal function words / stopwords across major localization languages
LANGUAGE_STOPWORDS: dict[str, set[str]] = {
    "en": {
        "the", "and", "that", "have", "with", "this", "from", "they", "would", "there",
        "their", "what", "about", "which", "when", "your", "could", "should", "because",
        "where", "through", "before", "between", "something", "nothing", "everything",
        "doesn't", "don't", "didn't", "isn't", "aren't", "wasn't", "weren't", "won't",
        "can't", "couldn't", "wouldn't", "shouldn't", "you're", "we're", "they're",
    },
    "id": {
        "yang", "tidak", "dengan", "untuk", "adalah", "dalam", "akan", "pada", "saya",
        "kamu", "mereka", "kita", "kami", "sudah", "belum", "karena", "tetapi", "kalau",
        "atau", "bisa", "harus", "seperti", "bahwa", "hanya", "jangan", "apakah", "bagaimana",
    },
    "ms": {
        "yang", "tidak", "dengan", "untuk", "adalah", "dalam", "akan", "pada", "awak",
        "mereka", "sudah", "belum", "kerana", "tetapi", "kalau", "boleh", "hendak", "bagaimana",
    },
    "es": {
        "que", "para", "como", "pero", "sobre", "este", "esta", "estos", "estas", "todo",
        "todos", "tiene", "hacer", "puede", "porque", "cuando", "donde", "quien", "nosotros",
        "ustedes", "estoy", "estas", "esta", "tambien", "siempre", "nunca",
    },
    "pt": {
        "para", "como", "mais", "pelo", "pela", "este", "esta", "isso", "aquilo", "muito",
        "tambem", "quando", "onde", "porque", "voces", "nosso", "nossa", "estou", "sempre",
    },
    "fr": {
        "dans", "pour", "avec", "plus", "mais", "comme", "tout", "tous", "faire", "peut",
        "cette", "sont", "nous", "vous", "leur", "leurs", "quand", "parce", "toujours", "jamais",
    },
    "de": {
        "nicht", "auch", "sich", "nach", "werden", "wurde", "haben", "hatte", "einer", "einem",
        "einen", "dieser", "diese", "dieses", "oder", "aber", "wenn", "weil", "warum", "immer",
    },
    "it": {
        "della", "delle", "degli", "questo", "questa", "questi", "queste", "sono", "hanno",
        "fare", "come", "quando", "perche", "sempre", "anche", "tutto", "tutti", "molto",
    },
    "nl": {
        "niet", "voor", "naar", "hebben", "heeft", "worden", "deze", "maar", "wanneer", "omdat",
        "altijd", "nooit", "jullie", "onze", "alles", "niets",
    },
    "pl": {
        "jest", "nie", "jak", "ale", "dla", "czy", "tylko", "jeszcze", "bardzo", "kiedy",
        "gdzie", "ktory", "ktora", "przez", "wszystko", "zawsze",
    },
    "tr": {
        "icin", "degil", "gibi", "daha", "cok", "kadar", "sonra", "once", "neden", "nasil",
        "simdi", "herkes", "hicbir", "ancak", "fakat", "bizim", "sizin",
    },
    "vi": {
        "khong", "nhung", "trong", "duoc", "cua", "nguoi", "chung", "chua", "dang", "phai",
    },
    "tl": {
        "ang", "mga", "hindi", "para", "kung", "bakit", "paano", "ito", "iyan", "iyon",
        "kami", "tayo", "kayo", "sila", "namin", "natin",
    },
}


def normalize_outside_tokens(text: str, token_regex: str) -> str:
    segments = split_subruns(text, token_regex)
    out: list[str] = []
    for is_tok, seg in segments:
        if is_tok:
            out.append(seg)
        else:
            fixed = seg
            for bad, good in TYPOGRAPHIC_REPLACEMENTS.items():
                fixed = fixed.replace(bad, good)
            out.append(fixed)
    return "".join(out)


def extract_ordered_tokens(text: str, token_regex: str, flexible_tokens: set[str]) -> list[str]:
    clean = ESCAPED_LITERAL_BRACKET_RE.sub("", text)
    segments = split_subruns(clean, token_regex)
    return [seg for is_tok, seg in segments if is_tok and seg not in flexible_tokens]


def check_balanced_delimiters(text: str, token_regex: str) -> str | None:
    clean = ESCAPED_LITERAL_BRACKET_RE.sub("", text)
    segments = split_subruns(clean, token_regex)
    plain = "".join(seg for is_tok, seg in segments if not is_tok)
    for open_ch, close_ch in (("[", "]"), ("{", "}")):
        depth = 0
        for ch in plain:
            if ch == open_ch:
                depth += 1
            elif ch == close_ch:
                depth -= 1
                if depth < 0:
                    return f"Unmatched closing '{close_ch}' outside control tokens"
        if depth != 0:
            return f"Unclosed '{open_ch}' outside control tokens"
    return None


def measure_screen_boxes(text: str, config: ProjectConfig) -> tuple[int, int]:
    """Return `(max_visible_line_width, max_dialogue_lines_in_box)` for `text`."""
    boxes = [text]
    for sep in config.screen.box_separators:
        if sep:
            next_boxes: list[str] = []
            for b in boxes:
                next_boxes.extend(b.split(sep))
            boxes = next_boxes

    speaker_re = re.compile(config.screen.speaker_pattern) if config.screen.speaker_pattern else None
    max_width = 0
    max_lines = 0

    for box in boxes:
        raw_lines = [ln for ln in box.split(config.screen.line_separator) if ln != ""]
        if not raw_lines:
            continue
        dlg_line_count = 0
        for idx, raw_ln in enumerate(raw_lines):
            if idx == 0 and speaker_re and speaker_re.match(raw_ln.strip()):
                continue
            segments = split_subruns(raw_ln, config.token_regex)
            vis_parts: list[str] = []
            for is_tok, seg in segments:
                if not is_tok:
                    vis_parts.append(seg)
                elif VARIABLE_NAME_TOKEN_RE.match(seg):
                    vis_parts.append("XXXXXXXX")
            vis_line = "".join(vis_parts)
            if vis_line.strip() or raw_ln.strip():
                dlg_line_count += 1
                max_width = max(max_width, len(vis_line))
        max_lines = max(max_lines, dlg_line_count)

    return max_width, max_lines


def detect_source_language_leak(
    plain_text: str,
    source_lang: str,
    target_lang: str,
) -> str | None:
    """Detect untranslated source-language remnants in `plain_text` without cognate false positives."""
    src = source_lang.lower().split("-")[0]
    dst = target_lang.lower().split("-")[0]
    if src == dst or not plain_text.strip():
        return None

    # 1. Script-level leak check (e.g., Japanese Kana remaining in Indonesian/English/Spanish output)
    if src in SCRIPT_DETECTORS:
        # CJK Hanzi is shared between `ja` and `zh`, so only flag `zh` Hanzi if target is neither `zh` nor `ja`
        if not (src == "zh" and dst == "ja"):
            m = SCRIPT_DETECTORS[src].search(plain_text)
            if m:
                return f"Detected untranslated {src.upper()} script character {m.group(0)!r}"

    # 2. Stopword density check for alphabetic languages
    src_stops = LANGUAGE_STOPWORDS.get(src)
    if src_stops:
        dst_stops = LANGUAGE_STOPWORDS.get(dst, set())
        exclusive_src_stops = src_stops - dst_stops
        words = [w.lower() for w in WORD_RE.findall(plain_text)]
        hits = [w for w in words if w in exclusive_src_stops]
        # Require >= 2 exclusive source function words (or >= 1 contraction like `doesn't`, `you're`) to avoid proper-noun false positives
        contractions = [w for w in hits if "'" in w]
        if len(hits) >= 2 or len(contractions) >= 1:
            sample = ", ".join(dict.fromkeys(hits[:4]))
            return f"Probable untranslated {src.upper()} phrase (exclusive stopwords: {sample})"

    return None


def validate_unit(
    unit: TextUnit,
    batch_name: str,
    config: ProjectConfig,
    codec: GlyphTableCodec,
    strict: bool = True,
) -> list[ValidationIssue]:
    issues: list[ValidationIssue] = []
    src = unit.source_text
    dst = unit.translated_text
    flexible = set(config.flexible_tokens)

    if src.strip() and not dst.strip():
        issues.append(ValidationIssue(batch_name, unit.id, "MISSING_TRANSLATION", "translated_text is empty"))
        return issues

    segments_dst = split_subruns(dst, config.token_regex)
    plain_dst = " ".join(seg for is_tok, seg in segments_dst if not is_tok)

    # 1. Forbidden characters outside tokens
    for bad_ch in config.forbid_chars:
        if any(bad_ch in seg for is_tok, seg in segments_dst if not is_tok):
            issues.append(
                ValidationIssue(
                    batch_name,
                    unit.id,
                    "FORBIDDEN_CHAR",
                    f"Forbidden character {bad_ch!r} (U+{ord(bad_ch):04X}) found outside tokens",
                )
            )

    # 2. Ordered control token parity
    src_tokens = extract_ordered_tokens(src, config.token_regex, flexible)
    dst_tokens = extract_ordered_tokens(dst, config.token_regex, flexible)
    if src_tokens != dst_tokens:
        issues.append(
            ValidationIssue(
                batch_name,
                unit.id,
                "TOKEN_MISMATCH",
                f"Control tokens differ or changed order: expected {src_tokens}, got {dst_tokens}",
            )
        )

    # 3. Balanced brackets/braces check
    delim_err = check_balanced_delimiters(dst, config.token_regex)
    if delim_err:
        issues.append(ValidationIssue(batch_name, unit.id, "UNBALANCED_BRACKETS", delim_err))

    # 4. Glyph table & byte capacity checks
    try:
        encoded_dst = codec.encode(dst)
    except (UnicodeEncodeError, ValueError) as exc:
        issues.append(ValidationIssue(batch_name, unit.id, "UNMAPPABLE_GLYPH", str(exc)))
        encoded_dst = None

    if encoded_dst is not None:
        if unit.max_bytes is not None and len(encoded_dst) > unit.max_bytes:
            issues.append(
                ValidationIssue(
                    batch_name,
                    unit.id,
                    "BYTE_OVERFLOW",
                    f"Encoded length {len(encoded_dst)} bytes exceeds slot max_bytes={unit.max_bytes}",
                )
            )

        # Per-sub-run byte check so internal binary opcodes/anchors never shift!
        if unit.per_run_max_bytes is not None and src_tokens == dst_tokens:
            dst_runs = [seg for is_tok, seg in segments_dst if not is_tok]
            if len(dst_runs) == len(unit.per_run_max_bytes):
                for r_idx, (dst_run, max_run_b) in enumerate(zip(dst_runs, unit.per_run_max_bytes)):
                    run_bytes = len(codec.encode(dst_run))
                    if run_bytes > max_run_b:
                        issues.append(
                            ValidationIssue(
                                batch_name,
                                unit.id,
                                "SUBRUN_BYTE_OVERFLOW",
                                f"Sub-run #{r_idx + 1} encoded length {run_bytes}B exceeds fixed sub-slot {max_run_b}B ({dst_run!r})",
                            )
                        )

    # 5. Screen line-width & box-line overflow checks
    src_w, src_lines = measure_screen_boxes(src, config)
    dst_w, dst_lines = measure_screen_boxes(dst, config)
    allowed_w = max(config.screen.max_line_width, src_w)
    allowed_lines = max(config.screen.max_box_lines, src_lines)

    if dst_w > allowed_w:
        issues.append(
            ValidationIssue(
                batch_name,
                unit.id,
                "LINE_WIDTH_OVERFLOW",
                f"Visible line width {dst_w} exceeds limit {allowed_w}",
            )
        )
    if dst_lines > allowed_lines:
        issues.append(
            ValidationIssue(
                batch_name,
                unit.id,
                "BOX_LINES_OVERFLOW",
                f"Dialogue box has {dst_lines} lines, exceeding limit {allowed_lines}",
            )
        )

    # 6. Visible mid-sentence padding hole check (`_huecos`)
    if MID_SENTENCE_GAP_RE.search(plain_dst) and not MID_SENTENCE_GAP_RE.search(src):
        issues.append(
            ValidationIssue(
                batch_name,
                unit.id,
                "MID_SENTENCE_GAP",
                "Detected >= 4 consecutive spaces mid-sentence (padding hole / hueco)",
            )
        )

    # 7. Source-language leak detection
    leak_msg = detect_source_language_leak(plain_dst, config.source_lang, config.target_lang)
    if leak_msg:
        issues.append(
            ValidationIssue(
                batch_name,
                unit.id,
                "SOURCE_LANG_LEAK",
                leak_msg,
                severity="error" if strict else "warning",
            )
        )
    elif (
        config.source_lang.lower() != config.target_lang.lower()
        and dst.strip() == src.strip()
        and len(WORD_RE.findall(plain_dst)) >= 4
    ):
        issues.append(
            ValidationIssue(
                batch_name,
                unit.id,
                "IDENTICAL_LONG_TEXT",
                "Translated text is identical to multi-word source text",
                severity="error" if strict else "warning",
            )
        )

    return issues


def validate_batches(
    project_dir: str | Path,
    batch_files: list[str | Path] | None = None,
    fix: bool = False,
    strict: bool = True,
) -> dict[str, Any]:
    """Validate all or selected `translated/batch_*.json` files in `project_dir`."""
    proj = Path(project_dir).resolve()
    cfg_path = proj / "translate_anything.json"
    if not cfg_path.exists():
        raise FileNotFoundError(f"Missing translate_anything.json in {proj}")

    config = ProjectConfig.from_dict(json.loads(cfg_path.read_text(encoding="utf-8")))
    glyph_path = (proj / config.glyph_table_path).resolve() if config.glyph_table_path else None
    codec = GlyphTableCodec(encoding=config.encoding, table_path=glyph_path)

    translated_dir = proj / "translated"
    if batch_files:
        targets = [Path(b).resolve() if Path(b).is_absolute() else (proj / b).resolve() for b in batch_files]
    else:
        targets = sorted(translated_dir.glob("batch_*.json"))

    all_issues: list[ValidationIssue] = []
    units_checked = 0
    auto_fixed_units = 0

    for bpath in targets:
        raw_list = json.loads(bpath.read_text(encoding="utf-8"))
        modified = False
        for item in raw_list:
            unit = TextUnit.from_dict(item)
            units_checked += 1
            if fix and unit.translated_text:
                fixed_txt = normalize_outside_tokens(unit.translated_text, config.token_regex)
                if fixed_txt != unit.translated_text:
                    unit.translated_text = fixed_txt
                    item["translated_text"] = fixed_txt
                    modified = True
                    auto_fixed_units += 1
            all_issues.extend(validate_unit(unit, bpath.name, config, codec, strict=strict))

        if modified:
            bpath.write_text(json.dumps(raw_list, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    errors = [i for i in all_issues if i.severity == "error"]
    warnings = [i for i in all_issues if i.severity != "error"]

    return {
        "project_dir": str(proj),
        "batches_checked": len(targets),
        "units_checked": units_checked,
        "auto_fixed_units": auto_fixed_units,
        "error_count": len(errors),
        "warning_count": len(warnings),
        "passed": len(errors) == 0,
        "issues": [i.to_dict() for i in all_issues[:200]],
    }
