# Shelbi Remote core spike

Task: `rm-spike-core`, for [Shelbi Remote](../Plans/shelbi-remote.md), phase 0. Run on 2026-12-30.

## Verdict: go

A shared Rust core can run Shelbi Remote on a phone. Everything the plan bet on worked when it was run:

- `shelbi-proto` and `shelbi-term` build for iOS and Android as they are. The phone half of `shelbi-client` builds for every iOS and Android target once it is split away from `shelbi-session`, and then it needs nothing but `shelbi-proto`, serde and thiserror.
- `russh` 0.67.1 signed in to a real `sshd` with a P-256 key held in a **real Secure Enclave** (this Mac's, through the same CryptoKit API iOS uses), through an outside signer. It signed in to a Tailscale SSH machine (devbox) with no key, checked the host key against the one the tailnet publishes, refused a wrong host key before signing anything, and delivered the server's banner to the UI as it arrived.
- UniFFI carried whole terminal screens to SwiftUI with time to spare: a 45x39 screen costs about 0.1 ms per call, a live Claude Code session redrew 549 times in a minute at a steady 60 fps, and scrolling a 263-line scrollback one line per frame never missed a frame.
- On the simulator over loopback: typing echo p50 1.5 ms (Claude Code) and 1.0 ms (plain shell), reconnect to a drawn screen p50 60 ms, memory 21 MB at launch and 35 MB at peak, a 5.0 MB device binary.

What was **not** measured, because it needs a real iPhone and the user's Apple signing: the iPhone's own Secure Enclave and Face ID prompt, battery, real suspension, and the network a phone actually has. The steps for those are at the end. One question was answered by reading source instead of running it: how Tailscale SSH's check mode shows its approval link (it needs a tailnet policy change to trigger).

Nothing in the results asks for a different architecture. They do ask for a few changes to the plan, listed in the last section. The biggest: **agents usually draw on the alternate screen, so the phone's scroll is a round trip to the machine, not local scrollback**.

## What was run

All of it on this Mac (Apple Silicon, macOS 26, Xcode 26.2, Rust 1.97.1), with the machine heavily loaded by other workers (load average 100 to 125 during the builds). Nothing touched the live hub.

- **A test `sshd`**: `/usr/sbin/sshd -D` as the user, on 127.0.0.1:22022, with its own host key (Ed25519), its own `AuthorizedKeysFile` in a scratch folder, a `Banner`, `SetEnv SHELBI_ROOT=<scratch root>`, PAM and passwords off. No real `authorized_keys` file was read or changed.
- **An isolated Shelbi root** with two sessions started by `env -i ... SHELBI_ROOT=<scratch> shelbi session new` (installed `shelbi` 0.18.0): `shell` running `zsh -f`, and `agent` running a real Claude Code 2.1.345, both at 45 columns.
- **A prototype core** (`shelbi_mobile_core`, a scratch crate): russh, tokio, UniFFI, `shelbi-proto`, `shelbi-term` and a trimmed copy of `shelbi-client` (below). It connects, signs in, runs `shelbi relay` over one SSH channel, opens a session through the relay with the real `RelayChannel` and `Connection` code, feeds the real `TermEmulator`, and hands whole screens to Swift. About 500 lines; the essential parts are inline below.
- **A SwiftUI test app**, built with `swiftc` (no Xcode project) against the generated bindings and installed in a throwaway iPhone 17 simulator (iOS 26.3). Launched with `SPIKE_AUTO=1`, it runs every measurement itself and prints the results.
- **A macOS probe** built from the same core and the same bindings, to use the Mac's Secure Enclave and to reach devbox over Tailscale.

Afterwards the sessions, the `sshd`, the simulator, the scratch folders, the Rust targets added for the spike and the spike Claude session's transcript and prompt history lines were all removed. See "Cleanup".

## 1. Do the crates build for iOS and Android?

Checked with `cargo check --locked` per crate and target, from this worktree. iOS std targets were installed with rustup; no Android SDK or NDK was installed, and no Google license was accepted.

| Crate | aarch64-apple-ios, -ios-sim | aarch64-linux-android, x86_64-linux-android | armv7-linux-androideabi |
|---|---|---|---|
| `shelbi-proto` | builds | builds | builds |
| `shelbi-term` | builds | builds | builds |
| `shelbi-client` (as it is) | builds (85 crates) | fails: `ring`'s C code needs the NDK's clang, pulled in by `ureq` -> `shelbi-state` -> `shelbi-session` | fails, same, and see below |
| trimmed client, no `shelbi-session` | builds | builds | builds |
| trimmed client, no `shelbi-core` either | builds (22 crates in all) | builds | builds |
| prototype core (russh + UniFFI) | **built and linked**, ran in the simulator; device build linked | stops at `aws-lc-sys`: "failed to find tool aarch64-linux-android-clang" (NDK missing, as expected) | not tried |

"Builds" for Android means `cargo check`: Rust compiled for the target, nothing linked. A link and a run on Android need the NDK and were out of bounds for this spike.

`shelbi-client` as it is does compile for iOS, but that only says the code type-checks: it drags in `shelbi-session`, `shelbi-state`, `portable-pty` and a TLS stack, and its spawn path starts processes, which an iOS app can't do. On 32-bit Android it doesn't compile at all, because of `shelbi-core`.

**A real bug found on the way**: `crates/shelbi-core/src/file_limit.rs:51` assumes `rlim_t` is `u64`. On armv7 Android it is `u32`, so `shelbi-core` fails with three type errors. The phone client shouldn't depend on `shelbi-core` anyway (it uses it only for `ipc::UnixStream` and `hostname`), but the cast is worth fixing for any 32-bit target.

### The split

Everything the phone needs from `shelbi-client` already avoids `shelbi-session`. The trimmed copy that built everywhere took, unchanged:

- `connect.rs` (`Connection`), `reader.rs` (`SessionEvent`), `colors.rs`, `error.rs`, `transport.rs` (the `Transport` trait)
- the hub half of `relay.rs` (lines 1 to 894: `RelayChannel`, `RelayStream`, `QueryStream`, `link_lost`, keepalive)
- `frame_message` and `read_message` from `relay/services.rs` (the `query` framing `QueryStream` uses)

and replaced `shelbi_core::platform::ipc::UnixStream` with `std::os::unix::net::UnixStream` (the local transport isn't used on a phone, so in the real split it simply stays in the full crate).

What stays behind, because it starts processes or reads a machine's own Shelbi home: `discovery`, `spawn`, `snapshot` (the dead-session path reads `final.txt`), `control` (a local `control.sock`), the serving half of `relay.rs` (`serve_relay`, `RelayServices`), `relay/services.rs`, `relay/drops.rs`, `relay/drop_cleanup.rs`.

Recommended shape for `rm-client-split`: a new crate (say `shelbi-session-client`) holding the modules above with dependencies `shelbi-proto`, serde, serde_json, thiserror and nothing else; `shelbi-client` depends on it and re-exports it, so no caller changes. `LocalTransport` and `connect_local` stay in `shelbi-client`. The two `services` framing functions move into the new crate (or into `shelbi-proto`). A CI job should `cargo check` the new crate for `aarch64-apple-ios` and `aarch64-linux-android`, which needs no SDK for a pure-Rust crate.

## 2. Can `russh` sign in the way the phone needs?

All four, run against real servers with the prototype core:

| Question | Result | How |
|---|---|---|
| P-256 key in the Secure Enclave, outside signer, real `sshd` | **Yes** | macOS probe: `SecureEnclave.P256.Signing.PrivateKey()` (key created in the Mac's enclave in 15 ms; the app only ever holds a 284-byte wrapped blob). Public key written as an OpenSSH line to the test `sshd`'s own authorized keys file. `authenticate_publickey_with` with a signer that calls CryptoKit. sshd log: `Accepted publickey for jlong ... ECDSA`. One enclave signature took **6.1 ms**. |
| Same path from the iOS app | **Yes, with a software key** | The simulator has no Secure Enclave, so the app's `KeySigner` used a CryptoKit `P256.Signing.PrivateKey`. Same Swift-to-Rust callback, same wire format. 44 sign-ins accepted over the runs; sign 0.5 to 1 ms. |
| Tailscale SSH, no key | **Yes** | `authenticate_none("jlong")` to devbox (Linux, Tailscale SSH on, accept mode). Then ran `echo ... ; uname -sm` over a channel: `signed in as jlong on devbox with no key / Linux x86_64`. Connect 104 to 260 ms, sign-in 32 to 66 ms. The first attempt by name took 5.1 s, a cold MagicDNS lookup; later ones by name or IP were about 100 ms. |
| Check the host key ourselves | **Yes** | `check_server_key` compares the `SHA256:` fingerprint with the expected one. For devbox the expected key came from `tailscale status --json` (`sshHostKeys`); the server presented the matching Ed25519 key. With a wrong expected fingerprint the connect failed with `Unknown server key` on both servers, and the signer count showed **nothing was signed for the wrong host**. |
| Show the server's messages | **Yes** (test sshd) | The `auth_banner` callback fired during sign-in and reached the UI before sign-in finished: `Shelbi spike test sshd / This is the server banner`. |
| Tailscale check mode and its approval link | **Not run**, read from source | Triggering check mode needs a tailnet policy change, which the spike shouldn't make. Tailscale's server (`ssh/tailssh/tailssh.go`) sends the policy's message with `SendAuthBanner` from inside its "none" auth callback, the same `SSH_MSG_USERAUTH_BANNER` the test above showed working, and holds the auth request open while it polls for approval (up to `delegateFetchTimeout` 30 min + 5 min grace). So the app sees the message through `auth_banner` while `authenticate_none` is still waiting, and has to keep that call alive and show a Cancel button. The link is inside the banner's text, so the app finds the URL in it. Denials also arrive as banners (`tailscale: tailnet policy does not permit you to SSH as user ...`). |

Two details for the real implementation:

- russh asks the outside signer for the signature **appended to the data** in SSH format (`string("ecdsa-sha2-nistp256") || string(mpint r || mpint s)`, with a length prefix). CryptoKit returns raw `r||s`. The 30-line adapter is below.
- The phone can't run `tailscale status`. For Tailscale SSH machines the expected host key has to come from the pairing (the hub can read `sshHostKeys` for its peers and put them in the pairing code) or from trust on first use. Plain SSH machines get it from the pairing code, as the plan says.

## 3. Can UniFFI carry terminal screens to SwiftUI fast enough?

Yes, by a wide margin. The core sends **whole screens** as plain records: rows of runs (text, foreground, background, flags) plus cursor, history length and scroll offset. Swift turns each row into one `AttributedString` and draws one `Text` per row in a `VStack`. No per-cell calls cross the boundary.

Measured in the simulator, iPhone 17, 45x39 grid at 14 pt SF Mono (8.65 x 17 pt cells; 46 columns fit the 402 pt width):

| Measurement | Result |
|---|---|
| One `screen()` call: build in Rust + cross UniFFI + lift in Swift (500 calls) | p50 0.07 ms, p99 0.39 ms, max 0.56 ms |
| Of which building the screen in Rust | p50 0.02 ms |
| A Claude Code screen | 48 to 55 runs, about 1,300 characters |
| Live: Claude Code streaming a long answer, every screen drawn, 60 s | 549 screens drawn (206 KB of output); frames p50 16.67 ms, p99 25.5 ms, 39 of 3,687 frames over 25 ms; an earlier run had 6 of 3,748 |
| Local scroll: 263 lines of shell scrollback, one line per frame up and back (526 steps) | `scroll()` call p50 0.12 ms; **every frame on time** (max 16.67 ms) |
| Wheel scroll in Claude Code (alternate screen, see below): notch sent to redraw on the main thread | p50 3.9 ms, p90 5.6 ms, max 34 ms |

The few late frames while streaming came with a machine at load average above 100; the run with a quieter moment had 6. Neither is visible as stutter. A real iPhone's CPU is slower than this Mac's for the Swift side; with about 0.1 ms per screen in the core and one `Text` per row, the budget left is very large, but it should be confirmed on a device (step 4 at the end).

The screenshot taken at the end showed Claude Code drawn correctly at 45 columns: its colors, bold, the inverse header line of its fullscreen view, the input box and status line, and its own scrolled position after the wheel test.

### Agents draw on the alternate screen

John's Claude Code settings have `"tui": "fullscreen"`, so Claude Code draws on the alternate screen. After 220 KB of streamed output the session had **zero lines of scrollback**, on the phone and in the session itself (`shelbi session snapshot --history 500` returned the 39 visible rows). A plain shell is different: after `seq 1 300`, a fresh attach got its 263 lines of scrollback back through the replay.

So for an agent, scrolling is the program's own: the phone sends a wheel notch (SGR mouse `ESC[<64;col;rowM`, which Claude Code had asked for) and draws Claude's redraw. On loopback that round trip is 3 to 6 ms; over a phone's network it will be the network round trip plus that. Scrolling has to work in both modes:

- normal screen with scrollback: scroll locally, every frame on time (measured above);
- alternate screen with mouse reporting: send wheel notches, coalesced to one per frame, and accept network latency (measured on loopback only);
- alternate screen without mouse reporting: arrow keys (alternate scroll), the TUI's existing rule.

`shelbi-term`'s `gesture` module already holds this rule for the desktop and TUI; the phone should use it rather than the hand-rolled version in the prototype.

### Swift 6 and the bindings

The plan expected UniFFI's generated Swift to be "only partly ready for Swift 6 strict concurrency". With UniFFI 0.33.0 and this API (an object with blocking methods, two foreign traits, records, one error enum), the generated file and the app both compiled with **`-swift-version 6` and no errors**, also with the bindings as their own module (`ShelbiCore`) imported by a file that sends a `Screen` to the main actor. The generated protocols are `AnyObject, Sendable`, objects are `@unchecked Sendable`, and records get `extension X: Sendable {}`. The Swift classes that implement the foreign traits have to be `Sendable` themselves (the prototype used `@unchecked Sendable`). Async exports (`async_runtime = "tokio"`) weren't tried; the prototype used blocking calls from `Task.detached`.

## 4. Typing delay, reconnect, memory, battery

All on the simulator over 127.0.0.1, so these are the core's and the UI's own cost; a real network adds its round trip on top.

### Typing

One key every 200 ms, 20 keys, raw input (`Input` frames, not paste). Timestamps: key sent (Rust) -> first output byte back in the core -> screen handed to Swift -> applied on the main thread.

| Target | Echo back in core | Screen on the main thread |
|---|---|---|
| Claude Code input box | p50 1.5 ms, p90 4.7 ms, max 11.5 ms | p50 2.0 ms, p90 5.7 ms, max 12.1 ms |
| `zsh -f` | p50 1.0 ms, p90 1.3 ms, max 2.0 ms | p50 1.5 ms, p90 2.0 ms, max 2.8 ms |

Earlier runs under heavier load had p90 up to 20 ms in the shell. The part Shelbi adds is about 0.5 ms from echo to the main thread; the rest is SSH, the relay, the session and the program.

### Reconnect

What the app does after iOS suspended it: drop the SSH connection, the relay and the session stream, then connect, sign in, start `shelbi relay`, open the session, attach with a replay, and draw the first screen.

| | Result |
|---|---|
| First open of the run (cold) | 117 to 132 ms |
| Reconnect, 5 in a row | p50 60 ms (58 to 69 ms in the last run; 52 to 200 ms across the two earlier runs, under heavier load) |
| Of which `shelbi relay` start and hello | 14 to 22 ms |
| Of which attach to first screen | about 1 ms |

The replay brings back the whole screen state (and the scrollback, for a normal-screen session), so "catch up from the last screen" needs nothing new.

### Memory

`phys_footprint` from `task_info` in the app (what iOS's memory limit counts):

| Moment | MB |
|---|---|
| Launch, before connecting | 20.6 to 20.9 |
| Attached to Claude Code | 26.3 to 27.0 |
| Peak while Claude Code streamed | 34.4 to 35.3 |
| End of run | 25 to 32 |

The emulator keeps up to `SCROLLBACK_LINES` of history per attached session, so a real app showing several sessions should drop the emulators of sessions that aren't on screen and reattach (a 1 ms attach makes that cheap).

### Size

The test app linked for a device (arm64, `-dead_strip`, stripped) is **5.0 MB**, 4.3 MB of it code. That is the whole Rust core (russh with aws-lc-rs, tokio, the emulator, the client) plus SwiftUI glue.

### Battery

**Not measured.** It needs a real iPhone. Steps below.

## Measured and not measured

| Claim | Status |
|---|---|
| proto, term and the trimmed client build for iOS and Android | Measured (`cargo check`; Android not linked) |
| The core links and runs on iOS | Measured in the simulator; device binary linked, not run |
| The core on Android | Not run: needs the NDK (`aws-lc-sys` stops without it) |
| Secure Enclave key signs in through russh | Measured with the **Mac's** Secure Enclave and CryptoKit; not with an iPhone's |
| Face ID / passcode on signing | Not measured (needs a device and an access-controlled key) |
| Tailscale SSH sign-in without a key, host key check | Measured against devbox (accept mode) |
| Tailscale check-mode approval link | Not run; from reading Tailscale's source |
| Screens over UniFFI, live drawing, scrolling | Measured in the simulator |
| Typing delay, reconnect time | Measured in the simulator over loopback, not over a phone network |
| Memory | Measured in the simulator (same app, same allocator; device numbers may differ a little) |
| Battery | Not measured |
| Real suspension and resume | Not measured; reconnect was simulated by dropping the connection |
| Swift 6 strict concurrency | Measured (compiles); async exports not tried |

## Steps for a real iPhone

These need John's Apple signing and an iPhone; the spike didn't do them. Each step says what it settles.

1. **Make an Xcode project** (iOS App, SwiftUI) and add the core: build `aarch64-apple-ios` and `aarch64-apple-ios-sim` static libraries with `cargo build --release --lib`, wrap them with `xcodebuild -create-xcframework`, and generate the bindings with `uniffi-bindgen generate --library <lib> --language swift`. Add `NSLocalNetworkUsageDescription` and `NSFaceIDUsageDescription` to Info.plist. Sign with your team.
2. **Secure Enclave with Face ID** (settles: the phone's own enclave and the prompt). Create the key with `SecureEnclave.P256.Signing.PrivateKey(accessControl: SecAccessControlCreateWithFlags(nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, [.privateKeyUsage, .biometryCurrentSet], nil)!)`, keep its `dataRepresentation` in the Keychain, add the public line to a test `sshd`'s own authorized keys file (never your real one), and sign in. Record the time from tap to signed in, with and without the Face ID prompt.
3. **Reachability** (settles: real network latency). Run the test `sshd` on a Mac on the same Wi-Fi, then reach it over Tailscale from cellular. Repeat the typing test (20 keys, 200 ms apart) and the wheel scroll test against a Claude Code session in an isolated `SHELBI_ROOT`. Record echo p50 and p90 for each network.
4. **Drawing on the device** (settles: Swift cost on a phone CPU). With Claude Code streaming a long answer, record frame times with `CADisplayLink` for 60 s, and run the one-line-per-frame scroll over a shell with 300 lines of scrollback. Instruments' Animation Hitches template gives the same numbers.
5. **Suspension** (settles: what iOS really does). Attach, press Home, wait 10 s, 60 s and 10 min, reopen. Record whether the SSH connection survived, and the time from reopening to a drawn screen. Expect it to be gone after about 30 s.
6. **Battery** (settles: the cost of a watched session). Full charge, screen brightness fixed at 50%, Low Power Mode off, one Claude Code session attached and working for one hour with the app in front. Record the battery percentage before and after, and Xcode's Energy gauge over a 5-minute stretch. Repeat with the app in the background (it should drop to nothing once iOS suspends it).
7. **Memory** on the device: read `phys_footprint` at the same moments as above, and in Xcode's memory gauge.

## Versions and licenses

| Component | Version | License | Note |
|---|---|---|---|
| russh | 0.67.1 | Apache-2.0 | MSRV 1.89; default crypto backend aws-lc-rs |
| aws-lc-rs / aws-lc-sys | 1.20.0 / 0.48.0 | ISC AND (Apache-2.0 OR ISC) | C code; builds with Xcode's clang for iOS, needs the NDK for Android. russh can use `ring` instead (Apache-2.0 AND ISC), also C |
| ssh-key | 0.7.1 | Apache-2.0 OR MIT | via russh |
| tokio | 1.55.1 | MIT | stays inside the core |
| tokio-util | 0.7.20 | MIT | `SyncIoBridge` for the relay bridge |
| UniFFI | 0.33.0 | MPL-2.0 | file-level copyleft: changes to UniFFI's own files must stay MPL; the generated bindings and our code can stay MIT. Fine for an open-source MIT app |
| alacritty_terminal | vendored fork | Apache-2.0 | via `shelbi-term` |
| Rust | 1.97.1 stable | | The mobile workspace needs at least 1.89 (russh), above the root workspace's 1.88, which is one more reason for its own workspace |
| Xcode / iOS SDK | 26.2 / iOS 26.3 simulator | | |

The core's lockfile has 263 packages, many of them only for the `uniffi-bindgen` binary (clap, cargo_metadata, askama); the library itself needs far fewer.

## The essential prototype code

### Outside signer (Rust)

russh's `Signer` trait, bridged to a Swift `KeySigner` (UniFFI foreign trait). Swift returns CryptoKit's raw 64-byte signature; Rust puts it in SSH form after the data.

```rust
#[uniffi::export(with_foreign)]
pub trait KeySigner: Send + Sync {
    /// ECDSA P-256 over SHA-256; returns the raw 64-byte r||s.
    fn sign(&self, data: Vec<u8>) -> Result<Vec<u8>, CoreError>;
}

struct ForeignSigner(Arc<dyn KeySigner>);

impl russh::Signer for ForeignSigner {
    type Error = SignError; // has From<russh::SendError>
    fn auth_sign(&mut self, _key: &AgentIdentity, _hash: Option<HashAlg>, mut to_sign: Vec<u8>)
        -> impl Future<Output = Result<Vec<u8>, Self::Error>> + Send {
        let signer = self.0.clone();
        async move {
            let data = to_sign.clone();
            // The enclave (and Face ID) may block: keep it off the runtime.
            let raw = tokio::task::spawn_blocking(move || signer.sign(data)).await
                .map_err(|e| SignError::Signer(e.to_string()))?
                .map_err(|e| SignError::Signer(e.to_string()))?;
            let mut blob = Vec::new();
            put_mpint(&mut blob, &raw[..32]);
            put_mpint(&mut blob, &raw[32..]);
            let mut sig = Vec::new();
            put_string(&mut sig, b"ecdsa-sha2-nistp256");
            put_string(&mut sig, &blob);
            put_string(&mut to_sign, &sig); // russh wants data || string(signature)
            Ok(to_sign)
        }
    }
}
// put_string: u32 length + bytes. put_mpint: strip leading zeros, prefix 0x00 if the high bit is set.

// Sign-in:
let r = handle.authenticate_publickey_with(user, PublicKey::from_openssh(&line)?, None,
                                           &mut ForeignSigner(signer)).await?;
// Tailscale SSH:
let r = handle.authenticate_none(user).await?;
```

### Host key and banner (Rust)

```rust
impl client::Handler for Handler {
    type Error = russh::Error;
    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else { return Ok(false) };
        let fp = key.fingerprint(HashAlg::Sha256).to_string();
        Ok(self.expected.as_ref().is_none_or(|want| *want == fp))
    }
    async fn auth_banner(&mut self, banner: &str, _: &mut client::Session) -> Result<(), Self::Error> {
        self.events.banner(banner.to_string()); // Tailscale's approval link arrives here
        Ok(())
    }
}
```

### Relay over a russh channel (Rust)

The existing blocking `RelayChannel` runs unchanged over a russh channel. Only rule: construct it off the tokio runtime (the bridge blocks).

```rust
let ch = handle.channel_open_session().await?;
ch.exec(true, "shelbi relay").await?;
let (r, w) = tokio::io::split(ch.into_stream());
let rd = SyncIoBridge::new_with_handle(r, rt.handle().clone());
let wr = SyncIoBridge::new_with_handle(w, rt.handle().clone());
let relay = RelayChannel::new(Box::new(rd), Box::new(wr))?;   // from a non-runtime thread
let stream = relay.open(&short_id)?;
let (conn, events) = Connection::connect(Box::new(stream), None, capability::VIEWER)?;
conn.resize(45, rows)?; conn.claim_size()?; conn.attach(None)?;
// A plain thread drains `events` in batches, feeds TermEmulator
// (Output -> feed, Resync -> fresh emulator + feed, Resized -> resize),
// then builds one Screen per batch and calls the Swift callback.
```

### Screens (Rust)

```rust
for indexed in grid.display_iter() {
    let row = indexed.point.line.0 + display_offset;
    // skip wide-char spacers; map fg/bg (Named, Indexed via xterm_256, Spec) to 0xRRGGBB
    // or a default-fg/bg sentinel; flags = bold|italic|underline|inverse|dim;
    // append to the row's last run when fg, bg and flags match, else start a run.
}
// then trim trailing default-background blanks per row
```

### Swift side

```swift
final class EnclaveSigner: KeySigner, @unchecked Sendable {
    let key: SecureEnclave.P256.Signing.PrivateKey
    func sign(data: Data) throws -> Data { try key.signature(for: data).rawRepresentation }
}

func opensshLine(_ x963: Data) -> String {   // key.publicKey.x963Representation
    var b = Data()
    func s(_ d: Data) { var n = UInt32(d.count).bigEndian; b.append(Data(bytes: &n, count: 4)); b.append(d) }
    s(Data("ecdsa-sha2-nistp256".utf8)); s(Data("nistp256".utf8)); s(x963)
    return "ecdsa-sha2-nistp256 " + b.base64EncodedString()
}

final class Events: CoreEvents, @unchecked Sendable {
    func screen(screen: Screen) { DispatchQueue.main.async { model.screen = screen } }
    ...
}
// One Text(AttributedString) per row, 14 pt monospaced, in a VStack; a DragGesture calls
// core.scroll(lines:) and shows the Screen it returns.
```

Build without an Xcode project (simulator):

```sh
uniffi-bindgen generate --library libshelbi_mobile_core.a --language swift --out-dir bindings
cp bindings/shelbi_mobile_coreFFI.modulemap bindings/module.modulemap
xcrun -sdk iphonesimulator swiftc -O -parse-as-library -target arm64-apple-ios17.0-simulator \
  -I bindings -Xcc -fmodule-map-file=bindings/module.modulemap \
  bindings/shelbi_mobile_core.swift App.swift -L <lib dir> -lshelbi_mobile_core -o SpikeApp.app/SpikeApp
# add Info.plist, codesign -s -, xcrun simctl install / launch
```

## What should change in the plan

1. **Scrolling an agent is remote.** Claude Code in fullscreen mode (John's setting) keeps no scrollback; scrolling it means wheel notches to the program. The session screen needs both modes (local scrollback for normal-screen programs, wheel or arrows for alternate-screen ones) through `shelbi-term`'s `gesture` rules, and the design should expect agent scrolling to feel like the network. This makes the planned "readable conversation view from saved sessions" (phase 5) more valuable; consider moving it earlier, since it gives local scrolling of an agent's whole history.
2. **The Swift 6 caution can go.** UniFFI 0.33's bindings compile under Swift 6 strict concurrency. Keeping the bindings in their own module is still tidy, but it is no longer a workaround.
3. **`rm-client-split` is small and well defined**: one new crate with the modules listed in section 1, depending only on `shelbi-proto`, serde and thiserror. Fix `shelbi-core`'s `rlim_t` cast at the same time and add a `cargo check` of the new crate for iOS and Android to CI.
4. **Host keys for Tailscale SSH machines** come from the hub, not the phone: the pairing code (or the hub's machine list sent over the API) should carry each machine's `sshHostKeys` from `tailscale status`. Otherwise the phone can only trust on first use.
5. **Check mode needs a waiting state.** `authenticate_none` stays pending until the user approves in a browser (up to about 35 minutes). The app shows the banner text with its link as soon as it arrives, opens the link on tap, and offers Cancel.
6. **Session size works as planned, with one caveat.** The prototype resized and claimed the session (no one else was attached). The planned "input that doesn't claim the size" capability (`rm-session-size`) is still needed: today any input makes its sender the sizing client (see `Connection::claim_size`), so typing from the phone would resize a session a desktop is also showing.
7. **The mobile workspace's MSRV is 1.89** (russh 0.67), above the root's 1.88. Its own workspace and toolchain file, as planned, keep this from reaching the CLI.
8. **Android needs the NDK in CI** for the C crypto (`aws-lc-sys` or `ring`); the Rust side is otherwise ready. Choose the backend once: aws-lc-rs is russh's default and built cleanly for iOS.
9. **Drop emulators for sessions that aren't on screen.** Attach with a replay takes about 1 ms on the hub's side, so reattaching is cheaper than keeping each session's scrollback in phone memory.

## Cleanup

Removed after the runs: the two sandbox sessions (stopped by the pids in the sandbox's own `meta.json`), the test `sshd` (by its own pid file), the throwaway simulator (`simctl delete`), the scratch Shelbi root, keys, build folders and bindings, the five Rust targets added for the spike (`rustup target remove`), the spike Claude session's transcript and its `session-env` folder, and its two prompt lines in `~/.claude/history.jsonl`. The worktree has no changes. No `known_hosts` or `authorized_keys` file was touched (the system `ssh` checks used `UserKnownHostsFile=/dev/null`). Left in place: crates that cargo downloaded into its shared registry cache (russh, UniFFI and their dependencies), which other builds share.
