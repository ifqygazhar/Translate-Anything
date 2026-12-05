//! Project initialization, declarative engine adapters, and status reporting.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::error::{py_escape_nonprintable, resolve_path, TaError, TaResult};
use crate::models::{ProjectConfig, ScreenLimits, TextUnit, WatermarkConfig};
use crate::validator::{sorted_translated_batches, validate_batches};

fn builtin_adapters_map() -> BTreeMap<String, Value> {
    let mut m = BTreeMap::new();
    m.insert(
        "gettext_po".to_string(),
        json!({
            "adapter": "gettext_po",
            "description": "GNU Gettext (.po / .pot) catalogs for Unreal, Godot, desktop & web apps.",
            "encoding": "utf-8",
            "token_regex": r"(\{[0-9A-Za-z_:]+\}|%(?:\([A-Za-z0-9_]+\))?[sdf]|\$\{[^}]+\})",
            "flexible_tokens": [],
            "forbid_chars": [],
            "screen": {
                "max_line_width": 80,
                "max_box_lines": 8,
                "box_separators": ["\n\n"],
                "line_separator": "\n",
                "speaker_pattern": ""
            }
        }),
    );
    m.insert(
        "psp_iso_binary".to_string(),
        json!({
            "adapter": "psp_iso_binary",
            "description": "PSP / Console ROM & ISO fixed-slot binaries, ELF executables, and script .msg files with strict ASCII/glyph-table & 40x3 box enforcement.",
            "encoding": "utf-8",
            "token_regex": r"(\[[^\]]+\]|<(?:[0-9A-Fa-f]{2}|[0-9A-Fa-f]{4})>)",
            "flexible_tokens": ["[tab]"],
            "forbid_chars": ["\u{201c}", "\u{201d}", "\u{2018}", "\u{2019}", "\u{2014}", "\u{2013}", "\u{2026}"],
            "screen": {
                "max_line_width": 40,
                "max_box_lines": 3,
                "box_separators": ["[clear]", "[1107]", "[E1][E2]", "<FF02><FF04>", "<FF02><FF01>"],
                "line_separator": "\n",
                "speaker_pattern": "^(\\[color\\([^\\)]+\\)\\].*?\\[color\\(white\\)\\]|\"[^\n]+|<FF1B>[^<]+)$"
            }
        }),
    );
    m.insert(
        "renpy".to_string(),
        json!({
            "adapter": "renpy",
            "description": "Ren'Py visual novel scripts (.rpy) preserving {tags}, [interpolation], and speaker variables.",
            "encoding": "utf-8",
            "token_regex": r"(\{[^}]+\}|\[[^\]]+\]|%[sd])",
            "flexible_tokens": [],
            "forbid_chars": [],
            "screen": {
                "max_line_width": 65,
                "max_box_lines": 4,
                "box_separators": ["\n\n"],
                "line_separator": "\n",
                "speaker_pattern": ""
            }
        }),
    );
    m.insert(
        "rpgmaker_mv_mz".to_string(),
        json!({
            "adapter": "rpgmaker_mv_mz",
            "description": "RPG Maker MV/MZ data/*.json preserving \\C[n], \\N[n], \\V[n], \\I[n] escape codes and 4-line message boxes.",
            "encoding": "utf-8",
            "token_regex": r"(\\[A-Za-z]+\[\d+\]|\\[\.\|\^\!><\{\}\$G]|%[1-9])",
            "flexible_tokens": [],
            "forbid_chars": [],
            "screen": {
                "max_line_width": 48,
                "max_box_lines": 4,
                "box_separators": ["\n\n"],
                "line_separator": "\n",
                "speaker_pattern": ""
            }
        }),
    );
    m.insert(
        "srt_subtitles".to_string(),
        json!({
            "adapter": "srt_subtitles",
            "description": "SubRip (.srt) FMV / cutscene subtitles with strict broadcast 42-char x 2-line readability.",
            "encoding": "utf-8",
            "token_regex": r"(</?[ibuf]>|\{\\an\d\})",
            "flexible_tokens": [],
            "forbid_chars": ["\u{201c}", "\u{201d}", "\u{2014}"],
            "screen": {
                "max_line_width": 42,
                "max_box_lines": 2,
                "box_separators": ["\n\n"],
                "line_separator": "\n",
                "speaker_pattern": ""
            }
        }),
    );
    m.insert(
        "unity_i18n".to_string(),
        json!({
            "adapter": "unity_i18n",
            "description": "Unity / Web / App JSON localization tables preserving <color=...>, {0}, {{var}}, and %s placeholders.",
            "encoding": "utf-8",
            "token_regex": r"(</?[A-Za-z][^>]*>|\{\{[^}]+\}\}|\{[0-9A-Za-z_:]+\}|%(?:\d+\$)?[sdf])",
            "flexible_tokens": [],
            "forbid_chars": [],
            "screen": {
                "max_line_width": 80,
                "max_box_lines": 6,
                "box_separators": ["\n\n"],
                "line_separator": "\n",
                "speaker_pattern": ""
            }
        }),
    );
    m
}

