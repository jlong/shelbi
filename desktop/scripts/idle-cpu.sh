#!/usr/bin/env bash
# Idle CPU of the real app with one attached session.
#
# Usage: desktop/scripts/idle-cpu.sh [settle-seconds] [measure-seconds]
#   $SHELBI_BIN    the `shelbi` CLI (default: `shelbi` on PATH)
#   $DESKTOP_BIN   the app (default: desktop/target/release/shelbi-desktop)
# Scenarios (`desktop-idle-cpu`), combinable:
#   IDLE_WORKING=1     the project has an agent at work (an In Progress card on
#                      its `dev` workspace), so its tab's dot breathes
#   IDLE_WINDOWS=N     N windows, each on a project of its own (each project's
#                      Chat attached to its own quiet session)
#   IDLE_BACKGROUND=1  after settling, Finder takes focus: the windows stay on
#                      screen but inactive
#   IDLE_OUTPUT=S      the orchestrator prints a line every S seconds instead
#                      of staying silent (visible agent output)
#   IDLE_VIEW=V        open the project on view V (`tasks`: the Issues board)
#                      instead of the Chat; with IDLE_OUTPUT, the output is
#                      hidden, and should draw nothing
#   IDLE_SAMPLE=1      also `sample` the app's main thread for 5 s while
#                      measuring (a symbolized build names the frames:
#                      CARGO_PROFILE_RELEASE_STRIP=none
#                      CARGO_PROFILE_RELEASE_DEBUG=line-tables-only)
#
# Launches the full app (window, sidebar, refresh pipeline, control watch) on
# a sandboxed project whose orchestrator "agent" is `sleep`, so its Chat view
# is attached to a live, quiet session. After the settle time (default 20 s:
# the cursor blinks for 10 s after the last activity, then stops) it reads the
# app's CPU time twice, `measure` seconds apart (default 20), and counts the
# frames the terminal painted in that window (its per-frame trace events),
# the window draws (each one renders, lays out, paints and presents the whole
# window) and the frame requests behind them, by source (`src/frame_trace.rs`;
# a draw no request asked for came from a `notify`: new data or output).
# Prints CPU as a share of one core.
#
# The app activates its window (it takes focus) for the run. Everything runs
# in a sandboxed root under /tmp with the hub's socket variables unset;
# teardown signals only the app's pid and pids from the sandbox's own files.

set -uo pipefail

SETTLE="${1:-20}"
MEASURE="${2:-20}"
here="$(cd "$(dirname "$0")" && pwd)"
SHELBI_BIN="${SHELBI_BIN:-$(command -v shelbi)}"
DESKTOP_BIN="${DESKTOP_BIN:-${here}/../target/release/shelbi-desktop}"
[ -x "${SHELBI_BIN}" ] || { echo "no shelbi CLI (set SHELBI_BIN)"; exit 2; }
[ -x "${DESKTOP_BIN}" ] || { echo "no ${DESKTOP_BIN}: cargo build --release"; exit 2; }

WORKING="${IDLE_WORKING:-0}"
WINDOWS="${IDLE_WINDOWS:-1}"
BACKGROUND="${IDLE_BACKGROUND:-0}"
OUTPUT="${IDLE_OUTPUT:-}"
VIEW="${IDLE_VIEW:-}"
SAMPLE="${IDLE_SAMPLE:-0}"

R="$(mktemp -d /tmp/shi.XXXX)"
PROJECT=idle
REPO="${R}/repo"
app_pid=""

sb() {
  env -u SHELBI_HOME -u SHELBI_PROJECT -u SHELBI_SESSION -u SHELBI_MANAGED_CONTEXT \
    -u SHELBI_HUB_SOCK -u SHELBI_CONTROL_SOCK -u SHELBI_REMOTE_HUB_SOCK -u SHELBI_HUB_ADDR \
    -u TASK_ID -u PROJECT SHELBI_ROOT="${R}" "$@"
}
# sb_bg <log> <command...>: `sb` in the background; its pid in `bg_pid`.
sb_bg() {
  local log="$1"; shift
  env -u SHELBI_HOME -u SHELBI_PROJECT -u SHELBI_SESSION -u SHELBI_MANAGED_CONTEXT \
    -u SHELBI_HUB_SOCK -u SHELBI_CONTROL_SOCK -u SHELBI_REMOTE_HUB_SOCK -u SHELBI_HUB_ADDR \
    -u TASK_ID -u PROJECT SHELBI_ROOT="${R}" "$@" >"${log}" 2>&1 &
  bg_pid=$!
}

