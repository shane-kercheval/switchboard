#!/usr/bin/env bash
# Tests for `make set-version`, run against a one-crate workspace in a temporary
# directory with Cargo offline, so the repository's own manifests never change.
#
# Run: make test-scripts
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
ws="$tmp/ws"
out="$tmp/out"
failures=0
export CARGO_NET_OFFLINE=true

pass() { echo "ok   $1"; }
fail_test() {
  echo "FAIL $1: $2"
  sed 's/^/     | /' "$out"
  failures=$((failures + 1))
}

# Tables before and after [workspace.package] with their own `version` lines,
# which must never change.
manifest() {
  cat <<EOF
[workspace]
members = ["member"]
resolver = "2"

[workspace.metadata.decoy]
version = "7.7.7"

[workspace.package]
version = "$1"
edition = "2021"

[workspace.metadata.after]
version = "8.8.8"
EOF
}

fresh_workspace() {
  rm -rf "$ws"
  mkdir -p "$ws/member/src"
  manifest 0.0.1 >"$ws/Cargo.toml"
  printf '[package]\nname = "member"\nversion.workspace = true\nedition.workspace = true\n' \
    >"$ws/member/Cargo.toml"
  touch "$ws/member/src/lib.rs"
  (cd "$ws" && cargo generate-lockfile -q)
  cp "$ws/Cargo.toml" "$tmp/Cargo.toml.before"
  cp "$ws/Cargo.lock" "$tmp/Cargo.lock.before"
}

# The nested make inherits no flags from a make that runs this test.
set_version() {
  env -u MAKEFLAGS -u MFLAGS make -s -f "$repo/Makefile" -C "$ws" set-version "VERSION=$1" >"$out" 2>&1
}

lock_version() { awk '/^name = "member"$/ { getline; print $3 }' "$ws/Cargo.lock" | tr -d '"'; }

name="a valid version changes only the [workspace.package] line and the lockfile"
fresh_workspace
if ! set_version 1.20.3; then
  fail_test "$name" "make failed"
elif ! diff -u <(manifest 1.20.3) "$ws/Cargo.toml" >>"$out"; then
  fail_test "$name" "manifest differs from the expected text"
elif [[ $(lock_version) != 1.20.3 ]]; then
  fail_test "$name" "Cargo.lock has member at $(lock_version)"
else
  pass "$name"
fi

# '\061.2.3' is 1.2.3 with an octal escape for the 1, which awk -v would decode.
for bad in 1.0.0-rc.1 1.0 01.0.0 1.2.03 "" "1.2.3 " v1.2.3 1.2.3.4 '\061.2.3' "1.2.3
4.5.6"; do
  name="'$bad' is refused and changes nothing"
  fresh_workspace
  if set_version "$bad"; then
    fail_test "$name" "make succeeded"
  elif ! grep -qF "usage: make set-version VERSION=x.y.z" "$out"; then
    fail_test "$name" "no usage message"
  elif ! cmp -s "$ws/Cargo.toml" "$tmp/Cargo.toml.before" ||
    ! cmp -s "$ws/Cargo.lock" "$tmp/Cargo.lock.before"; then
    fail_test "$name" "a file changed"
  else
    pass "$name"
  fi
done

name="a manifest without a [workspace.package] version is refused and left as it was"
fresh_workspace
grep -v '^version = "0.0.1"$' "$tmp/Cargo.toml.before" >"$ws/Cargo.toml"
cp "$ws/Cargo.toml" "$tmp/Cargo.toml.before"
if set_version 1.2.3; then
  fail_test "$name" "make succeeded"
elif ! grep -qF "no version line in [workspace.package]" "$out"; then
  fail_test "$name" "the failure is not named"
elif ! cmp -s "$ws/Cargo.toml" "$tmp/Cargo.toml.before" || [[ -e "$ws/Cargo.toml.tmp" ]]; then
  fail_test "$name" "the manifest changed or a temporary file was left"
else
  pass "$name"
fi

# A second member that the first depends on with a version requirement, which
# Cargo cannot resolve once the workspace version changes.
pin_dependency() {
  mkdir -p "$ws/dep/src"
  printf '[package]\nname = "dep"\nversion.workspace = true\nedition.workspace = true\n' >"$ws/dep/Cargo.toml"
  touch "$ws/dep/src/lib.rs"
  sed -i '' 's/^members = \["member"\]$/members = ["member", "dep"]/' "$ws/Cargo.toml"
  printf '\n[dependencies]\ndep = { version = "0.0.1", path = "../dep" }\n' >>"$ws/member/Cargo.toml"
}

