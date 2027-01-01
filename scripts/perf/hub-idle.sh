#!/usr/bin/env bash
# Idle CPU, child-process starts and memory of a sandboxed hub daemon, with
# no client attached (macOS). One scenario per run; `scripts/perf/check.sh`
# runs them all and judges the results against `budgets.json`.
#
# Usage: scripts/perf/hub-idle.sh <scenario> [warmup-seconds] [measure-seconds]
#   local-1   1 local project, 4 workspaces
#   local-4   4 local projects, 4 workspaces each
#   down-1    1 project, 2 workspaces on a remote that doesn't answer
#   down-3    3 such projects on the same remote
#
#   $SHELBI_BIN       the `shelbi` CLI whose daemon is measured (default PATH)
#   $PERF_SPAWNLOG    scripts/perf/spawnlog.c compiled (check.sh builds it);
#                     without it child-process starts aren't counted
#   $PERF_JSON        append the result as one JSON line to this file
#   $PERF_LABEL       a name for the run, carried into the JSON
#
# The remote is faked: `ssh` on the daemon's PATH is a shim that logs its
# arguments and, as a host that drops every packet would, waits 5 seconds
# and fails (`-O` control commands fail at once, as with no master). The
# daemon's login-shell capture is pointed at a shim that prints the
# sandbox's own environment, so neither the user's rc files nor their real
# `ssh` or `gh` are involved, and a `tailscale` stub reports the tailnet
# down.
#
# Defaults: 30 s warmup (startup, first polls, the first relay failures),
# then 60 s measured. Everything runs in a fresh root under /tmp with the
# hub's socket variables unset; teardown signals only pids from the
# sandbox's own files and processes carrying its SHELBI_ROOT.

set -uo pipefail

SCENARIO="${1:-}"
WARMUP="${2:-30}"
MEASURE="${3:-60}"
SHELBI_BIN="${SHELBI_BIN:-$(command -v shelbi)}"
[ -x "${SHELBI_BIN}" ] || { echo "no shelbi CLI (set SHELBI_BIN)"; exit 2; }
case "${SCENARIO}" in
  local-1) projects=1 local_ws=4 remote_ws=0 ;;
  local-4) projects=4 local_ws=4 remote_ws=0 ;;
  down-1)  projects=1 local_ws=0 remote_ws=2 ;;
  down-3)  projects=3 local_ws=0 remote_ws=2 ;;
  *) echo "usage: $0 local-1|local-4|down-1|down-3 [warmup] [measure]"; exit 2 ;;
esac

R="$(mktemp -d /tmp/shh.XXXX)"
daemon_pid=""

