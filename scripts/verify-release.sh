#!/usr/bin/env bash
# Checks a release bundle directory (target/aarch64-apple-darwin/release/bundle):
# the app in macos/, the app inside the update archive beside it, and, with
# --notarized, the notarization of that app and of the DMG in dmg/. The expected
# team id comes from the parentheses at the end of SIGNING_IDENTITY. Runs every
# check, prints each result, and exits 1 if any check failed.
#
# Usage: SIGNING_IDENTITY='Developer ID Application: <name> (<team id>)' \
#          scripts/verify-release.sh [--notarized] <bundle directory>
set -uo pipefail

usage() {
  echo "usage: SIGNING_IDENTITY='Developer ID Application: <name> (<team id>)' scripts/verify-release.sh [--notarized] <bundle directory>" >&2
  exit 2
}
notarized=false
if [[ ${1:-} == --notarized ]]; then
  notarized=true
  shift
fi
[[ $# -eq 1 && -d $1 ]] || usage
bundle_dir=${1%/}

identifier=com.switchboard.desktop
version=$("$(dirname "$0")/workspace-version.sh") || exit 1
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
plistbuddy=/usr/libexec/PlistBuddy
failures=0

ok() { echo "ok   $1"; }
fail() {
  echo "FAIL $1"
  failures=$((failures + 1))
}

team=$(sed -n 's/.*(\([A-Z0-9]\{10\}\))$/\1/p' <<<"${SIGNING_IDENTITY:-}")
if [[ -n $team ]]; then
  ok "SIGNING_IDENTITY names team $team"
else
  fail "SIGNING_IDENTITY does not end with a team id in parentheses"
fi

# Runs every check on one app bundle. $2 names the bundle in the output.
check_app() {
  local app=$1 label=$2
  if [[ ! -d $app ]]; then
    fail "$label: $app does not exist"
    return
  fi

  if codesign --verify --deep --strict "$app" 2>"$tmp/err"; then
    ok "$label: passes codesign --verify --deep --strict"
  else
    fail "$label: fails codesign --verify --deep --strict: $(tr '\n' ' ' <"$tmp/err")"
  fi

  local requirement
  # codesign prefixes an implicit requirement, the usual kind, with "# ".
  requirement=$(codesign -d -r- "$app" 2>/dev/null | sed -n 's/^\(# \)\{0,1\}designated => //p')
  if [[ -z $requirement ]]; then
    fail "$label: has no designated requirement"
  elif [[ $requirement == *cdhash* ]]; then
    fail "$label: is signed ad hoc, its designated requirement is $requirement"
  else
    ok "$label: has a designated requirement that is not a cdhash"
  fi

  local details got_identifier got_team
  details=$(codesign -dv "$app" 2>&1)
  got_identifier=$(sed -n 's/^Identifier=//p' <<<"$details")
  got_team=$(sed -n 's/^TeamIdentifier=//p' <<<"$details")
  if [[ $got_identifier == "$identifier" ]]; then
    ok "$label: identifier is $identifier"
  else
    fail "$label: identifier is '$got_identifier', expected $identifier"
  fi
  if [[ -n $team && $got_team == "$team" ]]; then
    ok "$label: team is $team"
  else
    fail "$label: team is '$got_team', expected '${team:-a team id from SIGNING_IDENTITY}'"
  fi

  codesign -d --entitlements - --xml "$app" >"$tmp/entitlements.plist" 2>/dev/null
  if [[ $("$plistbuddy" -c 'Print :com.apple.security.automation.apple-events' "$tmp/entitlements.plist" 2>/dev/null) == true ]]; then
    ok "$label: has the com.apple.security.automation.apple-events entitlement"
  else
    fail "$label: lacks the com.apple.security.automation.apple-events entitlement"
  fi

  local plist="$app/Contents/Info.plist" executable archs short_version
  executable=$("$plistbuddy" -c 'Print :CFBundleExecutable' "$plist" 2>/dev/null)
  archs=$(lipo -archs "$app/Contents/MacOS/$executable" 2>/dev/null)
  if [[ $archs == arm64 ]]; then
    ok "$label: executable is arm64 only"
  else
    fail "$label: executable architectures are '$archs', expected arm64"
  fi

  short_version=$("$plistbuddy" -c 'Print :CFBundleShortVersionString' "$plist" 2>/dev/null)
  if [[ $short_version == "$version" ]]; then
    ok "$label: CFBundleShortVersionString is the workspace version $version"
  else
    fail "$label: CFBundleShortVersionString is '$short_version', the workspace version is $version"
  fi
}

app="$bundle_dir/macos/Switchboard.app"
check_app "$app" "app"

archive="$bundle_dir/macos/Switchboard.app.tar.gz"
if [[ ! -f $archive ]]; then
  fail "update archive: $archive does not exist"
elif mkdir "$tmp/archive" && tar -xzf "$archive" -C "$tmp/archive" 2>"$tmp/err"; then
  check_app "$tmp/archive/Switchboard.app" "update archive"
else
  fail "update archive: tar cannot extract $archive: $(tr '\n' ' ' <"$tmp/err")"
fi

if $notarized; then
  assessment=$(spctl -a -vv "$app" 2>&1)
  status=$?
  if [[ $status -eq 0 && $assessment == *"source=Notarized Developer ID"* ]]; then
    ok "app: spctl reports source=Notarized Developer ID"
  else
    fail "app: spctl does not report source=Notarized Developer ID: $(tr '\n' ' ' <<<"$assessment")"
  fi

  dmg="$bundle_dir/dmg/Switchboard_${version}_aarch64.dmg"
  for target in "$app" "$dmg"; do
    if xcrun stapler validate "$target" >"$tmp/out" 2>&1; then
      ok "$(basename "$target"): has a stapled notarization ticket"
    else
      fail "$(basename "$target"): stapler validate fails: $(tr '\n' ' ' <"$tmp/out")"
    fi
  done
fi

if ((failures > 0)); then
  echo "$failures check(s) failed"
  exit 1
fi
echo "all release checks passed"
