#!/usr/bin/env sh
# VibeBridge — Boomer-Proof 1-Line Installer (Linux x86_64 & macOS Apple Silicon)
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/buckster123/VibeBridge/main/scripts/install.sh | sh
#
# Optional environment overrides:
#   VIBEBRIDGE_VERSION=v0.5.0      Pin a specific release tag (default: latest)
#   VIBEBRIDGE_INSTALL_DIR=...     Destination directory (default: $HOME/.local/bin)
#   VIBEBRIDGE_SKIP_SETUP=1        Skip launching `vibebridge setup` after install

set -eu

REPO="${VIBEBRIDGE_REPO:-buckster123/VibeBridge}"
VERSION="${VIBEBRIDGE_VERSION:-latest}"
INSTALL_DIR="${VIBEBRIDGE_INSTALL_DIR:-$HOME/.local/bin}"
SKIP_SETUP="${VIBEBRIDGE_SKIP_SETUP:-0}"

say() {
    printf '%s\n' "$*"
}

warn() {
    printf 'WARNING: %s\n' "$*" >&2
}

err() {
    printf 'ERROR: %s\n' "$*" >&2
    exit 1
}

need_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        err "required command '$1' not found — please install it and re-run."
    fi
}

download() {
    url="$1"
    dest="$2"
    if command -v curl >/dev/null 2>&1; then
        curl -fLsS --retry 2 --connect-timeout 15 "$url" -o "$dest"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$dest" "$url"
    else
        err "neither 'curl' nor 'wget' is installed. Install curl and re-run."
    fi
}

verify_sha256() {
    archive_path="$1"
    sha_path="$2"
    expected="$(awk '{print $1}' "$sha_path")"
    if [ -z "$expected" ]; then
        err "checksum file is empty or invalid: $sha_path"
    fi

    if command -v sha256sum >/dev/null 2>&1; then
        actual="$(sha256sum "$archive_path" | awk '{print $1}')"
    elif command -v shasum >/dev/null 2>&1; then
        actual="$(shasum -a 256 "$archive_path" | awk '{print $1}')"
    else
        warn "neither 'sha256sum' nor 'shasum' found — skipping checksum verification."
        return 0
    fi

    if [ "$actual" != "$expected" ]; then
        err "SHA-256 verification FAILED!\n  expected: $expected\n  actual:   $actual"
    fi
}

