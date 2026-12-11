# Machine switcher (`machine-switcher`)

One desktop window moves between this Mac and the remote machines Shelbi is
connected to. The plan, with the audit, every decision and the failure
catalog, is `Plans/desktop-machine-switcher.md` in the project docs
(`shelbi docs read "Plans/desktop-machine-switcher.md"`). The work lands on
`jlong/machine-switcher`, one squash-merged commit per subtask:

| Subtask | State |
|---|---|
| `ms-model` | Landed (below) |
| `ms-listing-open` | |
| `ms-registry` | |
| `ms-window-machine` | |
| `ms-machine-scope` | |
| `ms-switcher-ui` | |
| `ms-machine-screens` | |
| `ms-new-tab-machines` | |
| `ms-command` | |
| `ms-qa` | |

## `ms-model`: machine status model, recent machines, error classification

Toolkit-free groundwork in `shelbi-app`; nothing visible changes yet.

### What landed

- **`shelbi_app::launch::machines`** (new, `crates/shelbi-app/src/launch/machines.rs`):
  - `MachineId` (`Local` | `Host(String)`, the host keyed exactly as
    `HostLink::shared` keys it), `MachineId::from_host` / `host()` for the
    saved `Option<String>`.
  - `MachineStatus` (`Recent`, `Connecting`, `Connected`, `Reconnecting`,
    `Error(MachineError)`), `MachineError` (plan 2.2), `Dot` (green, yellow,
    red, hollow) and `LOCAL_DOT` (green, always). `MachineStatus::spoken()`
    for accessibility labels ("reconnecting", "can't connect").
  - `MachineError::from_remote`: every `RemoteError` variant mapped by an
    exhaustive match (no wildcard); `MachineError::from_decision` for a
    listing whose decision is a fallback; `needs_user()` says which errors
    wait for their button. The module docs carry the full mapping table.
  - `MachineLife`: the pure per-machine state machine the registry
    (`ms-registry`) will drive, every call taking `now`. Single-flight
    `begin_connect` (returns an `Attempt`, or `None` to join the one in
    flight); `connected` / `failed` / `not_native` / `lost`; the 60s
    `RECONNECT_GRACE` (`tick`, `turns_red_at`); retry back-off 3s doubling to
    30s (`retry_delay`); `retries_on_its_own`; `woke`; `release`.
  - `WakeWatch`: a wake from sleep is the wall clock moving more than 10s
    further (or less far) than the monotonic clock between two ticks.
    `Clock` / `SystemClock`, and `ManualClock` under `test-support` (its
    `sleep` moves only the wall clock).
  - `local_name()` / `short_host_name()` (This Mac's short host name) and
    `MachineNames` (bare host, or full `user@host` when two listed hosts
    share a bare name).
- **Recent machines** (`launch/recent.rs`): `recent-remotes.json` gains a
  `machines` list beside `sessions`. `RecentRemotes::machines()` (union of
  that list and the sessions' hosts, newest first, one per host string,
  capped at `MAX_RECENT_MACHINES` = 8 apart from the sessions' cap),
  `remember_machine`, `forget_machine` (drops the machine and every session
  on it). Saving sessions keeps the machines and back: the file is read and
  written whole.
- **Relay exit 127 is `NoShelbi`** (`launch/ssh.rs` `classify_relay_failure`,
  used by `launch/link.rs`): the relay script's "Shelbi isn't installed"
  exit used to surface as `Unreachable`. 127 is the far shell's (ssh's own
  failures exit 255); with the status lost to a signal, the script's stderr
  line still says it. `NO_SHELBI_EXIT` names the code in both scripts.

### Decisions

- **The full `RemoteError` stays with the status** (`MachineLife::cause`)
  instead of growing `MachineError` variants: the machine screens need ssh's
  reason and the sign-in line, and the plan's `MachineError` shape is kept.
- **Which errors wait for the user** (red at once, no retry on its own, a
  wake doesn't probe): `SignIn { asked: true }`, `HostKey`, `NoShelbi`,
  `NotNative`, `Changed`, `DaemonStopped`. The others (`Unreachable`,
  `SignIn { asked: false }`, `Failed`) are a link coming and going: yellow
  within the grace, then red with their own error while still retrying.
  This is stricter than today's `RemoteWindow::refusal`, which also retried
  `HostKey` and `NoShelbi` silently: a changed host key is shown at once, and
  neither heals without the user.
- **A first connect** (not up since this hold began) is red at once with no
  retry loop (catalog row 1). After a `release` (Disconnect), the next
  connect is a first connect again.
- **Grace runs on the monotonic clock**, so time asleep doesn't count
  against it. A wake gives a machine that was retrying on its own a fresh
  grace and back-off (the network after a wake is a new one), so a machine
  red before the sleep is yellow again while the probe runs.
- **Stale results are dropped**: an `Attempt` from before a `release` changes
  nothing (`connected` returns `false`, and the caller drops the link it
  got), so a connect landing after a Disconnect never holds the machine
  again. Plan row 11 (switching away while connecting) is the registry's
  call: if it releases the never-connected machine, the late connect is
  dropped; if it keeps it held, the connect turns it green.
- **`InvalidHost` maps to `Failed`** with its message: the plan's
  `MachineError` has no variant for it, and a stored host can't normally be
  invalid.
- **This Mac's name is the first label** of the host name (`hostname -s`),
  which covers the plan's "`.local` dropped" and also shortens
  `mac1.example.com`; an IP address is kept whole.
- **Disambiguation compares bare names case-insensitively** (host names are)
  and only against the hosts listed together; a remote whose bare name
  equals This Mac's isn't renamed (the menu's headers tell them apart).
- **An older build that saves the recents file drops `machines`** (its
  struct only knows `sessions`). Machines with sessions come back from them;
  one with no session (a native connect) is lost on such a downgrade.

### Verified

- `cargo test -p shelbi-app` (new: 22 in `launch::machines`, 9 in
  `launch::recent`, 2 in `launch::ssh`, 1 in `launch::link`), `cargo clippy
  -p shelbi-app --all-targets -- -D warnings`, `cargo check --workspace
  --locked` with `Cargo.lock` unchanged.
- Desktop (`desktop/`): `cargo build`, `cargo clippy --all-targets -- -D
  warnings`, `cargo test`.
- Catalog rows covered here: 5 (`classify_relay_exit_127_as_no_shelbi`,
  `a_relay_on_a_host_without_shelbi_is_no_shelbi`), 9 and 14 in the state
  machine (`a_dropped_link_is_yellow_then_red_after_the_grace`,
  `a_clock_jump_probes_every_held_link`), 23 (`two_aliases_are_two_machines`,
  `two_aliases_for_one_box_are_two_recent_machines`), 24
  (`recent_machines_derive_from_old_sessions`,
  `the_tui_loads_a_file_with_machines`), 25
  (`forget_machine_drops_its_sessions`).
