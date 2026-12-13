#!/usr/bin/env bash
# Build the Shelbi desktop app from this checkout and install it for the
# current user. The app is a client of the `shelbi` CLI; install that with
# scripts/install.sh.
#
#   scripts/install/desktop.sh [--notary-profile NAME | --no-notarize] [-h|--help]
#
# macOS: builds Shelbi.app with desktop/scripts/bundle.sh and installs it to
#   ~/Applications/Shelbi.app. bundle.sh signs it with Developer ID when that
#   identity is in the keychain (otherwise ad-hoc, which runs on this Mac
#   only), then notarizes and staples it when it has notary credentials.
#   This script picks them, first match wins:
#     --notary-profile NAME   a `notarytool store-credentials` keychain profile
#     NOTARY_PROFILE=NAME     the same, from the environment
#     NOTARY_KEY_ID, NOTARY_ISSUER_ID and NOTARY_KEY_PATH or NOTARY_KEY_P8
#                             an App Store Connect API key, passed through
#     the shelbi-notary profile, only when it exists in the keychain
#   A profile named by the flag or NOTARY_PROFILE must exist, or the install
#   fails; without any of them the app is installed signed but not notarized.
#   Notarizing uploads the app to Apple and can take a few minutes.
#     --no-notarize           skip notarization even when credentials exist
#   Both flags are macOS only; Linux ignores them.
#
# Linux: builds desktop/ with `cargo build --release --locked` and installs
#   ~/.local/bin/shelbi-desktop
#   ${XDG_DATA_HOME:-~/.local/share}/icons/hicolor/<n>x<n>/apps/dev.shelbi.Desktop.png
#   ${XDG_DATA_HOME:-~/.local/share}/applications/dev.shelbi.Desktop.desktop
# The launcher entry runs the binary by its absolute path, since ~/.local/bin
# is often not on the launcher's PATH. Then it refreshes the desktop and icon
# caches when update-desktop-database / gtk-update-icon-cache are present, so
# Shelbi shows up in the app launcher (Walker, the Omarchy menu).
# On Omarchy only (a ~/.config/hypr/hyprland.lua, and /usr/share/omarchy or
# `omarchy` on PATH), it then appends a Hyprland window rule tagging Shelbi a
# terminal, so Super+C / Super+V send it Ctrl+Shift+C / Ctrl+Shift+V, the keys
# Shelbi copies and pastes with on Linux. It backs the file up first, skips it
# when the file already names dev.shelbi.Desktop, and runs `hyprctl reload`
# when Hyprland is running. Other Linux systems' config is left alone.
#
# Re-running it rebuilds and overwrites the previous install.

set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
desktop="$repo/desktop"
notary_flag=""
no_notarize=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    -h|--help) sed -n '2,39p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0 ;;
    --notary-profile)
      [[ $# -ge 2 && -n "$2" ]] || { echo "error: --notary-profile needs a profile name" >&2; exit 2; }
      notary_flag="$2"; shift 2 ;;
    --notary-profile=*)
      notary_flag="${1#*=}"
      [[ -n "$notary_flag" ]] || { echo "error: --notary-profile needs a profile name" >&2; exit 2; }
      shift ;;
    --no-notarize) no_notarize=1; shift ;;
    *)
      echo "error: unknown argument: $1" >&2
      echo "       run \`$0 --help\` for usage." >&2
      exit 2
      ;;
  esac
done

if [[ -n "$notary_flag" && "$no_notarize" == 1 ]]; then
  echo "error: --notary-profile and --no-notarize contradict each other" >&2
  exit 2
fi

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

# The keychain profile notarytool stores by default (`xcrun notarytool
# store-credentials shelbi-notary`); only the maintainer's Mac has it.
default_notary_profile="shelbi-notary"

