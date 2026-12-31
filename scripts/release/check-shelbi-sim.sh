#!/usr/bin/env bash
# Check that a release carries `shelbi-sim`, which runs simulators, where it
# should: beside `shelbi` in both macOS archives, and in no Linux package.
#
# Usage (against GoReleaser's output):
#   scripts/release/check-shelbi-sim.sh <dist-dir> <version>
#
# On a Mac it also checks each program's processor and signature, and starts the
# ones built for this Mac: both have to report the release's version. The
# Homebrew formula and the desktop app install these two files as they are.

set -euo pipefail

if [[ "$#" != 2 ]]; then
  echo "usage: $0 <dist-dir> <version>" >&2
  exit 2
fi
dist="$1"
version="$2"

fail() {
  echo "::error::$*" >&2
  exit 1
}

scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT

for arch in arm64 x86_64; do
  archive="shelbi_Darwin_$arch.tar.gz"
  [[ -f "$dist/$archive" ]] || fail "$dist has no $archive"
  mkdir "$scratch/$arch"
  tar -xzf "$dist/$archive" -C "$scratch/$arch"
  for program in shelbi shelbi-sim; do
    file="$scratch/$arch/$program"
    [[ -f "$file" && -x "$file" ]] || fail "$archive has no $program to run"
    [[ "$(uname -s)" == Darwin ]] || continue
    found="$(lipo -archs "$file")" || fail "$program in $archive is not a macOS program"
    [[ "$found" == "$arch" ]] || fail "$program in $archive is built for $found"
    # Apple silicon starts nothing unsigned. Intel Macs do, and the linker
    # signs nothing for them.
    if [[ "$arch" == arm64 ]]; then
      codesign --verify --strict "$file" || fail "$program in $archive has no valid signature"
    fi
    [[ "$(uname -m)" == "$arch" ]] || continue
    reported="$("$file" --version)" || fail "$program in $archive did not start"
    echo "$reported"
    [[ "$reported" == "$program $version" ]] ||
      fail "$program in $archive says '$reported', expected '$program $version'"
    if [[ "$program" == shelbi-sim ]]; then
      "$file" licenses > "$scratch/licenses"
      for owner in "Copyright (c) Meta Platforms" "The Android Open Source Project"; do
        grep -Fq "$owner" "$scratch/licenses" ||
          fail "$program in $archive doesn't carry the licenses of what it is built from ($owner)"
      done
    fi
  done
done

linux=0
while IFS= read -r package; do
  linux=$((linux + 1))
  case "$package" in
    *.deb)
      data="$(ar t "$package" | tr -d '\r' | sed -n '/^data\.tar\./{p;q;}')"
      ar p "$package" "$data" | tar -tf - > "$scratch/listing"
      ;;
    *) tar -tzf "$package" > "$scratch/listing" ;;
  esac
  ! grep -Eq '(^|/)shelbi-sim$' "$scratch/listing" ||
    fail "$(basename "$package") carries shelbi-sim, which runs only on a Mac"
done < <(find "$dist" -maxdepth 1 -type f \( -name 'shelbi_Linux_*.tar.gz' -o -name 'shelbi_*.deb' \) | sort)

echo "shelbi-sim is in both macOS archives and none of the $linux Linux package(s)"
