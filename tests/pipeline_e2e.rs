use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use tempfile::tempdir;
use translate_anything::auditor::{apply_gaps, audit_output, extract_gaps};
use translate_anything::codecs::{GlyphTableCodec, WordEndian};
use translate_anything::extractor::extract_project;
use translate_anything::project::{init_project, InitOptions};
use translate_anything::recon::probe_target;
use translate_anything::repacker::{compress_gzip_for_slot, repack_project};
use translate_anything::validator::validate_batches;

fn build_ascii_word_tbl(path: &Path) {
    let mut lines = vec!["000A=\\n".to_string()];
    for code in 0x20u16..0x7Fu16 {
        let ch = char::from(code as u8);
        if ch == '=' {
            continue;
        }
        lines.push(format!("{code:04X}={ch}"));
    }
    fs::write(path, format!("{}\n", lines.join("\n"))).unwrap();
}

#[test]
fn test_custom_tbl_fixed_binary_workflow_and_guards() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let proj = root.join("work_bin");
    let bin_dir = root.join("raw_bin");
    fs::create_dir_all(&bin_dir).unwrap();

    init_project(InitOptions {
        project_dir: proj.clone(),
        name: "Persona Binary Test".to_string(),
        source_lang: "en".to_string(),
        target_lang: "id".to_string(),
        scope: "dialogue_and_battle".to_string(),
        adapter: Some("psp_iso_binary".to_string()),
        encoding: None,
        glyph_table_path: Some("font.tbl".to_string()),
        max_line_width: None,
        max_box_lines: None,
        batch_size: 100,
    })
    .unwrap();

    build_ascii_word_tbl(&proj.join("font.tbl"));
    let codec =
        GlyphTableCodec::new("utf-8", Some(&proj.join("font.tbl")), WordEndian::Little).unwrap();

    let slot1_src = "Welcome to the shop!<FF02><FF04>Buy weapons here.<FF03>";
    let slot1_enc = codec.encode(slot1_src).unwrap();
    let slot1_cap = slot1_enc.len() + 12;
    let mut slot1_raw = slot1_enc.clone();
    slot1_raw.resize(slot1_cap, 0);

    let slot2_src = "You don't have enough cash.<FF03>";
    let slot2_enc = codec.encode(slot2_src).unwrap();
    let slot2_cap = slot2_enc.len() + 8;
    let mut slot2_raw = slot2_enc.clone();
    slot2_raw.resize(slot2_cap, 0);

    let sentinel_head = b"HEAD_ANCHOR_1234";
    let sentinel_mid = b"MID_ANCHOR_56789";
    let sentinel_tail = b"TAIL_ANCHOR_ABCD";
    let off1 = sentinel_head.len();
    let off2 = off1 + slot1_cap + sentinel_mid.len();

    let mut full_bin = Vec::new();
    full_bin.extend_from_slice(sentinel_head);
    full_bin.extend_from_slice(&slot1_raw);
    full_bin.extend_from_slice(sentinel_mid);
    full_bin.extend_from_slice(&slot2_raw);
    full_bin.extend_from_slice(sentinel_tail);

    let bin_file = bin_dir.join("EBOOT_SLOTS.BIN");
    fs::write(&bin_file, &full_bin).unwrap();

    let spec = json!({
        "file": "EBOOT_SLOTS.BIN",
        "entries": [
            {"id": "shop_01", "offset": off1, "raw_len": slot1_cap, "pad_byte_hex": "0000"},
            {"id": "shop_02", "offset": off2, "raw_len": slot2_cap, "pad_byte_hex": "0000"}
        ]
    });
    let spec_file = bin_dir.join("eboot.binspec.json");
    fs::write(&spec_file, serde_json::to_string_pretty(&spec).unwrap()).unwrap();

    let ext_res = extract_project(&proj, &spec_file).unwrap();
    assert_eq!(ext_res["unique_units"], 2);

    let batch_file = proj.join("translated").join("batch_001.json");
    let v0 = validate_batches(&proj, None, false, true).unwrap();
    assert!(!v0["passed"].as_bool().unwrap());

    let mut units: Vec<Value> =
        serde_json::from_str(&fs::read_to_string(&batch_file).unwrap()).unwrap();
    units[0]["translated_text"] =
        json!("“Selamat datang petualang!”<FF02><FF04>Beli senjata.<FF03>");
    units[1]["translated_text"] = json!("Uangmu tidak cukup.");
    fs::write(&batch_file, serde_json::to_string_pretty(&units).unwrap()).unwrap();

    let v1 = validate_batches(&proj, None, true, true).unwrap();
    assert!(!v1["passed"].as_bool().unwrap());
    let codes: Vec<&str> = v1["issues"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i.get("code").and_then(Value::as_str))
        .collect();
    assert!(codes.contains(&"SUBRUN_BYTE_OVERFLOW"));
    assert!(codes.contains(&"TOKEN_MISMATCH"));

    let mut fixed_units: Vec<Value> =
        serde_json::from_str(&fs::read_to_string(&batch_file).unwrap()).unwrap();
    assert!(!fixed_units[0]["translated_text"]
        .as_str()
        .unwrap()
        .contains('\u{201c}'));

    fixed_units[0]["translated_text"] =
        json!("Selamat datang, Bos!<FF02><FF04>Beli senjata di sini.<FF03>");
    fixed_units[1]["translated_text"] = json!("Uangmu belum cukup.<FF03>");
    fs::write(
        &batch_file,
        serde_json::to_string_pretty(&fixed_units).unwrap(),
    )
    .unwrap();

    let v2 = validate_batches(&proj, None, false, true).unwrap();
    assert!(
        v2["passed"].as_bool().unwrap(),
        "Validation issues: {:?}",
        v2["issues"]
    );

    let out_bin = root.join("out").join("EBOOT_SLOTS.BIN");
    let rep_res = repack_project(&proj, Some(&out_bin), false, None).unwrap();
    assert_eq!(rep_res["patched_occurrences"], 2);

    let rebuilt = fs::read(&out_bin).unwrap();
    assert_eq!(rebuilt.len(), full_bin.len());
    assert_eq!(&rebuilt[..sentinel_head.len()], sentinel_head);
    assert_eq!(&rebuilt[off1 + slot1_cap..off2], sentinel_mid);
    assert_eq!(&rebuilt[off2 + slot2_cap..], sentinel_tail);

    let audit = audit_output(&proj, Some(&out_bin)).unwrap();
    assert!(audit.passed);
    assert_eq!(audit.mid_text_blank_gaps, 0);
    assert_eq!(audit.source_leak_count, 0);
}

