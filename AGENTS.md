# AGENTS.md — TranslateAnything Workspace Guide (Pure Rust)

`TranslateAnything` is a high-performance Pure Rust agent-native universal localization & ROM/ISO/App patching harness. When operating in this repository or using `TranslateAnything` to localize any target game or software, follow these rules strictly.

## 1. Crate Architecture

- `src/models.rs` — Core serializable structs (`ProjectConfig`, `ScreenLimits`, `TextUnit`, `OccurrenceRecord`, `ValidationIssue`, `AuditReport`).
- `src/codecs.rs` — `GlyphTableCodec` supporting UTF-8, UTF-16LE/BE, Shift-JIS (`encoding_rs`), ASCII, AND custom ROM-hacking `.tbl` / `.json` glyph tables with `<XX>` / `<XXXX>` hex-opcode islands preserved byte-for-byte.
- `src/recon.rs` — Binary & engine reconnaissance (`probe`), natively inspecting ISO9660 PVD geometry & Root Directory records, PSP `~PSP` encrypted PRXs & Kirk tags, ELF headers, CRIWARE CPK, PE executables, embedded gzip streams, Ren'Py, RPG Maker MV/MZ, Unity JSON, Gettext PO, and SubRip SRT.
- `src/extractor.rs` — Lossless AST / binary-slot extractor, deduplicator, and `per_run_max_bytes` sub-slot calculator (preserving JSON key insertion order via `serde_json` `preserve_order`).
- `src/validator.rs` — Multi-core (`rayon`) 7-layer validator (ordered tokens, balanced delimiters, glyph table, total & sub-run byte budgets, screen line width & box lines, mid-sentence holes, and 20-language cognate-safe leak detection).
- `src/repacker.rs` — Pre-flight gated lossless repacker + `compress_gzip_for_slot()` (`flate2` + `7z` ultra-gzip fallback without silent skips) + optional post-repack watermark hook.
- `src/watermark.rs` — Pure-Rust optional non-intrusive author watermark engine (ISO9660 `PVD` + `PARAM.SFO` + 5-filter PNG decoder/encoder with 5x7 pixel badge & `tEXt` chunk, RPG Maker `System.json`, Gettext `.po`, Ren'Py `.rpy`, and `.srt`).
- `src/auditor.rs` — Zero-copy `memmap2` + SIMD `aho-corasick` DFA + `rayon` post-build binary/ISO/output auditor (`audit_output`) + `extract_gaps` / `apply_gaps` repair loop.
- `src/cli.rs` & `src/bin/translate_anything.rs` — `clap` CLI (`translate-anything`) with `--json` output on every subcommand.
- `src/mcp_server.rs` & `src/bin/translate_anything_mcp.rs` — Native `JSON-RPC 2.0` stdio MCP server (`translate-anything-mcp`) supporting both newline-delimited JSON and `Content-Length` framing.
- `adapters/*.json` — Built-in presets (`renpy`, `rpgmaker_mv_mz`, `unity_i18n`, `gettext_po`, `srt_subtitles`, `psp_iso_binary`).
- `skills/translate-anything/SKILL.md` — Universal 7-phase Agent SOP for autonomous multi-agent localization.

## 2. Development & Verification Rules

1. **Strict Lint & Format Cleanliness**: Always run `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` (`0 warnings` required).
2. **Always Prefer `--json` Mode for Agent Calls**: Every new CLI subcommand must honor global `--json` both before and after the subcommand name.
3. **Never Silently Skip Oversized Slots**: Any binary slot or compressed stream exceeding its byte budget must return a structured `TaError::overflow_error` or `ValidationIssue` so the agent shortens the translation instead of leaving untranslated source text behind.
4. **Run Full E2E Tests After Every Change**:
   ```bash
   cargo test --release
   ```
5. **Git Hygiene**: Never commit `target/`, `.iso`, `.bin`, `.rom`, `.cpk`, `extracted/`, `repacked/`, or `workspace/` artifacts. Use Conventional Commits (`feat:`, `fix:`, `docs:`, `test:`).
