#!/usr/bin/env bash
# Shelbi's local performance regression check (macOS): one command runs the
# hub and desktop scenarios in sandboxes, judges them against
# scripts/perf/budgets.json, and says PASS, REGRESSION or INCONCLUSIVE.
# Read scripts/perf/README.md for what each scenario covers.
#
# Usage: scripts/perf/check.sh [options]
#   --runs N          runs per scenario (default 3; CPU and latency take the
#                     median, and a FAIL needs every run over budget)
#   --quick           1 run, shorter windows (about 6 minutes; a smoke test,
#                     not a release check: CPU overshoots read NOISY)
#   --only hub|desktop|active
#                     one suite (repeatable); default all three
#   --no-build        use the binaries already built
#   --hub-bin BIN     the `shelbi` to measure (default target/release/shelbi;
#                     also $PERF_SHELBI_BIN). $SHELBI_BIN is ignored: a
#                     Shelbi pane exports it, naming the installed build
#   --desktop-bin BIN the `shelbi-desktop` (a `bench` build; default
#                     desktop/target/release/shelbi-desktop; $PERF_DESKTOP_BIN)
#   --out DIR         where results go (default target/perf/<time>)
#   --self-test       run the regressions on purpose and require the budgets
#                     to catch them: the hub's with --before-hub, the
#                     desktop's (a per-vsync loop; dots gpui draws) with
#                     SHELBI_BENCH_REGRESS
#   --before-hub BIN  a hub build from before hub-idle-cpu (0.18.0), for
#                     --self-test
#
# Exit: 0 PASS, 1 REGRESSION (a budget measured over), 3 INCONCLUSIVE (noisy
# or incomplete: nothing measured over, but not a pass either), 2 usage or
# build error.
#
# Nothing here touches ~/.shelbi, the live hub or a real project: every
# daemon, session and app runs in its own root under /tmp with the hub's
# socket variables unset, and each script tears down only what it started.
# The desktop and active suites open windows (the app takes focus for each
# idle run): leave the machine alone while they run, with the screen
# unlocked, or they come back INCOMPLETE.

set -uo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "${here}/../.." && pwd)"
RUNS=3
QUICK=0
SUITES=()
BUILD=1
OUT=""
SELF_TEST=0
BEFORE_HUB=""
while [ $# -gt 0 ]; do
  case "$1" in
    --runs) RUNS="$2"; shift ;;
    --quick) QUICK=1; RUNS=1 ;;
    --only) SUITES+=("$2"); shift ;;
    --no-build) BUILD=0 ;;
    --out) OUT="$2"; shift ;;
    --self-test) SELF_TEST=1 ;;
    --before-hub) BEFORE_HUB="$2"; shift ;;
    --hub-bin) PERF_SHELBI_BIN="$2"; BUILD=0; shift ;;
    --desktop-bin) PERF_DESKTOP_BIN="$2"; BUILD=0; shift ;;
    -h|--help) sed -n '2,37p' "$0"; exit 0 ;;
    *) echo "check.sh: unknown option $1 (see --help)"; exit 2 ;;
  esac
  shift
