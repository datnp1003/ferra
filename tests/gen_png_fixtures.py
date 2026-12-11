#!/usr/bin/env python3
"""Generate PNG test fixtures for tests/ui_png.fer (docs/design/V4.3.md §13.1).

Prints Ferra source lines: one `let png_<name> = "<hex>";` per
fixture, to be pasted into tests/ui_png.fer (binary PNGs are
git-ignored; the hex in the fixture is the checked-in form, this
script is how it was made). Pure Python (zlib + struct).

Fixtures: RGB, RGBA, palette+tRNS, greyscale, greyscale+alpha,
RGB+tRNS, all five row filters, stored-block zlib, fixed-Huffman
zlib, dynamic-Huffman zlib (larger image), and error cases (bad
signature, bad CRC, truncated, interlaced, 16-bit, oversized,
unknown critical chunk, bad Adler, filter byte 5).
"""
import struct
import zlib


def chunk(tag, data, crc_ok=True):
    crc = zlib.crc32(tag + data) & 0xFFFFFFFF
    if not crc_ok:
        crc ^= 0xFF
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)


def ihdr(w, h, depth=8, ctype=6, interlace=0):
    return chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, depth, ctype, 0, 0, interlace))


def png(w, h, ctype, raw, extra_chunks=(), level=9, strategy=zlib.Z_DEFAULT_STRATEGY,
        depth=8, interlace=0):
    comp = zlib.compressobj(level, zlib.DEFLATED, 15, 8, strategy)
    zdata = comp.compress(raw) + comp.flush()
    out = b"\x89PNG\r\n\x1a\n" + ihdr(w, h, depth, ctype, interlace)
    for c in extra_chunks:
        out += c
    out += chunk(b"IDAT", zdata) + chunk(b"IEND", b"")
    return out


def rows_rgba(w, h, fn):
    raw = b""
    for y in range(h):
        raw += b"\x00"
        for x in range(w):
            raw += struct.pack("4B", *fn(x, y))
    return raw


FIXTURES = {}

# RGB 4x2: red, green, blue, white / black, grey, rust, steel.
rgb_px = [(255, 0, 0), (0, 255, 0), (0, 0, 255), (255, 255, 255),
          (0, 0, 0), (128, 128, 128), (200, 90, 46), (46, 74, 104)]
raw = b"\x00" + b"".join(struct.pack("3B", *p) for p in rgb_px[:4])
raw += b"\x00" + b"".join(struct.pack("3B", *p) for p in rgb_px[4:])
FIXTURES["rgb"] = png(4, 2, 2, raw)

# RGBA 3x2 with varied alpha.
FIXTURES["rgba"] = png(3, 2, 6, rows_rgba(
    3, 2, lambda x, y: (x * 100, y * 100, 50, 255 - x * 80 - y * 40)))

# Palette + tRNS 4x1: indices 0..3.
plte = chunk(b"PLTE", bytes([255, 0, 0, 0, 255, 0, 0, 0, 255, 10, 20, 30]))
trns = chunk(b"tRNS", bytes([255, 128, 0]))
FIXTURES["palette"] = png(4, 1, 3, b"\x00\x00\x01\x02\x03", [plte, trns])

# Greyscale 4x1 + tRNS (grey 128 transparent).
trns_grey = chunk(b"tRNS", struct.pack(">H", 128))
FIXTURES["grey"] = png(4, 1, 0, b"\x00\x00\x80\xff\x40", [trns_grey])

# Greyscale+alpha 2x1.
FIXTURES["grey_alpha"] = png(2, 1, 4, b"\x00\xc8\xff\x32\x40")

# RGB + tRNS (pure red transparent) 2x1.
trns_rgb = chunk(b"tRNS", struct.pack(">HHH", 255, 0, 0))
FIXTURES["rgb_trns"] = png(2, 1, 2, b"\x00\xff\x00\x00\x00\xff\x00", [trns_rgb])

# All five filters: 6 rows of RGBA 4px, row y uses filter y%5
# (row 5 reuses filter 0). Pixels are a gradient so filters bite.
W, H = 4, 6
img = [[(x * 40 + y * 10, x * 20, y * 30, 255) for x in range(W)] for y in range(H)]


def paeth(a, b, c):
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


