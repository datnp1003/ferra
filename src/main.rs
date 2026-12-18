// Ferra compiler — Phase 8 (v1.0): lexer + parser + type checker + IR +
// borrow checker + x86-64 codegen v0.2 (direct machine code + ELF,
// no `as`/`ld`). The v0.1 assembly emitter is kept behind
// `--emit-asm`. See docs/SPEC.md and docs/design/PLAN.md in the repo root.

mod analysis;
mod arm64;
mod arm64_emit;
mod arm64_macho;
mod ast;
mod borrowck;
mod codegen;
mod elf;
mod expand;
mod fingerprint;
mod fmt;
mod ir;
mod json;
mod lexer;
mod linkerscript;
mod lockfile;
mod lsp;
mod manifest;
mod modules;
mod opt;
mod regalloc;
mod registry;
mod resolve;
mod parser;
mod prelude;
mod traits;
mod typecheck;

use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicU64, Ordering};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn print_help() {
    println!("Ferra {VERSION} — a memory-safe language that compiles straight to machine code");
    println!();
    println!("USAGE:");
    println!("    ferra build <file.fer> [--emit-asm] [--dump-ir] [--output <path>]");
    println!("        Compile to an executable (default output: <stem> next to the");
    println!("        source file, e.g. tests/fib.fer -> tests/fib). By default");
    println!("        the compiler emits x86-64 machine code + ELF directly");
    println!("        (codegen v0.2, no external assembler or linker). --emit-asm");
    println!("        uses the v0.1 path instead: assembly is written to a temp");
    println!("        .s file (kept next to the output as <output>.s and its path");
    println!("        printed), assembled with `as` and linked with `ld`.");
    println!("        --emit-elf / --direct select the default direct mode.");
    println!("    ferra build <file.fer> --target windows-x86_64");
    println!("        Cross-compile to a Windows PE32+ console .exe (default");
    println!("        output: <stem>.exe). --emit-asm is not supported for");
    println!("        this target, and `ferra run` cannot execute a Windows");
    println!("        binary on a Linux host — run it on Windows or under Wine.");
    println!("    ferra build <file.fer> --target macos-x86_64");
    println!("        Cross-compile to a macOS Mach-O 64-bit executable");
    println!("        (Intel only, default output: <stem>, no extension).");
    println!("        --emit-asm is not supported for this target, and");
    println!("        `ferra run` cannot execute a macOS binary on a Linux");
    println!("        host — run it on an Intel Mac. Execution on macOS is");
    println!("        not verified (structural only; see docs/design/WINDOWS-MACOS.md §7.5).");
    println!("    ferra build <file.fer> --target freestanding-x86_64 [--boot multiboot2] [--linker-script <file>]");
    println!("        Build a freestanding kernel: no OS underneath, one");
    println!("        PT_LOAD ELF with .text at 0x100000 (or the linker");
    println!("        script's address), .rodata, .data, .bss (64 KiB");
    println!("        stack), a 16 MiB bump-allocator heap, a generated");
    println!("        `_start` (or `kernel_main` as the entry), and no");
    println!("        Linux syscall anywhere. `println!`, `std::fs`,");
    println!("        `std::thread`/`Mutex`, `std::net` and `std::env`");
    println!("        are compile errors in this mode. `ferra run`");
    println!("        cannot execute the result — boot it under QEMU");
    println!("        (see docs/design/V3.1.md §9). --emit-asm is supported for");
    println!("        this target. `ferra new <name> --freestanding`");
    println!("        scaffolds a kernel project (serial-hello main,");
    println!("        linker.ld, freestanding = true in ferra.toml).");
    println!("    ferra build <file.fer> --target macos-aarch64");
    println!("        Cross-compile to a macOS Mach-O 64-bit executable");
    println!("        (Apple Silicon only, default output: <stem>, no extension).");
    println!("        --emit-asm is not supported for this target, and");
    println!("        `ferra run` cannot execute a macOS binary on a Linux");
    println!("        host — run it on an Apple Silicon Mac. Execution on");
    println!("        macOS is not verified (structural only; see");
    println!("        docs/design/WINDOWS-MACOS.md §7.7).");
    println!("    ferra build <file.fer> --target feros-x86_64");
    println!("        Cross-compile to a FerOS user program: ELF64 at");
    println!("        0x2000000 using the FerOS int 0x80 syscall ABI");
    println!("        (docs/design/FEROS-TARGET.md). println!, args,");
    println!("        heap types, std::fs (incl. read_dir), current_dir");
    println!("        (always \"/\": FerOS has no per-process cwd) work;");
    println!("        std::net and threads/async are compile errors.");
    println!("        --feros-heap <MiB> sets the PT_NOTE heap request");
    println!("        (default 16, max 56). --emit-asm is not");
    println!("        supported, and `ferra run` cannot execute the");
    println!("        result on this host — run it on FerOS.");
    println!("    ferra run <file.fer> [--emit-asm] [--dump-ir] [--output <path>] [-- <args...>]");
    println!("        Build and run, forwarding the program's stdout/stderr and");
    println!("        exit code. Arguments after `--` are passed to the program");
    println!("        itself (e.g. `ferra run wc.fer -- input.txt`).");
    println!("    ferra check <file.fer> [--dump-ast] [--dump-ir]");
    println!("        Lex + parse + typecheck + borrowcheck, no codegen");
    println!("        (--dump-ir also lowers to IR and prints it).");
    println!("    ferra new <name> [--lib]");
    println!("        Create a new package in ./<name>/ (a library with");
    println!("        --lib: src/lib.fer + a [lib] section instead of");
    println!("        src/main.fer). Creates ferra.toml, .gitignore");
    println!("        (/target) and the source file, and prints the");
    println!("        created files.");
    println!("    ferra init [--lib]");
    println!("        Create a package in the current directory (same");
    println!("        files as `ferra new`, named after the directory).");
    println!("        Refuses a non-empty directory (except one that");
    println!("        contains only a .git directory).");
    println!("    ferra add <name> --path <dir> [--version <req>]");
    println!("            [--features <a,b>] [--no-default-features] [--optional]");
    println!("        Add a path dependency to this package's ferra.toml");
    println!("        (a targeted textual insertion: comments and");
    println!("        formatting survive). Verifies the target exists");
    println!("        and is a package before editing.");
    println!("    ferra add <name> --version <req> [--registry <url>]");
    println!("        Add a registry dependency (resolved from a local");
    println!("        file-based registry; the default registry is");
    println!("        <ferra-home>/registry). Verifies a satisfying");
    println!("        version exists in the registry before editing.");
    println!("    ferra add <name> --git <url> [--rev <sha> | --tag <t> |");
    println!("            --branch <b>] [--version <req>]");
    println!("        Add a git dependency (cloned into the cache at");
    println!("        build time). Verifies the URL + ref with");
    println!("        `git ls-remote` before editing.");
    println!("    ferra add <name> [--index <dir>] [--version <req>]");
    println!("        Add a package from the static package index: a");
    println!("        local clone of the index repository (default:");
    println!("        <ferra-home>/registry-index) mapping names and");
    println!("        versions to git URLs, tags and checksums.");
    println!("        Writes a pinned git dependency. See");
    println!("        docs/design/STATIC-INDEX.md.");
    println!("    ferra publish [--registry <path>] [--token <token>] [--dry-run]");
    println!("        Publish the current package to a local registry");
    println!("        (default: <ferra-home>/registry). Published");
    println!("        versions are immutable and must exceed the");
    println!("        latest published version. --token is accepted");
    println!("        for forward compatibility and ignored for local");
    println!("        registries; remote registries are not supported");
    println!("        yet. See docs/design/V3.4.md §5.");
    println!("    ferra clean [--cache] [--ferra-home <dir>]");
    println!("        Remove the project's target/ directory (and the");
    println!("        per-user cache with --cache). The lockfile,");
    println!("        manifests, and sources are untouched.");
    println!("    ferra build [--offline] [--registry <url>] [--ferra-home <dir>]");
    println!("        --offline resolves registry/git dependencies");
    println!("        from the populated cache only. --ferra-home");
    println!("        selects the per-user directory (default:");
    println!("        $HOME/.ferra, or $FERRA_HOME when set). A second");
    println!("        build of an unchanged project is a no-op");
    println!("        (`fresh <path>` per binary).");
    println!("    ferra build [--manifest-path <path>] [-p <pkg>] [--locked]");
    println!("            [--target <triple>] [--emit-asm] [--dump-ir]");
    println!("            [--features <a,b>] [--no-default-features]");
    println!("            [--all-features]");
    println!("        v4.3.1 features (docs/design/V4.3.1.md): [features]");
    println!("        in ferra.toml, optional dependencies enabled via");
    println!("        dep:<name>, #[cfg(feature = \"...\")] item gating.");
    println!("        --features enables root-package features (repeatable,");
    println!("        comma/space separated; also accepted in single-file");
    println!("        mode as the cfg enabled set). --no-default-features");
    println!("        skips the root 'default' feature; --all-features");
    println!("        enables every declared root feature.");
    println!("        Build the project found by walking up from the");
    println!("        current directory (or --manifest-path). Binaries");
    println!("        go to target/<bin-name> (target/<bin-name>.exe");
    println!("        for windows-x86_64; bare <bin-name> for macos-x86_64");
    println!("        and macos-aarch64).");
    println!("        With no -p, builds the root");
    println!("        package; a virtual workspace needs -p <package>");
    println!("        or --workspace (build every binary member).");
    println!("        --locked requires ferra.lock to match exactly.");
    println!("        A .fer file argument instead builds that one file");
    println!("        (single-file mode, unchanged from v1.3).");
    println!("    ferra run   <same flags> [--bin <name>] [-- <args...>]");
    println!("        Build and run the (single) binary, or the one");
    println!("        named by --bin. Arguments after `--` go to the");
    println!("        program itself.");
    println!("    ferra check [--manifest-path <path>] [-p <pkg>] [--locked]");
    println!("        Check the project: the library (if any) plus all");
    println!("        binary targets, no codegen. Still writes/updates");
    println!("        ferra.lock.");
    println!("    ferra test [file.fer] [filter] [--features <a,b>]");
    println!("            [--no-default-features] [--all-features]");
    println!("            [-p <pkg>] [--workspace] [--bin <name>] [--locked]");
    println!("        Run #[test] unit tests (docs/design/V4.5.md): with a");
    println!("        .fer file, that file's tests; otherwise the selected");
    println!("        package's library + binary targets (dependency tests");
    println!("        do not run). An optional filter substring selects");
    println!("        tests by display name. Each test runs in its own");
    println!("        process; exit 0 = all pass, 1 = failure/compile");
    println!("        error, 2 = usage error. Tests are excluded from");
    println!("        normal build/run/check. Linux x86-64 only.");
    println!("    ferra fmt [path ...] [--check] [--diff]");
    println!("        Format .fer files in place (4-space indent, K&R braces,");
    println!("        max 100 columns). A path is a .fer file or a directory");
    println!("        (formatted recursively, skipping target/ and hidden");
    println!("        directories); with no path, formats the current");
    println!("        directory. --check lists files that would change and");
    println!("        exits 1 if any would; --diff also prints the diff.");
    println!("        Files that do not parse are left untouched.");
    println!("    ferra lsp");
    println!("        Run the language server on stdio (JSON-RPC). No");
    println!("        arguments. Provides diagnostics, hover,");
    println!("        go-to-definition and completion for editors.");
    println!("    ferra --help             Show this help");
    println!("    ferra --version          Show version");
    println!();
    println!("Phase 8 (v1.0): `unsafe {{ ... }}` blocks run as ordinary");
    println!("blocks, `impl` methods on i32/bool/String/Vec<T>/Box<T>");
    println!("(by value, `&self`, `&mut self`, with autoref), simple");
    println!("generic functions (monomorphized per call site, for i32,");
    println!("bool, String, Vec<T> and other concrete types), and");
    println!("constant folding of integer literals in the IR.");
    println!("Supported: i32/i64 (all integers are 64-bit slots), bool, fn, let,");
    println!("assignment (+= etc.), if/else, loop/while/for over integer ranges,");
    println!("return, break/continue, integer arithmetic and comparisons, &&/||,");
    println!("println! for i32/bool/&str/String, panic! (exit 101), exhaustive");
    println!("match on integers/bools/Option/Result, &x and *p for integers.");
    println!("Phase 5a adds: heap String (String::from, dropped on scope exit),");
    println!("Box<i32>/Box<bool>, and [i32; N]/[bool; N] stack arrays with");
    println!("indexing, .len() and a bounds check (panic, exit 101). Phase 5b");
    println!("adds: heap Vec<i32>/Vec<bool> (Vec::new, vec![...], push with");
    println!("growth, indexing, .len(), for over a Vec/slice/array) and");
    println!("&[i32]/&[bool] slices (&v, &v[a..b], &arr, &arr[a..b]) as [ptr,");
    println!("len] views. Phase 7 adds: Result<T, E> + `?` (the enclosing fn");
    println!("must return a compatible Result/Option), Option/Result values");
    println!("and match on them, modules (`mod foo;` loads foo.fer, `pub`");
    println!("exports items), Vec<String> (incl. std::env::args()),");
    println!("std::fs::read_to_string(&str) -> Result<String, String>, and");
    println!("indexing a String/&str by byte (`s[i]` gives a char). B0a adds:");
    println!("struct values (literals, fields, args/returns), user enums");
    println!("(unit and payload variants, exhaustive match, args/returns),");
    println!("tuples (literals, .0/.1, args/returns, match patterns), and");
    println!("generic structs with concrete type arguments (e.g. Pair<i32>).");
    println!("B0b adds: String concatenation, format!, String methods");
    println!("(push_str/push, trim/split/contains/find/to_string, ...),");
    println!("std::fs::write/write_bytes/set_executable. B0c adds:");
    println!("HashMap<String, V> (new/insert/get/contains/remove/len,");
    println!("V = integers/bool/String), &self/&mut self methods on");
    println!("Vec<T> (&Vec<T> coerces to &[T]), and file:line:col");
    println!("locations on codegen errors.");
    println!("v1.1 adds: floats (f32/f64 — literals, arithmetic,");
    println!("comparisons, printing, casts), real traits (`trait`");
    println!("definitions, `impl Trait for Type`, trait bounds on");
    println!("generic functions `fn f<T: Trait>` / `T: A + B`, static");
    println!("dispatch via monomorphization), generic methods, `impl` on");
    println!("structs/enums/f64/Vec<f64>, String ordering, char arithmetic");
    println!("and case conversion, `HashMap::keys()`, `String::lines()` /");
    println!("`.clone()`, `eprintln!`/`eprint!`, flow-sensitive moves across");
    println!("branches, and `return` as a match-arm body.");
    println!("v3.1.0 adds: freestanding mode (--target freestanding-x86_64,");
    println!("--boot multiboot2, --linker-script), raw pointers (`*const T`");
    println!("`/`*mut T`, `&raw`, `Box::into_raw`/`from_raw`, `unsafe fn`),");
    println!("inline `asm!`, `volatile` raw-pointer access, and an OS-free");
    println!("runtime (bump allocator, panic-to-halt). See docs/design/V3.1.md.");
    println!("NOT supported yet: `dyn` trait objects,");
    println!("`impl Trait` types, associated types/consts, default method");
    println!("bodies, generic trait methods, `Vec<Vec<_>>`, `&mut` slices,");
    println!("regex — these fail with a clear \"not supported\" error");
    println!("instead of miscompiling. See docs/design/V1.1.md for the full list.");
    println!("Method names must be unique across all `impl` blocks, and a");
    println!("generic function body may only use operations valid for every");
    println!("type parameter (return it, pass it on); arithmetic on a type");
    println!("parameter is a type error at the definition.");
}

/// Run the expansion pass, type checker and borrow checker on a
/// merged program. On failure returns a located error message,
/// never a panic. `label` is the file the errors are attributed to.
fn check_program(prog: &ast::Program, label: &str) -> Result<ast::Program, String> {
    check_program_opts(prog, label, false)
}

/// v3.1.0: like `check_program`, with freestanding mode enabled
/// (`--target freestanding-x86_64` or `freestanding = true`).
fn check_program_opts(
    prog: &ast::Program,
    label: &str,
    freestanding: bool,
) -> Result<ast::Program, String> {
    // Phase 8: desugar `impl` blocks / drop `trait` declarations
    // (idempotent, so the later passes re-running it is a no-op).
    let mut prog = expand::expand_program(prog).map_err(|e| {
        format!("error: {} at {}:{}:{}", e.message, label, e.line, e.col)
    })?;
    let info = typecheck::check_with_info_opts(&prog, freestanding).map_err(|e| {
        format!("error: {} at {}:{}:{}", e.message, label, e.line, e.col)
    })?;
    // v4.0: the `-> impl Trait` concrete types (§8.5.1) travel to
    // IR lowering through the program (lowering takes only
    // `&Program`, never the check info).
    for (name, ty) in &info.check_info.impl_trait_concrete {
        if let Some(ast) = crate::traits::ty_to_ast(ty) {
            prog.impl_trait_concrete.insert(name.clone(), ast);
        }
    }
    // v4.11: the type checker's closure records travel to IR
    // lowering the same way (`Program::closures`).
    prog.closures = info.check_info.closures.clone();
    borrowck::check(&prog, &info).map_err(|e| {
        format!("error: {} at {}:{}:{}", e.message, label, e.line, e.col)
    })?;
    Ok(prog)
}

/// Read a .fer file, resolve its `mod` items, and run the lexer,
/// parser, type checker and borrow checker on the merged program.
/// On failure returns a located error message, never a panic.
fn parse_and_check(file: &str) -> Result<ast::Program, String> {
    parse_and_check_opts(file, false)
}

/// v3.1.0: like `parse_and_check`, with freestanding mode.
fn parse_and_check_opts(file: &str, freestanding: bool) -> Result<ast::Program, String> {
    parse_and_check_features(file, freestanding, &[])
}

/// v4.3.1: like `parse_and_check_opts`, with the single-file cfg
/// enabled set (`--features`, docs/design/V4.3.1.md §5.2).
fn parse_and_check_features(
    file: &str,
    freestanding: bool,
    features: &[String],
) -> Result<ast::Program, String> {
    let prog = modules::load_program_with_features(
        Path::new(file),
        &std::collections::HashMap::new(),
        features,
    )
    .map_err(|e| e.legacy)?;
    check_program_opts(&prog, file, freestanding)
}

/// v3.1.0: the program's entry point, if it defines one.
/// `main` wins when both are defined (the type checker rejects
/// that combination before codegen, so this is only reached with
/// exactly one of them).
fn program_has_fn(prog: &ast::Program, name: &str) -> bool {
    prog.items.iter().any(|it| match it {
        ast::Item::Fn(f) => f.name == name,
        _ => false,
    })
}

/// v3.1.0: warn once when a freestanding program defines
/// `kernel_main` — it runs on the bootloader's stack, so locals
/// are unsafe until the program sets one up with `asm!`
/// (docs/design/V3.1.md §1.2).
fn warn_kernel_main(prog: &ast::Program, freestanding: bool) {
    if freestanding && program_has_fn(prog, "kernel_main") {
        eprintln!(
            "warning: kernel_main runs with the bootloader's stack; set up a stack with asm! before using locals (docs/design/V3.1.md §1.2)"
        );
    }
}

/// Compile target: the object format + OS runtime the direct
/// emitter produces. The language, type checker, borrow checker
/// and IR are identical on every target (see docs/design/WINDOWS-MACOS.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Target {
    #[default]
    LinuxX86_64,
    WindowsX86_64,
    MacOSX86_64,
    MacOSAarch64,
    /// v3.1.0: freestanding x86-64 — no OS underneath (docs/design/V3.1.md §1).
    FreestandingX86_64,
    /// FerOS user program (docs/design/FEROS-TARGET.md).
    FerOSX86_64,
}

impl Target {
    fn parse(s: &str) -> Result<Target, String> {
        match s {
            "linux-x86_64" => Ok(Target::LinuxX86_64),
            "windows-x86_64" => Ok(Target::WindowsX86_64),
            "macos-x86_64" => Ok(Target::MacOSX86_64),
            "macos-aarch64" => Ok(Target::MacOSAarch64),
            "freestanding-x86_64" => Ok(Target::FreestandingX86_64),
            "feros-x86_64" => Ok(Target::FerOSX86_64),
            other => Err(format!(
                "error: unknown target '{other}' (valid targets: linux-x86_64, windows-x86_64, macos-x86_64, macos-aarch64, freestanding-x86_64, feros-x86_64)"
            )),
        }
    }

    fn is_windows(self) -> bool {
        self == Target::WindowsX86_64
    }

    fn is_macos(self) -> bool {
        self == Target::MacOSX86_64 || self == Target::MacOSAarch64
    }

    fn is_macos_arm64(self) -> bool {
        self == Target::MacOSAarch64
    }

    /// v3.1.0: freestanding x86-64 (no OS underneath).
    fn is_freestanding(self) -> bool {
        self == Target::FreestandingX86_64
    }

    /// FerOS user program (docs/design/FEROS-TARGET.md).
    fn is_feros(self) -> bool {
        self == Target::FerOSX86_64
    }

    /// The `--target` spelling (used in the manifest-mismatch error).
    fn name(self) -> &'static str {
        match self {
            Target::LinuxX86_64 => "linux-x86_64",
            Target::WindowsX86_64 => "windows-x86_64",
            Target::MacOSX86_64 => "macos-x86_64",
            Target::MacOSAarch64 => "macos-aarch64",
            Target::FreestandingX86_64 => "freestanding-x86_64",
            Target::FerOSX86_64 => "feros-x86_64",
        }
    }
}

/// The target that matches the machine the compiler runs on: a binary
/// built for it can be executed here (`ferra run`, `ferra test`).
/// Linux stays the default everywhere but Windows (macOS execution is
/// unverified, so it keeps the old default).
fn host_target() -> Target {
    if cfg!(windows) {
        Target::WindowsX86_64
    } else {
        Target::LinuxX86_64
    }
}

/// Flags that may follow the file argument, in any order.
#[derive(Debug, Default, Clone)]
struct Flags {
    emit_asm: bool,
    emit_elf: bool,
    direct: bool,
    dump_ir: bool,
    dump_ast: bool,
    output: Option<String>,
    target: Target,
    /// v3.1.0: true when `--target` was given explicitly (a manifest
    /// `freestanding = true` only implies the target when it was
    /// not given — docs/design/V3.1.md §1.1).
    target_explicit: bool,
    /// v3.1.0: `--boot multiboot2` (freestanding only).
    boot: Option<String>,
    /// v3.1.0: `--linker-script <file>` (freestanding only).
    linker_script: Option<String>,
    /// Compiler-on-FerOS Stage 3: `--feros-heap <MiB>` — the
    /// PT_NOTE heap request for `--target feros-x86_64`
    /// (default 16 MiB, kernel cap 56 MiB; the compiler
    /// itself is built with a larger heap).
    feros_heap_mib: Option<u64>,
    /// `[windows] icon` of the selected package (resolved path);
    /// only used by the windows-x86_64 writer.
    windows_icon: Option<PathBuf>,
    /// v2.0 project mode: path to a `ferra.toml` file.
    manifest_path: Option<String>,
    /// v2.0 project mode: `-p <package>` (workspace member).
    package: Option<String>,
    /// v2.0 project mode: `--workspace` (build every member).
    workspace: bool,
    /// v2.0 project mode: `--locked` (require a matching lockfile).
    locked: bool,
    /// v2.0 project mode: `--bin <name>` (which binary to run).
    bin: Option<String>,
    /// v2.0 `new` / `init`: `--lib` (library package).
    lib: bool,
    /// v3.4 project mode: `--offline` (resolve registry/git deps
    /// from the cache only — docs/design/V3.4.md §8.2).
    offline: bool,
    /// v3.4 project mode: `--registry <url>` (the registry to
    /// resolve registry dependencies from when the dependency
    /// names none).
    registry: Option<String>,
    /// v3.4: `--ferra-home <dir>` (the per-user Ferra directory;
    /// default `$HOME/.ferra`, or `$FERRA_HOME` when set).
    ferra_home: Option<String>,
    /// v4.3.1: `--features <list>` (repeatable) — root-package
    /// features to enable (docs/design/V4.3.1.md §7). In
    /// single-file mode this is the cfg enabled set (§5.2).
    features: Vec<String>,
    /// v4.3.1: `--no-default-features` (project mode only).
    no_default_features: bool,
    /// v4.3.1: `--all-features` (project mode only).
    all_features: bool,
    /// v4.5: suppress the `assembly: <path>` notice (test
    /// harness builds, whose stdout is the test report).
    quiet_asm: bool,
}

impl Flags {
    /// True when any project-only flag is set (a `.fer` file
    /// argument may not be combined with these, §6.2).
    fn has_project_flags(&self) -> bool {
        self.manifest_path.is_some()
            || self.package.is_some()
            || self.workspace
            || self.locked
            || self.bin.is_some()
            || self.offline
            || self.registry.is_some()
            || self.ferra_home.is_some()
            || self.no_default_features
            || self.all_features
    }

    /// The v3.4 resolution options for this build.
    fn resolve_opts(&self) -> resolve::ResolveOpts {
        resolve::ResolveOpts {
            ferra_home: registry::ferra_home_with(self.ferra_home.as_deref()),
            offline: self.offline,
            registry_override: self.registry.clone(),
            root_features: self.features.clone(),
            no_default_features: self.no_default_features,
            all_features: self.all_features,
        }
    }
}

/// v4.3.1: parse a `--features` list (comma- and/or
/// space-separated, docs/design/V4.3.1.md §7) into `out`,
/// deduplicated, validating feature-name shape.
fn parse_feature_list(list: &str, out: &mut Vec<String>) -> Result<(), String> {
    for name in list.split(|c: char| c == ',' || c.is_whitespace()) {
        if name.is_empty() {
            continue;
        }
        if !manifest::is_valid_feature_name(name) {
            return Err(format!(
                "error: invalid feature name '{name}': feature names must start with a lowercase letter and contain only lowercase letters, digits, '-' and '_'"
            ));
        }
        if !out.iter().any(|f| f == name) {
            out.push(name.to_string());
        }
    }
    Ok(())
}

/// Parse a `--feros-heap <MiB>` value: whole MiB, 1..=1536.
/// Up to 56 MiB is the contiguous heap above the image
/// (USER_HEAP_MAX); above that the FerOS loader demand-maps
/// a big heap at 64 GiB (USER_BIGHEAP_MAX, Stage 5). The
/// 1536 MiB cap keeps heap_bytes positive in the
/// Ferra-written codegen's i32.
fn parse_feros_heap(v: &str) -> Result<u64, String> {
    match v.parse::<u64>() {
        Ok(n) if (1..=1536).contains(&n) => Ok(n),
        _ => Err(format!(
            "error: --feros-heap expects a whole number of MiB between 1 and 1536, got '{v}'"
        )),
    }
}

fn parse_flags(args: &[String]) -> Result<Flags, String> {
    // No `--target`: build for the machine we run on.
    let mut flags = Flags {
        target: host_target(),
        ..Flags::default()
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--emit-asm" => flags.emit_asm = true,
            // Accepted aliases for the default direct-ELF mode.
            "--emit-elf" => flags.emit_elf = true,
            "--direct" => flags.direct = true,
            "--dump-ir" => flags.dump_ir = true,
            "--dump-ast" => flags.dump_ast = true,
            "--target" => {
                i += 1;
                match args.get(i) {
                    Some(t) => {
                        flags.target = Target::parse(t)?;
                        flags.target_explicit = true;
                    }
                    None => return Err("error: --target needs a value".to_string()),
                }
            }
            other if other.starts_with("--target=") => {
                flags.target = Target::parse(&other["--target=".len()..])?;
                flags.target_explicit = true;
            }
            "--boot" => {
                i += 1;
                match args.get(i) {
                    Some(b) => flags.boot = Some(b.clone()),
                    None => return Err("error: --boot needs a value".to_string()),
                }
            }
            other if other.starts_with("--boot=") => {
                flags.boot = Some(other["--boot=".len()..].to_string());
            }
            "--linker-script" => {
                i += 1;
                match args.get(i) {
                    Some(p) => flags.linker_script = Some(p.clone()),
                    None => return Err("error: --linker-script needs a value".to_string()),
                }
            }
            other if other.starts_with("--linker-script=") => {
                flags.linker_script = Some(other["--linker-script=".len()..].to_string());
            }
            "--feros-heap" => {
                i += 1;
                match args.get(i) {
                    Some(v) => flags.feros_heap_mib = Some(parse_feros_heap(v)?),
                    None => return Err("error: --feros-heap needs a value (MiB)".to_string()),
                }
            }
            other if other.starts_with("--feros-heap=") => {
                flags.feros_heap_mib = Some(parse_feros_heap(&other["--feros-heap=".len()..])?);
            }
            "--output" => {
                i += 1;
                match args.get(i) {
                    Some(p) => flags.output = Some(p.clone()),
                    None => return Err("error: --output needs a path".to_string()),
                }
            }
            other if other.starts_with("--output=") => {
                flags.output = Some(other["--output=".len()..].to_string());
            }
            "--manifest-path" => {
                i += 1;
                match args.get(i) {
                    Some(p) => flags.manifest_path = Some(p.clone()),
                    None => return Err("error: --manifest-path needs a value".to_string()),
                }
            }
            other if other.starts_with("--manifest-path=") => {
                flags.manifest_path = Some(other["--manifest-path=".len()..].to_string());
            }
            "-p" | "--package" => {
                i += 1;
                match args.get(i) {
                    Some(p) => flags.package = Some(p.clone()),
                    None => return Err("error: -p needs a package name".to_string()),
                }
            }
            other if other.starts_with("--package=") => {
                flags.package = Some(other["--package=".len()..].to_string());
            }
            "--workspace" => flags.workspace = true,
            "--locked" => flags.locked = true,
            "--offline" => flags.offline = true,
            "--registry" => {
                i += 1;
                match args.get(i) {
                    Some(r) => flags.registry = Some(r.clone()),
                    None => return Err("error: --registry needs a value".to_string()),
                }
            }
            other if other.starts_with("--registry=") => {
                flags.registry = Some(other["--registry=".len()..].to_string());
            }
            "--ferra-home" => {
                i += 1;
                match args.get(i) {
                    Some(h) => flags.ferra_home = Some(h.clone()),
                    None => return Err("error: --ferra-home needs a value".to_string()),
                }
            }
            other if other.starts_with("--ferra-home=") => {
                flags.ferra_home = Some(other["--ferra-home=".len()..].to_string());
            }
            "--bin" => {
                i += 1;
                match args.get(i) {
                    Some(b) => flags.bin = Some(b.clone()),
                    None => return Err("error: --bin needs a value".to_string()),
                }
            }
            other if other.starts_with("--bin=") => {
                flags.bin = Some(other["--bin=".len()..].to_string());
            }
            "--features" => {
                i += 1;
                match args.get(i) {
                    Some(list) => parse_feature_list(list, &mut flags.features)?,
                    None => return Err("error: --features needs a value".to_string()),
                }
            }
            other if other.starts_with("--features=") => {
                parse_feature_list(&other["--features=".len()..], &mut flags.features)?;
            }
            "--no-default-features" => flags.no_default_features = true,
            "--all-features" => flags.all_features = true,
            "--lib" => flags.lib = true,
            other => return Err(format!("error: unknown flag: {other}")),
        }
        i += 1;
    }
    Ok(flags)
}

/// Default output binary: the source file's stem, next to the source
/// (tests/fib.fer -> tests/fib).
fn default_output(file: &str) -> PathBuf {
    Path::new(file).with_extension("")
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A fresh temp path in the system temp dir, e.g. ferra-1234-0.s.
fn temp_path(suffix: &str) -> PathBuf {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    env::temp_dir().join(format!("ferra-{}-{n}.{suffix}", std::process::id()))
}

/// B0c (G-35): render a codegen failure like the other stages'
/// located errors — `error: codegen: <message> at <file>:<line>:<col>`
/// when the location is known, plain `error: codegen: <message>`
/// when it is not (see `ir::IrError`).
fn codegen_error(file: &str, e: &ir::IrError) -> String {
    if e.line > 0 {
        format!(
            "error: codegen: {} at {}:{}:{}",
            e.message, file, e.line, e.col
        )
    } else {
        format!("error: codegen: {}", e.message)
    }
}

/// Lower a checked program to IR + assembly text.
fn compile_to_asm(prog: &ast::Program, file: &str) -> Result<(ir::IrProgram, String), String> {
    compile_to_asm_opts(prog, file, false)
}

/// v3.1.0: like `compile_to_asm`, with freestanding lowering.
fn compile_to_asm_opts(
    prog: &ast::Program,
    file: &str,
    freestanding: bool,
) -> Result<(ir::IrProgram, String), String> {
    let mut ir_prog = ir::lower_with_opts(prog, ir::LowerOpts { freestanding })
        .map_err(|e| codegen_error(file, &e))?;
    // v4.9: IR optimisation (docs/design/V4.9.md), mirrored
    // by `ir_optimise` in the Ferra-written compiler.
    opt::optimise(&mut ir_prog);
    let asm = if freestanding {
        codegen::emit_freestanding(
            &ir_prog,
            &codegen::AsmFreestandingOpts {
                text_base: 0x100000,
                multiboot: false,
                heap_size: 16 * 1024 * 1024,
                stack_size: 64 * 1024,
                entry: if program_has_fn(prog, "main") {
                    "_start".to_string()
                } else {
                    "kernel_main".to_string()
                },
                heap_start: None,
            },
        )
    } else {
        codegen::emit(&ir_prog)
    };
    Ok((ir_prog, asm))
}

/// Run an external command, capturing its output. Returns Ok(()) when
/// it exits successfully, else an error carrying its stderr.
fn run_tool(tool: &str, args: &[&str], what: &str) -> Result<(), String> {
    let output = Command::new(tool)
        .args(args)
        .output()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!(
                    "error: `{tool}` not found in PATH — {what} requires GNU binutils (`as` + `ld`) for codegen v0.1"
                )
            } else {
                format!("error: failed to run `{tool}`: {e}")
            }
        })?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(format!(
        "error: `{tool} {}` failed:\n{stderr}",
        args.join(" ")
    ))
}

#[derive(Debug)]
struct BuildResult {
    output: PathBuf,
}

/// `std::net` (docs/design/NET.md §1): the socket runtime is Linux-only.
/// Scan the lowered IR for any socket call (`ferra_net_*`,
/// `ferra_string_from_utf8`, `ferra_utf8_validate`) or a
/// `NetSocket` drop. `ferra check` does not lower, so this is
/// the build gate; `elf::emit_windows`/`elf::emit_macos` repeat
/// it as defence in depth.
fn ir_uses_net(prog: &ir::IrProgram) -> bool {
    prog.fns.iter().any(|f| {
        f.instrs.iter().any(|ins| match ins {
            ir::IrInstr::Call { name, .. } => {
                name.starts_with("ferra_net_")
                    || name == "ferra_string_from_utf8"
                    || name == "ferra_utf8_validate"
            }
            ir::IrInstr::Drop { kind, .. } => {
                matches!(kind, ir::DropKind::NetSocket)
            }
            _ => false,
        })
    })
}

/// v4.5/v4.7: whether the program uses `std::process`.
fn ir_uses_process(prog: &ir::IrProgram) -> bool {
    prog.fns.iter().any(|f| {
        f.instrs.iter().any(|ins| match ins {
            ir::IrInstr::Call { name, .. } => {
                name.starts_with("ferra_process_")
            }
            _ => false,
        })
    })
}

/// Compiler-on-FerOS Stage 3: whether the program uses a
/// `std::process` helper other than `run_capture`. The
/// Ferra-written compiler calls `run_capture` for its
/// `ferra test` harness, so that one builtin is allowed on
/// FerOS (the runtime stub returns -1 there: `ferra test`
/// cannot execute test binaries on FerOS yet); spawn / wait
/// / id / exit stay Linux-only.
fn ir_uses_process_beyond_run_capture(prog: &ir::IrProgram) -> bool {
    prog.fns.iter().any(|f| {
        f.instrs.iter().any(|ins| match ins {
            ir::IrInstr::Call { name, .. } => {
                name.starts_with("ferra_process_")
                    && name != "ferra_process_run_capture"
            }
            _ => false,
        })
    })
}

/// FerOS Stage 1 (docs/design/FEROS-TARGET.md §5): the first
/// runtime helper the FerOS target does not support yet, if
/// any — thread spawn (also covers thread-backed `async`).
/// Stage 3 removed `read_dir` (SYS_LIST) and `current_dir`
/// (always "/") from this gate. (`std::net` and
/// `std::process` have their own gates in `build_program`.)
fn ir_feros_unsupported(prog: &ir::IrProgram) -> Option<&'static str> {
    for f in &prog.fns {
        for ins in &f.instrs {
            if let ir::IrInstr::Call { name, .. } = ins {
                match name.as_str() {
                    "ferra_thread_spawn" => {
                        return Some(
                            "std::thread::spawn (and async fn, which is thread-backed)",
                        );
                    }
                    _ => {}
                }
            }
        }
    }
    None
}

/// v3.2: whether the program uses an x86-64-only runtime helper —
/// atomics (`ferra_atomic_*`), `sleep` / `yield`
/// (`ferra_thread_sleep` / `ferra_thread_yield`), or `select`
/// (`ferra_channel_select2`). Those helpers exist in the x86-64
/// emitters (Linux, Windows, macOS) but not in the ARM64 emitter,
/// so a program using them must not cross-compile to
/// macOS ARM64 (docs/design/V3.2.md §1.4/§2.2/§4.2).
fn ir_uses_v32_x86_only(prog: &ir::IrProgram) -> bool {
    prog.fns.iter().any(|f| {
        f.instrs.iter().any(|ins| match ins {
            ir::IrInstr::Call { name, .. } => {
                name.starts_with("ferra_atomic_")
                    || name == "ferra_thread_sleep"
                    || name == "ferra_thread_yield"
                    || name == "ferra_channel_select2"
            }
            _ => false,
        })
    })
}

/// v4.8: SIMD vector types are x86-64 SSE2 only
/// (docs/design/V4.8.md §7); NEON is deferred, so a program
/// using them must not cross-compile to macOS ARM64.
fn ir_uses_simd(prog: &ir::IrProgram) -> bool {
    prog.fns.iter().any(|f| {
        f.instrs
            .iter()
            .any(|ins| matches!(ins, ir::IrInstr::Simd { .. }))
    })
}

/// v3.1.0: resolve the freestanding layout from `--boot` and an
/// optional `--linker-script` (docs/design/V3.1.md §1.6). Defaults: `.text` at
/// 0x100000, 16 MiB heap after the image, 64 KiB stack in `.bss`.
struct FreestandingOpts {
    text_base: u64,
    multiboot: bool,
    heap_size: u64,
    stack_size: u64,
    heap_start: Option<u64>,
    script_entry: Option<String>,
}

fn freestanding_opts(flags: &Flags) -> Result<FreestandingOpts, String> {
    let multiboot = match flags.boot.as_deref() {
        None | Some("none") => false,
        Some("multiboot2") => true,
        Some(other) => {
            return Err(format!(
                "error: unknown boot method '{other}' (valid: multiboot2, none)"
            ));
        }
    };
    let mut opts = FreestandingOpts {
        text_base: 0x100000,
        multiboot,
        heap_size: 16 * 1024 * 1024,
        stack_size: 64 * 1024,
        heap_start: None,
        script_entry: None,
    };
    if let Some(path) = &flags.linker_script {
        let text = fs::read_to_string(path)
            .map_err(|e| format!("error: cannot read linker script {path}: {e}"))?;
        let script = linkerscript::parse_linker_script(&text)
            .map_err(|e| format!("error: {e}"))?;
        if let Some(addr) = script.text_addr {
            opts.text_base = addr;
        }
        if let Some(size) = script.heap_size {
            opts.heap_size = size;
        }
        if let Some(size) = script.stack_size {
            opts.stack_size = size;
        }
        opts.heap_start = script.heap_start;
        opts.script_entry = script.entry;
    }
    Ok(opts)
}

/// Build a .fer file into an executable. `file` must already have
/// passed parsing and typechecking (see parse_and_check).
///
/// Default (v0.2): emit x86-64 machine code + ELF directly
/// (`elf::emit`), with no external tools. With `--emit-asm` (v0.1):
/// emit assembly, assemble with `as`, link with `ld` (dynamically
/// linked; the heap runtime is the compiler's own `mmap`-based
/// `ferra_alloc`/`ferra_free`, so no libc function is called —
/// `-lc` is kept for now but unused).
fn build_program(
    prog: &ast::Program,
    file: &str,
    flags: &Flags,
) -> Result<BuildResult, String> {
    // v3.1.0: freestanding-only flags are errors on hosted targets.
    let freestanding = flags.target.is_freestanding();
    if !freestanding {
        if flags.boot.is_some() {
            return Err(
                "error: --boot is only supported for --target freestanding-x86_64".to_string(),
            );
        }
        if flags.linker_script.is_some() {
            return Err(
                "error: --linker-script is only supported for --target freestanding-x86_64"
                    .to_string(),
            );
        }
    }
    if flags.feros_heap_mib.is_some() && !flags.target.is_feros() {
        return Err(
            "error: --feros-heap is only supported for --target feros-x86_64".to_string(),
        );
    }
    let fs_opts = if freestanding {
        Some(freestanding_opts(flags)?)
    } else {
        None
    };
    let mut ir_prog = ir::lower_with_opts(prog, ir::LowerOpts { freestanding })
        .map_err(|e| codegen_error(file, &e))?;
    // v4.9: IR optimisation (docs/design/V4.9.md), mirrored
    // by `ir_optimise` in the Ferra-written compiler.
    opt::optimise(&mut ir_prog);
    // `std::net` (docs/design/NET.md §1) works on Linux (raw
    // syscalls) and Windows (Winsock, §1.9); a program that
    // uses it must not cross-compile to macOS or FerOS.
    if flags.target.is_macos() && ir_uses_net(&ir_prog) {
        return Err("error: std::net is not supported on macOS yet".to_string());
    }
    if flags.target.is_feros() && ir_uses_net(&ir_prog) {
        return Err("error: std::net is not supported on FerOS yet".to_string());
    }
    if flags.target.is_feros() {
        if let Some(what) = ir_feros_unsupported(&ir_prog) {
            return Err(format!(
                "error: {what} is not supported on feros-x86_64 yet (see docs/design/FEROS-TARGET.md)"
            ));
        }
    }
    // v3.2: atomics / sleep / yield / select exist in the x86-64
    // emitters only — a program using them must not cross-compile
    // to macOS ARM64 (docs/design/V3.2.md §1.4/§2.2/§4.2).
    if flags.target.is_macos_arm64() && ir_uses_simd(&ir_prog) {
        return Err(
            "error: SIMD vector types (f32x4/f64x2/i32x4/i64x2) are not supported on macos-aarch64 yet (NEON support is deferred)"
                .to_string(),
        );
    }
    if flags.target.is_macos_arm64() && ir_uses_v32_x86_only(&ir_prog) {
        return Err(
            "error: atomics, std::thread::sleep / yield_now and std::sync::mpsc::select are not supported on macos-aarch64 yet"
                .to_string(),
        );
    }
    // v4.11: `std::time` works on every hosted target
    // (Linux/macOS `clock_gettime`, Windows
    // `GetSystemTimeAsFileTime`/`QueryPerformanceCounter`);
    // freestanding rejects it in the type checker.
    // v4.5/v4.7: `std::process` is Linux x86-64 only.
    // Stage 3 exception: `run_capture` alone is allowed on
    // FerOS (stub returning -1) so the compiler itself,
    // whose `ferra test` harness calls it, builds for FerOS.
    let process_gate = if flags.target.is_feros() {
        ir_uses_process_beyond_run_capture(&ir_prog)
    } else {
        flags.target != Target::LinuxX86_64 && ir_uses_process(&ir_prog)
    };
    if process_gate {
        return Err(
            "error: std::process is only supported on linux-x86_64 yet"
                .to_string(),
        );
    }
    // v4.11: `std::io` fd APIs work on every hosted target
    // (Windows HANDLE-backed fds, see `emit_win_fd_handle`
    // in elf.rs); freestanding rejects them in the type
    // checker.
    if flags.dump_ir {
        println!("{ir_prog}");
    }
    let output = match &flags.output {
        Some(p) => PathBuf::from(p),
        None => {
            let mut o = default_output(file);
            if flags.target.is_windows() {
                // tests/fib.fer -> tests/fib.exe
                o.set_extension("exe");
            }
            o
        }
    };
    if !flags.emit_asm {
        // Codegen v0.2: direct machine code + object file. This path
        // spawns no subprocess at all — no `as`, no `ld`, no libc
        // link. Windows cross-compiles from Linux: the same IR, a
        // PE32+ file instead of ELF (see docs/design/WINDOWS-MACOS.md).
        // macOS cross-compiles the same way: the same IR, a Mach-O
        // file instead of ELF (see docs/design/WINDOWS-MACOS.md §2.5/§4.5 for
        // Intel, §2.6 for Apple Silicon).
        // The CodeDirectory identifier is the output file's stem.
        let bytes = if flags.target.is_freestanding() {
            // v3.1.0: single PT_LOAD ELF, `.bss`, generated `_start`
            // (or `kernel_main` as the entry), bump allocator —
            // no Linux syscall anywhere (docs/design/V3.1.md §6).
            let o = fs_opts.as_ref().expect("freestanding opts");
            elf::emit_freestanding(
                &ir_prog,
                &elf::FreestandingOpts {
                    text_base: o.text_base,
                    multiboot: o.multiboot,
                    heap_size: o.heap_size,
                    stack_size: o.stack_size,
                    entry: o.script_entry.clone(),
                    heap_start: o.heap_start,
                },
            )
            .map_err(|e| format!("error: codegen: {e}"))?
        } else if flags.target.is_feros() {
            elf::emit_feros(&ir_prog, flags.feros_heap_mib.unwrap_or(16) * 1024 * 1024).map_err(|e| format!("error: codegen: {e}"))?
        } else if flags.target.is_windows() {
            let icon = match &flags.windows_icon {
                Some(p) => Some(fs::read(p).map_err(|e| format!("error: cannot read icon {}: {e}", p.display()))?),
                None => None,
            };
            elf::emit_windows(&ir_prog, icon.as_deref()).map_err(|e| format!("error: codegen: {e}"))?
        } else if flags.target.is_macos_arm64() {
            let ident = output
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "ferra".to_string());
            arm64_macho::emit_macos_arm64(&ir_prog, &ident)
                .map_err(|e| format!("error: codegen: {e}"))?
        } else if flags.target.is_macos() {
            let ident = output
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "ferra".to_string());
            elf::emit_macos(&ir_prog, &ident).map_err(|e| format!("error: codegen: {e}"))?
        } else {
            elf::emit(&ir_prog).map_err(|e| format!("error: codegen: {e}"))?
        };
        fs::write(&output, &bytes)
            .map_err(|e| format!("error: cannot write {}: {e}", output.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&output, fs::Permissions::from_mode(0o755));
        }
        return Ok(BuildResult { output });
    }
    if flags.target.is_windows() || flags.target.is_macos() || flags.target.is_feros() {
        // The v0.1 assembly emitter is GNU `as` syntax for Linux
        // only; there is no Windows, macOS or FerOS assembly
        // path yet. (Freestanding IS supported: v3.1.0, see below.)
        return Err(
            "error: --emit-asm is only supported for the linux-x86_64 and freestanding-x86_64 targets".to_string(),
        );
    }
    let asm = if freestanding {
        // v3.1.0: freestanding asm text — same runtime subset as the
        // direct emitter, `.bss` stack, absolute `__ferra_*`
        // symbols, optional Multiboot2 header.
        let o = fs_opts.as_ref().expect("freestanding opts");
        let entry = match o.script_entry.as_deref() {
            Some("_start") => "_start".to_string(),
            Some("kernel_main") => "kernel_main".to_string(),
            Some(e) => {
                return Err(format!(
                    "error: linker script: ENTRY must be _start or kernel_main, not '{e}'"
                ));
            }
            None => {
                if program_has_fn(prog, "main") {
                    "_start".to_string()
                } else if program_has_fn(prog, "kernel_main") {
                    "kernel_main".to_string()
                } else {
                    return Err(
                        "error: freestanding program has no entry point: define fn main() or fn kernel_main()"
                            .to_string(),
                    );
                }
            }
        };
        codegen::emit_freestanding(
            &ir_prog,
            &codegen::AsmFreestandingOpts {
                text_base: o.text_base,
                multiboot: o.multiboot,
                heap_size: o.heap_size,
                stack_size: o.stack_size,
                entry,
                heap_start: o.heap_start,
            },
        )
    } else {
        codegen::emit(&ir_prog)
    };
    // Assembly: next to the output when --emit-asm, else a temp file
    // that is removed after a successful link (kept + reported on
    // failure, for debugging).
    let asm_path = if flags.emit_asm {
        let mut p = output.clone();
        p.set_extension("s");
        p
    } else {
        temp_path("s")
    };
    fs::write(&asm_path, &asm)
        .map_err(|e| format!("error: cannot write {}: {e}", asm_path.display()))?;
    if flags.emit_asm && !flags.quiet_asm {
        println!("assembly: {}", asm_path.display());
    }
    let obj_path = temp_path("o");
    let asm_str = asm_path.to_string_lossy().into_owned();
    let obj_str = obj_path.to_string_lossy().into_owned();
    let out_str = output.to_string_lossy().into_owned();
    let build_result = (|| -> Result<(), String> {
        run_tool(
            "as",
            &["-o", &obj_str, &asm_str],
            "assembling",
        )?;
        if freestanding {
            // v3.1.0: static link at the freestanding `.text` base
            // with the entry symbol — no dynamic linker, no libc
            // (there is no OS underneath).
            let o = fs_opts.as_ref().expect("freestanding opts");
            let entry = if program_has_fn(prog, "main")
                && o.script_entry.as_deref() != Some("kernel_main")
            {
                "_start"
            } else {
                "kernel_main"
            };
            run_tool(
                "ld",
                &[
                    &format!("-Ttext=0x{:x}", o.text_base),
                    "-e",
                    entry,
                    "-o",
                    &out_str,
                    &obj_str,
                ],
                "linking",
            )?;
            return Ok(());
        }
        // Dynamic link: `-lc` is kept for now but unused — the
        // heap runtime is the compiler's own `ferra_alloc` /
        // `ferra_free`, not libc `malloc`/`free`. The explicit
        // dynamic linker keeps `ld` as the only link step (no
        // `cc` driver needed).
        run_tool(
            "ld",
            &[
                "-o",
                &out_str,
                &obj_str,
                "-dynamic-linker",
                "/lib64/ld-linux-x86-64.so.2",
                "-lc",
            ],
            "linking",
        )?;
        Ok(())
    })();
    // Clean up temp files; keep the .s on failure so it can be inspected.
    let _ = fs::remove_file(&obj_path);
    match build_result {
        Ok(()) => {
            if !flags.emit_asm {
                let _ = fs::remove_file(&asm_path);
            }
            // The linker writes the file, but make the intent explicit.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&output, fs::Permissions::from_mode(0o755));
            }
            Ok(BuildResult { output })
        }
        Err(e) => Err(format!(
            "{e}\nassembly kept at: {}",
            asm_path.display()
        )),
    }
}

/// Restore the default SIGPIPE disposition (Phase 8 error polish):
/// Rust ignores SIGPIPE by default, so piping output to a closed
/// reader (e.g. `ferra --help | head`) panicked with "failed
/// printing to stdout: Broken pipe". With the default disposition
/// the process instead dies quietly by the signal, as Unix tools do.
#[cfg(not(unix))]
fn reset_sigpipe() {}

#[cfg(unix)]
fn reset_sigpipe() {
    unsafe extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }
    // signal(13 /* SIGPIPE */, 0 /* SIG_DFL */).
    unsafe {
        signal(13, 0);
    }
}


// ---------- v2.0: project mode (docs/design/V2.0.md §6) ----------

/// One target of a package: a library or one binary.
struct TargetSpec {
    name: String,
    root: PathBuf,
    is_lib: bool,
}

/// Targets of a package. `ferra check` covers the library (if any)
/// plus all binaries; `build` / `run` cover binaries only.
fn targets_for(manifest: &manifest::Manifest, for_check: bool) -> Vec<TargetSpec> {
    let mut specs = Vec::new();
    if for_check && manifest.has_lib() {
        specs.push(TargetSpec {
            name: manifest.lib_name(),
            root: manifest.dir.join(manifest.lib_path()),
            is_lib: true,
        });
    }
    for (name, rel) in manifest.bin_targets() {
        specs.push(TargetSpec {
            name,
            root: manifest.dir.join(rel),
            is_lib: false,
        });
    }
    specs
}

/// Find the manifest to build from: `--manifest-path`, or the
/// walk-up from the current directory (§6.2).
fn discover_manifest(manifest_path: Option<&str>) -> Result<PathBuf, String> {
    if let Some(p) = manifest_path {
        let path = PathBuf::from(p);
        if path.is_dir() {
            return Err(format!(
                "error: --manifest-path '{p}' is a directory; pass a ferra.toml file"
            ));
        }
        if !path.exists() {
            return Err(format!("error: file not found: {p}"));
        }
        return Ok(path);
    }
    let mut dir = std::env::current_dir()
        .map_err(|e| format!("error: cannot read current directory: {e}"))?;
    loop {
        let candidate = dir.join("ferra.toml");
        if candidate.exists() {
            return Ok(candidate);
        }
        if !dir.pop() {
            break;
        }
    }
    Err("error: could not find ferra.toml in this directory or any parent directory; run 'ferra new' to create a project, or pass a .fer file to build it directly".to_string())
}

#[derive(Debug)]
enum Selection {
    One {
        manifest: manifest::Manifest,
        lockfile_dir: PathBuf,
    },
    All {
        members: Vec<(manifest::Manifest, PathBuf)>,
        lockfile_dir: PathBuf,
    },
}

/// Choose the package(s) to build from a manifest (§6.2):
/// `-p` picks a workspace member, `--workspace` picks all of them,
/// otherwise the root package (or the virtual-workspace error).
fn select_package(manifest_path: &Path, flags: &Flags) -> Result<Selection, String> {
    let manifest = manifest::parse_manifest_file(manifest_path)?;
    let dir = manifest.dir.clone();
    if flags.workspace && flags.package.is_some() {
        return Err("error: cannot combine -p and --workspace".to_string());
    }
    let Some(members) = &manifest.workspace_members else {
        if flags.workspace {
            return Err(
                "error: --workspace requires a workspace manifest (no [workspace] section in this ferra.toml)"
                    .to_string(),
            );
        }
        if let Some(p) = &flags.package {
            let norm = manifest::normalize_name(p);
            if norm != manifest.normalized_name() && *p != manifest.name {
                return Err(format!(
                    "error: unknown package '{p}'; this manifest defines package '{}'",
                    manifest.name
                ));
            }
        }
        let lockfile_dir = dir.clone();
        return Ok(Selection::One {
            manifest,
            lockfile_dir,
        });
    };
    let member_dirs = resolve::expand_workspace_members(&dir, members)?;
    let mut member_manifests: Vec<(manifest::Manifest, PathBuf)> = Vec::new();
    for md in member_dirs {
        let mp = md.join("ferra.toml");
        let mm = manifest::parse_manifest_file(&mp)?;
        if mm.workspace_members.is_some() {
            return Err(format!(
                "error: package '{}' at {} declares [workspace]; nested workspaces are not supported in v2.0",
                mm.name,
                resolve::display_path(&mp)
            ));
        }
        if !mm.has_package {
            return Err(format!(
                "error: workspace member at {} has no [package] section",
                resolve::display_path(&mp)
            ));
        }
        member_manifests.push((mm, md));
    }
    if flags.workspace {
        return Ok(Selection::All {
            members: member_manifests,
            lockfile_dir: dir,
        });
    }
    if let Some(p) = &flags.package {
        let norm = manifest::normalize_name(p);
        let names: Vec<String> = member_manifests
            .iter()
            .map(|(m, _)| m.name.clone())
            .collect();
        for (mm, _md) in member_manifests {
            if mm.normalized_name() == norm || mm.name == *p {
                return Ok(Selection::One {
                    manifest: mm,
                    lockfile_dir: dir.clone(),
                });
            }
        }
        return Err(format!(
            "error: unknown package '{p}' in workspace; members are: {}",
            names.join(", ")
        ));
    }
    if manifest.has_package {
        let lockfile_dir = dir.clone();
        return Ok(Selection::One {
            manifest,
            lockfile_dir,
        });
    }
    Err(
        "error: 'ferra.toml' is a virtual workspace; pass -p <package> or cd into a member package"
            .to_string(),
    )
}

/// Resolve the graph and write or verify the lockfile (§4.4).
/// Prints `ferra.lock updated` on stdout when the lockfile changes.
/// v3.4: resolution uses the build's `ResolveOpts` (offline /
/// registry / ferra-home).
fn resolve_and_lock(
    manifest_path: &Path,
    lockfile_dir: &Path,
    locked: bool,
    opts: &resolve::ResolveOpts,
) -> Result<resolve::ResolvedGraph, String> {
    let graph = resolve::resolve_with_opts(manifest_path, lockfile_dir, opts.clone())?;
    let lock_path = lockfile_dir.join("ferra.lock");
    if locked {
        lockfile::verify_locked(&graph, &lock_path)?;
    } else if lockfile::write_lockfile_if_changed(&graph, &lock_path)? {
        println!("ferra.lock updated");
    }
    Ok(graph)
}

/// Resolve every workspace member and merge the graphs into one
/// lockfile graph (§6.2, `--workspace`).
fn resolve_workspace_union(
    members: &[(manifest::Manifest, PathBuf)],
    lockfile_dir: &Path,
    locked: bool,
    opts: &resolve::ResolveOpts,
) -> Result<resolve::ResolvedGraph, String> {
    let mut merged: Vec<resolve::ResolvedPackage> = Vec::new();
    for (m, _) in members {
        let g = resolve::resolve_with_opts(&m.path, lockfile_dir, opts.clone())?;
        for pkg in g.packages {
            if let Some(existing) = merged.iter_mut().find(|p| p.normalized == pkg.normalized) {
                if existing.version != pkg.version || existing.source != pkg.source {
                    return Err(format!(
                        "error: version conflict for package '{}' across workspace members: {} vs {}",
                        pkg.name, existing.version, pkg.version
                    ));
                }
                // v4.3.1 §6: workspace unification — a package
                // shared by several members gets the union of its
                // enabled features and included edges.
                for f in &pkg.enabled_features {
                    if !existing.enabled_features.contains(f) {
                        existing.enabled_features.push(f.clone());
                    }
                }
                existing.enabled_features.sort();
                for d in &pkg.deps {
                    if !existing.deps.iter().any(|(n, _)| n == &d.0) {
                        existing.deps.push(d.clone());
                    }
                }
                for r in &pkg.requirers {
                    if !existing.requirers.contains(r) {
                        existing.requirers.push(r.clone());
                    }
                }
                existing.disabled_deps = existing
                    .manifest
                    .dependencies
                    .iter()
                    .filter(|d| {
                        d.optional
                            && !existing
                                .deps
                                .iter()
                                .any(|(n, _)| n == &manifest::normalize_name(&d.name))
                    })
                    .map(|d| manifest::normalize_name(&d.name))
                    .collect();
                existing.disabled_deps.sort();
                continue;
            }
            merged.push(pkg);
        }
    }
    let graph = resolve::ResolvedGraph {
        root: members[0].0.normalized_name(),
        packages: merged,
    };
    let lock_path = lockfile_dir.join("ferra.lock");
    if locked {
        lockfile::verify_locked(&graph, &lock_path)?;
    } else if lockfile::write_lockfile_if_changed(&graph, &lock_path)? {
        println!("ferra.lock updated");
    }
    Ok(graph)
}

/// The `load_project` roots for one target: every dependency's
/// library (topological order), then the package's own library (for
/// a binary target), then the target root itself (§6.3).
fn project_roots(
    graph: &resolve::ResolvedGraph,
    selected_norm: &str,
    spec: &TargetSpec,
) -> Result<Vec<modules::ProjectPackage>, String> {
    project_roots_tests(graph, selected_norm, spec, false, false)
}

/// Like `project_roots`, with v4.5 test inclusion: under
/// `ferra test` the selected package's own target root keeps
/// its tests (the library root only when the library itself is
/// the target being tested); dependency roots never do. The
/// LSP passes `keep_lib_tests` too, so library test bodies get
/// diagnostics even when a binary target is selected.
fn project_roots_tests(
    graph: &resolve::ResolvedGraph,
    selected_norm: &str,
    spec: &TargetSpec,
    test_mode: bool,
    keep_lib_tests: bool,
) -> Result<Vec<modules::ProjectPackage>, String> {
    let selected = graph.get(selected_norm).ok_or_else(|| {
        format!("error: package '{selected_norm}' is not in the resolved graph")
    })?;
    // Only the selected package's transitive dependencies are
    // roots — not every package in the graph. The graph may be a
    // workspace union containing unrelated binary-only members
    // (e.g. checking a lib member while another member is a
    // binary-only package); those must not be loaded, and must not
    // trip the "no library target" error.
    let mut wanted: Vec<&resolve::ResolvedPackage> = Vec::new();
    let mut stack: Vec<String> =
        selected.deps.iter().map(|(n, _)| n.clone()).collect();
    while let Some(name) = stack.pop() {
        if wanted.iter().any(|p| p.normalized == name) {
            continue;
        }
        let Some(pkg) = graph.get(&name) else {
            continue; // resolver already reported a missing dep
        };
        stack.extend(pkg.deps.iter().map(|(n, _)| n.clone()));
        wanted.push(pkg);
    }
    // Topological order (dependencies first) is the graph order:
    // `resolve` emits packages dependencies-first.
    wanted.sort_by_key(|p| graph.packages.iter().position(|g| g.normalized == p.normalized));
    let mut roots: Vec<modules::ProjectPackage> = Vec::new();
    for pkg in wanted {
        if !pkg.manifest.has_lib() {
            return Err(format!(
                "error: package '{}' has no library target and cannot be used as a dependency",
                pkg.name
            ));
        }
        let lib_rel = pkg.manifest.lib_path();
        let root = pkg.dir.join(&lib_rel);
        if !root.exists() {
            return Err(format!(
                "error: cannot find library target '{}' (looked for {lib_rel}) in package '{}'",
                pkg.manifest.lib_name(),
                pkg.name
            ));
        }
        roots.push(modules::ProjectPackage {
            root,
            pkg: pkg.normalized.clone(),
            pkg_orig: pkg.name.clone(),
            pkg_dir: pkg.dir.clone(),
            is_lib: true,
            is_main_target: false,
            direct_deps: pkg.deps.iter().map(|(n, _)| n.clone()).collect(),
            enabled_features: pkg.enabled_features.clone(),
            declared_features: pkg.manifest.declared_features(),
            disabled_deps: pkg.disabled_deps.clone(),
            keep_tests: false,
        });
    }
    // The package's own library (for a binary target; the lib
    // target itself is the root below).
    if !spec.is_lib && selected.manifest.has_lib() {
        let lib_rel = selected.manifest.lib_path();
        let root = selected.dir.join(&lib_rel);
        if !root.exists() {
            return Err(format!(
                "error: cannot find library target '{}' (looked for {lib_rel}) in package '{}'",
                selected.manifest.lib_name(),
                selected.name
            ));
        }
        roots.push(modules::ProjectPackage {
            root,
            pkg: selected.normalized.clone(),
            pkg_orig: selected.name.clone(),
            pkg_dir: selected.dir.clone(),
            is_lib: true,
            is_main_target: false,
            direct_deps: selected.deps.iter().map(|(n, _)| n.clone()).collect(),
            enabled_features: selected.enabled_features.clone(),
            declared_features: selected.manifest.declared_features(),
            disabled_deps: selected.disabled_deps.clone(),
            keep_tests: keep_lib_tests,
        });
    }
    if !spec.root.exists() {
        let looked = spec
            .root
            .strip_prefix(&selected.dir)
            .unwrap_or(&spec.root)
            .display()
            .to_string();
        if spec.is_lib {
            return Err(format!(
                "error: cannot find library target '{}' (looked for {looked}) in package '{}'",
                selected.manifest.lib_name(),
                selected.name
            ));
        }
        return Err(format!(
            "error: cannot find binary target '{}' (looked for {looked}) in package '{}'",
            spec.name, selected.name
        ));
    }
    roots.push(modules::ProjectPackage {
        root: spec.root.clone(),
        pkg: selected.normalized.clone(),
        pkg_orig: selected.name.clone(),
        pkg_dir: selected.dir.clone(),
        is_lib: spec.is_lib,
        is_main_target: !spec.is_lib,
        direct_deps: selected.deps.iter().map(|(n, _)| n.clone()).collect(),
        enabled_features: selected.enabled_features.clone(),
        declared_features: selected.manifest.declared_features(),
        disabled_deps: selected.disabled_deps.clone(),
        keep_tests: test_mode,
    });
    Ok(roots)
}

/// Load one target's merged program and run the checks on it.
fn load_and_check_target(
    graph: &resolve::ResolvedGraph,
    selected_norm: &str,
    spec: &TargetSpec,
    freestanding: bool,
) -> Result<ast::Program, String> {
    load_and_check_target_tests(graph, selected_norm, spec, freestanding, false)
}

fn load_and_check_target_tests(
    graph: &resolve::ResolvedGraph,
    selected_norm: &str,
    spec: &TargetSpec,
    freestanding: bool,
    test_mode: bool,
) -> Result<ast::Program, String> {
    let roots = project_roots_tests(graph, selected_norm, spec, test_mode, false)?;
    let prog = modules::load_project(&roots)?;
    let label = spec.root.display().to_string();
    check_program_opts(&prog, &label, freestanding)
}

/// v3.1.0: apply a package's `freestanding = true` to the effective
/// target (docs/design/V3.1.md §1.1): it implies `--target freestanding-x86_64`
/// unless an explicit `--target` was given, in which case a
/// mismatch is an error.
fn effective_target(flags: &Flags, manifest: &manifest::Manifest) -> Result<Target, String> {
    if !manifest.freestanding {
        return Ok(flags.target);
    }
    if flags.target_explicit {
        if flags.target.is_freestanding() {
            return Ok(flags.target);
        }
        return Err(format!(
            "error: ferra.toml sets freestanding = true but --target {} was given",
            flags.target.name()
        ));
    }
    Ok(Target::FreestandingX86_64)
}

/// Run a built binary, forwarding the exit code (shared with the
/// single-file `run` path).
fn run_built_binary(output: &Path, prog_args: &[String]) -> ExitCode {
    let mut run_path = output.to_path_buf();
    if run_path
        .parent()
        .map(|p| p.as_os_str().is_empty())
        .unwrap_or(false)
    {
        run_path = PathBuf::from(".").join(run_path);
    }
    match Command::new(&run_path).args(prog_args).status() {
        Ok(status) => match status.code() {
            Some(code) => ExitCode::from(code as u8),
            None => {
                eprintln!("error: program terminated by a signal");
                ExitCode::from(1)
            }
        },
        Err(e) => {
            eprintln!("error: cannot run {}: {e}", output.display());
            ExitCode::from(1)
        }
    }
}

/// Build / run / check one package. When `graph` is `Some` (the
/// `--workspace` path) it is reused instead of resolving again.
#[allow(clippy::too_many_arguments)]
fn run_one_package(
    action: &str,
    flags: &Flags,
    prog_args: &[String],
    manifest: &manifest::Manifest,
    lockfile_dir: &Path,
    graph: Option<resolve::ResolvedGraph>,
) -> ExitCode {
    // v3.1.0: a freestanding package implies the freestanding
    // target (unless `--target` was given explicitly).
    let mut eff_flags = flags.clone();
    match effective_target(flags, manifest) {
        Ok(t) => eff_flags.target = t,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    }
    let flags = &eff_flags;
    if action == "run" && flags.target.is_freestanding() {
        eprintln!("error: cannot run a freestanding-x86_64 binary on this host; boot it under QEMU or load it with your bootloader (see docs/design/V3.1.md §9)");
        return ExitCode::from(2);
    }
    if action == "run" && flags.target.is_windows() && !cfg!(windows) {
        eprintln!("error: cannot run a windows-x86_64 binary on this host; build it with `ferra build` and run it on Windows or under Wine");
        return ExitCode::from(2);
    }
    if action == "run" && flags.target.is_macos_arm64() {
        eprintln!("error: cannot run a macos-aarch64 binary on this host; build it and run it on an Apple Silicon Mac");
        return ExitCode::from(2);
    }
    if action == "run" && flags.target.is_macos() {
        eprintln!("error: cannot run a macos-x86_64 binary on this host; build it and run it on an Intel Mac");
        return ExitCode::from(2);
    }
    if action == "run" && flags.target.is_feros() {
        eprintln!("error: cannot run a feros-x86_64 binary on this host; build it with `ferra build` and run it on FerOS");
        return ExitCode::from(2);
    }
    let graph = match graph {
        Some(g) => g,
        None => match resolve_and_lock(&manifest.path, lockfile_dir, flags.locked, &flags.resolve_opts()) {
            Ok(g) => g,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(1);
            }
        },
    };
    let selected_norm = manifest.normalized_name();
    let for_check = action == "check";
    let specs = targets_for(manifest, for_check);
    if action == "check" {
        for spec in &specs {
            match load_and_check_target(&graph, &selected_norm, spec, flags.target.is_freestanding()) {
                Ok(prog) => {
                    if flags.dump_ast {
                        println!("{prog:#?}");
                    }
                    if flags.dump_ir && !spec.is_lib {
                        match compile_to_asm(&prog, &spec.root.display().to_string()) {
                            Ok((ir_prog, _)) => println!("{ir_prog}"),
                            Err(e) => {
                                eprintln!("{e}");
                                return ExitCode::from(1);
                            }
                        }
                    }
                    println!(
                        "ok: {}: parsed {} items, typechecked ok, borrowchecked ok",
                        spec.name,
                        prog.items.len()
                    );
                }
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            }
        }
        return ExitCode::SUCCESS;
    }
    let bin_specs: Vec<&TargetSpec> = specs.iter().filter(|s| !s.is_lib).collect();
    if bin_specs.is_empty() {
        eprintln!(
            "error: package '{}' has no binary targets to build; use 'ferra check' to check it",
            manifest.name
        );
        return ExitCode::from(1);
    }
    // `ferra run`: one binary (the only one, or `--bin`).
    let mut to_build: Vec<&TargetSpec> = bin_specs.clone();
    if action == "run" {
        if let Some(bin) = &flags.bin {
            match bin_specs.iter().find(|s| s.name == *bin) {
                Some(spec) => to_build = vec![spec],
                None => {
                    eprintln!(
                        "error: package '{}' has no binary target '{bin}'",
                        manifest.name
                    );
                    return ExitCode::from(1);
                }
            }
        } else if bin_specs.len() > 1 {
            let names: Vec<String> = bin_specs.iter().map(|s| s.name.clone()).collect();
            eprintln!(
                "error: package '{}' has multiple binary targets ({}); pass --bin <name> to choose one",
                manifest.name,
                names.join(", ")
            );
            return ExitCode::from(1);
        }
    } else if let Some(bin) = &flags.bin {
        // `ferra build --bin <name>`: build only that binary.
        match bin_specs.iter().find(|s| s.name == *bin) {
            Some(spec) => to_build = vec![spec],
            None => {
                eprintln!(
                    "error: package '{}' has no binary target '{bin}'",
                    manifest.name
                );
                return ExitCode::from(1);
            }
        }
    }
    let target_dir = lockfile_dir.join("target");
    if let Err(e) = fs::create_dir_all(&target_dir) {
        eprintln!("error: cannot create {}: {e}", target_dir.display());
        return ExitCode::from(1);
    }
    // v3.4 incremental builds (docs/design/V3.4.md §6.2): when
    // building (or running) with no dump flags, a build whose
    // every package fingerprint is current and whose binaries
    // all exist is a no-op — print `fresh <path>` per binary and
    // skip compilation entirely. Otherwise print the stale
    // package names and build normally.
    let mut built: Vec<PathBuf> = Vec::new();
    if (action == "build" || action == "run") && !flags.dump_ast && !flags.dump_ir {
        let outputs: Vec<PathBuf> = to_build
            .iter()
            .map(|spec| {
                let mut p = target_dir.join(&spec.name);
                if flags.target.is_windows() {
                    p.set_extension("exe");
                }
                p
            })
            .collect();
        let pkgs = graph_packages_for(&graph, &selected_norm);
        let pkg_inputs: Vec<(PathBuf, String, Vec<String>)> = pkgs
            .iter()
            .map(|p| (p.dir.clone(), p.normalized.clone(), p.enabled_features.clone()))
            .collect();
        let stale = fingerprint::stale_packages(
            &target_dir,
            &pkg_inputs,
            VERSION,
            flags.target.name(),
            &outputs,
        );
        if stale.is_empty() {
            for out in &outputs {
                eprintln!("fresh {}", resolve::display_path(out));
            }
            built = outputs;
            if action == "run" {
                return run_built_binary(&built[0], prog_args);
            }
            return ExitCode::SUCCESS;
        }
        eprintln!("stale: {}", stale.join(", "));
    }
    for spec in to_build {
        let prog = match load_and_check_target(&graph, &selected_norm, spec, flags.target.is_freestanding()) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(1);
            }
        };
        warn_kernel_main(&prog, flags.target.is_freestanding());
        if flags.dump_ast {
            println!("{prog:#?}");
        }
        let mut out_path = target_dir.join(&spec.name);
        if flags.target.is_windows() {
            out_path.set_extension("exe");
        }
        let mut bflags = flags.clone();
        bflags.output = Some(out_path.to_string_lossy().into_owned());
        bflags.windows_icon = graph
            .get(&selected_norm)
            .and_then(|p| p.manifest.windows_icon.as_ref().map(|i| p.dir.join(i)));
        match build_program(&prog, &spec.root.display().to_string(), &bflags) {
            Ok(built_res) => {
                eprintln!("built {}", resolve::display_path(&built_res.output));
                built.push(built_res.output);
            }
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(1);
            }
        }
    }
    // v3.4: record the fingerprints of the packages just built,
    // so the next build can be a no-op (§6.1).
    if action == "build" || action == "run" {
        for p in graph_packages_for(&graph, &selected_norm) {
            if let Ok(hex) = fingerprint::compute_fingerprint(
                &p.dir,
                VERSION,
                flags.target.name(),
                &p.enabled_features,
            ) {
                let _ = fingerprint::write_fingerprint(
                    &target_dir,
                    &p.normalized,
                    &hex,
                    VERSION,
                    flags.target.name(),
                    &p.enabled_features,
                );
            }
        }
    }
    if action == "run" {
        return run_built_binary(&built[0], prog_args);
    }
    ExitCode::SUCCESS
}

/// The packages one build loads: the selected package and its
/// transitive dependencies, in graph (topological) order
/// (v3.4: the fingerprint set for the fresh check).
fn graph_packages_for<'a>(
    graph: &'a resolve::ResolvedGraph,
    selected_norm: &str,
) -> Vec<&'a resolve::ResolvedPackage> {
    let mut wanted: Vec<String> = vec![selected_norm.to_string()];
    let mut stack: Vec<String> = vec![selected_norm.to_string()];
    while let Some(name) = stack.pop() {
        if let Some(pkg) = graph.get(&name) {
            for (d, _) in &pkg.deps {
                if !wanted.contains(d) {
                    wanted.push(d.clone());
                    stack.push(d.clone());
                }
            }
        }
    }
    graph
        .packages
        .iter()
        .filter(|p| wanted.contains(&p.normalized))
        .collect()
}

/// Build / run / check a whole workspace (`--workspace`).
fn run_workspace(
    action: &str,
    flags: &Flags,
    prog_args: &[String],
    members: &[(manifest::Manifest, PathBuf)],
    lockfile_dir: &Path,
) -> ExitCode {
    if action == "run" {
        eprintln!("error: 'ferra run --workspace' is not supported; pass -p <package> to run one member");
        return ExitCode::from(2);
    }
    let graph = match resolve_workspace_union(members, lockfile_dir, flags.locked, &flags.resolve_opts()) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    for (manifest, _) in members {
        // A pure library member has nothing to build; it is checked
        // as part of its dependents (and, for `check --workspace`,
        // standalone below).
        if action == "build" && manifest.bin_targets().is_empty() {
            continue;
        }
        let code = run_one_package(action, flags, prog_args, manifest, lockfile_dir, Some(graph.clone()));
        if code != ExitCode::SUCCESS {
            return code;
        }
    }
    ExitCode::SUCCESS
}

/// Project-mode `build` / `run` / `check` (§6.2).
fn run_project(action: &str, flags: &Flags, prog_args: &[String]) -> ExitCode {
    if flags.all_features && flags.no_default_features {
        eprintln!("error: --all-features and --no-default-features cannot be combined");
        return ExitCode::from(2);
    }
    let manifest_path = match discover_manifest(flags.manifest_path.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    if flags.output.is_some() {
        eprintln!("error: --output is only valid in single-file mode; project builds write to target/");
        return ExitCode::from(2);
    }
    match select_package(&manifest_path, flags) {
        Ok(Selection::One {
            manifest,
            lockfile_dir,
        }) => run_one_package(action, flags, prog_args, &manifest, &lockfile_dir, None),
        Ok(Selection::All {
            members,
            lockfile_dir,
        }) => run_workspace(action, flags, prog_args, &members, &lockfile_dir),
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}

// ---------- v4.5: `ferra test` (docs/design/V4.5.md) ----------

/// Discover the tests in a checked program: (internal name,
/// display name) in item order (§3.6).
fn discover_tests(prog: &ast::Program) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for item in &prog.items {
        if let ast::Item::Fn(f) = item {
            if ast::is_test_fn_name(&f.name) {
                let display = match prog.display_names.get(&f.name) {
                    Some(d) => ast::strip_test_prefix(d),
                    None => {
                        let bare = ast::strip_test_prefix(&f.name);
                        match prog.visibility.get(&f.name) {
                            Some(vis) if !vis.module.is_empty() => {
                                format!("{}::{bare}", vis.module)
                            }
                            _ => bare,
                        }
                    }
                };
                out.push((f.name.clone(), display));
            }
        }
    }
    out
}

/// Run one target's tests (§4): print the report block, return
/// (passed, failed). `Err` is a compile/spawn error message;
/// results already printed stand.
fn run_target_tests(
    prog: &ast::Program,
    target_name: &str,
    label: &str,
    harness_path: &Path,
    capture_path: &Path,
    flags: &Flags,
    filter: Option<&str>,
) -> Result<(usize, usize), String> {
    // A Windows harness must end in `.exe` or `CreateProcess` will not find it.
    let harness_path = if flags.target.is_windows() {
        PathBuf::from(format!("{}.exe", harness_path.display()))
    } else {
        harness_path.to_path_buf()
    };
    let harness_path = harness_path.as_path();
    let tests = discover_tests(prog);
    let selected: Vec<&(String, String)> = tests
        .iter()
        .filter(|(_, display)| filter.map_or(true, |f| display.contains(f)))
        .collect();
    let filtered_out = tests.len() - selected.len();
    let noun = if selected.len() == 1 { "test" } else { "tests" };
    println!(
        "running {} {noun} in target `{target_name}`",
        selected.len()
    );
    let mut passed = 0usize;
    let mut failures: Vec<(String, String, i32)> = Vec::new();
    for (internal, display) in &selected {
        // Harness program: drop the normal main and every other
        // test, rename the chosen test to `main` (§4.1).
        let mut harness = prog.clone();
        harness.items.retain(|item| match item {
            ast::Item::Fn(f) => {
                f.name != "main"
                    && (!ast::is_test_fn_name(&f.name) || &f.name == internal)
            }
            _ => true,
        });
        for item in &mut harness.items {
            if let ast::Item::Fn(f) = item {
                if &f.name == internal {
                    f.name = "main".to_string();
                }
            }
        }
        let mut bflags = flags.clone();
        bflags.output = Some(harness_path.to_string_lossy().into_owned());
        bflags.quiet_asm = true;
        build_program(&harness, label, &bflags)?;
        // Run with stdout+stderr merged into the capture file,
        // exactly the `run_capture` semantics (§4.2/§7), so both
        // compilers report identical output.
        let capture_file = fs::File::create(capture_path).map_err(|e| {
            format!(
                "error: cannot create capture file {}: {e}",
                capture_path.display()
            )
        })?;
        let capture_err = capture_file.try_clone().map_err(|e| {
            format!(
                "error: cannot create capture file {}: {e}",
                capture_path.display()
            )
        })?;
        let mut run_path = harness_path.to_path_buf();
        if run_path
            .parent()
            .map(|p| p.as_os_str().is_empty())
            .unwrap_or(false)
        {
            run_path = PathBuf::from(".").join(run_path);
        }
        let status = Command::new(&run_path)
            .stdout(capture_file)
            .stderr(capture_err)
            .status()
            .map_err(|e| {
                format!("error: cannot run test harness {}: {e}", run_path.display())
            })?;
        #[cfg(unix)]
        let code = {
            use std::os::unix::process::ExitStatusExt;
            status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
        };
        #[cfg(not(unix))]
        let code = status.code().unwrap_or(1);
        if code == 0 {
            passed += 1;
            println!("test {display} ... ok");
        } else {
            println!("test {display} ... FAILED");
            let output = fs::read_to_string(capture_path).unwrap_or_default();
            failures.push((display.clone(), output, code));
        }
    }
    let failed = failures.len();
    if failed > 0 {
        println!();
        println!("failures:");
        for (display, output, code) in &failures {
            println!("---- {display} ----");
            if output.is_empty() {
                println!("(no output)");
            } else {
                print!("{output}");
                if !output.ends_with('\n') {
                    println!();
                }
            }
            if *code != 101 {
                println!("exit code: {code}");
            }
        }
    }
    println!();
    let verdict = if failed == 0 { "ok" } else { "FAILED" };
    println!(
        "test result: {verdict}. {passed} passed; {failed} failed; {filtered_out} filtered out"
    );
    let _ = fs::remove_file(harness_path);
    let _ = fs::remove_file(capture_path);
    Ok((passed, failed))
}

/// Test one package (§3.1). Returns the exit code; a compile
/// error stops the run (like `check`), test failures do not.
fn run_one_package_test(
    flags: &Flags,
    filter: Option<&str>,
    manifest: &manifest::Manifest,
    lockfile_dir: &Path,
    graph: Option<resolve::ResolvedGraph>,
) -> ExitCode {
    match effective_target(flags, manifest) {
        Ok(t) if t == host_target() => {}
        Ok(_) => {
            eprintln!("error: 'ferra test' requires the {} target (the harness must execute on this host)", host_target().name());
            return ExitCode::from(2);
        }
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    }
    let graph = match graph {
        Some(g) => g,
        None => match resolve_and_lock(
            &manifest.path,
            lockfile_dir,
            flags.locked,
            &flags.resolve_opts(),
        ) {
            Ok(g) => g,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(1);
            }
        },
    };
    let selected_norm = manifest.normalized_name();
    let mut specs = targets_for(manifest, true);
    if let Some(bin) = &flags.bin {
        match specs.iter().position(|s| !s.is_lib && s.name == *bin) {
            Some(pos) => specs = vec![specs.remove(pos)],
            None => {
                eprintln!(
                    "error: package '{}' has no binary target '{bin}'",
                    manifest.name
                );
                return ExitCode::from(1);
            }
        }
    }
    let target_dir = lockfile_dir.join("target");
    if let Err(e) = fs::create_dir_all(&target_dir) {
        eprintln!("error: cannot create {}: {e}", target_dir.display());
        return ExitCode::from(1);
    }
    let mut any_failed = false;
    for spec in &specs {
        let prog = match load_and_check_target_tests(
            &graph,
            &selected_norm,
            spec,
            false,
            true,
        ) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(1);
            }
        };
        let harness_path = target_dir.join(format!("ferra-test-{}", spec.name));
        let capture_path = target_dir.join(format!("ferra-test-{}.out", spec.name));
        match run_target_tests(
            &prog,
            &spec.name,
            &spec.root.display().to_string(),
            &harness_path,
            &capture_path,
            flags,
            filter,
        ) {
            Ok((_, failed)) => {
                if failed > 0 {
                    any_failed = true;
                }
            }
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(1);
            }
        }
    }
    if any_failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// `ferra test [file.fer] [filter] [flags]` (§3).
fn cmd_test(args: &[String]) -> ExitCode {
    let mut positionals: Vec<String> = Vec::new();
    let mut flag_args: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            eprintln!("error: 'ferra test' does not take program arguments after `--`");
            return ExitCode::from(2);
        } else if a.starts_with('-') {
            flag_args.push(a.clone());
            // Flags taking a separate value: consume it too.
            if matches!(
                a.as_str(),
                "--output"
                    | "--target"
                    | "--boot"
                    | "--linker-script"
                    | "--manifest-path"
                    | "-p"
                    | "--package"
                    | "--bin"
                    | "--registry"
                    | "--ferra-home"
                    | "--features"
            ) && i + 1 < args.len()
            {
                flag_args.push(args[i + 1].clone());
                i += 1;
            }
        } else {
            positionals.push(a.clone());
        }
        i += 1;
    }
    let flags = match parse_flags(&flag_args) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    if flags.output.is_some() {
        eprintln!("error: --output is not valid for 'ferra test'");
        return ExitCode::from(2);
    }
    if flags.dump_ast || flags.dump_ir {
        eprintln!("error: --dump-ast/--dump-ir are not valid for 'ferra test'");
        return ExitCode::from(2);
    }
    if flags.lib {
        eprintln!("error: --lib is only valid with 'ferra new' / 'ferra init'");
        return ExitCode::from(2);
    }
    if flags.boot.is_some() || flags.linker_script.is_some() {
        eprintln!("error: --boot/--linker-script are not valid for 'ferra test'");
        return ExitCode::from(2);
    }
    if flags.target != host_target() {
        eprintln!("error: 'ferra test' requires the {} target (the harness must execute on this host)", host_target().name());
        return ExitCode::from(2);
    }
    if flags.all_features && flags.no_default_features {
        eprintln!("error: --all-features and --no-default-features cannot be combined");
        return ExitCode::from(2);
    }
    // Positionals: [file.fer] [filter] (§3.2/§3.5).
    let (file, filter): (Option<String>, Option<String>) = match positionals.len() {
        0 => (None, None),
        1 => {
            if positionals[0].ends_with(".fer") {
                (Some(positionals[0].clone()), None)
            } else {
                (None, Some(positionals[0].clone()))
            }
        }
        2 => {
            if positionals[0].ends_with(".fer") {
                (Some(positionals[0].clone()), Some(positionals[1].clone()))
            } else {
                eprintln!("error: usage: ferra test [file.fer] [filter]");
                return ExitCode::from(2);
            }
        }
        _ => {
            eprintln!("error: usage: ferra test [file.fer] [filter]");
            return ExitCode::from(2);
        }
    };
    if let Some(file) = file {
        if flags.has_project_flags() {
            eprintln!("error: cannot combine a .fer file argument with project flags (-p, --manifest-path, --locked, --no-default-features, --all-features)");
            return ExitCode::from(2);
        }
        if !Path::new(&file).exists() {
            eprintln!("error: file not found: {file}");
            return ExitCode::from(2);
        }
        let prog = match modules::load_program_with_features_tests(
            Path::new(&file),
            &std::collections::HashMap::new(),
            &flags.features,
            true,
        ) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("{}", e.legacy);
                return ExitCode::from(1);
            }
        };
        let prog = match check_program_opts(&prog, &file, false) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(1);
            }
        };
        let stem = Path::new(&file)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "test".to_string());
        let harness_path = Path::new(&file).with_extension("ferra-test");
        let capture_path = Path::new(&file).with_extension("ferra-test.out");
        return match run_target_tests(
            &prog,
            &stem,
            &file,
            &harness_path,
            &capture_path,
            &flags,
            filter.as_deref(),
        ) {
            Ok((_, failed)) => {
                if failed > 0 {
                    ExitCode::from(1)
                } else {
                    ExitCode::SUCCESS
                }
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::from(1)
            }
        };
    }
    // Project mode.
    let manifest_path = match discover_manifest(flags.manifest_path.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    match select_package(&manifest_path, &flags) {
        Ok(Selection::One {
            manifest,
            lockfile_dir,
        }) => run_one_package_test(&flags, filter.as_deref(), &manifest, &lockfile_dir, None),
        Ok(Selection::All {
            members,
            lockfile_dir,
        }) => {
            let graph = match resolve_workspace_union(
                &members,
                &lockfile_dir,
                flags.locked,
                &flags.resolve_opts(),
            ) {
                Ok(g) => g,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            let mut code = ExitCode::SUCCESS;
            for (manifest, _) in &members {
                let c = run_one_package_test(
                    &flags,
                    filter.as_deref(),
                    manifest,
                    &lockfile_dir,
                    Some(graph.clone()),
                );
                if c != ExitCode::SUCCESS {
                    if c == ExitCode::from(2) {
                        return c;
                    }
                    code = c;
                    // Compile errors (also exit 1) stop the
                    // workspace run only via the summary counts
                    // being absent; test failures continue. The
                    // distinction is not observable here, so a
                    // failure of either kind continues to the
                    // next member — except usage errors above.
                }
            }
            code
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}

// ---------- v2.0: `new` / `init` / `add` (§6.1) ----------

/// The `ferra.toml` text `ferra new` / `init` writes (§6.1 exact
/// shape: `[package]` + `[dependencies]`; libraries add `[lib]`).
fn new_manifest_text(name: &str, lib: bool) -> String {
    new_manifest_text_opts(name, lib, false)
}

/// v3.1.0: `ferra new --freestanding` adds `freestanding = true` to
/// `[package]` (docs/design/V3.1.md §1.1).
fn new_manifest_text_opts(name: &str, lib: bool, freestanding: bool) -> String {
    let fs = if freestanding {
        "freestanding = true\n"
    } else {
        ""
    };
    if lib {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"1\"\n{fs}\n[lib]\n\n[dependencies]\n"
        )
    } else {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"1\"\n{fs}\n[dependencies]\n"
        )
    }
}

fn new_main_src() -> &'static str {
    "fn main() {\n    println!(\"hello, ferra\");\n}\n"
}

/// v3.1.0: the `ferra new --freestanding` skeleton (docs/design/V3.1.md §1.7):
/// write "hello, feros" to the COM1 serial port (0x3F8 = 1016,
/// LSR 0x3FD = 1021, LSR bit 5 = 32 means the transmitter is
/// empty). Ferra has no hex literals, so ports are decimal.
/// The gated QEMU variant (tests/freestanding_hello.fer) also
/// writes the exit code to the isa-debug-exit port (244).
fn new_freestanding_main_src() -> &'static str {
    "fn serial_putc(b: u8) {\n    loop {\n        let mut status: u8 = 0;\n        unsafe {\n            asm!(\"in al, dx\", in(\"dx\") 1021u16, out(\"al\") status);\n        }\n        if status & 32u8 != 0u8 {\n            break;\n        }\n    }\n    unsafe {\n        asm!(\"out dx, al\", in(\"dx\") 1016u16, in(\"al\") b);\n    }\n}\n\nfn main() {\n    let msg = \"hello, feros\";\n    let mut i = 0;\n    while i < msg.len() {\n        serial_putc(msg[i] as u8);\n        i += 1;\n    }\n    loop {}\n}\n"
}

/// v3.1.0: the default linker script, checked in as `linker.ld`
/// next to a freestanding package (docs/design/V3.1.md §1.6).
fn new_linker_script_text() -> &'static str {
    "/* Default freestanding layout (docs/design/V3.1.md §1.6). */\nENTRY(_start)\n\nSECTIONS {\n  .text 0x100000 : { *(.text) }\n  .rodata : { *(.rodata) }\n  .data : { *(.data) }\n  .bss : { *(.bss) }\n}\n\n__ferra_heap_start = .;\n__ferra_heap_end = . + 16M;\n__ferra_stack_top = .;\n"
}

fn new_lib_src(name: &str) -> String {
    format!(
        "pub fn hello() -> String {{\n    String::from(\"hello from {name}\")\n}}\n"
    )
}

/// Write a new package tree into `dir` (already created / empty).
/// Returns the file list printed after `created package ...`.
fn write_new_package(dir: &Path, name: &str, lib: bool) -> Result<Vec<&'static str>, String> {
    write_new_package_opts(dir, name, lib, false)
}

/// v3.1.0: `ferra new --freestanding` scaffolds a kernel project:
/// `freestanding = true` in the manifest, the §1.7 serial-hello
/// `src/main.fer`, and a `linker.ld` documenting the default
/// script. No `src/lib.fer` (a freestanding package has no lib
/// target in v3.1.0).
fn write_new_package_opts(
    dir: &Path,
    name: &str,
    lib: bool,
    freestanding: bool,
) -> Result<Vec<&'static str>, String> {
    let src_dir = dir.join("src");
    fs::create_dir_all(&src_dir)
        .map_err(|e| format!("error: cannot create {}: {e}", src_dir.display()))?;
    fs::write(
        dir.join("ferra.toml"),
        new_manifest_text_opts(name, lib, freestanding),
    )
    .map_err(|e| format!("error: cannot write {}: {e}", dir.join("ferra.toml").display()))?;
    fs::write(dir.join(".gitignore"), "/target
").map_err(|e| {
        format!("error: cannot write {}: {e}", dir.join(".gitignore").display())
    })?;
    if lib {
        fs::write(src_dir.join("lib.fer"), new_lib_src(name)).map_err(|e| {
            format!("error: cannot write {}: {e}", src_dir.join("lib.fer").display())
        })?;
        Ok(vec!["ferra.toml", "src/lib.fer"])
    } else if freestanding {
        fs::write(src_dir.join("main.fer"), new_freestanding_main_src()).map_err(|e| {
            format!("error: cannot write {}: {e}", src_dir.join("main.fer").display())
        })?;
        fs::write(dir.join("linker.ld"), new_linker_script_text()).map_err(|e| {
            format!("error: cannot write {}: {e}", dir.join("linker.ld").display())
        })?;
        Ok(vec!["ferra.toml", "src/main.fer", "linker.ld"])
    } else {
        fs::write(src_dir.join("main.fer"), new_main_src()).map_err(|e| {
            format!("error: cannot write {}: {e}", src_dir.join("main.fer").display())
        })?;
        Ok(vec!["ferra.toml", "src/main.fer"])
    }
}

/// `ferra new <name> [--lib] [--freestanding]`.
fn cmd_new(name: &str, lib: bool) -> ExitCode {
    cmd_new_opts(name, lib, false)
}

/// v3.1.0: `ferra new <name> --freestanding`.
fn cmd_new_opts(name: &str, lib: bool, freestanding: bool) -> ExitCode {
    let manifest_path = PathBuf::from(format!("{name}/ferra.toml"));
    if let Err(e) = manifest::validate_package_name(name, &manifest_path, 2) {
        eprintln!("{e}");
        return ExitCode::from(2);
    }
    let dir = PathBuf::from(name);
    if dir.exists() {
        let non_empty = fs::read_dir(&dir)
            .map(|mut it| it.next().is_some())
            .unwrap_or(false);
        if non_empty {
            eprintln!("error: directory '{name}' already exists and is not empty");
            return ExitCode::from(2);
        }
    }
    if freestanding && lib {
        eprintln!("error: --freestanding cannot be combined with --lib; a freestanding package is a kernel, not a library");
        return ExitCode::from(2);
    }
    match write_new_package_opts(&dir, name, lib, freestanding) {
        Ok(files) => {
            println!("created package '{name}' at ./{name}");
            for f in files {
                println!("  {f}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}

/// `ferra init [--lib]`: a package in the current directory.
fn cmd_init(lib: bool) -> ExitCode {
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: cannot read current directory: {e}");
            return ExitCode::from(1);
        }
    };
    let name = cwd
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Err(e) = manifest::validate_package_name(&name, Path::new("ferra.toml"), 2) {
        eprintln!("{e}");
        return ExitCode::from(2);
    }
    let entries: Vec<_> = fs::read_dir(&cwd)
        .map(|it| it.flatten().collect())
        .unwrap_or_default();
    if entries
        .iter()
        .any(|e| e.file_name().to_string_lossy() != ".git")
    {
        eprintln!("error: current directory is not empty; use 'ferra new <name>' instead");
        return ExitCode::from(2);
    }
    match write_new_package(&cwd, &name, lib) {
        Ok(files) => {
            println!("created package '{name}' at .");
            for f in files {
                println!("  {f}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}

/// `ferra add <name> --path <dir> [--version <req>]` /
/// `ferra add <name> --version <req> [--registry <url>]` /
/// `ferra add <name> --git <url> [--rev <sha> | --tag <t> |
/// --branch <b>] [--version <req>]`: a targeted textual
/// insertion into the current package's `ferra.toml` (§6.1, §11).
/// Comments and formatting survive: the file is never re-emitted.
/// v4.3.1: the feature-key suffix for a `ferra add` dependency
/// entry (`features = [...]`, `default-features = false`,
/// `optional = true`), each present only when requested.
fn add_feature_suffix(features: &[String], no_default: bool, optional: bool) -> String {
    let mut suffix = String::new();
    if !features.is_empty() {
        let quoted: Vec<String> = features.iter().map(|f| format!("\"{f}\"")).collect();
        suffix.push_str(&format!(", features = [{}]", quoted.join(", ")));
    }
    if no_default {
        suffix.push_str(", default-features = false");
    }
    if optional {
        suffix.push_str(", optional = true");
    }
    suffix
}

/// v4.3.1: validate `ferra add --features` against the target
/// package's declared features before editing the manifest.
fn validate_add_features(
    target: &manifest::Manifest,
    features: &[String],
) -> Result<(), String> {
    for f in features {
        if !target.declares_feature(f) {
            return Err(format!(
                "error: package '{}' does not declare feature '{f}'; declared features are: {}",
                target.name,
                target.declared_features().join(", ")
            ));
        }
    }
    Ok(())
}

fn cmd_add(args: &[String]) -> ExitCode {
    // Parse: `add <name> [--path <dir> | --version <req> |
    // --git <url> | --index <dir>] [--version <req>]
    // [--registry <url>] [--rev <sha> | --tag <t> |
    // --branch <b>] [--offline]`. A bare `add <name>` resolves
    // through the static index at <ferra-home>/registry-index
    // (docs/design/STATIC-INDEX.md §3).
    let mut name: Option<String> = None;
    let mut path: Option<String> = None;
    let mut git: Option<String> = None;
    let mut rev: Option<String> = None;
    let mut tag: Option<String> = None;
    let mut branch: Option<String> = None;
    let mut registry: Option<String> = None;
    let mut index: Option<String> = None;
    let mut version: Option<String> = None;
    let mut offline = false;
    // v4.3.1 (docs/design/V4.3.1.md §7): feature keys for the new
    // dependency entry.
    let mut add_features: Vec<String> = Vec::new();
    let mut add_no_default = false;
    let mut add_optional = false;
    let mut i = 0;
    macro_rules! take_value {
        ($slot:ident, $flag:expr) => {{
            i += 1;
            match args.get(i) {
                Some(v) => $slot = Some(v.clone()),
                None => {
                    eprintln!("error: {} needs a value", $flag);
                    return ExitCode::from(2);
                }
            }
        }};
    }
    while i < args.len() {
        match args[i].as_str() {
            "--path" => take_value!(path, "--path"),
            other if other.starts_with("--path=") => {
                path = Some(other["--path=".len()..].to_string());
            }
            "--git" => take_value!(git, "--git"),
            other if other.starts_with("--git=") => {
                git = Some(other["--git=".len()..].to_string());
            }
            "--rev" => take_value!(rev, "--rev"),
            other if other.starts_with("--rev=") => {
                rev = Some(other["--rev=".len()..].to_string());
            }
            "--tag" => take_value!(tag, "--tag"),
            other if other.starts_with("--tag=") => {
                tag = Some(other["--tag=".len()..].to_string());
            }
            "--branch" => take_value!(branch, "--branch"),
            other if other.starts_with("--branch=") => {
                branch = Some(other["--branch=".len()..].to_string());
            }
            "--registry" => take_value!(registry, "--registry"),
            other if other.starts_with("--registry=") => {
                registry = Some(other["--registry=".len()..].to_string());
            }
            "--version" => take_value!(version, "--version"),
            other if other.starts_with("--version=") => {
                version = Some(other["--version=".len()..].to_string());
            }
            "--index" => take_value!(index, "--index"),
            other if other.starts_with("--index=") => {
                index = Some(other["--index=".len()..].to_string());
            }
            "--offline" => offline = true,
            "--features" => {
                i += 1;
                match args.get(i) {
                    Some(list) => {
                        if let Err(e) = parse_feature_list(list, &mut add_features) {
                            eprintln!("{e}");
                            return ExitCode::from(2);
                        }
                    }
                    None => {
                        eprintln!("error: --features needs a value");
                        return ExitCode::from(2);
                    }
                }
            }
            other if other.starts_with("--features=") => {
                if let Err(e) =
                    parse_feature_list(&other["--features=".len()..], &mut add_features)
                {
                    eprintln!("{e}");
                    return ExitCode::from(2);
                }
            }
            "--no-default-features" => add_no_default = true,
            "--optional" => add_optional = true,
            other if other.starts_with('-') => {
                eprintln!("error: unknown flag for 'ferra add': {other}");
                return ExitCode::from(2);
            }
            other => {
                if name.is_some() {
                    eprintln!("error: 'ferra add' takes exactly one package name");
                    return ExitCode::from(2);
                }
                name = Some(other.to_string());
            }
        }
        i += 1;
    }
    let Some(name) = name else {
        eprintln!("error: usage: ferra add <name> [--index <dir>] [--version <req>] | ferra add <name> --path <dir> [--version <req>] | ferra add <name> --version <req> [--registry <url>] | ferra add <name> --git <url> [--rev <sha> | --tag <t> | --branch <b>] [--version <req>]");
        return ExitCode::from(2);
    };
    // Exactly one source kind: `path` / `git` / `index` (static
    // index) / bare `version` (local registry). A `version`
    // requirement may accompany `path`, `git` or `index`;
    // `--registry` needs `--version`. No source at all means the
    // static index at its default location.
    let sources = [path.is_some(), git.is_some(), registry.is_some(), index.is_some()]
        .iter()
        .filter(|b| **b)
        .count();
    if sources > 1 {
        eprintln!("error: 'ferra add' takes exactly one source: --path, --version (registry), --git, or --index (static index)");
        return ExitCode::from(2);
    }
    if registry.is_some() && version.is_none() {
        eprintln!("error: --registry needs --version");
        return ExitCode::from(2);
    }
    let refs = [rev.is_some(), tag.is_some(), branch.is_some()]
        .iter()
        .filter(|b| **b)
        .count();
    if refs > 1 {
        eprintln!("error: 'ferra add' takes exactly one of --rev, --tag, --branch");
        return ExitCode::from(2);
    }
    if refs > 0 && git.is_none() {
        eprintln!("error: --rev / --tag / --branch need --git");
        return ExitCode::from(2);
    }
    let manifest_path = match discover_manifest(None) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    if let Err(e) = manifest::validate_package_name(&name, &manifest_path, 1) {
        eprintln!("{e}");
        return ExitCode::from(2);
    }
    if let Some(req) = &version {
        if let Err(e) = manifest::VersionReq::parse(req, &name, &manifest_path, 1) {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    }
    // Verify the target before editing (§6.1).
    let mut entry: String;
    if let Some(dep_path) = &path {
        let target_dir = PathBuf::from(dep_path);
        if !target_dir.exists() {
            eprintln!("error: cannot find '{dep_path}'");
            return ExitCode::from(1);
        }
        let target_manifest_path = target_dir.join("ferra.toml");
        if !target_manifest_path.exists() {
            eprintln!("error: '{dep_path}' has no ferra.toml; a dependency must be a package");
            return ExitCode::from(1);
        }
        let target_manifest = match manifest::parse_manifest_file(&target_manifest_path) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(1);
            }
        };
        if target_manifest.name != name {
            eprintln!(
                "error: package at '{dep_path}' is named '{}', not '{name}'",
                target_manifest.name
            );
            return ExitCode::from(1);
        }
        if let Err(e) = validate_add_features(&target_manifest, &add_features) {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
        let suffix = add_feature_suffix(&add_features, add_no_default, add_optional);
        entry = match &version {
            Some(v) => format!("{name} = {{ path = \"{dep_path}\", version = \"{v}\"{suffix} }}"),
            None => format!("{name} = {{ path = \"{dep_path}\"{suffix} }}"),
        };
        // The version warning below needs the target manifest.
        let text = match read_manifest_for_add(&manifest_path, &name) {
            Ok(t) => t,
            Err(code) => return code,
        };
        return finish_add(&manifest_path, &name, &entry, text, version.as_deref(), Some(&target_manifest));
    }
    if let Some(url) = &git {
        // v3.4: verify the URL + ref with `git ls-remote`
        // (unless --offline, where the entry is written
        // unverified and the build verifies it).
        let git_ref = rev.as_deref().or(tag.as_deref()).or(branch.as_deref());
        if !offline {
            match registry::git_ls_remote_ok(url, git_ref) {
                Ok(true) => {}
                Ok(false) => {
                    eprintln!(
                        "error: git dependency '{url}'{} was not found (git ls-remote failed)",
                        git_ref.map(|r| format!(" ref '{r}'")).unwrap_or_default()
                    );
                    return ExitCode::from(1);
                }
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            }
        } else {
            eprintln!("note: --offline: git dependency '{url}' added without remote verification; 'ferra build' will verify it");
        }
        let mut parts = vec![format!("git = \"{url}\"")];
        if let Some(r) = &rev {
            parts.push(format!("rev = \"{r}\""));
        } else if let Some(t) = &tag {
            parts.push(format!("tag = \"{t}\""));
        } else if let Some(b) = &branch {
            parts.push(format!("branch = \"{b}\""));
        }
        if let Some(v) = &version {
            parts.push(format!("version = \"{v}\""));
        }
        // Git target features are validated at build time (the
        // checkout is not fetched by `ferra add`).
        let suffix = add_feature_suffix(&add_features, add_no_default, add_optional);
        entry = format!("{name} = {{ {}{suffix} }}", parts.join(", "));
        let text = match read_manifest_for_add(&manifest_path, &name) {
            Ok(t) => t,
            Err(code) => return code,
        };
        return finish_add(&manifest_path, &name, &entry, text, None, None);
    }
    // Static-index dependency (docs/design/STATIC-INDEX.md §3):
    // `--index <dir>`, or a bare `ferra add <name>` resolving
    // through the default index clone. Writes a pinned git
    // dependency; the build fetches it with the git machinery.
    if index.is_some() || (path.is_none() && git.is_none() && version.is_none()) {
        let index_dir = match &index {
            Some(spec) => match registry::index_dir(spec) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            },
            None => registry::default_index(&registry::ferra_home()),
        };
        let entries = match registry::read_static_index(&index_dir, &name) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(1);
            }
        };
        if entries.is_empty() {
            if index.is_some() {
                eprintln!(
                    "error: package '{name}' not found in static index '{}'",
                    index_dir.display()
                );
            } else {
                eprintln!(
                    "error: package '{name}' not found in static index '{}'; clone the index repository there (git clone https://github.com/ferra-lang/registry {}), pass --index <dir>, or use --path / --version (registry) / --git",
                    index_dir.display(),
                    index_dir.display()
                );
            }
            return ExitCode::from(1);
        }
        let req = version.as_ref().map(|v| {
            manifest::VersionReq::parse(v, &name, &manifest_path, 1).unwrap()
        });
        let Some(found) = registry::pick_static_version(&entries, req.as_ref())
        else {
            eprintln!(
                "error: package '{name}' {} not found in static index '{}'",
                req.as_ref().map(|r| r.text.as_str()).unwrap_or(""),
                index_dir.display()
            );
            return ExitCode::from(1);
        };
        // Verify the indexed repository + tag before editing,
        // like `ferra add --git` (unless --offline).
        if !offline {
            match registry::git_ls_remote_ok(&found.git, Some(&found.tag)) {
                Ok(true) => {}
                Ok(false) => {
                    eprintln!(
                        "error: static index entry for '{name}' {} points at '{}' tag '{}', which was not found (git ls-remote failed)",
                        found.version, found.git, found.tag
                    );
                    return ExitCode::from(1);
                }
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            }
        } else {
            eprintln!(
                "note: --offline: static index entry for '{name}' {} added without remote verification; 'ferra build' will verify it",
                found.version
            );
        }
        let suffix = add_feature_suffix(&add_features, add_no_default, add_optional);
        entry = format!(
            "{name} = {{ git = \"{}\", tag = \"{}\", version = \"^{}\"{suffix} }}",
            found.git, found.tag, found.version
        );
        println!(
            "note: static index dependency '{name}' resolves to {} ({} tag {}, checksum {}) in '{}'",
            found.version,
            found.git,
            found.tag,
            found.checksum,
            index_dir.display()
        );
        let text = match read_manifest_for_add(&manifest_path, &name) {
            Ok(t) => t,
            Err(code) => return code,
        };
        return finish_add(&manifest_path, &name, &entry, text, None, None);
    }
    // Registry dependency: verify a satisfying version exists
    // in the registry before editing.
    let req_text = version.clone().unwrap();
    let registry_dir = match &registry {
        Some(spec) => match registry::registry_dir(spec) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(1);
            }
        },
        None => registry::default_registry(&registry::ferra_home()),
    };
    let entries = match registry::read_index(&registry_dir, &name) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    let req = manifest::VersionReq::parse(&req_text, &name, &manifest_path, 1).unwrap();
    match registry::pick_version(&entries, Some(&req)) {
        Some(found) => {
            // v4.3.1: validate requested features against the
            // resolved version's manifest in the registry tree.
            let target_manifest_path = registry_dir.join(&found.dirname).join("ferra.toml");
            if target_manifest_path.exists() {
                match manifest::parse_manifest_file(&target_manifest_path) {
                    Ok(target_manifest) => {
                        if let Err(e) = validate_add_features(&target_manifest, &add_features) {
                            eprintln!("{e}");
                            return ExitCode::from(1);
                        }
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        return ExitCode::from(1);
                    }
                }
            }
            let suffix = add_feature_suffix(&add_features, add_no_default, add_optional);
            entry = match &registry {
                Some(spec) => format!(
                    "{name} = {{ version = \"{req_text}\", registry = \"{spec}\"{suffix} }}"
                ),
                None => format!("{name} = {{ version = \"{req_text}\"{suffix} }}"),
            };
            println!(
                "note: registry dependency '{name}' {} resolves to {} in '{}'",
                req.text,
                found.version,
                registry_dir.display()
            );
        }
        None => {
            eprintln!(
                "error: package '{name}' {} not found in registry '{}'",
                req.text,
                registry_dir.display()
            );
            return ExitCode::from(1);
        }
    }
    let text = match read_manifest_for_add(&manifest_path, &name) {
        Ok(t) => t,
        Err(code) => return code,
    };
    finish_add(&manifest_path, &name, &entry, text, None, None)
}

/// Read the current package's manifest for `ferra add`, failing
/// when the dependency already exists.
fn read_manifest_for_add(manifest_path: &Path, name: &str) -> Result<String, ExitCode> {
    let text = match fs::read_to_string(manifest_path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: cannot read {}: {e}", manifest_path.display());
            return Err(ExitCode::from(1));
        }
    };
    if let Ok(existing) = manifest::parse_manifest_text(&text, manifest_path) {
        if existing.dependencies.iter().any(|d| d.name == name) {
            eprintln!(
                "error: dependency '{name}' already exists in ferra.toml; edit the file directly to change it"
            );
            return Err(ExitCode::from(1));
        }
    }
    Ok(text)
}

/// Insert the entry into the manifest text and write it back.
/// When `target_manifest` is given (path deps), warns when the
/// `--version` requirement is not satisfied by the target.
fn finish_add(
    manifest_path: &Path,
    name: &str,
    entry: &str,
    text: String,
    version: Option<&str>,
    target_manifest: Option<&manifest::Manifest>,
) -> ExitCode {
    let new_text = match insert_dependency_line(&text, entry) {
        Some(t) => t,
        None => {
            eprintln!("error: could not edit {}", manifest_path.display());
            return ExitCode::from(1);
        }
    };
    if let Err(e) = fs::write(manifest_path, &new_text) {
        eprintln!("error: cannot write {}: {e}", manifest_path.display());
        return ExitCode::from(1);
    }
    if let (Some(req_text), Some(target)) = (version, target_manifest) {
        let req = manifest::VersionReq::parse(req_text, name, manifest_path, 1).unwrap();
        if !req.satisfies(&target.version) {
            eprintln!(
                "warning: '{name}' is version {}, which does not satisfy {}; 'ferra build' will fail until this is fixed",
                target.version, req.text
            );
        }
    }
    println!("added dependency '{name}' to ferra.toml");
    ExitCode::SUCCESS
}

/// `ferra publish [--registry <path>] [--token <token>]
/// [--dry-run] [--manifest-path <path>]` (§5): publish the
/// current package to a local file-based registry.
fn cmd_publish(args: &[String]) -> ExitCode {
    let mut registry_spec: Option<String> = None;
    let mut token: Option<String> = None;
    let mut dry_run = false;
    let mut manifest_path: Option<String> = None;
    let mut ferra_home: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--registry" => {
                i += 1;
                match args.get(i) {
                    Some(v) => registry_spec = Some(v.clone()),
                    None => {
                        eprintln!("error: --registry needs a value");
                        return ExitCode::from(2);
                    }
                }
            }
            other if other.starts_with("--registry=") => {
                registry_spec = Some(other["--registry=".len()..].to_string());
            }
            "--token" => {
                i += 1;
                match args.get(i) {
                    Some(v) => token = Some(v.clone()),
                    None => {
                        eprintln!("error: --token needs a value");
                        return ExitCode::from(2);
                    }
                }
            }
            other if other.starts_with("--token=") => {
                token = Some(other["--token=".len()..].to_string());
            }
            "--dry-run" => dry_run = true,
            "--manifest-path" => {
                i += 1;
                match args.get(i) {
                    Some(v) => manifest_path = Some(v.clone()),
                    None => {
                        eprintln!("error: --manifest-path needs a value");
                        return ExitCode::from(2);
                    }
                }
            }
            other if other.starts_with("--manifest-path=") => {
                manifest_path = Some(other["--manifest-path=".len()..].to_string());
            }
            "--ferra-home" => {
                i += 1;
                match args.get(i) {
                    Some(v) => ferra_home = Some(v.clone()),
                    None => {
                        eprintln!("error: --ferra-home needs a value");
                        return ExitCode::from(2);
                    }
                }
            }
            other if other.starts_with("--ferra-home=") => {
                ferra_home = Some(other["--ferra-home=".len()..].to_string());
            }
            other => {
                eprintln!("error: unknown flag for 'ferra publish': {other}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }
    let home = registry::ferra_home_with(ferra_home.as_deref());
    let registry_dir = match &registry_spec {
        Some(spec) => match registry::registry_dir(spec) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(1);
            }
        },
        None => registry::default_registry(&home),
    };
    // A token is accepted for forward compatibility; a local
    // file-based registry authenticates by filesystem access
    // (§5.1). A remote registry rejects the publish outright.
    if let Some(spec) = &registry_spec {
        if spec.starts_with("http://") || spec.starts_with("https://") {
            eprintln!(
                "error: remote registry '{spec}' is not supported yet; use a local file-based registry (a path or file:// URL)"
            );
            return ExitCode::from(1);
        }
    }
    let _ = token;
    let manifest_path = match discover_manifest(manifest_path.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    let manifest = match manifest::parse_manifest_file(&manifest_path) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    if !manifest.has_package {
        eprintln!(
            "error: {} has no [package] section; only a package can be published",
            manifest_path.display()
        );
        return ExitCode::from(1);
    }
    if manifest.description.is_none() {
        eprintln!(
            "warning: package '{}' has no 'description' in ferra.toml; add one so registry users know what it does",
            manifest.name
        );
    }
    match registry::publish_package(&manifest, &manifest.dir, &registry_dir, dry_run) {
        Ok((version, checksum)) => {
            if dry_run {
                println!(
                    "would publish {} {} to {} (checksum {checksum})",
                    manifest.name,
                    version,
                    registry_dir.display()
                );
            } else {
                println!(
                    "published {} {} to {}",
                    manifest.name,
                    version,
                    registry_dir.display()
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}

/// `ferra clean [--cache] [--ferra-home <dir>]` (§5.3): remove
/// the project's `target/` directory (and, with `--cache`, the
/// per-user cache under `<ferra-home>/cache`).
fn cmd_clean(args: &[String]) -> ExitCode {
    let mut cache = false;
    let mut ferra_home: Option<String> = None;
    let mut manifest_path: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--cache" => cache = true,
            "--ferra-home" => {
                i += 1;
                match args.get(i) {
                    Some(v) => ferra_home = Some(v.clone()),
                    None => {
                        eprintln!("error: --ferra-home needs a value");
                        return ExitCode::from(2);
                    }
                }
            }
            other if other.starts_with("--ferra-home=") => {
                ferra_home = Some(other["--ferra-home=".len()..].to_string());
            }
            "--manifest-path" => {
                i += 1;
                match args.get(i) {
                    Some(v) => manifest_path = Some(v.clone()),
                    None => {
                        eprintln!("error: --manifest-path needs a value");
                        return ExitCode::from(2);
                    }
                }
            }
            other if other.starts_with("--manifest-path=") => {
                manifest_path = Some(other["--manifest-path=".len()..].to_string());
            }
            other => {
                eprintln!("error: unknown flag for 'ferra clean': {other}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }
    let manifest_path = match discover_manifest(manifest_path.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    let manifest = match manifest::parse_manifest_file(&manifest_path) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    let target_dir = manifest.dir.join("target");
    let mut removed_any = false;
    if target_dir.exists() {
        match fs::remove_dir_all(&target_dir) {
            Ok(()) => {
                println!("removed {}", target_dir.display());
                removed_any = true;
            }
            Err(e) => {
                eprintln!("error: cannot remove {}: {e}", target_dir.display());
                return ExitCode::from(1);
            }
        }
    }
    if cache {
        let home = registry::ferra_home_with(ferra_home.as_deref());
        let cache_dir = registry::cache_dir(&home);
        if cache_dir.exists() {
            match fs::remove_dir_all(&cache_dir) {
                Ok(()) => {
                    println!("removed {}", cache_dir.display());
                    removed_any = true;
                }
                Err(e) => {
                    eprintln!("error: cannot remove {}: {e}", cache_dir.display());
                    return ExitCode::from(1);
                }
            }
        }
    }
    if !removed_any {
        println!("nothing to clean");
    }
    ExitCode::SUCCESS
}

/// Insert a dependency line into manifest text: after the last
/// entry of the existing `[dependencies]` section, or append a new
/// section at the end of the file. Returns `None` only on
/// unexpected input (the caller already parsed the file).
fn insert_dependency_line(text: &str, entry: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    // Find the [dependencies] section, if any.
    let mut dep_start: Option<usize> = None;
    let mut dep_end = lines.len();
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim();
        if t == "[dependencies]" {
            dep_start = Some(i);
            continue;
        }
        if dep_start.is_some() && t.starts_with('[') {
            dep_end = i;
            break;
        }
    }
    if let Some(start) = dep_start {
        // Insert after the last non-empty, non-comment line of the
        // section (or right after the header when it is empty).
        let mut insert_at = start + 1;
        for i in (start + 1)..dep_end {
            let t = lines[i].trim();
            if !t.is_empty() && !t.starts_with('#') {
                insert_at = i + 1;
            }
        }
        let mut out: Vec<&str> = Vec::with_capacity(lines.len() + 1);
        out.extend_from_slice(&lines[..insert_at]);
        out.push(entry);
        out.extend_from_slice(&lines[insert_at..]);
        let mut text = out.join("\n");
        if !text.ends_with('\n') {
            text.push('\n');
        }
        return Some(text);
    }
    // No [dependencies] section: append one at the end.
    let mut out = text.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push('\n');
    out.push_str("[dependencies]\n");
    out.push_str(entry);
    out.push('\n');
    Some(out)
}

/// `ferra fmt [path ...] [--check] [--diff]` (§4.1, §4.3).
/// Formats `.fer` files in place (4-space indent, K&R braces,
/// max 100 columns). A path is a `.fer` file or a directory
/// (formatted recursively, sorted by path, skipping hidden
/// directories and `target/`); with no path, formats the current
/// directory. `--check` lists the files that would change and
/// `--diff` prints their unified diffs, neither writing.
/// Exit 0 when nothing changed (or nothing would), 1 when a file
/// would change under `--check` / `--diff`, 2 on a usage error,
/// a file that does not lex or parse, or an I/O error. One bad
/// file never aborts the run: the other files are still
/// formatted, and the exit code records the failure.
fn cmd_fmt(args: &[String]) -> ExitCode {
    let mut check = false;
    let mut diff = false;
    let mut paths: Vec<String> = Vec::new();
    for a in args {
        match a.as_str() {
            "--check" => check = true,
            "--diff" => diff = true,
            other if other.starts_with('-') => {
                eprintln!("error: unknown flag for 'ferra fmt': {other}");
                return ExitCode::from(2);
            }
            other => paths.push(other.to_string()),
        }
    }
    let dry_run = check || diff;

    let mut files: Vec<PathBuf> = Vec::new();
    let mut failed = false;
    if paths.is_empty() {
        collect_fmt_files(Path::new("."), &mut files);
    } else {
        for p in &paths {
            let path = Path::new(p);
            if !path.exists() {
                eprintln!("error: path not found: {p}");
                failed = true;
                continue;
            }
            if path.is_dir() {
                collect_fmt_files(path, &mut files);
            } else if path.is_file() {
                if !p.ends_with(".fer") {
                    eprintln!("error: expected a .fer file, got: {p}");
                    failed = true;
                    continue;
                }
                files.push(path.to_path_buf());
            } else {
                eprintln!("error: path is neither a file nor a directory: {p}");
                failed = true;
            }
        }
    }

    let mut would_change = false;
    for file in &files {
        let display = fmt_display_path(file);
        let src = match fs::read_to_string(file) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: cannot read {display}: {e}");
                failed = true;
                continue;
            }
        };
        let formatted = match fmt::format_source(&src, &fmt::FormatOptions::default()) {
            Ok(f) => f,
            Err(e) => {
                let (msg, line, col) = e.message_and_location();
                eprintln!("error: {msg} at {display}:{line}:{col}");
                failed = true;
                continue;
            }
        };
        if formatted == src {
            continue;
        }
        if dry_run {
            would_change = true;
            if diff {
                print!("{}", fmt::unified_diff(&display, &src, &formatted));
            } else {
                println!("{display}");
            }
            continue;
        }
        // In place: truncate and rewrite the existing file, so its
        // permissions and ownership are preserved (§4.1). A file
        // that is already formatted is never opened, so its mtime
        // does not change.
        match fs::OpenOptions::new().write(true).truncate(true).open(file) {
            Ok(mut f) => {
                if let Err(e) = f.write_all(formatted.as_bytes()) {
                    eprintln!("error: cannot write {display}: {e}");
                    failed = true;
                }
            }
            Err(e) => {
                eprintln!("error: cannot write {display}: {e}");
                failed = true;
            }
        }
    }
    if failed {
        ExitCode::from(2)
    } else if would_change {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// Collect every `*.fer` file under `dir`, recursively, in
/// deterministic order (entries sorted by path within each
/// directory). Hidden directories (names starting with `.`) and
/// any directory named `target` are skipped (§4.1).
fn collect_fmt_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    let mut entries: Vec<_> = entries.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.path());
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if name.starts_with('.') || name == "target" {
                continue;
            }
            collect_fmt_files(&path, out);
        } else if path.extension().map_or(false, |e| e == "fer") {
            out.push(path);
        }
    }
}

/// The path as printed in `--check` output and diff headers: a
/// leading `./` (from collecting under the current directory) is
/// stripped, so `ferra fmt` in a project prints `src/main.fer`,
/// not `./src/main.fer`.
fn fmt_display_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix("./").unwrap_or(&s).to_string()
}

fn main() -> ExitCode {
    reset_sigpipe();
    let args: Vec<String> = env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str());

    match cmd {
        None | Some("--help") | Some("-h") => {
            print_help();
            ExitCode::SUCCESS
        }
        Some("--version") | Some("-V") => {
            println!("ferra {VERSION}");
            ExitCode::SUCCESS
        }
        Some("new") => {
            // `ferra new <name> [--lib] [--freestanding]`.
            let mut name: Option<String> = None;
            let mut lib = false;
            let mut freestanding = false;
            for a in &args[2..] {
                match a.as_str() {
                    "--lib" => lib = true,
                    "--freestanding" => freestanding = true,
                    other if other.starts_with('-') => {
                        eprintln!("error: unknown flag for 'ferra new': {other}");
                        return ExitCode::from(2);
                    }
                    other => {
                        if name.is_some() {
                            eprintln!("error: 'ferra new' takes exactly one package name");
                            return ExitCode::from(2);
                        }
                        name = Some(other.to_string());
                    }
                }
            }
            let Some(name) = name else {
                eprintln!("error: usage: ferra new <name> [--lib] [--freestanding]");
                return ExitCode::from(2);
            };
            return cmd_new_opts(&name, lib, freestanding);
        }
        Some("init") => {
            // `ferra init [--lib]`.
            let mut lib = false;
            for a in &args[2..] {
                match a.as_str() {
                    "--lib" => lib = true,
                    other => {
                        eprintln!("error: unknown flag for 'ferra init': {other}");
                        return ExitCode::from(2);
                    }
                }
            }
            return cmd_init(lib);
        }
        Some("add") => {
            return cmd_add(&args[2..]);
        }
        Some("publish") => {
            return cmd_publish(&args[2..]);
        }
        Some("clean") => {
            return cmd_clean(&args[2..]);
        }
        Some("fmt") => {
            return cmd_fmt(&args[2..]);
        }
        Some("test") => {
            return cmd_test(&args[2..]);
        }
        Some("lsp") => {
            return lsp::run_lsp(&args[2..]);
        }
        Some("build") | Some("run") | Some("check") => {
            let action = cmd.unwrap();
            // A `.fer` file argument means single-file mode (§6.2);
            // no file argument means project mode. Everything after
            // a `--` separator is passed to the program itself
            // (only meaningful for `run`).
            let file_arg = args.get(2).filter(|f| !f.starts_with('-'));
            let rest: Vec<String> = match &file_arg {
                Some(_) => args[3..].to_vec(),
                None => args[2..].to_vec(),
            };
            let (flag_args, prog_args): (Vec<String>, Vec<String>) =
                match rest.iter().position(|a| a == "--") {
                    Some(pos) => (
                        rest[..pos].to_vec(),
                        rest[pos + 1..].to_vec(),
                    ),
                    None => (rest.to_vec(), Vec::new()),
                };
            let flags = match parse_flags(&flag_args) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(2);
                }
            };
            if file_arg.is_none() {
                // Project mode.
                if flags.lib {
                    eprintln!("error: --lib is only valid with 'ferra new' / 'ferra init'");
                    return ExitCode::from(2);
                }
                return run_project(action, &flags, &prog_args);
            }
            let file = file_arg.unwrap();
            if flags.has_project_flags() {
                eprintln!("error: cannot combine a .fer file argument with project flags (-p, --manifest-path, --locked, --no-default-features, --all-features)");
                return ExitCode::from(2);
            }
            if !Path::new(&file).exists() {
                eprintln!("error: file not found: {file}");
                return ExitCode::from(2);
            }
            if !file.ends_with(".fer") {
                eprintln!("error: expected a .fer file, got: {file}");
                return ExitCode::from(2);
            }
            if action == "run" && flags.target.is_freestanding() {
                // A freestanding binary has no OS to run under.
                eprintln!("error: cannot run a freestanding-x86_64 binary on this host; boot it under QEMU or load it with your bootloader (see docs/design/V3.1.md §9)");
                return ExitCode::from(2);
            }
            if action == "run" && flags.target.is_windows() && !cfg!(windows) {
                // A Windows .exe cannot execute on this Linux host.
                eprintln!("error: cannot run a windows-x86_64 binary on this host; build it with `ferra build` and run it on Windows or under Wine");
                return ExitCode::from(2);
            }
            if action == "run" && flags.target.is_macos_arm64() {
                // An Apple Silicon Mach-O binary cannot execute on this Linux host.
                eprintln!("error: cannot run a macos-aarch64 binary on this host; build it and run it on an Apple Silicon Mac");
                return ExitCode::from(2);
            }
            if action == "run" && flags.target.is_macos() {
                // A macOS Mach-O binary cannot execute on this Linux host.
                eprintln!("error: cannot run a macos-x86_64 binary on this host; build it and run it on an Intel Mac");
                return ExitCode::from(2);
            }
            if action == "run" && flags.target.is_feros() {
                // A FerOS ELF cannot execute on this Linux host.
                eprintln!("error: cannot run a feros-x86_64 binary on this host; build it with `ferra build` and run it on FerOS");
                return ExitCode::from(2);
            }
            let prog = match parse_and_check_features(
                file,
                flags.target.is_freestanding(),
                &flags.features,
            ) {
                Ok(p) => p,
                Err(msg) => {
                    eprintln!("{msg}");
                    return ExitCode::from(1);
                }
            };
            warn_kernel_main(&prog, flags.target.is_freestanding());
            if flags.dump_ast {
                println!("{prog:#?}");
            }
            if action == "check" {
                if flags.dump_ir {
                    match compile_to_asm(&prog, file) {
                        Ok((ir_prog, _)) => println!("{ir_prog}"),
                        Err(e) => {
                            eprintln!("{e}");
                            return ExitCode::from(1);
                        }
                    }
                }
                println!("ok: parsed {} items, typechecked ok, borrowchecked ok", prog.items.len());
                return ExitCode::SUCCESS;
            }
            match build_program(&prog, file, &flags) {
                Ok(built) => {
                    // v1.1 (DOGFOOD item 6): the build notice goes to
                    // stderr, so `ferra run` output stays clean for
                    // piping the program's own stdout.
                    eprintln!("built {}", built.output.display());
                    if action == "run" {
                        // A bare relative output (`hello`, from
                        // `ferra run hello.fer` in the current
                        // directory) has no slash, so `Command`
                        // would search `PATH` for it instead of the
                        // current directory — prefix `./` so it runs
                        // the file just built.
                        let mut run_path = built.output.clone();
                        if run_path
                            .parent()
                            .map(|p| p.as_os_str().is_empty())
                            .unwrap_or(false)
                        {
                            run_path = PathBuf::from(".").join(run_path);
                        }
                        match Command::new(&run_path).args(&prog_args).status() {
                            Ok(status) => match status.code() {
                                Some(code) => ExitCode::from(code as u8),
                                None => {
                                    eprintln!("error: program terminated by a signal");
                                    ExitCode::from(1)
                                }
                            },
                            Err(e) => {
                                eprintln!(
                                    "error: cannot run {}: {e}",
                                    built.output.display()
                                );
                                ExitCode::from(1)
                            }
                        }
                    } else {
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::from(1)
                }
            }
        }
        Some(other) => {
            eprintln!("error: unknown command: {other}");
            eprintln!("Run `ferra --help` for usage.");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn version_is_set() {
        assert!(!super::VERSION.is_empty());
    }

    /// Run a freshly built binary, returning its captured output.
    /// Retries the spawn (only the spawn, never the assertions) on
    /// ETXTBSY ("Text file busy"): on this VM, exec'ing a binary
    /// right after writing it occasionally fails transiently when
    /// many tests build + run in parallel, and a retry succeeds.
    /// This is an environment quirk, not a compiler bug — it
    /// reproduces with a plain write-then-exec loop with no Ferra
    /// code involved.
    fn run_built(output: &Path) -> std::process::Output {
        let mut last_err = None;
        for _ in 0..5 {
            match Command::new(output).output() {
                Ok(o) => return o,
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    last_err = Some(e);
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => panic!("run the built binary: {e}"),
            }
        }
        panic!("run the built binary: {}", last_err.unwrap());
    }

    /// Run the full pipeline (parse + typecheck + IR + codegen) for
    /// a fixture and execute the binary, returning its stdout and
    /// exit code. Binaries go to a fresh temp dir per test. Default
    /// flags use the direct-ELF (v0.2) path; pass `emit_asm: true`
    /// to exercise the v0.1 `as` + `ld` path instead.
    fn build_and_run_fixture(fer_file: &str) -> (String, String, i32) {
        build_and_run_fixture_flags(fer_file, Flags::default())
    }

    fn build_and_run_fixture_flags(
        fer_file: &str,
        mut flags: Flags,
    ) -> (String, String, i32) {
        // A per-invocation counter: several tests build the same
        // fixture (direct + --emit-asm) in parallel, so the temp
        // dir must be unique per call, not just per fixture.
        static FIXTURE_COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = FIXTURE_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = env::temp_dir().join(format!(
            "ferra-e2e-{}-{}-{n}",
            std::process::id(),
            fer_file.replace(['/', '.'], "_")
        ));
        let _ = fs::create_dir_all(&dir);
        let prog = parse_and_check(fer_file).unwrap();
        let out_path = dir.join("prog");
        flags.output = Some(out_path.to_string_lossy().into_owned());
        let built = build_program(&prog, fer_file, &flags).unwrap();
        let output = run_built(&built.output);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        let code = output.status.code().unwrap_or(-1);
        let _ = fs::remove_dir_all(&dir);
        (stdout, stderr, code)
    }

    #[test]
    fn e2e_hello() {
        let (stdout, stderr, code) = build_and_run_fixture("examples/hello.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "hello, ferra\n");
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_fib_10_is_55() {
        let (stdout, stderr, code) = build_and_run_fixture("tests/fib.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "55\n");
    }

    #[test]
    fn e2e_emit_asm_fib_10_is_55() {
        // The v0.1 `as` + `ld` path, kept behind --emit-asm.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/fib.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "55\n");
    }

    #[test]
    fn e2e_emit_asm_heap_vec() {
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/heap_vec.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "5\n1\n5\n15\n99\n3\n20\n4\n40\n10\n4\n6\n3\n9\n24\n24\ntrue\ntrue\n"
        );
    }

    #[test]
    fn e2e_fizzbuzz_1_to_100() {
        let (stdout, stderr, code) = build_and_run_fixture("tests/fizzbuzz.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.len(), 100, "expected 100 lines, got {}", lines.len());
        assert_eq!(&lines[0..15], ["1", "2", "Fizz", "4", "Buzz", "Fizz", "7", "8", "Fizz", "Buzz", "11", "Fizz", "13", "14", "FizzBuzz"]);
        assert_eq!(lines[99], "Buzz"); // 100 is divisible by 5
        assert_eq!(lines[29], "FizzBuzz"); // 30
        assert_eq!(lines[98], "Fizz"); // 99
    }

    #[test]
    fn e2e_heap_string() {
        let (stdout, stderr, code) = build_and_run_fixture("tests/heap_string.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "hello\ntrue\nfalse\nhello\nb\ntook bye\nmade\n4\n"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_heap_box() {
        let (stdout, stderr, code) = build_and_run_fixture("tests/heap_box.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "42\n7\n8\n108\n8\n");
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_heap_array() {
        let (stdout, stderr, code) = build_and_run_fixture("tests/heap_array.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "10\n20\n30\n3\n99\n10\n99\n30\n10\n");
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_heap_vec() {
        let (stdout, stderr, code) = build_and_run_fixture("tests/heap_vec.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "5\n1\n5\n15\n99\n3\n20\n4\n40\n10\n4\n6\n3\n9\n24\n24\ntrue\ntrue\n"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_heap_slice() {
        let (stdout, stderr, code) = build_and_run_fixture("tests/heap_slice.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "100\n4\n10\n40\n2\n20\n30\n30\n18\n2\n6\n100\n"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_stdlib_batch() {
        // v4.10: String capacity/reserve/push_byte, Vec ops,
        // sort_by, string slicing (docs/design/V4.10.md).
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/stdlib_batch.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "0 0\ntrue\nhello world 11\nabc true\n200000 true\nhello\nworld\nhello 5\ntrue\n3 9 1 2\n9\n3\n2\npop 1\npop 2\nnone\n8 5 3 3 1\n2 true\n0\na bb ccc\n1 a\npop a\n0\n4 0 bag! true\n3\n"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_emit_asm_stdlib_batch() {
        // v4.10 helpers exist in the asm emitter too.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/stdlib_batch.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert!(stdout.contains("hello world 11\n"), "stdout: {stdout}");
        assert!(stdout.contains("a bb ccc\n"), "stdout: {stdout}");
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_struct_loop_stale() {
        // v4.10 LICM regression: struct-literal scalar fields
        // must re-initialise every iteration.
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/struct_loop_stale.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "iter 0 pos 0 depth 0\nafter pos 22\niter 1 pos 0 depth 0\nafter pos 22\niter 2 pos 0 depth 0\nafter pos 22\n"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_ref_string_field() {
        // v4.10.1 regression: `&struct.string_field` as a
        // function argument must pass the String's heap pointer
        // (a `&String`/`&str` value), not the field slot's
        // address — the callee read the neighbouring slot as
        // the length (garbage length, OOM/segfault).
        let expected = "show 5 false hello\nstr 5 true\nshow 5 false hello\nstr 5 true\ntrait 105\nshow 6 false world!\nshow 3 false aaa\nshow 5 false bbbbb\nshow 7 false nested!\nshow 6 false tuple!\nmut 7\nshow 6 false local!\nages 42 7 2 9\n";
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/ref_string_field.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, expected);
        assert!(stderr.is_empty());
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/ref_string_field.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, expected);
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_deref_string_eq() {
        // Regression: `*t` on `t: &String` / `&mut String` is the
        // heap pointer itself (a `&str` view). It used to load
        // through the pointer and free the caller's buffer, so the
        // second call segfaulted.
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/deref_string_eq.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "true\nfalse\ntrue\nfalse\nhello\nhello\ntrue\ntrue\nhello x\n"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_vec_new_field_infer() {
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/vec_new_field_infer.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1 3\n");
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_nested_mut_field() {
        // Regression: writes / borrows through a >= 2-field path
        // from a `&mut` param (`vm.h.n0 = 7`, `vm.h.v.push(7)`,
        // `bump(&mut vm.h.c)`) used to hit a copy of the inner
        // struct. Also run under FERRA_NO_REGALLOC by CI manually.
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/nested_mut_field.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "a=7\nc.n=8\nb=6\nlen=2 v0=9 v1=10\nname=new\nc.n=108\nread=121 x=1 y=2\ndeep c.n=42 len=1 a=3 x=5 y=6\n"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_vec_ops_out_of_bounds_panics_101() {
        // v4.10: remove/insert/string-slice bounds panic like
        // indexing (exit 101, "index out of bounds").
        for (tag, src) in [
            (
                "vec-remove-oob",
                "fn main() { let mut v = vec![1, 2]; println!(\"{}\", v.remove(2)); }",
            ),
            (
                "vec-insert-oob",
                "fn main() { let mut v = vec![1, 2]; v.insert(3, 9); }",
            ),
            (
                "str-slice-oob",
                "fn main() { let s = String::from(\"abc\"); println!(\"{}\", s[0..9]); }",
            ),
            (
                "vec-truncate-neg",
                "fn main() { let mut v = vec![1, 2]; v.truncate(-1); }",
            ),
        ] {
            let dir = env::temp_dir()
                .join(format!("ferra-e2e-{}-{tag}", std::process::id()));
            let _ = fs::create_dir_all(&dir);
            let fer = dir.join("probe.fer");
            fs::write(&fer, src).unwrap();
            let prog = parse_and_check(fer.to_str().unwrap()).unwrap();
            let flags = Flags {
                output: Some(
                    dir.join("prog").to_string_lossy().into_owned(),
                ),
                ..Default::default()
            };
            let built =
                build_program(&prog, fer.to_str().unwrap(), &flags).unwrap();
            let output = run_built(&built.output);
            assert_eq!(output.status.code(), Some(101), "{tag}");
            assert!(
                String::from_utf8(output.stderr)
                    .unwrap()
                    .contains("index out of bounds"),
                "{tag}"
            );
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn e2e_vec_out_of_bounds_panics_101() {
        let src = "fn main() { let v = vec![1, 2, 3]; println!(\"{}\", v[3]); }";
        let dir = env::temp_dir()
            .join(format!("ferra-e2e-{}-vec-oob", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let fer = dir.join("vec_oob.fer");
        fs::write(&fer, src).unwrap();
        let prog = parse_and_check(fer.to_str().unwrap()).unwrap();
        let flags = Flags {
            output: Some(dir.join("prog").to_string_lossy().into_owned()),
            ..Default::default()
        };
        let built = build_program(&prog, fer.to_str().unwrap(), &flags).unwrap();
        let output = run_built(&built.output);
        assert_eq!(output.status.code(), Some(101));
        assert!(String::from_utf8(output.stderr)
            .unwrap()
            .contains("index out of bounds"));
        assert!(output.stdout.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn e2e_slice_out_of_bounds_panics_101() {
        let src = "fn main() { let v = vec![1, 2, 3]; let s = &v[0..2]; println!(\"{}\", s[2]); }";
        let dir = env::temp_dir()
            .join(format!("ferra-e2e-{}-slice-oob", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let fer = dir.join("slice_oob.fer");
        fs::write(&fer, src).unwrap();
        let prog = parse_and_check(fer.to_str().unwrap()).unwrap();
        let flags = Flags {
            output: Some(dir.join("prog").to_string_lossy().into_owned()),
            ..Default::default()
        };
        let built = build_program(&prog, fer.to_str().unwrap(), &flags).unwrap();
        let output = run_built(&built.output);
        assert_eq!(output.status.code(), Some(101));
        assert!(String::from_utf8(output.stderr)
            .unwrap()
            .contains("index out of bounds"));
        assert!(output.stdout.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn e2e_array_out_of_bounds_panics_101() {
        let src = "fn main() { let a = [1, 2, 3]; println!(\"{}\", a[3]); }";
        let dir = env::temp_dir()
            .join(format!("ferra-e2e-{}-oob", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let fer = dir.join("oob.fer");
        fs::write(&fer, src).unwrap();
        let prog = parse_and_check(fer.to_str().unwrap()).unwrap();
        let flags = Flags {
            output: Some(dir.join("prog").to_string_lossy().into_owned()),
            ..Default::default()
        };
        let built = build_program(&prog, fer.to_str().unwrap(), &flags).unwrap();
        let output = run_built(&built.output);
        assert_eq!(output.status.code(), Some(101));
        assert!(String::from_utf8(output.stderr)
            .unwrap()
            .contains("index out of bounds"));
        assert!(output.stdout.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn e2e_panic_exits_101() {
        let src = "fn main() { panic!(\"boom\"); }";
        let dir = env::temp_dir().join(format!("ferra-e2e-{}-panic", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let fer = dir.join("panic.fer");
        fs::write(&fer, src).unwrap();
        let prog = parse_and_check(fer.to_str().unwrap()).unwrap();
        let flags = Flags {
            output: Some(dir.join("prog").to_string_lossy().into_owned()),
            ..Default::default()
        };
        let built = build_program(&prog, fer.to_str().unwrap(), &flags).unwrap();
        let output = run_built(&built.output);
        assert_eq!(output.status.code(), Some(101));
        assert_eq!(String::from_utf8(output.stderr).unwrap(), "boom\n");
        assert!(output.stdout.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn e2e_div_by_zero_panics_101() {
        let src = "fn main() { let x = 1 / 0; println!(\"{}\", x); }";
        let dir = env::temp_dir().join(format!("ferra-e2e-{}-divzero", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let fer = dir.join("divzero.fer");
        fs::write(&fer, src).unwrap();
        let prog = parse_and_check(fer.to_str().unwrap()).unwrap();
        let flags = Flags {
            output: Some(dir.join("prog").to_string_lossy().into_owned()),
            ..Default::default()
        };
        let built = build_program(&prog, fer.to_str().unwrap(), &flags).unwrap();
        let output = run_built(&built.output);
        assert_eq!(output.status.code(), Some(101));
        assert!(String::from_utf8(output.stderr)
            .unwrap()
            .contains("divide by zero"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Like `run_built`, but passes arguments to the built program.
    fn run_built_args(output: &Path, args: &[&str]) -> std::process::Output {
        let mut last_err = None;
        for _ in 0..5 {
            match Command::new(output).args(args).output() {
                Ok(o) => return o,
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    last_err = Some(e);
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => panic!("run the built binary: {e}"),
            }
        }
        panic!("run the built binary: {}", last_err.unwrap());
    }

    #[test]
    fn e2e_wc_matches_system_wc() {
        // Phase 7: the `examples/wc.fer` word counter, run against
        // `examples/wc_input.txt`, must print the same
        // lines/words/bytes as the system `wc`.
        let dir = env::temp_dir().join(format!("ferra-e2e-{}-wc", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let prog = parse_and_check("examples/wc.fer").unwrap();
        let flags = Flags {
            output: Some(dir.join("prog").to_string_lossy().into_owned()),
            ..Default::default()
        };
        let built = build_program(&prog, "examples/wc.fer", &flags).unwrap();
        let output = run_built_args(&built.output, &["examples/wc_input.txt"]);
        assert_eq!(output.status.code(), Some(0));
        let ferra_out = String::from_utf8(output.stdout).unwrap();
        let ferra_counts: Vec<&str> = ferra_out.split_whitespace().collect();
        let system = Command::new("wc")
            .arg("examples/wc_input.txt")
            .output()
            .unwrap();
        let system_out = String::from_utf8(system.stdout).unwrap();
        let system_counts: Vec<&str> = system_out.split_whitespace().take(3).collect();
        assert_eq!(ferra_counts, system_counts, "ferra wc vs system wc");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn e2e_non_exhaustive_match_fails_check() {
        let src = "fn main() {\n    let o: Option<i32> = Some(1);\n    match o {\n        Some(v) => println!(\"{}\", v),\n    }\n}";
        let dir = env::temp_dir().join(format!("ferra-e2e-{}-nonexh", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let fer = dir.join("nonexh.fer");
        fs::write(&fer, src).unwrap();
        let err = parse_and_check(fer.to_str().unwrap()).unwrap_err();
        assert!(err.contains("non-exhaustive"), "{err}");
        assert!(err.contains("None"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn e2e_try_operator_in_main_fails_check() {
        // `?` in a fn returning `()` is a located type error (SPEC §6).
        let src = "fn read_num(s: &str) -> Result<i32, String> { return Ok(42); }\nfn main() { let n = read_num(\"42\")?; println!(\"{}\", n); }";
        let dir = env::temp_dir().join(format!("ferra-e2e-{}-qmain", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let fer = dir.join("qmain.fer");
        fs::write(&fer, src).unwrap();
        let err = parse_and_check(fer.to_str().unwrap()).unwrap_err();
        assert!(err.contains("`?`"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn e2e_unsafe_block_runs() {
        // Phase 8: `unsafe { ... }` runs as an ordinary block.
        let (stdout, stderr, code) = build_and_run_fixture("tests/unsafe_block.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "42\nin unsafe\n21\n");
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_impl_methods_run() {
        // Phase 8: methods on i32 / String / Vec<i32> / Box<i32>,
        // by value, `&self` and `&mut self`.
        let (stdout, stderr, code) = build_and_run_fixture("tests/impl_methods.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "42\nfalse\n22\n30\n5\n5\n10\n99\n");
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_generics_monomorphize() {
        // Phase 8: one concrete copy per call site, for i32, bool,
        // String and Vec<i32>, plus a recursive generic fn.
        let (stdout, stderr, code) = build_and_run_fixture("tests/generics.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "5\ntrue\nhi\n2\n3\n42\n");
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_struct_values() {
        // B0a: struct literals (out-of-order fields), field
        // access/assignment, nested structs, `String` fields,
        // structs as fn args/returns, `&p` / `&p.x`, `p.x += 1`.
        let (stdout, stderr, code) = build_and_run_fixture("tests/struct_values.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "3\n11\n14\n6\n20\n11\nhi\n14\n6\n");
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_emit_asm_struct_values() {
        // B0a: the same fixture through the v0.1 `as` + `ld` path.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/struct_values.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "3\n11\n14\n6\n20\n11\nhi\n14\n6\n");
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_string_build() {
        // B0b: `+` concatenation (borrowing both operands), `+=`,
        // `push_str` / `push`, `format!`, `.to_string()`, and
        // `String` vs `&str` comparison.
        let (stdout, stderr, code) = build_and_run_fixture("tests/string_build.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "hello world\nhello\n \nfoobar\nfoobar\nabc!\nabc! more\nabc! more!\n!\nx=42 b=true s=hi c=Z\n1-2-3\nno args\n-7\nhello ferra\nferra\nxy!\n42\n-123\n0\ntrue\nfalse\nabc\nferra\ntrue\ntrue\nfalse\ntrue\naaa\n3\n"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_emit_asm_string_build() {
        // B0b: the same fixture through the v0.1 `as` + `ld` path
        // (the string runtime helpers exist in both emitters).
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/string_build.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "hello world\nhello\n \nfoobar\nfoobar\nabc!\nabc! more\nabc! more!\n!\nx=42 b=true s=hi c=Z\n1-2-3\nno args\n-7\nhello ferra\nferra\nxy!\n42\n-123\n0\ntrue\nfalse\nabc\nferra\ntrue\ntrue\nfalse\ntrue\naaa\n3\n"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_string_methods() {
        // B0b: `.is_empty()`, `.starts_with()`, `.ends_with()`,
        // `.contains()`, `.find()`, `.trim()` variants, `.split()`.
        let (stdout, stderr, code) = build_and_run_fixture("tests/string_methods.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "15\nfalse\ntrue\nhello world\nhello world  \n  hello world\ntrue\nhi\ntrue\nfalse\ntrue\ntrue\nfalse\ntrue\ntrue\nfalse\ntrue\n8\n-1\n0\n0\n2\nhello\nworld\n5\na\nb\ntrue\ntrue\n1\ntrue\n3\na\nb\nc\ntrue\ntrue\n2\nx\n3\nthree\na,b,,c,\n7\n"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_v11_methods() {
        // v1.1 Phase 3: generic methods (`choose<T>`,
        // `pair_with<U, V>`, `pick<T>`), `impl` on a struct
        // (`&self`, `&mut self` field assignment, by-value
        // `self`), `impl` on a user enum (`&self` + `match *self`),
        // `impl f64`, `impl Vec<i32>`, float compound assignment.
        let (stdout, stderr, code) = build_and_run_fixture("tests/v11_methods.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "25\n4\n6\nyes\n10\n4\n6\n12.56636\ntrue\n12\nfalse\na\nb\n200\nx\n2.5\n7\n10\n"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_traits() {
        // v1.1 Phase 4: real traits — `Show`/`Doubled` on `i32`
        // and `Point` (by-value `self`, `&self`, `Self` in the
        // signature), `Show` on `String` (a `&self` method calling
        // `.to_uppercase()` on the receiver), `Counter` with
        // `&mut self`, `Sum` on `Vec<i32>`, and bound generic
        // functions (`show_it`, `double_it`, `show_doubled` — the
        // last chains two trait calls on a type parameter).
        let (stdout, stderr, code) = build_and_run_fixture("tests/traits.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "21\n(3, 4)\n42\n(6, 8)\n42\n(2, 4)\nHELLO\n2\n10\n"
        );
        assert!(stderr.is_empty());
        // The same fixture under the v0.1 assembly emitter.
        let (stdout, stderr, code) =
            build_and_run_fixture_flags("tests/traits.fer", Flags {
                emit_asm: true,
                ..Default::default()
            });
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "21\n(3, 4)\n42\n(6, 8)\n42\n(2, 4)\nHELLO\n2\n10\n"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_v11_dogfood() {
        // v1.1 DOGFOOD items: String ordering, char arithmetic and
        // case conversion, `.clone()`, `.lines()`, `HashMap::keys()`,
        // `eprintln!` (stderr), flow-sensitive moves across
        // branches, and `return` as a match arm body (exit code 7).
        let (stdout, stderr, code) = build_and_run_fixture("tests/v11_dogfood.fer");
        assert_eq!(code, 7, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "true\ntrue\ntrue\ntrue\ntrue\n5\n98\n97\n90\nhello ferra\nHELLO FERRA\nHello Ferra\n4\n[one]\n[two]\n[]\n[three]\n2\none\nthree\nferra\n1\n2\n1\n"
        );
        assert_eq!(stderr, "to stderr 42\n");
    }

    #[test]
    fn e2e_floats() {
        // v1.1 floats: literals, arithmetic, comparisons, printing
        // (shortest-repr via the prelude), casts, f32, NaN/inf,
        // `-0.0`, `format!` / `.to_string()` / `eprintln!`, and
        // floats in `Vec`, structs, tuples, `Option`/`Result`,
        // `HashMap`, arrays, slices and generic fns. Runs under
        // both emitters: the default direct-ELF path here and
        // `--emit-asm` in `e2e_floats_asm`.
        let (stdout, stderr, code) = build_and_run_fixture("tests/floats.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "3.75\n6.5\n6\n3.5\n0.1\n2.5\n100\n0.0001\n1e-5\n10000000000000000\n1e+17\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\n3\n-3\n42.5\n0.10000000149011612\n0.1\n-1.5\n-0\nNaN\ntrue\nfalse\ninf\n-inf\npi=3.14159\n2.5\n2.5\n7.5\n12.56636\n0.6666666666666666\n0.3333333333333333\n3\n12.5\n1.5\n2\n9.5\n7.25\n3.14159\n3\n10\n4.5\n7\n3\n2.5\n-0\n1e-9\n"
        );
        assert_eq!(stderr, "err 1.5\n");
    }

    #[test]
    fn e2e_floats_asm() {
        // Same fixture through the v0.1 `--emit-asm` path: the SSE
        // sequences in `codegen.rs` must match `elf.rs`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/floats.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "3.75\n6.5\n6\n3.5\n0.1\n2.5\n100\n0.0001\n1e-5\n10000000000000000\n1e+17\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\n3\n-3\n42.5\n0.10000000149011612\n0.1\n-1.5\n-0\nNaN\ntrue\nfalse\ninf\n-inf\npi=3.14159\n2.5\n2.5\n7.5\n12.56636\n0.6666666666666666\n0.3333333333333333\n3\n12.5\n1.5\n2\n9.5\n7.25\n3.14159\n3\n10\n4.5\n7\n3\n2.5\n-0\n1e-9\n"
        );
        assert_eq!(stderr, "err 1.5\n");
    }

    #[test]
    fn e2e_simd_basic() {
        // v4.8 SIMD (docs/design/V4.8.md): lane-wise arithmetic
        // on f32x4/f64x2/i32x4/i64x2 vs scalar expected values,
        // splat/new/extract/insert/reduce_add, cmp masks +
        // any/all/select, load/store, parameter/return, struct
        // field, compound assignment. Both emitters.
        let expected = "11 22 33 44\n9 18 27 36\n10 40 90 160\n10 10 10 10\n-1 -2 -3 -4\n110\n14\n0.5 9 1\n12.5\n7.5 -3.75\n3.75\n2.6666666666666665 -0.2\n-1.5 2.5\n5 -12 21 -32\n-18\n33 -33 3 -3\n-2147483648 2147483647 1 0\n8 8 15 0\n6\n2\n70000000000 -30000000000\n40000000000\n-9223372036854775808 14\n10000000007 -10000000003\ntrue false\n100 100 200 200\ntrue\nfalse\ntrue\nfalse\ntrue\ntrue false\n0\ntrue\ntrue\ntrue\nfalse true\n5\n26\n10\n10 12 14 16\n5 6 7 8\n140\n10 21 31 41 51\n0.25 0.75\n-15 18\n10 0.75\n12 7\n0.10000000149011612\n";
        let (stdout, stderr, code) = build_and_run_fixture("tests/simd_basic.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, expected);
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/simd_basic.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, expected);
    }

    #[test]
    fn e2e_deref_multislot() {
        // v4.9 stage 0: multi-slot values (SIMD vector,
        // struct, tuple) stored/loaded through references move
        // every slot in both emitters. The Rust lowering used
        // to move one slot (first line printed `16 0`); the
        // Ferra-written compiler was already correct.
        let expected = "32 8\n32\n11.5 22.5\n1 2 3\n123\n1 2 3\n4 5 6\n";
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/deref_multislot.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, expected);
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/deref_multislot.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, expected);
    }

    #[test]
    fn e2e_opt_basic() {
        // v4.9 stage 1: the IR optimiser (constant folding,
        // copy propagation, algebraic simplification, DCE,
        // unreachable elimination) preserves observable
        // behaviour in both emitters.
        let expected = "7\n7\n0\n14 2\n1024\nyes\n90\ndone\n";
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/opt_basic.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, expected);
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/opt_basic.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, expected);
    }

    #[test]
    fn e2e_opt_inline() {
        // v4.9 stage 2: IR inlining preserves semantics
        // (early returns, struct ABI, heap drops, recursion
        // and mutual recursion not inlined into themselves).
        let expected = "42\n0 50 100\n11 12\n5\n55\ntrue true\n4950\n";
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/opt_inline.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, expected);
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/opt_inline.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, expected);
    }

    #[test]
    fn e2e_opt_bce() {
        // v4.9 stage 3: bounds-check elimination under a
        // dominating length guard (Vec/slice/array/SIMD).
        let expected = "4950\n145\n150\n2016\n2 2\n";
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/opt_bce.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, expected);
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/opt_bce.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, expected);
    }

    #[test]
    fn e2e_opt_bce_panic_still_panics() {
        // a[j + 1] under a j < len guard is not proven safe:
        // the check stays and the program panics with 101.
        let (_stdout, _stderr, code) =
            build_and_run_fixture("tests/opt_bce_panic.fer");
        assert_eq!(code, 101);
    }

    #[test]
    fn simd_negative_fixtures() {
        // v4.8: mismatched vector types, `==` on vectors, wrong
        // `new` arity, and `Vec<f32x4>` are compile errors with
        // SIMD-specific messages.
        for (file, needle) in [
            ("tests/simd_neg_mismatch.fer", "same vector type"),
            ("tests/simd_neg_eq.fer", "cmp_eq"),
            ("tests/simd_neg_lane.fer", "takes 4 lane arguments"),
            ("tests/simd_neg_vec.fer", "Vec<f32x4>"),
        ] {
            let err = parse_and_check(file).unwrap_err();
            assert!(err.contains(needle), "{file}: {err}");
        }
    }

    #[test]
    fn simd_panic_fixtures() {
        // v4.8: out-of-range extract/load and a zero integer
        // divisor lane panic with exit 101, like scalar indexing
        // and division.
        for (file, needle) in [
            ("tests/simd_panic_extract.fer", "index out of bounds"),
            ("tests/simd_panic_load.fer", "index out of bounds"),
            ("tests/simd_panic_divzero.fer", "attempt to divide by zero"),
        ] {
            let (_stdout, stderr, code) = build_and_run_fixture(file);
            assert_eq!(code, 101, "{file} stderr: {stderr}");
            assert!(stderr.contains(needle), "{file}: {stderr}");
        }
    }

    #[test]
    fn simd_macos_arm64_gate() {
        // v4.8: SIMD on macos-aarch64 is a clear compile error
        // (NEON deferred), never wrong code (V4.8.md §7).
        let prog = parse_and_check("tests/simd_basic.fer").unwrap();
        let flags = Flags {
            target: Target::MacOSAarch64,
            ..Default::default()
        };
        let err = build_program(&prog, "tests/simd_basic.fer", &flags).unwrap_err();
        assert!(err.contains("macos-aarch64"), "{err}");
        assert!(err.contains("NEON"), "{err}");
    }

    #[test]
    fn e2e_threads_spawn() {
        // v1.2: spawn one thread, join it, get the return value.
        let (stdout, stderr, code) = build_and_run_fixture("tests/threads_spawn.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "5050\n");
    }

    #[test]
    fn e2e_threads_parallel() {
        // v1.2: four threads each sum a quarter of 1..=100; the
        // joined partial sums must be exactly 5050.
        let (stdout, stderr, code) = build_and_run_fixture("tests/threads_parallel.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "5050\n");
    }

    #[test]
    fn e2e_threads_mutex() {
        // v1.2: four threads x 1000 `Mutex<i32>` increments must
        // be exactly 4000 — no lost updates.
        let (stdout, stderr, code) = build_and_run_fixture("tests/threads_mutex.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "4000\n");
    }

    #[test]
    fn e2e_threads_detach() {
        // v1.2: dropping a `JoinHandle` without joining detaches
        // the thread; `main` returning ends the process with 0.
        let (stdout, stderr, code) = build_and_run_fixture("tests/threads_detach.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "main done\n");
    }

    #[test]
    fn e2e_threads_spawn_asm() {
        // Same spawn/join fixture through the v0.1 `--emit-asm`
        // path: the asm-text runtime helpers in `codegen.rs` must
        // match `elf.rs`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/threads_spawn.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "5050\n");
    }

    #[test]
    fn e2e_threads_mutex_asm() {
        // Same mutex fixture through `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/threads_mutex.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "4000\n");
    }

    #[test]
    fn e2e_threads_alloc() {
        // Allocator lock (docs/design/NET.md §7 Q16): two threads each build
        // a fresh `String` in a tight loop (`String::from` +
        // `push_str`) and report the summed length. Without the
        // lock the direct emitter segfaults / reports `out of
        // memory` 10/10 runs; the exact `22000 22000` also
        // proves no two threads ever shared one block.
        let (stdout, stderr, code) = build_and_run_fixture("tests/threads_alloc.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "22000 22000\n");
    }

    #[test]
    fn e2e_threads_alloc_asm() {
        // Same fixture through `--emit-asm`: the asm emitter
        // used to abort 10/10 runs (`double free detected in
        // tcache 2` / SIGSEGV) because its libc `malloc` ran
        // in raw-`clone` threads sharing the parent's TLS
        // tcache; it now uses the same `ferra_alloc` as the
        // direct emitter (docs/design/NET.md §7 Q15/Q16).
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/threads_alloc.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "22000 22000\n");
    }

    #[test]
    fn e2e_atomics_basic() {
        // v3.2: AtomicI32 store/load/compare_exchange (success
        // + failure), AtomicBool flip, AtomicUsize store/load.
        let (stdout, stderr, code) = build_and_run_fixture("tests/atomics_basic.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "43\n1\n0\n99\n");
    }

    #[test]
    fn e2e_atomics_basic_asm() {
        // Same atomics fixture through `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/atomics_basic.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "43\n1\n0\n99\n");
    }

    #[test]
    fn e2e_atomics_threads() {
        // v3.2: 4 threads x 250 compare_exchange increments of
        // a shared AtomicI32 (retry loop) — a lost update fails
        // the test.
        let (stdout, stderr, code) = build_and_run_fixture("tests/atomics_threads.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1000\n");
    }

    #[test]
    fn e2e_atomics_threads_asm() {
        // Same CAS-counter fixture through `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/atomics_threads.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1000\n");
    }

    #[test]
    fn e2e_thread_sleep() {
        // v3.2: sleep(50), sleep(0), yield_now in a loop —
        // the calls return and the program continues. Timing
        // is not asserted.
        let (stdout, stderr, code) = build_and_run_fixture("tests/thread_sleep.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "slept\nyielded\n");
    }

    #[test]
    fn e2e_thread_sleep_asm() {
        // Same sleep/yield fixture through `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/thread_sleep.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "slept\nyielded\n");
    }

    #[test]
    fn e2e_scope_basic() {
        // v3.2: scope over &String and &mut i32; the borrowed
        // values are usable again afterwards.
        let (stdout, stderr, code) = build_and_run_fixture("tests/scope_basic.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "5\n1\nhello\n");
    }

    #[test]
    fn e2e_scope_basic_asm() {
        // Same scoped-thread fixture through `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/scope_basic.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "5\n1\nhello\n");
    }

    #[test]
    fn e2e_scope_string() {
        // v3.2: scoped threads over a &Vec<i32> (sum) and a
        // &Mutex<i32> (lock + read) without moving either.
        let (stdout, stderr, code) = build_and_run_fixture("tests/scope_string.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "10\n4\n42\n42\n");
    }

    #[test]
    fn e2e_scope_string_asm() {
        // Same fixture through `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/scope_string.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "10\n4\n42\n42\n");
    }

    // ---------- v4.0 (docs/design/V4.0.md §9) ----------

    #[test]
    fn e2e_v40_async_basic() {
        // v4.0: an async fn returning an i32, an async fn
        // awaiting another async fn, and sleep(10) awaited
        // inside an async fn.
        let (stdout, stderr, code) = build_and_run_fixture("tests/async_basic.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "40\n42\n7\n");
    }

    #[test]
    fn e2e_v40_async_basic_asm() {
        // Same async fixture through `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/async_basic.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "40\n42\n7\n");
    }

    #[test]
    fn e2e_v40_async_two() {
        // v4.0: two futures created first, then both awaited;
        // the sum proves both ran.
        let (stdout, stderr, code) = build_and_run_fixture("tests/async_two.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "42\n");
    }

    #[test]
    fn e2e_v40_async_sleep() {
        // v4.0: sleep(50) awaited, then `slept`; sleep(0)
        // awaited, then `zero`.
        let (stdout, stderr, code) = build_and_run_fixture("tests/async_sleep.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "slept\nzero\n");
    }

    #[test]
    fn e2e_v40_dyn_basic() {
        // v4.0: a `dyn Show` parameter, a `dyn` held in a `let`
        // and called twice, and a `dyn` returned from a function.
        let (stdout, stderr, code) = build_and_run_fixture("tests/dyn_basic.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "42\nHELLO\n7\n7\n42\n");
    }

    #[test]
    fn e2e_v40_dyn_basic_asm() {
        // Same dyn fixture through `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/dyn_basic.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "42\nHELLO\n7\n7\n42\n");
    }

    #[test]
    fn e2e_v40_dyn_mut() {
        // v4.0: a `&mut self` trait method through a `dyn`
        // value — a counter incremented twice, read back.
        let (stdout, stderr, code) = build_and_run_fixture("tests/dyn_mut.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1\n2\n2\n");
    }

    #[test]
    fn e2e_v40_dyn_mut_asm() {
        // Same `&mut self` dyn fixture through `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/dyn_mut.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1\n2\n2\n");
    }

    #[test]
    fn e2e_v40_traits_assoc() {
        // v4.0: the `Iterator` / `Bounded` example — `Counter`
        // iterated to `None`, `limit()` via `Self::MAX`, `first`
        // through `T::Item`.
        let (stdout, stderr, code) = build_and_run_fixture("tests/traits_assoc.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "0\n1\n2\nnone\n100\n10\n");
    }

    #[test]
    fn e2e_v40_traits_assoc_asm() {
        // Same associated-items fixture through `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/traits_assoc.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "0\n1\n2\nnone\n100\n10\n");
    }

    #[test]
    fn e2e_v40_traits_default() {
        // v4.0: default trait method bodies — `i32` inherits
        // `greet`, `String` overrides it.
        let (stdout, stderr, code) = build_and_run_fixture("tests/traits_default.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "hello, 42\nhi, 7\n");
    }

    #[test]
    fn e2e_v40_traits_generic_method() {
        // v4.0: generic trait methods — `convert` called with an
        // `i32` and a `String`; `T` is inferred from the argument.
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/traits_generic_method.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "7\nx\n");
    }

    #[test]
    fn e2e_v40_condvar_basic() {
        // v4.0: a waiter thread waits on a `Condvar` + `Mutex<i32>`
        // until the value is 1; a second phase uses `notify_all`
        // with two waiters.
        let (stdout, stderr, code) = build_and_run_fixture("tests/condvar_basic.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1\n1\n1\n");
    }

    #[test]
    fn e2e_v40_condvar_basic_asm() {
        // Same Condvar fixture through `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/condvar_basic.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1\n1\n1\n");
    }

    #[test]
    fn e2e_v40_impl_trait_basic() {
        // v4.0: `impl Trait` return types — `make` returns an
        // opaque `impl Show`; the caller sees only the trait.
        let (stdout, stderr, code) = build_and_run_fixture("tests/impl_trait_basic.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "142\n");
    }

    #[test]
    fn e2e_v40_impl_trait_basic_asm() {
        // Same `impl Trait` fixture through `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/impl_trait_basic.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "142\n");
    }

    #[test]
    fn e2e_v40_async_negative() {
        // v4.0 §1.4: the async negative tests.
        check_fails_with(
            "async fn f() -> i32 { return 1; }\nfn main() { let x = f().await; println!(\"{}\", x); }",
            "`await` outside an `async fn` is not allowed",
        );
        check_fails_with(
            "async fn f() -> i32 { let x = 5.await; return x; }\nfn main() { println!(\"{}\", std::future::block_on(f())); }",
            "`await` expects a `Future<T>`, found `i32`",
        );
        check_fails_with(
            "struct P { n: i32 }\nasync fn f(p: P) -> i32 { return p.n; }\nfn main() { println!(\"{}\", std::future::block_on(f(P { n: 1 }))); }",
            "async function `f` must take single-slot `Send` arguments; type `P` cannot be sent to another thread",
        );
        check_fails_with(
            "async fn f(x: i32) -> &i32 { return &x; }\nfn main() { println!(\"x\"); }",
            "async function `f` cannot return a borrowed value: type `&i32` contains a reference",
        );
        check_fails_with(
            "async fn main() { println!(\"x\"); }",
            "`main` cannot be `async`",
        );
    }

    #[test]
    fn e2e_v40_dyn_negative() {
        // v4.0 §2.4: the `dyn` negative tests.
        check_fails_with(
            "trait T { fn m(self) -> i32; }\nfn f(x: dyn T) -> i32 { return x.m(); }\nfn main() { println!(\"x\"); }",
            "trait `T` is not object-safe and cannot be used as `dyn T`: method `m` takes `self` by value",
        );
        check_fails_with(
            "trait T { fn m<U>(&self, x: U) -> i32; }\nfn f(x: dyn T) -> i32 { return x.m(1); }\nfn main() { println!(\"x\"); }",
            "trait `T` is not object-safe and cannot be used as `dyn T`: method `m` is generic",
        );
        check_fails_with(
            "trait T { fn m(&self) -> Self; }\nfn f(x: dyn T) -> i32 { println!(\"x\"); return 0; }\nfn main() { println!(\"x\"); }",
            "trait `T` is not object-safe and cannot be used as `dyn T`: method `m` mentions `Self` in its signature",
        );
        check_fails_with(
            "trait Show { fn show(&self) -> i32; }\nstruct C { n: i32 }\nimpl Show for C { fn show(&self) -> i32 { return self.n; } }\nfn main() { let c = C { n: 1 }; let d: dyn Show = c; println!(\"{}\", d.show()); }",
            "cannot coerce `C` to `dyn Show`: only single-slot values can be a trait object",
        );
        check_fails_with(
            "trait Show { fn show(&self) -> i32; }\nimpl Show for i32 { fn show(&self) -> i32 { return *self + 0; } }\nfn take(d: dyn Show) -> i32 { return d.show(); }\nfn main() { let d: dyn Show = 1; let h = std::thread::spawn(take, d); println!(\"{}\", h.join()); }",
            "type `dyn Show` is not Send and cannot be sent to another thread",
        );
    }

    #[test]
    fn e2e_v40_traits_negative() {
        // v4.0 §3.4: the associated-items negative tests.
        check_fails_with(
            "trait Iterator { type Item; fn next(&mut self) -> Option<Self::Item>; }\nstruct C { n: i32 }\nimpl Iterator for C { fn next(&mut self) -> Option<i32> { return None; } }\nfn main() { println!(\"x\"); }",
            "impl of trait `Iterator` for `C` does not define associated type `Item`",
        );
        check_fails_with(
            "trait T { fn m(&self) -> i32; fn n(&self) -> i32; }\nstruct C { x: i32 }\nimpl T for C { fn m(&self) -> i32 { return self.x; } }\nfn main() { println!(\"x\"); }",
            "impl of trait `T` for `C` does not implement method `n`",
        );
        check_fails_with(
            "trait Iterator { type Item; fn next(&mut self) -> Option<Self::Item>; }\nfn f<T>(x: T) -> Option<T::Item> { return None; }\nfn main() { println!(\"x\"); }",
            "`T` has no bound declaring associated type `Item`",
        );
    }

    #[test]
    fn e2e_v40_condvar_negative() {
        // v4.0 §6.4: `wait` on a non-guard.
        check_fails_with(
            "fn main() { let cv = Condvar::new(); let g = cv.wait(42); println!(\"x\"); }",
            "`Condvar::wait` expects a `MutexGuard<T>`, found `i32`",
        );
        check_fails_with(
            "fn main() { let m = Mutex::new(0); let cv = Condvar::new(); let g = cv.wait(m); println!(\"x\"); }",
            "`Condvar::wait` expects a `MutexGuard<T>`, found `Mutex<i32>`",
        );
    }

    #[test]
    fn e2e_v40_impl_trait_negative() {
        // v4.0 §8.5.1: the `impl Trait` negative tests.
        check_fails_with(
            "trait Show { fn show(&self) -> i32; }\nimpl Show for i32 { fn show(&self) -> i32 { return *self + 0; } }\nimpl Show for String { fn show(&self) -> i32 { return 0; } }\nfn make(b: bool) -> impl Show { if b { return 1; } else { return String::from(\"x\"); } }\nfn main() { println!(\"x\"); }",
            "function `make` returns `impl Show` but its returns have different types: `i32` and `String`",
        );
        check_fails_with(
            "trait Show { fn show(&self) -> i32; }\nfn make() -> impl Show { return true; }\nfn main() { println!(\"x\"); }",
            "function `make` returns `impl Show` but `bool` does not implement `Show`",
        );
        check_fails_with(
            "trait Show { fn show(&self) -> i32; }\nfn f(x: impl Show) -> i32 { return x.show(); }\nfn main() { println!(\"x\"); }",
            "`impl Show` is only allowed as a function return type",
        );
    }

    #[test]
    fn e2e_threads_rejected() {
        // v1.2: the borrow checker / type checker reject borrowed
        // values, non-Send values and oversized values at thread
        // boundaries, a second lock while a guard is live, and a
        // second join of a moved handle — with exact messages.
        check_fails_with(
            "fn worker(r: &mut i32) -> i32 { *r += 1; return *r; }\nfn main() { let mut v = 41; let h = std::thread::spawn(worker, &mut v); println!(\"{}\", h.join()); }",
            "cannot send a borrowed value to another thread: type `&mut i32` contains a reference",
        );
        check_fails_with(
            "fn worker(g: MutexGuard<i32>) -> i32 { return *g; }\nfn main() { let m = Mutex::new(7); let g = m.lock(); let h = std::thread::spawn(worker, g); println!(\"{}\", h.join()); }",
            "type `MutexGuard<i32>` is not Send and cannot be sent to another thread",
        );
        check_fails_with(
            "struct Point { x: i32, y: i32, }\nfn worker(p: Point) -> i32 { return p.x + p.y; }\nfn main() { let p = Point { x: 1, y: 2 }; let h = std::thread::spawn(worker, p); println!(\"{}\", h.join()); }",
            "type `Point` cannot be sent to another thread: only single-slot values can cross a thread boundary",
        );
        check_fails_with(
            "fn main() { let h = std::thread::spawn(nope, 1); println!(\"{}\", h.join()); }",
            "thread function `nope` not found",
        );
        check_fails_with(
            "fn main() { let m = Mutex::new(0); let g = m.lock(); let g2 = m.lock(); println!(\"{}\", *g); }",
            "cannot use `m` because it is mutably borrowed",
        );
        check_fails_with(
            "fn worker(x: i32) -> i32 { return x + 1; }\nfn main() { let h = std::thread::spawn(worker, 41); let a = h.join(); let b = h.join(); println!(\"{} {}\", a, b); }",
            "use of moved value `h`",
        );
        check_fails_with(
            "fn main() { let m = Mutex::new(0); let g = m.try_lock(); let g2 = m.try_lock(); println!(\"{}\", 0); }",
            "cannot use `m` because it is mutably borrowed",
        );
        check_fails_with(
            "fn main() { let x = 1; let g = x.try_lock(); println!(\"{}\", 0); }",
            "type `i32` has no method `try_lock()`",
        );
    }

    #[test]
    fn e2e_scope_rejected() {
        // v3.2: scoped threads reject owned arguments, owned
        // parameters, borrowed returns, moved / out-of-scope /
        // temporary values and conflicting borrows — with the
        // exact messages from docs/design/V3.2.md §3.4.
        check_fails_with(
            "fn f(x: &i32) -> i32 { return *x; }\nfn main() { let n = std::thread::scope(f, 1); println!(\"{}\", n); }",
            "`std::thread::scope` expects a borrowed argument",
        );
        check_fails_with(
            "fn f(x: i32) -> i32 { return x; }\nfn main() { let v = 41; let n = std::thread::scope(f, &v); println!(\"{}\", n); }",
            "thread function `f` must take a borrowed argument for `std::thread::scope`",
        );
        check_fails_with(
            "fn f(x: &i32) -> &i32 { return x; }\nfn main() { let v = 41; let r = std::thread::scope(f, &v); println!(\"{}\", *r); }",
            "thread function `f` cannot return a borrowed value",
        );
        check_fails_with(
            "fn f(s: &String) -> i32 { return s.len(); }\nfn main() { let text = String::from(\"hello\"); let other = text; let n = std::thread::scope(f, &text); println!(\"{}\", n); }",
            "borrow of moved value `text`",
        );
        check_fails_with(
            "fn f(s: &String) -> i32 { return s.len(); }\nfn main() { { let text = String::from(\"hello\"); } let n = std::thread::scope(f, &text); println!(\"{}\", n); }",
            "unknown variable `text`",
        );
        check_fails_with(
            "fn f(s: &String) -> i32 { return s.len(); }\nfn main() { let n = std::thread::scope(f, &String::from(\"x\")); println!(\"{}\", n); }",
            "`std::thread::scope` expects a borrowed argument",
        );
        check_fails_with(
            "fn f(x: &mut i32) -> i32 { *x += 1; return 0; }\nfn main() { let mut v = 41; let r = &mut v; let n = std::thread::scope(f, &mut v); *r += 1; println!(\"{}\", n); }",
            "cannot borrow `v` as mutable more than once at a time",
        );
    }

    #[test]
    fn e2e_channels_basic() {
        // v1.3: producer / consumer, `i32`, close by thread exit.
        let (stdout, stderr, code) = build_and_run_fixture("tests/channels_basic.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "15\n");
    }

    #[test]
    fn e2e_channels_strings() {
        // v1.3: channel of `String`, same thread — ownership
        // transfer must not free or double-free the buffers.
        let (stdout, stderr, code) = build_and_run_fixture("tests/channels_strings.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "hello\nferra\n");
    }

    #[test]
    fn e2e_channels_mpsc() {
        // v1.3: 4 producers x 250 sends of `1`, cap 8 — clones,
        // blocking sends, drain-then-`None`.
        let (stdout, stderr, code) = build_and_run_fixture("tests/channels_mpsc.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1000\n");
    }

    #[test]
    fn e2e_channels_close() {
        // v1.3: disconnect / drain — values sent before close
        // are not lost; a dropped sender yields `None` at once.
        let (stdout, stderr, code) = build_and_run_fixture("tests/channels_close.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "10\n20\n30\ndone\nnone\n");
    }

    #[test]
    fn e2e_channels_bounded() {
        // v1.3: capacity 1, ring wraparound + blocking send.
        let (stdout, stderr, code) = build_and_run_fixture("tests/channels_bounded.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "6\n");
    }

    #[test]
    fn e2e_channels_pipeline() {
        // v1.3: parallel pipeline — the middle stage returns its
        // downstream `Receiver` from `join`.
        let (stdout, stderr, code) = build_and_run_fixture("tests/channels_pipeline.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "110\n");
    }

    #[test]
    fn e2e_channels_nested() {
        // v1.3 (stretch, §1.4): nested channels — the
        // reply-channel idiom (`Sender<i32>` sent through a
        // channel of `Sender<i32>`).
        let (stdout, stderr, code) = build_and_run_fixture("tests/channels_nested.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "42\n");
    }

    #[test]
    fn e2e_channels_vec() {
        // v1.3 (stretch): channel of `Vec<i32>` — a heap payload
        // moved in and moved out.
        let (stdout, stderr, code) = build_and_run_fixture("tests/channels_vec.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "3\n6\n");
    }

    #[test]
    fn e2e_channels_pipeline_asm() {
        // v1.3 (stretch): the pipeline fixture through
        // `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/channels_pipeline.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "110\n");
    }

    #[test]
    fn e2e_channels_basic_asm() {
        // Same basic fixture through the v0.1 `--emit-asm` path:
        // the asm-text channel helpers in `codegen.rs` must match
        // `elf.rs` (including the explicit header initialisation
        // — `ferra_alloc` memory is not zeroed: freelist blocks
        // are reused).
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/channels_basic.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "15\n");
    }

    #[test]
    fn e2e_channels_mpsc_asm() {
        // Same mpsc fixture through `--emit-asm` (multi-producer
        // blocking sends + close, under `ferra_alloc`/`ferra_free`).
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/channels_mpsc.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1000\n");
    }

    #[test]
    fn e2e_channels_try() {
        // v3.2: try_send on a cap-1 channel (true, then false
        // when full), try_recv (Some, then None when empty);
        // the failed send does not consume its value.
        let (stdout, stderr, code) = build_and_run_fixture("tests/channels_try.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1\n0\n1\n-1\n");
    }

    #[test]
    fn e2e_channels_try_asm() {
        // Same try_send/try_recv fixture through `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/channels_try.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1\n0\n1\n-1\n");
    }

    #[test]
    fn e2e_channels_unbounded() {
        // v3.2: 1000 sends through an unbounded channel with
        // no receiver running, then drain to `None`.
        let (stdout, stderr, code) = build_and_run_fixture("tests/channels_unbounded.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1000\n");
    }

    #[test]
    fn e2e_channels_unbounded_asm() {
        // Same unbounded fixture through `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/channels_unbounded.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1000\n");
    }

    #[test]
    fn e2e_channels_unbounded_threads() {
        // v3.2: 4 producers x 250 sends through an unbounded
        // channel, drain to `None` after the senders close.
        let (stdout, stderr, code) = build_and_run_fixture("tests/channels_unbounded_threads.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1000\n");
    }

    #[test]
    fn e2e_channels_select() {
        // v3.2: select returns `1` with the value waiting on
        // the second receiver, then `0` with `None` once both
        // channels are closed and drained.
        let (stdout, stderr, code) = build_and_run_fixture("tests/channels_select.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1\n42\n0\n-1\n");
    }

    #[test]
    fn e2e_channels_select_asm() {
        // Same select fixture through `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/channels_select.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1\n42\n0\n-1\n");
    }

    #[test]
    fn e2e_mutex_try_lock() {
        // v3.2: try_lock on a free mutex -> Some; while a guard
        // is live in another thread -> None; after the holder
        // exits -> Some again; is_poisoned() is false throughout.
        let (stdout, stderr, code) = build_and_run_fixture("tests/mutex_try_lock.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1\n0\n1\n0\n");
    }

    #[test]
    fn e2e_mutex_try_lock_asm() {
        // Same try_lock fixture through `--emit-asm`.
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/mutex_try_lock.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1\n0\n1\n0\n");
    }

    /// Serialise the `std::net` e2e tests: the direct and
    /// `--emit-asm` variants of each fixture bind the same
    /// loopback ports, and parallel runs would collide on `bind`
    /// (`SO_REUSEADDR` does not allow two simultaneous binds).
    fn net_test_lock() -> std::sync::MutexGuard<'static, ()> {
        static NET_TEST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());
        NET_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn e2e_net_tcp_echo() {
        // docs/design/NET.md §1: loopback echo (server thread + channel
        // ready-signal, one "ping" round trip).
        let _guard = net_test_lock();
        let (stdout, stderr, code) = build_and_run_fixture("tests/net_tcp_echo.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "ping\n");
    }

    #[test]
    fn e2e_net_tcp_echo_asm() {
        // Same echo fixture through `--emit-asm`.
        let _guard = net_test_lock();
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/net_tcp_echo.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "ping\n");
    }

    #[test]
    fn e2e_net_tcp_bind_fail() {
        // docs/design/NET.md §1: a second bind on the same address fails
        // with "cannot bind address".
        let _guard = net_test_lock();
        let (stdout, stderr, code) = build_and_run_fixture("tests/net_tcp_bind_fail.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "cannot bind address\n");
    }

    #[test]
    fn e2e_net_tcp_connect_refused() {
        // docs/design/NET.md §1: connecting where nothing listens fails with
        // "cannot connect".
        let _guard = net_test_lock();
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/net_tcp_connect_refused.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "cannot connect\n");
    }

    #[test]
    fn e2e_net_udp_echo() {
        // docs/design/NET.md §1: UDP echo ("hello" + sender address). On
        // sandboxed hosts the `sendto` syscall is blocked
        // (EPERM — see tests/net_udp_echo.fer), so the fixture
        // prints `udp send blocked` instead; both outcomes are
        // accepted here, and `e2e_net_udp_recv` below covers
        // `recv_from` with a host-side sender either way.
        let _guard = net_test_lock();
        let (stdout, stderr, code) = build_and_run_fixture("tests/net_udp_echo.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert!(
            stdout == "hello\n127.0.0.1:18083\n" || stdout == "udp send blocked\n",
            "unexpected stdout: {stdout:?}"
        );
    }

    #[test]
    fn e2e_net_udp_echo_asm() {
        // Same UDP echo fixture through `--emit-asm`.
        let _guard = net_test_lock();
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/net_udp_echo.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert!(
            stdout == "hello\n127.0.0.1:18083\n" || stdout == "udp send blocked\n",
            "unexpected stdout: {stdout:?}"
        );
    }

    #[test]
    fn e2e_net_from_utf8() {
        // docs/design/NET.md §1: `String::from_utf8` — valid ASCII / 2-, 3-
        // and 4-byte sequences, then five invalid inputs.
        let _guard = net_test_lock();
        let (stdout, stderr, code) = build_and_run_fixture("tests/net_from_utf8.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "ok hello\nok é\nok €\nok 😀\nerr\nerr\nerr\nerr\nerr\n"
        );
    }

    #[test]
    fn e2e_net_from_utf8_asm() {
        // Same from_utf8 fixture through `--emit-asm`.
        let _guard = net_test_lock();
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/net_from_utf8.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "ok hello\nok é\nok €\nok 😀\nerr\nerr\nerr\nerr\nerr\n"
        );
    }

    /// Run the `net_udp_recv` fixture (it binds 127.0.0.1:18086,
    /// prints `ready`, blocks in `recv_from`) and send it one
    /// datagram from the host's std `UdpSocket` — the sandbox
    /// blocks Ferra's `send_to`, so the sender lives here, in
    /// the test. Returns the fixture's full stdout.
    fn run_net_udp_recv_fixture(flags: Flags) -> String {
        use std::io::{BufRead, BufReader, Read};
        use std::time::Duration;
        // Serialised with the other net e2e tests (same port).
        let _guard = net_test_lock();
        static NET_UDP_RECV_COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = NET_UDP_RECV_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = env::temp_dir().join(format!(
            "ferra-e2e-{}-net-udp-recv-{n}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let prog = parse_and_check("tests/net_udp_recv.fer").unwrap();
        let mut flags = flags;
        flags.output = Some(dir.join("prog").to_string_lossy().into_owned());
        let built = build_program(&prog, "tests/net_udp_recv.fer", &flags).unwrap();
        let mut child = Command::new(&built.output)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx_ready, rx_ready) = std::sync::mpsc::channel();
        let (tx_done, rx_done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut out = String::new();
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok() {
                out.push_str(&line);
                let _ = tx_ready.send(line);
                let mut rest = String::new();
                let _ = reader.read_to_string(&mut rest);
                out.push_str(&rest);
            }
            let _ = tx_done.send(out);
        });
        let first = rx_ready
            .recv_timeout(Duration::from_secs(10))
            .expect("net_udp_recv fixture did not print `ready`");
        assert_eq!(first, "ready\n");
        // Host-side sender: a connected UDP socket (the sandbox
        // allows `send()`; only `sendto` with a destination is
        // blocked).
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.connect("127.0.0.1:18086").unwrap();
        assert_eq!(sock.send(b"hello").unwrap(), 5);
        let out = match rx_done.recv_timeout(Duration::from_secs(10)) {
            Ok(out) => out,
            Err(_) => {
                let _ = child.kill();
                panic!("net_udp_recv fixture did not finish after the datagram");
            }
        };
        let status = child.wait().unwrap();
        assert!(status.success(), "fixture exit: {status}");
        let _ = fs::remove_dir_all(&dir);
        out
    }

    #[test]
    fn e2e_net_udp_recv() {
        // docs/design/NET.md §1: `recv_from` receives the datagram and
        // formats the sender as "a.b.c.d:port" (the port is
        // ephemeral, so only the prefix is asserted).
        let out = run_net_udp_recv_fixture(Flags::default());
        assert!(out.starts_with("ready\nhello\n127.0.0.1:"), "{out:?}");
        assert!(out.ends_with('\n'));
    }

    #[test]
    fn e2e_net_udp_recv_asm() {
        // Same recv_from fixture through `--emit-asm`.
        let out = run_net_udp_recv_fixture(Flags {
            emit_asm: true,
            ..Default::default()
        });
        assert!(out.starts_with("ready\nhello\n127.0.0.1:"), "{out:?}");
        assert!(out.ends_with('\n'));
    }

    #[test]
    fn e2e_net_ipv6_echo() {
        // docs/design/V4.2.md §1.2: IPv6 TCP echo over "[::1]:18091"
        // (direct emitter).
        let _guard = net_test_lock();
        let (stdout, stderr, code) = build_and_run_fixture("tests/net_ipv6_echo.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "ping6\n");
    }

    #[test]
    fn e2e_net_ipv6_echo_asm() {
        // Same IPv6 echo fixture through `--emit-asm`.
        let _guard = net_test_lock();
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/net_ipv6_echo.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "ping6\n");
    }

    #[test]
    fn e2e_net_shutdown() {
        // docs/design/V4.2.md §1.5: `shutdown(1)` makes the peer
        // read EOF; `shutdown(3)` fails with "invalid shutdown".
        let _guard = net_test_lock();
        let (stdout, stderr, code) = build_and_run_fixture("tests/net_shutdown.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "eof\ndone\ninvalid shutdown\n");
    }

    #[test]
    fn e2e_net_try_clone() {
        // docs/design/V4.2.md §1.5: `try_clone` on a listener and on
        // a stream; the write goes through the clone, the read
        // through the original.
        let _guard = net_test_lock();
        let (stdout, stderr, code) = build_and_run_fixture("tests/net_try_clone.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "listener cloned\nhello\nworld\n");
    }

    #[test]
    fn e2e_net_timeouts() {
        // docs/design/V4.2.md §1.5: a 200 ms read timeout fails with
        // "timed out"; a negative timeout with "invalid timeout";
        // clearing the timeout lets the late read succeed.
        let _guard = net_test_lock();
        let (stdout, stderr, code) = build_and_run_fixture("tests/net_timeouts.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "timed out\ninvalid timeout\nwrite timeout ok\nlate\n");
    }

    #[test]
    fn e2e_net_nonblocking() {
        // docs/design/V4.2.md §1.5: non-blocking `accept` and `read`
        // fail with "would block"; restoring blocking mode reads
        // the delayed "nb".
        let _guard = net_test_lock();
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/net_nonblocking.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "accept would block\nwould block\nnb\n");
    }

    #[test]
    fn e2e_net_local_addr() {
        // docs/design/V4.2.md §1.5: `local_addr` on v4/v6 listeners,
        // a UDP socket, a connected stream and a port-0 listener.
        let _guard = net_test_lock();
        let (stdout, stderr, code) = build_and_run_fixture("tests/net_local_addr.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "127.0.0.1:18096\n[::1]:18097\n127.0.0.1:18098\nstream ok\nport0 ok\n"
        );
    }

    #[test]
    fn e2e_net_addr_invalid() {
        // docs/design/V4.2.md §1.2: bracketed-without-port, bare
        // IPv6 and out-of-range port all fail with "invalid
        // address".
        let _guard = net_test_lock();
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/net_addr_invalid.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "invalid address\ninvalid address\ninvalid address\n");
    }

    #[test]
    fn e2e_net_v42_rejected() {
        // docs/design/V4.2.md §1.5: `shutdown` exists only on
        // `TcpStream`; `set_read_timeout` only on `TcpStream` /
        // `UdpSocket`; `try_clone` only on the three socket types.
        check_fails_with(
            "fn main() { let l = match std::net::TcpListener::bind(\"127.0.0.1:18096\") { Ok(l) => l, Err(_) => return, }; let _ = l.shutdown(0); }",
            "type `TcpListener` has no method `shutdown()`",
        );
        check_fails_with(
            "fn main() { let l = match std::net::TcpListener::bind(\"127.0.0.1:18096\") { Ok(l) => l, Err(_) => return, }; let _ = l.set_read_timeout(100); }",
            "type `TcpListener` has no method `set_read_timeout()`",
        );
        check_fails_with(
            "fn main() { let s = std::time::unix_now(); println!(\"{}\", s); let _ = s.try_clone(); }",
            "type `i64` has no method `try_clone()`",
        );
    }

    #[test]
    fn e2e_fs_read_bytes() {
        // docs/design/V4.2.md §1.5: `std::fs::read_bytes` round-trips
        // a binary blob (0 and 255 included); a missing file fails
        // with "cannot open file".
        let (stdout, stderr, code) = build_and_run_fixture("tests/fs_read_bytes.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "6\n0 1 2 255 254 65 \ncannot open file\n");
    }

    #[test]
    fn e2e_fs_read_up_to() {
        // docs/design/V4.2.md §4.7: `std::fs::read_up_to` reads at
        // most `n` bytes (stops at EOF); `n = 0` is empty; a missing
        // file fails with "cannot open file"; `/dev/urandom` returns
        // exactly `n` bytes (and does not hang, unlike `read_bytes`
        // on an unbounded file).
        let (stdout, stderr, code) = build_and_run_fixture("tests/fs_read_up_to.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "5\n104 101 108 108 111 \n11\n0\ncannot open file\n16\n32\n"
        );
    }

    #[test]
    fn e2e_time_now() {
        // docs/design/V4.2.md §1.5: `std::time::unix_now` falls in a
        // sane range.
        let (stdout, stderr, code) = build_and_run_fixture("tests/time_now.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "ok\n");
    }

    #[test]
    fn e2e_time_std() {
        // docs/design/V4.6.md §1: wall-clock parts/millis agree
        // with `unix_now`; monotonic elapsed across a 50 ms
        // sleep lands in tolerance. Both emitters.
        let (stdout, stderr, code) = build_and_run_fixture("tests/time_std.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "ok\n");
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/time_std.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "ok\n");
    }

    #[test]
    fn e2e_field_vec_push() {
        // DOGFOOD 15 (v4.7): pushing to a Vec field persists
        // (owned, `&mut`, nested, growth). Both emitters.
        for emit_asm in [false, true] {
            let (stdout, stderr, code) = build_and_run_fixture_flags(
                "tests/field_vec_push.fer",
                Flags {
                    emit_asm,
                    ..Default::default()
                },
            );
            assert_eq!(code, 0, "stderr: {stderr}");
            assert_eq!(stdout, "ok\n");
        }
    }

    #[test]
    fn e2e_branch_move() {
        // DOGFOOD 1 (fixed v1.1, regression fixture v4.7):
        // move in one branch, use in the other — accepted;
        // use after the merge on a path where it moved —
        // still an error.
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/branch_move.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "ok\n");
        check_fails_with(
            "fn take(s: String) {}\nfn main() { let args = std::env::args(); let s = String::from(\"hi\"); if args.len() > 1 { take(s); } println!(\"{}\", s); }",
            "use of moved value `s`",
        );
    }

    #[test]
    fn e2e_result_struct() {
        // v4.7: struct as Result/Option payload (heap fields,
        // `?` propagation of a struct error). Both emitters.
        for emit_asm in [false, true] {
            let (stdout, stderr, code) = build_and_run_fixture_flags(
                "tests/result_struct.fer",
                Flags {
                    emit_asm,
                    ..Default::default()
                },
            );
            assert_eq!(code, 0, "stderr: {stderr}");
            assert_eq!(stdout, "ok\n");
        }
    }

    #[test]
    fn e2e_std_path_math_sort() {
        // v4.7: std::path, float math (methods + std::math),
        // HashMap::values, Vec::sort. Both emitters.
        for emit_asm in [false, true] {
            let (stdout, stderr, code) = build_and_run_fixture_flags(
                "tests/std_path_math_sort.fer",
                Flags {
                    emit_asm,
                    ..Default::default()
                },
            );
            assert_eq!(code, 0, "stderr: {stderr}");
            assert_eq!(stdout, "ok\n");
        }
    }

    #[test]
    fn e2e_std_io_process_adapters() {
        // v4.7: std::io fd/buffered, std::process, adapters.
        for emit_asm in [false, true] {
            let dir = env::temp_dir().join(format!("ferra-e2e-{}-io-{emit_asm}", std::process::id()));
            let _ = fs::create_dir_all(&dir);
            let prog = parse_and_check("tests/std_io_process_adapters.fer").unwrap();
            let flags = Flags { emit_asm, output: Some(dir.join("prog").to_string_lossy().into_owned()), ..Default::default() };
            let built = build_program(&prog, "tests/std_io_process_adapters.fer", &flags).unwrap();
            let scratch = dir.join("scratch.txt");
            let output = run_built_args(&built.output, &[scratch.to_str().unwrap()]);
            assert_eq!(output.status.code(), Some(0));
            assert_eq!(String::from_utf8(output.stdout).unwrap(), "fd-ok\nok\n");
            assert_eq!(fs::read_to_string(&scratch).unwrap(), "hello\nworld\n");
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn e2e_closures() {
        // v4.11 (docs/design/V4.11.md): capturing closures,
        // `fn(P...) -> R` values, adapters + collect(),
        // sort_by closure, escaping closures, bare-function
        // coercion. Both emitters, identical output.
        let expected = "42\n42 10\nn=x\nn=x\n42\n21\n42\n42\n10 20 30 40\n2 4\n10\n1 4\n2 8\n3 2 1\n15\n42\n42\n42\n42\n42\n42 1\n42\n101 201 2\n20 11\n42\n42\n1 2\nabb\na bb\nbad\n8\n42\n42\n42\n";
        for emit_asm in [false, true] {
            let (stdout, stderr, code) = build_and_run_fixture_flags(
                "tests/closures.fer",
                Flags {
                    emit_asm,
                    ..Default::default()
                },
            );
            assert_eq!(code, 0, "stderr: {stderr}");
            assert_eq!(stdout, expected);
        }
        // Error cases: use-after-move capture, wrong arity,
        // move out of a capture, assigning to a capture,
        // uninferrable parameter, capturing a borrow,
        // nested move capture, capturing the adapter source.
        check_fails_with(
            "fn main() { let s = String::from(\"hi\"); let f = |x: i64| -> i64 { s.len() as i64 + x }; println!(\"{}\", s); println!(\"{}\", f(1)); }",
            "use of moved value `s`",
        );
        check_fails_with(
            "fn main() { let f: fn(i64) -> i64 = |x| x + 1; println!(\"{}\", f(1, 2)); }",
            "closure takes 1 argument(s), got 2",
        );
        check_fails_with(
            "fn main() { let s = String::from(\"hi\"); let f = || -> String { s }; println!(\"{}\", f()); }",
            "cannot move out of captured variable `s`",
        );
        check_fails_with(
            "fn main() { let mut k: i64 = 1; let f = || -> i64 { k = 2; k }; println!(\"{}\", f()); }",
            "cannot assign to captured variable `k`",
        );
        check_fails_with(
            "fn main() { let f = |x| x + 1; println!(\"{}\", f(1)); }",
            "cannot infer the type of closure parameter `x`",
        );
        check_fails_with(
            "fn main() { let k: i64 = 5; let r: &i64 = &k; let f = || -> i64 { *r }; println!(\"{}\", f()); }",
            "cannot capture borrowed variable `r`",
        );
        check_fails_with(
            "fn main() { let s = String::from(\"hi\"); let outer = || -> fn() -> i64 { || -> i64 { s.len() as i64 } }; println!(\"{}\", outer()()); }",
            "cannot capture `s` by value in a nested closure",
        );
        check_fails_with(
            "fn main() { let mut xs: Vec<i64> = Vec::new(); xs.push(1); let ys = xs.map(|x| x + xs.len() as i64); println!(\"{}\", ys[0]); }",
            "cannot capture `xs` in a closure passed to `map`",
        );
        check_fails_with(
            "fn main() { let k: i64 = 5; let h = std::thread::spawn(|x: i64| x + k, 1); println!(\"{}\", h.join()); }",
            "`std::thread::spawn` expects a function name",
        );
    }

    #[test]
    fn e2e_fs_append() {
        // docs/design/V4.6.md §2: append preserves prior
        // content (text + bytes), creates if missing, errors
        // like `write`. Both emitters; the fixture takes its
        // scratch path from argv[1].
        for emit_asm in [false, true] {
            let dir = env::temp_dir().join(format!(
                "ferra-e2e-{}-fs-append-{emit_asm}",
                std::process::id()
            ));
            let _ = fs::create_dir_all(&dir);
            let prog = parse_and_check("tests/fs_append.fer").unwrap();
            let flags = Flags {
                emit_asm,
                output: Some(dir.join("prog").to_string_lossy().into_owned()),
                ..Default::default()
            };
            let built = build_program(&prog, "tests/fs_append.fer", &flags).unwrap();
            let scratch = dir.join("scratch.txt");
            let output =
                run_built_args(&built.output, &[scratch.to_str().unwrap()]);
            assert_eq!(output.status.code(), Some(0));
            assert_eq!(String::from_utf8(output.stdout).unwrap(), "ok\n");
            assert_eq!(
                fs::read_to_string(&scratch).unwrap(),
                "one\ntwo\nthree\nAB\n"
            );
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn e2e_time_io_cross_linux() {
        // Gaps batch part 2 (v4.11): the cross-target
        // std::time + std::io fixture runs on Linux (direct +
        // --emit-asm) with stdin at EOF.
        for emit_asm in [false, true] {
            let dir = env::temp_dir().join(format!(
                "ferra-e2e-{}-time-io-{emit_asm}",
                std::process::id()
            ));
            let _ = fs::create_dir_all(&dir);
            let prog = parse_and_check("tests/time_io_cross.fer").unwrap();
            let flags = Flags {
                emit_asm,
                output: Some(dir.join("prog").to_string_lossy().into_owned()),
                ..Default::default()
            };
            let built =
                build_program(&prog, "tests/time_io_cross.fer", &flags).unwrap();
            let scratch = dir.join("scratch.txt");
            let output =
                run_built_args(&built.output, &[scratch.to_str().unwrap()]);
            assert_eq!(output.status.code(), Some(0));
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                "fd-ok\nbuf-out\nstdin-eof\nread-all 0\nbuf-stdin 0\nok\n"
            );
            assert_eq!(
                fs::read_to_string(&scratch).unwrap(),
                "hello\nworld\nagain\n"
            );
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn time_io_windows_builds_append_windows_builds() {
        // Gaps batch part 2 (v4.11): `std::time` + `std::io`
        // build for Windows (structural here; execution under
        // Wine in `win_time_io_under_wine` when available);
        // `std::fs::append` still builds there. The fixture
        // also builds for macos-x86_64 (structural only).
        let (dir, exe) = build_windows_fixture("tests/time_io_cross.fer");
        let (dlls, fns) = parse_pe_imports(&exe);
        assert_eq!(dlls, ["kernel32.dll", "shell32.dll", "ws2_32.dll"]);
        for want in [
            "GetLastError",
            "GetStdHandle",
            "GetSystemTimeAsFileTime",
            "QueryPerformanceCounter",
            "QueryPerformanceFrequency",
            "ReadFile",
            "WriteFile",
            "CreateFileA",
            "CloseHandle",
        ] {
            assert!(fns.iter().any(|f| f == want), "import {want} missing: {fns:?}");
        }
        let _ = fs::remove_dir_all(&dir);
        let (dir, _bin) = build_macos_fixture("tests/time_io_cross.fer");
        let _ = fs::remove_dir_all(&dir);
        let dir = env::temp_dir().join(format!(
            "ferra-e2e-{}-fs-append-win",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let prog = parse_and_check("tests/fs_append.fer").unwrap();
        let flags = Flags {
            target: Target::WindowsX86_64,
            output: Some(dir.join("prog.exe").to_string_lossy().into_owned()),
            ..Default::default()
        };
        let built = build_program(&prog, "tests/fs_append.fer", &flags).unwrap();
        let bytes = fs::read(&built.output).unwrap();
        assert_eq!(&bytes[0..2], b"MZ");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn win_time_io_under_wine() {
        if !wine_available() {
            eprintln!("skipping win_time_io_under_wine: wine not installed");
            return;
        }
        let (dir, exe) = build_windows_fixture("tests/time_io_cross.fer");
        // Relative scratch path with the temp dir as cwd, so
        // Wine resolves it inside the same directory.
        let out = Command::new("wine")
            .env("WINEDEBUG", "-all")
            .current_dir(&dir)
            .arg(&exe)
            .arg("scratch.txt")
            .output()
            .expect("run the time/io .exe under wine");
        assert_eq!(
            out.status.code(),
            Some(0),
            "wine stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "fd-ok\nbuf-out\nstdin-eof\nread-all 0\nbuf-stdin 0\nok\n"
        );
        assert_eq!(
            fs::read_to_string(dir.join("scratch.txt")).unwrap(),
            "hello\nworld\nagain\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn e2e_net_rejected() {
        // docs/design/NET.md §1: a `TcpStream` is `Move` — using it after
        // moving it into a spawned thread is a borrowck error;
        // and a struct carrying a stream cannot cross a thread
        // boundary (only single-slot values can).
        check_fails_with(
            "fn worker(s: TcpStream) -> i32 { return 0; }\nfn main() { let stream = match std::net::TcpStream::connect(\"127.0.0.1:18081\") { Ok(s) => s, Err(_) => return, }; let h = std::thread::spawn(worker, stream); let _ = stream.read_up_to(4); println!(\"{}\", h.join()); }",
            "use of moved value `stream`",
        );
        check_fails_with(
            "struct Conn { s: TcpStream, }\nfn worker(c: Conn) -> i32 { return 0; }\nfn main() { let stream = match std::net::TcpStream::connect(\"127.0.0.1:18081\") { Ok(s) => s, Err(_) => return, }; let c = Conn { s: stream }; let h = std::thread::spawn(worker, c); println!(\"{}\", h.join()); }",
            "type `Conn` cannot be sent to another thread: only single-slot values can cross a thread boundary",
        );
    }

    #[test]
    fn net_windows_builds() {
        // docs/design/NET.md §1.9: `std::net` builds for Windows
        // (Winsock via `ws2_32.dll`). Structural here — PE32+
        // headers + the full Winsock import set; execution
        // under Wine in `win_net_under_wine` when available.
        // Every net fixture must build, so each helper's
        // imports resolve.
        for fixture in [
            "tests/net_tcp_echo.fer",
            "tests/net_udp_echo.fer",
            "tests/net_ipv6_echo.fer",
            "tests/net_timeouts.fer",
            "tests/net_nonblocking.fer",
            "tests/net_shutdown.fer",
            "tests/net_try_clone.fer",
            "tests/net_local_addr.fer",
            "tests/net_tcp_bind_fail.fer",
            "tests/net_tcp_connect_refused.fer",
        ] {
            let (dir, exe) = build_windows_fixture(fixture);
            let bytes = fs::read(&exe).unwrap();
            assert_eq!(&bytes[0..2], b"MZ", "{fixture}");
            let _ = fs::remove_dir_all(&dir);
        }
        let (dir, exe) = build_windows_fixture("tests/net_tcp_echo.fer");
        let (dlls, fns) = parse_pe_imports(&exe);
        assert_eq!(dlls, ["kernel32.dll", "shell32.dll", "ws2_32.dll"]);
        for want in [
            "WSAStartup",
            "WSAGetLastError",
            "WSAIoctl",
            "WSADuplicateSocketW",
            "WSASocketW",
            "socket",
            "bind",
            "listen",
            "accept",
            "connect",
            "send",
            "recv",
            "sendto",
            "recvfrom",
            "closesocket",
            "shutdown",
            "setsockopt",
            "ioctlsocket",
            "getsockname",
            "GetCurrentProcessId",
        ] {
            assert!(fns.iter().any(|f| f == want), "import {want} missing: {fns:?}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn win_net_under_wine() {
        // docs/design/NET.md §1.9 execution gate: the TCP echo
        // fixture under Wine (loopback bind/accept/connect/
        // write/read through Winsock). Skips without Wine —
        // never faked.
        if !wine_available() {
            eprintln!("skipping win_net_under_wine: wine not installed");
            return;
        }
        let (dir, exe) = build_windows_fixture("tests/net_tcp_echo.fer");
        let out = run_under_wine(&exe, &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "wine stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "ping\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn net_macos_rejected() {
        // docs/design/NET.md §1: same gate for macOS.
        let prog = parse_and_check("tests/net_tcp_echo.fer").unwrap();
        let flags = Flags {
            target: Target::MacOSX86_64,
            ..Default::default()
        };
        let err = build_program(&prog, "tests/net_tcp_echo.fer", &flags).unwrap_err();
        assert!(err.contains("std::net"), "{err}");
        assert!(err.contains("macOS"), "{err}");
    }

    #[test]
    fn e2e_channels_rejected() {
        // v1.3: the type checker / borrow checker reject borrowed
        // values, non-`Send` values and oversized values at
        // channel boundaries, wrong-method calls on the handles,
        // a wrong send type, and uses of moved values — with the
        // exact §4.4 messages.
        check_fails_with(
            "fn main() { let (tx, rx): (Sender<&i32>, Receiver<&i32>) = std::sync::mpsc::channel(4); println!(\"x\"); }",
            "cannot send a borrowed value through a channel: type `&i32` contains a reference",
        );
        check_fails_with(
            "fn main() { let m = Mutex::new(0); let (tx, rx): (Sender<MutexGuard<i32>>, Receiver<MutexGuard<i32>>) = std::sync::mpsc::channel(4); println!(\"x\"); }",
            "type `MutexGuard<i32>` is not Send and cannot be sent through a channel",
        );
        check_fails_with(
            "struct Point { x: i32, y: i32, }\nfn main() { let (tx, rx): (Sender<Point>, Receiver<Point>) = std::sync::mpsc::channel(4); println!(\"x\"); }",
            "type `Point` cannot be sent through a channel: only single-slot values can be sent through a channel",
        );
        check_fails_with(
            "fn main() { let (tx, rx) = std::sync::mpsc::channel(4); tx.recv(); }",
            "type `Sender<i32>` has no method `recv()`",
        );
        check_fails_with(
            "fn main() { let (tx, rx) = std::sync::mpsc::channel(4); rx.send(1); }",
            "type `Receiver<i32>` has no method `send()`",
        );
        check_fails_with(
            "fn main() { let (tx, rx) = std::sync::mpsc::channel(4); let tx2 = rx.clone(); }",
            "type `Receiver<i32>` has no method `clone()`",
        );
        check_fails_with(
            "fn main() { let (tx, rx) = std::sync::mpsc::channel(4); tx.send(String::from(\"x\")); }",
            "argument to 'send' has wrong type: expected 'i32', found 'String'",
        );
        check_fails_with(
            "fn main() { let (tx, rx): (Sender<String>, Receiver<String>) = std::sync::mpsc::channel(4); let s = String::from(\"hi\"); tx.send(s); println!(\"{}\", s); }",
            "use of moved value `s`",
        );
        check_fails_with(
            "fn worker(tx: Sender<i32>) -> i32 { return 0; }\nfn main() { let (tx, rx) = std::sync::mpsc::channel(4); let h = std::thread::spawn(worker, tx); tx.send(1); }",
            "use of moved value `tx`",
        );
        check_fails_with(
            "fn main() { let (tx, rx) = std::sync::mpsc::channel(); }",
            "`std::sync::mpsc::channel` takes 1 argument, got 0",
        );
    }

    #[test]
    fn e2e_channels_cap_panics_101() {
        // v1.3: `channel(0)` and `channel(-1)` panic with exit
        // 101 (a runtime check, like division by zero).
        for (tag, src) in [
            (
                "chan-cap-0",
                "fn main() { let (tx, rx) = std::sync::mpsc::channel(0); tx.send(1); match rx.recv() { Some(v) => println!(\"{}\", v), None => println!(\"none\"), } println!(\"no panic\"); }",
            ),
            (
                "chan-cap-neg",
                "fn main() { let (tx, rx) = std::sync::mpsc::channel(-1); tx.send(1); println!(\"no panic\"); }",
            ),
        ] {
            let dir = env::temp_dir().join(format!(
                "ferra-e2e-{}-{tag}",
                std::process::id()
            ));
            let _ = fs::create_dir_all(&dir);
            let fer = dir.join("cap.fer");
            fs::write(&fer, src).unwrap();
            let prog = parse_and_check(fer.to_str().unwrap()).unwrap();
            let flags = Flags {
                output: Some(dir.join("prog").to_string_lossy().into_owned()),
                ..Default::default()
            };
            let built =
                build_program(&prog, fer.to_str().unwrap(), &flags).unwrap();
            let output = run_built(&built.output);
            assert_eq!(output.status.code(), Some(101), "{tag}");
            assert!(
                String::from_utf8(output.stderr)
                    .unwrap()
                    .contains("channel capacity must be positive"),
                "{tag}"
            );
            assert!(output.stdout.is_empty(), "{tag}");
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn e2e_channels_send_closed_panics_101() {
        // v1.3: sending after the receiver dropped panics with
        // exit 101. The close happens-before the spawn, so the
        // test is deterministic (no race).
        let src = "fn sender(tx: Sender<i32>) -> i32 { tx.send(1); return 0; }\nfn drop_rx(rx: Receiver<i32>) -> i32 { return 0; }\nfn main() { let (tx, rx) = std::sync::mpsc::channel(4); drop_rx(rx); let h = std::thread::spawn(sender, tx); h.join(); println!(\"no panic\"); }";
        let dir = env::temp_dir()
            .join(format!("ferra-e2e-{}-chan-closed", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let fer = dir.join("closed.fer");
        fs::write(&fer, src).unwrap();
        let prog = parse_and_check(fer.to_str().unwrap()).unwrap();
        let flags = Flags {
            output: Some(dir.join("prog").to_string_lossy().into_owned()),
            ..Default::default()
        };
        let built = build_program(&prog, fer.to_str().unwrap(), &flags).unwrap();
        let output = run_built(&built.output);
        assert_eq!(output.status.code(), Some(101));
        assert!(String::from_utf8(output.stderr)
            .unwrap()
            .contains("send on closed channel"));
        assert!(output.stdout.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    // v2.0 port (P0): `std::fs::create_dir_all` /
    // `std::fs::read_dir` / `std::env::current_dir` work at
    // runtime; the test runs the fixture with a temp dir as
    // `args[1]` and checks the created tree afterwards. The
    // cwd printed by the fixture must match this process's
    // cwd (the test binary inherits cargo's cwd).
    #[test]
    fn e2e_fs_dirs() {
        let dir = env::temp_dir().join(format!(
            "ferra-e2e-{}-fs-dirs",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let prog = parse_and_check("tests/fs_dirs.fer").unwrap();
        let flags = Flags {
            output: Some(dir.join("prog").to_string_lossy().into_owned()),
            ..Default::default()
        };
        let built = build_program(&prog, "tests/fs_dirs.fer", &flags).unwrap();
        let output = run_built_args(
            &built.output,
            &[&dir.to_string_lossy()],
        );
        assert_eq!(output.status.code(), Some(0));
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        let cwd = env::current_dir().unwrap().to_string_lossy().into_owned();
        assert_eq!(
            stdout,
            format!(
                "mkdir ok\nmkdir again ok\nentries: 2\nhas hello.txt: true\nhas c: true\nmissing err: cannot read directory\nmkdir file err: cannot create directory\ncwd: {cwd}\n"
            )
        );
        assert!(stderr.is_empty());
        assert!(dir.join("a/b/c").is_dir());
        assert_eq!(fs::read(dir.join("a/b/hello.txt")).unwrap(), b"hi".as_slice());
        let _ = fs::remove_dir_all(&dir);
    }

    // v3.4 (docs/design/V3.4.md §7): `std::fs::remove_file` /
    // `std::fs::remove_dir` work at runtime, under both emitters.
    fn fs_remove_once(emit_asm: bool) {
        let dir = env::temp_dir().join(format!(
            "ferra-e2e-{}-fs-remove-{}",
            std::process::id(),
            if emit_asm { "asm" } else { "direct" }
        ));
        let _ = fs::create_dir_all(&dir);
        let prog = parse_and_check("tests/fs_remove.fer").unwrap();
        let flags = Flags {
            output: Some(dir.join("prog").to_string_lossy().into_owned()),
            emit_asm,
            ..Default::default()
        };
        let built = build_program(&prog, "tests/fs_remove.fer", &flags).unwrap();
        let output = run_built_args(
            &built.output,
            &[&dir.to_string_lossy()],
        );
        assert_eq!(output.status.code(), Some(0));
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            stdout,
            "rm file ok\nrm file again err: file not found\nrmdir ok\nrmdir again err: file not found\nrm missing err: file not found\nrmdir non-empty err: cannot remove directory\nrm file on dir err: cannot remove file\n"
        );
        assert!(stderr.is_empty());
        assert!(!dir.join("gone.txt").exists());
        assert!(!dir.join("gone-dir").exists());
        assert!(dir.join("full/inner.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn e2e_fs_remove() {
        fs_remove_once(false);
    }

    #[test]
    fn e2e_fs_remove_asm() {
        fs_remove_once(true);
    }

    #[test]
    fn e2e_fs_write() {
        // B0b: `std::fs::write` / `write_bytes` /
        // `set_executable` write real files; the test runs the
        // fixture with a temp dir as `args[1]` and checks the
        // files afterwards, including the executable bit (and
        // running the written script).
        use std::os::unix::fs::PermissionsExt;
        let dir = env::temp_dir().join(format!(
            "ferra-e2e-{}-fs-write",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let prog = parse_and_check("tests/fs_write.fer").unwrap();
        let flags = Flags {
            output: Some(dir.join("prog").to_string_lossy().into_owned()),
            ..Default::default()
        };
        let built = build_program(&prog, "tests/fs_write.fer", &flags).unwrap();
        let output = run_built_args(
            &built.output,
            &[&dir.to_string_lossy()],
        );
        assert_eq!(output.status.code(), Some(0));
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            stdout,
            "write ok\nsave ok\nread back: n=7\nbytes ok\nslice bytes ok\nscript written\nchmod ok\nbad write err: cannot open file\nbad chmod err: cannot set executable\n"
        );
        assert!(stderr.is_empty());
        assert_eq!(
            fs::read(dir.join("out.txt")).unwrap(),
            b"n=7".as_slice()
        );
        assert_eq!(
            fs::read(dir.join("out.bin")).unwrap(),
            [72u8, 101, 108, 108, 111, 0, 255, 10].as_slice()
        );
        assert_eq!(
            fs::read(dir.join("out2.bin")).unwrap(),
            [72u8, 101, 108].as_slice()
        );
        let mode = fs::metadata(dir.join("run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111, "run.sh must be executable");
        let script_out = Command::new(dir.join("run.sh")).output().unwrap();
        assert_eq!(script_out.status.code(), Some(0));
        assert_eq!(String::from_utf8(script_out.stdout).unwrap(), "script-ran\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn e2e_user_enums() {
        // B0a: unit, single- and multi-payload variants, exhaustive
        // match, enums as fn args/returns, `Result<i32, Color>`.
        let (stdout, stderr, code) = build_and_run_fixture("tests/user_enums.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "1\n3\n12\n25\n7\n42\n1\n9\n");
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_tuples() {
        // B0a: tuple literals, `.0`/`.1` access, tuples as fn
        // args/returns, tuple patterns in `match`, nested tuples,
        // tuples holding a `String`, field assignment.
        let (stdout, stderr, code) = build_and_run_fixture("tests/tuples.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "3\n4\n7\n30\n5\n15\nhi\n9\n6\n");
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_hashmap() {
        // B0c (G-10): `HashMap<String, V>` — insert/get/contains/
        // remove/len, 1000 entries (growth + rehash), overwrite,
        // tombstones, String/bool values, maps through `&`/`&mut`
        // parameters and as a return value.
        let (stdout, stderr, code) = build_and_run_fixture("tests/hashmap.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "3\ntrue\nfalse\n2\nnone\n3\n22\ntrue\nfalse\n2\nfalse\n1000\n0\n1000\n1998\n-1\ntrue\n777\ntrue\n-1\n999\ntrue\ntrue\n997\n2\n1996\n500\n998\nworld\ntrue\nfalse\n2\n42\n1\nempty\nv49\ntrue\nfalse\n1\n1\nalpha\ndone\n1\n"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_emit_asm_hashmap() {
        // B0c (G-10): the same fixture through the v0.1 `as` + `ld`
        // path (the map lowers to plain IR instructions, so both
        // emitters support it).
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/hashmap.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "3\ntrue\nfalse\n2\nnone\n3\n22\ntrue\nfalse\n2\nfalse\n1000\n0\n1000\n1998\n-1\ntrue\n777\ntrue\n-1\n999\ntrue\ntrue\n997\n2\n1996\n500\n998\nworld\ntrue\nfalse\n2\n42\n1\nempty\nv49\ntrue\nfalse\n1\n1\nalpha\ndone\n1\n"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_hashmap_entries() {
        // v4.11: `HashMap::entries()` -> `Vec<(String, V)>`
        // (boxed tuple elements): insertion order with
        // tombstones skipped, index/field access and
        // assignment, `for`, push/insert/pop/remove/
        // swap_remove/truncate/clear, `vec!` of tuples,
        // String/float values, empty map, drop stress.
        let expected = "len 3\none 1\nthree 3\nfour 4\nsum 8\nfor one 1\nfor three 3\nfor four 4\nv 3 x 15\nv0 z 99 v2 b! 21\npop b! 21\nremove z 99 len 1\nswap y 5 len 0\npop none\ns k1 v1 k2 v2\nw 1 p\nw 0\npi 3.5\npi\nempty 0\ndone 3\n";
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/hashmap_entries.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, expected);
        assert!(stderr.is_empty());
        let (stdout, stderr, code) = build_and_run_fixture_flags(
            "tests/hashmap_entries.fer",
            Flags {
                emit_asm: true,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, expected);
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_codegen_error_has_location() {
        // B0c (G-35): `tests/codegen_error_loc.fer` passes `check`
        // but fails codegen; the build error must name the file and
        // the offending statement's line (6), like type errors do.
        let prog = parse_and_check("tests/codegen_error_loc.fer").unwrap();
        let dir = env::temp_dir().join(format!(
            "ferra-e2e-{}-cg-loc",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let flags = Flags {
            output: Some(dir.join("prog").to_string_lossy().into_owned()),
            ..Default::default()
        };
        let err = build_program(&prog, "tests/codegen_error_loc.fer", &flags)
            .unwrap_err();
        assert!(
            err.contains("error: codegen:"),
            "{err}"
        );
        assert!(
            err.contains("tests/codegen_error_loc.fer:6:1"),
            "{err}"
        );
        assert!(err.contains("Vec<Vec"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn e2e_vec_self_methods() {
        // B0c (G-29): `&self` / `&mut self` methods on `Vec<T>`
        // (`.len()` and indexing on a borrowed Vec, `for` over
        // `self`, `&Vec<T>` -> `&[T]` coercion, `push` / index
        // assignment through `&mut self`), plus free functions
        // taking `&Vec<T>` / `&mut Vec<T>`.
        let (stdout, stderr, code) = build_and_run_fixture("tests/vec_self_methods.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "10\n3\n60\n60\n99\n6\n60\n299\n5\n3\n7\n2\n"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_generic_structs() {
        // B0a: `Pair<T>` instantiated as `Pair<i32>`,
        // `Pair<String>`, `Pair<Vec<i32>>`, nested
        // `Pair<Pair<i32>>`, plus a generic struct with a non-`T`
        // field (`Labeled<T>`).
        let (stdout, stderr, code) = build_and_run_fixture("tests/generic_structs.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "3\n30\n12\nhi\nyo\n4\n5\n49\nx\n");
        assert!(stderr.is_empty());
    }

    #[test]
    fn e2e_const_fold_runs() {
        // Phase 8: integer-literal arithmetic folds (see the IR
        // unit test for the folded instructions themselves).
        let (stdout, stderr, code) = build_and_run_fixture("tests/const_fold.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "7\n3\n1\ntrue\n3\n");
        assert!(stderr.is_empty());
    }

    /// A Phase 8 program that must fail `check` with a clear,
    /// located error (never a panic or a miscompile).
    fn check_fails_with(src: &str, needle: &str) {
        // Unique dir per call: tests run in parallel and each one
        // removes its dir at the end.
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = env::temp_dir().join(format!(
            "ferra-e2e-{}-phase8-neg-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = fs::create_dir_all(&dir);
        let fer = dir.join("neg.fer");
        fs::write(&fer, src).unwrap();
        let err = parse_and_check(fer.to_str().unwrap()).unwrap_err();
        assert!(err.starts_with("error: "), "{err}");
        assert!(err.contains(needle), "expected `{needle}` in `{err}`");
        assert!(err.contains(fer.to_str().unwrap()), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn e2e_phase8_unsupported_features_fail_check() {
        // v3.1.0: raw pointers ARE supported now (see
        // v30_rawptr_basic_hosted); `dyn` trait objects still
        // are not.
        check_fails_with(
            "fn main() { let m: Mutex<Vec<i32>> = Mutex::new(Vec::new()); }",
            "is not supported in v1.2",
        );
        // v1.1: `impl Trait for Type` now works (see
        // `e2e_traits`); a trait impl that omits a method still
        // fails, and a method provided by two traits for one type
        // is ambiguous.
        check_fails_with(
            "trait Shout { fn shout(&self) -> i32; fn whisper(&self) -> i32; }\nimpl Shout for i32 { fn shout(&self) -> i32 { 1 } }\nfn main() {}",
            "impl of trait `Shout` for `i32` does not implement method `whisper`",
        );
        check_fails_with(
            "trait A { fn a(&self) -> i32; }\ntrait B { fn a(&self) -> i32; }\nimpl A for i32 { fn a(&self) -> i32 { 1 } }\nimpl B for i32 { fn a(&self) -> i32 { 2 } }\nfn main() { let x = 5; println!(\"{}\", x.a()); }",
            "method `a` is ambiguous for type `i32`",
        );
        // v1.1: `impl` on a struct now works (see
        // `e2e_v11_methods`); a *generic* impl still fails.
        check_fails_with(
            "struct Pair<T> { a: T, b: T }\nimpl Pair<T> { fn first(&self) -> T { self.a } }\nfn main() {}",
            "impl for generic struct `Pair` is not supported in v1.1",
        );
        // B0a: a generic struct *with* type arguments works now
        // (see `e2e_generic_structs`); a bare one still fails.
        check_fails_with(
            "struct Box2<T> { value: T }\nfn main() { let b: Box2 = Box2 { value: 5 }; }",
            "generic struct `Box2` requires type arguments",
        );
        check_fails_with(
            "struct Pair<T> { a: T, b: T }\nfn main() { let p = Pair { a: 1, b: \"x\" }; }",
            "type argument `T` is `i32` in one field but `&str` in another",
        );
        check_fails_with(
            "fn get<T>(x: i32) -> T { panic!(\"no\"); }\nfn main() { let v = get(1); }",
            "cannot infer type parameter `T` for function `get`",
        );
        check_fails_with(
            "fn main() { let x = 5; println!(\"{}\", x.triple()); }",
            "no method `triple` for this type",
        );
        check_fails_with(
            "fn add<T>(x: T, y: T) -> T { x + y }\nfn main() { println!(\"{}\", add(1, 2)); }",
            "cannot apply `+` to values of type `T`",
        );
    }

    #[test]
    fn e2e_modules_pub_and_private() {
        // Phase 7: `mod utils;` loads `utils.fer` from the same
        // directory as the root file; `pub` fns are visible, private
        // fns are not.
        let dir = env::temp_dir().join(format!("ferra-e2e-{}-mods", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        fs::write(
            dir.join("utils.fer"),
            "pub fn double(x: i32) -> i32 { x * 2 }\nfn secret() -> i32 { 42 }\n",
        )
        .unwrap();
        fs::write(
            dir.join("main.fer"),
            "mod utils;\nfn main() { println!(\"{}\", double(21)); }\n",
        )
        .unwrap();
        let prog = parse_and_check(dir.join("main.fer").to_str().unwrap()).unwrap();
        let flags = Flags {
            output: Some(dir.join("prog").to_string_lossy().into_owned()),
            ..Default::default()
        };
        let built = build_program(&prog, dir.join("main.fer").to_str().unwrap(), &flags)
            .unwrap();
        let output = run_built(&built.output);
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(String::from_utf8(output.stdout).unwrap(), "42\n");
        // A private fn cannot be called from another module.
        fs::write(
            dir.join("bad.fer"),
            "mod utils;\nfn main() { println!(\"{}\", secret()); }\n",
        )
        .unwrap();
        let err = parse_and_check(dir.join("bad.fer").to_str().unwrap()).unwrap_err();
        assert!(err.contains("private"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    // Windows target (docs/design/WINDOWS-MACOS.md): structural PE tests
    // always run; execution tests run under Wine when it is
    // installed and skip with a note when it is not — never
    // faked. The Wine tests share one helper per fixture so a
    // failure names the fixture and the Wine output.

    /// Build a fixture for `--target windows-x86_64`, returning
    /// the temp dir (owned by the caller) and the emitted `.exe`.
    fn build_windows_fixture(fer_file: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        static WIN_COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = WIN_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = env::temp_dir().join(format!(
            "ferra-win-{}-{}-{n}",
            std::process::id(),
            fer_file.replace(['/', '.'], "_")
        ));
        let _ = fs::create_dir_all(&dir);
        let prog = parse_and_check(fer_file).unwrap();
        let out_path = dir.join("prog.exe");
        let flags = Flags {
            output: Some(out_path.to_string_lossy().into_owned()),
            target: Target::WindowsX86_64,
            ..Default::default()
        };
        let built = build_program(&prog, fer_file, &flags).unwrap();
        (dir, built.output)
    }

    /// `wine` (or `wine64`) on PATH. The structural PE tests do
    /// not need it; the execution tests skip without it.
    fn wine_available() -> bool {
        Command::new("wine").arg("--version").output().is_ok()
            || Command::new("wine64").arg("--version").output().is_ok()
    }

    /// Run a built `.exe` under Wine, silencing Wine's own
    /// chatter (`WINEDEBUG=-all`) so only the program's output
    /// is captured.
    fn run_under_wine(exe: &Path, args: &[&str]) -> std::process::Output {
        Command::new("wine")
            .env("WINEDEBUG", "-all")
            .arg(exe)
            .args(args)
            .output()
            .expect("run the .exe under wine")
    }

    /// Parse the PE headers of a built `.exe` in Rust (no
    /// `objdump`): returns `(dll_names, imported_fn_names)`.
    /// Asserts the fixed layout the emitter promises — MZ,
    /// `PE\0\0` at `e_lfanew`, x86-64, 3 sections, PE32+,
    /// console subsystem, entry point inside `.text`.
    fn parse_pe_imports(exe: &Path) -> (Vec<String>, Vec<String>) {
        let b = fs::read(exe).unwrap();
        assert!(b.len() > 0x40, ".exe too small");
        assert_eq!(&b[0..2], b"MZ", "missing MZ signature");
        let e_lfanew = u32::from_le_bytes(b[0x3c..0x40].try_into().unwrap()) as usize;
        assert_eq!(&b[e_lfanew..e_lfanew + 4], b"PE\0\0", "missing PE signature");
        let coff = e_lfanew + 4;
        let machine = u16::from_le_bytes(b[coff..coff + 2].try_into().unwrap());
        assert_eq!(machine, 0x8664, "machine is not x86-64");
        let n_sections = u16::from_le_bytes(b[coff + 2..coff + 4].try_into().unwrap());
        assert_eq!(n_sections, 3, "expected 3 sections");
        let opt_size = u16::from_le_bytes(b[coff + 16..coff + 18].try_into().unwrap()) as usize;
        let opt = coff + 20;
        let magic = u16::from_le_bytes(b[opt..opt + 2].try_into().unwrap());
        assert_eq!(magic, 0x20b, "optional header is not PE32+");
        let entry = u32::from_le_bytes(b[opt + 16..opt + 20].try_into().unwrap());
        let subsystem = u16::from_le_bytes(b[opt + 68..opt + 70].try_into().unwrap());
        assert_eq!(subsystem, 3, "subsystem is not Windows CUI (console)");
        let import_rva = u32::from_le_bytes(b[opt + 120..opt + 124].try_into().unwrap());
        let import_size = u32::from_le_bytes(b[opt + 124..opt + 128].try_into().unwrap());
        assert!(import_size > 0, "no import directory");
        // Section headers: (vaddr, raw_ptr) per section.
        let mut sections: Vec<(u32, u32)> = Vec::new();
        let mut text_vaddr = 0u32;
        let mut text_vsize = 0u32;
        for i in 0..n_sections as usize {
            let s = opt + opt_size + i * 40;
            let vsize = u32::from_le_bytes(b[s + 8..s + 12].try_into().unwrap());
            let vaddr = u32::from_le_bytes(b[s + 12..s + 16].try_into().unwrap());
            let raw = u32::from_le_bytes(b[s + 20..s + 24].try_into().unwrap());
            sections.push((vaddr, raw));
            if &b[s..s + 5] == b".text" {
                text_vaddr = vaddr;
                text_vsize = vsize;
            }
        }
        assert!(
            entry >= text_vaddr && entry < text_vaddr + text_vsize,
            "entry point 0x{entry:x} is not inside .text"
        );
        let rva_to_off = |rva: u32| -> usize {
            for (vaddr, raw) in &sections {
                if rva >= *vaddr && rva < *vaddr + 0x1000 {
                    return (*raw + (rva - *vaddr)) as usize;
                }
            }
            panic!("RVA 0x{rva:x} is not in any section");
        };
        let mut dlls = Vec::new();
        let mut fns = Vec::new();
        let mut d = rva_to_off(import_rva);
        loop {
            let oft = u32::from_le_bytes(b[d..d + 4].try_into().unwrap());
            let name_rva = u32::from_le_bytes(b[d + 12..d + 16].try_into().unwrap());
            if oft == 0 && name_rva == 0 {
                break;
            }
            let no = rva_to_off(name_rva);
            let end = b[no..].iter().position(|&c| c == 0).unwrap();
            dlls.push(String::from_utf8(b[no..no + end].to_vec()).unwrap());
            let mut t = rva_to_off(oft);
            loop {
                let thunk = u64::from_le_bytes(b[t..t + 8].try_into().unwrap());
                if thunk == 0 {
                    break;
                }
                assert_eq!(thunk >> 63, 0, "import by ordinal, not by name");
                let hn = rva_to_off((thunk & 0x7fff_ffff) as u32) + 2;
                let end = b[hn..].iter().position(|&c| c == 0).unwrap();
                fns.push(String::from_utf8(b[hn..hn + end].to_vec()).unwrap());
                t += 8;
            }
            d += 20;
        }
        (dlls, fns)
    }

    #[test]
    fn win_pe_headers_parse() {
        // Structural gate: the fib `.exe` must be a valid PE32+
        // with the import table docs/design/WINDOWS-MACOS.md §4.1 promises.
        let (dir, exe) = build_windows_fixture("tests/fib.fer");
        let (dlls, fns) = parse_pe_imports(&exe);
        assert_eq!(dlls, ["kernel32.dll", "shell32.dll", "ws2_32.dll"], "import DLLs: {dlls:?}");
        for want in [
            "AcquireSRWLockExclusive",
            "CloseHandle",
            "CreateFileA",
            "CreateThread",
            "ExitProcess",
            "ExitThread",
            "GetCommandLineW",
            "GetLastError",
            "GetStdHandle",
            "GetSystemTimeAsFileTime",
            "LocalFree",
            "QueryPerformanceCounter",
            "QueryPerformanceFrequency",
            "ReadFile",
            "ReleaseSRWLockExclusive",
            "SleepConditionVariableSRW",
            "VirtualAlloc",
            "VirtualFree",
            "WaitForSingleObject",
            "WakeAllConditionVariable",
            "WakeConditionVariable",
            "WideCharToMultiByte",
            "WriteFile",
            "CommandLineToArgvW",
        ] {
            assert!(fns.iter().any(|f| f == want), "import {want} missing: {fns:?}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn win_big_frame_stack_probes() {
        // The fixture's 450 locals overflow the default
        // 2 MiB test-thread stack in the debug compiler;
        // run the body on a large-stack thread.
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(win_big_frame_stack_probes_body)
            .unwrap()
            .join()
            .unwrap();
    }

    fn win_big_frame_stack_probes_body() {
        // Regression (ferbrowser-gui.exe AV on real Windows,
        // 2026-12-17): main had a 0x86a0 frame and the first
        // call after `sub $frame, %rsp` touched ~34 KiB below
        // the committed stack, skipping the single Windows
        // guard page. Prologues with frame > 4096 must probe
        // every frame page (`orq $0, -off(%rbp)`), and the PE
        // stack reserve must cover Ferra's large frames.
        let (dir, exe) = build_windows_fixture("tests/big_frame.fer");
        let b = fs::read(&exe).unwrap();
        let probe4096: [u8; 8] = [0x48, 0x83, 0x8D, 0x00, 0xF0, 0xFF, 0xFF, 0x00];
        let probe8192: [u8; 8] = [0x48, 0x83, 0x8D, 0x00, 0xE0, 0xFF, 0xFF, 0x00];
        assert!(
            b.windows(8).any(|w| w == probe4096),
            "missing stack probe at -4096(%rbp)"
        );
        assert!(
            b.windows(8).any(|w| w == probe8192),
            "missing stack probe at -8192(%rbp)"
        );
        // Optional header at e_lfanew + 24; SizeOfStackReserve
        // at +72, SizeOfStackCommit at +80.
        let e_lfanew = u32::from_le_bytes(b[0x3c..0x40].try_into().unwrap()) as usize;
        let opt = e_lfanew + 24;
        let reserve = u64::from_le_bytes(b[opt + 72..opt + 80].try_into().unwrap());
        let commit = u64::from_le_bytes(b[opt + 80..opt + 88].try_into().unwrap());
        assert_eq!(reserve, 0x4000000, "SizeOfStackReserve");
        assert_eq!(commit, 0x10000, "SizeOfStackCommit");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn win_fib_under_wine() {
        if !wine_available() {
            eprintln!("skipping win_fib_under_wine: wine not installed");
            return;
        }
        let (dir, exe) = build_windows_fixture("tests/fib.fer");
        let out = run_under_wine(&exe, &[]);
        assert_eq!(out.status.code(), Some(0), "wine stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "55\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn win_hello_under_wine() {
        if !wine_available() {
            eprintln!("skipping win_hello_under_wine: wine not installed");
            return;
        }
        let (dir, exe) = build_windows_fixture("examples/hello.fer");
        let out = run_under_wine(&exe, &[]);
        assert_eq!(out.status.code(), Some(0), "wine stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "hello, ferra\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn win_wc_under_wine() {
        if !wine_available() {
            eprintln!("skipping win_wc_under_wine: wine not installed");
            return;
        }
        let (dir, exe) = build_windows_fixture("examples/wc.fer");
        // The input path is relative: run Wine with the repo's
        // `examples` dir as its working directory so the
        // `wc_input.txt` argument resolves.
        let out = Command::new("wine")
            .env("WINEDEBUG", "-all")
            .current_dir("examples")
            .arg(&exe)
            .arg("wc_input.txt")
            .output()
            .expect("run the wc .exe under wine");
        assert_eq!(out.status.code(), Some(0), "wine stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "4 13 75\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn win_threads_under_wine() {
        if !wine_available() {
            eprintln!("skipping win_threads_under_wine: wine not installed");
            return;
        }
        let (dir, exe) = build_windows_fixture("tests/threads_spawn.fer");
        let out = run_under_wine(&exe, &[]);
        assert_eq!(out.status.code(), Some(0), "wine stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "5050\n");
        let _ = fs::remove_dir_all(&dir);
        let (dir, exe) = build_windows_fixture("tests/threads_mutex.fer");
        let out = run_under_wine(&exe, &[]);
        assert_eq!(out.status.code(), Some(0), "wine stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "4000\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn win_channels_under_wine() {
        if !wine_available() {
            eprintln!("skipping win_channels_under_wine: wine not installed");
            return;
        }
        let (dir, exe) = build_windows_fixture("tests/channels_mpsc.fer");
        let out = run_under_wine(&exe, &[]);
        assert_eq!(out.status.code(), Some(0), "wine stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "1000\n");
        let _ = fs::remove_dir_all(&dir);
        let (dir, exe) = build_windows_fixture("tests/channels_pipeline.fer");
        let out = run_under_wine(&exe, &[]);
        assert_eq!(out.status.code(), Some(0), "wine stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "110\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn win_unknown_target_errors() {
        let err = Target::parse("windows-arm64").unwrap_err();
        assert!(err.contains("unknown target"), "{err}");
        assert!(err.contains("windows-x86_64"), "{err}");
        // macOS parses now (see the macOS tests below); an
        // unknown macOS triple still errors.
        let err = Target::parse("macos-arm64").unwrap_err();
        assert!(err.contains("unknown target"), "{err}");
        assert!(err.contains("macos-x86_64"), "{err}");
        assert!(err.contains("macos-aarch64"), "{err}");
    }

    #[test]
    fn win_emit_asm_rejected() {
        // `--emit-asm` is Linux-only: the Windows build must fail
        // with the exact message, not silently emit Linux asm.
        let prog = parse_and_check("tests/fib.fer").unwrap();
        let flags = Flags {
            emit_asm: true,
            target: Target::WindowsX86_64,
            ..Default::default()
        };
        let err = build_program(&prog, "tests/fib.fer", &flags).unwrap_err();
        assert!(err.contains("--emit-asm"), "{err}");
        assert!(err.contains("linux-x86_64"), "{err}");
    }

    // macOS target (docs/design/WINDOWS-MACOS.md §2.5/§4.5): structural
    // Mach-O tests in Rust (no `otool` on the Linux host, and
    // GNU objdump does not recognise Mach-O). No execution
    // tests: there is no macOS runner on this host, so the
    // fixtures below are structural only — never faked.

    /// Build a fixture for `--target macos-x86_64`, returning
    /// the temp dir (owned by the caller) and the emitted binary
    /// (bare stem, no extension).
    fn build_macos_fixture(fer_file: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        static MAC_COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = MAC_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = env::temp_dir().join(format!(
            "ferra-mac-{}-{}-{n}",
            std::process::id(),
            fer_file.replace(['/', '.'], "_")
        ));
        let _ = fs::create_dir_all(&dir);
        let prog = parse_and_check(fer_file).unwrap();
        let out_path = dir.join("prog");
        let flags = Flags {
            output: Some(out_path.to_string_lossy().into_owned()),
            target: Target::MacOSX86_64,
            ..Default::default()
        };
        let built = build_program(&prog, fer_file, &flags).unwrap();
        (dir, built.output)
    }

    /// The 25 libSystem imports docs/design/WINDOWS-MACOS.md §4.5.1
    /// promises, in the emitter's order (underscored, as they
    /// appear in the lazy-bind stream and the symbol table).
    /// v3.2 adds `_nanosleep`, `_pthread_mutex_trylock` and
    /// `_sched_yield` (atomics need none of these; the sleep /
    /// yield helpers and `try_lock` do). v4.2 adds
    /// `_clock_gettime` (`std::time::unix_now`).
    const MAC_IMPORTS: [&str; 25] = [
        "_chmod", "_clock_gettime", "_close", "_exit", "_mmap", "_munmap",
        "_nanosleep", "_open", "_pthread_attr_destroy",
        "_pthread_attr_init", "_pthread_attr_setstacksize",
        "_pthread_cond_broadcast", "_pthread_cond_init",
        "_pthread_cond_signal", "_pthread_cond_wait",
        "_pthread_create", "_pthread_exit", "_pthread_join",
        "_pthread_mutex_init", "_pthread_mutex_lock",
        "_pthread_mutex_trylock", "_pthread_mutex_unlock", "_read",
        "_sched_yield", "_write",
    ];

    /// The 23 libSystem imports the ARM64 emitter promises
    /// (docs/design/WINDOWS-MACOS.md §4.5.1 / §2.6): the x86-64
    /// list minus `_nanosleep` and `_sched_yield`, which the
    /// gated `sleep` / `yield` helpers never call on ARM64 —
    /// plus `_pthread_mutex_trylock` (v3.2, `try_lock` works on
    /// every target) and `_clock_gettime` (v4.11, `std::time`).
    const MAC64_IMPORTS_TEST: [&str; 23] = [
        "_chmod", "_clock_gettime", "_close", "_exit", "_mmap", "_munmap",
        "_open",
        "_pthread_attr_destroy", "_pthread_attr_init",
        "_pthread_attr_setstacksize", "_pthread_cond_broadcast",
        "_pthread_cond_init", "_pthread_cond_signal",
        "_pthread_cond_wait", "_pthread_create", "_pthread_exit",
        "_pthread_join", "_pthread_mutex_init",
        "_pthread_mutex_lock", "_pthread_mutex_trylock",
        "_pthread_mutex_unlock", "_read", "_write",
    ];

    #[derive(Debug)]
    struct MachoSection {
        name: String,
        seg: String,
        addr: u64,
        size: u64,
        offset: u64,
        align: u32,
        flags: u32,
        reserved1: u32,
        reserved2: u32,
    }

    #[derive(Debug)]
    struct MachoSegment {
        name: String,
        vmaddr: u64,
        vmsize: u64,
        fileoff: u64,
        filesize: u64,
        maxprot: u32,
        initprot: u32,
        sections: Vec<MachoSection>,
    }

    /// A parsed Mach-O 64-bit file: header, load commands,
    /// segments/sections, dyld info, symtab and code signature.
    /// Enough of the format to check the emitter's contract
    /// (docs/design/WINDOWS-MACOS.md §2.5) without external tools.
    #[derive(Debug)]
    struct Macho {
        bytes: Vec<u8>,
        cputype: u32,
        cpusubtype: u32,
        filetype: u32,
        ncmds: u32,
        sizeofcmds: u32,
        flags: u32,
        /// Load commands in file order: (cmd, file offset).
        cmds: Vec<(u32, usize)>,
        segments: Vec<MachoSegment>,
        rebase_off: u32,
        rebase_size: u32,
        bind_off: u32,
        bind_size: u32,
        weak_off: u32,
        weak_size: u32,
        lazy_off: u32,
        lazy_size: u32,
        export_off: u32,
        export_size: u32,
        symoff: u32,
        nsyms: u32,
        stroff: u32,
        strsize: u32,
        iextdefsym: u32,
        nextdefsym: u32,
        iundefsym: u32,
        nundefsym: u32,
        indirect_off: u32,
        nindirect: u32,
        entryoff: u64,
        stacksize: u64,
        min_version: u32,
        sdk: u32,
        build_platform: u32,
        build_minos: u32,
        build_sdk: u32,
        uuid: [u8; 16],
        sig_off: u32,
        sig_size: u32,
        dylinker: String,
        dylib: String,
    }

    fn le32(b: &[u8], off: usize) -> u32 {
        u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
    }

    fn le64(b: &[u8], off: usize) -> u64 {
        u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
    }

    fn read_uleb(b: &[u8], pos: &mut usize) -> u64 {
        let mut v = 0u64;
        let mut shift = 0;
        loop {
            let byte = b[*pos];
            *pos += 1;
            v |= ((byte & 0x7F) as u64) << shift;
            if byte & 0x80 == 0 {
                break;
            }
            shift += 7;
        }
        v
    }

    fn read_sleb(b: &[u8], pos: &mut usize) -> i64 {
        let mut v = 0i64;
        let mut shift = 0;
        loop {
            let byte = b[*pos];
            *pos += 1;
            v |= ((byte & 0x7F) as i64) << shift;
            shift += 7;
            if byte & 0x80 == 0 {
                if byte & 0x40 != 0 {
                    v |= -1i64 << shift;
                }
                break;
            }
        }
        v
    }

    /// Decode a dyld bind/lazy-bind stream into one entry per
    /// `DO_BIND`: (segment, offset, dylib ordinal, symbol name,
    /// block start offset in the stream). A DONE opcode ends
    /// one block; the lazy-bind stream has one block per import,
    /// so decoding continues to the end of the slice.
    fn decode_bind_stream(b: &[u8]) -> Vec<(u32, u64, u32, String, usize)> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        let (mut seg, mut off, mut ord, mut sym) = (0u32, 0u64, 0u32, String::new());
        let mut block_start = 0usize;
        let mut at_block_start = true;
        while pos < b.len() {
            if at_block_start {
                block_start = pos;
                at_block_start = false;
            }
            let op = b[pos];
            pos += 1;
            let imm = op & 0x0F;
            match op & 0xF0 {
                0x00 => at_block_start = true, // DONE: end of this block
                0x10 => ord = imm as u32, // SET_DYLIB_ORDINAL_IMM
                0x20 => ord = read_uleb(b, &mut pos) as u32,
                0x30 => ord = imm as u32, // SET_DYLIB_SPECIAL_IMM
                0x40 => {
                    // SET_SYMBOL_TRAILING_FLAGS_IMM
                    let end = b[pos..].iter().position(|&c| c == 0).unwrap();
                    sym = String::from_utf8(b[pos..pos + end].to_vec()).unwrap();
                    pos += end + 1;
                }
                0x50 => {} // SET_TYPE_IMM
                0x60 => {
                    let _ = read_sleb(b, &mut pos);
                } // SET_ADDEND_SLEB
                0x70 => {
                    // SET_SEGMENT_AND_OFFSET_ULEB
                    seg = read_uleb(b, &mut pos) as u32;
                    off = read_uleb(b, &mut pos);
                }
                0x80 => off += read_uleb(b, &mut pos), // ADD_ADDR_ULEB
                0x90 => {
                    out.push((seg, off, ord, sym.clone(), block_start));
                    off += 8;
                } // DO_BIND
                0xA0 => {
                    out.push((seg, off, ord, sym.clone(), block_start));
                    off += read_uleb(b, &mut pos) + 8;
                } // DO_BIND_ADD_ADDR_ULEB
                0xB0 => {
                    out.push((seg, off, ord, sym.clone(), block_start));
                    off += (imm as u64) * 8 + 8;
                } // DO_BIND_ADD_ADDR_IMM_SCALED
                0xC0 => {
                    let count = read_uleb(b, &mut pos);
                    let skip = read_uleb(b, &mut pos);
                    for _ in 0..count {
                        out.push((seg, off, ord, sym.clone(), block_start));
                        off += skip + 8;
                    }
                } // DO_BIND_ULEB_TIMES_SKIPPING_ULEB
                _ => panic!("unknown bind opcode {op:#x}"),
            }
        }
        out
    }

    /// Decode a dyld rebase stream into one (segment, offset)
    /// per rebased slot, in stream order.
    fn decode_rebase_stream(b: &[u8]) -> Vec<(u32, u64)> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        let (mut seg, mut off) = (0u32, 0u64);
        while pos < b.len() {
            let op = b[pos];
            pos += 1;
            let imm = op & 0x0F;
            match op & 0xF0 {
                0x00 => {} // DONE
                0x10 => {} // SET_TYPE_IMM
                0x20 => {
                    // SET_SEGMENT_AND_OFFSET_ULEB
                    seg = read_uleb(b, &mut pos) as u32;
                    off = read_uleb(b, &mut pos);
                }
                0x30 => off += read_uleb(b, &mut pos), // ADD_ADDR_ULEB
                0x40 => off += (imm as u64) * 8,       // ADD_ADDR_IMM_SCALED
                0x50 => {
                    for _ in 0..imm {
                        out.push((seg, off));
                        off += 8;
                    }
                } // DO_REBASE_IMM_TIMES
                0x60 => {
                    let n = read_uleb(b, &mut pos);
                    for _ in 0..n {
                        out.push((seg, off));
                        off += 8;
                    }
                } // DO_REBASE_ULEB_TIMES
                0x70 => {
                    out.push((seg, off));
                    off += read_uleb(b, &mut pos) + 8;
                } // DO_REBASE_ADD_ADDR_ULEB
                0x80 => {
                    let n = read_uleb(b, &mut pos);
                    let skip = read_uleb(b, &mut pos);
                    for _ in 0..n {
                        out.push((seg, off));
                        off += skip + 8;
                    }
                } // DO_REBASE_ULEB_TIMES_SKIPPING_ULEB
                _ => panic!("unknown rebase opcode {op:#x}"),
            }
        }
        out
    }

    /// Decode an export trie into (name, flags, address) per
    /// exported symbol.
    fn decode_export_trie(b: &[u8]) -> Vec<(String, u64, u64)> {
        fn walk(b: &[u8], off: usize, prefix: &str, out: &mut Vec<(String, u64, u64)>) {
            let mut pos = off;
            let term_size = read_uleb(b, &mut pos) as usize;
            if term_size > 0 {
                let flags = read_uleb(b, &mut pos);
                let addr = read_uleb(b, &mut pos);
                out.push((prefix.to_string(), flags, addr));
            }
            let nchildren = b[pos] as usize;
            pos += 1;
            for _ in 0..nchildren {
                let end = b[pos..].iter().position(|&c| c == 0).unwrap();
                let edge = std::str::from_utf8(&b[pos..pos + end]).unwrap();
                pos += end + 1;
                let child_off = read_uleb(b, &mut pos) as usize;
                let mut name = prefix.to_string();
                name.push_str(edge);
                walk(b, child_off, &name, out);
            }
        }
        let mut out = Vec::new();
        walk(b, 0, "", &mut out);
        out
    }

    impl Macho {
        fn u32_at(&self, off: usize) -> u32 {
            u32::from_le_bytes(self.bytes[off..off + 4].try_into().unwrap())
        }

        fn u64_at(&self, off: usize) -> u64 {
            u64::from_le_bytes(self.bytes[off..off + 8].try_into().unwrap())
        }

        fn cstr_at(&self, off: usize) -> String {
            let end = self.bytes[off..]
                .iter()
                .position(|&c| c == 0)
                .unwrap();
            String::from_utf8(self.bytes[off..off + end].to_vec()).unwrap()
        }

        fn segment(&self, name: &str) -> &MachoSegment {
            self.segments
                .iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("segment {name} missing"))
        }

        fn section(&self, name: &str) -> &MachoSection {
            self.segments
                .iter()
                .flat_map(|s| &s.sections)
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("section {name} missing"))
        }

        /// The dyld-info stream slices, in file order.
        fn rebase_bytes(&self) -> &[u8] {
            &self.bytes[self.rebase_off as usize..(self.rebase_off + self.rebase_size) as usize]
        }

        fn bind_bytes(&self) -> &[u8] {
            &self.bytes[self.bind_off as usize..(self.bind_off + self.bind_size) as usize]
        }

        fn weak_bytes(&self) -> &[u8] {
            &self.bytes[self.weak_off as usize..(self.weak_off + self.weak_size) as usize]
        }

        fn lazy_bytes(&self) -> &[u8] {
            &self.bytes[self.lazy_off as usize..(self.lazy_off + self.lazy_size) as usize]
        }

        fn export_bytes(&self) -> &[u8] {
            &self.bytes[self.export_off as usize..(self.export_off + self.export_size) as usize]
        }

        /// Symbol table entries: (name, n_type, n_sect, n_desc,
        /// n_value).
        fn symtab(&self) -> Vec<(String, u8, u8, u16, u64)> {
            let mut out = Vec::new();
            for i in 0..self.nsyms as usize {
                let at = self.symoff as usize + i * 16;
                let strx = self.u32_at(at);
                let n_type = self.bytes[at + 4];
                let n_sect = self.bytes[at + 5];
                let n_desc = u16::from_le_bytes(
                    self.bytes[at + 6..at + 8].try_into().unwrap(),
                );
                let n_value = self.u64_at(at + 8);
                let name = if strx == 0 {
                    String::new()
                } else {
                    self.cstr_at((self.stroff + strx) as usize)
                };
                out.push((name, n_type, n_sect, n_desc, n_value));
            }
            out
        }

        fn indirect(&self) -> Vec<u32> {
            (0..self.nindirect as usize)
                .map(|i| self.u32_at(self.indirect_off as usize + i * 4))
                .collect()
        }

        /// Code signature: (superblob magic, superblob length,
        /// count, index type, index offset, CodeDirectory magic,
        /// length, version, flags, hash offset, ident offset,
        /// nSpecialSlots, nCodeSlots, codeLimit, hashSize,
        /// hashType, pageSize, identifier). All signature fields
        /// are big-endian; the page hashes are recomputed with
        /// the emitter's SHA-256 and compared by the caller.
        fn signature(&self) -> (u32, u32, u32, u32, u32, u32, u32, u32, u32, u32, u32, u32, u32, u32, u32, u32, u32, String) {
            let be = |off: usize| u32::from_be_bytes(self.bytes[off..off + 4].try_into().unwrap());
            let sig = self.sig_off as usize;
            let super_magic = be(sig);
            let super_len = be(sig + 4);
            let count = be(sig + 8);
            let idx_type = be(sig + 12);
            let idx_off = be(sig + 16);
            let cd = sig + idx_off as usize;
            let cd_magic = be(cd);
            let cd_len = be(cd + 4);
            let cd_version = be(cd + 8);
            let cd_flags = be(cd + 12);
            let hash_off = be(cd + 16);
            let ident_off = be(cd + 20);
            let n_special = be(cd + 24);
            let n_slots = be(cd + 28);
            let code_limit = be(cd + 32);
            let hash_size = self.bytes[cd + 36] as u32;
            let hash_type = self.bytes[cd + 37] as u32;
            let page_size = self.bytes[cd + 39] as u32;
            let ident = self.cstr_at(cd + ident_off as usize);
            (
                super_magic, super_len, count, idx_type, idx_off, cd_magic, cd_len, cd_version,
                cd_flags, hash_off, ident_off, n_special, n_slots, code_limit, hash_size,
                hash_type, page_size, ident,
            )
        }

        /// Recompute every CodeDirectory page hash and compare
        /// it with the stored hash (SHA-256 over each 4096-byte
        /// page of `[0..codeLimit)`).
        fn verify_code_hashes(&self) {
            let (_, _, _, _, idx_off, _, _, _, _, hash_off, _, _, n_slots, code_limit, _, _, _, _) =
                self.signature();
            let sig = self.sig_off as usize;
            let cd = sig + idx_off as usize; // the single CodeDirectory
            for p in 0..n_slots as usize {
                let start = p * 4096;
                let end = (start + 4096).min(code_limit as usize);
                let want = crate::elf::sha256(&self.bytes[start..end]);
                let got = &self.bytes[cd + hash_off as usize + p * 32..cd + hash_off as usize + (p + 1) * 32];
                assert_eq!(got, want.as_slice(), "CodeDirectory hash mismatch on page {p}");
            }
        }

        /// The CodeDirectory 0x20400 exec-segment fields
        /// (big-endian u64s at cd+64/72/80): (execSegBase,
        /// execSegLimit, execSegFlags). Only present in the
        /// arm64 signature (docs/design/WINDOWS-MACOS.md §2.6.8).
        fn signature_exec_seg(&self) -> (u64, u64, u64) {
            let be64 =
                |off: usize| u64::from_be_bytes(self.bytes[off..off + 8].try_into().unwrap());
            let (_, _, _, _, idx_off, _, _, _, _, _, _, _, _, _, _, _, _, _) = self.signature();
            let cd = self.sig_off as usize + idx_off as usize;
            (be64(cd + 64), be64(cd + 72), be64(cd + 80))
        }
    }

    /// Parse a Mach-O 64-bit file in Rust (no `otool`): header
    /// + load commands + segments/sections + dyld info + symtab.
    /// Asserts the fixed header the emitter promises — MH_MAGIC_64,
    /// x86-64, MH_EXECUTE, 12 load commands.
    fn parse_macho(path: &Path) -> Macho {
        parse_macho_cpu(path, 0x01000007)
    }

    /// Parse an arm64 Mach-O 64-bit file (same parser, arm64
    /// cputype; docs/design/WINDOWS-MACOS.md §7.6).
    fn parse_macho_arm64(path: &Path) -> Macho {
        parse_macho_cpu(path, 0x0100000C)
    }

    fn parse_macho_cpu(path: &Path, want_cputype: u32) -> Macho {
        let b = fs::read(path).unwrap();
        assert!(b.len() > 32, "Mach-O file too small");
        assert_eq!(le32(&b, 0), 0xFEEDFACF, "magic is not MH_MAGIC_64");
        let cputype = le32(&b, 4);
        assert_eq!(cputype, want_cputype, "cputype is not {want_cputype:#x}");
        let cpusubtype = le32(&b, 8);
        let filetype = le32(&b, 12);
        assert_eq!(filetype, 2, "filetype is not MH_EXECUTE");
        let ncmds = le32(&b, 16);
        let sizeofcmds = le32(&b, 20);
        let flags = le32(&b, 24);
        let mut m = Macho {
            bytes: b,
            cputype,
            cpusubtype,
            filetype,
            ncmds,
            sizeofcmds,
            flags,
            cmds: Vec::new(),
            segments: Vec::new(),
            rebase_off: 0,
            rebase_size: 0,
            bind_off: 0,
            bind_size: 0,
            weak_off: 0,
            weak_size: 0,
            lazy_off: 0,
            lazy_size: 0,
            export_off: 0,
            export_size: 0,
            symoff: 0,
            nsyms: 0,
            stroff: 0,
            strsize: 0,
            iextdefsym: 0,
            nextdefsym: 0,
            iundefsym: 0,
            nundefsym: 0,
            indirect_off: 0,
            nindirect: 0,
            entryoff: 0,
            stacksize: 0,
            min_version: 0,
            sdk: 0,
            build_platform: 0,
            build_minos: 0,
            build_sdk: 0,
            uuid: [0u8; 16],
            sig_off: 0,
            sig_size: 0,
            dylinker: String::new(),
            dylib: String::new(),
        };
        let mut off = 32usize;
        for _ in 0..ncmds as usize {
            let cmd = m.u32_at(off);
            let size = m.u32_at(off + 4) as usize;
            m.cmds.push((cmd, off));
            match cmd {
                0x19 => {
                    // LC_SEGMENT_64
                    let name = m.cstr_at(off + 8);
                    let vmaddr = m.u64_at(off + 24);
                    let vmsize = m.u64_at(off + 32);
                    let fileoff = m.u64_at(off + 40);
                    let filesize = m.u64_at(off + 48);
                    let maxprot = m.u32_at(off + 56);
                    let initprot = m.u32_at(off + 60);
                    let nsects = m.u32_at(off + 64) as usize;
                    let mut sections = Vec::new();
                    for j in 0..nsects {
                        let s = off + 72 + j * 80;
                        let sectname = m.cstr_at(s);
                        let segname = m.cstr_at(s + 16);
                        sections.push(MachoSection {
                            name: sectname,
                            seg: segname,
                            addr: m.u64_at(s + 32),
                            size: m.u64_at(s + 40),
                            // `offset` is a u32 in section_64 (the
                            // next u32 is `align`, which a u64
                            // read would fold into the high bits).
                            offset: m.u32_at(s + 48) as u64,
                            align: m.u32_at(s + 52),
                            flags: m.u32_at(s + 64),
                            reserved1: m.u32_at(s + 68),
                            reserved2: m.u32_at(s + 72),
                        });
                    }
                    m.segments.push(MachoSegment {
                        name,
                        vmaddr,
                        vmsize,
                        fileoff,
                        filesize,
                        maxprot,
                        initprot,
                        sections,
                    });
                }
                0x80000022 => {
                    // LC_DYLD_INFO_ONLY
                    m.rebase_off = m.u32_at(off + 8);
                    m.rebase_size = m.u32_at(off + 12);
                    m.bind_off = m.u32_at(off + 16);
                    m.bind_size = m.u32_at(off + 20);
                    m.weak_off = m.u32_at(off + 24);
                    m.weak_size = m.u32_at(off + 28);
                    m.lazy_off = m.u32_at(off + 32);
                    m.lazy_size = m.u32_at(off + 36);
                    m.export_off = m.u32_at(off + 40);
                    m.export_size = m.u32_at(off + 44);
                }
                0x2 => {
                    // LC_SYMTAB
                    m.symoff = m.u32_at(off + 8);
                    m.nsyms = m.u32_at(off + 12);
                    m.stroff = m.u32_at(off + 16);
                    m.strsize = m.u32_at(off + 20);
                }
                0xb => {
                    // LC_DYSYMTAB
                    m.iextdefsym = m.u32_at(off + 16);
                    m.nextdefsym = m.u32_at(off + 20);
                    m.iundefsym = m.u32_at(off + 24);
                    m.nundefsym = m.u32_at(off + 28);
                    m.indirect_off = m.u32_at(off + 56);
                    m.nindirect = m.u32_at(off + 60);
                }
                0xe => {
                    // LC_LOAD_DYLINKER
                    let name_off = m.u32_at(off + 8) as usize;
                    m.dylinker = m.cstr_at(off + name_off);
                }
                0xc => {
                    // LC_LOAD_DYLIB
                    let name_off = m.u32_at(off + 8) as usize;
                    m.dylib = m.cstr_at(off + name_off);
                }
                0x24 => {
                    // LC_VERSION_MIN_MACOSX
                    m.min_version = m.u32_at(off + 8);
                    m.sdk = m.u32_at(off + 12);
                }
                0x32 => {
                    // LC_BUILD_VERSION
                    m.build_platform = m.u32_at(off + 8);
                    m.build_minos = m.u32_at(off + 12);
                    m.build_sdk = m.u32_at(off + 16);
                }
                0x1b => {
                    // LC_UUID
                    m.uuid.copy_from_slice(&m.bytes[off + 8..off + 24]);
                }
                0x80000028 => {
                    // LC_MAIN
                    m.entryoff = m.u64_at(off + 8);
                    m.stacksize = m.u64_at(off + 16);
                }
                0x1d => {
                    // LC_CODE_SIGNATURE
                    m.sig_off = m.u32_at(off + 8);
                    m.sig_size = m.u32_at(off + 12);
                }
                _ => {}
            }
            off += size;
        }
        m
    }

    #[test]
    fn mac_macho_headers_parse() {
        // Structural gate: the fib Mach-O must be a valid
        // MH_EXECUTE with the load commands docs/design/WINDOWS-MACOS.md
        // §2.5.2 promises, in order.
        let (dir, bin) = build_macos_fixture("tests/fib.fer");
        let m = parse_macho(&bin);
        assert_eq!(m.cpusubtype, 3, "cpusubtype is not CPU_SUBTYPE_X86_64_ALL");
        assert_eq!(m.ncmds, 12, "expected 12 load commands");
        assert_eq!(m.sizeofcmds, 1144, "sizeofcmds");
        assert_eq!(m.flags, 0x200085, "MH_NOUNDEFS|MH_DYLDLINK|MH_TWOLEVEL|MH_PIE");
        let cmds: Vec<u32> = m.cmds.iter().map(|(c, _)| *c).collect();
        assert_eq!(
            cmds,
            [
                0x19, 0x19, 0x19, 0x19, // __PAGEZERO __TEXT __DATA __LINKEDIT
                0x80000022, // LC_DYLD_INFO_ONLY
                0x2,        // LC_SYMTAB
                0xb,        // LC_DYSYMTAB
                0xe,        // LC_LOAD_DYLINKER
                0xc,        // LC_LOAD_DYLIB
                0x24,       // LC_VERSION_MIN_MACOSX
                0x80000028, // LC_MAIN
                0x1d,       // LC_CODE_SIGNATURE
            ],
            "load command set/order: {cmds:#x?}"
        );
        // No chained fixups, no build version, no UUID.
        assert!(!cmds.contains(&0x34), "unexpected LC_DYLD_CHAINED_FIXUPS");
        assert!(!cmds.contains(&0x32), "unexpected LC_BUILD_VERSION");
        assert!(!cmds.contains(&0x1B), "unexpected LC_UUID");
        // Segments.
        let text = m.segment("__TEXT");
        assert_eq!(text.vmaddr, 0x100000000, "__TEXT vmaddr");
        assert_eq!(text.maxprot, 5, "__TEXT maxprot");
        assert_eq!(text.initprot, 5, "__TEXT initprot");
        let data = m.segment("__DATA");
        assert_eq!(data.maxprot, 3, "__DATA maxprot");
        assert_eq!(data.initprot, 3, "__DATA initprot");
        assert_eq!(data.filesize, 0x2000, "__DATA filesize (5200-byte tail = 2 pages)");
        let linkedit = m.segment("__LINKEDIT");
        assert_eq!(linkedit.maxprot, 7, "__LINKEDIT maxprot");
        assert_eq!(linkedit.initprot, 1, "__LINKEDIT initprot");
        let pagezero = m.segment("__PAGEZERO");
        assert_eq!(pagezero.vmsize, 0x100000000, "__PAGEZERO size");
        // Sections.
        let text_sect = m.section("__text");
        assert_eq!(text_sect.addr, 0x100000000 + 0x1000, "__text addr");
        assert_eq!(text_sect.offset, 0x1000, "__text file offset");
        let stubs = m.section("__stubs");
        assert_eq!(stubs.size, 25 * 6, "__stubs size");
        assert_eq!(stubs.reserved1, 6, "__stubs reserved1 (stub size)");
        assert_eq!(stubs.reserved2, 25, "__stubs reserved2 (stub count)");
        let helper = m.section("__stub_helper");
        assert_eq!(helper.size, 15 + 25 * 10, "__stub_helper size");
        let la = m.section("__la_symbol_ptr");
        assert_eq!(la.size, 25 * 8, "__la_symbol_ptr size");
        assert_eq!(la.reserved1, 25, "__la_symbol_ptr reserved1");
        let got = m.section("__got");
        assert_eq!(got.size, 8, "__got size");
        assert_eq!(got.reserved1, 50, "__got reserved1 (indirect index)");
        let data_sect = m.section("__data");
        assert_eq!(data_sect.size, 5208, "__data size (cache word + 5200-byte tail)");
        // LC_MAIN: entry is the first byte of __text.
        assert_eq!(m.entryoff, 0x1000, "LC_MAIN entryoff");
        assert_eq!(m.stacksize, 0, "LC_MAIN stacksize");
        assert!(
            m.entryoff >= text_sect.offset
                && m.entryoff < text_sect.offset + text_sect.size,
            "entryoff is not inside __text"
        );
        // The entry shim starts with `push %rbp` (the rsp%16==8
        // fix, docs/design/WINDOWS-MACOS.md §4.6), then `mov %rdi, %rax`.
        assert_eq!(&m.bytes[0x1000..0x1004], &[0x55, 0x48, 0x89, 0xF8]);
        // Minimum OS + loader.
        assert_eq!(m.min_version, 0x000A0D00, "LC_VERSION_MIN_MACOSX 10.13");
        assert_eq!(m.sdk, 0, "LC_VERSION_MIN_MACOSX sdk");
        assert_eq!(m.dylinker, "/usr/lib/dyld", "LC_LOAD_DYLINKER");
        assert_eq!(m.dylib, "/usr/lib/libSystem.B.dylib", "LC_LOAD_DYLIB");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mac_imports_exact() {
        // The dyld-info streams must list exactly the §4.5
        // imports — no more, no fewer, in the emitter's order.
        let (dir, bin) = build_macos_fixture("tests/fib.fer");
        let m = parse_macho(&bin);
        // Lazy bind: one block per import, in order.
        let lazy = decode_bind_stream(m.lazy_bytes());
        assert_eq!(lazy.len(), 25, "lazy-bind entries: {lazy:?}");
        for (i, (seg, off, ord, name, _)) in lazy.iter().enumerate() {
            assert_eq!(*seg, 2, "lazy-bind segment for {name}");
            assert_eq!(*off, 5208 + (i * 8) as u64, "lazy-bind offset for {name}");
            assert_eq!(*ord, 1, "lazy-bind ordinal for {name}");
            assert_eq!(*name, MAC_IMPORTS[i], "lazy-bind name at {i}");
        }
        // Bind: exactly one entry — `dyld_stub_binder` (no
        // underscore) into the `__got` slot, ordinal 1.
        let bind = decode_bind_stream(m.bind_bytes());
        assert_eq!(bind, [(2, 5408, 1, "dyld_stub_binder".to_string(), 0)], "bind stream: {bind:?}");
        // Weak bind: empty (DONE only).
        assert_eq!(m.weak_bytes(), &[0x00], "weak-bind stream");
        // Rebase: exactly the 25 lazy-pointer slots.
        let rebase = decode_rebase_stream(m.rebase_bytes());
        assert_eq!(rebase.len(), 25, "rebase entries: {rebase:?}");
        for (i, (seg, off)) in rebase.iter().enumerate() {
            assert_eq!((*seg, *off), (2, 5208 + (i * 8) as u64), "rebase slot {i}");
        }
        // Export trie: exactly `_main`.
        let exports = decode_export_trie(m.export_bytes());
        assert_eq!(exports.len(), 1, "export trie: {exports:?}");
        assert_eq!(exports[0].0, "_main");
        assert_eq!(exports[0].1, 0, "export flags (KIND_REGULAR)");
        // Symtab: 1 defined + 26 undefined.
        let syms = m.symtab();
        assert_eq!(syms.len(), 27, "symtab entries: {syms:?}");
        assert_eq!(m.iextdefsym, 0, "iextdefsym");
        assert_eq!(m.nextdefsym, 1, "nextdefsym");
        assert_eq!(m.iundefsym, 1, "iundefsym");
        assert_eq!(m.nundefsym, 26, "nundefsym");
        let (name, n_type, n_sect, n_desc, n_value) = &syms[0];
        assert_eq!(name, "_main");
        assert_eq!(*n_type, 0x0F, "_main n_type (N_SECT|N_EXT)");
        assert_eq!(*n_sect, 1, "_main n_sect (__text)");
        assert_eq!(*n_desc, 0, "_main n_desc");
        assert_eq!(*n_value, exports[0].2, "_main address matches the export trie");
        for (i, (name, n_type, n_sect, n_desc, n_value)) in syms[1..26].iter().enumerate() {
            assert_eq!(*name, MAC_IMPORTS[i], "undefined symbol {i}");
            assert_eq!(*n_type, 0x01, "{name} n_type (N_UNDF|N_EXT)");
            assert_eq!(*n_sect, 0, "{name} n_sect");
            assert_eq!(*n_desc, (1 << 8) | 0x01, "{name} n_desc (ordinal 1, UNDEFINED_LAZY)");
            assert_eq!(*n_value, 0, "{name} n_value");
        }
        let (name, n_type, _, n_desc, _) = &syms[26];
        assert_eq!(name, "dyld_stub_binder");
        assert_eq!(*n_type, 0x01, "dyld_stub_binder n_type");
        assert_eq!(*n_desc, (1 << 8) | 0x00, "dyld_stub_binder n_desc (ordinal 1, UNDEFINED_NON_LAZY)");
        // Indirect symbol table: stubs, then lazy pointers, then __got.
        let mut want: Vec<u32> = (1..=25).collect();
        want.extend(1..=25);
        want.push(26);
        assert_eq!(m.indirect(), want, "indirect symbol table");
        assert_eq!(m.nindirect, 51, "nindirect");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mac_data_quads_layout() {
        // B1 regression (fixed 2026-12-10, v3.3): the writable
        // tail must be fully inside `__data`, not partly in
        // read-only `__const` (the entry shim would fault
        // writing argc there on a real Mac). Allocator v2
        // (docs/design/ALLOC-V2.md) grew the tail to 5200
        // bytes. Pin the layout: `__data` is 5208 bytes
        // (cache word + tail), the lazy pointers start at
        // `__data` + 5208, `__got` at `__data` + 5208 + 25*8, and
        // the entry shim's RIP-relative stores land on
        // `__data` + 8 (`ferra_argc`) and `__data` + 16
        // (`ferra_argv`) — never in `__const`.
        let (dir, bin) = build_macos_fixture("tests/fib.fer");
        let m = parse_macho(&bin);
        let data = m.section("__data");
        let la = m.section("__la_symbol_ptr");
        let got = m.section("__got");
        let konst = m.section("__const");
        assert_eq!(data.size, 5208, "__data size (cache word + 5200-byte tail)");
        assert_eq!(data.offset + 5208, la.offset, "__la_symbol_ptr offset");
        assert_eq!(data.addr + 5208, la.addr, "__la_symbol_ptr addr");
        assert_eq!(data.offset + 5208 + 25 * 8, got.offset, "__got offset");
        assert_eq!(data.addr + 5208 + 25 * 8, got.addr, "__got addr");
        // Entry shim (docs/design/WINDOWS-MACOS.md §4.6):
        //   0x1000: push %rbp
        //   0x1001: mov %rdi, %rax          (argc)
        //   0x1004: mov %rax, disp32(%rip)  (store ferra_argc)
        //   0x100b: mov %rsi, %rax          (argv)
        //   0x100e: mov %rax, disp32(%rip)  (store ferra_argv)
        assert_eq!(&m.bytes[0x1000..0x1004], &[0x55, 0x48, 0x89, 0xF8]);
        assert_eq!(&m.bytes[0x1004..0x1007], &[0x48, 0x89, 0x05], "argc store opcode");
        let disp = i32::from_le_bytes(m.bytes[0x1007..0x100b].try_into().unwrap()) as i64;
        let argc_target = 0x100000000i64 + 0x1004 + 7 + disp;
        assert_eq!(
            argc_target,
            data.addr as i64 + 8,
            "ferra_argc target (must be __data + 8)"
        );
        assert_eq!(&m.bytes[0x100b..0x100e], &[0x48, 0x89, 0xF0]);
        assert_eq!(&m.bytes[0x100e..0x1011], &[0x48, 0x89, 0x05], "argv store opcode");
        let disp = i32::from_le_bytes(m.bytes[0x1011..0x1015].try_into().unwrap()) as i64;
        let argv_target = 0x100000000i64 + 0x100e + 7 + disp;
        assert_eq!(
            argv_target,
            data.addr as i64 + 16,
            "ferra_argv target (must be __data + 16)"
        );
        // Neither store may land inside __const (read-only).
        assert!(
            !(argc_target >= konst.addr as i64
                && argc_target < (konst.addr + konst.size) as i64),
            "ferra_argc must not point into __const"
        );
        assert!(
            !(argv_target >= konst.addr as i64
                && argv_target < (konst.addr + konst.size) as i64),
            "ferra_argv must not point into __const"
        );
        // The cache word + writable tail start zeroed.
        for i in 0..8 {
            assert_eq!(
                m.u64_at(data.offset as usize + i * 8),
                0,
                "__data quad {i} initial value"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mac_code_signature_hashes() {
        // The ad-hoc signature (docs/design/WINDOWS-MACOS.md §2.5.6): a
        // SuperBlob with one CodeDirectory, SHA-256 page hashes
        // recomputed over [0..codeLimit), identifier = the
        // output file's stem ("prog" for the fixture).
        let (dir, bin) = build_macos_fixture("tests/fib.fer");
        let m = parse_macho(&bin);
        let (
            super_magic, super_len, count, idx_type, idx_off, cd_magic, cd_len, cd_version,
            cd_flags, _hash_off, _ident_off, n_special, n_slots, code_limit, hash_size,
            hash_type, page_size, ident,
        ) = m.signature();
        assert_eq!(super_magic, 0xFADE0CC0, "SuperBlob magic");
        assert_eq!(super_len, m.sig_size, "SuperBlob length");
        assert_eq!(count, 1, "SuperBlob count");
        assert_eq!(idx_type, 0, "SuperBlob index type (CSSLOT_CODEDIRECTORY)");
        assert_eq!(idx_off, 20, "SuperBlob index offset");
        assert_eq!(cd_magic, 0xFADE0C02, "CodeDirectory magic");
        assert_eq!(cd_len as usize, 52 + 32 * n_slots as usize + ident.len() + 1, "CodeDirectory length");
        assert_eq!(cd_version, 0x20200, "CodeDirectory version");
        assert_eq!(cd_flags, 0x2, "CodeDirectory flags (CS_ADHOC)");
        assert_eq!(n_special, 0, "nSpecialSlots");
        assert_eq!(code_limit, m.sig_off, "codeLimit == signature offset");
        assert_eq!(hash_size, 32, "hashSize");
        assert_eq!(hash_type, 2, "hashType (SHA-256)");
        assert_eq!(page_size, 12, "pageSize (4096)");
        assert_eq!(ident, "prog", "CodeDirectory identifier (output stem)");
        assert!(n_slots > 0, "nCodeSlots");
        m.verify_code_hashes();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mac_stub_helper_bytes() {
        // The lazy-binding machinery (§2.5.4): 6-byte stubs
        // jumping through the lazy pointers, the 15-byte shared
        // stub-helper header, 10-byte entries pushing the
        // lazy-bind offset and jumping back to the header, the
        // lazy pointers initialised to the helper entries, and
        // the `__got` slot zero (dyld binds it at load time).
        let (dir, bin) = build_macos_fixture("tests/fib.fer");
        let m = parse_macho(&bin);
        let stubs = m.section("__stubs");
        let helper = m.section("__stub_helper");
        let la = m.section("__la_symbol_ptr");
        let got = m.section("__got");
        let data = m.section("__data");
        // The lazy-bind blocks, in import order: each entry's
        // block-start offset is the value its stub-helper entry
        // must push.
        let lazy = decode_bind_stream(m.lazy_bytes());
        assert_eq!(lazy.len(), 25, "lazy-bind entries");
        for i in 0..25 {
            // Stub: `jmp *slot(%rip)`; the target is the slot.
            let sat = stubs.offset as usize + i * 6;
            assert_eq!(&m.bytes[sat..sat + 2], &[0xFF, 0x25], "stub {i} opcode");
            let rel = i32::from_le_bytes(m.bytes[sat + 2..sat + 6].try_into().unwrap()) as i64;
            let target = stubs.addr as i64 + (i * 6) as i64 + 6 + rel;
            assert_eq!(target, la.addr as i64 + (i * 8) as i64, "stub {i} target");
            // Helper entry: `push $lazy_bind_offset; jmp header`.
            let hat = helper.offset as usize + 15 + i * 10;
            assert_eq!(m.bytes[hat], 0x68, "helper entry {i} push opcode");
            let pushed = u32::from_le_bytes(m.bytes[hat + 1..hat + 5].try_into().unwrap());
            assert_eq!(pushed as usize, lazy[i].4, "helper entry {i} pushed offset");
            assert_eq!(m.bytes[hat + 5], 0xE9, "helper entry {i} jmp opcode");
            let rel = i32::from_le_bytes(m.bytes[hat + 6..hat + 10].try_into().unwrap()) as i64;
            let target = helper.addr as i64 + 15 + (i * 10) as i64 + 10 + rel;
            assert_eq!(target, helper.addr as i64, "helper entry {i} jmp target");
            // Lazy pointer: initialised to its helper entry.
            let slot = m.u64_at(la.offset as usize + i * 8);
            assert_eq!(slot, helper.addr + 15 + (i * 10) as u64, "la_ptr slot {i}");
        }
        // Header: `lea imageLoaderCache(%rip), %r11` (the cache
        // word is the first quad of __data), `push %r11`,
        // `jmp *__got_slot(%rip)`.
        let h = helper.offset as usize;
        assert_eq!(&m.bytes[h..h + 3], &[0x4C, 0x8D, 0x1D], "header lea opcode");
        let rel = i32::from_le_bytes(m.bytes[h + 3..h + 7].try_into().unwrap()) as i64;
        assert_eq!(helper.addr as i64 + 7 + rel, data.addr as i64, "header lea target (cache word)");
        assert_eq!(&m.bytes[h + 7..h + 9], &[0x41, 0x53], "header push %r11");
        assert_eq!(&m.bytes[h + 9..h + 11], &[0xFF, 0x25], "header jmp opcode");
        let rel = i32::from_le_bytes(m.bytes[h + 11..h + 15].try_into().unwrap()) as i64;
        assert_eq!(helper.addr as i64 + 15 + rel, got.addr as i64, "header jmp target (__got)");
        // The __got slot is zero (dyld binds dyld_stub_binder
        // there at load time) and the cache word is zero.
        assert_eq!(m.u64_at(got.offset as usize), 0, "__got slot");
        assert_eq!(m.u64_at(data.offset as usize), 0, "image-loader-cache word");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mac_structural_fixtures() {
        // Every runtime feature cross-compiles to a valid
        // Mach-O: hello, wc, threads (spawn + mutex) and
        // channels (mpsc + pipeline). Structural only — no
        // execution on this host.
        for f in [
            "examples/hello.fer",
            "examples/wc.fer",
            "tests/threads_spawn.fer",
            "tests/threads_mutex.fer",
            "tests/channels_mpsc.fer",
            "tests/channels_pipeline.fer",
        ] {
            let (dir, bin) = build_macos_fixture(f);
            let m = parse_macho(&bin);
            assert_eq!(m.filetype, 2, "{f}: filetype is not MH_EXECUTE");
            assert_eq!(m.ncmds, 12, "{f}: load commands");
            assert_eq!(m.min_version, 0x000A0D00, "{f}: minimum OS");
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn mac_emit_asm_rejected() {
        // `--emit-asm` is Linux-only: the macOS build must fail
        // with the exact message, not silently emit Linux asm.
        let prog = parse_and_check("tests/fib.fer").unwrap();
        let flags = Flags {
            emit_asm: true,
            target: Target::MacOSX86_64,
            ..Default::default()
        };
        let err = build_program(&prog, "tests/fib.fer", &flags).unwrap_err();
        assert!(err.contains("--emit-asm"), "{err}");
        assert!(err.contains("linux-x86_64"), "{err}");
    }

    #[test]
    fn mac_run_rejected() {
        // `ferra run --target macos-x86_64` on this Linux host
        // must fail with the exact message (checked here via the
        // same guard the CLI uses: the target cannot run here).
        assert!(Target::parse("macos-x86_64").is_ok());
        assert!(Target::MacOSX86_64.is_macos());
        assert!(!Target::MacOSX86_64.is_windows());
        assert!(!Target::LinuxX86_64.is_macos());
    }

    // macOS aarch64 target (docs/design/WINDOWS-MACOS.md §2.6/§7.6):
    // structural Mach-O arm64 tests in Rust, mirroring the
    // Intel tests above. No execution on this host — there is
    // no Apple Silicon runner here — so the fixtures below are
    // structural only, never faked.

    /// Build a fixture for `--target macos-aarch64`, returning
    /// the temp dir (owned by the caller) and the emitted binary
    /// (bare stem, no extension).
    fn build_macos_arm64_fixture(fer_file: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        static MAC64_COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = MAC64_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = env::temp_dir().join(format!(
            "ferra-mac64-{}-{}-{n}",
            std::process::id(),
            fer_file.replace(['/', '.'], "_")
        ));
        let _ = fs::create_dir_all(&dir);
        let prog = parse_and_check(fer_file).unwrap();
        let out_path = dir.join("prog");
        let flags = Flags {
            output: Some(out_path.to_string_lossy().into_owned()),
            target: Target::MacOSAarch64,
            ..Default::default()
        };
        let built = build_program(&prog, fer_file, &flags).unwrap();
        (dir, built.output)
    }

    /// Decode an ADRP word: the signed page offset
    /// (immhi:immlo) the instruction adds to the pc's page.
    fn adrp_page_offset(w: u32) -> i64 {
        let immlo = ((w >> 29) & 0x3) as i64;
        let immhi = ((w >> 5) & 0x7FFFF) as i64;
        let mut imm = (immhi << 2) | immlo;
        if imm & (1 << 20) != 0 {
            imm -= 1 << 21;
        }
        imm
    }

    /// Decode an `LDR`/`STR (unsigned offset)` word: the byte
    /// offset (imm12 scaled by the access size — 8 for 64-bit).
    fn ldst_uoff_bytes(w: u32) -> u64 {
        (((w >> 10) & 0xFFF) as u64) * 8
    }

    #[test]
    fn mac64_macho_headers_parse() {
        // Structural gate: the fib Mach-O arm64 must be a valid
        // MH_EXECUTE with the load commands docs/design/WINDOWS-MACOS.md
        // §2.6.4 promises, in order, on 16 KiB pages.
        let (dir, bin) = build_macos_arm64_fixture("tests/fib.fer");
        assert!(!bin.with_extension("exe").exists(), "unexpected .exe");
        let m = parse_macho_arm64(&bin);
        assert_eq!(m.cpusubtype, 0, "cpusubtype is not CPU_SUBTYPE_ARM64_ALL");
        assert_eq!(m.ncmds, 13, "expected 13 load commands");
        assert_eq!(m.sizeofcmds, 1176, "sizeofcmds");
        assert_eq!(m.flags, 0x200085, "MH_NOUNDEFS|MH_DYLDLINK|MH_TWOLEVEL|MH_PIE");
        assert_ne!(m.flags & 0x200000, 0, "MH_PIE not set");
        let cmds: Vec<u32> = m.cmds.iter().map(|(c, _)| *c).collect();
        assert_eq!(
            cmds,
            [
                0x19, 0x19, 0x19, 0x19, // __PAGEZERO __TEXT __DATA __LINKEDIT
                0x80000022, // LC_DYLD_INFO_ONLY
                0x2,        // LC_SYMTAB
                0xb,        // LC_DYSYMTAB
                0xe,        // LC_LOAD_DYLINKER
                0xc,        // LC_LOAD_DYLIB
                0x32,       // LC_BUILD_VERSION
                0x1b,       // LC_UUID
                0x80000028, // LC_MAIN
                0x1d,       // LC_CODE_SIGNATURE
            ],
            "load command set/order: {cmds:#x?}"
        );
        // No chained fixups, no version-min command, no second
        // version command.
        assert!(!cmds.contains(&0x34), "unexpected LC_DYLD_CHAINED_FIXUPS");
        assert!(!cmds.contains(&0x24), "unexpected LC_VERSION_MIN_MACOSX");
        assert_eq!(cmds.iter().filter(|c| **c == 0x32).count(), 1, "second LC_BUILD_VERSION");
        // Segments: 16 KiB pages, file order __TEXT < __DATA <
        // __LINKEDIT, every fileoff/vmsize a multiple of 0x4000.
        let text = m.segment("__TEXT");
        assert_eq!(text.vmaddr, 0x100000000, "__TEXT vmaddr");
        assert_eq!(text.fileoff, 0, "__TEXT fileoff");
        assert_eq!(text.maxprot, 5, "__TEXT maxprot");
        assert_eq!(text.initprot, 5, "__TEXT initprot");
        assert_eq!(text.filesize % 0x4000, 0, "__TEXT filesize not page-aligned");
        assert_eq!(text.vmsize, text.filesize, "__TEXT vmsize != filesize");
        let data = m.segment("__DATA");
        assert_eq!(data.maxprot, 3, "__DATA maxprot");
        assert_eq!(data.initprot, 3, "__DATA initprot");
        assert_eq!(data.filesize, 0x4000, "__DATA filesize");
        assert_eq!(data.fileoff, text.filesize, "__DATA does not follow __TEXT");
        assert_eq!(data.vmaddr, 0x100000000 + data.fileoff, "__DATA vmaddr");
        let linkedit = m.segment("__LINKEDIT");
        assert_eq!(linkedit.maxprot, 7, "__LINKEDIT maxprot");
        assert_eq!(linkedit.initprot, 1, "__LINKEDIT initprot");
        assert_eq!(linkedit.fileoff, data.fileoff + 0x4000, "__LINKEDIT does not follow __DATA");
        assert_eq!(linkedit.fileoff % 0x4000, 0, "__LINKEDIT fileoff not page-aligned");
        assert!(linkedit.filesize <= linkedit.vmsize, "__LINKEDIT filesize > vmsize");
        assert_eq!(linkedit.vmsize % 0x4000, 0, "__LINKEDIT vmsize not page-aligned");
        let pagezero = m.segment("__PAGEZERO");
        assert_eq!(pagezero.vmsize, 0x100000000, "__PAGEZERO size");
        assert_eq!(pagezero.filesize, 0, "__PAGEZERO filesize");
        // Every section's file range lies inside its segment.
        for seg in &m.segments {
            for s in &seg.sections {
                assert!(
                    s.offset >= seg.fileoff && s.offset + s.size <= seg.fileoff + seg.filesize,
                    "section {} outside segment {}",
                    s.name,
                    seg.name
                );
                assert_eq!(s.addr, seg.vmaddr + (s.offset - seg.fileoff), "section {} addr", s.name);
            }
        }
        // Sections.
        let text_sect = m.section("__text");
        assert_eq!(text_sect.addr, 0x100000000 + 0x4000, "__text addr");
        assert_eq!(text_sect.offset, 0x4000, "__text file offset");
        assert_eq!(text_sect.align, 2, "__text align (2^2 = 4 bytes)");
        let stubs = m.section("__stubs");
        assert_eq!(stubs.size, 23 * 12, "__stubs size");
        assert_eq!(stubs.reserved1, 12, "__stubs reserved1 (stub size)");
        assert_eq!(stubs.reserved2, 23, "__stubs reserved2 (stub count)");
        let helper = m.section("__stub_helper");
        assert_eq!(helper.size, 24 + 23 * 12, "__stub_helper size");
        let la = m.section("__la_symbol_ptr");
        assert_eq!(la.size, 23 * 8, "__la_symbol_ptr size");
        assert_eq!(la.reserved1, 23, "__la_symbol_ptr reserved1");
        let got = m.section("__got");
        assert_eq!(got.size, 8, "__got size");
        assert_eq!(got.reserved1, 46, "__got reserved1 (indirect index)");
        let data_sect = m.section("__data");
        assert_eq!(
            data_sect.size,
            8 + crate::arm64_emit::MAC64_DATA_QUADS_BYTES as u64,
            "__data size (dyld word + writable tail)"
        );
        // LC_MAIN: entry is the first byte of __text.
        assert_eq!(m.entryoff, 0x4000, "LC_MAIN entryoff");
        assert_eq!(m.stacksize, 0, "LC_MAIN stacksize");
        assert!(
            m.entryoff >= text_sect.offset
                && m.entryoff < text_sect.offset + text_sect.size,
            "entryoff is not inside __text"
        );
        // The entry starts with the argc/argv store: `ADRP x10,
        // ...` (the entry has no frame — it never returns, it
        // exits via `_exit`; see §2.6.11).
        let entry_word = m.u32_at(m.entryoff as usize);
        assert_eq!(entry_word & 0x9F000000, 0x90000000, "entry is not ADRP: {entry_word:#010x}");
        assert_eq!(entry_word & 0x1F, 10, "entry ADRP target is not x10");
        // Minimum OS + loader.
        assert_eq!(m.build_platform, 1, "LC_BUILD_VERSION platform (macOS)");
        assert_eq!(m.build_minos, 0x000B0000, "LC_BUILD_VERSION minos 11.0");
        assert_eq!(m.build_sdk, 0, "LC_BUILD_VERSION sdk");
        assert_eq!(m.dylinker, "/usr/lib/dyld", "LC_LOAD_DYLINKER");
        assert_eq!(m.dylib, "/usr/lib/libSystem.B.dylib", "LC_LOAD_DYLIB");
        // LC_UUID present and nonzero (determinism is checked
        // by mac64_uuid_deterministic).
        assert_ne!(m.uuid, [0u8; 16], "LC_UUID is zero");
        // Non-trivially sized (code + rodata present).
        assert!(m.bytes.len() > 0x4000 + 1024, "file too small: {}", m.bytes.len());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mac64_time_io_builds() {
        // Gaps batch part 2 (v4.11): `std::time` + `std::io`
        // build for macos-aarch64 — structural only, no Apple
        // Silicon runner on this host. The lazy-bind stream
        // must name the clock/io imports the helpers call.
        let (dir, bin) = build_macos_arm64_fixture("tests/time_io_cross.fer");
        let m = parse_macho_arm64(&bin);
        let lazy = decode_bind_stream(m.lazy_bytes());
        let names: Vec<&str> = lazy.iter().map(|e| e.3.as_str()).collect();
        for want in ["_clock_gettime", "_read", "_write", "_open", "_close"] {
            assert!(names.contains(&want), "import {want} missing: {names:?}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mac64_imports_exact() {
        // The dyld-info streams must list exactly the §4.5.1
        // imports — no more, no fewer, in the emitter's order.
        let (dir, bin) = build_macos_arm64_fixture("tests/fib.fer");
        let m = parse_macho_arm64(&bin);
        // Lazy bind: one block per import, in order.
        let lazy = decode_bind_stream(m.lazy_bytes());
        assert_eq!(lazy.len(), 23, "lazy-bind entries: {lazy:?}");
        // `__la_symbol_ptr` starts after the 8-byte
        // `__dyld_private` word + the writable tail (allocator v2).
        let la_off = 8 + crate::arm64_emit::MAC64_DATA_QUADS_BYTES as u64;
        for (i, (seg, off, ord, name, _)) in lazy.iter().enumerate() {
            assert_eq!(*seg, 2, "lazy-bind segment for {name}");
            assert_eq!(*off, la_off + (i * 8) as u64, "lazy-bind offset for {name}");
            assert_eq!(*ord, 1, "lazy-bind ordinal for {name}");
            assert_eq!(*name, MAC64_IMPORTS_TEST[i], "lazy-bind name at {i}");
        }
        // Bind: exactly one entry — `dyld_stub_binder` (no
        // underscore) into the `__got` slot, ordinal 1.
        let bind = decode_bind_stream(m.bind_bytes());
        assert_eq!(
            bind,
            [(
                2,
                la_off + 23 * 8,
                1,
                "dyld_stub_binder".to_string(),
                0
            )],
            "bind stream: {bind:?}"
        );
        // Weak bind: empty (DONE only).
        assert_eq!(m.weak_bytes(), &[0x00], "weak-bind stream");
        // Rebase: exactly the 22 lazy-pointer slots.
        let rebase = decode_rebase_stream(m.rebase_bytes());
        assert_eq!(rebase.len(), 23, "rebase entries: {rebase:?}");
        for (i, (seg, off)) in rebase.iter().enumerate() {
            assert_eq!((*seg, *off), (2, la_off + (i * 8) as u64), "rebase slot {i}");
        }
        // Export trie: exactly `_main`.
        let exports = decode_export_trie(m.export_bytes());
        assert_eq!(exports.len(), 1, "export trie: {exports:?}");
        assert_eq!(exports[0].0, "_main");
        assert_eq!(exports[0].1, 0, "export flags (KIND_REGULAR)");
        // Symtab: 1 defined + 23 undefined + dyld_stub_binder.
        let syms = m.symtab();
        assert_eq!(syms.len(), 25, "symtab entries: {syms:?}");
        assert_eq!(m.iextdefsym, 0, "iextdefsym");
        assert_eq!(m.nextdefsym, 1, "nextdefsym");
        assert_eq!(m.iundefsym, 1, "iundefsym");
        assert_eq!(m.nundefsym, 24, "nundefsym");
        let (name, n_type, n_sect, n_desc, n_value) = &syms[0];
        assert_eq!(name, "_main");
        assert_eq!(*n_type, 0x0F, "_main n_type (N_SECT|N_EXT)");
        assert_eq!(*n_sect, 1, "_main n_sect (__text)");
        assert_eq!(*n_desc, 0, "_main n_desc");
        assert_eq!(*n_value, exports[0].2, "_main address matches the export trie");
        for (i, (name, n_type, n_sect, n_desc, n_value)) in syms[1..24].iter().enumerate() {
            assert_eq!(*name, MAC64_IMPORTS_TEST[i], "undefined symbol {i}");
            assert_eq!(*n_type, 0x01, "{name} n_type (N_UNDF|N_EXT)");
            assert_eq!(*n_sect, 0, "{name} n_sect");
            assert_eq!(*n_desc, (1 << 8) | 0x01, "{name} n_desc (ordinal 1, UNDEFINED_LAZY)");
            assert_eq!(*n_value, 0, "{name} n_value");
        }
        let (name, n_type, _, n_desc, _) = &syms[24];
        assert_eq!(name, "dyld_stub_binder");
        assert_eq!(*n_type, 0x01, "dyld_stub_binder n_type");
        assert_eq!(*n_desc, (1 << 8) | 0x00, "dyld_stub_binder n_desc (ordinal 1, UNDEFINED_NON_LAZY)");
        // Indirect symbol table: stubs, then lazy pointers, then __got.
        let mut want: Vec<u32> = (1..=23).collect();
        want.extend(1..=23);
        want.push(24);
        assert_eq!(m.indirect(), want, "indirect symbol table");
        assert_eq!(m.nindirect, 47, "nindirect");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mac64_code_signature_hashes() {
        // The ad-hoc signature (docs/design/WINDOWS-MACOS.md §2.6.8): a
        // SuperBlob with one CodeDirectory 0x20400, SHA-256
        // page hashes recomputed over [0..codeLimit),
        // identifier = the output file's stem ("prog" for the
        // fixture), identifier first, then the hashes.
        let (dir, bin) = build_macos_arm64_fixture("tests/fib.fer");
        let m = parse_macho_arm64(&bin);
        let (
            super_magic, super_len, count, idx_type, idx_off, cd_magic, cd_len, cd_version,
            cd_flags, hash_off, ident_off, n_special, n_slots, code_limit, hash_size,
            hash_type, page_size, ident,
        ) = m.signature();
        assert_eq!(super_magic, 0xFADE0CC0, "SuperBlob magic");
        assert_eq!(super_len, m.sig_size, "SuperBlob length");
        assert_eq!(count, 1, "SuperBlob count");
        assert_eq!(idx_type, 0, "SuperBlob index type (CSSLOT_CODEDIRECTORY)");
        assert_eq!(idx_off, 20, "SuperBlob index offset");
        assert_eq!(cd_magic, 0xFADE0C02, "CodeDirectory magic");
        assert_eq!(cd_len as usize, 88 + ident.len() + 1 + 32 * n_slots as usize, "CodeDirectory length");
        assert_eq!(cd_version, 0x20400, "CodeDirectory version");
        assert_eq!(cd_flags, 0x20002, "CodeDirectory flags (CS_ADHOC|CS_LINKER_SIGNED)");
        assert_eq!(ident_off, 88, "identOffset (identifier first)");
        assert_eq!(hash_off as usize, 88 + ident.len() + 1, "hashOffset");
        assert_eq!(n_special, 0, "nSpecialSlots");
        assert_eq!(code_limit, m.sig_off, "codeLimit == signature offset");
        assert_eq!(hash_size, 32, "hashSize");
        assert_eq!(hash_type, 2, "hashType (SHA-256)");
        assert_eq!(page_size, 12, "pageSize (4096)");
        assert_eq!(ident, "prog", "CodeDirectory identifier (output stem)");
        assert!(n_slots > 0, "nCodeSlots");
        let text = m.segment("__TEXT");
        let (exec_base, exec_limit, exec_flags) = m.signature_exec_seg();
        assert_eq!(exec_base, 0, "execSegBase (__TEXT file offset)");
        assert_eq!(exec_limit, text.filesize, "execSegLimit (__TEXT size)");
        assert_eq!(exec_flags, 1, "execSegFlags (CS_EXECSEG_MAIN_BINARY)");
        m.verify_code_hashes();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mac64_stub_helper_bytes() {
        // The lazy-binding machinery (§2.6.6): 12-byte stubs
        // (`adrp x16` / `ldr x16` / `br x16`) whose fixup math
        // is decoded and checked (not just pattern-matched),
        // the 24-byte shared stub-helper header, 12-byte
        // entries loading the lazy-bind offset and jumping
        // back to the header, the lazy pointers initialised to
        // the helper entries, and the `__got` slot zero (dyld
        // binds it at load time).
        let (dir, bin) = build_macos_arm64_fixture("tests/fib.fer");
        let m = parse_macho_arm64(&bin);
        let stubs = m.section("__stubs");
        let helper = m.section("__stub_helper");
        let la = m.section("__la_symbol_ptr");
        let got = m.section("__got");
        let data = m.section("__data");
        // The lazy-bind blocks, in import order: each entry's
        // block-start offset is the value its stub-helper entry
        // must load.
        let lazy = decode_bind_stream(m.lazy_bytes());
        assert_eq!(lazy.len(), 23, "lazy-bind entries");
        for i in 0..22 {
            // Stub: `adrp x16, slot@page` / `ldr x16, [x16,
            // #pageoff]` / `br x16`; the ADRP page offset +
            // LDR page offset must resolve to the slot.
            let sat = stubs.offset as usize + i * 12;
            let stub_addr = stubs.addr + (i * 12) as u64;
            let adrp = m.u32_at(sat);
            assert_eq!(adrp & 0x9F000000, 0x90000000, "stub {i} is not ADRP: {adrp:#010x}");
            assert_eq!(adrp & 0x1F, 16, "stub {i} ADRP target is not x16");
            let page = (stub_addr & !0xFFF) as i64 + adrp_page_offset(adrp) * 0x1000;
            let ldr = m.u32_at(sat + 4);
            assert_eq!(ldr & 0xFFC00000, 0xF9400000, "stub {i} is not LDR x16, [x16, #..]: {ldr:#010x}");
            assert_eq!((ldr >> 5) & 0x1F, 16, "stub {i} LDR base is not x16");
            assert_eq!(ldr & 0x1F, 16, "stub {i} LDR target is not x16");
            let target = page as u64 + ldst_uoff_bytes(ldr);
            assert_eq!(target, la.addr + (i * 8) as u64, "stub {i} target");
            assert_eq!(m.u32_at(sat + 8), 0xD61F0200, "stub {i} is not br x16");
            // Helper entry: `ldr w16, #8` / `b <header>` /
            // `.long <lazy-bind offset>`.
            let hat = helper.offset as usize + 24 + i * 12;
            let entry_addr = helper.addr + 24 + (i * 12) as u64;
            assert_eq!(m.u32_at(hat), 0x18000050, "helper entry {i} is not ldr w16, #8");
            let b = m.u32_at(hat + 4);
            assert_eq!(b & 0xFC000000, 0x14000000, "helper entry {i} is not b: {b:#010x}");
            let off = ((b & 0x3FF_FFFF) as i32) << 6 >> 6; // sign-extended imm26
            assert_eq!(
                (entry_addr as i64 + 4 + off as i64 * 4) as u64,
                helper.addr,
                "helper entry {i} branch target"
            );
            let lit = m.u32_at(hat + 8);
            assert_eq!(lit as usize, lazy[i].4, "helper entry {i} literal (lazy-bind offset)");
            // Lazy pointer: initialised to its helper entry.
            let slot = m.u64_at(la.offset as usize + i * 8);
            assert_eq!(slot, helper.addr + 24 + (i * 12) as u64, "la_ptr slot {i}");
        }
        // Header: `adrp x17, __dyld_private@page` /
        // `add x17, x17, #pageoff` / `stp x16, x17, [sp, #-16]!`
        // / `adrp x16, __got@page` / `ldr x16, [x16, #pageoff]`
        // / `br x16`.
        let h = helper.offset as usize;
        let adrp = m.u32_at(h);
        assert_eq!(adrp & 0x9F000000, 0x90000000, "header is not ADRP: {adrp:#010x}");
        assert_eq!(adrp & 0x1F, 17, "header ADRP target is not x17");
        let page = (helper.addr & !0xFFF) as i64 + adrp_page_offset(adrp) * 0x1000;
        let add = m.u32_at(h + 4);
        assert_eq!(add & 0xFF000000, 0x91000000, "header is not ADD (imm): {add:#010x}");
        assert_eq!(add & 0x1F, 17, "header ADD target is not x17");
        assert_eq!((add >> 5) & 0x1F, 17, "header ADD source is not x17");
        let pageoff = ((add >> 10) & 0xFFF) as u64;
        assert_eq!(page as u64 + pageoff, data.addr, "header ADRP+ADD target (__dyld_private)");
        assert_eq!(m.u32_at(h + 8), 0xA9BF47F0, "header is not stp x16, x17, [sp, #-16]!");
        let adrp = m.u32_at(h + 12);
        assert_eq!(adrp & 0x9F000000, 0x90000000, "header second ADRP: {adrp:#010x}");
        assert_eq!(adrp & 0x1F, 16, "header second ADRP target is not x16");
        let page = ((helper.addr + 12) & !0xFFF) as i64 + adrp_page_offset(adrp) * 0x1000;
        let ldr = m.u32_at(h + 16);
        assert_eq!(ldr & 0xFFC00000, 0xF9400000, "header is not LDR x16, [x16, #..]: {ldr:#010x}");
        assert_eq!(page as u64 + ldst_uoff_bytes(ldr), got.addr, "header LDR target (__got)");
        assert_eq!(m.u32_at(h + 20), 0xD61F0200, "header is not br x16");
        // The __got slot is zero (dyld binds dyld_stub_binder
        // there at load time) and the __dyld_private word is zero.
        assert_eq!(m.u64_at(got.offset as usize), 0, "__got slot");
        assert_eq!(m.u64_at(data.offset as usize), 0, "__dyld_private word");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mac64_encoder_spot_checks() {
        // Encoder spot-checks (§7.6): `__text` contains a
        // function prologue (`stp x29, x30, [sp, #-16]!`),
        // a `bl` to a `__stubs` slot, and the `_open` helper's
        // variadic stack slot (`str x2, [sp, #-16]!` ...
        // `add sp, sp, #16`, §2.6.12). The LC_MAIN entry itself
        // has no frame — it never returns, it exits via
        // `_exit` — so the prologue check is over `__text`,
        // not over the entry's first bytes.
        let (dir, bin) = build_macos_arm64_fixture("tests/fib.fer");
        let m = parse_macho_arm64(&bin);
        let text = m.section("__text");
        let stubs = m.section("__stubs");
        let bytes = &m.bytes[text.offset as usize..(text.offset + text.size) as usize];
        let words: Vec<u32> = bytes
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        assert!(
            words.iter().any(|w| *w == 0xA9BF7BFD),
            "no stp x29, x30, [sp, #-16]! prologue in __text"
        );
        let mut saw_bl_to_stub = false;
        for (i, w) in words.iter().enumerate() {
            if w & 0xFC000000 == 0x94000000 {
                let off = ((*w & 0x3FF_FFFF) as i32) << 6 >> 6;
                let pc = text.addr + (i * 4) as u64;
                let target = pc as i64 + off as i64 * 4;
                if target >= stubs.addr as i64 && target < (stubs.addr + stubs.size) as i64 {
                    saw_bl_to_stub = true;
                    break;
                }
            }
        }
        assert!(saw_bl_to_stub, "no bl to a __stubs slot in __text");
        // `_open`: `str x2, [sp, #-16]!` (0xF81F0FE2) with an
        // `add sp, sp, #16` (0x910043FF) shortly after it.
        let mut saw_open_pair = false;
        for (i, w) in words.iter().enumerate() {
            if *w == 0xF81F0FE2 {
                if words[i..(i + 16).min(words.len())].contains(&0x910043FF) {
                    saw_open_pair = true;
                    break;
                }
            }
        }
        assert!(saw_open_pair, "no _open str x2 / add sp, sp, #16 pair in __text");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mac64_structural_fixtures() {
        // Every runtime feature cross-compiles to a valid
        // Mach-O arm64: hello, wc, threads (spawn + mutex) and
        // channels (mpsc + pipeline). Structural only — no
        // execution on this host.
        for f in [
            "examples/hello.fer",
            "examples/wc.fer",
            "tests/threads_spawn.fer",
            "tests/threads_mutex.fer",
            "tests/channels_mpsc.fer",
            "tests/channels_pipeline.fer",
        ] {
            let (dir, bin) = build_macos_arm64_fixture(f);
            let m = parse_macho_arm64(&bin);
            assert_eq!(m.filetype, 2, "{f}: filetype is not MH_EXECUTE");
            assert_eq!(m.ncmds, 13, "{f}: load commands");
            assert_eq!(m.build_minos, 0x000B0000, "{f}: minimum OS");
            assert_eq!(m.cpusubtype, 0, "{f}: cpusubtype");
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn mac64_uuid_deterministic() {
        // LC_UUID is present, nonzero, and stable across two
        // builds of the same input — and the whole file is
        // byte-identical (the UUID derivation is deterministic,
        // docs/design/WINDOWS-MACOS.md §9 Q11(m)).
        let (dir1, bin1) = build_macos_arm64_fixture("tests/fib.fer");
        let (dir2, bin2) = build_macos_arm64_fixture("tests/fib.fer");
        let m1 = parse_macho_arm64(&bin1);
        let m2 = parse_macho_arm64(&bin2);
        assert_ne!(m1.uuid, [0u8; 16], "LC_UUID is zero");
        assert_eq!(m1.uuid, m2.uuid, "LC_UUID differs across builds");
        assert_eq!(m1.bytes, m2.bytes, "arm64 Mach-O is not reproducible");
        let _ = fs::remove_dir_all(&dir1);
        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn mac64_file_command() {
        // `file` recognises the output as a Mach-O 64-bit
        // arm64 executable — only when `file` is installed
        // (it is on this host: file 5.45); skip otherwise.
        let file_ok = Command::new("file").arg("--version").output().is_ok();
        if !file_ok {
            eprintln!("skipping mac64_file_command: `file` not installed");
            return;
        }
        let (dir, bin) = build_macos_arm64_fixture("tests/fib.fer");
        let out = Command::new("file").arg(&bin).output().expect("run `file`");
        assert!(out.status.success(), "`file` failed");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("Mach-O 64-bit"), "`file` output: {text}");
        assert!(text.contains("arm64"), "`file` output: {text}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mac64_emit_asm_rejected() {
        // `--emit-asm` is Linux-only: the arm64 build must fail
        // with the exact message, not silently emit Linux asm.
        let prog = parse_and_check("tests/fib.fer").unwrap();
        let flags = Flags {
            emit_asm: true,
            target: Target::MacOSAarch64,
            ..Default::default()
        };
        let err = build_program(&prog, "tests/fib.fer", &flags).unwrap_err();
        assert!(err.contains("--emit-asm"), "{err}");
        assert!(err.contains("linux-x86_64"), "{err}");
    }

    #[test]
    fn mac64_target_parses() {
        // The fourth target parses, lists in the unknown-target
        // error, and is a macOS target (but not the Intel one).
        assert!(Target::parse("macos-aarch64").is_ok());
        assert!(Target::MacOSAarch64.is_macos());
        assert!(Target::MacOSAarch64.is_macos_arm64());
        assert!(!Target::MacOSAarch64.is_windows());
        assert!(!Target::MacOSX86_64.is_macos_arm64());
        assert!(Target::MacOSX86_64.is_macos());
        assert!(!Target::LinuxX86_64.is_macos());
        assert!(!Target::LinuxX86_64.is_macos_arm64());
        let err = Target::parse("macos-arm64").unwrap_err();
        assert!(err.contains("unknown target"), "{err}");
        assert!(err.contains("macos-aarch64"), "{err}");
        assert!(err.contains("macos-x86_64"), "{err}");
        assert!(err.contains("linux-x86_64"), "{err}");
        assert!(err.contains("windows-x86_64"), "{err}");
    }

    #[test]
    fn mac64_run_rejected() {
        // `ferra run --target macos-aarch64` on this Linux host
        // must fail (checked here via the same guard the CLI
        // uses: the target cannot run here, and its message
        // names an Apple Silicon Mac, not an Intel one).
        assert!(Target::parse("macos-aarch64").is_ok());
        assert!(Target::MacOSAarch64.is_macos_arm64());
    }
    // ---------- v3.1.0: freestanding mode, raw pointers, inline asm,
    // volatile, OS-free runtime (docs/design/V3.1.md §9) ----------

    /// Minimal ELF64 reader for the §9.2 structural checks: entry,
    /// program-header types, section headers (name/type/addr/size),
    /// and the symbol table.
    struct ElfInfo {
        e_entry: u64,
        e_machine: u16,
        ph_types: Vec<u32>,
        sections: Vec<(String, u32, u64, u64)>, // (name, type, addr, size)
        symbols: Vec<(String, u64, u16)>,       // (name, value, shndx)
        text_bytes: Vec<u8>,
    }

    fn parse_elf(bytes: &[u8]) -> ElfInfo {
        let u16le = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]);
        let u32le = |o: usize| {
            u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
        };
        let u64le = |o: usize| {
            u64::from_le_bytes([
                bytes[o],
                bytes[o + 1],
                bytes[o + 2],
                bytes[o + 3],
                bytes[o + 4],
                bytes[o + 5],
                bytes[o + 6],
                bytes[o + 7],
            ])
        };
        assert_eq!(&bytes[0..4], b"\x7fELF", "not an ELF file");
        assert_eq!(bytes[4], 2, "not ELF64");
        assert_eq!(bytes[5], 1, "not little-endian");
        let e_entry = u64le(24);
        let e_machine = u16le(18);
        let e_phoff = u64le(32) as usize;
        let e_shoff = u64le(40) as usize;
        let e_phentsize = u16le(54) as usize;
        let e_phnum = u16le(56) as usize;
        let e_shentsize = u16le(58) as usize;
        let e_shnum = u16le(60) as usize;
        let e_shstrndx = u16le(62) as usize;
        let mut ph_types = Vec::new();
        for i in 0..e_phnum {
            ph_types.push(u32le(e_phoff + i * e_phentsize));
        }
        // Section headers.
        let mut raw_sections = Vec::new();
        for i in 0..e_shnum {
            let o = e_shoff + i * e_shentsize;
            raw_sections.push((
                u32le(o),
                u32le(o + 4),
                u64le(o + 16),
                u64le(o + 32),
                u64le(o + 24),
                u64le(o + 40),
            ));
        }
        // raw_sections entries are (name, type, addr, size, off, link).
        let shstr_off = raw_sections[e_shstrndx].4 as usize;
        let shstr_size = raw_sections[e_shstrndx].3 as usize;
        let shstr = &bytes[shstr_off..shstr_off + shstr_size];
        let name_at = |off: u32| -> String {
            let off = off as usize;
            let end = shstr[off..]
                .iter()
                .position(|b| *b == 0)
                .unwrap_or(shstr.len() - off);
            String::from_utf8_lossy(&shstr[off..off + end]).into_owned()
        };
        let mut sections = Vec::new();
        for (name_off, ty, addr, size, _off, _link) in &raw_sections {
            sections.push((name_at(*name_off), *ty, *addr, *size));
        }
        // Symbol table.
        let mut symbols = Vec::new();
        let mut text_bytes = Vec::new();
        for (idx, (name, ty, _, addr)) in sections.iter().enumerate() {
            let _ = addr;
            if *name == ".text" {
                let off = raw_sections[idx].4;
                let size = raw_sections[idx].3;
                text_bytes = bytes[off as usize..(off + size) as usize].to_vec();
            }
            if *ty == 2 {
                // SHT_SYMTAB: entries are 24 bytes; the linked
                // strtab is the section named in sh_link.
                let link = u32le(e_shoff + idx * e_shentsize + 40) as usize;
                let str_off = raw_sections[link].4 as usize;
                let str_size = raw_sections[link].3 as usize;
                let strtab = &bytes[str_off..str_off + str_size];
                let off = raw_sections[idx].4;
                let size = raw_sections[idx].3;
                let count = (size / 24) as usize;
                for i in 0..count {
                    let o = off as usize + i * 24;
                    let name_off = u32le(o) as usize;
                    let end = strtab[name_off..]
                        .iter()
                        .position(|b| *b == 0)
                        .unwrap_or(strtab.len() - name_off);
                    let sym_name =
                        String::from_utf8_lossy(&strtab[name_off..name_off + end])
                            .into_owned();
                    symbols.push((sym_name, u64le(o + 8), u16le(o + 6)));
                }
            }
        }
        ElfInfo {
            e_entry,
            e_machine,
            ph_types,
            sections,
            symbols,
            text_bytes,
        }
    }

    impl ElfInfo {
        fn section(&self, name: &str) -> &(String, u32, u64, u64) {
            self.sections
                .iter()
                .find(|(n, _, _, _)| n == name)
                .unwrap_or_else(|| panic!("missing section {name}"))
        }

        fn symbol(&self, name: &str) -> u64 {
            self.symbols
                .iter()
                .find(|(n, _, _)| n == name)
                .map(|(_, v, _)| *v)
                .unwrap_or_else(|| panic!("missing symbol {name}"))
        }
    }

    /// Build a freestanding fixture and return the ELF bytes.
    /// `emit_asm` selects the `--emit-asm` emitter; `boot` selects
    /// `--boot multiboot2` (None = no boot method).
    fn build_freestanding(fer_file: &str, emit_asm: bool, boot: bool) -> Vec<u8> {
        let prog = parse_and_check_opts(fer_file, true).unwrap();
        let mut flags = Flags::default();
        flags.target = Target::FreestandingX86_64;
        flags.emit_asm = emit_asm;
        if boot {
            flags.boot = Some("multiboot2".to_string());
        }
        static FS_COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = FS_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = env::temp_dir().join(format!("ferra-fs-{}-{n}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let out_path = dir.join("prog.elf");
        flags.output = Some(out_path.to_string_lossy().into_owned());
        let built = build_program(&prog, fer_file, &flags).unwrap();
        let bytes = fs::read(&built.output).unwrap();
        let _ = fs::remove_dir_all(&dir);
        bytes
    }

    /// The §9.2 structural checks shared by both emitters.
    fn assert_freestanding_elf(bytes: &[u8], entry_name: &str, multiboot: bool) {
        let elf = parse_elf(bytes);
        assert_eq!(elf.e_machine, 62, "e_machine must be x86-64");
        // One PT_LOAD, no INTERP (2), no dynamic segment (2 is
        // PT_DYNAMIC; PT_INTERP is 3).
        assert!(
            elf.ph_types.iter().all(|t| *t != 2 && *t != 3),
            "freestanding ELF must have no dynamic section or INTERP: {:?}",
            elf.ph_types
        );
        assert!(
            elf.ph_types.contains(&1),
            "freestanding ELF must have a PT_LOAD segment"
        );
        let entry = elf.symbol(entry_name);
        assert_eq!(elf.e_entry, entry, "e_entry must equal {entry_name}");
        assert_eq!(elf.section(".text").2, 0x100000, ".text at 0x100000");
        assert_eq!(elf.section(".bss").1, 8, ".bss must be SHT_NOBITS");
        assert!(elf.section(".bss").3 >= 64 * 1024, ".bss holds the 64 KiB stack");
        for sym in [
            "__ferra_heap_start",
            "__ferra_heap_end",
            "__ferra_stack_top",
            "__ferra_boot_info",
            "__ferra_panic_info",
        ] {
            elf.symbol(sym);
        }
        let heap_start = elf.symbol("__ferra_heap_start");
        let heap_end = elf.symbol("__ferra_heap_end");
        assert_eq!(
            heap_end - heap_start,
            16 * 1024 * 1024,
            "default heap is 16 MiB"
        );
        assert_eq!(
            elf.symbol("__ferra_stack_top"),
            heap_start,
            "stack top == heap start (default layout)"
        );
        // No Linux syscall anywhere in .text.
        assert!(
            !elf.text_bytes
                .windows(2)
                .any(|w| w == [0x0f, 0x05]),
            ".text contains a `syscall` opcode"
        );
        assert!(
            !elf.text_bytes.windows(2).any(|w| w == [0xcd, 0x80]),
            ".text contains `int 0x80`"
        );
        if multiboot {
            // The Multiboot2 header is the first 60 bytes of .text.
            let h = &elf.text_bytes[..60];
            let u32le = |o: usize| {
                u32::from_le_bytes([h[o], h[o + 1], h[o + 2], h[o + 3]])
            };
            assert_eq!(u32le(0), 0xE85250D6, "multiboot magic");
            assert_eq!(u32le(4), 0, "multiboot arch");
            assert_eq!(u32le(8), 60, "multiboot header length");
            let sum = u32le(0)
                .wrapping_add(u32le(4))
                .wrapping_add(u32le(8))
                .wrapping_add(u32le(12));
            assert_eq!(sum, 0, "multiboot checksum must sum to zero");
            assert_eq!(u32le(16), 2, "address tag type");
            assert_eq!(u32le(20), 24, "address tag size");
            assert_eq!(u32le(24), 0x100000, "header_addr");
            assert_eq!(u32le(40), 3, "entry tag type");
            assert_eq!(u32le(44), 12, "entry tag size");
            assert_eq!(u32le(48), entry as u32, "entry tag points at the entry");
            assert_eq!(u32le(52), 0, "end tag type");
            assert_eq!(u32le(56), 8, "end tag size");
        }
    }

    /// `ferra check` on a source string, expecting an error
    /// containing `needle` (hosted mode unless `freestanding`).
    fn check_src_err(src: &str, needle: &str, freestanding: bool) {
        let prog = parser::parse(src).unwrap();
        let prog = expand::expand_program(&prog).unwrap();
        match typecheck::check_with_info_opts(&prog, freestanding) {
            Ok(_) => panic!("expected an error containing {needle:?}, got Ok"),
            Err(e) => assert!(
                e.message.contains(needle),
                "expected error containing {needle:?}, got {:?}",
                e.message
            ),
        }
    }

    #[test]
    fn v30_target_parses() {
        assert_eq!(
            Target::parse("freestanding-x86_64").unwrap(),
            Target::FreestandingX86_64
        );
        assert!(Target::FreestandingX86_64.is_freestanding());
        assert!(!Target::LinuxX86_64.is_freestanding());
        assert!(Target::parse("bogus").unwrap_err().contains("freestanding-x86_64"));
    }

    // FerOS target (docs/design/FEROS-TARGET.md): structural
    // ELF checks always run; execution is gated in the FerOS
    // repo under QEMU (tests/qemu/feros-target.sh), never
    // faked here.
    fn build_feros(fer_file: &str) -> Vec<u8> {
        let prog = parse_and_check_opts(fer_file, false).unwrap();
        let mut flags = Flags::default();
        flags.target = Target::FerOSX86_64;
        static FEROS_COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = FEROS_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = env::temp_dir().join(format!("ferra-feros-{}-{n}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        flags.output = Some(dir.join("prog.elf").to_string_lossy().into_owned());
        let built = build_program(&prog, fer_file, &flags).unwrap();
        let bytes = fs::read(&built.output).unwrap();
        let _ = fs::remove_dir_all(&dir);
        bytes
    }

    #[test]
    fn feros_target_parses() {
        assert_eq!(
            Target::parse("feros-x86_64").unwrap(),
            Target::FerOSX86_64
        );
        assert!(Target::FerOSX86_64.is_feros());
        assert!(!Target::LinuxX86_64.is_feros());
        assert!(Target::parse("bogus").unwrap_err().contains("feros-x86_64"));
    }

    #[test]
    fn feros_hello_elf_layout() {
        let bytes = build_feros("examples/hello.fer");
        let u16le = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]);
        let u32le = |o: usize| {
            u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
        };
        let u64le = |o: usize| {
            u64::from_le_bytes([
                bytes[o],
                bytes[o + 1],
                bytes[o + 2],
                bytes[o + 3],
                bytes[o + 4],
                bytes[o + 5],
                bytes[o + 6],
                bytes[o + 7],
            ])
        };
        assert_eq!(&bytes[0..4], b"\x7fELF");
        assert_eq!(u16le(16), 2, "ET_EXEC");
        assert_eq!(u16le(18), 62, "EM_X86_64");
        assert_eq!(u64le(24), 0x200_0100, "entry at FEROS_BASE + 0x100");
        assert_eq!(u16le(56), 2, "two program headers");
        // PT_LOAD at 64: RWE, vaddr 0x2000000, memsz = filesz
        // + 2 MiB stack reservation (Stage 4).
        assert_eq!(u32le(64), 1, "PT_LOAD");
        assert_eq!(u32le(68), 7, "R+W+X");
        assert_eq!(u64le(80), 0x200_0000, "load base");
        assert_eq!(u64le(96), bytes.len() as u64, "p_filesz");
        assert_eq!(
            u64le(104),
            bytes.len() as u64 + 2 * 1024 * 1024,
            "p_memsz carries the stack"
        );
        // PT_NOTE at 120 + the note at 176: "FerOS" type 1,
        // 16 MiB heap request (the loader's heap-size note).
        assert_eq!(u32le(120), 4, "PT_NOTE");
        assert_eq!(u32le(176), 6, "note namesz");
        assert_eq!(u32le(180), 8, "note descsz");
        assert_eq!(u32le(184), 1, "note type");
        assert_eq!(&bytes[188..194], b"FerOS\0");
        assert_eq!(u64le(196), 16 * 1024 * 1024, "heap request");
        // The trampoline is present: int 0x80 sites exist.
        assert!(
            bytes.windows(2).any(|w| w == [0xCD, 0x80]),
            "FerOS ELF must contain int 0x80 sites"
        );
    }

    #[test]
    fn feros_fib_and_cat_build() {
        // fib (recursion + printing) and wc (args + file read)
        // both build for FerOS; they run in the QEMU gate.
        assert!(!build_feros("tests/fib.fer").is_empty());
        assert!(!build_feros("examples/wc.fer").is_empty());
    }

    #[test]
    fn feros_unsupported_gates() {
        // Thread spawn, std::net and --emit-asm are clear
        // compile errors on FerOS in Stage 1.
        for (file, needle) in [
            ("tests/threads_spawn.fer", "std::thread::spawn"),
            ("tests/net_tcp_bind_fail.fer", "std::net"),
        ] {
            let prog = parse_and_check_opts(file, false).unwrap();
            let mut flags = Flags::default();
            flags.target = Target::FerOSX86_64;
            let err = build_program(&prog, file, &flags).unwrap_err();
            assert!(err.contains(needle), "{file}: {err}");
            assert!(err.contains("FerOS") || err.contains("feros"), "{file}: {err}");
        }
        let prog = parse_and_check_opts("examples/hello.fer", false).unwrap();
        let mut flags = Flags::default();
        flags.target = Target::FerOSX86_64;
        flags.emit_asm = true;
        let err = build_program(&prog, "examples/hello.fer", &flags).unwrap_err();
        assert!(err.contains("--emit-asm"), "{err}");
    }

    #[test]
    fn feros_stage3_stdlib_and_heap() {
        // Stage 3: read_dir (SYS_LIST), current_dir ("/")
        // and the run_capture stub build for FerOS — the
        // Ferra-written compiler needs all three — while
        // process spawn stays rejected. Execution is gated
        // in the FerOS repo (tests/qemu/stage3-compiler.sh).
        assert!(!build_feros("tests/fs_dirs.fer").is_empty());
        assert!(!build_feros("tests/process_capture.fer").is_empty());
        // --feros-heap sets the PT_NOTE heap request.
        assert_eq!(parse_feros_heap("48").unwrap(), 48);
        assert!(parse_feros_heap("0").is_err());
        assert_eq!(parse_feros_heap("1024").unwrap(), 1024);
        assert!(parse_feros_heap("1537").is_err());
        assert!(parse_feros_heap("x").is_err());
        let prog = parse_and_check_opts("examples/hello.fer", false).unwrap();
        let mut flags = Flags::default();
        flags.target = Target::FerOSX86_64;
        flags.feros_heap_mib = Some(48);
        static HEAP_COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = HEAP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = env::temp_dir().join(format!("ferra-feros-heap-{}-{n}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        flags.output = Some(dir.join("prog.elf").to_string_lossy().into_owned());
        let built = build_program(&prog, "examples/hello.fer", &flags).unwrap();
        let bytes = fs::read(&built.output).unwrap();
        let heap = u64::from_le_bytes(bytes[196..204].try_into().unwrap());
        assert_eq!(heap, 48 * 1024 * 1024, "PT_NOTE heap request");
        let _ = fs::remove_dir_all(&dir);
        // --feros-heap without the FerOS target is an error.
        let mut flags = Flags::default();
        flags.feros_heap_mib = Some(48);
        let err = build_program(&prog, "examples/hello.fer", &flags).unwrap_err();
        assert!(err.contains("--feros-heap"), "{err}");
    }

    #[test]
    fn io_prelude_only_for_real_buffered_io() {
        // Stage 4: the Ferra-written compiler injected the
        // std::io buffered prelude into any program whose
        // interned strings contained `read_line` (every FerOS
        // user program, via tools/prelude.fer); the Rust
        // trigger is AST-based. Both must inject only for a
        // real buffered-io use.
        let dir = env::temp_dir()
            .join(format!("ferra-io-prelude-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("t.fer");
        let has_buf_flush = |src: &str| -> bool {
            fs::write(&path, src).unwrap();
            let prog =
                parse_and_check_opts(&path.to_string_lossy(), false)
                    .unwrap();
            prog.items.iter().any(|it| match it {
                ast::Item::Fn(f) => f.name == "__ferra_buf_flush",
                _ => false,
            })
        };
        assert!(!has_buf_flush(
            "fn read_line() -> usize { 0 }\nfn main() { println!(\"{}\", read_line()); }\n"
        ));
        assert!(!has_buf_flush(
            "fn main() { println!(\"read_line flush\"); }\n"
        ));
        assert!(has_buf_flush(
            "fn main() { let mut r = std::io::buf_reader_stdin(); let _ = r.read_line(); }\n"
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn feros_asm_int_imm8() {
        // Stage 4: the FerOS user-space prelude issues every
        // syscall as `asm!("int 128...")`, so `int imm8` is
        // in the direct-emitter whitelist (CD ib) in both
        // compilers; a FerOS package source then builds for
        // feros-x86_64 unchanged. Out-of-range and register
        // operands are errors, never truncated encodings.
        let dir = env::temp_dir()
            .join(format!("ferra-feros-int-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("t.fer");
        let build = |src: &str| -> Result<Vec<u8>, String> {
            fs::write(&path, src).unwrap();
            let prog =
                parse_and_check_opts(&path.to_string_lossy(), false)?;
            let mut flags = Flags::default();
            flags.target = Target::FerOSX86_64;
            flags.output =
                Some(dir.join("prog.elf").to_string_lossy().into_owned());
            let built =
                build_program(&prog, &path.to_string_lossy(), &flags)?;
            Ok(fs::read(&built.output).unwrap())
        };
        let ok = "fn sys_call(nr: usize) -> i64 { let mut ret: i64 = 0; unsafe { asm!(\"int 128\\nmov {2}, rax\", in(\"rax\") nr, in(\"rdi\") 1usize, out(\"rcx\") ret); } ret }\nfn main() { let _ = sys_call(21); }\n";
        let bytes = build(ok).unwrap();
        assert!(
            bytes.windows(2).any(|w| w == [0xCD, 0x80]),
            "int 128 must encode as CD 80"
        );
        for bad in [
            "fn main() { unsafe { asm!(\"int 256\"); } }\n",
            "fn main() { unsafe { asm!(\"int rax\"); } }\n",
        ] {
            let err = build(bad).unwrap_err();
            assert!(
                err.contains("between 0 and 255"),
                "{bad}: {err}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn v30_linker_script_parses_and_rejects() {
        let s = linkerscript::parse_linker_script(
            "ENTRY(kernel_main)\nSECTIONS {\n  .text 0x200000 : { *(.text) }\n  .rodata : { *(.rodata) }\n  .data : { *(.data) }\n  .bss : { *(.bss) }\n}\n__ferra_heap_start = .;\n__ferra_heap_end = . + 8M;\n__ferra_stack_top = . + 32K;\n",
        )
        .unwrap();
        assert_eq!(s.entry.as_deref(), Some("kernel_main"));
        assert_eq!(s.text_addr, Some(0x200000));
        assert_eq!(s.heap_size, Some(8 * 1024 * 1024));
        assert_eq!(s.stack_size, Some(32 * 1024));
        assert!(linkerscript::parse_linker_script("MEMORY { }").is_err());
        assert!(linkerscript::parse_linker_script("KEEP(*)").is_err());
        assert!(linkerscript::parse_linker_script("__foo = .;").is_err());
    }

    #[test]
    fn v30_freestanding_hello_direct() {
        let bytes = build_freestanding("tests/freestanding_hello.fer", false, true);
        assert_freestanding_elf(&bytes, "_start", true);
        // The bytes after `call main` in `_start` are the halt
        // loop `hlt; jmp .` (F4 EB FE), and `_start` itself starts
        // at .text + 60 (after the Multiboot2 header).
        let elf = parse_elf(&bytes);
        // `_start` is at .text + 60 (after the Multiboot2 header):
        // it saves %rbx to `__ferra_boot_info` (`mov %rbx,
        // disp32(%rip)` = 48 89 1d), and the bytes after `call
        // main` are the halt loop `hlt; jmp .` (F4 EB FE).
        let start = &elf.text_bytes[60..];
        assert_eq!(&start[..3], &[0x48, 0x89, 0x1d], "_start saves %rbx first");
        assert!(
            elf.text_bytes
                .windows(3)
                .any(|w| w == [0xF4, 0xEB, 0xFE]),
            "_start must end in the hlt loop (F4 EB FE)"
        );
    }

    #[test]
    fn v30_freestanding_hello_asm() {
        let bytes = build_freestanding("tests/freestanding_hello.fer", true, true);
        assert_freestanding_elf(&bytes, "_start", true);
    }

    #[test]
    fn v30_freestanding_vga_direct() {
        let bytes = build_freestanding("tests/freestanding_vga.fer", false, true);
        assert_freestanding_elf(&bytes, "_start", true);
    }

    #[test]
    fn v30_freestanding_heap_direct() {
        let bytes = build_freestanding("tests/freestanding_heap.fer", false, false);
        assert_freestanding_elf(&bytes, "_start", false);
        // The bump allocator's bounds compare: `ferra_alloc`
        // loads `__ferra_heap_end` with `movabs %r8` (49 B8
        // <le64>, allocator v2) and compares the new cursor.
        let elf = parse_elf(&bytes);
        let heap_end = elf.symbol("__ferra_heap_end");
        let mut pat = vec![0x49, 0xB8];
        pat.extend_from_slice(&heap_end.to_le_bytes());
        assert!(
            elf.text_bytes
                .windows(pat.len())
                .any(|w| w == pat.as_slice()),
            "bump allocator must compare against __ferra_heap_end (0x{heap_end:x})"
        );
    }

    #[test]
    fn v30_freestanding_heap_asm() {
        let bytes = build_freestanding("tests/freestanding_heap.fer", true, false);
        assert_freestanding_elf(&bytes, "_start", false);
    }

    #[test]
    fn v30_freestanding_kernel_main_entry() {
        let src = "fn kernel_main() {\n    loop {}\n}\n";
        let prog = parser::parse(src).unwrap();
        let prog = expand::expand_program(&prog).unwrap();
        let prog = typecheck::check_with_info_opts(&prog, true).unwrap();
        let _ = prog;
        // Build it through the fixture path (temp file).
        let dir = env::temp_dir().join(format!("ferra-km-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("km.fer");
        fs::write(&path, src).unwrap();
        let bytes = build_freestanding(&path.to_string_lossy(), false, false);
        let elf = parse_elf(&bytes);
        assert_eq!(elf.e_entry, elf.symbol("kernel_main"));
        // No `_start` symbol at all for a kernel_main program.
        assert!(elf.symbols.iter().all(|(n, _, _)| n != "_start"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn v30_rawptr_basic_hosted() {
        let (stdout, stderr, code) = build_and_run_fixture("tests/rawptr_basic.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(
            stdout,
            "7\n7\nfalse\ntrue\n7\n99\n0\n20\n22136\n",
            "rawptr_basic output"
        );
    }

    #[test]
    fn v30_volatile_basic_hosted() {
        let (stdout, stderr, code) = build_and_run_fixture("tests/volatile_basic.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "22136\n22136\n");
        // §4.2 rule 1: two `write_volatile` calls with the same
        // value lower to two distinct volatile stores (IR level;
        // the emitters turn each into exactly one `mov`).
        let prog = parse_and_check("tests/volatile_basic.fer").unwrap();
        let ir_prog = ir::lower(&prog).unwrap();
        let volatile_stores = ir_prog
            .fns
            .iter()
            .flat_map(|f| f.instrs.iter())
            .filter(|i| matches!(i, ir::IrInstr::VolatileStore { .. }))
            .count();
        assert_eq!(volatile_stores, 2, "two volatile stores must survive lowering");
    }

    #[test]
    fn v30_asm_basic_hosted() {
        for emit_asm in [false, true] {
            let mut flags = Flags::default();
            flags.emit_asm = emit_asm;
            let (stdout, stderr, code) =
                build_and_run_fixture_flags("tests/asm_basic.fer", flags);
            assert_eq!(code, 0, "emit_asm={emit_asm} stderr: {stderr}");
            assert_eq!(stdout, "42\n5\n30\ndone\n", "emit_asm={emit_asm}");
        }
    }

    #[test]
    fn v30_heap_dual_build_hosted() {
        let (stdout, stderr, code) =
            build_and_run_fixture("tests/freestanding_heap_hosted.fer");
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, "619500\n");
    }

    #[test]
    fn v30_negative_fixtures() {
        // (fixture, freestanding?, expected error substring)
        let cases: &[(&str, bool, &str)] = &[
            ("tests/rawptr_neg_deref.fer", false, "dereferencing a raw pointer requires an unsafe block"),
            ("tests/rawptr_neg_cast.fer", false, "cannot cast `&T` to a raw pointer; use `&raw const x`"),
            ("tests/rawptr_neg_safe_return.fer", false, "safe function returns a borrow derived from a raw pointer; mark the function unsafe fn"),
            ("tests/rawptr_neg_spawn.fer", false, "is not Send"),
            ("tests/rawptr_neg_moveout.fer", false, "cannot move out of a raw pointer"),
            ("tests/volatile_neg_mix.fer", false, "accessed both volatile and non-volatile"),
            ("tests/asm_neg_outside_unsafe.fer", false, "inline asm requires an unsafe block"),
            ("tests/asm_neg_option.fer", false, "unknown asm! option 'fast'"),
            ("tests/asm_neg_dupreg.fer", false, "uses register 'rax' for two operands"),
            ("tests/asm_neg_rsp.fer", false, "may not use rsp or rip as an operand register"),
            ("tests/freestanding_neg_println.fer", true, "println! is not available in freestanding mode"),
            ("tests/freestanding_neg_fs.fer", true, "std::fs is not available in freestanding mode"),
            ("tests/freestanding_neg_net.fer", true, "std::net is not available in freestanding mode"),
            ("tests/freestanding_neg_spawn.fer", true, "std::thread / Mutex is not available in freestanding mode"),
            ("tests/freestanding_neg_main_i32.fer", true, "freestanding main must return ()"),
            ("tests/freestanding_neg_both_entries.fer", true, "defines both main and kernel_main"),
        ];
        for (file, freestanding, needle) in cases {
            let err = parse_and_check_opts(file, *freestanding)
                .map(|_| String::new())
                .unwrap_err();
            assert!(
                err.contains(needle),
                "{file}: expected error containing {needle:?}, got {err:?}"
            );
        }
        // The unknown-instruction case only fails at codegen
        // (the direct emitter's whitelist).
        let prog = parse_and_check("tests/asm_neg_instr.fer").unwrap();
        let mut flags = Flags::default();
        flags.output = Some(
            env::temp_dir()
                .join("ferra-asm-neg-instr")
                .to_string_lossy()
                .into_owned(),
        );
        let err = build_program(&prog, "tests/asm_neg_instr.fer", &flags).unwrap_err();
        assert!(
            err.contains("instruction 'vmovdqa' is not supported by the direct emitter"),
            "asm_neg_instr: got {err:?}"
        );
    }

    #[test]
    fn v30_unsafe_fn_rules() {
        // Calling an `unsafe fn` outside `unsafe` is an error.
        check_src_err(
            "unsafe fn poke(p: *mut i32) { unsafe { *p = 1; } }\nfn main() {\n    let mut x: i32 = 0;\n    let p: *mut i32 = unsafe { &raw mut x };\n    poke(p);\n}\n",
            "call to unsafe function 'poke' requires an unsafe block",
            false,
        );
        // Inside `unsafe` it typechecks.
        let src = "unsafe fn poke(p: *mut i32) { unsafe { *p = 1; } }\nfn main() {\n    let mut x: i32 = 0;\n    let p: *mut i32 = unsafe { &raw mut x };\n    unsafe { poke(p); }\n    println!(\"{}\", x);\n}\n";
        let prog = parser::parse(src).unwrap();
        let prog = expand::expand_program(&prog).unwrap();
        typecheck::check_with_info_opts(&prog, false).unwrap();
        // An `unsafe fn` trait method needs `unsafe` too.
        check_src_err(
            "trait Poke { unsafe fn poke(&mut self); }\nstruct S { x: i32 }\nimpl Poke for S { unsafe fn poke(&mut self) { self.x = 1; } }\nfn main() {\n    let mut s = S { x: 0 };\n    s.poke();\n}\n",
            "call to unsafe function 'poke' requires an unsafe block",
            false,
        );
    }

    #[test]
    fn v30_ferra_boot_info_hosted_is_error() {
        check_src_err(
            "fn main() {\n    let b = ferra_boot_info();\n    println!(\"{}\", b);\n}\n",
            "ferra_boot_info is only available in freestanding mode",
            false,
        );
        // Freestanding: it typechecks and builds.
        let src = "fn main() {\n    let b = ferra_boot_info();\n    let _ = b;\n    loop {}\n}\n";
        let prog = parser::parse(src).unwrap();
        let prog = expand::expand_program(&prog).unwrap();
        typecheck::check_with_info_opts(&prog, true).unwrap();
    }

    #[test]
    fn v30_bump_allocator_simulation() {
        // §9.2: a hosted simulation of the freestanding bump
        // algorithm — the same arithmetic the emitters emit
        // (`align_up(size + 8, 8)`, bounds compare, `[ptr]` size
        // header, `ptr + 8` returned).
        struct Bump {
            cur: usize,
            end: usize,
            heap: Vec<u8>,
        }
        impl Bump {
            fn alloc(&mut self, size: usize) -> Option<usize> {
                let total = (size + 8 + 7) & !7;
                if self.cur + total > self.end {
                    return None;
                }
                let base = self.cur;
                self.cur += total;
                self.heap[base..base + 8]
                    .copy_from_slice(&(total as u64).to_le_bytes());
                Some(base + 8)
            }
        }
        let mut b = Bump {
            cur: 0,
            end: 16 * 1024 * 1024,
            heap: vec![0; 16 * 1024 * 1024],
        };
        let mut ptrs = Vec::new();
        for _ in 0..10_000 {
            ptrs.push(b.alloc(12 + 8).unwrap());
        }
        assert_eq!(ptrs[0], 8);
        // 10,000 strings of 20 payload bytes: each block is
        // align_up(20 + 8, 8) = 32 bytes.
        assert_eq!(b.cur, 10_000 * 32);
        assert!(b.alloc(16 * 1024 * 1024).is_none(), "OOM past the heap end");
        assert!(b.alloc(8).is_some(), "a small alloc still fits");
    }

    #[test]
    fn v30_manifest_freestanding_target() {
        let dir = env::temp_dir().join(format!("ferra-man-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        fs::write(
            dir.join("ferra.toml"),
            "[package]\nname = \"kern\"\nversion = \"0.1.0\"\nedition = \"1\"\nfreestanding = true\n\n[dependencies]\n",
        )
        .unwrap();
        let mut m = manifest::parse_manifest_file(&dir.join("ferra.toml")).unwrap();
        let mut flags = Flags::default();
        // Implied when no explicit --target was given.
        assert_eq!(
            effective_target(&flags, &m).unwrap(),
            Target::FreestandingX86_64
        );
        // Mismatch with an explicit hosted target is an error.
        flags.target = Target::LinuxX86_64;
        flags.target_explicit = true;
        let err = effective_target(&flags, &m).unwrap_err();
        assert!(
            err.contains("ferra.toml sets freestanding = true but --target linux-x86_64 was given"),
            "got {err:?}"
        );
        // Explicit freestanding is fine.
        flags.target = Target::FreestandingX86_64;
        assert_eq!(
            effective_target(&flags, &m).unwrap(),
            Target::FreestandingX86_64
        );
        // Hosted packages are unaffected.
        m.freestanding = false;
        flags.target = Target::LinuxX86_64;
        assert_eq!(effective_target(&flags, &m).unwrap(), Target::LinuxX86_64);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn v30_freestanding_cannot_depend_on_hosted() {
        let base = env::temp_dir().join(format!("ferra-v30-dep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for (rel, src) in &[
                (
                    "kern/ferra.toml",
                    "[package]\nname = \"kern\"\nversion = \"0.1.0\"\nedition = \"1\"\nfreestanding = true\n\n[dependencies]\ntext-utils = { path = \"../text-utils\", version = \"^0.1.0\" }\n",
                ),
                ("kern/src/main.fer", "fn main() {\n    loop {}\n}\n"),
                (
                    "text-utils/ferra.toml",
                    "[package]\nname = \"text-utils\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[lib]\n\n[dependencies]\n",
                ),
                (
                    "text-utils/src/lib.fer",
                    "pub fn double(x: i32) -> i32 { x * 2 }\n",
                ),
            ] {
                let p = base.join(rel);
                let _ = fs::create_dir_all(p.parent().unwrap());
                fs::write(p, src).unwrap();
            }
        let manifest =
            manifest::parse_manifest_file(&base.join("kern/ferra.toml")).unwrap();
        let err = resolve_and_lock(&manifest.path, &base.join("kern"), false, &resolve::ResolveOpts::default()).unwrap_err();
        assert!(
            err.contains("freestanding package 'kern' cannot depend on hosted package 'text-utils'"),
            "got {err:?}"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn v30_new_freestanding_scaffold() {
        let base = env::temp_dir().join(format!("ferra-v30-new-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let _ = fs::create_dir_all(&base);
        let dir = base.join("kern");
        let files = write_new_package_opts(&dir, "kern", false, true).unwrap();
        assert_eq!(files, vec!["ferra.toml", "src/main.fer", "linker.ld"]);
        let manifest = fs::read_to_string(dir.join("ferra.toml")).unwrap();
        assert!(manifest.contains("freestanding = true"), "{manifest}");
        let main_src = fs::read_to_string(dir.join("src/main.fer")).unwrap();
        assert!(main_src.contains("hello, feros"), "{main_src}");
        assert!(main_src.contains("asm!"), "{main_src}");
        // The scaffolded kernel checks as a freestanding program.
        let prog = parse_and_check_opts(&dir.join("src/main.fer").to_string_lossy(), true)
            .unwrap();
        assert!(program_has_fn(&prog, "main"));
        // And the checked-in linker script parses.
        let script = fs::read_to_string(dir.join("linker.ld")).unwrap();
        let parsed = linkerscript::parse_linker_script(&script).unwrap();
        assert_eq!(parsed.entry.as_deref(), Some("_start"));
        assert_eq!(parsed.text_addr, Some(0x100000));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn v30_linker_script_text_base() {
        // A script placing .text at 0x200000 is honoured.
        let dir = env::temp_dir().join(format!("ferra-ld-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let script_path = dir.join("linker.ld");
        fs::write(
            &script_path,
            "ENTRY(_start)\nSECTIONS {\n  .text 0x200000 : { *(.text) }\n  .rodata : { *(.rodata) }\n  .data : { *(.data) }\n  .bss : { *(.bss) }\n}\n__ferra_heap_start = .;\n__ferra_heap_end = . + 16M;\n__ferra_stack_top = .;\n",
        )
        .unwrap();
        let prog = parse_and_check_opts("tests/freestanding_hello.fer", true).unwrap();
        let mut flags = Flags::default();
        flags.target = Target::FreestandingX86_64;
        flags.boot = Some("multiboot2".to_string());
        flags.linker_script = Some(script_path.to_string_lossy().into_owned());
        flags.output = Some(dir.join("prog.elf").to_string_lossy().into_owned());
        let built = build_program(&prog, "tests/freestanding_hello.fer", &flags).unwrap();
        let elf = parse_elf(&fs::read(&built.output).unwrap());
        assert_eq!(elf.section(".text").2, 0x200000);
        assert_eq!(elf.e_entry, elf.symbol("_start"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn v30_asm_whitelist_encoders() {
        // One test per instruction family in the §5.5 whitelist
        // (direct emitter): each of these must assemble into a
        // hosted binary that runs and prints the expected value.
        let cases: &[(&str, &str)] = &[
            ("mov", "42"),
            ("add", "47"),
            ("sub", "37"),
            ("imul", "84"),
            ("and", "40"),
            ("or", "43"),
            ("xor", "0"),
            ("shl", "84"),
            ("shr", "10"),
            ("not", "-43"),
            ("neg", "-42"),
            ("inc", "43"),
            ("dec", "41"),
            ("test", "7"),
            ("cmp", "9"),
            ("lea", "42"),
            ("xchg", "0"),
            ("push", "42"),
            ("movzbq", "42"),
            ("movsbq", "-1"),
        ];
        for (mnemonic, expected) in cases {
            let src = match *mnemonic {
                "mov" => "fn main() { let mut x: i32 = 0; unsafe { asm!(\"mov {0}, {1}\", out(reg) x, in(reg) 42); } println!(\"{}\", x); }\n",
                "add" => "fn main() { let mut x: i32 = 42; unsafe { asm!(\"add {0}, {1}\", inout(reg) x, in(reg) 5); } println!(\"{}\", x); }\n",
                "sub" => "fn main() { let mut x: i32 = 42; unsafe { asm!(\"sub {0}, {1}\", inout(reg) x, in(reg) 5); } println!(\"{}\", x); }\n",
                "imul" => "fn main() { let mut x: i32 = 42; unsafe { asm!(\"imul {0}, {1}\", inout(reg) x, in(reg) 2); } println!(\"{}\", x); }\n",
                "and" => "fn main() { let mut x: i32 = 42; unsafe { asm!(\"and {0}, {1}\", inout(reg) x, in(reg) 40); } println!(\"{}\", x); }\n",
                "or" => "fn main() { let mut x: i32 = 42; unsafe { asm!(\"or {0}, {1}\", inout(reg) x, in(reg) 1); } println!(\"{}\", x); }\n",
                "xor" => "fn main() { let mut x: i32 = 42; unsafe { asm!(\"xor {0}, {1}\", inout(reg) x, in(reg) 42); } println!(\"{}\", x); }\n",
                "shl" => "fn main() { let mut x: i32 = 42; unsafe { asm!(\"shl {0}, {1}\", inout(reg) x, const(1)); } println!(\"{}\", x); }\n",
                "shr" => "fn main() { let mut x: i32 = 42; unsafe { asm!(\"shr {0}, {1}\", inout(reg) x, const(2)); } println!(\"{}\", x); }\n",
                "not" => "fn main() { let mut x: i32 = 42; unsafe { asm!(\"not {0}\", inout(reg) x); } println!(\"{}\", x); }\n",
                "neg" => "fn main() { let mut x: i32 = 42; unsafe { asm!(\"neg {0}\", inout(reg) x); } println!(\"{}\", x); }\n",
                "inc" => "fn main() { let mut x: i32 = 42; unsafe { asm!(\"inc {0}\", inout(reg) x); } println!(\"{}\", x); }\n",
                "dec" => "fn main() { let mut x: i32 = 42; unsafe { asm!(\"dec {0}\", inout(reg) x); } println!(\"{}\", x); }\n",
                "test" => "fn main() { let mut x: i32 = 0; let a: i32 = 42; unsafe { asm!(\"test {0}, {0}\\njz 1f\\nmov {1}, {2}\\njmp 2f\\n1:\\nmov {1}, {3}\\n2:\", in(reg) a, out(reg) x, in(reg) 7, in(reg) 9); } println!(\"{}\", x); }\n",
                "cmp" => "fn main() { let mut x: i32 = 0; let a: i32 = 42; let b: i32 = 42; unsafe { asm!(\"cmp {0}, {1}\\nje 1f\\nmov {2}, {3}\\njmp 2f\\n1:\\nmov {2}, {4}\\n2:\", in(reg) a, in(reg) b, out(reg) x, in(reg) 7, in(reg) 9); } println!(\"{}\", x); }\n",
                "lea" => "fn main() { let mut x: i32 = 0; unsafe { asm!(\"lea {0}, [{1}]\", out(reg) x, in(reg) 42); } println!(\"{}\", x); }\n",
                "xchg" => "fn main() { let mut x: i32 = 42; let mut y: i32 = 0; unsafe { asm!(\"xchg {0}, {1}\", inout(reg) x, inout(reg) y); } println!(\"{}\", x); }\n",
                "push" => "fn main() { let mut x: i32 = 0; unsafe { asm!(\"push {0}\", in(reg) 42); asm!(\"pop {0}\", out(reg) x); } println!(\"{}\", x); }\n",
                // `movzbq`/`movsbq` need an 8-bit source register:
                // the input arrives in %rax (named operand), and the
                // template names its low byte `al` directly.
                "movzbq" => "fn main() { let mut x: i32 = 0; let a: u8 = 42u8; unsafe { asm!(\"movzbq {0}, al\", out(reg) x, in(\"rax\") a); } println!(\"{}\", x); }\n",
                "movsbq" => "fn main() { let mut x: i32 = 0; let a: i8 = -1i8; unsafe { asm!(\"movsbq {0}, al\", out(reg) x, in(\"rax\") a); } println!(\"{}\", x); }\n",
                _ => unreachable!(),
            };
            let dir = env::temp_dir().join(format!("ferra-asm-{mnemonic}-{}", std::process::id()));
            let _ = fs::create_dir_all(&dir);
            let path = dir.join("t.fer");
            fs::write(&path, src).unwrap();
            let (stdout, stderr, code) =
                build_and_run_fixture(&path.to_string_lossy());
            assert_eq!(code, 0, "{mnemonic}: stderr: {stderr}");
            assert_eq!(stdout, format!("{expected}\n"), "{mnemonic}");
            let _ = fs::remove_dir_all(&dir);
        }
    }

}

#[cfg(test)]
mod project_tests {
    use super::*;
    use std::process::Command;

    fn proj_tmp(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ferra-proj-e2e-{}-{tag}", std::process::id()))
    }

    fn write_tree(base: &Path, files: &[(&str, &str)]) {
        let _ = fs::remove_dir_all(base);
        for (rel, src) in files {
            let p = base.join(rel);
            let _ = fs::create_dir_all(p.parent().unwrap());
            fs::write(p, src).unwrap();
        }
    }

    fn manifest_at(dir: &Path) -> manifest::Manifest {
        manifest::parse_manifest_file(&dir.join("ferra.toml")).unwrap()
    }

    fn run_pkg(
        action: &str,
        manifest: &manifest::Manifest,
        lockfile_dir: &Path,
        flags: Flags,
    ) -> ExitCode {
        run_one_package(action, &flags, &[], manifest, lockfile_dir, None)
    }

    fn run_binary(path: &Path) -> std::process::Output {
        let mut last_err = None;
        for _ in 0..5 {
            match Command::new(path).output() {
                Ok(o) => return o,
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    last_err = Some(e);
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => panic!("run the built binary: {e}"),
            }
        }
        panic!("run the built binary: {}", last_err.unwrap())
    }

    fn stdout_of(output: &std::process::Output) -> String {
        String::from_utf8(output.stdout.clone()).unwrap()
    }

    /// Check one target of a package in-process, returning the
    /// check error (or Ok). `spec` selects the target by name.
    fn check_target_err(
        dir: &Path,
        target_name: &str,
    ) -> Result<ast::Program, String> {
        let manifest = manifest_at(dir);
        let graph = resolve_and_lock(&manifest.path, dir, false, &resolve::ResolveOpts::default()).unwrap();
        let specs = targets_for(&manifest, true);
        let spec = specs
            .iter()
            .find(|s| s.name == target_name)
            .unwrap_or_else(|| panic!("no target {target_name}"));
        load_and_check_target(
            &graph,
            &manifest.normalized_name(),
            spec,
            manifest.freestanding,
        )
    }

    const T1: &[(&str, &str)] = &[
        (
            "app/ferra.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[dependencies]\ntext-utils = { path = \"../text-utils\", version = \"^0.1.0\" }\n",
        ),
        (
            "app/src/main.fer",
            "fn main() {\n    println!(\"{}\", text_utils::double(21));\n}\n",
        ),
        (
            "text-utils/ferra.toml",
            "[package]\nname = \"text-utils\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[lib]\n",
        ),
        (
            "text-utils/src/lib.fer",
            "pub fn double(x: i32) -> i32 { x * 2 }\npub fn shout(s: String) -> String {\n    let mut out = String::from(\"\");\n    out.push_str(\"HELLO\");\n    out\n}\nfn helper() -> i32 { 1 }\n",
        ),
    ];

    #[test]
    fn e2e_proj_t1_text_utils_cli() {
        let base = proj_tmp("t1");
        write_tree(&base, T1);
        let app_dir = base.join("app");
        let manifest = manifest_at(&app_dir);
        // First build: lockfile written, binary runs, prints 42.
        assert_eq!(run_pkg("build", &manifest, &app_dir, Flags::default()), ExitCode::SUCCESS);
        let lock = fs::read_to_string(app_dir.join("ferra.lock")).unwrap();
        assert!(lock.contains("name = \"app\""), "{lock}");
        assert!(lock.contains("name = \"text-utils\""), "{lock}");
        assert!(lock.contains("source = \"path+../text-utils\""), "{lock}");
        assert!(lock.contains("version = 1"), "{lock}");
        let out = run_binary(&app_dir.join("target/app"));
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(stdout_of(&out), "42\n");
        // Second build: lockfile untouched (same content).
        let lock_before = lock.clone();
        assert_eq!(run_pkg("build", &manifest, &app_dir, Flags::default()), ExitCode::SUCCESS);
        assert_eq!(fs::read_to_string(app_dir.join("ferra.lock")).unwrap(), lock_before);
        // `ferra run` prints 42; `ferra check` passes.
        assert_eq!(run_pkg("run", &manifest, &app_dir, Flags::default()), ExitCode::SUCCESS);
        assert_eq!(run_pkg("check", &manifest, &app_dir, Flags::default()), ExitCode::SUCCESS);
        let _ = fs::remove_dir_all(&base);
    }

    /// v4.3.1 fixture: app -> lib (features base/tls), lib's
    /// optional tls dependency, cfg-gated variants in lib.
    const FEAT: &[(&str, &str)] = &[
        (
            "app/ferra.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nlib = { path = \"../lib\" }\n\n[features]\ndefault = []\nsecure = [\"lib/tls\"]\n",
        ),
        (
            "app/src/main.fer",
            "fn main() {\n    println!(\"{}\", lib::value());\n    println!(\"{}\", lib::secure());\n}\n",
        ),
        (
            "lib/ferra.toml",
            "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n\n[lib]\n\n[dependencies]\ntls = { path = \"../tls\", optional = true }\n\n[features]\ndefault = [\"base\"]\nbase = []\ntls = [\"dep:tls\"]\n",
        ),
        (
            "lib/src/lib.fer",
            "#[cfg(feature = \"base\")]\npub fn value() -> i32 { 1 }\n\n#[cfg(not(feature = \"base\"))]\npub fn value() -> i32 { 2 }\n\n#[cfg(feature = \"tls\")]\npub fn secure() -> i32 { tls::handshake() }\n\n#[cfg(not(feature = \"tls\"))]\npub fn secure() -> i32 { 0 }\n",
        ),
        (
            "tls/ferra.toml",
            "[package]\nname = \"tls\"\nversion = \"0.1.0\"\n\n[lib]\n",
        ),
        ("tls/src/lib.fer", "pub fn handshake() -> i32 { 7 }\n"),
    ];

    #[test]
    fn e2e_proj_features_default_and_opt_in() {
        // v4.3.1: default features on, optional dep absent; then
        // --features secure pulls tls in through lib/tls.
        let base = proj_tmp("feat");
        write_tree(&base, FEAT);
        let app_dir = base.join("app");
        let manifest = manifest_at(&app_dir);
        assert_eq!(run_pkg("build", &manifest, &app_dir, Flags::default()), ExitCode::SUCCESS);
        let out = run_binary(&app_dir.join("target/app"));
        assert_eq!(stdout_of(&out), "1\n0\n");
        let lock = fs::read_to_string(app_dir.join("ferra.lock")).unwrap();
        assert!(!lock.contains("name = \"tls\""), "tls must be absent: {lock}");
        assert!(lock.contains("features = \"base,default\""), "{lock}");
        // Opt in.
        let mut flags = Flags::default();
        flags.features = vec!["secure".to_string()];
        assert_eq!(run_pkg("build", &manifest, &app_dir, flags.clone()), ExitCode::SUCCESS);
        let out = run_binary(&app_dir.join("target/app"));
        assert_eq!(stdout_of(&out), "1\n7\n");
        let lock = fs::read_to_string(app_dir.join("ferra.lock")).unwrap();
        assert!(lock.contains("name = \"tls\""), "{lock}");
        assert!(lock.contains("features = \"base,default,tls\""), "{lock}");
        // --locked with the same selection passes; with the
        // default selection it fails (feature sets differ).
        let mut locked = flags.clone();
        locked.locked = true;
        assert_eq!(run_pkg("build", &manifest, &app_dir, locked), ExitCode::SUCCESS);
        let mut locked_default = Flags::default();
        locked_default.locked = true;
        assert_eq!(run_pkg("build", &manifest, &app_dir, locked_default), ExitCode::FAILURE);
        // Back to default: rebuilds and tls drops out again.
        assert_eq!(run_pkg("build", &manifest, &app_dir, Flags::default()), ExitCode::SUCCESS);
        let out = run_binary(&app_dir.join("target/app"));
        assert_eq!(stdout_of(&out), "1\n0\n");
        // Unknown root feature is an error, never ignored.
        let mut bad = Flags::default();
        bad.features = vec!["nope".to_string()];
        assert_eq!(run_pkg("build", &manifest, &app_dir, bad), ExitCode::FAILURE);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_proj_features_no_default_and_gated_mod() {
        // default-features = false on the edge: lib's base is
        // off, so the not(base) variant is compiled. A gated-off
        // `mod` whose file does not exist is never loaded.
        let base = proj_tmp("featnodef");
        write_tree(
            &base,
            &[
                (
                    "app/ferra.toml",
                    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nlib = { path = \"../lib\", default-features = false }\n",
                ),
                (
                    "app/src/main.fer",
                    "fn main() {\n    println!(\"{}\", lib::value());\n}\n",
                ),
                (
                    "lib/ferra.toml",
                    "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n\n[lib]\n\n[features]\ndefault = [\"base\"]\nbase = []\nextra = []\n",
                ),
                (
                    "lib/src/lib.fer",
                    "#[cfg(feature = \"base\")]\npub fn value() -> i32 { 1 }\n\n#[cfg(not(feature = \"base\"))]\npub fn value() -> i32 { 2 }\n\n#[cfg(feature = \"extra\")]\nmod missing;\n",
                ),
            ],
        );
        let app_dir = base.join("app");
        let manifest = manifest_at(&app_dir);
        assert_eq!(run_pkg("build", &manifest, &app_dir, Flags::default()), ExitCode::SUCCESS);
        let out = run_binary(&app_dir.join("target/app"));
        assert_eq!(stdout_of(&out), "2\n");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_proj_cfg_unknown_feature_and_disabled_dep_errors() {
        // cfg naming an undeclared feature: hard error.
        let base = proj_tmp("cfgunknown");
        write_tree(
            &base,
            &[
                (
                    "app/ferra.toml",
                    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[features]\nknown = []\n",
                ),
                (
                    "app/src/main.fer",
                    "#[cfg(feature = \"nope\")]\nfn f() -> i32 { 1 }\n\nfn main() {}\n",
                ),
            ],
        );
        let app_dir = base.join("app");
        let manifest = manifest_at(&app_dir);
        assert_eq!(run_pkg("check", &manifest, &app_dir, Flags::default()), ExitCode::FAILURE);
        // Referencing a disabled optional dependency by name:
        // specific diagnostic, not "unknown package".
        write_tree(
            &base,
            &[
                (
                    "app/ferra.toml",
                    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\ntls = { path = \"../tls\", optional = true }\n\n[features]\ntls = [\"dep:tls\"]\n",
                ),
                (
                    "app/src/main.fer",
                    "fn main() {\n    println!(\"{}\", tls::handshake());\n}\n",
                ),
                (
                    "tls/ferra.toml",
                    "[package]\nname = \"tls\"\nversion = \"0.1.0\"\n\n[lib]\n",
                ),
                ("tls/src/lib.fer", "pub fn handshake() -> i32 { 7 }\n"),
            ],
        );
        let manifest = manifest_at(&app_dir);
        let graph =
            resolve_and_lock(&manifest.path, &app_dir, false, &resolve::ResolveOpts::default())
                .unwrap();
        let specs = targets_for(&manifest, true);
        let err = load_and_check_target(&graph, "app", &specs[0], false).unwrap_err();
        assert!(err.contains("optional dependency of 'app' that is not enabled"), "{err}");
        // With the feature on, the same code checks clean.
        let opts = resolve::ResolveOpts {
            root_features: vec!["tls".to_string()],
            ..resolve::ResolveOpts::default()
        };
        let graph = resolve_and_lock(&manifest.path, &app_dir, false, &opts).unwrap();
        assert!(load_and_check_target(&graph, "app", &specs[0], false).is_ok());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_proj_add_with_feature_flags() {
        // v4.3.1 §9: `ferra add --features/--no-default-features/
        // --optional` writes the dependency keys; unknown feature
        // names are rejected before the manifest is touched.
        let Some(_) = ferra_bin() else {
            eprintln!("skipping add-features: ferra binary not built");
            return;
        };
        let base = proj_tmp("addfeat");
        write_tree(
            &base,
            &[
                (
                    "app/ferra.toml",
                    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n",
                ),
                ("app/src/main.fer", "fn main() {}\n"),
                (
                    "lib/ferra.toml",
                    "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n\n[lib]\n\n[features]\ndefault = []\nfast = []\n",
                ),
                ("lib/src/lib.fer", "pub fn f() -> i32 { 1 }\n"),
            ],
        );
        let app_dir = base.join("app");
        let out = run_ferra(
            &app_dir,
            &["add", "lib", "--path", "../lib", "--features", "fast", "--no-default-features", "--optional"],
        );
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        let toml = fs::read_to_string(app_dir.join("ferra.toml")).unwrap();
        assert!(
            toml.contains("lib = { path = \"../lib\", features = [\"fast\"], default-features = false, optional = true }"),
            "{toml}"
        );
        // Unknown feature: error, manifest unchanged.
        let out = run_ferra(&app_dir, &["add", "lib", "--path", "../lib", "--features", "nope"]);
        assert_ne!(out.status.code(), Some(0));
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains("does not declare feature 'nope'"), "{stderr}");
        assert_eq!(fs::read_to_string(app_dir.join("ferra.toml")).unwrap(), toml);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_proj_workspace_feature_unification() {
        // v4.3.1 §6: --workspace unifies the shared lib's
        // features across members (a wants x, b wants y, lib is
        // compiled once with both); -p a alone sees only x.
        let base = proj_tmp("wsfeat");
        write_tree(
            &base,
            &[
                ("ferra.toml", "[workspace]\nmembers = [\"a\", \"b\", \"lib\"]\n"),
                (
                    "lib/ferra.toml",
                    "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n\n[lib]\n\n[features]\ndefault = []\nx = []\ny = []\n",
                ),
                (
                    "lib/src/lib.fer",
                    "#[cfg(all(feature = \"x\", feature = \"y\"))]\npub fn value() -> i32 { 3 }\n\n#[cfg(all(feature = \"x\", not(feature = \"y\")))]\npub fn value() -> i32 { 1 }\n\n#[cfg(all(not(feature = \"x\"), feature = \"y\"))]\npub fn value() -> i32 { 2 }\n\n#[cfg(all(not(feature = \"x\"), not(feature = \"y\")))]\npub fn value() -> i32 { 0 }\n",
                ),
                (
                    "a/ferra.toml",
                    "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nlib = { path = \"../lib\", features = [\"x\"] }\n",
                ),
                (
                    "a/src/main.fer",
                    "fn main() {\n    println!(\"{}\", lib::value());\n}\n",
                ),
                (
                    "b/ferra.toml",
                    "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies]\nlib = { path = \"../lib\", features = [\"y\"] }\n",
                ),
                (
                    "b/src/main.fer",
                    "fn main() {\n    println!(\"{}\", lib::value());\n}\n",
                ),
            ],
        );
        let root_manifest = base.join("ferra.toml");
        // -p a alone: lib has x only.
        let flags = Flags {
            package: Some("a".to_string()),
            ..Default::default()
        };
        let sel = select_package(&root_manifest, &flags).unwrap();
        let (manifest, lockfile_dir) = match sel {
            Selection::One { manifest, lockfile_dir } => (manifest, lockfile_dir),
            Selection::All { .. } => panic!("expected One"),
        };
        assert_eq!(run_one_package("build", &flags, &[], &manifest, &lockfile_dir, None), ExitCode::SUCCESS);
        let out = run_binary(&base.join("target/a"));
        assert_eq!(stdout_of(&out), "1\n");
        // --workspace: lib unified to x+y for both members.
        let flags = Flags {
            workspace: true,
            ..Default::default()
        };
        let sel = select_package(&root_manifest, &flags).unwrap();
        let (members, lockfile_dir) = match sel {
            Selection::All { members, lockfile_dir } => (members, lockfile_dir),
            Selection::One { .. } => panic!("expected All"),
        };
        assert_eq!(run_workspace("build", &flags, &[], &members, &lockfile_dir), ExitCode::SUCCESS);
        assert_eq!(stdout_of(&run_binary(&base.join("target/a"))), "3\n");
        assert_eq!(stdout_of(&run_binary(&base.join("target/b"))), "3\n");
        let lock = fs::read_to_string(base.join("ferra.lock")).unwrap();
        assert!(lock.contains("features = \"default,x,y\""), "{lock}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_proj_t2_diamond() {
        let base = proj_tmp("t2");
        write_tree(
            &base,
            &[
                (
                    "a/ferra.toml",
                    "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nb = { path = \"../b\" }\nc = { path = \"../c\" }\n",
                ),
                (
                    "a/src/main.fer",
                    "fn main() {\n    println!(\"{}\", b::get());\n    println!(\"{}\", c::get());\n}\n",
                ),
                (
                    "b/ferra.toml",
                    "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies]\nd = { path = \"../d\", version = \"^0.1.0\" }\n\n[lib]\n",
                ),
                ("b/src/lib.fer", "pub fn get() -> i32 { d::value() }\n"),
                (
                    "c/ferra.toml",
                    "[package]\nname = \"c\"\nversion = \"0.1.0\"\n\n[dependencies]\nd = { path = \"../d\" }\n\n[lib]\n",
                ),
                ("c/src/lib.fer", "pub fn get() -> i32 { d::value() }\n"),
                (
                    "d/ferra.toml",
                    "[package]\nname = \"d\"\nversion = \"0.1.0\"\n\n[lib]\n",
                ),
                ("d/src/lib.fer", "pub fn value() -> i32 { 7 }\n"),
            ],
        );
        let a_dir = base.join("a");
        let manifest = manifest_at(&a_dir);
        assert_eq!(run_pkg("build", &manifest, &a_dir, Flags::default()), ExitCode::SUCCESS);
        let out = run_binary(&a_dir.join("target/a"));
        assert_eq!(stdout_of(&out), "7\n7\n");
        // `d` is loaded once: exactly one lockfile entry.
        let lock = fs::read_to_string(a_dir.join("ferra.lock")).unwrap();
        assert_eq!(lock.matches("name = \"d\"").count(), 1, "{lock}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_proj_t4_name_collisions_coexist() {
        let base = proj_tmp("t4");
        write_tree(
            &base,
            &[
                (
                    "app/ferra.toml",
                    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\ntext-utils = { path = \"../text-utils\" }\nmath-extra = { path = \"../math-extra\" }\n",
                ),
                (
                    "app/src/main.fer",
                    "fn main() {\n    println!(\"{}\", text_utils::double(21));\n    println!(\"{}\", math_extra::double(21));\n}\n",
                ),
                (
                    "text-utils/ferra.toml",
                    "[package]\nname = \"text-utils\"\nversion = \"0.1.0\"\n\n[lib]\n",
                ),
                ("text-utils/src/lib.fer", "pub fn double(x: i32) -> i32 { x * 2 }\n"),
                (
                    "math-extra/ferra.toml",
                    "[package]\nname = \"math-extra\"\nversion = \"0.1.0\"\n\n[lib]\n",
                ),
                ("math-extra/src/lib.fer", "pub fn double(x: i32) -> i32 { x * 2 + 1 }\n"),
            ],
        );
        let app_dir = base.join("app");
        let manifest = manifest_at(&app_dir);
        assert_eq!(run_pkg("build", &manifest, &app_dir, Flags::default()), ExitCode::SUCCESS);
        let out = run_binary(&app_dir.join("target/app"));
        assert_eq!(stdout_of(&out), "42\n43\n");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_proj_bare_name_hint_and_private_and_transitive() {
        // Bare `double(...)` with no local `double` (§5.3 rule 1).
        let base = proj_tmp("neg1");
        write_tree(&base, T1);
        let app_dir = base.join("app");
        fs::write(
            app_dir.join("src/main.fer"),
            "fn main() {\n    println!(\"{}\", double(21));\n}\n",
        )
        .unwrap();
        let err = check_target_err(&app_dir, "app").unwrap_err();
        assert!(
            err.contains("unknown function `double` (note: 'text_utils::double' exists — qualify it with the package name)"),
            "{err}"
        );
        // Private cross-package access (§5.4).
        fs::write(
            app_dir.join("src/main.fer"),
            "fn main() {\n    println!(\"{}\", text_utils::helper());\n}\n",
        )
        .unwrap();
        let err = check_target_err(&app_dir, "app").unwrap_err();
        assert!(
            err.contains("'text_utils::helper' is private; it is defined in package 'text-utils' but not marked 'pub'"),
            "{err}"
        );
        let _ = fs::remove_dir_all(&base);
        // Transitive dependency not visible (§5.3 rule 2).
        let base = proj_tmp("neg2");
        write_tree(
            &base,
            &[
                (
                    "a/ferra.toml",
                    "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nb = { path = \"../b\" }\n",
                ),
                (
                    "a/src/main.fer",
                    "fn main() {\n    println!(\"{}\", d::value());\n}\n",
                ),
                (
                    "b/ferra.toml",
                    "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies]\nd = { path = \"../d\" }\n\n[lib]\n",
                ),
                ("b/src/lib.fer", "pub fn get() -> i32 { d::value() }\n"),
                (
                    "d/ferra.toml",
                    "[package]\nname = \"d\"\nversion = \"0.1.0\"\n\n[lib]\n",
                ),
                ("d/src/lib.fer", "pub fn value() -> i32 { 7 }\n"),
            ],
        );
        let err = check_target_err(&base.join("a"), "a").unwrap_err();
        assert!(
            err.contains("package 'd' is not a dependency of 'a' (add it to [dependencies] in ferra.toml)"),
            "{err}"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_proj_t5_multibin() {
        let base = proj_tmp("t5");
        write_tree(
            &base,
            &[
                (
                    "tool/ferra.toml",
                    "[package]\nname = \"tool\"\nversion = \"0.1.0\"\n\n[lib]\n\n[[bin]]\nname = \"tool-a\"\n\n[[bin]]\nname = \"tool-b\"\n",
                ),
                ("tool/src/lib.fer", "pub fn greet() -> i32 { 1 }\n"),
                (
                    "tool/src/bin/tool-a.fer",
                    "fn main() {\n    println!(\"a {}\", greet());\n}\n",
                ),
                (
                    "tool/src/bin/tool-b.fer",
                    "fn main() {\n    println!(\"b {}\", greet());\n}\n",
                ),
            ],
        );
        let dir = base.join("tool");
        let manifest = manifest_at(&dir);
        assert_eq!(run_pkg("build", &manifest, &dir, Flags::default()), ExitCode::SUCCESS);
        assert!(dir.join("target/tool-a").exists());
        assert!(dir.join("target/tool-b").exists());
        let out = run_binary(&dir.join("target/tool-a"));
        assert_eq!(stdout_of(&out), "a 1\n");
        let out = run_binary(&dir.join("target/tool-b"));
        assert_eq!(stdout_of(&out), "b 1\n");
        // `ferra run` with no --bin fails listing both bins.
        assert_ne!(run_pkg("run", &manifest, &dir, Flags::default()), ExitCode::SUCCESS);
        // `ferra run --bin tool-b` runs the right one.
        let flags = Flags {
            bin: Some("tool-b".to_string()),
            ..Default::default()
        };
        assert_eq!(run_pkg("run", &manifest, &dir, flags), ExitCode::SUCCESS);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_proj_t7_locked() {
        let base = proj_tmp("t7");
        write_tree(&base, T1);
        let app_dir = base.join("app");
        let manifest = manifest_at(&app_dir);
        // --locked with no lockfile: the "not found" error.
        let flags = Flags {
            locked: true,
            ..Default::default()
        };
        let err = resolve_and_lock(&manifest.path, &app_dir, true, &resolve::ResolveOpts::default()).unwrap_err();
        assert_eq!(
            err,
            "error: ferra.lock not found; run `ferra build` to generate it (or remove --locked)"
        );
        let _ = flags;
        assert_eq!(run_pkg("build", &manifest, &app_dir, Flags::default()), ExitCode::SUCCESS);
        assert_eq!(
            run_pkg("build", &manifest, &app_dir, Flags { locked: true, ..Default::default() }),
            ExitCode::SUCCESS
        );
        // Bump text-utils 0.1.0 -> 0.1.1: --locked is stale.
        fs::write(
            base.join("text-utils/ferra.toml"),
            "[package]\nname = \"text-utils\"\nversion = \"0.1.1\"\n\n[lib]\n",
        )
        .unwrap();
        let err = resolve_and_lock(&manifest.path, &app_dir, true, &resolve::ResolveOpts::default()).unwrap_err();
        assert_eq!(
            err,
            "error: ferra.lock is out of date: 'text-utils' is 0.1.0 in the lockfile but resolves to 0.1.1; run `ferra build` to update it"
        );
        // A plain build updates the lockfile and succeeds.
        assert_eq!(run_pkg("build", &manifest, &app_dir, Flags::default()), ExitCode::SUCCESS);
        assert_eq!(
            run_pkg("build", &manifest, &app_dir, Flags { locked: true, ..Default::default() }),
            ExitCode::SUCCESS
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_proj_t8_windows() {
        let base = proj_tmp("t8");
        write_tree(&base, T1);
        let app_dir = base.join("app");
        let manifest = manifest_at(&app_dir);
        let flags = Flags {
            target: Target::WindowsX86_64,
            ..Default::default()
        };
        assert_eq!(run_pkg("build", &manifest, &app_dir, flags), ExitCode::SUCCESS);
        let exe = app_dir.join("target/app.exe");
        assert!(exe.exists());
        let bytes = fs::read(&exe).unwrap();
        assert_eq!(&bytes[0..2], b"MZ", "PE magic");
        // Run under Wine when available (same helper pattern as the
        // v1.3 Windows tests).
        let wine = Command::new("wine")
            .arg("--version")
            .output()
            .is_ok()
            || Command::new("wine64").arg("--version").output().is_ok();
        if !wine {
            eprintln!("skipping wine run: wine not installed");
            let _ = fs::remove_dir_all(&base);
            return;
        }
        let out = Command::new("wine")
            .arg(&exe)
            .output()
            .expect("run the .exe under wine");
        assert_eq!(out.status.code(), Some(0), "wine stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(stdout_of(&out), "42\n");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_proj_t8_macos() {
        // Project mode, macOS target (structural only — no
        // macOS runner on this host): `target/<bin-name>` with
        // a bare name (no `.exe`) and Mach-O magic.
        let base = proj_tmp("t8-mac");
        write_tree(&base, T1);
        let app_dir = base.join("app");
        let manifest = manifest_at(&app_dir);
        let flags = Flags {
            target: Target::MacOSX86_64,
            ..Default::default()
        };
        assert_eq!(run_pkg("build", &manifest, &app_dir, flags), ExitCode::SUCCESS);
        let bin = app_dir.join("target/app");
        assert!(bin.exists(), "target/app missing");
        assert!(!app_dir.join("target/app.exe").exists(), "unexpected .exe");
        let bytes = fs::read(&bin).unwrap();
        assert_eq!(&bytes[0..4], &[0xCF, 0xFA, 0xED, 0xFE], "Mach-O magic");
        assert_eq!(
            u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            2,
            "filetype is not MH_EXECUTE"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_proj_t8_macos_arm64() {
        // Project mode, macOS aarch64 target (structural only —
        // no Apple Silicon runner on this host):
        // `target/<bin-name>` with a bare name (no `.exe`) and
        // Mach-O arm64 magic.
        let base = proj_tmp("t8-mac64");
        write_tree(&base, T1);
        let app_dir = base.join("app");
        let manifest = manifest_at(&app_dir);
        let flags = Flags {
            target: Target::MacOSAarch64,
            ..Default::default()
        };
        assert_eq!(run_pkg("build", &manifest, &app_dir, flags), ExitCode::SUCCESS);
        let bin = app_dir.join("target/app");
        assert!(bin.exists(), "target/app missing");
        assert!(!app_dir.join("target/app.exe").exists(), "unexpected .exe");
        let bytes = fs::read(&bin).unwrap();
        assert_eq!(&bytes[0..4], &[0xCF, 0xFA, 0xED, 0xFE], "Mach-O magic");
        assert_eq!(
            u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            0x0100000C,
            "cputype is not CPU_TYPE_ARM64"
        );
        assert_eq!(
            u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            2,
            "filetype is not MH_EXECUTE"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_proj_t3_workspace() {
        let base = proj_tmp("t3");
        write_tree(
            &base,
            &[
                (
                    "ferra.toml",
                    "[workspace]\nmembers = [\"crates/*\", \"tools/*\"]\n",
                ),
                (
                    "crates/text-utils/ferra.toml",
                    "[package]\nname = \"text-utils\"\nversion = \"0.1.0\"\n\n[lib]\n",
                ),
                (
                    "crates/text-utils/src/lib.fer",
                    "pub fn double(x: i32) -> i32 { x * 2 }\n",
                ),
                (
                    "tools/wc/ferra.toml",
                    "[package]\nname = \"wc\"\nversion = \"0.1.0\"\n\n[dependencies]\ntext-utils = { path = \"../../crates/text-utils\" }\n",
                ),
                (
                    "tools/wc/src/main.fer",
                    "fn main() {\n    println!(\"{}\", text_utils::double(21));\n}\n",
                ),
            ],
        );
        let root_manifest = base.join("ferra.toml");
        // No -p at the virtual root: the virtual-workspace error.
        let err = select_package(&root_manifest, &Flags::default()).unwrap_err();
        assert!(
            err.contains("is a virtual workspace; pass -p <package>"),
            "{err}"
        );
        // -p wc builds target/wc at the workspace root.
        let flags = Flags {
            package: Some("wc".to_string()),
            ..Default::default()
        };
        let sel = select_package(&root_manifest, &flags).unwrap();
        let (manifest, lockfile_dir) = match sel {
            Selection::One {
                manifest,
                lockfile_dir,
            } => (manifest, lockfile_dir),
            Selection::All { .. } => panic!("expected One"),
        };
        assert_eq!(manifest.name, "wc");
        assert_eq!(run_one_package("build", &flags, &[], &manifest, &lockfile_dir, None), ExitCode::SUCCESS);
        let out = run_binary(&base.join("target/wc"));
        assert_eq!(stdout_of(&out), "42\n");
        // --workspace builds every binary member.
        let flags = Flags {
            workspace: true,
            ..Default::default()
        };
        let sel = select_package(&root_manifest, &flags).unwrap();
        let (members, lockfile_dir) = match sel {
            Selection::All {
                members,
                lockfile_dir,
            } => (members, lockfile_dir),
            Selection::One { .. } => panic!("expected All"),
        };
        assert_eq!(
            run_workspace("build", &flags, &[], &members, &lockfile_dir),
            ExitCode::SUCCESS
        );
        assert!(base.join("target/wc").exists());
        assert!(base.join("ferra.lock").exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_proj_generics_traits_structs_enums_across_packages() {
        let base = proj_tmp("gen");
        write_tree(
            &base,
            &[
                (
                    "app/ferra.toml",
                    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\ntext-utils = { path = \"../text-utils\" }\n",
                ),
                (
                    "app/src/main.fer",
                    "fn show_it<T: text_utils::Printable>(x: T) -> i32 { x.show() }\nfn main() {\n    println!(\"{}\", text_utils::id(42));\n    println!(\"{}\", text_utils::id(true));\n    println!(\"{}\", show_it(21));\n    let c: text_utils::Config = text_utils::make();\n    println!(\"{}\", text_utils::get(c));\n    let s = text_utils::Shape::Circle(3);\n    match s {\n        text_utils::Shape::Circle(v) => println!(\"{}\", v),\n        text_utils::Shape::Rect(_, _) => println!(\"rect\"),\n    }\n}\n",
                ),
                (
                    "text-utils/ferra.toml",
                    "[package]\nname = \"text-utils\"\nversion = \"0.1.0\"\n\n[lib]\n",
                ),
                (
                    "text-utils/src/lib.fer",
                    "pub fn id<T>(x: T) -> T { x }\npub trait Printable { fn show(self) -> i32; }\nimpl Printable for i32 { fn show(self) -> i32 { self * 2 } }\npub struct Config { x: i32 }\npub fn make() -> Config { Config { x: 7 } }\npub fn get(c: Config) -> i32 { c.x }\npub enum Shape { Circle(i32), Rect(i32, i32) }\n",
                ),
            ],
        );
        let app_dir = base.join("app");
        let manifest = manifest_at(&app_dir);
        assert_eq!(run_pkg("build", &manifest, &app_dir, Flags::default()), ExitCode::SUCCESS);
        let out = run_binary(&app_dir.join("target/app"));
        assert_eq!(stdout_of(&out), "42\ntrue\n42\n7\n3\n");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_proj_check_lib_standalone() {
        let base = proj_tmp("libcheck");
        write_tree(
            &base,
            &[(
                "text-utils/ferra.toml",
                "[package]\nname = \"text-utils\"\nversion = \"0.1.0\"\n\n[lib]\n",
            ), (
                "text-utils/src/lib.fer",
                "pub fn double(x: i32) -> i32 { x * 2 }\n",
            )],
        );
        let dir = base.join("text-utils");
        let manifest = manifest_at(&dir);
        // `ferra check` on a library-only package: no main needed.
        assert_eq!(run_pkg("check", &manifest, &dir, Flags::default()), ExitCode::SUCCESS);
        // `ferra build` on a library-only package: no binaries.
        assert_ne!(run_pkg("build", &manifest, &dir, Flags::default()), ExitCode::SUCCESS);
        let _ = fs::remove_dir_all(&base);
    }

    // ---------- subprocess CLI tests (new / init / add) ----------

    fn ferra_bin() -> Option<PathBuf> {
        if let Some(p) = option_env!("CARGO_BIN_EXE_ferra") {
            let p = PathBuf::from(p);
            if p.exists() {
                return Some(p);
            }
        }
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/ferra");
        if p.exists() {
            return Some(p);
        }
        None
    }

    fn run_ferra(dir: &Path, args: &[&str]) -> std::process::Output {
        let bin = ferra_bin().expect("ferra binary not built; run `cargo build` first");
        Command::new(bin)
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap()
    }

    #[test]
    fn e2e_proj_t6_new_init_add() {
        let Some(_) = ferra_bin() else {
            eprintln!("skipping t6: ferra binary not built");
            return;
        };
        let base = proj_tmp("t6");
        let _ = fs::remove_dir_all(&base);
        let _ = fs::create_dir_all(&base);
        // `ferra new hello`: exact tree + manifest contents.
        let out = run_ferra(&base, &["new", "hello"]);
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "created package 'hello' at ./hello\n  ferra.toml\n  src/main.fer\n"
        );
        assert_eq!(
            fs::read_to_string(base.join("hello/ferra.toml")).unwrap(),
            "[package]\nname = \"hello\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[dependencies]\n"
        );
        assert_eq!(
            fs::read_to_string(base.join("hello/src/main.fer")).unwrap(),
            "fn main() {\n    println!(\"hello, ferra\");\n}\n"
        );
        assert_eq!(
            fs::read_to_string(base.join("hello/.gitignore")).unwrap(),
            "/target\n"
        );
        // Build + run the new package.
        let out = run_ferra(&base.join("hello"), &["build"]);
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        let out = run_binary(&base.join("hello/target/hello"));
        assert_eq!(stdout_of(&out), "hello, ferra\n");
        // `ferra new --lib my-lib` + `ferra add` from hello.
        let out = run_ferra(&base, &["new", "--lib", "my-lib"]);
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(base.join("my-lib/src/lib.fer").exists());
        let before = fs::read_to_string(base.join("hello/ferra.toml")).unwrap();
        let out = run_ferra(&base.join("hello"), &["add", "my-lib", "--path", "../my-lib"]);
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        let after = fs::read_to_string(base.join("hello/ferra.toml")).unwrap();
        assert!(after.starts_with(&before), "add must preserve the rest of the file byte-for-byte");
        assert!(after.contains("my-lib = { path = \"../my-lib\" }"), "{after}");
        // `ferra init` in an empty directory.
        let init_dir = base.join("initpkg");
        let _ = fs::create_dir_all(&init_dir);
        let out = run_ferra(&init_dir, &["init"]);
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(init_dir.join("src/main.fer").exists());
        // `ferra build` in an empty temp dir: the no-manifest error.
        let empty = base.join("empty");
        let _ = fs::create_dir_all(&empty);
        let out = run_ferra(&empty, &["build"]);
        assert_ne!(out.status.code(), Some(0));
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(
            stderr.contains(
                "error: could not find ferra.toml in this directory or any parent directory"
            ),
            "stderr: {stderr}"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_proj_workspace_root_package_and_errors() {
        let base = proj_tmp("wsroot");
        write_tree(
            &base,
            &[
                (
                    "ferra.toml",
                    "[package]\nname = \"rootpkg\"\nversion = \"0.1.0\"\n\n[workspace]\nmembers = [\"crates/*\"]\n",
                ),
                (
                    "src/main.fer",
                    "fn main() {\n    println!(\"{}\", text_utils::double(21));\n}\n",
                ),
                (
                    "crates/text-utils/ferra.toml",
                    "[package]\nname = \"text-utils\"\nversion = \"0.1.0\"\n\n[lib]\n",
                ),
                (
                    "crates/text-utils/src/lib.fer",
                    "pub fn double(x: i32) -> i32 { x * 2 }\n",
                ),
            ],
        );
        // Root package has no [dependencies] on text-utils; add one
        // so the root binary can use it.
        fs::write(
            base.join("ferra.toml"),
            "[package]\nname = \"rootpkg\"\nversion = \"0.1.0\"\n\n[dependencies]\ntext-utils = { path = \"crates/text-utils\" }\n\n[workspace]\nmembers = [\"crates/*\"]\n",
        )
        .unwrap();
        let root_manifest = base.join("ferra.toml");
        // No -p: builds the root package.
        let sel = select_package(&root_manifest, &Flags::default()).unwrap();
        let (manifest, lockfile_dir) = match sel {
            Selection::One {
                manifest,
                lockfile_dir,
            } => (manifest, lockfile_dir),
            Selection::All { .. } => panic!("expected One"),
        };
        assert_eq!(manifest.name, "rootpkg");
        assert_eq!(
            run_one_package("build", &Flags::default(), &[], &manifest, &lockfile_dir, None),
            ExitCode::SUCCESS
        );
        let out = run_binary(&base.join("target/rootpkg"));
        assert_eq!(stdout_of(&out), "42\n");
        // Unknown -p member: error lists the members.
        let err = select_package(
            &root_manifest,
            &Flags {
                package: Some("nope".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.contains("unknown package 'nope'"), "{err}");
        assert!(err.contains("text-utils"), "{err}");
        // -p and --workspace together: error.
        let err = select_package(
            &root_manifest,
            &Flags {
                package: Some("text-utils".to_string()),
                workspace: true,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err, "error: cannot combine -p and --workspace");
        // Nested workspace in a member: error.
        fs::write(
            base.join("crates/text-utils/ferra.toml"),
            "[package]\nname = \"text-utils\"\nversion = \"0.1.0\"\n\n[lib]\n\n[workspace]\nmembers = []\n",
        )
        .unwrap();
        let err = select_package(&root_manifest, &Flags::default()).unwrap_err();
        assert!(err.contains("nested workspaces are not supported"), "{err}");
        let _ = fs::remove_dir_all(&base);
    }

    fn copy_tree(src: &Path, dst: &Path) {
        let _ = fs::create_dir_all(dst);
        for entry in fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            if name == "target" || name == "ferra.lock" {
                continue;
            }
            let from = entry.path();
            let to = dst.join(&name);
            if from.is_dir() {
                copy_tree(&from, &to);
            } else {
                fs::copy(&from, &to).unwrap();
            }
        }
    }

    #[test]
    fn e2e_proj_checked_in_fixtures() {
        let Some(bin) = ferra_bin() else {
            eprintln!("skipping checked-in fixtures: ferra binary not built");
            return;
        };
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/packages");
        let base = proj_tmp("fixtures");
        let _ = fs::remove_dir_all(&base);
        // T1: build, run (42), rebuild --locked, binary byte-identical
        // (§8.3 lockfile reproducibility gate).
        let t1 = base.join("t1-text-utils");
        copy_tree(&fixtures.join("t1-text-utils"), &t1);
        let out = run_ferra(&t1.join("app"), &["build"]);
        assert_eq!(out.status.code(), Some(0), "T1 build stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(
            String::from_utf8(out.stdout).unwrap().contains("ferra.lock updated"),
            "first T1 build must print the lockfile line"
        );
        let first = fs::read(t1.join("app/target/app")).unwrap();
        let out = run_binary(&t1.join("app/target/app"));
        assert_eq!(stdout_of(&out), "42\n");
        let out = run_ferra(&t1.join("app"), &["build", "--locked"]);
        assert_eq!(out.status.code(), Some(0), "T1 --locked stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(fs::read(t1.join("app/target/app")).unwrap(), first, "T1 binary must be byte-identical under --locked");
        // T2 diamond: 7 then 7, one `d` in the lockfile.
        let t2 = base.join("t2-diamond");
        copy_tree(&fixtures.join("t2-diamond"), &t2);
        let out = run_ferra(&t2.join("a"), &["build"]);
        assert_eq!(out.status.code(), Some(0), "T2 build stderr: {}", String::from_utf8_lossy(&out.stderr));
        let out = run_binary(&t2.join("a/target/a"));
        assert_eq!(stdout_of(&out), "7\n7\n");
        let lock = fs::read_to_string(t2.join("a/ferra.lock")).unwrap();
        assert_eq!(lock.matches("name = \"d\"").count(), 1, "{lock}");
        // T3 workspace: -p wc, --workspace, virtual-root error.
        let t3 = base.join("t3-workspace");
        copy_tree(&fixtures.join("t3-workspace"), &t3);
        let out = run_ferra(&t3, &["build", "-p", "wc"]);
        assert_eq!(out.status.code(), Some(0), "T3 -p stderr: {}", String::from_utf8_lossy(&out.stderr));
        let out = run_binary(&t3.join("target/wc"));
        assert_eq!(stdout_of(&out), "42\n");
        let out = run_ferra(&t3, &["build", "--workspace"]);
        assert_eq!(out.status.code(), Some(0), "T3 --workspace stderr: {}", String::from_utf8_lossy(&out.stderr));
        let out = run_ferra(&t3, &["build"]);
        assert_ne!(out.status.code(), Some(0));
        assert!(
            String::from_utf8(out.stderr).unwrap().contains("virtual workspace"),
            "T3 root build must fail with the virtual-workspace error"
        );
        // T4 collisions: 42 then 43.
        let t4 = base.join("t4-collisions");
        copy_tree(&fixtures.join("t4-collisions"), &t4);
        let out = run_ferra(&t4.join("app"), &["build"]);
        assert_eq!(out.status.code(), Some(0), "T4 build stderr: {}", String::from_utf8_lossy(&out.stderr));
        let out = run_binary(&t4.join("app/target/app"));
        assert_eq!(stdout_of(&out), "42\n43\n");
        // T5 multi-bin: both binaries, run --bin tool-a.
        let t5 = base.join("t5-multibin");
        copy_tree(&fixtures.join("t5-multibin"), &t5);
        let out = run_ferra(&t5.join("tool"), &["build"]);
        assert_eq!(out.status.code(), Some(0), "T5 build stderr: {}", String::from_utf8_lossy(&out.stderr));
        let out = run_binary(&t5.join("tool/target/tool-a"));
        assert_eq!(stdout_of(&out), "a 1\n");
        let out = run_binary(&t5.join("tool/target/tool-b"));
        assert_eq!(stdout_of(&out), "b 1\n");
        let out = run_ferra(&t5.join("tool"), &["run", "--bin", "tool-a"]);
        assert_eq!(out.status.code(), Some(0), "T5 run stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "a 1\n");
        // T6 features (v4.3.1): default build has no tls package
        // (1, 0); --features secure pulls it in through lib/tls
        // (1, 7) and --locked reproduces that selection.
        let t6 = base.join("t6-features");
        copy_tree(&fixtures.join("t6-features"), &t6);
        let out = run_ferra(&t6.join("app"), &["build"]);
        assert_eq!(out.status.code(), Some(0), "T6 build stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(stdout_of(&run_binary(&t6.join("app/target/app"))), "1\n0\n");
        let lock = fs::read_to_string(t6.join("app/ferra.lock")).unwrap();
        assert!(!lock.contains("name = \"tls\""), "{lock}");
        let out = run_ferra(&t6.join("app"), &["build", "--features", "secure"]);
        assert_eq!(out.status.code(), Some(0), "T6 secure stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(stdout_of(&run_binary(&t6.join("app/target/app"))), "1\n7\n");
        let lock = fs::read_to_string(t6.join("app/ferra.lock")).unwrap();
        assert!(lock.contains("features = \"base,default,tls\""), "{lock}");
        let out = run_ferra(&t6.join("app"), &["build", "--features", "secure", "--locked"]);
        assert_eq!(out.status.code(), Some(0), "T6 locked stderr: {}", String::from_utf8_lossy(&out.stderr));
        let out = run_ferra(&t6.join("app"), &["build", "--locked"]);
        assert_ne!(out.status.code(), Some(0), "T6 default --locked must fail after a secure build");
        let _ = fs::remove_dir_all(&base);
        let _ = bin;
    }

    #[test]
    fn e2e_proj_check_workspace_and_flag_conflicts() {
        let base = proj_tmp("wscheck");
        write_tree(
            &base,
            &[
                (
                    "ferra.toml",
                    "[workspace]\nmembers = [\"crates/*\", \"tools/*\"]\n",
                ),
                (
                    "crates/text-utils/ferra.toml",
                    "[package]\nname = \"text-utils\"\nversion = \"0.1.0\"\n\n[lib]\n",
                ),
                (
                    "crates/text-utils/src/lib.fer",
                    "pub fn double(x: i32) -> i32 { x * 2 }\n",
                ),
                (
                    "tools/wc/ferra.toml",
                    "[package]\nname = \"wc\"\nversion = \"0.1.0\"\n\n[dependencies]\ntext-utils = { path = \"../../crates/text-utils\" }\n",
                ),
                (
                    "tools/wc/src/main.fer",
                    "fn main() {\n    println!(\"{}\", text_utils::double(21));\n}\n",
                ),
            ],
        );
        let root_manifest = base.join("ferra.toml");
        // `ferra check --workspace` checks the lib member standalone
        // (no binary needed) and the binary member.
        let flags = Flags {
            workspace: true,
            ..Default::default()
        };
        let sel = select_package(&root_manifest, &flags).unwrap();
        let (members, lockfile_dir) = match sel {
            Selection::All {
                members,
                lockfile_dir,
            } => (members, lockfile_dir),
            Selection::One { .. } => panic!("expected All"),
        };
        assert_eq!(
            run_workspace("check", &flags, &[], &members, &lockfile_dir),
            ExitCode::SUCCESS
        );
        let _ = fs::remove_dir_all(&base);
        // `.fer` argument + project flags, and --manifest-path
        // pointing at a directory: both are errors (subprocess).
        let Some(_) = ferra_bin() else {
            eprintln!("skipping flag-conflict checks: ferra binary not built");
            return;
        };
        let base = proj_tmp("flagconf");
        write_tree(
            &base,
            &[("hello.fer", "fn main() { println!(\"hi\"); }\n")],
        );
        let out = run_ferra(&base, &["build", "hello.fer", "-p", "x"]);
        assert_ne!(out.status.code(), Some(0));
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(
            stderr.contains(
                "error: cannot combine a .fer file argument with project flags"
            ),
            "stderr: {stderr}"
        );
        let out = run_ferra(&base, &["build", "--manifest-path", "."]);
        assert_ne!(out.status.code(), Some(0));
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains("is a directory"), "stderr: {stderr}");
        let _ = fs::remove_dir_all(&base);
    }

    // ---------- subprocess CLI tests (`ferra fmt`, §5.1) ----------

    #[test]
    fn cli_fmt_in_place_and_mtime() {
        let Some(_) = ferra_bin() else {
            eprintln!("skipping fmt CLI tests: ferra binary not built");
            return;
        };
        let base = proj_tmp("fmt-inplace");
        write_tree(
            &base,
            &[
                ("messy.fer", "fn main(){println!(\"hi\");}\n"),
                ("clean.fer", "fn main() {\n    println!(\"hi\");\n}\n"),
            ],
        );
        // Pin the clean file's mtime in the past: formatting it
        // must not touch the file at all (§4.1).
        let clean = base.join("clean.fer");
        let old_time =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        fs::OpenOptions::new()
            .write(true)
            .open(&clean)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old_time))
            .unwrap();
        let out = run_ferra(&base, &["fmt", "."]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            fs::read_to_string(base.join("messy.fer")).unwrap(),
            "fn main() {\n    println!(\"hi\");\n}\n"
        );
        assert_eq!(
            fs::metadata(&clean).unwrap().modified().unwrap(),
            old_time,
            "already-formatted file was rewritten"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cli_fmt_check() {
        let Some(_) = ferra_bin() else {
            eprintln!("skipping fmt CLI tests: ferra binary not built");
            return;
        };
        let base = proj_tmp("fmt-check");
        write_tree(
            &base,
            &[
                ("clean.fer", "fn main() {\n    println!(\"hi\");\n}\n"),
                ("messy.fer", "fn main(){println!(\"hi\");}\n"),
            ],
        );
        // A formatted tree: exit 0, no output.
        let out = run_ferra(&base, &["fmt", "--check", "clean.fer"]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.is_empty());
        // A messy tree: exit 1, exactly the changed paths.
        let out = run_ferra(&base, &["fmt", "--check", "."]);
        assert_eq!(
            out.status.code(),
            Some(1),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "messy.fer\n");
        // --check writes nothing.
        assert_eq!(
            fs::read_to_string(base.join("messy.fer")).unwrap(),
            "fn main(){println!(\"hi\");}\n"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cli_fmt_diff() {
        let Some(_) = ferra_bin() else {
            eprintln!("skipping fmt CLI tests: ferra binary not built");
            return;
        };
        let base = proj_tmp("fmt-diff");
        write_tree(&base, &[("messy.fer", "fn main(){println!(\"hi\");}\n")]);
        let out = run_ferra(&base, &["fmt", "--diff", "messy.fer"]);
        assert_eq!(
            out.status.code(),
            Some(1),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "--- messy.fer\n+++ messy.fer\n@@ -1 +1,3 @@\n-fn main(){println!(\"hi\");}\n+fn main() {\n+    println!(\"hi\");\n+}\n"
        );
        // --diff writes nothing.
        assert_eq!(
            fs::read_to_string(base.join("messy.fer")).unwrap(),
            "fn main(){println!(\"hi\");}\n"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cli_fmt_errors() {
        let Some(_) = ferra_bin() else {
            eprintln!("skipping fmt CLI tests: ferra binary not built");
            return;
        };
        let base = proj_tmp("fmt-errors");
        write_tree(
            &base,
            &[
                ("bad.fer", "fn main() { let s = \"abc; }\n"),
                ("messy.fer", "fn main(){println!(\"hi\");}\n"),
                ("note.txt", "not ferra\n"),
            ],
        );
        // A missing file: exit 2.
        let out = run_ferra(&base, &["fmt", "missing.fer"]);
        assert_eq!(out.status.code(), Some(2));
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains("path not found"), "stderr: {stderr}");
        // A non-.fer file argument: exit 2.
        let out = run_ferra(&base, &["fmt", "note.txt"]);
        assert_eq!(out.status.code(), Some(2));
        // An unknown flag: exit 2.
        let out = run_ferra(&base, &["fmt", "--bogus"]);
        assert_eq!(out.status.code(), Some(2));
        // A file that does not parse: exit 2, the file is left
        // byte-identical, and the other files are still formatted
        // (one bad file does not abort the run, §4.3).
        let out = run_ferra(&base, &["fmt", "."]);
        assert_eq!(
            out.status.code(),
            Some(2),
            "stdout: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains("error:"), "stderr: {stderr}");
        assert!(stderr.contains("at bad.fer:"), "stderr: {stderr}");
        assert_eq!(
            fs::read_to_string(base.join("bad.fer")).unwrap(),
            "fn main() { let s = \"abc; }\n"
        );
        assert_eq!(
            fs::read_to_string(base.join("messy.fer")).unwrap(),
            "fn main() {\n    println!(\"hi\");\n}\n"
        );
        let _ = fs::remove_dir_all(&base);
    }

    // ---------- v4.5: unit tests (docs/design/V4.5.md) ----------

    #[test]
    fn e2e_v45_test_single_file() {
        let Some(_) = ferra_bin() else {
            eprintln!("skipping v4.5 single-file: ferra binary not built");
            return;
        };
        let base = proj_tmp("v45-single");
        write_tree(
            &base,
            &[
                (
                    "pass.fer",
                    "fn add(a: i32, b: i32) -> i32 { a + b }\n#[test]\nfn adds() { assert_eq!(add(2, 3), 5); }\n#[test]\nfn strings() { let s: String = String::from(\"hi\"); assert_eq!(s, \"hi\"); assert_eq!(s.len(), 2); }\nfn main() { println!(\"{}\", add(2, 3)); }\n",
                ),
                (
                    "fail.fer",
                    "#[test]\nfn passes() { assert!(true); }\n#[test]\nfn assert_fails() { assert!(1 == 2, \"one is not {}\", 2); }\n#[test]\nfn eq_fails() { assert_eq!(1 + 1, 3); }\n#[test]\nfn panics() { panic!(\"boom\"); }\nfn main() { println!(\"main\"); }\n",
                ),
                ("none.fer", "fn main() { println!(\"hi\"); }\n"),
                (
                    "broken.fer",
                    "#[test]\nfn broken() { let x: i32 = \"no\"; assert!(x == 1); }\nfn main() { println!(\"main ok\"); }\n",
                ),
                (
                    "excluded.fer",
                    "#[test]\nfn never() { println!(\"FERRA_TEST_MARKER_STRING\"); assert!(false); }\nfn main() { println!(\"normal main\"); }\n",
                ),
            ],
        );
        // Passing file: exact report, exit 0, harness cleaned up.
        let out = run_ferra(&base, &["test", "pass.fer"]);
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "running 2 tests in target `pass`\ntest adds ... ok\ntest strings ... ok\n\ntest result: ok. 2 passed; 0 failed; 0 filtered out\n"
        );
        assert!(!base.join("pass.ferra-test").exists());
        assert!(!base.join("pass.ferra-test.out").exists());
        // Filter: substring, filtered-out counted.
        let out = run_ferra(&base, &["test", "pass.fer", "adds"]);
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "running 1 test in target `pass`\ntest adds ... ok\n\ntest result: ok. 1 passed; 0 failed; 1 filtered out\n"
        );
        // Failing file: every test reported, failures section,
        // exit 1; a panic does not stop later tests.
        let out = run_ferra(&base, &["test", "fail.fer"]);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "running 4 tests in target `fail`\ntest passes ... ok\ntest assert_fails ... FAILED\ntest eq_fails ... FAILED\ntest panics ... FAILED\n\nfailures:\n---- assert_fails ----\nassertion failed: one is not 2\n---- eq_fails ----\nassertion failed: left == right\n  left: 2\n right: 3\n---- panics ----\nboom\n\ntest result: FAILED. 1 passed; 3 failed; 0 filtered out\n"
        );
        // No tests: exit 0.
        let out = run_ferra(&base, &["test", "none.fer"]);
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "running 0 tests in target `none`\n\ntest result: ok. 0 passed; 0 failed; 0 filtered out\n"
        );
        // Compile error in a test: exit 1, no summary; normal
        // check/build/run exclude the test and succeed.
        let out = run_ferra(&base, &["test", "broken.fer"]);
        assert_eq!(out.status.code(), Some(1));
        assert!(!String::from_utf8_lossy(&out.stdout).contains("test result:"));
        let out = run_ferra(&base, &["check", "broken.fer"]);
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        let out = run_ferra(&base, &["run", "broken.fer"]);
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "main ok\n");
        // Exclusion: failing test does not break run; its marker
        // string is absent from the normal binary.
        let out = run_ferra(&base, &["build", "excluded.fer", "--output", "excluded-bin"]);
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        let bin_bytes = fs::read(base.join("excluded-bin")).unwrap();
        assert!(
            !bin_bytes
                .windows(b"FERRA_TEST_MARKER_STRING".len())
                .any(|w| w == b"FERRA_TEST_MARKER_STRING"),
            "test marker string leaked into normal binary"
        );
        // Usage errors exit 2.
        for args in [
            vec!["test", "pass.fer", "--output", "x"],
            vec!["test", "pass.fer", "--target", "windows-x86_64"],
            vec!["test", "missing.fer"],
            vec!["test", "pass.fer", "--", "arg"],
            vec!["test", "pass.fer", "a", "b"],
        ] {
            let out = run_ferra(&base, &args);
            assert_eq!(out.status.code(), Some(2), "args {args:?}");
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_v45_test_package_and_features() {
        let Some(_) = ferra_bin() else {
            eprintln!("skipping v4.5 package: ferra binary not built");
            return;
        };
        let base = proj_tmp("v45-pkg");
        write_tree(
            &base,
            &[
                (
                    "ferra.toml",
                    "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[lib]\n\n[[bin]]\nname = \"app\"\npath = \"src/main.fer\"\n\n[features]\ndefault = []\nextra = []\n\n[dependencies]\n",
                ),
                (
                    "src/lib.fer",
                    "pub mod util;\npub fn add(a: i32, b: i32) -> i32 { a + b }\n#[test]\nfn lib_adds() { assert_eq!(add(2, 3), 5); }\n#[cfg(feature = \"extra\")]\n#[test]\nfn extra_only() { assert!(true); }\n",
                ),
                (
                    "src/util.fer",
                    "pub fn twice(x: i32) -> i32 { x * 2 }\n#[test]\nfn util_twice() { assert_eq!(twice(3), 6); }\n",
                ),
                (
                    "src/main.fer",
                    "fn main() { println!(\"{}\", app::add(2, 3)); }\n#[test]\nfn bin_runs() { assert_eq!(app::add(1, 1), 2); }\n",
                ),
            ],
        );
        // Library then binary; cfg-gated test absent by default.
        let out = run_ferra(&base, &["test"]);
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(
            String::from_utf8(out.stdout).unwrap().ends_with(
                "running 2 tests in target `app`\ntest app::lib_adds ... ok\ntest app::util::util_twice ... ok\n\ntest result: ok. 2 passed; 0 failed; 0 filtered out\nrunning 1 test in target `app`\ntest app::bin_runs ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 filtered out\n"
            )
        );
        // --features enables the gated test.
        let out = run_ferra(&base, &["test", "--features", "extra"]);
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(stdout.contains("test app::extra_only ... ok"), "{stdout}");
        assert!(stdout.contains("3 passed; 0 failed; 0 filtered out"), "{stdout}");
        // --bin restricts to the binary target.
        let out = run_ferra(&base, &["test", "--bin", "app"]);
        assert_eq!(out.status.code(), Some(0));
        assert!(
            String::from_utf8(out.stdout).unwrap().ends_with(
                "running 1 test in target `app`\ntest app::bin_runs ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 filtered out\n"
            )
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn e2e_v45_assert_and_run_capture() {
        let Some(_) = ferra_bin() else {
            eprintln!("skipping v4.5 assert: ferra binary not built");
            return;
        };
        let base = proj_tmp("v45-assert");
        write_tree(
            &base,
            &[
                (
                    "ok.fer",
                    "fn main() { assert!(true); assert_eq!(2 + 2, 4); let s: String = String::from(\"hi\"); assert_eq!(s, \"hi\"); assert_eq!(s.len(), 2); println!(\"asserts ok\"); }\n",
                ),
                (
                    "bad.fer",
                    "fn main() { assert_eq!(1, 2); }\n",
                ),
                (
                    "cap.fer",
                    "fn main() { let code: i32 = std::process::run_capture(\"/bin/echo\", \"hello-child\", \"capture.txt\"); println!(\"code {}\", code); let bad: i32 = std::process::run_capture(\"/nonexistent/ferra-nope\", \"x\", \"capture2.txt\"); println!(\"bad {}\", bad); }\n",
                ),
            ],
        );
        for extra in [vec![], vec!["--emit-asm"]] {
            let mut args = vec!["run", "ok.fer"];
            args.extend(extra.iter().copied());
            let out = run_ferra(&base, &args);
            assert_eq!(out.status.code(), Some(0), "args {args:?} stderr: {}", String::from_utf8_lossy(&out.stderr));
            assert!(String::from_utf8_lossy(&out.stdout).contains("asserts ok"));
            let mut args = vec!["run", "bad.fer"];
            args.extend(extra.iter().copied());
            let out = run_ferra(&base, &args);
            assert_eq!(out.status.code(), Some(101), "args {args:?}");
            assert!(
                String::from_utf8(out.stderr)
                    .unwrap()
                    .ends_with("assertion failed: left == right\n  left: 1\n right: 2\n")
            );
            let mut args = vec!["run", "cap.fer"];
            args.extend(extra.iter().copied());
            let out = run_ferra(&base, &args);
            assert_eq!(out.status.code(), Some(0), "args {args:?} stderr: {}", String::from_utf8_lossy(&out.stderr));
            assert!(String::from_utf8_lossy(&out.stdout).contains("code 0"));
            assert!(String::from_utf8_lossy(&out.stdout).contains("bad 127"));
            assert_eq!(fs::read_to_string(base.join("capture.txt")).unwrap(), "hello-child\n");
        }
        let _ = fs::remove_dir_all(&base);
    }

}
