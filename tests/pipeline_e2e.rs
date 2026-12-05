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
        watermark: None,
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
    let rep_res = repack_project(&proj, Some(&out_bin), false, None, None, false).unwrap();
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
        watermark: None,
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
    repack_project(&proj, Some(&out_dir), false, None, None, false).unwrap();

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
        watermark: None,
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
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 11);
    assert!(!lines[2]["result"]["isError"].as_bool().unwrap());
}

fn make_test_png_rgb(width: u32, height: u32) -> Vec<u8> {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;

    fn crc32(chunks: &[&[u8]]) -> u32 {
        let mut c = 0xFFFF_FFFFu32;
        for slice in chunks {
            for &b in *slice {
                c ^= b as u32;
                for _ in 0..8 {
                    c = if c & 1 != 0 {
                        (c >> 1) ^ 0xEDB8_8320
                    } else {
                        c >> 1
                    };
                }
            }
        }
        !c
    }
    fn push_chunk(buf: &mut Vec<u8>, ctype: &[u8; 4], data: &[u8]) {
        buf.extend_from_slice(&(data.len() as u32).to_be_bytes());
        buf.extend_from_slice(ctype);
        buf.extend_from_slice(data);
        buf.extend_from_slice(&crc32(&[ctype, data]).to_be_bytes());
    }

    let stride = (width as usize) * 3;
    let mut row = Vec::with_capacity(1 + stride);
    row.push(0u8);
    for x in 0..width {
        row.extend_from_slice(&[(x & 0xFF) as u8, 40, 90]);
    }
    let raw = row.repeat(height as usize);
    let mut z = ZlibEncoder::new(Vec::new(), Compression::best());
    z.write_all(&raw).unwrap();
    let idat = z.finish().unwrap();

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 2;
    push_chunk(&mut png, b"IHDR", &ihdr);
    push_chunk(&mut png, b"IDAT", &idat);
    push_chunk(&mut png, b"IEND", &[]);
    png
}

fn make_test_param_sfo(title: &str) -> Vec<u8> {
    let key_table = b"TITLE\0\0\0"; // 8 bytes, 4-byte aligned
    let d_max = 128u32;
    let mut data_buf = vec![0u8; d_max as usize];
    data_buf[..title.len()].copy_from_slice(title.as_bytes());
    let d_len = (title.len() + 1) as u32;

    let key_off = 20u32 + 16u32; // 1 index entry
    let data_off = key_off + (key_table.len() as u32);
    let mut sfo = Vec::new();
    sfo.extend_from_slice(b"\x00PSF");
    sfo.extend_from_slice(&0x0000_0101u32.to_le_bytes());
    sfo.extend_from_slice(&key_off.to_le_bytes());
    sfo.extend_from_slice(&data_off.to_le_bytes());
    sfo.extend_from_slice(&1u32.to_le_bytes()); // count = 1

    // Index entry 0: TITLE
    sfo.extend_from_slice(&0u16.to_le_bytes()); // k_off
    sfo.extend_from_slice(&0x0204u16.to_le_bytes()); // UTF-8 null-term format
    sfo.extend_from_slice(&d_len.to_le_bytes());
    sfo.extend_from_slice(&d_max.to_le_bytes());
    sfo.extend_from_slice(&0u32.to_le_bytes()); // d_off

    sfo.extend_from_slice(key_table);
    sfo.extend_from_slice(&data_buf);
    sfo
}

fn push_iso_dir_record(sector: &mut Vec<u8>, lba: u32, data_len: u32, flags: u8, ident: &[u8]) {
    let id_len = ident.len();
    let mut rec_len = 33 + id_len;
    if !rec_len.is_multiple_of(2) {
        rec_len += 1;
    }
    let start = sector.len();
    sector.resize(start + rec_len, 0);
    sector[start] = rec_len as u8;
    sector[start + 2..start + 6].copy_from_slice(&lba.to_le_bytes());
    sector[start + 6..start + 10].copy_from_slice(&lba.to_be_bytes());
    sector[start + 10..start + 14].copy_from_slice(&data_len.to_le_bytes());
    sector[start + 14..start + 18].copy_from_slice(&data_len.to_be_bytes());
    sector[start + 25] = flags;
    sector[start + 28..start + 30].copy_from_slice(&1u16.to_le_bytes());
    sector[start + 30..start + 32].copy_from_slice(&1u16.to_be_bytes());
    sector[start + 32] = id_len as u8;
    sector[start + 33..start + 33 + id_len].copy_from_slice(ident);
}

