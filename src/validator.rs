//! Multi-core strict validator (`rayon`) for tokens, glyph tables, sub-run bytes, screen boxes, and 20-language leaks.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use rayon::prelude::*;
use regex::Regex;
use serde_json::{json, Value};

use crate::codecs::GlyphTableCodec;
use crate::error::{resolve_path, TaError, TaResult};
use crate::extractor::{build_combined_token_regex, load_project_config_and_codec, split_subruns};
use crate::models::{ProjectConfig, TextUnit, ValidationIssue};

const TYPOGRAPHIC_REPLACEMENTS: &[(&str, &str)] = &[
    ("\u{201c}", "\""),
    ("\u{201d}", "\""),
    ("\u{2018}", "'"),
    ("\u{2019}", "'"),
    ("\u{2014}", "-"),
    ("\u{2013}", "-"),
    ("\u{2026}", "..."),
    ("\u{00a0}", " "),
];

fn var_name_token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(\[(?:tatsuya|maya|ulala|katsuya|baofu|naoya|hero|player|name|first|last)[^\]]*\]|\{[A-Za-z0-9_]+\}|%[sd]|\$\{[^}]+\})$",
        )
        .unwrap()
    })
}

fn escaped_bracket_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\\\[[^\]]*\]").unwrap())
}

fn mid_sentence_gap_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"[A-Za-z0-9!?.,'"] {4,}[A-Za-z0-9!?.,'"]"#).unwrap())
}

fn word_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[A-Za-z\u00C0-\u024F\u0400-\u04FF']+").unwrap())
}

fn script_detector(lang: &str) -> Option<&'static Regex> {
    static MAP: OnceLock<HashMap<&'static str, Regex>> = OnceLock::new();
    let m = MAP.get_or_init(|| {
        let mut h = HashMap::new();
        h.insert("ja", Regex::new(r"[\u3040-\u309F\u30A0-\u30FF]").unwrap());
        h.insert("ko", Regex::new(r"[\uAC00-\uD7AF]").unwrap());
        h.insert("zh", Regex::new(r"[\u4E00-\u9FFF]").unwrap());
        h.insert("ru", Regex::new(r"[\u0400-\u04FF]").unwrap());
        h.insert("ar", Regex::new(r"[\u0600-\u06FF]").unwrap());
        h.insert("th", Regex::new(r"[\u0E00-\u0E7F]").unwrap());
        h.insert("hi", Regex::new(r"[\u0900-\u097F]").unwrap());
        h
    });
    m.get(lang)
}

