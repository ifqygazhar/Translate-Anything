//! Native Model Context Protocol (MCP) JSON-RPC 2.0 stdio server (`translate-anything-mcp`).

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::auditor::{apply_gaps, audit_output, extract_gaps};
use crate::error::{TaError, TaResult};
use crate::extractor::extract_project;
use crate::project::{init_project, list_adapters, project_status, InitOptions};
use crate::recon::probe_target;
use crate::repacker::repack_project;
use crate::validator::validate_batches;
use crate::watermark::apply_watermark;
use crate::VERSION;

pub fn mcp_tools_list() -> Value {
    json!([
        {
            "name": "ta_probe",
            "description": "Inspect a game/app file, ROM, ISO, ELF, archive, or directory to identify formats, encodings, encryption tags, and recommended adapters.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target_path": {"type": "string", "description": "Absolute path to file or directory to inspect."},
                    "max_files": {"type": "integer", "default": 2000}
                },
                "required": ["target_path"]
            }
        },
        {
            "name": "ta_list_adapters",
            "description": "List built-in declarative engine & binary adapters (Ren'Py, RPG Maker, Unity, Gettext, SRT, PSP/Console Binary).",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "ta_init",
            "description": "Initialize a TranslateAnything workspace configured for any source -> target language requested by the user.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_dir": {"type": "string"},
                    "name": {"type": "string"},
                    "source_lang": {"type": "string", "default": "en"},
                    "target_lang": {"type": "string"},
                    "scope": {"type": "string", "default": "dialogue_and_battle"},
                    "adapter": {"type": "string"},
                    "encoding": {"type": "string"},
                    "glyph_table_path": {"type": "string"},
                    "max_line_width": {"type": "integer"},
                    "max_box_lines": {"type": "integer"},
                    "batch_size": {"type": "integer", "default": 100},
                    "watermark": {"type": "string", "description": "Optional author/team watermark text (disabled by default if omitted)."}
                },
                "required": ["project_dir", "name", "target_lang"]
            }
        },
        {
            "name": "ta_extract",
            "description": "Losslessly extract and deduplicate translatable strings from scripts, JSON, PO, SRT, RPY, MSG, or binaries into batches/batch_NNN.json.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_dir": {"type": "string"},
                    "input_path": {"type": "string"}
                },
                "required": ["project_dir", "input_path"]
            }
        },
        {
            "name": "ta_validate",
            "description": "Run strict zero-overflow & zero-leak checks (tokens, glyph table, max_bytes, per-sub-run bytes, line width, box lines, source language leaks).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_dir": {"type": "string"},
                    "batch_files": {"type": "array", "items": {"type": "string"}},
                    "fix": {"type": "boolean", "default": false},
                    "strict": {"type": "boolean", "default": true}
                },
                "required": ["project_dir"]
            }
        },
        {
            "name": "ta_repack",
            "description": "Rebuild localized files/binaries from translated batches after passing strict pre-flight validation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_dir": {"type": "string"},
                    "output_path": {"type": "string"},
                    "force": {"type": "boolean", "default": false},
                    "external_repack_cmd": {"type": "string"},
                    "watermark": {"type": "string", "description": "Optional author watermark text override."},
                    "no_watermark": {"type": "boolean", "default": false}
                },
                "required": ["project_dir"]
            }
        },
        {
            "name": "ta_audit",
            "description": "Audit repacked output directory, binary, ELF, or ISO9660 image directly for container integrity, mid-sentence holes, and uninjected/leaked source strings.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_dir": {"type": "string"},
                    "target_path": {"type": "string"}
                },
                "required": ["project_dir"]
            }
        },
        {
            "name": "ta_extract_gaps",
            "description": "Collect all untranslated, overflowing, or source-leaking units into translated/gaps_batch.json for targeted repair.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_dir": {"type": "string"},
                    "out_file": {"type": "string"}
                },
                "required": ["project_dir"]
            }
        },
        {
            "name": "ta_apply_gaps",
            "description": "Merge repaired entries from gaps_batch.json back into translated/batch_NNN.json.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_dir": {"type": "string"},
                    "gaps_file": {"type": "string"}
                },
                "required": ["project_dir"]
            }
        },
        {
            "name": "ta_status",
            "description": "Report translation completion percentage and strict validation status for a workspace.",
            "inputSchema": {
                "type": "object",
                "properties": {"project_dir": {"type": "string"}},
                "required": ["project_dir"]
            }
        },
        {
            "name": "ta_watermark",
            "description": "Optionally embed a non-intrusive author/team watermark into an ISO9660/PSP image (PVD, PARAM.SFO, ICON0/PIC1), PNG, RPG Maker System.json, PO, RPY, or SRT.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target_path": {"type": "string"},
                    "text": {"type": "string"},
                    "custom_title": {"type": "string"}
                },
                "required": ["target_path", "text"]
            }
        }
    ])
}

