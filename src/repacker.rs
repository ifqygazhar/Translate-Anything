//! Pre-flight gated lossless repacker + `flate2` / `7z` ultra-gzip slot compressor.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use flate2::write::GzEncoder;
use flate2::Compression;
use regex::Regex;
use serde_json::{json, Value};

use crate::codecs::decode_hex;
use crate::error::{resolve_path, TaError, TaResult};
use crate::extractor::load_project_config_and_codec;
use crate::models::{OccurrenceRecord, TextUnit};
use crate::validator::{sorted_translated_batches, validate_batches};
use crate::watermark::apply_watermark;

#[derive(Debug, Clone)]
enum PathStep {
    Key(String),
    Index(usize),
}

fn json_path_token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"\."((?:\\.|[^"\\])*)"|\.([A-Za-z_][A-Za-z0-9_]*)|\[(\d+)\]"#).unwrap()
    })
}

fn parse_json_path(path_expr: &str) -> TaResult<Vec<PathStep>> {
    if !path_expr.starts_with('$') {
        return Err(TaError::value_error(format!(
            "Invalid JSON path expression: {path_expr:?}"
        )));
    }
    let mut steps = Vec::new();
    for caps in json_path_token_re().captures_iter(&path_expr[1..]) {
        if let Some(m1) = caps.get(1) {
            let unescaped: String = serde_json::from_str(&format!("\"{}\"", m1.as_str()))
                .map_err(|e| TaError::value_error(format!("Invalid JSON key escape: {e}")))?;
            steps.push(PathStep::Key(unescaped));
        } else if let Some(m2) = caps.get(2) {
            steps.push(PathStep::Key(m2.as_str().to_string()));
        } else if let Some(m3) = caps.get(3) {
            let idx: usize = m3
                .as_str()
                .parse()
                .map_err(|_| TaError::value_error("Invalid array index"))?;
            steps.push(PathStep::Index(idx));
        }
    }
    Ok(steps)
}

fn set_json_path(root: &mut Value, path_expr: &str, value: &str) -> TaResult<()> {
    let steps = parse_json_path(path_expr)?;
    if steps.is_empty() {
        return Err(TaError::value_error(
            "Cannot overwrite root node directly without key steps",
        ));
    }
    let mut cur = root;
    for step in &steps[..steps.len() - 1] {
        cur = match step {
            PathStep::Key(k) => cur.get_mut(k.as_str()).ok_or_else(|| {
                TaError::key_error(format!("Missing JSON key {k:?} in {path_expr}"))
            })?,
            PathStep::Index(idx) => cur.get_mut(*idx).ok_or_else(|| {
                TaError::key_error(format!("Missing JSON index {idx} in {path_expr}"))
            })?,
        };
    }
    match steps.last().unwrap() {
        PathStep::Key(k) => {
            let obj = cur
                .as_object_mut()
                .ok_or_else(|| TaError::value_error("Expected JSON object at leaf parent"))?;
            obj.insert(k.clone(), Value::String(value.to_string()));
        }
        PathStep::Index(idx) => {
            let arr = cur
                .as_array_mut()
                .ok_or_else(|| TaError::value_error("Expected JSON array at leaf parent"))?;
            if *idx >= arr.len() {
                return Err(TaError::key_error(format!("Index {idx} out of bounds")));
            }
            arr[*idx] = Value::String(value.to_string());
        }
    }
    Ok(())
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

fn format_po_msgstr(text: &str) -> String {
    if !text.contains('\n') {
        return format!("msgstr {}\n", serde_json::to_string(text).unwrap());
    }
    let mut out = String::from("msgstr \"\"\n");
    for p in split_lines_keepends(text) {
        out.push_str(&format!("{}\n", serde_json::to_string(p).unwrap()));
    }
    out
}

fn replace_po_msgstr_in_block(raw_block: &str, new_msgstr: &str) -> String {
    let mut out = String::new();
    let mut in_msgstr = false;
    let mut replaced = false;
    for ln in split_lines_keepends(raw_block) {
        let s = ln.trim();
        if s.starts_with("msgstr ") {
            in_msgstr = true;
            if !replaced {
                out.push_str(&format_po_msgstr(new_msgstr));
                replaced = true;
            }
            continue;
        }
        if in_msgstr && s.starts_with('"') && s.ends_with('"') {
            continue;
        }
        in_msgstr = false;
        out.push_str(ln);
    }
    if !replaced {
        out.push_str(&format_po_msgstr(new_msgstr));
    }
    out
}

pub fn compress_gzip_for_slot(payload: &[u8], max_slot_bytes: usize) -> TaResult<Vec<u8>> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::best());
    enc.write_all(payload)
        .map_err(|e| TaError::runtime_error(format!("Gzip encode failed: {e}")))?;
    let std_gz = enc
        .finish()
        .map_err(|e| TaError::runtime_error(format!("Gzip finish failed: {e}")))?;
    if std_gz.len() <= max_slot_bytes {
        return Ok(std_gz);
    }

    for bin_name in ["7z", "7za"] {
        if Command::new(bin_name).arg("--help").output().is_ok() {
            let tmp_dir = std::env::temp_dir().join(format!(
                "ta_gz_{}_{}",
                std::process::id(),
                payload.len()
            ));
            let _ = fs::remove_dir_all(&tmp_dir);
            fs::create_dir_all(&tmp_dir).map_err(|e| TaError::io_error(e, "temp_dir"))?;
            let raw_p = tmp_dir.join("slot.bin");
            let gz_p = tmp_dir.join("slot.bin.gz");
            fs::write(&raw_p, payload).map_err(|e| TaError::io_error(e, "slot.bin"))?;
            let status = Command::new(bin_name)
                .args(["a", "-tgzip", "-mx=9", "-mpass=15", "-mfb=258"])
                .arg(&gz_p)
                .arg(&raw_p)
                .output();
            let result = match status {
                Ok(o) if o.status.success() && gz_p.exists() => {
                    let ultra_gz =
                        fs::read(&gz_p).map_err(|e| TaError::io_error(e, "slot.bin.gz"))?;
                    if ultra_gz.len() <= max_slot_bytes {
                        Ok(ultra_gz)
                    } else {
                        Err(TaError::overflow_error(format!(
                            "Compressed gzip size ({}B even with 7z ultra) exceeds slot limit ({max_slot_bytes}B)",
                            ultra_gz.len()
                        )))
                    }
                }
                _ => Err(TaError::runtime_error("7z gzip compression failed")),
            };
            let _ = fs::remove_dir_all(&tmp_dir);
            return result;
        }
    }

    Err(TaError::overflow_error(format!(
        "Compressed gzip size ({}B) exceeds slot limit ({max_slot_bytes}B) and `7z` is not installed",
        std_gz.len()
    )))
}