name="when Cargo fails, Cargo.toml and Cargo.lock are put back byte for byte"
fresh_workspace
pin_dependency
(cd "$ws" && cargo generate-lockfile -q)
cp "$ws/Cargo.toml" "$tmp/Cargo.toml.before"
cp "$ws/Cargo.lock" "$tmp/Cargo.lock.before"
mkdir "$tmp/backups"
if TMPDIR="$tmp/backups" set_version 2.0.0; then
  fail_test "$name" "make succeeded"
elif ! grep -qF "Cargo.toml and Cargo.lock are as they were" "$out"; then
  fail_test "$name" "the failure is not named"
elif ! cmp -s "$ws/Cargo.toml" "$tmp/Cargo.toml.before" || ! cmp -s "$ws/Cargo.lock" "$tmp/Cargo.lock.before"; then
  fail_test "$name" "a file changed"
elif [[ -n $(ls -A "$tmp/backups") || -e "$ws/Cargo.toml.tmp" ]]; then
  fail_test "$name" "a backup or temporary file was left"
else
  pass "$name"
fi

name="without Cargo.lock, set-version stops and changes nothing"
fresh_workspace
rm "$ws/Cargo.lock"
if set_version 2.0.0; then
  fail_test "$name" "make succeeded"
elif ! grep -qF "Cargo.lock is missing" "$out"; then
  fail_test "$name" "the failure is not named"
elif ! cmp -s "$ws/Cargo.toml" "$tmp/Cargo.toml.before" || [[ -e "$ws/Cargo.lock" || -e "$ws/Cargo.toml.tmp" ]]; then
  fail_test "$name" "a file changed"
else
  pass "$name"
fi

name="when the backup cannot be made, set-version stops and changes nothing"
fresh_workspace
if TMPDIR="$tmp/missing" set_version 2.0.0; then
  fail_test "$name" "make succeeded"
elif ! grep -qF "cannot back up Cargo.toml and Cargo.lock, so nothing changed" "$out"; then
  fail_test "$name" "the failure is not named"
elif ! cmp -s "$ws/Cargo.toml" "$tmp/Cargo.toml.before" || ! cmp -s "$ws/Cargo.lock" "$tmp/Cargo.lock.before" ||
  [[ -e "$ws/Cargo.toml.tmp" ]]; then
  fail_test "$name" "a file changed or a temporary file was left"
else
  pass "$name"
fi

name="when copying into the backup fails, set-version stops and removes the backup directory"
fresh_workspace
mkdir "$tmp/copy-backups"
chmod 000 "$ws/Cargo.lock"
if TMPDIR="$tmp/copy-backups" set_version 2.0.0; then
  fail_test "$name" "make succeeded"
elif ! grep -qF "cannot back up Cargo.toml and Cargo.lock, so nothing changed" "$out"; then
  fail_test "$name" "the failure is not named"
elif [[ -n $(ls -A "$tmp/copy-backups") ]]; then
  fail_test "$name" "the backup directory was left in TMPDIR"
elif chmod 644 "$ws/Cargo.lock" && { ! cmp -s "$ws/Cargo.toml" "$tmp/Cargo.toml.before" ||
  ! cmp -s "$ws/Cargo.lock" "$tmp/Cargo.lock.before" || [[ -e "$ws/Cargo.toml.tmp" ]]; }; then
  fail_test "$name" "a file changed or a temporary file was left"
else
  pass "$name"
fi
chmod 644 "$ws/Cargo.lock"

# A cargo that fails after making both files read-only, so the restore cannot write them.
mkdir "$tmp/read-only-cargo"
printf '#!/bin/sh\nchmod 444 Cargo.toml Cargo.lock\nexit 1\n' >"$tmp/read-only-cargo/cargo"
chmod +x "$tmp/read-only-cargo/cargo"
name="when the restore fails, set-version says so"
fresh_workspace
if TMPDIR="$tmp/backups" PATH="$tmp/read-only-cargo:$PATH" set_version 2.0.0; then
  fail_test "$name" "make succeeded"
elif ! grep -qF "restoring Cargo.toml and Cargo.lock from $tmp/backups/set-version." "$out" || grep -qF "are as they were" "$out"; then
  fail_test "$name" "the failed restore is not reported"
else
  pass "$name"
fi
chmod 644 "$ws/Cargo.toml" "$ws/Cargo.lock"

if ((failures > 0)); then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all set-version tests passed"
