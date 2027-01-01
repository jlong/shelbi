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
#   IDLE_BACKGROUND=1  after settling, a small window of another process takes
#                      focus: the app's windows stay on screen but inactive
#   IDLE_OUTPUT=S      the orchestrator prints a line every S seconds instead
#                      of staying silent (visible agent output)
#   IDLE_VIEW=V        open the project on view V (`tasks`: the Issues board)
#                      instead of the Chat; with IDLE_OUTPUT, the output is
#                      hidden, and should draw nothing
#   IDLE_JSON=F        also append the result to F as one JSON line (what
#                      `scripts/perf/check.sh` reads); IDLE_LABEL names it
#   IDLE_SPAWNLOG=D    load D (`scripts/perf/spawnlog.c`, compiled) into the
#                      app and the sandbox's daemon, and count the child
#                      processes each starts while idle
#   IDLE_SAMPLE=1      also `sample` the app's main thread for 5 s while
#                      measuring (a symbolized build names the frames:
#                      CARGO_PROFILE_RELEASE_STRIP=none
#                      CARGO_PROFILE_RELEASE_DEBUG=line-tables-only)
#
# Launches the full app (window, sidebar, refresh pipeline, control watch) on
# a sandboxed project whose orchestrator "agent" is `sleep`, so its Chat view
# is attached to a live, quiet session. After the settle time (counted from
# that attach; default 20 s:
# the cursor blinks for 10 s after the last activity, then stops) it reads the
# app's CPU time twice, `measure` seconds apart (default 20), and counts the
# frames the terminal painted in that window (its per-frame trace events),
# the window draws (each one renders, lays out, paints and presents the whole
# window) and the frame requests behind them, by source (`src/frame_trace.rs`;
# a draw no request asked for came from a `notify`: new data or output).
# Prints CPU as a share of one core, the app's and the sandbox daemon's (the
# hub) apart, each one's resident memory, and beside them the window server's
# (all of it, not the app's share: what the system animates for the app costs
# it) and the machine's load.
#
# The screen must be unlocked and awake: a locked one hides every window, and a
# hidden window draws nothing. So does one that other windows cover, or that is
# on another Space, and its low CPU says nothing: check the "visible" line
# (`visible_pct` and `screen_locked` in the JSON).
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
SPAWNLOG="${IDLE_SPAWNLOG:-}"

R="$(mktemp -d /tmp/shi.XXXX)"
PROJECT=idle
REPO="${R}/repo"
app_pid=""
focus_pid=""

sb() {
  env -u SHELBI_HOME -u SHELBI_PROJECT -u SHELBI_SESSION -u SHELBI_MANAGED_CONTEXT \
    -u SHELBI_HUB_SOCK -u SHELBI_CONTROL_SOCK -u SHELBI_REMOTE_HUB_SOCK -u SHELBI_HUB_ADDR \
    -u SHELBI_HUB_IDENTITY -u SHELBI_WORKSPACE -u SHELBI_AGENT -u TASK_ID -u PROJECT SHELBI_ROOT="${R}" "$@"
}
# sb_bg <log> <command...>: `sb` in the background; its pid in `bg_pid`.
sb_bg() {
  local log="$1"; shift
  env -u SHELBI_HOME -u SHELBI_PROJECT -u SHELBI_SESSION -u SHELBI_MANAGED_CONTEXT \
    -u SHELBI_HUB_SOCK -u SHELBI_CONTROL_SOCK -u SHELBI_REMOTE_HUB_SOCK -u SHELBI_HUB_ADDR \
    -u SHELBI_HUB_IDENTITY -u SHELBI_WORKSPACE -u SHELBI_AGENT -u TASK_ID -u PROJECT SHELBI_ROOT="${R}" "$@" >"${log}" 2>&1 &
  bg_pid=$!
}

# The screen is locked (every window occluded: nothing lays out or draws).
screen_locked() { ioreg -n Root -d1 2>/dev/null | grep -q '"CGSSessionScreenIsLocked"=Yes' && echo 1 || echo 0; }
# A run that couldn't measure: say why in IDLE_JSON, so it reads incomplete.
failed() {
  echo "$1"
  if [ -n "${IDLE_JSON:-}" ]; then
    python3 -c 'import json,sys; print(json.dumps({"suite": "desktop", "scenario": sys.argv[1], "error": sys.argv[2], "screen_locked": sys.argv[3] == "1"}))' \
      "${IDLE_LABEL:-idle}" "$1" "$(screen_locked)" >> "${IDLE_JSON}"
  fi
}

