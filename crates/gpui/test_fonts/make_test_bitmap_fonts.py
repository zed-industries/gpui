#!/usr/bin/env python3
"""Generate the color bitmap test fonts.

GpuiTestCbdt.ttf stores its one color glyph ("A") as a PNG in CBDT/CBLC, the way
Noto Color Emoji does. GpuiTestSbix.ttf stores the same PNG in sbix, the way
Apple Color Emoji does. GpuiTestCbdtRaw.ttf stores uncompressed premultiplied BGRA
pixels in CBDT/CBLC.

The image fills the em above the baseline: 100 pixels square as a PNG, 20 when
uncompressed. Its top half is opaque red and its bottom half is half-transparent
blue, so tests can tell a flipped image, swapped channels and premultiplied
colors apart.

Run from this directory: `python3 make_test_bitmap_fonts.py`.
"""

import struct
import zlib

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import newTable
from fontTools.ttLib.tables.BitmapGlyphMetrics import SmallGlyphMetrics
from fontTools.ttLib.tables.C_B_D_T_ import cbdt_bitmap_format_17
from fontTools.ttLib.tables.E_B_D_T_ import ebdt_bitmap_format_1
from fontTools.ttLib.tables.E_B_L_C_ import (
    BitmapSizeTable,
    SbitLineMetrics,
    Strike as CblcStrike,
    eblc_index_sub_table_1,
)
from fontTools.ttLib.tables.sbixGlyph import Glyph as SbixGlyph
from fontTools.ttLib.tables.sbixStrike import Strike as SbixStrike

UPEM = 1000
PPEM = 100
RAW_PPEM = 20
RED = bytes([255, 0, 0, 255])
TRANSLUCENT_BLUE = bytes([0, 0, 255, 128])


def png():
    def chunk(tag, data):
        checksum = zlib.crc32(tag + data)
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", checksum)

    rows = b"".join(
        b"\0" + (RED if y < PPEM // 2 else TRANSLUCENT_BLUE) * PPEM for y in range(PPEM)
    )
    header = struct.pack(">IIBBBBB", PPEM, PPEM, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(rows, 9))
        + chunk(b"IEND", b"")
    )


def add_cbdt(font):
    image = cbdt_bitmap_format_17(b"", font)
    image.imageData = png()
    add_cbdt_image(font, image, image_format=17, ppem=PPEM)


def add_raw_cbdt(font):
    image = ebdt_bitmap_format_1(b"", font)
    half = RAW_PPEM * RAW_PPEM // 2
    image.imageData = bytes([0, 0, 255, 255]) * half + bytes([128, 0, 0, 128]) * half
    add_cbdt_image(font, image, image_format=1, ppem=RAW_PPEM)


def add_cbdt_image(font, image, image_format, ppem):
    metrics = SmallGlyphMetrics()
    metrics.height = metrics.width = metrics.Advance = ppem
    metrics.BearingX = 0
    metrics.BearingY = ppem
    image.metrics = metrics

    size = BitmapSizeTable()
    size.colorRef = 0
    size.flags = 1
    size.bitDepth = 32
    size.ppemX = size.ppemY = ppem
    size.startGlyphIndex = size.endGlyphIndex = font.getGlyphID("A")
    for direction in ("hori", "vert"):
        line = SbitLineMetrics()
        line.ascender = ppem
        line.descender = 0
        line.widthMax = ppem
        line.caretSlopeNumerator = line.caretSlopeDenominator = line.caretOffset = 0
        line.minOriginSB = line.minAdvanceSB = 0
        line.maxBeforeBL = line.minAfterBL = 0
        line.pad1 = line.pad2 = 0
        setattr(size, direction, line)

    index = eblc_index_sub_table_1(b"", font)
    index.indexFormat = 1
    index.imageFormat = image_format
    index.names = ["A"]
    index.firstGlyphIndex = index.lastGlyphIndex = font.getGlyphID("A")
    strike = CblcStrike()
    strike.bitmapSizeTable = size
    strike.indexSubTables = [index]

    locations = font["CBLC"] = newTable("CBLC")
    locations.version = 3.0
    locations.strikes = [strike]
    data = font["CBDT"] = newTable("CBDT")
    data.version = 3.0
    data.strikeData = [{"A": image}]


def add_sbix(font):
    strike = SbixStrike(ppem=PPEM, resolution=72)
    for name in font.getGlyphOrder():
        strike.glyphs[name] = SbixGlyph(glyphName=name)
    strike.glyphs["A"] = SbixGlyph(
        glyphName="A", graphicType="png ", imageData=png()
    )
    sbix = font["sbix"] = newTable("sbix")
    sbix.version = 1
    sbix.flags = 1
    sbix.strikes = {PPEM: strike}


def box():
    """The extent of the image. Core Text measures `sbix` glyphs by their outline."""
    pen = TTGlyphPen(None)
    pen.moveTo((0, 0))
    for corner in [(0, UPEM), (UPEM, UPEM), (UPEM, 0)]:
        pen.lineTo(corner)
    pen.closePath()
    return pen.glyph()


def build(family, add_images, outline):
    builder = FontBuilder(UPEM, isTTF=True)
    glyphs = [".notdef", "A", "space"]
    builder.setupGlyphOrder(glyphs)
    builder.setupCharacterMap({0x41: "A", 0x6D: "space"})
    empty = TTGlyphPen(None).glyph()
    builder.setupGlyf({".notdef": empty, "A": outline or empty, "space": empty})
    builder.setupHorizontalMetrics({name: (UPEM, 0) for name in glyphs})
    builder.setupHorizontalHeader(ascent=800, descent=-200)
    builder.setupNameTable(
        {
            "familyName": family,
            "styleName": "Regular",
            "uniqueFontIdentifier": f"{family}-Regular",
            "fullName": family,
            "psName": f"{family}-Regular",
            "version": "Version 1.0",
        }
    )
    builder.setupOS2(
        sTypoAscender=800,
        sTypoDescender=-200,
        usWinAscent=800,
        usWinDescent=200,
    )
    builder.setupPost()
    add_images(builder.font)
    builder.save(f"{family}.ttf")


def main():
    build("GpuiTestCbdt", add_cbdt, outline=None)
    build("GpuiTestCbdtRaw", add_raw_cbdt, outline=None)
    build("GpuiTestSbix", add_sbix, outline=box())


if __name__ == "__main__":
    main()
