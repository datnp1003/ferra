# Ferra compatibility policy

This policy applies from Ferra 4.9.0 onward. It defines what users may rely
on while the project remains experimental.

## Stability levels

| Surface | Commitment |
|---|---|
| Edition 1 language syntax and semantics | Backward compatible throughout Ferra 4.x |
| Standard library public APIs | Backward compatible throughout Ferra 4.x, except soundness or security fixes |
| Package manifests and `ferra.lock` | Existing valid files remain readable throughout Ferra 4.x |
| Compiler CLI used in documented workflows | Flags are not removed or reinterpreted in Ferra 4.x without a deprecation period |
| Native ABI, compiler internals and diagnostic wording | Unstable unless a specification explicitly says otherwise |
| Freestanding and FerOS syscall ABIs | Versioned by their platform documents, not by the language edition |

## Versioning

Ferra uses `MAJOR.MINOR.PATCH` versions.

- **Patch:** bug, security, documentation and performance fixes; no intended
  source incompatibility.
- **Minor:** backward-compatible language, standard-library and tooling
  additions.
- **Major:** changes that may require source migration.

Package versions follow the same rules. Before `1.0.0`, a package may make a
breaking API change in a minor release, following standard semver practice.

## Editions

Editions are the boundary for intentional language changes that cannot remain
source compatible. Edition 1 is the only supported edition today. A future
edition will be opt-in through `ferra.toml`; the compiler may support multiple
editions in the same dependency graph.

## Required exceptions

A patch or minor release may reject code that relies on a memory-safety bug,
undefined behaviour, a security vulnerability or an accidentally accepted
program that the specification already forbids. Such a change must include:

1. a release-note entry describing the affected code;
2. a migration or replacement when one is technically possible;
3. a regression test covering the corrected behaviour.

## Deprecation

Documented APIs and CLI options should be deprecated for at least one minor
release before removal. Deprecations must identify the replacement and the
earliest release in which removal may occur.

## Verification

Every release must pass the Linux test suite and release gates. Windows and
macOS compiler builds are checked in CI. Platform execution claims remain
limited to the environments listed in the README platform table and
`docs/VERIFICATION.md`.
