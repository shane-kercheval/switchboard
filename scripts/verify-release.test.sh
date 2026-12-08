#!/usr/bin/env bash
# Tests for scripts/verify-release.sh, run with the real codesign, lipo, spctl,
# and stapler on small app bundles that this test compiles and signs ad hoc.
# An ad hoc signature can never pass the designated-requirement and team
# checks, so every bundle here fails those two, and each case adds one defect
# that must fail its own check. A passing run needs a Developer ID certificate,
# so it is checked by hand with `make release-build`.
#
# Run: make test-scripts
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
script="$repo/scripts/verify-release.sh"
entitlements="$repo/desktop/src-tauri/Entitlements.plist"
version=$("$repo/scripts/workspace-version.sh")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
out="$tmp/out"
failures=0
export SIGNING_IDENTITY="Developer ID Application: Test Person (ABCDE12345)"

pass() { echo "ok   $1"; }
fail_test() {
  echo "FAIL $1: $2"
  sed 's/^/     | /' "$out"
  failures=$((failures + 1))
}

printf 'int main(void) { return 0; }\n' >"$tmp/main.c"
clang -arch arm64 -o "$tmp/arm64" "$tmp/main.c"
clang -arch x86_64 -o "$tmp/x86_64" "$tmp/main.c"

# make_app <directory> [executable] [version] [identifier] [entitlements|none]
# Writes <directory>/Switchboard.app and signs it ad hoc with the hardened runtime.
make_app() {
  local app="$1/Switchboard.app" plist
  mkdir -p "$app/Contents/MacOS"
  cp "${2:-$tmp/arm64}" "$app/Contents/MacOS/switchboard-app"
  plist="$app/Contents/Info.plist"
  plutil -create xml1 "$plist"
  plutil -insert CFBundleExecutable -string switchboard-app "$plist"
  plutil -insert CFBundleIdentifier -string "${4:-com.switchboard.desktop}" "$plist"
  plutil -insert CFBundlePackageType -string APPL "$plist"
  plutil -insert CFBundleShortVersionString -string "${3:-$version}" "$plist"
  if [[ ${5:-} == none ]]; then
    codesign --force -s - --options runtime "$app" 2>/dev/null
  else
    codesign --force -s - --options runtime --entitlements "$entitlements" "$app" 2>/dev/null
  fi
}

# A bundle directory laid out as release-bundle writes it, with the same app in
# macos/ and in the update archive. Prints its path.
bundle_dir() {
  local dir
  dir=$(mktemp -d "$tmp/bundle.XXXXXX")
  mkdir -p "$dir/macos" "$dir/dmg"
  make_app "$dir/macos" "$@"
  tar -czf "$dir/macos/Switchboard.app.tar.gz" -C "$dir/macos" Switchboard.app
  echo "$dir"
}

# Replaces the bundle directory's update archive with one built from make_app's arguments.
replace_archive() {
  local dir=$1 other
  shift
  other=$(mktemp -d "$tmp/archive.XXXXXX")
  make_app "$other" "$@"
  tar -czf "$dir/macos/Switchboard.app.tar.gz" -C "$other" Switchboard.app
}

adhoc=("app: is signed ad hoc" "app: team is 'not set'"
  "update archive: is signed ad hoc" "update archive: team is 'not set'")