pub fn list_adapters() -> Vec<Value> {
    let merged = builtin_adapters_map();
    let mut out = Vec::with_capacity(merged.len());
    for (k, v) in merged {
        let mut map = serde_json::Map::new();
        map.insert("name".to_string(), json!(k));
        if let Some(obj) = v.as_object() {
            for (fk, fv) in obj {
                map.insert(fk.clone(), fv.clone());
            }
        }
        out.push(Value::Object(map));
    }
    out
}

pub fn load_adapter(name: &str) -> TaResult<Value> {
    let map = builtin_adapters_map();
    if let Some(val) = map.get(name) {
        return Ok(val.clone());
    }
    let avail: Vec<String> = map.keys().cloned().collect();
    let inner = format!(
        "Unknown adapter '{}'. Available: {}",
        py_escape_nonprintable(name)
            .replace('\\', "\\\\")
            .replace('\'', "\\'"),
        avail.join(", ")
    );
    Err(TaError::key_error(format!("\"{inner}\"")))
}

fn render_glossary_template(
    name: &str,
    source_lang: &str,
    target_lang: &str,
    scope: &str,
) -> String {
    format!(
        "# Glossary & Style Guide — {name}\n\n\
- **Source Language**: `{source_lang}`\n\
- **Target Language**: `{target_lang}`\n\
- **Translation Scope**: `{scope}`\n\n\
## 1. Scope Policy\n\
- Translate all in-scope player-facing strings into natural, idiomatic `{target_lang}`.\n\
- Keep canonical proper nouns, skill/item identifiers (if `scope=dialogue_only`), and all engine control tags (`[tag]`, `<XXXX>`, `{{var}}`, `%s`) 100% intact.\n\n\
## 2. Character Voice & Register\n\
| Speaker / Entity | Pronouns & Register (`{target_lang}`) | Notes |\n\
| :--- | :--- | :--- |\n\
| Narrator / System | Neutral, concise, clear | Fit UI & message box limits |\n\
| Protagonist | Contextual to character persona | Update before batch wave 1 |\n\n\
## 3. Locked Terminology\n\
| Source Term (`{source_lang}`) | Approved `{target_lang}` Term | Keep Untranslated? |\n\
| :--- | :--- | :--- |\n\
| Example Term | Example Translation | No |\n"
    )
}

#[derive(Debug, Clone)]
pub struct InitOptions {
    pub project_dir: PathBuf,
    pub name: String,
    pub source_lang: String,
    pub target_lang: String,
    pub scope: String,
    pub adapter: Option<String>,
    pub encoding: Option<String>,
    pub glyph_table_path: Option<String>,
    pub max_line_width: Option<usize>,
    pub max_box_lines: Option<usize>,
    pub batch_size: usize,
    pub watermark: Option<String>,
}