fn load_translated_units(proj: &Path) -> TaResult<HashMap<String, TextUnit>> {
    let mut unit_map = HashMap::new();
    for bpath in sorted_translated_batches(proj) {
        let raw_str = fs::read_to_string(&bpath)
            .map_err(|e| TaError::io_error(e, &bpath.display().to_string()))?;
        let units: Vec<TextUnit> = serde_json::from_str(&raw_str)
            .map_err(|e| TaError::value_error(format!("Invalid batch JSON: {e}")))?;
        for u in units {
            unit_map.insert(u.id.clone(), u);
        }
    }
    Ok(unit_map)
}

pub fn repack_project(
    project_dir: &Path,
    output_path: Option<&Path>,
    force: bool,
    external_repack_cmd: Option<&str>,
    watermark_override: Option<&str>,
    no_watermark: bool,
) -> TaResult<Value> {
    let proj = resolve_path(project_dir);
    if !proj.join("translate_anything.json").exists() {
        return Err(TaError::file_not_found(format!(
            "Missing translate_anything.json in {}",
            proj.display()
        )));
    }

    if !force {
        let val_report = validate_batches(&proj, None, false, true)?;
        let passed = val_report
            .get("passed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !passed {
            let err_cnt = val_report
                .get("error_count")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let sample = val_report
                .get("issues")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .cloned()
                .unwrap_or(json!({}));
            return Err(TaError::value_error(format!(
                "Pre-repack strict validation failed with {err_cnt} error(s). First error: {sample}. Fix errors or pass force=True."
            )));
        }
    }

    let (config, codec) = load_project_config_and_codec(&proj)?;
    let extracted_dir = proj.join("extracted");
    let manifest_str = fs::read_to_string(extracted_dir.join("sources_manifest.json"))
        .map_err(|e| TaError::io_error(e, "sources_manifest.json"))?;
    let manifest: Value = serde_json::from_str(&manifest_str)
        .map_err(|e| TaError::value_error(format!("Invalid manifest: {e}")))?;

    let occ_str = fs::read_to_string(extracted_dir.join("occurrences.json"))
        .map_err(|e| TaError::io_error(e, "occurrences.json"))?;
    let occurrences: Vec<OccurrenceRecord> = serde_json::from_str(&occ_str)
        .map_err(|e| TaError::value_error(format!("Invalid occurrences: {e}")))?;
    let unit_map = load_translated_units(&proj)?;

    let mut occ_by_file: HashMap<String, Vec<&OccurrenceRecord>> = HashMap::new();
    for occ in &occurrences {
        occ_by_file.entry(occ.file.clone()).or_default().push(occ);
    }

    let input_is_dir = manifest
        .get("input_is_dir")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let sources = manifest
        .get("sources")
        .and_then(Value::as_array)
        .ok_or_else(|| TaError::value_error("Missing sources array in manifest"))?;

    let out_root: PathBuf = match output_path {
        Some(p) => resolve_path(p),
        None => proj.join("repacked"),
    };

    let mut rebuilt_files = 0usize;
    let mut patched_occurrences = 0usize;

    for src_meta in sources {
        let rel_file = src_meta
            .get("rel_file")
            .and_then(Value::as_str)
            .unwrap_or("");
        let src_abs = PathBuf::from(
            src_meta
                .get("source_abs")
                .and_then(Value::as_str)
                .unwrap_or(""),
        );
        let fmt = src_meta.get("format").and_then(Value::as_str).unwrap_or("");
        let file_occs = occ_by_file.get(rel_file).cloned().unwrap_or_default();

        let dest_file =
            if input_is_dir || sources.len() > 1 || (out_root.exists() && out_root.is_dir()) {
                out_root.join(rel_file)
            } else {
                out_root.clone()
            };
        if let Some(p) = dest_file.parent() {
            fs::create_dir_all(p).map_err(|e| TaError::io_error(e, &p.display().to_string()))?;
        }

        match fmt {
            "passthrough" => {
                fs::copy(&src_abs, &dest_file).map_err(|e| TaError::io_error(e, rel_file))?;
            }
            "json" => {
                let raw =
                    fs::read_to_string(&src_abs).map_err(|e| TaError::io_error(e, rel_file))?;
                let mut data: Value = serde_json::from_str(&raw)
                    .map_err(|e| TaError::value_error(format!("Invalid JSON: {e}")))?;
                for occ in file_occs {
                    if let Some(unit) = unit_map.get(&occ.unit_id) {
                        if !unit.translated_text.is_empty() {
                            set_json_path(&mut data, &occ.key, &unit.translated_text)?;
                            patched_occurrences += 1;
                        }
                    }
                }
                fs::write(
                    &dest_file,
                    format!("{}\n", serde_json::to_string_pretty(&data).unwrap()),
                )
                .map_err(|e| TaError::io_error(e, rel_file))?;
            }
            "po" => {
                let ast_path = extracted_dir
                    .join("ast")
                    .join(format!("{rel_file}.ast.json"));
                let blocks: Vec<Value> = serde_json::from_str(
                    &fs::read_to_string(&ast_path).map_err(|e| TaError::io_error(e, rel_file))?,
                )
                .map_err(|e| TaError::value_error(e.to_string()))?;

                let key_to_text: HashMap<&str, &str> = file_occs
                    .iter()
                    .filter_map(|occ| {
                        unit_map
                            .get(&occ.unit_id)
                            .filter(|u| !u.translated_text.is_empty())
                            .map(|u| (occ.key.as_str(), u.translated_text.as_str()))
                    })
                    .collect();

                let mut out_str = String::new();
                for blk in &blocks {
                    let btype = blk.get("type").and_then(Value::as_str).unwrap_or("");
                    let bkey = blk.get("key").and_then(Value::as_str).unwrap_or("");
                    let braw = blk.get("raw").and_then(Value::as_str).unwrap_or("");
                    if btype == "entry" {
                        if let Some(&new_txt) = key_to_text.get(bkey) {
                            out_str.push_str(&replace_po_msgstr_in_block(braw, new_txt));
                            patched_occurrences += 1;
                            continue;
                        }
                    }
                    out_str.push_str(braw);
                }
                fs::write(&dest_file, out_str).map_err(|e| TaError::io_error(e, rel_file))?;
            }
            "srt" => {
                let ast_path = extracted_dir
                    .join("ast")
                    .join(format!("{rel_file}.ast.json"));
                let cues: Vec<Value> = serde_json::from_str(
                    &fs::read_to_string(&ast_path).map_err(|e| TaError::io_error(e, rel_file))?,
                )
                .map_err(|e| TaError::value_error(e.to_string()))?;

                let key_to_text: HashMap<&str, &str> = file_occs
                    .iter()
                    .filter_map(|occ| {
                        unit_map
                            .get(&occ.unit_id)
                            .filter(|u| !u.translated_text.is_empty())
                            .map(|u| (occ.key.as_str(), u.translated_text.as_str()))
                    })
                    .collect();

                let mut out_str = String::new();
                for cue in &cues {
                    if cue.get("type").and_then(Value::as_str) == Some("cue") {
                        let k = cue.get("key").and_then(Value::as_str).unwrap_or("");
                        let orig = cue.get("text").and_then(Value::as_str).unwrap_or("");
                        let idx_ln = cue.get("index_line").and_then(Value::as_str).unwrap_or("");
                        let tm_ln = cue.get("time_line").and_then(Value::as_str).unwrap_or("");
                        let body = if let Some(&t) = key_to_text.get(k) {
                            patched_occurrences += 1;
                            t
                        } else {
                            orig
                        };
                        out_str.push_str(&format!("{idx_ln}\n{tm_ln}\n{body}"));
                    } else {
                        out_str.push_str(cue.get("raw").and_then(Value::as_str).unwrap_or(""));
                    }
                }
                fs::write(&dest_file, out_str).map_err(|e| TaError::io_error(e, rel_file))?;
            }
            "rpy" => {
                let ast_path = extracted_dir
                    .join("ast")
                    .join(format!("{rel_file}.ast.json"));
                let records: Vec<Value> = serde_json::from_str(
                    &fs::read_to_string(&ast_path).map_err(|e| TaError::io_error(e, rel_file))?,
                )
                .map_err(|e| TaError::value_error(e.to_string()))?;

                let key_to_text: HashMap<&str, &str> = file_occs
                    .iter()
                    .filter_map(|occ| {
                        unit_map
                            .get(&occ.unit_id)
                            .filter(|u| !u.translated_text.is_empty())
                            .map(|u| (occ.key.as_str(), u.translated_text.as_str()))
                    })
                    .collect();

                let mut out_str = String::new();
                for rec in &records {
                    if rec.get("type").and_then(Value::as_str) == Some("dialogue") {
                        let k = rec.get("key").and_then(Value::as_str).unwrap_or("");
                        if let Some(&new_txt) = key_to_text.get(k) {
                            let indent = rec.get("indent").and_then(Value::as_str).unwrap_or("");
                            let spk_raw = rec.get("speaker").and_then(Value::as_str).unwrap_or("");
                            let tail = rec.get("tail").and_then(Value::as_str).unwrap_or("");
                            let eol = rec.get("eol").and_then(Value::as_str).unwrap_or("\n");
                            let spk = if spk_raw.is_empty() {
                                String::new()
                            } else {
                                format!("{spk_raw} ")
                            };
                            let quoted = serde_json::to_string(new_txt).unwrap();
                            out_str.push_str(&format!("{indent}{spk}{quoted}{tail}{eol}"));
                            patched_occurrences += 1;
                            continue;
                        }
                    }
                    out_str.push_str(rec.get("raw").and_then(Value::as_str).unwrap_or(""));
                }
                fs::write(&dest_file, out_str).map_err(|e| TaError::io_error(e, rel_file))?;
            }
            "msg" => {
                let ast_path = extracted_dir
                    .join("ast")
                    .join(format!("{rel_file}.ast.json"));
                let msg_ast: Value = serde_json::from_str(
                    &fs::read_to_string(&ast_path).map_err(|e| TaError::io_error(e, rel_file))?,
                )
                .map_err(|e| TaError::value_error(e.to_string()))?;

                let key_to_text: HashMap<&str, &str> = file_occs
                    .iter()
                    .filter_map(|occ| {
                        unit_map
                            .get(&occ.unit_id)
                            .filter(|u| !u.translated_text.is_empty())
                            .map(|u| (occ.key.as_str(), u.translated_text.as_str()))
                    })
                    .collect();

                let mut out_str = String::new();
                if let Some(segs) = msg_ast.get("segments").and_then(Value::as_array) {
                    for seg in segs {
                        if seg.get("type").and_then(Value::as_str) == Some("msg") {
                            let k = seg.get("key").and_then(Value::as_str).unwrap_or("");
                            let hdr = seg.get("header").and_then(Value::as_str).unwrap_or("");
                            let orig = seg.get("body").and_then(Value::as_str).unwrap_or("");
                            let ftr = seg.get("footer").and_then(Value::as_str).unwrap_or("");
                            let body = if let Some(&t) = key_to_text.get(k) {
                                patched_occurrences += 1;
                                t
                            } else {
                                orig
                            };
                            out_str.push_str(&format!("{hdr}{body}{ftr}"));
                        } else {
                            out_str.push_str(seg.get("raw").and_then(Value::as_str).unwrap_or(""));
                        }
                    }
                }
                fs::write(&dest_file, out_str).map_err(|e| TaError::io_error(e, rel_file))?;
            }
            "binary_fixed" => {
                let mut buf = fs::read(&src_abs).map_err(|e| TaError::io_error(e, rel_file))?;
                for occ in file_occs {
                    let Some(unit) = unit_map.get(&occ.unit_id) else {
                        continue;
                    };
                    if unit.translated_text.is_empty() {
                        continue;
                    }
                    let offset = occ
                        .offset
                        .ok_or_else(|| TaError::value_error("Missing binary offset"))?;
                    let raw_len = occ
                        .raw_len
                        .ok_or_else(|| TaError::value_error("Missing binary raw_len"))?;
                    let encoded = codec.encode(&unit.translated_text)?;
                    if encoded.len() > raw_len {
                        return Err(TaError::overflow_error(format!(
                            "Binary slot overflow in {rel_file} [{}] at 0x{offset:X}: {}B > {raw_len}B",
                            occ.key,
                            encoded.len()
                        )));
                    }
                    let pad_unit = decode_hex(&occ.pad_byte_hex)?;
                    let rem = raw_len - encoded.len();
                    let mut slot_data = Vec::with_capacity(raw_len);
                    slot_data.extend_from_slice(&encoded);
                    for i in 0..rem {
                        slot_data.push(pad_unit[i % pad_unit.len()]);
                    }
                    buf[offset..offset + raw_len].copy_from_slice(&slot_data);
                    patched_occurrences += 1;
                }
                fs::write(&dest_file, buf).map_err(|e| TaError::io_error(e, rel_file))?;
            }
            _ => {}
        }
        rebuilt_files += 1;
    }

    let ext_cmd_result = if let Some(cmd_str) = external_repack_cmd {
        let output = Command::new("sh")
            .arg("-c")
            .arg(cmd_str)
            .current_dir(&proj)
            .output()
            .map_err(|e| {
                TaError::runtime_error(format!("Failed to execute external command: {e}"))
            })?;
        let stdout_s = String::from_utf8_lossy(&output.stdout);
        let stderr_s = String::from_utf8_lossy(&output.stderr);
        let tail = |s: &str, max_c: usize| -> String {
            let cnt = s.chars().count();
            if cnt <= max_c {
                s.to_string()
            } else {
                s.chars().skip(cnt - max_c).collect()
            }
        };
        let code = output.status.code().unwrap_or(-1);
        if !output.status.success() {
            return Err(TaError::runtime_error(format!(
                "External repack command failed (exit {code}): {}",
                tail(&stderr_s, 500)
            )));
        }
        Value::Object(serde_json::Map::from_iter([
            ("command".to_string(), json!(cmd_str)),
            ("returncode".to_string(), json!(code)),
            ("stdout_tail".to_string(), json!(tail(&stdout_s, 2000))),
            ("stderr_tail".to_string(), json!(tail(&stderr_s, 2000))),
        ]))
    } else {
        Value::Null
    };

    let active_wm: Option<String> = if no_watermark {
        None
    } else if let Some(ov) = watermark_override {
        let t = ov.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        }
    } else if config.watermark.enabled && !config.watermark.text.trim().is_empty() {
        Some(config.watermark.text.trim().to_string())
    } else {
        None
    };

    let watermark_result = if let Some(ref wm_text) = active_wm {
        if out_root.exists() {
            Some(apply_watermark(&out_root, wm_text, None)?)
        } else {
            None
        }
    } else {
        None
    };

    Ok(json!({
        "project_dir": proj.display().to_string(),
        "output_path": out_root.display().to_string(),
        "rebuilt_files": rebuilt_files,
        "patched_occurrences": patched_occurrences,
        "external_repack": ext_cmd_result,
        "watermark": watermark_result,
    }))
}
