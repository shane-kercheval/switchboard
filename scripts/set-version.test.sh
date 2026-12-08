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

# A table before [workspace.package] with its own `version` line, which must
# never change.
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

set_version() {
  make -s -f "$repo/Makefile" -C "$ws" set-version "VERSION=$1" >"$out" 2>&1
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

for bad in 1.0.0-rc.1 1.0 01.0.0 1.2.03 "" "1.2.3 " v1.2.3 1.2.3.4 "1.2.3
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

if ((failures > 0)); then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all set-version tests passed"
