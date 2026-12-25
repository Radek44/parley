#!/bin/sh
set -eu

REPO="${PARLEY_REPO:-Radek44/parley}"
INSTALL_DIR="${PARLEY_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${PARLEY_VERSION:-}"

os="$(uname -s)"
arch="$(uname -m)"

case "${os}/${arch}" in
  Darwin/arm64)
    TARGET="aarch64-apple-darwin"
    ;;
  Linux/x86_64)
    TARGET="x86_64-unknown-linux-gnu"
    ;;
  *)
    echo "error: unsupported platform ${os}/${arch} (supported: Darwin/arm64, Linux/x86_64)" >&2
    exit 1
    ;;
esac

if [ -z "$VERSION" ]; then
  if command -v curl >/dev/null 2>&1; then
    api_json="$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest")"
  else
    echo "error: curl is required to download parley" >&2
    exit 1
  fi
  VERSION="$(printf '%s\n' "$api_json" | sed -n 's/.*"tag_name":[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
  if [ -z "$VERSION" ]; then
    echo "error: could not determine latest release tag from ${REPO}" >&2
    exit 1
  fi
fi

ARCHIVE="parley-${VERSION}-${TARGET}.tar.gz"
BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"

TMP_DIR="$(mktemp -d)"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT INT TERM

echo "Downloading ${ARCHIVE} (${VERSION})..."
curl -fsSL "${BASE_URL}/${ARCHIVE}" -o "${TMP_DIR}/${ARCHIVE}"
curl -fsSL "${BASE_URL}/SHA256SUMS.txt" -o "${TMP_DIR}/SHA256SUMS.txt"

expected="$(awk -v name="$ARCHIVE" '$2 == name || $2 == "*" name { print $1; exit }' "${TMP_DIR}/SHA256SUMS.txt")"
if [ -n "$expected" ]; then
  actual=""
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "${TMP_DIR}/${ARCHIVE}" | awk '{ print $1 }')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "${TMP_DIR}/${ARCHIVE}" | awk '{ print $1 }')"
  fi
  if [ -n "$actual" ] && [ "$actual" != "$expected" ]; then
    echo "error: checksum mismatch for ${ARCHIVE} (expected ${expected}, got ${actual})" >&2
    exit 1
  fi
fi

tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "$TMP_DIR"
mkdir -p "$INSTALL_DIR"

# Install via temp file + atomic rename in target dir (safe for macOS arm64 codesign).
TMP_BIN="$(mktemp "${INSTALL_DIR}/.parley.tmp.XXXXXX")"
chmod 755 "${TMP_DIR}/parley"
mv "${TMP_DIR}/parley" "$TMP_BIN"
mv -f "$TMP_BIN" "${INSTALL_DIR}/parley"

echo "Installed parley ${VERSION} to ${INSTALL_DIR}/parley"
"${INSTALL_DIR}/parley" --version || true
