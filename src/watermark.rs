//! Optional, non-intrusive author/team watermark engine for ISOs, PNG icons, JSON, PO, RPY, and SRT.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use serde_json::{json, Value};
use walkdir::WalkDir;

use crate::error::{resolve_path, TaError, TaResult};
use crate::recon::SKIP_DIRS;

const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

fn crc32_ieee(chunks: &[&[u8]]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for slice in chunks {
        for &b in *slice {
            crc ^= b as u32;
            for _ in 0..8 {
                if crc & 1 != 0 {
                    crc = (crc >> 1) ^ 0xEDB8_8320;
                } else {
                    crc >>= 1;
                }
            }
        }
    }
    !crc
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_ieee(&[chunk_type, data]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Compact 5x7 crisp pixel bitmap font for printable ASCII (0x20..=0x7E).
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'B' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        'D' => [
            0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'G' => [
            0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110,
        ],
        'H' => [
            0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'I' => [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'J' => [
            0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100,
        ],
        'K' => [
            0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001,
        ],
        'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'M' => [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'Q' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'V' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
        'W' => [
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001,
        ],
        'X' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
        'Y' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'Z' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
        ],
        'a' => [
            0b00000, 0b00000, 0b01110, 0b00001, 0b01111, 0b10001, 0b01111,
        ],
        'b' => [
            0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b11110,
        ],
        'c' => [
            0b00000, 0b00000, 0b01110, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        'd' => [
            0b00001, 0b00001, 0b01111, 0b10001, 0b10001, 0b10001, 0b01111,
        ],
        'e' => [
            0b00000, 0b00000, 0b01110, 0b10001, 0b11111, 0b10000, 0b01110,
        ],
        'f' => [
            0b00110, 0b01001, 0b01000, 0b11100, 0b01000, 0b01000, 0b01000,
        ],
        'g' => [
            0b00000, 0b01111, 0b10001, 0b10001, 0b01111, 0b00001, 0b01110,
        ],
        'h' => [
            0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b10001,
        ],
        'i' => [
            0b00100, 0b00000, 0b01100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'j' => [
            0b00010, 0b00000, 0b00110, 0b00010, 0b00010, 0b10010, 0b01100,
        ],
        'k' => [
            0b10000, 0b10000, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010,
        ],
        'l' => [
            0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'm' => [
            0b00000, 0b00000, 0b11010, 0b10101, 0b10101, 0b10001, 0b10001,
        ],
        'n' => [
            0b00000, 0b00000, 0b11110, 0b10001, 0b10001, 0b10001, 0b10001,
        ],
        'o' => [
            0b00000, 0b00000, 0b01110, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'p' => [
            0b00000, 0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000,
        ],
        'q' => [
            0b00000, 0b01111, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001,
        ],
        'r' => [
            0b00000, 0b00000, 0b10110, 0b11001, 0b10000, 0b10000, 0b10000,
        ],
        's' => [
            0b00000, 0b00000, 0b01111, 0b10000, 0b01110, 0b00001, 0b11110,
        ],
        't' => [
            0b01000, 0b01000, 0b11100, 0b01000, 0b01000, 0b01001, 0b00110,
        ],
        'u' => [
            0b00000, 0b00000, 0b10001, 0b10001, 0b10001, 0b10011, 0b01101,
        ],
        'v' => [
            0b00000, 0b00000, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
        'w' => [
            0b00000, 0b00000, 0b10001, 0b10001, 0b10101, 0b10101, 0b01010,
        ],
        'x' => [
            0b00000, 0b00000, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001,
        ],
        'y' => [
            0b00000, 0b10001, 0b10001, 0b10001, 0b01111, 0b00001, 0b01110,
        ],
        'z' => [
            0b00000, 0b00000, 0b11111, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        '-' => [
            0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000,
        ],
        '_' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11111,
        ],
        '.' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100,
        ],
        ':' => [
            0b00000, 0b01100, 0b01100, 0b00000, 0b01100, 0b01100, 0b00000,
        ],
        '(' => [
            0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010,
        ],
        ')' => [
            0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000,
        ],
        '/' => [
            0b00001, 0b00010, 0b00100, 0b00100, 0b01000, 0b10000, 0b00000,
        ],
        '!' => [
            0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100,
        ],
        ' ' => [0; 7],
        other => {
            if other.is_ascii_alphabetic() {
                glyph_5x7(other.to_ascii_uppercase())
            } else {
                [
                    0b01110, 0b10001, 0b00010, 0b00100, 0b00100, 0b00000, 0b00100,
                ]
            }
        }
    }
}

fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let p = (a as i32) + (b as i32) - (c as i32);
    let pa = (p - a as i32).abs();
    let pb = (p - b as i32).abs();
    let pc = (p - c as i32).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Injects an idempotent PNG `tEXt` watermark chunk and, for non-interlaced 8-bit RGB/RGBA/Palette PNGs,
/// composites a subtle bottom/corner pixel badge strictly within `max_bytes` if specified.
pub fn watermark_png_bytes(
    orig: &[u8],
    text: &str,
    visual_badge: bool,
    max_bytes: Option<usize>,
) -> TaResult<Vec<u8>> {
    if orig.len() < 33 || &orig[0..8] != PNG_SIG {
        return Err(TaError::value_error("Invalid PNG signature"));
    }

    if visual_badge {
        if let Some(rendered) = try_render_visual_png_badge(orig, text) {
            if max_bytes.is_none_or(|cap| rendered.len() <= cap) {
                return Ok(rendered);
            }
        }
    }

    // Fallback or metadata-only mode: inject `tEXt` ("Comment\0<text>") cleanly right before `IEND`
    let mut out = Vec::with_capacity(orig.len() + text.len() + 32);
    out.extend_from_slice(PNG_SIG);
    let mut pos = 8usize;
    let text_payload = format!("Comment\0{text}");

    while pos + 12 <= orig.len() {
        let length = u32::from_be_bytes(orig[pos..pos + 4].try_into().unwrap()) as usize;
        let ctype: [u8; 4] = orig[pos + 4..pos + 8].try_into().unwrap();
        if pos + 12 + length > orig.len() {
            break;
        }
        let cdata = &orig[pos + 8..pos + 8 + length];
        if &ctype == b"tEXt" && cdata.starts_with(b"Comment\0") {
            pos += 12 + length;
            continue;
        }
        if &ctype == b"IEND" {
            write_png_chunk(&mut out, b"tEXt", text_payload.as_bytes());
        }
        write_png_chunk(&mut out, &ctype, cdata);
        pos += 12 + length;
    }

    if let Some(cap) = max_bytes {
        if out.len() > cap {
            return Ok(orig.to_vec());
        }
    }
    Ok(out)
}

fn try_render_visual_png_badge(orig: &[u8], text: &str) -> Option<Vec<u8>> {
    let mut width = 0usize;
    let mut height = 0usize;
    let mut bit_depth = 0u8;
    let mut color_type = 0u8;
    let mut interlace = 0u8;
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut idat_concat: Vec<u8> = Vec::new();

    let mut pos = 8usize;
    while pos + 12 <= orig.len() {
        let length = u32::from_be_bytes(orig[pos..pos + 4].try_into().ok()?) as usize;
        let ctype = &orig[pos + 4..pos + 8];
        if pos + 12 + length > orig.len() {
            return None;
        }
        let cdata = &orig[pos + 8..pos + 8 + length];
        if ctype == b"IHDR" && length >= 13 {
            width = u32::from_be_bytes(cdata[0..4].try_into().ok()?) as usize;
            height = u32::from_be_bytes(cdata[4..8].try_into().ok()?) as usize;
            bit_depth = cdata[8];
            color_type = cdata[9];
            interlace = cdata[12];
        } else if ctype == b"PLTE" {
            for &rgb in cdata.as_chunks::<3>().0 {
                palette.push(rgb);
            }
        } else if ctype == b"IDAT" {
            idat_concat.extend_from_slice(cdata);
        }
        pos += 12 + length;
    }

    if width < 64 || height < 24 || bit_depth != 8 || interlace != 0 {
        return None;
    }
    let bpp = match color_type {
        0 => 1usize,
        2 => 3usize,
        3 => 1usize,
        6 => 4usize,
        _ => return None,
    };

    let mut decoder = ZlibDecoder::new(&idat_concat[..]);
    let mut raw_scan = Vec::new();
    decoder.read_to_end(&mut raw_scan).ok()?;
    let stride = width * bpp;
    if raw_scan.len() < height * (1 + stride) {
        return None;
    }

    let mut unfilt = vec![0u8; height * stride];
    for y in 0..height {
        let ftype = raw_scan[y * (1 + stride)];
        let src_row = &raw_scan[y * (1 + stride) + 1..(y + 1) * (1 + stride)];
        for x in 0..stride {
            let a = if x >= bpp {
                unfilt[y * stride + x - bpp]
            } else {
                0
            };
            let b = if y > 0 {
                unfilt[(y - 1) * stride + x]
            } else {
                0
            };
            let c = if y > 0 && x >= bpp {
                unfilt[(y - 1) * stride + x - bpp]
            } else {
                0
            };
            let val = match ftype {
                0 => src_row[x],
                1 => src_row[x].wrapping_add(a),
                2 => src_row[x].wrapping_add(b),
                3 => src_row[x].wrapping_add(((a as u16 + b as u16) / 2) as u8),
                4 => src_row[x].wrapping_add(paeth_predictor(a, b, c)),
                _ => return None,
            };
            unfilt[y * stride + x] = val;
        }
    }

    // Convert to 24-bit RGB canvas (`width * height * 3`)
    let mut rgb = vec![0u8; width * height * 3];
    for i in 0..(width * height) {
        let (r, g, b) = match color_type {
            0 => {
                let v = unfilt[i];
                (v, v, v)
            }
            2 => (unfilt[i * 3], unfilt[i * 3 + 1], unfilt[i * 3 + 2]),
            3 => {
                let idx = unfilt[i] as usize;
                let p = palette.get(idx).copied().unwrap_or([0, 0, 0]);
                (p[0], p[1], p[2])
            }
            6 => (unfilt[i * 4], unfilt[i * 4 + 1], unfilt[i * 4 + 2]),
            _ => unreachable!(),
        };
        rgb[i * 3] = r;
        rgb[i * 3 + 1] = g;
        rgb[i * 3 + 2] = b;
    }

    // Draw subtle dark translucent badge + crisp 5x7 ASCII watermark
    let scale = if width >= 320 { 2usize } else { 1usize };
    let char_adv = 6 * scale;
    let glyph_h = 7 * scale;
    let max_chars = ((width.saturating_sub(12 * scale)) / char_adv).max(1);
    let display_chars: Vec<char> = text.chars().take(max_chars).collect();
    let text_w = display_chars
        .len()
        .saturating_mul(char_adv)
        .saturating_sub(scale);

    let pad_x = 6 * scale;
    let pad_y = 3 * scale;
    let box_w = (text_w + pad_x * 2).min(width);
    let box_h = (glyph_h + pad_y * 2).min(height);

    let (bx, by) = if width <= 200 {
        (0usize, height.saturating_sub(box_h))
    } else {
        (
            width.saturating_sub(box_w + 8),
            height.saturating_sub(box_h + 8),
        )
    };
    let draw_w = if width <= 200 { width } else { box_w };

    for yy in by..(by + box_h).min(height) {
        for xx in bx..(bx + draw_w).min(width) {
            let idx = (yy * width + xx) * 3;
            // Blend 78% obsidian `(10, 12, 18)` over original pixel
            rgb[idx] = ((rgb[idx] as u32 * 56 + 10 * 200) / 256) as u8;
            rgb[idx + 1] = ((rgb[idx + 1] as u32 * 56 + 12 * 200) / 256) as u8;
            rgb[idx + 2] = ((rgb[idx + 2] as u32 * 56 + 18 * 200) / 256) as u8;
        }
    }

    let tx_start = bx + draw_w.saturating_sub(text_w) / 2;
    let ty_start = by + (box_h.saturating_sub(glyph_h)) / 2;
    for (ci, &ch) in display_chars.iter().enumerate() {
        let rows = glyph_5x7(ch);
        for (ry, &bits) in rows.iter().enumerate() {
            for rx in 0..5usize {
                if (bits >> (4 - rx)) & 1 != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = tx_start + ci * char_adv + rx * scale + sx;
                            let py = ty_start + ry * scale + sy;
                            if px < width && py < height {
                                let idx = (py * width + px) * 3;
                                rgb[idx] = 248;
                                rgb[idx + 1] = 250;
                                rgb[idx + 2] = 252;
                            }
                        }
                    }
                }
            }
        }
    }

    // Encode filtered 24-bit RGB PNG (Sub filter = 1 compresses horizontal gradients well)
    let out_stride = width * 3;
    let mut filtered = Vec::with_capacity(height * (1 + out_stride));
    for y in 0..height {
        filtered.push(1u8); // Sub filter
        let row = &rgb[y * out_stride..(y + 1) * out_stride];
        for x in 0..out_stride {
            let left = if x >= 3 { row[x - 3] } else { 0 };
            filtered.push(row[x].wrapping_sub(left));
        }
    }

    let mut zenc = ZlibEncoder::new(Vec::new(), Compression::best());
    zenc.write_all(&filtered).ok()?;
    let compressed_idat = zenc.finish().ok()?;

    let mut out = Vec::with_capacity(compressed_idat.len() + 128);
    out.extend_from_slice(PNG_SIG);
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&(width as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(height as u32).to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // RGB
    write_png_chunk(&mut out, b"IHDR", &ihdr);
    let text_payload = format!("Comment\0{text}");
    write_png_chunk(&mut out, b"tEXt", text_payload.as_bytes());
    write_png_chunk(&mut out, b"IDAT", &compressed_idat);
    write_png_chunk(&mut out, b"IEND", &[]);
    Some(out)
}

#[derive(Debug, Clone)]
struct IsoDirEntry {
    rec_iso_off: u64,
    lba: u64,
    data_len: usize,
    sector_cap: usize,
}

fn parse_iso_dir_entries(dir_bytes: &[u8], base_iso_off: u64) -> HashMap<String, IsoDirEntry> {
    let mut out = HashMap::new();
    let mut pos = 0usize;
    let n = dir_bytes.len();
    while pos < n {
        let rec_len = dir_bytes[pos] as usize;
        if rec_len == 0 {
            let next_sec = ((pos / 2048) + 1) * 2048;
            if next_sec <= pos || next_sec >= n {
                break;
            }
            pos = next_sec;
            continue;
        }
        if pos + rec_len > n || rec_len < 34 {
            break;
        }
        let lba = u32::from_le_bytes(dir_bytes[pos + 2..pos + 6].try_into().unwrap()) as u64;
        let data_len =
            u32::from_le_bytes(dir_bytes[pos + 10..pos + 14].try_into().unwrap()) as usize;
        let id_len = dir_bytes[pos + 32] as usize;
        if pos + 33 + id_len <= pos + rec_len {
            let raw_id = &dir_bytes[pos + 33..pos + 33 + id_len];
            if raw_id != [0] && raw_id != [1] {
                let name = String::from_utf8_lossy(raw_id)
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .to_ascii_uppercase();
                let sector_cap = data_len.div_ceil(2048) * 2048;
                out.insert(
                    name,
                    IsoDirEntry {
                        rec_iso_off: base_iso_off + pos as u64,
                        lba,
                        data_len,
                        sector_cap,
                    },
                );
            }
        }
        pos += rec_len;
    }
    out
}

pub fn patch_param_sfo_bytes(
    sfo_bytes: &[u8],
    watermark: &str,
    custom_title: Option<&str>,
) -> TaResult<(Vec<u8>, String)> {
    if sfo_bytes.len() < 20 || &sfo_bytes[0..4] != b"\x00PSF" {
        return Err(TaError::value_error("Invalid PARAM.SFO header magic"));
    }
    let mut buf = sfo_bytes.to_vec();
    let key_off = u32::from_le_bytes(buf[8..12].try_into().unwrap()) as usize;
    let data_off = u32::from_le_bytes(buf[12..16].try_into().unwrap()) as usize;
    let count = u32::from_le_bytes(buf[16..20].try_into().unwrap()) as usize;

    for i in 0..count {
        let entry_off = 20 + i * 16;
        if entry_off + 16 > buf.len() {
            break;
        }
        let k_off = u16::from_le_bytes(buf[entry_off..entry_off + 2].try_into().unwrap()) as usize;
        let d_len =
            u32::from_le_bytes(buf[entry_off + 4..entry_off + 8].try_into().unwrap()) as usize;
        let d_max =
            u32::from_le_bytes(buf[entry_off + 8..entry_off + 12].try_into().unwrap()) as usize;
        let d_off =
            u32::from_le_bytes(buf[entry_off + 12..entry_off + 16].try_into().unwrap()) as usize;

        let k_start = key_off + k_off;
        if k_start >= buf.len() {
            continue;
        }
        let k_rel_end = buf[k_start..].iter().position(|&b| b == 0).unwrap_or(0);
        let key_name = String::from_utf8_lossy(&buf[k_start..k_start + k_rel_end]);

        if key_name == "TITLE" {
            let abs_d = data_off + d_off;
            if abs_d + d_max > buf.len() {
                return Err(TaError::value_error("Truncated PARAM.SFO TITLE buffer"));
            }
            let cur_raw = &buf[abs_d..abs_d + d_len.min(d_max)];
            let cur_end = cur_raw
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(cur_raw.len());
            let cur_title = String::from_utf8_lossy(&cur_raw[..cur_end])
                .trim()
                .to_string();

            let suffix = format!(" ({watermark})");
            let final_title = if let Some(explicit) = custom_title {
                explicit.to_string()
            } else if cur_title.contains(watermark) {
                cur_title
            } else {
                let cand = format!("{cur_title}{suffix}");
                if cand.len() < d_max {
                    cand
                } else {
                    watermark.chars().take(d_max.saturating_sub(1)).collect()
                }
            };

            let mut encoded = final_title.as_bytes().to_vec();
            encoded.push(0);
            if encoded.len() > d_max {
                return Err(TaError::overflow_error(format!(
                    "SFO TITLE ({}B) exceeds fixed buffer ({d_max}B)",
                    encoded.len()
                )));
            }
            let new_dlen = encoded.len() as u32;
            buf[entry_off + 4..entry_off + 8].copy_from_slice(&new_dlen.to_le_bytes());
            encoded.resize(d_max, 0);
            buf[abs_d..abs_d + d_max].copy_from_slice(&encoded);
            return Ok((buf, final_title));
        }
    }
    Err(TaError::key_error("TITLE entry not found in PARAM.SFO"))
}

fn watermark_iso9660_file(path: &Path, text: &str, custom_title: Option<&str>) -> TaResult<Value> {
    let mut f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| TaError::io_error(e, &path.display().to_string()))?;

    let size = f
        .metadata()
        .map_err(|e| TaError::io_error(e, "iso metadata"))?
        .len();
    if size < 0x8800 {
        return Err(TaError::value_error(
            "File too small to be a valid ISO9660 image",
        ));
    }

    f.seek(SeekFrom::Start(0x8000))
        .map_err(|e| TaError::io_error(e, "seek PVD"))?;
    let mut pvd = [0u8; 2048];
    f.read_exact(&mut pvd)
        .map_err(|e| TaError::io_error(e, "read PVD"))?;
    if pvd[0] != 1 || &pvd[1..6] != b"CD001" {
        return Err(TaError::value_error(
            "Missing ISO9660 CD001 signature at sector 16",
        ));
    }

    let pvd_sig: String = text
        .chars()
        .map(|c| {
            if c.is_ascii() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .take(128)
        .collect();
    let mut prep_field = [b' '; 128];
    prep_field[..pvd_sig.len()].copy_from_slice(pvd_sig.as_bytes());
    pvd[446..574].copy_from_slice(&prep_field);
    f.seek(SeekFrom::Start(0x8000))
        .map_err(|e| TaError::io_error(e, "seek PVD"))?;
    f.write_all(&pvd)
        .map_err(|e| TaError::io_error(e, "write PVD"))?;

    let root_lba = u32::from_le_bytes(pvd[158..162].try_into().unwrap()) as u64;
    let root_len = u32::from_le_bytes(pvd[166..170].try_into().unwrap()) as usize;
    let mut sfo_title_out: Option<String> = None;
    let mut icons_patched = 0usize;

    if root_lba > 0 && root_len > 0 && root_lba * 2048 + (root_len as u64) <= size {
        f.seek(SeekFrom::Start(root_lba * 2048)).ok();
        let mut root_buf = vec![0u8; root_len];
        if f.read_exact(&mut root_buf).is_ok() {
            let root_map = parse_iso_dir_entries(&root_buf, root_lba * 2048);
            if let Some(psp_dir) = root_map.get("PSP_GAME") {
                f.seek(SeekFrom::Start(psp_dir.lba * 2048)).ok();
                let mut psp_buf = vec![0u8; psp_dir.data_len];
                if f.read_exact(&mut psp_buf).is_ok() {
                    let psp_map = parse_iso_dir_entries(&psp_buf, psp_dir.lba * 2048);
                    if let Some(sfo_ent) = psp_map.get("PARAM.SFO") {
                        f.seek(SeekFrom::Start(sfo_ent.lba * 2048)).ok();
                        let mut sfo_raw = vec![0u8; sfo_ent.data_len];
                        if f.read_exact(&mut sfo_raw).is_ok() {
                            if let Ok((new_sfo, new_title)) =
                                patch_param_sfo_bytes(&sfo_raw, text, custom_title)
                            {
                                f.seek(SeekFrom::Start(sfo_ent.lba * 2048)).ok();
                                let _ = f.write_all(&new_sfo);
                                sfo_title_out = Some(new_title);
                            }
                        }
                    }

                    let mut dir_maps = vec![psp_map.clone()];
                    if let Some(ins_ent) = psp_map.get("INSDIR") {
                        f.seek(SeekFrom::Start(ins_ent.lba * 2048)).ok();
                        let mut ins_buf = vec![0u8; ins_ent.data_len];
                        if f.read_exact(&mut ins_buf).is_ok() {
                            dir_maps.push(parse_iso_dir_entries(&ins_buf, ins_ent.lba * 2048));
                        }
                    }

                    for dmap in dir_maps {
                        for png_name in ["ICON0.PNG", "PIC1.PNG"] {
                            if let Some(pent) = dmap.get(png_name) {
                                if pent.sector_cap == 0 {
                                    continue;
                                }
                                f.seek(SeekFrom::Start(pent.lba * 2048)).ok();
                                let mut orig_png = vec![0u8; pent.data_len];
                                if f.read_exact(&mut orig_png).is_ok() {
                                    if let Ok(mut new_png) = watermark_png_bytes(
                                        &orig_png,
                                        text,
                                        true,
                                        Some(pent.sector_cap),
                                    ) {
                                        let new_len = new_png.len() as u32;
                                        new_png.resize(pent.sector_cap, 0);
                                        f.seek(SeekFrom::Start(pent.lba * 2048)).ok();
                                        if f.write_all(&new_png).is_ok() {
                                            f.seek(SeekFrom::Start(pent.rec_iso_off + 10)).ok();
                                            let _ = f.write_all(&new_len.to_le_bytes());
                                            let _ = f.write_all(&new_len.to_be_bytes());
                                            icons_patched += 1;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(json!({
        "file": path.display().to_string(),
        "kind": "iso9660",
        "pvd_preparer": pvd_sig,
        "sfo_title": sfo_title_out,
        "png_icons_watermarked": icons_patched,
    }))
}

fn watermark_single_file(
    path: &Path,
    text: &str,
    custom_title: Option<&str>,
) -> TaResult<Option<Value>> {
    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    // Check ISO9660 first
    if ext == "iso"
        || fs::metadata(path)
            .map(|m| m.len() >= 0x8800)
            .unwrap_or(false)
    {
        if let Ok(mut f) = fs::File::open(path) {
            let mut pvd_hdr = [0u8; 6];
            if f.seek(SeekFrom::Start(0x8000)).is_ok()
                && f.read_exact(&mut pvd_hdr).is_ok()
                && pvd_hdr[0] == 1
                && &pvd_hdr[1..6] == b"CD001"
            {
                return watermark_iso9660_file(path, text, custom_title).map(Some);
            }
        }
    }

    if fname.eq_ignore_ascii_case("PARAM.SFO") {
        let raw = fs::read(path).map_err(|e| TaError::io_error(e, fname))?;
        let (patched, new_title) = patch_param_sfo_bytes(&raw, text, custom_title)?;
        fs::write(path, patched).map_err(|e| TaError::io_error(e, fname))?;
        return Ok(Some(
            json!({"file": path.display().to_string(), "kind": "param_sfo", "sfo_title": new_title}),
        ));
    }

    if ext == "png" {
        let raw = fs::read(path).map_err(|e| TaError::io_error(e, fname))?;
        let is_psp_art =
            fname.eq_ignore_ascii_case("ICON0.PNG") || fname.eq_ignore_ascii_case("PIC1.PNG");
        let patched = watermark_png_bytes(&raw, text, is_psp_art, None)?;
        fs::write(path, patched).map_err(|e| TaError::io_error(e, fname))?;
        return Ok(Some(
            json!({"file": path.display().to_string(), "kind": "png", "visual_badge": is_psp_art}),
        ));
    }

    if fname == "System.json" {
        let raw = fs::read_to_string(path).map_err(|e| TaError::io_error(e, fname))?;
        if let Ok(mut val) = serde_json::from_str::<Value>(&raw) {
            if let Some(obj) = val.as_object_mut() {
                if let Some(gt) = obj
                    .get("gameTitle")
                    .and_then(Value::as_str)
                    .map(String::from)
                {
                    if !gt.contains(text) {
                        let new_gt = custom_title
                            .map(String::from)
                            .unwrap_or_else(|| format!("{gt} ({text})"));
                        obj.insert("gameTitle".to_string(), json!(new_gt));
                        fs::write(
                            path,
                            format!("{}\n", serde_json::to_string_pretty(&val).unwrap()),
                        )
                        .map_err(|e| TaError::io_error(e, fname))?;
                        return Ok(Some(
                            json!({"file": path.display().to_string(), "kind": "rpgmaker_system_title", "gameTitle": new_gt}),
                        ));
                    }
                }
            }
        }
    }

    if ext == "po" || ext == "pot" {
        let raw = fs::read_to_string(path).map_err(|e| TaError::io_error(e, fname))?;
        let header_line = format!("# Watermark: {text}\n");
        if !raw.contains(&header_line) {
            let mut updated = format!("{header_line}{raw}");
            let meta_tag = format!("\"X-Translation-Credit: {text}\\n\"\n");
            if let Some(pos) = updated.find("\"Content-Type:") {
                updated.insert_str(pos, &meta_tag);
            }
            fs::write(path, updated).map_err(|e| TaError::io_error(e, fname))?;
            return Ok(Some(
                json!({"file": path.display().to_string(), "kind": "gettext_po_header"}),
            ));
        }
    }

    if ext == "rpy" {
        let raw = fs::read_to_string(path).map_err(|e| TaError::io_error(e, fname))?;
        let marker = format!("# Watermark: {text}\n");
        if !raw.contains(&marker) {
            fs::write(path, format!("{marker}{raw}")).map_err(|e| TaError::io_error(e, fname))?;
            return Ok(Some(
                json!({"file": path.display().to_string(), "kind": "renpy_header"}),
            ));
        }
    }

    if ext == "srt" {
        let raw = fs::read_to_string(path).map_err(|e| TaError::io_error(e, fname))?;
        if !raw.contains(text) {
            // Only prepend an opening 0.1s..1.5s watermark cue if cue #1 starts at >= 00:00:02
            if raw.contains("00:00:0") && !raw.contains("00:00:00,") && !raw.contains("00:00:01,") {
                let updated = format!("0\n00:00:00,100 --> 00:00:01,500\n({text})\n\n{raw}");
                fs::write(path, updated).map_err(|e| TaError::io_error(e, fname))?;
                return Ok(Some(
                    json!({"file": path.display().to_string(), "kind": "srt_opening_cue"}),
                ));
            }
        }
    }

    Ok(None)
}

/// Apply non-intrusive author watermark to a file, ISO, or repacked directory.
pub fn apply_watermark(
    target_path: &Path,
    text: &str,
    custom_title: Option<&str>,
) -> TaResult<Value> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(TaError::value_error("Watermark text cannot be empty"));
    }
    let resolved = resolve_path(target_path);
    if !resolved.exists() {
        return Err(TaError::file_not_found(format!(
            "Watermark target does not exist: {}",
            resolved.display()
        )));
    }

    let mut modified: Vec<Value> = Vec::new();
    if resolved.is_file() {
        if let Some(info) = watermark_single_file(&resolved, trimmed, custom_title)? {
            modified.push(info);
        }
    } else {
        let mut files = Vec::new();
        for entry in WalkDir::new(&resolved).into_iter().filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_str().unwrap_or("");
            !SKIP_DIRS.contains(&name)
        }) {
            let entry = entry.map_err(|e| TaError::runtime_error(e.to_string()))?;
            if entry.file_type().is_file() {
                files.push(entry.into_path());
            }
        }
        files.sort();
        for fpath in files {
            if let Some(info) = watermark_single_file(&fpath, trimmed, custom_title)? {
                modified.push(info);
            }
        }
    }

    Ok(json!({
        "target_path": resolved.display().to_string(),
        "watermark_text": trimmed,
        "watermarked_count": modified.len(),
        "watermarked_targets": modified,
    }))
}
