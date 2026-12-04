//! Universal text & custom ROM/ISO `.tbl` / `.json` glyph table codec with `<XX>`/`<XXXX>` hex islands.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use encoding_rs::{SHIFT_JIS, UTF_16BE, UTF_16LE};
use regex::Regex;
use serde_json::Value;

use crate::error::{TaError, TaResult};

pub fn hex_island_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"<(?:[0-9A-Fa-f]{2}|[0-9A-Fa-f]{4})>").expect("valid hex island regex")
    })
}

pub fn decode_hex(hex_str: &str) -> TaResult<Vec<u8>> {
    let clean = hex_str.trim();
    if !clean.len().is_multiple_of(2) {
        return Err(TaError::value_error(format!(
            "Odd-length hex string: {clean:?}"
        )));
    }
    let mut out = Vec::with_capacity(clean.len() / 2);
    for i in (0..clean.len()).step_by(2) {
        let byte = u8::from_str_radix(&clean[i..i + 2], 16)
            .map_err(|_| TaError::value_error(format!("Invalid hex byte in {clean:?}")))?;
        out.push(byte);
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WordEndian {
    Little,
    Big,
}

#[derive(Debug, Clone)]
pub struct GlyphTableCodec {
    pub encoding: String,
    pub word_endian: WordEndian,
    pub code_to_char: HashMap<Vec<u8>, String>,
    pub char_to_code: HashMap<char, Vec<u8>>,
    pub unit_size: usize,
}

impl GlyphTableCodec {
    pub fn new(
        encoding: &str,
        table_path: Option<&Path>,
        word_endian: WordEndian,
    ) -> TaResult<Self> {
        let mut codec = Self {
            encoding: encoding.to_ascii_lowercase(),
            word_endian,
            code_to_char: HashMap::new(),
            char_to_code: HashMap::new(),
            unit_size: 1,
        };
        if let Some(p) = table_path {
            codec.load_table(p)?;
        }
        Ok(codec)
    }

    fn load_table(&mut self, path: &Path) -> TaResult<()> {
        let content = fs::read_to_string(path)
            .map_err(|e| TaError::io_error(e, &path.display().to_string()))?;
        let is_json = path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"));

        if is_json {
            let parsed: Value = serde_json::from_str(&content)
                .map_err(|e| TaError::value_error(format!("Invalid glyph JSON: {e}")))?;
            if let Some(obj) = parsed.as_object() {
                for (hex_code, val) in obj {
                    let Some(ch_str) = val.as_str() else { continue };
                    let Some(first_ch) = ch_str.chars().next() else {
                        continue;
                    };
                    let mut b = decode_hex(hex_code)?;
                    if b.len() == 2 && self.word_endian == WordEndian::Little {
                        b.reverse();
                    }
                    self.unit_size = self.unit_size.max(b.len());
                    self.code_to_char
                        .entry(b.clone())
                        .or_insert_with(|| ch_str.to_string());
                    if ch_str.chars().count() == 1 {
                        self.char_to_code.entry(first_ch).or_insert(b);
                    }
                }
            }
        } else {
            for line in content.lines() {
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let Some((hex_part, ch_part)) = line.split_once('=') else {
                    continue;
                };
                let hex_trimmed = hex_part.trim();
                let ch_clean = ch_part.strip_suffix('\r').unwrap_or(ch_part);
                let chars_to_insert: String = if ch_clean == "\\n" {
                    "\n".to_string()
                } else {
                    ch_clean.to_string()
                };
                if hex_trimmed.is_empty() || chars_to_insert.is_empty() {
                    continue;
                }
                let mut b = decode_hex(hex_trimmed)?;
                if b.len() == 2 && self.word_endian == WordEndian::Little {
                    b.reverse();
                }
                self.unit_size = self.unit_size.max(b.len());
                self.code_to_char
                    .entry(b.clone())
                    .or_insert_with(|| chars_to_insert.clone());
                if chars_to_insert.chars().count() == 1 {
                    let ch = chars_to_insert.chars().next().unwrap();
                    self.char_to_code.entry(ch).or_insert(b);
                }
            }
        }

        // Ensure `\n` is mapped if 0x000A or 0x0A was entered literally across multiline .tbl
        if !self.char_to_code.contains_key(&'\n') {
            let nl_key = if self.unit_size == 2 {
                if self.word_endian == WordEndian::Little {
                    vec![0x0A, 0x00]
                } else {
                    vec![0x00, 0x0A]
                }
            } else {
                vec![0x0A]
            };
            if self.code_to_char.contains_key(&nl_key) {
                self.char_to_code.insert('\n', nl_key);
            }
        }
        Ok(())
    }

    pub fn valid_chars(&self) -> Option<HashSet<char>> {
        if !self.char_to_code.is_empty() {
            let mut s: HashSet<char> = self.char_to_code.keys().copied().collect();
            s.extend(['\n', '\r', '\t']);
            return Some(s);
        }
        if self.encoding == "ascii" {
            let mut s: HashSet<char> = (0x20u8..0x7Fu8).map(char::from).collect();
            s.extend(['\n', '\r', '\t']);
            return Some(s);
        }
        None
    }

    pub fn encode(&self, text: &str) -> TaResult<Vec<u8>> {
        let re = hex_island_regex();
        let mut out = Vec::with_capacity(text.len() * self.unit_size);
        let mut pos = 0;

        for m in re.find_iter(text) {
            if m.start() > pos {
                self.encode_plain(&text[pos..m.start()], &mut out)?;
            }
            let hex_str = &m.as_str()[1..m.as_str().len() - 1];
            let mut raw = decode_hex(hex_str)?;
            if raw.len() == 2
                && self.word_endian == WordEndian::Little
                && !self.char_to_code.is_empty()
            {
                raw.reverse();
            }
            out.extend_from_slice(&raw);
            pos = m.end();
        }
        if pos < text.len() {
            self.encode_plain(&text[pos..], &mut out)?;
        }
        Ok(out)
    }

    fn encode_plain(&self, part: &str, out: &mut Vec<u8>) -> TaResult<()> {
        if !self.char_to_code.is_empty() {
            for ch in part.chars() {
                let Some(code) = self.char_to_code.get(&ch) else {
                    return Err(TaError::value_error(format!(
                        "Character {:?} (U+{:04X}) not in glyph table",
                        ch, ch as u32
                    )));
                };
                out.extend_from_slice(code);
            }
            return Ok(());
        }

        match self.encoding.as_str() {
            "utf-8" | "utf8" | "utf-8-sig" => out.extend_from_slice(part.as_bytes()),
            "ascii" => {
                for ch in part.chars() {
                    if !ch.is_ascii() {
                        return Err(TaError::value_error(format!(
                            "Non-ASCII character {:?} (U+{:04X}) cannot be encoded as ASCII",
                            ch, ch as u32
                        )));
                    }
                    out.push(ch as u8);
                }
            }
            "utf-16le" | "utf16le" => {
                for u in part.encode_utf16() {
                    out.extend_from_slice(&u.to_le_bytes());
                }
            }
            "utf-16be" | "utf16be" => {
                for u in part.encode_utf16() {
                    out.extend_from_slice(&u.to_be_bytes());
                }
            }
            "shift_jis" | "shift-jis" | "sjis" | "cp932" => {
                let (cow, _, had_errors) = SHIFT_JIS.encode(part);
                if had_errors {
                    return Err(TaError::value_error("Unencodable character for Shift-JIS"));
                }
                out.extend_from_slice(&cow);
            }
            other => {
                return Err(TaError::value_error(format!(
                    "Unsupported encoding: {other}"
                )));
            }
        }
        Ok(())
    }

    pub fn decode(&self, data: &[u8]) -> String {
        if self.code_to_char.is_empty() {
            return match self.encoding.as_str() {
                "utf-8" | "utf8" | "utf-8-sig" => match std::str::from_utf8(data) {
                    Ok(s) => s.strip_prefix('\u{feff}').unwrap_or(s).to_string(),
                    Err(_) => Self::fallback_hex_ascii(data),
                },
                "ascii" => {
                    if data.iter().all(|&b| b.is_ascii()) {
                        String::from_utf8_lossy(data).into_owned()
                    } else {
                        Self::fallback_hex_ascii(data)
                    }
                }
                "utf-16le" | "utf16le" => {
                    if !data.len().is_multiple_of(2) {
                        return Self::fallback_hex_ascii(data);
                    }
                    let (cow, had_errors) = UTF_16LE.decode_without_bom_handling(data);
                    if had_errors {
                        Self::fallback_hex_ascii(data)
                    } else {
                        cow.into_owned()
                    }
                }
                "utf-16be" | "utf16be" => {
                    if !data.len().is_multiple_of(2) {
                        return Self::fallback_hex_ascii(data);
                    }
                    let (cow, had_errors) = UTF_16BE.decode_without_bom_handling(data);
                    if had_errors {
                        Self::fallback_hex_ascii(data)
                    } else {
                        cow.into_owned()
                    }
                }
                "shift_jis" | "shift-jis" | "sjis" | "cp932" => {
                    let (cow, _, had_errors) = SHIFT_JIS.decode(data);
                    if had_errors {
                        Self::fallback_hex_ascii(data)
                    } else {
                        cow.into_owned()
                    }
                }
                _ => Self::fallback_hex_ascii(data),
            };
        }

        let mut out = String::with_capacity(data.len());
        let mut i = 0;
        let n = data.len();
        while i < n {
            let mut matched = false;
            for sz in [2usize, 1usize] {
                if i + sz <= n {
                    if let Some(ch_str) = self.code_to_char.get(&data[i..i + sz]) {
                        out.push_str(ch_str);
                        i += sz;
                        matched = true;
                        break;
                    }
                }
            }
            if !matched {
                if i + 2 <= n && self.unit_size == 2 {
                    let (b0, b1) = if self.word_endian == WordEndian::Little {
                        (data[i + 1], data[i])
                    } else {
                        (data[i], data[i + 1])
                    };
                    out.push_str(&format!("<{b0:02X}{b1:02X}>"));
                    i += 2;
                } else {
                    out.push_str(&format!("<{:02X}>", data[i]));
                    i += 1;
                }
            }
        }
        out
    }

    fn fallback_hex_ascii(data: &[u8]) -> String {
        let mut out = String::with_capacity(data.len() * 2);
        for &b in data {
            if (0x20..=0x7E).contains(&b) {
                out.push(b as char);
            } else {
                out.push_str(&format!("<{b:02X}>"));
            }
        }
        out
    }
}
