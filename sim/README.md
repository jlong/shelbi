# shelbi-sim

`shelbi-sim` runs one simulator: an iOS one, or an Android emulator. Shelbi launches one for each simulator it
starts, and it outlives the app and the hub, as a session does. It starts the
device, owns the only connection to it, and shares its screen and its touch
with any number of clients over a local socket.

It is its **own Cargo workspace**, as `desktop/` is, so its gRPC and async
libraries stay out of the CLI, the hub and the root `Cargo.lock`. No root
`--workspace` command builds it.

```sh
cd sim
cargo build
cargo clippy --all-targets -- -D warnings
cargo test
```

`scripts/install.sh` and the macOS releases put it beside `shelbi`, which looks
for it there; other systems don't get it. See "`shelbi-sim`" in
`docs/release.md`. To use a build of your own, set `SHELBI_SIM` to its path.

No `protoc` is needed: `build.rs` compiles the files in `proto/` itself.

## Who does what

| Where | What |
| --- | --- |
| `crates/shelbi-state/src/simulators.rs` | The store, `~/.shelbi/simulators/simulators.json`: which simulators there are, their devices, and who started them |
| `crates/shelbi-orchestrator/src/simulators.rs` | The hub's side: the limit, who gets which device, and ending a simulator with its issue or project |
| `crates/shelbi-proto/src/sim.rs` | What a client and a host say to each other |
| `sim/` | The host, and everything that touches a device |

`shelbi sim` (`crates/shelbi-cli/src/commands/sim.rs`) is the way in for agents
and people: starting and stopping go through the store as above, the screen and
touches through the host's socket (`shelbi_orchestrator::sim_client`), and
installing, opening an app and the log through `shelbi-sim install`, `launch`
and `logs`. A worker changes only the simulators it started
(`simulators::Caller`); anyone may look.

The hub never runs a device tool. It asks `shelbi-sim devices` what there is,
writes down a claim, and launches `shelbi-sim host <id>`. To end one it marks the
entry `stopping`. The host sees that within half a second, lets the device go,
and removes the entry. If the host is gone, the hub launches `shelbi-sim cleanup
<id>` to do the same.

## Whose device it is

Only `src/teardown.rs` stops or deletes a device, and it goes by two things in
the store, each written down as soon as it is true:

- `made`: Shelbi made this device, under exactly this name. Only such a device
  is ever deleted. It is found by that name or its id, also when it can't be used
  any more.
- `boot`: Shelbi started the device, and this is what that run of it looks like
  (the process id and start time of its `launchd_sim`). A device Shelbi didn't
  make is shut down only while it is still in that run.

An Android device that no simulator has any more was left behind, and goes with
the next Android simulator that starts. It is known by the folder it is in, which
is only Shelbi's, and by its name.

When in doubt, the device is left as it is. For instance, a host killed in the
moment between starting a device that was already there and writing that down
leaves it running.

## Watching and touching

The screen is captured once, however many watch it, and not at all while nobody
does. It is captured anew when someone joins or falls behind, because only a new
capture starts with a picture that can be decoded by itself.

Text a device's keyboard can't type (emoji) is refused before any of it is
typed, and idb says where. The host takes that character out, sends the rest
again, and answers with what it left out.

Input goes through one queue. The device has one way in, which is opened for each
gesture and closed after it: closing is when the device says whether it took it.
While a finger is down, everyone else waits.

Light and dark appearance and the text size are settings, not gestures: the
host sets them with `simctl ui` or `adb`, in the same queue, and they work where
touch doesn't.

## iOS

`simctl` lists, makes, starts and stops devices. Live video, touch and typing go
through [`idb_companion`](https://github.com/facebook/idb) 1.8.0, which the host
runs as its own child. That needs Apple Silicon, macOS 15 or later and Xcode 26
or later. Anything else gets a screenshot about once a second and no touch, and
the simulator's status says why.

The companion is found at `$SHELBI_IDB_COMPANION`, or else at
`simulators: idb_companion:` in `~/.shelbi/config.yaml`. Keep its `Resources`
folder beside it.

A device Shelbi made is let go also when its runtime has been removed meanwhile:
`simctl` still lists it, as unavailable, and still deletes it.

`proto/idb.proto` is cut from idb's own (MIT, see `proto/LICENSE`). `build.rs`
puts that license and those of the crates in the program, and `shelbi-sim
licenses` prints them.

## Android

On a Mac with Apple Silicon. Linux needs its own measurements first. The numbers
behind these rules are in the project's docs, `Research/simulator-panes-spike.md`.

| File in `src/backend/android/` | What |
| --- | --- |
| `sdk.rs` | Finds the Android SDK and says what is missing. Never installs anything or accepts a license |
| `avd.rs` | Makes and deletes devices, by writing their two files |
| `run.rs` | Starts and ends the emulator, and knows a run again |
| `emulator.rs`, `video.rs`, `encode.rs` | Its gRPC interface: touch, keys, the screen in shared memory, and VideoToolbox's H.264 |
| `adb.rs`, `apk.rs` | Apps, settings and the log |

- **Everything of Shelbi's is in `~/.shelbi/simulators/android/`**: the devices,
  the tools' own settings and temporary files, and which emulator runs what. The
  user's devices are read to list them and never opened: a start always makes a
  copy. Only a device in that folder can be started, ended or deleted.
- **A device is let go by its files**, and not by what can be listed: its system
  image may have been uninstalled while it ran, or the whole SDK.
- **The emulator always gets** `-gpu host` (a moving screen costs six cores
  without it), `-grpc-use-token` (without it anyone on the network controls the
  device) and `-idle-grpc-timeout`, with a small call every 5 seconds. A host that
  dies takes its emulator with it a minute later.
- **`adb` is a server of our own**, on a port of its own. The one on 5037 is
  Android Studio's, and is never asked or stopped.
- **Pictures**: the newest is encoded and any older one is dropped, never queued.
  An encoder is kept ready, so the first picture is quick.
- **Turned**, the emulator's touch stays on the upright screen, so the host
  converts each position. It offers 0, 90 and 270 degrees.
- **Typing** goes letter by letter with a pause: the device drops keys that come
  faster. Text its keyboard hasn't got, and long text, is put on its clipboard
  and pasted.
- Google calls the `emulator` command deprecated in favor of `android emulator`,
  which can't be given the options above. Shelbi runs the SDK's `emulator`, and
  looks for `android` only to say how to install what is missing.

`proto/emulator_controller.proto` is the one the emulator comes with (Apache 2.0,
see `proto/LICENSE-APACHE`). `shelbi-sim licenses` prints that license too.

## Tests

`tests/` runs the hub's side against real hosts over pretend devices
(`shelbi-sim-fake`, `src/backend/fake.rs`), on Linux as well as on a Mac.
`tests/android.rs` runs the real Android code over a pretend SDK, whose emulator
is the test program itself. It needs a Mac with Apple Silicon.

`tests/real.rs` runs all of it on a real simulator. It makes a device of its own
and touches no other:

```sh
SHELBI_IDB_COMPANION=/path/to/idb_companion cargo test --test real -- --ignored --nocapture
```

`tests/real_android.rs` does the same on a real Android emulator:

```sh
cargo test --test real_android -- --ignored --nocapture
```
