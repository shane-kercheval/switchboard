#!/usr/bin/env bash
# Tests for scripts/verify-release.sh, run with the real codesign, lipo, tar,
# spctl, and stapler on small app bundles and a DMG that this test builds and
# signs ad hoc. An ad hoc signature can never pass the Developer ID,
# designated-requirement, and team checks, so every bundle here fails those, and
# each case adds one defect that must fail its own check. A passing run needs a
# Developer ID certificate, so it is checked by hand with `make release-build`.
#
# Run: make test-scripts
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
script="$repo/scripts/verify-release.sh"
entitlements="$repo/desktop/src-tauri/Entitlements.plist"
version=$("$repo/scripts/workspace-version.sh")
other_version=$(awk -F. '{ print $1 "." $2 "." $3 + 1 }' <<<"$version")
dmg_name="Switchboard_${version}_aarch64.dmg"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
out="$tmp/out"
failures=0
team=ABCDE12345
export SIGNING_IDENTITY="Developer ID Application: Test Person ($team)"

pass() { echo "ok   $1"; }
fail_test() {
  echo "FAIL $1: $2"
  sed 's/^/     | /' "$out"
  failures=$((failures + 1))
}

printf 'int main(void) { return 0; }\n' >"$tmp/main.c"
printf 'int main(void) { return 1; }\n' >"$tmp/other.c"
clang -arch arm64 -o "$tmp/arm64" "$tmp/main.c"
clang -arch arm64 -o "$tmp/arm64-other" "$tmp/other.c"
clang -arch x86_64 -o "$tmp/x86_64" "$tmp/main.c"
lipo -create "$tmp/arm64" "$tmp/x86_64" -output "$tmp/universal"

# entitlements_with <value element> writes the Apple events entitlement with that value.
entitlements_with() {
  cat <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>com.apple.security.automation.apple-events</key>
	$1
</dict>
</plist>
EOF
}
entitlements_with '<string>true</string>' >"$tmp/string-entitlement.plist"
entitlements_with '<false/>' >"$tmp/false-entitlement.plist"

# make_app <directory> [executable] [version] [identifier] [entitlements file|none] [runtime|none]
# Writes <directory>/Switchboard.app and signs it ad hoc, by default with the
# hardened runtime and the app's entitlements.
make_app() {
  local app="$1/Switchboard.app" plist sign=(codesign --force -s -)
  mkdir -p "$app/Contents/MacOS"
  cp "${2:-$tmp/arm64}" "$app/Contents/MacOS/switchboard-app"
  plist="$app/Contents/Info.plist"
  plutil -create xml1 "$plist"
  plutil -insert CFBundleExecutable -string switchboard-app "$plist"
  plutil -insert CFBundleIdentifier -string "${4:-com.switchboard.desktop}" "$plist"
  plutil -insert CFBundlePackageType -string APPL "$plist"
  plutil -insert CFBundleShortVersionString -string "${3:-$version}" "$plist"
  [[ ${6:-runtime} == none ]] || sign+=(--options runtime)
  [[ ${5:-$entitlements} == none ]] || sign+=(--entitlements "${5:-$entitlements}")
  "${sign[@]}" "$app" 2>/dev/null
}

# One DMG signed ad hoc and one unsigned. The script checks only the DMG's signature, so its content does not matter.
mkdir "$tmp/dmg-content"
echo content >"$tmp/dmg-content/readme.txt"
hdiutil create -quiet -srcfolder "$tmp/dmg-content" -volname Switchboard -format UDZO -o "$tmp/unsigned.dmg"
cp "$tmp/unsigned.dmg" "$tmp/signed.dmg"
codesign -s - "$tmp/signed.dmg" 2>/dev/null