#[test]
fn test_optional_watermark_disabled_by_default_and_opt_in_iso_and_project() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let src_dir = root.join("src_app");
    fs::create_dir_all(&src_dir).unwrap();

    fs::write(
        src_dir.join("System.json"),
        r#"{"gameTitle": "Persona Quest"}"#,
    )
    .unwrap();
    fs::write(
        src_dir.join("ui.po"),
        "msgid \"\"\nmsgstr \"\"\n\"Content-Type: text/plain; charset=UTF-8\\n\"\n\nmsgid \"Start Game\"\nmsgstr \"\"\n",
    )
    .unwrap();
    fs::write(
        src_dir.join("script.rpy"),
        "label start:\n    e \"Welcome back to the Velvet Room.\"\n",
    )
    .unwrap();
    fs::write(src_dir.join("ICON0.PNG"), make_test_png_rgb(144, 80)).unwrap();

    // 1. Default mode: watermark is strictly disabled (`enabled: false`, `watermark: null`)
    let proj_off = root.join("proj_no_wm");
    let init_off = init_project(InitOptions {
        project_dir: proj_off.clone(),
        name: "No Watermark Test".to_string(),
        source_lang: "en".to_string(),
        target_lang: "id".to_string(),
        scope: "full".to_string(),
        adapter: None,
        encoding: None,
        glyph_table_path: None,
        max_line_width: None,
        max_box_lines: None,
        batch_size: 50,
        watermark: None,
    })
    .unwrap();
    assert!(init_off["watermark"].is_null());

    extract_project(&proj_off, &src_dir).unwrap();
    let batch_off = proj_off.join("translated").join("batch_001.json");
    let mut units_off: Vec<Value> =
        serde_json::from_str(&fs::read_to_string(&batch_off).unwrap()).unwrap();
    for u in &mut units_off {
        let tr = match u["source_text"].as_str().unwrap() {
            "Persona Quest" => "Kisah Persona",
            "Start Game" => "Mulai Permainan",
            "Welcome back to the Velvet Room." => "Selamat datang kembali di Velvet Room.",
            other => panic!("Unexpected unit: {other}"),
        };
        u["translated_text"] = json!(tr);
    }
    fs::write(
        &batch_off,
        serde_json::to_string_pretty(&units_off).unwrap(),
    )
    .unwrap();

    let out_off = root.join("out_no_wm");
    let rep_off = repack_project(&proj_off, Some(&out_off), false, None, None, false).unwrap();
    assert!(rep_off["watermark"].is_null());
    let sys_off: Value =
        serde_json::from_str(&fs::read_to_string(out_off.join("System.json")).unwrap()).unwrap();
    assert_eq!(sys_off["gameTitle"], "Kisah Persona");
    assert!(!fs::read_to_string(out_off.join("ui.po"))
        .unwrap()
        .contains("X-Translation-Credit"));
    assert!(!fs::read_to_string(out_off.join("script.rpy"))
        .unwrap()
        .contains("# Watermark:"));

    // 2. Opt-in mode: watermark enabled in `init` -> automatically applied in `repack`, unless `no_watermark: true`
    let wm_text = "Patch ID by bulin project";
    let proj_on = root.join("proj_with_wm");
    let init_on = init_project(InitOptions {
        project_dir: proj_on.clone(),
        name: "With Watermark Test".to_string(),
        source_lang: "en".to_string(),
        target_lang: "id".to_string(),
        scope: "full".to_string(),
        adapter: None,
        encoding: None,
        glyph_table_path: None,
        max_line_width: None,
        max_box_lines: None,
        batch_size: 50,
        watermark: Some(wm_text.to_string()),
    })
    .unwrap();
    assert_eq!(init_on["watermark"], wm_text);

    extract_project(&proj_on, &src_dir).unwrap();
    fs::write(
        proj_on.join("translated").join("batch_001.json"),
        serde_json::to_string_pretty(&units_off).unwrap(),
    )
    .unwrap();

    let out_on = root.join("out_with_wm");
    let rep_on = repack_project(&proj_on, Some(&out_on), false, None, None, false).unwrap();
    assert_eq!(rep_on["watermark"]["watermarked_count"], 4);

    let sys_on: Value =
        serde_json::from_str(&fs::read_to_string(out_on.join("System.json")).unwrap()).unwrap();
    assert_eq!(
        sys_on["gameTitle"],
        "Kisah Persona (Patch ID by bulin project)"
    );
    assert!(fs::read_to_string(out_on.join("ui.po"))
        .unwrap()
        .contains("X-Translation-Credit: Patch ID by bulin project"));
    assert!(fs::read_to_string(out_on.join("script.rpy"))
        .unwrap()
        .starts_with("# Watermark: Patch ID by bulin project\n"));
    let icon_bytes = fs::read(out_on.join("ICON0.PNG")).unwrap();
    assert!(icon_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(icon_bytes
        .windows(b"Comment\0Patch ID by bulin project".len())
        .any(|w| w == b"Comment\0Patch ID by bulin project"));

    let aud_on = audit_output(&proj_on, Some(&out_on)).unwrap();
    assert!(
        aud_on.passed,
        "Audit failed on watermarked output: {aud_on:?}"
    );

    // Suppressing watermark via `--no-watermark` (`no_watermark = true`)
    let out_suppressed = root.join("out_suppressed_wm");
    let rep_sup = repack_project(&proj_on, Some(&out_suppressed), false, None, None, true).unwrap();
    assert!(rep_sup["watermark"].is_null());
    let sys_sup: Value =
        serde_json::from_str(&fs::read_to_string(out_suppressed.join("System.json")).unwrap())
            .unwrap();
    assert_eq!(sys_sup["gameTitle"], "Kisah Persona");

    // 3. Standalone CLI `watermark` subcommand on a synthetic PSP ISO9660 image
    let sfo_raw = make_test_param_sfo("Shin Megami Tensei: Persona");
    let png_raw = make_test_png_rgb(144, 80);
    let png_sectors = png_raw.len().div_ceil(2048).max(2) as u32;
    let total_sectors = 21u32 + png_sectors;
    let mut iso = vec![0u8; (total_sectors as usize) * 2048];

    let mut root_dir = Vec::new();
    push_iso_dir_record(&mut root_dir, 18, 2048, 2, &[0]);
    push_iso_dir_record(&mut root_dir, 18, 2048, 2, &[1]);
    push_iso_dir_record(&mut root_dir, 19, 2048, 2, b"PSP_GAME");
    root_dir.resize(2048, 0);

    let mut psp_dir = Vec::new();
    push_iso_dir_record(&mut psp_dir, 19, 2048, 2, &[0]);
    push_iso_dir_record(&mut psp_dir, 18, 2048, 2, &[1]);
    push_iso_dir_record(&mut psp_dir, 20, sfo_raw.len() as u32, 0, b"PARAM.SFO;1");
    push_iso_dir_record(&mut psp_dir, 21, png_raw.len() as u32, 0, b"ICON0.PNG;1");
    psp_dir.resize(2048, 0);

    let mut pvd = vec![0u8; 2048];
    pvd[0] = 1;
    pvd[1..6].copy_from_slice(b"CD001");
    pvd[8..16].copy_from_slice(b"PSP GAME");
    pvd[40..50].copy_from_slice(b"PERSONA_ID");
    pvd[80..84].copy_from_slice(&total_sectors.to_le_bytes());
    pvd[128..130].copy_from_slice(&2048u16.to_le_bytes());
    // Root directory record at PVD[156..190]
    pvd[156] = 34;
    pvd[158..162].copy_from_slice(&18u32.to_le_bytes());
    pvd[166..170].copy_from_slice(&2048u32.to_le_bytes());

    iso[16 * 2048..17 * 2048].copy_from_slice(&pvd);
    iso[18 * 2048..19 * 2048].copy_from_slice(&root_dir);
    iso[19 * 2048..20 * 2048].copy_from_slice(&psp_dir);
    iso[20 * 2048..20 * 2048 + sfo_raw.len()].copy_from_slice(&sfo_raw);
    iso[21 * 2048..21 * 2048 + png_raw.len()].copy_from_slice(&png_raw);

    let iso_path = root.join("P1_PATCH_TEST.iso");
    fs::write(&iso_path, &iso).unwrap();

    let cli_bin = env!("CARGO_BIN_EXE_translate-anything");
    let wm_out = Command::new(cli_bin)
        .args([
            "watermark",
            iso_path.to_str().unwrap(),
            "--text",
            wm_text,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        wm_out.status.success(),
        "CLI watermark stderr: {}",
        String::from_utf8_lossy(&wm_out.stderr)
    );
    let wm_json: Value = serde_json::from_slice(&wm_out.stdout).unwrap();
    assert_eq!(wm_json["watermarked_count"], 1);
    let target0 = &wm_json["watermarked_targets"][0];
    assert_eq!(target0["kind"], "iso9660");
    assert_eq!(target0["pvd_preparer"], "PATCH ID BY BULIN PROJECT");
    assert_eq!(
        target0["sfo_title"],
        "Shin Megami Tensei: Persona (Patch ID by bulin project)"
    );
    assert_eq!(target0["png_icons_watermarked"], 1);

    let patched_iso = fs::read(&iso_path).unwrap();
    assert_eq!(patched_iso.len(), (total_sectors as usize) * 2048);
    assert_eq!(
        &patched_iso[16 * 2048 + 446..16 * 2048 + 471],
        b"PATCH ID BY BULIN PROJECT"
    );
    let sec21 = &patched_iso[21 * 2048..];
    assert!(sec21.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(sec21
        .windows(b"Comment\0Patch ID by bulin project".len())
        .any(|w| w == b"Comment\0Patch ID by bulin project"));

    let probe_after = probe_target(&iso_path, 10).unwrap();
    assert!(probe_after["size_matches_pvd"].as_bool().unwrap());
}
