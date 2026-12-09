#!/usr/bin/env bash
# Tests for scripts/stage-release-binary.sh, on small programs compiled here.
#
# Run: make test-scripts
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
script="$repo/scripts/stage-release-binary.sh"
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

# The program creates $tmp/ran when it runs, which shows whether the script
# executed it.
printf '#include <stdio.h>\nint main(void) { FILE *f = fopen(MARKER, "w"); if (f) fclose(f); return 0; }\n' >"$tmp/program.c"
clang -arch arm64 -DMARKER="\"$tmp/ran\"" -o "$tmp/arm64" "$tmp/program.c"
clang -arch x86_64 -DMARKER="\"$tmp/ran\"" -o "$tmp/x86_64" "$tmp/program.c"
clang -arch arm64 -DMARKER="\"$tmp/ran\"" -c -o "$tmp/arm64.o" "$tmp/program.c"

# An empty download directory, and a destination whose parent directories do
# not exist yet, as in a fresh checkout.
download() { mktemp -d "$tmp/download.XXXXXX"; }
destination() { echo "$(mktemp -d "$tmp/dest.XXXXXX")/target/aarch64-apple-darwin/release/switchboard-app"; }

# Artifact download leaves the file with mode 644.
name="an arm64 executable is copied with mode 755 and not run"
dir=$(download)
cp "$tmp/arm64" "$dir/switchboard-app"
chmod 644 "$dir/switchboard-app"
dest=$(destination)
rm -f "$tmp/ran"
if ! "$script" "$dir" "$dest" >"$out" 2>&1; then
  fail_test "$name" "script failed"
elif ! cmp -s "$tmp/arm64" "$dest"; then
  fail_test "$name" "the copy differs from the executable"
elif [[ $(stat -f %Lp "$dest") != 755 ]]; then
  fail_test "$name" "the copy has mode $(stat -f %Lp "$dest"), expected 755"
elif [[ -e $tmp/ran ]]; then
  fail_test "$name" "the script ran the executable"
elif ! "$dest" || [[ ! -e $tmp/ran ]]; then
  fail_test "$name" "the copy does not run, so the check for running it proves nothing"
else
  pass "$name"
fi

# expect_fail <name> <download directory> <expected message>
expect_fail() {
  local name=$1 dir=$2 message=$3 dest status=0
  dest=$(destination)
  "$script" "$dir" "$dest" >"$out" 2>&1 || status=$?
  if [[ $status -ne 1 ]]; then
    fail_test "$name" "exit status $status, expected 1"
  elif ! grep -qF -- "$message" "$out"; then
    fail_test "$name" "no '$message'"
  elif [[ -e $dest || -L $dest ]]; then
    fail_test "$name" "the destination was written"
  else
    pass "$name"
  fi
}

dir=$(download)
expect_fail "an empty directory fails" "$dir" "holds 0 entries"

dir=$(download)
cp "$tmp/arm64" "$dir/switchboard-app"
cp "$tmp/arm64" "$dir/switchboard-app-2"
expect_fail "two files fail" "$dir" "holds 2 entries"

dir=$(download)
cp "$tmp/arm64" "$dir/switchboard-app"
touch "$dir/.hidden"
expect_fail "a hidden second file fails" "$dir" "holds 2 entries"

dir=$(download)
cp "$tmp/arm64" "$dir/switchboard"
expect_fail "a file with another name fails" "$dir" "holds no file named switchboard-app"

dir=$(download)
ln -s "$tmp/arm64" "$dir/switchboard-app"
expect_fail "a symbolic link fails" "$dir" "is not a regular file"

dir=$(download)
mkdir "$dir/switchboard-app"
expect_fail "a directory fails" "$dir" "is not a regular file"

dir=$(download)
echo 'not a program' >"$dir/switchboard-app"
expect_fail "a text file fails" "$dir" "not an arm64 executable"

dir=$(download)
cp "$tmp/arm64.o" "$dir/switchboard-app"
expect_fail "an arm64 object file fails" "$dir" "not an arm64 executable"

dir=$(download)
cp "$tmp/x86_64" "$dir/switchboard-app"
expect_fail "an x86_64 executable fails" "$dir" "not an arm64 executable"

expect_fail "a missing directory fails" "$tmp/missing" "is not a directory"

name="a wrong number of arguments prints the usage"
status=0
"$script" "$tmp" >"$out" 2>&1 || status=$?
if [[ $status -eq 2 ]] && grep -qF "usage:" "$out"; then pass "$name"; else fail_test "$name" "exit status $status"; fi

if ((failures > 0)); then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all stage-release-binary tests passed"
