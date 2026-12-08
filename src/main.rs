// Ferra compiler — Phase 1: lexer + parser wired into the CLI.
// See SPEC.md and PLAN.md in the repo root.

mod ast;
mod borrowck;
mod codegen;
mod elf;
mod ir;
mod lexer;
mod parser;
mod typecheck;

use std::env;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn print_help() {
    println!("Ferra {VERSION} — a memory-safe language that compiles straight to machine code");
    println!();
    println!("USAGE:");
    println!("    ferra build <file.fer>   Compile to an executable");
    println!("    ferra run <file.fer>     Build and run");
    println!("    ferra check <file.fer> [--dump-ast]   Lex + parse (+ typecheck later), no codegen");
    println!("    ferra --help             Show this help");
    println!("    ferra --version          Show version");
    println!();
    println!("Phase 1: lexer + parser. build/run parse first; codegen is not implemented yet.");
}

/// Read a .fer file, lex it, and parse it. On failure returns a located
/// error message (lex or parse error), never a panic.
fn parse_file(file: &str) -> Result<ast::Program, String> {
    let src = fs::read_to_string(file).map_err(|e| format!("error: cannot read {file}: {e}"))?;
    let tokens = lexer::lex(&src).map_err(|e| e.to_string())?;
    parser::parse_tokens(tokens).map_err(|e| e.to_string())
}

fn main() -> ExitCode {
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
            let dump_ast = args.get(3).map(|s| s.as_str()) == Some("--dump-ast");
            match parse_file(file) {
                Ok(prog) => {
                    if action == "check" {
                        println!("ok: parsed {} items", prog.items.len());
                    } else {
                        println!(
                            "ferra {action} {file}: parsed ok, codegen not implemented yet (Phase 1)"
                        );
                    }
                    if dump_ast {
                        println!("{prog:#?}");
                    }
                    ExitCode::SUCCESS
                }
                Err(msg) => {
                    eprintln!("{msg}");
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
    #[test]
    fn version_is_set() {
        assert!(!super::VERSION.is_empty());
    }
}
