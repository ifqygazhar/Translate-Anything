//! Lossless multi-format extractor, deduplicator, and batch generator.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::bytes::Regex as BytesRegex;
use regex::Regex;
use serde_json::{json, Value};
use walkdir::WalkDir;

use crate::codecs::{decode_hex, hex_island_regex, GlyphTableCodec, WordEndian};
use crate::error::{resolve_path, TaError, TaResult};
use crate::models::{OccurrenceRecord, ProjectConfig, TextUnit};
use crate::recon::{is_rpgmaker_filename, SKIP_DIRS};

const NON_TRANSLATABLE_JSON_KEYS: &[&str] = &[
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
];

const RENPY_SKIP_PREFIXES: &[&str] = &[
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
];

fn asset_like_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(?:https?://|/|[\w./-]+\.(?:png|jpg|jpeg|webp|gif|svg|ogg|wav|mp3|mp4|webm|json|js|ts|bin|bnp|cpk)|#[0-9A-Fa-f]{3,8}|[0-9_.:+-]+)$")
            .unwrap()
    })
}

fn renpy_dialogue_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"^(?P<indent>\s*)(?:(?P<speaker>[A-Za-z_][A-Za-z0-9_]*)\s+)?(?P<quote>"(?:\\.|[^"\\])*")(?P<tail>\s*(?:if\s+.*|with\s+.*|#.*|:)?)$"#)
            .unwrap()
    })
}

fn msg_bracket_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)(\[(?:msg|sel)\s+[^\r\n]*\]\r?\n?)(.*?)(\[end\])").unwrap())
}

fn msg_colon_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?ms)(^[A-Za-z0-9_.-]+:\r?\n)(.*?)(\[end\])").unwrap())
}

pub fn build_combined_token_regex(token_regex: &str) -> TaResult<Regex> {
    let pattern = format!("(?:{}|{})", hex_island_regex().as_str(), token_regex);
    Regex::new(&pattern)
        .map_err(|e| TaError::value_error(format!("Invalid token_regex {token_regex:?}: {e}")))
}

pub fn split_subruns<'a>(text: &'a str, combined_re: &Regex) -> Vec<(bool, &'a str)> {
    let mut out = Vec::new();
    let mut pos = 0;
    for m in combined_re.find_iter(text) {
        if m.start() > pos {
            out.push((false, &text[pos..m.start()]));
        }
        out.push((true, m.as_str()));
        pos = m.end();
    }
    if pos < text.len() {
        out.push((false, &text[pos..]));
    }
    out
}

pub fn compute_per_run_max_bytes(
    text: &str,
    codec: &GlyphTableCodec,
    combined_re: &Regex,
) -> TaResult<Vec<usize>> {
    let mut runs = Vec::new();
    for (is_tok, seg) in split_subruns(text, combined_re) {
        if !is_tok {
            runs.push(codec.encode(seg)?.len());
        }
    }
    Ok(runs)
}

pub fn is_translatable_string(val: &str) -> bool {
    let stripped = val.trim();
    if stripped.is_empty() || asset_like_re().is_match(stripped) {
        return false;
    }
    stripped.chars().any(|ch| {
        ch.is_alphabetic()
            || ('\u{3040}'..='\u{9fff}').contains(&ch)
            || ('\u{ac00}'..='\u{d7af}').contains(&ch)
    })
}

#[derive(Debug, Clone)]
struct RawItem {
    category: String,
    file: String,
    key: String,
    text: String,
    existing_translation: String,
    offset: Option<usize>,
    raw_len: Option<usize>,
    max_bytes: Option<usize>,
    per_run_max_bytes: Option<Vec<usize>>,
    pad_byte_hex: String,
    notes: String,
}

impl RawItem {
    fn simple(category: &str, file: &str, key: String, text: String) -> Self {
        Self {
            category: category.to_string(),
            file: file.to_string(),
            key,
            text,
            existing_translation: String::new(),
            offset: None,
            raw_len: None,
            max_bytes: None,
            per_run_max_bytes: None,
            pad_byte_hex: "00".to_string(),
            notes: String::new(),
        }
    }
}

