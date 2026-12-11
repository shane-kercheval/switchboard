#!/usr/bin/env bash
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/bin"
mkdir "$tmp/annotations"
export FAKE_GH_DIR="$tmp"

cat >"$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

cd "$FAKE_GH_DIR"
printf '%s\n' "$*" >>calls
attempt=$(cat attempt)
case "$*" in
  "api --method GET repos/owner/repo/actions/runs/100/attempts/$attempt")
    cat run.json
    ;;
  "api --method GET --paginate --slurp repos/owner/repo/actions/runs/100/attempts/$attempt/jobs?per_page=100")
    cat jobs.json
    ;;
  "api --method GET repos/owner/repo/check-runs/"*"/annotations -F per_page=100")
    job_path=${4%/annotations}
    cat "annotations/${job_path##*/}.json"
    ;;
  "api --method GET repos/owner/repo/actions/workflows/hygiene.yml/runs "*)
    [[ $# -eq 10 && $5 == -f && $6 == "branch=$(jq -r '.head_branch' run.json)" &&
      $7 == -f && $8 == "event=$(jq -r '.event' run.json)" && $9 == -F && ${10} == per_page=100 ]]
    cat newest.json
    ;;
  "api --method POST repos/owner/repo/actions/runs/100/rerun-failed-jobs")
    if [[ -e reject-post ]]; then
      echo "gh: Conflict (HTTP 409)" >&2
      exit 1
    fi
    ;;
  *) echo "fake gh: unexpected call: $*" >&2; exit 64 ;;
esac
EOF
chmod +x "$tmp/bin/gh"

setup() {
  local attempt=${1:-1}
  printf '%s\n' "$attempt" >"$tmp/attempt"
  printf '{"id":100,"run_attempt":%s,"status":"completed","path":".github/workflows/hygiene.yml","repository":{"id":15},"head_repository":{"id":15},"head_branch":"feature","event":"pull_request"}\n' "$attempt" >"$tmp/run.json"
  printf '{"workflow_runs":[{"id":100,"run_attempt":%s,"status":"completed","head_repository":{"id":15},"head_branch":"feature","event":"pull_request"}]}\n' "$attempt" >"$tmp/newest.json"
  jobs "$lost" "$success"
}

jobs() {
  printf '%s\n' "$@" | jq -s '[{jobs: .}]' >"$tmp/jobs.json"
}

edit_json() {
  local file=$1
  shift
  jq "$@" "$tmp/$file.json" >"$tmp/updated.json"
  mv "$tmp/updated.json" "$tmp/$file.json"
}

check() {
  : >"$tmp/calls"
  status=0
  PATH="$tmp/bin:$PATH" "$repo/scripts/rerun-lost-hygiene-jobs.sh" owner/repo 100 "$@" >"$tmp/out" 2>&1 || status=$?
}

expect() {
  local name=$1 expected_status=$2 expected_posts=$3 message=$4
  if [[ ($expected_status == error && $status -ne 0) || $status == "$expected_status" ]] &&
    [[ $(grep -c '^api --method POST ' "$tmp/calls" || true) -eq $expected_posts ]] &&
    grep -Fq -- "$message" "$tmp/out"; then
    printf 'ok   %s\n' "$name"
  else
    printf 'FAIL %s (exit %s, expected %s)\n' "$name" "$status" "$expected_status"
    sed 's/^/     /' "$tmp/out" "$tmp/calls"
    failures=$((failures + 1))
  fi
}

failures=0
# Actions and Checks API excerpts retain the job fields and annotations that
# distinguish runner shortages, concurrency cancellations, and copied jobs.
lost='{"id":150051829465,"conclusion":"cancelled","runner_name":"","runner_id":0,"steps":[]}'
lost_again='{"id":149334970671,"conclusion":"cancelled","runner_name":"","runner_id":0,"steps":[]}'
concurrency_cancelled='{"id":123551137665,"conclusion":"cancelled","runner_name":"","runner_id":0,"steps":[]}'
copied='{"id":150067482827,"conclusion":"cancelled","runner_name":null,"runner_id":null,"steps":[]}'
success='{"conclusion":"success","runner_name":"a runner","runner_id":1,"steps":[{}]}'
shortage='{"annotation_level":"failure","message":"The job was not acquired by Runner of type hosted even after multiple attempts"}'
notice='{"annotation_level":"notice","message":"Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times."}'
concurrency_notice='{"annotation_level":"failure","message":"Canceling since a higher priority waiting request for hygiene-hygiene-refs/heads/main exists"}'
printf '[%s,%s]\n' "$shortage" "$notice" >"$tmp/annotations/150051829465.json"
printf '[%s,%s,%s,%s]\n' "$shortage" "$notice" "$shortage" "$notice" >"$tmp/annotations/149334970671.json"
printf '[%s,%s,%s]\n' "$concurrency_notice" "$notice" "$notice" >"$tmp/annotations/123551137665.json"
printf '[]\n' >"$tmp/annotations/150067482827.json"

setup
check 1
expect "reruns only failed jobs when the only non-successful job was lost" 0 1 "Requested a rerun of failed jobs (1 lost)."

setup 2
jobs "$lost_again" "$success"
check 2
expect "reruns attempt two when GitHub reports a fresh runner shortage" 0 1 "Requested a rerun of failed jobs (1 lost)."

jobs "$copied" "$success"
check 2
expect "blocks a retry of a copied job without its original annotation" 0 0 "Not all non-successful jobs were lost (0 lost, 1 other)."

setup 2
edit_json run '.event = "push" | .head_branch = "main"'
edit_json newest '.workflow_runs[0] |= (.event = "push" | .head_branch = "main")'
jobs "$lost_again" "$success"
check 2
expect "reruns an eligible push to main on attempt two" 0 1 "Requested a rerun of failed jobs (1 lost)."

