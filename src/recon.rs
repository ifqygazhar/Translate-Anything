//! Binary, archive, ISO9660, ELF, and engine reconnaissance (`probe`).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;

use encoding_rs::SHIFT_JIS;
use flate2::read::GzDecoder;
use regex::bytes::Regex as BytesRegex;
use regex::Regex;
use serde_json::{json, Value};
use walkdir::WalkDir;
use zip::ZipArchive;

use crate::error::{resolve_path, TaError, TaResult};

pub const SKIP_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".pytest_cache",
    "dist",
    "build",
    "target",
    "rust",
];

pub const RPGMAKER_DB_FILES: &[&str] = &[
    "Actors.json",
    "Classes.json",
    "Skills.json",
    "Items.json",
    "Weapons.json",
    "Armors.json",
    "Enemies.json",
    "Troops.json",
    "States.json",
    "CommonEvents.json",
    "System.json",
    "MapInfos.json",
];

pub fn is_rpgmaker_filename(name: &str) -> bool {
    static MAP_RE: OnceLock<Regex> = OnceLock::new();
    let re = MAP_RE.get_or_init(|| Regex::new(r"^Map\d{3,4}\.json$").unwrap());
    RPGMAKER_DB_FILES.contains(&name) || re.is_match(name)
}

fn psp_game_id_re() -> &'static BytesRegex {
    static RE: OnceLock<BytesRegex> = OnceLock::new();
    RE.get_or_init(|| BytesRegex::new(r"\b([A-Z]{4}-\d{5})\b").unwrap())
}

fn ascii_run_re() -> &'static BytesRegex {
    static RE: OnceLock<BytesRegex> = OnceLock::new();
    RE.get_or_init(|| BytesRegex::new(r"[\x20-\x7e]{5,}").unwrap())
}

fn utf16le_run_re() -> &'static BytesRegex {
    static RE: OnceLock<BytesRegex> = OnceLock::new();
    RE.get_or_init(|| BytesRegex::new(r"(?:[\x20-\x7e]\x00){5,}").unwrap())
}

pub fn find_embedded_gzip_streams(data: &[u8], max_hits: usize) -> Vec<usize> {
    let mut offsets = Vec::new();
    let mut pos = 0;
    while offsets.len() < max_hits && pos + 10 <= data.len() {
        let Some(rel) = data[pos..].windows(3).position(|w| w == [0x1f, 0x8b, 0x08]) else {
            break;
        };
        let idx = pos + rel;
        if idx + 10 > data.len() {
            break;
        }
        let flg = data[idx + 3];
        if (flg & 0xE0) == 0 {
            offsets.push(idx);
        }
        pos = idx + 3;
    }
    offsets
}

fn guess_text_encoding(sample: &[u8]) -> Value {
    if sample.is_empty() {
        return json!({"encoding": "utf-8", "ascii_runs": 0, "utf16le_runs": 0});
    }
    if sample.starts_with(&[0xFF, 0xFE]) {
        return json!({
            "encoding": "utf-16le",
            "bom": true,
            "ascii_runs": 0,
            "utf16le_runs": utf16le_run_re().find_iter(sample).count(),
        });
    }
    if sample.starts_with(&[0xFE, 0xFF]) {
        return json!({"encoding": "utf-16be", "bom": true, "ascii_runs": 0, "utf16le_runs": 0});
    }
    if sample.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return json!({
            "encoding": "utf-8-sig",
            "bom": true,
            "ascii_runs": ascii_run_re().find_iter(sample).count(),
            "utf16le_runs": 0,
        });
    }

    let ascii_runs = ascii_run_re().find_iter(sample).count();
    let utf16le_runs = utf16le_run_re().find_iter(sample).count();

    if !sample.contains(&0) {
        if let Ok(decoded) = std::str::from_utf8(sample) {
            let total_chars = decoded.chars().count().max(1);
            let printable = decoded
                .chars()
                .filter(|&c| !c.is_control() || matches!(c, '\r' | '\n' | '\t'))
                .count();
            if (printable as f64 / total_chars as f64) > 0.90 {
                return json!({"encoding": "utf-8", "ascii_runs": ascii_runs, "utf16le_runs": utf16le_runs});
            }
        }
        let (cow, _, had_errors) = SHIFT_JIS.decode(sample);
        if !had_errors {
            let cjk_count = cow
                .chars()
                .filter(|&c| ('\u{3040}'..='\u{9fff}').contains(&c))
                .count();
            if cjk_count >= 5 {
                return json!({"encoding": "shift_jis", "ascii_runs": ascii_runs, "utf16le_runs": utf16le_runs});
            }
        }
    }

    if utf16le_runs > ascii_runs && utf16le_runs >= 3 {
        json!({"encoding": "utf-16le", "ascii_runs": ascii_runs, "utf16le_runs": utf16le_runs})
    } else if ascii_runs >= 3 {
        json!({"encoding": "ascii_or_custom_tbl", "ascii_runs": ascii_runs, "utf16le_runs": utf16le_runs})
    } else {
        json!({"encoding": "binary_or_custom_tbl", "ascii_runs": ascii_runs, "utf16le_runs": utf16le_runs})
    }
}

