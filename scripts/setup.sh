#!/bin/sh
set -eu

DEFAULT_SERVER_URL='__BIOME_SERVER_URL__'
BIOME_SERVER_URL="${BIOME_SERVER_URL:-$DEFAULT_SERVER_URL}"
BIOME_RELEASE_BASE_URL="${BIOME_RELEASE_BASE_URL:-https://github.com/siliconbiomes/biome/releases/latest/download}"
INSTALL_DIR="${BIOME_INSTALL_DIR:-$HOME/.local/bin}"
case "$INSTALL_DIR" in -*) INSTALL_DIR="./$INSTALL_DIR" ;; esac
TMP_DIR="$(mktemp -d)"
trap 'rm -rf -- "$TMP_DIR"' EXIT INT TERM

if [ "$BIOME_SERVER_URL" = "__BIOME_SERVER""_URL__" ]; then
  BIOME_SERVER_URL=""
fi

detect_os() {
  case "$(uname -s)" in
    Linux*) echo "linux" ;;
    Darwin*) echo "darwin" ;;
    *) echo "unknown" ;;
  esac
}

detect_arch() {
  case "$(uname -m)" in
    x86_64|amd64) echo "x86_64" ;;
    arm64|aarch64) echo "aarch64" ;;
    *) echo "unknown" ;;
  esac
}

find_bio_bin() {
  if [ -n "${BIO_BIN:-}" ] && [ -x "$BIO_BIN" ]; then
    echo "$BIO_BIN"
    return 0
  fi
  if [ -x "$INSTALL_DIR/bio" ]; then
    echo "$INSTALL_DIR/bio"
    return 0
  fi
  if command -v bio >/dev/null 2>&1; then
    command -v bio
    return 0
  fi
  return 1
}

verify_checksum_if_available() {
  BIN_FILE="$1"
  BASE_URL="$2"
  ASSET_NAME="$3"
  if [ "${BIOME_SKIP_CHECKSUM:-0}" = "1" ]; then
    return 0
  fi
  SUMS_TMP="${TMP_DIR}/SHA256SUMS.txt"
  if ! curl --proto '=https' --proto-redir '=https' --tlsv1.2 --connect-timeout 15 --max-time 60 -fsSL -o "$SUMS_TMP" -- "${BASE_URL}/SHA256SUMS.txt" 2>/dev/null || [ ! -s "$SUMS_TMP" ]; then
    rm -f -- "$SUMS_TMP"
    echo "Error: failed downloading SHA256SUMS.txt for ${ASSET_NAME} (set BIOME_SKIP_CHECKSUM=1 to override)." >&2
    return 1
  fi
  EXPECTED="$(awk -v f="$ASSET_NAME" '$2 == f || $2 == "*"f { print tolower($1); exit }' "$SUMS_TMP")"
  rm -f -- "$SUMS_TMP"
  if [ -z "$EXPECTED" ]; then
    echo "Error: SHA256SUMS.txt does not contain an entry for ${ASSET_NAME}." >&2
    return 1
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    ACTUAL="$(sha256sum -- "$BIN_FILE" | awk '{print tolower($1)}')"
  elif command -v shasum >/dev/null 2>&1; then
    ACTUAL="$(shasum -a 256 -- "$BIN_FILE" | awk '{print tolower($1)}')"
  else
    echo "Error: sha256sum or shasum is required to verify ${ASSET_NAME}." >&2
    return 1
  fi
  if [ "$ACTUAL" != "$EXPECTED" ]; then
    echo "Error: SHA-256 checksum mismatch for ${ASSET_NAME} (expected ${EXPECTED}, got ${ACTUAL})." >&2
    return 1
  fi
  return 0
}

