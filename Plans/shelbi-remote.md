# Shelbi Remote

Status: approved by John (2026-12-29). Work starts after the simulator pills ([`Plans/simulator-panes.md`](simulator-panes.md)), with `rm-spike-core` and `rm-design` first.

## Summary

Shelbi Remote is Shelbi for iPhone, iPad and Android. It connects to Shelbi on your own machines over SSH. It never runs agents, projects or a hub on the phone, so to the phone every machine is a remote, including the Mac on your desk.

It is for the moments away from the desk: see what needs you, answer an agent, accept or send back a review, file an issue, start work. It is not a small copy of the desktop app.

The recommendation in short:

- **A shared Rust core with native screens**: SwiftUI on iOS, Jetpack Compose on Android. iOS ships first, Android follows on the same core.
- **SSH only.** No new ports, no account, no server in the middle of your code. The hub's existing `shelbi relay` carries everything.
- **A small remote API on the hub, agreed by feature and not by version.** Today a native remote window needs exactly the same Shelbi version on both sides. A phone updates from a store on its own schedule, so that rule can't work here. This is the most important design change in the plan.
- **Notifications need one small service** that passes on encrypted messages it can't read. It is the only thing we would host.

## Scope

| In the first release | Later | Not planned |
|---|---|---|
| Machines and projects, with connection state | Docs: read, then edit | Running a hub, a project or an agent on the phone |
| "Needs you" list across projects | Changelog and Activity | Settings, workflow and agent editing |
| Orchestrator, workspace and shell sessions | Full diff review with comments | Setting up a new machine from the phone |
| Issues board, issue detail, new issue | Widgets, Live Activities, Siri and Shortcuts | Split panes on a phone |
| Accept, send back, move, start | Watching a simulator (see [`Plans/simulator-panes.md`](simulator-panes.md)) | Editing code |
| Running jobs and Zen Mode | iPad split layout with keyboard shortcuts | |
| Push notifications | | |

## What exists today

Checked against `main` at `c4251466`.

| Piece | State | Use for the phone |
|---|---|---|
| `shelbi relay` | One SSH channel carries sessions, reads, commands, change notices and file uploads (relay v3) | The transport, as it is |
| Session protocol | Has a frozen core. Old sessions stay readable by newer clients | Terminals, as it is |
| `shelbi-proto` | No I/O, only serde | Reused |
| `shelbi-term` | Emulator, selection, search and input encoding with no UI toolkit | Reused, drawn natively |
| `shelbi-client` | Blocking, no async runtime, takes any transport | Reused, after a split: it depends on `shelbi-session`, which starts processes and owns PTYs |
| `shelbi-app` | View models, but it depends on local state, processes and `ssh` | Not on the phone. The hub runs it and sends results |
| Reads and commands (`query`, `control`) | Rich, but tied to an exact version match (`CONTROL_PROTOCOL_VERSION` is 16 and changes often) | Behind the new API |
| `desktop/src/notify.rs` | Pure rules for when an agent needs you | Moves to shared code so the hub can use it |

## Architecture

```
 iPhone / Android                                your machine (sshd)
+---------------------------+                  +------------------------------+
| SwiftUI   /   Compose     |                  |  shelbi relay                |
|---------------------------|       SSH        |   |- session  -> sessions    |
| shelbi-mobile-core (Rust) |  one channel     |   `- remote   -> API v1      |
|  SSH, relay client,       |<---------------->|        |  reads: shelbi-app   |
|  terminal, API client     |                  |        `- writes: daemon     |
+---------------------------+                  +------------------------------+
          ^                                                   |
          |   APNs / FCM      +------------------+  encrypted  |
          +-------------------| push service     |<-----------+
                              +------------------+
```

### How the app is built

| Option | For | Against |
|---|---|---|
| **Rust core, SwiftUI and Compose (recommended)** | Reuses the protocol and the terminal emulator. Native text input, accessibility, system features | Two UIs to build |
| Rust core with Flutter or React Native | One UI | A third language and toolchain, and terminal drawing and keyboard handling still need native work |
| gpui on mobile | Shares the desktop's code | Only an early community crate exists. The desktop's layouts don't fit a phone |
| Web app | One UI, no store | The hub would have to serve HTTP, which opens a port. Weaker notifications and key storage |