cleanup() {
  pids="${daemon_pid}"
  [ -f "${R}/shelbi.pid" ] && pids="${pids} $(awk '{print $1}' "${R}/shelbi.pid")"
  for m in "${R}"/sessions/*/meta.json; do
    [ -f "$m" ] || continue
    pids="${pids} $(python3 -c 'import json,sys; print(json.load(open(sys.argv[1])).get("pid",""))' "$m")"
  done
  # Processes whose environment has exactly this SHELBI_ROOT (the pattern
  # travels in awk's environment, so neither awk nor ps matches itself).
  pids="${pids} $(ps eww -A -o pid=,command= 2>/dev/null \
    | PAT="SHELBI_ROOT=${R}" awk '{ if (index($0 " ", " " ENVIRON["PAT"] " ")) print $1 }')"
  for p in ${pids}; do kill "$p" 2>/dev/null; done
  alive=""
  for _ in $(seq 1 30); do
    alive=""; for p in ${pids}; do kill -0 "$p" 2>/dev/null && alive="${alive} $p"; done
    [ -z "${alive}" ] && break; sleep 0.1
  done
  for p in ${alive}; do kill -9 "$p" 2>/dev/null; done
  rm -rf "${R}"
}
trap cleanup EXIT

mkdir -p "${R}/bin" "${R}/projects" "${R}/far"
cat > "${R}/bin/login-shell" <<'SH'
#!/bin/sh
# The daemon runs `$SHELL -l -i -c env`: hand it this environment as is.
exec /usr/bin/env
SH
cat > "${R}/bin/ssh" <<SH
#!/bin/sh
# A remote that drops every packet.
printf '%s %s\n' "\$(date +%s)" "\$*" >> "${R}/ssh.log"
for a in "\$@"; do
  [ "\$a" = "-O" ] && { echo "Control socket connect(${R}/cm): No such file or directory" >&2; exit 255; }
done
sleep 5
echo "ssh: connect to host 10.255.255.1 port 22: Operation timed out" >&2
exit 255
SH
# The hub looks for `tailscale` on the login PATH first: this one says the
# tailnet is down, so the real one (and the real tailnet) stays out of it.
cat > "${R}/bin/tailscale" <<'SH'
#!/bin/sh
echo "Tailscale is stopped." >&2
exit 1
SH
chmod +x "${R}/bin/login-shell" "${R}/bin/ssh" "${R}/bin/tailscale"

# 1..n, and nothing for 0 (macOS `seq 1 0` counts down).
upto() { [ "$1" -ge 1 ] && seq 1 "$1"; }
for i in $(upto "${projects}"); do
  name="p${i}"
  repo="${R}/repo${i}"
  mkdir -p "${repo}"
  git -C "${repo}" init -q -b main
  git -C "${repo}" -c user.email=perf@shelbi.local -c user.name=perf -c commit.gpgsign=false \
    commit -q --allow-empty -m init
  {
    echo "name: ${name}"
    echo "repo: ${repo}"
    echo "default_branch: main"
    echo "orchestrator: { runner: quiet }"
    echo "agent_runners:"
    echo "  quiet: { command: sleep, flags: [\"1000000\"] }"
    echo "machines:"
    echo "  - { name: local, kind: local, work_dir: ${repo} }"
    [ "${remote_ws}" -gt 0 ] && echo "  - { name: far, kind: ssh, host: far.perf.invalid, work_dir: ${R}/far }"
    echo "workspaces:"
    for w in $(upto "${local_ws}"); do echo "  - { name: w${w}, machine: local }"; done
    for w in $(upto "${remote_ws}"); do echo "  - { name: r${w}, machine: far }"; done
  } > "${R}/projects/${name}.yaml"
  mkdir -p "${R}/projects/${name}"
  printf '{"open": true, "orchestrator_onboarded": true}\n' > "${R}/projects/${name}/state.json"
done

spawnlog="${R}/spawn.log"
: > "${spawnlog}"
inject=()
[ -n "${PERF_SPAWNLOG:-}" ] && inject=("DYLD_INSERT_LIBRARIES=${PERF_SPAWNLOG}" "SHELBI_SPAWNLOG=${spawnlog}")
env -i HOME="${HOME}" USER="${USER:-perf}" LOGNAME="${LOGNAME:-perf}" TMPDIR="${TMPDIR:-/tmp}" \
  LANG=en_US.UTF-8 SHELL="${R}/bin/login-shell" PATH="${R}/bin:/usr/bin:/bin:/usr/sbin:/sbin" \
  SHELBI_ROOT="${R}" ${inject[@]+"${inject[@]}"} "${SHELBI_BIN}" daemon run >"${R}/daemon.log" 2>&1 &
daemon_pid=$!
for _ in $(seq 1 100); do [ -S "${R}/hub.sock" ] && break; sleep 0.1; done
[ -S "${R}/hub.sock" ] || { echo "the sandbox daemon didn't start:"; tail -20 "${R}/daemon.log"; exit 1; }
sleep "${WARMUP}"
kill -0 "${daemon_pid}" 2>/dev/null || { echo "the daemon exited:"; tail -20 "${R}/daemon.log"; exit 1; }

cpu_seconds() { # ps TIME as [[dd-]hh:]mm:ss.ss -> seconds
  ps -o time= -p "$1" | awk -F'[:-]' '{ s = 0; for (i = 1; i <= NF; i++) s = s * 60 + $i; print s }'
}
rss_kib() { ps -o rss= -p "$1" | tr -d ' '; }
now() { python3 -c 'import time; print(time.time())'; }
lines() { [ -f "$1" ] && wc -l < "$1" | tr -d ' ' || echo 0; }

spawn0=$(lines "${spawnlog}"); ssh0=$(lines "${R}/ssh.log")
rss0=$(rss_kib "${daemon_pid}"); c0=$(cpu_seconds "${daemon_pid}"); t0=$(now)
sleep "${MEASURE}"
c1=$(cpu_seconds "${daemon_pid}"); t1=$(now); rss1=$(rss_kib "${daemon_pid}")
spawn1=$(lines "${spawnlog}"); ssh1=$(lines "${R}/ssh.log")
sessions=$(env -i HOME="${HOME}" PATH=/usr/bin:/bin SHELBI_ROOT="${R}" "${SHELBI_BIN}" session ls 2>/dev/null \
  | awk '$3=="live"' | wc -l | tr -d ' ')
load=$(sysctl -n vm.loadavg | awk '{print $2}')

python3 - "${SCENARIO}" "${daemon_pid}" "$c0" "$c1" "$t0" "$t1" "${rss0:-0}" "${rss1:-0}" \
  "${spawnlog}" "${spawn0}" "${spawn1}" "${R}/ssh.log" "${ssh0}" "${ssh1}" "${sessions}" "${load}" \
  "${PERF_SPAWNLOG:+1}" "${SHELBI_BIN}" <<'PY'
import collections, json, os, sys
(scenario, pid, c0, c1, t0, t1, rss0, rss1, spawnlog, s0, s1, sshlog, h0, h1,
 sessions, load, injected, binary) = sys.argv[1:]
pid = int(pid); wall = float(t1) - float(t0); per_min = 60.0 / wall
def window(path, a, b):
    try:
        with open(path, errors="replace") as f:
            return f.read().splitlines()[int(a):int(b)]
    except OSError:
        return []
loaded = False
try:
    with open(spawnlog, errors="replace") as f:
        loaded = any(l.split()[:2] == ["loaded", str(pid)] for l in f)
except OSError:
    pass
starts = [l.split(None, 3) for l in window(spawnlog, s0, s1)]
starts = [s for s in starts if len(s) == 4 and s[0] in ("spawn", "fork", "exec") and s[1] == str(pid)]
by_program = collections.Counter(os.path.basename(s[3]) for s in starts)
by_thread = collections.Counter(s[2].rstrip("0123456789-") or s[2] for s in starts)
ssh_lines = window(sshlog, h0, h1)
# A relay start is the long-lived master connection (ControlMaster=auto);
# control commands (-O) and one-shot reads (ControlMaster=no) aren't.
relay = sum(1 for l in ssh_lines if "ControlMaster=auto" in l and " -O " not in l)
notes = []
if injected and not loaded:
    notes.append("the spawn interposer did not load into the daemon (a hardened runtime?): starts not counted")
if not injected:
    notes.append("no spawn interposer (PERF_SPAWNLOG unset): starts not counted")
result = {
    "suite": "hub", "scenario": scenario, "label": os.environ.get("PERF_LABEL", ""),
    "binary": binary, "wall_s": round(wall, 1), "load_avg_1m": float(load),
    "hub_cpu_pct": round(100 * (float(c1) - float(c0)) / wall, 3),
    "hub_rss_start_kib": int(rss0), "hub_rss_end_kib": int(rss1),
    "spawns_counted": bool(injected and loaded),
    "hub_spawns_per_min": round(len(starts) * per_min, 1) if injected and loaded else None,
    "hub_spawns_by_program": dict(by_program.most_common()),
    "hub_spawns_by_thread": dict(by_thread.most_common(8)),
    "ssh_per_min": round(len(ssh_lines) * per_min, 1),
    "ssh_relay_starts_per_min": round(relay * per_min, 1),
    "live_sessions": int(sessions or 0), "notes": notes,
}
print(f"hub {scenario}: CPU {result['hub_cpu_pct']:.2f}% of a core over {wall:.0f} s (load {float(load):.1f})")
if result["spawns_counted"]:
    top = ", ".join(f"{k} {v * per_min:.1f}" for k, v in by_program.most_common(5)) or "none"
    print(f"  child-process starts: {result['hub_spawns_per_min']}/min ({top})")
print(f"  ssh starts (any process): {result['ssh_per_min']}/min, relay starts {result['ssh_relay_starts_per_min']}/min")
print(f"  memory: {int(rss0) / 1024:.1f} -> {int(rss1) / 1024:.1f} MiB; live sessions {sessions}")
for n in notes:
    print(f"  note: {n}")
out = os.environ.get("PERF_JSON")
if out:
    with open(out, "a") as f:
        f.write(json.dumps(result) + "\n")
PY
