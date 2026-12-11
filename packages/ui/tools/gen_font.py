#!/usr/bin/env python3
"""Generate the built-in 8x8 bitmap font for packages/ui (docs/design/V4.3.md §4).

Renders printable ASCII (32..126) from DejaVu Sans at size 8 into
8x8 glyphs (thresholded), and prints the glyph table as a hex
string: 95 glyphs x 8 rows, one byte per row, MSB = leftmost
pixel. The hex string is pasted into src/font.fer as FONT_HEX
(Ferra string literals have no \\xNN escapes, so the font is
hex-decoded at runtime).

Usage: python3 tools/gen_font.py [--specimen out.png]
Requires: Pillow, DejaVu Sans (/usr/share/fonts/truetype/dejavu/).
The output is deterministic for a given Pillow/FreeType version;
the specimen render was checked visually before the data was
accepted (descenders on g/q/p/y survive, capitals unambiguous).
"""
import sys

from PIL import Image, ImageDraw, ImageFont

FONT_PATH = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"
SIZE = 8
Y_OFF = -2
THRESHOLD = 100


def glyphs():
    font = ImageFont.truetype(FONT_PATH, SIZE)
    out = []
    for code in range(32, 127):
        ch = chr(code)
        img = Image.new("L", (8, 8), 0)
        d = ImageDraw.Draw(img)
        bbox = d.textbbox((0, 0), ch, font=font)
        w = bbox[2] - bbox[0]
        x = (8 - w) // 2 - bbox[0]
        d.text((x, Y_OFF), ch, font=font, fill=255)
        rows = []
        for yy in range(8):
            byte = 0
            for xx in range(8):
                if img.getpixel((xx, yy)) > THRESHOLD:
                    byte |= 1 << (7 - xx)
            rows.append(byte)
        out.append(rows)
    return out


def specimen(glyph_rows, path, scale=6):
    cols = 16
    rows = (len(glyph_rows) + cols - 1) // cols
    img = Image.new("RGB", (cols * 9 * scale, rows * 9 * scale), (30, 30, 40))
    for i, glyph in enumerate(glyph_rows):
        cx = (i % cols) * 9 * scale
        cy = (i // cols) * 9 * scale
        for yy in range(8):
            for xx in range(8):
                if glyph[yy] & (1 << (7 - xx)):
                    for dy in range(scale):
                        for dx in range(scale):
                            img.putpixel(
                                (cx + xx * scale + dx, cy + yy * scale + dy),
                                (255, 220, 160),
                            )
    img.save(path)


def main():
    g = glyphs()
    if "--specimen" in sys.argv:
        specimen(g, sys.argv[sys.argv.index("--specimen") + 1])
    hexstr = "".join(f"{b:02x}" for glyph in g for b in glyph)
    assert len(hexstr) == 95 * 8 * 2, len(hexstr)
    # Wrap at 64 chars for pasting into font.fer as concatenated literals.
    for i in range(0, len(hexstr), 64):
        print(f'    + "{hexstr[i:i+64]}"')


if __name__ == "__main__":
    main()
