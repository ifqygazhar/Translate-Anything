---
name: translate-anything
description: Agent-native universal localization & ROM/ISO/App translation patching harness. Use whenever the user asks to translate, localize, or patch any game (PSP/PS1/PS2/Switch/PC/Ren'Py/RPG Maker/Unity/Unreal/Godot), ROM, ISO, executable, or desktop/web/mobile application into ANY user-requested target language with zero text overflow, zero opcode corruption, and zero missed source text.
---

# TranslateAnything — Universal Agent-Native Game & App Localization Skill

`TranslateAnything` turns any AI coding agent (Antigravity, Claude Code, Codex, Cursor, OpenCode) into an autonomous localization & binary-patching engineer capable of translating **any game, ROM, ISO, or application into any target language requested by the user** (`id`, `en`, `es`, `pt-BR`, `fr`, `de`, `ja`, `zh`, `ko`, `ar`, `ru`, `tr`, `vi`, `th`, etc.).

Inspired by `CLI-Anything`, `Reverse-Engineering-Anything`, and `Rust-Anything`, every stage is backed by deterministic `--json` CLI commands (`translate-anything`) and MCP tools (`translate-anything-mcp`) so the LLM never guesses byte offsets, glyph encodings, or screen line widths.

---

## Core Non-Negotiable Invariants

1. **Clean Base Target First**: Verify the input ROM/ISO/archive with `translate-anything probe <target> --json` BEFORE extracting. Never build on a truncated dump (`size_matches_pvd == false`) or half-patched beta ROM.
2. **100% Surface Coverage**: Player-facing text lives in **multiple layers** — main story scripts, NPC/city/shop maps, battle/demon negotiation tables, cutscene `.srt`/FMV subtitles, AND main executables (`EBOOT.BIN`, `.elf`, `.exe`, `.dll`). Inventory ALL of them in Phase 0.
3. **Zero Byte & Opcode Overflow**:
   - Ordered control-token parity (`TOKENS(src) == TOKENS(dst)` — never reorder or drop `[tag]`, `<FF03>`, `\C[1]`, `{var}`, `%s`).
   - Total slot check (`len(encode(dst)) <= max_bytes`) AND per-sub-run byte check (`per_run_max_bytes`) so internal binary opcodes/anchors never shift (`0 slotmoved`) and mid-sentence space padding holes (`0 huecos`) never appear.
   - Custom ROM/ISO `.tbl` / `.json` glyph validation so unrenderable Unicode characters never crash or blank out in-game fonts.
4. **Zero Screen Overflow**: Visible line width `<= max(max_line_width, src_width)` and lines per dialogue box `<= max(max_box_lines, src_lines)`. Variable name tokens (`[player]`, `{hero}`) count as 8 characters.
5. **Zero Silent Build Skips**: When recompressing fixed gzip/archive slots (e.g. `event.bin`), use `compress_gzip_for_slot()` (`7z -tgzip -mx=9 -mpass=15 -mfb=258` fallback) and fail hard if still oversized — never silently skip a script. Beware Linux case-sensitivity (`.BNP` vs `.bnp`) when injecting ISOs/archives.
6. **Direct Binary Post-Build Audit**: Never declare completion from build logs alone. Run `translate-anything audit` directly on the built ISO/ROM/app folder until `passed: true` (`integrity_ok: true`, `mid_text_blank_gaps: 0`, `source_leak_count: 0`).

---

## 7-Phase Autonomous Workflow

### Phase 0 — Reconnaissance (`probe`)
Inspect the target binary, ISO, or game folder:
```bash
translate-anything probe "/path/to/target" --json
```
- Identify container type (`psp_iso`, `psp_prx_encrypted`, `elf_binary`, `criware_cpk`, `rpgmaker_mv_mz_json`, `renpy_rpy`, `gettext_po`, `srt_subtitles`, `unity_i18n`, `binary_with_embedded_gzip`).
- If `psp_prx_encrypted` (`~PSP` header), decrypt to plain ELF first (record `kirk_tag` at `0xD0`) and read ELF Program Headers (`e_phoff`) dynamically for region-specific pointer relocation (`HI16/LO16` register-paired).
- If a container requires an engine-specific unpacker (`cpk`, `rpa`, `asar`, `p2_modtool`), unpack its inner scripts/tables into `<workspace>/raw_unpacked/` first; for fixed-slot binary/ELF tables, emit a `.binspec.json` descriptor (`{"file": "...", "entries": [{"id": "...", "offset": 0, "raw_len": 32, "pad_byte_hex": "00"}]}`).

### Phase 1 — Initialize Project & Lock Glossary (`init`)
Confirm target language (`--target-lang`), scope (`full`, `dialogue_and_battle`, `dialogue_only`), and **optionally** whether the user wants to embed a non-intrusive author/team watermark (disabled by default unless `--watermark "<text>"` is passed), then initialize:
```bash
translate-anything init ./workspace \
  --name "Game Title" \
  --source-lang ja \
  --target-lang id \
  --scope dialogue_and_battle \
  --adapter psp_iso_binary \
  --json
  # Optional: append --watermark "Patch ID by TeamName" only if requested by the user
```
Edit `./workspace/GLOSSARY.md` immediately to lock character pronouns/registers, recurring locations, and terms that stay in canonical form before translating a single batch.

### Phase 2 — Lossless Extraction & Deduplication (`extract`)
```bash
translate-anything extract ./workspace "/path/to/unpacked_or_file" --json
```
- Produces deduplicated `batches/batch_001.json .. batch_NNN.json`, seeds `translated/batch_NNN.json`, and stores lossless AST / binary occurrence maps in `extracted/`.

### Phase 3 — Parallel Subagent Translation Waves
- Partition `translated/batch_001.json .. batch_NNN.json` into disjoint slices (e.g., 5–10 batches per worker subagent) so workers never edit the same file.
- Provide every subagent with:
  1. Path to `./workspace/GLOSSARY.md` and `translate_anything.json`.
  2. Exact `source_lang -> target_lang` brief, tone/register rules, and strict constraints (`max_bytes`, `per_run_max_bytes`, `max_line_width`, `max_box_lines`, exact control tokens).
  3. Requirement to run `translate-anything validate ./workspace translated/batch_XXX.json --fix --json` before finishing its slice and achieve `error_count: 0`.

### Phase 4 — Global Strict Validation (`validate`)
Once all waves return, run global validation across the entire workspace:
```bash
translate-anything validate ./workspace --fix --json
```
If `error_count > 0`, run gap extraction:
```bash
translate-anything extract-gaps ./workspace --json
```
Fix every entry in `translated/gaps_batch.json` (tightening byte/line overflows or translating missed phrases), merge back via `translate-anything apply-gaps ./workspace --json`, and re-run `validate` until `passed: true` (`error_count: 0`).

### Phase 5 — Lossless Repack & Container Injection (`repack`)
```bash
translate-anything repack ./workspace --output ./repacked --cmd "<optional_iso_or_archive_builder>" --json
```
- Refuses to repack if strict validation fails.
- Rebuilds JSON, PO, SRT, Ren'Py `.rpy`, `.msg`, and fixed-slot binaries cleanly without shifting unanchored offsets.
- If optional watermarking was enabled at `init` (or passed via `--watermark "<text>"`; suppressible via `--no-watermark`), automatically embeds non-intrusive author credits. For standalone built ISOs/files (e.g. PSP `PVD` + `PARAM.SFO` + `ICON0.PNG`/`PIC1.PNG`), run:
  ```bash
  translate-anything watermark "/path/to/final.iso" --text "Patch ID by TeamName" --json
  ```

### Phase 6 — Post-Build Binary Audit Loop (`audit`)
Audit the final artifact (`.iso`, `.elf`, `.apk`, or `./repacked` directory) directly:
```bash
translate-anything audit ./workspace "/path/to/final_output" --json
```
Verify all 3 gates in the JSON report:
- `integrity_ok == true` (e.g., `PVD sectors * 2048 == actual_bytes` for ISOs, valid ELF PH bounds, valid JSON/ZIP CRCs).
- `mid_text_blank_gaps == 0` (zero mid-sentence padding holes).
- `source_leak_count == 0` (zero uninjected files or untranslated source-language sentences, including inside embedded gzip streams).

Only report completion to the user once both `validate` and `audit` return `passed: true`.
