# gzip

gzip compression and decompression in pure Ferra: the RFC 1952
container on top of DEFLATE (RFC 1951), with no dependencies and
no compiler builtins. Version 0.1.0.

## API

```ferra
pub fn compress(data: &[u8]) -> Vec<u8>
pub fn decompress(data: &[u8]) -> Result<Vec<u8>, String>
pub fn crc32(data: &[u8]) -> u32
```

`compress` returns one complete gzip member. The header carries
no file name or timestamp (MTIME 0, OS byte 255 = unknown), so
the same input always compresses to the same bytes.

`decompress` accepts one member or several concatenated members
(their outputs are joined, as the system `gzip -dc` does). It
handles all three DEFLATE block types — stored, fixed-Huffman
and dynamic-Huffman — and every header flag (`FTEXT`, `FHCRC`,
`FEXTRA`, `FNAME`, `FCOMMENT`). The header (magic, compression
method, reserved flag bits, `FHCRC`) and the trailer (CRC-32 and
ISIZE) of every member are validated. Malformed input returns
`Err` with one of these fixed messages; it never panics:

| Message | Meaning |
|---|---|
| `invalid gzip` | empty input, truncated trailer, trailing garbage |
| `invalid gzip header` | bad magic/method/reserved flags, bad `FHCRC`, unterminated header field |
| `invalid deflate stream` | DEFLATE-level corruption or truncation |
| `gzip crc mismatch` | trailer CRC-32 does not match the output |
| `gzip size mismatch` | trailer ISIZE does not match the output |
| `gzip output too large` | expanded size would exceed 256 MiB |

The 256 MiB cap bounds the memory a hostile stream (a "zip
bomb") can make the caller allocate; a valid stream expanding
past it is rejected with `gzip output too large`.

## Compression strategy and honest limits

Compression is a single fixed-Huffman DEFLATE stream with greedy
LZ77 matching: 3-byte hash chains, a 32 KiB window, matches of
3–258 bytes, at most 64 chain candidates examined per position.
Input is split into blocks of at most 65,535 bytes, and a block
is emitted in stored (uncompressed) form when that is smaller,
so incompressible data grows by at most 5 bytes per 65,535 input
bytes plus the 18-byte gzip header/trailer.

What this does **not** do: dynamic-Huffman encoding, lazy
matching, or optimal parsing. The ratio is therefore worse than
the system `gzip`, sometimes by a lot on data whose best
encoding is mostly long matches with short Huffman codes.
Measured against system gzip 1.12 (`gzip -<level> -n`) on
this machine (sizes in bytes; every output below was decompressed by the other side
and compared byte-for-byte):

| Input | Size | This package | `gzip -1` | `gzip -6` | `gzip -9` |
|---|---:|---:|---:|---:|---:|
| empty | 0 | 20 | 20 | 20 | 20 |
| `hello gzip\n` | 11 | 31 | 31 | 31 | 31 |
| fox sentence × 3000 | 135,000 | 1,182 | 874 | 473 | 473 |
| runs of each byte value | 100,000 | 1,568 | 1,283 | 1,116 | 1,116 |
| zero bytes | 200,000 | 1,291 | 908 | 229 | 229 |
| pseudo-random bytes | 100,000 | 100,028 | 100,038 | 100,038 | 100,038 |
| Ferra `docs/SPEC.md` (real text) | 81,809 | 38,923 | 36,494 | 31,666 | 31,648 |

Repetitive data still compresses to a small fraction of its
size (the demo's 9,800-byte text becomes 147 bytes), and
incompressible data is stored, so it never balloons the way a
pure fixed-Huffman stream would on high bytes. If ratio matters
more than simplicity, this package is the wrong tool; if a
dependency-free, auditable gzip that interoperates with the
system tool is what you need, it is the right one.

Other limits: whole input and output are held in memory (no
streaming API); decompression is capped at 256 MiB of output as
described above.

## Example

`examples/demo` is a separate small package depending on this
one by path (`../..`):

```console
$ cd examples/demo
$ ferra run
original:   9800 bytes
compressed: 147 bytes
round trip: ok (9800 bytes restored)
```

It also works on files, which is how interop with the system
`gzip` was verified in both directions:

```console
$ ferra run -- compress input.bin input.gz
$ gzip -dc input.gz > output.bin     # system gzip reads ours
$ gzip -9 -c input.bin > input.gz
$ ferra run -- decompress input.gz output.bin   # we read theirs
```

## Tests

```console
$ ferra test
```

19 unit tests in `src/lib.fer`: CRC-32 known values; round trips
for empty, small, repetitive, all-byte-values, pseudo-random
incompressible (with the stored-size bound asserted) and larger
inputs crossing block boundaries; embedded fixture streams for
stored, fixed-Huffman and dynamic-Huffman blocks, all header
flags, multi-member input, and verbatim system-gzip output at
levels 1, 6 and 9; and corrupt header/trailer/body/DEFLATE data
rejected with the documented messages. The fixtures are
embedded as hex, so the test suite is self-contained.
