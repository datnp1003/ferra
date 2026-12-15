#!/bin/sh
# Ferra installer — downloads a prebuilt Ferra compiler binary from a
# GitHub release and installs it on PATH.
#
# Usage:
#   sh install.sh                       # latest release, ~/.local/bin
#   sh install.sh --version v1.3.0      # pin a release tag
#   sh install.sh --version 2.0.0 --to "$HOME/.ferra/bin"
#   sh install.sh --sha256 <hash>       # verify against an explicit hash
#
# The recommended way to run this is to download it, read it, then run
# it — do not pipe it straight from the network without reading it.
# The script itself never executes anything it downloads: it fetches
# one binary file (plus an optional checksums file), verifies it, and
# installs it with chmod +x. It needs no Rust toolchain, no compiler,
# and no build tools: the release binary is a static ELF that runs
# on its own.
#
# Platform support:
#   linux-x86_64    supported now (release asset ferra-<ver>-linux-x86_64)
#   windows-x86_64  TODO — no Windows release binary is published yet
#   macos-aarch64 / macos-x86_64
#                    TODO — no macOS release binary is published yet
# On an unsupported platform the download fails with a clear error
# naming the missing asset.
#
# Checksums: releases should publish a checksums file named
#   ferra-<ver>-SHA256SUMS
# alongside the binary, with lines "<sha256>  <asset-name>". When that
# file is present it is downloaded and the binary is verified against
# it; a mismatch aborts the install. When it is absent the installer
# warns and continues — pass --sha256 <hash> to verify manually.
# As of 2026-12-09 the published v1.3.0 / v2.0.0 releases have no
# assets attached at all, so installs from GitHub fail with a clear
# 404 error until a release publishes the binary (and checksums file).
#
# Test hooks (not for normal use):
#   FERRA_DOWNLOAD_BASE   base URL for release downloads
#                         (default: https://github.com/ferra-lang/ferra/releases/download)
#   FERRA_API_BASE        base URL for the GitHub API
#                         (default: https://api.github.com/repos/ferra-lang/ferra)
#   GITHUB_TOKEN          sent as a Bearer token to the GitHub API
#                         (needed while the repo is not public)

set -eu

REPO="ferra-lang/ferra"
DOWNLOAD_BASE="${FERRA_DOWNLOAD_BASE:-https://github.com/$REPO/releases/download}"
API_BASE="${FERRA_API_BASE:-https://api.github.com/repos/$REPO}"

VERSION=""
INSTALL_DIR="${FERRA_INSTALL_DIR:-$HOME/.local/bin}"
FORCE=0
WANT_SHA256=""

usage() {
    echo "Usage: sh install.sh [--version <tag>] [--to <dir>] [--sha256 <hash>] [--force]"
    echo "  --version <tag>  release tag to install, e.g. v1.3.0 (default: latest)"
    echo "  --to <dir>       install directory (default: \$HOME/.local/bin)"
    echo "  --sha256 <hash>  verify the binary against this SHA-256"
    echo "  --force          overwrite an existing ferra binary without asking"
    echo "  --help           show this help"
}

while [ $# -gt 0 ]; do
    case "$1" in
        --version)
            [ $# -ge 2 ] || { echo "error: --version needs a value" >&2; exit 2; }
            VERSION="$2"; shift 2 ;;
        --to)
            [ $# -ge 2 ] || { echo "error: --to needs a value" >&2; exit 2; }
            INSTALL_DIR="$2"; shift 2 ;;
        --sha256)
            [ $# -ge 2 ] || { echo "error: --sha256 needs a value" >&2; exit 2; }
            WANT_SHA256="$2"; shift 2 ;;
        --force) FORCE=1; shift ;;
        --help) usage; exit 0 ;;
        *) echo "error: unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done

# --- platform detection -------------------------------------------------
OS="$(uname -s)"
ARCH="$(uname -m)"
case "$OS" in
    Linux) OS_ID="linux" ;;
    Darwin) OS_ID="macos" ;;
    MINGW*|MSYS*|CYGWIN*) OS_ID="windows" ;;
    *) echo "error: unsupported operating system: $OS" >&2; exit 1 ;;
esac
case "$ARCH" in
    x86_64|amd64) ARCH_ID="x86_64" ;;
    arm64|aarch64) ARCH_ID="aarch64" ;;
    *) echo "error: unsupported architecture: $ARCH" >&2; exit 1 ;;
esac
PLATFORM="$OS_ID-$ARCH_ID"
case "$PLATFORM" in
    linux-x86_64) ;;
    *) echo "note: no Ferra release binary is published for $PLATFORM yet." >&2
       echo "note: the installer will try the download and fail clearly if the asset is missing." >&2 ;;
esac

# --- resolve the version -------------------------------------------------
if [ -z "$VERSION" ]; then
    echo "Resolving the latest Ferra release..."
    if [ -n "${GITHUB_TOKEN:-}" ]; then
        API_JSON="$(curl -fsSL -H "Authorization: Bearer $GITHUB_TOKEN" "$API_BASE/releases/latest" 2>/dev/null || true)"
    else
        API_JSON="$(curl -fsSL "$API_BASE/releases/latest" 2>/dev/null || true)"
    fi
    VERSION="$(printf '%s' "$API_JSON" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
    if [ -z "$VERSION" ]; then
        echo "error: could not resolve the latest release from $API_BASE/releases/latest" >&2
        echo "error: the repo may be private — set GITHUB_TOKEN, or pass --version <tag> explicitly." >&2
        exit 1
    fi
