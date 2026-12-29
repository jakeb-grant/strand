"""Draws the colour fonts the emoji tests read, one for each way a font
keeps its colours: emoji-cbdt.ttf and emoji-sbix.ttf (bitmaps),
emoji-colrv0.ttf (flat layers) and emoji-colrv1.ttf (a paint graph).

    uvx --with fonttools python crates/strand-text/tests/fixtures/emoji.py

Every glyph is an em wide and drawn in the square from (0, -200) to
(1000, 800), an em being 1000 units, so at 32 px its picture is 32 by 32
with its top 25.6 px above the baseline. The characters are ones DejaVu
Sans has no glyph for.
"""

import struct
import zlib
from pathlib import Path

from fontTools.colorLib.builder import buildCOLR, buildCPAL
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import newTable
from fontTools.ttLib.tables import otTables as ot
from fontTools.ttLib.tables.BitmapGlyphMetrics import SmallGlyphMetrics
from fontTools.ttLib.tables.C_B_D_T_ import cbdt_bitmap_format_17
from fontTools.ttLib.tables.E_B_L_C_ import (
    BitmapSizeTable,
    SbitLineMetrics,
    Strike,
    eblc_index_sub_table_1,
)
from fontTools.ttLib.tables.sbixGlyph import Glyph as sbixGlyph
from fontTools.ttLib.tables.sbixStrike import Strike as sbixStrike

HERE = Path(__file__).parent
RED, GREEN, BLUE, YELLOW, SHADE = range(5)
PALETTE = [
    (0xE0, 0x30, 0x30, 0xFF),
    (0x30, 0xB0, 0x40, 0xFF),
    (0x30, 0x50, 0xE0, 0xFF),
    (0xF0, 0xC0, 0x20, 0xFF),
    (0xE0, 0x30, 0x30, 0x80),
]
TEXT = 0xFFFF  # the text's own colour

# x0, y0, x1, y1
SHAPES = {
    "whole": (0, -200, 1000, 800),
    "left": (0, -200, 500, 800),
    "right": (500, -200, 1000, 800),
    "middle": (250, 50, 750, 550),
}
EMOJI = {
    "rocket": 0x1F680,  # left half red, right half blue
    "fire": 0x1F525,  # green, with a yellow square in the middle
    "party": 0x1F389,  # red to blue across (COLRv1), else yellow
    "laugh": 0x1F923,  # half see-through red
    "pray": 0x1F64F,  # nothing but the text's own colour (COLR)
    "tube": 0x1F9EA,  # a sweep, a blend and a radial (COLRv1)
    "bomb": 0x1F4A3,  # more than anything may ask for
}


def font(name, glyphs):
    """A font of `glyphs`, each em wide; the shapes have outlines."""
    order = [".notdef", *SHAPES, *glyphs]
    fb = FontBuilder(1000, isTTF=True)
    fb.setupGlyphOrder(order)
    fb.setupCharacterMap({EMOJI[g]: g for g in glyphs})
    outlines = {}
    for g in order:
        pen = TTGlyphPen(None)
        if g in SHAPES:
            x0, y0, x1, y1 = SHAPES[g]
            pen.moveTo((x0, y0))
            for p in [(x0, y1), (x1, y1), (x1, y0)]:
                pen.lineTo(p)
            pen.closePath()
        outlines[g] = pen.glyph()
    fb.setupGlyf(outlines)
    # A left bearing that is not the outline's own edge would move it.
    fb.setupHorizontalMetrics({g: (1000, SHAPES.get(g, (0,))[0]) for g in order})
    fb.setupHorizontalHeader(ascent=800, descent=-200)
    fb.setupNameTable({"familyName": f"Strand {name}", "styleName": "Regular"})
    fb.setupOS2(sTypoAscender=800, sTypoDescender=-200, usWinAscent=800, usWinDescent=200)
    fb.setupPost()
    fb.updateHead(created=0, modified=0)
    fb.font.recalcTimestamp = False
    return fb