#[derive(Debug, Clone)]
pub struct IsoProbeInfo {
    pub format: String,
    pub system_id: String,
    pub volume_id: String,
    pub game_id: Option<String>,
    pub pvd_sectors: u64,
    pub logical_block_size: u64,
    pub expected_bytes: u64,
    pub actual_bytes: u64,
    pub size_matches_pvd: bool,
    pub root_entries: Vec<String>,
    pub recommended_adapter: Option<String>,
    pub warnings: Vec<String>,
}

pub fn probe_iso9660(path: &Path, size: u64) -> Option<IsoProbeInfo> {
    if size < 0x8800 {
        return None;
    }
    let mut f = File::open(path).ok()?;
    f.seek(SeekFrom::Start(0x8000)).ok()?;
    let mut pvd = [0u8; 2048];
    f.read_exact(&mut pvd).ok()?;
    if pvd[0] != 1 || &pvd[1..6] != b"CD001" {
        return None;
    }

    let system_id = String::from_utf8_lossy(&pvd[8..40]).trim().to_string();
    let volume_id = String::from_utf8_lossy(&pvd[40..72]).trim().to_string();
    let pvd_sectors = u32::from_le_bytes(pvd[80..84].try_into().unwrap()) as u64;
    let raw_bs = u16::from_le_bytes(pvd[128..130].try_into().unwrap()) as u64;
    let logical_block_size = if raw_bs == 0 { 2048 } else { raw_bs };
    let expected_bytes = pvd_sectors * logical_block_size;
    let size_matches_pvd = size == expected_bytes;

    // Parse ISO9660 Root Directory Record at PVD[156..190] natively
    let mut root_entries = Vec::new();
    let root_lba = u32::from_le_bytes(pvd[158..162].try_into().unwrap()) as u64;
    let root_len = u32::from_le_bytes(pvd[166..170].try_into().unwrap()) as usize;
    let root_off = root_lba.saturating_mul(logical_block_size);
    if root_lba > 0
        && root_len > 0
        && root_len <= 65536
        && root_off + (root_len as u64) <= size
        && f.seek(SeekFrom::Start(root_off)).is_ok()
    {
        let mut dir_buf = vec![0u8; root_len];
        if f.read_exact(&mut dir_buf).is_ok() {
            let mut dpos = 0usize;
            while dpos < dir_buf.len() {
                let rec_len = dir_buf[dpos] as usize;
                if rec_len == 0 {
                    // Advance to next logical sector boundary inside directory extent
                    let bs = logical_block_size as usize;
                    let next_sec = ((dpos / bs) + 1) * bs;
                    if next_sec <= dpos || next_sec >= dir_buf.len() {
                        break;
                    }
                    dpos = next_sec;
                    continue;
                }
                if dpos + rec_len > dir_buf.len() || rec_len < 34 {
                    break;
                }
                let id_len = dir_buf[dpos + 32] as usize;
                if dpos + 33 + id_len <= dpos + rec_len {
                    let raw_id = &dir_buf[dpos + 33..dpos + 33 + id_len];
                    if raw_id != [0] && raw_id != [1] {
                        root_entries.push(String::from_utf8_lossy(raw_id).to_string());
                    }
                }
                dpos += rec_len;
            }
        }
    }

    let _ = f.seek(SeekFrom::Start(0));
    let head_len = size.min(2 * 1024 * 1024) as usize;
    let mut head_chunk = vec![0u8; head_len];
    let n_read = f.read(&mut head_chunk).unwrap_or(0);
    head_chunk.truncate(n_read);

    let is_psp = head_chunk.windows(8).any(|w| w == b"PSP_GAME") || system_id == "PSP GAME";
    let game_id = psp_game_id_re()
        .captures(&head_chunk)
        .and_then(|c| c.get(1))
        .map(|m| String::from_utf8_lossy(m.as_bytes()).to_string());

    let mut warnings = Vec::new();
    if !size_matches_pvd {
        warnings.push(format!(
            "ISO size ({size} bytes) != PVD sectors * {logical_block_size} ({expected_bytes} bytes). Dump may be truncated or corrupt; prefer a clean Redump ISO."
        ));
    }

    Some(IsoProbeInfo {
        format: if is_psp {
            "psp_iso".to_string()
        } else {
            "iso9660".to_string()
        },
        system_id,
        volume_id,
        game_id,
        pvd_sectors,
        logical_block_size,
        expected_bytes,
        actual_bytes: size,
        size_matches_pvd,
        root_entries,
        recommended_adapter: if is_psp {
            Some("psp_iso_binary".to_string())
        } else {
            None
        },
        warnings,
    })
}

