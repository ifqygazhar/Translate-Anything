"""Universal text & ROM/ISO glyph table codecs with hex-token island support."""

from __future__ import annotations

import json
import re
from pathlib import Path

HEX_ISLAND_RE = re.compile(r"(<(?:[0-9A-Fa-f]{2}|[0-9A-Fa-f]{4})>)")


class GlyphTableCodec:
    """Codec supporting standard Python encodings AND custom ROM/ISO .tbl / .json glyph maps.

    Supports raw byte/word hex islands like `<FF03>`, `<00>`, `<1107>` embedded in strings
    so binary opcodes survive round-trip extraction and reinsertion 100% intact.
    """

    def __init__(
        self,
        encoding: str = "utf-8",
        table_path: str | Path | None = None,
        word_endian: str = "little",
    ) -> None:
        self.encoding = encoding.lower()
        self.word_endian = word_endian
        self.code_to_char: dict[bytes, str] = {}
        self.char_to_code: dict[str, bytes] = {}
        self.unit_size = 1

        if table_path is not None:
            self._load_table(Path(table_path))

    def _load_table(self, path: Path) -> None:
        if path.suffix.lower() == ".json":
            raw = json.loads(path.read_text(encoding="utf-8"))
            for hex_code, ch in raw.items():
                if not isinstance(ch, str) or len(ch) == 0:
                    continue
                b = bytes.fromhex(hex_code)
                if len(b) == 2 and self.word_endian == "little":
                    b = b[::-1]
                self.unit_size = max(self.unit_size, len(b))
                self.code_to_char.setdefault(b, ch)
                self.char_to_code.setdefault(ch, b)
        else:
            # Standard ROM-hacking .tbl format: HEX=CHAR per line (e.g. 0041=A or 8140= )
            for line in path.read_text(encoding="utf-8").splitlines():
                if not line or line.startswith("#") or "=" not in line:
                    continue
                hex_part, ch = line.split("=", 1)
                hex_part = hex_part.strip()
                if not hex_part or not ch:
                    continue
                b = bytes.fromhex(hex_part)
                if len(b) == 2 and self.word_endian == "little":
                    b = b[::-1]
                self.unit_size = max(self.unit_size, len(b))
                self.code_to_char.setdefault(b, ch)
                self.char_to_code.setdefault(ch, b)

    def valid_chars(self) -> set[str] | None:
        if self.char_to_code:
            chars = set(self.char_to_code.keys())
            chars.update({"\n", "\r", "\t"})
            return chars
        if self.encoding == "ascii":
            return {chr(c) for c in range(0x20, 0x7F)} | {"\n", "\r", "\t"}
        return None

    def encode(self, text: str) -> bytes:
        parts = HEX_ISLAND_RE.split(text)
        out = bytearray()
        for part in parts:
            if not part:
                continue
            if HEX_ISLAND_RE.fullmatch(part):
                hex_str = part[1:-1]
                raw = bytes.fromhex(hex_str)
                if len(raw) == 2 and self.word_endian == "little" and self.char_to_code:
                    out.extend(raw[::-1])
                else:
                    out.extend(raw)
                continue

            if self.char_to_code:
                for ch in part:
                    if ch not in self.char_to_code:
                        raise ValueError(f"Character {ch!r} (U+{ord(ch):04X}) not in glyph table")
                    out.extend(self.char_to_code[ch])
            else:
                out.extend(part.encode(self.encoding))
        return bytes(out)

    def decode(self, data: bytes) -> str:
        if not self.code_to_char:
            try:
                return data.decode(self.encoding)
            except UnicodeDecodeError:
                out_chars: list[str] = []
                for b in data:
                    if 0x20 <= b <= 0x7E:
                        out_chars.append(chr(b))
                    else:
                        out_chars.append(f"<{b:02X}>")
                return "".join(out_chars)

        out: list[str] = []
        i = 0
        n = len(data)
        while i < n:
            matched = False
            for sz in (2, 1):
                if i + sz <= n:
                    chunk = data[i : i + sz]
                    if chunk in self.code_to_char:
                        out.append(self.code_to_char[chunk])
                        i += sz
                        matched = True
                        break
            if not matched:
                if i + self.unit_size <= n and self.unit_size == 2:
                    chunk = data[i : i + 2]
                    disp = chunk[::-1] if self.word_endian == "little" else chunk
                    out.append(f"<{disp.hex().upper()}>")
                    i += 2
                else:
                    out.append(f"<{data[i]:02X}>")
                    i += 1
        return "".join(out)