pub fn init_project(opts: InitOptions) -> TaResult<Value> {
    let proj_raw = resolve_path(&opts.project_dir);
    fs::create_dir_all(&proj_raw)
        .map_err(|e| TaError::io_error(e, &proj_raw.display().to_string()))?;
    let proj = resolve_path(&proj_raw);
    for sub in ["batches", "translated", "extracted", "repacked"] {
        fs::create_dir_all(proj.join(sub)).map_err(|e| TaError::io_error(e, sub))?;
    }

    let mut cfg = ProjectConfig::new(
        &opts.name,
        &opts.source_lang,
        &opts.target_lang,
        &opts.scope,
        opts.batch_size,
    );

    if let Some(ref ad_name) = opts.adapter {
        if !ad_name.is_empty() {
            let preset = load_adapter(ad_name)?;
            if let Some(enc) = preset.get("encoding").and_then(Value::as_str) {
                cfg.encoding = enc.to_string();
            }
            if let Some(tr) = preset.get("token_regex").and_then(Value::as_str) {
                cfg.token_regex = tr.to_string();
            }
            if let Some(ft) = preset.get("flexible_tokens").and_then(Value::as_array) {
                cfg.flexible_tokens = ft
                    .iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect();
            }
            if let Some(fc) = preset.get("forbid_chars").and_then(Value::as_array) {
                cfg.forbid_chars = fc
                    .iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect();
            }
            if let Some(scr) = preset.get("screen") {
                let defaults = ScreenLimits::default();
                cfg.screen = ScreenLimits {
                    max_line_width: scr
                        .get("max_line_width")
                        .and_then(Value::as_u64)
                        .map_or(defaults.max_line_width, |n| n as usize),
                    max_box_lines: scr
                        .get("max_box_lines")
                        .and_then(Value::as_u64)
                        .map_or(defaults.max_box_lines, |n| n as usize),
                    box_separators: scr
                        .get("box_separators")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(String::from)
                                .collect()
                        })
                        .unwrap_or(defaults.box_separators),
                    line_separator: scr
                        .get("line_separator")
                        .and_then(Value::as_str)
                        .map_or(defaults.line_separator, String::from),
                    speaker_pattern: scr
                        .get("speaker_pattern")
                        .and_then(Value::as_str)
                        .map_or(defaults.speaker_pattern, String::from),
                };
            }
        }
    }

    if let Some(enc) = opts.encoding {
        cfg.encoding = enc;
    }
    if let Some(gt) = opts.glyph_table_path {
        cfg.glyph_table_path = Some(gt);
    }
    if let Some(lw) = opts.max_line_width {
        cfg.screen.max_line_width = lw;
    }
    if let Some(bl) = opts.max_box_lines {
        cfg.screen.max_box_lines = bl;
    }
    if let Some(ref wm) = opts.watermark {
        let trimmed = wm.trim();
        if !trimmed.is_empty() {
            cfg.watermark = WatermarkConfig {
                enabled: true,
                text: trimmed.to_string(),
            };
        }
    }

    let cfg_path = proj.join("translate_anything.json");
    fs::write(
        &cfg_path,
        format!("{}\n", serde_json::to_string_pretty(&cfg).unwrap()),
    )
    .map_err(|e| TaError::io_error(e, "translate_anything.json"))?;

    let glossary_path = proj.join("GLOSSARY.md");
    if !glossary_path.exists() {
        fs::write(
            &glossary_path,
            render_glossary_template(
                &opts.name,
                &opts.source_lang,
                &opts.target_lang,
                &opts.scope,
            ),
        )
        .map_err(|e| TaError::io_error(e, "GLOSSARY.md"))?;
    }

    Ok(json!({
        "project_dir": proj.display().to_string(),
        "config_file": cfg_path.display().to_string(),
        "glossary_file": glossary_path.display().to_string(),
        "adapter": opts.adapter,
        "source_lang": opts.source_lang,
        "target_lang": opts.target_lang,
        "scope": opts.scope,
        "watermark": if cfg.watermark.enabled { Value::String(cfg.watermark.text) } else { Value::Null },
    }))
}

pub fn project_status(project_dir: &Path) -> TaResult<Value> {
    let proj = resolve_path(project_dir);
    let cfg_path = proj.join("translate_anything.json");
    if !cfg_path.exists() {
        return Err(TaError::file_not_found(format!(
            "Missing translate_anything.json in {}",
            proj.display()
        )));
    }
    let config: ProjectConfig = serde_json::from_str(
        &fs::read_to_string(&cfg_path)
            .map_err(|e| TaError::io_error(e, "translate_anything.json"))?,
    )
    .map_err(|e| TaError::value_error(e.to_string()))?;

    let batches = sorted_translated_batches(&proj);
    let mut total_units = 0usize;
    let mut translated_units = 0usize;
    for bpath in &batches {
        let units: Vec<TextUnit> = serde_json::from_str(
            &fs::read_to_string(bpath)
                .map_err(|e| TaError::io_error(e, &bpath.display().to_string()))?,
        )
        .map_err(|e| TaError::value_error(e.to_string()))?;
        for u in units {
            total_units += 1;
            if !u.translated_text.trim().is_empty() {
                translated_units += 1;
            }
        }
    }

    let (passed, err_cnt, warn_cnt) = if batches.is_empty() {
        (true, 0u64, 0u64)
    } else {
        let val = validate_batches(&proj, None, false, true)?;
        (
            val.get("passed").and_then(Value::as_bool).unwrap_or(false),
            val.get("error_count").and_then(Value::as_u64).unwrap_or(0),
            val.get("warning_count")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        )
    };

    let pct = if total_units == 0 {
        0.0
    } else {
        (((translated_units as f64 / total_units as f64) * 10000.0).round()) / 100.0
    };

    Ok(json!({
        "project_dir": proj.display().to_string(),
        "name": config.name,
        "source_lang": config.source_lang,
        "target_lang": config.target_lang,
        "scope": config.scope,
        "batches": batches.len(),
        "total_units": total_units,
        "translated_units": translated_units,
        "completion_percent": pct,
        "validation_passed": passed,
        "validation_errors": err_cnt,
        "validation_warnings": warn_cnt,
    }))
}
