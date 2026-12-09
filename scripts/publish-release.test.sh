#!/usr/bin/env bash
# Tests for scripts/publish-release.sh, with a stand-in for
# scripts/check-release-request.sh and a fake gh that answers with chosen
# releases and records every call.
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
  sed 's/^/     gh: /' "$FAKE_GH_LOG" 2>/dev/null || true
  failures=$((failures + 1))
}

mkdir -p "$tmp/scripts" "$tmp/bin"
cp "$repo/scripts/publish-release.sh" "$tmp/scripts/"
cat >"$tmp/scripts/check-release-request.sh" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >"$FAKE/check-args"
exit "${FAKE_CHECK_STATUS:-0}"
EOF
chmod +x "$tmp/scripts/check-release-request.sh"

# The release list applies the --jq filter to every page file in $FAKE/pages.
# A second read of release <id> answers with the content of $FAKE/now/<id>,
# and a delete with $FAKE/delete/<id> if it exists: "gone" answers 404 and
# "error" answers 500.
cat >"$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$FAKE_GH_LOG"
answer() {
  case $1 in
    gone) echo "gh: Not Found (HTTP 404)" >&2; exit 1 ;;
    error) echo "gh: Server Error (HTTP 500)" >&2; exit 1 ;;
  esac
}
case "$*" in
  "api --paginate repos/owner/repo/releases?per_page=100 --jq "*)
    ls -A "$TMPDIR" >"$FAKE/tmpdir-during-run"
    [[ -n ${FAKE_LIST_FAIL:-} ]] && answer error
    for page in "$FAKE"/pages/*.json; do jq -r "$5" "$page"; done
    ;;
  "api repos/owner/repo/releases/"*" --jq .draft")
    id=${2##*/}
    content=$(cat "$FAKE/now/$id" 2>/dev/null || echo true)
    answer "$content"
    echo "$content"
    ;;
  "api -X DELETE repos/owner/repo/releases/"*)
    id=${4##*/}
    [[ -e $FAKE/delete/$id ]] && answer "$(cat "$FAKE/delete/$id")"
    ;;
  "release create "*)
    [[ -n ${FAKE_CREATE_FAIL:-} ]] && answer error
    ;;
  *) echo "fake gh: unexpected call: $*" >&2; exit 64 ;;
esac
exit 0
EOF
chmod +x "$tmp/bin/gh"
export FAKE="$tmp/fake" FAKE_GH_LOG="$tmp/fake/gh-calls"

release() { printf '{"id":%s,"tag_name":"%s","draft":%s}' "$1" "$2" "$3"; }
# The files to attach exist in $tmp/files, where the script runs, and one name
# starts with "-" so that it reaches gh after "--".
mkdir -p "$tmp/files" "$tmp/scratch"
touch "$tmp/files/a.dmg" "$tmp/files/b.json" "$tmp/files/-notes.json"
# setup <page JSON>...: a fresh fake with one file per page.
setup() {
  rm -rf "$FAKE"
  mkdir -p "$FAKE/pages" "$FAKE/now" "$FAKE/delete"
  local n=0 page
  for page in "$@"; do
    n=$((n + 1))
    printf '%s\n' "$page" >"$FAKE/pages/page$n.json"
  done
}

# publish <version> <draft> [files...]: runs the script. Sets status.
# Its TMPDIR is an empty directory, so that a temporary file left behind shows.
publish() {
  status=0
  (cd "$tmp/files" && TMPDIR="$tmp/scratch" PATH="$tmp/bin:$PATH" \
    "$tmp/scripts/publish-release.sh" "$1" owner/repo 0123abcd "$2" "${@:3}") >"$out" 2>&1 || status=$?
}
deleted() { grep -c "^api -X DELETE" "$FAKE_GH_LOG" 2>/dev/null || true; }
was_deleted() { grep -qxF "api -X DELETE repos/owner/repo/releases/$1" "$FAKE_GH_LOG"; }
created() { grep "^release create " "$FAKE_GH_LOG" || true; }

