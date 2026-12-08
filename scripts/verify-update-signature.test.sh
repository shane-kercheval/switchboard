#!/usr/bin/env bash
# Tests for scripts/verify-update-signature.sh. A fake minisign on PATH tests the
# script's own rules: the .sig encoding, the key it passes, and the signed
# version, so these cases need no minisign installed. Where an installed
# minisign can generate Ed25519 keys, more cases sign a file with throwaway keys
# and check a valid signature, a wrong key, and a changed archive.
#
# Run: make test-scripts
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
script="$repo/scripts/verify-update-signature.sh"
version=$("$repo/scripts/workspace-version.sh")
other_version=$(awk -F. '{ print $1 "." $2 "." $3 + 1 }' <<<"$version")
real_minisign=$(command -v minisign || true)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
out="$tmp/out"
failures=0
tab=$'\t'

pass() { echo "ok   $1"; }
fail_test() {
  echo "FAIL $1: $2"
  sed 's/^/     | /' "$out"
  failures=$((failures + 1))
}

# The fake copies the key and signature files it is given to $FAKE_DIR, and
# answers with $FAKE_MINISIGN_STATUS and the trusted comment $FAKE_MINISIGN_COMMENT.
mkdir "$tmp/bin" "$tmp/fake"
cat >"$tmp/bin/minisign" <<'EOF'
#!/bin/sh
while [ $# -gt 0 ]; do
  case $1 in
    -p) cp "$2" "$FAKE_DIR/pubkey"; shift 2 ;;
    -x) cp "$2" "$FAKE_DIR/minisig"; shift 2 ;;
    *) shift ;;
  esac
done
touch "$FAKE_DIR/called"
if [ "${FAKE_MINISIGN_STATUS:-0}" != 0 ]; then
  echo "fake minisign: signature verification failed" >&2
  exit "$FAKE_MINISIGN_STATUS"
fi
printf '%s\n' "$FAKE_MINISIGN_COMMENT"
EOF
chmod +x "$tmp/bin/minisign"
export FAKE_DIR="$tmp/fake"

printf 'archive' >"$tmp/archive.tar.gz"
# Any text stands in for the minisign signature, because the fake does not read it.
printf 'untrusted comment: signature\nsig\ntrusted comment: comment\nglobal\n' >"$tmp/minisig.txt"
base64 <"$tmp/minisig.txt" | tr -d '\n' >"$tmp/good.sig"

