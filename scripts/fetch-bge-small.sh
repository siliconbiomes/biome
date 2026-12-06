#!/bin/sh
set -eu

DEST_DIR="${1:-crates/storage/assets/bge-small}"
GGUF_URL="https://huggingface.co/ggml-org/bge-small-en-v1.5-Q8_0-GGUF/resolve/main/bge-small-en-v1.5-q8_0.gguf"
GGUF_SHA256="f046db1dc724cf4f6f0a0c5917e922823b73eb1d27b8f9a9c2797f7866974804"
TOK_URL="https://huggingface.co/BAAI/bge-small-en-v1.5/resolve/main/tokenizer.json"
TOK_SHA256="d241a60d5e8f04cc1b2b3e9ef7a4921b27bf526d9f6050ab90f9267a1f9e5c66"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf -- "$TMP_DIR"' EXIT INT TERM

mkdir -p -- "$DEST_DIR"

verify_sha256() {
  FILE="$1"
  EXPECTED="$2"
  if command -v sha256sum >/dev/null 2>&1; then
    ACTUAL="$(sha256sum -- "$FILE" | awk '{print tolower($1)}')"
  elif command -v shasum >/dev/null 2>&1; then
    ACTUAL="$(shasum -a 256 -- "$FILE" | awk '{print tolower($1)}')"
  else
    echo "Error: sha256sum or shasum is required" >&2
    return 1
  fi
  [ "$ACTUAL" = "$EXPECTED" ]
}

fetch_checked() {
  OUT="$1"
  URL="$2"
  SHA="$3"
  if [ -f "$OUT" ] && verify_sha256 "$OUT" "$SHA"; then
    return 0
  fi
  TMP="${TMP_DIR}/$(basename -- "$OUT").tmp"
  curl --proto '=https' --proto-redir '=https' --tlsv1.2 --retry 3 --connect-timeout 15 --max-time 300 -fsSL "$URL" -o "$TMP"
  if ! verify_sha256 "$TMP" "$SHA"; then
    rm -f -- "$TMP"
    echo "Error: SHA-256 mismatch for $OUT" >&2
    return 1
  fi
  chmod 0644 -- "$TMP"
  mv -- "$TMP" "$OUT"
}

fetch_checked "$DEST_DIR/bge-small-en-v1.5-q8_0.gguf" "$GGUF_URL" "$GGUF_SHA256"
fetch_checked "$DEST_DIR/tokenizer.json" "$TOK_URL" "$TOK_SHA256"
echo "Verified bge-small-en-v1.5 assets in $DEST_DIR"
