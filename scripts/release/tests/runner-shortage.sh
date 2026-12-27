#!/usr/bin/env bash
# Tests for merge-tap-pr.sh and retry-without-runner.sh: what each does with
# every way a check or a job can end. Needs bash, git and jq; no network.
#
# Usage:
#   scripts/release/tests/runner-shortage.sh
#
# `gh` is a stand-in that answers with recorded output (fixtures/):
#   tap-success     jlong/homebrew-shelbi#25 (v0.16.0)
#   tap-no-runner   jlong/homebrew-shelbi#27 (v0.18.0), merged by mistake
#   tap-failure     jlong/homebrew-shelbi#10, `brew audit` failed
#   tap-missing     jlong/homebrew-shelbi#21, no workflow ran
#   tap-skipped     Homebrew/brew#25163, its own `test`, skipped
#   tap-cancelled   Homebrew/brew#25188, its `syntax`: one check superseded by
#                   another, which passed
#   *-no-runner     jlong/shelbi run 52117704646, attempt 1 (v0.18.0)
#   annotations-cancelled   jlong/shelbi job 161141173809, superseded
# The recorded pull requests are over by now, so the stand-in says they are open
# at the commit under test, and calls the check `test`. Nothing else is changed.
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
scripts="$(dirname "$here")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# The developer's own git settings (signing, hooks) stay out of it.
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.com
export GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.com
export FIXTURES="$here/fixtures" WORK="$work"
export POLL_SECONDS=0 REGISTER_POLLS=3 FINISH_POLLS=5
export GITHUB_RUN_ID=42 GITHUB_REPOSITORY=jlong/shelbi
unset GITHUB_STEP_SUMMARY RESTARTS MAX_ATTEMPTS

mkdir "$work/bin"
cat > "$work/bin/gh" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
case "$1 $2" in
  "api graphql")
    # The next answer in the queue; the last one repeats.
    answer="$(head -n 1 "$WORK/answers")"
    if [[ "$(wc -l < "$WORK/answers")" -gt 1 ]]; then
      sed 1d "$WORK/answers" > "$WORK/answers.new"
      mv "$WORK/answers.new" "$WORK/answers"
    fi
    sha="$(git rev-parse HEAD)"
    edit='.' fixture="$answer"
    case "$answer" in
      unreadable) echo "gh: HTTP 502" >&2; exit 1 ;;
      running) fixture=tap-success edit='(.. | objects | select(has("conclusion"))) |= (.status = "QUEUED" | .conclusion = null)' ;;
      other-head) fixture=tap-success sha=0000000000000000000000000000000000000000 ;;
      merged) fixture=tap-success edit='.data.resource.state = "MERGED"' ;;
      closed) fixture=tap-success edit='.data.resource.state = "CLOSED"' ;;
    esac
    jq --arg sha "$sha" '
      .data.resource |= (.state = "OPEN" | .headRefOid = $sha | .headRefName = "shelbi-9.9.9"
        | .commits.nodes[0].commit.oid = $sha)
      | (.. | objects | select(has("conclusion")) | .name) = "test"
      | '"$edit" "$FIXTURES/$fixture.json"
    ;;
  "pr merge" | "run rerun") echo "$*" >> "$WORK/did" ;;
  api\ *)
    for path in "$@"; do :; done
    case "$path" in
      */annotations)
        id="${path%/annotations}"
        cat "$FIXTURES/$(cat "$WORK/annotations-${id##*/}" 2>/dev/null || echo annotations-cancelled).json"
        ;;
      */jobs*) cat "$WORK/jobs.json" ;;
      *) cat "$WORK/run.json" ;;
    esac
    ;;
  *) echo "unexpected: gh $*" >&2; exit 64 ;;
esac
STUB
chmod +x "$work/bin/gh"
export PATH="$work/bin:$PATH"

failed=0
check() { # <what> <command...>
  local what="$1"
  shift
  if "$@"; then
    echo "ok    $name: $what"
  else
    echo "FAIL  $name: $what"
    sed 's/^/      | /' "$work/out"
    failed=1
  fi
}
exited() { [[ "$code" == "$1" ]]; }
says() { grep -qF -- "$1" "$work/out"; }
did() { grep -qxF -- "$1" "$work/did"; }
did_nothing() { [[ ! -s "$work/did" ]]; }
pushed() { [[ "$(git --git-dir "$work/tap.git" rev-list --count shelbi-9.9.9)" == "$(($1 + 1))" ]]; }

