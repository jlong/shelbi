# tailnet-machines: offline status, a machine picker, setup and Tailscale SSH

The plan is `Plans/tailnet-machines.md` in the project docs (`shelbi docs read
"Plans/tailnet-machines.md"`). Each subtask squash-merges into
`jlong/tailnet-machines`; this file records what each one landed, the calls it
made, and what was verified.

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