fn req_str<'a>(args: &'a Value, key: &str) -> TaResult<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| TaError::key_error(format!("Missing required string argument: {key}")))
}

pub fn dispatch_tool(name: &str, args: &Value) -> TaResult<Value> {
    match name {
        "ta_probe" => {
            let target = req_str(args, "target_path")?;
            let max_files = args
                .get("max_files")
                .and_then(Value::as_u64)
                .unwrap_or(2000) as usize;
            probe_target(Path::new(target), max_files)
        }
        "ta_list_adapters" => Ok(Value::Array(list_adapters())),
        "ta_init" => init_project(InitOptions {
            project_dir: PathBuf::from(req_str(args, "project_dir")?),
            name: req_str(args, "name")?.to_string(),
            source_lang: args
                .get("source_lang")
                .and_then(Value::as_str)
                .unwrap_or("en")
                .to_string(),
            target_lang: req_str(args, "target_lang")?.to_string(),
            scope: args
                .get("scope")
                .and_then(Value::as_str)
                .unwrap_or("dialogue_and_battle")
                .to_string(),
            adapter: args
                .get("adapter")
                .and_then(Value::as_str)
                .map(String::from),
            encoding: args
                .get("encoding")
                .and_then(Value::as_str)
                .map(String::from),
            glyph_table_path: args
                .get("glyph_table_path")
                .and_then(Value::as_str)
                .map(String::from),
            max_line_width: args
                .get("max_line_width")
                .and_then(Value::as_u64)
                .map(|n| n as usize),
            max_box_lines: args
                .get("max_box_lines")
                .and_then(Value::as_u64)
                .map(|n| n as usize),
            batch_size: args
                .get("batch_size")
                .and_then(Value::as_u64)
                .unwrap_or(100) as usize,
            watermark: args
                .get("watermark")
                .and_then(Value::as_str)
                .map(String::from),
        }),
        "ta_extract" => extract_project(
            Path::new(req_str(args, "project_dir")?),
            Path::new(req_str(args, "input_path")?),
        ),
        "ta_validate" => {
            let pdir = Path::new(req_str(args, "project_dir")?);
            let bfiles: Option<Vec<PathBuf>> = args
                .get("batch_files")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(PathBuf::from)
                        .collect()
                });
            let fix = args.get("fix").and_then(Value::as_bool).unwrap_or(false);
            let strict = args.get("strict").and_then(Value::as_bool).unwrap_or(true);
            validate_batches(pdir, bfiles.as_deref(), fix, strict)
        }
        "ta_repack" => {
            let pdir = Path::new(req_str(args, "project_dir")?);
            let out = args
                .get("output_path")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
            let cmd = args.get("external_repack_cmd").and_then(Value::as_str);
            let wm = args.get("watermark").and_then(Value::as_str);
            let no_wm = args
                .get("no_watermark")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            repack_project(pdir, out.as_deref(), force, cmd, wm, no_wm)
        }
        "ta_audit" => {
            let pdir = Path::new(req_str(args, "project_dir")?);
            let tpath = args
                .get("target_path")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            audit_output(pdir, tpath.as_deref()).map(|r| serde_json::to_value(r).unwrap())
        }
        "ta_extract_gaps" => {
            let pdir = Path::new(req_str(args, "project_dir")?);
            let out = args
                .get("out_file")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            extract_gaps(pdir, out.as_deref())
        }
        "ta_apply_gaps" => {
            let pdir = Path::new(req_str(args, "project_dir")?);
            let gfile = args
                .get("gaps_file")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            apply_gaps(pdir, gfile.as_deref())
        }
        "ta_status" => project_status(Path::new(req_str(args, "project_dir")?)),
        "ta_watermark" => {
            let tpath = Path::new(req_str(args, "target_path")?);
            let txt = req_str(args, "text")?;
            let ctitle = args.get("custom_title").and_then(Value::as_str);
            apply_watermark(tpath, txt, ctitle)
        }
        other => Err(TaError::key_error(format!("Unknown MCP tool: {other}"))),
    }
}

