#!/usr/bin/env bash
# Publish the GitHub release for a tag from artifacts GoReleaser already built.
#
# Usage:
#   scripts/release/publish-github-release.sh [--dry-run] <dist-dir> <tag>
#
# GoReleaser builds and publishes in one run, which leaves no room to run the
# ARM Linux program in between, so release.yml builds with `--skip=publish` and
# this does the rest: the same files (everything in checksums.txt, and
# checksums.txt itself) and the same notes (`release.header` in .goreleaser.yaml,
# then the changelog GoReleaser wrote to CHANGELOG.md).
#
# --dry-run checks the files and prints what would be published. A snapshot
# build has no changelog; only a dry run accepts that.

set -euo pipefail

dry_run=false
if [[ "${1:-}" == "--dry-run" ]]; then
  dry_run=true
  shift
fi
if [[ "$#" != 2 ]]; then
  echo "usage: $0 [--dry-run] <dist-dir> <tag>" >&2
  exit 2
fi
dist="$1"
tag="$2"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

(cd "$dist" && shasum -a 256 -c checksums.txt)

files=()
while read -r _ name || [[ -n "$name" ]]; do
  files+=("$dist/$name")
done < "$dist/checksums.txt"
if [[ "${#files[@]}" == 0 ]]; then
  echo "error: $dist/checksums.txt lists no files" >&2
  exit 1
fi
files+=("$dist/checksums.txt")

notes="$(mktemp)"
trap 'rm -f "$notes"' EXIT
ruby -ryaml -e '
  header = YAML.load_file(ARGV[0]).fetch("release").fetch("header")
  header = header.gsub(/\{\{\s*\.Tag\s*\}\}/, ARGV[1])
  abort "error: release.header uses a template field this script does not know" if header.include?("{{")
  puts header, ""
' "$root/.goreleaser.yaml" "$tag" > "$notes"

if [[ -s "$dist/CHANGELOG.md" ]]; then
  cat "$dist/CHANGELOG.md" >> "$notes"
elif [[ "$dry_run" == true ]]; then
  echo "(a snapshot build has no changelog)" >> "$notes"
else
  echo "error: $dist/CHANGELOG.md is missing or empty" >&2
  exit 1
fi

if [[ "$dry_run" == true ]]; then
  echo "Would publish $tag with:"
  printf '  %s\n' "${files[@]##*/}"
  echo "and these notes:"
  sed 's/^/  /' "$notes"
  exit 0
fi

# gh uploads to a draft and publishes it once every file is there.
gh release create "$tag" "${files[@]}" \
  --title "$tag" --notes-file "$notes" --verify-tag --latest
