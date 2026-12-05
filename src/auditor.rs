//! Ultra-fast post-build binary/ISO/output auditor (`aho-corasick` SIMD + `memmap2` + `rayon`) & gap repair loop.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use aho_corasick::{AhoCorasick, AhoCorasickBuilder, AhoCorasickKind};
use flate2::read::GzDecoder;
use memmap2::Mmap;
use rayon::prelude::*;
use regex::Regex;
use serde_json::{json, Value};
use walkdir::WalkDir;
use zip::ZipArchive;

use crate::codecs::{hex_island_regex, GlyphTableCodec};
use crate::error::{py_escape_nonprintable, resolve_path, TaError, TaResult};
use crate::extractor::{build_combined_token_regex, load_project_config_and_codec, split_subruns};
use crate::models::{AuditReport, ProjectConfig, TextUnit};
use crate::recon::{find_embedded_gzip_streams, probe_iso9660, SKIP_DIRS};
use crate::validator::{detect_source_language_leak, sorted_translated_batches, validate_unit};

fn binary_hueco_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"[A-Za-z0-9!?.,'"] {6,}[A-Za-z0-9!?.,'"]"#).unwrap())
}

fn verify_elf_bounds(data: &[u8]) -> (bool, Value) {
    if data.len() < 52 || !data.starts_with(b"\x7fELF") {
        return (
            false,
            json!({"error": "Invalid ELF magic or truncated header"}),
        );
    }
    let is_32 = data[4] == 1;
    let is_le = data[5] == 1;
    if is_32 {
        let u32_at = |off: usize| -> u32 {
            if is_le {
                u32::from_le_bytes(data[off..off + 4].try_into().unwrap())
            } else {
                u32::from_be_bytes(data[off..off + 4].try_into().unwrap())
            }
        };
        let u16_at = |off: usize| -> u16 {
            if is_le {
                u16::from_le_bytes(data[off..off + 2].try_into().unwrap())
            } else {
                u16::from_be_bytes(data[off..off + 2].try_into().unwrap())
            }
        };
        let e_phoff = u32_at(28) as usize;
        let e_phentsize = u16_at(42) as usize;
        let e_phnum = u16_at(44) as usize;
        for i in 0..e_phnum {
            let off = e_phoff + i * e_phentsize;
            if off + 20 > data.len() {
                return (
                    false,
                    json!({"error": format!("Program header {i} truncated")}),
                );
            }
            let p_offset = u32_at(off + 4) as usize;
            let p_filesz = u32_at(off + 16) as usize;
            if p_offset.saturating_add(p_filesz) > data.len() {
                return (
                    false,
                    json!({"error": format!("PH[{i}] (0x{p_offset:X}+0x{p_filesz:X}) exceeds file size {}", data.len())}),
                );
            }
        }
    }
    (true, json!({"file_size": data.len(), "elf_valid": true}))
}

#[derive(Debug, Clone)]
struct UninjectedProbe {
    unit_id: String,
    src_plain: String,
    encoded: Vec<u8>,
}

fn collect_distinctive_uninjected_probes(
    proj: &Path,
    combined_re: &Regex,
    codec: &GlyphTableCodec,
    max_probes: usize,
) -> Vec<UninjectedProbe> {
    let mut probes = Vec::new();
    for bpath in sorted_translated_batches(proj) {
        let Ok(raw_str) = fs::read_to_string(&bpath) else {
            continue;
        };
        let Ok(units) = serde_json::from_str::<Vec<TextUnit>>(&raw_str) else {
            continue;
        };
        for unit in units {
            if unit.translated_text.is_empty()
                || unit.translated_text.trim() == unit.source_text.trim()
            {
                continue;
            }
            let src_plain: String = split_subruns(&unit.source_text, combined_re)
                .into_iter()
                .filter(|(is_tok, _)| !*is_tok)
                .map(|(_, s)| s)
                .collect::<String>()
                .trim()
                .to_string();
            let dst_plain: String = split_subruns(&unit.translated_text, combined_re)
                .into_iter()
                .filter(|(is_tok, _)| !*is_tok)
                .map(|(_, s)| s)
                .collect::<String>()
                .trim()
                .to_string();

            if src_plain.chars().count() >= 16
                && !src_plain.contains('\n')
                && !dst_plain.contains(&src_plain)
            {
                if let Ok(enc) = codec.encode(&src_plain) {
                    if enc.len() >= 12 {
                        probes.push(UninjectedProbe {
                            unit_id: unit.id,
                            src_plain,
                            encoded: enc,
                        });
                        if probes.len() >= max_probes {
                            return probes;
                        }
                    }
                }
            }
        }
    }
    probes
}

