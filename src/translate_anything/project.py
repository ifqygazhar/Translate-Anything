"""Project initialization, declarative engine adapters, and status reporting."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

from .models import ProjectConfig, ScreenLimits
from .validator import validate_batches

BUILTIN_ADAPTERS: dict[str, dict[str, Any]] = {
    "renpy": {
        "adapter": "renpy",
        "description": "Ren'Py visual novel scripts (.rpy) preserving {tags}, [interpolation], and speaker variables.",
        "encoding": "utf-8",
        "token_regex": r"(\{[^}]+\}|\[[^\]]+\]|%[sd])",
        "flexible_tokens": [],
        "forbid_chars": [],
        "screen": {"max_line_width": 65, "max_box_lines": 4, "box_separators": ["\n\n"]},
    },
    "rpgmaker_mv_mz": {
        "adapter": "rpgmaker_mv_mz",
        "description": "RPG Maker MV/MZ data/*.json preserving \\C[n], \\N[n], \\V[n], \\I[n] escape codes and 4-line message boxes.",
        "encoding": "utf-8",
        "token_regex": r"(\\[A-Za-z]+\[\d+\]|\\[\.\|\^\!><\{\}\$G]|%[1-9])",
        "flexible_tokens": [],
        "forbid_chars": [],
        "screen": {"max_line_width": 48, "max_box_lines": 4, "box_separators": ["\n\n"]},
    },
    "unity_i18n": {
        "adapter": "unity_i18n",
        "description": "Unity / Web / App JSON localization tables preserving <color=...>, {0}, {{var}}, and %s placeholders.",
        "encoding": "utf-8",
        "token_regex": r"(</?[A-Za-z][^>]*>|\{\{[^}]+\}\}|\{[0-9A-Za-z_:]+\}|%(?:\d+\$)?[sdf])",
        "flexible_tokens": [],
        "forbid_chars": [],
        "screen": {"max_line_width": 80, "max_box_lines": 6, "box_separators": ["\n\n"]},
    },
    "gettext_po": {
        "adapter": "gettext_po",
        "description": "GNU Gettext (.po / .pot) catalogs for Unreal, Godot, desktop & web apps.",
        "encoding": "utf-8",
        "token_regex": r"(\{[0-9A-Za-z_:]+\}|%(?:\([A-Za-z0-9_]+\))?[sdf]|\$\{[^}]+\})",
        "flexible_tokens": [],
        "forbid_chars": [],
        "screen": {"max_line_width": 80, "max_box_lines": 8, "box_separators": ["\n\n"]},
    },
    "srt_subtitles": {
        "adapter": "srt_subtitles",
        "description": "SubRip (.srt) FMV / cutscene subtitles with strict broadcast 42-char x 2-line readability.",
        "encoding": "utf-8",
        "token_regex": r"(</?[ibuf]>|\{\\an\d\})",
        "flexible_tokens": [],
        "forbid_chars": ["\u201c", "\u201d", "\u2014"],
        "screen": {"max_line_width": 42, "max_box_lines": 2, "box_separators": ["\n\n"]},
    },
    "psp_iso_binary": {
        "adapter": "psp_iso_binary",
        "description": "PSP / Console ROM & ISO fixed-slot binaries, ELF executables, and script .msg files with strict ASCII/glyph-table & 40x3 box enforcement.",
        "encoding": "utf-8",
        "token_regex": r"(\[[^\]]+\]|<(?:[0-9A-Fa-f]{2}|[0-9A-Fa-f]{4})>)",
        "flexible_tokens": ["[tab]"],
        "forbid_chars": ["\u201c", "\u201d", "\u2018", "\u2019", "\u2014", "\u2013", "\u2026"],
        "screen": {
            "max_line_width": 40,
            "max_box_lines": 3,
            "box_separators": ["[clear]", "[1107]", "[E1][E2]", "<FF02><FF04>", "<FF02><FF01>"],
        },
    },
}


def _repo_adapters_dir() -> Path:
    return Path(__file__).resolve().parents[2] / "adapters"


def list_adapters() -> list[dict[str, Any]]:
    merged = dict(BUILTIN_ADAPTERS)
    adir = _repo_adapters_dir()
    if adir.exists():
        for p in sorted(adir.glob("*.json")):
            data = json.loads(p.read_text(encoding="utf-8"))
            merged[p.stem] = data
    return [{"name": k, **v} for k, v in sorted(merged.items())]


def load_adapter(name: str) -> dict[str, Any]:
    adir = _repo_adapters_dir()
    cand = adir / f"{name}.json"
    if cand.exists():
        return json.loads(cand.read_text(encoding="utf-8"))
    if name in BUILTIN_ADAPTERS:
        return dict(BUILTIN_ADAPTERS[name])
    raise KeyError(f"Unknown adapter {name!r}. Available: {', '.join(sorted(BUILTIN_ADAPTERS))}")


def _render_glossary_template(name: str, source_lang: str, target_lang: str, scope: str) -> str:
    return f"""# Glossary & Style Guide — {name}

