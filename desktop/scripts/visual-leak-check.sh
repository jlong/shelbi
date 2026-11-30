#!/usr/bin/env bash
# Prove a visual-check run (`--visual-figma`, `--visual-views`) leaves no
# process behind.
#
#   scripts/visual-leak-check.sh [options] -- <shelbi-desktop args>
#
#   SHELBI_VISUAL_ONLY=settings scripts/visual-leak-check.sh -- --visual-figma /tmp/figma
#   scripts/visual-leak-check.sh --interrupt 20 -- --visual-figma /tmp/figma
#   SHELBI_VISUAL_THEME=dark scripts/visual-leak-check.sh --panic-at settings-general \
#     -- --visual-figma /tmp/figma
#
# Every run prints `sandbox: <dir>`, its sandboxed SHELBI_HOME (one per
# theme: an unthemed run re-runs itself once for dark and once for light).
# Once the run has exited this fails if any process still carries
# SHELBI_HOME or SHELBI_ROOT set to one of those directories, or if a
# directory is still there. It only looks: it never signals anything.
#
# Options:
#   --bin <path>        the binary (default: target/debug/shelbi-desktop,
#                       built with `cargo build --features visual-check`)
#   --interrupt <secs>  send SIGINT to the run's process group after <secs>,
#                       as Ctrl-C at a terminal does
#   --panic-at <screen> panic as `--visual-figma` saves <screen>
#                       (SHELBI_VISUAL_PANIC_AT)
#
# The run's own exit status doesn't fail the check (an interrupted or
# panicking run exits non-zero by design); a leak does.
set -euo pipefail

cd "$(dirname "$0")/.."
bin=target/debug/shelbi-desktop
interrupt=
panic_at=
while [ $# -gt 0 ]; do
  case "$1" in
    --bin) bin=$2; shift 2 ;;
    --interrupt) interrupt=$2; shift 2 ;;
    --panic-at) panic_at=$2; shift 2 ;;
    --) shift; break ;;
    *) echo "usage: visual-leak-check.sh [--bin <path>] [--interrupt <secs>] [--panic-at <screen>] -- <args>" >&2; exit 2 ;;
  esac
done
[ $# -gt 0 ] || { echo "visual-leak-check.sh: no shelbi-desktop arguments after --" >&2; exit 2; }
[ -x "$bin" ] || { echo "visual-leak-check.sh: no binary at $bin (cargo build --features visual-check)" >&2; exit 2; }

log=$(mktemp -t visual-leak-check)
trap 'rm -f "$log"' EXIT

# Job control puts the run in a process group of its own, so an interrupt
# reaches it and its themed children as Ctrl-C would, and never this script.
set -m
if [ -n "$panic_at" ]; then
  SHELBI_VISUAL_PANIC_AT=$panic_at "$bin" "$@" >"$log" 2>&1 &
else
  "$bin" "$@" >"$log" 2>&1 &
fi
run=$!
set +m
if [ -n "$interrupt" ]; then
  sleep "$interrupt"
  echo "sending SIGINT to the run's process group ($run)"
  kill -INT -- "-$run" 2>/dev/null || true
fi
status=0
wait "$run" || status=$?
echo "run exited with status $status"

sandboxes=$(sed -n 's/^sandbox: //p' "$log" | sort -u)
if [ -z "$sandboxes" ]; then
  tail -20 "$log" >&2
  echo "FAIL: the run printed no \`sandbox: <dir>\` line" >&2
  exit 1
fi

# A process stopping as the run exits gets a moment to finish.
sleep 1
# Every process's environment (`ps -E`; this user's processes), read once so
# no process of this check shows up in it.
table=$(ps -E -ww -A -o pid=,command=)
leaks=0
for dir in $sandboxes; do
  pids=$(printf '%s\n' "$table" \
    | grep -E "SHELBI_(HOME|ROOT)=$dir( |\$)" \
    | awk '{print $1}' || true)
  count=$(printf '%s' "$pids" | grep -c . || true)
  if [ -d "$dir" ]; then
    echo "FAIL: $dir is still there"
    leaks=$((leaks + 1))
  fi
  if [ "$count" -gt 0 ]; then
    echo "FAIL: $count process(es) still running with SHELBI_HOME=$dir: $(echo $pids)"
    leaks=$((leaks + count))
  else
    echo "ok    $dir: no process left, directory removed"
  fi
done
if [ "$leaks" -gt 0 ]; then
  echo "--- the run's last lines ---"
  tail -20 "$log"
  exit 1
fi
echo "no leaks"
