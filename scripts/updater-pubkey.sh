#!/usr/bin/env bash
# Prints the update key's public half, decoded from the base64 that Tauri
# stores, and fails unless it is exactly what `tauri signer generate` writes:
# canonical base64 on one line, of two lines of text, an "untrusted comment:"
# line and the base64 of "Ed", an 8-byte key id, and a 32-byte Ed25519 key. The
# installed updater decodes the key strictly, so a release compiled with any
# other text could never accept an update. The encoded key is compared as bytes
# from a file, because shell command substitution drops trailing newlines.
#
# Usage: scripts/updater-pubkey.sh [<config>]     key in plugins.updater.pubkey (default: the release overlay)
#        scripts/updater-pubkey.sh --pub <file>   key in a .pub file that `tauri signer generate` wrote
set -euo pipefail

usage() {
  echo "usage: scripts/updater-pubkey.sh [<config>] | --pub <.pub file>" >&2
  exit 2
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

if [[ ${1:-} == --pub ]]; then
  [[ $# -eq 2 ]] || usage
  source=$2
  invalid() {
    echo "$source holds no valid update public key." >&2
    echo "Use the .pub file that 'tauri signer generate' wrote, unchanged." >&2
    exit 1
  }
  cp "$source" "$tmp/encoded" 2>/dev/null || invalid
else
  [[ $# -le 1 ]] || usage
  source=${1:-"$(cd "$(dirname "$0")/.." && pwd)/desktop/src-tauri/tauri.release.conf.json"}
  invalid() {
    echo "$source holds no valid update public key in plugins.updater.pubkey." >&2
    echo "Put the content of the update key's .pub file there, as 'tauri signer generate' wrote it." >&2
    exit 1
  }
  # With -o <file>, plutil writes the string's bytes and adds no newline.
  plutil -extract plugins.updater.pubkey raw -o "$tmp/encoded" "$source" 2>/dev/null || invalid
fi

[[ -s $tmp/encoded ]] || invalid
base64 --decode <"$tmp/encoded" >"$tmp/decoded" 2>/dev/null || invalid
# Canonical: re-encoding the decoded bytes gives back the same text. macOS base64
# writes one line and a newline.
cmp -s <(cat "$tmp/encoded" && echo) <(base64 <"$tmp/decoded") || invalid

[[ $(wc -l <"$tmp/decoded" | tr -d ' ') == 2 && -z $(tail -c 1 "$tmp/decoded") ]] || invalid
! LC_ALL=C grep -q $'\r' "$tmp/decoded" || invalid
comment=$(sed -n 1p "$tmp/decoded")
key=$(sed -n 2p "$tmp/decoded")
[[ $comment == "untrusted comment: "* ]] || invalid
# 42 bytes are exactly 56 base64 characters with no padding.
[[ $key =~ ^[A-Za-z0-9+/]{56}$ ]] || invalid
[[ $(printf '%s' "$key" | base64 --decode | head -c 2) == Ed ]] || invalid
cat "$tmp/decoded"
