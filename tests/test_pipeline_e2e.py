"""End-to-end test suite for TranslateAnything (binary slots, multi-format AST, CLI, and MCP)."""

from __future__ import annotations

import gzip
import json
import os
import struct
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SRC_DIR = Path(__file__).resolve().parents[1] / "src"
if str(SRC_DIR) not in sys.path:
    sys.path.insert(0, str(SRC_DIR))

from translate_anything.auditor import apply_gaps, audit_output, extract_gaps
from translate_anything.codecs import GlyphTableCodec
from translate_anything.extractor import extract_project
from translate_anything.project import init_project
from translate_anything.recon import probe_target
from translate_anything.repacker import compress_gzip_for_slot, repack_project
from translate_anything.validator import validate_batches


def _build_ascii_word_tbl(path: Path) -> None:
    """Write a 16-bit word .tbl mapping printable ASCII to 0x0020..0x007E + newline 0x000A."""
    lines = ["000A=\n"]
    for code in range(0x20, 0x7F):
        ch = chr(code)
        if ch == "=":
            continue
        lines.append(f"{code:04X}={ch}")
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


class TranslateAnythingE2ETest(unittest.TestCase):
    def test_custom_tbl_fixed_binary_workflow_and_guards(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            proj = root / "work_bin"
            bin_dir = root / "raw_bin"
            bin_dir.mkdir(parents=True)

            init_project(
                proj,
                name="Persona Binary Test",
                source_lang="en",
                target_lang="id",
                adapter="psp_iso_binary",
                glyph_table_path="font.tbl",
            )
            _build_ascii_word_tbl(proj / "font.tbl")
            codec = GlyphTableCodec(table_path=proj / "font.tbl", word_endian="little")

            # Build binary with sentinel bytes around two fixed slots
            slot1_src = "Welcome to the shop!<FF02><FF04>Buy weapons here.<FF03>"
            slot1_enc = codec.encode(slot1_src)
            slot1_cap = len(slot1_enc) + 12  # 6 spare words at tail
            slot1_raw = slot1_enc + (b"\x00\x00" * 6)

            slot2_src = "You don't have enough cash.<FF03>"
            slot2_enc = codec.encode(slot2_src)
            slot2_cap = len(slot2_enc) + 8
            slot2_raw = slot2_enc + (b"\x00\x00" * 4)

            sentinel_head = b"HEAD_ANCHOR_1234"
            sentinel_mid = b"MID_ANCHOR_56789"
            sentinel_tail = b"TAIL_ANCHOR_ABCD"
            off1 = len(sentinel_head)
            off2 = off1 + slot1_cap + len(sentinel_mid)

            full_bin = sentinel_head + slot1_raw + sentinel_mid + slot2_raw + sentinel_tail
            bin_file = bin_dir / "EBOOT_SLOTS.BIN"
            bin_file.write_bytes(full_bin)

            spec = {
                "file": "EBOOT_SLOTS.BIN",
                "entries": [
                    {"id": "shop_01", "offset": off1, "raw_len": slot1_cap, "pad_byte_hex": "0000"},
                    {"id": "shop_02", "offset": off2, "raw_len": slot2_cap, "pad_byte_hex": "0000"},
                ],
            }
            spec_file = bin_dir / "eboot.binspec.json"
            spec_file.write_text(json.dumps(spec, indent=2), encoding="utf-8")

            ext_res = extract_project(proj, spec_file)
            self.assertEqual(ext_res["unique_units"], 2)

            batch_file = proj / "translated" / "batch_001.json"

            # 1. Untranslated batch must fail strict validation (SOURCE_LANG_LEAK + MISSING_TRANSLATION)
            v0 = validate_batches(proj, strict=True)
            self.assertFalse(v0["passed"])

            # 2. Test SUBRUN_BYTE_OVERFLOW, TOKEN_MISMATCH, and curly quotes auto-fix
            units = json.loads(batch_file.read_text(encoding="utf-8"))
            # First subrun in slot1_src is "Welcome to the shop!" (20 chars = 40B); make first subrun 25 chars (50B) -> overflow!
            units[0]["translated_text"] = "“Selamat datang petualang!”<FF02><FF04>Beli senjata.<FF03>"
            # Drop <FF03> on second unit -> TOKEN_MISMATCH
            units[1]["translated_text"] = "Uangmu tidak cukup."
            batch_file.write_text(json.dumps(units, ensure_ascii=False, indent=2), encoding="utf-8")

            v1 = validate_batches(proj, fix=True, strict=True)
            self.assertFalse(v1["passed"])
            codes = {i["code"] for i in v1["issues"]}
            self.assertIn("SUBRUN_BYTE_OVERFLOW", codes)
            self.assertIn("TOKEN_MISMATCH", codes)
            # Confirm `--fix` replaced curly quotes outside `<FF02>` tokens
            fixed_units = json.loads(batch_file.read_text(encoding="utf-8"))
            self.assertNotIn("\u201c", fixed_units[0]["translated_text"])

            # 3. Provide clean, slot-safe Indonesian translations
            fixed_units[0]["translated_text"] = "Selamat datang, Bos!<FF02><FF04>Beli senjata di sini.<FF03>"
            fixed_units[1]["translated_text"] = "Uangmu belum cukup.<FF03>"
            batch_file.write_text(json.dumps(fixed_units, ensure_ascii=False, indent=2), encoding="utf-8")

            v2 = validate_batches(proj, strict=True)
            self.assertTrue(v2["passed"], msg=f"Unexpected validation issues: {v2['issues']}")

            out_bin = root / "out" / "EBOOT_SLOTS.BIN"
            rep_res = repack_project(proj, output_path=out_bin)
            self.assertEqual(rep_res["patched_occurrences"], 2)

            rebuilt = out_bin.read_bytes()
            self.assertEqual(len(rebuilt), len(full_bin))
            self.assertEqual(rebuilt[: len(sentinel_head)], sentinel_head)
            self.assertEqual(rebuilt[off1 + slot1_cap : off2], sentinel_mid)
            self.assertEqual(rebuilt[off2 + slot2_cap :], sentinel_tail)

            audit = audit_output(proj, out_bin)
            self.assertTrue(audit.passed, msg=f"Audit failed: {audit.to_dict()}")
            self.assertEqual(audit.mid_text_blank_gaps, 0)
            self.assertEqual(audit.source_leak_count, 0)

    def test_multiformat_directory_and_gap_repair_loop_spanish(self) -> None:
        """Verify universal target language (`en -> es`) across RPG Maker JSON, PO, SRT, RPY, and MSG."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            src_dir = root / "game_src"
            src_dir.mkdir()

            # 1. RPG Maker MZ Map001.json
            map_data = {
                "bgm": {"name": "Town1", "volume": 90},
                "events": [
                    None,
                    {
                        "id": 1,
                        "name": "EV001",
                        "pages": [
                            {
                                "list": [
                                    {"code": 101, "parameters": ["Actor1", 0, 0, 2, "Guard"]},
                                    {"code": 401, "parameters": ["The castle gate is locked right now."]},
                                    {"code": 102, "parameters": [["Ask about the key", "Leave"], 1]},
                                ]
                            }
                        ],
                    },
                ],
            }
            (src_dir / "Map001.json").write_text(json.dumps(map_data, indent=2), encoding="utf-8")

            # 2. Gettext .po
            (src_dir / "ui.po").write_text(
                'msgid ""\nmsgstr ""\n"Content-Type: text/plain; charset=UTF-8\\n"\n\n'
                'msgid "Do you want to overwrite this save file?"\nmsgstr ""\n',
                encoding="utf-8",
            )

            # 3. SubRip .srt
            (src_dir / "opening.srt").write_text(
                "1\n00:00:01,000 --> 00:00:04,500\nThey didn't know what awaited them.\n",
                encoding="utf-8",
            )

            # 4. Ren'Py .rpy
            (src_dir / "script.rpy").write_text(
                'label start:\n    scene bg room\n    e "We should leave before midnight, [player]!"\n',
                encoding="utf-8",
            )

            # 5. Atlus .msg
            (src_dir / "event_01.msg").write_text(
                "[msg dlg_01 [Maya]]\n[tab]Let's check the rumor at the agency![end]\n",
                encoding="utf-8",
            )

            proj = root / "work_es"
            init_project(proj, name="Universal ES Test", source_lang="en", target_lang="es", batch_size=50)
            ext = extract_project(proj, src_dir)
            self.assertGreaterEqual(ext["unique_units"], 7)

            # Export gaps (all untranslated initially), translate into Spanish, and apply back
            gaps_info = extract_gaps(proj)
            self.assertEqual(gaps_info["gap_count"], ext["unique_units"])

            es_map = {
                "Guard": "Guardia",
                "EV001": "EV001",
                "The castle gate is locked right now.": "La puerta del castillo esta cerrada.",
                "Ask about the key": "Preguntar por la llave",
                "Leave": "Salir",
                "Do you want to overwrite this save file?": "Quieres sobrescribir este archivo?",
                "They didn't know what awaited them.": "No sabian lo que les esperaba.",
                "We should leave before midnight, [player]!": "Salgamos antes de medianoche, [player]!",
                "[tab]Let's check the rumor at the agency!": "[tab]Revisemos el rumor en la agencia!",
            }
            gaps_data = json.loads(Path(gaps_info["gaps_file"]).read_text(encoding="utf-8"))
            for item in gaps_data:
                item["translated_text"] = es_map[item["source_text"]]
            Path(gaps_info["gaps_file"]).write_text(json.dumps(gaps_data, ensure_ascii=False, indent=2), encoding="utf-8")

            applied = apply_gaps(proj)
            self.assertEqual(applied["units_updated"], ext["unique_units"])

            val = validate_batches(proj, strict=True)
            self.assertTrue(val["passed"], msg=f"ES validation failed: {val['issues']}")

            out_dir = root / "game_es"
            repack_project(proj, output_path=out_dir)

            # Verify non-translatable audio asset `Town1` was preserved untouched
            rebuilt_map = json.loads((out_dir / "Map001.json").read_text(encoding="utf-8"))
            self.assertEqual(rebuilt_map["bgm"]["name"], "Town1")
            self.assertEqual(
                rebuilt_map["events"][1]["pages"][0]["list"][1]["parameters"][0],
                "La puerta del castillo esta cerrada.",
            )

            aud = audit_output(proj, out_dir)
            self.assertTrue(aud.passed, msg=f"ES audit failed: {aud.to_dict()}")

    def test_recon_iso_prx_and_embedded_gzip_leak_audit(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            # 1. Synthetic PSP ISO header with valid PVD geometry (18 sectors * 2048)
            iso_path = root / "test_umd.iso"
            total_sectors = 18
            iso_buf = bytearray(total_sectors * 2048)
            marker = b"PSP_GAME ULUS-10584"
            iso_buf[0x100 : 0x100 + len(marker)] = marker
            pvd = bytearray(2048)
            pvd[0] = 1
            pvd[1:6] = b"CD001"
            pvd[8:40] = b"PSP GAME".ljust(32, b" ")
            pvd[40:72] = b"PERSONA2_IS".ljust(32, b" ")
            struct.pack_into("<I", pvd, 80, total_sectors)
            struct.pack_into("<H", pvd, 128, 2048)
            iso_buf[0x8000 : 0x8000 + 2048] = pvd
            iso_path.write_bytes(bytes(iso_buf))

            iso_probe = probe_target(iso_path)
            self.assertEqual(iso_probe["format"], "psp_iso")
            self.assertEqual(iso_probe["game_id"], "ULUS-10584")
            self.assertTrue(iso_probe["size_matches_pvd"])

            # 2. Synthetic encrypted ~PSP EBOOT.BIN with Kirk tag 0xD9160BF0
            prx_path = root / "EBOOT.BIN"
            prx_buf = bytearray(256)
            prx_buf[0:4] = b"~PSP"
            prx_buf[0x0A:0x12] = b"persona\x00"
            struct.pack_into("<I", prx_buf, 0x2C, 3836464)
            struct.pack_into("<I", prx_buf, 0xD0, 0xD9160BF0)
            prx_path.write_bytes(bytes(prx_buf))

            prx_probe = probe_target(prx_path)
            self.assertEqual(prx_probe["format"], "psp_prx_encrypted")
            self.assertEqual(prx_probe["details"]["kirk_tag"], "0xD9160BF0")

            # 3. Verify `audit_output` catches an uninjected script inside an embedded gzip container!
            proj = root / "work_gz"
            init_project(proj, name="Embedded Gzip Audit", source_lang="en", target_lang="id")
            src_json = root / "dlg.json"
            src_json.write_text(json.dumps({"line": "Welcome to the Velvet Room, guest."}), encoding="utf-8")
            extract_project(proj, src_json)
            bfile = proj / "translated" / "batch_001.json"
            bdata = json.loads(bfile.read_text(encoding="utf-8"))
            bdata[0]["translated_text"] = "Selamat datang di Velvet Room, tamu."
            bfile.write_text(json.dumps(bdata, indent=2), encoding="utf-8")

            # Build a fake `event.bin` whose embedded gzip stream STILL holds the English string
            leaked_gz = compress_gzip_for_slot(b"HDR\x00Welcome to the Velvet Room, guest.\x00", 1024)
            fake_event_bin = root / "event.bin"
            fake_event_bin.write_bytes(b"CONTAINER_INDEX\x00" + leaked_gz)

            bad_audit = audit_output(proj, fake_event_bin)
            self.assertFalse(bad_audit.passed)
            self.assertGreater(bad_audit.source_leak_count, 0)

    def test_cli_json_and_mcp_stdio_server(self) -> None:
        env = dict(os.environ)
        env["PYTHONPATH"] = str(SRC_DIR)

        # 1. CLI `--json` test
        cli_proc = subprocess.run(
            [sys.executable, "-m", "translate_anything.cli", "adapters", "--json"],
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        adapters = json.loads(cli_proc.stdout)
        adapter_names = {a["name"] for a in adapters}
        self.assertIn("psp_iso_binary", adapter_names)
        self.assertIn("rpgmaker_mv_mz", adapter_names)

        # 2. MCP Server (`JSON-RPC 2.0` NDJSON) test
        rpc_Side_Input = "\n".join(
            [
                json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}}),
                json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
                json.dumps({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "ta_list_adapters", "arguments": {}}}),
            ]
        ) + "\n"

        mcp_proc = subprocess.run(
            [sys.executable, "-m", "translate_anything.mcp_server"],
            input=rpc_Side_Input,
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        responses = [json.loads(line) for line in mcp_proc.stdout.strip().splitlines()]
        self.assertEqual(len(responses), 3)
        self.assertEqual(responses[0]["result"]["serverInfo"]["name"], "translate-anything-mcp")
        tool_names = {t["name"] for t in responses[1]["result"]["tools"]}
        self.assertIn("ta_probe", tool_names)
        self.assertIn("ta_audit", tool_names)
        self.assertFalse(responses[2]["result"]["isError"])


if __name__ == "__main__":
    unittest.main()
