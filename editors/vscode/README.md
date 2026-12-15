# Ferra for VS Code

Language support for [Ferra](https://github.com/ferra-lang/ferra) — a memory-safe,
compiled programming language. Version 3.2.0, matching Ferra 3.2.0.

## What it provides

- **Syntax highlighting** for `.fer` files (TextMate grammar):
  keywords, types, macros, strings, char literals, numbers (including hex and
  floats), comments, operators and punctuation.
- **Language server** (`ferra lsp`, stdio JSON-RPC) via
  `vscode-languageclient`: diagnostics, hover, go-to-definition and completion
  (symbol completions plus 12 snippet templates). See `docs/design/LSP-FMT.md` in the
  Ferra repo for the server's exact capabilities and limits.
- **Snippets** for the 12 templates the language server offers: `fn`,
  `struct`, `enum`, `impl`, `trait`, `match`, `println!`, `eprintln!`,
  `let`, `for`, `while`, `if`.
- **Commands** (Command Palette, `Ferra: ...`):
  - `Ferra: Format File` — runs `ferra fmt <current file>` and reloads the
    buffer from disk.
  - `Ferra: Run File` — runs `ferra run <current file>` in a terminal named
    "Ferra".
  - `Ferra: Check File` — runs `ferra check <current file>` in a terminal
    named "Ferra".
- **Language configuration**: `//` line comments, `/* */` block comments,
  bracket matching/auto-closing and brace indentation rules.

## Prerequisites

A Ferra compiler binary, version 3.2.0 or later, providing the `lsp`, `fmt`,
`run` and `check` subcommands. Either:

- put `ferra` on your `PATH`, or
- set `ferra.serverPath` (e.g. `/home/dat/ferra-lang/target/release/ferra`)
  in your VS Code settings.

If the binary cannot be found, the extension shows a warning naming the
`ferra.serverPath` setting.

## Install

From a `.vsix` built from this directory:

```sh
code --install-extension ferra-2.0.0.vsix
```

Or in VS Code: Extensions view → `...` → **Install from VSIX...** and pick
the `.vsix` file. Reload the window if prompted.

## Use

1. Open any `.fer` file. The extension activates (`onLanguage:ferra`) and
   starts `ferra lsp` in the background; server output goes to the **Ferra**
   output channel (View → Output → Ferra).
2. Diagnostics appear as you type; hover over a symbol for its type/signature,
   Ctrl/Cmd-click (or F12) to go to its definition, and type `.` or `::` for
   completions.
3. Type a snippet prefix (`fn`, `struct`, `match`, `println!`, …) and press
   Tab to expand it.
4. Run **Ferra: Format File** to format the current file, or **Ferra: Run
   File** / **Ferra: Check File** to run or typecheck it in the terminal.

Settings:

| Setting | Default | Meaning |
|---|---|---|
| `ferra.serverPath` | `"ferra"` | Path to the Ferra binary |
| `ferra.trace` | `"off"` | LSP traffic tracing: `off`, `messages`, `verbose` |

## Build / package

From this directory (`editors/vscode/`):

```sh
npm install     # installs vscode-languageclient, vscode, typescript, esbuild, vsce
npm run compile # tsc --noEmit (typecheck) + esbuild bundle -> out/extension.js
npm run package # vsce package -> ferra-2.0.0.vsix
```

The build bundles `vscode-languageclient` and its dependencies into the
single file `out/extension.js` with esbuild (`vscode` itself stays external,
provided by VS Code at runtime), so the `.vsix` needs no `node_modules`.

No VS Code binary is needed to build or package; `vsce` only assembles the
`.vsix` from the files in this directory.

## What is NOT included

- **Debugging** — there is no Ferra debug adapter yet; use `ferra run` and
  `println!` / `eprintln!` for now.
- **Marketplace publishing** — the extension is not published to the VS Code
  Marketplace; install it from the `.vsix` as described above.
- **Formatting via LSP** — the language server does not offer
  `textDocument/formatting`. Formatting is provided by the
  `Ferra: Format File` command, which shells out to `ferra fmt`.