The core is bound with UniFFI. Two limits to plan around: its generated Swift is only partly ready for Swift 6 strict concurrency, so the bindings get their own Swift module, and high-volume terminal output should cross as whole screen updates, not one call per cell.

SSH comes from `russh`, a Rust library. Its documentation shows the four things we need: signing with an outside key, signing in with no key (Tailscale SSH), checking the host key ourselves, and showing a server's message. It needs an async runtime, which stays inside the mobile core.

The code goes in `mobile/` (`core/`, `ios/`, `android/`) with its own Cargo workspace, as `desktop/` has, so the CLI's dependencies and lockfile don't change.

### The remote API

A new relay service, `remote`, with its own small set of types in a new crate, `shelbi-remote-api`.

- **Features, not versions, are the contract.** When they connect, each side sends the features it has, such as `issues.move` or `review.diff`. Each side uses only what both have. The Shelbi version is sent too, but only to show and to explain what is missing, never to decide what works.
- **One protocol number, for the basics only**: the first message and how messages are framed. It changes only when those break, which should almost never happen. The two sides use the highest number both know, and when they share none, the app says which side to update. Adding a field, a method or a feature never changes it.
- **Within a feature, only add.** Fields are added, never changed or removed, and unknown fields and kinds are ignored. A change that can't be made that way is a new feature with a new name, and the old one stays while released apps use it.
- **A missing feature comes with a reason**: the hub doesn't know it (update Shelbi there), it is turned off there, or this device isn't allowed it. The app hides or explains the control to match.
- **The list can change while connected.** The hub sends it again, for example when a setting changes.
- **Plugins get their own names**, `plugin.<name>.<feature>`, so one can't be taken for a built-in feature. Shelbi has no plugins yet. This only keeps the room.
- **A feature isn't a permission.** The hub checks every request, whatever the lists say.
- **Two-way tolerance.** A newer app works with an older hub and the reverse. CI runs the current app core against recorded answers from each earlier release, and against hubs with features taken away.
- **Reads** cover what a screen shows, already shaped for it: machine summary, projects, "needs you", board, issue, sessions, jobs.
- **Writes** are a short list that maps to today's daemon mutations: move, accept, send back, add, edit, start, Zen on or off. Each names the state it expects, so a stale screen can't overwrite newer work.
- **Changes** push a "this changed" note and the app reads again.
- **Terminals** don't go through it. They use the session protocol, which is already stable and works this way: a small frozen core plus named capabilities.

A hub too old to have the service says so: "Shelbi on devbox needs 0.19 or later", with the update command to copy.

## Connecting

### Adding a machine

On the machine, choose **Settings ▸ Phones ▸ Add Phone**, or run `shelbi remote pair`. Scan the code.

```
+--------------------------------------+     +--------------------------+
| Add Phone                            |     | <  Add Machine           |
|                                      |     |                          |
|   ##### # ####    Scan this with     |     |  [ camera view        ]  |
|   # ### # # ##    Shelbi Remote.     |     |  [   point at the     ]  |
|   ### # #### #                       |     |  [   code             ]  |
|                   Works for 10 min   |     |                          |
|  you@devbox · port 22                |     |  Enter details instead   |
|  This lets the phone control Shelbi  |     |  On Tailscale SSH        |
|  and its shells on this machine.     |     |                          |
|                          [ Cancel ]  |     |                          |
+--------------------------------------+     +--------------------------+
```

1. The code holds the address, user, port, the machine's host key fingerprints, and a one-time key that expires after 10 minutes and can only run the pairing command.
2. The phone makes its own key in the Secure Enclave or Android Keystore. The private half never leaves the phone.
3. The phone signs in once with the one-time key and hands over its public key. The machine adds it to `authorized_keys` and removes the one-time key.
4. The host key comes from the code, so there is no "trust this fingerprint?" question.

