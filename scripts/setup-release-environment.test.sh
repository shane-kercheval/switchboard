#!/usr/bin/env bash
# Tests for scripts/setup-release-environment.sh. Answers arrive on standard
# input, throwaway files stand in for the .p12 file and the update key, and a
# fake gh records each call's arguments and standard input.
#
# Run: make test-scripts
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
script="$repo/scripts/setup-release-environment.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
out="$tmp/out"
failures=0

pass() { echo "ok   $1"; }
fail_test() {
  echo "FAIL $1: $2"
  sed 's/^/     | /' "$out"
  cat "$FAKE"/calls/*.args 2>/dev/null | sed 's/^/     gh: /' || true
  failures=$((failures + 1))
}

# Call n writes its arguments to $FAKE/calls/<n>.args, and its standard input
# to <n>.stdin when the call reads one. Files in $FAKE choose the answers:
#   admin            what the repository read returns for permissions.admin (true)
#   repo-fails       the repository read fails
#   policies.json    the branch policy list; without it the list answers 404
#   env-422          an environment request holding can_admins_bypass answers 422
#   env-fails        every environment request answers 500
#   bypass           what the environment read returns for can_admins_bypass (false)
#   secret-fails     the name of a secret whose set fails
#   immutable        "true" for on, "404" for the documented answer while off, and
#                    otherwise false, which the real repository answers while off
mkdir -p "$tmp/bin"
cat >"$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
n=$(($(cat "$FAKE/count" 2>/dev/null || echo 0) + 1))
echo "$n" >"$FAKE/count"
call="$FAKE/calls/$(printf '%03d' "$n")"
printf '%s\n' "$*" >"$call.args"
not_found() {
  echo "gh: Not Found (HTTP 404)" >&2
  exit 1
}
filter=
args=("$@")
for ((i = 0; i < $#; i++)); do [[ ${args[i]} == --jq ]] && filter=${args[i + 1]}; done
case "$*" in
  "api repos/owner/repo --jq .permissions.admin")
    [[ -e $FAKE/repo-fails ]] && { echo "gh: To get started with GitHub CLI, please run: gh auth login" >&2; exit 4; }
    cat "$FAKE/admin" 2>/dev/null || echo true
    ;;
  "api --paginate repos/owner/repo/environments/release/deployment-branch-policies?per_page=100 --jq "*)
    [[ -e $FAKE/policies.json ]] || not_found
    jq -r "$filter" "$FAKE/policies.json"
    ;;
  "api -X PUT repos/owner/repo/environments/release --input -")
    cat >"$call.stdin"
    if [[ -e $FAKE/env-fails ]]; then
      echo "gh: Server Error (HTTP 500)" >&2
      exit 1
    fi
    if [[ -e $FAKE/env-422 ]] && grep -q can_admins_bypass "$call.stdin"; then
      echo 'gh: Invalid request. "can_admins_bypass" is not a permitted key. (HTTP 422)' >&2
      exit 1
    fi
    ;;
  "api repos/owner/repo/environments/release --jq .can_admins_bypass") cat "$FAKE/bypass" 2>/dev/null || echo false ;;
  "api -X POST repos/owner/repo/environments/release/deployment-branch-policies -f name=main -f type=branch") ;;
  "secret set "*" --env release --repo owner/repo" | "variable set "*" --env release --repo owner/repo")
    cat >"$call.stdin"
    if [[ $3 == "$(cat "$FAKE/secret-fails" 2>/dev/null)" ]]; then
      echo "gh: Server Error (HTTP 500)" >&2
      exit 1
    fi
    ;;
  "api repos/owner/repo/immutable-releases --jq .enabled")
    case $(cat "$FAKE/immutable" 2>/dev/null) in
      true) echo true ;;
      404) not_found ;;
      *) echo false ;;
    esac
    ;;
  "api -X PUT repos/owner/repo/immutable-releases" | "api -X PUT repos/owner/repo/vulnerability-alerts") ;;
  "secret list --env release --repo owner/repo --json name --jq "*) printf 'APPLE_ID\nAPPLE_PASSWORD\n' ;;
  "variable list --env release --repo owner/repo --json name,value --jq "*) echo "APPLE_TEAM_ID=AB12CD34EF" ;;
  *)
    echo "fake gh: unexpected call: $*" >&2
    exit 64
    ;;
esac
EOF
chmod +x "$tmp/bin/gh"
export FAKE="$tmp/fake"

home="$tmp/home"
mkdir -p "$home/keys"
printf 'p12-content-0123456789\n' >"$home/keys/developer id.p12"
printf 'updater-key-content-abcdef' >"$home/keys/updater.key"
printf 'cer-content' >"$home/keys/apple.cer"
: >"$home/keys/empty.p12"
printf 'unreadable' >"$home/keys/unreadable.p12"
chmod 000 "$home/keys/unreadable.p12"
printf 'public-key-content' >"$home/keys/updater.key.pub"
identity="Developer ID Application: Jane Doe (AB12CD34EF)"
certificate_b64=$(base64 <"$home/keys/developer id.p12" | tr -d '\n')
# Values that must never appear in an argument or in the output.
hidden=(certpass-SECRET1 apppass-SECRET2 keypass-SECRET3 p12-content-0123456789 updater-key-content-abcdef "$certificate_b64")

# answers <one line per answer>...
# One answer per line, so that a password's leading and trailing spaces stay.
answers() { printf '%s\n' "$@" >"$tmp/answers"; }
default_answers() {
  answers yes "\"$identity\"" "~/keys/developer id.p12" certpass-SECRET1 jane@example.com apppass-SECRET2 \
    "$home/keys/updater.key" keypass-SECRET3
}
setup() {
  rm -rf "$FAKE"
  mkdir -p "$FAKE/calls"
}
run_setup() {
  status=0
  HOME="$home" PATH="$tmp/bin:$PATH" "$script" owner/repo <"$tmp/answers" >"$out" 2>&1 || status=$?
}
# stdin_of <arguments>: the standard input of the call with exactly those arguments.
stdin_of() {
  local file
  for file in "$FAKE"/calls/*.args; do
    if [[ $(cat "$file") == "$1" ]]; then
      cat "${file%.args}.stdin"
      return
    fi
  done
  echo "<no call '$1'>"
}
# stdin_of_last <arguments>: the same, for the last such call.
stdin_of_last() {
  local file found=
  for file in "$FAKE"/calls/*.args; do
    [[ $(cat "$file") == "$1" ]] && found=${file%.args}.stdin
  done
  if [[ -n $found ]]; then cat "$found"; else echo "<no call '$1'>"; fi
}
called() { grep -qxF "$1" "$FAKE"/calls/*.args 2>/dev/null; }
changes() { cat "$FAKE"/calls/*.args 2>/dev/null | grep -E '^api -X |^secret set |^variable set ' || true; }

setup
default_answers
run_setup
name="the script sets every value through standard input and finishes"
if [[ $status -eq 0 ]] && grep -qF "Done. Administrators cannot bypass" "$out"; then pass "$name"; else fail_test "$name" "exit status $status"; fi

expected_values=(
  "secret set APPLE_CERTIFICATE|$certificate_b64"
  "secret set APPLE_CERTIFICATE_PASSWORD|certpass-SECRET1"
  "secret set APPLE_ID|jane@example.com"
  "secret set APPLE_PASSWORD|apppass-SECRET2"
  "secret set TAURI_SIGNING_PRIVATE_KEY|updater-key-content-abcdef"
  "secret set TAURI_SIGNING_PRIVATE_KEY_PASSWORD|keypass-SECRET3"
  "variable set APPLE_SIGNING_IDENTITY|$identity"
  "variable set APPLE_TEAM_ID|AB12CD34EF"
)
for entry in "${expected_values[@]}"; do
  command=${entry%%|*}
  expected=${entry#*|}
  got=$(stdin_of "$command --env release --repo owner/repo")
  name="${command#* set } reaches gh on standard input, with --env release and --repo"
  if [[ $got == "$expected" ]]; then pass "$name"; else fail_test "$name" "got '$got'"; fi
done

name="the identity's quotation marks are removed, the team id comes from it, and a path that starts with ~/ is read"
if [[ $(stdin_of "variable set APPLE_SIGNING_IDENTITY --env release --repo owner/repo") == "$identity" ]] &&
  [[ $(stdin_of "secret set APPLE_CERTIFICATE --env release --repo owner/repo") == "$certificate_b64" ]]; then
  pass "$name"
else
  fail_test "$name" "the identity or the certificate differ"
fi

name="the environment request has no reviewers, only custom branch policies, and no administrator bypass"
environment=$(stdin_of "api -X PUT repos/owner/repo/environments/release --input -")
if jq -e '.reviewers == [] and .deployment_branch_policy == {"protected_branches": false, "custom_branch_policies": true} and .can_admins_bypass == false' \
  <<<"$environment" >/dev/null 2>&1; then
  pass "$name"
else
  fail_test "$name" "the request was '$environment'"
fi

name="the repository is read before the first question"
if [[ $(cat "$FAKE/calls/001.args") == "api repos/owner/repo --jq .permissions.admin" ]]; then pass "$name"; else fail_test "$name" "the first call was '$(cat "$FAKE/calls/001.args")'"; fi

name="the main branch policy, immutability that GitHub reports as false, and Dependabot alerts are set"
if called "api -X POST repos/owner/repo/environments/release/deployment-branch-policies -f name=main -f type=branch" &&
  called "api -X PUT repos/owner/repo/immutable-releases" && called "api -X PUT repos/owner/repo/vulnerability-alerts"; then
  pass "$name"
else
  fail_test "$name" "a call is missing"
fi

name="no password and no file's content appears in an argument or in the output"
leaked=
for value in "${hidden[@]}"; do
  if grep -qF -- "$value" "$out" "$FAKE"/calls/*.args; then leaked="$leaked $value"; fi
done
if [[ -z $leaked ]]; then pass "$name"; else fail_test "$name" "found$leaked"; fi

name="the secret and variable names are listed at the end"
if grep -qF "  APPLE_PASSWORD" "$out" && grep -qF "  APPLE_TEAM_ID=AB12CD34EF" "$out"; then pass "$name"; else fail_test "$name" "the lists are missing"; fi

setup
default_answers
echo true >"$FAKE/immutable"
printf '{"total_count":1,"branch_policies":[{"id":1,"name":"main","type":"branch"}]}\n' >"$FAKE/policies.json"
run_setup
name="immutability that is on gets no PUT, and an existing main branch policy gets no second one"
if [[ $status -eq 0 ]] && ! called "api -X PUT repos/owner/repo/immutable-releases" &&
  ! grep -q "^api -X POST" "$FAKE"/calls/*.args; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi

setup
default_answers
echo true >"$FAKE/bypass"
run_setup
name="the browser step is printed when the read-back shows the bypass on"
if [[ $status -eq 0 ]] && grep -qF 'Clear "Allow administrators to bypass configured protection rules"' "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi
name="the browser step is not printed when the bypass is off"
setup
default_answers
run_setup
if [[ $status -eq 0 ]] && ! grep -qF "Allow administrators" "$out"; then pass "$name"; else fail_test "$name" "exit status $status"; fi

setup
default_answers
echo null >"$FAKE/bypass"
run_setup
name="the browser step is printed when the read-back has no can_admins_bypass"
if [[ $status -eq 0 ]] && grep -qF 'Clear "Allow administrators to bypass configured protection rules"' "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi

setup
default_answers
touch "$FAKE/env-422"
echo true >"$FAKE/bypass"
run_setup
name="an environment request refused with 422 is sent again without can_admins_bypass, setup completes, and the browser step is printed"
second=$(stdin_of_last "api -X PUT repos/owner/repo/environments/release --input -")
if [[ $status -eq 0 ]] && [[ $(grep -cxF "api -X PUT repos/owner/repo/environments/release --input -" "$FAKE"/calls/*.args | awk -F: '{s+=$2} END {print s}') -eq 2 ]] &&
  jq -e 'has("can_admins_bypass") | not' <<<"$second" >/dev/null && called "api -X PUT repos/owner/repo/vulnerability-alerts" &&
  grep -qF 'Clear "Allow administrators to bypass configured protection rules"' "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status, second request '$second'"
fi

setup
default_answers
echo 404 >"$FAKE/immutable"
run_setup
name="immutability that GitHub reports with 404 is turned on"
if [[ $status -eq 0 ]] && called "api -X PUT repos/owner/repo/immutable-releases"; then pass "$name"; else fail_test "$name" "exit status $status"; fi

setup
answers yes "\"$identity\"" "~/keys/developer id.p12" "  spaced SECRET4  " jane@example.com " apppass-SECRET2" \
  "$home/keys/updater.key" "keypass-SECRET3 "
run_setup
name="passwords keep their leading and trailing spaces"
if [[ $status -eq 0 ]] &&
  [[ $(stdin_of "secret set APPLE_CERTIFICATE_PASSWORD --env release --repo owner/repo") == "  spaced SECRET4  " ]] &&
  [[ $(stdin_of "secret set APPLE_PASSWORD --env release --repo owner/repo") == " apppass-SECRET2" ]] &&
  [[ $(stdin_of "secret set TAURI_SIGNING_PRIVATE_KEY_PASSWORD --env release --repo owner/repo") == "keypass-SECRET3 " ]]; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi

setup
default_answers
touch "$FAKE/env-fails"
run_setup
name="a failed environment request stops the script and says nothing was changed"
if [[ $status -eq 1 ]] && grep -qF "Nothing was changed." "$out" && ! called "api -X POST repos/owner/repo/environments/release/deployment-branch-policies -f name=main -f type=branch"; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi

setup
default_answers
echo APPLE_ID >"$FAKE/secret-fails"
run_setup
name="a failed secret stops the script and says the steps that printed ok are done"
if [[ $status -eq 1 ]] && grep -qF "FAIL gh could not set the secret APPLE_ID" "$out" &&
  grep -qF "The steps above that printed ok are done." "$out" && ! grep -q "set the secret APPLE_PASSWORD" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi

# no_change <name> <answers>...: the script fails and makes no call that changes anything.
no_change() {
  local name=$1
  shift
  setup
  answers "$@"
  run_setup
  if [[ $status -eq 1 && -z $(changes) ]] && grep -qF "Nothing was changed." "$out"; then
    pass "$name makes no change"
  else
    fail_test "$name makes no change" "exit status $status, changes: $(changes)"
  fi
}
key="$home/keys/updater.key"
p12="$home/keys/developer id.p12"
no_change "an answer other than yes" no
no_change "an identity of another form" yes "Apple Development: Jane Doe (AB12CD34EF)"
no_change "a missing certificate file" yes "$identity" "$home/keys/missing.p12"
no_change "a certificate path that ends in .cer" yes "$identity" "$home/keys/apple.cer"
no_change "a key path that ends in .pub" yes "$identity" "$p12" certpass-SECRET1 jane@example.com apppass-SECRET2 "$key.pub"
no_change "an empty password" yes "$identity" "$p12" "" jane@example.com
for file in empty unreadable; do
  setup
  answers yes "$identity" "$home/keys/$file.p12" certpass-SECRET1 jane@example.com apppass-SECRET2 "$key" keypass-SECRET3
  run_setup
  name="an $file certificate file makes no change"
  if [[ $status -eq 1 && -z $(changes) ]] && grep -qF "APPLE_CERTIFICATE: '$home/keys/$file.p12' is $file" "$out"; then
    pass "$name"
  else
    fail_test "$name" "exit status $status"
  fi
done

# before_questions <name> <file in $FAKE> <content>: the repository read fails
# or shows no admin access, and the script stops before its first question.
before_questions() {
  setup
  printf '%s\n' "$3" >"$FAKE/$2"
  default_answers
  run_setup
  if [[ $status -eq 1 && -z $(changes) ]] && grep -qF "Nothing was changed." "$out" && ! grep -q "APPLE_SIGNING_IDENTITY" "$out"; then
    pass "$1 stops the script before the first question"
  else
    fail_test "$1 stops the script before the first question" "exit status $status"
  fi
}
before_questions "gh that cannot read the repository" repo-fails yes
before_questions "an account without admin access" admin false
setup
default_answers
printf '{"total_count":2,"branch_policies":[{"id":1,"name":"main","type":"branch"},{"id":2,"name":"v*","type":"tag"}]}\n' >"$FAKE/policies.json"
run_setup
name="an existing branch policy other than main makes no change"
if [[ $status -eq 1 && -z $(changes) ]] && grep -qF "'v*' (tag)" "$out"; then pass "$name"; else fail_test "$name" "exit status $status"; fi

status=0
PATH="$tmp/bin:$PATH" "$script" >"$out" 2>&1 </dev/null || status=$?
if [[ $status -eq 2 ]]; then pass "no argument is a usage error"; else fail_test "no argument is a usage error" "exit status $status"; fi

if ((failures > 0)); then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all setup-release-environment tests passed"
