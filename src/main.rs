// Ferra compiler — Phase 8 (v1.0): lexer + parser + type checker + IR +
// borrow checker + x86-64 codegen v0.2 (direct machine code + ELF,
// no `as`/`ld`). The v0.1 assembly emitter is kept behind
// `--emit-asm`. See SPEC.md and PLAN.md in the repo root.

mod ast;
mod borrowck;
mod codegen;
mod elf;
mod expand;
mod ir;
mod lexer;
mod modules;
mod parser;
mod prelude;
mod traits;
mod typecheck;

use std::env;
use std::fs;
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

/// Read a .fer file, resolve its `mod` items, and run the lexer,
/// parser, type checker and borrow checker on the merged program.
/// On failure returns a located error message, never a panic.
fn parse_and_check(file: &str) -> Result<ast::Program, String> {
    let prog = modules::load_program(Path::new(file))?;
    // Phase 8: desugar `impl` blocks / drop `trait` declarations
    // (idempotent, so the later passes re-running it is a no-op).
    let prog = expand::expand_program(&prog).map_err(|e| {
        format!("error: {} at {}:{}:{}", e.message, file, e.line, e.col)
    })?;
    let info = typecheck::check_with_info(&prog).map_err(|e| {
        format!("error: {} at {}:{}:{}", e.message, file, e.line, e.col)
    })?;
    borrowck::check(&prog, &info).map_err(|e| {
        format!("error: {} at {}:{}:{}", e.message, file, e.line, e.col)
    })?;
    Ok(prog)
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
#[derive(Debug, Default)]
struct Flags {
    emit_asm: bool,
    emit_elf: bool,
    direct: bool,
    dump_ir: bool,
    dump_ast: bool,
    output: Option<String>,
    target: Target,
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
        Some("build") | Some("run") | Some("check") => {
            let action = cmd.unwrap();
            let file = match args.get(2) {
                Some(f) => f,
                None => {
                    eprintln!("error: ferra {action} needs a file, e.g. ferra {action} main.fer");
                    return ExitCode::from(2);
                }
            };
            if !Path::new(file).exists() {
                eprintln!("error: file not found: {file}");
                return ExitCode::from(2);
            }
            if !file.ends_with(".fer") {
                eprintln!("error: expected a .fer file, got: {file}");
                return ExitCode::from(2);
            }
            // Everything after a `--` separator is passed to the
            // program itself (only meaningful for `run`).
            let rest = &args[3..];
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
