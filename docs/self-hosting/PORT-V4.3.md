# Port v4.3 — GUI toolkit verification under the Ferra-written compiler

> Verified 2026-12-11 on Luna's server (Rust 1.100.1). Design:
> `docs/design/V4.3.md`. Release notes:
> `docs/releases/RELEASE-v4.3.0.md`.

## 1. Compiler work required: none

v4.3 is library code (`packages/ui/` + `packages/ui-demo/`), not a
language or compiler milestone. No Rust compiler source (`src/*.rs`)
and no Ferra-written compiler source (`ferra-src-clean/*.fer`, apart
from the 4.3.0 version strings in `driver.fer`) changed for the
toolkit itself.

The port obligation under ROADMAP §0.1 is therefore same-output
verification: every UI fixture must build and run under
`port-stage3` with byte-identical stdout to the Rust compiler, and
the re-bootstrap must stay byte-identical. Both were measured in
this run (below).

## 2. Verified numbers (2026-12-11)

| Check | Command | Result |
|---|---|---|
| UI fixtures under port-stage3 | `sh ferra-src-clean/check_port_ui.sh` | **5/5 MATCH** (`ui_draw`, `ui_text`, `ui_png`, `ui_widgets`, `ui_desktop`; stdout identical to the Rust-compiler expectations pinned in `tests/ui_e2e.rs`) |
| Re-bootstrap (pre-bump, 4.2.0) | Rust compiler → stage-1 (5,173,334 bytes) → stage-2 → stage-3; `cmp stage-2 stage-3` | exit 0 — **byte-identical**, 5,174,915 bytes, SHA-256 `9da96488d90bd237d8a5bf60f1543a5f7949dd4b0ab0524bc684e9171726f4fb` (unchanged from v4.2.0, as expected: no compiler change) |
| Re-bootstrap (post-bump, 4.3.0) | release binary → stage-1 (5,173,334 bytes) → stage-2 → stage-3; `cmp stage-2 stage-3` | exit 0 — **byte-identical**, 5,174,915 bytes, SHA-256 `912e039409bea10910014d76f40b3b3d8e6793298d87b202738b6d3d047e5925`; both report `ferra 4.3.0`; stage-3 kept at `ferra-src-clean/port-stage3` |
| Ferra compiler gates (port-stage3, 4.3.0) | fib / wc / spawn / mutex / mpsc / pipeline / threads_alloc / package wc | `55` / `4 13 75` / `5050` / `4000` / `1000` / `110` / `22000 22000` / `4 13 75` |
| Ferra compiler e2e (port-stage3) | `FERRA_BIN=$PWD/ferra-src-clean/port-stage3 sh ferra-src-clean/check_port_e2e.sh` | **126/126** |
| LSP sessions (Ferra) | `sh ferra-src-clean/check_lsp.sh ./ferra-src-clean/port-stage3 lsp` | **137/137** |

## 3. Language limitation found (workaround shipped, fix deferred)

Writing the widget arena hit a silent miscompile, recorded as
`docs/DOGFOOD.md` item 15:

- **Pushing to a `Vec` field of a struct does not persist** — owned
  or behind `&mut`, the updated Vec header is lost; a later push can
  segfault. Index assignment into a Vec field works.
- **Workaround used throughout `packages/ui/`:** route every push
  through a helper taking `&mut Vec<T>` (e.g.
  `ui_push_i32(&mut ui.kinds, kind)`), verified under both
  compilers by the fixtures above.
- Two related limits shaped the API and are documented in
  `docs/design/V4.3.md` §0.2: a `&[u8]` slice parameter can be
  forwarded at most once (the PNG decoder copies its input to an
  owned `Vec` first), and there is no `pub use` (callers write
  `ui::<module>::<item>`).

Fixing Vec-field push in both compilers is future compiler work; it
was not needed to ship v4.3 and is not claimed as fixed.

## 4. What is not verified here

The ROADMAP §7 QEMU desktop gate. FerOS has no display server or
GPU framebuffer driver yet (M10 is design-only in the FerOS repo),
so there is nothing for the toolkit to present to on QEMU. The
protocol the toolkit will speak and the exact missing FerOS pieces
are specified in `docs/design/V4.3.md` §0.1/§1; the Linux
software-rendering equivalent (window opens, button click changes
the framebuffer hash) is verified by `tests/ui_desktop.fer` under
both compilers.
