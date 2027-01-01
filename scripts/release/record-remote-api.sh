#!/usr/bin/env bash
# Keep what this release answers other machines: record what this build's hub
# answers a phone (`crates/shelbi-remote-api/recorded/`) and a remote window
# (`crates/shelbi-app/recorded/window/`) into each one's `current/`, then copy
# that folder to `<version>/` beside it. CI reads every folder there with the
# current clients (`shelbi-client-core`'s `remote_recorded` test and
# `shelbi-orchestrator`'s `remote_window_recorded`), so a later change that
# breaks this release's answers fails before it ships.
#
# Run it on the version-bump branch, after the bump, and commit the new folders
# (docs/release.md, "Cutting a release"). `check-version.sh` refuses a tag whose
# version has no folder, or one that differs from `current/`.
#
# Usage: scripts/release/record-remote-api.sh

set -euo pipefail

cd "$(dirname "$0")/../.."

version="$(
  cargo metadata --no-deps --format-version 1 |
    jq -r '.packages[] | select(.name == "shelbi") | .version'
)"
if [[ -z "$version" || "$version" == "null" ]]; then
  echo "could not resolve Cargo package version for shelbi" >&2
  exit 1
fi

folders=(crates/shelbi-remote-api/recorded crates/shelbi-app/recorded/window)
SHELBI_RECORD_REMOTE=1 cargo test -p shelbi-orchestrator --quiet \
  --test remote_api_recorded --test remote_window_recorded \
  the_recorded_answers_of_this_build_are_current

# Until its tag exists, a version's folder follows `current/` (a change merged
# between the bump and the tag). After that it never changes.
for recorded in "${folders[@]}"; do
  if [[ -d "$recorded/$version" ]] && ! diff -rq "$recorded/current" "$recorded/$version" >/dev/null &&
    git rev-parse -q --verify "refs/tags/v$version" >/dev/null; then
    echo "error: v$version is released, and $recorded/$version differs from this build's answers." >&2
    echo "A released version's recording never changes. Bump the version first." >&2
    exit 1
  fi
done
for recorded in "${folders[@]}"; do
  rm -rf "${recorded:?}/$version"
  cp -R "$recorded/current" "$recorded/$version"
  echo "recorded this build's answers for $version in $recorded/$version"
done