install_bio_bin() {
  mkdir -p -- "$INSTALL_DIR"
  OS="$(detect_os)"
  ARCH="$(detect_arch)"
  ASSET_NAME="bio-${OS}-${ARCH}"

  if command -v curl >/dev/null 2>&1; then
    TMP_BIN="${TMP_DIR}/${ASSET_NAME}"
    RELEASE_BASE="${BIOME_RELEASE_BASE_URL%/}"
    if curl --proto '=https' --proto-redir '=https' --tlsv1.2 --connect-timeout 15 --max-time 120 -fsSL -o "$TMP_BIN" -- "${RELEASE_BASE}/${ASSET_NAME}" 2>/dev/null && [ -s "$TMP_BIN" ]; then
      if verify_checksum_if_available "$TMP_BIN" "$RELEASE_BASE" "$ASSET_NAME"; then
        STAGED_BIN="${INSTALL_DIR}/.bio.tmp.$$"
        cp -- "$TMP_BIN" "$STAGED_BIN"
        chmod 0755 "$STAGED_BIN"
        mv -f -- "$STAGED_BIN" "$INSTALL_DIR/bio"
        rm -f -- "$TMP_BIN"
        BIO_BIN="$INSTALL_DIR/bio"
        return 0
      fi
    fi
    rm -f -- "$TMP_BIN"
  fi

  if [ "${BIOME_ALLOW_LOCAL_BUILD:-0}" = "1" ] && [ -f "./Cargo.toml" ] && grep -q 'crates/cli' "./Cargo.toml" 2>/dev/null; then
    echo "Building bio CLI from local workspace..." >&2
    if [ -f "./crates/storage/assets/bge-small/bge-small-en-v1.5-q8_0.gguf" ]; then
      cargo build --release --locked --features embedded-bge --bin bio >&2
    else
      cargo build --release --locked --bin bio >&2
    fi
    STAGED_LOCAL="${INSTALL_DIR}/.bio.local.$$"
    cp -- "./target/release/bio" "$STAGED_LOCAL"
    chmod 0755 "$STAGED_LOCAL"
    mv -f -- "$STAGED_LOCAL" "$INSTALL_DIR/bio"
    BIO_BIN="$INSTALL_DIR/bio"
    return 0
  fi

  echo "Error: could not download prebuilt bio binary for ${OS}-${ARCH} from ${BIOME_RELEASE_BASE_URL}." >&2
  echo "Check https://github.com/siliconbiomes/biome/releases for available platforms." >&2
  return 1
}

ensure_install_dir_on_path() {
  case ":$PATH:" in
    *":$INSTALL_DIR:"*) return 0 ;;
  esac
  if [ "$INSTALL_DIR" != "$HOME/.local/bin" ]; then
    echo "Note: add $INSTALL_DIR to your PATH to run 'bio' directly." >&2
    return 0
  fi
  SHELL_NAME="$(basename "${SHELL:-}")"
  RC_FILE=""
  PATH_LINE='export PATH="$HOME/.local/bin:$PATH"'
  case "$SHELL_NAME" in
    zsh) RC_FILE="$HOME/.zshrc" ;;
    bash)
      if [ "$(detect_os)" = "darwin" ] && [ -f "$HOME/.bash_profile" ] && [ ! -f "$HOME/.bashrc" ]; then
        RC_FILE="$HOME/.bash_profile"
      else
        RC_FILE="$HOME/.bashrc"
      fi
      ;;
    fish)
      RC_FILE="$HOME/.config/fish/config.fish"
      PATH_LINE='fish_add_path "$HOME/.local/bin"'
      ;;
    *) RC_FILE="$HOME/.profile" ;;
  esac
  if [ -f "$RC_FILE" ] && grep -F '.local/bin' "$RC_FILE" >/dev/null 2>&1; then
    return 0
  fi
  mkdir -p -- "$(dirname "$RC_FILE")" 2>/dev/null || return 0
  if printf '\n# Biome CLI\n%s\n' "$PATH_LINE" >> "$RC_FILE" 2>/dev/null; then
    echo "Added ~/.local/bin to $RC_FILE (open a new shell or run: source $RC_FILE)" >&2
  fi
}

if ! BIO_BIN="$(find_bio_bin)"; then
  install_bio_bin
fi
ensure_install_dir_on_path
PATH="$INSTALL_DIR:$PATH"
export PATH

IS_NON_INTERACTIVE=0
HAS_SERVER_ARG=0
for arg in "$@"; do
  if [ "$arg" = "--non-interactive" ]; then
    IS_NON_INTERACTIVE=1
  fi
  case "$arg" in
    --server|--server=*) HAS_SERVER_ARG=1 ;;
  esac
done

rm -rf -- "$TMP_DIR"
if [ -n "$BIOME_SERVER_URL" ] && [ "$HAS_SERVER_ARG" -eq 0 ]; then
  if [ "$IS_NON_INTERACTIVE" -eq 0 ] && [ ! -t 0 ] && [ -r /dev/tty ]; then
    exec "$BIO_BIN" "--server=$BIOME_SERVER_URL" setup "$@" < /dev/tty
  else
    exec "$BIO_BIN" "--server=$BIOME_SERVER_URL" setup "$@"
  fi
else
  if [ "$IS_NON_INTERACTIVE" -eq 0 ] && [ ! -t 0 ] && [ -r /dev/tty ]; then
    exec "$BIO_BIN" setup "$@" < /dev/tty
  else
    exec "$BIO_BIN" setup "$@"
  fi
fi