fn language_stopwords(lang: &str) -> Option<&'static HashSet<&'static str>> {
    static MAP: OnceLock<HashMap<&'static str, HashSet<&'static str>>> = OnceLock::new();
    let m = MAP.get_or_init(|| {
        let mut h = HashMap::new();
        h.insert(
            "en",
            HashSet::from([
                "the",
                "and",
                "that",
                "have",
                "with",
                "this",
                "from",
                "they",
                "would",
                "there",
                "their",
                "what",
                "about",
                "which",
                "when",
                "your",
                "could",
                "should",
                "because",
                "where",
                "through",
                "before",
                "between",
                "something",
                "nothing",
                "everything",
                "doesn't",
                "don't",
                "didn't",
                "isn't",
                "aren't",
                "wasn't",
                "weren't",
                "won't",
                "can't",
                "couldn't",
                "wouldn't",
                "shouldn't",
                "you're",
                "we're",
                "they're",
            ]),
        );
        h.insert(
            "id",
            HashSet::from([
                "yang",
                "tidak",
                "dengan",
                "untuk",
                "adalah",
                "dalam",
                "akan",
                "pada",
                "saya",
                "kamu",
                "mereka",
                "kita",
                "kami",
                "sudah",
                "belum",
                "karena",
                "tetapi",
                "kalau",
                "atau",
                "bisa",
                "harus",
                "seperti",
                "bahwa",
                "hanya",
                "jangan",
                "apakah",
                "bagaimana",
            ]),
        );
        h.insert(
            "ms",
            HashSet::from([
                "yang",
                "tidak",
                "dengan",
                "untuk",
                "adalah",
                "dalam",
                "akan",
                "pada",
                "awak",
                "mereka",
                "sudah",
                "belum",
                "kerana",
                "tetapi",
                "kalau",
                "boleh",
                "hendak",
                "bagaimana",
            ]),
        );
        h.insert(
            "es",
            HashSet::from([
                "que", "para", "como", "pero", "sobre", "este", "esta", "estos", "estas", "todo",
                "todos", "tiene", "hacer", "puede", "porque", "cuando", "donde", "quien",
                "nosotros", "ustedes", "estoy", "tambien", "siempre", "nunca",
            ]),
        );
        h.insert(
            "pt",
            HashSet::from([
                "para", "como", "mais", "pelo", "pela", "este", "esta", "isso", "aquilo", "muito",
                "tambem", "quando", "onde", "porque", "voces", "nosso", "nossa", "estou", "sempre",
            ]),
        );
        h.insert(
            "fr",
            HashSet::from([
                "dans", "pour", "avec", "plus", "mais", "comme", "tout", "tous", "faire", "peut",
                "cette", "sont", "nous", "vous", "leur", "leurs", "quand", "parce", "toujours",
                "jamais",
            ]),
        );
        h.insert(
            "de",
            HashSet::from([
                "nicht", "auch", "sich", "nach", "werden", "wurde", "haben", "hatte", "einer",
                "einem", "einen", "dieser", "diese", "dieses", "oder", "aber", "wenn", "weil",
                "warum", "immer",
            ]),
        );
        h.insert(
            "it",
            HashSet::from([
                "della", "delle", "degli", "questo", "questa", "questi", "queste", "sono", "hanno",
                "fare", "come", "quando", "perche", "sempre", "anche", "tutto", "tutti", "molto",
            ]),
        );
        h.insert(
            "nl",
            HashSet::from([
                "niet", "voor", "naar", "hebben", "heeft", "worden", "deze", "maar", "wanneer",
                "omdat", "altijd", "nooit", "jullie", "onze", "alles", "niets",
            ]),
        );
        h.insert(
            "pl",
            HashSet::from([
                "jest", "nie", "jak", "ale", "dla", "czy", "tylko", "jeszcze", "bardzo", "kiedy",
                "gdzie", "ktory", "ktora", "przez", "wszystko", "zawsze",
            ]),
        );
        h.insert(
            "tr",
            HashSet::from([
                "icin", "degil", "gibi", "daha", "cok", "kadar", "sonra", "once", "neden", "nasil",
                "simdi", "herkes", "hicbir", "ancak", "fakat", "bizim", "sizin",
            ]),
        );
        h.insert(
            "vi",
            HashSet::from([
                "khong", "nhung", "trong", "duoc", "cua", "nguoi", "chung", "chua", "dang", "phai",
            ]),
        );
        h.insert(
            "tl",
            HashSet::from([
                "ang", "mga", "hindi", "para", "kung", "bakit", "paano", "ito", "iyan", "iyon",
                "kami", "tayo", "kayo", "sila", "namin", "natin",
            ]),
        );
        h
    });
    m.get(lang)
}

pub fn normalize_outside_tokens(text: &str, combined_re: &Regex) -> String {
    let mut out = String::with_capacity(text.len());
    for (is_tok, seg) in split_subruns(text, combined_re) {
        if is_tok {
            out.push_str(seg);
        } else {
            let mut fixed = seg.to_string();
            for &(bad, good) in TYPOGRAPHIC_REPLACEMENTS {
                if fixed.contains(bad) {
                    fixed = fixed.replace(bad, good);
                }
            }
            out.push_str(&fixed);
        }
    }
    out
}

