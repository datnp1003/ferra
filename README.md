<div align="center">

<img src="docs/assets/ferra-logo.png" alt="Ferra" width="180">

**A self-hosted, memory-safe systems programming language with a native-code toolchain.**

![version](https://img.shields.io/badge/version-4.11.0-orange)
![targets](https://img.shields.io/badge/targets-x86--64%20%7C%20ARM64%20%7C%20FerOS-blue)
![dependencies](https://img.shields.io/badge/dependencies-0-brightgreen)
![self-hosted](https://img.shields.io/badge/self--hosted-yes-success)

[Install](#install) · [Quick start](#quick-start) · [Language](#language-features) · [Compatibility](docs/COMPATIBILITY.md) · [Tooling](#tooling) · [FerOS](#feros) · [Documentation](#documentation)

</div>

---

Ferra combines ownership-based memory safety with a compact, native-code
toolchain. It supports moves, borrowing and null-free safe code without a
garbage collector or explicit lifetime annotations. The compiler encodes
machine instructions and writes executables directly, without LLVM, an
external assembler or linker, or libc.

The project includes a self-hosted compiler, package manager, formatter,
language server, test runner and standard library. It targets conventional
operating systems, freestanding x86-64 environments and
[FerOS](https://github.com/ferra-lang/feros).

> **Project status:** Ferra is an experimental language and toolchain. Its
> capabilities are substantial and continuously tested, but language and ABI
> stability are not yet guaranteed. Starting with v4.9.0, edition 1 language
> and standard-library compatibility is maintained across the 4.x release
> line under the [compatibility policy](docs/COMPATIBILITY.md).

```rust
fn fib(n: i32) -> i32 {
    if n <= 1 {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}

fn main() {
    println!("{}", fib(10)); // 55
}
```

## Highlights

- **Ownership-based safety.** Moves and borrowing prevent common memory
  errors in safe code, without null values, garbage collection or explicit
  lifetime annotations.
- **Direct native code generation.** The compiler writes ELF64, PE32+ and
  Mach-O binaries itself and uses no third-party Rust crates.
- **Reproducible self-hosting.** The compiler written in Ferra bootstraps
  itself, with byte-identical stage-2 and stage-3 outputs.
- **A complete development workflow.** Threads, atomics, channels, async/await,
  TCP/UDP with DNS and IPv6, TLS 1.3 and crypto written in Ferra, a
  package manager with registry/git dependencies, a formatter, a language
  server and a unit-test runner (`#[test]` + `ferra test`, v4.5).
- **Systems-level control.** Freestanding mode, raw pointers, inline assembly and
  `volatile` for kernel code; `--boot multiboot2` images load under
  QEMU/GRUB.
- **An operating system target.** [FerOS](https://github.com/ferra-lang/feros)
  is written in Ferra; `--target feros-x86_64` emits FerOS user
  programs, and the compiler itself runs on FerOS and compiles
  programs on-device.

## Platform support

| Target | Format | Status |
|---|---|---|
| `linux-x86_64` | ELF64 | Primary — full test suite |
| `windows-x86_64` | PE32+ | Verified under Wine |
| `macos-x86_64` | Mach-O | Structural verification only |
| `macos-aarch64` | Mach-O | Structural verification only |
| `freestanding-x86_64` | ELF64, Multiboot2 | No OS underneath; boot under QEMU |
| `feros-x86_64` | ELF64 (FerOS user program) | Runs in ring 3 on FerOS under QEMU |

Project status and roadmap: [`.agents/plan.md`](.agents/plan.md).

## Install

### Prebuilt binary (Linux x86-64)

```sh
curl -fsSL -o install.sh \
  https://raw.githubusercontent.com/ferra-lang/ferra/main/tooling/install.sh
sh install.sh                     # latest release → ~/.local/bin
sh install.sh --version v4.7.0    # latest published release
```

The installer verifies the SHA-256 checksum. The release binary is a
static ELF; no Rust toolchain is needed to run it. Options and the
Windows installer (`install.ps1`) are described in
[`tooling/README.md`](tooling/README.md).

### From source

Requires a stable Rust toolchain.

```sh
git clone https://github.com/ferra-lang/ferra
cd ferra
cargo build --release
./target/release/ferra --version  # ferra 4.11.0
```

## Quick start

### Single file

```sh
echo 'fn main() { println!("hello, ferra"); }' > hello.fer
ferra run hello.fer               # build and run
ferra build hello.fer             # writes ./hello
ferra check hello.fer             # typecheck + borrow-check only
```

`ferra build` also accepts `--output <path>`, `--target windows-x86_64`,
`--target macos-x86_64`, `--target macos-aarch64` and `--emit-asm` (emit assembly and use the
system `as`/`ld`).

### Packages

```sh
ferra new hello                   # binary package: ferra.toml + src/main.fer
ferra new --lib text-utils        # library package: ferra.toml + src/lib.fer
cd hello
ferra add text-utils --path ../text-utils --version ^0.1.0
ferra build                       # writes target/hello, creates ferra.lock
ferra build --locked              # fail if ferra.lock is missing or stale
ferra test                        # run #[test] functions
ferra clean                       # remove target/
```

Dependencies can be local paths, a versioned registry (`ferra publish`
uploads to it) or a git URL, with optional dependencies gated by
`[features]`. Items are called with qualified paths
(`text_utils::double(21)`), and only `pub` items are visible across
packages. Workspaces group packages under a root manifest
(`[workspace] members = ["crates/*"]`): build one member with
`-p <name>` or all of them with `--workspace`. Full design:
[`docs/design/V2.0.md`](docs/design/V2.0.md).

### An HTTP server

[`packages/hello-server/`](packages/hello-server/) is a small HTTP server
built on `std::net` and the [`packages/http/`](packages/http/) library:
one thread per connection, loopback only.

```sh
cd packages/hello-server
ferra build                                # writes target/hello-server
./target/hello-server &                    # listens on 127.0.0.1:18080
curl http://127.0.0.1:18080/api/hello      # {"message":"hello, ferra"}
```

Design: [`docs/design/NET.md`](docs/design/NET.md).

### A GUI desktop (software-rendered)

[`packages/ui/`](packages/ui/) is the GUI toolkit: framebuffer
drawing primitives, bitmap text, PNG icon decoding, file-based
themes, widgets, layout, and a desktop shell.
[`packages/ui-demo/`](packages/ui-demo/) renders a 1024×640 desktop
to `desktop.ppm`, simulates a button click, and writes
`desktop-clicked.ppm`:

```sh
cd packages/ui-demo
ferra build
./target/ui-demo
./target/ui-demo ../ui/themes/windows.theme
./target/ui-demo ../ui/themes/macos.theme
```

The default theme is the custom Ferra style; Windows-style and
macOS-style themes ship as files. This is verified by pixel-exact
software rendering on Linux. FerOS does not yet have the display
server or framebuffer driver needed to boot this desktop on QEMU;
that gate is explicitly blocked, not claimed. Design and the
display-server protocol: [`docs/design/V4.3.md`](docs/design/V4.3.md).

## Language features

| Area | Supported |
|---|---|
| Types | `i8`–`i64`, `u8`–`u64`, `f32`/`f64`, 128-bit SIMD vectors, `bool`, `char`, `String`, `&str`, `&T`/`&mut T`, arrays, slices, tuples, structs, enums |
| Standard types | `Vec<T>`, `Box<T>`, `Option<T>`, `Result<T, E>`, `HashMap` |
| Memory safety | ownership and moves, `Copy` for scalars and `&T`, borrow checker with located errors (use-after-move, dangling references, aliasing `&mut`) |
| Control flow | `if`/`else` expressions, `loop`/`while`/`for`, exhaustive `match`, `?` operator |
| Abstraction | generic functions, structs and methods (monomorphized); traits with bounds, default bodies, associated types/constants and generic methods; `dyn Trait` objects and `impl Trait` returns; `impl` on structs and enums |
| Concurrency | `std::thread::spawn`/`join`/`sleep`/`scope`, `Mutex<T>` (futex, `try_lock`), `Condvar`, atomics, `Send`/`Sync`; bounded and unbounded mpsc channels with `try_send`/`try_recv`/`select`; `async fn`/`.await` |
| Networking | `std::net`: `TcpListener`, `TcpStream`, `UdpSocket`, IPv6, DNS, timeouts, non-blocking mode, `shutdown`/`try_clone`; packages `http` (keep-alive, chunked, router, static files), `websocket`, `dns`, `json`, `regex`, `pg` (PostgreSQL), `redis`, `smtp` |
| Low level | `unsafe`, raw pointers (`*const T`/`*mut T`), `asm!`, `volatile`, freestanding mode; SSE2-backed `f32x4`, `f64x2`, `i32x4` and `i64x2` vectors |
| Crypto | `packages/crypto/`: SHA-2/SHA-3/SHAKE, HMAC/HKDF, AES-GCM, ChaCha20-Poly1305, X25519, P-256/P-384/P-521, RSA, ML-KEM-768, ML-DSA-65, hybrid X25519+ML-KEM combiner (v4.4.0); TLS 1.3 client and server in `packages/tls/`, interop-tested against `curl` and OpenSSL (hybrid negotiation not yet) |
| GUI | `packages/ui/`: software framebuffer, PNG decoding, themes, widgets, layout, desktop shell; FerOS/QEMU presentation not yet available |
| Modules and std | `mod`/`pub`, `std::env::args`, `std::fs` (read, write, append, directories), `std::time` (wall clock with nanoseconds, monotonic clock; every hosted target), `std::path`, `std::math` (float math, no libc), `std::io` (`BufReader`/`BufWriter`, fds), `std::process` (spawn/wait/pipe; Linux x86-64), `Vec::sort`, `map`/`filter`/`fold` (v4.7.0) |
| Packages | `ferra.toml` manifests, path/registry/git dependencies, workspaces, `ferra.lock`, incremental builds, `[features]` with optional dependencies (`dep:<name>`) and `#[cfg(feature = "...")]` gating (v4.3.1) |
| Optimisation | Constant and copy propagation, algebraic simplification, dead-code and unreachable-code elimination, jump threading, small-function inlining, proven bounds-check elimination, LICM and loop rotation (v4.9.0) |
| Testing | `#[test]` functions, `assert!`/`assert_eq!`, `ferra test` with filters and per-test process isolation (v4.5.0) |

**Not yet supported:** closures and function pointers, `Box<dyn Trait>` /
`&dyn Trait`, supertraits, const generics, `#[should_panic]`/`#[ignore]`,
hybrid post-quantum TLS negotiation, and a FerOS display server. The full
list of shipped and missing features is in [`docs/FAQ.md`](docs/FAQ.md).

## Tooling

| Command | Purpose |
|---|---|
| `ferra fmt [path]` | Token-stream formatter: 4-space indent, K&R braces, comment-preserving, idempotent. `--check` and `--diff` for CI. |
| `ferra test` | Builds and runs `#[test]` functions, one process per test; filter by name, `--features`, workspace members. |
| `ferra lsp` | Language server over stdio: diagnostics, hover, go-to-definition, completion, references, rename, signature help, document/workspace symbols, semantic tokens, incremental sync. |
| [`editors/vscode/`](editors/vscode/) | VS Code extension: syntax highlighting, snippets, LSP client, Format/Run/Check commands. |

Design and limits: [`docs/design/LSP-FMT.md`](docs/design/LSP-FMT.md).

## FerOS

[FerOS](https://github.com/ferra-lang/feros) is a server-first x86-64
operating system written in Ferra freestanding mode. Ferra targets it
directly:

```sh
ferra build hello.fer --target feros-x86_64             # FerOS user program
ferra build tool.fer --target feros-x86_64 --feros-heap 48   # heap in MiB (1..56)
```

The output uses the FerOS `int 0x80` syscall ABI with the hosted
runtime (`println!`, args, heap types, `std::fs`, `read_dir`).
The Ferra-written compiler is ported to the target too: `/bin/ferra`
runs on FerOS, compiles single-file programs and rebuilt FerOS's own
`top` package from source, all gated under QEMU.
Not yet: `std::net`, thread spawn and `async` on this target, and
compiling the compiler itself or the kernel on FerOS (memory limits).
Design: [`docs/design/FEROS-TARGET.md`](docs/design/FEROS-TARGET.md).

## How it works

```
.fer source → lexer → parser (AST) → module loader / resolver / impl expansion
            → type checker → borrow checker → 3-address IR (constant folding)
            → x86-64 / ARM64 encoder → ELF64 / PE32+ / Mach-O writer
```

The runtime is emitted by the compiler: an `mmap`-based allocator, raw
syscalls for I/O, and futex-based threads and locks on Linux.

## Repository layout

```
src/               Rust compiler: lexer, parser, typecheck, borrowck, ir, codegen, elf, fmt, lsp, manifest, …
ferra-src-clean/   Ferra-written compiler (current self-hosting lineage)
ferra-src/         Ferra-written compiler, first lineage, kept for bootstrap fixtures
tests/             End-to-end .fer programs, formatter goldens, borrow-error cases, LSP sessions, package fixtures
examples/          CLI tools written in Ferra: wc, grep, wordfreq, srep, sortuniq
packages/          Libraries (http, json, regex, dns, crypto, tls, ui, pg, redis, smtp, websocket, datetime, log,
                   encoding, gzip, csv, xml, uuid) and demos (hello-server, tls-server, ui-demo, wc, …)
editors/vscode/    VS Code extension
tooling/           Installers (install.sh, install.ps1)
bench/             Benchmark runner and recorded results
tools/             ARM64 encoding verifiers
scripts/           Helper scripts
docs/              Specification, FAQ, design docs, self-hosting notes, release notes
```

## Contributing

Issues and pull requests are welcome. Run the test suite before sending a
change:

```sh
cargo test                                            # unit + end-to-end tests
cargo run -- run tests/fib.fer                        # 55
cargo run -- run examples/wc.fer -- examples/wc_input.txt   # 4 13 75
```

Contributor and agent rules — verified numbers only, English docs, no
crates, commit vs. push policy — are in [`.agents/AGENTS.md`](.agents/AGENTS.md).
Playbooks for releases, new versions and re-bootstrapping are in
[`.agents/SKILLS.md`](.agents/SKILLS.md).

## Documentation

| Document | Contents |
|---|---|
| [`docs/INDEX.md`](docs/INDEX.md) | Map of all documentation |
| [`docs/SPEC.md`](docs/SPEC.md) | Language specification |
| [`docs/COMPATIBILITY.md`](docs/COMPATIBILITY.md) | Stability, versioning, editions and deprecation policy |
| [`docs/FAQ.md`](docs/FAQ.md) | Shipped / not-yet tables per area |
| [`docs/BENCHMARK.md`](docs/BENCHMARK.md) | Measured performance and method |
| [`docs/design/`](docs/design/) | Per-version design docs, platform ports, FerOS |
| [`docs/self-hosting/`](docs/self-hosting/) | Bootstrap assessment and port records |
| [`docs/releases/`](docs/releases/) | Release notes |

## License

Ferra is available under the [MIT License](LICENSE).
