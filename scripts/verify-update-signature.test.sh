#!/usr/bin/env bash
# Tests for scripts/verify-update-signature.sh and scripts/minisign-verify.mjs.
# The test writes signatures in minisign's format with Node's crypto, from
# throwaway Ed25519 keys, so it needs no minisign. A fixture that `tauri signer
# sign` wrote checks the verifier against Tauri's own output. Where an
# installed minisign can generate Ed25519 keys, more cases check the verifier
# against minisign's own signatures.
#
# Run: make test-scripts
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
script="$repo/scripts/verify-update-signature.sh"
verifier="$repo/scripts/minisign-verify.mjs"
fixture="$repo/scripts/fixtures/tauri-signature"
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

# keygen <.pub> <secret> [key id]: a minisign public key and the secret half as
# JSON. sign <secret> <file> <trusted comment> <ED|Ed|other> <minisig> [key id]:
# a signature in minisign's text format, where a trusted comment written as
# hex:<bytes> holds those bytes. flip <minisig> <out> <line> <byte>:
# changes one byte of a base64 line. padbits <minisig> <out> <line>: sets a
# padding bit of a base64 line, which decodes to the same bytes.
cat >"$tmp/writer.mjs" <<'EOF'
import { createHash, createPrivateKey, generateKeyPairSync, randomBytes, sign } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
const [command, ...a] = process.argv.slice(2);
const b64 = (bytes) => Buffer.from(bytes).toString("base64");
if (command === "keygen") {
  const [pubPath, secretPath, idHex] = a;
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const id = idHex ? Buffer.from(idHex, "hex") : randomBytes(8);
  const raw = Buffer.from(publicKey.export({ format: "jwk" }).x, "base64url");
  writeFileSync(pubPath, `untrusted comment: minisign public key: test\n${b64(Buffer.concat([Buffer.from("Ed"), id, raw]))}\n`);
  writeFileSync(secretPath, JSON.stringify({ id: id.toString("hex"), pem: privateKey.export({ format: "pem", type: "pkcs8" }) }));
} else if (command === "sign") {
  const [secretPath, file, comment, algorithm, out, idHex] = a;
  const secret = JSON.parse(readFileSync(secretPath, "utf8"));
  const key = createPrivateKey(secret.pem);
  const data = readFileSync(file);
  const signed = algorithm === "Ed" ? data : createHash("blake2b512").update(data).digest();
  const signature = sign(null, signed, key);
  const id = Buffer.from(idHex || secret.id, "hex");
  const commentBytes = comment.startsWith("hex:") ? Buffer.from(comment.slice(4), "hex") : Buffer.from(comment);
  const global = sign(null, Buffer.concat([signature, commentBytes]), key);
  writeFileSync(out, Buffer.concat([
    Buffer.from(`untrusted comment: signature from test key\n${b64(Buffer.concat([Buffer.from(algorithm), id, signature]))}\ntrusted comment: `),
    commentBytes,
    Buffer.from(`\n${b64(global)}\n`),
  ]));
} else if (command === "flip" || command === "padbits") {
  const [input, out, lineText, byteText] = a;
  const lines = readFileSync(input, "latin1").split("\n");
  const line = Number(lineText);
  if (command === "flip") {
    const bytes = Buffer.from(lines[line], "base64");
    bytes[Number(byteText)] ^= 1;
    lines[line] = b64(bytes);
  } else {
    const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const text = lines[line];
    const last = text.replace(/=+$/, "").length - 1;
    lines[line] = text.slice(0, last) + alphabet[alphabet.indexOf(text[last]) ^ 1] + text.slice(last + 1);
  }
  writeFileSync(out, lines.join("\n"), "latin1");
} else {
  process.exit(2);
}
EOF
write() { node "$tmp/writer.mjs" "$@"; }
# encode <minisig> <.sig>: base64 on one line with no newline, as Tauri writes it.
encode() { base64 <"$1" | tr -d '\n' >"$2"; }

write keygen "$tmp/key.pub.txt" "$tmp/key.secret" 0102030405060708
write keygen "$tmp/other.pub.txt" "$tmp/other.secret" 0102030405060708
encode "$tmp/key.pub.txt" "$tmp/key.pub"
printf 'archive' >"$tmp/archive.tar.gz"

# signed <name> <trusted comment> [algorithm] [key id]: writes $tmp/<name>.minisig and $tmp/<name>.sig.
signed() {
  write sign "$tmp/key.secret" "$tmp/archive.tar.gz" "$2" "${3:-ED}" "$tmp/$1.minisig" "${4:-}"
  encode "$tmp/$1.minisig" "$tmp/$1.sig"
}

# run <script arguments...>: runs the script. Sets status.
run() {
  status=0
  "$script" "$@" >"$out" 2>&1 || status=$?
}

# expect <name> <status> <text the output must contain>
expect() {
  if [[ $status -ne $2 ]]; then
    fail_test "$1" "exit status $status, expected $2"
  elif ! grep -qF -- "$3" "$out"; then
    fail_test "$1" "the output does not say: $3"
  else
    pass "$1"
  fi
}

