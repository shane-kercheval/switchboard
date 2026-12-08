#!/usr/bin/env bash
# Prints the update key's public half from the release overlay, decoded from the
# base64 that Tauri stores, and fails unless it is minisign public-key text: an
# "untrusted comment:" line, then the base64 of "Ed", an 8-byte key id, and a
# 32-byte Ed25519 key. A release compiled without a valid key could never
# accept an update.
#
# Usage: scripts/updater-pubkey.sh [config]   (default: the release overlay)
set -euo pipefail

config=${1:-"$(cd "$(dirname "$0")/.." && pwd)/desktop/src-tauri/tauri.release.conf.json"}

invalid() {
  echo "$config holds no valid update public key in plugins.updater.pubkey." >&2
  echo "Put the content of the update key's .pub file there, as 'tauri signer generate' wrote it." >&2
  exit 1
}

encoded=$(plutil -extract plugins.updater.pubkey raw -o - "$config" 2>/dev/null) || invalid
decoded=$(printf '%s' "$encoded" | base64 --decode 2>/dev/null) || invalid
comment=$(sed -n 1p <<<"$decoded")
key=$(sed -n 2p <<<"$decoded")
[[ $comment == "untrusted comment: "* ]] || invalid
[[ $(printf '%s' "$key" | base64 --decode 2>/dev/null | wc -c | tr -d ' ') == 42 ]] || invalid
[[ $(printf '%s' "$key" | base64 --decode 2>/dev/null | head -c 2) == Ed ]] || invalid
printf '%s\n' "$decoded"
