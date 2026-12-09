#!/usr/bin/env bash
# Checks a release bundle directory (target/aarch64-apple-darwin/release/bundle):
# the app in macos/, the app inside the update archive beside it, and the DMG in
# dmg/, and with --notarized the notarization of each. SIGNING_IDENTITY must be
# "Developer ID Application: <name> (<team id>)", and every signature must come
# from a Developer ID Application certificate of that team. Runs every check,
# prints each result, and exits 1 if any check failed.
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
app="$bundle_dir/macos/Switchboard.app"
archive="$bundle_dir/macos/Switchboard.app.tar.gz"
dmg="$bundle_dir/dmg/Switchboard_${version}_aarch64.dmg"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
failures=0

ok() { echo "ok   $1"; }
fail() {
  echo "FAIL $1"
  failures=$((failures + 1))
}

team=$(sed -n 's/^Developer ID Application: .* (\([A-Z0-9]\{10\}\))$/\1/p' <<<"${SIGNING_IDENTITY:-}")
if [[ -n $team ]]; then
  ok "SIGNING_IDENTITY names a Developer ID Application certificate of team $team"
else
  fail "SIGNING_IDENTITY is not 'Developer ID Application: <name> (<team id>)'"
fi

# Apple's requirement for code signed with a Developer ID Application
# certificate of the team (technote TN3127). The space after -R matters: in
# -R='=...' codesign reads the second "=" as part of the requirement.
check_developer_id() {
  local code=$1 label=$2
  if [[ -z $team ]]; then
    fail "$label: no team id to check its signing certificate against"
  elif codesign --verify --strict -R "=anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"$team\"" "$code" 2>"$tmp/err"; then
    ok "$label: is signed with a Developer ID Application certificate of team $team"
  else
    fail "$label: is not signed with a Developer ID Application certificate of team $team: $(tr '\n' ' ' <"$tmp/err")"
  fi
}

check_verifies() {
  local code=$1 label=$2
  if codesign --verify --deep --strict "$code" 2>"$tmp/err"; then
    ok "$label: passes codesign --verify --deep --strict"
  else
    fail "$label: fails codesign --verify --deep --strict: $(tr '\n' ' ' <"$tmp/err")"
  fi
}

# The code hash does not cover file modes, so a main executable that lost its
# execute permission still verifies.
check_executable() {
  local code=$1 label=$2 executable path archs
  executable=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$code/Contents/Info.plist" 2>/dev/null)
  path="$code/Contents/MacOS/$executable"
  if [[ -n $executable && -f $path && ! -L $path && -x $path ]]; then
    ok "$label: executable is a regular file with execute permission"
  else
    fail "$label: executable '$path' is not a regular file with execute permission"
  fi
  archs=$(lipo -archs "$path" 2>/dev/null)
  if [[ $archs == arm64 ]]; then
    ok "$label: executable is arm64 only"
  else
    fail "$label: executable architectures are '$archs', expected arm64"
  fi
}

check_stapled() {
  local code=$1 label=$2
  if xcrun stapler validate "$code" >"$tmp/out" 2>&1; then
    ok "$label: has a stapled notarization ticket"
  else
    fail "$label: stapler validate fails on $code: $(tr '\n' ' ' <"$tmp/out")"
  fi
}

cdhash() { codesign -dvvv "$1" 2>&1 | sed -n 's/^CDHash=//p'; }

# The app.
if [[ ! -d $app ]]; then
  fail "app: $app does not exist"