#[test]
fn test_multiformat_directory_and_gap_repair_spanish() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let src_dir = root.join("game_src");
    fs::create_dir_all(&src_dir).unwrap();

    let map_data = json!({
        "bgm": {"name": "Town1", "volume": 90},
        "events": [
            null,
            {
                "id": 1,
                "name": "EV001",
                "pages": [{
                    "list": [
                        {"code": 101, "parameters": ["Actor1", 0, 0, 2, "Guard"]},
                        {"code": 401, "parameters": ["The castle gate is locked right now."]},
                        {"code": 102, "parameters": [["Ask about the key", "Leave"], 1]}
                    ]
                }]
            }
        ]
    });
    fs::write(
        src_dir.join("Map001.json"),
        serde_json::to_string_pretty(&map_data).unwrap(),
    )
    .unwrap();
    fs::write(
        src_dir.join("ui.po"),
        "msgid \"\"\nmsgstr \"\"\n\"Content-Type: text/plain; charset=UTF-8\\n\"\n\nmsgid \"Do you want to overwrite this save file?\"\nmsgstr \"\"\n",
    )
    .unwrap();
    fs::write(
        src_dir.join("opening.srt"),
        "1\n00:00:01,000 --> 00:00:04,500\nThey didn't know what awaited them.\n",
    )
    .unwrap();
    fs::write(
        src_dir.join("script.rpy"),
        "label start:\n    scene bg room\n    e \"We should leave before midnight, [player]!\"\n",
    )
    .unwrap();
    fs::write(
        src_dir.join("event_01.msg"),
        "[msg dlg_01 [Maya]]\n[tab]Let's check the rumor at the agency![end]\n",
    )
    .unwrap();

    let proj = root.join("work_es");
    init_project(InitOptions {
        project_dir: proj.clone(),
        name: "Universal ES Test".to_string(),
        source_lang: "en".to_string(),
        target_lang: "es".to_string(),
        scope: "dialogue_and_battle".to_string(),
        adapter: None,
        encoding: None,
        glyph_table_path: None,
        max_line_width: None,
        max_box_lines: None,
        batch_size: 50,
    })
    .unwrap();

    let ext = extract_project(&proj, &src_dir).unwrap();
    let unit_cnt = ext["unique_units"].as_u64().unwrap() as usize;
    assert!(unit_cnt >= 7);

    let gaps_info = extract_gaps(&proj, None).unwrap();
    assert_eq!(gaps_info["gap_count"], unit_cnt);

    let gaps_path = Path::new(gaps_info["gaps_file"].as_str().unwrap());
    let mut gaps_data: Vec<Value> =
        serde_json::from_str(&fs::read_to_string(gaps_path).unwrap()).unwrap();
    for item in &mut gaps_data {
        let translated = match item["source_text"].as_str().unwrap() {
            "Guard" => "Guardia",
            "EV001" => "EV001",
            "The castle gate is locked right now." => "La puerta del castillo esta cerrada.",
            "Ask about the key" => "Preguntar por la llave",
            "Leave" => "Salir",
            "Do you want to overwrite this save file?" => "Quieres sobrescribir este archivo?",
            "They didn't know what awaited them." => "No sabian lo que les esperaba.",
            "We should leave before midnight, [player]!" => {
                "Salgamos antes de medianoche, [player]!"
            }
            "[tab]Let's check the rumor at the agency!" => "[tab]Revisemos el rumor en la agencia!",
            other => panic!("Unexpected source_text: {other}"),
        };
        item["translated_text"] = json!(translated);
    }
    fs::write(gaps_path, serde_json::to_string_pretty(&gaps_data).unwrap()).unwrap();

    let applied = apply_gaps(&proj, None).unwrap();
    assert_eq!(applied["units_updated"], unit_cnt);

    let val = validate_batches(&proj, None, false, true).unwrap();
    assert!(
        val["passed"].as_bool().unwrap(),
        "Issues: {:?}",
        val["issues"]
    );

    let out_dir = root.join("game_es");
    repack_project(&proj, Some(&out_dir), false, None).unwrap();

    let rebuilt_map: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("Map001.json")).unwrap()).unwrap();
    assert_eq!(rebuilt_map["bgm"]["name"], "Town1");
    assert_eq!(
        rebuilt_map["events"][1]["pages"][0]["list"][1]["parameters"][0],
        "La puerta del castillo esta cerrada."
    );

    let aud = audit_output(&proj, Some(&out_dir)).unwrap();
    assert!(aud.passed);
}

