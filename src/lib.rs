//! Core library for `TranslateAnything` — agent-native universal localization & binary patching harness.

pub mod auditor;
pub mod cli;
pub mod codecs;
pub mod error;
pub mod extractor;
pub mod mcp_server;
pub mod models;
pub mod project;
pub mod recon;
pub mod repacker;
pub mod validator;
pub mod watermark;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