ok_line="ok   the signature verifies against the update public key and records version $version"

signed good "timestamp:1${tab}file:Switchboard.app.tar.gz${tab}version:$version"
run --pubkey "$tmp/key.pub" "$tmp/archive.tar.gz" "$tmp/good.sig"
expect "a signature that records the workspace version passes" 0 "$ok_line"

signed legacy "version:$version" Ed
run --pubkey "$tmp/key.pub" "$tmp/archive.tar.gz" "$tmp/legacy.sig"
expect "a legacy signature over the file itself passes" 0 "$ok_line"

signed first "version:$version${tab}file:a${tab}version:$other_version"
run --pubkey "$tmp/key.pub" "$tmp/archive.tar.gz" "$tmp/first.sig"
expect "the first version: field is the signed version, as the updater reads it" 0 "$ok_line"

signed later "version:$other_version${tab}file:a${tab}version:$version"
run --pubkey "$tmp/key.pub" "$tmp/archive.tar.gz" "$tmp/later.sig"
expect "a later version: field does not count" 1 "records version '$other_version', and the workspace version is $version"

signed other-version "timestamp:1${tab}file:a${tab}version:$other_version"
run --pubkey "$tmp/key.pub" "$tmp/archive.tar.gz" "$tmp/other-version.sig"
expect "another version fails at the trusted comment" 1 "records version '$other_version'"

signed no-version "timestamp:1${tab}file:a"
run --pubkey "$tmp/key.pub" "$tmp/archive.tar.gz" "$tmp/no-version.sig"
expect "a trusted comment without a version: field fails" 1 "has no version: field"

signed nested "timestamp:1${tab}file:version:$version"
run --pubkey "$tmp/key.pub" "$tmp/archive.tar.gz" "$tmp/nested.sig"
expect "version: inside another field does not count" 1 "has no version: field"

# Every case below fails in the verifier, which the script reports as a
# signature that does not verify, with the verifier's reason.
not_verified="does not verify against the update public key"

# variant <name> <reason> <the decoded signature to encode>
variant() {
  encode "$3" "$tmp/$1.sig"
  run --pubkey "$tmp/key.pub" "$tmp/archive.tar.gz" "$tmp/$1.sig"
  if [[ $status -eq 1 ]] && grep -qF -- "$not_verified" "$out" && grep -qF -- "$2" "$out"; then
    pass "$1 fails"
  else
    fail_test "$1 fails" "exit status $status, or the output lacks '$2'"
  fi
}

write sign "$tmp/other.secret" "$tmp/archive.tar.gz" "version:$version" ED "$tmp/other-key.minisig"
variant "a signature from another key with the same key id" "does not verify against the public key" "$tmp/other-key.minisig"

cp "$tmp/archive.tar.gz" "$tmp/archive.orig"
printf 'x' >>"$tmp/archive.tar.gz"
variant "a changed archive" "does not verify against the public key" "$tmp/good.minisig"
cp "$tmp/archive.orig" "$tmp/archive.tar.gz"

sed "s/^trusted comment: timestamp:1/trusted comment: timestamp:2/" "$tmp/good.minisig" >"$tmp/comment.minisig"
variant "a changed trusted comment" "the global signature does not verify" "$tmp/comment.minisig"

write flip "$tmp/good.minisig" "$tmp/sig-byte.minisig" 1 40
variant "a changed byte of the signature" "does not verify against the public key" "$tmp/sig-byte.minisig"

write flip "$tmp/good.minisig" "$tmp/global-byte.minisig" 3 10
variant "a changed byte of the global signature" "the global signature does not verify" "$tmp/global-byte.minisig"

signed other-id "version:$version" ED 0807060504030201
variant "unequal key ids" "the signature's key id is 0102030405060708, and the public key's is 0807060504030201" "$tmp/other-id.minisig"

signed unknown "version:$version" XX
variant "an unknown algorithm" "algorithm 'XX' is neither ED nor Ed" "$tmp/unknown.minisig"

awk 'NR == 2 { $0 = substr($0, 1, 20) " " substr($0, 21) } { print }' "$tmp/good.minisig" >"$tmp/space-line.minisig"
variant "base64 with a space in the signature line" "the signature line is not canonical base64" "$tmp/space-line.minisig"

write padbits "$tmp/good.minisig" "$tmp/padbits.minisig" 1
variant "base64 with a nonzero padding bit" "the signature line is not canonical base64" "$tmp/padbits.minisig"

awk '{ printf "%s\r\n", $0 }' "$tmp/good.minisig" >"$tmp/crlf.minisig"
variant "a signature with carriage returns before its line feeds" "holds a carriage return" "$tmp/crlf.minisig"

{ cat "$tmp/good.minisig" && echo "extra"; } >"$tmp/extra.minisig"
variant "a signature with an extra line" "has 5 lines, not 4" "$tmp/extra.minisig"

