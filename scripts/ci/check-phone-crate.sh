#!/usr/bin/env bash
# Check that `shelbi-client-core`, the part of the session client Shelbi Remote
# runs on a phone, still builds for iOS and Android and depends on nothing a
# phone can't have.
#
# Usage:
#   scripts/ci/check-phone-crate.sh [target...]
#       Default targets: aarch64-apple-ios aarch64-linux-android. Each needs
#       its standard library: `rustup target add <target>`. A pure-Rust
#       `cargo check` needs no Xcode or Android NDK, so any host checks both.
#       CI (`app-ci.yml`, job `phone-targets`) runs it on Linux; run it on a
#       Mac before handing off a change to the crate.
#
# Its only Shelbi dependencies may be `shelbi-proto` and `shelbi-remote-api`
# (the remote API's messages: types only, serde): `shelbi-session`,
# `shelbi-state` and `shelbi-core` start processes, own PTYs or read a
# machine's Shelbi home, and `shelbi-core` doesn't build for 32-bit Android.
# The local-socket support that needs `shelbi-core` sits behind the crate's
# `local` feature, which this check leaves off, as a phone does. It also keeps
# out an async runtime (the crate is runtime-agnostic) and crates with C code
# that need an SDK's compiler (`ring`, `aws-lc-sys`, `openssl-sys`).

set -euo pipefail

cd "$(dirname "$0")/../.."

targets=("$@")
if [ "${#targets[@]}" -eq 0 ]; then
  targets=(aarch64-apple-ios aarch64-linux-android)
fi

if command -v rustup >/dev/null; then
  installed="$(rustup target list --installed)"
  for target in "${targets[@]}"; do
    if ! grep -qx "$target" <<<"$installed"; then
      echo "error: the $target standard library isn't installed: rustup target add $target" >&2
      exit 1
    fi
  done
fi

status=0
for target in "${targets[@]}"; do
  echo "== shelbi-client-core for $target"
  cargo check -p shelbi-client-core --locked --target "$target"

  deps="$(cargo tree -p shelbi-client-core --locked -e normal --target "$target" \
    --prefix none --format '{p}' | awk '{print $1}' | sort -u)"

  shelbi="$(grep -E '^shelbi-' <<<"$deps" | grep -vxE 'shelbi-client-core|shelbi-proto|shelbi-remote-api' || true)"
  if [ -n "$shelbi" ]; then
    echo "error: shelbi-client-core ($target) depends on Shelbi crates a phone can't use:" >&2
    echo "$shelbi" >&2
    status=1
  fi

  banned="$(grep -xE 'portable-pty|tokio|async-std|ring|aws-lc-sys|aws-lc-rs|openssl-sys' <<<"$deps" || true)"
  if [ -n "$banned" ]; then
    echo "error: shelbi-client-core ($target) depends on crates kept out of the phone build:" >&2
    echo "$banned" >&2
    status=1
  fi
done

if [ "$status" -ne 0 ]; then
  echo "Keep shelbi-client-core to shelbi-proto, shelbi-remote-api and plain Rust. Code that needs this" >&2
  echo "machine belongs in shelbi-client, or behind shelbi-client-core's \`local\` feature." >&2
  exit 1
fi
echo "shelbi-client-core builds for ${targets[*]}, and its dependencies fit a phone"
