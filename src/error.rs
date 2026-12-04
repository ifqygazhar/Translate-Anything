//! Structured error types matching Python error names for deterministic `--json` error reporting.

use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Equivalent to Python's `Path(p).resolve()` even when `p` or its tail components do not exist yet.
pub fn resolve_path(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// Escape non-printable format/separator characters (`U+00A0`, `U+200D`, control chars) matching Python `repr()`.
pub fn py_escape_nonprintable(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        let cp = ch as u32;
        if cp < 0x20 || (0x7F..=0xA0).contains(&cp) {
            out.push_str(&format!("\\x{cp:02x}"));
        } else if matches!(cp, 0x200B..=0x200F | 0x2028..=0x202F | 0xFEFF) {
            out.push_str(&format!("\\u{cp:04x}"));
        } else {
            out.push(ch);
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct TaError {
    pub kind: &'static str,
    pub message: String,
}

impl TaError {
    pub fn file_not_found(msg: impl Into<String>) -> Self {
        Self {
            kind: "FileNotFoundError",
            message: msg.into(),
        }
    }

    pub fn value_error(msg: impl Into<String>) -> Self {
        Self {
            kind: "ValueError",
            message: msg.into(),
        }
    }

    pub fn overflow_error(msg: impl Into<String>) -> Self {
        Self {
            kind: "OverflowError",
            message: msg.into(),
        }
    }

    pub fn key_error(msg: impl Into<String>) -> Self {
        Self {
            kind: "KeyError",
            message: msg.into(),
        }
    }

    pub fn runtime_error(msg: impl Into<String>) -> Self {
        Self {
            kind: "RuntimeError",
            message: msg.into(),
        }
    }

    pub fn io_error(err: std::io::Error, context: &str) -> Self {
        if err.kind() == std::io::ErrorKind::NotFound {
            Self::file_not_found(format!("{context}: {err}"))
        } else {
            Self {
                kind: "IOError",
                message: format!("{context}: {err}"),
            }
        }
    }
}

impl fmt::Display for TaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for TaError {}

pub type TaResult<T> = Result<T, TaError>;