url=https://github.com/jlong/homebrew-shelbi/pull/27

tap() { # <name> <answer...>
  name="$1"
  shift
  rm -rf "$work/tap" "$work/tap.git"
  git init --quiet --bare "$work/tap.git"
  git init --quiet -b shelbi-9.9.9 "$work/tap"
  git -C "$work/tap" commit --quiet --allow-empty -m "shelbi 9.9.9"
  git -C "$work/tap" remote add origin "$work/tap.git"
  git -C "$work/tap" push --quiet origin shelbi-9.9.9
  printf '%s\n' "$@" > "$work/answers"
  : > "$work/did"
  code=0
  (cd "$work/tap" && "$scripts/merge-tap-pr.sh" "$url") > "$work/out" 2>&1 || code=$?
}
merges() {
  check "succeeds" exited 0
  check "merges the tested commit" \
    did "pr merge $url --squash --delete-branch --match-head-commit $(git -C "$work/tap" rev-parse HEAD)"
}
refuses() { # <restarts> <message>
  check "fails" exited 1
  check "does not merge" did_nothing
  check "starts test again $1 times" pushed "$1"
  check "says '$2'" says "$2"
}
again="gh run rerun 42 --repo jlong/shelbi --failed"

tap "passed" tap-success
merges
check "starts nothing again" pushed 0
tap "passed after a wait" tap-missing other-head running unreadable running tap-success
merges

tap "failed" tap-failure
refuses 0 "test failure https://github.com/jlong/homebrew-shelbi/actions/runs/30711946950"
check "is not called a runner shortage" test -z "$(grep -i shortage "$work/out")"
tap "skipped" tap-skipped
refuses 0 "test skipped"
tap "cancelled by someone" tap-cancelled
refuses 0 "test cancelled"
tap "missing" tap-missing
refuses 0 "its test never started"
tap "never finishes" running
refuses 0 "did not finish in time"
tap "unreadable" unreadable
refuses 0 "its checks could not be read"
tap "someone else pushed" other-head
refuses 0 "not the one this job pushed"
tap "closed" closed
refuses 0 "closed without merging"

tap "no runner once" tap-no-runner tap-missing running tap-success
merges
check "starts test again once" pushed 1
tap "no runner, then a failure" tap-no-runner running tap-failure
refuses 1 "test failure"
tap "no runner at all" tap-no-runner
refuses 3 "runner shortage"
check "says how to go on" says "$again"

tap "merged by hand" merged
check "succeeds" exited 0
check "does not merge" did_nothing

release() { # <name> <annotations of the cancelled job> <jq edit of the jobs> <jq edit of the run> [flags]
  name="$1"
  rm -f "$work"/annotations-*
  echo "$2" > "$work/annotations-161167044836"
  jq "$3" "$FIXTURES/jobs-no-runner.json" > "$work/jobs.json"
  jq "$4" "$FIXTURES/run-no-runner.json" > "$work/run.json"
  shift 4
  : > "$work/did"
  code=0
  "$scripts/retry-without-runner.sh" "$@" 42 > "$work/out" 2>&1 || code=$?
}

release "release job without a runner" annotations-no-runner . .
check "succeeds" exited 0
check "runs it again" did "run rerun 42 --repo jlong/shelbi --failed"
check "names the job" says "Build release artifacts: never got a runner"
release "the same, asked only" annotations-no-runner . . --dry-run
check "succeeds" exited 0
check "starts nothing" did_nothing
check "says how to go on" says "$again"
release "last attempt" annotations-no-runner . '.run_attempt = 4'
check "fails" exited 1
check "starts nothing" did_nothing
check "says how to go on" says "$again"
release "release job cancelled by someone" annotations-cancelled . .
check "starts nothing" did_nothing
check "says so" says "Build release artifacts: cancelled"
release "a real failure next to it" annotations-no-runner \
  '(.jobs[] | select(.name == "Prepare downstream publication") | .conclusion) = "failure"' .
check "starts nothing" did_nothing
check "tells them apart" says "Prepare downstream publication: failure"
check "tells them apart" says "Build release artifacts: never got a runner"
release "already running again" annotations-no-runner . '.status = "queued"'
check "succeeds" exited 0
check "starts nothing" did_nothing
release "nothing wrong" annotations-no-runner '(.jobs[].conclusion) = "success"' .
check "succeeds" exited 0
check "starts nothing" did_nothing

exit "$failed"
