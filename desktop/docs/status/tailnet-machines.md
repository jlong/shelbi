# Tailnet machines

Status, picker, setup and Tailscale SSH for machines on a tailnet. The plan is
`docs:Plans/tailnet-machines.md` (revision 2). Each `tn-*` subtask adds its
section here: what landed, its decisions, and what was verified.

| Subtask | What | State |
|---|---|---|
| `tn-relay-reason` | An unreachable machine says why, with or without Tailscale | Landed on `main` on its own (#2791) |
| `tn-probe` | Find, run and read Tailscale's status | Landed |
| `tn-setting` | The setting and the Shelbi tag, in both clients and the CLI | Landed |
| `tn-client-words` | Offline in both clients' Machines views and Settings, and the feed's machine rows | Landed |
| `tn-switcher` | The desktop app says a machine is offline, and reconnects when it's back | Landed |
| `tn-picker-model` | The machines a picker offers, and the host each one fills in | Landed |
| `tn-setup-core` | The remote installer finished | Landed |
| `tn-setup-ui` | Set Up, Install Shelbi and Update, in both clients | Landed |
| `tn-daemon` | Poll it in the daemon, and record machines going offline and coming back | Landed |
| `tn-picker-tui` | Ctrl+T in the TUI's Add machine form and Connect dialog | Landed |
| `tn-cli-words` | The CLI says offline, idle counts leave it out, and the dispatch rule | Landed |
| `tn-picker-desktop` | The desktop app's Tailnet button and menu, and the New tab's "On your tailnet" | Landed |
| `tn-relays` | Leave an offline machine alone, try it every 5 minutes, and pick it up when it returns | Landed |
| `tn-ping` | What a failed connection's error is followed by, and Remotes in `shelbi doctor` | Landed |
| `tn-qa-ab` | Parts A and B on real machines, what that fixed, and the docs | Landed, with the checks under "Not checked" left |
| `tn-ssh-connect` | Sign in with Tailscale SSH, and change how without cutting off a worker | Landed. Nothing turns it on yet |
| `tn-ssh-enable` | Turn a machine's Tailscale SSH server on or off, with an undo the machine runs itself, and the policy rule | Landed |
| `tn-ssh-ui` | The switch, each machine's choice, and the dialog that asks first, in both clients and the CLI | Landed. Nothing was turned on at a real machine yet |
| `tn-merge-main` | Current `main` (`de95918c`) in the umbrella, and what that changed here | Landed |
| `tn-qa-c` | Part C on real machines, what that fixed, and the docs | Landed, with the checks under "Not checked" left |
| `tailscale-ssh-live-qa` | Turning Tailscale SSH on and off for real, on a throwaway container, and what that fixed | Landed. The approval steps can't run on this tailnet |

## tn-relay-reason

The hub threw away its relay's stderr, so every outage read ``relay to
`devbox` is unreachable``. Now the relay's last line is the reason.

### What landed

- **`crates/shelbi-ssh/src/failure.rs`.** `StderrTail` keeps the last 4 KB of a
  child's stderr. `classify_failure(code, stderr)` is the pure sort from the
  plan's section 9, step 1: `FailedPart::Ssh`, `SignIn` or `Shelbi`, plus the
  exit code and the last line. `tn-ping` reuses it. `last_line` makes that line
  fit a table cell: no `ssh: connect to host … port …:`, color codes or final
  period, at most 200 characters.
- **The hub's relay** (`remote_session.rs`) keeps its child's stderr and exit
  code. `Liveness::Unreachable`, and so `shelbi workspace list`, reads ``relay
  to `devbox`: Connection refused``. Opening a remote workspace, and errors
  from sending to one, carry the same line.
- **The Machines views** (both clients, and Settings ▸ Workspaces) show the
  same kind of line from their own probe. The TUI's 40 characters used to end
  at "ssh: connect to host devbox port 22: Co…".
- **The desktop's own link** (`launch/link.rs`) keeps its stderr with
  `StderrTail` too. Its messages didn't change.

### Decisions

- **Silence still reads as it did:** ``relay to `devbox` is unreachable``. The
  same goes for a relay that was working and went quiet while its `ssh` still
  runs: whatever it printed earlier isn't why.
- **"SSH to devbox works, but Shelbi's connection to it didn't start: …"** is
  shown when opening a remote workspace, and only when the far side's own exit
  code came back, which proves SSH worked. A blank 255 or a `mux_client` error
  counts as Shelbi's failure (`FailedPart::Shelbi`) but makes no claim about
  SSH. The plan's plain `ssh <host> true`, which settles it, is `tn-ping`'s.
- **The sort is not `classify_mux_failure`.** That one asks whether a fresh
  connection is worth a try, so it also takes "Connection closed by remote
  host" and a broken pipe. Here those are SSH's.
- **The Machines views still probe with `ssh <host> true`.** A machine where
  SSH works but the relay doesn't start reads as reachable there, as before.
  `shelbi workspace list` is where that failure shows.
- **A broken pipe on the channel counts as a dead relay.** An `ssh` that exits
  at once can be written to before its output is seen to end. It used to read
  as "relay to … failed: io error: Broken pipe", with no reconnect.

### Verified

- Failure catalog rows 34 (`a_relay_failure_never_blames_ssh`) and 35
  (`a_broken_master_is_shelbis_failure`), and the relay path through a local
  stand-in: refused, timed out, exit 127, silent, a flood of output, a stderr
  held open by a leftover ControlMaster.
- By hand, in a sandbox root, the installed 0.17.0 against this build: `shelbi
  workspace list` with a real `ssh` to a name that doesn't resolve and a fake
  `ssh` for the rest, and the TUI's Machines view. The captures are in
  `~/.shelbi/projects/shelbi/scratch/tailnet-machines/tn-relay-reason/`.

## tn-probe: find, run and read Tailscale's status

Plan section 1, and the file in section 3. Nothing calls it yet, so nothing a
user sees changes. `tn-map` and `tn-daemon` build on it.

### The launch gate

Run on mac2 (standalone app, 1.106.4). The table is in plan section 1. Reading
the status with the app quit **turns the VPN connection back on**, so Shelbi
first connects to the app's local port and runs the CLI only when it answers.
With that check the VPN stayed off for the whole run. The App Store build is
untested and reads as no Tailscale. The Linux row wasn't run live.

### What landed

- **`shelbi_state::tailnet`**: `tailnet.json` (type, lock, atomic writes,
  freshness), `TailnetReader` (parses only a changed file), `read`,
  `refresh_if_due` (a poller), `refresh_if_older_than` (a picker, or a wake with
  zero), and `Refresh::wait` for how long to sleep next.
  - `tailnet/cli.rs` finds the CLI, checks that running it is harmless, and runs
    it: stdin closed, killed with its process group at 5 seconds or 16 MB.
  - `tailnet/status.rs` reads the JSON field by field. A missing or retyped
    field is absent, never an error.
- **Config**: the `tailscale:` block (`TailscaleConfig`: `enabled`, `ssh`,
  `tag`, each written only when it isn't the default) and `tools.tailscale`.
- **Test guard**: a test binary, and a debug `shelbi` whose home is in the temp
  directory (one a test spawned), finds only a `tools.tailscale` inside its own
  home. The runner refuses anything else.
- **Fixtures** in `crates/shelbi-state/tests/fixtures/tailnet/`. Its README says
  which were captured and which were written by hand.

### Decisions

- **`LastSeen` is settled before it's published.** At first Tailscale
  rounds it to the nearest 10 minutes, so it can be up to 5 in the future. `last_seen` is never later than
  the first check that found the machine offline.
- **Two locks.** The run holds `tailnet-refresh.lock`, and `tailnet.lock` is held
  only for a write, so a stamp never waits 5 seconds for `tailscale`.
- **Peers carry `tailscale` and `last_seen`** instead of `online`, which can't
  say unknown.
- **`Refresh::NotFound` and `Off` leave nothing behind**, not even a lock file.
- **An unreadable `config.yaml` counts as off**, since it might say off.
- **`tools.tailscale`'s directory stays off the `PATH`.** It can be the Mac
  app's own, where running `tailscale` would start the app.

### Verified

- Failure catalog rows 1, 2, 7, 8, 15, 16, 17 and 36, under the plan's test names
  where they apply at this level. `no_tailscale_changes_nothing` covers the file
  and the runner here; each surface adds its own.
- `two_processes_refreshing_together_run_it_once` starts three more processes.
- The guard's port check was run on mac2 as a shell script with the same steps.
  The Rust version is tested against a fake app bundle and a local port.

### Left for later

- Capture a real `needs_login`, and `stopped` with peers, from a throwaway
  `tailscaled`. Both fixtures are written by hand for now.
- The gate for the App Store build and for Linux (`tn-qa`).

## tn-setup-core: finish the installer

Plan section 8, and rows 24 and 25 of the failure catalog. Plain SSH only:
nothing here knows about Tailscale. The buttons and the checklist are
`tn-setup-ui`'s.

### What landed

- **The new binary must run before it's put in place** (`machine.rs`). The three
  install scripts (the machine's own download, a release the hub fetched, the
  hub's own binary) share one opening and one ending. They stage the binary in a
  scratch directory inside `~/.shelbi/bin`, run it with `--version`, and rename
  it over the target only when it reports a version this hub can use. Anything
  else is `SetupError::WontRun`, with the first line of the machine's error and
  whether a previous copy is still there. Setup no longer assumes the hub's
  version when the binary says nothing.
- **An unreleased hub copies itself.** A 404 for the release, heard by the
  machine or by the hub, is now different from having no network. The hub then
  sends its own binary (`HubFetch::own_binary`, gzipped over stdin) to a machine
  with the same OS and CPU; any other machine gets `SetupError::NoRelease`. In
  the desktop app "its own binary" is the CLI the app found
  (`shelbi_state::hub_cli`), never the app.
- **Updating the managed copy.** An older copy in `~/.shelbi/bin` is updated, and
  the result says from which version. A newer one is never replaced
  (`SetupError::ManagedNewer`: update this computer). A `shelbi` on the `PATH` is
  never touched, older or newer. `RemoteReport::install_kind` says which of
  Install or Update applies, and the forms' `Report::updates_from` carries it.
- **One wording.** `SetupError::message(host)` is what both the CLI and the forms
  show: what failed, whether anything changed, what to do next. `retry_helps`
  says whether to offer it again.
- **Help for the machine's own OS.** The check also reads the distro, the login
  shell and the agent CLIs, so its messages name the Git package command, the
  Command Line Tools on a Mac, the file to add Git's folder to `PATH` in, and
  where to clone the project. A refused connection says how to turn on SSH, for
  the OS given as a hint (`Os::from_hint` reads Tailscale's names) or for both.
  With no agent CLI the machine is still ready, with a note
  (`Report::notes`, shown after the rest in both clients).

### Decisions

- **The old copy is kept rather than put back.** The plan says to check the
  installed binary and restore the old one if it doesn't run. Checking the staged
  binary first gives the same result with no moment when the machine has a broken
  `shelbi`, including when the connection drops. So the message ends "The previous
  version was kept." instead of "was put back."
- **A 404 is read from curl's message, not its exit code.** The documented code is
  22, but macOS's curl exits 56 for a 404 over HTTP/2.
- **Linux on ARM keeps its own message.** The plan's table says "Same message" as
  an unreleased build, but a released hub isn't a development build, so it still
  says that no CLI is published for that platform.
- **On a Mac without the Command Line Tools `/usr/bin/git` is never run.** The stub
  opens a dialog on that Mac, so the check asks `xcode-select -p` first.
- **The agent note appears only when none is found.** The check doesn't know which
  one the project uses, and naming each missing one would nag people who use one.
- **The wire shape only grew.** `Report::notes` and `Report::updates_from` default
  when an older hub doesn't send them.

### For `tn-setup-ui`

`install_kind` / `updates_from` pick the button (Install Shelbi, or Update). The
messages name no button now (`tn-setup-ui`). A picked peer's OS goes to
`Readiness::connection_message` as its hint; the forms' `report` passes none yet.

### Verified

- Root clippy clean; tests for `shelbi-state`, `shelbi-app`,
  `shelbi-orchestrator`, `shelbi-tui` and `shelbi`: all pass but
  `a_signalled_session_records_the_signal_and_its_sender`, which fails on a Mac
  whose `/bin/sh` is bash (the sender reads `/bin/bash`) and isn't touched here.
  Desktop build, clippy and tests pass.
- Rows 24 and 25 (`an_install_that_cannot_run_is_rolled_back`,
  `a_dev_hub_copies_itself`), each failure line, and an untouched `PATH` install.
  The install scripts also run for real in `/bin/sh` under a temp home, with
  stand-ins for `uname` and `curl`.
- On devbox (Ubuntu), under a throwaway `HOME` that was then removed: a real
  install of 0.17.0 and a real 404, with both curl and wget. Its own
  `~/.shelbi/bin/shelbi` was unchanged. The check script ran there and on this Mac.
- **Not checked live:** mac2 didn't answer SSH (timed out), so a Mac over SSH, a Mac
  without the Command Line Tools, an old-glibc Linux and a development hub copying
  itself to another machine are covered by tests only. They are for `tn-qa`.
- Before and after captures of the install failure and a missing checkout:
  `~/.shelbi/projects/shelbi/scratch/tailnet-machines/tn-setup-core/`.

## tn-map: hosts, evidence and words

Plan sections 2 and 4. Still nothing a user sees: `tn-daemon` polls, and the
`words` and `switcher` subtasks show it.

### What landed

- **Mapping** (`tailnet/hosts.rs`). A refresh works out which tailnet machine
  each host in use is, and fills `hosts` in `tailnet.json`. The hosts are the SSH
  machines of every registered project plus `recent-remotes.json`
  (`hosts_in_use`).
  - `ssh -G` runs for a new host, every hour, and when the SSH config (or a file
    it includes) or the tailnet changes. A name is looked up every 10 minutes.
  - `refresh_after_wake` reads the status at once and redoes the mapping.
- **Evidence.** `note_answer(host)` stamps `last_ssh_ok`. Call it on every
  answer: it writes at most every 20 seconds, and does nothing without Tailscale
  or for a host that isn't a tailnet machine.
- **The verdict** (`tailnet/state.rs`). `machine_state(file, host, failure, now)`
  gives `Reachable`, `Offline`, `Unreachable` or `Unknown`. `Offline` and
  `Unreachable` carry their sentences, and `ago` is the shared age wording.

### Decisions

- **What `ssh -G` and the resolver said is kept in the file** (`routes`), not in
  a process's memory, so `Match exec` doesn't run again for every process that
  refreshes.
- **Nothing is asked while Tailscale is stopped or this machine is off the
  tailnet.** A wake in that state is made up for once it's back.
- **A failed `ssh -G` or lookup waits 10 minutes** and keeps the last answer. A
  new SSH config or another tailnet's answer never falls back to the old one.
- **An answer newer than Tailscale's "last seen" is always written,** even within
  the 20 seconds. Otherwise a machine that just answered would read as offline.
- **Rule 1 comes before the caller's own failure, as the plan says.** For up to a
  minute after a machine dies, `machine_state` can say `Reachable` to a caller
  whose attempt just failed. That caller shows its own error.
- **The rename line shows only when SSH didn't connect,** and gives the new name
  in the form the old one had, short or full.
- **`Failure` is this module's own type.** `shelbi-state` can't see
  `shelbi_ssh::failure`, so whoever has both converts one to the other.
- **In a test, `ssh -G` reads `ssh_config` in the test's own home,** never the
  user's config.

### Verified

- Failure catalog rows 4, 5, 10 to 14, 21 and 42, under the plan's test names.
  For row 4 that covers the shared function; `tn-switcher` adds the app's link.
- `hosts_map_as_in_the_plan` is section 2's table. The `Match exec` tests run a
  real `ssh -G`.
- By hand on mac1, in a throwaway home: `devbox`, `jlong@devbox` and `mac2` read
  online, `ohmacky` offline, and `github.com`, a LAN address and an unknown name
  weren't mapped. The first refresh took 4.1 seconds, mostly the login shell that
  finds the CLI, and the next 0.14.

## tn-setting: the Tailscale group

Plan sections 5 (wireframe) and 6. The first part of the feature a user sees.

### What landed

- **One model** (`shelbi_app::settings::tailscale`): the group's words, the look
  for Tailscale (`read`, and `Watch` for when), and `Group`, how it shows. The
  two settings are fields of the General page's own form and saves.
- **Settings ▸ General**, in both clients, after Tools and Notifications: the
  switch, and the Shelbi tag while it's on and Tailscale is running. One line
  stands for the group when Tailscale isn't found (switch dimmed) or isn't
  running (switch usable).
- **Settings ▸ Workspaces** points there while this computer uses Tailscale,
  except for a project on another machine.
- **`shelbi tailscale`**, with `on`, `off` and `tag`. It's left out of
  `shelbi --help` for everyone.
- **`shelbi config lint`** warns about a tag no machine can have
  (`CONFIG_TAILSCALE_TAG`). The block's keys and types were checked already.
- **The site's global configuration page** documents `tailscale:` and `tools:`.

### Decisions

- **The desktop's Settings opens with no project**: over the New tab, a shell's
  tab, a machine's screen or the chooser, with the Global pages alone. Before,
  ⌘, there changed the route and drew nothing. Picking a tab leaves it.
- **Nothing shows until the first look lands**, so the group never flashes the
  wrong state. Settings looks again when it opens, after a change, and as often
  as the reading says.
- **With the setting off, a look runs nothing.** It only checks whether there's a
  file to run, so the switch can say "not found".
- **A bad tag stays typed, with why, and isn't saved.** `my-devices` is saved as
  `tag:my-devices`, and an empty field is the default.
- **A Mac App Store Tailscale reads as "isn't running"**, as `tn-probe` left it.

### Verified

- **Off means off.** `test_support::CountingTailscale` is a `tailscale` that
  counts its runs. With the setting off it counted zero in the TUI's and the
  desktop's palette smoke tests, in every command `shelbi --help` lists
  (`tailscale_cli.rs`), and in a daemon left running for 12 seconds. The first
  three then turn the setting on and count one. The daemon has no such check,
  since nothing in it asks yet: that is `tn-daemon`'s to add.
- Each group state, a failed write and the tag in both clients. The desktop also
  with no project, and in a window with only a remote project.
- `shelbi --help` is the same with and without a CLI, and runs none.
- The full desktop suite, and the tests of `shelbi-state`, `shelbi-app`,
  `shelbi-tui` and `shelbi`. One of those fails on this Mac without this change
  too: `a_signalled_session_records_the_signal_and_its_sender`, where `/bin/sh`
  runs `bash`.
- By hand, in a sandbox root with a stand-in `tailscale`: the TUI's four states
  and `shelbi tailscale`. Captures, with the desktop's in Light and Dark:
  `~/.shelbi/projects/shelbi/scratch/tailnet-machines/tn-setting/`. The "before"
  images are an earlier capture of the same page. The real Tailscale was never
  run.

## tn-client-words: the Machines views and the activity feed

Plan section 4's client rows and "On the wire", section 11's events as the feed
shows them, and rows 1 and 43 of the failure catalog. Until `tn-daemon` polls,
nothing writes `tailnet.json`, so nothing a user sees changes yet.

### What landed

- **`Reachability::Unreachable` has an optional `offline`** (`MachineOffline`:
  when it was last seen, and whether its key expired). It's left off the wire when
  it isn't set. An older Shelbi shows "unreachable: offline · last seen 2h ago".
  `QUERY_PROTOCOL_VERSION` is still 1.
- **The probe asks first** (`probe_host_reachability`). A machine Tailscale says
  is offline is never tried over SSH. Otherwise SSH runs as before: an answer is
  noted for every other process (`note_answer`), and after a failure the verdict is
  asked again, in case the machine went offline meanwhile. A remote project's probe
  runs on that hub, so it reads that hub's file.
- **Machines view.** TUI: `● offline · last seen 2h ago`. Desktop: `● offline`,
  with "Last seen 2h ago" on the line under it. Red in both.
- **Settings ▸ Workspaces**, both clients: "Offline" with a red dot (red text in
  the TUI), and "Last seen 2h ago" under it. The desktop's tooltip says "Tailscale
  says it's offline." The machine form's status note and the workspace form's machine
  picker follow.
- **The feed** shows `[machine] devbox went offline · 1 issue in progress` and
  `[machine] devbox is back`, from one row in `shelbi_app::activity`.

### Decisions

- **An offline machine is asked about every 30 seconds** and never backs off,
  because asking costs no SSH. It's tried as soon as Tailscale says it's back. A
  machine that only fails SSH still backs off to 5 minutes, so one that goes offline
  late in that wait can read "unreachable" until the next check.
- **A verdict of "reachable" doesn't skip SSH.** Only "offline" does. The probe is
  what notices that a machine stopped answering.
- **When SSH fails, the views show its error as before.** The "devbox is online,
  but…" sentence isn't used here: the plan's table keeps "unreachable: \<reason\>".
  The one exception is a renamed machine, whose new name replaces the error (row 11).
- **The machine events are `SystemKind::Other`, not a new kind.** The kind is on the
  wire, and an older Shelbi can't read one it doesn't know: its whole feed would fail.
  It shows `[devbox] event went offline` instead.
- **The feed uses the event's own machine name**, so a machine the project doesn't
  declare reads the same.

### Verified

- Row 1: `no_tailscale_changes_nothing` (no file, setting off, stopped, logged out,
  an old file, a host that isn't mapped: the same answer as the plain probe for each
  outcome). Row 43: `an_older_hub_still_opens_natively`, with 0.17.0's type. The
  offline answer also crosses a real relay in `remote_source.rs`.
- The feed row in both clients, with a machine the project doesn't declare.
- The TUI by hand in a sandbox root, 0.17.0 against this build, with a hand-written
  `tailnet.json`, the two event lines and a fake `ssh` that times out: Machines,
  Settings ▸ Workspaces and the feed. 0.17.0 folded the two events into an unrelated
  "event migration (×4)" row.
- The desktop offscreen, Light and Dark: `SHELBI_VISUAL_ONLY=machines`
  (`machines-offline`, `activity-machine`) and `=workspaces`
  (`state-workspaces-offline`). Captures are in
  `~/.shelbi/projects/shelbi/scratch/tailnet-machines/tn-client-words/`.
- **Not checked live:** a real machine going offline, since nothing writes the file
  until `tn-daemon`. That is for `tn-qa`.

## tn-switcher: offline machines in the desktop app

Plan section 11, the app's half of section 3, and rows 4, 31 and 32. What a user
of the app sees when a machine is offline.

### What landed

- **The state** (`shelbi_app::launch::machines`). `MachineError::Offline` is an
  unreachable machine that Tailscale says is offline. `MachineLife::tailnet_says`
  takes Tailscale's answer. An offline machine skips the 60 seconds of yellow. The
  moment it's back, one that was connected is tried with a fresh grace and
  back-off, and a first connect that failed is tried once.
- **The registry** (`machine_registry.rs`). One loop for the app, every 3 seconds
  while it holds a machine or a New tab lists some. It notes which machines just
  answered, reads `tailnet.json`, and tells every held machine.
  - With no daemon running it also refreshes the status
    (`refresh_if_due`, or `refresh_after_wake`) and tries an offline machine every 5
    minutes. With one, the daemon does both.
  - The panes on an offline machine stop running `ssh` for their own reconnects
    (`HostLink::set_offline`).
- **Evidence.** A connect, a listing, a reconnect, and any failure that came from
  the far Shelbi stamp `last_ssh_ok`. So does a live link, but only when the relay
  was heard from in the last 3 seconds (`RelayLink::silent_for`).
- **What shows.** "Offline" in the switcher's menu, on held and recent machines,
  with "Last seen 2h ago on Tailscale" as its tooltip. The offline machine screen,
  and "It's online on your tailnet, but SSH didn't connect: …" on the can't-reach
  one. The New tab's rows, the palette's lines and the spoken labels.

### Decisions

- **`Offline` carries the whole `tailnet::Offline`,** not just `last_seen` as the plan
  writes it, so an expired key has its own words.
- **Only an unreachable machine becomes offline.** Every other failure (a refused
  sign-in, no Shelbi, a stopped daemon) came from the machine itself.
- **A machine that just dropped stays yellow until its last answer is a minute old,**
  unless Tailscale saw it later than that. That is `machine_state`'s rule 1, and
  every process follows it.
- **After a wake an offline machine is tried at once but stays red.** Nothing says
  yet that the try will work.
- **Try Now on a tab that was never connected connects for that tab,** so the window
  lands on its project.
- **Offline rows on the New tab keep Connect.** What the user asks for always runs.

### For later subtasks

- With a daemon running, only the daemon tries an offline machine in case Tailscale
  is wrong. Until `tn-daemon` lands, Try Now is the way there.
- `tn-ping` adds its diagnosis to the can't-reach screen, under `tailnet_line`.
- `MachineRegistry::show_machines` keeps the status current for a picker. Hold what it
  returns while the picker is open.

### Verified

- New tests in `shelbi-app`'s launch models, and in the desktop's machine,
  switcher, New tab and machine screen tests. They cover row 31 (the app's half,
  `every_process_agrees_on_a_machine`), row 32 (`without_a_daemon_one_window_polls`)
  and the plan's three named tests.
- The switcher, palette and New tab scenes in Light and Dark. Of the 86 frames the
  base also draws, without Tailscale, 84 are identical and the other two differ
  only in a spinner. Captures:
  `~/.shelbi/projects/shelbi/scratch/tailnet-machines/tn-switcher/`.
- Root clippy, and the tests of `shelbi-state`, `shelbi-client` and `shelbi-app`.
  The desktop build, clippy and full suite, with `tn-setting`'s counts of
  `tailscale` runs.
- **Not checked live:** a real machine going offline and coming back. Every test
  uses a stand-in host and status, so that is for `tn-qa`.

## tn-picker-model: the list and the host to fill

Plan section 7. Still nothing a user sees: `tn-picker-desktop` and
`tn-picker-tui` draw it.

### What landed

- **`shelbi_app::launch::tailnet_peers(project)`** gives the machines to offer,
  in order, each as a `TailnetPeer`: its name and OS, the `host` a pick fills in,
  whether that is one of the user's SSH aliases (`alias`), whether the project
  already has the machine (`added`), whether it has the Shelbi tag, and its
  state. `others_start` says where the "Other machines" heading goes, and
  `offline()` gives the shared wording.
- **`ProjectSource::tailnet_peers()`**, answered by the project's own machine,
  here or over the relay (the `tailnet_peers` query). An older far Shelbi answers
  `Unsupported`, which is an empty list. `QUERY_PROTOCOL_VERSION` is still 1, and
  the note in `wire.rs` now says when a new query needs no bump.
- **In `shelbi_state::tailnet`:** `ssh_aliases()` reads the concrete `Host` names
  from the SSH config and the files it includes, and `peers_of(hosts)` says which
  tailnet machine each host is, by the same `ssh -G` and resolver rules as a host
  in use.

### For the two pickers

- Connect dialog and New tab: `tailnet_peers(None)`. Add machine:
  `source.tailnet_peers()`. An empty list means no button, hint or heading.
- It refreshes the status itself when that is 20 seconds old, so call it on open
  and every `tailnet::POLL` while open, off the UI thread. It can block for
  several seconds.
- The New tab leaves out the machines already above by comparing `host` with the
  recents: a recent machine comes back under its own recent host.

### Decisions

- **After the project's machines and the recents come hosts other projects use.**
  The plan names only the first two, but a second spelling would split those
  machines in the switcher too.
- **A name is filled in only if it resolves now.** For a host in use, a full
  MagicDNS name matches without a lookup. Here that would fill in a name that
  doesn't work when MagicDNS is off.
- **What `ssh -G` said about aliases and names is kept in `tailnet.json`**
  (`asked`), apart from the hosts in use, so `Match exec` doesn't run again each
  time a picker opens, and the daemon never asks about them.
- **Names are checked for the first 100 machines** that have no host yet, the same
  cap as aliases. Past that, a machine gets its full MagicDNS name if any of those
  resolved, else its address.
- **At most 32 `ssh -G` runs or lookups at once**, for the daemon's refresh too.
- **A machine nothing else reaches gets its address,** also when the SSH config
  sends its name elsewhere.
- **A machine that just answered Shelbi is listed as online,** even if Tailscale
  says offline, as on every other surface.
- **In a test, names resolve from a `names` file in the test's own home,** never
  the network.

### Verified

- The plan's tests for this subtask, in `launch/tailnet_peers/tests.rs`:
  devbox, mac2 and ohmacky fill `devbox`, `mac2` and `ohmacky`, and the iPhone
  and this machine aren't offered. No tags at all, some tagged, and a custom tag.
  MagicDNS off, and a short name that is another machine's. `Include`, patterns
  and the 100 alias cap. 1,200 machines check only the first hundred names. An
  empty list with Tailscale off, missing, stopped or logged out.
- Over the relay (`remote_source.rs`): the far side's list is the local one,
  and a far Shelbi that doesn't know the query gives an empty list while every
  other query still answers.
- Root clippy (`-D warnings`) clean. All the tests of `shelbi-state`,
  `shelbi-app` and `shelbi-orchestrator` pass. In `desktop/`, build, clippy and
  the full suite (1,878) passed before the rebase onto `tn-client-words` and
  `tn-switcher`. After it, they are left to the hub: mac2 had no disk room to
  build `desktop/` again.
- Nothing was run against a real tailnet. Section 7 of the plan has no "as
  built" note yet: `shelbi docs` reports that the project has no docs, so the
  plan was read from `origin/docs/planning`.

## tn-setup-ui: Set Up, Install Shelbi and Update

One click installs or updates Shelbi on another machine, with a checklist that
says what's done, what failed and what to do next. It starts from a typed host,
so it doesn't wait for the pickers.

### What landed

- **One flow** (`shelbi_app::launch::setup`). `HostSetup` runs an install or
  update on a host off the UI thread and holds its `SetupFlow`: the rows, the
  closing message and the buttons (Cancel, Copy Details, Try Again, Restart
  Shelbi). Both clients draw that and nothing else. The live installer is
  `shelbi_orchestrator::host_setup`, over the same scripts as `shelbi machine
  setup`.
- **The Connect dialog, both clients.** A host with no Shelbi offers Install
  Shelbi, and an older copy that Shelbi manages offers Update Shelbi, with a line
  saying what that does. Once it's done the host is searched again. A recent
  session that fails for either reason opens the dialog on that offer.
- **The machine screen, desktop.** The same two buttons replace Try Again there.
  The registry holds the setup, so every window on the host shows one checklist,
  and it connects when it's done. The terminal view is still offered.
- **The machine forms, both clients.** Add Machine has Set Up: check, install if
  it's needed, check again. Configure offers Install Shelbi or Update Shelbi after
  a check. The check shows stage by stage.
- **`shelbi __finish-update [--check]`** (hidden) runs on the machine that was
  updated, looks at every project there, and restarts its daemon only if it's
  idle. It prints `DaemonRefresh` as JSON.

### Decisions

- **Update restarts the machine's daemon only when that machine is idle**
  (John, q-001, 2026-12-15). Replacing the binary leaves the old daemon running,
  so Update also restarts it, but only when no workspace on that machine has an
  issue in progress, from any project or hub: remote agents and relays run through
  that daemon. It's the same rule as switching Tailscale SSH. If something is
  running there, the update finishes without a restart and Shelbi shows "Restart
  Shelbi on devbox to finish updating", with a button that is enabled once the
  machine is idle. It's never restarted silently.
- **Nothing installs without a press.** Set Up's one press covers its check and
  the install that check finds is needed. Typing, testing and connecting never
  install.
- **No new wire intent.** The forms chain the existing Test and Install requests;
  `restart` on the request and the report has a serde default, so an older far hub
  still works.
- **Cancel stops it; closing a form doesn't.** An install outlives an edit or a
  closed form. Cancel says the machine may still finish on its own, and that it's
  safe to repeat.
- **Two version rules.** The Connect dialog and the machine screen want this exact
  version (a native window needs it). The forms accept the same release line.
- **A waiting restart is looked at every 10 seconds** (`IDLE_POLL`), which only
  reads. The forms find it again after closing; the other two keep it in memory.

### Known gap

A dispatch from another hub that starts between the idle check and the restart
isn't locked out.

### Verified

- Root clippy and desktop build and clippy are clean. The full desktop suite
  passes, and so do the tests of `shelbi-state`, `shelbi-app`,
  `shelbi-orchestrator`, `shelbi-tui` and `shelbi`, but for
  `a_signalled_session_records_the_signal_and_its_sender`, which fails on a Mac
  whose `/bin/sh` is bash.
- In both clients, from a typed host: nothing installs without the press, cancel,
  a dropped connection and Try Again, and Restart Shelbi off until the machine is
  idle.
- `__finish-update` in an isolated home with a stand-in daemon: idle, busy and
  nothing running.
- **Not checked live:** no install or update ran on a real second machine, and no
  real daemon was restarted. That is for `tn-qa`.
- Before and after captures:
  `~/.shelbi/projects/shelbi/scratch/tailnet-machines/tn-setup-ui/`.

## tn-daemon: the poll and the events

Plan section 3 (who runs `tailscale`, and how often) and the events in section
11. From here on a hub with Tailscale and a remote keeps `tailnet.json` current.
What a user can see so far is two new kinds of line in `events.log`.

### What landed

- **The tailnet thread** (`shelbi-cli/src/commands/daemon/tailnet.rs`), one for
  the hub. It calls `refresh_if_due` and waits for `Refresh::wait`: 20 seconds,
  longer for a large tailnet, 60 while Tailscale is stopped or failing, and 5
  minutes with no CLI. Once a second it looks whether something cuts that short:
  a wake from sleep (`WakeWatch`, then `refresh_after_wake`), the setting
  changing, or an app having found a CLI first.
- **No remotes, no polling.** Before each poll it checks `hosts_in_use`, so the
  first remote is noticed within 20 seconds.
- **Turning the setting off** deletes the file within about a second, and
  nothing runs until it's on again.
- **Two events**, in the plan's format, through `append_machine_event`. They're
  logged for each registered project that declares the machine, once two readings
  in a row agree.
- **One wake rule**, `shelbi_state::machine_event_wakes`: only an offline line
  with `active` above zero. Every consumer asks it: the awareness plugin's
  stream, the Codex bridge, and the older `events next`. The envelope's kind is
  `machine`, and the drain's is `machine_state`.

### Decisions

- **"Online" means Tailscale says so.** A machine that Tailscale calls offline
  but that still answers is no news either way. Otherwise each answer the
  daemon's 5 minute attempt gets would log a return and, a minute later, a loss.
- **A link that is up delays "offline"** by up to a minute after its last answer,
  because the event asks `machine_state`, as every surface does.
- **The first reading of a machine is never an event.** It's where the count
  starts. A new daemon starts from the file the last one left, so a machine lost
  in between is still reported.
- **Quiet lines wait for company.** An orchestrator on Codex or on `events next`
  gets a return, or the loss of an idle machine, with the next event that does
  wake it. The awareness plugin drops them, as it does everything that needs no
  reaction. So it isn't told that a machine it heard about is back.
- **No board digest after a machine line,** since the digest is a notification
  itself.
- **An offline machine isn't urgent:** it doesn't interrupt a turn in progress.
- **`active` counts from the last published board** when a fresh one can't be
  read, and is left out when there is none. Then the line doesn't wake anyone.
- **A name with spaces is quoted** (`machine="Build server"`), so the feed and the
  orchestrator read it as the user wrote it.
- **Every registered project gets the line, open or not,** as the plan says. A
  closed project's orchestrator can find old ones waiting when it opens.

### For the next subtasks

- `tn-relays`: `Poll::tick` returns each change once, per host. Reconnecting and
  the immediate forward recheck can hang off the same list.

### Verified

- Failure catalog rows 3, 9, 18 and 33, under the plan's test names, on a clock
  moved by hand.
- **Off means off, in a daemon.** The test `tn-setting` left now turns the
  setting on in the same daemon, counts one run, then turns it off: the file goes
  and nothing more runs.
- The tests of `shelbi-state`, `shelbi-orchestrator` and `shelbi`, on Linux.
- By hand, a debug daemon in a sandbox root with a stand-in `tailscale`: nothing
  ran without a remote, then a run every 20 seconds. A machine lost and found
  logged one line each, on the second reading. The real Tailscale was never run.
- **Not run: the desktop's build, clippy and tests.** The Linux machine this was
  written on has no `pkg-config` or fontconfig, which gpui needs. Nothing under
  `desktop/` changed but this page, and the shared crates only gained items.

## tn-picker-tui: Ctrl+T in the TUI

Plan sections 5 and 7.

### What landed

- **Ctrl+T in Add machine and in Connect to Remote Session** lists the tailnet's
  machines under the SSH host field, from any control of the form. ↑↓ move past
  the ones already added, ⏎ fills the host in, and Esc or Ctrl+T closes
  only the list. Any other key or a paste closes it and goes to the field. The
  hint and the rows take clicks.
- **A pick fills in SSH host**, and Name too in Add machine. It tests, saves and
  connects nothing.
- **Without machines to offer** there is no hint and the chord does nothing.
- **`shelbi_app::launch::TailnetPicker`** is the list without a toolkit (open,
  move, pick), and `ReadinessForm::pick_peer` fills the draft in. They have the
  names and behavior of the ones `tn-picker-desktop` was writing at the same
  time, whose version does more: where the two meet, keep that one.
- `shelbi-tui/src/tailnet_picker.rs` reads the machines off the UI thread when a
  form opens and again (`look_again`) while it's up, and draws the list.

### Decisions

- **Name follows the pick until the user types one.** The plan fills it only when
  it's empty, but picking devbox and then mac2 would leave mac2 named "devbox".
- **Configure machine has no list.** The plan names only Add machine.
- **The list is inside the form, under the help text,** so a small terminal
  scrolls it like the rest. It shows 8 machines at a time, then "1–8 of 40".
- **A narrow form gives up columns in turn:** "last seen", the OS, the host, then
  the words. The names stay, and the dot still says which are offline.
- **The desktop's `SSH` mark isn't shown,** as in the plan's TUI wireframe.
- The TUI only opens projects on its own machine, so Add machine calls
  `tailnet_peers(Some(project))` directly, which is what that project's source
  does.

### Verified

- The plan's tests for this subtask: open, move, pick and Esc by key and by mouse
  in both forms; no hint and a chord that does nothing without Tailscale; narrow
  and short terminals. Ctrl+T is also sent through the real shell to both forms.
- With no machines, the renders of the launch screen, the Connect dialog and Add
  machine (34 of them) match the ones from before this change byte for byte. The
  failed install's varied with the race below, on both sides of the change.
- With the setting off, reading the list runs `tailscale` zero times (in the
  palette smoke test).
- Root: clippy on the workspace, `shelbi-app` (1585 lib tests) and `shelbi-tui`
  (1390) pass. Desktop: clippy, build and tests (1899) pass.
- Fixed a race in `tn-setup-ui`'s
  `a_failed_install_says_why_and_try_again_runs_it_again`, which failed 15 of 25
  runs on its own. It passed 40 of 40 after.
- Before and after captures:
  `~/.shelbi/projects/shelbi/scratch/tailnet-machines/tn-picker-tui/`.
- Not run against a real tailnet: the lists are fixtures.

## tn-cli-words: the CLI's words and the dispatch rule

Plan sections 4 and 5. `tn-daemon` writes the `tailnet.json` these read, so a hub
with Tailscale shows them now.

### What landed

- **One question, two forms** (`tailnet.rs`). `offline_machines(project)` names
  the project's offline machines, and `host_state(host, failure)` is the verdict
  for one. Both only look at the file, so a tick can call them.
- **The three commands.** `workspace list`, `status` and `machine status` use the
  plan's words. An offline machine isn't probed at all. A machine that is online
  but doesn't answer reads `unreachable (devbox is online; relay: …)`. A probe that
  does answer is noted (`note_answer`).
- **Idle counts.** A workspace on an offline machine leaves the idle count in
  `shelbi status` and the heartbeat's `idle_workspaces=`, so Zen isn't woken for
  it. One with work on it still counts as busy.
- **The dispatch rule** (`shelbi-orchestrator/src/offline.rs`). Every launch says
  who asked (`StartSpec::started_by`).
  - Shelbi's own starts are refused with `Error::MachineOffline`, before anything
    changes. A relaunch gives its restart back
    (`SupervisionState::forget_last_restart`), and the auto-loader and the gates
    use another machine's workspace if one is free. None of them logs an event or
    counts a failure.
  - A user's start makes one SSH attempt, 10 seconds at most
    (`remote_session::try_host`). An answer is noted and the start goes ahead.
    Otherwise it's refused with nothing changed. The same goes for a review load,
    before the slot's current issue is evicted.
- **A launch that fails** starts with what Tailscale knows: the machine went
  offline meanwhile, or it's online and SSH didn't connect. Today's error follows.

### Decisions

- **Zen is told apart by its reason:** `zen:` or `orchestrator:zen-`. Every other
  `shelbi issue start`, the orchestrator's included, counts as the user's.
- **The check is also made before `start_workspace_on_task`.** The plan puts
  Shelbi's own there, but the loader and the gates write the assignment and an
  event first, so they ask earlier too. The one at the top stays as the backstop.
- **"Answered, but SSH couldn't sign in"** replaces "didn't answer" when SSH
  reached the machine and was refused.
- **Only `ssh`'s own exit code, 255, counts as a connection failure.** A "Connection
  refused" printed by a command on the far side is about something else.
- **Only supervision's relaunch gives a restart back.** The relaunch passes act on
  this computer's workspaces only, so no refusal can reach them today.
- **A review load doesn't say "Trying it anyway…".** The clients' loads have nowhere
  to print it, so an offline machine just takes up to 10 seconds to refuse.

### Verified

- Failure catalog rows 1 and 20 under the plan's test names, for the CLI and the
  dispatch. `crates/shelbi-cli/tests/offline_words.rs` is the golden output of
  each command with no file, an old one and a current one. Its stub `ssh` counts
  its runs, and an offline machine gets none.
- A refused start compares the whole home, the branches and the worktrees before
  and after. Twenty refused relaunches count none.
- Root clippy is clean, and the tests of `shelbi-state`, `shelbi-app`,
  `shelbi-tui`, `shelbi` and `shelbi-orchestrator` pass on devbox, before the
  rebase over `tn-daemon` and `tn-picker-tui`. After it: a compile check of the
  workspace, and the tests of `shelbi-state`, which is where the two overlap.
- `sixteen_busy_panes_keep_the_ui_responsive` (`shelbi-tui`) wants every tick under
  2 seconds and fails now and then while devbox is busy: 2 runs of 6 without this
  change, 3 of 6 with it. It passed in the last full run.
- **The desktop checks were not run here.** They run on the hub. Nothing under
  `desktop/src` changed.
- **Not checked live:** no real machine was taken offline. That is `tn-qa`'s.
- Captures: `~/.shelbi/projects/shelbi/scratch/tailnet-machines/tn-cli-words/`
  on devbox.

## tn-picker-desktop: pick a tailnet machine in the desktop app

Plan section 5 (New tab, Add machine, Connect dialog). Someone without
Tailscale sees none of it.

### What landed

- **A Tailnet button in the SSH host field** of Add machine and the Connect
  dialog (`desktop/src/views/tailnet_menu.rs`). Its menu lists the machines:
  dot, name, OS, the host a pick fills in, and `SSH` or `Added`. An offline one
  says when it was last seen. Tagged machines come first, the rest under "Other
  machines". A pick fills SSH host, and Name in Add machine. It tests, installs
  and saves nothing.
- **"On your tailnet" in the New tab and the launch window,** under "Remote
  machines": the machines not listed above, five and then **Show all**. A row
  connects through `pick_machine`, like the rows above it.
- **Both lists are read when the view opens and again while it is open,** off the
  UI thread (`watch_peers`): every `tailnet::POLL`, or `IDLE_POLL` while there
  is nothing to offer.

### Shared with the TUI

`tn-picker-tui` landed first with the same shared picker. This keeps one copy of
it and adds what the desktop's button, pointer and New tab need:

- `TailnetPeer::mark()`, `state_line()` and `spoken()` are a row's words, and
  `TailnetPicker::point_at()` follows the pointer.
- `ReadinessForm::show_tailnet()`, `Focus::Tailnet` and `Action::Tailnet` are the
  button's place in Add machine's Tab order. The TUI opens its list with Ctrl+T
  and never calls `show_tailnet`, so its Tab order is unchanged.
- `machine_rows::tailnet_rows()` makes the New tab's rows.

### Decisions

- **Name follows the next pick until the user edits it.** The plan says a pick
  fills Name when it is empty. Read strictly, picking a second machine would keep
  the first one's name on it. A name the user typed is never touched.
- **Only Add machine has the button, not Configure,** as in the plan.
- **On a first run the New tab still says "No projects yet".** With no projects
  and no machines, the tailnet's machines aren't listed there. The Connect dialog
  still offers them.
- **A tailnet row's menu has only Open in New Window.** It isn't a recent machine,
  so there is nothing to remove.
- **An offline machine can be picked.** Its dot is hollow, since Shelbi isn't
  connected to it.
- **Esc closes only the menu, and so does Tab,** which then moves on.
- **In the Connect dialog, Tab goes between the field and the button** only while
  the button shows. Otherwise its keys are what they were.
- **Tests and visual scenes set the list** with the `StagedPeers` global. Without
  it they run the real function, so the counts of `tailscale` runs with the
  setting off cover these views too.

### Verified

- New tests: pick by mouse and by keyboard in both dialogs. Esc closes only the
  menu. A typed Name is kept, and an Added machine can't be picked. With no
  machines there is no button and no heading, and Tab does what it did. Five rows
  and Show all. A machine that appears or goes while the view is open.
- Root clippy, and the tests of `shelbi-app` and `shelbi-tui`. Earlier full `shelbi-tui` runs on a busy machine failed four
  tests of real terminals and of speed. Each passed when run alone or with its
  group, and the umbrella branch without this change had a failure like it.
- The desktop build, clippy and full suite (1,908). After the last rebase, onto
  `tn-cli-words`: both clippy runs, all of `shelbi-app`, and the TUI and desktop
  tests about machines, connecting and the tailnet.
- The scenes without Tailscale, against earlier captures. `launch-projects`,
  `launch-offline`, `connect-host-error` and `tn-setup-ui`'s two Connect scenes
  are identical. Of the ten machine form scenes, eight differ from
  `tn-setup-ui`'s only in the sandbox's random path. The checking and installing
  ones also lack the note under the buttons, which its final code hides while a
  check runs. `launch-empty`, `launch-connect`, `connect-host` and
  `connect-choose` had no earlier capture to compare.
- New scenes, light and dark: `launch-tailnet`, `connect-host-tailnet`,
  `connect-host-tailnet-menu`, `state-machine-add-tailnet` and
  `state-machine-add-tailnet-menu`. They are in
  `~/.shelbi/projects/shelbi/scratch/tailnet-machines/tn-picker-desktop/`.
- **Not checked live:** a real tailnet. Every test and scene uses a made-up list.

## tn-relays: offline machines, relays and the return

Plan section 11 (relays, reverse forwards, the return), and the `LogLevel` change
from section 8. An offline machine now says so at once instead of after an SSH
timeout, and its workers are picked up again within a poll of its return. In the
clients, all that changes is the reason a workspace on one gives while it
reconnects.

### What landed

- **The fast answer** (`remote_session.rs`). `get_relay` uses a relay that is up,
  as before. Before opening a new one it asks `machine_state`, and an offline
  machine is refused at once with "devbox is offline · last seen 2h ago". It's
  still `Liveness::Unreachable`, with a better reason. An attach asks before
  signing in, so nobody is asked for a password to a machine that is off.
- **Every answer over a relay is noted** (`note_answer`), "no such session"
  included. A relay that is merely open isn't an answer.
- **The poll loops** ask `machine_watch::look` first. An offline machine with no
  relay isn't polled, and its forward isn't checked. Everything known about its
  workers stays.
- **The return**, once per machine and process: a relay that has been silent
  since the machine went is dropped, the 2 minute wait before the next forward
  check is cleared, and the first loop to notice checks the forward and polls.
  The others go straight to polling. If SSH isn't up yet, the normal retry
  applies.
- **The 5 minute attempt.** After each reading, the daemon's tailnet thread claims
  the offline machines that are due (`claim_real_attempts`, which writes
  `next_real_attempt` first) and runs `try_host` for each on its own thread. No
  other process claims one. An answer is noted, and the poll loops connect.
- **The stored TCP choice** survives. Nothing checks the forward while the machine
  is offline, and a starting daemon no longer forgets the choice of a machine
  Tailscale last said was offline.
- **`LogLevel=INFO`** on the relay and on a user's sign-in, for a machine that
  offers Tailscale SSH. Its `tailscale:` line becomes the reason, whatever `ssh`
  prints after it, and what INFO adds is dropped. Everyone else's arguments are
  the same as before, and `SHELBI_SSH_LOG_LEVEL` still wins.

### Decisions

- **The first attempt is made when a machine goes offline,** not 5 minutes later.
  A machine that only lost its route to Tailscale's servers is then back in use
  before the second reading, so no event is logged for it.
- **A relay that is up keeps being polled, whatever Tailscale says.** Each answer
  keeps the machine reachable for every process. The forward isn't checked
  meanwhile.
- **Unknown is not a return.** When Tailscale stops, or this computer goes offline,
  Shelbi behaves as it does without Tailscale, and the outage is remembered.
- **The return is found by the poll loops, not from `Poll::tick`.** The daemon's
  events wait for two readings, which would make the reconnect 20 seconds late.
- **A machine without Shelbi can answer the attempt,** since it runs `true`.
- **The attempt is `tn-cli-words`' `try_host`,** the one a user's start makes.

### For the next subtasks

- `tn-ssh-connect`: the refusal's text reaches the client. The sign-in link for a
  "check" rule isn't handled yet.
- The Machines views' own check still runs `ssh` at `ERROR`, so a Tailscale SSH
  refusal there has no reason.

### Verified

- Failure catalog row 19, `an_offline_machine_never_loses_its_worker`: the real poll
  loop with only SSH faked. The issue stays in progress, nothing is asked or
  logged while the machine is gone, and the return makes one relay and one forward
  check. A TCP choice comes through unchanged. The event itself is covered by
  `tn-daemon`'s tests.
- Row 31 across processes, `every_process_agrees_on_a_machine`: real daemons and
  real commands in one home, with a stand-in `ssh` that logs who ran it. No command
  ever makes the 5 minute attempt, and a restarted daemon doesn't repeat one.
- Root clippy is clean, and the tests of `shelbi-ssh`, `shelbi-state`,
  `shelbi-orchestrator`, `shelbi`, `shelbi-app` and `shelbi-tui` pass, but for
  `a_signalled_session_records_the_signal_and_its_sender`, which fails on a Mac
  whose `/bin/sh` is bash, and `sixteen_busy_panes_keep_the_ui_responsive`, which
  comes and goes on a busy machine.
- Desktop build, clippy and tests pass. Nothing under `desktop/src` changed.
- **Not checked live:** no real machine was taken offline, and no real Tailscale
  SSH refusal was read at INFO. That is `tn-qa`'s.

## tn-ping: whose failure it is, and how far Tailscale gets

A failed connection still shows its error at once. A moment later, one line may
follow it: that SSH works and only Shelbi's connection failed, or how far
Tailscale itself gets to the machine.

### What landed

- **The ping** (`crates/shelbi-state/src/tailnet/ping.rs`). `tailnet::ping(host,
  again)` runs `tailscale ping --c 3 --timeout 2s <IPv4>`, reads its lines, and
  keeps the result in `tailnet.json`. A process claims the ping in the file before
  it runs, so others wait for that result instead of running their own.
- **When it runs.** Only for a machine that reads online, with a fresh file, the
  setting on, and Tailscale up. Only after SSH was refused or got no answer. Once
  in 5 minutes for each machine, however many processes ask, or again for Try
  Again, Try Now and Test again. `tailnet::FailedPart` has `SignIn` now, so a
  refused sign-in can't be taken for a machine that didn't answer.
- **Whose failure it is** (`crates/shelbi-orchestrator/src/diagnosis.rs`). When the
  shared connection or the relay failed without naming a connection error, one
  plain `ssh <host> true` settles it, over a connection of its own
  (`SshExec::fresh`), 10 seconds at most. If that works, the line is "SSH to devbox
  works, but Shelbi's connection to it didn't start: …", and nothing is pinged.
  This part needs no Tailscale.
- **The machine screen** (desktop). `MachineRegistry::find_out_more` asks once when
  a machine goes red, and again when the user tries again. The retries in between
  ask nothing, so it never becomes a schedule.
- **Test connection** (both clients). The report says what failed
  (`Report::failure`). The form shows it, then runs a second, quiet request
  (`ReadinessIntent::Explain`) whose answer is added to the report. For a remote
  project the far hub runs both. A hub from before this sends no `failure`, so it's
  never asked.
- **`shelbi machine check`** prints the error, then the line.
- **`shelbi workspace list`** never pings. It prints a result from the last 5
  minutes below the table, once for each machine.
- **`shelbi doctor`** has a Remotes section
  (`crates/shelbi-cli/src/commands/doctor_remotes.rs`): a row for each SSH machine,
  with what to run when something is wrong.

### Decisions

- **`pings` is its own map in `tailnet.json`, by peer ID.** The plan has
  `hosts.<host>.ping`. A machine being typed into Add machine has no `hosts` entry,
  and two names for one machine should share the limit.
- **Doctor also pings a machine where everything works.** The plan says a ping runs
  only after SSH didn't connect, but its own example shows "direct, 8 ms" on a
  healthy row. Doctor follows the example, within the same limit. It still never
  pings when SSH works and the relay doesn't, or after a refused sign-in.
- **A no-reply ping is read from what it printed before it was killed.** Three tries
  of 2 seconds end just as the 6 seconds run out. Two "timed out" lines are enough.
- **Text that isn't recognized adds nothing, and counts toward the limit.**
- **"No route to host" and "Host is down" read as no answer.** A reset or closed
  connection, and a name that doesn't resolve, get no ping.
- **The line in `workspace list` is below the table.** It's too long for a cell that
  repeats for each workspace.
- **A check that ran out of time counts as Shelbi's until a plain `ssh` says
  otherwise**, because a hung shared connection looks the same.
- **The machine screen drops "Check that it's on and answers over SSH"** once it's
  known that SSH works. Test connection and the CLI keep the error as it was shown,
  and the line after it corrects it.
- **`shelbi machine check` and `doctor` aren't Try Again.** They reuse a result from
  the last 5 minutes.

### Verified

- Failure catalog rows 22 and 23 under the plan's test names, and row 34's "never
  pings" in `diagnosis`. No ping runs with the setting off, with the machine offline or
  unknown, after a refused sign-in, or when SSH works and the relay doesn't. Two
  processes that ask at once share one run, and no line says the network is fine.
- `crates/shelbi-cli/tests/doctor_remotes.rs` runs the real binary with a stub
  `ssh` and `tailscale`: doctor with Tailscale, without it and with it off, and that
  `machine check` prints its error while the ping still runs.
- The desktop registry asks once for an outage, not for its retries, and again for
  Try Again and Try Now. Both clients' forms show the error before the line.
- The real TUI in a sandbox with the same stubs: Test connection shows the error,
  then the line.
- Root clippy, and the tests of `shelbi-state`, `shelbi-ssh`, `shelbi-app`,
  `shelbi-tui` and the new and Tailscale ones of `shelbi`, after the rebase onto
  `tn-relays`. All of `shelbi` and `shelbi-orchestrator`, where
  `a_signalled_session_records_the_signal_and_its_sender` failed as it always does on
  this Mac.
- `a_hung_cli_is_killed` failed once while three builds ran: its script gets 500 ms
  to start. It passed 5 times alone and in the full run after that.
- `focus_chords_are_not_forwarded_but_backspace_is` (`shelbi-tui`) failed once in the
  last run, refused by its own test session. It passed 5 times alone and in the full
  run after that. Nothing here touches that code.
- The desktop build, clippy and full suite (1,912), before the rebase onto
  `tn-relays`. After it, the build, clippy and the machine tests.
- The machine screens for an unreachable machine are identical to `tn-switcher`'s
  when there is nothing to add.
- **Not checked live:** a real `tailscale ping`. That is `tn-qa`'s.
- Captures: `~/.shelbi/projects/shelbi/scratch/tailnet-machines/tn-ping/`.

## tn-qa-ab: parts A and B on real machines

The first pass of plan section 13's `tn-qa`. Part C (Tailscale SSH) gets its own.
It ran from this Mac in a sandbox home, against devbox (Linux), mac2 (macOS) and
ohmacky, which really was offline the whole time.

### Fixed

- **A failed connection never said the machine was offline.** Test connection,
  Set Up, Install Shelbi, the Connect dialog, `machine check`, `machine setup` and
  `remote connect` run for real, and showed only "Operation timed out". The error
  now starts with "ohmacky is offline · last seen 8h ago."
  (`tailnet::offline_line`, which only reads the file).
- **The Machines views called an idle workspace on an offline machine `idle`.**
  It reads `offline` (`MachineRow::workspace_badge` and `task_cell`, shared).
  A workspace with an issue keeps saying which.
- **The first connection after `shelbi machine setup` failed.** Setup recorded
  the new binary as `~/.shelbi/bin/shelbi`, and the relay ran that quoted: "no such
  file or directory". It now records the full path. On `main` too.
- **A machine without tmux could never be dispatched to** once its project was
  reopened. The check for a session from the old tmux runtime took "command not
  found" for "unreachable", and kept the workspace pending. That is every Mac
  without Homebrew's tmux. On `main` too.
- **`shelbi tailscale` said a machine added seconds ago wasn't on the tailnet,**
  when the status it reused was from before. It now looks such a machine up.

### Checked live

| What | Result |
|---|---|
| An offline machine (ohmacky) | Offline, "8h ago", in `tailscale`, `workspace list`, `status`, `machine status`, `doctor`, the TUI's Machines, Settings, Connect list and launch screen |
| Dispatch to it (row 20) | A person's start tries once (5.1 s) and is refused; Shelbi's own is refused in 0.1 s; nothing changes |
| The daemon | Reads every 20 s, tries ohmacky every 5 minutes, about 1 s of CPU in 2 minutes (debug build) |
| A worker on a machine that drops and returns (row 19) | Simulated, see below. Offline in 20 to 22 s, the event at 40 to 43 s, online events 21 to 24 s after its return. The same worker process ran through it |
| Online, SSH gets no answer (row 22) | `machine check` and `doctor` add "Tailscale reaches … directly (6 ms), but SSH got no answer", from a real ping |
| A real ping that gets no reply | Three timeouts, then "no reply" and exit 1, as the parser expects |
| A clean Linux box and a clean Mac | Empty homes. Installed in 10 s and 2 s, the relay worked at once, and each ran a worker. A second setup changes nothing |
| A hub with an unreleased version (row 25) | Copied itself to the Mac, checksum equal. On Linux it says there's no release and to build there |
| No Tailscale (row 1) | Every command compared with a build from before any Tailscale code. Only the wording `tn-setup-core` and `tn-ping` changed on purpose differs, and no output mentions Tailscale |
| Only remote projects (row 32) | A home with no project and one recent remote session: status, `remote connect` and the TUI's launch screen work |
| Section 1's Linux gate | `tailscale status` with no `tailscaled` behind it exits 1 and starts nothing |

**The simulated outage** froze this Mac's own connections to devbox, made its `ssh`
time out, and had the sandbox's `tailscale` say devbox was offline. Nothing on
devbox changed. So the times are Shelbi's alone.

**The clean homes** were an empty `HOME` and a bare `PATH` for every remote command,
set by an `ssh` wrapper in the sandbox. The machines themselves weren't clean.

### Not checked

- **How long Tailscale takes to notice** a machine that sleeps, and a real sleep and
  wake. It needs ohmacky awake, and a suspend (q-003).
- **A stopped SSH server.** A port nobody listens on timed out on both machines
  instead of being refused, so "refused" is covered only by tests.
- **A really clean machine**, an old glibc, and a container (q-001, q-002).
- **The desktop app's window on the real tailnet.** Its views were checked in the
  offscreen scenes and tests, and share their lists and words with the TUI.

### Worth knowing

- **Tailscale 1.106.5 gives online peers a real `LastSeen`.** 1.106.4 left it zero.
  Nothing depends on it: the time is read only for an offline peer.
- **A machine that just dropped can read "unreachable: Operation timed out" in the
  Machines views for about a minute** after everything else says offline, when its
  last probe failed before Tailscale knew. The next probe corrects it.
- **The sidebars still say idle** for a workspace on an offline machine. The plan
  doesn't ask for more.
- **LXD is installed on devbox because of this pass.** Looking for a container tool
  ran `lxc list`, and Ubuntu's stub for it installs the `lxd`, `core26` and `snapd`
  snaps. No container or network was made. Removing them needs root (q-001):
  `sudo snap remove --purge lxd core26 snapd`.

### Verified

- New tests: `a_connection_the_user_asked_for_says_offline_before_its_error`,
  `an_idle_workspace_on_an_offline_machine_is_offline`,
  `the_record_after_an_install_has_the_binarys_full_path`,
  `a_machine_without_tmux_has_no_old_session` and
  `a_machine_added_a_moment_ago_is_looked_up`.
- Root clippy, and the tests of `shelbi-state`, `shelbi-orchestrator`,
  `shelbi-app`, `shelbi-tui` and `shelbi`. Desktop clippy and its full suite
  (1,912). The site's lint and build. Two root tests failed:
  `a_signalled_session_records_the_signal_and_its_sender`, as always on this Mac,
  and `a_dropped_file_pastes_into_the_main_session_even_with_the_sidebar_focused`
  once, refused by its own test session. That one then passed 6 times alone and in
  3 full runs, and nothing here touches its code.
- Captures: `~/.shelbi/projects/shelbi/scratch/tailnet-machines/tn-qa-ab/`. Of the
  12 desktop Machines frames, only the two with an offline machine changed.
- Docs: `Engineering/architecture.md`, `desktop/docs/parity.md`, and the site's
  remote sessions, workspace and machine pages. The configuration page was
  already right.

## tn-ssh-connect: sign in with Tailscale SSH

Part C's foundation. Shelbi can open its connections with the tailnet identity
instead of an SSH key, and changes how only while no worker runs on the machine.
There is no control for it yet: `tn-ssh-ui` adds those, and `tn-ssh-enable` turns
the server on at a machine. Until then only `tailscale.ssh: true` in
`~/.shelbi/config.yaml` does anything.

### What landed

- **`shelbi_state::tailnet::ssh`.** `tailscale-ssh.json` under its own lock
  (`update`), the user's choice per host (`choice`, `set_choice`), the connection
  in force (`in_force`) and what is left to do (`next`, `unsettled`). It also
  writes `~/.shelbi/ssh/tailnet_known_hosts` from each peer's `sshHostKeys`, and
  keeps the approval a sign-in waits for, in `tailnet.json`.
- **`shelbi_ssh::connection_opts(host)`** is the one source of the arguments. The
  hub's commands, relays, `scp`, `ssh -O check` and `-O exit` use it, and so do the
  apps' own connections (`launch/ssh.rs`). It returns nothing for a machine that
  uses keys, so those commands are today's exactly.
- **Approvals.** `shelbi_ssh::not_ready` opens the shared connection before a
  command needs it, at `LogLevel=INFO`, and reads Tailscale's link from the banner.
  Every surface that shows a failure's line then shows the link. The desktop has a
  "devbox needs your approval" screen with it.
- **The dispatch check** (`offline.rs`). "devbox needs you to approve the sign-in on
  Tailscale, so delta can't start fix-login. Nothing was changed. Approve it, then
  start it again: https://…". It covers a person's start and Shelbi's own.
- **`shelbi_orchestrator::tailscale_ssh`.** `hold_idle` is the idle check, `choose`
  saves a machine's choice, and `settle` brings a machine in line.
- **The daemon** (`daemon/tailscale_ssh.rs`) settles each machine on a thread of its
  own, and looks again every 5 seconds while a worker runs there.
- **Two machine events**, `needs-approval` and `cut-off`. Like `offline`, they wake
  the orchestrator only with an issue in progress on the machine. The Machines views
  show the same two things on a line under the machine's heading
  (`MachineRow::notice`).

### Decisions

- **`tailscale-ssh.json` also keeps `host_name`.** The plan's file has only
  `connected_with`. The arguments, and so the shared connection's path, must not
  change because `tailnet.json` was deleted or the machine was renamed.
- **The idle check takes every workspace's dispatch lock** on the machine, in every
  project, without waiting, and holds them until the new connection is up. A dispatch
  writes the board before it takes its lock, so there is no gap between the two. A
  lock that is held reads as "delta is starting on devbox".
- **With no daemon, an issue left in progress doesn't count,** since its project is
  closed. A start that is under way does.
- **An alias with its own `Port` or `HostKeyAlias` doesn't count as offering Tailscale
  SSH.** It reaches another server than Tailscale's. The plan doesn't mention these.
- **A machine whose SSH server is Tailscale's gets one more `ssh`,** also when it signs
  in with keys: `ssh -O check`, then `ssh … true` when the connection is down. That
  server can hold any sign-in for approval, and the command itself would hang.
- **While an approval waits, no process dials again.** The waiting `ssh` is left alone,
  and becomes the shared connection once someone approves.
- **The desktop shows an approval's link at once,** also for a machine that was
  connected, where other failures read "Reconnecting" for the first minute. It keeps
  retrying, so the window comes back by itself after the approval.
- **A refusal by the tailnet's policy doesn't fall back to keys.** The same server
  would refuse those too.
- **When Tailscale doesn't say clearly that a machine stopped offering it** (an old
  reading, an offline machine, fewer than 3 failed reads), nothing changes.

### For the next subtasks

- `tn-ssh-enable`: hold `hold_idle(host, Reach::Everyone)` through the whole change.
  It also asks the machine for other hubs' workers, and refuses when it can't ask.
  `Busy::refusal(machine, "Turn this on")` is the plan's line. Unknown fields in
  `tailscale-ssh.json` are kept, so `turned_on_by_shelbi` and `cannot_serve` can be
  added to `SshMachine`.
- `tn-ssh-ui`: `choose` for the per-machine choice. For the global switch write
  `tailscale.ssh`, then show `next(host)` with `Busy` as "Switches when its workers
  finish". `waiting_approval(host)` has the link for Open Link, and the desktop's
  approval screen still needs that button.

### Verified

- Rows 6, 27 to 30, 37 and 41 under their planned names, plus
  `a_dispatch_and_a_change_never_overlap`,
  `a_worker_that_another_hub_started_counts_for_the_machines_own_switch`,
  `without_a_daemon_a_choice_counts_at_once` and the daemon's
  `tailscale_ssh_tests.rs`.
- `ssh -G`, the real client, confirms that the options check the key against only the
  tailnet file, and that the user's `ForwardAgent` and `IdentityAgent` survive.
- Clippy and the full test suites of both workspaces. One root test failed:
  `a_signalled_session_records_the_signal_and_its_sender`, as always on this Mac. The
  site's lint and build.
- Captures of the approval screen and of the Machines line, in both themes:
  `~/.shelbi/projects/shelbi/scratch/tailnet-machines/tn-ssh-connect/after/`.

### Not checked live

- **A real sign-in with Tailscale SSH, a real approval and a real wrong host key.** The
  tests use a fake `ssh`. devbox already runs Tailscale's server, so `tn-qa`'s second pass can try
  the first without changing anything there.

## tn-ssh-enable: turn it on for a machine

Shelbi can run `tailscale set --ssh` on a machine, and the machine changes it back
by itself when nobody can sign in afterwards. Nothing calls it yet: `tn-ssh-ui` asks
for the user's consent and shows what comes back. **Nobody's Tailscale settings were
changed while building this.**

### What landed

- **`shelbi_state::tailnet::lease`**, the machine's side, run as the hidden
  `shelbi __tailnet-lease look|start|hold|say`. `look` only reads. `start` checks that
  the undo can run and leaves a detached holder. The holder listens on a random port of
  the machine's tailnet address for a one-time token, makes the change, and undoes it
  after 60 seconds without a word, or after 10 minutes in all.
- **`shelbi_orchestrator::tailscale_ssh::turn`**, the hub's side. `turn(host, name,
  Turn::On | Turn::Off, tell, cancel)` blocks until it worked or is undone. `tell` hears
  each `Progress`, with the approval's link. The error, `Stopped`, has `message()`,
  `steps()` with the commands to copy, `offers_setup()` and the `policy` rule.
- **`shelbi_state::tailnet::policy`**, the rule to add, filled in from both machines.
  `allows` names every device the rule lets in. The hub-only form comes as `narrower`
  when the rule would let in more than this computer.
- **`tailscale-ssh.json`** has `turned_on_by_shelbi` and `cannot_serve`, as the plan
  draws them (`ssh::turned_on_by_shelbi`, `ssh::cannot_serve`).
- **One change of a machine at a time,** across processes (`ssh::try_lock_change`).
  `hold_idle` takes it, so the daemon doesn't switch a connection in the middle of a
  change, and a second change is refused.

### Decisions

- **The holder makes the change, not the hub over SSH.** The plan doesn't say which. The
  SSH connection that would carry the answer is one the change can cut off. So there are
  two more words than the plan's `keep`, `undo` and `done`: `hello` and `change`.
- **A holder that is told to end (SIGTERM) undoes the change first.** This narrows the
  plan's one open gap: a normal restart or shutdown undoes it, if `tailscale` still
  answers by then. A power cut doesn't. On a Linux machine that ends a user's processes
  at logout (`KillUserProcesses=yes`) it also means that turning it on is undone, not
  left without an undo.
- **A refusal counts once it came three times in a row,** about two seconds. The plan
  undoes at once. A machine may ask for the policy's SSH rules only once its server is
  on, and one early refusal would tell the user to add a rule they have. `tn-qa-c` can
  measure whether this is needed.
- **"Check Again" is `turn` with `Turn::On`.** Where the server is already on it runs
  nothing there, and only tries to sign in. If that is refused, it gives the command to
  turn it off at the machine.
- **Whether the server is on is read with `tailscale get ssh`,** and before that existed
  with `debug prefs`. `Self.sshHostKeys` is empty on the machine itself (seen on devbox).
- **A machine whose own Shelbi has Tailscale turned off gets steps only.** "Off" means
  that nothing there runs `tailscale`, whoever asks.
- **The rule uses the tag that the fewest devices have,** on both ends. With one shared
  tag that is the shared tag, as John decided.
- **Turning it off tests the key without a dialog,** as Shelbi's background connections
  do. A key whose passphrase nobody has entered reads as one that doesn't work, and the
  machine turns Tailscale SSH back on.

### For `tn-ssh-ui`

- Call `turn` off the UI thread, and only after the consent dialog. It can take 10
  minutes while an approval waits. Dispatches to that machine's workspaces wait for it.
- The dialog's "1 shell is open there" isn't here. The client knows its own shells.
- Show `policy::PORT_22` and a link to `policy::ACCESS_CONTROLS` with the rule.

### Verified

- `crates/shelbi-cli/tests/tailnet_lease.rs` runs the real `shelbi` on both sides, with a
  fake `ssh` and a fake `tailscale`: success, refusal with the rule, an approval that
  comes after three leases, one that never comes, the hub killed, cancel, a SIGTERM to the
  holder, the holder out of reach, sudo, no Shelbi and an old one, the Tailscale app, a
  NAS, a worker running, two changes at once, and turning it off with and without a key
  that works. Its leases are 3 seconds. The real 60 seconds and 10 minutes are checked as
  numbers in `shelbi-state`.
- Root: clippy is clean, and the whole suite ran under `check-test-home.sh
  --no-fail-fast`: 8609 passed and 2 failed. Both failed before this change too.
  `a_signalled_session_records_the_signal_and_its_sender` is the known failure on this
  Mac. `install_answers_say_what_setup_did` had no Shelbi home of its own and passed only
  after a test that set one. It has one now, and passes alone.
- `desktop/`: build and clippy are clean, 1913 tests passed. Neither `Cargo.lock` moved.

### Left for `tn-qa-c`

- **That `tailscale set --ssh=false` fails for a user who isn't the operator, against a
  real `tailscaled`.** This Mac has no container tool, and none was to be installed. The
  fake `tailscale` refuses with the words from Tailscale's source.
- Any real change: that connections open at that moment hang, how soon Tailscale shows
  the hub the host keys, whether an early refusal happens, and a real approval.
- A Mac with the open-source `tailscaled`, and a NAS.

## tn-ssh-ui: the settings and the consent

Plan section 10, in Settings ▸ General in both clients and as `shelbi tailscale ssh`.
**No machine's Tailscale SSH was turned on or off while building this.**

### What landed

- **One model** (`shelbi_app::settings::tailscale_ssh`): every word, a machine's row
  (`Machine`, `Offers`, `Control`), the table with its saves (`SshTable`), and the dialog
  (`SshDialog`, whose `View` says what to draw, its buttons, what Copy copies and where
  the keys start). It reaches a machine only through the `SshActions` trait, since
  `shelbi-app` can't use the orchestrator. `shelbi_orchestrator::tailscale_ssh::actions`
  is the live one. `test_support` has a row in every state and `FakeSsh`.
- **Settings ▸ General**, while Tailscale is running: the switch, and a table of the
  machines that Shelbi connects to on the tailnet. A machine that offers it has a menu.
  One that doesn't has Turn On…. A machine Shelbi turned it on for also has "Turn Off on
  devbox…". Both open the dialog.
- **The dialog** asks, names the command, and runs it only from its own button. Then it
  shows how far it is, the approval's link with Open Link, or why it didn't work, with
  the steps and the rule. Every command and rule has its own Copy. Where Shelbi is
  missing or too old there, its button installs or updates it and then asks again.
- **`shelbi tailscale ssh on|off`**, and `shelbi tailscale ssh devbox on|off|auto`. It
  prints what the dialog says and asks. Without a terminal it needs `--yes`. Ctrl+C
  undoes it.
- **The desktop's "needs your approval" screen** has Open Link, before Try Again.
- **`turn::check`** signs in and changes nothing. `turn` is the one that asks a machine
  to change.

### Decisions

- **"Check Again" is `check`, not `turn` as `tn-ssh-enable` had it.** `turn` first asks
  the machine's Shelbi, and some of these machines have none. It can also change the
  machine, which the user hasn't agreed to a second time.
- **The rule is the one for the shared tag**, with every device it lets in named right
  under it, and the rule for this computer alone as the second choice. That is John's
  answer 2. The plan's section 10 drew only the narrow one.
- **The keys start on Cancel, and stay on a button while it's there.** Pressing Return
  twice on Turn On… agrees to nothing.
  They go back to Cancel while the change runs, whether or not Open Link is there yet.
- **Closing cancels.** Cancel, Esc, leaving Settings, closing the window and ending the
  client all drop the dialog. The change is undone in the background, and by the machine
  itself when Shelbi is gone. The dialog then says "devbox is changing it back", and
  never that it's done.
- **A busy row says what runs:** "Yes · fix-login is running on devbox (delta)". The
  plan's "switches when its workers finish" is for a machine whose connection is about to
  change.
- **A machine that was chosen and stopped offering it says "No longer".**
- **The command looks at Tailscale again before it decides.** On a reading five seconds
  old it asked to turn it on at a machine that offered it already.
- **An approval nobody gave is called that.** When the machine's own ten minutes ended
  just before the hub's, the hub said "Permission denied".
- **The desktop counts the panes its windows have open on the machine** ("1 shell is open
  there"). The TUI has none on another machine, so it says nothing.

### Verified

- The model, both clients and the command against `FakeSsh`: every row's state, mac2
  before and after it's asked, a busy machine, nothing run before the dialog's own
  button, a refused choice, the approval, the steps and the rules with each Copy, and
  closing. `tailnet_lease.rs` runs the real command against the fake `ssh` and
  `tailscale`, and `tailscale_cli.rs` has the three new commands in its off-means-off
  list.
- Both workspaces' suites and clippy with `-D warnings`. The desktop's tests all pass. In
  the root run, `a_signalled_session_records_the_signal_and_its_sender` fails, as it did
  before on this Mac. `the_large_diff_opens_in_under_a_second` took 1.4 s while the Mac
  was busy, and passes alone.
- `cancel_stops_an_install_before_its_next_step` (`machine_readiness`) failed for want of
  a home of its own, since a failed install also looks at whether the machine is offline.
  It has one now.
- Captures in Light and Dark, of both clients:
  `~/.shelbi/projects/shelbi/scratch/tailnet-machines/tn-ssh-ui/`. The desktop's come
  from `SHELBI_VISUAL_ONLY=settings-tailscale-ssh`, the TUI's from
  `SHELBI_THEME_DUMP=<dir> cargo test -p shelbi-tui --lib tailscale`.

### Left for `tn-qa-c`

- Everything that needs a real machine: the list under `tn-ssh-enable`, and the dialog in
  both clients against one.

## tn-merge-main: current `main`, before the last QA pass

Merged `main` at `de95918c` (#2807) into the umbrella.

### Conflicts

- **`machine.rs`, `machine_readiness.rs`:** `main` publishes an ARM Linux build (#2792),
  so `Platform::artifact` can't fail and `PlatformError::UnsupportedCombo` is gone. The
  umbrella's installer, its messages and `install_kind` stay, over that simpler call. An
  ARM Linux machine is now offered Install.
- **`workflow_editor.rs`:** the umbrella's field with a button inside it, reading
  `Theme::of(cx)`.

### What merged cleanly and was wrong

- **Settings with no project** draws the main area in a branch of its own, which `main`'s
  regions (`theme.md`, "The focused region") didn't know. Its sidebar now counts as the
  nav, and its page is drawn on its region's theme.
- **Settings over a shell's tab showed the shell.** The panes of the tab under it were
  laid out in its place. The umbrella had this before the merge. `pane_tab` now answers
  `None` while Settings is there, and ⌘W leaves Settings first, so it can't end a shell
  that isn't on screen.
- The Tailscale SSH dialog read the app's theme directly. It reads `Theme::of(cx)`.

The other new views already followed the rule: they are handed their region's theme, or
paint from `theme.opaque()` as dialogs and menus do. Both of Settings' own dialogs sit on
`settings_ui::scrim`, which carries `surface::dialog_shown()`.

### Checked against `main`'s remote jobs and docs

- A job runner's liveness goes through `with_channel`, so an offline machine answers
  `Unreachable`, never "gone", and its jobs stay running.
- Job sessions aren't workers: `live_workers` and `__finish-update` leave them out, so a
  job alone doesn't hold up a change of connection. Its runner lives through one, and is
  told the hub's address again when it goes quiet.

### Verified

- `desktop/`: build, clippy with `-D warnings`, and all 1940 tests. New:
  `the_dark_background_stays_where_it_was_under_the_dialog` (the sidebar's and the main
  area's, through the dialog's phases) and `settings_opens_in_the_place_of_a_shell`, which
  failed before the fix.
- Root: clippy with `-D warnings`, and the tests.
  `a_signalled_session_records_the_signal_and_its_sender` fails, as before on this Mac.
  With three suites running at once,
  `from_a_pane_with_a_hub_address_it_asks_the_hub_and_reports_its_refusal` and
  `twenty_statuses_and_forty_transitions_route_quickly` failed too. Both pass alone.
- Captures in Light and Dark of the dialog, Settings with no project, and the machine
  screens: `~/.shelbi/projects/shelbi/scratch/tailnet-machines/tn-merge-main/`.
- No Tailscale setting was changed on any machine, and no test ran the real `tailscale`.

## tn-qa-c: Tailscale SSH on real machines

The second pass of plan section 13's `tn-qa`: Part C. It ran from this Mac in a sandbox
home, against devbox (Linux, Tailscale 1.106.4), which already runs Tailscale's SSH
server. **No Tailscale setting was changed on any machine**, so turning it on, and the
undo, still haven't run for real. "Not checked" has the steps.

### Fixed

- **Workers that still report were called cut off.** When devbox stopped offering
  Tailscale SSH and the connection dropped, Shelbi went back to keys and told the
  orchestrator "Workers there can't report back. Restart them". The worker had missed
  one report. Shelbi now asks whether the reverse forward answers where it was, and
  says so only when it doesn't (`Over::replaced`).
- **Tailscale refusing a sign-in read as a machine that is off.** `machine check`,
  `setup` and `status` said "couldn't reach … Check the machine is on", and `doctor`
  said "it ended without saying why". They now give Tailscale's reason and name the
  tailnet policy. A wait for an approval gives its link.
- **A wrong host key read as "@@@@@@@@@@@ … fix its entry in ~/.ssh/known_hosts".** The
  row of `@`s is never the reason now, with or without Tailscale. On Tailscale SSH the
  message is the one the rest of Shelbi uses, since that key isn't in the user's file.
- **In a terminal with only remote projects the setting did nothing.** With no daemon,
  only the desktop app brought a machine in line. `shelbi remote connect` and the TUI's
  launch screen now do it before they connect (`settle_before_connecting`). It asks
  nothing for someone who never turned Tailscale SSH on.
- **A dropped terminal reconnected the old way.** Its `ssh` arguments were built once.
  They are now built for each attempt.
- **`shelbi tailscale ssh devbox on` printed an internal log line** above its answer.

### Checked live

| What | Result |
|---|---|
| devbox with the setting off | The order is a look at the shared connection, one sign-in that hears Tailscale, then the command. Dispatch and reports work over the Unix forward, and over TCP with the first port taken (47101, and saved) |
| Dropping that connection | The daemon has it back within 10 s. One 10 s report was missed over Unix, none over TCP |
| Turning the switch on while a worker runs | Saved at once. The connection stays until the worker ends, then changes within a few seconds |
| One machine's choice while busy | Refused: "qa-worker-3 is running on devbox (dev1). Turn this on when it's done." |
| Signing in with Tailscale SSH | Works with no key, against Tailscale's host keys, and with a dead `SSH_AUTH_SOCK`. No approval was asked for. Agent forwarding still works |
| A worker over it, and a drop | Works over TCP and over the Unix forward. No report was lost |
| The wrong host key | Refused. The file was written again within 25 s, and the next connection worked |
| A user the policy doesn't allow | Refused, with Tailscale's reason |
| Row 28, a machine that stops offering it (simulated) | Idle: back to keys at the next status reading. With a worker: kept, and replaced only when it dropped |
| Row 29, Tailscale stops (simulated) | The same. `tailscale`, `doctor` and `machine status` fall back to SSH, and it's all back 57 s after Tailscale returns |
| `__tailnet-lease look` | devbox: on. This Mac: it's the app, so it can't |
| Settings in the TUI, and in the desktop app's views drawn offscreen, over the real reading | The table, the menu and the dialog. Turn On was never pressed |
| No Tailscale (row 1) | 17 commands and every `ssh` they run, compared with `main`, with `tailscale.ssh: true` set. Only `doctor`'s new section, its help line and one clearer error differ. No output mentions Tailscale |
| Only remote projects (row 32) | The first connection to a machine uses keys, later ones use Tailscale SSH, and turning it off under an open session reconnects it |

"Simulated" means a script in `tools.tailscale` that passes on the real
`tailscale status` and edits it. devbox itself went on as before.

### Not checked

Each needs something nobody has agreed to yet. `sandbox` is a home of its own
(`SHELBI_ROOT`), never the live one. `tailscale-ssh-live-qa` has since run the
container steps, the operator check, the stopped SSH server and the old glibc. Its
section says how they went, and why step 7's approvals couldn't run.

- **Turning it on and off, and the undo.** Needs a container on devbox (q-001), a
  single-use ephemeral auth key in `~/.shelbi-tnqa-key` (q-002), and John to edit the
  tailnet policy for the steps that say so.
  1. On devbox: `sudo lxd init --minimal`, `lxc launch ubuntu:24.04 tnqa`,
     `lxc config device add tnqa tun unix-char path=/dev/net/tun`, `lxc restart tnqa`.
  2. In it: install `openssh-server` and Tailscale, and add a user `qa` with this Mac's
     public key. Copy the key file in, and run
     `tailscale up --auth-key=file:/root/key --hostname=tnqa --operator=qa`. Delete both
     copies of the key file.
  3. In the sandbox, add a machine `tnqa` with the host `qa@tnqa`, and run
     `shelbi machine setup tnqa`. That is also the clean Linux install.
  4. With no `ssh` rule for it in the policy: `shelbi tailscale ssh tnqa on --yes`.
     Expect the refusal and the rule to add. In the container (`lxc exec`),
     `tailscale get ssh` must say `false` within 60 s, and `ssh qa@tnqa` must work.
  5. Again, and kill that `shelbi` with SIGKILL as it signs in. The same must hold.
  6. John adds the rule. Run it again: it signs in. Dispatch a worker, then
     `shelbi tailscale ssh tnqa off --yes`. Note how long open connections hang, how
     soon the hub has the host keys, and whether an early refusal is seen.
  7. John changes the rule to `"action": "check"`. Run it again: it gives a link, and
     waits. Approve it after 2 minutes. Then once more without approving: it's off again
     after 10 minutes.
- **`tailscale set --ssh=false` for someone who isn't the operator.** In the same
  container: `tailscale set --operator=`, then as `qa` run `tailscale set --ssh=false`.
  Expect "Access denied". `shelbi tailscale ssh tnqa on --yes` must then show the steps,
  with `tailscale get ssh` still `false`.
- **A stopped SSH server.** In the container: `systemctl stop ssh.socket ssh`, then
  `shelbi machine check tnqa`. Expect "Connection refused" and how to turn it on.
- **An old glibc.** `lxc launch ubuntu:18.04 tnqa-old`, then `shelbi machine setup` for
  it. Expect a refusal that leaves nothing behind.
- **Afterwards:** `lxc delete -f tnqa tnqa-old`, remove the rule, and if LXD isn't
  staying, `sudo snap remove --purge lxd core26 snapd`.
- **A real sleep and wake** (q-003). With ohmacky awake and a sandbox worker on it, run
  `systemctl suspend` there. Time how long until `tailscale status` says offline, then
  Shelbi, then the event. Wake it, and time the same three and the worker's next report.
- **The desktop app's real window.** This Mac's screen was locked the whole time, and a
  locked session draws no frames. Unlocked: run `desktop/target/debug/shelbi-desktop`
  with the sandbox's `SHELBI_ROOT` and `desktop.cli_path`, and open Settings ▸ General,
  Machines, and the switcher. Don't press Turn On Tailscale SSH.
- **A Mac with the open-source `tailscaled`, and a NAS.** There is none here.

### Found, and left alone

- **A worker started by `shelbi issue resume` loses its way back** when the shared
  connection drops, until it's started again. It reports to a socket of the short-lived
  command that started it, and nobody opens that again. No Tailscale is needed for it,
  and the code is the same on `main`. It wasn't run on `main`. Fixed
  since (`resume-keeps-reporting`): the daemon starts a resumed worker, as it does a
  dispatched one, so it reports through the daemon's forward.
- **Workers on a machine are started with the hub's `$SHELL`** (`workspace_session.rs`,
  `remote_session.rs`), so a shell that only the hub has should keep them from starting.
  Also the same on `main`. Reproduced and fixed since (`remote-worker-shell`): they run
  under the remote user's own login shell. It was `remote_session.rs` and `workspace.rs`;
  `workspace_session.rs` already did that.
- **`auto` right after `off` can be refused** with "Shelbi is already changing how it
  connects to devbox", for the few seconds the daemon takes.
- **When the far terminal drops, the reconnect notice is written over its last screen.**
  The same on `main`.

### Verified

- Root: `cargo clippy --workspace --all-targets -- -D warnings`, and
  `scripts/ci/check-test-home.sh --no-fail-fast`. Three tests failed in the full run.
  `a_signalled_session_records_the_signal_and_its_sender` always fails on this Mac.
  `folder_mode_commits_to_the_rolling_branch_and_keeps_one_pr` and
  `a_pane_whose_session_is_gone_offers_relaunch` failed with the Mac at a load of about
  500, and each passed three times out of three alone.
- `desktop/`: build, clippy with `-D warnings`, and every test.
- `site/`: lint and build.
- Captures are in the project's `scratch/tailnet-machines/tn-qa-c/`.

## tailscale-ssh-live-qa: turning it on and off for real

`tn-qa-c` changed no Tailscale setting anywhere, so turning a machine's Tailscale SSH
server on and off, and the undo the machine runs by itself, had only run against a
scripted `tailscale`. This pass ran them once for real, on throwaway LXD containers
on devbox, from this Mac in a sandbox home (`SHELBI_ROOT`, with the live hub's
sockets unset). Tailscale settings changed only inside the containers.

### The rig

- `tnqa`: Ubuntu 24.04, Tailscale 1.106.6, `openssh-server`, a user `qa` with this
  Mac's key, joined with a single-use ephemeral key as `--operator=qa`.
- This Mac is tagged (`tag:thirty-two-pixels`), and a tagged machine can only use
  Tailscale SSH on tagged machines. Untagged, `tnqa` wasn't even among this Mac's
  peers. John tagged it `tag:tnqa` and added a grant from `tag:thirty-two-pixels`
  to it on every port, with no `ssh` rule. The undo listens on a tailnet port other
  than 22, so a grant for port 22 only wouldn't have done.
- Release v0.17.0 predates the lease (`__tailnet-lease`), so after the clean
  install the container got this branch's own Linux build (cross-built with
  `zig cc` for glibc 2.31).
- Workers: a project with a workspace on `tnqa`, run by a fake agent that reports
  to the hub every 10 seconds and logs each answer.
- `tnqa-old`: Ubuntu 18.04 (glibc 2.27), reached through devbox, not on the
  tailnet.

### Checked live

| Step | Result |
|---|---|
| 3. Setup on the clean container | Release 0.17.0 installed in 12 s |
| Turning it on against that release | "The Shelbi on tnqa is too old to undo this. Update it first." Nothing changed |
| 4. On, with no `ssh` rule | Refused in 12 s, with the rule to add (`tag:thirty-two-pixels` to `tag:tnqa`, user `qa`) and the narrower `tag:shelbi-hub` form. The container was on for about 4 s, then back to `false`. The SSH key still worked |
| 5. The hub's `shelbi` SIGKILLed at "Signing in" | The container turned it back off 60 to 61 s after the kill (sampled every second): the 60 s lease. The SSH key still worked |
| 6. On, with the rule | 8 s. On at the container 1 s after the change. This Mac had its host keys and signed in 6 s after it, with no refusal on the way |
| A worker over it | Ran under `tailscaled be-child ssh`, and reported every 10 s over the Unix forward, all answered |
| On, or off, with that worker running | Refused: "tnqa-worker is running on tnqa (w1). Turn this off when it's done." The server stayed on |
| 6. Off, idle | 8 s. Off at the container 2 s in, then signed in with the key. Back to `plain`, and `turned_on_by_shelbi` cleared |
| Open connections, at either change | Tailscale ended its own SSH sessions at once when turned off. The plain sessions open before a change are left half-open (below) |
| `qa` not the operator | `tailscale set` as `qa` says "Access denied". Shelbi says the change needs sudo and gives the steps by hand. Nothing changed |
| A stopped SSH server | "Connection refused. Turn on SSH on qa@tnqa ... `sudo systemctl enable --now ssh`", then "Tailscale reaches tnqa directly (12 ms), but nothing accepted SSH there." |
| An old glibc (18.04) | "Shelbi 0.17.0 doesn't run on tnqa-old: ... `GLIBC_2.29' not found. Nothing on tnqa-old was changed." in 14 s. It left an empty `~/.shelbi/bin` (fixed) |

### Fixed

- **A turn whose command was killed left every `ssh` failing.** Step 5 killed the
  hub's `shelbi` after it had switched its own connections to Tailscale SSH. The
  machine undid the change, and with no daemon nothing switched them back, so the
  next command said "Host key verification failed". `turn` and `check` now settle
  the connection first, as `shelbi remote connect` already did
  (`settle_before_connecting`). With a daemon, its tick did that already.
- **A log line above the answer.** After a change closes the shared connection,
  the next one found no master, or the old landing socket, and printed
  `WARN reverse-forward probe failed; repairing`. That line is debug now. A repair
  that fails is still reported, where it was.
- **"Update it first" didn't say how.** The CLI adds "Run `shelbi machine setup
  tnqa`, then this again." where the clients offer Set Up or Update.
- **`off` on a busy machine asked first, then refused.** It refuses first now, as
  `on` did.
- **A refused setup left an empty `~/.shelbi/bin`.** The install script removes the
  folders it made when nothing was installed in them.

### Not checked

- **Step 7, the approval in a browser and the off-again after 10 minutes.**
  Tailscale refused a `"check"` rule here: `[ssh] "check" action does not support
  tags in src`. Every machine on John's tailnet that would sign in is tagged, and
  no machine was retagged for this. So `NeedsApproval`, its link, the 15 s keeps
  and `NotApproved` after `MOST` have still only run against the fake. Where the
  hub is tagged, as here, Tailscale can't ask for an approval at all.
- **The hub's `tailscale` reading during the wait for host keys**, beyond the 6 s
  seen once.
- From `tn-qa-c`: a real sleep and wake, the desktop app's real window, and a Mac
  with the open-source `tailscaled` or a NAS.

### Found, and left alone

- **A change strands the plain sessions that were open.** Shelbi closes its shared
  connections on purpose, but by then port 22 is Tailscale's, so their end never
  reaches the machine's `sshd`. Their sessions there, and the `shelbi relay` in
  each, stay until TCP keepalive drops them, about 2 hours with `sshd`'s defaults.
  They hold nothing. The dialog already says open connections will hang.
- **Shelbi's shared connections leave a hub landing socket in the machine's
  `/tmp`**, setup's too, as they always have. It isn't setup's own.
- **A rule Shelbi suggests is never `"check"`**, and for a tagged hub it can't be,
  so the approval path only matters for an untagged hub.

### Verified

- `cargo build`, and `cargo clippy --workspace --all-targets -- -D warnings`.
- The tests of what changed: the CLI's `tailscale::ssh`, `shelbi-ssh`, and
  `shelbi-orchestrator`'s `machine::`, which runs the install script against a
  fake binary that wants a newer glibc.
- Cleanup: both containers, their images, and the pool, network and profile
  devices `lxd init` made are deleted, so LXD is as it was before. LXD itself
  stays. The auth key was never printed, and is gone from this Mac, devbox and the
  container. `tnqa` logged out of the tailnet. The host keys added to
  `~/.ssh/known_hosts` and the sandbox home are gone.