fn extract_rpgmaker_event_list(
    cmd_list: &[Value],
    base_path: &str,
    raw_items: &mut Vec<RawItem>,
    rel_file: &str,
) {
    for (idx, cmd) in cmd_list.iter().enumerate() {
        let Some(obj) = cmd.as_object() else { continue };
        let Some(code) = obj.get("code").and_then(Value::as_i64) else {
            continue;
        };
        let Some(params) = obj.get("parameters").and_then(Value::as_array) else {
            continue;
        };

        if (code == 401 || code == 405) && !params.is_empty() {
            if let Some(s) = params[0].as_str() {
                if is_translatable_string(s) {
                    raw_items.push(RawItem::simple(
                        "rpgmaker_dialogue",
                        rel_file,
                        format!("{base_path}[{idx}].parameters[0]"),
                        s.to_string(),
                    ));
                }
            }
        } else if code == 101 && params.len() >= 5 {
            if let Some(s) = params[4].as_str() {
                if is_translatable_string(s) {
                    raw_items.push(RawItem::simple(
                        "rpgmaker_speaker",
                        rel_file,
                        format!("{base_path}[{idx}].parameters[4]"),
                        s.to_string(),
                    ));
                }
            }
        } else if code == 102 && !params.is_empty() {
            if let Some(choices) = params[0].as_array() {
                for (c_idx, choice) in choices.iter().enumerate() {
                    if let Some(s) = choice.as_str() {
                        if is_translatable_string(s) {
                            raw_items.push(RawItem::simple(
                                "rpgmaker_choice",
                                rel_file,
                                format!("{base_path}[{idx}].parameters[0][{c_idx}]"),
                                s.to_string(),
                            ));
                        }
                    }
                }
            }
        } else if code == 402 && params.len() >= 2 {
            if let Some(s) = params[1].as_str() {
                if is_translatable_string(s) {
                    raw_items.push(RawItem::simple(
                        "rpgmaker_choice",
                        rel_file,
                        format!("{base_path}[{idx}].parameters[1]"),
                        s.to_string(),
                    ));
                }
            }
        }
    }
}

