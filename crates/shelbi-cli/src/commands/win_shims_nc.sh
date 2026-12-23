#!/bin/sh
# Written by Shelbi (Windows only). Git Bash ships no `nc`, but Shelbi's agent
# instructions and hooks reach the hub with `nc -U <socket>`; this hands that
# form to `shelbi __hub-send`. Any other use goes to a real `nc` further down
# PATH, when there is one. Rewritten by Shelbi, so local edits don't last.

shelbi_nc_parse() {
  SOCK=
  WANT_HELP=
  OTHER=
  while [ $# -gt 0 ]; do
    case "$1" in
      -U) shift; SOCK=${1-} ;;
      -U*) SOCK=${1#-U} ;;
      -h) WANT_HELP=1 ;;
      # Flags a hub send may carry that change nothing here: this always
      # half-closes after stdin (-N), never lingers (-q), and has its own time
      # limit (-w).
      -N|-d|-v) ;;
      -q|-w) shift ;;
      -q*|-w*) ;;
      *) OTHER=1 ;;
    esac
    [ $# -gt 0 ] && shift
  done
}

shelbi_nc_real() {
  self_dir=$(cd "$(dirname "$0")" 2>/dev/null && pwd)
  old_ifs=$IFS
  IFS=:
  for d in $PATH; do
    IFS=$old_ifs
    [ -n "$d" ] || continue
    [ "$(cd "$d" 2>/dev/null && pwd)" = "$self_dir" ] && continue
    for f in "$d/nc" "$d/nc.exe"; do
      if [ -f "$f" ] && [ -x "$f" ]; then
        echo "$f"
        return 0
      fi
    done
  done
  IFS=$old_ifs
  return 1
}

shelbi_nc_parse "$@"

if [ -n "$WANT_HELP" ]; then
  # The Stop hook picks its flags from this text: "after EOF" reads as
  # OpenBSD netcat, so it sends with `-N -U`, which this accepts.
  echo "usage: nc [-N] -U socket   (Shelbi's nc for Windows)"
  echo "  -N  shutdown the network socket after EOF on stdin (always on)"
  echo "  -U  use a UNIX-domain socket"
  exit 0
fi

if [ -n "$SOCK" ] && [ -z "$OTHER" ]; then
  exec "${SHELBI_BIN:-shelbi}" __hub-send "$SOCK"
fi

if real=$(shelbi_nc_real); then
  exec "$real" "$@"
fi
echo "nc: only 'nc -U <socket>' is provided by Shelbi on Windows" >&2
exit 1
