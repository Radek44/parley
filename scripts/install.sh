#!/bin/sh
# Installs parley from its GitHub release. The README has the one-line command.
#
# PARLEY_VERSION      release to install, for example v1.2.3 (default: the latest)
# PARLEY_INSTALL_DIR  folder for the program (default: ~/.local/bin)
# PARLEY_REPO         GitHub repository to download from (default: Radek44/parley)
set -eu

fail() {
  echo "error: $1" >&2
  exit 1
}

fail_with_source_build() {
  cat >&2 <<EOF
error: $1

You can build parley from source instead. That needs git, a C compiler and a
current Rust toolchain (https://rustup.rs):

  cargo install --git https://github.com/${REPO} --locked${VERSION:+ --tag ${VERSION}}

Then run \`parley setup\`.
EOF
  exit 1
}

cleanup() {
  if [ -n "$TMP_BIN" ]; then rm -f "$TMP_BIN"; fi
  if [ -n "$TMP_DIR" ]; then rm -rf "$TMP_DIR"; fi
}

# Stops unless the archive has exactly the checksum that the release lists for it.
verify_checksum() {
  curl -fsSL "${BASE_URL}/SHA256SUMS.txt" -o "${TMP_DIR}/SHA256SUMS.txt" ||
    fail "could not download the checksums of ${VERSION}; nothing was installed"
  expected="$(awk -v name="$ARCHIVE" '$2 == name || $2 == "*" name { print $1; exit }' "${TMP_DIR}/SHA256SUMS.txt")"
  [ -n "$expected" ] ||
    fail "SHA256SUMS.txt has no checksum for ${ARCHIVE}; nothing was installed"

  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum <"${TMP_DIR}/${ARCHIVE}")" || actual=""
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 <"${TMP_DIR}/${ARCHIVE}")" || actual=""
  else
    fail "sha256sum or shasum is needed to verify the checksum; nothing was installed"
  fi
  actual="${actual%% *}"
  [ -n "$actual" ] ||
    fail "could not compute the checksum of ${ARCHIVE}; nothing was installed"
  [ "$actual" = "$expected" ] ||
    fail "checksum mismatch for ${ARCHIVE} (expected ${expected}, got ${actual}); nothing was installed"
}

print_next_step() {
  program="${INSTALL_DIR}/parley"
  # Inside double quotes the shell still reads these four characters.
  quoted_dir="$(printf '%s\n' "$INSTALL_DIR" | sed 's/[\\"$`]/\\&/g')"
  case "$program" in
    *[!A-Za-z0-9_./-]*) setup="\"${quoted_dir}/parley\" setup" ;;
    *) setup="${program} setup" ;;
  esac
  case ":${PATH}:" in
    *":${INSTALL_DIR}:"*) on_path=yes ;;
    *) on_path=no ;;
  esac
  found="$(command -v parley 2>/dev/null)" || found=""

  if [ "$on_path" = no ]; then
    echo
    echo "${INSTALL_DIR} is not on your PATH yet."
    print_path_line
  elif [ "$found" = "$program" ]; then
    setup="parley setup"
  else
    echo
    echo "Note: another program called parley comes first on your PATH: ${found}"
  fi
  echo
  echo "Next, connect your coding agents:"
  echo
  echo "  ${setup}"
}

print_path_line() {
  case "${SHELL:-}" in
    */fish)
      echo "Run this once:"
      echo
      echo "  fish_add_path \"${quoted_dir}\""
      return
      ;;
    */zsh) startup_file=".zshrc" ;;
    */bash) if [ "$os" = Darwin ]; then startup_file=".bash_profile"; else startup_file=".bashrc"; fi ;;
    *) startup_file=".profile" ;;
  esac
  echo "Add this line to ~/${startup_file}, then open a new terminal:"
  echo
  echo "  export PATH=\"${quoted_dir}:\$PATH\""
}

main() {
  REPO="${PARLEY_REPO:-Radek44/parley}"
  INSTALL_DIR="${PARLEY_INSTALL_DIR:-$HOME/.local/bin}"
  VERSION="${PARLEY_VERSION:-}"
  TMP_DIR=""
  TMP_BIN=""

  case "$VERSION" in
    '' | v*) ;;
    *) VERSION="v${VERSION}" ;;
  esac

  os="$(uname -s)"
  arch="$(uname -m)"
  case "${os}/${arch}" in
    Darwin/arm64)
      TARGET="aarch64-apple-darwin"
      ;;
    Linux/x86_64)
      TARGET="x86_64-unknown-linux-musl"
      ;;
    *)
      fail_with_source_build "there is no ready-made parley for ${os}/${arch} (only for Darwin/arm64 and Linux/x86_64)"
      ;;
  esac

  command -v curl >/dev/null 2>&1 || fail "curl is required to download parley"

  if [ -z "$VERSION" ]; then
    api_json="$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest")" || api_json=""
    VERSION="$(printf '%s\n' "$api_json" | sed -n 's/.*"tag_name":[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
    [ -n "$VERSION" ] ||
      fail_with_source_build "could not find the latest release of ${REPO} on GitHub"
  fi

  ARCHIVE="parley-${VERSION}-${TARGET}.tar.gz"
  BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"

  trap cleanup EXIT
  trap 'exit 129' HUP
  trap 'exit 130' INT
  trap 'exit 143' TERM
  TMP_DIR="$(mktemp -d)"

  echo "Downloading ${ARCHIVE}..."
  curl -fsSL "${BASE_URL}/${ARCHIVE}" -o "${TMP_DIR}/${ARCHIVE}" ||
    fail "could not download ${BASE_URL}/${ARCHIVE}"
  verify_checksum
  tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "$TMP_DIR" parley

  mkdir -p "$INSTALL_DIR"
  INSTALL_DIR="$(CDPATH='' cd -- "$INSTALL_DIR" && pwd)"
  if [ -d "${INSTALL_DIR}/parley" ]; then
    fail "${INSTALL_DIR}/parley is a folder; nothing was installed"
  fi

  # Install via temp file + atomic rename in target dir (safe for macOS arm64 codesign).
  TMP_BIN="$(mktemp "${INSTALL_DIR}/.parley.tmp.XXXXXX")"
  chmod 755 "${TMP_DIR}/parley"
  mv -f "${TMP_DIR}/parley" "$TMP_BIN"
  installed="$("$TMP_BIN" --version)" ||
    fail "the downloaded parley does not start on this system; nothing was installed"
  mv -f "$TMP_BIN" "${INSTALL_DIR}/parley"
  TMP_BIN=""

  echo "Installed ${installed} to ${INSTALL_DIR}/parley"
  print_next_step
}

# Last line on purpose: a download that was cut off does nothing.
main "$@"
