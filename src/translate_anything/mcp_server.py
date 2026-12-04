"""Zero-dependency Model Context Protocol (MCP) JSON-RPC 2.0 stdio server (`translate-anything-mcp`)."""

from __future__ import annotations

import json
import sys
from typing import Any, BinaryIO

from . import __version__
from .auditor import apply_gaps, audit_output, extract_gaps
from .extractor import extract_project
from .project import init_project, list_adapters, project_status
from .recon import probe_target
from .repacker import repack_project
from .validator import validate_batches

MCP_TOOLS: list[dict[str, Any]] = [
    {
        "name": "ta_probe",
        "description": "Inspect a game/app file, ROM, ISO, ELF, archive, or directory to identify formats, encodings, encryption tags, and recommended adapters.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "target_path": {"type": "string", "description": "Absolute path to file or directory to inspect."},
                "max_files": {"type": "integer", "default": 2000},
            },
            "required": ["target_path"],
        },
    },
    {
        "name": "ta_list_adapters",
        "description": "List built-in declarative engine & binary adapters (Ren'Py, RPG Maker, Unity, Gettext, SRT, PSP/Console Binary).",
        "inputSchema": {"type": "object", "properties": {}},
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
            },
            "required": ["project_dir", "name", "target_lang"],
        },
    },
    {
        "name": "ta_extract",
        "description": "Losslessly extract and deduplicate translatable strings from scripts, JSON, PO, SRT, RPY, MSG, or binaries into batches/batch_NNN.json.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project_dir": {"type": "string"},
                "input_path": {"type": "string"},
            },
            "required": ["project_dir", "input_path"],
        },
    },
    {
        "name": "ta_validate",
        "description": "Run strict zero-overflow & zero-leak checks (tokens, glyph table, max_bytes, per-sub-run bytes, line width, box lines, source language leaks).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project_dir": {"type": "string"},
                "batch_files": {"type": "array", "items": {"type": "string"}},
                "fix": {"type": "boolean", "default": False},
                "strict": {"type": "boolean", "default": True},
            },
            "required": ["project_dir"],
        },
    },
    {
        "name": "ta_repack",
        "description": "Rebuild localized files/binaries from translated batches after passing strict pre-flight validation.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project_dir": {"type": "string"},
                "output_path": {"type": "string"},
                "force": {"type": "boolean", "default": False},
                "external_repack_cmd": {"type": "string"},
            },
            "required": ["project_dir"],
        },
    },
    {
        "name": "ta_audit",
        "description": "Audit repacked output directory, binary, ELF, or ISO9660 image directly for container integrity, mid-sentence holes, and uninjected/leaked source strings.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project_dir": {"type": "string"},
                "target_path": {"type": "string"},
            },
            "required": ["project_dir"],
        },
    },
    {
        "name": "ta_extract_gaps",
        "description": "Collect all untranslated, overflowing, or source-leaking units into translated/gaps_batch.json for targeted repair.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project_dir": {"type": "string"},
                "out_file": {"type": "string"},
            },
            "required": ["project_dir"],
        },
    },
    {
        "name": "ta_apply_gaps",
        "description": "Merge repaired entries from gaps_batch.json back into translated/batch_NNN.json.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project_dir": {"type": "string"},
                "gaps_file": {"type": "string"},
            },
            "required": ["project_dir"],
        },
    },
    {
        "name": "ta_status",
        "description": "Report translation completion percentage and strict validation status for a workspace.",
        "inputSchema": {
            "type": "object",
            "properties": {"project_dir": {"type": "string"}},
            "required": ["project_dir"],
        },
    },
]