#[test]
fn test_recon_iso_prx_and_embedded_gzip_leak_audit() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    let iso_path = root.join("test_umd.iso");
    let total_sectors = 18u32;
    let mut iso_buf = vec![0u8; (total_sectors as usize) * 2048];
    let marker = b"PSP_GAME ULUS-10584";
    iso_buf[0x100..0x100 + marker.len()].copy_from_slice(marker);

    let mut pvd = vec![0u8; 2048];
    pvd[0] = 1;
    pvd[1..6].copy_from_slice(b"CD001");
    pvd[8..16].copy_from_slice(b"PSP GAME");
    pvd[40..51].copy_from_slice(b"PERSONA2_IS");
    pvd[80..84].copy_from_slice(&total_sectors.to_le_bytes());
    pvd[128..130].copy_from_slice(&2048u16.to_le_bytes());
    iso_buf[0x8000..0x8000 + 2048].copy_from_slice(&pvd);
    fs::write(&iso_path, &iso_buf).unwrap();

    let iso_probe = probe_target(&iso_path, 100).unwrap();
    assert_eq!(iso_probe["format"], "psp_iso");
    assert_eq!(iso_probe["game_id"], "ULUS-10584");
    assert!(iso_probe["size_matches_pvd"].as_bool().unwrap());

    let prx_path = root.join("EBOOT.BIN");
    let mut prx_buf = vec![0u8; 256];
    prx_buf[0..4].copy_from_slice(b"~PSP");
    prx_buf[0x0A..0x12].copy_from_slice(b"persona\0");
    prx_buf[0x2C..0x30].copy_from_slice(&3_836_464u32.to_le_bytes());
    prx_buf[0xD0..0xD4].copy_from_slice(&0xD916_0BF0u32.to_le_bytes());
    fs::write(&prx_path, &prx_buf).unwrap();

    let prx_probe = probe_target(&prx_path, 100).unwrap();
    assert_eq!(prx_probe["format"], "psp_prx_encrypted");
    assert_eq!(prx_probe["details"]["kirk_tag"], "0xD9160BF0");

    let proj = root.join("work_gz");
    init_project(InitOptions {
        project_dir: proj.clone(),
        name: "Embedded Gzip Audit".to_string(),
        source_lang: "en".to_string(),
        target_lang: "id".to_string(),
        scope: "dialogue_and_battle".to_string(),
        adapter: None,
        encoding: None,
        glyph_table_path: None,
        max_line_width: None,
        max_box_lines: None,
        batch_size: 100,
    })
    .unwrap();

    let src_json = root.join("dlg.json");
    fs::write(
        &src_json,
        r#"{"line": "Welcome to the Velvet Room, guest."}"#,
    )
    .unwrap();
    extract_project(&proj, &src_json).unwrap();
    let bfile = proj.join("translated").join("batch_001.json");
    let mut bdata: Vec<Value> = serde_json::from_str(&fs::read_to_string(&bfile).unwrap()).unwrap();
    bdata[0]["translated_text"] = json!("Selamat datang di Velvet Room, tamu.");
    fs::write(&bfile, serde_json::to_string_pretty(&bdata).unwrap()).unwrap();

    let leaked_gz =
        compress_gzip_for_slot(b"HDR\0Welcome to the Velvet Room, guest.\0", 1024).unwrap();
    let mut fake_container = b"CONTAINER_INDEX\0".to_vec();
    fake_container.extend_from_slice(&leaked_gz);
    let fake_event_bin = root.join("event.bin");
    fs::write(&fake_event_bin, fake_container).unwrap();

    let bad_audit = audit_output(&proj, Some(&fake_event_bin)).unwrap();
    assert!(!bad_audit.passed);
    assert!(bad_audit.source_leak_count > 0);
}

#[test]
fn test_cli_and_mcp_binaries_e2e() {
    let cli_bin = env!("CARGO_BIN_EXE_translate-anything");
    let mcp_bin = env!("CARGO_BIN_EXE_translate-anything-mcp");

    let out = Command::new(cli_bin)
        .args(["adapters", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let adapters: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(adapters.len(), 6);

    let mut child = Command::new(mcp_bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let reqs = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "ta_list_adapters", "arguments": {}}}),
    ];
    {
        let stdin = child.stdin.as_mut().unwrap();
        for r in &reqs {
            writeln!(stdin, "{}", serde_json::to_string(r).unwrap()).unwrap();
        }
    }
    let mcp_out = child.wait_with_output().unwrap();
    assert!(mcp_out.status.success());
    let lines: Vec<Value> = String::from_utf8_lossy(&mcp_out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(
        lines[0]["result"]["serverInfo"]["name"],
        "translate-anything-mcp"
    );
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 10);
    assert!(!lines[2]["result"]["isError"].as_bool().unwrap());
}