pub fn extract_ordered_tokens(
    text: &str,
    combined_re: &Regex,
    flexible: &HashSet<&str>,
) -> Vec<String> {
    let clean = escaped_bracket_re().replace_all(text, "");
    split_subruns(&clean, combined_re)
        .into_iter()
        .filter(|(is_tok, seg)| *is_tok && !flexible.contains(seg))
        .map(|(_, seg)| seg.to_string())
        .collect()
}

pub fn check_balanced_delimiters(text: &str, combined_re: &Regex) -> Option<String> {
    let clean = escaped_bracket_re().replace_all(text, "");
    let plain: String = split_subruns(&clean, combined_re)
        .into_iter()
        .filter(|(is_tok, _)| !*is_tok)
        .map(|(_, seg)| seg)
        .collect();

    for (open_ch, close_ch) in [('[', ']'), ('{', '}')] {
        let mut depth = 0i32;
        for ch in plain.chars() {
            if ch == open_ch {
                depth += 1;
            } else if ch == close_ch {
                depth -= 1;
                if depth < 0 {
                    return Some(format!(
                        "Unmatched closing '{close_ch}' outside control tokens"
                    ));
                }
            }
        }
        if depth != 0 {
            return Some(format!("Unclosed '{open_ch}' outside control tokens"));
        }
    }
    None
}

pub fn measure_screen_boxes(
    text: &str,
    config: &ProjectConfig,
    combined_re: &Regex,
    speaker_re: Option<&Regex>,
) -> (usize, usize) {
    let mut boxes: Vec<&str> = vec![text];
    for sep in &config.screen.box_separators {
        if !sep.is_empty() {
            let mut next_boxes = Vec::new();
            for b in boxes {
                next_boxes.extend(b.split(sep.as_str()));
            }
            boxes = next_boxes;
        }
    }

    let line_sep = if config.screen.line_separator.is_empty() {
        "\n"
    } else {
        config.screen.line_separator.as_str()
    };

    let mut max_width = 0usize;
    let mut max_lines = 0usize;

    for b in boxes {
        let raw_lines: Vec<&str> = b.split(line_sep).filter(|ln| !ln.is_empty()).collect();
        if raw_lines.is_empty() {
            continue;
        }
        let mut dlg_line_count = 0usize;
        for (idx, raw_ln) in raw_lines.iter().enumerate() {
            if idx == 0 {
                if let Some(sre) = speaker_re {
                    if sre.is_match(raw_ln.trim()) {
                        continue;
                    }
                }
            }
            let mut vis_line = String::new();
            for (is_tok, seg) in split_subruns(raw_ln, combined_re) {
                if !is_tok {
                    vis_line.push_str(seg);
                } else if var_name_token_re().is_match(seg) {
                    vis_line.push_str("XXXXXXXX");
                }
            }
            if !vis_line.trim().is_empty() || !raw_ln.trim().is_empty() {
                dlg_line_count += 1;
                max_width = max_width.max(vis_line.chars().count());
            }
        }
        max_lines = max_lines.max(dlg_line_count);
    }

    (max_width, max_lines)
}