cleanup() {
  pids="${app_pid}"
  [ -f "${R}/shelbi.pid" ] && pids="${pids} $(awk '{print $1}' "${R}/shelbi.pid")"
  for m in "${R}"/sessions/*/meta.json; do
    [ -f "$m" ] || continue
    pids="${pids} $(python3 -c 'import json,sys; print(json.load(open(sys.argv[1])).get("pid",""))' "$m")"
  done
  # Anything else started in the sandbox (the daemon the app or the TUI
  # launched, its sessions): processes whose environment has exactly this
  # SHELBI_ROOT. The pattern travels in awk's environment, never its argv, so
  # neither awk nor ps matches itself; the hub's processes don't carry it.
  pids="${pids} $(ps eww -A -o pid=,command= 2>/dev/null \
    | PAT="SHELBI_ROOT=${R}" awk '{ if (index($0 " ", " " ENVIRON["PAT"] " ")) print $1 }')"
  for p in ${pids}; do kill "$p" 2>/dev/null; done
  for _ in $(seq 1 30); do
    alive=""; for p in ${pids}; do kill -0 "$p" 2>/dev/null && alive="${alive} $p"; done
    [ -z "${alive}" ] && break; sleep 0.1
  done
  for p in ${alive}; do kill -9 "$p" 2>/dev/null; done
  rm -rf "${R}"
}
trap cleanup EXIT

mkdir -p "${R}/projects" "${REPO}"
git -C "${REPO}" init -q -b main
git -C "${REPO}" -c user.email=idle@shelbi.local -c user.name=idle -c commit.gpgsign=false commit -q --allow-empty -m init
if [ -n "${OUTPUT}" ]; then
  orch='{ command: sh, flags: ["-c", "while :; do date; sleep '"${OUTPUT}"'; done"] }'
else
  orch='{ command: sleep, flags: ["1000000"] }'
fi
projects=""
for i in $(seq 1 "${WINDOWS}"); do
  name="${PROJECT}"; [ "$i" -gt 1 ] && name="${PROJECT}${i}"
  projects="${projects} ${name}"
  cat > "${R}/projects/${name}.yaml" <<YAML
name: ${name}
repo: ${REPO}
default_branch: main
orchestrator: { runner: noop }
agent_runners:
  noop: ${orch}
machines:
  - { name: local, kind: local, work_dir: ${REPO} }
workspaces:
  - { name: dev, machine: local }
YAML
  # Set up and open, so the app goes straight to it (no onboarding).
  mkdir -p "${R}/projects/${name}"
  printf '{"open": true, "orchestrator_onboarded": true}\n' > "${R}/projects/${name}/state.json"
  [ -n "${VIEW}" ] && printf '{"view": "%s"}\n' "${VIEW}" > "${R}/projects/${name}/desktop-view.json"
  if [ "${WORKING}" = 1 ]; then
    # An In Progress card on `dev` with no status.yaml reads as a fresh
    # dispatch: working (`shelbi_state::slot_reads_working`).
    mkdir -p "${R}/projects/${name}/tasks"
    cat > "${R}/projects/${name}/tasks/busy.md" <<MD
---
id: busy
title: Busy
column: in-progress
assigned_to: dev
priority: 0
created_at: 2026-01-01T00:00:00Z
updated_at: 2026-01-01T00:00:00Z
---
An agent at work.
MD
  fi
done
if [ "${WINDOWS}" -gt 1 ]; then
  # One open window slot per project, side by side.
  python3 - "${R}/desktop-windows.json" ${projects} <<'PY'
import json, sys
path, names = sys.argv[1], sys.argv[2:]
slots = [{"project": n, "open": True, "tabs": [n],
          "frame": {"x": 40 + 60 * i, "y": 40 + 40 * i, "width": 1100, "height": 720}}
         for i, n in enumerate(names)]
json.dump({"slots": slots}, open(path, "w"))
PY
fi
cat > "${R}/config.yaml" <<YAML
desktop:
  cli_path: ${SHELBI_BIN}
YAML

# `sb_bg`, not `sb ... &`: backgrounding a shell function forks a subshell, and
# `$!` would be that subshell's pid rather than the app's. With several windows
# the app reopens the saved ones instead of opening a project of its own.
# With no daemon running the app shows its launch window, so the sandbox's own
# daemon starts first (its pid lands in the sandbox's shelbi.pid).
sb_bg "${R}/daemon.log" "${SHELBI_BIN}" daemon run
for _ in $(seq 1 100); do [ -S "${R}/hub.sock" ] && break; sleep 0.1; done
[ -S "${R}/hub.sock" ] || { echo "the sandbox daemon didn't start:"; tail -20 "${R}/daemon.log"; exit 1; }
launch_arg="${PROJECT}"; [ "${WINDOWS}" -gt 1 ] && launch_arg=""
NO_COLOR=1 RUST_LOG="warn,shelbi_desktop::terminal=debug,shelbi_desktop::terminal::frame=trace,shelbi_desktop::frame=trace" \
  sb_bg "${R}/app.log" "${DESKTOP_BIN}" ${launch_arg}
app_pid="${bg_pid}"
sleep "${SETTLE}"
kill -0 "${app_pid}" 2>/dev/null || { echo "the app exited:"; tail -20 "${R}/app.log"; exit 1; }
if [ -z "${VIEW}" ] && ! grep -q " attached" "${R}/app.log"; then
  echo "the Chat view's terminal never attached; the app's log:"
  tail -30 "${R}/app.log"
  sb "${SHELBI_BIN}" session ls 2>&1 | tail -5
  exit 1
fi
if [ "${BACKGROUND}" = 1 ]; then
  osascript -e 'tell application "Finder" to activate' >/dev/null 2>&1
  sleep 2
fi

cpu_seconds() { # ps TIME as [[dd-]hh:]mm:ss.ss -> seconds
  ps -o time= -p "${app_pid}" | awk -F'[:-]' '{ s = 0; for (i = 1; i <= NF; i++) s = s * 60 + $i; print s }'
}
frames() { grep -c "terminal::frame" "${R}/app.log"; }
draws() { grep -c "shelbi_desktop::frame: " "${R}/app.log"; }
lines_before=$(frames); draws_before=$(draws); log_before=$(wc -l < "${R}/app.log")
t0=$(cpu_seconds); start=$(python3 -c 'import time; print(time.time())')
if [ "${SAMPLE}" = 1 ]; then
  sample "${app_pid}" 5 -mayDie -file "${R}/sample.txt" >/dev/null 2>&1
  sleep "$(( MEASURE > 5 ? MEASURE - 5 : 0 ))"
else
  sleep "${MEASURE}"
fi
t1=$(cpu_seconds); end=$(python3 -c 'import time; print(time.time())')
lines_after=$(frames); draws_after=$(draws)
sessions=$(sb "${SHELBI_BIN}" session ls 2>/dev/null | awk '$3=="live"' | wc -l | tr -d ' ')

python3 - "$t0" "$t1" "$start" "$end" "$((draws_after - draws_before))" <<'PY'
import sys
t0, t1, a, b, draws = *map(float, sys.argv[1:5]), int(sys.argv[5])
print(f"idle CPU: {100 * (t1 - t0) / (b - a):.2f}% of a core over {b - a:.1f} s")
print(f"window draws while idle: {draws} ({draws / (b - a):.1f}/s)")
PY
echo "terminal frames painted while idle: $((lines_after - lines_before)) (in all since launch: ${lines_after})"
echo "frame requests while idle, by source:"
tail -n "+$((log_before + 1))" "${R}/app.log" | grep "shelbi_desktop::frame::source" \
  | sed -n 's/.*source="\{0,1\}\([^" ]*\).*/\1/p' | sort | uniq -c | sort -rn | sed 's/^/  /'
echo "live sessions in the sandbox: ${sessions}"
echo "scenario: working=${WORKING} windows=${WINDOWS} background=${BACKGROUND} output=${OUTPUT:-none} view=${VIEW:-chat}"
if [ "${SAMPLE}" = 1 ] && [ -f "${R}/sample.txt" ]; then
  out="${IDLE_SAMPLE_OUT:-/tmp/idle-cpu-sample.txt}"
  cp "${R}/sample.txt" "${out}" && echo "main-thread sample: ${out}"
fi