fi
case "$VERSION" in
    v*) ;;
    *) VERSION="v$VERSION" ;;
esac
SHORT_VERSION="${VERSION#v}"

ASSET="ferra-$SHORT_VERSION-$PLATFORM"
case "$PLATFORM" in
    windows-*) ASSET="$ASSET.exe" ;;
esac
CHECKSUMS="ferra-$SHORT_VERSION-SHA256SUMS"
URL="$DOWNLOAD_BASE/$VERSION/$ASSET"
CHECKSUMS_URL="$DOWNLOAD_BASE/$VERSION/$CHECKSUMS"

# --- download helpers ----------------------------------------------------
have_curl=0; have_wget=0
command -v curl >/dev/null 2>&1 && have_curl=1
command -v wget >/dev/null 2>&1 && have_wget=1
if [ "$have_curl" -eq 0 ] && [ "$have_wget" -eq 0 ]; then
    echo "error: need curl or wget to download Ferra." >&2
    exit 1
fi

download() {
    # download <url> <dest> — returns 0 on success, 1 on HTTP/network error
    if [ "$have_curl" -eq 1 ]; then
        if [ -n "${GITHUB_TOKEN:-}" ]; then
            curl -fsSL -H "Authorization: Bearer $GITHUB_TOKEN" -o "$2" "$1" 2>/dev/null
        else
            curl -fsSL -o "$2" "$1" 2>/dev/null
        fi
    else
        wget -q -O "$2" "$1" 2>/dev/null
    fi
}

TMPDIR_WORK="$(mktemp -d)"
trap 'rm -rf "$TMPDIR_WORK"' EXIT INT TERM

echo "Installing Ferra $VERSION ($PLATFORM)..."
echo "Downloading $URL"
if ! download "$URL" "$TMPDIR_WORK/$ASSET"; then
    echo "error: could not download $URL" >&2
    echo "error: the release $VERSION has no asset named $ASSET." >&2
    echo "error: check that the release publishes a binary for $PLATFORM," >&2
    echo "error: or pass --version <tag> for a release that does." >&2
    exit 1
fi

# --- sanity check: the file must be a real executable, not an error page --
case "$PLATFORM" in
    windows-*)
        MAGIC="$(head -c 2 "$TMPDIR_WORK/$ASSET" | od -An -tx1 | tr -d ' \n')"
        [ "$MAGIC" = "4d5a" ] || { echo "error: downloaded file is not a Windows PE executable (bad magic $MAGIC) — refusing to install." >&2; exit 1; }
        ;;
    *)
        MAGIC="$(head -c 4 "$TMPDIR_WORK/$ASSET" | od -An -tx1 | tr -d ' \n')"
        [ "$MAGIC" = "7f454c46" ] || { echo "error: downloaded file is not an ELF executable (bad magic $MAGIC) — refusing to install." >&2; exit 1; }
        ;;
esac

# --- SHA-256 verification -------------------------------------------------
EXPECTED=""
if [ -n "$WANT_SHA256" ]; then
    EXPECTED="$WANT_SHA256"
elif download "$CHECKSUMS_URL" "$TMPDIR_WORK/$CHECKSUMS"; then
    EXPECTED="$(grep " $ASSET\$" "$TMPDIR_WORK/$CHECKSUMS" 2>/dev/null | awk '{print $1}' || true)"
    if [ -z "$EXPECTED" ]; then
        echo "warning: checksums file $CHECKSUMS does not list $ASSET; skipping verification." >&2
    fi
else
    echo "warning: no checksums file published for $VERSION ($CHECKSUMS not found);" >&2
    echo "warning: installing without SHA-256 verification. Pass --sha256 <hash> to verify manually." >&2
fi
if [ -n "$EXPECTED" ]; then
    ACTUAL="$(sha256sum "$TMPDIR_WORK/$ASSET" | awk '{print $1}')"
    if [ "$ACTUAL" != "$EXPECTED" ]; then
        echo "error: SHA-256 mismatch for $ASSET" >&2
        echo "error: expected $EXPECTED" >&2
        echo "error: got      $ACTUAL" >&2
        echo "error: refusing to install a binary that fails verification." >&2
        exit 1
    fi
    echo "SHA-256 verified."
fi

# --- install ---------------------------------------------------------------
mkdir -p "$INSTALL_DIR"
DEST="$INSTALL_DIR/ferra"
case "$PLATFORM" in
    windows-*) DEST="$INSTALL_DIR/ferra.exe" ;;
esac
if [ -e "$DEST" ] && [ "$FORCE" -eq 0 ]; then
    echo "error: $DEST already exists — pass --force to overwrite it." >&2
    exit 1
fi
cp "$TMPDIR_WORK/$ASSET" "$DEST"
chmod 0755 "$DEST"

echo "Installed $DEST"
"$DEST" --version

case ":$PATH:" in
    *":$INSTALL_DIR:"*) ;;
    *)
        echo ""
        echo "$INSTALL_DIR is not on your PATH. Add it with:"
        echo "  export PATH=\"$INSTALL_DIR:\$PATH\""
        echo "and add that line to your shell profile (~/.bashrc, ~/.zshrc, ...)."
        ;;
esac
echo "Try it: ferra run <file.fer>"
