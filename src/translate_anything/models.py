"""Core data models for TranslateAnything."""

from __future__ import annotations

from dataclasses import asdict, dataclass, field
from typing import Any


@dataclass
class ScreenLimits:
    max_line_width: int = 42
    max_box_lines: int = 3
    box_separators: list[str] = field(
        default_factory=lambda: ["[clear]", "[1107]", "[E1][E2]", "<FF02><FF04>", "<FF02><FF01>", "\n\n"]
    )
    line_separator: str = "\n"
    speaker_pattern: str = r"^(\[color\([^\)]+\)\].*?\[color\(white\)\]|\"[^\n]+|<FF1B>[^<]+)$"


@dataclass
class ProjectConfig:
    name: str
    source_lang: str = "en"
    target_lang: str = "id"
    scope: str = "dialogue_and_battle"
    encoding: str = "utf-8"
    glyph_table_path: str | None = None
    token_regex: str = r"(\[[^\]]+\]|<[0-9A-Fa-f]{4}>|\{[A-Za-z0-9_:*]+\}|%[sd]|\$\{[^}]+\})"
    flexible_tokens: list[str] = field(default_factory=lambda: ["[tab]"])
    forbid_chars: list[str] = field(default_factory=lambda: ["\u201c", "\u201d", "\u2014", "\u2013"])
    screen: ScreenLimits = field(default_factory=ScreenLimits)
    batch_size: int = 100

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> ProjectConfig:
        raw = dict(data)
        screen_raw = raw.pop("screen", {}) or {}
        return cls(screen=ScreenLimits(**screen_raw), **raw)


@dataclass
class TextUnit:
    id: str
    category: str
    sample_file: str
    sample_key: str
    count: int
    source_text: str
    translated_text: str = ""
    max_bytes: int | None = None
    per_run_max_bytes: list[int] | None = None
    context_prev: str = ""
    context_next: str = ""
    notes: str = ""

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> TextUnit:
        return cls(**data)


@dataclass
class OccurrenceRecord:
    file: str
    key: str
    unit_id: str
    offset: int | None = None
    raw_len: int | None = None
    pad_byte_hex: str = "00"

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass
class ValidationIssue:
    batch: str
    unit_id: str
    code: str
    message: str
    severity: str = "error"

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass
class AuditReport:
    target_path: str
    container_type: str
    integrity_ok: bool
    integrity_details: dict[str, Any]
    mid_text_blank_gaps: int
    source_leak_count: int
    source_leak_samples: list[dict[str, Any]]
    checked_files: int
    passed: bool

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)
