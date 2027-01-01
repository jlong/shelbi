# Simulator panes

Status: approved by John (2026-12-29). The spike is done and iOS is a **go** ([`Research/simulator-panes-spike.md`](../Research/simulator-panes-spike.md)). Now building the parent issue, `simulator-panes`.

## Summary

An iOS simulator or Android emulator can run inside a Shelbi pane. You can open one yourself, or an agent can start one while it works.

A simulator an agent started shows as a **pill beside the job pills**, at the bottom of the pane that started it. Clicking the pill opens the simulator in a pane on the right. It is live: you can tap, swipe and type in it.

```
╭─ alpha ───────────────────────────────────╮╭─ iPhone 17 ─────────── ⌂ ⟳ ⎙ ✕ ╮
│                                           ││        ╭───────────────╮        │
│ > Built and installed. The login screen   ││        │ 9:41      ▂▄▆ │        │
│   now remembers the last machine.         ││        │               │        │
│                                           ││        │  Machines     │        │
│   Have a look in the simulator.           ││        │  ● mac1       │        │
│                                           ││        │  ● devbox     │        │
│                                           ││        │  ○ mac2       │        │
│                                           ││        │               │        │
│ ( ● Desktop build )  ( ▯ iPhone 17 )      ││        ╰───────────────╯        │
╰───────────────────────────────────────────╯╰──────────────────────────────────╯
```

This also prepares the ground for [`Plans/shelbi-remote.md`](shelbi-remote.md): workers building that app could run it, look at it and use it.

## How it behaves

### The pill

- It sits in the same row as the jobs, after them: a phone icon and the device's name.
- It belongs to the pane that started the simulator, by the same rules as a job: the orchestrator, a worker on its issue, or a split pane.
- **Click** opens it in a new pane on the right of its own pane. If it is already open in this window, that pane gets the focus. If there is no room for a split, a message says so.
- States: **starting** (pulsing), **running**, **failed** (red, and a click shows why).
- Right-click: Open, Take Screenshot, Stop.

### The pane

- The device's screen, scaled to fit, with its rounded corners. No drawn phone frame at first.
- Mouse: click to tap, drag to swipe, scroll to scroll. Option-drag pinches, as in Apple's Simulator.
- Keyboard: typing goes to the device while the pane has the focus. Shelbi's own shortcuts keep working. Paste puts your clipboard on the device.
- The header has Home, Rotate, Screenshot and Stop. The menu has light and dark, text size, and Open in Apple's own app.
- **Closing the pane doesn't stop the simulator.** The pill stays, and clicking it brings the pane back. A simulator with no pill gets one on the pane it was opened from.
- It splits, moves, zooms and is restored after a restart like any other pane.

### Setting it up

The first time you open or start a simulator, a short setup runs: it says what it found (Xcode, Android tools), offers to install `idb_companion`, and asks how many simulators may run at once on this machine, suggesting 2. Settings has the same choices afterward. An agent that starts one before setup gets a message saying to ask you, and doesn't pick the limit itself.

### Opening one yourself

The split menu gets a **Simulator ›** entry beside Shell, Editor, Runner and Agent. It lists this machine's iOS and Android devices, with those already running first. With no Xcode or Android tools installed, the entry is greyed out and says what is missing.

### From an agent or a terminal

```
shelbi sim list                          devices, and which are running
shelbi sim start "iPhone 17"             starts one, prints its id when ready
shelbi sim install s3 ./Build/App.app    install, then `launch` by bundle id
shelbi sim screenshot s3 out.png         see the screen
shelbi sim tap s3 120 340                also: swipe, type, button home
shelbi sim logs s3
shelbi sim stop s3
```

Workers are told about these in their instructions, as they are about jobs. An agent that can take a screenshot and tap can check its own work before handing it off.

## Rules

- **One owner at a time.** Two workers must not install over each other. `start` picks a device nobody is using, or makes a copy of it for this owner.
- **Shelbi only stops what it started.** A simulator you booted yourself is listed and can be viewed, but it is never shut down, erased or changed by cleanup.
- **It ends with its work.** When an issue leaves its workspace, simulators its worker started stop, and copies Shelbi made are deleted. Quitting a project stops that project's simulators. While an issue is in review its simulator stays, so you can look at it.
- **A limit per machine**, asked for when simulators are set up (2 is suggested). Each one uses gigabytes of memory, and our 16 GB and 7 GB machines are already tight. Past the limit, `start` refuses and says what is running.
- **No cost when nobody looks.** Screen capture stops when no pane shows it.

