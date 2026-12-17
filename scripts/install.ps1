# VibeBridge — Boomer-Proof 1-Line Installer (Windows 11 x64)
# Usage (PowerShell):
#   irm https://raw.githubusercontent.com/buckster123/VibeBridge/main/scripts/install.ps1 | iex
#
# Optional environment overrides:
#   $env:VIBEBRIDGE_VERSION = "v0.5.0"                  # Pin a specific tag (default: latest)
#   $env:VIBEBRIDGE_INSTALL_DIR = "$HOME\.local\bin"    # Custom destination folder
#   $env:VIBEBRIDGE_SKIP_SETUP = "1"                    # Skip launching `vibebridge setup`

$ErrorActionPreference = 'Stop'

$Repo = if ($env:VIBEBRIDGE_REPO) { $env:VIBEBRIDGE_REPO } else { 'buckster123/VibeBridge' }
$Version = if ($env:VIBEBRIDGE_VERSION) { $env:VIBEBRIDGE_VERSION } else { 'latest' }
$InstallDir = if ($env:VIBEBRIDGE_INSTALL_DIR) { $env:VIBEBRIDGE_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'VibeBridge\bin' }
$SkipSetup = if ($env:VIBEBRIDGE_SKIP_SETUP) { $env:VIBEBRIDGE_SKIP_SETUP } else { '0' }

Write-Host "========================================================================" -ForegroundColor Cyan
Write-Host "  VibeBridge Installer — Single-Binary Rust ACP & Voice Companion (Win) " -ForegroundColor Cyan
Write-Host "========================================================================" -ForegroundColor Cyan
Write-Host ""

$Arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture
if ($Arch -ne [System.Runtime.InteropServices.Architecture]::X64) {
    Write-Warning "Prebuilt Windows binaries currently target x64 (detected: $Arch)."
    Write-Host "You can still build natively from source with Rust (https://rustup.rs):"
    Write-Host "  cargo install --git https://github.com/$Repo vibebridge-cli"
    exit 1
}

$Asset = 'vibebridge-x86_64-pc-windows-msvc.zip'
if ($Version -eq 'latest') {
    $BaseUrl = "https://github.com/$Repo/releases/latest/download"
} else {
    $BaseUrl = "https://github.com/$Repo/releases/download/$Version"
}

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("vibebridge-install-" + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $TmpDir -Force | Out-Null

try {
    $Archive = Join-Path $TmpDir $Asset
    $ShaFile = Join-Path $TmpDir "$Asset.sha256"

    Write-Host "Downloading $Asset ($Version) from github.com/$Repo..."
    try {
        Invoke-WebRequest -Uri "$BaseUrl/$Asset" -OutFile $Archive -UseBasicParsing
    } catch {
        Write-Warning "Could not download prebuilt release $BaseUrl/$Asset."
        Write-Host "If no Windows release asset is published for $Version yet, build directly from source:"
        Write-Host "  cargo install --git https://github.com/$Repo vibebridge-cli"
        exit 1
    }

    try {
        Invoke-WebRequest -Uri "$BaseUrl/$Asset.sha256" -OutFile $ShaFile -UseBasicParsing
        $Expected = ((Get-Content $ShaFile -Raw).Trim() -split '\s+')[0].ToLowerInvariant()
        $Actual = (Get-FileHash -Path $Archive -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($Actual -ne $Expected) {
            throw "SHA-256 verification FAILED!`n  expected: $Expected`n  actual:   $Actual"
        }
        Write-Host "SHA-256 checksum verified." -ForegroundColor Green
    } catch {
        if ($_.Exception.Message -like 'SHA-256 verification FAILED*') {
            throw
        }
        Write-Warning "Checksum file $Asset.sha256 not found for this release — continuing cautiously."
    }

    Expand-Archive -Path $Archive -DestinationPath $TmpDir -Force
    $ExtractedBin = Join-Path $TmpDir 'vibebridge.exe'
    if (-not (Test-Path $ExtractedBin)) {
        throw "Release archive did not contain 'vibebridge.exe'."
    }

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    $InstalledBin = Join-Path $InstallDir 'vibebridge.exe'
    Copy-Item -Path $ExtractedBin -Destination $InstalledBin -Force
    Write-Host "Installed VibeBridge to $InstalledBin" -ForegroundColor Green

    # Add to User PATH cleanly without needing Administrator privileges
    $UserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $PathEntries = if ($UserPath) { $UserPath -split ';' | Where-Object { $_ -ne '' } } else { @() }
    if ($PathEntries -notcontains $InstallDir) {
        $NewUserPath = ($PathEntries + $InstallDir) -join ';'
        [Environment]::SetEnvironmentVariable('Path', $NewUserPath, 'User')
        $env:PATH = "$InstallDir;$env:PATH"
        Write-Host "Added $InstallDir to your User PATH (new terminals pick it up automatically)." -ForegroundColor Green
    }

    if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
        Write-Warning "'git' was not found on PATH — Shadow Git checkpoints require Git for Windows."
        Write-Host "  Install easily via: winget install Git.Git"
    }

    Write-Host ""
    if ($SkipSetup -eq '1') {
        Write-Host "Done! Run 'vibebridge setup' (or 'vibebridge setup --gui') whenever you are ready."
        return
    }

    Write-Host "Launching VibeBridge onboarding wizard..."
    & $InstalledBin setup
} finally {
    if (Test-Path $TmpDir) {
        Remove-Item -Path $TmpDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
