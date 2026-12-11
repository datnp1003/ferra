#!/usr/bin/env python3
"""Generate the default icon set for packages/ui (docs/design/V4.3.md §9.3).

Writes 32x32 RGBA PNGs (launcher.png, window.png, folder.png)
into the output directory (default: themes/icons next to this
package). Pure Python (zlib + struct) so the e2e test needs only
python3: the PNG files themselves are git-ignored (*.png), this
script is the source of truth, and the acceptance test
regenerates the icons before decoding them via theme_icon.

Usage: python3 tools/gen_icons.py [output-dir]
"""
import os
import struct
import sys
import zlib

# Ferra palette (themes/ferra.theme).
NAVY = (14, 26, 43, 255)
STEEL = (46, 74, 104, 255)
STEEL_LIGHT = (61, 90, 122, 255)
RUST = (200, 90, 46, 255)
WHITE = (242, 245, 249, 255)
CLEAR = (0, 0, 0, 0)


def write_png(path, w, h, pixels):
    """pixels: list of rows, each a list of (r, g, b, a)."""
    raw = b""
    for row in pixels:
        raw += b"\x00" + b"".join(struct.pack("4B", *p) for p in row)

    def chunk(tag, data):
        c = struct.pack(">I", len(data)) + tag + data
        c += struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
        return c

    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 9))
    png += chunk(b"IEND", b"")
    with open(path, "wb") as f:
        f.write(png)


def canvas(w=32, h=32):
    return [[CLEAR] * w for _ in range(h)]


def rect(px, x, y, w, h, colour):
    for yy in range(y, y + h):
        for xx in range(x, x + w):
            if 0 <= yy < len(px) and 0 <= xx < len(px[0]):
                px[yy][xx] = colour


def launcher_icon():
    # Rust-orange rounded square with a white F (the Ferra mark,
    # simplified to bars — not the logo itself).
    px = canvas()
    rect(px, 2, 2, 28, 28, RUST)
    # Round the corners by clearing them.
    for cx, cy in [(2, 2), (29, 2), (2, 29), (29, 29)]:
        px[cy][cx] = CLEAR
    # F: stem + top bar + middle bar.
    rect(px, 10, 7, 5, 18, WHITE)
    rect(px, 10, 7, 13, 5, WHITE)
    rect(px, 10, 14, 10, 4, WHITE)
    return px


def window_icon():
    # Steel window with a title bar and a rust close dot.
    px = canvas()
    rect(px, 3, 5, 26, 22, STEEL)
    rect(px, 3, 5, 26, 6, STEEL_LIGHT)
    rect(px, 5, 14, 22, 11, NAVY)
    rect(px, 24, 7, 3, 3, RUST)
    return px


def folder_icon():
    # Folder: tab + body in steel with a rust stripe.
    px = canvas()
    rect(px, 3, 8, 11, 4, STEEL_LIGHT)  # tab
    rect(px, 3, 11, 26, 15, STEEL)      # body
    rect(px, 3, 11, 26, 3, STEEL_LIGHT)
    rect(px, 3, 23, 26, 3, RUST)
    return px


def main():
    here = os.path.dirname(os.path.abspath(__file__))
    out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(
        here, "..", "themes", "icons")
    os.makedirs(out, exist_ok=True)
    for name, fn in [("launcher", launcher_icon),
                     ("window", window_icon),
                     ("folder", folder_icon)]:
        path = os.path.join(out, name + ".png")
        write_png(path, 32, 32, fn())
        print(f"wrote {path} ({os.path.getsize(path)} bytes)")


if __name__ == "__main__":
    main()