fn elf_machine_name(code: u16) -> String {
    match code {
        0x03 => "x86".to_string(),
        0x08 => "MIPS".to_string(),
        0x14 => "PowerPC".to_string(),
        0x28 => "ARM".to_string(),
        0x3E => "x86_64".to_string(),
        0xB7 => "AArch64".to_string(),
        0xF3 => "RISC-V".to_string(),
        other => format!("0x{other:04X}"),
    }
}

pub fn probe_file(path: &Path) -> TaResult<Value> {
    let meta = fs::metadata(path).map_err(|e| TaError::io_error(e, &path.display().to_string()))?;
    let size = meta.len();

    if let Some(iso) = probe_iso9660(path, size) {
        return Ok(json!({
            "path": path.display().to_string(),
            "type": "file",
            "size": size,
            "format": iso.format,
            "system_id": iso.system_id,
            "volume_id": iso.volume_id,
            "game_id": iso.game_id,
            "pvd_sectors": iso.pvd_sectors,
            "logical_block_size": iso.logical_block_size,
            "expected_bytes": iso.expected_bytes,
            "actual_bytes": iso.actual_bytes,
            "size_matches_pvd": iso.size_matches_pvd,
            "recommended_adapter": iso.recommended_adapter,
            "warnings": iso.warnings,
        }));
    }

    let mut f = File::open(path).map_err(|e| TaError::io_error(e, &path.display().to_string()))?;
    let cap = size.min(262_144) as usize;
    let mut head = vec![0u8; cap];
    let n = f
        .read(&mut head)
        .map_err(|e| TaError::io_error(e, &path.display().to_string()))?;
    head.truncate(n);

    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| format!(".{}", s.to_ascii_lowercase()))
        .unwrap_or_default();

    let mut warnings: Vec<String> = Vec::new();
    let mut details = json!({});
    let mut fmt: String;
    let mut recommended_adapter: Option<&str> = None;

    if head.starts_with(b"~PSP") {
        fmt = "psp_prx_encrypted".to_string();
        let mod_slice = if head.len() >= 0x22 {
            &head[0x0A..0x22]
        } else {
            &[]
        };
        let mod_end = mod_slice
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(mod_slice.len());
        let mod_name = String::from_utf8_lossy(&mod_slice[..mod_end]).to_string();
        let dec_size = if head.len() >= 0x30 {
            Some(u32::from_le_bytes(head[0x2C..0x30].try_into().unwrap()))
        } else {
            None
        };
        let tag = if head.len() >= 0xD4 {
            Some(format!(
                "0x{:08X}",
                u32::from_le_bytes(head[0xD0..0xD4].try_into().unwrap())
            ))
        } else {
            None
        };
        warnings.push(format!(
            "Encrypted ~PSP binary (tag={}). Decrypt to ELF before string/pointer patching; PPSSPP and CFW boot plain decrypted ELF directly.",
            tag.as_deref().unwrap_or("None")
        ));
        details = json!({"module_name": mod_name, "decrypted_size": dec_size, "kirk_tag": tag});
        recommended_adapter = Some("psp_iso_binary");
    } else if head.starts_with(b"\x00PBP") && head.len() >= 0x28 {
        fmt = "psp_pbp".to_string();
        let data_psp_off = u32::from_le_bytes(head[0x20..0x24].try_into().unwrap());
        details = json!({"data_psp_offset": data_psp_off});
        recommended_adapter = Some("psp_iso_binary");
    } else if head.starts_with(b"\x7fELF") && head.len() >= 20 {
        fmt = "elf_binary".to_string();
        let ei_class = if head[4] == 1 { "ELF32" } else { "ELF64" };
        let is_le = head[5] == 1;
        let e_machine = if is_le {
            u16::from_le_bytes(head[18..20].try_into().unwrap())
        } else {
            u16::from_be_bytes(head[18..20].try_into().unwrap())
        };
        let mut map = serde_json::Map::new();
        map.insert("elf_class".to_string(), json!(ei_class));
        map.insert(
            "endian".to_string(),
            json!(if is_le { "little" } else { "big" }),
        );
        map.insert("machine".to_string(), json!(elf_machine_name(e_machine)));
        if let Some(enc_obj) = guess_text_encoding(&head).as_object() {
            for (k, v) in enc_obj {
                map.insert(k.clone(), v.clone());
            }
        }
        details = Value::Object(map);
        if e_machine == 0x08 {
            recommended_adapter = Some("psp_iso_binary");
        }
    } else if head.starts_with(b"CPK ") {
        fmt = "criware_cpk".to_string();
        recommended_adapter = Some("psp_iso_binary");
    } else if head.starts_with(b"MZ") && head.len() >= 0x40 {
        let pe_off = u32::from_le_bytes(head[0x3C..0x40].try_into().unwrap()) as usize;
        if pe_off + 4 <= head.len() && &head[pe_off..pe_off + 4] == b"PE\x00\x00" {
            fmt = "pe_executable".to_string();
        } else {
            fmt = "dos_mz_executable".to_string();
        }
        details = guess_text_encoding(&head);
    } else if head.starts_with(b"PK\x03\x04") {
        fmt = "zip_container".to_string();
        if let Ok(zf_file) = File::open(path) {
            match ZipArchive::new(zf_file) {
                Ok(archive) => {
                    let names: Vec<String> =
                        archive.file_names().take(200).map(String::from).collect();
                    if names
                        .iter()
                        .any(|n| n == "AndroidManifest.xml" || n == "resources.arsc")
                    {
                        fmt = "android_apk".to_string();
                    } else if names
                        .iter()
                        .any(|n| n.ends_with(".rpy") || n.ends_with(".rpyc"))
                    {
                        fmt = "renpy_zip".to_string();
                        recommended_adapter = Some("renpy");
                    }
                    let sample_entries: Vec<String> = names.iter().take(10).cloned().collect();
                    details = json!({"entry_sample_count": names.len(), "sample_entries": sample_entries});
                }
                Err(_) => warnings.push("Invalid or encrypted ZIP header.".to_string()),
            }
        }
    } else if head.starts_with(b"RPA-3.0 ") || head.starts_with(b"RPA-2.0 ") {
        fmt = "renpy_rpa_archive".to_string();
        recommended_adapter = Some("renpy");
    } else if head.starts_with(b"UnityFS") {
        fmt = "unity_asset_bundle".to_string();
        recommended_adapter = Some("unity_i18n");
    } else if ext == ".asar"
        || (head.len() >= 16
            && &head[0..4] == b"\x04\x00\x00\x00"
            && head[..head.len().min(64)]
                .windows(7)
                .any(|w| w == b"\"files\""))
    {
        fmt = "electron_asar".to_string();
    } else if head.starts_with(b"\x1f\x8b\x08") {
        fmt = "gzip_file".to_string();
        let mut decoder = GzDecoder::new(&head[..head.len().min(65536)]);
        let mut decomp = Vec::new();
        if decoder.read_to_end(&mut decomp).is_ok() && !decomp.is_empty() {
            details = json!({"decompressed_sample_encoding": guess_text_encoding(&decomp)});
        } else {
            details = json!({"note": "Full file required for gzip stream decompression"});
        }
    } else if ext == ".rpy" {
        fmt = "renpy_rpy".to_string();
        recommended_adapter = Some("renpy");
        details = guess_text_encoding(&head);
    } else if ext == ".po" || ext == ".pot" {
        fmt = "gettext_po".to_string();
        recommended_adapter = Some("gettext_po");
        details = guess_text_encoding(&head);
    } else if ext == ".srt" || ext == ".vtt" {
        fmt = "srt_subtitles".to_string();
        recommended_adapter = Some("srt_subtitles");
        details = guess_text_encoding(&head);
    } else if ext == ".msg" {
        fmt = "script_msg".to_string();
        details = guess_text_encoding(&head);
    } else if ext == ".json" || file_name.ends_with(".binspec.json") {
        if file_name.ends_with(".binspec.json") {
            fmt = "binary_spec_json".to_string();
            recommended_adapter = Some("psp_iso_binary");
        } else if is_rpgmaker_filename(file_name) {
            fmt = "rpgmaker_mv_mz_json".to_string();
            recommended_adapter = Some("rpgmaker_mv_mz");
        } else {
            fmt = "json".to_string();
            recommended_adapter = Some("unity_i18n");
        }
        details = guess_text_encoding(&head);
    } else if matches!(
        ext.as_str(),
        ".yaml" | ".yml" | ".xml" | ".csv" | ".txt" | ".md"
    ) {
        fmt = format!("text_{}", ext.trim_start_matches('.'));
        details = guess_text_encoding(&head);
    } else {
        let gz_streams = find_embedded_gzip_streams(&head, 32);
        let enc_guess = guess_text_encoding(&head);
        if !gz_streams.is_empty() {
            fmt = "binary_with_embedded_gzip".to_string();
            let mut map = serde_json::Map::new();
            map.insert(
                "embedded_gzip_sample_offsets".to_string(),
                json!(gz_streams),
            );
            if let Some(obj) = enc_guess.as_object() {
                for (k, v) in obj {
                    map.insert(k.clone(), v.clone());
                }
            }
            details = Value::Object(map);
            warnings.push(
                "Detected embedded gzip streams inside binary container. Ensure repacker falls back to ultra-compression (`7z -tgzip -mx=9 -mpass=15 -mfb=258`) and NEVER silently skips oversized slots."
                    .to_string(),
            );
        } else {
            fmt = "binary_raw".to_string();
            details = enc_guess;
        }
    }

    Ok(json!({
        "path": path.display().to_string(),
        "type": "file",
        "size": size,
        "format": fmt,
        "recommended_adapter": recommended_adapter,
        "details": details,
        "warnings": warnings,
    }))
}