raw = b""
prev = [0] * (W * 4)
for y in range(H):
    cur = []
    for x in range(W):
        cur += list(img[y][x])
    f = y % 5
    enc = []
    for i, v in enumerate(cur):
        left = cur[i - 4] if i >= 4 else 0
        up = prev[i]
        upleft = prev[i - 4] if i >= 4 else 0
        pred = [0, left, up, (left + up) // 2, paeth(left, up, upleft)][f]
        enc.append((v - pred) & 0xFF)
    raw += bytes([f]) + bytes(enc)
    prev = cur
FIXTURES["filters"] = png(W, H, 6, raw)

# Stored-block zlib (level 0).
FIXTURES["stored"] = png(3, 2, 6, rows_rgba(
    3, 2, lambda x, y: (200, 90, 46, 255)), level=0)

# Fixed-Huffman zlib (Z_FIXED strategy).
FIXTURES["fixed"] = png(8, 8, 6, rows_rgba(
    8, 8, lambda x, y: (x * 30, y * 30, 128, 255)),
    level=6, strategy=zlib.Z_FIXED)

# Dynamic-Huffman zlib: larger, compressible-but-varied image.
FIXTURES["dynamic"] = png(64, 64, 6, rows_rgba(
    64, 64, lambda x, y: ((x * x + y) % 256, (x + y * y) % 256,
                          (x * y) % 256, 255)), level=9)

# --- error cases ---
good = FIXTURES["rgb"]
FIXTURES["bad_sig"] = b"\x89PNG\r\n\x1a\x00" + good[8:]
# Corrupt the IDAT CRC: rebuild with a bad CRC on IDAT.
raw_rgb = b"\x00" + b"\xff\x00\x00" * 2
bad_crc = b"\x89PNG\r\n\x1a\n" + ihdr(2, 1, 8, 2)
bad_crc += chunk(b"IDAT", zlib.compress(raw_rgb), crc_ok=False)
bad_crc += chunk(b"IEND", b"")
FIXTURES["bad_crc"] = bad_crc
FIXTURES["truncated"] = good[:len(good) - 10]
FIXTURES["interlaced"] = png(2, 1, 2, raw_rgb, interlace=1)
FIXTURES["depth16"] = png(2, 1, 2, raw_rgb, depth=16)
# Oversized IHDR (5000x5000 = 25M pixels > 16M cap); no real IDAT
# needed, the decoder must reject on dimensions alone.
over = b"\x89PNG\r\n\x1a\n" + ihdr(5000, 5000, 8, 6)
over += chunk(b"IDAT", zlib.compress(b"\x00" * 10)) + chunk(b"IEND", b"")
FIXTURES["oversized"] = over
# Unknown critical chunk (uppercase first letter, not a known type).
unk = b"\x89PNG\r\n\x1a\n" + ihdr(2, 1, 8, 2)
unk += chunk(b"ABCD", b"hello")
unk += chunk(b"IDAT", zlib.compress(raw_rgb)) + chunk(b"IEND", b"")
FIXTURES["unknown_critical"] = unk
# Unknown ancillary chunk (lowercase first letter) must be skipped.
anc = b"\x89PNG\r\n\x1a\n" + ihdr(2, 1, 8, 2)
anc += chunk(b"abCD", b"hello")
anc += chunk(b"IDAT", zlib.compress(raw_rgb)) + chunk(b"IEND", b"")
FIXTURES["ancillary"] = anc
# Bad Adler-32: flip a byte in the zlib trailer inside IDAT.
z = bytearray(zlib.compress(raw_rgb))
z[-1] ^= 0xFF
bad_adler = b"\x89PNG\r\n\x1a\n" + ihdr(2, 1, 8, 2)
bad_adler += chunk(b"IDAT", bytes(z)) + chunk(b"IEND", b"")
FIXTURES["bad_adler"] = bad_adler
# Filter byte 5.
FIXTURES["bad_filter"] = png(2, 1, 2, b"\x05" + b"\xff\x00\x00" * 2)
# Palette index out of range (palette has 1 entry, index 3 used).
plte1 = chunk(b"PLTE", bytes([255, 0, 0]))
FIXTURES["bad_palette_index"] = png(1, 1, 3, b"\x00\x03", [plte1])


def main():
    for name in sorted(FIXTURES):
        data = FIXTURES[name]
        print(f"    // {name}: {len(data)} bytes")
        print(f'    let png_{name} = "{data.hex()}";')


if __name__ == "__main__":
    main()
