#!/usr/bin/env bash
# Tests for scripts/check-release-request.sh, on throwaway git repositories and a
# fake gh that answers with chosen releases and hygiene runs.
#
# Run: make test-scripts
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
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

# The developer's git configuration, such as signed tags, does not apply here.
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.com GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.com

# The fake applies each --jq filter with jq, as gh does: to every page file in
# $FAKE_RELEASES for the release list, and to the next file in $FAKE_RUNS for
# each run list that does not fail, staying on the last one. FAKE_GH_FAIL=api or
# run fails every such call, and FAKE_RUN_FAIL_CALLS="<n>..." fails the run
# lists with those numbers, counting from 1.
mkdir "$tmp/bin"
cat >"$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$FAKE_GH_LOG"
filter=
args=("$@")
for ((i = 0; i < ${#args[@]}; i++)); do
  [[ ${args[i]} == --jq ]] && filter=${args[i + 1]}
done
case "$1 $2" in
  "api --paginate")
    [[ ${FAKE_GH_FAIL:-} == api ]] && { echo "HTTP 401: Bad credentials" >&2; exit 1; }
    for page in "$FAKE_RELEASES"/*.json; do jq -r "$filter" "$page"; done
    ;;
  "run list")
    [[ ${FAKE_GH_FAIL:-} == run ]] && { echo "HTTP 401: Bad credentials" >&2; exit 1; }
    call=$(($(cat "$FAKE_RUNS/calls" 2>/dev/null || echo 0) + 1))
    echo "$call" >"$FAKE_RUNS/calls"
    if [[ " ${FAKE_RUN_FAIL_CALLS:-} " == *" $call "* ]]; then
      echo "HTTP 502: Bad Gateway" >&2
      exit 1
    fi
    n=$(($(cat "$FAKE_RUNS/count" 2>/dev/null || echo 0) + 1))
    [[ -e $FAKE_RUNS/$n.json ]] && echo "$n" >"$FAKE_RUNS/count" || n=$(cat "$FAKE_RUNS/count")
    jq -r "$filter" "$FAKE_RUNS/$n.json"
    ;;
  *) echo "fake gh: unexpected call: $*" >&2; exit 64 ;;
esac
EOF
chmod +x "$tmp/bin/gh"
export FAKE_GH_LOG="$tmp/gh-calls" FAKE_RELEASES="$tmp/releases" FAKE_RUNS="$tmp/runs"
export CHECK_RELEASE_REQUEST_INTERVAL=0 CHECK_RELEASE_REQUEST_LIMIT=2

# origin holds one commit on main and the tag v1.3.5, which no release uses.
git init -q --bare -b main "$tmp/origin.git"
git init -q -b main "$tmp/work"
mkdir "$tmp/work/scripts"
cp "$repo/scripts/check-release-request.sh" "$tmp/work/scripts/"
git -C "$tmp/work" add -A
git -C "$tmp/work" commit -q -m "Initial"
git -C "$tmp/work" tag v1.3.5
git -C "$tmp/work" push -q "$tmp/origin.git" main --tags
git clone -q "$tmp/origin.git" "$tmp/checkout"
commit=$(git -C "$tmp/checkout" rev-parse HEAD)

release() { printf '{"tag_name":"%s","draft":%s}' "$1" "$2"; }
# releases <page JSON>...: one file per page.
releases() {
  rm -rf "$FAKE_RELEASES"
  mkdir "$FAKE_RELEASES"
  local n=0 page
  for page in "$@"; do
    n=$((n + 1))
    printf '%s\n' "$page" >"$FAKE_RELEASES/page$n.json"
  done
}
run_json() { printf '[{"status":"%s","conclusion":%s,"url":"https://github.com/owner/repo/actions/runs/7"}]' "$1" "$2"; }
# runs <run list JSON>...: the answers to successive run lists.
runs() {
  rm -rf "$FAKE_RUNS"
  mkdir "$FAKE_RUNS"
  local n=0 answer
  for answer in "$@"; do
    n=$((n + 1))
    printf '%s\n' "$answer" >"$FAKE_RUNS/$n.json"
  done
}
success=$(run_json completed '"success"')

# check <script arguments...>: runs the checkout's copy of the script. Sets status.
check() {
  rm -f "$FAKE_GH_LOG"
  status=0
  (cd "$tmp/checkout" && PATH="$tmp/bin:$PATH" scripts/check-release-request.sh "$@") >"$out" 2>&1 || status=$?
}

# expect <name> <status> <text expected in the output...>
expect() {
  local name=$1 expected=$2 line
  shift 2
  if [[ $status -ne $expected ]]; then
    fail_test "$name" "exit status $status, expected $expected"
    return
  fi
  for line in "$@"; do
    if ! grep -qF -- "$line" "$out"; then
      fail_test "$name" "no line containing '$line'"
      return
    fi
  done
  pass "$name"
}
gh_called() { grep -qF -- "$1" "$FAKE_GH_LOG" 2>/dev/null; }

releases "[$(release v1.2.3 false),$(release v9.0.0 true)]" "[$(release v1.2.4 false)]"
runs "$success"
check 1.3.0 owner/repo
expect "a new version, no tag, and passing tests pass" 0 \
  "ok   version 1.3.0 is greater than the newest published version, 1.2.4" \
  "ok   no tag v1.3.0 exists yet" \
  "ok   the newest hygiene run on main for $commit concluded success"
name="the release list reads every page, and the run list asks for HEAD's newest hygiene run on main"
if gh_called "api --paginate repos/owner/repo/releases?per_page=100 --jq" &&
  gh_called "run list --repo owner/repo --workflow hygiene.yml --event push --branch main --commit $commit --limit 1 --json status,conclusion,url"; then
  pass "$name"
else
  fail_test "$name" "gh was called with: $(cat "$FAKE_GH_LOG")"
fi

check v1.3.0 owner/repo
expect "a version with a leading v fails and says how to type it" 1 "FAIL type the version without the leading 'v', such as '1.3.0'"
[[ ! -e $FAKE_GH_LOG ]] || fail_test "a version with a leading v calls nothing" "gh was called"
for bad in v1.3.0-rc.1 v; do
  check "$bad" owner/repo
  expect "'$bad' fails, and its example is a valid version" 1 "FAIL type the version without the leading 'v', such as '0.2.0'"
done

for bad in 1.3 1.03.0 1.3.0-rc.1 ""; do
  check "$bad" owner/repo
  expect "version '$bad' fails the format check" 1 "is not three integers with no leading zeros and no suffix"
done

check 1.2.4 owner/repo
expect "a version that is already published fails and says not to start the workflow again for it" 1 \
  "FAIL version 1.2.4 is already published" "do not start the workflow again"
gh_called "run list" && fail_test "a failed check skips the wait for the tests" "gh run list was called"

check 1.2.0 owner/repo
expect "a version lower than the newest published release fails and names it" 1 \
  "FAIL version 1.2.0 is not greater than the newest published version, 1.2.4; start the workflow again with a greater version"

releases "[$(release v1.2.3 false)]" "[$(release v2.0.0 false)]"
check 1.3.0 owner/repo
expect "a newer published release on the second page counts" 1 "newest published version, 2.0.0"

releases "[$(release v1.2.3 false),$(release v1.10.0 false)]"
check 1.9.9 owner/repo
expect "versions are compared as integers" 1 "newest published version, 1.10.0"

releases "[$(release v9.0.0 true)]"
check 0.0.2 owner/repo
expect "with only a draft, nothing is published yet" 0 "ok   no release is published yet, so any version is new"

releases "[$(release nightly false),$(release v1.2.3 false)]"
check 1.3.0 owner/repo
expect "a published release tag that is not a version fails the check" 1 "the published release tags 'nightly' are not v and three integers"

releases "[$(release v1.2.3 false)]"
check 1.3.5 owner/repo
expect "a tag that exists on origin fails and says what to do" 1 "FAIL the tag v1.3.5 already exists" \
  "Start the workflow again with a greater version."

git -C "$tmp/checkout" remote set-url origin "$tmp/missing.git"
check 1.3.0 owner/repo
expect "tags that cannot be read from origin fail the check" 1 "FAIL git ls-remote could not read the tags on origin"
git -C "$tmp/checkout" remote set-url origin "$tmp/origin.git"

runs "$(run_json completed '"failure"')"
check 1.3.0 owner/repo
expect "a hygiene run that failed fails and gives its URL" 1 \
  "FAIL the newest hygiene run on main for $commit concluded 'failure': https://github.com/owner/repo/actions/runs/7"

runs "$(run_json completed '"cancelled"')"
check 1.3.0 owner/repo
expect "a cancelled hygiene run fails and says to start the release again" 1 \
  "was cancelled: https://github.com/owner/repo/actions/runs/7" "Start the release again, and it builds the newer commit."

runs "[]" "$(run_json in_progress '""')" "$success"
check 1.3.0 owner/repo
expect "a hygiene run that finishes during the wait passes" 0 "wait the hygiene run for $commit has not finished" \
  "ok   the newest hygiene run on main for $commit concluded success"
[[ $(grep -c "run list" "$FAKE_GH_LOG") -eq 3 ]] || fail_test "the wait checks the run again" "$(grep -c "run list" "$FAKE_GH_LOG") run lists, expected 3"

runs "[]"
CHECK_RELEASE_REQUEST_INTERVAL=1 check 1.3.0 owner/repo
expect "no hygiene run before the wait runs out fails" 1 "FAIL no push to main started a hygiene run for $commit within 0 minutes"

runs "$(run_json queued '""')"
CHECK_RELEASE_REQUEST_INTERVAL=1 check 1.3.0 owner/repo
expect "a hygiene run still unfinished when the wait runs out fails and gives its URL" 1 \
  "has not finished after 0 minutes: https://github.com/owner/repo/actions/runs/7"

runs "$(run_json completed '"failure"')"
check 1.3.0 owner/repo --no-tests
expect "--no-tests skips the tests" 0 "ok   no tag v1.3.0 exists yet"
gh_called "run list" && fail_test "--no-tests reads no hygiene run" "gh run list was called"

FAKE_GH_FAIL=api check 1.3.0 owner/repo
expect "gh failing to read the releases fails" 1 "FAIL gh could not read the repository's releases"

runs "$success"
FAKE_GH_FAIL=run check 1.3.0 owner/repo
expect "gh failing to read the hygiene runs three times in a row fails" 1 "FAIL gh could not read the hygiene runs for $commit"
[[ $(grep -c "run list" "$FAKE_GH_LOG") -eq 3 ]] || fail_test "the run list is tried three times" "$(grep -c "run list" "$FAKE_GH_LOG") run lists"

runs "$success"
FAKE_RUN_FAIL_CALLS="1 2" check 1.3.0 owner/repo
expect "two failed run lists followed by a successful one pass" 0 "ok   the newest hygiene run on main for $commit concluded success"

runs "$(run_json in_progress '""')" "$(run_json in_progress '""')" "$success"
FAKE_RUN_FAIL_CALLS="1 3 5" check 1.3.0 owner/repo
expect "three failed run lists that are not in a row pass" 0 "ok   the newest hygiene run on main for $commit concluded success"

for args in "" "1.3.0" "1.3.0 owner/repo --tests" "1.3.0 owner/repo --no-tests extra"; do
  # shellcheck disable=SC2086
  check $args
  expect "arguments '$args' are a usage error" 2 "usage:"
done

if ((failures > 0)); then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all check-release-request tests passed"