# A bundle directory laid out as release-bundle writes it, with the same app in
# macos/ and in the update archive, and the signed DMG. Prints its path.
bundle_dir() {
  local dir
  dir=$(mktemp -d "$tmp/bundle.XXXXXX")
  mkdir -p "$dir/macos" "$dir/dmg"
  make_app "$dir/macos" "$@"
  tar -czf "$dir/macos/Switchboard.app.tar.gz" -C "$dir/macos" Switchboard.app
  cp "$tmp/signed.dmg" "$dir/dmg/$dmg_name"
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

not_developer_id="is not signed with a Developer ID Application certificate of team $team"
adhoc_app=("app: $not_developer_id" "app: is signed ad hoc" "app: team is 'not set'")
adhoc_archive=("update archive: $not_developer_id")
adhoc_dmg=("DMG: $not_developer_id")
adhoc=("${adhoc_app[@]}" "${adhoc_archive[@]}" "${adhoc_dmg[@]}")

# expect <name> <bundle dir> [--notarized] -- <expected failures...>
# The script must exit 1 and print exactly these failures, each matched as text within a FAIL line.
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
expect "a well-formed ad hoc bundle fails only the signing-certificate checks" "$good" -- "${adhoc[@]}"

name="a well-formed ad hoc bundle passes every other check"
"$script" "$good" >"$out" 2>&1 || true
if [[ $(grep -c '^ok ' "$out") -eq 14 ]] &&
  grep -qxF "ok   app: is signed with the hardened runtime" "$out" &&
  grep -qxF "ok   app: executable is a regular file with execute permission" "$out" &&
  grep -qxF "ok   update archive: executable is a regular file with execute permission" "$out" &&
  grep -qxF "ok   app: has the com.apple.security.automation.apple-events entitlement as the boolean true" "$out" &&
  grep -qF "ok   update archive: its app has the same code hash as the app, " "$out" &&
  grep -qxF "ok   DMG: passes codesign --verify --strict" "$out"; then
  pass "$name"
else
  fail_test "$name" "expected 14 passing checks"
fi

# A malformed requirement makes codesign exit 1 with a syntax error, which would
# fail a Developer ID signed bundle too, so the failures must come from codesign
# evaluating the requirement.
name="the Developer ID checks fail because the ad hoc signatures do not satisfy the requirement"
if [[ $(grep -F "$not_developer_id" "$out" | grep -cF "code failed to satisfy specified code requirement") -eq 3 ]]; then
  pass "$name"
else
  fail_test "$name" "expected 3 failures from codesign evaluating the requirement"
fi

for identity in "Developer ID Application: Test Person" "Apple Development: Test Person ($team)" "Developer ID Application: Test Person (abcde12345)"; do
  SIGNING_IDENTITY=$identity expect "SIGNING_IDENTITY '$identity' fails" "$good" -- \
    "SIGNING_IDENTITY is not 'Developer ID Application: <name> (<team id>)'" \
    "app: no team id to check its signing certificate against" "app: is signed ad hoc" \
    "app: team is 'not set', expected 'a team id from SIGNING_IDENTITY'" \
    "update archive: no team id to check its signing certificate against" \
    "DMG: no team id to check its signing certificate against"
done

entitlement_failure="app: lacks the com.apple.security.automation.apple-events entitlement as the boolean true"
expect "an app without the Apple events entitlement fails" \
  "$(bundle_dir "$tmp/arm64" "$version" com.switchboard.desktop none)" -- "${adhoc[@]}" "$entitlement_failure"
expect "an app with the Apple events entitlement as a string fails" \
  "$(bundle_dir "$tmp/arm64" "$version" com.switchboard.desktop "$tmp/string-entitlement.plist")" -- \
  "${adhoc[@]}" "$entitlement_failure"
expect "an app with the Apple events entitlement set to false fails" \
  "$(bundle_dir "$tmp/arm64" "$version" com.switchboard.desktop "$tmp/false-entitlement.plist")" -- \
  "${adhoc[@]}" "$entitlement_failure"

expect "an app without the hardened runtime fails" \
  "$(bundle_dir "$tmp/arm64" "$version" com.switchboard.desktop "$entitlements" none)" -- \
  "${adhoc[@]}" "app: is not signed with the hardened runtime"

expect "an app with another identifier fails" \
  "$(bundle_dir "$tmp/arm64" "$version" com.example.other)" -- \
  "${adhoc[@]}" "app: identifier is 'com.example.other'"

expect "an Intel executable fails" "$(bundle_dir "$tmp/x86_64")" -- \
  "${adhoc[@]}" "app: executable architectures are 'x86_64'" "update archive: executable architectures are 'x86_64'"

expect "a universal executable fails" "$(bundle_dir "$tmp/universal")" -- \
  "${adhoc[@]}" "app: executable architectures are 'x86_64 arm64'" "update archive: executable architectures are 'x86_64 arm64'"

expect "another version fails" "$(bundle_dir "$tmp/arm64" "$other_version")" -- \
  "${adhoc[@]}" "app: CFBundleShortVersionString is '$other_version'"

# The code hash does not cover file modes, so only the executable check sees this.
dir=$(bundle_dir)
chmod 644 "$dir/macos/Switchboard.app/Contents/MacOS/switchboard-app"
expect "an app whose executable lacks execute permission fails" "$dir" -- \
  "${adhoc[@]}" "app: executable '$dir/macos/Switchboard.app/Contents/MacOS/switchboard-app' is not a regular file with execute permission"

dir=$(bundle_dir)
plutil -replace CFBundleShortVersionString -string "$version" "$dir/macos/Switchboard.app/Contents/Info.plist"
printf '<!-- changed after signing -->\n' >>"$dir/macos/Switchboard.app/Contents/Info.plist"
expect "an app changed after signing fails codesign --verify" "$dir" -- \
  "${adhoc[@]}" "app: fails codesign --verify --deep --strict"

# The archive's app is checked through its code hash, so each difference the
# script does not check field by field must change the hash.
archive_differs() {
  local name=$1 dir
  shift
  dir=$(bundle_dir)
  replace_archive "$dir" "$@"
  expect "an update archive whose app $name fails the code hash check" "$dir" -- \
    "${adhoc[@]}" "update archive: its app's code hash is"
}
archive_differs "has another executable of the same version" "$tmp/arm64-other"
archive_differs "has another version" "$tmp/arm64" "$other_version"
archive_differs "has another identifier" "$tmp/arm64" "$version" com.example.other
archive_differs "lacks the Apple events entitlement" "$tmp/arm64" "$version" com.switchboard.desktop none
archive_differs "has the Apple events entitlement as a string" "$tmp/arm64" "$version" com.switchboard.desktop "$tmp/string-entitlement.plist"
archive_differs "lacks the hardened runtime" "$tmp/arm64" "$version" com.switchboard.desktop "$entitlements" none

# The code hash covers only the arm64 code, so an added Intel slice keeps it.
dir=$(bundle_dir)
replace_archive "$dir" "$tmp/universal"
expect "an update archive whose app gains an Intel slice fails only the architecture check" "$dir" -- \
  "${adhoc[@]}" "update archive: executable architectures are 'x86_64 arm64'"

dir=$(bundle_dir)
mkdir "$tmp/changed"
tar -xzf "$dir/macos/Switchboard.app.tar.gz" -C "$tmp/changed"
printf '<!-- changed after signing -->\n' >>"$tmp/changed/Switchboard.app/Contents/Info.plist"
tar -czf "$dir/macos/Switchboard.app.tar.gz" -C "$tmp/changed" Switchboard.app
expect "an update archive whose app changed after signing fails codesign --verify" "$dir" -- \
  "${adhoc[@]}" "update archive: fails codesign --verify --deep --strict"

# repack_archive <bundle dir> <command run in the extracted copy's directory>
repack_archive() {
  local dir=$1 copy
  copy=$(mktemp -d "$tmp/repack.XXXXXX")
  tar -xzf "$dir/macos/Switchboard.app.tar.gz" -C "$copy"
  (cd "$copy" && eval "$2")
  tar -czf "$dir/macos/Switchboard.app.tar.gz" -C "$copy" Switchboard.app
}

dir=$(bundle_dir)
repack_archive "$dir" 'chmod 644 Switchboard.app/Contents/MacOS/switchboard-app'
expect "an update archive whose executable lacks execute permission fails only the executable check" "$dir" -- \
  "${adhoc[@]}" "update archive: executable '"

dir=$(bundle_dir)
cp "$dir/macos/Switchboard.app/Contents/MacOS/switchboard-app" "$dir/elsewhere"
repack_archive "$dir" "rm Switchboard.app/Contents/MacOS/switchboard-app && ln -s '$dir/elsewhere' Switchboard.app/Contents/MacOS/switchboard-app"
expect "an update archive whose executable is a symbolic link fails" "$dir" -- \
  "${adhoc[@]}" "update archive: fails codesign --verify --deep --strict" "update archive: executable '"

# Every other check would pass on the bundle's own app, which the link points to.
dir=$(bundle_dir)
link=$(mktemp -d "$tmp/link.XXXXXX")
ln -s "$dir/macos/Switchboard.app" "$link/Switchboard.app"
tar -czf "$dir/macos/Switchboard.app.tar.gz" -C "$link" Switchboard.app
expect "an update archive whose Switchboard.app is a symbolic link fails" "$dir" -- \
  "${adhoc_app[@]}" "${adhoc_dmg[@]}" "update archive: its Switchboard.app is a symbolic link, not a directory"

# tar lists the entries in the order they were added, and a locale such as
# en_US.UTF-8 sorts extra.txt before Switchboard.app where C does not.
for first in Switchboard.app extra.txt; do
  if [[ $first == extra.txt ]]; then second=Switchboard.app; else second=extra.txt; fi
  dir=$(bundle_dir)
  echo extra >"$dir/macos/extra.txt"
  tar -czf "$dir/macos/Switchboard.app.tar.gz" -C "$dir/macos" "$first" "$second"
  for locale in C en_US.UTF-8; do
    LC_ALL=$locale expect "an update archive with another top-level entry, $first written first, fails with LC_ALL=$locale" "$dir" -- \
      "${adhoc[@]}" "update archive: its top level holds 'Switchboard.app extra.txt', expected only Switchboard.app"
  done
done

dir=$(bundle_dir)
mv "$dir/macos/Switchboard.app" "$dir/macos/Other.app"
tar -czf "$dir/macos/Switchboard.app.tar.gz" -C "$dir/macos" Other.app
mv "$dir/macos/Other.app" "$dir/macos/Switchboard.app"
expect "an update archive that holds another app fails" "$dir" -- \
  "${adhoc_app[@]}" "${adhoc_dmg[@]}" "update archive: its top level holds 'Other.app'" \
  "update archive: holds no Switchboard.app"

dir=$(bundle_dir)
echo "not an archive" >"$dir/macos/Switchboard.app.tar.gz"
expect "an update archive tar cannot read fails" "$dir" -- \
  "${adhoc_app[@]}" "${adhoc_dmg[@]}" "update archive: tar cannot extract $dir/macos/Switchboard.app.tar.gz"

dir=$(bundle_dir)
rm "$dir/macos/Switchboard.app.tar.gz"
expect "a missing update archive fails" "$dir" -- \
  "${adhoc_app[@]}" "${adhoc_dmg[@]}" "update archive: $dir/macos/Switchboard.app.tar.gz does not exist"

dir=$(bundle_dir)
rm "$dir/dmg/$dmg_name"
expect "a missing DMG fails" "$dir" -- \
  "${adhoc_app[@]}" "${adhoc_archive[@]}" "DMG: $dir/dmg/$dmg_name does not exist"

dir=$(bundle_dir)
cp "$tmp/unsigned.dmg" "$dir/dmg/$dmg_name"
expect "an unsigned DMG fails" "$dir" -- \
  "${adhoc[@]}" "DMG: fails codesign --verify --strict"

expect "--notarized fails on an app, an update archive, and a DMG without notarization" "$good" --notarized -- \
  "${adhoc[@]}" "app: spctl does not report source=Notarized Developer ID" \
  "app: stapler validate fails on $good/macos/Switchboard.app" \
  "update archive: stapler validate fails on" \
  "DMG: stapler validate fails on $good/dmg/$dmg_name"

name="--notarized runs stapler on the app extracted from the update archive"
if grep -q '^FAIL update archive: stapler validate fails on /.*/archive/Switchboard.app: ' "$out" &&
  ! grep -qF "FAIL update archive: stapler validate fails on $good/" "$out"; then
  pass "$name"
else
  fail_test "$name" "the update archive's stapler check did not name the extracted app"
fi

for args in "$tmp/missing" "" "--notarized"; do
  name="arguments '$args' are a usage error"
  status=0
  # shellcheck disable=SC2086
  "$script" $args >"$out" 2>&1 || status=$?
  if [[ $status -eq 2 ]]; then pass "$name"; else fail_test "$name" "exit status $status, expected 2"; fi
done

if ((failures > 0)); then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all verify-release tests passed"
