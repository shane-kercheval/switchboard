#!/usr/bin/env bash
set -euo pipefail

usage() {
  echo "usage: scripts/rerun-lost-hygiene-jobs.sh <owner/repository> <run-id> <attempt> [--dry-run]" >&2
  exit 2
}
[[ $# -eq 3 || ($# -eq 4 && $4 == --dry-run) ]] || usage
slug=$1
run_id=$2
attempt=$3
dry_run=${4:-}
[[ $slug =~ ^[a-zA-Z0-9-]+/[a-zA-Z0-9_.-]+$ && ${slug#*/} != . && ${slug#*/} != .. &&
  $run_id =~ ^[1-9][0-9]*$ && $attempt =~ ^[1-9][0-9]*$ ]] || usage

label="hygiene run $run_id attempt $attempt"
[[ -z $dry_run ]] || label="dry-run $label"
skip() {
  printf '%s: Skip. %s\n' "$label" "$1"
  exit 0
}

[[ $attempt == 1 || $attempt == 2 ]] || skip "The run has reached the three-attempt limit."
run_api="repos/$slug/actions/runs/$run_id"
run_fields=$(gh api --method GET "$run_api/attempts/$attempt" | jq -er '
  (.head_branch // "") as $branch
  | if ([.path, .status, .event] | all(type == "string" and length > 0))
      and ($branch | type == "string")
      and (.repository.id | type == "number" and . > 0 and floor == .)
    then [.path, .status, .event, .repository.id, (.head_repository.id // 0), $branch] | @tsv
    else error("Invalid workflow attempt response")
    end
')
IFS=$'\t' read -r workflow_path status event repository head_repository branch <<<"$run_fields"
[[ $workflow_path == .github/workflows/hygiene.yml ]] ||
  skip "This run is not from hygiene.yml."
[[ $head_repository == "$repository" ]] ||
  skip "The head repository is a fork or is unavailable."
[[ $status == completed ]] || skip "The attempt has not completed."
[[ -n $branch ]] || { echo "Missing head branch for $label." >&2; exit 1; }

non_successful_jobs=$(gh api --method GET --paginate --slurp "$run_api/attempts/$attempt/jobs?per_page=100" |
  jq -r '
    def runnerless:
      .conclusion == "cancelled"
      and has("runner_name")
      and (.runner_name == "" or .runner_name == null)
      and (.runner_id == 0 or .runner_id == null)
      and .steps == [];
    .[].jobs[] | select(.conclusion != "success")
    | if runnerless then
        .id | if type == "number" and . > 0 and floor == . then . else error("Invalid job ID") end
      else "other"
      end
  ')

# A queued cancellation has the same job fields as a runner shortage.
shortage="The job was not acquired by Runner of type hosted even after multiple attempts"
lost=0
other=0
while IFS= read -r job; do
  [[ -n $job ]] || continue
  confirmed=false
  if [[ $job != other ]]; then
    confirmed=$(gh api --method GET "repos/$slug/check-runs/$job/annotations" -F per_page=100 |
      jq -er --arg shortage "$shortage" '
        if type == "array" then any(.[]; .message == $shortage) | tostring
        else error("Expected an annotations array")
        end
      ')
  fi
  if [[ $confirmed == true ]]; then
    lost=$((lost + 1))
  else
    other=$((other + 1))
  fi
done <<<"$non_successful_jobs"
((other == 0)) || skip "Not all non-successful jobs were lost ($lost lost, $other other)."
((lost > 0)) || skip "No jobs were lost."

# Read freshness after the job and annotation requests so newer runs can block the retry.
latest=$(gh api --method GET "repos/$slug/actions/workflows/hygiene.yml/runs" -f "branch=$branch" -f "event=$event" -F per_page=100 |
  jq -er --argjson head_repository "$head_repository" --arg branch "$branch" --arg event "$event" '
    if (.workflow_runs | type) != "array" then error("Expected a workflow_runs array")
    else
      first(.workflow_runs[] |
        select(.head_repository.id == $head_repository and .head_branch == $branch and .event == $event)) // null
    end
    | if . == null then "" else [.id, .run_attempt, .status] | @tsv end
  ')
IFS=$'\t' read -r latest_id latest_attempt latest_status <<<"$latest"
[[ $latest_id == "$run_id" ]] || skip "This run is not the newest hygiene run for its branch."

if [[ $latest_attempt != "$attempt" || $latest_status != completed ]]; then
  # A dry run can replay the earlier attempt that triggered the workflow.
  [[ -n $dry_run ]] || skip "This attempt is no longer the latest completed attempt."
  printf '%s: Replaying attempt %s. The current attempt is %s.\n' "$label" "$attempt" "$latest_attempt"
fi
if [[ -n $dry_run ]]; then
  printf '%s: Would rerun failed jobs (%s lost).\n' "$label" "$lost"
  exit 0
fi

gh api --method POST "$run_api/rerun-failed-jobs" >/dev/null
printf '%s: Requested a rerun of failed jobs (%s lost).\n' "$label" "$lost"