def save(fb, name):
    fb.font.save(HERE / name)
    print(name, (HERE / name).stat().st_size, "bytes")


def png(w, h, pixel):
    """An RGBA picture, or with `pixel` None one that has only its size."""

    def chunk(kind, data):
        crc = zlib.crc32(kind + data)
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", crc)

    rows = b""
    if pixel:
        rows = b"".join(
            b"\0" + b"".join(bytes(pixel(x, y)) for x in range(w)) for y in range(h)
        )
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(rows, 9))
        + chunk(b"IEND", b"")
    )


def pictures(n):
    """The bitmap fonts' glyphs, `n` pixels a side."""
    inside = lambda x, y: n // 4 <= x < 3 * n // 4 and n // 4 <= y < 3 * n // 4
    return {
        "rocket": png(n, n, lambda x, y: PALETTE[RED if x < n // 2 else BLUE]),
        "fire": png(n, n, lambda x, y: PALETTE[YELLOW if inside(x, y) else GREEN]),
        "party": png(n, n, lambda x, y: PALETTE[YELLOW]),
        "laugh": png(n, n, lambda x, y: PALETTE[SHADE]),
        "bomb": png(60000, 60000, None),
    }


def cbdt():
    n = 32
    glyphs = pictures(n)
    fb = font("CBDT", list(glyphs))
    data = {}
    for g, picture in glyphs.items():
        b = cbdt_bitmap_format_17(b"", fb.font)
        b.metrics = SmallGlyphMetrics()
        b.metrics.height = b.metrics.width = b.metrics.Advance = n
        b.metrics.BearingX, b.metrics.BearingY = 0, 26
        b.imageData = picture
        data[g] = b
    fb.font["CBDT"] = table = newTable("CBDT")
    table.version, table.strikeData = 3.0, [data]

    sizes = BitmapSizeTable()
    sizes.ppemX = sizes.ppemY = n
    sizes.bitDepth, sizes.flags, sizes.colorRef = 32, 1, 0
    for side in ("hori", "vert"):
        line = SbitLineMetrics()
        line.ascender, line.descender, line.widthMax = 26, -6, n
        for field in ("caretSlopeNumerator", "caretSlopeDenominator", "caretOffset",
                      "minOriginSB", "minAdvanceSB", "maxBeforeBL", "minAfterBL",
                      "pad1", "pad2"):
            setattr(line, field, 0)
        setattr(sizes, side, line)
    index = eblc_index_sub_table_1(b"", fb.font)
    index.names = list(glyphs)
    index.indexFormat, index.imageFormat = 1, 17
    strike = Strike()
    strike.bitmapSizeTable, strike.indexSubTables = sizes, [index]
    fb.font["CBLC"] = table = newTable("CBLC")
    table.version, table.strikes = 3.0, [strike]
    save(fb, "emoji-cbdt.ttf")


def sbix():
    n = 32
    glyphs = pictures(n)
    fb = font("sbix", list(glyphs))
    fb.font["sbix"] = table = newTable("sbix")
    strike = sbixStrike(ppem=n, resolution=72)
    for g, picture in glyphs.items():
        # From the baseline to the picture's bottom left corner.
        strike.glyphs[g] = sbixGlyph(
            glyphName=g, graphicType="png ", imageData=picture, originOffsetX=0, originOffsetY=-6
        )
    table.strikes[n] = strike
    save(fb, "emoji-sbix.ttf")


def palette(fb):
    fb.font["CPAL"] = buildCPAL([[tuple(c / 255 for c in rgba) for rgba in PALETTE]])


def colrv0():
    layers = {
        "rocket": [("left", RED), ("right", BLUE)],
        "fire": [("whole", GREEN), ("middle", YELLOW)],
        "party": [("whole", YELLOW)],
        "laugh": [("whole", SHADE)],
        "pray": [("left", TEXT)],
    }
    fb = font("COLRv0", list(layers))
    fb.font["COLR"] = buildCOLR(layers, version=0)
    palette(fb)
    save(fb, "emoji-colrv0.ttf")


def colrv1():
    P = ot.PaintFormat

    def solid(i, alpha=1.0):
        return {"Format": P.PaintSolid, "PaletteIndex": i, "Alpha": alpha}

    def glyph(g, paint):
        return {"Format": P.PaintGlyph, "Glyph": g, "Paint": paint}

    def stops(*s):
        return {
            "Extend": "pad",
            "ColorStop": [
                {"StopOffset": at, "PaletteIndex": i, "Alpha": 1.0} for at, i in s
            ],
        }

    def layers(*paints):
        return {"Format": P.PaintColrLayers, "Layers": list(paints)}

    # A quarter turn each from the top, anticlockwise: red at the top
    # left (and on past the ends, the top right), blue at the bottom left.
    sweep = {
        "Format": P.PaintSweepGradient,
        "ColorLine": stops((0.0, RED), (0.5, RED), (0.5, BLUE), (1.0, BLUE)),
        "centerX": 500,
        "centerY": 300,
        "startAngle": 90.0,
        "endAngle": 270.0,
    }
    # Yellow within 100 units of the middle, clear from 200 out.
    radial = {
        "Format": P.PaintRadialGradient,
        "ColorLine": {
            "Extend": "pad",
            "ColorStop": [
                {"StopOffset": 0.5, "PaletteIndex": YELLOW, "Alpha": 1.0},
                {"StopOffset": 1.0, "PaletteIndex": YELLOW, "Alpha": 0.0},
            ],
        },
        "x0": 0, "y0": 0, "r0": 0, "x1": 0, "y1": 0, "r1": 200,
    }
    bomb = solid(RED)
    for _ in range(40):
        # skrifa walks what each of these clips twice, so 2^40 steps, and
        # refuses a graph only past 64 levels.
        bomb = glyph("whole", bomb)
    paints = {
        "rocket": layers(glyph("left", solid(RED)), glyph("right", solid(BLUE))),
        # The square is the whole em's, halved about its own middle.
        "fire": layers(
            glyph("whole", solid(GREEN)),
            {
                "Format": P.PaintScaleUniformAroundCenter,
                "Paint": glyph("whole", solid(YELLOW)),
                "scale": 0.5,
                "centerX": 500,
                "centerY": 300,
            },
        ),
        "party": glyph(
            "whole",
            {
                "Format": P.PaintLinearGradient,
                "ColorLine": stops((0.0, RED), (1.0, BLUE)),
                "x0": 0, "y0": 0, "x1": 1000, "y1": 0, "x2": 0, "y2": 1000,
            },
        ),
        "laugh": glyph("whole", solid(RED, 0x80 / 255)),
        "pray": glyph("left", solid(TEXT)),
        # A sweep, over it green where the middle and the right half meet
        # (a blend keeps only that), and in the middle a yellow dot. The
        # sweep and the dot have no shape: only the glyph's clip box says
        # how far they reach.
        "tube": layers(
            sweep,
            {
                "Format": P.PaintComposite,
                "CompositeMode": "src_in",
                "SourcePaint": glyph("middle", solid(GREEN)),
                "BackdropPaint": glyph("right", solid(RED)),
            },
            {"Format": P.PaintTranslate, "dx": 500, "dy": 300, "Paint": radial},
        ),
        "bomb": bomb,
    }
    fb = font("COLRv1", list(paints))
    fb.font["COLR"] = buildCOLR(
        paints,
        version=1,
        glyphMap=fb.font.getReverseGlyphMap(),
        clipBoxes={"tube": SHAPES["whole"]},
    )
    palette(fb)
    save(fb, "emoji-colrv1.ttf")


cbdt()
sbix()
colrv0()
colrv1()