setup
jobs "$lost" "$concurrency_cancelled" "$success"
check 1
expect "blocks a retry when a runner shortage is accompanied by a concurrency cancellation" 0 0 "Not all non-successful jobs were lost (1 lost, 1 other)."

setup
check 1 --dry-run
expect "dry run prints its decision without requesting a rerun" 0 0 "Would rerun failed jobs (1 lost)."

edit_json newest '.workflow_runs[0].run_attempt = 3'
check 1 --dry-run
expect "dry run can replay a past attempt without requesting a rerun" 0 0 "Replaying attempt 1. The current attempt is 3."
check 1
expect "a stale completion event cannot rerun a newer attempt" 0 0 "This attempt is no longer the latest completed attempt."

setup
edit_json newest '.workflow_runs[0] |= (.id = 101 | .status = "queued")'
check 1
expect "a newer run blocks a rerun even if it is still queued" 0 0 "This run is not the newest hygiene run for its branch."

setup
edit_json newest '.workflow_runs |= ([.[0] | .id = 101 | .head_repository.id = 16 | .status = "queued"] + .)'
check 1
expect "a newer fork run does not hide the newest run for the head repository" 0 1 "Requested a rerun of failed jobs (1 lost)."

edit_json newest '.workflow_runs |= .[:1]'
check 1
expect "no run from the head repository on the first page blocks a retry" 0 0 "This run is not the newest hygiene run for its branch."

edit_json newest '.workflow_runs = []'
check 1
expect "a valid empty branch run list skips" 0 0 "This run is not the newest hygiene run for its branch."

setup
edit_json run '.head_repository.id = 16'
check 1
expect "a fork run is left alone" 0 0 "The head repository is a fork or is unavailable."

edit_json run '.head_repository = null'
check 1
expect "a run with an unavailable head repository is left alone" 0 0 "The head repository is a fork or is unavailable."

edit_json run 'del(.head_repository)'
check 1
expect "a run without a head repository is left alone" 0 0 "The head repository is a fork or is unavailable."

setup
edit_json run 'del(.repository.id)'
check 1
expect "a missing base repository ID fails instead of skipping" error 0 "Invalid workflow attempt response"

edit_json run '.repository.id = "15"'
check 1
expect "a string base repository ID fails instead of rerunning" error 0 "Invalid workflow attempt response"

setup
edit_json run '.path = ".github/workflows/not-hygiene.yml"'
check 1
expect "a run from a different workflow cannot be rerun" 0 0 "This run is not from hygiene.yml."

setup
edit_json run '.status = "in_progress"'
check 1
expect "an incomplete attempt is left alone" 0 0 "The attempt has not completed."

setup 3
check 3
expect "attempt three cannot request a fourth attempt" 0 0 "The run has reached the three-attempt limit."

setup
jobs "$success"
check 1
expect "a passing attempt is left alone" 0 0 "No jobs were lost."

jobs
check 1
expect "an empty job list does not request a rerun" 0 0 "No jobs were lost."

for fixture in \
  'a real failure|{"conclusion":"failure","runner_name":"a runner","runner_id":1,"steps":[{}]}' \
  'a skipped job|{"conclusion":"skipped","runner_name":"","runner_id":0,"steps":[]}' \
  'a cancelled job with a runner name|{"conclusion":"cancelled","runner_name":"a runner","runner_id":0,"steps":[]}' \
  'a cancelled job with a runner ID|{"conclusion":"cancelled","runner_name":"","runner_id":1,"steps":[]}' \
  'a cancelled job with recorded steps|{"conclusion":"cancelled","runner_name":"","runner_id":0,"steps":[{}]}'; do
  jobs "$lost" "${fixture#*|}"
  check 1
  expect "blocks a rerun when a lost job is accompanied by ${fixture%%|*}" 0 0 "Not all non-successful jobs were lost (1 lost, 1 other)."
done

jobs "$lost" '{"conclusion":"failure","runner_name":"a runner","runner_id":1,"steps":[{}]}'
edit_json jobs '[{jobs: [.[0].jobs[0]]}, {jobs: [.[0].jobs[1]]}]'
check 1
expect "a failure on a later jobs page blocks a rerun" 0 0 "Not all non-successful jobs were lost (1 lost, 1 other)."

setup
branch='feature/$(id)&{owner}'
edit_json run --arg branch "$branch" '.head_branch = $branch'
edit_json newest --arg branch "$branch" '.workflow_runs[0].head_branch = $branch'
check 1 --dry-run
expect "a branch name reaches gh as one literal query value" 0 0 "Would rerun failed jobs (1 lost)."

rm "$tmp/jobs.json"
check 1
expect "a failed job list prevents a rerun" error 0 "jobs.json"

setup
rm "$tmp/newest.json"
check 1
expect "a failed branch run list prevents a rerun" error 0 "newest.json"

setup
printf '{\n' >"$tmp/run.json"
check 1
expect "a malformed attempt response fails instead of skipping" error 0 "parse error"

setup
printf '{}\n' >"$tmp/newest.json"
check 1
expect "a response without a workflow_runs array fails instead of skipping" error 0 "workflow_runs array"

setup
mv "$tmp/annotations/150051829465.json" "$tmp/shortage.json"
check 1
expect "a failed annotation read prevents a rerun" error 0 "150051829465.json"
mv "$tmp/shortage.json" "$tmp/annotations/150051829465.json"

setup
touch "$tmp/reject-post"
check 1
expect "an API error during the rerun request fails the script" 1 1 "gh: Conflict (HTTP 409)"

exit "$((failures > 0))"
