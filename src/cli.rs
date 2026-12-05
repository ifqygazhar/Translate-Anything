//! Agent-native CLI parser & dispatcher (`translate-anything`) with deterministic `--json` output.

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use serde_json::Value;

use crate::auditor::{apply_gaps, audit_output, extract_gaps};
use crate::error::{py_escape_nonprintable, TaError};
use crate::extractor::extract_project;
use crate::project::{init_project, list_adapters, project_status, InitOptions};
use crate::recon::probe_target;
use crate::repacker::repack_project;
use crate::validator::validate_batches;
use crate::watermark::apply_watermark;

const VALID_SCOPES: &[&str] = &["full", "dialogue_and_battle", "dialogue_only", "ui_only"];

const INIT_USAGE_BANNER: &str = "\
usage: translate-anything init [-h] [--json] --name NAME
                               [--source-lang SOURCE_LANG]
                               --target-lang TARGET_LANG
                               [--scope {full,dialogue_and_battle,dialogue_only,ui_only}]
                               [--adapter ADAPTER] [--encoding ENCODING]
                               [--glyph-table GLYPH_TABLE]
                               [--max-line-width MAX_LINE_WIDTH]
                               [--max-box-lines MAX_BOX_LINES]
                               [--batch-size BATCH_SIZE]
                               project_dir";

#[derive(Debug, Parser)]
#[command(
    name = "translate-anything",
    version,
    about = "Universal AI-agent game/ROM/ISO/app localization & patching harness."
)]
pub struct Cli {
    /// Emit machine-readable JSON output
    #[arg(long = "json", global = true)]
    pub as_json: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Inspect target file, binary, ISO, or directory
    Probe {
        /// File or directory to inspect
        target: String,
        /// Max files to scan in directory mode
        #[arg(long, default_value_t = 2000)]
        max_files: usize,
    },
    /// List built-in engine & binary adapters
    Adapters,
    /// Initialize a localization project workspace
    Init {
        /// Directory for the translation workspace
        project_dir: String,
        /// Human-readable game or application title
        #[arg(long)]
        name: String,
        /// Source language code (e.g. en, ja, zh, ko)
        #[arg(long, default_value = "en")]
        source_lang: String,
        /// Target language code requested by user (e.g. id, es, pt, fr, ar)
        #[arg(long)]
        target_lang: String,
        /// Localization scope policy
        #[arg(long, default_value = "dialogue_and_battle")]
        scope: String,
        /// Engine/container preset adapter name
        #[arg(long)]
        adapter: Option<String>,
        /// Override text encoding (utf-8, utf-16le, shift_jis, ascii)
        #[arg(long)]
        encoding: Option<String>,
        /// Relative path to custom .tbl or .json glyph table
        #[arg(long)]
        glyph_table: Option<String>,
        /// Override visible characters per line limit
        #[arg(long)]
        max_line_width: Option<usize>,
        /// Override visible lines per dialogue box limit
        #[arg(long)]
        max_box_lines: Option<usize>,
        /// Unique strings per batch JSON file
        #[arg(long, default_value_t = 100)]
        batch_size: usize,
        /// Optional author/team watermark text (disabled by default unless provided)
        #[arg(long)]
        watermark: Option<String>,
    },
    /// Extract & deduplicate translatable units into batches
    Extract {
        /// Initialized project workspace directory
        project_dir: String,
        /// Source file, .binspec.json, or directory to extract
        input_path: String,
    },
    /// Validate translated batches against byte/screen/leak rules
    Validate {
        /// Project workspace directory
        project_dir: String,
        /// Optional specific batch file paths
        batches: Vec<String>,
        /// Auto-normalize curly quotes/dashes outside control tokens
        #[arg(long)]
        fix: bool,
        /// Downgrade source-language leak checks to warnings
        #[arg(long)]
        no_strict: bool,
    },
    /// Rebuild localized files/binaries from translated batches
    Repack {
        /// Project workspace directory
        project_dir: String,
        /// Destination file or directory (default: <project_dir>/repacked)
        #[arg(long)]
        output: Option<String>,
        /// Bypass strict validation gate before repacking
        #[arg(long)]
        force: bool,
        /// Optional external repack command (e.g. ISO/archive builder)
        #[arg(long)]
        cmd: Option<String>,
        /// Optional author watermark override to apply during repack
        #[arg(long)]
        watermark: Option<String>,
        /// Explicitly disable watermark during repack even if enabled in config
        #[arg(long)]
        no_watermark: bool,
    },
    /// Apply optional non-intrusive author watermark to a built ISO, PNG, PO, RPY, SRT, or directory
    Watermark {
        /// File, ISO image, or directory to watermark
        target_path: String,
        /// Author/team watermark text (e.g. "Patch ID by bulin project")
        #[arg(long)]
        text: String,
        /// Optional custom full title override for PARAM.SFO / System.json
        #[arg(long)]
        title: Option<String>,
    },
    /// Audit built output/ISO/binary for integrity, holes, and leaks
    Audit {
        /// Project workspace directory
        project_dir: String,
        /// Built ISO/binary/directory to audit
        target_path: Option<String>,
    },
    /// Export all failing/untranslated units to gaps_batch.json
    ExtractGaps {
        /// Project workspace directory
        project_dir: String,
        /// Output path for gaps JSON
        #[arg(long)]
        out: Option<String>,
    },
    /// Merge fixed gaps_batch.json back into translated batches
    ApplyGaps {
        /// Project workspace directory
        project_dir: String,
        /// Input path for fixed gaps JSON
        #[arg(long)]
        gaps: Option<String>,
    },
    /// Show translation progress and validation health
    Status {
        /// Project workspace directory
        project_dir: String,
    },
}