pub fn detect_source_language_leak(
    plain_text: &str,
    source_lang: &str,
    target_lang: &str,
) -> Option<String> {
    let src = source_lang
        .split('-')
        .next()
        .unwrap_or(source_lang)
        .to_ascii_lowercase();
    let dst = target_lang
        .split('-')
        .next()
        .unwrap_or(target_lang)
        .to_ascii_lowercase();
    if src == dst || plain_text.trim().is_empty() {
        return None;
    }

    if let Some(script_re) = script_detector(&src) {
        if !(src == "zh" && dst == "ja") {
            if let Some(m) = script_re.find(plain_text) {
                return Some(format!(
                    "Detected untranslated {} script character {:?}",
                    src.to_ascii_uppercase(),
                    m.as_str()
                ));
            }
        }
    }

    if let Some(src_stops) = language_stopwords(&src) {
        let empty = HashSet::new();
        let dst_stops = language_stopwords(&dst).unwrap_or(&empty);
        let mut hits: Vec<String> = Vec::new();
        let mut has_contraction = false;

        for m in word_re().find_iter(plain_text) {
            let w = m.as_str().to_lowercase();
            if src_stops.contains(w.as_str()) && !dst_stops.contains(w.as_str()) {
                if w.contains('\'') {
                    has_contraction = true;
                }
                hits.push(w);
            }
        }

        if hits.len() >= 2 || has_contraction {
            let mut dedup_sample: Vec<String> = Vec::new();
            for h in hits {
                if !dedup_sample.contains(&h) {
                    dedup_sample.push(h);
                    if dedup_sample.len() >= 4 {
                        break;
                    }
                }
            }
            return Some(format!(
                "Probable untranslated {} phrase (exclusive stopwords: {})",
                src.to_ascii_uppercase(),
                dedup_sample.join(", ")
            ));
        }
    }

    None
}