else
  check_verifies "$app" "app"
  check_developer_id "$app" "app"

  # The designated requirement is what Keychain stores to recognize the app
  # across updates. codesign prefixes an implicit one, the usual kind, with "# ".
  requirement=$(codesign -d -r- "$app" 2>/dev/null | sed -n 's/^\(# \)\{0,1\}designated => //p')
  if [[ -z $requirement ]]; then
    fail "app: has no designated requirement"
  elif [[ $requirement == *cdhash* ]]; then
    fail "app: is signed ad hoc, its designated requirement is $requirement"
  else
    ok "app: has a designated requirement that is not a cdhash"
  fi

  details=$(codesign -dv "$app" 2>&1)
  got_identifier=$(sed -n 's/^Identifier=//p' <<<"$details")
  got_team=$(sed -n 's/^TeamIdentifier=//p' <<<"$details")
  flags=$(sed -n 's/.*flags=0x[0-9a-f]*(\([^)]*\)).*/\1/p' <<<"$details")
  if [[ $got_identifier == "$identifier" ]]; then
    ok "app: identifier is $identifier"
  else
    fail "app: identifier is '$got_identifier', expected $identifier"
  fi
  if [[ -n $team && $got_team == "$team" ]]; then
    ok "app: team is $team"
  else
    fail "app: team is '$got_team', expected '${team:-a team id from SIGNING_IDENTITY}'"
  fi
  if [[ ,$flags, == *,runtime,* ]]; then
    ok "app: is signed with the hardened runtime"
  else
    fail "app: is not signed with the hardened runtime, its flags are '$flags'"
  fi

  codesign -d --entitlements - --xml "$app" >"$tmp/entitlements.plist" 2>/dev/null
  if [[ $(plutil -extract 'com\.apple\.security\.automation\.apple-events' raw -expect bool -o - "$tmp/entitlements.plist" 2>/dev/null) == true ]]; then
    ok "app: has the com.apple.security.automation.apple-events entitlement as the boolean true"
  else
    fail "app: lacks the com.apple.security.automation.apple-events entitlement as the boolean true"
  fi

  check_executable "$app" "app"

  short_version=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app/Contents/Info.plist" 2>/dev/null)
  if [[ $short_version == "$version" ]]; then
    ok "app: CFBundleShortVersionString is the workspace version $version"
  else
    fail "app: CFBundleShortVersionString is '$short_version', the workspace version is $version"
  fi

  if $notarized; then
    assessment=$(spctl -a -vv "$app" 2>&1)
    status=$?
    if [[ $status -eq 0 && $assessment == *"source=Notarized Developer ID"* ]]; then
      ok "app: spctl reports source=Notarized Developer ID"
    else
      fail "app: spctl does not report source=Notarized Developer ID: $(tr '\n' ' ' <<<"$assessment")"
    fi
    check_stapled "$app" "app"
  fi
fi

# The app inside the update archive, which installed copies update to. A
# matching code hash proves the same executable, Info.plist, resources,
# entitlements, identifier, team, flags, and designated requirement as the app
# above, so those are not checked again. The hash covers neither the
# certificate that signed it, the stapled ticket, nor file types and modes, and
# covers only the arm64 code of the executable, so an added Intel slice keeps
# the same hash.
extracted="$tmp/archive/Switchboard.app"
if [[ ! -f $archive ]]; then
  fail "update archive: $archive does not exist"
elif ! mkdir "$tmp/archive" || ! tar -xzf "$archive" -C "$tmp/archive" 2>"$tmp/err"; then
  fail "update archive: tar cannot extract $archive: $(tr '\n' ' ' <"$tmp/err")"
else
  # Byte order, so that one archive gives the same message in every locale.
  roots=$(tar -tzf "$archive" | sed 's|/.*||' | LC_ALL=C sort -u | tr '\n' ' ')
  if [[ $roots == "Switchboard.app " ]]; then
    ok "update archive: holds only Switchboard.app at its top level"
  else
    fail "update archive: its top level holds '${roots% }', expected only Switchboard.app"
  fi
  if [[ -L $extracted ]]; then
    fail "update archive: its Switchboard.app is a symbolic link, not a directory"
  elif [[ ! -d $extracted ]]; then
    fail "update archive: holds no Switchboard.app"
  else
    check_verifies "$extracted" "update archive"
    check_developer_id "$extracted" "update archive"
    app_hash=$(cdhash "$app")
    archive_hash=$(cdhash "$extracted")
    if [[ -n $app_hash && $archive_hash == "$app_hash" ]]; then
      ok "update archive: its app has the same code hash as the app, $app_hash"
    else
      fail "update archive: its app's code hash is '$archive_hash', the app's is '$app_hash'"
    fi
    check_executable "$extracted" "update archive"
    if $notarized; then
      check_stapled "$extracted" "update archive"
    fi
  fi
fi

# The DMG.
if [[ ! -f $dmg ]]; then
  fail "DMG: $dmg does not exist"
else
  if codesign --verify --strict "$dmg" 2>"$tmp/err"; then
    ok "DMG: passes codesign --verify --strict"
  else
    fail "DMG: fails codesign --verify --strict: $(tr '\n' ' ' <"$tmp/err")"
  fi
  check_developer_id "$dmg" "DMG"
  if $notarized; then
    check_stapled "$dmg" "DMG"
  fi
fi

if ((failures > 0)); then
  echo "$failures check(s) failed"
  exit 1
fi
echo "all release checks passed"
