#!/usr/bin/env bash
# Merge the Homebrew tap's release pull request once its `test` check passed.
#
# Usage (from the tap checkout, on the pull request's branch, pushed):
#   scripts/release/merge-tap-pr.sh <pr-url>
#
# This reads the check's conclusion itself, because `gh pr checks` can't be
# trusted with it: it prints a cancelled check as `fail` and exits 0, which
# merged v0.17.0 and v0.18.0 into the tap untested. Only a `test` that concluded
# with success, on the very commit this checkout pushed, leads to a merge.
# Failed, skipped, cancelled, missing or unreadable all fail the job and leave
# the pull request open.
#
# A `test` GitHub cancelled because no macOS runner was free says nothing about
# the formula, so it is started again a few times. That is done with an empty
# commit, not `gh run rerun`: the tap token may write contents and pull requests,
# and rerunning needs `actions: write` as well.
#
# Environment:
#   GH_TOKEN         a token that can push to the tap and merge there
#   POLL_SECONDS     pause between two looks at the check (default 15)
#   RESTARTS         times a `test` without a runner is started again (default 3)
#   REGISTER_POLLS   looks to wait for `test` to appear (default 20, 5 minutes)
#   FINISH_POLLS     looks to wait for it to finish (default 240, an hour)
set -euo pipefail

if [[ "$#" != 1 ]]; then
  echo "usage: $0 <pr-url>" >&2
  exit 2
fi
pr_url="$1"
poll_seconds="${POLL_SECONDS:-15}"
restarts="${RESTARTS:-3}"
register_polls="${REGISTER_POLLS:-20}"
finish_polls="${FINISH_POLLS:-240}"

# shellcheck disable=SC2016 # GraphQL variables, not the shell's
query='
query($url: URI!) {
  resource(url: $url) {
    ... on PullRequest {
      state
      headRefOid
      headRefName
      commits(last: 1) { nodes { commit {
        oid
        statusCheckRollup { contexts(first: 100) { nodes {
          ... on CheckRun {
            name status conclusion detailsUrl
            annotations(first: 20) { nodes { message } }
          }
        } } }
      } } }
    }
  }
}'

# One word for where the pull request stands, then what to show about it.
# The annotation is what tells a runner shortage from a person's cancel; the
# job's conclusion is `cancelled` for both.
# shellcheck disable=SC2016 # jq variables
verdict='
  .data.resource as $pr
  | if $pr.state == null then "unreadable"
    elif $pr.state == "MERGED" then "merged"
    elif $pr.state != "OPEN" then "closed"
    elif $pr.headRefOid != $sha or $pr.commits.nodes[0].commit.oid != $sha then "other-head"
    else
      [$pr.commits.nodes[0].commit.statusCheckRollup.contexts.nodes[]? | select(.name == "test")] as $tests
      | [$tests[] | select(.conclusion != "SUCCESS")] as $bad
      | if ($tests | length) == 0 then "missing"
        elif any($tests[]; .status != "COMPLETED") then "running"
        elif ($bad | length) == 0 then "passed"
        elif all($bad[]; .conclusion == "CANCELLED"
          and any(.annotations.nodes[]?; .message | test("not acquired by Runner")))
        then "no-runner \($bad[0].detailsUrl)"
        else "failed \([$bad[] | "\(.conclusion | ascii_downcase) \(.detailsUrl)"] | join(", "))"
        end
    end'

if [[ -n "${GITHUB_RUN_ID:-}" ]]; then
  rerun="gh run rerun $GITHUB_RUN_ID --repo ${GITHUB_REPOSITORY:-jlong/shelbi} --failed"
else
  rerun="gh run rerun <release run> --repo jlong/shelbi --failed"
fi

fail() { # <title> <message>
  echo "::error title=$1::$2"
  exit 1
}

restarted=0
running=0 # looks that found `test` queued or running, since it last started
idle=0    # looks in a row that found nothing to wait for
last=""
while true; do
  sha="$(git rev-parse HEAD)"
  # A read that fails is a look that saw nothing; it never counts as a pass.
  if response="$(gh api graphql -f query="$query" -f url="$pr_url")"; then
    state="$(jq -r --arg sha "$sha" "$verdict" <<<"$response")" || state="unreadable"
  else
    state="unreadable"
  fi
  if [[ "$state" != "$last" ]]; then
    echo "Tap test: $state"
    last="$state"
  fi

  case "$state" in
    passed)
      break
      ;;
    merged)
      echo "$pr_url is already merged."
      exit 0
      ;;
    closed)
      fail "Tap PR closed" "$pr_url was closed without merging. To open a new one: $rerun"
      ;;
    failed*)
      fail "Tap test did not pass" "Not merging $pr_url: test ${state#failed }. If the formula is at fault, fix it first; to try again: $rerun"
      ;;
    no-runner*)
      if (( restarted >= restarts )); then
        fail "No macOS runner for the tap's test" "This is a runner shortage at GitHub, not a failed test: it never got a runner in $((restarted + 1)) tries (${state#no-runner }). $pr_url is open and not merged, and Homebrew still serves the previous version. When runners are free again: $rerun"
      fi
      restarted=$((restarted + 1))
      echo "::warning title=No macOS runner for the tap's test::GitHub cancelled it before it started (${state#no-runner }). Starting it again ($restarted of $restarts)."
      git commit --quiet --allow-empty -m "Run test again: GitHub had no runner for it"
      git push origin "HEAD:refs/heads/$(jq -r '.data.resource.headRefName' <<<"$response")"
      running=0
      idle=0
      last=""
      ;;
    running)
      running=$((running + 1))
      idle=0
      ;;
    *)
      idle=$((idle + 1))
      ;;
  esac

  if (( running > finish_polls || idle > register_polls )); then
    case "$state" in
      running) reason="its test did not finish in time" ;;
      missing) reason="its test never started (if it only changes Casks/, the tap's CI may not cover that: see \"No free macOS runner\" in docs/release.md)" ;;
      other-head) reason="its newest commit is not the one this job pushed ($sha)" ;;
      *) reason="its checks could not be read" ;;
    esac
    fail "Tap test did not pass" "Not merging $pr_url: $reason. To try again: $rerun"
  fi
  sleep "$poll_seconds"
done

# --match-head-commit: merge what was tested, or nothing.
gh pr merge "$pr_url" --squash --delete-branch --match-head-commit "$sha"