# expect <name> <bundle dir> [--notarized] -- <expected failure prefixes...>
# The script must exit 1 and print exactly these failures.
expect() {
  local name=$1 dir=$2 flags=()
  shift 2
  while [[ $1 != -- ]]; do
    flags+=("$1")
    shift
  done
  shift
  local status=0
  "$script" ${flags[@]+"${flags[@]}"} "$dir" >"$out" 2>&1 || status=$?
  if [[ $status -ne 1 ]]; then
    fail_test "$name" "exit status $status, expected 1"
    return
  fi
  local prefix
  for prefix in "$@"; do
    if ! grep -qF "FAIL $prefix" "$out"; then
      fail_test "$name" "no failure starting '$prefix'"
      return
    fi
  done
  if [[ $(grep -c '^FAIL' "$out") -ne $# ]]; then
    fail_test "$name" "$(grep -c '^FAIL' "$out") failures, expected $#"
    return
  fi
  pass "$name"
}

good=$(bundle_dir)
expect "a well-formed ad hoc bundle fails only the signature-identity checks" "$good" -- "${adhoc[@]}"

name="a well-formed ad hoc bundle passes every other check"
"$script" "$good" >"$out" 2>&1 || true
if [[ $(grep -c '^ok ' "$out") -eq 11 ]] &&
  grep -qxF "ok   app: has the com.apple.security.automation.apple-events entitlement" "$out" &&
  grep -qxF "ok   update archive: CFBundleShortVersionString is the workspace version $version" "$out"; then
  pass "$name"
else
  fail_test "$name" "expected 11 passing checks"
fi

SIGNING_IDENTITY="Developer ID Application: Test Person" expect \
  "an identity without a team id fails" "$good" -- \
  "SIGNING_IDENTITY does not end with a team id" "app: is signed ad hoc" "app: team is 'not set', expected 'a team id" \
  "update archive: is signed ad hoc" "update archive: team is 'not set', expected 'a team id"

expect "an app without the Apple events entitlement fails" \
  "$(bundle_dir "$tmp/arm64" "$version" com.switchboard.desktop none)" -- \
  "${adhoc[@]}" "app: lacks the com.apple.security.automation.apple-events entitlement" \
  "update archive: lacks the com.apple.security.automation.apple-events entitlement"

expect "an app with another identifier fails" \
  "$(bundle_dir "$tmp/arm64" "$version" com.example.other)" -- \
  "${adhoc[@]}" "app: identifier is 'com.example.other'" "update archive: identifier is 'com.example.other'"

expect "an Intel executable fails" "$(bundle_dir "$tmp/x86_64")" -- \
  "${adhoc[@]}" "app: executable architectures are 'x86_64'" "update archive: executable architectures are 'x86_64'"

lipo -create "$tmp/arm64" "$tmp/x86_64" -output "$tmp/universal"
expect "a universal executable fails" "$(bundle_dir "$tmp/universal")" -- \
  "${adhoc[@]}" "app: executable architectures are" "update archive: executable architectures are"

expect "another version fails" "$(bundle_dir "$tmp/arm64" 99.99.99)" -- \
  "${adhoc[@]}" "app: CFBundleShortVersionString is '99.99.99'" "update archive: CFBundleShortVersionString is '99.99.99'"

dir=$(bundle_dir)
replace_archive "$dir" "$tmp/arm64" 99.99.99 com.switchboard.desktop none
expect "an update archive that holds a different app fails" "$dir" -- \
  "${adhoc[@]}" "update archive: lacks the com.apple.security.automation.apple-events entitlement" \
  "update archive: CFBundleShortVersionString is '99.99.99'"

dir=$(bundle_dir)
plutil -replace CFBundleShortVersionString -string "$version" "$dir/macos/Switchboard.app/Contents/Info.plist"
printf '<!-- changed after signing -->\n' >>"$dir/macos/Switchboard.app/Contents/Info.plist"
expect "an app changed after signing fails codesign --verify" "$dir" -- \
  "${adhoc[@]}" "app: fails codesign --verify --deep --strict"

dir=$(bundle_dir)
rm "$dir/macos/Switchboard.app.tar.gz"
expect "a missing update archive fails" "$dir" -- \
  "app: is signed ad hoc" "app: team is 'not set'" "update archive: $dir/macos/Switchboard.app.tar.gz does not exist"

expect "--notarized fails on an app and a DMG without notarization" "$good" --notarized -- \
  "${adhoc[@]}" "app: spctl does not report source=Notarized Developer ID" \
  "Switchboard.app: stapler validate fails" "Switchboard_${version}_aarch64.dmg: stapler validate fails"

name="a missing bundle directory is a usage error"
status=0
"$script" "$tmp/missing" >"$out" 2>&1 || status=$?
if [[ $status -eq 2 ]]; then pass "$name"; else fail_test "$name" "exit status $status, expected 2"; fi

if ((failures > 0)); then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all verify-release tests passed"
