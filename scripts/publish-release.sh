#!/usr/bin/env bash
# Creates the GitHub release v<version> at the given commit with the given files,
# as a draft when asked. First it checks the version again, against releases
# published while the run was building, and deletes every draft of this version
# or a lower one, so that starting the workflow again replaces a failed run's
# draft and no older draft is left that would become the latest release if
# published. It never deletes a release that is published when it is read again
# just before the delete, and it stops if that release's version is not lower
# than this one. Needs GH_TOKEN for gh, and runs in a checkout whose origin is
# the repository.
#
# Usage: scripts/publish-release.sh <version> <owner/repository> <commit> <keep as draft: true|false> <file>...
set -euo pipefail

usage() {
  echo "usage: scripts/publish-release.sh <version> <owner/repository> <commit> <true|false> <file>..." >&2
  exit 2
}
[[ $# -ge 5 ]] || usage
version=$1
slug=$2
commit=$3
draft=$4
shift 4
[[ $draft == true || $draft == false ]] || usage
scripts=$(cd "$(dirname "$0")" && pwd)

stop() {
  echo "FAIL $1" >&2
  exit 1
}

for file in "$@"; do
  [[ -f $file && -r $file ]] || stop "the file to attach '$file' is missing or unreadable, so nothing was changed"
done
"$scripts/check-release-request.sh" "$version" "$slug" --no-tests || stop "the version check failed, so nothing was published"

# macOS mktemp -d ignores TMPDIR unless it is given a template.
tmp=$(mktemp -d "${TMPDIR:-/tmp}/publish-release.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

semver='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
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

# gh_api <arguments...>: gh api, printing its output. Returns 4 when GitHub
# answered 404, and 1 for any other failure, with gh's message on stderr. Its
# standard input is closed, because the loop below reads the release list there.
gh_api() {
  local status=0
  gh api "$@" </dev/null 2>"$tmp/error" || status=$?
  if ((status)); then
    if grep -q "HTTP 404" "$tmp/error"; then status=4; else
      cat "$tmp/error" >&2
      status=1
    fi
  fi
  return "$status"
}

# One line per release, from every page: id, whether it is a draft, and the tag
# last, because a draft's tag is not yet a git tag and can hold spaces or '|'.
releases=$(gh api --paginate "repos/$slug/releases?per_page=100" --jq '.[] | "\(.id)|\(.draft)|\(.tag_name)"') ||
  stop "gh could not read the repository's releases"

# fields <line>: sets id, is_draft, and tag. The tag is everything after the
# second '|', because read would drop a '|' at the end of it.
fields() {
  id=${1%%|*}
  local rest=${1#*|}
  is_draft=${rest%%|*}
  tag=${rest#*|}
}

# A release published after the version check above still stops the run before
# anything changes.
newest=
while IFS= read -r line; do
  fields "$line"
  [[ -n $id && $is_draft == false && $tag =~ $semver ]] || continue
  if [[ -z $newest ]] || greater "${tag#v}" "${newest#v}"; then newest=$tag; fi
done <<<"$releases"
[[ -z $newest ]] || greater "$version" "${newest#v}" ||
  stop "release $newest is published, so v$version is not newer than every published release; nothing was changed"

while IFS= read -r line; do
  fields "$line"
  [[ -n $id && $is_draft == true && $tag =~ $semver ]] || continue
  greater "${tag#v}" "$version" && continue
  status=0
  now=$(gh_api "repos/$slug/releases/$id" --jq .draft) || status=$?
  if ((status == 4)); then
    echo "skip draft $tag ($id) is gone"
    continue
  fi
  ((status == 0)) || stop "gh could not read release $id again"
  if [[ $now != true ]]; then
    greater "$version" "${tag#v}" ||
      stop "release $tag ($id) was published during this run, so v$version is not newer than every published release; nothing more was changed"
    echo "skip release $tag ($id) was published, so it stays"
    if [[ -z $newest ]] || greater "${tag#v}" "${newest#v}"; then newest=$tag; fi
    continue
  fi
  status=0
  gh_api -X DELETE "repos/$slug/releases/$id" >/dev/null || status=$?
  case $status in
    0) echo "ok   deleted draft $tag ($id)" ;;
    4) echo "skip draft $tag ($id) is gone" ;;
    *) stop "gh could not delete draft $tag ($id)" ;;
  esac
done <<<"$releases"

options=(--repo "$slug" --target "$commit" --title "v$version" --generate-notes)
if [[ -n $newest ]]; then
  options+=(--notes-start-tag "$newest")
  echo "ok   the notes list the changes since $newest"
fi
[[ $draft == true ]] && options+=(--draft)
gh release create "${options[@]}" -- "v$version" "$@" || stop "gh release create failed"
if [[ $draft == true ]]; then
  echo "ok   created the draft release v$version at $commit"
else
  echo "ok   published the release v$version at $commit"
fi
