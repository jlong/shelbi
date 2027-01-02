# Shelbi Remote (phone)

Shelbi Remote is the phone app for Shelbi: it pairs with your machines over
SSH and shows what Shelbi is doing there. This folder holds its shared core
and the iPhone app.

- `core/`: `shelbi-mobile-core`, the Rust core every phone app uses. It owns
  pairing, the machine list, SSH (russh), the connection and its states, and
  what is kept on the phone. It talks to a hub with `shelbi-client-core` and
  `shelbi-remote-api` from the root workspace, and is exported to Swift (and
  later Kotlin) with UniFFI.
- `uniffi-bindgen/`: the bindings generator, pinned to the same UniFFI as the
  core.
- `ios/`: the SwiftUI app. It draws what the core says and keeps the phone's
  keys; it holds no rules of its own about pairing or connections.

`mobile/` is its own Cargo workspace, excluded from the root one, with its own
`Cargo.lock` and `rust-toolchain.toml`: russh needs a newer Rust than the root
workspace's MSRV, and its async and crypto libraries stay out of the CLI.

## The core

```sh
cd mobile
cargo test                                   # unit tests and the stand-in tests
cargo clippy --all-targets -- -D warnings
```

`tests/core_add.rs` checks what adding a machine saves and when it connects.
`tests/tailnet_standin.rs` runs a russh server that behaves like Tailscale
SSH (a check-mode approval banner, a refusal, a missing `shelbi`) and a real
`shelbi relay` behind it. `tests/sshd_e2e.rs` pairs with a real OpenSSH
`sshd` and is off unless asked for, since it needs `/usr/sbin/sshd` and a
built `shelbi`:

```sh
cargo build -p shelbi --bin shelbi           # from the repo root
cd mobile && SHELBI_TEST_REAL_SSHD=1 cargo test --test sshd_e2e
```

Each test makes its own `sshd` with its own port, host keys, `HOME` and
`SHELBI_ROOT` under a temporary directory, the way
`crates/shelbi-cli/tests/remote_pairing_sshd.rs` does. Nothing reads or
writes `~/.ssh`, `~/.shelbi` or a running hub, and Remote Login stays off.
`SHELBI_TEST_BIN` points the tests at another `shelbi` binary.

## The iPhone app

Needs Xcode 26, `xcodegen` (`brew install xcodegen`) and the Rust targets in
`rust-toolchain.toml` (rustup installs them on first use).

```sh
cd mobile/ios
./build-core.sh            # the core as ShelbiCore.xcframework, plus its Swift
xcodegen generate          # ShelbiRemote.xcodeproj (not kept in git)
open ShelbiRemote.xcodeproj
```

Xcode runs `build-core.sh` before each build too: a Debug build uses a debug
core, unless `SHELBI_CORE_RELEASE=1`. To run on an iPhone, set your own team
in Signing & Capabilities; don't commit it. iOS builds only on a Mac, never in
CI.

What the app keeps, and where:

- Each machine's key is made in the Secure Enclave and never leaves it; the
  Keychain holds only the enclave's handle to it, "this device only". A
  Simulator has no Secure Enclave, so a Simulator build uses a software key
  and says so.
- The machine list and each machine's last summary (counts and project names,
  nothing from a session) are in Application Support, with complete file
  protection and left out of backups.
  Started while the phone is locked, the app can't read them: it leaves them
  as they are, writes nothing over them, and reads them again when it comes to
  the front. Until then the app lock counts as on.
- A pairing link's one-time key is used once and kept only in memory.

Nothing stays connected in the background: the app disconnects when it
leaves the screen and reconnects when it comes back, after the app lock.

The app lock and the app switcher's cover are drawn in a window of their own
above the app's, so they cover every sheet and dialog too; while it shows,
VoiceOver and a hardware keyboard reach only it. A pairing link opened while
locked waits until the app is unlocked, and a pasted one is dropped when it
locks.

`UITests/LockTests.swift` checks the lock from a locked start. It enrolls the
Simulator's Face ID and answers the prompt itself, so run it on a Simulator of
your own:

```sh
xcodebuild -project ShelbiRemote.xcodeproj -scheme ShelbiRemote \
  -destination "id=<your simulator>" test -only-testing:ShelbiRemoteUITests/LockTests
```
