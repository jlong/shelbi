# shelbi doctor

Status: draft for the user's review (2026-12-06). Nothing filed yet.

## Why

A user on 0.15 (2026-12-06) saw their workspaces blink and say "Daemon unreachable · polling", and the orchestrator pane kept dying with "Session exited — restarting (4/5)", on both the host and a remote window. The cause was almost certainly a daemon that kept dying or being replaced. Pinning it down took a back-and-forth of "which binary, is it Tailscale, is it SSH". Every clue was on their machine. They just had no way to see it.

Today `shelbi doctor` only reports the GitHub API budget. The awesome version is the first thing anyone runs when Shelbi feels wrong. In one screen it tells you what's broken, why, and the exact command that fixes it, and in one more command it produces a redacted bundle you can send us.

## Principles

1. **Answers, not data.** Every check ends in a verdict (ok / warn / fail) and, when it isn't ok, one sentence saying what's wrong plus the fix: a command to run, or `--fix`.
2. **Fast and safe by default.** A plain `shelbi doctor` finishes in under ~3s, changes nothing, never restarts anything, and never touches the hub's processes. Slow or invasive checks are opt-in.
3. **Learned from real failures.** Each check exists because the failure burned someone. The catalog below is drawn from our incident history, so the doctor knows Shelbi's actual failure modes, not generic ones.
4. **Works when everything else is broken.** No daemon, no network, a half-written config, a full disk: doctor still runs and says so. It never needs the daemon to diagnose the daemon.
5. **Private.** Output and bundles redact tokens, keys, emails, hostnames (optionally) and issue text by default.

## The experience

```
$ shelbi doctor

Shelbi 0.15.2 · project bevrm · macOS 15.2 (arm64)

Install
  ✓ shelbi CLI         0.15.2  /opt/homebrew/bin/shelbi
  ✗ second shelbi      0.14.1  ~/.cargo/bin/shelbi  (earlier on PATH for login shells)
      → Two Shelbi installs are fighting over the daemon. Remove the old one:
        cargo uninstall shelbi        (or: rm ~/.cargo/bin/shelbi)
  ✓ desktop app        0.15.2  /Applications/Shelbi.app

Daemon
  ✗ hub daemon         restarted 14× in the last 10 min (last exit: SIGTERM from pid 4121, shelbi 0.14.1)
      → Caused by the second install above. After removing it: shelbi daemon install && shelbi daemon restart
  ⚠ launchd plist      points at ~/.cargo/bin/shelbi, not the CLI you're running
      → shelbi doctor --fix rewrites it (shows the diff first)
  ✓ socket             ~/.shelbi/hub.sock  answers in 4 ms

Sessions
  ✗ orchestrator       crash loop: 4 restarts, supervisor about to give up
  ✓ workspaces         5 declared, 5 worktrees present

Machine
  ✓ disk               212 GiB free
  ✓ ssh-agent          2 keys loaded (SSH_AUTH_SOCK live)
  ✓ claude             2.4.1, logged in
  ✓ gh                 logged in as …, 4812/5000 API budget

Remote
  ✓ studio (alex@studio)  reachable over ssh in 120 ms, shelbi 0.15.2 there, daemon up

2 problems, 1 warning.  Run `shelbi doctor --fix` to repair what can be fixed safely,
or `shelbi doctor --bundle` to save a report you can send to Shelbi support.
```

- Grouped sections, each line a check, with color and symbols (✓ ⚠ ✗ …). A spinner shows on checks still running, and the rows fill in live.
- Causes are correlated across sections. The daemon restarts point at the second install, so the report says "caused by" instead of listing three unrelated failures.
- Healthy sections collapse to one line (`✓ Machine: disk, ssh-agent, claude, gh`) unless you pass `--verbose`.
- Exit code: 0 ok, 1 warnings, 2 failures, so scripts and agents can gate on it.

## Modes

