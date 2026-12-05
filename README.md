<p align="center">
  <img src="assets/banner.jpg" alt="TranslateAnything Banner" width="100%" />
</p>

<h1 align="center">TranslateAnything</h1>

<p align="center">
  <strong>Agent-Native Universal Game, ROM/ISO &amp; Application Localization Harness (Pure Rust)</strong>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Rust-2021%20Edition-DEA584?style=flat-square&logo=rust&logoColor=white" alt="Rust" />
  <img src="https://img.shields.io/badge/Protocol-MCP%20%7C%20JSON--RPC%202.0-22D3EE?style=flat-square" alt="MCP Ready" />
  <img src="https://img.shields.io/badge/Languages-Any%20Source%20%E2%86%92%20Any%20Target-FB7185?style=flat-square" alt="Universal Languages" />
  <img src="https://img.shields.io/badge/Speedup-Up%20to%20330x%20(SIMD%20%2B%20Rayon)-10B981?style=flat-square" alt="330x Speedup" />
  <img src="https://img.shields.io/badge/License-MIT-F8FAFC?style=flat-square" alt="MIT License" />
</p>

Inspired by [`CLI-Anything`](https://github.com/HKUDS/CLI-Anything), [`Reverse-Engineering-Anything`](https://github.com/morluto/rea), and ported/verified with [`Rust-Anything`](https://github.com/erkamyaman/rust-anything) (`323/323` ground-truth & semantic trap cases passing) — purpose-built for **end-to-end game/ROM/ISO/app translation patching into any language requested by the user**, with deterministic guarantees of:

- **0 Byte & Pointer Overflows** (`max_bytes` + `per_run_max_bytes` sub-slot enforcement so binary opcodes never shift)
- **0 Unrenderable Font Glyphs** (built-in `.tbl` & `.json` custom ROM glyph table codec with `<XX>`/`<XXXX>` opcode islands)
- **0 Screen/Box Overflows** (configurable `max_line_width`, `max_box_lines`, box separators, and variable-name width reservation)
- **0 Mid-Sentence Padding Holes (`huecos`)**
- **0 Missed Source Text** (cognate-safe 20-language leak detector + SIMD `aho-corasick` DFA + `memmap2` + `rayon` post-build binary/ISO/gzip uninjected-probe scanner)
- **Optional Non-Intrusive Author Watermarking** (disabled by default; opt-in via `--watermark "<text>"` or `translate-anything watermark` for ISO9660 `PVD` + `PARAM.SFO` + `ICON0.PNG`/`PIC1.PNG` pixel badges, RPG Maker `System.json`, `.po`, `.rpy`, and `.srt`)

---

## Performance (Python Reference vs Pure Rust)

Measured on a real **1.13 GB PSP ISO (`ULUS-10584`)** + **2,000 localized dialogue lines** (250 encoded multi-pattern binary probes):

| Stage | Python 3.14 | Pure Rust (`--release`) | Speedup |
| :--- | ---: | ---: | ---: |
| `probe` (1.13 GB ISO9660 + PVD + Root Dir) | 12.50 ms | **4.88 ms** | **2.6x** |
| `extract` (2,000 dialogues + deduplication) | 174.42 ms | **11.40 ms** | **15.3x** |
| `validate` (7-layer strict gate via `rayon`) | 456.45 ms | **6.99 ms** | **65.3x** |
| `repack` (lossless AST/JSON reconstruction) | 661.09 ms | **14.63 ms** | **45.2x** |
| `audit` (1.13 GB ISO full scan, 250 probes) | 28,363.33 ms | **85.93 ms** | **330.1x** |
| **Full Pipeline Total** | **29,667.79 ms** | **123.83 ms** | **239.6x** |

---

## Architecture

```
Target Game / ROM / ISO / App
        │
        ▼
[1. probe] ──► Magic header & container recon (ISO9660 PVD, ~PSP PRX, ELF, CPK, GZIP, RPY, RPGMaker, PO, SRT, JSON)
        │
        ▼
[2. init ] ──► Workspace + GLOSSARY.md + Engine Adapter (`source_lang` -> ANY `target_lang`)
        │
        ▼
[3. extract] ► Lossless AST / binary-slot extraction & deduplication -> `batches/batch_NNN.json`
        │
        ▼
[4. AI Agent Swarm] ► Parallel subagents translate disjoint batch slices using `GLOSSARY.md`
        │
        ▼
[5. validate / extract-gaps / apply-gaps] ► Multi-core (`rayon`) 7-layer byte, token, glyph, screen & leak gate (`0 errors`)
        │
        ▼
[6. repack] ─► Lossless rebuild + `flate2` / `7z` ultra-gzip slot packer (never silently skips oversized scripts)
        │
        ▼
[7. audit ] ─► Zero-copy `memmap2` + `aho-corasick` DFA SIMD + `rayon` binary/ISO/ELF/CRC & embedded-gzip verification
```

---

## Supported Formats & Containers Out of the Box

| Category | Formats / Containers | Adapter Preset |
| :--- | :--- | :--- |
| **Console ROM / ISO / Binary** | Fixed-slot `.bin`/`.dat`/`.elf`, `.binspec.json` offset tables, custom `.tbl`/`.json` glyph tables, Atlus/script `.msg`, ISO9660 & PSP `~PSP`/ELF recon + audit | `psp_iso_binary` |
| **RPG Maker MV / MZ** | `data/Map###.json`, `CommonEvents.json`, `Actors.json`, `Items.json`, `Skills.json`, `System.json` (event codes `401`, `405`, `101`, `102`, `402`) | `rpgmaker_mv_mz` |
| **Ren'Py Visual Novels** | `.rpy` dialogue, narrator, and menu scripts preserving `{tags}` & `[vars]` | `renpy` |
| **Unity / Web / Mobile Apps** | Nested i18n `.json` catalogs preserving `<color>`, `{{var}}`, `{0}`, `%s` while ignoring asset/ID keys | `unity_i18n` |
| **Unreal / Godot / Desktop** | GNU Gettext `.po` / `.pot` catalogs (single & multi-line `msgid`/`msgstr`) | `gettext_po` |
| **Cutscenes / FMV Video** | SubRip `.srt` subtitles preserving exact cue numbers & timestamps | `srt_subtitles` |

---

## Installation

Build and install the standalone native binaries (`translate-anything` and `translate-anything-mcp`) via Cargo:

```bash
cargo install --path .
# or build optimized release binaries in ./target/release/:
cargo build --release
```

### Install the Agent Skill (Antigravity / Claude Code / Codex)

```bash
ln -s "$(pwd)/skills/translate-anything" ~/.gemini/skills/translate-anything
# or for Claude Code:
ln -s "$(pwd)/skills/translate-anything" ~/.claude/skills/translate-anything
```

### Register MCP Server (`mcpServers` config)

```json
{
  "mcpServers": {
    "translate-anything": {
      "command": "translate-anything-mcp",
      "args": []
    }
  }
}
```

---

## CLI Quickstart (Any Language Pair)

```bash
# 1. Inspect target game folder, binary, or ISO
translate-anything probe ./game_data --json

# 2. Initialize workspace (e.g. Japanese -> Indonesian, or English -> Spanish/Arabic/Portuguese)
translate-anything init ./work_id \
  --name "My Game" \
  --source-lang ja \
  --target-lang id \
  --adapter rpgmaker_mv_mz \
  --json

# 3. Extract & deduplicate all translatable strings into batches/batch_NNN.json
translate-anything extract ./work_id ./game_data --json

# 4. Validate translations (auto-fixing curly quotes/dashes outside control tags)
translate-anything validate ./work_id --fix --json

# 5. Export any overflowing/untranslated strings for targeted agent repair, then merge back
translate-anything extract-gaps ./work_id --json
translate-anything apply-gaps ./work_id --json

# 6. Repack localized files/binaries (gated by strict 0-error validation)
translate-anything repack ./work_id --output ./game_data_patched --json

# 7. (Optional) Embed non-intrusive author/team watermark into a built ISO, PNG, or game directory
translate-anything watermark ./game_patched.iso --text "Patch ID by TeamName" --json

# 8. Audit final output/binary/ISO directly for integrity, holes, and source leaks
translate-anything audit ./work_id ./game_data_patched --json
```

---

## Optional Non-Intrusive Author Watermark

Watermarking is **disabled by default** (`watermark.enabled = false`). You can opt in at project initialization, during repack, or on any standalone built artifact without disturbing gameplay or shifting sector/pointer boundaries:

```bash
# Option A: Enable once at init (applied automatically on every `repack`, or skip with `--no-watermark`)
translate-anything init ./work_id --name "My Game" --source-lang en --target-lang id --watermark "Patch ID by TeamName" --json

# Option B: Apply directly to a built PSP/Console ISO9660 image, PNG icon, RPG Maker folder, PO, RPY, or SRT
translate-anything watermark ./P2IS_ID.iso --text "Patch ID by TeamName" --json
```

Supported non-intrusive surfaces:
- **PSP / ISO9660 Images (`.iso`)**: ISO9660 Sector 16 `PVD` `PREPARER_ID`, `/PSP_GAME/PARAM.SFO` `TITLE` (in-place within `d_max`), and crisp 5x7 pixel badge + `tEXt` metadata on `ICON0.PNG` & `PIC1.PNG` (including `INSDIR`) strictly capped to allocated ISO sectors.
- **RPG Maker MV/MZ (`System.json`)**: Appends `(<watermark>)` idempotently to `gameTitle`.
- **Gettext (`.po`/`.pot`), Ren'Py (`.rpy`), SubRip (`.srt`)**: Adds idempotent `X-Translation-Credit` / `# Watermark:` metadata headers (and an opening `0.1s–1.5s` subtitle credit cue when cue #1 starts at `>= 00:00:02`).

---

## Fixed-Slot ROM / ELF Binary Descriptor (`.binspec.json`)

For console/handheld binaries (PSP, PS1, PS2, NDS, GBA, Switch, Windows PE) with fixed pointer slots and custom font tables (`.tbl`), create a `.binspec.json` alongside the binary:

```json
{
  "file": "EBOOT_DEC.ELF",
  "entries": [
    {
      "id": "shop_welcome_01",
      "offset": 2504128,
      "raw_len": 64,
      "pad_byte_hex": "0000"
    }
  ]
}
```

`translate-anything extract` automatically decodes the slot with your `.tbl` glyph table, preserves `<XXXX>` binary opcodes (e.g. `<FF02><FF04>`, `<FF03>`), calculates exact `max_bytes` and `per_run_max_bytes` per sub-run so internal opcodes never shift, and verifies 100% binary integrity on `repack` and `audit`.