pub fn validate_unit(
    unit: &TextUnit,
    batch_name: &str,
    config: &ProjectConfig,
    codec: &GlyphTableCodec,
    combined_re: &Regex,
    speaker_re: Option<&Regex>,
    strict: bool,
) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    let src = &unit.source_text;
    let dst = &unit.translated_text;

    if !src.trim().is_empty() && dst.trim().is_empty() {
        issues.push(ValidationIssue {
            batch: batch_name.to_string(),
            unit_id: unit.id.clone(),
            code: "MISSING_TRANSLATION".to_string(),
            message: "translated_text is empty".to_string(),
            severity: "error".to_string(),
        });
        return issues;
    }

    let flexible: HashSet<&str> = config.flexible_tokens.iter().map(String::as_str).collect();
    let segments_dst = split_subruns(dst, combined_re);
    let plain_parts: Vec<&str> = segments_dst
        .iter()
        .filter(|(is_tok, _)| !*is_tok)
        .map(|(_, s)| *s)
        .collect();
    let plain_dst = plain_parts.join(" ");

    // 1. Forbidden characters outside tokens
    for bad_ch in &config.forbid_chars {
        if !bad_ch.is_empty() && plain_parts.iter().any(|seg| seg.contains(bad_ch.as_str())) {
            let cp = bad_ch.chars().next().unwrap() as u32;
            issues.push(ValidationIssue {
                batch: batch_name.to_string(),
                unit_id: unit.id.clone(),
                code: "FORBIDDEN_CHAR".to_string(),
                message: format!(
                    "Forbidden character {bad_ch:?} (U+{cp:04X}) found outside tokens"
                ),
                severity: "error".to_string(),
            });
        }
    }

    // 2. Ordered control token parity
    let src_tokens = extract_ordered_tokens(src, combined_re, &flexible);
    let dst_tokens = extract_ordered_tokens(dst, combined_re, &flexible);
    if src_tokens != dst_tokens {
        issues.push(ValidationIssue {
            batch: batch_name.to_string(),
            unit_id: unit.id.clone(),
            code: "TOKEN_MISMATCH".to_string(),
            message: format!("Control tokens differ or changed order: expected {src_tokens:?}, got {dst_tokens:?}"),
            severity: "error".to_string(),
        });
    }

    // 3. Balanced brackets/braces check
    if let Some(delim_err) = check_balanced_delimiters(dst, combined_re) {
        issues.push(ValidationIssue {
            batch: batch_name.to_string(),
            unit_id: unit.id.clone(),
            code: "UNBALANCED_BRACKETS".to_string(),
            message: delim_err,
            severity: "error".to_string(),
        });
    }

    // 4. Glyph table & byte capacity checks
    match codec.encode(dst) {
        Err(exc) => {
            issues.push(ValidationIssue {
                batch: batch_name.to_string(),
                unit_id: unit.id.clone(),
                code: "UNMAPPABLE_GLYPH".to_string(),
                message: exc.message,
                severity: "error".to_string(),
            });
        }
        Ok(encoded_dst) => {
            if let Some(max_b) = unit.max_bytes {
                if encoded_dst.len() > max_b {
                    issues.push(ValidationIssue {
                        batch: batch_name.to_string(),
                        unit_id: unit.id.clone(),
                        code: "BYTE_OVERFLOW".to_string(),
                        message: format!(
                            "Encoded length {} bytes exceeds slot max_bytes={max_b}",
                            encoded_dst.len()
                        ),
                        severity: "error".to_string(),
                    });
                }
            }

            if let Some(ref per_run) = unit.per_run_max_bytes {
                if src_tokens == dst_tokens && plain_parts.len() == per_run.len() {
                    for (r_idx, (&dst_run, &max_run_b)) in
                        plain_parts.iter().zip(per_run.iter()).enumerate()
                    {
                        if let Ok(enc_run) = codec.encode(dst_run) {
                            if enc_run.len() > max_run_b {
                                issues.push(ValidationIssue {
                                    batch: batch_name.to_string(),
                                    unit_id: unit.id.clone(),
                                    code: "SUBRUN_BYTE_OVERFLOW".to_string(),
                                    message: format!(
                                        "Sub-run #{} encoded length {}B exceeds fixed sub-slot {}B ({:?})",
                                        r_idx + 1,
                                        enc_run.len(),
                                        max_run_b,
                                        dst_run
                                    ),
                                    severity: "error".to_string(),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // 5. Screen line-width & box-line overflow checks
    let (src_w, src_lines) = measure_screen_boxes(src, config, combined_re, speaker_re);
    let (dst_w, dst_lines) = measure_screen_boxes(dst, config, combined_re, speaker_re);
    let allowed_w = config.screen.max_line_width.max(src_w);
    let allowed_lines = config.screen.max_box_lines.max(src_lines);

    if dst_w > allowed_w {
        issues.push(ValidationIssue {
            batch: batch_name.to_string(),
            unit_id: unit.id.clone(),
            code: "LINE_WIDTH_OVERFLOW".to_string(),
            message: format!("Visible line width {dst_w} exceeds limit {allowed_w}"),
            severity: "error".to_string(),
        });
    }
    if dst_lines > allowed_lines {
        issues.push(ValidationIssue {
            batch: batch_name.to_string(),
            unit_id: unit.id.clone(),
            code: "BOX_LINES_OVERFLOW".to_string(),
            message: format!("Dialogue box has {dst_lines} lines, exceeding limit {allowed_lines}"),
            severity: "error".to_string(),
        });
    }

    // 6. Mid-sentence gap check (`_huecos`)
    if mid_sentence_gap_re().is_match(&plain_dst) && !mid_sentence_gap_re().is_match(src) {
        issues.push(ValidationIssue {
            batch: batch_name.to_string(),
            unit_id: unit.id.clone(),
            code: "MID_SENTENCE_GAP".to_string(),
            message: "Detected >= 4 consecutive spaces mid-sentence (padding hole / hueco)"
                .to_string(),
            severity: "error".to_string(),
        });
    }

    // 7. Source-language leak detection
    if let Some(leak_msg) =
        detect_source_language_leak(&plain_dst, &config.source_lang, &config.target_lang)
    {
        issues.push(ValidationIssue {
            batch: batch_name.to_string(),
            unit_id: unit.id.clone(),
            code: "SOURCE_LANG_LEAK".to_string(),
            message: leak_msg,
            severity: if strict {
                "error".to_string()
            } else {
                "warning".to_string()
            },
        });
    } else if !config.source_lang.eq_ignore_ascii_case(&config.target_lang)
        && dst.trim() == src.trim()
        && word_re().find_iter(&plain_dst).count() >= 4
    {
        issues.push(ValidationIssue {
            batch: batch_name.to_string(),
            unit_id: unit.id.clone(),
            code: "IDENTICAL_LONG_TEXT".to_string(),
            message: "Translated text is identical to multi-word source text".to_string(),
            severity: if strict {
                "error".to_string()
            } else {
                "warning".to_string()
            },
        });
    }

    issues
}

pub fn sorted_translated_batches(proj: &Path) -> Vec<PathBuf> {
    let tdir = proj.join("translated");
    let mut batches: Vec<PathBuf> = fs::read_dir(&tdir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("batch_") && n.ends_with(".json"))
        })
        .collect();
    batches.sort();
    batches
}

pub fn validate_batches(
    project_dir: &Path,
    batch_files: Option<&[PathBuf]>,
    fix: bool,
    strict: bool,
) -> TaResult<Value> {
    let proj = resolve_path(project_dir);
    let (config, codec) = load_project_config_and_codec(&proj)?;
    let combined_re = build_combined_token_regex(&config.token_regex)?;
    let speaker_re = if config.screen.speaker_pattern.is_empty() {
        None
    } else {
        Regex::new(&config.screen.speaker_pattern).ok()
    };

    let targets: Vec<PathBuf> = match batch_files {
        Some(list) if !list.is_empty() => list
            .iter()
            .map(|b| {
                if b.is_absolute() {
                    b.clone()
                } else {
                    proj.join(b)
                }
            })
            .collect(),
        _ => sorted_translated_batches(&proj),
    };

    // Process batches in parallel with rayon while preserving deterministic file order!
    let batch_results: TaResult<Vec<(usize, usize, Vec<ValidationIssue>)>> = targets
        .par_iter()
        .map(|bpath| {
            let bname = bpath
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("batch.json");
            let raw_str = fs::read_to_string(bpath).map_err(|e| TaError::io_error(e, bname))?;
            let mut units: Vec<TextUnit> = serde_json::from_str(&raw_str)
                .map_err(|e| TaError::value_error(format!("Invalid batch JSON in {bname}: {e}")))?;

            let mut modified = false;
            let mut fixed_cnt = 0usize;
            let mut local_issues = Vec::new();

            for unit in &mut units {
                if fix && !unit.translated_text.is_empty() {
                    let fixed_txt = normalize_outside_tokens(&unit.translated_text, &combined_re);
                    if fixed_txt != unit.translated_text {
                        unit.translated_text = fixed_txt;
                        modified = true;
                        fixed_cnt += 1;
                    }
                }
                local_issues.extend(validate_unit(
                    unit,
                    bname,
                    &config,
                    &codec,
                    &combined_re,
                    speaker_re.as_ref(),
                    strict,
                ));
            }

            if modified {
                let out_json = format!("{}\n", serde_json::to_string_pretty(&units).unwrap());
                fs::write(bpath, out_json).map_err(|e| TaError::io_error(e, bname))?;
            }

            Ok((units.len(), fixed_cnt, local_issues))
        })
        .collect();

    let results = batch_results?;
    let mut units_checked = 0usize;
    let mut auto_fixed_units = 0usize;
    let mut all_issues: Vec<ValidationIssue> = Vec::new();

    for (u_cnt, f_cnt, issues) in results {
        units_checked += u_cnt;
        auto_fixed_units += f_cnt;
        all_issues.extend(issues);
    }

    let error_count = all_issues.iter().filter(|i| i.severity == "error").count();
    let warning_count = all_issues.len() - error_count;
    let truncated_issues: Vec<&ValidationIssue> = all_issues.iter().take(200).collect();

    Ok(json!({
        "project_dir": proj.display().to_string(),
        "batches_checked": targets.len(),
        "units_checked": units_checked,
        "auto_fixed_units": auto_fixed_units,
        "error_count": error_count,
        "warning_count": warning_count,
        "passed": error_count == 0,
        "issues": truncated_issues,
    }))
}
