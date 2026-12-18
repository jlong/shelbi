#!/usr/bin/env bash
# Check that a built shelbi-desktop.exe is a GUI program (PE subsystem 2).
# As a console program (3), Windows opens a console window beside the app and
# closes the app with it.
#
#   desktop/scripts/check-windows-subsystem.sh desktop/target/release/shelbi-desktop.exe
#
# Used by scripts/install/desktop.sh and desktop-windows-ci.yml.
set -euo pipefail

exe="${1:?usage: check-windows-subsystem.sh <exe>}"

# The little-endian number of $2 bytes at offset $1.
read_number() {
  local value=0 shift=0 byte
  for byte in $(od -An -v -tu1 -j "$1" -N "$2" "$exe"); do
    value=$((value + (byte << shift)))
    shift=$((shift + 8))
  done
  echo "$value"
}

# The DOS header names the PE header's offset at 0x3c: "PE\0\0", then a
# 20-byte file header, then the optional header, whose Subsystem field is at
# 68 in both its 32- and 64-bit forms.
pe="$(read_number 60 4)"
if [[ "$(read_number "$pe" 4)" != 17744 ]]; then
  echo "error: $exe is not a Windows program" >&2
  exit 1
fi
subsystem="$(read_number $((pe + 24 + 68)) 2)"
if [[ "$subsystem" != 2 ]]; then
  echo "error: $exe has PE subsystem $subsystem, not 2 (GUI): it would open a console window" >&2
  exit 1
fi
echo "$exe: GUI subsystem"