# Whether a notarytool keychain profile exists. Prints one of
#   present             the profile exists and authenticates
#   missing             no such profile
#   unavailable REASON  notarytool or the keychain can't be used here (no
#                       Xcode tools, a locked keychain)
#   broken REASON       the profile exists, but Apple refused it or couldn't
#                       be reached (offline, revoked key)
# notarytool keeps profiles in the data protection keychain, out of `security
# find-generic-password`'s sight, so ask notarytool itself. `history` uploads
# nothing: a missing profile fails locally, before any request; a present one
# makes one small authenticated read of the past submissions.
notary_profile_state() {
  local profile="$1" err
  if ! err="$(xcrun --find notarytool 2>&1 >/dev/null </dev/null)"; then
    echo "unavailable $(printf '%s' "$err" | head -1)"
    return 0
  fi
  if err="$(xcrun notarytool history --keychain-profile "$profile" \
      ${KEYCHAIN:+--keychain "$KEYCHAIN"} --output-format json 2>&1 >/dev/null </dev/null)"; then
    echo "present"
  elif [[ "$err" == *"No Keychain password item found"* ]]; then
    echo "missing"
  elif [[ "$err" == xcrun:* || "$err" == *[Kk]eychain* ]]; then
    # xcrun itself failed (license not accepted), or the keychain couldn't be
    # read (locked, or an SSH session): whether the profile exists is unknown.
    echo "unavailable $(printf '%s' "$err" | grep -m1 . || true)"
  else
    echo "broken $(printf '%s' "$err" | grep -m1 . || true)"
  fi
}

# bundle.sh signs with Developer ID only when this identity is in the keychain,
# and Apple only notarizes such an app. Mirrors bundle.sh's has_identity.
has_sign_identity() {
  local identity="${SIGN_IDENTITY:-Developer ID Application: 32pixels, LLC (6L5M94R7K7)}"
  security find-identity -v -p codesigning ${KEYCHAIN:+"$KEYCHAIN"} 2>/dev/null |
    grep -qF "\"$identity\""
}

# Settles the notary credentials bundle.sh sees (see the header for the
# order) and prints what it will do: exports NOTARY_PROFILE when a profile
# is chosen; --no-notarize unsets every notary variable.
choose_notary() {
  local profile="" explicit=0 state
  local api_key=0
  if [[ -n "${NOTARY_KEY_ID:-}" && -n "${NOTARY_ISSUER_ID:-}" &&
        (-n "${NOTARY_KEY_PATH:-}" || -n "${NOTARY_KEY_P8:-}") ]]; then
    api_key=1
  fi

  if [[ "$no_notarize" == 1 ]]; then
    unset NOTARY_PROFILE NOTARY_KEY_ID NOTARY_ISSUER_ID NOTARY_KEY_PATH NOTARY_KEY_P8
    echo "==> not notarizing (--no-notarize)"
    return 0
  fi

  if [[ -n "$notary_flag" ]]; then
    profile="$notary_flag"; explicit=1
  elif [[ -n "${NOTARY_PROFILE:-}" ]]; then
    profile="$NOTARY_PROFILE"; explicit=1
  elif [[ "$api_key" == 1 ]]; then
    if has_sign_identity; then
      echo "==> notarizing (App Store Connect API key $NOTARY_KEY_ID); this uploads to Apple and can take a few minutes"
    fi
    return 0
  elif has_sign_identity; then
    profile="$default_notary_profile"
  else
    # Unsigned, so nothing to notarize: don't even look for the profile.
    return 0
  fi

  state="$(notary_profile_state "$profile")"
  case "$state" in
    present) ;;
    missing|unavailable*)
      if [[ "$explicit" == 1 ]]; then
        if [[ "$state" == missing ]]; then
          fail "notary profile '$profile' isn't in the keychain. Create it with \`xcrun notarytool store-credentials $profile\`, or pass --no-notarize."
        fi
        fail "can't use notary profile '$profile': notarytool isn't usable here (${state#unavailable }). Pass --no-notarize to install without notarizing."
      fi
      return 0
      ;;
    *)
      # Present but failing: bundle.sh's submit would fail the same way, after
      # the whole build. Say so now instead of installing un-notarized.
      fail "notary profile '$profile' is in the keychain but notarytool can't use it: ${state#broken }. Fix it (\`xcrun notarytool store-credentials $profile\`), or pass --no-notarize."
      ;;
  esac

  # A flag beats the API key vars too: bundle.sh prefers NOTARY_PROFILE.
  export NOTARY_PROFILE="$profile"
  if has_sign_identity; then
    echo "==> notarizing (profile $profile); this uploads to Apple and can take a few minutes"
  else
    warn "notary profile '$profile' is set, but no Developer ID identity is in the keychain, so the app can't be notarized"
  fi
}

