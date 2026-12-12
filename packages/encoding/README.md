# encoding

Byte encodings in pure Ferra: base64 (standard and URL-safe,
RFC 4648), hexadecimal, and URL percent-encoding (RFC 3986)
plus the `application/x-www-form-urlencoded` variant.
Version 0.1.0, no dependencies.

The API is byte-oriented. Encoders take `&[u8]` and return a
`String` (encoding bytes cannot fail); decoders take `&str`
and return `Result<Vec<u8>, String>` with an error message
naming the problem and, where useful, the byte offset.
Decoded bytes are not validated as UTF-8 — pass them through
`String::from_utf8` when text is expected.

## API

| Function | Behaviour |
| --- | --- |
| `base64_encode(bytes) -> String` | Standard alphabet (`+`, `/`), canonical `=` padding |
| `base64_encode_unpadded(bytes) -> String` | Standard alphabet, no padding |
| `base64_decode(s) -> Result<Vec<u8>, String>` | Accepts padded or unpadded standard base64 |
| `base64url_encode(bytes) -> String` | URL-safe alphabet (`-`, `_`), no padding |
| `base64url_encode_padded(bytes) -> String` | URL-safe alphabet, canonical `=` padding |
| `base64url_decode(s) -> Result<Vec<u8>, String>` | Accepts padded or unpadded URL-safe base64 |
| `hex_encode(bytes) -> String` | Lowercase hex, two digits per byte |
| `hex_encode_upper(bytes) -> String` | Uppercase hex |
| `hex_decode(s) -> Result<Vec<u8>, String>` | Upper/lower/mixed case accepted |
| `percent_encode(bytes) -> String` | RFC 3986 percent-encoding |
| `percent_decode(s) -> Result<Vec<u8>, String>` | `+` is a literal plus |
| `form_encode(bytes) -> String` | Form urlencoding; space becomes `+` |
| `form_decode(s) -> Result<Vec<u8>, String>` | `+` becomes a space |

## Semantics and strictness

Decoders are deliberately strict; malformed input is an
`Err`, never a panic and never silently repaired.

- **Base64 padding.** Encoders either always emit canonical
  padding (`base64_encode`, `base64url_encode_padded`) or
  never emit it (`base64_encode_unpadded`,
  `base64url_encode`). Decoders accept both forms, but
  padding, when present, must be canonical: `xx==` or `xxx=`
  in the final group only, with the total length a multiple
  of 4. Unpadded input whose length % 4 is 1 is rejected.
  Whitespace and line breaks are rejected (no MIME
  tolerance), each decoder rejects the other alphabet's
  characters (`-_` vs `+/`), and non-canonical trailing bits
  are rejected: the unused low bits of the last character
  must be zero, so `Zh==` is an error even though it would
  decode to the same byte as `Zg==`.
- **Hex.** Odd length is rejected, as is any non-hex
  character — including a `0x` prefix, spaces, and
  separators. Uppercase, lowercase, and mixed case decode
  the same.
- **Percent-encoding.** The unreserved set
  `A-Z a-z 0-9 - . _ ~` passes through unchanged; every
  other byte becomes `%XX` with uppercase hex, so a space
  is `%20` and `+` is `%2B`. On decode, `%XX` (either hex
  case) becomes a byte and every other byte passes through
  unchanged — in particular `+` decodes to a literal plus,
  **not** a space. A `%` not followed by exactly two hex
  digits (truncated or non-hex) is an error.
- **Form encoding** is the separate
  `application/x-www-form-urlencoded` variant: alphanumerics
  and `* - . _` pass through, a space becomes `+`, and
  every other byte becomes `%XX` — including `~`, which
  RFC 3986 leaves alone. On decode, `+` becomes a space.
  Malformed `%` escapes are errors, as above.
- Empty input encodes to `""` and `""` decodes to empty
  bytes for every codec.

## Example

```ferra
let data: Vec<u8> = ...;
let encoded = encoding::base64_encode(&data);
match encoding::base64_decode(&encoded) {
    Ok(bytes) => { /* bytes == data */ }
    Err(e) => println!("bad base64: {}", e),
}
```

A runnable demo lives in `examples/demo/` (a separate small
package depending on `encoding` by path):

```console
$ cd examples/demo
$ ferra run
input:      hello, ferra!
base64:     aGVsbG8sIGZlcnJhIQ==
base64url:  aGVsbG8sIGZlcnJhIQ
hex:        68656c6c6f2c20666572726121
percent:    hello%2C%20ferra%21
form:       hello%2C+ferra%21
round-trip: hello, ferra!
all ok:     true
Zh==:       rejected: invalid base64: non-canonical trailing bits
```

## Tests

```console
$ ferra test
```

Unit tests (`#[test]` functions in `src/lib.fer`) cover the
RFC 4648 §10 vectors, empty input, round-trips of all 256
byte values (and every length 0–64 for base64), both
alphabets and padding forms, hex case handling, the
percent/form character sets and `+` rules, invalid-input
rejection for every codec, and error-message content.

## Known limits

- No streaming/incremental API: each call encodes or decodes
  a whole buffer.
- No MIME base64: no line wrapping on encode, no whitespace
  tolerance on decode.
- Percent-decoding passes raw bytes through unchanged
  (including spaces and control bytes); it validates only
  `%` escapes, not that the whole string is a well-formed
  URI component.
- Decoders return bytes without UTF-8 validation.
