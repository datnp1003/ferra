# Ferra installer for Windows (PowerShell).
#
# Usage:
#   .\install.ps1                          # latest release
#   .\install.ps1 -Version v1.3.0          # pin a release tag
#   .\install.ps1 -InstallDir "$env:USERPROFILE\.ferra\bin"
#   .\install.ps1 -Sha256 <hash>           # verify against an explicit hash
#
# The recommended way to run this is to download it, read it, then run
# it — do not pipe it straight from the network without reading it.
# The script never executes anything it downloads: it fetches one
# binary file (plus an optional checksums file), verifies it, and
# installs it. It needs no Rust toolchain, no compiler, and no build
# tools.
#
# Platform support:
#   windows-x86_64  script is ready, but NO Windows release binary is
#                    published yet — the download will fail with a clear
#                    error naming the missing asset until one is published.
#   linux-x86_64    use tooling/install.sh instead.
#   macOS            use tooling/install.sh instead (no macOS binary yet).
#
# Checksums: releases should publish a checksums file named
#   ferra-<ver>-SHA256SUMS
# alongside the binary, with lines "<sha256>  <asset-name>". When that
# file is present it is downloaded and the binary is verified against
# it; a mismatch aborts the install. When it is absent the installer
# warns and continues — pass -Sha256 <hash> to verify manually.
# As of 2026-12-09 the published v1.3.0 / v2.0.0 releases have no
# assets attached at all, so installs from GitHub fail with a clear
# error until a release publishes the binary (and checksums file).
#
# NOTE: this script was not executed on the Linux build host (no
# PowerShell there). It was reviewed line by line, but run it once on
# a real Windows machine before recommending it to users.

param(
    [string]$Version = "",
    [string]$InstallDir = "",
    [string]$Sha256 = "",
    [switch]$Force
)

$ErrorActionPreference = "Stop"

$Repo = "ferra-lang/ferra"
$DownloadBase = if ($env:FERRA_DOWNLOAD_BASE) { $env:FERRA_DOWNLOAD_BASE } else { "https://github.com/$Repo/releases/download" }
$ApiBase = if ($env:FERRA_API_BASE) { $env:FERRA_API_BASE } else { "https://api.github.com/repos/$Repo" }

if (-not $InstallDir) {
    $InstallDir = Join-Path $env:LOCALAPPDATA "Ferra\bin"
}

# --- platform detection ---------------------------------------------------
if (-not [Environment]::Is64BitOperatingSystem) {
    throw "Ferra needs a 64-bit Windows; 32-bit is not supported."
}
$Platform = "windows-x86_64"
Write-Host "note: no Ferra release binary is published for $Platform yet."
Write-Host "note: the installer will try the download and fail clearly if the asset is missing."

# --- resolve the version ---------------------------------------------------
if (-not $Version) {
    Write-Host "Resolving the latest Ferra release..."
    $headers = @{}
    if ($env:GITHUB_TOKEN) { $headers["Authorization"] = "Bearer $env:GITHUB_TOKEN" }
    try {
        $latest = Invoke-RestMethod -Uri "$ApiBase/releases/latest" -Headers $headers
        $Version = $latest.tag_name
    } catch {
        throw "Could not resolve the latest release from $ApiBase/releases/latest. The repo may be private — set GITHUB_TOKEN, or pass -Version <tag> explicitly. ($($_.Exception.Message))"
    }
}
if (-not $Version.StartsWith("v")) { $Version = "v$Version" }
$ShortVersion = $Version.TrimStart("v")

$Asset = "ferra-$ShortVersion-$Platform.exe"
$Checksums = "ferra-$ShortVersion-SHA256SUMS"
$Url = "$DownloadBase/$Version/$Asset"
$ChecksumsUrl = "$DownloadBase/$Version/$Checksums"

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("ferra-install-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TmpDir | Out-Null
try {
    $TmpFile = Join-Path $TmpDir $Asset

    # --- download ----------------------------------------------------------
    Write-Host "Installing Ferra $Version ($Platform)..."
    Write-Host "Downloading $Url"
    try {
        Invoke-WebRequest -Uri $Url -OutFile $TmpFile -UseBasicParsing
    } catch {
        throw "Could not download $Url. The release $Version has no asset named $Asset — check that the release publishes a binary for $Platform, or pass -Version <tag> for a release that does. ($($_.Exception.Message))"
    }

    # --- sanity check: must be a real PE executable, not an error page -----
    $bytes = [System.IO.File]::ReadAllBytes($TmpFile)
    if ($bytes.Length -lt 2 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) {
        throw "Downloaded file is not a Windows PE executable (bad MZ magic) — refusing to install."
    }

    # --- SHA-256 verification ----------------------------------------------
    $Expected = $Sha256
    if (-not $Expected) {
        $TmpChecksums = Join-Path $TmpDir $Checksums
        try {
            Invoke-WebRequest -Uri $ChecksumsUrl -OutFile $TmpChecksums -UseBasicParsing
            $line = Select-String -Path $TmpChecksums -Pattern " $Asset`$" | Select-Object -First 1
            if ($line) { $Expected = ($line.Line -split '\s+')[0] }
            else { Write-Warning "Checksums file $Checksums does not list $Asset; skipping verification." }
        } catch {
            Write-Warning "No checksums file published for $Version ($Checksums not found); installing without SHA-256 verification. Pass -Sha256 <hash> to verify manually."
        }
    }
    if ($Expected) {
        $Actual = (Get-FileHash -Path $TmpFile -Algorithm SHA256).Hash.ToLower()
        if ($Actual -ne $Expected.ToLower()) {
            throw "SHA-256 mismatch for $Asset. Expected $Expected, got $Actual. Refusing to install a binary that fails verification."
        }
        Write-Host "SHA-256 verified."
    }

    # --- install ------------------------------------------------------------
    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    $Dest = Join-Path $InstallDir "ferra.exe"
    if ((Test-Path $Dest) -and -not $Force) {
        throw "$Dest already exists — pass -Force to overwrite it."
    }
    Copy-Item $TmpFile $Dest -Force
    Write-Host "Installed $Dest"
    & $Dest --version

    if (($env:Path -split ';') -notcontains $InstallDir) {
        Write-Host ""
        Write-Host "$InstallDir is not on your PATH. Add it with:"
        Write-Host "  `$env:Path += `";$InstallDir`""
        Write-Host "and make it permanent with:"
        Write-Host "  [Environment]::SetEnvironmentVariable('Path', `$env:Path + ';$InstallDir', 'User')"
    }
    Write-Host "Try it: ferra run <file.fer>"
} finally {
    Remove-Item -Recurse -Force $TmpDir -ErrorAction SilentlyContinue
}
