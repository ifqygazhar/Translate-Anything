//! Core data models matching the `TranslateAnything` JSON contract 1:1.

use serde::{Deserialize, Serialize};
use serde_json::Value;

fn default_max_line_width() -> usize {
    42
}

fn default_max_box_lines() -> usize {
    3
}

fn default_box_separators() -> Vec<String> {
    vec![
        "[clear]".to_string(),
        "[1107]".to_string(),
        "[E1][E2]".to_string(),
        "<FF02><FF04>".to_string(),
        "<FF02><FF01>".to_string(),
        "\n\n".to_string(),
    ]
}

fn default_line_separator() -> String {
    "\n".to_string()
}

fn default_speaker_pattern() -> String {
    r#"^(\[color\([^\)]+\)\].*?\[color\(white\)\]|\"[^\n]+|<FF1B>[^<]+)$"#.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenLimits {
    #[serde(default = "default_max_line_width")]
    pub max_line_width: usize,
    #[serde(default = "default_max_box_lines")]
    pub max_box_lines: usize,
    #[serde(default = "default_box_separators")]
    pub box_separators: Vec<String>,
    #[serde(default = "default_line_separator")]
    pub line_separator: String,
    #[serde(default = "default_speaker_pattern")]
    pub speaker_pattern: String,
}

impl Default for ScreenLimits {
    fn default() -> Self {
        Self {
            max_line_width: default_max_line_width(),
            max_box_lines: default_max_box_lines(),
            box_separators: default_box_separators(),
            line_separator: default_line_separator(),
            speaker_pattern: default_speaker_pattern(),
        }
    }
}

fn default_source_lang() -> String {
    "en".to_string()
}

fn default_target_lang() -> String {
    "id".to_string()
}

fn default_scope() -> String {
    "dialogue_and_battle".to_string()
}

fn default_encoding() -> String {
    "utf-8".to_string()
}

fn default_token_regex() -> String {
    r"(\[[^\]]+\]|<[0-9A-Fa-f]{4}>|\{[A-Za-z0-9_:*]+\}|%[sd]|\$\{[^}]+\})".to_string()
}

fn default_flexible_tokens() -> Vec<String> {
    vec!["[tab]".to_string()]
}

fn default_forbid_chars() -> Vec<String> {
    vec![
        "\u{201c}".to_string(),
        "\u{201d}".to_string(),
        "\u{2014}".to_string(),
        "\u{2013}".to_string(),
    ]
}

fn default_batch_size() -> usize {
    100
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WatermarkConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectConfig {
    pub name: String,
    #[serde(default = "default_source_lang")]
    pub source_lang: String,
    #[serde(default = "default_target_lang")]
    pub target_lang: String,
    #[serde(default = "default_scope")]
    pub scope: String,
    #[serde(default = "default_encoding")]
    pub encoding: String,
    #[serde(default)]
    pub glyph_table_path: Option<String>,
    #[serde(default = "default_token_regex")]
    pub token_regex: String,
    #[serde(default = "default_flexible_tokens")]
    pub flexible_tokens: Vec<String>,
    #[serde(default = "default_forbid_chars")]
    pub forbid_chars: Vec<String>,
    #[serde(default)]
    pub screen: ScreenLimits,
    #[serde(default = "default_batch_size")]
    pub batch_size: usize,
    #[serde(default)]
    pub watermark: WatermarkConfig,
}

impl ProjectConfig {
    pub fn new(
        name: impl Into<String>,
        source_lang: impl Into<String>,
        target_lang: impl Into<String>,
        scope: impl Into<String>,
        batch_size: usize,
    ) -> Self {
        Self {
            name: name.into(),
            source_lang: source_lang.into(),
            target_lang: target_lang.into(),
            scope: scope.into(),
            encoding: default_encoding(),
            glyph_table_path: None,
            token_regex: default_token_regex(),
            flexible_tokens: default_flexible_tokens(),
            forbid_chars: default_forbid_chars(),
            screen: ScreenLimits::default(),
            batch_size,
            watermark: WatermarkConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextUnit {
    pub id: String,
    pub category: String,
    pub sample_file: String,
    pub sample_key: String,
    pub count: usize,
    pub source_text: String,
    #[serde(default)]
    pub translated_text: String,
    #[serde(default)]
    pub max_bytes: Option<usize>,
    #[serde(default)]
    pub per_run_max_bytes: Option<Vec<usize>>,
    #[serde(default)]
    pub context_prev: String,
    #[serde(default)]
    pub context_next: String,
    #[serde(default)]
    pub notes: String,
}

fn default_pad_hex() -> String {
    "00".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OccurrenceRecord {
    pub file: String,
    pub key: String,
    pub unit_id: String,
    #[serde(default)]
    pub offset: Option<usize>,
    #[serde(default)]
    pub raw_len: Option<usize>,
    #[serde(default = "default_pad_hex")]
    pub pad_byte_hex: String,
}

fn default_severity() -> String {
    "error".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub batch: String,
    pub unit_id: String,
    pub code: String,
    pub message: String,
    #[serde(default = "default_severity")]
    pub severity: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditReport {
    pub target_path: String,
    pub container_type: String,
    pub integrity_ok: bool,
    pub integrity_details: Value,
    pub mid_text_blank_gaps: usize,
    pub source_leak_count: usize,
    pub source_leak_samples: Vec<Value>,
    pub checked_files: usize,
    pub passed: bool,
}
