#!/usr/bin/env bash
# The release workflow's checks on the version that the maintainer typed, run
# in a checkout of the commit to release before anything compiles: the version
# is three integers, greater than every published release's version; no tag
# v<version> exists, because GitHub would create the release at that tag and
# not at this commit; and, unless --no-tests is given, the newest hygiene run
# that a push to main started for HEAD concluded success, waiting while it
# runs. Needs GH_TOKEN for gh. Prints each result and exits 1 if any check
# failed.
#
# Usage: scripts/check-release-request.sh <version> <owner/repository> [--no-tests]
set -euo pipefail

usage() {
  echo "usage: scripts/check-release-request.sh <version> <owner/repository> [--no-tests]" >&2
  exit 2
}
[[ $# -eq 2 || ($# -eq 3 && $3 == --no-tests) ]] || usage
version=$1
slug=$2
tests=1
[[ $# -eq 3 ]] && tests=
# Seconds between checks of the hygiene run, and how long to wait for it. Each
# hygiene job stops at 30 minutes, so a run still unfinished after 40 has waited
# more than ten for a runner.
interval=${CHECK_RELEASE_REQUEST_INTERVAL:-30}
limit=${CHECK_RELEASE_REQUEST_LIMIT:-2400}

semver='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
failed=0
ok() { echo "ok   $1"; }
fail() {
  echo "FAIL $1"
  failed=1
}

if [[ $version =~ ^[vV] ]]; then
  example=${version:1}
  [[ $example =~ $semver ]] || example=0.2.0
  fail "type the version without the leading '${version:0:1}', such as '$example'"
  exit 1
fi
if [[ ! $version =~ $semver ]]; then
  fail "version '$version' is not three integers with no leading zeros and no suffix, such as 0.2.0"
  exit 1
fi

# greater <a> <b>: whether version a is greater than version b.
greater() {
  local a b i
  IFS=. read -r -a a <<<"$1"
  IFS=. read -r -a b <<<"$2"
  for i in 0 1 2; do
    ((a[i] > b[i])) && return 0
    ((a[i] < b[i])) && return 1
  done
  return 1
}

# One line per published release, read from every page.
if tags=$(gh api --paginate "repos/$slug/releases?per_page=100" --jq '.[] | select(.draft | not) | .tag_name'); then
  newest=
  unreadable=
  while IFS= read -r tag; do
    [[ -n $tag ]] || continue
    if [[ ! ${tag#v} =~ $semver || $tag != v* ]]; then
      unreadable="$unreadable '$tag'"
      continue
    fi
    if [[ -z $newest ]] || greater "${tag#v}" "$newest"; then newest=${tag#v}; fi
  done <<<"$tags"
  if [[ -n $unreadable ]]; then
    fail "the published release tags$unreadable are not v and three integers, so the version cannot be compared with them"
  elif [[ -z $newest ]]; then
    ok "no release is published yet, so any version is new"
  elif greater "$version" "$newest"; then
    ok "version $version is greater than the newest published version, $newest"
  elif [[ $version == "$newest" ]]; then
    fail "version $version is already published. If a run for it failed after publishing, do not start the workflow again for $version; give that run's URL to an agent. To release newer changes, start the workflow with a greater version."
  else
    fail "version $version is not greater than the newest published version, $newest; start the workflow again with a greater version"
  fi
else
  fail "gh could not read the repository's releases"
fi

status=0
git ls-remote --exit-code --tags origin "refs/tags/v$version" >/dev/null || status=$?
case $status in
  0) fail "the tag v$version already exists, and GitHub would create the release at that tag and not at this run's commit. Start the workflow again with a greater version." ;;
  2) ok "no tag v$version exists yet" ;;
  *) fail "git ls-remote could not read the tags on origin (status $status)" ;;
esac

if [[ -z $tests ]]; then
  exit "$failed"
fi
if ((failed)); then
  echo "skip waiting for the tests, because a check above failed"
  exit 1
fi

commit=$(git rev-parse --verify "HEAD^{commit}")
start=$SECONDS
waited=
# A wait lasts up to 80 reads, so one failed request does not end it.
failed_reads=0
while :; do
  if ! run=$(gh run list --repo "$slug" --workflow hygiene.yml --event push --branch main --commit "$commit" \
    --limit 1 --json status,conclusion,url --jq '.[] | "\(.status)|\(.conclusion)|\(.url)"'); then
    failed_reads=$((failed_reads + 1))
    if ((failed_reads >= 3)); then
      fail "gh could not read the hygiene runs for $commit, three times in a row"
      break
    fi
    echo "wait gh could not read the hygiene runs for $commit; trying again"
    sleep "$interval"
    continue
  fi
  failed_reads=0
  # A run that has not finished has an empty conclusion, so the fields are split on '|'.
  IFS='|' read -r state conclusion url <<<"$run"
  if [[ $state == completed ]]; then
    case $conclusion in
      success) ok "the newest hygiene run on main for $commit concluded success" ;;
      cancelled) fail "the newest hygiene run on main for $commit was cancelled: $url
     A newer push to main cancels the previous push's run. Start the release again, and it builds the newer commit." ;;
      *) fail "the newest hygiene run on main for $commit concluded '$conclusion': $url" ;;
    esac
    break
  fi
  if ((SECONDS - start >= limit)); then
    if [[ -n $url ]]; then
      fail "the hygiene run for $commit has not finished after $((limit / 60)) minutes: $url"
    else
      fail "no push to main started a hygiene run for $commit within $((limit / 60)) minutes"
    fi
    break
  fi
  if [[ -z $waited ]]; then
    echo "wait the hygiene run for $commit has not finished; checking every $interval seconds for up to $((limit / 60)) minutes"
    waited=1
  fi
  sleep "$interval"
done

exit "$failed"