main() {
    say "╔══════════════════════════════════════════════════════════════════════╗"
    say "║  🪞 VibeBridge Installer — Single-Binary Rust ACP & Voice Companion  ║"
    say "╚══════════════════════════════════════════════════════════════════════╝"
    say ""

    OS="$(uname -s 2>/dev/null || echo unknown)"
    ARCH="$(uname -m 2>/dev/null || echo unknown)"

    case "${OS}:${ARCH}" in
        Linux:x86_64|Linux:amd64)
            TARGET="x86_64-unknown-linux-gnu"
            ;;
        Darwin:arm64|Darwin:aarch64)
            TARGET="aarch64-apple-darwin"
            ;;
        *)
            say "Detected platform: ${OS} (${ARCH})"
            say ""
            say "Prebuilt binaries currently ship for Linux x86_64, macOS Apple Silicon (arm64), and Windows 11 x64."
            say "On Windows PowerShell, run:"
            say "  irm https://raw.githubusercontent.com/${REPO}/main/scripts/install.ps1 | iex"
            say ""
            say "On other Unix architectures (e.g. Linux ARM64 or Intel Mac), build directly from source with Rust:"
            say "  cargo install --git https://github.com/${REPO} vibebridge-cli"
            if ! command -v cargo >/dev/null 2>&1; then
                say "  (Install Rust first from https://rustup.rs)"
            fi
            exit 1
            ;;
    esac

    need_cmd tar

    ASSET="vibebridge-${TARGET}.tar.gz"
    if [ "$VERSION" = "latest" ]; then
        BASE_URL="https://github.com/${REPO}/releases/latest/download"
    else
        BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
    fi

    TMP_DIR="$(mktemp -d 2>/dev/null || mktemp -d -t vibebridge)"
    trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

    ARCHIVE="${TMP_DIR}/${ASSET}"
    SHA_FILE="${TMP_DIR}/${ASSET}.sha256"

    say "Downloading ${ASSET} (${VERSION}) from github.com/${REPO}..."
    if ! download "${BASE_URL}/${ASSET}" "$ARCHIVE"; then
        say ""
        warn "Could not download prebuilt release ${BASE_URL}/${ASSET}."
        say "If this platform binary is not yet attached to ${VERSION} or you are offline, build from source:"
        say "  cargo install --git https://github.com/${REPO} vibebridge-cli"
        exit 1
    fi

    if download "${BASE_URL}/${ASSET}.sha256" "$SHA_FILE"; then
        verify_sha256 "$ARCHIVE" "$SHA_FILE"
        say "✅ SHA-256 checksum verified."
    else
        warn "Checksum file ${ASSET}.sha256 not found for this release — continuing cautiously."
    fi

    tar -xzf "$ARCHIVE" -C "$TMP_DIR"
    if [ ! -f "${TMP_DIR}/vibebridge" ]; then
        err "release archive did not contain 'vibebridge' binary."
    fi

    mkdir -p "$INSTALL_DIR"
    cp "${TMP_DIR}/vibebridge" "${INSTALL_DIR}/vibebridge"
    chmod 0755 "${INSTALL_DIR}/vibebridge"
    INSTALLED_BIN="${INSTALL_DIR}/vibebridge"

    say "✅ Installed VibeBridge to ${INSTALLED_BIN}"
    say ""

    # Honest system dependency checks (NEVER runs sudo silently!).
    if ! command -v git >/dev/null 2>&1; then
        warn "'git' was not found on PATH — Shadow Git checkpoints require git."
        if [ "$OS" = "Darwin" ]; then
            say "  macOS: xcode-select --install"
        else
            say "  Ubuntu/Debian: sudo apt install git"
        fi
    fi

    if [ "$OS" = "Linux" ]; then
        if ! command -v pw-record >/dev/null 2>&1 && ! command -v arecord >/dev/null 2>&1; then
            warn "Neither PipeWire ('pw-record') nor ALSA ('arecord') CLI tools were found."
            say "  For live voice mode on Ubuntu/Debian: sudo apt install pipewire-utils"
            say "  (Text ACP wrapping via 'vibebridge wrap -- agy acp' still works with zero audio tools!)"
        fi
    fi

    case ":${PATH:-}:" in
        *":${INSTALL_DIR}:"*)
            ;;
        *)
            say ""
            say "NOTE: ${INSTALL_DIR} is not in your current PATH."
            if [ "$OS" = "Darwin" ]; then
                say "Add it once for zsh so you can run 'vibebridge' from any terminal:"
                say "  echo 'export PATH=\"\$HOME/.local/bin:\$PATH\"' >> ~/.zshrc && export PATH=\"\$HOME/.local/bin:\$PATH\""
            else
                say "Add it once so you can run 'vibebridge' from any terminal:"
                say "  echo 'export PATH=\"\$HOME/.local/bin:\$PATH\"' >> ~/.bashrc && export PATH=\"\$HOME/.local/bin:\$PATH\""
            fi
            ;;
    esac

    if [ "$SKIP_SETUP" = "1" ]; then
        say ""
        say "Done! Run '${INSTALLED_BIN} setup' (or '${INSTALLED_BIN} setup --gui') whenever you are ready."
        return 0
    fi

    say ""
    if [ -r /dev/tty ] && [ -t 1 ]; then
        say "Launching VibeBridge onboarding wizard..."
        "$INSTALLED_BIN" setup </dev/tty
    else
        say "Running non-interactive environment check..."
        "$INSTALLED_BIN" setup --check
    fi
}

main "$@"