install_macos() {
  local out="$desktop/target/bundle"
  local apps="$HOME/Applications"
  local dest="$apps/Shelbi.app"
  local stage notarized

  choose_notary

  echo "==> building Shelbi.app"
  "$desktop/scripts/bundle.sh" --out "$out"
  [[ -d "$out/Shelbi.app" ]] || fail "bundle.sh produced no $out/Shelbi.app"
  notarized="$(sed -n 's/^notarized=//p' "$out/bundle-result.env" 2>/dev/null || true)"

  echo "==> installing Shelbi.app to $dest"
  mkdir -p "$apps"
  # Stage beside the destination and swap it in, so a re-run replaces the
  # whole bundle (no stale files) and an interrupted copy never leaves a
  # half-written app. ditto keeps the code signature and the stapled
  # notarization ticket intact.
  stage="$(mktemp -d "$apps/.Shelbi.app.XXXXXX")"
  trap 'rm -rf "$stage"' EXIT
  ditto "$out/Shelbi.app" "$stage/Shelbi.app"
  rm -rf "$dest"
  mv "$stage/Shelbi.app" "$dest"
  rm -rf "$stage"
  trap - EXIT

  if [[ "$notarized" == true ]]; then
    xcrun stapler validate "$dest" >/dev/null ||
      fail "the installed $dest lost its stapled notarization ticket"
    echo "==> installed (signed, notarized and stapled); open it from Launchpad, Spotlight, or ~/Applications"
  else
    echo "==> installed; open it from Launchpad, Spotlight, or ~/Applications"
  fi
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

  omarchy_terminal_tag

  echo "==> installed; Shelbi is in your app launcher"
}

# Omarchy's universal Super+C / Super+V send Ctrl+Shift+C / Ctrl+Shift+V to a
# window tagged `terminal` and plain Ctrl+C / Ctrl+V to everything else.
# Shelbi copies and pastes with Ctrl+Shift on Linux (terminal panes and text
# fields alike), so on Omarchy add a Hyprland window rule tagging it a
# terminal. Only the user's own hyprland.lua is touched, never
# /usr/share/omarchy, and nothing at all on another Linux system.
omarchy_terminal_tag() {
  local conf="${XDG_CONFIG_HOME:-$HOME/.config}/hypr/hyprland.lua"
  local backup errors

  [[ -f "$conf" ]] || return 0
  [[ -d /usr/share/omarchy ]] || command -v omarchy >/dev/null 2>&1 || return 0

  # Already there, added by an earlier run or by hand (the rule spells the
  # class as a Lua pattern, dev\\.shelbi\\.Desktop).
  if grep -Eq 'dev[\\.]+shelbi[\\.]+Desktop' "$conf"; then
    return 0
  fi

  backup="$conf.shelbi-backup-$(date +%Y%m%d%H%M%S)"
  cp -p "$conf" "$backup" || fail "couldn't back up $conf to $backup"
  {
    # Start on a fresh line even if the file doesn't end with one.
    [[ -n "$(tail -c1 "$conf")" ]] && echo
    echo
    echo '-- Added by Shelbi: Super+C / Super+V send Ctrl+Shift+C / Ctrl+Shift+V to Shelbi.'
    printf '%s\n' 'o.window("dev\\.shelbi\\.Desktop", { tag = "+terminal" })'
  } >> "$conf"
  echo "==> tagged Shelbi a terminal in $conf, so Omarchy's Super+C / Super+V copy and paste in it (backup: $backup)"

  if command -v hyprctl >/dev/null 2>&1 && [[ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ]]; then
    hyprctl reload >/dev/null 2>&1 || warn "hyprctl reload failed; the rule applies on Hyprland's next start"
    errors="$(hyprctl configerrors 2>/dev/null || true)"
    if [[ -n "${errors//[[:space:]]/}" ]]; then
      warn "Hyprland reports config errors after the reload:"
      printf '%s\n' "$errors" >&2
    fi
  fi
}

case "$os" in
  Darwin) install_macos ;;
  Linux) install_linux ;;
esac