## What exists today

Checked in the code, with the pane and pill parts from the batch in review (#3116).

| Need | Today | Change |
|---|---|---|
| Who started it | `Job.started_by` and `started_in`, worked out in `job_route.rs` | Reuse as it is |
| Pills | `desktop/src/app_job_pills.rs`, jobs only | One row that takes jobs and simulators |
| Panes | `PaneContent` is `Main`, `Choosing` or `Session` | Add `Simulator` |
| Saved layouts | `panes.json` | The new kind, readable by an older Shelbi without losing the layout |
| Drawing live video | `desktop/src/platform/video.rs` already draws GPU frames in the app's own scene | Reuse on macOS, fed from a live stream |
| Long-lived processes | `shelbi __session`, one per terminal, outlives the app | The same shape for simulators |
| Other machines | `shelbi relay` services | Add a `simulator` service |

## Design

```
 desktop app                      the machine with the simulator
+-----------------+              +--------------------------------------------+
| Simulator pane  |  H.264 video | shelbi-sim host (one per simulator)        |
|  decode, draw   |<-------------|   |- iOS:     idb_companion -> CoreSimulator|
|  mouse, keys    |------------->|   `- Android: the emulator, over gRPC      |
+-----------------+  input       +--------------------------------------------+
     local socket, or the relay          ^ started and tracked by the hub
```

**One small host process per simulator**, like a terminal session. It starts the device, owns the connection to it, sends video and takes input. Shelbi can restart without disturbing it. It is a separate program, `shelbi-sim`, so the video and device libraries it needs stay out of the CLI and hub.

**Always encoded video**, even on the same machine. One path then serves a local pane, a pane on another machine and, later, Shelbi Remote.

### iOS

Apple has no public way to embed a simulator. Every tool that does it uses Apple's private frameworks, which change between Xcode versions. In Xcode 27, Device Hub replaces the Simulator app and touch input moved to a new path.

| Way | For | Against |
|---|---|---|
| **`idb_companion`, from Meta (recommended)** | MIT licensed, released November 2026, gives H.264 video, touch and keys with no window. Others report it working on Xcode 27.2. They follow Apple's changes, not us | A helper to install |
| Our own helper on the private frameworks | Fastest, nothing to install. At least one open project shows it working on Xcode 27.2 | We fix it with every Xcode release |
| Record Apple's own window | Public APIs | Needs Screen Recording and Accessibility permission, and the window must stay open |
| `simctl` screenshots | Public and simple | A slide show, with no touch |

`simctl` still does the starting, stopping, installing and copying. If `idb_companion` doesn't support the installed Xcode, the pane falls back to screenshots and says why touch is off.

### Android

The emulator runs with no window. `shelbi-sim` reads its screen and sends input through the emulator's own gRPC interface, and makes the H.264 itself with the Mac's hardware encoder. In our measurements that used under half the CPU of scrcpy's server, which can only encode in software inside Android.

- Google marks this interface experimental, so it sits behind the same small backend interface as iOS.
- Shelbi always starts the emulator with a password on that interface. Without one, it is open to the whole network.
- It needs emulator 37.2.12 or later. Earlier ones can crash on Apple Silicon.
- scrcpy's server stays the likely choice for real phones, and maybe for Linux.

On Linux it needs `/dev/kvm` and a machine that isn't itself a VM. How to make the video there isn't settled, so Linux gets its own short measurement.

### Where it works

| | macOS | Linux | Windows |
|---|---|---|---|
| Run an iOS simulator | Yes, with Xcode | No | No |
| Run an Android emulator | Yes, on Apple Silicon | Later, with KVM | Later |
| Show it in the desktop app | Yes | Screenshots first, video later | Screenshots first, video later |
| Show it in the terminal app | Listed with its state, can be stopped, not drawn | Same | Same |

### On another machine

Many of our workers run on another Mac. A pill for a worker's simulator there works the same from your desk: the host process runs on that machine and its video comes back over the relay, on the SSH connection Shelbi already has. Nothing opens a port. Quality drops before delay grows, so touch stays usable on a slow link.

## Phases

Issues are filed once this plan is approved.

### 0. Prove it

- [x] `sim-spike`: on Xcode 26 and 27, show an iOS simulator in a test pane through `idb_companion`, with touch and typing. Do the same for Android both ways. Measure delay from tap to picture, CPU, and memory. Target: under 100 ms locally and no CPU when hidden.

**Go or no-go here**, including `idb_companion` or our own helper.

### 1. Simulators without a picture

- [x] `simulator-panes` (the parent issue): `shelbi-sim`, its store, owners, limits, cleanup
- [x] `sim-cli`: `shelbi sim …` and the worker instructions
- [x] `sim-setup`: first-use setup and the Settings choices

Useful alone: agents can already run and check an app.

### 2. Panes and pills, on this Mac

- [x] `sim-pane`: the pane, video, mouse and keys, header controls, restore
- [x] `sim-pills`: pills beside jobs, click to open on the right, the Simulator menu entry

### 3. Other machines

- [x] `sim-relay`: start, show and use a simulator on another machine
- [x] `sim-remote-window`: the same in a remote project's window

### 4. Android

Its own issue, not part of `simulator-panes`. It starts after the iOS work is on `main`, so iOS ships first.

- [x] `sim-android-spike`: measure both ways of showing an Android emulator on a Mac
- [x] `sim-android`: the same through the emulator, on macOS
- [ ] Android on Linux: measure first, then build

### 5. Later

- [ ] Video on Linux and Windows desktops
- [ ] Record a clip for a review or the Changelog
- [ ] Real phones on a cable
- [ ] Watching a simulator from Shelbi Remote

## Testing

- The host runs against a fake device in CI, on Linux: owners, limits, cleanup, restarts, reconnects.
- Tests that need a real simulator run on our Macs, only on devices the test made, and never on one that is already running.
- Screenshots of the pane and pills in light and dark, through the desktop's existing offscreen checks.

## Risks

| Risk | Answer |
|---|---|
| A new Xcode breaks video or touch | `idb_companion` as the maintained layer, a pinned version, a clear message and the screenshot fallback |
| Memory on our smaller machines | The limit, stopping with the issue, a warning before starting past what is free |
| Something stops a simulator you were using | Only devices Shelbi started are ever stopped, with a test for it |
| Copies of devices fill the disk | Made only when needed, deleted with the issue, counted in `shelbi sim list` |

## What the spike changed (2026-12-29)

`idb_companion` 1.8.0 works on Xcode 27.2 and 26.2 with no window open. A tap reached a frame ready to draw in about 30 ms, and it uses no CPU when nobody watches. The details are in [`Research/simulator-panes-spike.md`](../Research/simulator-panes-spike.md).

- `shelbi-sim` is the companion's only client and always stops its streams.
- Paste types the text instead, because iOS asks for a permission that never shows. Emoji are open.
- Option-drag sends a finished pinch, not a live one.
- Some strong colors are slightly off on Xcode 27.2 until `idb` is fixed.
- Supported on Apple Silicon with macOS 15 and Xcode 26 or later. Screenshots elsewhere.
- One simulator used 3 to 5 GB, so setup suggests 1 on a Mac with 16 GB or less and 2 above that.
- Android is a **go** on macOS, through the emulator's gRPC interface. A tap took about 50 ms.
- Android can paste anything, including emoji, and can pinch live.
- One Android emulator needs about 4 GB of memory and 2.3 GB of disk, so the suggested limits hold. It uses a little CPU even when idle.
- Shelbi keeps the Android devices it makes in its own folder, away from yours.

## Decisions (John, 2026-12-29)

1. **Simulators come before Shelbi Remote.**
2. **Shelbi may offer to install `idb_companion`** when it is first needed.
3. **An issue in review keeps its simulator running** until it is accepted or sent back.
4. **The limit is asked for when the user sets the feature up**, with 2 suggested. It can be changed later in Settings.
5. **Clicking a pill whose simulator is already open focuses its pane.**
6. **Android ships separately from iOS.** `sim-android` is its own issue against `main`, and until it lands the setup doesn't mention Android tools.

## Sources

- [idb](https://github.com/facebook/idb) and its [releases](https://github.com/facebook/idb/releases), [a comparison of simulator tools](https://github.com/v-murygin/mooring/issues/26), [a project drawing the simulator directly on Xcode 27.2](https://github.com/Krishnapthm/canopy/pull/18)
- [Android emulator command line](https://developer.android.com/studio/run/emulator-commandline), [acceleration](https://developer.android.com/studio/run/emulator-acceleration), [gRPC interface](https://android.googlesource.com/platform/tools/base/+/studio-master-dev/emulator/proto/emulator_controller.proto)
- The scrcpy details are from general knowledge and are checked in phase 0.
- Related plans: [`Plans/split-panes.md`](split-panes.md), [`Plans/shelbi-remote.md`](shelbi-remote.md)