| Command | What it does |
|---|---|
| `shelbi doctor` | The fast, read-only checkup above (~3s). |
| `shelbi doctor --watch [60s]` | Observes over time and reports **flapping**: daemon restarts, socket up and down, pane deaths, board refresh failures, rate-limit 403s, with a live timeline. This is the mode that would have caught the 0.15 report in a minute. |
| `shelbi doctor --fix` | Applies the fixes it can make safely, one at a time. Each fix shows exactly what changes (a diff for files, the command for processes) and asks before applying. `--yes` accepts all. Anything that stops sessions (a daemon restart) is called out and confirmed separately. It never deletes user data, and moves files aside instead. |
| `shelbi doctor --bundle [path]` | Writes a redacted `.zip`: the report as text and JSON, versions, the last N lines of daemon.err, events.log and supervisor history, crash report names, the launchd plist, config with secrets stripped, and `df`. Prints what's inside and the path, so you can attach it to a bug report. |
| `shelbi doctor --remote <host>` | Runs the doctor on a remote Shelbi host over SSH, plus link checks between here and there (reachability, latency, version skew, auth method). |
| `shelbi doctor <area>` | Only one section: `install`, `daemon`, `sessions`, `machine`, `trackers`, `remote`, `project`, `github` (today's budget report moves here). |
| `--json` | Machine-readable, so the orchestrator, the desktop app and support tools can consume it. |

## Check catalog (v1)

Each check names the past incident it would have caught.

**Install**
- More than one `shelbi` on PATH, or on PATH vs launchd vs the desktop app's bundled CLI, with versions (the 0.15 report).
- CLI, daemon and desktop versions all match, and the protocol version is compatible.
- The installed binary is older than the source checkout's last fix, for source builds ("merged fix isn't working" = stale binary).

**Daemon**
- The daemon is running, the pid file matches a live process, and the socket answers a ping (latency).
- Restart history: launchd run count and last exit status, and recent `exit.json` senders. Who signalled it, if anyone (worker `pkill` incidents).
- The launchd plist's binary path and PATH. Does the daemon's PATH contain `gh`, `claude` and `git`? (The daemon PATH outage made the sidebar stick on "Loading…".)
- A daemon from another root or install answering this socket.
- Lock contention: two daemons wanting the same lock.

**Sessions**
- The supervisor's crash-loop state per pane (restarts in the window, gave-up).
- Panes the hub thinks are alive but that are parked at an idle prompt after Maintenance Sleep (`pmset -g log`).
- Workers stranded after a reopen (live but no prompt delivered).

**Workspaces & git**
- Each declared workspace has its worktree, on a sane branch and not detached mid-rebase, and isn't locked.
- Stale local branch refs behind origin (these blocked transition pushes).
- A pre-commit hook Shelbi installed and the user didn't consent to (warn and explain only, never auto-remove).
- `target/` sizes in idle worktrees when disk is tight.

**Machine**
- Free disk (warn under 20 GiB, fail under 5): a full disk looks like a wedged hub.
- ssh-agent: `SSH_AUTH_SOCK` is live and keys are loaded (stale socket after the agent moved; empty agent after a reboot breaks signed commits).
- Keychain responsiveness for `gh auth token` (keychain stalls show up as "no auth token").
- Agent CLIs (`claude`, `codex`, `opencode`): installed, versions, and logged in. That covers devbox workers that died seconds after dispatch.
- Clock skew, for timestamps and CI matching.

**Trackers & GitHub**
- The GitHub API budget (today's doctor), with top callers and time-to-exhaustion.
- Linear: the key is valid and the team resolves.
- Local issues left over from a migration (#2570's heal reports them).

**Project config**
- Config parses; config-upgrade findings (NeedsJudgment and AutoFix) are listed with their fix.
- Workflows validate, danger paths resolve, and agents exist for every status that needs one.

**Remote**
- Each configured machine and remote host: SSH reachable (key vs password auth called out), shelbi version there, daemon up there, and round-trip latency.

## Where it shows up beyond the CLI

- **Desktop:** the "Daemon unreachable" footer becomes a link that opens **Diagnostics**, a native page rendering the same JSON report with Fix buttons and "Save report for support…". Settings ▸ About gets a "Run diagnostics" button.
- **TUI:** a palette command, `Run diagnostics`.
- **Orchestrator:** after a pane death or gave-up, or repeated daemon-unreachable events, it runs `shelbi doctor --json daemon sessions` itself and tells the user the verdict instead of guessing.
- **Support flow:** the bug-report (Feedback) form offers to attach a `--bundle`.

## Architecture

- A `Check` trait in a new crate (or a `shelbi-state::doctor` module): `id`, `section`, `run(ctx) -> Finding { status, summary, detail, fix: Option<Fix>, caused_by: Option<CheckId> }`. `Fix` is either a command to suggest or a typed, previewable action that `--fix` can apply.
- Checks run concurrently, each under a timeout (say 2s), so one hung probe (a keychain stall, a dead SSH host) never blocks the report. A timeout is itself a finding.
- A small correlation pass after the run links findings ("daemon restarts" caused by "second install").
- Daemon-independent: checks read files, pids, launchd and sockets directly. Daemon-backed checks degrade gracefully when the socket is dead.
- The same JSON schema serves the CLI, the desktop and the orchestrator. Version it.
- Tests: each check gets a fixture-driven unit test, using isolated `SHELBI_HOME`/`SHELBI_ROOT`, fake PATH dirs and fake pid files. Never the real hub.

## Phases

1. **Foundation + Install/Daemon/Machine checks:** the trait, runner, rendering, `--json`, exit codes, and moving today's GitHub budget report under `doctor github`. This alone diagnoses the 0.15 report.
2. **`--watch` and `--bundle`:** flapping detection and the redacted support bundle.
3. **Sessions, Workspaces, Trackers and Config checks, plus correlation ("caused by").**
4. **`--fix`** with previews and consent, starting with plist rewrite, stale-ref fast-forward and moving migrated leftovers aside.
5. **`--remote`, and the desktop Diagnostics page, TUI palette entry and orchestrator auto-run.**

## For the user

1. Is the name and the output style above what you want? Should a bare `shelbi doctor` print everything or the collapsed view?
2. `--fix` scope for v1: should it ever restart the daemon (with a separate confirmation), or only suggest it?
3. Bundles: send to us through the app (needs an endpoint), or save locally only for v1?
4. Should the desktop show a passive health dot (a quiet always-on doctor) when something is wrong, or only on demand?
5. Phase order: ship phase 1 by itself quickly (it answers today's report), or hold for phases 1–2 together?
