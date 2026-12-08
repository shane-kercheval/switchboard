#!/usr/bin/env bash
# Verifies an update archive's signature with minisign against the update public
# key in desktop/src-tauri/tauri.release.conf.json. Tauri stores the key and the
# signature as base64 of minisign's text format, so both are decoded first. The
# signature's trusted comment must end with a tab and `version:` followed by the
# workspace version, because an installed app rejects a signature that records
# another version or none.
#
# Usage: scripts/verify-update-signature.sh <Switchboard.app.tar.gz> <Switchboard.app.tar.gz.sig>
set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "usage: scripts/verify-update-signature.sh <update archive> <its .sig file>" >&2
  exit 2
fi
archive=$1
signature=$2
command -v minisign >/dev/null || {
  echo "verify-update-signature.sh needs minisign: brew install minisign" >&2
  exit 1
}

scripts=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

"$scripts/updater-pubkey.sh" >"$tmp/update.pub"
version=$("$scripts/workspace-version.sh")
base64 --decode <"$signature" >"$tmp/update.minisig" 2>/dev/null || {
  echo "FAIL $signature is not base64" >&2
  exit 1
}

if ! comment=$(minisign -V -Q -p "$tmp/update.pub" -m "$archive" -x "$tmp/update.minisig" 2>"$tmp/err"); then
  echo "FAIL the signature does not verify against the update public key" >&2
  sed 's/^/     /' "$tmp/err" >&2
  exit 1
fi

expected=$'\t'"version:$version"
if [[ $comment != *"$expected" ]]; then
  echo "FAIL the signature's trusted comment does not end with a tab and version:$version" >&2
  printf '     trusted comment: %q\n' "$comment" >&2
  exit 1
fi
echo "ok   the signature verifies against the update public key and records version $version"
