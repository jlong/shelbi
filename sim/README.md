# shelbi-sim

`shelbi-sim` runs one simulator. Shelbi launches one for each simulator it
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

No `protoc` is needed: `build.rs` compiles `proto/idb.proto` itself.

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
  is ever deleted.
- `boot`: Shelbi started the device, and this is what that run of it looks like
  (the process id and start time of its `launchd_sim`). A device Shelbi didn't
  make is shut down only while it is still in that run.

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
host sets them with `simctl ui`, in the same queue, and they work where touch
doesn't.

## iOS

`simctl` lists, makes, starts and stops devices. Live video, touch and typing go
through [`idb_companion`](https://github.com/facebook/idb) 1.8.0, which the host
runs as its own child. That needs Apple Silicon, macOS 15 or later and Xcode 26
or later. Anything else gets a screenshot about once a second and no touch, and
the simulator's status says why.

The companion is found at `$SHELBI_IDB_COMPANION`, or else at
`simulators: idb_companion:` in `~/.shelbi/config.yaml`. Keep its `Resources`
folder beside it.

`proto/idb.proto` is cut from idb's own (MIT, see `proto/LICENSE`).

## Tests

`tests/` runs the hub's side against real hosts over pretend devices
(`shelbi-sim-fake`, `src/backend/fake.rs`), on Linux as well as on a Mac.

`tests/real.rs` runs all of it on a real simulator. It makes a device of its own
and touches no other:

```sh
SHELBI_IDB_COMPANION=/path/to/idb_companion cargo test --test real -- --ignored --nocapture
```