fn scan_text_surface(
    label: &str,
    text: &str,
    config: &ProjectConfig,
    combined_re: &Regex,
    leak_samples: &mut Vec<Value>,
) -> (usize, usize) {
    let huecos = binary_hueco_re().find_iter(text).count();
    let mut leaks = 0usize;
    for (idx, ln) in text.lines().enumerate() {
        let trimmed_ln = ln.trim_start();
        if trimmed_ln.starts_with("# Watermark:") || trimmed_ln.starts_with("X-Translation-Credit:")
        {
            continue;
        }
        let clean_ln: String = split_subruns(ln, combined_re)
            .into_iter()
            .filter(|(is_tok, _)| !*is_tok)
            .map(|(_, s)| s)
            .collect::<String>()
            .trim()
            .to_string();
        if clean_ln.is_empty() {
            continue;
        }
        if config.watermark.enabled
            && !config.watermark.text.trim().is_empty()
            && clean_ln.contains(config.watermark.text.trim())
        {
            continue;
        }
        if let Some(reason) =
            detect_source_language_leak(&clean_ln, &config.source_lang, &config.target_lang)
        {
            leaks += 1;
            if leak_samples.len() < 25 {
                let snippet: String = clean_ln.chars().take(120).collect();
                leak_samples.push(json!({
                    "file": label,
                    "location": format!("line {}", idx + 1),
                    "reason": reason,
                    "snippet": snippet,
                }));
            }
        }
    }
    (huecos, leaks)
}

