#!/usr/bin/env bash
# Start the ARM Linux program a release ships, before the release is published.
#
# Usage (on an ARM Linux machine, against GoReleaser's output):
#   scripts/release/check-linux-arm.sh <dist-dir> <version>
#
# The program is cross-built on macOS, so this is the first time it runs. It
# comes out of the archive users download, which must match checksums.txt, and
# the .deb must carry the same bytes, so one run covers both.

set -euo pipefail

if [[ "$#" != 2 ]]; then
  echo "usage: $0 <dist-dir> <version>" >&2
  exit 2
fi
dist="$1"
version="$2"
archive="shelbi_Linux_arm64.tar.gz"

fail() {
  echo "::error::$*" >&2
  exit 1
}

machine="$(uname -sm)"
[[ "$machine" == "Linux aarch64" ]] || fail "needs an ARM Linux machine, this is: $machine"

shopt -s nullglob
debs=("$dist"/shelbi_*_arm64.deb)
shopt -u nullglob
[[ "${#debs[@]}" == 1 ]] || fail "expected one ARM .deb in $dist, found ${#debs[@]}"
deb="$(basename "${debs[0]}")"

for file in "$archive" "$deb"; do
  line="$(awk -v name="$file" '$2 == name' "$dist/checksums.txt")"
  [[ -n "$line" ]] || fail "$file is not in checksums.txt"
  (cd "$dist" && shasum -a 256 -c - <<<"$line") || fail "$file does not match checksums.txt"
done

scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
mkdir "$scratch/archive" "$scratch/deb"
tar -xzf "$dist/$archive" -C "$scratch/archive"
dpkg-deb --extract "$dist/$deb" "$scratch/deb"

cmp "$scratch/archive/shelbi" "$scratch/deb/usr/bin/shelbi" ||
  fail "$archive and $deb carry different programs"

reported="$("$scratch/archive/shelbi" --version)" || fail "the program in $archive did not start"
echo "$reported"
[[ "$reported" == "shelbi $version" ]] ||
  fail "the program in $archive says '$reported', expected 'shelbi $version'"
