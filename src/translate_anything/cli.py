"""Agent-native CLI entrypoint (`translate-anything`) with deterministic `--json` output."""

from __future__ import annotations

import argparse
import json
import sys
from typing import Any

from . import __version__
from .auditor import apply_gaps, audit_output, extract_gaps
from .extractor import extract_project
from .project import init_project, list_adapters, project_status
from .recon import probe_target
from .repacker import repack_project
from .validator import validate_batches


def _emit(payload: Any, as_json: bool) -> None:
    if as_json:
        print(json.dumps(payload, ensure_ascii=False, indent=2))
        return

    if isinstance(payload, list):
        for item in payload:
            print(f"- {item.get('name', 'item')}: {item.get('description', '')}")
        return

    if isinstance(payload, dict):
        for k, v in payload.items():
            if isinstance(v, (dict, list)):
                print(f"{k}: {json.dumps(v, ensure_ascii=False)}")
            else:
                print(f"{k}: {v}")
        return

    print(payload)


def build_parser() -> argparse.ArgumentParser:
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument("--json", action="store_true", dest="sub_json", help="Emit machine-readable JSON output")

    parser = argparse.ArgumentParser(
        prog="translate-anything",
        description="Universal AI-agent game/ROM/ISO/app localization & patching harness.",
    )
    parser.add_argument("--version", action="version", version=f"%(prog)s {__version__}")
    parser.add_argument("--json", action="store_true", dest="root_json", help="Emit machine-readable JSON output")

    sub = parser.add_subparsers(dest="command", required=True)

    p_probe = sub.add_parser("probe", parents=[common], help="Inspect target file, binary, ISO, or directory")
    p_probe.add_argument("target", help="File or directory to inspect")
    p_probe.add_argument("--max-files", type=int, default=2000, help="Max files to scan in directory mode")

    sub.add_parser("adapters", parents=[common], help="List built-in engine & binary adapters")

    p_init = sub.add_parser("init", parents=[common], help="Initialize a localization project workspace")
    p_init.add_argument("project_dir", help="Directory for the translation workspace")
    p_init.add_argument("--name", required=True, help="Human-readable game or application title")
    p_init.add_argument("--source-lang", default="en", help="Source language code (e.g. en, ja, zh, ko)")
    p_init.add_argument("--target-lang", required=True, help="Target language code requested by user (e.g. id, es, pt, fr, ar)")
    p_init.add_argument(
        "--scope",
        default="dialogue_and_battle",
        choices=["full", "dialogue_and_battle", "dialogue_only", "ui_only"],
        help="Localization scope policy",
    )
    p_init.add_argument("--adapter", default=None, help="Engine/container preset adapter name")
    p_init.add_argument("--encoding", default=None, help="Override text encoding (utf-8, utf-16le, shift_jis, ascii)")
    p_init.add_argument("--glyph-table", default=None, help="Relative path to custom .tbl or .json glyph table")
    p_init.add_argument("--max-line-width", type=int, default=None, help="Override visible characters per line limit")
    p_init.add_argument("--max-box-lines", type=int, default=None, help="Override visible lines per dialogue box limit")
    p_init.add_argument("--batch-size", type=int, default=100, help="Unique strings per batch JSON file")

    p_ext = sub.add_parser("extract", parents=[common], help="Extract & deduplicate translatable units into batches")
    p_ext.add_argument("project_dir", help="Initialized project workspace directory")
    p_ext.add_argument("input_path", help="Source file, .binspec.json, or directory to extract")

    p_val = sub.add_parser("validate", parents=[common], help="Validate translated batches against byte/screen/leak rules")
    p_val.add_argument("project_dir", help="Project workspace directory")
    p_val.add_argument("batches", nargs="*", help="Optional specific batch file paths")
    p_val.add_argument("--fix", action="store_true", help="Auto-normalize curly quotes/dashes outside control tokens")
    p_val.add_argument("--no-strict", action="store_true", help="Downgrade source-language leak checks to warnings")

    p_rep = sub.add_parser("repack", parents=[common], help="Rebuild localized files/binaries from translated batches")
    p_rep.add_argument("project_dir", help="Project workspace directory")
    p_rep.add_argument("--output", default=None, help="Destination file or directory (default: <project_dir>/repacked)")
    p_rep.add_argument("--force", action="store_true", help="Bypass strict validation gate before repacking")
    p_rep.add_argument("--cmd", default=None, help="Optional external repack command (e.g. ISO/archive builder)")

    p_aud = sub.add_parser("audit", parents=[common], help="Audit built output/ISO/binary for integrity, holes, and leaks")
    p_aud.add_argument("project_dir", help="Project workspace directory")
    p_aud.add_argument("target_path", nargs="?", default=None, help="Built ISO/binary/directory to audit")

    p_gaps = sub.add_parser("extract-gaps", parents=[common], help="Export all failing/untranslated units to gaps_batch.json")
    p_gaps.add_argument("project_dir", help="Project workspace directory")
    p_gaps.add_argument("--out", default=None, help="Output path for gaps JSON")

    p_apply = sub.add_parser("apply-gaps", parents=[common], help="Merge fixed gaps_batch.json back into translated batches")
    p_apply.add_argument("project_dir", help="Project workspace directory")
    p_apply.add_argument("--gaps", default=None, help="Input path for fixed gaps JSON")

    p_stat = sub.add_parser("status", parents=[common], help="Show translation progress and validation health")
    p_stat.add_argument("project_dir", help="Project workspace directory")

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    as_json = bool(args.root_json or getattr(args, "sub_json", False))

    try:
        if args.command == "probe":
            res = probe_target(args.target, max_files=args.max_files)
            _emit(res, as_json)
            return 0

        if args.command == "adapters":
            res = list_adapters()
            _emit(res, as_json)
            return 0

        if args.command == "init":
            res = init_project(
                project_dir=args.project_dir,
                name=args.name,
                source_lang=args.source_lang,
                target_lang=args.target_lang,
                scope=args.scope,
                adapter=args.adapter,
                encoding=args.encoding,
                glyph_table_path=args.glyph_table,
                max_line_width=args.max_line_width,
                max_box_lines=args.max_box_lines,
                batch_size=args.batch_size,
            )
            _emit(res, as_json)
            return 0

        if args.command == "extract":
            res = extract_project(args.project_dir, args.input_path)
            _emit(res, as_json)
            return 0

        if args.command == "validate":
            res = validate_batches(
                args.project_dir,
                batch_files=args.batches or None,
                fix=args.fix,
                strict=not args.no_strict,
            )
            _emit(res, as_json)
            return 0 if res["passed"] else 1

        if args.command == "repack":
            res = repack_project(
                args.project_dir,
                output_path=args.output,
                force=args.force,
                external_repack_cmd=args.cmd,
            )
            _emit(res, as_json)
            return 0

        if args.command == "audit":
            report = audit_output(args.project_dir, target_path=args.target_path).to_dict()
            _emit(report, as_json)
            return 0 if report["passed"] else 1

        if args.command == "extract-gaps":
            res = extract_gaps(args.project_dir, out_file=args.out)
            _emit(res, as_json)
            return 0

        if args.command == "apply-gaps":
            res = apply_gaps(args.project_dir, gaps_file=args.gaps)
            _emit(res, as_json)
            return 0

        if args.command == "status":
            res = project_status(args.project_dir)
            _emit(res, as_json)
            return 0

    except Exception as exc:
        if as_json:
            print(json.dumps({"ok": False, "error": str(exc), "error_type": type(exc).__name__}, ensure_ascii=False))
        else:
            print(f"ERROR [{type(exc).__name__}]: {exc}", file=sys.stderr)
        return 2

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
