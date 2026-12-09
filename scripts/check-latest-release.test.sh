#!/usr/bin/env bash
# Tests for scripts/check-latest-release.sh, with a fake curl that serves
# chosen manifests and records every request.
#
# Run: make test-scripts
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
script="$repo/scripts/check-latest-release.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
out="$tmp/out"
failures=0

pass() { echo "ok   $1"; }
fail_test() {
  echo "FAIL $1: $2"
  sed 's/^/     | /' "$out"
  sed 's/^/     curl: /' "$FAKE/requests" 2>/dev/null || true
  failures=$((failures + 1))
}

# The n-th manifest request gets $FAKE/manifest.<n>, or the last one that
# exists, and fails with a 404 when none does. An archive request fails when
# $FAKE/archive-fails exists.
mkdir -p "$tmp/bin"
cat >"$tmp/bin/curl" <<'EOF'
#!/usr/bin/env bash
output= url= location=
while [[ $# -gt 0 ]]; do
  case $1 in
    --output) output=$2; shift ;;
    --max-time) shift ;;
    --location) location=1 ;;
    --*) ;;
    *) url=$1 ;;
  esac
  shift
done
echo "$url location=$location" >>"$FAKE/requests"
if [[ $url == */releases/latest/download/latest.json ]]; then
  n=$(($(cat "$FAKE/count" 2>/dev/null || echo 0) + 1))
  echo "$n" >"$FAKE/count"
  while ((n > 0)) && [[ ! -e $FAKE/manifest.$n ]]; do n=$((n - 1)); done
  if ((n == 0)); then
    echo "curl: (22) The requested URL returned error: 404" >&2
    exit 22
  fi
  cp "$FAKE/manifest.$n" "$output"
else
  if [[ -e $FAKE/archive-fails ]]; then
    echo "curl: (22) The requested URL returned error: 404" >&2
    exit 22
  fi
  echo archive >"$output"
fi
EOF
chmod +x "$tmp/bin/curl"
export FAKE="$tmp/fake"

archive_url=https://github.com/owner/repo/releases/download/v1.3.0/Switchboard.app.tar.gz
manifest() {
  printf '{"version":"%s","pub_date":"2026-12-07T18:00:00Z","platforms":{"darwin-aarch64":{"url":"%s","signature":"c2ln"}}}\n' "$1" "$archive_url"
}
setup() {
  rm -rf "$FAKE"
  mkdir -p "$FAKE"
}
# check [limit]: runs the script for version 1.3.0. Sets status.
check() {
  status=0
  PATH="$tmp/bin:$PATH" CHECK_LATEST_RELEASE_INTERVAL=0 CHECK_LATEST_RELEASE_LIMIT="${1:-0}" \
    "$script" 1.3.0 owner/repo >"$out" 2>&1 || status=$?
}
published_message() {
  grep -qF "The release is published. Do not start the workflow again; give this run's URL to an agent." "$out"
}

setup
manifest 1.3.0 >"$FAKE/manifest.1"
check
name="a manifest that names the version, with an archive that downloads, passes at the first check"
expected="https://github.com/owner/repo/releases/latest/download/latest.json location=1
$archive_url location=1"
if [[ $status -eq 0 ]] && [[ $(cat "$FAKE/requests") == "$expected" ]] && grep -qF "ok   " "$out" && ! grep -q "^wait" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi

setup
manifest 1.2.9 >"$FAKE/manifest.1"
manifest 1.3.0 >"$FAKE/manifest.3"
check 30
name="a manifest that names the previous version and then the new one passes, after a wait"
if [[ $status -eq 0 ]] && [[ $(cat "$FAKE/count") -eq 3 ]] && [[ $(grep -c "^wait" "$out") -eq 1 ]]; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi

setup
manifest 1.2.9 >"$FAKE/manifest.1"
check
name="a manifest that names another version fails, says the release is published, and gives what it received"
if [[ $status -eq 1 ]] && published_message && grep -qF "names version '1.2.9', not 1.3.0" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi

setup
echo "<html>not found</html>" >"$FAKE/manifest.1"
check
name="a manifest that is not JSON fails and prints what it held"
if [[ $status -eq 1 ]] && published_message && grep -qF "could not be read" "$out" && grep -qF "<html>not found</html>" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi

setup
echo '{"version":"1.3.0","platforms":{"darwin-x86_64":{"url":"x"}}}' >"$FAKE/manifest.1"
check
name="a manifest without the darwin-aarch64 entry fails"
if [[ $status -eq 1 ]] && published_message && grep -qF "no platforms.darwin-aarch64.url" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi

setup
manifest 1.3.0 >"$FAKE/manifest.1"
touch "$FAKE/archive-fails"
check
name="a failed archive download fails"
if [[ $status -eq 1 ]] && published_message && grep -qF "the download of its archive, $archive_url, failed" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi

setup
check
name="a failed manifest request fails"
if [[ $status -eq 1 ]] && published_message && grep -qF "returned error: 404" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi

status=0
PATH="$tmp/bin:$PATH" "$script" 1.3.0 >"$out" 2>&1 || status=$?
if [[ $status -eq 2 ]]; then pass "one argument is a usage error"; else fail_test "one argument is a usage error" "exit status $status"; fi

if ((failures > 0)); then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all check-latest-release tests passed"
