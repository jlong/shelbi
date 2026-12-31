#!/usr/bin/env bash
# Build shelbi and install it.
#
# Default install location: $HOME/bin/shelbi
# Override with: SHELBI_INSTALL_PATH=/somewhere/else ./scripts/install.sh
#
# On a Mac this also builds `shelbi-sim`, which runs simulators, and installs it
# in the same folder, where `shelbi` looks for it. Simulators need a Mac, so
# other systems get `shelbi` alone.
#
# Why the codesign dance on macOS:
#   `cargo build` produces a binary with an ad-hoc embedded code signature.
#   `cp` modifies the file enough to invalidate it, and on subsequent exec
#   the kernel SIGKILLs the process ("Killed: 9") with no useful error.
#   Re-signing ad-hoc after the copy restores it. Linux/Windows unaffected.
#
# Windows (run from Git Bash): installs %USERPROFILE%\bin\shelbi.exe and adds
# %USERPROFILE%\bin to your user PATH, so PowerShell, cmd and new terminals
# find `shelbi` (open a new terminal after the first install). A running copy
# of the old shelbi.exe can't be overwritten there, so it is moved aside and
# removed on a later run once nothing has it open.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"

case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*) windows=1 ;;
  *) windows=0 ;;
esac
mac=0
[[ "$(uname -s)" != "Darwin" ]] || mac=1

INSTALL_PATH="${SHELBI_INSTALL_PATH:-$HOME/bin/shelbi}"
if [[ $windows -eq 1 ]]; then
  # Native Windows paths (C:\Users\me\bin) as well as Git Bash ones.
  INSTALL_PATH="$(cygpath -u "$INSTALL_PATH")"
  # Windows runs a program by its extension.
  [[ "$INSTALL_PATH" == *.exe ]] || INSTALL_PATH="$INSTALL_PATH.exe"
fi

# Parse flags. --no-daemon leaves the daemon untouched; by default we restart
# an already-running daemon onto the freshly built binary (useful in CI,
# containers, or anywhere the user wants to drive the daemon manually).
install_daemon=1
for arg in "$@"; do
  case "$arg" in
    --no-daemon) install_daemon=0 ;;
    -h|--help)
      cat <<'USAGE'
Usage: scripts/install.sh [--no-daemon]

Builds shelbi in release mode and installs it to $SHELBI_INSTALL_PATH
(default: $HOME/bin/shelbi). On a Mac it installs shelbi-sim, which runs
simulators, in the same folder. On Windows (Git Bash) it installs shelbi.exe
there and adds its folder to your user PATH.

The hub daemon is started on demand (the first time you open a project) and
exits when no project is open, so there is no service to register. If a daemon
is already running when you upgrade, it keeps serving the OLD binary until it
restarts, so this script restarts it onto the new binary.

Options:
  --no-daemon   Leave the daemon completely untouched. An already-running
                daemon keeps serving the previous binary until it next
                restarts (or you run `shelbi daemon restart`).
  -h, --help    Show this message.
USAGE
      exit 0
      ;;
    *)
      echo "error: unknown argument: $arg" >&2
      echo "       run \`$0 --help\` for usage." >&2
      exit 1
      ;;
  esac
done

cd "$REPO_ROOT"

# ----------------------------------------------------------------------------
# Prompt for the shelbi root directory (the global state dir that holds
# projects, agents, logs, state.json). The path is baked into the binary as
# the default; at runtime it can still be overridden with $SHELBI_ROOT or
# `shelbi --root <path>`.
#
# Non-interactive runs (no TTY on stdin, or SHELBI_DEFAULT_ROOT already
# exported) skip the prompt and use the caller's value (or the default).

default_root="$HOME/.shelbi"
shelbi_root="${SHELBI_DEFAULT_ROOT:-}"

if [[ -z "$shelbi_root" ]]; then
  echo "==> shelbi root directory"
  echo
  echo "  Where should shelbi store global state (projects, agents, logs, state.json)?"
  echo "  This path is baked into the binary as the default; you can override at"
  echo "  runtime with \$SHELBI_ROOT or \`shelbi --root <path>\`."
  echo
  if [[ -t 0 ]]; then
    read -r -p "  Shelbi root? [$default_root]: " entered || entered=""
    shelbi_root="${entered:-$default_root}"
  else
    echo "  (non-interactive: using $default_root)"
    shelbi_root="$default_root"
  fi
fi