- **Source Language**: `{source_lang}`
- **Target Language**: `{target_lang}`
- **Translation Scope**: `{scope}`

## 1. Scope Policy
- Translate all in-scope player-facing strings into natural, idiomatic `{target_lang}`.
- Keep canonical proper nouns, skill/item identifiers (if `scope=dialogue_only`), and all engine control tags (`[tag]`, `<XXXX>`, `{{var}}`, `%s`) 100% intact.

## 2. Character Voice & Register
| Speaker / Entity | Pronouns & Register (`{target_lang}`) | Notes |
| :--- | :--- | :--- |
| Narrator / System | Neutral, concise, clear | Fit UI & message box limits |
| Protagonist | Contextual to character persona | Update before batch wave 1 |

## 3. Locked Terminology
| Source Term (`{source_lang}`) | Approved `{target_lang}` Term | Keep Untranslated? |
| :--- | :--- | :--- |
| Example Term | Example Translation | No |
"""


def init_project(
    project_dir: str | Path,
    name: str,
    source_lang: str = "en",
    target_lang: str = "id",
    scope: str = "dialogue_and_battle",
    adapter: str | None = None,
    encoding: str | None = None,
    glyph_table_path: str | None = None,
    max_line_width: int | None = None,
    max_box_lines: int | None = None,
    batch_size: int = 100,
) -> dict[str, Any]:
    """Initialize a TranslateAnything workspace for any source -> target language pair."""
    proj = Path(project_dir).resolve()
    proj.mkdir(parents=True, exist_ok=True)
    for sub in ("batches", "translated", "extracted", "repacked"):
        (proj / sub).mkdir(parents=True, exist_ok=True)

    cfg = ProjectConfig(
        name=name,
        source_lang=source_lang,
        target_lang=target_lang,
        scope=scope,
        batch_size=batch_size,
    )

    if adapter:
         preset = load_adapter(adapter)
         cfg.encoding = preset.get("encoding", cfg.encoding)
         cfg.token_regex = preset.get("token_regex", cfg.token_regex)
         cfg.flexible_tokens = list(preset.get("flexible_tokens", cfg.flexible_tokens))
         cfg.forbid_chars = list(preset.get("forbid_chars", cfg.forbid_chars))
         scr = preset.get("screen", {})
         cfg.screen = ScreenLimits(
             max_line_width=scr.get("max_line_width", cfg.screen.max_line_width),
             max_box_lines=scr.get("max_box_lines", cfg.screen.max_box_lines),
             box_separators=scr.get("box_separators", cfg.screen.box_separators),
             line_separator=scr.get("line_separator", cfg.screen.line_separator),
             speaker_pattern=scr.get("speaker_pattern", cfg.screen.speaker_pattern),
         )

    if encoding is not None:
        cfg.encoding = encoding
    if glyph_table_path is not None:
        cfg.glyph_table_path = glyph_table_path
    if max_line_width is not None:
        cfg.screen.max_line_width = max_line_width
    if max_box_lines is not None:
        cfg.screen.max_box_lines = max_box_lines

    cfg_path = proj / "translate_anything.json"
    cfg_path.write_text(json.dumps(cfg.to_dict(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    glossary_path = proj / "GLOSSARY.md"
    if not glossary_path.exists():
        glossary_path.write_text(_render_glossary_template(name, source_lang, target_lang, scope), encoding="utf-8")

    return {
        "project_dir": str(proj),
        "config_file": str(cfg_path),
        "glossary_file": str(glossary_path),
        "adapter": adapter,
        "source_lang": source_lang,
        "target_lang": target_lang,
        "scope": scope,
    }


def project_status(project_dir: str | Path) -> dict[str, Any]:
    proj = Path(project_dir).resolve()
    cfg_path = proj / "translate_anything.json"
    if not cfg_path.exists():
        raise FileNotFoundError(f"Missing translate_anything.json in {proj}")
    config = ProjectConfig.from_dict(json.loads(cfg_path.read_text(encoding="utf-8")))

    batches = sorted((proj / "translated").glob("batch_*.json"))
    total_units = 0
    translated_units = 0
    for bpath in batches:
        for item in json.loads(bpath.read_text(encoding="utf-8")):
            total_units += 1
            if item.get("translated_text", "").strip():
                translated_units += 1

    val = validate_batches(proj, strict=True) if batches else {"passed": True, "error_count": 0, "warning_count": 0}
    pct = round((translated_units / total_units) * 100.0, 2) if total_units else 0.0
    return {
        "project_dir": str(proj),
        "name": config.name,
        "source_lang": config.source_lang,
        "target_lang": config.target_lang,
        "scope": config.scope,
        "batches": len(batches),
        "total_units": total_units,
        "translated_units": translated_units,
        "completion_percent": pct,
        "validation_passed": val["passed"],
        "validation_errors": val["error_count"],
        "validation_warnings": val["warning_count"],
    }