pub fn handle_rpc_message(msg: &Value) -> Option<Value> {
    let msg_id = msg.get("id")?;
    if msg_id.is_null() {
        return None;
    }
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    match method {
        "initialize" => {
            let proto = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05");
            Some(json!({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {
                    "protocolVersion": proto,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "translate-anything-mcp", "version": VERSION}
                }
            }))
        }
        "ping" => Some(json!({"jsonrpc": "2.0", "id": msg_id, "result": {}})),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": {"tools": mcp_tools_list()}
        })),
        "tools/call" => {
            let tname = params.get("name").and_then(Value::as_str).unwrap_or("");
            let targs = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match dispatch_tool(tname, &targs) {
                Ok(payload) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "content": [{"type": "text", "text": serde_json::to_string_pretty(&payload).unwrap()}],
                        "isError": false
                    }
                })),
                Err(exc) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "content": [{
                            "type": "text",
                            "text": serde_json::to_string(&json!({
                                "error": exc.message,
                                "error_type": exc.kind
                            })).unwrap()
                        }],
                        "isError": true
                    }
                })),
            }
        }
        other => Some(json!({
            "jsonrpc": "2.0",
            "id": msg_id,
            "error": {"code": -32601, "message": format!("Method not found: {other}")}
        })),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    NdJson,
    ContentLength,
}

fn read_rpc_message<R: BufRead>(reader: &mut R) -> io::Result<Option<(Value, Framing)>> {
    loop {
        let mut first_line = String::new();
        let n = reader.read_line(&mut first_line)?;
        if n == 0 {
            return Ok(None);
        }
        let stripped = first_line.trim();
        if stripped.is_empty() {
            continue;
        }
        if stripped.to_ascii_lowercase().starts_with("content-length:") {
            let len_str = stripped.split_once(':').map(|x| x.1).unwrap_or("0").trim();
            let length: usize = len_str
                .parse()
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            loop {
                let mut hdr = String::new();
                let hn = reader.read_line(&mut hdr)?;
                if hn == 0 || hdr.trim().is_empty() {
                    break;
                }
            }
            let mut body = vec![0u8; length];
            reader.read_exact(&mut body)?;
            let parsed: Value = serde_json::from_slice(&body)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            return Ok(Some((parsed, Framing::ContentLength)));
        }
        let parsed: Value = serde_json::from_str(stripped)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        return Ok(Some((parsed, Framing::NdJson)));
    }
}

fn write_rpc_message<W: Write>(writer: &mut W, resp: &Value, framing: Framing) -> io::Result<()> {
    let encoded =
        serde_json::to_vec(resp).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    match framing {
        Framing::ContentLength => {
            write!(writer, "Content-Length: {}\r\n\r\n", encoded.len())?;
            writer.write_all(&encoded)?;
        }
        Framing::NdJson => {
            writer.write_all(&encoded)?;
            writer.write_all(b"\n")?;
        }
    }
    writer.flush()
}

pub fn run_mcp_stdio() -> i32 {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();

    loop {
        match read_rpc_message(&mut reader) {
            Ok(Some((msg, framing))) => {
                if let Some(resp) = handle_rpc_message(&msg) {
                    if write_rpc_message(&mut writer, &resp, framing).is_err() {
                        return 1;
                    }
                }
            }
            Ok(None) => return 0,
            Err(_) => return 1,
        }
    }
}
