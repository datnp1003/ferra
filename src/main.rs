// Ferra compiler — Phase 8 (v1.0): lexer + parser + type checker + IR +
// borrow checker + x86-64 codegen v0.2 (direct machine code + ELF,
// no `as`/`ld`). The v0.1 assembly emitter is kept behind
// `--emit-asm`. See SPEC.md and PLAN.md in the repo root.

mod analysis;
mod ast;
mod borrowck;
mod codegen;
mod elf;
mod expand;
mod fmt;
mod ir;
mod json;
mod lexer;
mod lockfile;
mod lsp;
mod manifest;
mod modules;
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
    println!("        Add a path dependency to this package's ferra.toml");
    println!("        (a targeted textual insertion: comments and");
    println!("        formatting survive). Verifies the target exists");
    println!("        and is a package before editing.");
    println!("    ferra build [--manifest-path <path>] [-p <pkg>] [--locked]");
    println!("            [--target <triple>] [--emit-asm] [--dump-ir]");
    println!("        Build the project found by walking up from the");
    println!("        current directory (or --manifest-path). Binaries");
    println!("        go to target/<bin-name> (target/<bin-name>.exe");
    println!("        for windows-x86_64). With no -p, builds the root");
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
    println!("blocks (raw pointers are still unsupported, even inside");
    println!("`unsafe`), `impl` methods on i32/bool/String/Vec<T>/Box<T>");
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
    println!("NOT supported yet: raw pointers, `dyn` trait objects,");
    println!("`impl Trait` types, associated types/consts, default method");
    println!("bodies, generic trait methods, `Vec<Vec<_>>`, `&mut` slices,");
    println!("regex — these fail with a clear \"not supported\" error");
    println!("instead of miscompiling. See V1.1.md for the full list.");
    println!("Method names must be unique across all `impl` blocks, and a");
    println!("generic function body may only use operations valid for every");
    println!("type parameter (return it, pass it on); arithmetic on a type");
    println!("parameter is a type error at the definition.");
}

/// Run the expansion pass, type checker and borrow checker on a
/// merged program. On failure returns a located error message,
/// never a panic. `label` is the file the errors are attributed to.
fn check_program(prog: &ast::Program, label: &str) -> Result<ast::Program, String> {
    // Phase 8: desugar `impl` blocks / drop `trait` declarations
    // (idempotent, so the later passes re-running it is a no-op).
    let prog = expand::expand_program(prog).map_err(|e| {
        format!("error: {} at {}:{}:{}", e.message, label, e.line, e.col)
    })?;
    let info = typecheck::check_with_info(&prog).map_err(|e| {
        format!("error: {} at {}:{}:{}", e.message, label, e.line, e.col)
    })?;
    borrowck::check(&prog, &info).map_err(|e| {
        format!("error: {} at {}:{}:{}", e.message, label, e.line, e.col)
    })?;
    Ok(prog)
}

/// Read a .fer file, resolve its `mod` items, and run the lexer,
/// parser, type checker and borrow checker on the merged program.
/// On failure returns a located error message, never a panic.
fn parse_and_check(file: &str) -> Result<ast::Program, String> {
    let prog = modules::load_program(Path::new(file))?;
    check_program(&prog, file)
}

/// Compile target: the object format + OS runtime the direct
/// emitter produces. The language, type checker, borrow checker
/// and IR are identical on every target (see WINDOWS-MACOS.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Target {
    #[default]
    LinuxX86_64,
    WindowsX86_64,
}

impl Target {
    fn parse(s: &str) -> Result<Target, String> {
        match s {
            "linux-x86_64" => Ok(Target::LinuxX86_64),
            "windows-x86_64" => Ok(Target::WindowsX86_64),
            other => Err(format!(
                "error: unknown target '{other}' (valid targets: linux-x86_64, windows-x86_64)"
            )),
        }
    }

    fn is_windows(self) -> bool {
        self == Target::WindowsX86_64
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
    }
}