# Page 1: published v1.2.3 (1), drafts v1.3.0 (2) and v1.2.9 (3).
# Page 2: draft v1.4.0 (4), published v1.2.10 (5), drafts with the tags "wip"
# (6), "v1.0.0 wip" (17), none (18), and "v1.0.0|" (19).
pages=("[$(release 1 v1.2.3 false),$(release 2 v1.3.0 true),$(release 3 v1.2.9 true)]"
  "[$(release 4 v1.4.0 true),$(release 5 v1.2.10 false),$(release 6 wip true),$(release 17 'v1.0.0 wip' true),$(release 18 '' true),$(release 19 'v1.0.0|' true)]")

setup "${pages[@]}"
publish 1.3.0 false a.dmg b.json
name="drafts of the version and of lower versions are deleted, from both pages, and no other release"
if [[ $status -eq 0 ]] && was_deleted 2 && was_deleted 3 && [[ $(deleted) -eq 2 ]]; then
  pass "$name"
else
  fail_test "$name" "exit status $status, $(deleted) deletes"
fi
name="the version is checked again without the tests before anything changes"
if [[ $(cat "$FAKE/check-args") == "1.3.0 owner/repo --no-tests" ]] && [[ $(head -1 "$FAKE_GH_LOG") == "api --paginate"* ]]; then
  pass "$name"
else
  fail_test "$name" "the check got '$(cat "$FAKE/check-args")'"
fi
name="the release is created at the commit, with notes from the highest published version, and published"
expected="release create --repo owner/repo --target 0123abcd --title v1.3.0 --generate-notes --notes-start-tag v1.2.10 -- v1.3.0 a.dmg b.json"
if [[ $(created) == "$expected" ]] && grep -qF "ok   published the release v1.3.0 at 0123abcd" "$out"; then
  pass "$name"
else
  fail_test "$name" "created with '$(created)'"
fi
name="a draft whose tag holds a space or ends in |, or that has no tag, is not deleted"
if ! was_deleted 17 && ! was_deleted 18 && ! was_deleted 19; then pass "$name"; else fail_test "$name" "one of them was deleted"; fi
name="the script makes its temporary directory under TMPDIR and removes it"
if [[ $(wc -l <"$FAKE/tmpdir-during-run") -eq 1 ]] && [[ -z $(ls -A "$tmp/scratch") ]]; then
  pass "$name"
else
  fail_test "$name" "during the run TMPDIR held '$(cat "$FAKE/tmpdir-during-run")', and afterwards '$(ls -A "$tmp/scratch")'"
fi

for published in v2.0.0 v1.3.0; do
  setup "[$(release 1 v1.2.3 false),$(release 2 v1.3.0 true),$(release 21 "$published" false)]"
  publish 1.3.0 true a.dmg
  name="a published $published already in the list stops a run for 1.3.0 before any delete and before the create"
  if [[ $status -eq 1 ]] && [[ $(deleted) -eq 0 ]] && [[ -z $(created) ]] &&
    grep -qF "FAIL release $published is published, so v1.3.0 is not newer than every published release" "$out"; then
    pass "$name"
  else
    fail_test "$name" "exit status $status, $(deleted) deletes, created with '$(created)'"
  fi
done

setup "${pages[@]}"
publish 1.3.0 false a.dmg -notes.json
name="a file whose name starts with - reaches gh after --"
if [[ $status -eq 0 ]] && [[ $(created) == *" -- v1.3.0 a.dmg -notes.json" ]]; then
  pass "$name"
else
  fail_test "$name" "exit status $status, created with '$(created)'"
fi

for missing in "missing.json" "unreadable.json"; do
  setup "${pages[@]}"
  rm -f "$tmp/files/unreadable.json"
  if [[ $missing == unreadable.json ]]; then
    touch "$tmp/files/unreadable.json"
    chmod 000 "$tmp/files/unreadable.json"
  fi
  publish 1.3.0 false a.dmg "$missing"
  name="a file to attach that is $([[ $missing == missing.json ]] && echo missing || echo unreadable) fails the script before any draft is deleted"
  if [[ $status -eq 1 ]] && [[ $(deleted) -eq 0 ]] && [[ -z $(created) ]] && grep -qF "$missing" "$out"; then
    pass "$name"
  else
    fail_test "$name" "exit status $status, $(deleted) deletes"
  fi
  rm -f "$tmp/files/unreadable.json"
done