fn walk_json(
    node: &Value,
    path_expr: &str,
    rel_file: &str,
    is_rpgmaker: bool,
    raw_items: &mut Vec<RawItem>,
) {
    match node {
        Value::Object(map) => {
            if is_rpgmaker {
                if let Some(list_arr) = map.get("list").and_then(Value::as_array) {
                    extract_rpgmaker_event_list(
                        list_arr,
                        &format!("{path_expr}.list"),
                        raw_items,
                        rel_file,
                    );
                }
            }
            for (k, v) in map {
                if is_rpgmaker && k == "list" {
                    continue;
                }
                if NON_TRANSLATABLE_JSON_KEYS.contains(&k.as_str()) {
                    continue;
                }
                let quoted_k = serde_json::to_string(k).unwrap_or_else(|_| format!("\"{k}\""));
                let child_expr = format!("{path_expr}.{quoted_k}");
                match v {
                    Value::String(s) => {
                        if is_translatable_string(s) {
                            raw_items.push(RawItem::simple(
                                if is_rpgmaker {
                                    "rpgmaker_db"
                                } else {
                                    "json_i18n"
                                },
                                rel_file,
                                child_expr,
                                s.clone(),
                            ));
                        }
                    }
                    Value::Object(_) | Value::Array(_) => {
                        walk_json(v, &child_expr, rel_file, is_rpgmaker, raw_items)
                    }
                    _ => {}
                }
            }
        }
        Value::Array(arr) => {
            for (idx, item) in arr.iter().enumerate() {
                let child_expr = format!("{path_expr}[{idx}]");
                match item {
                    Value::String(s) => {
                        if is_translatable_string(s) {
                            raw_items.push(RawItem::simple(
                                if is_rpgmaker {
                                    "rpgmaker_db"
                                } else {
                                    "json_i18n"
                                },
                                rel_file,
                                child_expr,
                                s.clone(),
                            ));
                        }
                    }
                    Value::Object(_) | Value::Array(_) => {
                        walk_json(item, &child_expr, rel_file, is_rpgmaker, raw_items)
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn split_lines_keepends(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    for (idx, ch) in s.char_indices() {
        if ch == '\n' {
            out.push(&s[start..=idx]);
            start = idx + 1;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

fn extract_po_file(
    file_path: &Path,
    rel_file: &str,
    raw_items: &mut Vec<RawItem>,
) -> TaResult<Vec<Value>> {
    let content = fs::read_to_string(file_path).map_err(|e| TaError::io_error(e, rel_file))?;
    let lines = split_lines_keepends(&content);
    let mut blocks: Vec<Value> = Vec::new();
    let mut cur_lines: Vec<&str> = Vec::new();

    let mut flush_block = |block_lines: &[&str], idx: usize| {
        let raw_block = block_lines.concat();
        if raw_block.trim().is_empty() {
            blocks.push(json!({"type": "raw", "raw": raw_block}));
            return;
        }
        let mut msgid_parts: Vec<String> = Vec::new();
        let mut msgstr_parts: Vec<String> = Vec::new();
        let mut state: Option<&str> = None;
        let mut has_msgid = false;
        let mut has_msgstr = false;

        for ln in block_lines {
            let s = ln.trim();
            if let Some(rest) = s.strip_prefix("msgid ") {
                has_msgid = true;
                state = Some("msgid");
                if let Ok(val) = serde_json::from_str::<String>(rest.trim()) {
                    msgid_parts.push(val);
                }
            } else if let Some(rest) = s.strip_prefix("msgstr ") {
                has_msgstr = true;
                state = Some("msgstr");
                if let Ok(val) = serde_json::from_str::<String>(rest.trim()) {
                    msgstr_parts.push(val);
                }
            } else if s.starts_with('"') && s.ends_with('"') && state.is_some() {
                if let Ok(val) = serde_json::from_str::<String>(s) {
                    if state == Some("msgid") {
                        msgid_parts.push(val);
                    } else {
                        msgstr_parts.push(val);
                    }
                }
            } else {
                state = None;
            }
        }

        let msgid_val = msgid_parts.concat();
        let msgstr_val = msgstr_parts.concat();
        if has_msgid && has_msgstr && !msgid_val.is_empty() {
            let key = format!("entry_{idx:05}");
            blocks.push(json!({
                "type": "entry",
                "key": key,
                "raw": raw_block,
                "msgid": msgid_val,
                "msgstr": msgstr_val,
            }));
            let mut item = RawItem::simple("gettext_po", rel_file, key, msgid_val.clone());
            if msgstr_val != msgid_val {
                item.existing_translation = msgstr_val;
            }
            raw_items.push(item);
        } else {
            blocks.push(json!({"type": "raw", "raw": raw_block}));
        }
    };

    let mut b_idx = 0usize;
    for ln in lines {
        if ln.trim().is_empty() && !cur_lines.is_empty() {
            flush_block(&cur_lines, b_idx);
            b_idx += 1;
            flush_block(&[ln], b_idx);
            b_idx += 1;
            cur_lines.clear();
        } else {
            cur_lines.push(ln);
        }
    }
    if !cur_lines.is_empty() {
        flush_block(&cur_lines, b_idx);
    }
    Ok(blocks)
}

fn extract_srt_file(
    file_path: &Path,
    rel_file: &str,
    raw_items: &mut Vec<RawItem>,
) -> TaResult<Vec<Value>> {
    static SEP_RE: OnceLock<Regex> = OnceLock::new();
    let sep_re = SEP_RE.get_or_init(|| Regex::new(r"\r?\n\r?\n+").unwrap());

    let raw_content = fs::read_to_string(file_path).map_err(|e| TaError::io_error(e, rel_file))?;
    let content = raw_content.strip_prefix('\u{feff}').unwrap_or(&raw_content);

    let mut parts: Vec<(bool, &str)> = Vec::new();
    let mut pos = 0usize;
    for m in sep_re.find_iter(content) {
        if m.start() > pos {
            parts.push((false, &content[pos..m.start()]));
        }
        parts.push((true, m.as_str()));
        pos = m.end();
    }
    if pos < content.len() {
        parts.push((false, &content[pos..]));
    }

    let mut cues_meta = Vec::new();
    let mut cue_num = 0usize;

    for (is_sep, part) in parts {
        if is_sep || part.trim().is_empty() {
            cues_meta.push(json!({"type": "sep", "raw": part}));
            continue;
        }
        let lines: Vec<&str> = part.lines().collect();
        if lines.len() >= 2 && lines[1].contains("-->") {
            cue_num += 1;
            let key = format!("cue_{cue_num:05}");
            let text_body = lines[2..].join("\n");
            cues_meta.push(json!({
                "type": "cue",
                "key": key,
                "index_line": lines[0],
                "time_line": lines[1],
                "text": text_body,
            }));
            if is_translatable_string(&text_body) {
                raw_items.push(RawItem::simple("srt_subtitle", rel_file, key, text_body));
            }
        } else {
            cues_meta.push(json!({"type": "sep", "raw": part}));
        }
    }
    Ok(cues_meta)
}

fn extract_rpy_file(
    file_path: &Path,
    rel_file: &str,
    raw_items: &mut Vec<RawItem>,
) -> TaResult<Vec<Value>> {
    let content = fs::read_to_string(file_path).map_err(|e| TaError::io_error(e, rel_file))?;
    let lines = split_lines_keepends(&content);
    let mut records = Vec::new();
    let dlg_re = renpy_dialogue_re();

    for (idx, line) in lines.iter().enumerate() {
        let stripped = line.trim_start();
        if stripped.is_empty() || RENPY_SKIP_PREFIXES.iter().any(|p| stripped.starts_with(p)) {
            records.push(json!({"type": "raw", "raw": line}));
            continue;
        }
        let trimmed_eol = line.trim_end_matches(&['\r', '\n'][..]);
        let eol = &line[trimmed_eol.len()..];
        if let Some(caps) = dlg_re.captures(trimmed_eol) {
            let quote = caps.name("quote").unwrap().as_str();
            if let Ok(unquoted) = serde_json::from_str::<String>(quote) {
                if is_translatable_string(&unquoted) {
                    let key = format!("line_{:05}", idx + 1);
                    let indent = caps.name("indent").map(|m| m.as_str()).unwrap_or("");
                    let speaker = caps.name("speaker").map(|m| m.as_str()).unwrap_or("");
                    let tail = caps.name("tail").map(|m| m.as_str()).unwrap_or("");
                    records.push(json!({
                        "type": "dialogue",
                        "key": key,
                        "indent": indent,
                        "speaker": speaker,
                        "tail": tail,
                        "eol": eol,
                        "text": unquoted,
                    }));
                    let mut item = RawItem::simple("renpy_dialogue", rel_file, key, unquoted);
                    if !speaker.is_empty() {
                        item.notes = format!("speaker={speaker}");
                    }
                    raw_items.push(item);
                    continue;
                }
            }
        }
        records.push(json!({"type": "raw", "raw": line}));
    }
    Ok(records)
}

fn extract_msg_file(
    file_path: &Path,
    rel_file: &str,
    raw_items: &mut Vec<RawItem>,
) -> TaResult<Value> {
    let content = fs::read_to_string(file_path).map_err(|e| TaError::io_error(e, rel_file))?;
    let b_re = msg_bracket_re();
    let pattern = if b_re.is_match(&content) {
        b_re
    } else {
        msg_colon_re()
    };

    let mut segments = Vec::new();
    let mut pos = 0usize;
    let mut idx = 0usize;
    for caps in pattern.captures_iter(&content) {
        let m_all = caps.get(0).unwrap();
        if m_all.start() > pos {
            segments.push(json!({"type": "raw", "raw": &content[pos..m_all.start()]}));
        }
        idx += 1;
        let header = caps.get(1).unwrap().as_str();
        let body = caps.get(2).unwrap().as_str();
        let footer = caps.get(3).unwrap().as_str();
        let first_line = header.trim().lines().next().unwrap_or("");
        let clean_key = first_line.trim_matches(&['[', ']', ' ', ':'][..]);
        let key = if clean_key.is_empty() {
            format!("msg_{idx:05}")
        } else {
            clean_key.to_string()
        };
        segments.push(json!({
            "type": "msg",
            "key": key,
            "header": header,
            "body": body,
            "footer": footer,
        }));
        if is_translatable_string(body) {
            raw_items.push(RawItem::simple(
                "script_msg",
                rel_file,
                key,
                body.to_string(),
            ));
        }
        pos = m_all.end();
    }
    if pos < content.len() {
        segments.push(json!({"type": "raw", "raw": &content[pos..]}));
    }
    Ok(json!({"segments": segments}))
}

fn extract_binspec_file(
    spec_path: &Path,
    base_dir: &Path,
    codec: &GlyphTableCodec,
    combined_re: &Regex,
    raw_items: &mut Vec<RawItem>,
) -> TaResult<Vec<Value>> {
    let spec_str = fs::read_to_string(spec_path)
        .map_err(|e| TaError::io_error(e, &spec_path.display().to_string()))?;
    let spec_data: Value = serde_json::from_str(&spec_str)
        .map_err(|e| TaError::value_error(format!("Invalid binspec JSON: {e}")))?;
    let files_list = match spec_data {
        Value::Array(arr) => arr,
        other => vec![other],
    };

    let mut manifest_records = Vec::new();
    let spec_parent = spec_path.parent().unwrap_or_else(|| Path::new("."));

    for fdesc in files_list {
        let bin_rel = fdesc
            .get("file")
            .and_then(Value::as_str)
            .ok_or_else(|| TaError::value_error("Missing 'file' key in binspec"))?;
        let bin_path = fs::canonicalize(spec_parent.join(bin_rel))
            .map_err(|e| TaError::io_error(e, &spec_parent.join(bin_rel).display().to_string()))?;
        let raw_bytes = fs::read(&bin_path)
            .map_err(|e| TaError::io_error(e, &bin_path.display().to_string()))?;
        let rel_key = bin_path
            .strip_prefix(base_dir)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| bin_path.file_name().unwrap().to_string_lossy().to_string());

        manifest_records.push(json!({
            "rel_file": rel_key,
            "source_abs": bin_path.display().to_string(),
            "format": "binary_fixed",
        }));

        if let Some(entries) = fdesc.get("entries").and_then(Value::as_array) {
            for entry in entries {
                let entry_id = entry
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| TaError::value_error("Missing 'id' in binspec entry"))?
                    .to_string();
                let offset = entry
                    .get("offset")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| TaError::value_error("Missing 'offset' in binspec entry"))?
                    as usize;
                let raw_len = entry
                    .get("raw_len")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| TaError::value_error("Missing 'raw_len' in binspec entry"))?
                    as usize;
                let pad_hex = entry
                    .get("pad_byte_hex")
                    .and_then(Value::as_str)
                    .unwrap_or("00")
                    .to_string();
                let pad_bytes = decode_hex(&pad_hex)?;
                if offset + raw_len > raw_bytes.len() {
                    return Err(TaError::value_error(format!(
                        "Binspec slot {entry_id} (0x{offset:X}+{raw_len}) exceeds file size {}",
                        raw_bytes.len()
                    )));
                }
                let slot_bytes = &raw_bytes[offset..offset + raw_len];
                let plen = pad_bytes.len().max(1);
                let mut trimmed_end = slot_bytes.len();
                while trimmed_end >= plen
                    && slot_bytes[trimmed_end - plen..trimmed_end] == pad_bytes[..]
                {
                    trimmed_end -= plen;
                }
                let trimmed = &slot_bytes[..trimmed_end];
                let decoded_text = codec.decode(trimmed);
                let mut per_run = compute_per_run_max_bytes(&decoded_text, codec, combined_re)?;
                if let Some(last) = per_run.last_mut() {
                    *last += raw_len - trimmed.len();
                }

                raw_items.push(RawItem {
                    category: "binary_fixed".to_string(),
                    file: rel_key.clone(),
                    key: entry_id,
                    text: decoded_text,
                    existing_translation: String::new(),
                    offset: Some(offset),
                    raw_len: Some(raw_len),
                    max_bytes: Some(raw_len),
                    per_run_max_bytes: Some(per_run),
                    pad_byte_hex: pad_hex,
                    notes: String::new(),
                });
            }
        }
    }
    Ok(manifest_records)
}

fn scan_raw_binary_file(
    bin_path: &Path,
    rel_file: &str,
    codec: &GlyphTableCodec,
    combined_re: &Regex,
    raw_items: &mut Vec<RawItem>,
) -> TaResult<()> {
    let data = fs::read(bin_path).map_err(|e| TaError::io_error(e, rel_file))?;
    let (pattern, pad_hex, term_len) = if codec.encoding == "utf-16le" {
        (
            BytesRegex::new(r"(?:[\x20-\x7e]\x00){4,}(?:\x00\x00)+").unwrap(),
            "0000",
            2usize,
        )
    } else {
        (
            BytesRegex::new(r"[\x20-\x7e]{4,}\x00+").unwrap(),
            "00",
            1usize,
        )
    };
    let pad_b = decode_hex(pad_hex)?;

    for (idx, m) in pattern.find_iter(&data).enumerate() {
        let slot_start = m.start();
        let total_span = m.end() - m.start();
        if total_span <= term_len {
            continue;
        }
        let usable_len = total_span - term_len;
        let raw_slot = &data[slot_start..slot_start + usable_len];
        let mut trimmed_end = raw_slot.len();
        while trimmed_end >= pad_b.len()
            && raw_slot[trimmed_end - pad_b.len()..trimmed_end] == pad_b[..]
        {
            trimmed_end -= pad_b.len();
        }
        let trimmed = &raw_slot[..trimmed_end];
        let text = codec.decode(trimmed);
        if !is_translatable_string(&text) {
            continue;
        }
        let mut per_run = compute_per_run_max_bytes(&text, codec, combined_re)?;
        if let Some(last) = per_run.last_mut() {
            *last += usable_len - trimmed.len();
        }
        raw_items.push(RawItem {
            category: "binary_fixed".to_string(),
            file: rel_file.to_string(),
            key: format!("off_0x{slot_start:06X}_{idx:04}"),
            text,
            existing_translation: String::new(),
            offset: Some(slot_start),
            raw_len: Some(usable_len),
            max_bytes: Some(usable_len),
            per_run_max_bytes: Some(per_run),
            pad_byte_hex: pad_hex.to_string(),
            notes: String::new(),
        });
    }
    Ok(())
}

pub fn load_project_config_and_codec(proj: &Path) -> TaResult<(ProjectConfig, GlyphTableCodec)> {
    let cfg_path = proj.join("translate_anything.json");
    if !cfg_path.exists() {
        return Err(TaError::file_not_found(format!(
            "Missing translate_anything.json in {}",
            proj.display()
        )));
    }
    let cfg_str = fs::read_to_string(&cfg_path)
        .map_err(|e| TaError::io_error(e, &cfg_path.display().to_string()))?;
    let config: ProjectConfig = serde_json::from_str(&cfg_str)
        .map_err(|e| TaError::value_error(format!("Invalid config JSON: {e}")))?;
    let glyph_path: Option<PathBuf> = config.glyph_table_path.as_ref().map(|rel| proj.join(rel));
    let codec = GlyphTableCodec::new(&config.encoding, glyph_path.as_deref(), WordEndian::Little)?;
    Ok((config, codec))
}

pub fn extract_project(project_dir: &Path, input_path: &Path) -> TaResult<Value> {
    let proj = resolve_path(project_dir);
    if !proj.join("translate_anything.json").exists() {
        return Err(TaError::file_not_found(format!(
            "Missing translate_anything.json in {}. Run `init` first.",
            proj.display()
        )));
    }
    let (config, codec) = load_project_config_and_codec(&proj)?;
    let combined_re = build_combined_token_regex(&config.token_regex)?;

    let src_target = resolve_path(input_path);
    if !src_target.exists() {
        return Err(TaError::file_not_found(format!(
            "Input path not found: {}",
            src_target.display()
        )));
    }

    let extracted_dir = proj.join("extracted");
    let ast_dir = extracted_dir.join("ast");
    let batches_dir = proj.join("batches");
    let translated_dir = proj.join("translated");
    for d in [&extracted_dir, &ast_dir, &batches_dir, &translated_dir] {
        fs::create_dir_all(d).map_err(|e| TaError::io_error(e, &d.display().to_string()))?;
    }

    if let Ok(entries) = fs::read_dir(&batches_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("batch_") && n.ends_with(".json"))
            {
                let _ = fs::remove_file(p);
            }
        }
    }

    let base_dir = if src_target.is_dir() {
        src_target.clone()
    } else {
        src_target
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    };

    let mut files_to_process = Vec::new();
    if src_target.is_file() {
        files_to_process.push(src_target.clone());
    } else {
        for entry in WalkDir::new(&src_target).into_iter().filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_str().unwrap_or("");
            !SKIP_DIRS.contains(&name)
        }) {
            let entry = entry.map_err(|e| TaError::runtime_error(e.to_string()))?;
            if entry.file_type().is_file() {
                files_to_process.push(entry.into_path());
            }
        }
        files_to_process.sort();
    }

    let mut raw_items: Vec<RawItem> = Vec::new();
    let mut sources_manifest: Vec<Value> = Vec::new();

    for fpath in files_to_process {
        let rel_file = fpath
            .strip_prefix(&base_dir)
            .unwrap_or(&fpath)
            .to_string_lossy()
            .replace('\\', "/");
        let fname = fpath.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let ext = fpath
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| format!(".{}", s.to_ascii_lowercase()))
            .unwrap_or_default();

        if fname.ends_with(".binspec.json") {
            let bin_recs =
                extract_binspec_file(&fpath, &base_dir, &codec, &combined_re, &mut raw_items)?;
            sources_manifest.extend(bin_recs);
        } else if ext == ".json" {
            let raw_str =
                fs::read_to_string(&fpath).map_err(|e| TaError::io_error(e, &rel_file))?;
            let data: Value = serde_json::from_str(&raw_str)
                .map_err(|e| TaError::value_error(format!("Invalid JSON in {rel_file}: {e}")))?;
            let is_rpgm = is_rpgmaker_filename(fname);
            walk_json(&data, "$", &rel_file, is_rpgm, &mut raw_items);
            sources_manifest.push(json!({"rel_file": rel_file, "source_abs": fpath.display().to_string(), "format": "json"}));
        } else if ext == ".po" || ext == ".pot" {
            let blocks = extract_po_file(&fpath, &rel_file, &mut raw_items)?;
            let ast_file = ast_dir.join(format!("{rel_file}.ast.json"));
            if let Some(p) = ast_file.parent() {
                fs::create_dir_all(p)
                    .map_err(|e| TaError::io_error(e, &p.display().to_string()))?;
            }
            fs::write(&ast_file, serde_json::to_string_pretty(&blocks).unwrap())
                .map_err(|e| TaError::io_error(e, &rel_file))?;
            sources_manifest.push(json!({"rel_file": rel_file, "source_abs": fpath.display().to_string(), "format": "po"}));
        } else if ext == ".srt" {
            let cues = extract_srt_file(&fpath, &rel_file, &mut raw_items)?;
            let ast_file = ast_dir.join(format!("{rel_file}.ast.json"));
            if let Some(p) = ast_file.parent() {
                fs::create_dir_all(p)
                    .map_err(|e| TaError::io_error(e, &p.display().to_string()))?;
            }
            fs::write(&ast_file, serde_json::to_string_pretty(&cues).unwrap())
                .map_err(|e| TaError::io_error(e, &rel_file))?;
            sources_manifest.push(json!({"rel_file": rel_file, "source_abs": fpath.display().to_string(), "format": "srt"}));
        } else if ext == ".rpy" {
            let records = extract_rpy_file(&fpath, &rel_file, &mut raw_items)?;
            let ast_file = ast_dir.join(format!("{rel_file}.ast.json"));
            if let Some(p) = ast_file.parent() {
                fs::create_dir_all(p)
                    .map_err(|e| TaError::io_error(e, &p.display().to_string()))?;
            }
            fs::write(&ast_file, serde_json::to_string_pretty(&records).unwrap())
                .map_err(|e| TaError::io_error(e, &rel_file))?;
            sources_manifest.push(json!({"rel_file": rel_file, "source_abs": fpath.display().to_string(), "format": "rpy"}));
        } else if ext == ".msg" {
            let msg_ast = extract_msg_file(&fpath, &rel_file, &mut raw_items)?;
            let ast_file = ast_dir.join(format!("{rel_file}.ast.json"));
            if let Some(p) = ast_file.parent() {
                fs::create_dir_all(p)
                    .map_err(|e| TaError::io_error(e, &p.display().to_string()))?;
            }
            fs::write(&ast_file, serde_json::to_string_pretty(&msg_ast).unwrap())
                .map_err(|e| TaError::io_error(e, &rel_file))?;
            sources_manifest.push(json!({"rel_file": rel_file, "source_abs": fpath.display().to_string(), "format": "msg"}));
        } else if matches!(ext.as_str(), ".bin" | ".dat" | ".elf" | ".ovl") {
            let canon_str = fpath.display().to_string();
            if sources_manifest
                .iter()
                .any(|m| m.get("source_abs").and_then(Value::as_str) == Some(canon_str.as_str()))
            {
                continue;
            }
            scan_raw_binary_file(&fpath, &rel_file, &codec, &combined_re, &mut raw_items)?;
            sources_manifest.push(
                json!({"rel_file": rel_file, "source_abs": canon_str, "format": "binary_fixed"}),
            );
        } else if src_target.is_dir() {
            sources_manifest.push(json!({
                "rel_file": rel_file,
                "source_abs": fpath.display().to_string(),
                "format": "passthrough",
            }));
        }
    }

    let mut units: Vec<TextUnit> = Vec::new();
    let mut dedup_idx: HashMap<(String, isize), usize> = HashMap::new();
    let mut occurrences: Vec<OccurrenceRecord> = Vec::with_capacity(raw_items.len());

    for (idx, item) in raw_items.iter().enumerate() {
        let run_count = item
            .per_run_max_bytes
            .as_ref()
            .map_or(-1isize, |v| v.len() as isize);
        let key_tuple = (item.text.clone(), run_count);

        let prev_txt = if idx > 0 && raw_items[idx - 1].file == item.file {
            raw_items[idx - 1].text.chars().take(120).collect()
        } else {
            String::new()
        };
        let next_txt = if idx + 1 < raw_items.len() && raw_items[idx + 1].file == item.file {
            raw_items[idx + 1].text.chars().take(120).collect()
        } else {
            String::new()
        };

        let unit_id = if let Some(&u_pos) = dedup_idx.get(&key_tuple) {
            let unit = &mut units[u_pos];
            unit.count += 1;
            if let Some(cand_max) = item.max_bytes {
                unit.max_bytes = Some(unit.max_bytes.map_or(cand_max, |cur| cur.min(cand_max)));
            }
            if let Some(ref pr) = item.per_run_max_bytes {
                match unit.per_run_max_bytes {
                    None => unit.per_run_max_bytes = Some(pr.clone()),
                    Some(ref mut existing) => {
                        for (a, &b) in existing.iter_mut().zip(pr.iter()) {
                            *a = (*a).min(b);
                        }
                    }
                }
            }
            unit.id.clone()
        } else {
            let uid = format!("u_{:05}", units.len() + 1);
            dedup_idx.insert(key_tuple, units.len());
            units.push(TextUnit {
                id: uid.clone(),
                category: item.category.clone(),
                sample_file: item.file.clone(),
                sample_key: item.key.clone(),
                count: 1,
                source_text: item.text.clone(),
                translated_text: item.existing_translation.clone(),
                max_bytes: item.max_bytes,
                per_run_max_bytes: item.per_run_max_bytes.clone(),
                context_prev: prev_txt,
                context_next: next_txt,
                notes: item.notes.clone(),
            });
            uid
        };

        occurrences.push(OccurrenceRecord {
            file: item.file.clone(),
            key: item.key.clone(),
            unit_id,
            offset: item.offset,
            raw_len: item.raw_len,
            pad_byte_hex: item.pad_byte_hex.clone(),
        });
    }

    let batch_size = config.batch_size.max(1);
    let mut batch_manifest = Vec::new();
    for (chunk_idx, chunk) in units.chunks(batch_size).enumerate() {
        let batch_name = format!("batch_{:03}.json", chunk_idx + 1);
        let batch_path = batches_dir.join(&batch_name);
        let serialized = format!("{}\n", serde_json::to_string_pretty(chunk).unwrap());
        fs::write(&batch_path, &serialized).map_err(|e| TaError::io_error(e, &batch_name))?;
        let trans_path = translated_dir.join(&batch_name);
        if !trans_path.exists() {
            fs::write(&trans_path, &serialized).map_err(|e| TaError::io_error(e, &batch_name))?;
        }
        batch_manifest.push(json!({
            "batch": batch_name,
            "unit_count": chunk.len(),
            "first_id": chunk.first().unwrap().id,
            "last_id": chunk.last().unwrap().id,
        }));
    }

    fs::write(
        extracted_dir.join("occurrences.json"),
        format!("{}\n", serde_json::to_string_pretty(&occurrences).unwrap()),
    )
    .map_err(|e| TaError::io_error(e, "occurrences.json"))?;

    fs::write(
        extracted_dir.join("sources_manifest.json"),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&json!({
                "input_path": src_target.display().to_string(),
                "input_is_dir": src_target.is_dir(),
                "base_dir": base_dir.display().to_string(),
                "sources": sources_manifest,
            }))
            .unwrap()
        ),
    )
    .map_err(|e| TaError::io_error(e, "sources_manifest.json"))?;

    fs::write(
        extracted_dir.join("batches_manifest.json"),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&batch_manifest).unwrap()
        ),
    )
    .map_err(|e| TaError::io_error(e, "batches_manifest.json"))?;

    Ok(json!({
        "project_dir": proj.display().to_string(),
        "input_path": src_target.display().to_string(),
        "total_occurrences": occurrences.len(),
        "unique_units": units.len(),
        "batches_created": batch_manifest.len(),
        "sources_count": sources_manifest.len(),
    }))
}