done
[ "$(uname -s)" = Darwin ] || { echo "check.sh: macOS only (the desktop suites and the spawn interposer are)"; exit 2; }
[ ${#SUITES[@]} -eq 0 ] && SUITES=(hub desktop active)
want() { local s; for s in "${SUITES[@]}"; do [ "$s" = "$1" ] && return 0; done; return 1; }

# Windows: warmup/settle and measure seconds.
if [ "${QUICK}" = 1 ]; then
  HUB_WARM=20 HUB_MEASURE=30 DESK_SETTLE=15 DESK_MEASURE=15
else
  HUB_WARM=30 HUB_MEASURE=60 DESK_SETTLE=20 DESK_MEASURE=20
fi

OUT="${OUT:-${repo}/target/perf/$(date +%Y%m%d-%H%M%S)}"
mkdir -p "${OUT}"
RESULTS="${OUT}/results.jsonl"
: > "${RESULTS}"
echo "perf check: results in ${OUT}"

# Nothing of the Shelbi pane or hub this may run from reaches the scenarios:
# not its sockets, its project, or the binary it names.
for v in $(env | sed -n 's/^\(SHELBI_[A-Za-z0-9_]*\)=.*/\1/p'); do unset "$v"; done
unset TASK_ID PROJECT DESKTOP_BIN
SHELBI_BIN="${PERF_SHELBI_BIN:-${repo}/target/release/shelbi}"
DESKTOP_BIN="${PERF_DESKTOP_BIN:-${repo}/desktop/target/release/shelbi-desktop}"
echo "hub binary: ${SHELBI_BIN}"
if [ "${BUILD}" = 1 ]; then
  echo "building the hub (release) ..."
  (cd "${repo}" && cargo build --release -p shelbi) >"${OUT}/build-hub.log" 2>&1 \
    || { echo "hub build failed: ${OUT}/build-hub.log"; exit 2; }
  if want desktop || want active; then
    echo "building the desktop app (release, bench feature) ..."
    (cd "${repo}/desktop" && cargo build --release --features bench) >"${OUT}/build-desktop.log" 2>&1 \
      || { echo "desktop build failed: ${OUT}/build-desktop.log"; exit 2; }
  fi
fi
[ -x "${SHELBI_BIN}" ] || { echo "no ${SHELBI_BIN}: build it or set SHELBI_BIN"; exit 2; }
if want desktop || want active; then
  [ -x "${DESKTOP_BIN}" ] || { echo "no ${DESKTOP_BIN}: build it (--features bench) or set DESKTOP_BIN"; exit 2; }
fi

SPAWNLOG="${OUT}/spawnlog.dylib"
cc -dynamiclib -O2 -o "${SPAWNLOG}" "${here}/spawnlog.c" 2>"${OUT}/spawnlog-build.log" \
  || { echo "note: couldn't build the spawn interposer (${OUT}/spawnlog-build.log): starts won't be counted"; SPAWNLOG=""; }

loadavg() { sysctl -n vm.loadavg | awk '{print $2}'; }
locked() { ioreg -n Root -d1 2>/dev/null | grep -q '"CGSSessionScreenIsLocked"=Yes' && echo true || echo false; }
LOAD_START=$(loadavg)
if { want desktop || want active; } && [ "$(locked)" = true ]; then
  echo "warning: the screen is locked. Windows draw nothing on a locked screen, so the"
  echo "desktop and active suites will come back INCOMPLETE. Unlock it and rerun."
fi
WHEN=$(date -u +%Y-%m-%dT%H:%M:%SZ)

hub_bin="${SHELBI_BIN}"
if [ "${SELF_TEST}" = 1 ]; then
  if [ -n "${BEFORE_HUB}" ]; then
    hub_bin="${BEFORE_HUB}"
  elif want hub; then
    echo "note: --self-test without --before-hub: the hub's reproduction is skipped"
    SUITES=("${SUITES[@]/hub/}")
  fi
fi

if want hub; then
  scenarios=(local-1 local-4 down-1 down-3)
  [ "${SELF_TEST}" = 1 ] && scenarios=(local-1)
  for s in "${scenarios[@]}"; do
    for i in $(seq 1 "${RUNS}"); do
      echo "== hub ${s} (run ${i}/${RUNS}, ${HUB_WARM}+${HUB_MEASURE} s)"
      SHELBI_BIN="${hub_bin}" PERF_SPAWNLOG="${SPAWNLOG}" PERF_JSON="${RESULTS}" PERF_LABEL="run${i}" \
        "${here}/hub-idle.sh" "${s}" "${HUB_WARM}" "${HUB_MEASURE}" 2>&1 | tee -a "${OUT}/hub.log" \
        || echo "   (the run failed: it counts as incomplete)"
    done
  done
fi

# desktop scenario: label, then the idle-cpu.sh environment.
desktop_scenarios=(
  "quiet|"
  "working|IDLE_WORKING=1"
  "windows-2|IDLE_WORKING=1 IDLE_WINDOWS=2"
  "hidden-output|IDLE_OUTPUT=1 IDLE_VIEW=tasks"
)
if [ "${SELF_TEST}" = 1 ]; then
  # <scenario>@<regression>: the scenario's budgets, on a build with that
  # regression brought back (`elements/looping.rs`, `bench` builds only).
  desktop_scenarios=(
    "working@vsync-loop|IDLE_WORKING=1 SHELBI_BENCH_REGRESS=vsync-loop"
    "working@no-layers|IDLE_WORKING=1 SHELBI_BENCH_REGRESS=no-layers"
  )
fi
if want desktop; then
  for entry in "${desktop_scenarios[@]}"; do
    label="${entry%%|*}"; vars="${entry#*|}"
    for i in $(seq 1 "${RUNS}"); do
      echo "== desktop ${label} (run ${i}/${RUNS}, ${DESK_SETTLE}+${DESK_MEASURE} s)"
      # shellcheck disable=SC2086
      env ${vars} \
        SHELBI_BIN="${SHELBI_BIN}" DESKTOP_BIN="${DESKTOP_BIN}" IDLE_JSON="${RESULTS}" IDLE_LABEL="${label}" \
        IDLE_SPAWNLOG="${SPAWNLOG}" "${repo}/desktop/scripts/idle-cpu.sh" "${DESK_SETTLE}" "${DESK_MEASURE}" 2>&1 \
        | tee -a "${OUT}/desktop.log" || true
    done
  done
fi

if want active && [ "${SELF_TEST}" = 0 ]; then
  for i in $(seq 1 "${RUNS}"); do
    echo "== active: bench (stream claude through a session, many, churn) (run ${i}/${RUNS})"
    bench_json="${OUT}/bench-${i}.json"
    lock_before=$(locked)
    (cd "${repo}/desktop" && SHELBI_BENCH_CLI="${SHELBI_BIN}" "${DESKTOP_BIN}" --bench-term \
      --input claude --source session --skip-idle --on-top --json "${bench_json}" --label "run${i}") 2>&1 \
      | tee -a "${OUT}/active.log" || true
    lock_after=$(locked)
    sl=false; [ "${lock_before}" = true ] || [ "${lock_after}" = true ] && sl=true
    if [ -s "${bench_json}" ]; then
      python3 -c 'import json,sys; r=json.loads(open(sys.argv[1]).readline()); print(json.dumps({"suite":"active","scenario":"bench","label":sys.argv[2],"screen_locked":sys.argv[3]=="true","report":r}))' \
        "${bench_json}" "run${i}" "${sl}" >> "${RESULTS}"
    else
      echo "   (the bench wrote no result: it counts as incomplete)"
    fi
  done
fi

# Machine context, last, so the load average covers the whole run.
python3 - "${OUT}/machine.json" "${LOAD_START}" "$(loadavg)" "${WHEN}" "${RUNS}" "$(locked)" \
  "$("${hub_bin}" --version 2>/dev/null)" "$(git -C "${repo}" rev-parse --short HEAD)" \
  "$(git -C "${repo}" status --porcelain | head -1)" "${hub_bin}" "${SUITES[*]}" <<'PY'
import json, os, subprocess, sys
out, l0, l1, when, runs, locked, version, sha, dirty, hub_bin, suites = sys.argv[1:]
def sh(*a):
    try:
        return subprocess.run(a, capture_output=True, text=True, timeout=10).stdout.strip()
    except Exception:
        return ""
power = sh("pmset", "-g", "batt").splitlines()
m = {
    "hostname": sh("scutil", "--get", "LocalHostName") or sh("hostname"), "model": sh("sysctl", "-n", "hw.model"),
    "chip": sh("sysctl", "-n", "machdep.cpu.brand_string"),
    "ncpu": int(sh("sysctl", "-n", "hw.ncpu") or 1),
    "mem_gib": round(int(sh("sysctl", "-n", "hw.memsize") or 0) / 2**30),
    "macos": sh("sw_vers", "-productVersion"), "macos_build": sh("sw_vers", "-buildVersion"),
    "power": power[0].replace("Now drawing from ", "").strip("'") if power else "?",
    "load_start": float(l0), "load_end": float(l1), "when": when, "runs": int(runs),
    "screen_locked": locked == "true", "shelbi_version": version, "hub_binary": hub_bin,
    "git_sha": sha, "git_dirty": bool(dirty),
    "skipped_suites": [s for s in ("hub", "desktop", "active") if s not in suites.split()],
}
json.dump(m, open(out, "w"), indent=2)
PY

echo
summary_args=("${here}/budgets.json" "${RESULTS}" "${OUT}/machine.json")
[ "${SELF_TEST}" = 1 ] && summary_args+=(--self-test)
python3 "${here}/summarize.py" "${summary_args[@]}"
code=$?
echo "(summary: ${OUT}/summary.md)"
exit "${code}"
