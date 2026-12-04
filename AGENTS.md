# AGENTS.md — TranslateAnything Workspace Guide

`TranslateAnything` is an agent-native universal localization & ROM/ISO/App patching harness. When operating in this repository or using `TranslateAnything` to localize any target game or software, follow these rules strictly.

## 1. Architecture Overview

- `src/translate_anything/models.py` — Core dataclasses (`ProjectConfig`, `ScreenLimits`, `TextUnit`, `OccurrenceRecord`, `ValidationIssue`, `AuditReport`).
- `src/translate_anything/codecs.py` — `GlyphTableCodec` supporting Python encodings (`utf-8`, `utf-16le`, `shift_jis`, `ascii`) AND custom ROM-hacking `.tbl` / `.json` glyph tables with `<XX>` / `<XXXX>` hex-opcode islands preserved byte-for-byte.
- `src/translate_anything/recon.py` — Binary & engine reconnaissance (`probe`), detecting ISO9660 PVD geometry, PSP `~PSP` encrypted PRXs & Kirk tags, ELF headers, CRIWARE CPK, PE executables, embedded gzip streams, Ren'Py, RPG Maker MV/MZ, Unity JSON, Gettext PO, and SubRip SRT.
- `src/translate_anything/extractor.py` — Lossless extractor, deduplicator, and `per_run_max_bytes` sub-slot calculator.
- `src/translate_anything/validator.py` — Deterministic 7-layer validator (ordered tokens, balanced delimiters, glyph table, total & sub-run byte budgets, screen line width & box lines, mid-sentence holes, and 20-language cognate-safe leak detection).
- `src/translate_anything/repacker.py` — Pre-flight gated lossless repacker + `compress_gzip_for_slot()` (`7z` ultra-gzip fallback without silent skips).
- `src/translate_anything/auditor.py` — Direct post-build binary/ISO/output auditor (`audit_output`) + `extract_gaps` / `apply_gaps` repair loop.
- `src/translate_anything/cli.py` — `translate-anything` CLI with `--json` output on every subcommand.
- `src/translate_anything/mcp_server.py` — Zero-dependency `JSON-RPC 2.0` stdio MCP server (`translate-anything-mcp`) supporting both newline-delimited JSON and `Content-Length` framing.
- `adapters/*.json` — Built-in presets (`renpy`, `rpgmaker_mv_mz`, `unity_i18n`, `gettext_po`, `srt_subtitles`, `psp_iso_binary`).
- `skills/translate-anything/SKILL.md` — Universal 7-phase Agent SOP for autonomous multi-agent localization.

## 2. Development & Verification Rules

1. **Zero External Runtime Dependencies**: Core package (`src/translate_anything/`) uses Python 3.10+ standard library only so agents can run CLI and MCP tools immediately in any environment (`pycdlib` and `7z` are optional enhancers).
2. **Always Prefer `--json` Mode for Agent Calls**: Every new CLI subcommand must support `--json` both at root (`translate-anything --json ...`) and subcommand level (`translate-anything <cmd> ... --json`).
3. **Never Silently Skip Oversized Slots**: Any binary slot or compressed stream exceeding its byte budget must raise a clear error (`OverflowError` or `ValidationIssue`) so the agent shortens the translation instead of leaving untranslated source text behind.
4. **Run Full E2E Tests After Every Change**:
   ```bash
   PYTHONPATH=src python3 -m unittest discover -s tests -v
   ```
5. **Git Hygiene**: Never commit `.iso`, `.bin`, `.rom`, `.cpk`, `extracted/`, `repacked/`, or `workspace/` artifacts. Use Conventional Commits (`feat:`, `fix:`, `docs:`, `test:`).
