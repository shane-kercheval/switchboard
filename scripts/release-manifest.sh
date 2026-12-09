#!/usr/bin/env bash
# Prints the update manifest, latest.json, for one release: its version, the URL
# of its update archive, and the archive's signature, which is the .sig file's
# content byte for byte. The URL starts working when the draft is published.
# Each input is checked against the characters it may hold, so the JSON needs
# no escaping, and the .sig file must be base64 on one line, as Tauri writes it
# and the updater decodes it.
#
# Usage: scripts/release-manifest.sh <version> <owner/repository> <Switchboard.app.tar.gz.sig>
set -euo pipefail

usage() {
  echo "usage: scripts/release-manifest.sh <version> <owner/repository> <.sig file>" >&2
  exit 2
}
[[ $# -eq 3 ]] || usage
version=$1
slug=$2
signature=$3

fail() {
  echo "FAIL $1" >&2
  exit 1
}

[[ $version =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] ||
  fail "version '$version' is not three integers with no leading zeros"
[[ $slug =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || fail "'$slug' is not an owner/repository slug"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
# Canonical: decoding and re-encoding gives back the file's bytes. macOS base64
# writes one line and a newline; Tauri writes the .sig without the newline.
if [[ ! -s $signature ]] ||
  ! base64 --decode <"$signature" >"$tmp/decoded" 2>/dev/null ||
  ! cmp -s <(cat "$signature" && echo) <(base64 <"$tmp/decoded"); then
  fail "$signature is not base64 on one line, as Tauri writes it and the updater reads it"
fi

printf '{\n  "version": "%s",\n  "pub_date": "%s",\n  "platforms": {\n    "darwin-aarch64": {\n      "url": "%s",\n      "signature": "%s"\n    }\n  }\n}\n' \
  "$version" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
  "https://github.com/$slug/releases/download/v$version/Switchboard.app.tar.gz" "$(cat "$signature")"