# run_fake <status> <trusted comment> <script arguments...>
run_fake() {
  rm -f "$FAKE_DIR"/*
  local status=0
  FAKE_MINISIGN_STATUS=$1 FAKE_MINISIGN_COMMENT=$2 PATH="$tmp/bin:$PATH" \
    "$script" "${@:3}" >"$out" 2>&1 || status=$?
  return "$status"
}

# expect_fail <name> <text the failure must contain> <fake status> <comment> <arguments...>
expect_fail() {
  local name=$1 text=$2 status=0
  run_fake "${@:3}" || status=$?
  if [[ $status -ne 1 ]]; then
    fail_test "$name" "exit status $status, expected 1"
  elif ! grep -qF "$text" "$out"; then
    fail_test "$name" "the failure does not say: $text"
  else
    pass "$name"
  fi
}

name="a signature that records the workspace version passes, with the overlay's key and the decoded signature"
if run_fake 0 "timestamp:1${tab}file:Switchboard.app.tar.gz${tab}version:$version" "$tmp/archive.tar.gz" "$tmp/good.sig" &&
  grep -qxF "ok   the signature verifies against the update public key and records version $version" "$out" &&
  cmp -s "$FAKE_DIR/pubkey" <("$repo/scripts/updater-pubkey.sh") &&
  cmp -s "$FAKE_DIR/minisig" "$tmp/minisig.txt"; then
  pass "$name"
else
  fail_test "$name" "did not pass, or minisign got other files"
fi

name="the first version: field is the signed version, as the updater reads it"
if run_fake 0 "version:$version${tab}file:a${tab}version:$other_version" "$tmp/archive.tar.gz" "$tmp/good.sig"; then
  pass "$name"
else
  fail_test "$name" "script failed"
fi

expect_fail "a later version: field does not count" "records version '$other_version', and the workspace version is $version" \
  0 "version:$other_version${tab}file:a${tab}version:$version" "$tmp/archive.tar.gz" "$tmp/good.sig"
expect_fail "another version fails at the trusted comment" "records version '$other_version'" \
  0 "timestamp:1${tab}file:a${tab}version:$other_version" "$tmp/archive.tar.gz" "$tmp/good.sig"
expect_fail "a trusted comment without a version: field fails" "has no version: field" \
  0 "timestamp:1${tab}file:a" "$tmp/archive.tar.gz" "$tmp/good.sig"
expect_fail "version: inside another field does not count" "has no version: field" \
  0 "timestamp:1${tab}file:version:$version" "$tmp/archive.tar.gz" "$tmp/good.sig"
expect_fail "a signature minisign rejects fails" "does not verify against the update public key" \
  1 "" "$tmp/archive.tar.gz" "$tmp/good.sig"

{ cat "$tmp/good.sig" && echo; } >"$tmp/newline.sig"
s=$(cat "$tmp/good.sig")
printf '%s %s' "${s:0:20}" "${s:20}" >"$tmp/space.sig"
: >"$tmp/empty.sig"
for case in newline space empty; do
  name="a .sig file with a $case fails before minisign runs"
  [[ $case == empty ]] && name="an empty .sig file fails before minisign runs"
  expect_fail "$name" "is not base64 on one line" 0 "version:$version" "$tmp/archive.tar.gz" "$tmp/$case.sig"
  if [[ -e $FAKE_DIR/called ]]; then fail_test "$name" "minisign ran"; fi
done

zero_key=RWQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA
printf 'untrusted comment: previous key\n%s\n' "$zero_key" >"$tmp/previous.txt"
base64 <"$tmp/previous.txt" | tr -d '\n' >"$tmp/previous.pub"
name="--pubkey verifies against the given .pub file in place of the overlay's key"
if run_fake 0 "version:$version" --pubkey "$tmp/previous.pub" "$tmp/archive.tar.gz" "$tmp/good.sig" &&
  cmp -s "$FAKE_DIR/pubkey" "$tmp/previous.txt"; then
  pass "$name"
else
  fail_test "$name" "did not pass, or minisign got another key"
fi

{ cat "$tmp/previous.pub" && echo; } >"$tmp/previous-newline.pub"
expect_fail "--pubkey with a .pub file that is not as Tauri wrote it fails" "holds no valid update public key" \
  0 "version:$version" --pubkey "$tmp/previous-newline.pub" "$tmp/archive.tar.gz" "$tmp/good.sig"

for args in "" "$tmp/archive.tar.gz" "--pubkey" "--pubkey $tmp/previous.pub $tmp/archive.tar.gz"; do
  name="arguments '${args//$tmp\//}' are a usage error"
  status=0
  # shellcheck disable=SC2086
  "$script" $args >"$out" 2>&1 || status=$?
  if [[ $status -eq 2 ]]; then pass "$name"; else fail_test "$name" "exit status $status, expected 2"; fi
done

name="without minisign the script stops and says how to install it"
status=0
PATH=/usr/bin:/bin "$script" "$tmp/archive.tar.gz" "$tmp/good.sig" >"$out" 2>&1 || status=$?
if [[ $status -eq 1 ]] && grep -qF "needs minisign: brew install minisign" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status, or no install hint"
fi

# The real cases need Ed25519 keys, the kind Tauri uses, which minisign makes
# with -E. A minisign that cannot is skipped, as is a missing one.
real="$tmp/real"
generated=
if [[ -n $real_minisign ]]; then
  mkdir "$real"
  generated=1
  for pair in current other; do
    if ! "$real_minisign" -G -E -W -f -p "$real/$pair.pub" -s "$real/$pair.key" >/dev/null 2>&1; then
      generated=
      break
    fi
  done
fi

if [[ -z $real_minisign ]]; then
  echo "note real minisign cases not run: minisign is not installed"
elif [[ -z $generated ]]; then
  echo "note real minisign cases not run: $real_minisign cannot generate an Ed25519 key with -G -E"
else
  name="real minisign: updater-pubkey.sh accepts a generated public key"
  rejected=
  for pair in current other; do
    base64 <"$real/$pair.pub" | tr -d '\n' >"$real/$pair.tauri.pub"
    if ! "$repo/scripts/updater-pubkey.sh" --pub "$real/$pair.tauri.pub" >"$out" 2>&1; then
      rejected=$pair
      break
    fi
  done
  if [[ -z $rejected ]]; then
    pass "$name"
  else
    fail_test "$name" "updater-pubkey.sh rejected the $rejected key"
  fi

  # sign <secret key> <archive> <.sig to write>: a signature in Tauri's format.
  sign() {
    "$real_minisign" -S -s "$1" -m "$2" -x "$real/signature.minisig" \
      -t "timestamp:1${tab}file:$(basename "$2")${tab}version:$version" >/dev/null
    base64 <"$real/signature.minisig" | tr -d '\n' >"$3"
  }
  head -c 4096 /dev/urandom >"$real/archive.tar.gz"
  sign "$real/current.key" "$real/archive.tar.gz" "$real/current.sig"
  sign "$real/other.key" "$real/archive.tar.gz" "$real/other.sig"

  name="real minisign: a valid signature passes"
  if "$script" --pubkey "$real/current.tauri.pub" "$real/archive.tar.gz" "$real/current.sig" >"$out" 2>&1; then
    pass "$name"
  else
    fail_test "$name" "script failed"
  fi

  for case in "a signature from another key" "a changed archive"; do
    name="real minisign: $case fails"
    sig="$real/current.sig"
    [[ $case == "a signature from another key" ]] && sig="$real/other.sig"
    [[ $case == "a changed archive" ]] && printf 'x' >>"$real/archive.tar.gz"
    status=0
    "$script" --pubkey "$real/current.tauri.pub" "$real/archive.tar.gz" "$sig" >"$out" 2>&1 || status=$?
    if [[ $status -eq 1 ]] && grep -qF "does not verify against the update public key" "$out"; then
      pass "$name"
    else
      fail_test "$name" "exit status $status, or another failure"
    fi
  done
fi

if ((failures > 0)); then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all verify-update-signature tests passed"
