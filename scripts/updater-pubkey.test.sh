#!/usr/bin/env bash
# Tests for scripts/updater-pubkey.sh. The keys here are made up: the valid one
# has the shape of a minisign public key and an all-zero key value.
#
# Run: make test-scripts
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
script="$repo/scripts/updater-pubkey.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
out="$tmp/out"
failures=0

pass() { echo "ok   $1"; }
fail_test() {
  echo "FAIL $1: $2"
  sed 's/^/     | /' "$out"
  failures=$((failures + 1))
}

# The base64 of "Ed", an 8-byte key id, and a 32-byte key, all zero after "Ed".
zero_key=RWQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA
# The decoded text as `tauri signer generate` writes it: two lines, each ending
# in a newline. Its 114 bytes encode with no padding.
printf 'untrusted comment: minisign public key: 0000000000000000\n%s\n' "$zero_key" >"$tmp/key.txt"
encoded=$(base64 <"$tmp/key.txt")
# A shorter comment makes 79 bytes, which encode with "==" padding.
padded=$(printf 'untrusted comment: xy\n%s\n' "$zero_key" | base64)

# Writes a config whose plugins.updater.pubkey is the JSON string text $1, and
# prints its path.
config() {
  local file
  file=$(mktemp "$tmp/config.XXXXXX")
  printf '{ "plugins": { "updater": { "pubkey": "%s" } } }\n' "$1" >"$file"
  echo "$file"
}

expect_valid() {
  if "$script" "${@:2}" >"$out" 2>&1; then pass "$1"; else fail_test "$1" "script failed"; fi
}

expect_invalid() {
  if "$script" "${@:2}" >"$out" 2>&1; then
    fail_test "$1" "script passed"
  elif ! grep -qF "holds no valid update public key" "$out"; then
    fail_test "$1" "the failure is not named"
  else
    pass "$1"
  fi
}

name="a minisign public key passes and is printed decoded, byte for byte"
if "$script" "$(config "$encoded")" >"$out" 2>&1 && cmp -s "$out" "$tmp/key.txt"; then
  pass "$name"
else
  fail_test "$name" "not accepted, or printed differently"
fi
expect_valid "a key whose base64 ends in padding passes" "$(config "$padded")"
expect_valid "the repository's release overlay holds a valid key" \
  "$repo/desktop/src-tauri/tauri.release.conf.json"

printf '%s' "$encoded" >"$tmp/key.pub"
name="a .pub file given with --pub passes and is printed decoded"
if "$script" --pub "$tmp/key.pub" >"$out" 2>&1 && cmp -s "$out" "$tmp/key.txt"; then
  pass "$name"
else
  fail_test "$name" "not accepted, or printed differently"
fi

expect_invalid "the stand-in text is refused" "$(config REPLACE_WITH_UPDATE_PUBLIC_KEY)"
expect_invalid "an empty key is refused" "$(config "")"
expect_invalid "a key that is not base64 is refused" "$(config 'not base64!')"
expect_invalid "a key with a trailing space is refused" "$(config "$encoded ")"
expect_invalid "a key with a space inside is refused" "$(config "${encoded:0:40} ${encoded:40}")"
expect_invalid "a key that ends in an escaped newline is refused" "$(config "$encoded\\n")"
expect_invalid "a key missing its padding is refused" "$(config "${padded%==}")"
expect_invalid "base64 of other text is refused" \
  "$(config "$(printf 'hello\nworld\n' | base64)")"
expect_invalid "a key value of the wrong length is refused" \
  "$(config "$(printf 'untrusted comment: x\nRWQAAAAA\n' | base64)")"
expect_invalid "a key value with extra padding is refused" \
  "$(config "$(printf 'untrusted comment: x\n%s=\n' "$zero_key" | base64)")"
expect_invalid "a key value of another algorithm is refused" \
  "$(config "$(printf 'untrusted comment: x\n%s\n' "${zero_key/RWQ/AAA}" | base64)")"
expect_invalid "key text with a third line is refused" \
  "$(config "$(printf 'untrusted comment: x\n%s\nmore\n' "$zero_key" | base64)")"
expect_invalid "key text with Windows line endings is refused" \
  "$(config "$(printf 'untrusted comment: x\r\n%s\r\n' "$zero_key" | base64)")"
expect_invalid "a comment line ending in a carriage return is refused" \
  "$(config "$(printf 'untrusted comment: x\r\n%s\n' "$zero_key" | base64)")"
expect_invalid "key text without its final newline is refused" \
  "$(config "$(printf 'untrusted comment: x\n%s' "$zero_key" | base64)")"

file=$(mktemp "$tmp/config.XXXXXX")
echo '{ "bundle": {} }' >"$file"
expect_invalid "a config without plugins.updater.pubkey is refused" "$file"

printf '%s\n' "$encoded" >"$tmp/newline.pub"
expect_invalid "a .pub file with a newline added is refused" --pub "$tmp/newline.pub"
expect_invalid "a missing .pub file is refused" --pub "$tmp/missing.pub"

if ((failures > 0)); then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all updater-pubkey tests passed"