cleanup() {
  pids="${app_pid} ${focus_pid}"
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
inject=()
[ -n "${SPAWNLOG}" ] && inject=(env "DYLD_INSERT_LIBRARIES=${SPAWNLOG}" "SHELBI_SPAWNLOG=${R}/spawn.log")
sb_bg "${R}/daemon.log" ${inject[@]+"${inject[@]}"} "${SHELBI_BIN}" daemon run
daemon_pid="${bg_pid}"
for _ in $(seq 1 100); do [ -S "${R}/hub.sock" ] && break; sleep 0.1; done
[ -S "${R}/hub.sock" ] || { failed "the sandbox daemon didn't start:"; tail -20 "${R}/daemon.log"; exit 1; }
launch_arg="${PROJECT}"; [ "${WINDOWS}" -gt 1 ] && launch_arg=""
NO_COLOR=1 RUST_LOG="warn,shelbi_desktop::terminal=debug,shelbi_desktop::terminal::frame=trace,shelbi_desktop::frame=trace" \
  sb_bg "${R}/app.log" ${inject[@]+"${inject[@]}"} "${DESKTOP_BIN}" ${launch_arg}
app_pid="${bg_pid}"
# The settle time counts from the Chat view's attach (a loaded machine can
# take a while to get there), waiting at most 90 s for it.
if [ -z "${VIEW}" ]; then
  for _ in $(seq 1 900); do
    grep -q " attached" "${R}/app.log" 2>/dev/null && break
    kill -0 "${app_pid}" 2>/dev/null || break
    sleep 0.1
  done
fi
sleep "${SETTLE}"
kill -0 "${app_pid}" 2>/dev/null || { failed "the app exited:"; tail -20 "${R}/app.log"; exit 1; }
if [ -z "${VIEW}" ] && ! grep -q " attached" "${R}/app.log"; then
  failed "the Chat view's terminal never attached (it attaches once its window lays out); the app's log:"
  tail -30 "${R}/app.log"
  sb "${SHELBI_BIN}" session ls 2>&1 | tail -5
  exit 1
fi
if [ "${BACKGROUND}" = 1 ]; then
  # Not another app's activation: that can switch to the Space its windows are
  # on, and take the measured ones off the screen.
  osascript -l JavaScript - >/dev/null 2>&1 <<'JS' &
ObjC.import("Cocoa");
const app = $.NSApplication.sharedApplication;
app.setActivationPolicy(1);
const win = $.NSWindow.alloc.initWithContentRectStyleMaskBackingDefer($.NSMakeRect(8, 8, 160, 40), 1, 2, false);
win.makeKeyAndOrderFront(null);
app.activateIgnoringOtherApps(true);
$.NSRunLoop.currentRunLoop.runUntilDate($.NSDate.dateWithTimeIntervalSinceNow(600));
JS
  focus_pid=$!
  disown # or bash prints the helper's whole text when cleanup ends it
  sleep 2
fi

# visible: how much of each of the app's windows shows, by the windows in front
# of it, and which app has the focus.
visible() {
  osascript -l JavaScript - "${app_pid}" 2>/dev/null <<'JS'
ObjC.import("Cocoa");
ObjC.import("CoreGraphics");
function run([pid]) {
  const list = ObjC.deepUnwrap(ObjC.castRefToObject($.CGWindowListCopyWindowInfo(1 | 16, 0)));
  const front = [], shares = [];
  for (const w of list.filter((w) => w.kCGWindowLayer === 0 && w.kCGWindowAlpha > 0.9)) {
    const b = w.kCGWindowBounds;
    if (w.kCGWindowOwnerPID === Number(pid) && b.Width > 300) {
      let free = 0;
      for (let i = 0; i < 400; i++) {
        const x = b.X + ((i % 20) + 0.5) * b.Width / 20, y = b.Y + (Math.floor(i / 20) + 0.5) * b.Height / 20;
        if (!front.some((f) => x >= f.X && x < f.X + f.Width && y >= f.Y && y < f.Y + f.Height)) free++;
      }
      shares.push(Math.round(free / 4) + "%");
    }
    front.push(b);
  }
  const active = $.NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier === Number(pid);
  return (shares.join(" ") || "none, the windows were hidden") + (active ? ", focused" : ", not focused");
}
JS
}
visible_before="$(visible)"

cpu_seconds() { # <pid>: ps TIME as [[dd-]hh:]mm:ss.ss -> seconds
  ps -o time= -p "$1" | awk -F'[:-]' '{ s = 0; for (i = 1; i <= NF; i++) s = s * 60 + $i; print s }'
}
rss_kib() { ps -o rss= -p "$1" | tr -d ' '; }
spawn_lines() { if [ -f "${R}/spawn.log" ]; then wc -l < "${R}/spawn.log" | tr -d ' '; else echo 0; fi; }
frames() { grep -c "terminal::frame" "${R}/app.log"; }
draws() { grep -c "shelbi_desktop::frame: " "${R}/app.log"; }
lines_before=$(frames); draws_before=$(draws); log_before=$(wc -l < "${R}/app.log")
server_pid="$(pgrep -x WindowServer | head -1)"
spawn_before=$(spawn_lines); app_rss0=$(rss_kib "${app_pid}"); hub_rss0=$(rss_kib "${daemon_pid}")
h0=$(cpu_seconds "${daemon_pid}")
t0=$(cpu_seconds "${app_pid}"); s0=$(cpu_seconds "${server_pid:-0}"); start=$(python3 -c 'import time; print(time.time())')
if [ "${SAMPLE}" = 1 ]; then
  sample "${app_pid}" 5 -mayDie -file "${R}/sample.txt" >/dev/null 2>&1
  sleep "$(( MEASURE > 5 ? MEASURE - 5 : 0 ))"
else
  sleep "${MEASURE}"
fi
t1=$(cpu_seconds "${app_pid}"); s1=$(cpu_seconds "${server_pid:-0}"); end=$(python3 -c 'import time; print(time.time())')
h1=$(cpu_seconds "${daemon_pid}")
spawn_after=$(spawn_lines); app_rss1=$(rss_kib "${app_pid}"); hub_rss1=$(rss_kib "${daemon_pid}")
lines_after=$(frames); draws_after=$(draws)
visible_after="$(visible)"
sessions=$(sb "${SHELBI_BIN}" session ls 2>/dev/null | awk '$3=="live"' | wc -l | tr -d ' ')

python3 - "$t0" "$t1" "$start" "$end" "$((draws_after - draws_before))" "${s0:-0}" "${s1:-0}" <<'PY'
import os, sys
t0, t1, a, b, draws = *map(float, sys.argv[1:5]), int(sys.argv[5])
s0, s1 = map(float, sys.argv[6:8])
print(f"idle CPU: {100 * (t1 - t0) / (b - a):.2f}% of a core over {b - a:.1f} s")
print(f"window server CPU: {100 * (s1 - s0) / (b - a):.2f}% of a core; load: {os.getloadavg()[0]:.1f}")
print(f"window draws while idle: {draws} ({draws / (b - a):.1f}/s)")
PY
echo "visible: ${visible_before} at the start; ${visible_after} at the end"
echo "terminal frames painted while idle: $((lines_after - lines_before)) (in all since launch: ${lines_after})"
echo "frame requests while idle, by source:"
tail -n "+$((log_before + 1))" "${R}/app.log" | grep "shelbi_desktop::frame::source" \
  | sed -n 's/.*source="\{0,1\}\([^" ]*\).*/\1/p' | sort | uniq -c | sort -rn | sed 's/^/  /'
echo "window draws while idle, by window:"
tail -n "+$((log_before + 1))" "${R}/app.log" | grep "shelbi_desktop::frame: " \
  | sed -n 's/.*window=\([0-9]*\).*/\1/p' | sort | uniq -c | sed 's/^/  /'
echo "live sessions in the sandbox: ${sessions}"
echo "scenario: working=${WORKING} windows=${WINDOWS} background=${BACKGROUND} output=${OUTPUT:-none} view=${VIEW:-chat}"
locked=$(screen_locked)
[ "${locked}" = 1 ] && echo "note: the screen is locked, so every window is occluded and draws nothing"
tail -n "+$((log_before + 1))" "${R}/app.log" | grep "shelbi_desktop::frame::source" \
  | sed -n 's/.*source="\{0,1\}\([^" ]*\).*/\1/p' > "${R}/sources.txt"
python3 - "$t0" "$t1" "$h0" "$h1" "$start" "$end" "$((draws_after - draws_before))" \
  "$((lines_after - lines_before))" "${sessions}" "${locked}" "${R}/sources.txt" \
  "${app_rss0:-0}" "${app_rss1:-0}" "${hub_rss0:-0}" "${hub_rss1:-0}" \
  "${R}/spawn.log" "${spawn_before}" "${spawn_after}" "${app_pid}" "${daemon_pid}" "${SPAWNLOG:+1}" \
  "${visible_before}" "${visible_after}" "${s0:-0}" "${s1:-0}" <<'PY'
import collections, json, os, sys
v = sys.argv[1:]
t0, t1, h0, h1, a, b = map(float, v[0:6])
draws, frames, sessions, locked = int(v[6]), int(v[7]), int(v[8] or 0), v[9] == "1"
sources = collections.Counter(l.strip() for l in open(v[10]) if l.strip())
app_rss0, app_rss1, hub_rss0, hub_rss1 = map(int, v[11:15])
log, s0, s1, app, hub, injected = v[15], int(v[16]), int(v[17]), v[18], v[19], v[20] == "1"
# How much of the app's most visible window showed, the lower of the start
# and the end (0 when every window was hidden).
import re as _re
def _most(seen):
    shares = [int(x) for x in _re.findall(r"(\d+)%", seen)]
    return max(shares) if shares else 0
visible_pct = min(_most(v[21]), _most(v[22]))
wall = b - a
server_cpu = 100 * (float(v[24]) - float(v[23])) / wall if wall > 0 else 0.0
print(f"hub (sandbox daemon) CPU: {100 * (h1 - h0) / wall:.2f}% of a core")
print(f"memory: app {app_rss0 / 1024:.1f} -> {app_rss1 / 1024:.1f} MiB, hub {hub_rss0 / 1024:.1f} -> {hub_rss1 / 1024:.1f} MiB")
spawns = {}
if injected:
    lines = open(log, errors="replace").read().splitlines() if os.path.exists(log) else []
    loaded = {l.split()[1] for l in lines if l.startswith("loaded ")}
    for who, pid in (("app", app), ("hub", hub)):
        if pid not in loaded:
            print(f"{who} child-process starts: not counted (the interposer did not load)")
            continue
        got = [l.split(None, 3) for l in lines[s0:s1]]
        got = [g for g in got if len(g) == 4 and g[0] in ("spawn", "fork", "exec") and g[1] == pid]
        top = collections.Counter(os.path.basename(g[3]) for g in got).most_common(5)
        spawns[who] = round(len(got) * 60 / wall, 1)
        print(f"{who} child-process starts while idle: {len(got)} ({', '.join(f'{k} {n}' for k, n in top) or 'none'})")
env = os.environ
if env.get("IDLE_JSON"):
    result = {
        "suite": "desktop", "scenario": env.get("IDLE_LABEL") or "idle", "wall_s": round(wall, 1),
        "load_avg_1m": float(os.popen("sysctl -n vm.loadavg").read().split()[1]),
        "app_cpu_pct": round(100 * (t1 - t0) / wall, 3), "hub_cpu_pct": round(100 * (h1 - h0) / wall, 3),
        "draws_per_s": round(draws / wall, 2), "terminal_frames": frames,
        "frame_requests_per_s": round(sum(sources.values()) / wall, 2),
        "frame_requests_by_source": dict(sources.most_common()),
        "app_spawns_per_min": spawns.get("app"), "hub_spawns_per_min": spawns.get("hub"),
        "spawns_counted": injected and len(spawns) == 2,
        "app_rss_start_kib": app_rss0, "app_rss_end_kib": app_rss1,
        "hub_rss_start_kib": hub_rss0, "hub_rss_end_kib": hub_rss1,
        "live_sessions": sessions, "screen_locked": locked, "visible_pct": visible_pct, "window_server_cpu_pct": round(server_cpu, 2),
        "config": {k: env.get(k, "") for k in
                   ("IDLE_WORKING", "IDLE_WINDOWS", "IDLE_BACKGROUND", "IDLE_OUTPUT", "IDLE_VIEW")},
        "regress": env.get("SHELBI_BENCH_REGRESS", ""),
    }
    with open(env["IDLE_JSON"], "a") as f:
        f.write(json.dumps(result) + "\n")
PY
if [ "${SAMPLE}" = 1 ] && [ -f "${R}/sample.txt" ]; then
  out="${IDLE_SAMPLE_OUT:-/tmp/idle-cpu-sample.txt}"
  cp "${R}/sample.txt" "${out}" && echo "main-thread sample: ${out}"
fi
