# Ferra installer

Automatic installer for the Ferra compiler — like Thagore's `thagup.sh`,
but for Ferra. It downloads a prebuilt release binary from GitHub
releases, verifies it, and puts it on `PATH`. No Rust toolchain, no
compiler, and no build tools are needed: the release binary is a
static ELF that runs on its own.

## Install

Download the script, read it, then run it:

```sh
curl -fsSL -o install.sh \
  https://raw.githubusercontent.com/ferra-lang/ferra/main/tooling/install.sh
sh install.sh
```

Or pin a version:

```sh
sh install.sh --version v1.3.0
sh install.sh --version 2.0.0 --to "$HOME/.ferra/bin"
```

On Windows (PowerShell):

```powershell
.\install.ps1
.\install.ps1 -Version v1.3.0
```

After install, if the install directory is not on your `PATH` the
script prints the line to add (for example
`export PATH="$HOME/.local/bin:$PATH"`).

## What it does

1. Detects the OS and architecture (`linux-x86_64` now; `windows-x86_64`
   and `macos-aarch64` / `macos-x86_64` are recognised but have no
   release binary yet — see below).
2. Resolves the version: `--version <tag>` (a leading `v` is optional),
   or the latest release via the GitHub API
   (`api.github.com/repos/ferra-lang/ferra/releases/latest`).
3. Downloads one file from the release:
   `https://github.com/ferra-lang/ferra/releases/download/<tag>/ferra-<version>-<platform>`
   (`.exe` on Windows).
4. Checks the download is a real executable (ELF magic on Linux/macOS,
   `MZ` on Windows) — an HTML error page is rejected, never installed.
5. Verifies SHA-256 when possible: it tries to download the release's
   checksums file `ferra-<version>-SHA256SUMS` (lines
   `<sha256>  <asset-name>`) and fails the install on a mismatch.
   `--sha256 <hash>` / `-Sha256 <hash>` verifies against an explicit
   hash instead. When no checksums file is published the installer
   warns and continues without verification.
6. Installs to `~/.local/bin/ferra` by default (`--to <dir>` /
   `-InstallDir <dir>` to change it; `$env:LOCALAPPDATA\Ferra\bin`
   on Windows), runs `ferra --version`, and prints the PATH line
   if the directory is not on `PATH` yet.

The installer never executes anything it downloads and never modifies
your shell profile or `PATH` itself — adding the PATH line is your
step, printed at the end.

## Options

| install.sh | install.ps1 | Meaning |
|---|---|---|
| `--version <tag>` | `-Version <tag>` | Release tag, e.g. `v1.3.0` (default: latest) |
| `--to <dir>` | `-InstallDir <dir>` | Install directory (default `~/.local/bin`, Windows `%LOCALAPPDATA%\Ferra\bin`) |
| `--sha256 <hash>` | `-Sha256 <hash>` | Verify against this SHA-256 |
| `--force` | `-Force` | Overwrite an existing `ferra` binary |
| `--help` | — | Show usage |

Environment (test hooks and private-repo access):

| Variable | Meaning |
|---|---|
| `GITHUB_TOKEN` | Bearer token for the GitHub API (needed while the repo is not public) |
| `FERRA_DOWNLOAD_BASE` | Override the release-download base URL (tests only) |
| `FERRA_API_BASE` | Override the GitHub API base URL (tests only) |
| `FERRA_INSTALL_DIR` | Default install directory for `install.sh` |

## Platform support

| Platform | Status |
|---|---|
| `linux-x86_64` | Supported — asset `ferra-<version>-linux-x86_64` |
| `windows-x86_64` | Script ready — **no Windows release binary is published yet** |
| `macos-aarch64` / `macos-x86_64` | Script ready — **no macOS release binary is published yet** |

## Current limitation — releases have no assets yet

As measured on 2026-12-09, the published releases on GitHub
(`v1.3.0`, `v2.0.0`) have **no assets attached** — the GitHub API
returns an empty asset list for both, and downloading
`.../releases/download/v1.3.0/ferra-1.3.0-linux-x86_64` returns
HTTP 404. Until a release publishes the binary, the installer
fails with a clear error naming the missing asset. The download
flow was verified end-to-end against a local mirror serving the
real v1.3.0 binary (see "Testing" below).

To make a release installable, attach the binary and a checksums
file when creating it (from the repo root):

```sh
cd release
sha256sum ferra-1.3.0-linux-x86_64 > ferra-1.3.0-SHA256SUMS
# (append one line per platform asset, same format)
gh release upload v1.3.0 ferra-1.3.0-linux-x86_64 ferra-1.3.0-SHA256SUMS
```

## Testing

`shellcheck` is not installed on the build host, so `install.sh`
is checked with `sh -n` instead. The PowerShell script could not
be executed on the Linux build host (no PowerShell there) — it was
reviewed line by line and must be run once on a real Windows
machine before being recommended to users.

End-to-end test of the download/install flow (local mirror, real
v1.3.0 binary — the GitHub release has no asset yet, see above):

```sh
# Serve the real release binary + checksums file under the GitHub
# release URL layout, then install into a throwaway HOME:
mkdir -p /tmp/ferra-mirror/releases/download/v1.3.0
cp release/ferra-1.3.0-linux-x86_64 /tmp/ferra-mirror/releases/download/v1.3.0/
(cd release && sha256sum ferra-1.3.0-linux-x86_64) \
  > /tmp/ferra-mirror/releases/download/v1.3.0/ferra-1.3.0-SHA256SUMS
python3 -m http.server 8765 --directory /tmp/ferra-mirror >/dev/null 2>&1 &
FERRA_DOWNLOAD_BASE=http://127.0.0.1:8765/releases/download \
  HOME=/tmp/fake-home sh tooling/install.sh --version v1.3.0
/tmp/fake-home/.local/bin/ferra --version   # ferra 1.3.0
/tmp/fake-home/.local/bin/ferra run tests/fib.fer   # 55
```

Verified 2026-12-09 on the build host: the mirror install above
succeeds, SHA-256 is verified, `ferra --version` prints
`ferra 1.3.0`, `ferra run tests/fib.fer` prints `55`; a tampered
binary fails checksum verification and is not installed; the real
GitHub URL for the v1.3.0 asset returns 404 and the installer
exits non-zero with a clear "no asset" error.
