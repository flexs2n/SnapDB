#!/usr/bin/env sh
set -eu

REPO="${SNAPDB_REPO:-flexs2n/SnapDB}"
INSTALL_DIR="${SNAPDB_INSTALL_DIR:-$HOME/.local/bin}"
REQUESTED_VERSION="${SNAPDB_VERSION:-latest}"
DOWNLOAD_BASE="${SNAPDB_DOWNLOAD_BASE:-}"

need_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        printf 'error: required command not found: %s\n' "$1" >&2
        exit 1
    fi
}

fetch() {
    url="$1"
    dest="$2"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "$url" -o "$dest"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$dest" "$url"
    else
        printf 'error: curl or wget is required to download SnapDB\n' >&2
        exit 1
    fi
}

detect_target() {
    os="$(uname -s)"
    arch="$(uname -m)"

    case "$os" in
        Linux) os_part="unknown-linux-gnu" ;;
        Darwin) os_part="apple-darwin" ;;
        *)
            printf 'error: unsupported operating system: %s\n' "$os" >&2
            exit 1
            ;;
    esac

    case "$arch" in
        x86_64|amd64) arch_part="x86_64" ;;
        aarch64|arm64) arch_part="aarch64" ;;
        *)
            printf 'error: unsupported architecture: %s\n' "$arch" >&2
            exit 1
            ;;
    esac

    printf '%s-%s' "$arch_part" "$os_part"
}

resolve_tag() {
    if [ "$REQUESTED_VERSION" != "latest" ]; then
        case "$REQUESTED_VERSION" in
            v*) printf '%s' "$REQUESTED_VERSION" ;;
            *) printf 'v%s' "$REQUESTED_VERSION" ;;
        esac
        return
    fi

    if [ -n "$DOWNLOAD_BASE" ]; then
        printf 'error: SNAPDB_VERSION must be set when using SNAPDB_DOWNLOAD_BASE\n' >&2
        exit 1
    fi

    api_json="$TMPDIR/release.json"
    fetch "https://api.github.com/repos/${REPO}/releases/latest" "$api_json"
    tag="$(sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$api_json" | head -n 1)"
    if [ -z "$tag" ]; then
        printf 'error: could not resolve latest release tag for %s\n' "$REPO" >&2
        exit 1
    fi
    printf '%s' "$tag"
}

compute_sha256() {
    file="$1"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$file" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$file" | awk '{print $1}'
    else
        printf 'error: sha256sum or shasum is required to verify download integrity\n' >&2
        exit 1
    fi
}

need_cmd tar
need_cmd awk
need_cmd sed

TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT INT TERM

TARGET="$(detect_target)"
TAG="$(resolve_tag)"
ARCHIVE="snapdb-${TAG}-${TARGET}.tar.gz"

if [ -n "$DOWNLOAD_BASE" ]; then
    BASE_URL="${DOWNLOAD_BASE%/}"
else
    BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"
fi

printf 'Downloading %s...\n' "$ARCHIVE"
fetch "${BASE_URL}/${ARCHIVE}" "$TMPDIR/$ARCHIVE"
fetch "${BASE_URL}/SHA256SUMS.txt" "$TMPDIR/SHA256SUMS.txt"

EXPECTED="$(awk -v f="$ARCHIVE" '$2 == f || $2 == "*" f {print $1; exit}' "$TMPDIR/SHA256SUMS.txt")"
if [ -z "$EXPECTED" ]; then
    printf 'error: checksum entry for %s not found in SHA256SUMS.txt\n' "$ARCHIVE" >&2
    exit 1
fi

ACTUAL="$(compute_sha256 "$TMPDIR/$ARCHIVE")"
if [ "$EXPECTED" != "$ACTUAL" ]; then
    printf 'error: SHA-256 mismatch for %s\n  expected: %s\n  actual:   %s\n' "$ARCHIVE" "$EXPECTED" "$ACTUAL" >&2
    exit 1
fi

tar -xzf "$TMPDIR/$ARCHIVE" -C "$TMPDIR"
BIN_SRC="$TMPDIR/snapdb-${TAG}-${TARGET}/snapdb"
if [ ! -f "$BIN_SRC" ]; then
    printf 'error: expected binary not found inside archive: %s\n' "$BIN_SRC" >&2
    exit 1
fi

mkdir -p "$INSTALL_DIR"
cp "$BIN_SRC" "$INSTALL_DIR/snapdb"
chmod 755 "$INSTALL_DIR/snapdb"

printf 'Installed snapdb %s to %s/snapdb\n' "$TAG" "$INSTALL_DIR"

case ":${PATH}:" in
    *":${INSTALL_DIR}:"*) ;;
    *)
        printf 'Add %s to your PATH:\n  export PATH="%s:$PATH"\n' "$INSTALL_DIR" "$INSTALL_DIR"
        ;;
esac