# Expand a leading ~ against $HOME (the prompt accepts `~/foo`).
case "$shelbi_root" in
  "~")        shelbi_root="$HOME" ;;
  "~/"*)      shelbi_root="$HOME/${shelbi_root#~/}" ;;
esac
# On Windows, accept C:\... as well, and check it in Git Bash's /c/... form.
if [[ $windows -eq 1 ]]; then
  shelbi_root="$(cygpath -u "$shelbi_root")"
fi

# Validate: absolute path with a writable parent. We don't require the path
# itself to exist — shelbi creates it on first use via `ensure_root_subdirs`.
if [[ "$shelbi_root" != /* ]]; then
  echo "error: shelbi root must be an absolute path (got: $shelbi_root)" >&2
  exit 1
fi
parent_dir="$(dirname "$shelbi_root")"
if [[ ! -d "$parent_dir" ]]; then
  echo "error: parent directory $parent_dir does not exist" >&2
  exit 1
fi
if [[ ! -w "$parent_dir" ]]; then
  echo "error: parent directory $parent_dir is not writable" >&2
  exit 1
fi

if [[ $windows -eq 1 ]]; then
  # The binary is a Windows program: bake C:/Users/me/.shelbi, not /c/...
  shelbi_root="$(cygpath -m "$shelbi_root")"
fi
echo "==> baking shelbi root: $shelbi_root"
export SHELBI_DEFAULT_ROOT="$shelbi_root"

# The build scripts that generate the bundled-software list run
# `cargo metadata`, which needs every locked package (dev-dependencies too)
# in the cargo cache; a build alone fetches only what it compiles.
echo "==> fetching dependencies"
cargo fetch --locked

echo "==> building release"
cargo build --release

if [[ $mac -eq 1 ]]; then
  # A Cargo workspace of its own, with its own toolchain (sim/rust-toolchain.toml).
  # Built before anything is installed, so the two are always one version.
  echo "==> building shelbi-sim"
  (cd sim && cargo fetch --locked && cargo build --release --locked --bin shelbi-sim)
fi

echo "==> installing to $INSTALL_PATH"
mkdir -p "$(dirname "$INSTALL_PATH")"
if [[ $windows -eq 1 ]]; then
  # Windows won't overwrite an .exe that is running (the hub daemon, a
  # session), but it will rename one. Move the old binary aside; the copies
  # left by earlier runs go once nothing has them open.
  rm -f "$INSTALL_PATH".old-* 2>/dev/null || true
  if [[ -e "$INSTALL_PATH" ]]; then
    mv "$INSTALL_PATH" "$INSTALL_PATH.old-$$"
    rm -f "$INSTALL_PATH.old-$$" 2>/dev/null || true
  fi
  cp target/release/shelbi.exe "$INSTALL_PATH"
else
  cp target/release/shelbi "$INSTALL_PATH"
fi

if [[ $mac -eq 1 ]]; then
  # Signed under another name, then renamed into place: a simulator that is
  # running keeps the file it was started from. Writing over that file instead
  # would make macOS kill it.
  SIM_PATH="$(dirname "$INSTALL_PATH")/shelbi-sim"
  echo "==> installing to $SIM_PATH"
  rm -f "$SIM_PATH".new-*
  cp sim/target/release/shelbi-sim "$SIM_PATH.new-$$"
  codesign --force --sign - "$SIM_PATH.new-$$"
  mv -f "$SIM_PATH.new-$$" "$SIM_PATH"
fi

INSTALL_PREFIX="$(dirname "$(dirname "$INSTALL_PATH")")"
PLUGIN_PARENT="$INSTALL_PREFIX/share/shelbi/plugins"
mkdir -p "$PLUGIN_PARENT"
STAGED_ASSET_ROOT=""
cleanup_staged_asset() {
  if [[ -n "$STAGED_ASSET_ROOT" ]]; then
    rm -rf "$STAGED_ASSET_ROOT"
  fi
}
trap cleanup_staged_asset EXIT
for plugin in update-shelbi-configuration shelbi-awareness shelbi-docs; do
  ASSET_ROOT="$PLUGIN_PARENT/$plugin"
  echo "==> installing system plugin to $ASSET_ROOT"
  STAGED_ASSET_ROOT="$(mktemp -d "$PLUGIN_PARENT/.$plugin.XXXXXX")"
  cp -R "plugins/$plugin/." "$STAGED_ASSET_ROOT"

  # Replace the complete bundle so files removed by an upgrade cannot remain in
  # the active plugin. If this is interrupted between removal and rename, the
  # binary's embedded fallback keeps Shelbi usable until the install is retried.
  rm -rf "$ASSET_ROOT"
  mv "$STAGED_ASSET_ROOT" "$ASSET_ROOT"
  STAGED_ASSET_ROOT=""
done
trap - EXIT
# The docs plugin's name before Documentation was called that: retired, so an
# upgraded install carries `shelbi-docs` alone.
rm -rf "$PLUGIN_PARENT/shelbi-wiki"

if [[ $mac -eq 1 ]]; then
  echo "==> re-signing (macOS)"
  codesign --remove-signature "$INSTALL_PATH" 2>/dev/null || true
  codesign --sign - "$INSTALL_PATH"
fi

echo "==> $("$INSTALL_PATH" --version)"
[[ $mac -eq 0 ]] || echo "==> $("$SIM_PATH" --version)"

# ----------------------------------------------------------------------------
# Windows: put the install folder on the user PATH (HKCU\Environment), where
# PowerShell, cmd, Explorer and the desktop app's launch look. Git Bash puts
# ~/bin on its own PATH, but nothing else sees that. The value is read and
# written unexpanded, so entries like %USERPROFILE%\... keep working.
if [[ $windows -eq 1 ]]; then
  bin_dir="$(cygpath -w "$(dirname "$INSTALL_PATH")")"
  # shellcheck disable=SC2016 # PowerShell's $-variables, not bash's.
  path_script='
    $dir = $env:SHELBI_BIN_DIR
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey("Environment")
    $raw = [string]$key.GetValue("Path", "", "DoNotExpandEnvironmentNames")
    $parts = @($raw -split ";" | Where-Object { $_ -ne "" })
    $norm = { param($p) [Environment]::ExpandEnvironmentVariables($p).TrimEnd("\").ToLowerInvariant() }
    if ($parts | Where-Object { (& $norm $_) -eq (& $norm $dir) }) { "present"; exit 0 }
    $key.SetValue("Path", (($parts + $dir) -join ";"), "ExpandString")
    # Setting any user variable broadcasts WM_SETTINGCHANGE, so Explorer and
    # terminals opened from now on see the new PATH.
    [Environment]::SetEnvironmentVariable("SHELBI_PATH_REFRESH", "1", "User")
    [Environment]::SetEnvironmentVariable("SHELBI_PATH_REFRESH", $null, "User")
    "added"
  '
  if path_state="$(SHELBI_BIN_DIR="$bin_dir" powershell.exe -NoProfile -NonInteractive \
      -ExecutionPolicy Bypass -Command "$path_script" | tr -d '\r')"; then
    if [[ "$path_state" == added ]]; then
      echo "==> added $bin_dir to your user PATH; open a new terminal to use \`shelbi\`"
    else
      echo "==> $bin_dir is already on your user PATH"
    fi
  else
    echo "warning: couldn't add $bin_dir to your user PATH; add it yourself" >&2
    echo "         (Settings > System > About > Advanced system settings >" >&2
    echo "         Environment Variables) so Windows finds \`shelbi\`." >&2
  fi
fi

# ----------------------------------------------------------------------------
# The hub daemon is started on demand and has no installed service. The only
# thing an upgrade needs to do is restart an already-running daemon onto the
# freshly built binary — otherwise it keeps serving the OLD binary we just
# replaced (the "stale binary hides merged fixes" failure mode) until it next
# restarts. A daemon that isn't running is left down; it starts on demand the
# next time a project is opened. `--no-daemon` skips even the restart.
#
# `daemon status` always exits 0, so we key off its printed marker:
# `shelbi daemon: running`. A not-running daemon matches neither and is left be.
daemon_status="$("$INSTALL_PATH" daemon status 2>/dev/null || true)"
if [[ "$daemon_status" =~ shelbi\ daemon:\ running ]]; then
  if [[ $install_daemon -eq 1 ]]; then
    echo
    echo "==> restarting the running daemon onto the new binary"
    # `daemon restart` stops the running daemon and starts a fresh one on this
    # binary directly (no supervisor), also retiring any leftover launchd/
    # systemd unit from a previous install so it can't respawn the old binary.
    "$INSTALL_PATH" daemon restart
  else
    echo
    echo "note: a hub daemon is running on the previous binary; it will keep"
    echo "      serving it until it restarts. Run \`shelbi daemon restart\` to"
    echo "      put it on the new binary (--no-daemon: not touching it)."
  fi
else
  echo
  echo "==> hub daemon is on-demand; it starts the next time you open a project"
fi