The phone's line in `authorized_keys` allows only `shelbi relay`: no port forwarding, no agent forwarding, no other command. Shelbi changes that file only when you ask for a phone to be added or removed, and shows the line it writes.

**Be clear about what this protects.** A paired phone can type into your shells, so it has the same power as you do on that machine. The limits above reduce accidents. They don't contain someone holding an unlocked phone. So:

- Face ID, Touch ID or the device passcode is asked for when the app opens (on by default).
- **Settings ▸ Phones** and `shelbi remote phones` list each phone with its last use. **Remove** deletes its key and ends its connections at once.
- Nothing from a project is kept on the phone except the last summary, in protected storage.
How it is built (the code's format, the lines written, the store, removal): [Phone pairing](../Engineering/phone-pairing.md).

### Reaching the machine

- **Tailscale** is the recommended way when you are away. The Tailscale app provides the network and Shelbi Remote uses normal addresses. We don't embed Tailscale: a phone has one VPN slot, and that app already does this well.
- **Tailscale SSH** ignores `authorized_keys`, so pairing doesn't apply there. The app signs in by your tailnet identity, still checks the host key, and opens the approval link when Tailscale asks for one. The relay-only limit does not apply on these machines.
- **The same Wi-Fi, or a public SSH host**, works with the paired key.
- **A Mac** needs Remote Login turned on and has to be awake. Pairing checks Remote Login and links to the setting. It does not turn it on.
- Windows machines come later: OpenSSH keeps administrators' keys in another file.

### In the background

iOS suspends apps shortly after they leave the screen. Termius, a mature SSH client, reports 20 to 30 seconds. So the app doesn't try to stay connected. Sessions keep running on the machine, and reopening the app reconnects and catches up from the last screen it had. Android gets the same behavior, with no permanent background service.

## Notifications

They are what makes the app worth having, and a suspended app can't produce them itself. The hub has to send them.

1. The phone registers with a small push service and gets an address for itself. It gives that address and a secret key to the hub over SSH.
2. When an agent needs you, a review is ready or a job fails, the hub encrypts the message and posts it to the service.
3. The service forwards it to Apple or Google. It sees the address, the time and the size, and can't read the text.
4. The phone decrypts it before showing it. Tapping it opens that session or issue.

The rules for what is worth a notification are the desktop's own, moved to shared code. A notice is held back while you are looking at the same thing on the desktop.

Sending needs our Apple and Google credentials, which is why a hosted service is needed. It would be one stateless function beside the website, in the open repository, and could be pointed at your own. The hub's daemon has to be running, which it is while a project is open.

## Screens

```
+--------------------------+   +--------------------------+   +--------------------------+
| Needs You            (o) |   | <  Shelbi · Issues    +  |   | <  alpha              ...|
|--------------------------|   |--------------------------|   | dt-find-field            |
| SHELBI · mac1            |   | [In Progress 4]  Review 2|   |--------------------------|
|  ? Orchestrator          |   |--------------------------|   | > cargo test             |
|    "Merge the icons?"    |   | desktop-idle-cpu         |   |   2419 passed            |
|  ! dt-find-field         |   |   juliet · 1h 5m         |   |                          |
|    Ready for review      |   | remote-clipboard         |   | The heading lands under  |
|                          |   |   delta · 2h             |   | the find field. Fixed in |
| WEBSITE · devbox         |   | remote-drop-access       |   | 9c478b7. Ship it?        |
|  x Site build failed     |   |   echo · 1h 40m          |   |                          |
|                          |   |                          |   |--------------------------|
| All quiet elsewhere      |   |                          |   | [esc][tab][^C][up][dn]   |
|--------------------------|   |--------------------------|   | +----------------------+ |
| Needs You  Projects  You |   | Chat  Issues  Agents  ...|   | | Message alpha…    (^)| |
+--------------------------+   +--------------------------+   +--------------------------+
```

- **Needs You** is the home screen: every question, dialog, review and failure across your machines.
- **A project** has Chat (the orchestrator), Issues, Agents (workspaces and shells) and Jobs.
- **A review** shows the summary, checks and changed files, then **Accept** and **Send Back**. Accepting merges, so it asks once and says so. The first release shows a plain read-only diff.
- **A session** is the real terminal with a proper text box under it. Dictation, autocorrect and multi-line editing work, and the message goes in as one paste. A key row covers Esc, Tab, Ctrl and arrows. A permission dialog's choices can be tapped.

Designs for these screens, in light and dark, with their rationale and open questions: [Shelbi Remote design](shelbi-remote-design.md).

### Terminal size

Today a session takes the size of whoever typed last. Typing one line from a phone would squeeze the agent on your desktop to 45 columns. So:

- The phone follows the session's size while someone else has it open, and you can zoom and pan.
- **Fit to Phone** takes the size over, and gives it back when you leave.
- With nobody else attached, it fits the phone by itself.

This needs one additive session capability: input that doesn't claim the size.
Built in `rm-session-size` (#3158), as the session capability `size-claim`. What the phone has to do:

- Call `release_size()` first thing after connecting, before it reports its size and attaches. From then on its typing doesn't take the size. `hold_size()` is Fit to Phone.
- Check `supports("size-claim")`. A session started by an older Shelbi doesn't have it, so warn that typing there resizes the session.
- Someone typing at a desktop ends Fit to Phone. The phone sees a `resized` event with a size that isn't its own, and can offer the button again.
- A phone that drops off the network gives the size back only once its connection closes, which depends on how soon SSH notices.

## Phases

Each phase ends with something usable. Issues are filed once this plan is approved.

### 0. Prove it

- [x] `rm-spike-core`: build `shelbi-proto`, `shelbi-term` and the client for iOS and Android, sign in to a real `sshd` with a Secure Enclave key and to a Tailscale SSH machine, and draw a live Claude Code session on an iPhone. Measure typing delay, battery and reconnect time.
- [x] `rm-design`: designs for the main screens in light and dark, for review.

**Go or no-go here.** If UniFFI, `russh` or terminal drawing falls short, the plan changes before the larger work starts.

### 1. The hub

- [x] `rm-client-split`: the parts of `shelbi-client` a phone needs, without `shelbi-session`
- [x] `rm-api`: `shelbi-remote-api`, the `remote` relay service, feature lists, compatibility tests
- [x] `rm-pairing`: `shelbi remote pair` and `phones`, Settings ▸ Phones, removal
- [x] `rm-session-size`: input that doesn't claim the size

### 2. iPhone, watch and answer

- [ ] `rm-ios-shell`: the app, machines, pairing, connection states, app lock
- [ ] `rm-ios-sessions`: terminal, message box, key row, reconnect
- [ ] `rm-ios-home`: Needs You, projects, agents, jobs
- [ ] A private TestFlight build for John

### 3. iPhone, act

- [ ] `rm-ios-issues`: board, detail, new issue, move, start
- [ ] `rm-ios-review`: checks, diff, Accept, Send Back
- [ ] `rm-push`: shared rules, the push service, encrypted notifications
- [ ] `rm-ios-release`: demo mode, privacy details, help page, App Store

### 4. Android

- [ ] `rm-android`: the same app in Compose, split into subtasks when the iPhone app has settled

### 5. After release

- [ ] iPad layout and keyboard shortcuts
- [ ] Docs, Changelog, Activity
- [ ] A readable conversation view in place of the terminal, from the saved sessions Shelbi can already read
- [ ] Widgets and Live Activities

## Testing

- The core has unit tests, and an end-to-end test against a real `sshd` and relay in an isolated `SHELBI_ROOT`, never the live hub.
- Android builds and tests run on Linux in CI. iOS builds and tests run on our Macs, since we don't use macOS on GitHub Actions.
- The simulator panes plan helps here: workers could see and use the app they are building, and so could you.
- Always tested on real phones: Secure Enclave, notifications, background and network changes, and a one-hour battery run.

## Risks

| Risk | Answer |
|---|---|
| App and hub versions drift apart | Feature lists in place of version matching, with recorded tests, before any screen is built |
| App Store review | SSH clients are an established category. Apple asks for a working demo account or an approved demo mode, so the app has a demo machine built in. The remote desktop rule (4.2.7) limits some apps to the local network. We read it as not covering SSH, and will ask Apple before phase 3 |
| Terminal apps are hard to use at 45 columns | Fit to Phone, a good text box, and the conversation view later |
| Two UIs double the work | Logic lives in the core. Android starts after the iPhone app settles |
| A lost phone | App lock, removal from any desktop, keys that can't be copied |
| The hub is asleep | Say so plainly and show when it last answered. A machine that is always on works best |

## Decisions (John, 2026-12-29)

John approved the plan with its recommendations, and asked for simulator panes to come first.

1. **iPhone first, then Android.**
2. **Native screens over a shared Rust core.**
3. **A small hosted push service** that can't read the messages.
4. **Pairing may add the phone's key to `authorized_keys`** when the user asks for it.
5. **Free app.**
6. **Built in this repository.**
7. **Agree on features, not versions** (2026-12-31). John asked for the same-version rule to be relaxed: each side declares what it speaks, both fall back to what they share, and a machine can be asked for its features. This matters most for Shelbi Remote, which updates from the App Store, and later for plugins. Remote windows on the desktop follow the same rule since `remote-window-features`: each side lists its `window.*` features, a window opens in full when both have the four it can't do without (reading the project, commands, changes and sessions), and anything else missing is explained in place. A machine on 0.18.0 or earlier lists nothing and opens in the terminal view.

## Sources

- [russh client](https://docs.rs/russh/latest/russh/client/struct.Handle.html), [UniFFI Swift](https://mozilla.github.io/uniffi-rs/latest/swift/overview.html) and its [changelog](https://raw.githubusercontent.com/mozilla/uniffi-rs/main/CHANGELOG.md), [gpui-mobile](https://docs.rs/crate/gpui-mobile/0.1.0)
- [App Review Guidelines](https://developer.apple.com/app-store/review/guidelines/) (4.2.7 was read in summary, not word for word), [Termius on iOS background limits](https://docs.termius.com/help-center/faq/how-can-i-keep-termius-sessions-alive-in-the-background-on-ios-ipados)
- [sshd `authorized_keys` options](https://man.openbsd.org/sshd.8), [Tailscale SSH](https://tailscale.com/kb/1193/tailscale-ssh)
- Related plans: [`Plans/remote-session-window.md`](remote-session-window.md), [`Plans/tailnet-machines.md`](tailnet-machines.md), [`Plans/read-past-sessions.md`](read-past-sessions.md), [`Plans/simulator-panes.md`](simulator-panes.md)

## Results of the core spike (2026-12-30)

`rm-spike-core` says **go**: a shared Rust core can run Shelbi Remote on a phone. Details and numbers: [Shelbi Remote core spike](../Research/shelbi-remote-core-spike.md). Where this section and the rest of the plan differ, follow this section.

- **Scrolling an agent is remote.** An agent that draws full screen keeps no scrollback, so the phone sends it wheel notches (or arrow keys) and draws the answer, at the network's speed. Plain shells scroll locally. Use the rules in `shelbi-term`'s `gesture` module for both.
- **The client split is one small crate** that depends only on `shelbi-proto`, serde, serde_json and thiserror. `shelbi-client` re-exports it, so callers don't change.
- **Host keys for Tailscale SSH machines come from the hub**, in the pairing code or the machine list. A phone can't read them from Tailscale itself.
- **Tailscale's approval needs a waiting state**: show the message and its link as soon as they arrive, keep the sign-in open, and offer Cancel. This was read from Tailscale's source, not run.
- **Typing still takes the session's size today**, so `rm-session-size` is needed as planned.
- **Drop the terminals of sessions that aren't on screen.** Attaching again is fast.
- **UniFFI's Swift compiles under Swift 6 strict concurrency**, so that risk is gone. Async exports weren't tried.
- **The phone workspace needs Rust 1.89 or later**, and Android needs the NDK in CI.

Not measured yet, because they need a real iPhone and Apple signing: Face ID on signing, battery, real suspension, drawing speed on a phone, and typing over a phone network. The steps are in the spike document.


See Engineering/shelbi-remote-api.md for the remote API as built (rm-api).