def dispatch_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "ta_probe":
        return probe_target(args["target_path"], max_files=args.get("max_files", 2000))
    if name == "ta_list_adapters":
        return list_adapters()
    if name == "ta_init":
        return init_project(
            project_dir=args["project_dir"],
            name=args["name"],
            source_lang=args.get("source_lang", "en"),
            target_lang=args["target_lang"],
            scope=args.get("scope", "dialogue_and_battle"),
            adapter=args.get("adapter"),
            encoding=args.get("encoding"),
            glyph_table_path=args.get("glyph_table_path"),
            max_line_width=args.get("max_line_width"),
            max_box_lines=args.get("max_box_lines"),
            batch_size=args.get("batch_size", 100),
        )
    if name == "ta_extract":
        return extract_project(args["project_dir"], args["input_path"])
    if name == "ta_validate":
        return validate_batches(
            args["project_dir"],
            batch_files=args.get("batch_files"),
            fix=bool(args.get("fix", False)),
            strict=bool(args.get("strict", True)),
        )
    if name == "ta_repack":
        return repack_project(
            args["project_dir"],
            output_path=args.get("output_path"),
            force=bool(args.get("force", False)),
            external_repack_cmd=args.get("external_repack_cmd"),
        )
    if name == "ta_audit":
        return audit_output(args["project_dir"], target_path=args.get("target_path")).to_dict()
    if name == "ta_extract_gaps":
        return extract_gaps(args["project_dir"], out_file=args.get("out_file"))
    if name == "ta_apply_gaps":
        return apply_gaps(args["project_dir"], gaps_file=args.get("gaps_file"))
    if name == "ta_status":
        return project_status(args["project_dir"])
    raise KeyError(f"Unknown MCP tool: {name}")


def handle_rpc_message(msg: dict[str, Any]) -> dict[str, Any] | None:
    method = msg.get("method")
    msg_id = msg.get("id")
    params = msg.get("params") or {}

    # Notifications have no `id` and expect no response
    if msg_id is None:
        return None

    if method == "initialize":
        protocol_version = params.get("protocolVersion", "2024-11-05")
        return {
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": {
                "protocolVersion": protocol_version,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "translate-anything-mcp", "version": __version__},
            },
        }

    if method == "ping":
        return {"jsonrpc": "2.0", "id": msg_id, "result": {}}

    if method == "tools/list":
        return {"jsonrpc": "2.0", "id": msg_id, "result": {"tools": MCP_TOOLS}}

    if method == "tools/call":
        tool_name = params.get("name", "")
        tool_args = params.get("arguments") or {}
        try:
            payload = dispatch_tool(tool_name, tool_args)
            return {
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {
                    "content": [{"type": "text", "text": json.dumps(payload, ensure_ascii=False, indent=2)}],
                    "isError": False,
                },
            }
        except Exception as exc:
            return {
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {
                    "content": [
                        {
                            "type": "text",
                            "text": json.dumps(
                                {"error": str(exc), "error_type": type(exc).__name__},
                                ensure_ascii=False,
                            ),
                        }
                    ],
                    "isError": True,
                },
            }

    return {
        "jsonrpc": "2.0",
        "id": msg_id,
        "error": {"code": -32601, "message": f"Method not found: {method}"},
    }


def _read_message(stream: BinaryIO) -> tuple[dict[str, Any] | None, str]:
    """Read either newline-delimited JSON-RPC or Content-Length framed JSON-RPC."""
    while True:
        first_line = stream.readline()
        if not first_line:
            return None, "ndjson"
        stripped = first_line.strip()
        if not stripped:
            continue
        if stripped.lower().startswith(b"content-length:"):
            length = int(stripped.split(b":", 1)[1].strip())
            # Consume remaining headers until blank line
            while True:
                hdr = stream.readline()
                if not hdr or hdr.strip() == b"":
                    break
            body = stream.read(length)
            return json.loads(body.decode("utf-8")), "content-length"
        return json.loads(stripped.decode("utf-8")), "ndjson"


def _write_message(stream: BinaryIO, response: dict[str, Any], framing: str) -> None:
    encoded = json.dumps(response, ensure_ascii=False).encode("utf-8")
    if framing == "content-length":
        header = f"Content-Length: {len(encoded)}\r\n\r\n".encode("ascii")
        stream.write(header + encoded)
    else:
        stream.write(encoded + b"\n")
    stream.flush()


def main() -> int:
    stdin = sys.stdin.buffer
    stdout = sys.stdout.buffer
    while True:
        msg, framing = _read_message(stdin)
        if msg is None:
            break
        resp = handle_rpc_message(msg)
        if resp is not None:
            _write_message(stdout, resp, framing)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
