# SPDX-License-Identifier: GPL-3.0-or-later
"""Adds the characters that the replacement for the console's shared font lacks.

    python tools/complete_shared_font.py <original> <Montserrat-Regular.otf> <unifont-10.0.05.ttf> <output>

The original is `SHARED_FONT_DATA` of azahar-rf (externals/open_source_archives/include/shared_font.app.romfs.h), made by
https://github.com/B3n30/citra_system_archives, commit 848af476; both fonts are in that repository. Its generator loses the
last character of each block, so the original has empty glyphs and no "ん". Their widths are there. Needs Pillow. The output is
backend/cal3ds-fs/src/ncch_archive/shared_font.romfs.
"""

import struct
import sys
from collections import deque

from PIL import Image, ImageDraw, ImageFont

# By the glyph that is free for it: glyphs are in the order of Unicode. Of the symbol U+E07E only the code is missing.
MISSING = {
    94: "~", 198: "ć", 278: "ƒ", 372: "ώ", 438: "ё", 724: "ん", 814: "ヶ", 970: "企", 1266: "列", 1419: "厄", 1508: "呑",
    2121: "展", 2364: "彁", 2675: "扎", 3122: "杙", 4213: "疔", 6033: "賭", 6317: "邑", 6679: "雫", 7337: "\ue07e", 7431: "～",
    7500: "￥",
}  # fmt: skip
SIZE = 22
FILE_NAME = "cbf_std.bcfnt.lz".encode("utf-16-le")


def unpack_lz11(data):
    assert data[0] == 0x11
    size, at, out = int.from_bytes(data[1:4], "little"), 4, bytearray()
    while len(out) < size:
        flags, at = data[at], at + 1
        for bit in range(7, -1, -1):
            if len(out) >= size:
                break
            if not flags >> bit & 1:
                out.append(data[at])
                at += 1
                continue
            head = data[at] >> 4
            extra = {0: 1, 1: 2}.get(head, 0)
            word = int.from_bytes(data[at : at + 2 + extra], "big")
            at += 2 + extra
            length = (word >> 12) - (1 << 16 if head == 1 else 0) + {0: 0x11, 1: 0x111}.get(head, 1)
            for _ in range(length):
                out.append(out[-(word & 0xFFF) - 1])
    return out


def pack_lz11(data):
    """Greedy, with the last 64 places of each three bytes."""
    out, last, at = bytearray((0x11 | len(data) << 8).to_bytes(4, "little")), {}, 0
    while at < len(data):
        flags, block = 0, bytearray()
        for bit in range(7, -1, -1):
            if at >= len(data):
                break
            best, back = 0, 0
            for start in reversed(last.get(bytes(data[at : at + 3]), ())):
                if at - start > 0x1000:
                    break
                length = 0
                while length < 0x1000 and at + length < len(data) and data[start + length] == data[at + length]:
                    length += 1
                if length > best:
                    best, back = length, at - start - 1
            step = best if best >= 3 else 1
            if step == 1:
                block.append(data[at])
            else:
                flags |= 1 << bit
                if best <= 0x10:
                    block += (best - 1 << 12 | back).to_bytes(2, "big")
                elif best <= 0x110:
                    block += (best - 0x11 << 12 | back).to_bytes(3, "big")
                else:
                    block += (1 << 28 | best - 0x111 << 12 | back).to_bytes(4, "big")
            for place in range(at, at + step):
                last.setdefault(bytes(data[place : place + 3]), deque(maxlen=64)).append(place)
            at += step
        out.append(flags)
        out += block
    return out


