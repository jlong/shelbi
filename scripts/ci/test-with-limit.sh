#!/usr/bin/env bash
# Run a test command under a time limit, with one retry.
#
# Usage:
#   scripts/ci/test-with-limit.sh cargo test --workspace
#
# app-ci.yml, arch-ci.yml and release.yml run the root suite through this.
# Compile the tests in a step before it (`cargo test --no-run`), so the limit
# covers running them and nothing else.
#
# The retry guards against timing flakiness under CI load (several test binaries
# hammer the machine at once). A broken test fails both attempts and still
# reddens the job; a retried flake is surfaced as a warning so it stays visible.
#
# The limit guards against a wedged test (a session that never detaches, a shell
# capture that never returns), which must fail the step, not hold the runner for
# the job's full length. When it is hit, the log says so on every attempt, and
# names the test binary that was running.
#
# This keeps time itself instead of using `timeout --signal=KILL`, which depends
# on the host: GNU's exits 137 and kills the whole process group, while the Rust
# one Ubuntu ships since 25.10 exits 124 and kills only its direct child. There,
# the test binary outlived cargo, ran on next to the retry, and wrote over the
# end of the log.
#
# Environment:
#   TEST_LIMIT_SECONDS  seconds each attempt may take (default 1800). Keep it at
#                       least half again as long as a healthy run takes: on
#                       2026-12-26 that was 900 to 1170 s for the root suite.
set -uo pipefail
# Job control gives each background job a process group of its own, so a test
# binary can be killed along with the cargo that started it.
set -m

limit="${TEST_LIMIT_SECONDS:-1800}"
attempts=2

if [ "$#" = 0 ]; then
  echo "usage: $0 <command> [args...]" >&2
  exit 2
fi

scratch="$(mktemp -d)"
log="$scratch/log"
pipe="$scratch/pipe"
hit="$scratch/hit"
mkfifo "$pipe"

command_pid=""
tee_pid=""
timer_pid=""

kill_group() {
  [ -z "$1" ] || kill -KILL -- "-$1" 2>/dev/null
}
cleanup() {
  kill_group "$timer_pid"
  kill_group "$command_pid"
  kill_group "$tee_pid"
  rm -rf "$scratch"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# What was running when the limit was hit: the last test binary cargo started,
# and any test in it that libtest reported as slow and that never finished.
running_at_the_limit() {
  sed $'s/\x1b\\[[0-9;]*m//g' "$log" | awk '
    /^ +(Running|Doc-tests) / { sub(/^ +/, ""); binary = $0; split("", slow); next }
    / has been running for over [0-9]+ seconds$/ { slow[$2] = 1; next }
    /^test .* \.\.\. / { delete slow[$2] }
    END {
      printf "%s", (binary == "" ? "no test binary had started" : "last started: " binary)
      for (name in slow) printf "; unfinished: %s", name
    }'
}

for ((attempt = 1; attempt <= attempts; attempt++)); do
  rm -f "$hit"
  echo "::group::$* (attempt $attempt of $attempts, limit ${limit}s)"

  tee "$log" < "$pipe" &
  tee_pid=$!
  "$@" > "$pipe" 2>&1 < /dev/null &
  command_pid=$!
  (
    sleep "$limit"
    : > "$hit"
    kill -KILL -- "-$command_pid"
  ) > /dev/null 2>&1 &
  timer_pid=$!
  disown "$timer_pid" # or bash reports it as killed

  rc=0
  wait "$command_pid" 2>/dev/null || rc=$?
  kill_group "$timer_pid"
  kill_group "$command_pid" # what a failed run left behind, before the retry
  # A stray process that left the group can still hold the pipe open. Give the
  # last output a moment to arrive, then stop listening, so that nothing is
  # printed after the verdict.
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    kill -0 "$tee_pid" 2>/dev/null || break
    sleep 0.5
  done
  kill_group "$tee_pid"
  wait "$tee_pid" 2>/dev/null
  command_pid="" tee_pid="" timer_pid=""
  echo
  echo "::endgroup::"

  if [ "$rc" = 0 ]; then
    exit 0
  fi
  if [ -e "$hit" ]; then
    verdict="hit the ${limit}s limit and was killed ($(running_at_the_limit))"
  else
    verdict="failed (exit $rc)"
  fi
  if [ "$attempt" -lt "$attempts" ]; then
    echo "::warning::$* $verdict on attempt $attempt of $attempts; retrying"
  else
    echo "::error::$* $verdict on attempt $attempt of $attempts, the last one"
  fi
done
exit 1