pub fn probe_target(target_path: &Path, max_files: usize) -> TaResult<Value> {
    let resolved = resolve_path(target_path);
    if !resolved.exists() {
        return Err(TaError::file_not_found(format!(
            "Target path does not exist: {}",
            resolved.display()
        )));
    }

    if resolved.is_file() {
        return probe_file(&resolved);
    }

    let mut all_files = Vec::new();
    for entry in WalkDir::new(&resolved).into_iter().filter_entry(|e| {
        if e.depth() == 0 {
            return true;
        }
        let name = e.file_name().to_str().unwrap_or("");
        !SKIP_DIRS.contains(&name)
    }) {
        let entry = entry.map_err(|e| TaError::runtime_error(e.to_string()))?;
        if entry.file_type().is_file() {
            all_files.push(entry.into_path());
        }
    }
    all_files.sort();

    let mut fmt_map = serde_json::Map::new();
    let mut adapter_votes: HashMap<String, usize> = HashMap::new();
    let mut adapter_first_order: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut sampled_files: Vec<Value> = Vec::new();
    let mut total_files = 0usize;
    let mut total_bytes = 0u64;

    for root_file in all_files {
        total_files += 1;
        if total_files > max_files {
            warnings.push(format!("Directory scan capped at {max_files} files."));
            break;
        }
        let mut info = probe_file(&root_file)?;
        total_bytes += info.get("size").and_then(Value::as_u64).unwrap_or(0);
        let fmt = info
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let prev_cnt = fmt_map.get(&fmt).and_then(Value::as_u64).unwrap_or(0);
        fmt_map.insert(fmt, json!(prev_cnt + 1));

        if let Some(rec) = info.get("recommended_adapter").and_then(Value::as_str) {
            if !adapter_votes.contains_key(rec) {
                adapter_first_order.push(rec.to_string());
            }
            *adapter_votes.entry(rec.to_string()).or_insert(0) += 1;
        }

        let rel_str = root_file
            .strip_prefix(&resolved)
            .unwrap_or(&root_file)
            .to_string_lossy()
            .replace('\\', "/");

        if let Some(w_arr) = info.get("warnings").and_then(Value::as_array) {
            for w in w_arr {
                if let Some(ws) = w.as_str() {
                    warnings.push(format!("{rel_str}: {ws}"));
                }
            }
        }

        if sampled_files.len() < 25 {
            if let Some(obj) = info.as_object_mut() {
                obj.insert("path".to_string(), json!(rel_str));
            }
            sampled_files.push(info);
        }
    }

    warnings.truncate(50);

    let mut recommended_adapter: Option<String> = None;
    let mut best_votes = 0usize;
    for k in &adapter_first_order {
        let v = adapter_votes.get(k).copied().unwrap_or(0);
        if v > best_votes {
            best_votes = v;
            recommended_adapter = Some(k.clone());
        }
    }

    Ok(json!({
        "path": resolved.display().to_string(),
        "type": "directory",
        "total_files_scanned": total_files.min(max_files),
        "total_bytes": total_bytes,
        "format_counts": Value::Object(fmt_map),
        "recommended_adapter": recommended_adapter,
        "warnings": warnings,
        "sample_files": sampled_files,
    }))
}