class Font:
    def __init__(self, data):
        self.data = data
        assert data[:4] == b"CFNT"
        # FINF points behind the magic and the size of each section.
        tglp, cwdh, self.cmap = (self.word(0x14 + pointer) - 8 for pointer in (0x10, 0x14, 0x18))
        self.cell = data[tglp + 8], data[tglp + 9]
        self.sheet_size = self.word(tglp + 12)
        _, kind, self.columns, rows, self.width, _ = struct.unpack_from("<6H", data, tglp + 16)
        self.sheets, self.widths = self.word(tglp + 28), cwdh + 16
        assert (kind, rows, self.word(self.cmap + 12) & 0xFFFF, self.word(self.cmap + 16)) == (11, 1, 2, 0)
        assert self.cmap + self.word(self.cmap + 4) >= len(data) - 4
        count = self.half(self.cmap + 20)
        pairs = struct.unpack_from(f"<{2 * count}H", data, self.cmap + 22)
        self.glyphs = dict(zip(pairs[::2], pairs[1::2]))

    def add_width(self, width):
        """Of the glyph after the last one. The header leaves out two of those that are there."""
        cwdh = self.widths - 16
        count = (self.cmap - self.widths) // 3
        self.data[self.widths + 3 * count :] = bytes(width)
        self.data += bytes(-len(self.data) % 4)
        self.cmap = len(self.data)
        struct.pack_into("<I", self.data, cwdh + 4, self.cmap - cwdh)
        struct.pack_into("<H", self.data, cwdh + 10, count)

    def word(self, at):
        return struct.unpack_from("<I", self.data, at)[0]

    def half(self, at):
        return struct.unpack_from("<H", self.data, at)[0]

    def place(self, glyph, x, y):
        """The byte, and the bit in it, of a pixel. Sheets are in tiles of 8 by 8, four bits a pixel."""
        x += glyph % self.columns * (self.cell[0] + 1) + 1
        y += 1
        tile = (y >> 3) * (self.width >> 3) + (x >> 3)
        pixel = tile * 64 + sum((x >> bit & 1 | (y >> bit & 1) << 1) << 2 * bit for bit in range(3))
        return self.sheets + glyph // self.columns * self.sheet_size + pixel // 2, pixel % 2 * 4

    def pixels(self, glyph):
        places = (self.place(glyph, x, y) for y in range(self.cell[1]) for x in range(self.cell[0]))
        return [self.data[at] >> shift & 15 for at, shift in places]

    def width_of(self, glyph):
        """Left edge, width of the picture, how far the pen moves."""
        assert self.half(self.widths - 8) <= glyph <= self.half(self.widths - 6)
        return self.data[self.widths + 3 * glyph :][:3]

    def draw(self, glyph, pixels):
        for index, alpha in enumerate(pixels):
            at, shift = self.place(glyph, index % self.cell[0], index // self.cell[0])
            self.data[at] = self.data[at] & ~(15 << shift) | alpha << shift

    def finish(self):
        """The map is the last section, behind the widths."""
        table = struct.pack("<H", len(self.glyphs))
        table += b"".join(struct.pack("<2H", *pair) for pair in sorted(self.glyphs.items()))
        table += bytes(-len(table) % 4)
        # A list of pairs, and no further map.
        header = struct.pack("<4sI4HI", b"CMAP", 20 + len(table), min(self.glyphs), max(self.glyphs), 2, 0, 0)
        out = self.data[: self.cmap] + header + table
        struct.pack_into("<I", out, 0x14 + 0x18, self.cmap + 8)
        struct.pack_into("<I", out, 12, len(out))
        return out


def main(original, montserrat, unifont, output):
    romfs = open(original, "rb").read()
    header = struct.unpack_from("<10I", romfs)
    files_at, data_at = header[7], header[9]
    offset, size = struct.unpack_from("<2Q", romfs, files_at + 8)
    assert romfs[files_at + 0x20 :][: len(FILE_NAME)] == FILE_NAME
    data = unpack_lz11(romfs[data_at + offset :][:size])
    font = Font(data)
    before = bytes(data)

    fonts = {True: ImageFont.truetype(montserrat, SIZE), False: ImageFont.truetype(unifont, SIZE)}

    def drawn(char):
        image = Image.new("L", font.cell)
        # Where the generator, with the Pillow of its time, put them.
        place = (-2, -1) if char == "~" else (-1, 0)
        ImageDraw.Draw(image).text(place, char, 255, font=fonts[ord(char) < 0x80])
        return [alpha >> 4 for alpha in image.tobytes()]

    # What is there looks the same, so what is new fits in.
    for char in "ぬカ語ж":
        old = font.pixels(font.glyphs[ord(char)])
        assert sum(abs(a - b) for a, b in zip(old, drawn(char))) < 0.05 * sum(old), char

    font.add_width((1, 22, 24))
    used = set(font.glyphs.values())
    assert set(range(7501)) - used == set(MISSING) and not any(ord(char) in font.glyphs for char in MISSING.values())
    for glyph, char in MISSING.items():
        assert font.width_of(glyph)[2], char
        assert any(font.pixels(glyph)) == (char == "\ue07e"), char
        if char != "\ue07e":
            font.draw(glyph, drawn(char))
        font.glyphs[ord(char)] = glyph
    done = font.finish()

    packed = pack_lz11(done)
    assert unpack_lz11(packed) == done
    out = bytearray(romfs[: data_at + offset]) + packed
    struct.pack_into("<Q", out, files_at + 16, len(packed))
    out += bytes(-len(out) % 16)
    open(output, "wb").write(out)
    print(f"{len(MISSING)} characters added; font {len(before)} -> {len(done)}, archive {len(romfs)} -> {len(out)}")


if __name__ == "__main__":
    main(*sys.argv[1:])
