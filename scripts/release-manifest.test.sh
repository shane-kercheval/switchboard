#!/usr/bin/env bash
# Tests for scripts/release-manifest.sh, on a made-up signature.
#
# Run: make test-scripts
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
script="$repo/scripts/release-manifest.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
out="$tmp/out"
err="$tmp/err"
failures=0

pass() { echo "ok   $1"; }
fail_test() {
  echo "FAIL $1: $2"
  sed 's/^/     | /' "$out" "$err"
  failures=$((failures + 1))
}

# A signature in Tauri's form: base64 of minisign's text, one line, no newline.
# The text is 133 bytes, so the base64 ends in "==" padding.
printf 'untrusted comment: signature from tauri secret key\nRUQ=\ntrusted comment: timestamp:1\tfile:Switchboard.app.tar.gz\tversion:1.2.3\nAAAAA\n' |
  base64 | tr -d '\n' >"$tmp/good.sig"

name="the manifest is JSON with the version, the archive URL, and the signature byte for byte"
if ! "$script" 1.2.3 owner/repo.name "$tmp/good.sig" >"$out" 2>"$err"; then
  fail_test "$name" "script failed"
elif ! node -e '
    const fs = require("fs");
    const [manifest, out] = process.argv.slice(1);
    const m = JSON.parse(fs.readFileSync(manifest, "utf8"));
    const problems = [];
    const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
    if (!same(Object.keys(m), ["version", "pub_date", "platforms"])) problems.push("top-level keys are " + Object.keys(m));
    if (m.version !== "1.2.3") problems.push("version is " + m.version);
    if (!/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$/.test(m.pub_date)) problems.push("pub_date is " + m.pub_date);
    if (!same(Object.keys(m.platforms), ["darwin-aarch64"])) problems.push("platforms are " + Object.keys(m.platforms));
    const p = m.platforms["darwin-aarch64"] || {};
    if (!same(Object.keys(p), ["url", "signature"])) problems.push("platform keys are " + Object.keys(p));
    if (p.url !== "https://github.com/owner/repo.name/releases/download/v1.2.3/Switchboard.app.tar.gz") problems.push("url is " + p.url);
    fs.writeFileSync(out, p.signature ?? "");
    if (problems.length) { console.error(problems.join("\n")); process.exit(1); }
  ' "$out" "$tmp/extracted.sig" 2>>"$err"; then
  fail_test "$name" "the manifest is wrong"
elif ! cmp -s "$tmp/good.sig" "$tmp/extracted.sig"; then
  fail_test "$name" "the manifest's signature differs from the .sig file"
else
  pass "$name"
fi

# expect_fail <name> <expected status> <expected message> <script arguments...>
expect_fail() {
  local name=$1 expected=$2 message=$3 status=0
  shift 3
  "$script" "$@" >"$out" 2>"$err" || status=$?
  if [[ $status -ne $expected ]]; then
    fail_test "$name" "exit status $status, expected $expected"
  elif ! grep -qF -- "$message" "$err"; then
    fail_test "$name" "no '$message'"
  elif [[ -s $out ]]; then
    fail_test "$name" "it printed a manifest"
  else
    pass "$name"
  fi
}

expect_fail "a version with a suffix fails" 1 "is not three integers" 1.2.3-rc.1 owner/repo "$tmp/good.sig"
expect_fail "a version with a leading zero fails" 1 "is not three integers" 1.02.3 owner/repo "$tmp/good.sig"
expect_fail "a slug without a slash fails" 1 "is not an owner/repository slug" 1.2.3 owner "$tmp/good.sig"
expect_fail "a slug with a quote fails" 1 "is not an owner/repository slug" 1.2.3 'owner/re"po' "$tmp/good.sig"
expect_fail "a missing .sig file fails" 1 "is not base64 on one line" 1.2.3 owner/repo "$tmp/missing.sig"

: >"$tmp/empty.sig"
expect_fail "an empty .sig file fails" 1 "is not base64 on one line" 1.2.3 owner/repo "$tmp/empty.sig"

{ cat "$tmp/good.sig" && echo; } >"$tmp/newline.sig"
expect_fail "a .sig file ending in a newline fails" 1 "is not base64 on one line" 1.2.3 owner/repo "$tmp/newline.sig"

base64 --decode <"$tmp/good.sig" | base64 -b 40 >"$tmp/wrapped.sig"
expect_fail "a .sig file on several lines fails" 1 "is not base64 on one line" 1.2.3 owner/repo "$tmp/wrapped.sig"

{ printf '"' && cat "$tmp/good.sig"; } >"$tmp/quote.sig"
expect_fail "a .sig file holding a quote fails" 1 "is not base64 on one line" 1.2.3 owner/repo "$tmp/quote.sig"

expect_fail "a wrong number of arguments prints the usage" 2 "usage:" 1.2.3 owner/repo

if ((failures > 0)); then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all release-manifest tests passed"