fn emit(payload: &Value, as_json: bool) {
    if as_json {
        println!("{}", serde_json::to_string_pretty(payload).unwrap());
        return;
    }

    match payload {
        Value::Array(arr) => {
            for item in arr {
                let name = item.get("name").and_then(Value::as_str).unwrap_or("item");
                let desc = item
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                println!("- {name}: {desc}");
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                match v {
                    Value::String(s) => println!("{k}: {s}"),
                    Value::Null => println!("{k}: None"),
                    Value::Bool(b) => println!("{k}: {}", if *b { "True" } else { "False" }),
                    Value::Number(n) => println!("{k}: {n}"),
                    _ => println!("{k}: {}", serde_json::to_string(v).unwrap()),
                }
            }
        }
        _ => println!("{payload}"),
    }
}

fn emit_error(err: &TaError, as_json: bool) {
    if as_json {
        println!(
            "{{\"ok\": false, \"error\": {}, \"error_type\": {}}}",
            serde_json::to_string(&err.message).unwrap(),
            serde_json::to_string(err.kind).unwrap()
        );
    } else {
        eprintln!("ERROR [{}]: {}", err.kind, err.message);
    }
}

pub fn run_cli_from<I, T>(itr: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let cli = match Cli::try_parse_from(itr) {
        Ok(c) => c,
        Err(e) => {
            let code = e.exit_code();
            let _ = e.print();
            return code;
        }
    };

    let as_json = cli.as_json;
    let outcome: Result<(Value, i32), TaError> = match cli.command {
        Commands::Probe { target, max_files } => {
            probe_target(&PathBuf::from(target), max_files).map(|v| (v, 0))
        }
        Commands::Adapters => Ok((Value::Array(list_adapters()), 0)),
        Commands::Init {
            project_dir,
            name,
            source_lang,
            target_lang,
            scope,
            adapter,
            encoding,
            glyph_table,
            max_line_width,
            max_box_lines,
            batch_size,
            watermark,
        } => {
            if !VALID_SCOPES.contains(&scope.as_str()) {
                eprintln!(
                    "{INIT_USAGE_BANNER}\ntranslate-anything init: error: argument --scope: invalid choice: '{}' (choose from 'full', 'dialogue_and_battle', 'dialogue_only', 'ui_only')",
                    py_escape_nonprintable(&scope)
                );
                return 2;
            }
            init_project(InitOptions {
                project_dir: PathBuf::from(project_dir),
                name,
                source_lang,
                target_lang,
                scope,
                adapter,
                encoding,
                glyph_table_path: glyph_table,
                max_line_width,
                max_box_lines,
                batch_size,
                watermark,
            })
            .map(|v| (v, 0))
        }
        Commands::Extract {
            project_dir,
            input_path,
        } => {
            extract_project(&PathBuf::from(project_dir), &PathBuf::from(input_path)).map(|v| (v, 0))
        }
        Commands::Validate {
            project_dir,
            batches,
            fix,
            no_strict,
        } => {
            let bpaths: Vec<PathBuf> = batches.into_iter().map(PathBuf::from).collect();
            validate_batches(
                &PathBuf::from(project_dir),
                if bpaths.is_empty() {
                    None
                } else {
                    Some(&bpaths)
                },
                fix,
                !no_strict,
            )
            .map(|v| {
                let passed = v.get("passed").and_then(Value::as_bool).unwrap_or(false);
                (v, if passed { 0 } else { 1 })
            })
        }
        Commands::Repack {
            project_dir,
            output,
            force,
            cmd,
            watermark,
            no_watermark,
        } => repack_project(
            &PathBuf::from(project_dir),
            output.map(PathBuf::from).as_deref(),
            force,
            cmd.as_deref(),
            watermark.as_deref(),
            no_watermark,
        )
        .map(|v| (v, 0)),
        Commands::Watermark {
            target_path,
            text,
            title,
        } => apply_watermark(&PathBuf::from(target_path), &text, title.as_deref()).map(|v| (v, 0)),
        Commands::Audit {
            project_dir,
            target_path,
        } => audit_output(
            &PathBuf::from(project_dir),
            target_path.map(PathBuf::from).as_deref(),
        )
        .map(|rep| {
            let passed = rep.passed;
            (
                serde_json::to_value(rep).unwrap(),
                if passed { 0 } else { 1 },
            )
        }),
        Commands::ExtractGaps { project_dir, out } => extract_gaps(
            &PathBuf::from(project_dir),
            out.map(PathBuf::from).as_deref(),
        )
        .map(|v| (v, 0)),
        Commands::ApplyGaps { project_dir, gaps } => apply_gaps(
            &PathBuf::from(project_dir),
            gaps.map(PathBuf::from).as_deref(),
        )
        .map(|v| (v, 0)),
        Commands::Status { project_dir } => {
            project_status(&PathBuf::from(project_dir)).map(|v| (v, 0))
        }
    };

    match outcome {
        Ok((val, code)) => {
            emit(&val, as_json);
            code
        }
        Err(err) => {
            emit_error(&err, as_json);
            2
        }
    }
}