fn collect_json_strings(node: &Value, out: &mut Vec<String>) {
    match node {
        Value::String(s) => out.push(s.clone()),
        Value::Object(map) => {
            for (k, v) in map {
                if !matches!(
                    k.as_str(),
                    "id" | "code" | "key" | "file" | "path" | "url" | "image" | "icon"
                ) {
                    collect_json_strings(v, out);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_json_strings(item, out);
            }
        }
        _ => {}
    }
}

pub fn audit_output(project_dir: &Path, target_path: Option<&Path>) -> TaResult<AuditReport> {
    let proj = resolve_path(project_dir);
    let (config, codec) = load_project_config_and_codec(&proj)?;
    let combined_re = build_combined_token_regex(&config.token_regex)?;

    let raw_target = target_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| proj.join("repacked"));
    let target = resolve_path(&raw_target);
    if !target.exists() {
        return Err(TaError::file_not_found(format!(
            "Audit target does not exist: {}",
            target.display()
        )));
    }

    let probes = collect_distinctive_uninjected_probes(&proj, &combined_re, &codec, 250);
    let ac_matcher: Option<AhoCorasick> = if probes.is_empty() {
        None
    } else {
        let needles: Vec<&[u8]> = probes.iter().map(|p| p.encoded.as_slice()).collect();
        AhoCorasickBuilder::new()
            .kind(Some(AhoCorasickKind::DFA))
            .build(&needles)
            .or_else(|_| AhoCorasick::new(&needles))
            .ok()
    };

    // Fast path for ISO9660 images using `memmap2` + multi-core `rayon` + SIMD `AhoCorasick`!
    if target.is_file() {
        let size = fs::metadata(&target)
            .map_err(|e| TaError::io_error(e, &target.display().to_string()))?
            .len();
        if let Some(iso_info) = probe_iso9660(&target, size) {
            let integrity_ok = iso_info.size_matches_pvd;
            let integrity_details = json!({
                "pvd_sectors": iso_info.pvd_sectors,
                "expected_bytes": iso_info.expected_bytes,
                "actual_bytes": iso_info.actual_bytes,
                "size_matches_pvd": integrity_ok,
                "game_id": iso_info.game_id,
                "iso9660_root_verified": !iso_info.root_entries.is_empty(),
                "root_entries": iso_info.root_entries,
            });

            let mut total_leaks = 0usize;
            let mut leak_samples: Vec<Value> = Vec::new();

            if let Some(ref ac) = ac_matcher {
                let file = File::open(&target)
                    .map_err(|e| TaError::io_error(e, &target.display().to_string()))?;
                if size > 0 {
                    // SAFETY: Read-only memory map of static ISO image during audit
                    let mmap = unsafe { Mmap::map(&file) }
                        .map_err(|e| TaError::runtime_error(format!("mmap failed: {e}")))?;
                    let chunk_size = 8 * 1024 * 1024usize;
                    let overlap = 512usize;
                    let total_len = mmap.len();
                    let num_chunks = total_len.div_ceil(chunk_size);

                    let hits: Vec<(usize, usize)> = (0..num_chunks)
                        .into_par_iter()
                        .flat_map_iter(|c_idx| {
                            let start = c_idx * chunk_size;
                            let win_start = start.saturating_sub(overlap);
                            let win_end = ((c_idx + 1) * chunk_size).min(total_len);
                            let slice = &mmap[win_start..win_end];
                            ac.find_iter(slice).filter_map(move |m| {
                                let abs_pos = win_start + m.start();
                                // Avoid double-counting matches in overlap border
                                if c_idx == 0 || abs_pos >= start {
                                    Some((m.pattern().as_usize(), abs_pos))
                                } else {
                                    None
                                }
                            })
                        })
                        .collect();

                    total_leaks = hits.len();
                    let fname = target.file_name().unwrap().to_string_lossy().to_string();
                    for (pat_idx, abs_pos) in hits.into_iter().take(25) {
                        let p = &probes[pat_idx];
                        let snippet: String = p.src_plain.chars().take(120).collect();
                        leak_samples.push(json!({
                            "file": fname,
                            "location": format!("0x{abs_pos:X}"),
                            "reason": format!("Uninjected source text from {} still present in ISO", p.unit_id),
                            "snippet": snippet,
                        }));
                    }
                }
            }

            let passed = integrity_ok && total_leaks == 0;
            return Ok(AuditReport {
                target_path: target.display().to_string(),
                container_type: iso_info.format,
                integrity_ok,
                integrity_details,
                mid_text_blank_gaps: 0,
                source_leak_count: total_leaks,
                source_leak_samples: leak_samples,
                checked_files: 1,
                passed,
            });
        }
    }

    let mut files_to_check = Vec::new();
    if target.is_file() {
        files_to_check.push(target.clone());
    } else {
        for entry in WalkDir::new(&target).into_iter().filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_str().unwrap_or("");
            !SKIP_DIRS.contains(&name)
        }) {
            let entry = entry.map_err(|e| TaError::runtime_error(e.to_string()))?;
            if entry.file_type().is_file() {
                files_to_check.push(entry.into_path());
            }
        }
        files_to_check.sort();
    }

    let mut leak_samples: Vec<Value> = Vec::new();
    let mut total_huecos = 0usize;
    let mut total_leaks = 0usize;
    let mut integrity_ok = true;
    let mut integrity_map = serde_json::Map::new();
    let mut container_type = if target.is_dir() {
        "directory".to_string()
    } else {
        "file".to_string()
    };

    for fpath in &files_to_check {
        let rel_name = if target.is_file() {
            fpath.file_name().unwrap().to_string_lossy().to_string()
        } else {
            fpath
                .strip_prefix(&target)
                .unwrap_or(fpath)
                .to_string_lossy()
                .replace('\\', "/")
        };
        let ext = fpath
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| format!(".{}", s.to_ascii_lowercase()))
            .unwrap_or_default();
        let raw_bytes = fs::read(fpath).map_err(|e| TaError::io_error(e, &rel_name))?;

        if raw_bytes.starts_with(b"\x7fELF") {
            if target.is_file() {
                container_type = "elf_binary".to_string();
            }
            let (elf_ok, elf_det) = verify_elf_bounds(&raw_bytes);
            if !elf_ok {
                integrity_ok = false;
                integrity_map.insert(rel_name.clone(), elf_det);
            }
        } else if raw_bytes.starts_with(b"PK\x03\x04") {
            if target.is_file() {
                container_type = "zip_container".to_string();
            }
            if let Ok(zf_file) = File::open(fpath) {
                match ZipArchive::new(zf_file) {
                    Ok(mut archive) => {
                        for i in 0..archive.len() {
                            match archive.by_index(i) {
                                Ok(mut zentry) => {
                                    let mut sink = std::io::sink();
                                    if let Err(e) = std::io::copy(&mut zentry, &mut sink) {
                                        integrity_ok = false;
                                        integrity_map.insert(
                                            rel_name.clone(),
                                            json!(format!("CRC failure: {e}")),
                                        );
                                        break;
                                    }
                                }
                                Err(e) => {
                                    integrity_ok = false;
                                    integrity_map.insert(rel_name.clone(), json!(e.to_string()));
                                    break;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        integrity_ok = false;
                        integrity_map.insert(rel_name.clone(), json!(e.to_string()));
                    }
                }
            }
        }

        if ext == ".json" {
            match serde_json::from_slice::<Value>(&raw_bytes) {
                Ok(parsed) => {
                    let mut flat_strings = Vec::new();
                    collect_json_strings(&parsed, &mut flat_strings);
                    let (h, l_cnt) = scan_text_surface(
                        &rel_name,
                        &flat_strings.join("\n"),
                        &config,
                        &combined_re,
                        &mut leak_samples,
                    );
                    total_huecos += h;
                    total_leaks += l_cnt;
                }
                Err(exc) => {
                    integrity_ok = false;
                    integrity_map.insert(rel_name.clone(), json!(format!("Invalid JSON: {exc}")));
                }
            }
        } else if matches!(ext.as_str(), ".srt" | ".rpy" | ".msg") {
            let txt = String::from_utf8_lossy(&raw_bytes);
            if ext == ".srt" && !txt.trim().is_empty() && !txt.contains("-->") {
                integrity_ok = false;
                integrity_map.insert(
                    rel_name.clone(),
                    json!("Missing SRT timestamp arrows `-->`"),
                );
            }
            let (h, l_cnt) =
                scan_text_surface(&rel_name, &txt, &config, &combined_re, &mut leak_samples);
            total_huecos += h;
            total_leaks += l_cnt;
        } else if ext == ".po" || ext == ".pot" {
            let txt = String::from_utf8_lossy(&raw_bytes);
            let mut msgstr_vals: Vec<String> = Vec::new();
            let mut in_msgstr = false;
            for ln in txt.lines() {
                let s = ln.trim();
                if let Some(rest) = s.strip_prefix("msgstr ") {
                    in_msgstr = true;
                    if let Ok(v) = serde_json::from_str::<String>(rest.trim()) {
                        msgstr_vals.push(v);
                    }
                } else if in_msgstr && s.starts_with('"') && s.ends_with('"') {
                    if let Ok(v) = serde_json::from_str::<String>(s) {
                        msgstr_vals.push(v);
                    }
                } else {
                    in_msgstr = false;
                }
            }
            let (h, l_cnt) = scan_text_surface(
                &rel_name,
                &msgstr_vals.join("\n"),
                &config,
                &combined_re,
                &mut leak_samples,
            );
            total_huecos += h;
            total_leaks += l_cnt;
        } else if matches!(
            ext.as_str(),
            ".png"
                | ".jpg"
                | ".jpeg"
                | ".webp"
                | ".gif"
                | ".ico"
                | ".ogg"
                | ".mp3"
                | ".wav"
                | ".flac"
        ) {
            if ext == ".png"
                && !raw_bytes.is_empty()
                && !raw_bytes.starts_with(b"\x89PNG\r\n\x1a\n")
            {
                integrity_ok = false;
                integrity_map.insert(rel_name.clone(), json!("Invalid PNG magic signature"));
            }
        } else {
            if let Some(ref ac) = ac_matcher {
                for m in ac.find_iter(&raw_bytes) {
                    total_leaks += 1;
                    if leak_samples.len() < 25 {
                        let p = &probes[m.pattern().as_usize()];
                        let snippet: String = p.src_plain.chars().take(120).collect();
                        leak_samples.push(json!({
                            "file": rel_name,
                            "location": format!("0x{:X}", m.start()),
                            "reason": format!("Uninjected source text from {} still present in binary", p.unit_id),
                            "snippet": snippet,
                        }));
                    }
                }
            }

            let decoded_bin = codec.decode(&raw_bytes);
            let filtered_runs: Vec<&str> = hex_island_regex()
                .split(&decoded_bin)
                .filter(|r| r.trim().chars().count() >= 6)
                .collect();
            let (h, l_cnt) = scan_text_surface(
                &rel_name,
                &filtered_runs.join("\n"),
                &config,
                &combined_re,
                &mut leak_samples,
            );
            total_huecos += h;
            total_leaks += l_cnt;

            if let Some(ref ac) = ac_matcher {
                for gz_off in find_embedded_gzip_streams(&raw_bytes, 64) {
                    let mut decoder = GzDecoder::new(&raw_bytes[gz_off..]);
                    let mut decomp = Vec::new();
                    if decoder.read_to_end(&mut decomp).is_ok() && !decomp.is_empty() {
                        for m in ac.find_iter(&decomp) {
                            total_leaks += 1;
                            if leak_samples.len() < 25 {
                                let p = &probes[m.pattern().as_usize()];
                                let snippet: String = p.src_plain.chars().take(120).collect();
                                leak_samples.push(json!({
                                    "file": format!("{rel_name}@gzip_0x{gz_off:X}"),
                                    "location": format!("gzip_0x{gz_off:X}"),
                                    "reason": format!("Uninjected source text from {} inside embedded gzip stream", p.unit_id),
                                    "snippet": snippet,
                                }));
                            }
                        }
                    }
                }
            }
        }
    }

    let checked_files = files_to_check.len();
    let integrity_details = if integrity_map.is_empty() {
        json!({"status": "ok", "checked_files": checked_files})
    } else {
        Value::Object(integrity_map)
    };

    let passed = integrity_ok && total_huecos == 0 && total_leaks == 0;
    Ok(AuditReport {
        target_path: target.display().to_string(),
        container_type,
        integrity_ok,
        integrity_details,
        mid_text_blank_gaps: total_huecos,
        source_leak_count: total_leaks,
        source_leak_samples: leak_samples,
        checked_files,
        passed,
    })
}

pub fn extract_gaps(project_dir: &Path, out_file: Option<&Path>) -> TaResult<Value> {
    let proj = resolve_path(project_dir);
    let cfg_path = proj.join("translate_anything.json");
    if !cfg_path.exists() {
        return Err(TaError::file_not_found(format!(
            "[Errno 2] No such file or directory: '{}'",
            py_escape_nonprintable(&cfg_path.display().to_string())
        )));
    }
    let (config, codec) = load_project_config_and_codec(&proj)?;
    let combined_re = build_combined_token_regex(&config.token_regex)?;
    let speaker_re = if config.screen.speaker_pattern.is_empty() {
        None
    } else {
        Regex::new(&config.screen.speaker_pattern).ok()
    };

    let mut gap_units: Vec<Value> = Vec::new();
    for bpath in sorted_translated_batches(&proj) {
        let bname = bpath
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("batch.json");
        let raw_str = fs::read_to_string(&bpath).map_err(|e| TaError::io_error(e, bname))?;
        let units: Vec<TextUnit> = serde_json::from_str(&raw_str)
            .map_err(|e| TaError::value_error(format!("Invalid batch JSON: {e}")))?;

        for unit in units {
            let issues = validate_unit(
                &unit,
                bname,
                &config,
                &codec,
                &combined_re,
                speaker_re.as_ref(),
                true,
            );
            if !issues.is_empty() {
                let mut val = serde_json::to_value(&unit).unwrap();
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("origin_batch".to_string(), json!(bname));
                    let errs: Vec<String> = issues
                        .iter()
                        .map(|i| format!("{}: {}", i.code, i.message))
                        .collect();
                    obj.insert("validation_errors".to_string(), json!(errs));
                }
                gap_units.push(val);
            }
        }
    }

    let dest: PathBuf = match out_file {
        Some(p) => resolve_path(p),
        None => proj.join("translated").join("gaps_batch.json"),
    };
    if let Some(p) = dest.parent() {
        fs::create_dir_all(p).map_err(|e| TaError::io_error(e, &p.display().to_string()))?;
    }
    fs::write(
        &dest,
        format!("{}\n", serde_json::to_string_pretty(&gap_units).unwrap()),
    )
    .map_err(|e| TaError::io_error(e, "gaps_batch.json"))?;

    Ok(json!({
        "project_dir": proj.display().to_string(),
        "gaps_file": dest.display().to_string(),
        "gap_count": gap_units.len(),
    }))
}