# The byte 0xE9 alone is not UTF-8, and the updater decodes both files as UTF-8.
comment_hex=$(printf 'timestamp:1\tfile:Switchboard.app.tar.gz\tversion:%s\tnote:' "$version" | od -An -tx1 | tr -d ' \n')
write sign "$tmp/key.secret" "$tmp/archive.tar.gz" "hex:${comment_hex}e9" ED "$tmp/latin1-comment.minisig"
variant "a validly signed trusted comment that is not UTF-8" "the signature is not UTF-8" "$tmp/latin1-comment.minisig"

{ printf 'untrusted comment: minisign public key: t\351st\n' && sed -n 2p "$tmp/key.pub.txt"; } >"$tmp/latin1-key.pub.txt"
encode "$tmp/latin1-key.pub.txt" "$tmp/latin1-key.pub"
run --pubkey "$tmp/latin1-key.pub" "$tmp/archive.tar.gz" "$tmp/good.sig"
name="a public key that is not UTF-8 fails"
if [[ $status -ne 0 ]] && grep -qF "the public key is not UTF-8" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi

name="without --pubkey the overlay's key is used, and a signature from another key fails at the key id"
overlay_id=$("$repo/scripts/updater-pubkey.sh" | sed -n 's/^untrusted comment: minisign public key: //p')
run "$tmp/archive.tar.gz" "$tmp/good.sig"
if [[ $status -eq 1 ]] && [[ -n $overlay_id ]] && grep -qF "and the public key's is $overlay_id" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status, or the failure does not name the overlay's key id '$overlay_id'"
fi

{ cat "$tmp/good.sig" && echo; } >"$tmp/newline.sig"
s=$(cat "$tmp/good.sig")
printf '%s %s' "${s:0:20}" "${s:20}" >"$tmp/space.sig"
: >"$tmp/empty.sig"
for case in newline space empty; do
  name="a .sig file with a $case fails before the signature is checked"
  [[ $case == empty ]] && name="an empty .sig file fails before the signature is checked"
  run --pubkey "$tmp/key.pub" "$tmp/archive.tar.gz" "$tmp/$case.sig"
  expect "$name" 1 "is not base64 on one line"
done

{ cat "$tmp/key.pub" && echo; } >"$tmp/key-newline.pub"
run --pubkey "$tmp/key-newline.pub" "$tmp/archive.tar.gz" "$tmp/good.sig"
expect "--pubkey with a .pub file that is not as Tauri wrote it fails" 1 "holds no valid update public key"

for args in "" "$tmp/archive.tar.gz" "--pubkey" "--pubkey $tmp/key.pub $tmp/archive.tar.gz"; do
  name="arguments '${args//$tmp\//}' are a usage error"
  status=0
  # shellcheck disable=SC2086
  "$script" $args >"$out" 2>&1 || status=$?
  if [[ $status -eq 2 ]]; then pass "$name"; else fail_test "$name" "exit status $status, expected 2"; fi
done

name="without node the script stops and says so"
status=0
PATH=/usr/bin:/bin "$script" --pubkey "$tmp/key.pub" "$tmp/archive.tar.gz" "$tmp/good.sig" >"$out" 2>&1 || status=$?
if [[ $status -eq 1 ]] && grep -qF "needs node on PATH" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status, or no message"
fi

name="the verifier passes the signature that tauri signer sign wrote, and prints its trusted comment"
base64 --decode <"$fixture/throwaway.pub" >"$tmp/fixture.pub"
base64 --decode <"$fixture/archive.txt.sig" >"$tmp/fixture.minisig"
status=0
node "$verifier" "$tmp/fixture.pub" "$fixture/archive.txt" "$tmp/fixture.minisig" >"$out" 2>&1 || status=$?
if [[ $status -eq 0 ]] && grep -q "^timestamp:[0-9]*${tab}file:archive.txt${tab}version:1.2.3\$" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status, or another trusted comment"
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

  # real_sign <secret key> <archive> <.sig to write>: a signature in Tauri's format.
  real_sign() {
    "$real_minisign" -S -s "$1" -m "$2" -x "$real/signature.minisig" \
      -t "timestamp:1${tab}file:$(basename "$2")${tab}version:$version" >/dev/null
    base64 <"$real/signature.minisig" | tr -d '\n' >"$3"
  }
  head -c 4096 /dev/urandom >"$real/archive.tar.gz"
  real_sign "$real/current.key" "$real/archive.tar.gz" "$real/current.sig"
  real_sign "$real/other.key" "$real/archive.tar.gz" "$real/other.sig"

  run --pubkey "$real/current.tauri.pub" "$real/archive.tar.gz" "$real/current.sig"
  expect "real minisign: a valid signature passes" 0 "$ok_line"

  for case in "a signature from another key" "a changed archive"; do
    sig="$real/current.sig"
    [[ $case == "a signature from another key" ]] && sig="$real/other.sig"
    [[ $case == "a changed archive" ]] && printf 'x' >>"$real/archive.tar.gz"
    run --pubkey "$real/current.tauri.pub" "$real/archive.tar.gz" "$sig"
    expect "real minisign: $case fails" 1 "$not_verified"
  done
fi

if ((failures > 0)); then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all verify-update-signature tests passed"
