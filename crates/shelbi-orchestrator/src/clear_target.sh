# Move a cargo build folder out of the way, unless somebody is using it.
#
# $1 this script, $2 the folder, $3 where it goes, $4 the step, $5... lock files
#
# Prints one line saying what happened and exits 0:
#   moved | locked <lock file> | running <program> | changed | unlockable | failed <why>
me=$1 dir=$2 away=$3 step=$4
shift 4

# A program started from the folder, or a cargo tool working on it. `cargo test`
# lets go of its locks while the tests run, and rustdoc's doc tests run from
# elsewhere, so the locks alone don't show either.
running() {
  real=$(cd -P "$dir" && pwd -P) || return 1
  if [ -d /proc/self ]; then
    ls -l /proc/[0-9]*/exe 2>/dev/null | sed 's/.* -> //'
  else
    PATH=$PATH:/usr/sbin lsof -nPw -d txt -Fn 2>/dev/null | sed -n 's/^n//p'
  fi | REAL=$real awk 'index($0, ENVIRON["REAL"] "/") == 1 && !n++'
  ps -A -ww -o args= 2>/dev/null | DIR=$dir REAL=$real awk '
    { d = ENVIRON["DIR"]; r = ENVIRON["REAL"] }
    index($0, d "/") == 1 || index($0, r "/") == 1 ||
      ($1 ~ /(^|\/)(cargo|rustc|rustdoc)$/ && (index($0, d) || index($0, r))) { if (!n++) print }'
}

# Run a command on the lock files, which sit in each profile folder. The folders
# inside those are big and hold none.
each_lock() {
  find "$dir" -maxdepth 4 \( -name deps -o -name build -o -name incremental -o -name .fingerprint \) -prune \
    -o -type f -name '.cargo*lock' "$@"
}

move() {
  mkdir -p "${away%/*}" && why=$(mv "$dir" "$away" 2>&1) && echo moved || echo "failed $why"
}

case $step in
start)
  unset LOCKS
  used=$(running | head -n 1)
  if [ -n "$used" ]; then echo "running $used"; exit 0; fi
  case $(uname -s) in
  # Windows won't rename a folder while a file in it is open.
  MINGW* | MSYS* | CYGWIN*) move; exit 0 ;;
  esac
  found=$(each_lock -print 2>&1) || { echo "failed looking for cargo's locks: $found" | head -n 1; exit 0; }
  # No lock files: cargo never built here.
  if [ -z "$found" ]; then move; exit 0; fi
  # GNU find refuses a second pair of braces, and this script's text is one of
  # the arguments, so it can't hold the pair itself.
  said=$(each_lock -exec sh -c "$me" sh "$me" "$dir" "$away" locks "{""}" +)
  # Saying nothing means the locks were never tried.
  echo "${said:-failed to take the locks}"
  ;;
locks)
  LOCKS=${LOCKS:-$#}
  export LOCKS
  if [ $# -gt 0 ]; then
    lock=$1
    shift
    # Each lock is held by a process that runs the rest of this script.
    if command -v flock >/dev/null 2>&1; then
      flock -n "$lock" sh -c "$me" sh "$me" "$dir" "$away" locks "$@" || echo "locked $lock"
    elif command -v perl >/dev/null 2>&1; then
      perl -e '$^F = 255; open(F, "<", shift) && flock(F, 6) or exit 1; exec @ARGV' \
        "$lock" sh -c "$me" sh "$me" "$dir" "$away" locks "$@" || echo "locked $lock"
    else
      echo unlockable
    fi
    exit 0
  fi
  # Every lock is held. Look again: a build may have ended and started its
  # tests, or started in a new profile folder, since the first look.
  used=$(running | head -n 1)
  if [ -n "$used" ]; then echo "running $used"; exit 0; fi
  if [ "$(each_lock -print | wc -l)" -ne "$LOCKS" ]; then echo changed; exit 0; fi
  move
  ;;
esac
exit 0