pub fn apply_gaps(project_dir: &Path, gaps_file: Option<&Path>) -> TaResult<Value> {
    let proj = resolve_path(project_dir);
    let src_raw = gaps_file
        .map(Path::to_path_buf)
        .unwrap_or_else(|| proj.join("translated").join("gaps_batch.json"));
    let src = resolve_path(&src_raw);
    if !src.exists() {
        return Err(TaError::file_not_found(format!(
            "Gaps file not found: {}",
            src.display()
        )));
    }

    let gaps_str = fs::read_to_string(&src).map_err(|e| TaError::io_error(e, "gaps_batch.json"))?;
    let gaps_list: Vec<Value> = serde_json::from_str(&gaps_str)
        .map_err(|e| TaError::value_error(format!("Invalid gaps JSON: {e}")))?;

    let mut fixes_by_id: HashMap<String, String> = HashMap::new();
    for item in gaps_list {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(txt) = item.get("translated_text").and_then(Value::as_str) else {
            continue;
        };
        if !txt.is_empty() {
            fixes_by_id.insert(id.to_string(), txt.to_string());
        }
    }

    let mut updated = 0usize;
    let mut touched_batches = 0usize;

    for bpath in sorted_translated_batches(&proj) {
        let bname = bpath
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("batch.json");
        let raw_str = fs::read_to_string(&bpath).map_err(|e| TaError::io_error(e, bname))?;
        let mut units: Vec<TextUnit> = serde_json::from_str(&raw_str)
            .map_err(|e| TaError::value_error(format!("Invalid batch JSON: {e}")))?;
        let mut changed = false;
        for u in &mut units {
            if let Some(new_t) = fixes_by_id.get(&u.id) {
                if &u.translated_text != new_t {
                    u.translated_text = new_t.clone();
                    updated += 1;
                    changed = true;
                }
            }
        }
        if changed {
            touched_batches += 1;
            fs::write(
                &bpath,
                format!("{}\n", serde_json::to_string_pretty(&units).unwrap()),
            )
            .map_err(|e| TaError::io_error(e, bname))?;
        }
    }

    Ok(json!({
        "project_dir": proj.display().to_string(),
        "gaps_file": src.display().to_string(),
        "units_updated": updated,
        "batches_updated": touched_batches,
    }))
}
