#!/usr/bin/env bash
# Tell the release jobs that never got a runner from those that failed, and run
# the release's unfinished jobs again when a missing runner is all that is wrong.
#
# Usage:
#   scripts/release/retry-without-runner.sh [--dry-run] <run-id>
#
# GitHub cancels a job after 15 minutes without a runner, before any of its
# steps. It has done nothing then, so running it again can't publish twice. A
# job that failed or that a person cancelled may have got further: with one of
# those in the run, this only says so and leaves the decision to the maintainer.
#
# release-retry.yml runs this after every release run that didn't succeed.
# --dry-run prints the same and starts nothing.
#
# Environment:
#   GH_TOKEN            needs `actions: write`, and `checks: read`
#   GITHUB_REPOSITORY   default jlong/shelbi
#   MAX_ATTEMPTS        run attempts after which it gives up (default 4)
set -euo pipefail

dry_run=false
if [[ "${1:-}" == "--dry-run" ]]; then
  dry_run=true
  shift
fi
if [[ "$#" != 1 ]]; then
  echo "usage: $0 [--dry-run] <run-id>" >&2
  exit 2
fi
run_id="$1"
repo="${GITHUB_REPOSITORY:-jlong/shelbi}"
max_attempts="${MAX_ATTEMPTS:-4}"
rerun="gh run rerun $run_id --repo $repo --failed"

say() {
  echo "$1"
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    printf '%s\n\n' "$1" >> "$GITHUB_STEP_SUMMARY"
  fi
}

run="$(gh api "repos/$repo/actions/runs/$run_id")"
attempt="$(jq -r .run_attempt <<<"$run")"
if [[ "$(jq -r .status <<<"$run")" != "completed" ]]; then
  say "Run $run_id is on attempt $attempt and not finished; nothing to do."
  exit 0
fi

# Skipped jobs only wait for the one before them; GitHub runs them again with it.
jobs="$(gh api --paginate "repos/$repo/actions/runs/$run_id/jobs?per_page=100" \
  | jq -r '.jobs[] | select(.conclusion | IN("success", "skipped", "neutral") | not)
           | [.id, .conclusion, .name] | @tsv')"
if [[ -z "$jobs" ]]; then
  say "Every job of run $run_id (attempt $attempt) succeeded or was skipped."
  exit 0
fi

no_runner=0
other=0
while IFS=$'\t' read -r id conclusion name; do
  # `cancelled` alone could be a person's doing; GitHub's annotation says why.
  if [[ "$conclusion" == "cancelled" ]] \
    && gh api "repos/$repo/check-runs/$id/annotations" \
      | jq -e 'any(.[]; .message | test("not acquired by Runner"))' > /dev/null; then
    no_runner=$((no_runner + 1))
    say "- $name: never got a runner"
  else
    other=$((other + 1))
    say "- $name: $conclusion"
  fi
done <<<"$jobs"

if (( other > 0 )); then
  say "Not run again: a missing runner is not all that is wrong. See \"No free macOS runner\" in docs/release.md."
elif [[ "$dry_run" == true ]]; then
  say "Only runners were missing (attempt $attempt). To run what is left: $rerun"
elif (( attempt >= max_attempts )); then
  say "Only runners were missing, but that was attempt $attempt. When runners are free again: $rerun"
  echo "::error title=Release unfinished: no macOS runner::GitHub had no runner in $attempt attempts. When runners are free again: $rerun"
  exit 1
else
  gh run rerun "$run_id" --repo "$repo" --failed
  say "Only runners were missing. Started attempt $((attempt + 1)) of at most $max_attempts."
fi