setup "${pages[@]}"
publish 1.3.0 true a.dmg
name="a kept draft is created with --draft"
if [[ $status -eq 0 ]] && [[ $(created) == *" --notes-start-tag v1.2.10 --draft -- v1.3.0 a.dmg" ]] && grep -qF "created the draft release" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status, created with '$(created)'"
fi

setup "[$(release 7 v0.0.1 true)]"
publish 0.0.2 false a.dmg
name="without a published release the notes have no start tag"
if [[ $status -eq 0 ]] && was_deleted 7 && [[ $(created) == "release create --repo owner/repo --target 0123abcd --title v0.0.2 --generate-notes -- v0.0.2 a.dmg" ]]; then
  pass "$name"
else
  fail_test "$name" "exit status $status, created with '$(created)'"
fi

setup "${pages[@]}"
echo false >"$FAKE/now/2"
publish 1.3.0 true a.dmg
name="a draft of the version published during the run stops the script before any further delete and before the create"
if [[ $status -eq 1 ]] && ! was_deleted 2 && ! was_deleted 3 && [[ -z $(created) ]] &&
  grep -qF "FAIL release v1.3.0 (2) was published during this run" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status, created with '$(created)'"
fi

setup "[$(release 1 v1.2.3 false),$(release 9 v1.2.11 true),$(release 2 v1.3.0 true)]"
echo false >"$FAKE/now/9"
publish 1.3.0 false a.dmg
name="a lower draft published during the run stays and becomes the start of the notes"
if [[ $status -eq 0 ]] && ! was_deleted 9 && was_deleted 2 && [[ $(created) == *" --notes-start-tag v1.2.11 -- v1.3.0 a.dmg" ]] &&
  grep -qF "skip release v1.2.11 (9) was published, so it stays" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status, created with '$(created)'"
fi

setup "${pages[@]}"
echo gone >"$FAKE/now/2"
echo gone >"$FAKE/delete/3"
publish 1.3.0 false a.dmg
name="a draft gone at the second read or at the delete is skipped"
if [[ $status -eq 0 ]] && ! was_deleted 2 && was_deleted 3 && [[ $(grep -c "is gone" "$out") -eq 2 ]] && [[ -n $(created) ]]; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi

setup "${pages[@]}"
echo error >"$FAKE/delete/2"
publish 1.3.0 false a.dmg
name="a delete that fails for another reason fails the script before the release is created"
if [[ $status -eq 1 ]] && [[ -z $(created) ]] && grep -qF "FAIL gh could not delete draft v1.3.0 (2)" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status, created with '$(created)'"
fi

setup "${pages[@]}"
echo error >"$FAKE/now/3"
publish 1.3.0 false a.dmg
name="a second read that fails for another reason fails the script"
if [[ $status -eq 1 ]] && [[ -z $(created) ]]; then pass "$name"; else fail_test "$name" "exit status $status"; fi

setup "${pages[@]}"
FAKE_CHECK_STATUS=1 publish 1.3.0 false a.dmg
name="a failed version check fails the script before any call to gh"
if [[ $status -eq 1 ]] && [[ ! -e $FAKE_GH_LOG ]]; then pass "$name"; else fail_test "$name" "exit status $status"; fi

setup "${pages[@]}"
FAKE_LIST_FAIL=1 publish 1.3.0 false a.dmg
name="a release list that fails fails the script"
if [[ $status -eq 1 ]] && [[ $(deleted) -eq 0 ]] && [[ -z $(created) ]]; then pass "$name"; else fail_test "$name" "exit status $status"; fi

setup "${pages[@]}"
FAKE_CREATE_FAIL=1 publish 1.3.0 false a.dmg
name="a failed create fails the script"
if [[ $status -eq 1 ]] && grep -qF "FAIL gh release create failed" "$out"; then pass "$name"; else fail_test "$name" "exit status $status"; fi

for args in "1.3.0 owner/repo 0123abcd false" "1.3.0 owner/repo 0123abcd yes a.dmg"; do
  status=0
  # shellcheck disable=SC2086
  PATH="$tmp/bin:$PATH" "$tmp/scripts/publish-release.sh" $args >"$out" 2>&1 || status=$?
  if [[ $status -eq 2 ]]; then pass "arguments '$args' are a usage error"; else fail_test "arguments '$args' are a usage error" "exit status $status"; fi
done

if ((failures > 0)); then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all publish-release tests passed"
