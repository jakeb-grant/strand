"""Draws fonts whose glyphs are far larger than their letters: wide.ttf
(outlines) and wide-ebdt.ttf (bitmaps).

    uvx --with fonttools python crates/strand-text/tests/fixtures/wide.py

A unit is a sixteenth of an em, and an outline may be 65,535 units wide,
so at 14 px a glyph is up to 57,000 px a side.
"""

import struct
import zlib
from pathlib import Path

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont, newTable
from fontTools.ttLib.tables.DefaultTable import DefaultTable

HERE = Path(__file__).parent
END = 32767
GLYPHS = {
    "A": [(END, 1), (0, 0), (-END - 1, 0)],  # one line longer than 32,768 px
    # 57,000 px a side; a point is at most 32,767 units from the last.
    "B": [(-END, -END), (-END, 0), (-END, END), (0, END), (END, END), (END, 0), (END, -END), (0, -END)],
    "C": [(0, 0), (0, 12), (10, 12), (10, 0)],  # a letter
}


def font(name, shapes):
    fb = FontBuilder(16, isTTF=True)
    fb.setupGlyphOrder([".notdef", *shapes])
    fb.setupCharacterMap({ord(g): g for g in shapes})
    outlines = {".notdef": TTGlyphPen(None).glyph()}
    for g, points in shapes.items():
        pen = TTGlyphPen(None)
        if points:
            pen.moveTo(points[0])
            for p in points[1:]:
                pen.lineTo(p)
            pen.closePath()
        outlines[g] = pen.glyph()
    fb.setupGlyf(outlines)
    glyf = fb.font["glyf"]
    fb.setupHorizontalMetrics({g: (12, getattr(glyf[g], "xMin", 0)) for g in fb.font.getGlyphOrder()})
    fb.setupHorizontalHeader(ascent=14, descent=-4)
    fb.setupNameTable({"familyName": f"Strand {name}", "styleName": "Regular"})
    fb.setupOS2(sTypoAscender=14, sTypoDescender=-4, usWinAscent=14, usWinDescent=4)
    fb.setupPost()
    fb.updateHead(created=0, modified=0)
    fb.font.recalcTimestamp = False
    return fb.font


def save(f, name):
    f.save(HERE / name)
    print(name, (HERE / name).stat().st_size, "bytes")


def png(w, h):
    """A picture that has only its size."""

    def chunk(kind, data):
        crc = zlib.crc32(kind + data)
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", crc)

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 0, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(b"", 9))
        + chunk(b"IEND", b"")
    )


def bitmaps():
    """No outlines, and three one-bit bitmaps, "A" 60,000 px a side as a
    PNG, "B" and "C" 8 px squares."""
    f = font("wide bitmaps", {g: None for g in "ABC"})
    picture = png(60000, 60000)
    # Small metrics (height, width, left, top, advance), then the data.
    small = struct.pack(">BBbbB", 8, 8, 0, 8, 9)
    glyphs = [small + struct.pack(">I", len(picture)) + picture, small + b"\xff" * 8, small + b"\xff" * 8]
    data = struct.pack(">HH", 2, 0)
    offsets = []
    for g in glyphs:
        offsets.append(len(data))
        data += g
    # One index subtable a format: 17 (a PNG) for "A", 1 (bytes) after it.
    def sub(image_format, at):
        base = at[0]
        body = struct.pack(">HHI", 1, image_format, base)
        return body + b"".join(struct.pack(">I", o - base) for o in at)

    subs = [sub(17, offsets[:2]), sub(1, [*offsets[1:], len(data)])]
    array = struct.pack(">HHI", 1, 1, 16) + struct.pack(">HHI", 2, 3, 16 + len(subs[0]))
    line = struct.pack(">bbBbbbbbbbbb", 8, 0, 8, *[0] * 9)
    size = struct.pack(">IIII", 56, len(array) + sum(map(len, subs)), 2, 0)
    size += line * 2 + struct.pack(">HHBBBb", 1, 3, 14, 14, 1, 1)
    for tag, raw in (("EBDT", data), ("EBLC", struct.pack(">HHI", 2, 0, 1) + size + array + b"".join(subs))):
        f[tag] = table = DefaultTable(tag)
        table.data = raw
    for tag in ("glyf", "loca"):
        del f[tag]
    save(f, "wide-ebdt.ttf")


save(font("wide", GLYPHS), "wide.ttf")
bitmaps()
