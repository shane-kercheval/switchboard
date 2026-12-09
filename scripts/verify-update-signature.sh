#!/usr/bin/env bash
# Verifies an update archive's signature with scripts/minisign-verify.mjs,
# which needs only Node, against the update public key in
# desktop/src-tauri/tauri.release.conf.json or, with --pubkey, the key in a .pub
# file, such as the previous key for the release that rotates keys. Tauri
# stores the key and the signature as base64 of minisign's text format, and the
# installed updater decodes both strictly, so the .sig file must be canonical
# base64 on one line; it is compared as bytes, because shell command
# substitution drops trailing newlines. The updater reads the signed version
# from the first `version:` field of the trusted comment, and that field must
# equal the workspace version.
#
# Usage: scripts/verify-update-signature.sh [--pubkey <.pub file>] <Switchboard.app.tar.gz> <Switchboard.app.tar.gz.sig>
set -euo pipefail

usage() {
  echo "usage: scripts/verify-update-signature.sh [--pubkey <.pub file>] <update archive> <its .sig file>" >&2
  exit 2
}
key_source=()
if [[ ${1:-} == --pubkey ]]; then
  [[ $# -ge 2 ]] || usage
  key_source=(--pub "$2")
  shift 2
fi
[[ $# -eq 2 ]] || usage
archive=$1
signature=$2
command -v node >/dev/null || {
  echo "verify-update-signature.sh needs node on PATH" >&2
  exit 1
}

scripts=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

"$scripts/updater-pubkey.sh" ${key_source[@]+"${key_source[@]}"} >"$tmp/update.pub"
version=$("$scripts/workspace-version.sh")

# Canonical: decoding and re-encoding gives back the file's bytes. macOS base64
# writes one line and a newline; Tauri writes the .sig without the newline.
if [[ ! -s $signature ]] ||
  ! base64 --decode <"$signature" >"$tmp/update.minisig" 2>/dev/null ||
  ! cmp -s <(cat "$signature" && echo) <(base64 <"$tmp/update.minisig"); then
  echo "FAIL $signature is not base64 on one line, as Tauri writes it and the updater reads it" >&2
  exit 1
fi

if ! node "$scripts/minisign-verify.mjs" "$tmp/update.pub" "$archive" "$tmp/update.minisig" >"$tmp/comment" 2>"$tmp/err"; then
  echo "FAIL the signature does not verify against the update public key" >&2
  sed 's/^/     /' "$tmp/err" >&2
  exit 1
fi

signed=$(awk -F '\t' '{ for (i = 1; i <= NF; i++) if (sub(/^version:/, "", $i)) { print $i; found = 1; exit } } END { exit !found }' "$tmp/comment") || {
  echo "FAIL the signature's trusted comment has no version: field, which the updater requires" >&2
  sed 's/^/     trusted comment: /' "$tmp/comment" >&2
  exit 1
}
if [[ $signed != "$version" ]]; then
  echo "FAIL the signature records version '$signed', and the workspace version is $version" >&2
  sed 's/^/     trusted comment: /' "$tmp/comment" >&2
  exit 1
fi
echo "ok   the signature verifies against the update public key and records version $version"