fn parse_flags(args: &[String]) -> Result<Flags, String> {
    let mut flags = Flags::default();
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
                    Some(t) => flags.target = Target::parse(t)?,
                    None => return Err("error: --target needs a value".to_string()),
                }
            }
            other if other.starts_with("--target=") => {
                flags.target = Target::parse(&other["--target=".len()..])?;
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
    let ir_prog = ir::lower(prog).map_err(|e| codegen_error(file, &e))?;
    let asm = codegen::emit(&ir_prog);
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

/// Build a .fer file into an executable. `file` must already have
/// passed parsing and typechecking (see parse_and_check).
///
/// Default (v0.2): emit x86-64 machine code + ELF directly
/// (`elf::emit`), with no external tools. With `--emit-asm` (v0.1):
/// emit assembly, assemble with `as`, link with `ld` (dynamically
/// linked against libc, so heap code calls malloc/free).
fn build_program(
    prog: &ast::Program,
    file: &str,
    flags: &Flags,
) -> Result<BuildResult, String> {
    let ir_prog = ir::lower(prog).map_err(|e| codegen_error(file, &e))?;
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
        // PE32+ file instead of ELF (see WINDOWS-MACOS.md).
        let bytes = if flags.target.is_windows() {
            elf::emit_windows(&ir_prog).map_err(|e| format!("error: codegen: {e}"))?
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
    if flags.target.is_windows() {
        // The v0.1 assembly emitter is GNU `as` syntax for Linux
        // only; there is no Windows assembly path.
        return Err(
            "error: --emit-asm is only supported for the linux-x86_64 target".to_string(),
        );
    }
    let asm = codegen::emit(&ir_prog);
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
    if flags.emit_asm {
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
        // Dynamic link against libc: the heap runtime (Phase 5a) calls
        // malloc/free. The explicit dynamic linker keeps `ld` as the
        // only link step (no `cc` driver needed).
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


// ---------- v2.0: project mode (V2.0.md §6) ----------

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
fn resolve_and_lock(
    manifest_path: &Path,
    lockfile_dir: &Path,
    locked: bool,
) -> Result<resolve::ResolvedGraph, String> {
    let graph = resolve::resolve(manifest_path, lockfile_dir)?;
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
) -> Result<resolve::ResolvedGraph, String> {
    let mut merged: Vec<resolve::ResolvedPackage> = Vec::new();
    for (m, _) in members {
        let g = resolve::resolve(&m.path, lockfile_dir)?;
        for pkg in g.packages {
            if let Some(existing) = merged.iter().find(|p| p.normalized == pkg.normalized) {
                if existing.version != pkg.version || existing.source != pkg.source {
                    return Err(format!(
                        "error: version conflict for package '{}' across workspace members: {} vs {}",
                        pkg.name, existing.version, pkg.version
                    ));
                }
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
    });
    Ok(roots)
}

/// Load one target's merged program and run the checks on it.
fn load_and_check_target(
    graph: &resolve::ResolvedGraph,
    selected_norm: &str,
    spec: &TargetSpec,
) -> Result<ast::Program, String> {
    let roots = project_roots(graph, selected_norm, spec)?;
    let prog = modules::load_project(&roots)?;
    let label = spec.root.display().to_string();
    check_program(&prog, &label)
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
    if action == "run" && flags.target.is_windows() {
        eprintln!("error: cannot run a windows-x86_64 binary on this host; build it with `ferra build` and run it on Windows or under Wine");
        return ExitCode::from(2);
    }
    let graph = match graph {
        Some(g) => g,
        None => match resolve_and_lock(&manifest.path, lockfile_dir, flags.locked) {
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
            match load_and_check_target(&graph, &selected_norm, spec) {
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
    let mut built: Vec<PathBuf> = Vec::new();
    for spec in to_build {
        let prog = match load_and_check_target(&graph, &selected_norm, spec) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(1);
            }
        };
        if flags.dump_ast {
            println!("{prog:#?}");
        }
        let mut out_path = target_dir.join(&spec.name);
        if flags.target.is_windows() {
            out_path.set_extension("exe");
        }
        let mut bflags = flags.clone();
        bflags.output = Some(out_path.to_string_lossy().into_owned());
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
    if action == "run" {
        return run_built_binary(&built[0], prog_args);
    }
    ExitCode::SUCCESS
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
    let graph = match resolve_workspace_union(members, lockfile_dir, flags.locked) {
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

// ---------- v2.0: `new` / `init` / `add` (§6.1) ----------

/// The `ferra.toml` text `ferra new` / `init` writes (§6.1 exact
/// shape: `[package]` + `[dependencies]`; libraries add `[lib]`).
fn new_manifest_text(name: &str, lib: bool) -> String {
    if lib {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[lib]\n\n[dependencies]\n"
        )
    } else {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[dependencies]\n"
        )
    }
}

fn new_main_src() -> &'static str {
    "fn main() {\n    println!(\"hello, ferra\");\n}\n"
}

fn new_lib_src(name: &str) -> String {
    format!(
        "pub fn hello() -> String {{\n    String::from(\"hello from {name}\")\n}}\n"
    )
}

/// Write a new package tree into `dir` (already created / empty).
/// Returns the file list printed after `created package ...`.
fn write_new_package(dir: &Path, name: &str, lib: bool) -> Result<Vec<&'static str>, String> {
    let src_dir = dir.join("src");
    fs::create_dir_all(&src_dir)
        .map_err(|e| format!("error: cannot create {}: {e}", src_dir.display()))?;
    fs::write(dir.join("ferra.toml"), new_manifest_text(name, lib))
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
    } else {
        fs::write(src_dir.join("main.fer"), new_main_src()).map_err(|e| {
            format!("error: cannot write {}: {e}", src_dir.join("main.fer").display())
        })?;
        Ok(vec!["ferra.toml", "src/main.fer"])
    }
}

/// `ferra new <name> [--lib]`.
fn cmd_new(name: &str, lib: bool) -> ExitCode {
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
    match write_new_package(&dir, name, lib) {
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

/// `ferra add <name> --path <dir> [--version <req>]`: a targeted
/// textual insertion into the current package's `ferra.toml` (§6.1).
/// Comments and formatting survive: the file is never re-emitted.
fn cmd_add(args: &[String]) -> ExitCode {
    // Parse: `add <name> --path <dir> [--version <req>]`.
    let mut name: Option<String> = None;
    let mut path: Option<String> = None;
    let mut version: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--path" => {
                i += 1;
                path = args.get(i).cloned();
            }
            other if other.starts_with("--path=") => {
                path = Some(other["--path=".len()..].to_string());
            }
            "--version" => {
                i += 1;
                version = args.get(i).cloned();
            }
            other if other.starts_with("--version=") => {
                version = Some(other["--version=".len()..].to_string());
            }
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
    let (Some(name), Some(dep_path)) = (name, path) else {
        eprintln!("error: usage: ferra add <name> --path <dir> [--version <req>]");
        return ExitCode::from(2);
    };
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
    let target_dir = PathBuf::from(&dep_path);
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
    let text = match fs::read_to_string(&manifest_path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: cannot read {}: {e}", manifest_path.display());
            return ExitCode::from(1);
        }
    };
    // The dependency must not already exist.
    if let Ok(existing) = manifest::parse_manifest_text(&text, &manifest_path) {
        if existing.dependencies.iter().any(|d| d.name == name) {
            eprintln!(
                "error: dependency '{name}' already exists in ferra.toml; edit the file directly to change it"
            );
            return ExitCode::from(1);
        }
    }
    let entry = match &version {
        Some(v) => format!("{name} = {{ path = \"{dep_path}\", version = \"{v}\" }}"),
        None => format!("{name} = {{ path = \"{dep_path}\" }}"),
    };
    let new_text = match insert_dependency_line(&text, &entry) {
        Some(t) => t,
        None => {
            eprintln!("error: could not edit {}", manifest_path.display());
            return ExitCode::from(1);
        }
    };
    if let Err(e) = fs::write(&manifest_path, &new_text) {
        eprintln!("error: cannot write {}: {e}", manifest_path.display());
        return ExitCode::from(1);
    }
    if let Some(req) = &version {
        let req = manifest::VersionReq::parse(req, &name, &manifest_path, 1).unwrap();
        if !req.satisfies(&target_manifest.version) {
            eprintln!(
                "warning: '{name}' is version {}, which does not satisfy {}; 'ferra build' will fail until this is fixed",
                target_manifest.version, req.text
            );
        }
    }
    println!("added dependency '{name}' to ferra.toml");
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
            // `ferra new <name> [--lib]`.
            let mut name: Option<String> = None;
            let mut lib = false;
            for a in &args[2..] {
                match a.as_str() {
                    "--lib" => lib = true,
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
                eprintln!("error: usage: ferra new <name> [--lib]");
                return ExitCode::from(2);
            };
            return cmd_new(&name, lib);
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
        Some("fmt") => {
            return cmd_fmt(&args[2..]);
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
                eprintln!("error: cannot combine a .fer file argument with project flags (-p, --manifest-path, --locked)");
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
            if action == "run" && flags.target.is_windows() {
                // A Windows .exe cannot execute on this Linux host.
                eprintln!("error: cannot run a windows-x86_64 binary on this host; build it with `ferra build` and run it on Windows or under Wine");
                return ExitCode::from(2);
            }
            let prog = match parse_and_check(file) {
                Ok(p) => p,
                Err(msg) => {
                    eprintln!("{msg}");
                    return ExitCode::from(1);
                }
            };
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
        // — `malloc` memory is not zeroed).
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
        // blocking sends + close, under `malloc`/`free`).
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
        let dir = env::temp_dir().join(format!(
            "ferra-e2e-{}-phase8-neg",
            std::process::id()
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
        check_fails_with(
            "fn main() { let p: *const i32 = 0 as *const i32; }",
            "raw pointers (`*const T` / `*mut T`) are not supported in v1.0",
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

    // Windows target (WINDOWS-MACOS.md): structural PE tests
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
        // with the import table WINDOWS-MACOS.md §4.1 promises.
        let (dir, exe) = build_windows_fixture("tests/fib.fer");
        let (dlls, fns) = parse_pe_imports(&exe);
        assert_eq!(dlls, ["kernel32.dll", "shell32.dll"], "import DLLs: {dlls:?}");
        for want in [
            "AcquireSRWLockExclusive",
            "CloseHandle",
            "CreateFileA",
            "CreateThread",
            "ExitProcess",
            "ExitThread",
            "GetCommandLineW",
            "GetStdHandle",
            "LocalFree",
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
        let err = Target::parse("macos-x86_64").unwrap_err();
        assert!(err.contains("unknown target"), "{err}");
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
        let graph = resolve_and_lock(&manifest.path, dir, false).unwrap();
        let specs = targets_for(&manifest, true);
        let spec = specs
            .iter()
            .find(|s| s.name == target_name)
            .unwrap_or_else(|| panic!("no target {target_name}"));
        load_and_check_target(&graph, &manifest.normalized_name(), spec)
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
        let err = resolve_and_lock(&manifest.path, &app_dir, true).unwrap_err();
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
        let err = resolve_and_lock(&manifest.path, &app_dir, true).unwrap_err();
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
}
