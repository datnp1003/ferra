# Ferra — Docs Index

All Ferra documentation is in English. Files live at the repo root
(`workspace/work/ferra-lang/`) unless noted.

## Core

- `SPEC.md` — language specification (current: v2.0)
- `PLAN.md` — original build plan (9 phases, Phase 0–8)
- `README.md` — project README, quick start
- `.agents/plan.md` — living project plan: verified state, done / in progress /
  roadmap, known limits (start here for project status)

## Version docs

- `V1.1.md` + `V1.1-WORKLOG.md` — v1.1 scope (traits, floats, generic methods)
- `V1.2.md` — v1.2 design (multithreading)
- `V1.3.md` — v1.3 design (channels)
- `V2.0.md` — v2.0 design (package manager) + implementation notes (§11)
- `LSP-FMT.md` — v2.0 design (formatter + LSP, incl. completion/snippets) + implementation notes
- `PORT-V1.1.md` — porting v1.1 to the Ferra-written compiler
- `PORT-V1.2-V1.3.md` — porting v1.2 threads + v1.3 channels to the
  Ferra-written compiler (55 gaps, re-bootstrap stage-1→2→3)
- `BOOTSTRAP.md` — self-hosting gap assessment (38 verified gaps)
- `RELEASE-v1.0.md` — v1.0.0 release notes (prepared, not published)
- `RELEASE-v1.2.md` — v1.2.0 release notes (prepared, not published)

## Compiler internals

- `WINDOWS-MACOS.md` — Windows/macOS port design (PE32+ first, Mach-O second): target flag, calling convention, syscall → Win32 API mapping, runtime changes, test plan, measured Wine results
- `ferra-src/STRUCTURE.md` — canonical compiler structure (25 Ferra files)
- `ferra-src/STAGE1.md` — bootstrap profiling, RAM / freelist notes
- `RAM-OPT.md` — RAM optimisation: slab/arena allocator design + measured numbers (213 MB)
- `ferra-src-clean/REBUILD.md` — clean-rebuild audit
- `ferra-src-clean/CLEAN_BOOTSTRAP.md` — clean bootstrap gates

## Dogfood / limitations

- `DOGFOOD.md` — limitations actually hit writing real tools (items 1–13)

## Source layout

- `src/` — Rust-written compiler (~17,500 lines)
- `ferra-src/` — Ferra-written compiler, first lineage (~33,500 lines, 32 files)
- `ferra-src-clean/` — Ferra-written compiler, clean lineage (23 files)
- `examples/` — real CLI tools in Ferra: wc, grep, wordfreq, srep, sortuniq
- `packages/` — example packages (v2.0 dogfood): text-utils library + CLI tools using it, diamond fixture
- `tests/` — Ferra test programs (fib, traits, floats, threads, channels, …)
- `tests/packages/` — checked-in multi-package fixtures (T1–T5 of V2.0.md §8), built by the e2e harness in `src/main.rs`
