#!/usr/bin/env bash
# Build the Shelbi desktop app from this checkout and install it for the
# current user. The app is a client of the `shelbi` CLI; install that with
# scripts/install.sh.
#
#   scripts/install/desktop.sh [-h|--help]
#
# macOS: builds Shelbi.app with desktop/scripts/bundle.sh (signed and
#   notarized only when its credentials are present; otherwise ad-hoc signed,
#   which runs on this Mac) and installs it to ~/Applications/Shelbi.app.
#
# Linux: builds desktop/ with `cargo build --release --locked` and installs
#   ~/.local/bin/shelbi-desktop
#   ${XDG_DATA_HOME:-~/.local/share}/icons/hicolor/<n>x<n>/apps/dev.shelbi.Desktop.png
#   ${XDG_DATA_HOME:-~/.local/share}/applications/dev.shelbi.Desktop.desktop
# The launcher entry runs the binary by its absolute path, since ~/.local/bin
# is often not on the launcher's PATH. Then it refreshes the desktop and icon
# caches when update-desktop-database / gtk-update-icon-cache are present, so
# Shelbi shows up in the app launcher (Walker, the Omarchy menu).
#
# Re-running it rebuilds and overwrites the previous install.

set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
desktop="$repo/desktop"

while [[ $# -gt 0 ]]; do
  case "$1" in
    -h|--help) sed -n '2,21p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *)
      echo "error: unknown argument: $1" >&2
      echo "       run \`$0 --help\` for usage." >&2
      exit 2
      ;;
  esac
done

warn() { printf 'warning: %s\n' "$*" >&2; }
fail() { printf 'error: %s\n' "$*" >&2; exit 1; }

os="$(uname -s)"
case "$os" in
  Darwin|Linux) ;;
  *) fail "scripts/install/desktop.sh supports macOS and Linux, not $os" ;;
esac

if ! command -v shelbi >/dev/null 2>&1; then
  warn "\`shelbi\` is not on your PATH. The desktop app needs the CLI;"
  warn "install it with scripts/install.sh. Installing the app anyway."
fi

install_macos() {
  local out="$desktop/target/bundle"
  local apps="$HOME/Applications"
  local dest="$apps/Shelbi.app"
  local stage

  echo "==> building Shelbi.app"
  "$desktop/scripts/bundle.sh" --out "$out"
  [[ -d "$out/Shelbi.app" ]] || fail "bundle.sh produced no $out/Shelbi.app"

  echo "==> installing Shelbi.app to $dest"
  mkdir -p "$apps"
  # Stage beside the destination and swap it in, so a re-run replaces the
  # whole bundle (no stale files) and an interrupted copy never leaves a
  # half-written app. ditto keeps the code signature intact.
  stage="$(mktemp -d "$apps/.Shelbi.app.XXXXXX")"
  trap 'rm -rf "$stage"' EXIT
  ditto "$out/Shelbi.app" "$stage/Shelbi.app"
  rm -rf "$dest"
  mv "$stage/Shelbi.app" "$dest"
  rm -rf "$stage"
  trap - EXIT

  echo "==> installed; open it from Launchpad, Spotlight, or ~/Applications"
}

# A Desktop Entry Exec= argument holding a reserved character is
# double-quoted, with " ` $ \ backslash-escaped inside the quotes; then every
# backslash is doubled again because the value is itself a string, and a
# literal % is written %%.
desktop_exec_arg() {
  local path="$1"
  if [[ "$path" =~ ^[A-Za-z0-9/._+,:@=-]+$ ]]; then
    printf '%s' "$path"
  else
    path="$(printf '%s' "$path" | sed -e 's/[\\"`$]/\\&/g' -e 's/\\/\\\\/g' -e 's/%/%%/g')"
    printf '"%s"' "$path"
  fi
}

install_linux() {
  local linux="$desktop/packaging/linux"
  local data_home="${XDG_DATA_HOME:-$HOME/.local/share}"
  local bin="$HOME/.local/bin/shelbi-desktop"
  local apps_dir="$data_home/applications"
  local icon_dir="$data_home/icons/hicolor"
  local entry="$apps_dir/dev.shelbi.Desktop.desktop"
  local size icon

  echo "==> building desktop app"
  (cd "$desktop" && cargo build --release --locked) ||
    fail "the desktop build failed (missing system libraries? see desktop/README.md)"

  echo "==> installing shelbi-desktop to $bin"
  # install(1) replaces the file rather than writing into it, so a running
  # copy of the old binary doesn't block the upgrade.
  install -Dm755 "$desktop/target/release/shelbi-desktop" "$bin"

  # The same pre-rendered icons desktop/scripts/linux-archive.sh ships.
  echo "==> installing icons to $icon_dir"
  for size in 16 24 32 48 64 128 256 512; do
    icon="${size}x${size}/apps/dev.shelbi.Desktop.png"
    install -Dm644 "$linux/icons/hicolor/$icon" "$icon_dir/$icon"
  done

  echo "==> installing launcher entry to $entry"
  mkdir -p "$apps_dir"
  # ENVIRON, not awk -v: -v would interpret the value's backslashes.
  SHELBI_DESKTOP_EXEC="$(desktop_exec_arg "$bin")" awk '
    /^Exec=/ { print "Exec=" ENVIRON["SHELBI_DESKTOP_EXEC"]; next }
    { print }
  ' "$linux/dev.shelbi.Desktop.desktop" > "$entry.tmp"
  chmod 644 "$entry.tmp"
  mv "$entry.tmp" "$entry"

  if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$entry" || warn "desktop-file-validate flagged $entry"
  fi
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$apps_dir" >/dev/null 2>&1 ||
      warn "update-desktop-database failed; the launcher may need a restart to list Shelbi"
  fi
  if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "$icon_dir" >/dev/null 2>&1 ||
      warn "gtk-update-icon-cache failed; the icon may not show until the cache refreshes"
  fi

  echo "==> installed; Shelbi is in your app launcher"
}

case "$os" in
  Darwin) install_macos ;;
  Linux) install_linux ;;
esac
