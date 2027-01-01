# Shelbi

Shelbi is an open-source agent orchestrator: you talk to one orchestrator
agent, which dispatches tasks to worker agents (Claude Code, Codex, aider,
anything with a CLI) running in parallel, locally and over SSH. Each agent runs
in its own Shelbi session (a small detached process owning one PTY), so Shelbi
has no dependency beyond its own binary, `git`, and the agent CLI. The repo is
a Rust workspace plus a Next.js marketing/docs site.

## Layout

- `crates/shelbi-cli`: the `shelbi` binary (command routing, wizard, hub daemon)
- `crates/shelbi-core`: shared domain types
- `crates/shelbi-orchestrator`: orchestrator bootstrap, dispatch, workspace
  lifecycle, workflow actions, and git integration
- `crates/shelbi-state`: markdown + frontmatter state IO
- `crates/shelbi-proto`: frame and message types for the session protocol
- `crates/shelbi-session`: the `shelbi __session` process (one PTY + one
  headless terminal emulator per session, detached from its launcher)
- `crates/shelbi-client`: client side of the session protocol (discover, spawn,
  connect, request, stream output and events)
- `crates/shelbi-client-core`: the part of `shelbi-client` a phone runs
  (connection, reader, the hub's end of the relay, the remote API client) over
  any byte stream. Only `shelbi-proto`, `shelbi-remote-api` and `thiserror`;
  local sockets sit behind its `local` feature.
  `shelbi-client` re-exports it whole. Check a change to it with
  `scripts/ci/check-phone-crate.sh` (iOS and Android; CI runs it too)
- `crates/shelbi-remote-api`: the remote API's messages (what Shelbi Remote
  reads and does on a hub), types only. Agreed by feature, never by version:
  only add within a feature, and keep each release's recorded answers
  (`recorded/`, `scripts/release/record-remote-api.sh`). The hub's end is
  `shelbi-orchestrator`'s `remote_api`
- `crates/shelbi-term`: toolkit-independent session rendering (emulator,
  scrollback, selection, search, input encoding)
- `crates/shelbi-app`: shared, toolkit-independent application model (nav,
  command registry, view models, background refresh)
- `crates/shelbi-tui`: ratatui dashboard (the TUI client)
- `crates/shelbi-palette`: fuzzy command palette (Ctrl+P by default) for the TUI
- `crates/shelbi-agent`: pluggable agent CLI runners
- `crates/shelbi-ssh`: local/SSH command execution wrapper
- `crates/shelbi-docs`: the docs' storage library, copied from ContextStore's
  Rust core (same on-disk format as a ContextStore space: `.contextstore/`,
  `.csignore`, Markdown by path). Synchronous; no git2, no tokio
- `desktop/`: the native desktop client (gpui; macOS, Linux, Windows), a
  sibling of the TUI over `shelbi-app`. Its **own Cargo workspace** (excluded from the root one, own
  `Cargo.lock` and `rust-toolchain.toml`); gpui types never leave it. Read
  `desktop/README.md` first; status docs are indexed in
  `desktop/docs/README.md`
- `sim/`: `shelbi-sim`, the process that runs one iOS or Android simulator. Its
  **own Cargo workspace** too, so its gRPC and async libraries stay out of the
  CLI and the hub. The store and the hub's side of it are in `shelbi-state` and
  `shelbi-orchestrator` (`simulators.rs`). Read `sim/README.md` first
- `site/`: Next.js marketing and docs site (has its own AGENTS.md)
- `scripts/`: install script; release scripts in `scripts/release/`
- `docs/`: release runbooks
- `<machine.work_dir>/.shelbi/wt/`: persistent workspace worktrees. Never touch
  another workspace's worktree.

## Build, test, lint

- `cargo build --workspace`
- `cargo test --workspace` (session tests run real PTYs in-process; no external
  binary is required)
- `cargo clippy --workspace --all-targets -- -D warnings`
- Site: `cd site && npm run lint && npm run build`
- Desktop (from `desktop/`, never part of the root `--workspace` commands):
  `cargo build`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.
  Desktop CI is manual (`desktop-ci.yml`), so run these yourself before
  handing off any change under `desktop/`. A change to a shared crate the
  desktop uses (`shelbi-app`, `shelbi-term`, `shelbi-client`, `shelbi-state`,
  ...) runs both sets, and must not move the root `Cargo.lock` (root MSRV is
  Rust 1.88: `cargo check --workspace --locked`).
- Simulators (from `sim/`, never part of the root `--workspace` commands):
  `cargo build`, `cargo clippy --all-targets -- -D warnings`, `cargo test`. CI
  runs them on Linux (`sim-ci.yml`) over pretend devices. Its tests also cover
  `shelbi_orchestrator::simulators`, so run them after changing that.

## Tests never touch the real Shelbi home

Every test that touches project state runs under its own `SHELBI_HOME` or
`SHELBI_ROOT`. Two things enforce it:

- `shelbi_state::root` panics when a `cargo test` binary, in any crate, resolves
  the live home, and ignores a live hub socket inherited from a worker pane. A
  panic naming `SHELBI_HOME` means the test needs a home of its own (each crate
  has a helper, such as `crate::test_lock::isolated_home()` in
  `shelbi-orchestrator`). A panic on a background thread doesn't fail the test,
  but it stops the write, and it shows in the `--nocapture` output. The two UI
  clients' test binaries (`shelbi-tui`, `desktop/`) instead fall back to one
  throwaway home per process (`mount_shared_test_home`), because their fixtures
  start background jobs that outlive any one test.
- `scripts/ci/check-test-home.sh` runs the root suite under a throwaway `$HOME`
  and fails if a `.shelbi` appears there, including from a `shelbi` binary a test
  spawned. CI runs its `--verify` mode after the tests. It is the run to use from
  a worker pane, since the live hub's own writes can't be mistaken for a leak.

## Two clients, one model (TUI and desktop parity)

The TUI and the desktop app render the same `shelbi-app` models and run the
same command registry. Keep them at parity:

- A new `CommandKind` needs its effect in `shelbi-app`, a scenario in
  `crates/shelbi-app/tests/command_scenarios.rs`, and an arm in both
  clients' exhaustive matches (`desktop/src/commands.rs`, the TUI's
  `dispatch_effect` in `crates/shelbi-tui/src/shell/mod.rs`). None of these
  matches has a wildcard arm; don't add one, and don't add a
  "not implemented" path in either client.
- A new public field on a `shelbi_app::view` model needs a row in
  `desktop/docs/parity.md` saying where each client shows it
  (`crates/shelbi-app/tests/parity_doc.rs` fails until it has one).
- Each client has a smoke test that runs every registry command through its
  real UI path (TUI: `every_registry_command_runs_from_the_palette`;
  desktop: `desktop/src/app_smoke.rs`). Keep them passing.
- Toolkit-free logic found in one client moves into `shelbi-app` rather than
  being duplicated in the other.

## Changing shipped defaults (existing installs don't get them for free)

Shelbi copies its default agent instructions, `zenmode.md`, workflows, keys, and
other config into each project at `shelbi init`. After that the project owns its
copy — users edit them freely and Shelbi's self-heal preserves those edits. So
**editing a shipped default template only reaches NEW projects.** Every
already-initialized project keeps its forked copy untouched.

When you change a default that existing projects should adopt, pair the template
edit with a **config-upgrade sniffer** so existing installs self-heal on next
boot (`crates/shelbi-cli/src/commands/config_upgrade.rs`; surfaces in
`config_surfaces.rs` already include `zenmode.md`, per-agent `instructions.md`,
workflows, and the global/project YAMLs):

- **Auto-healable** (deterministic, non-lossy rewrite): add an `AutoHeal` sniffer
  plus its write-back in `config_upgrade_apply.rs`. The on-start pass applies it
  and discloses a `config-upgrade` line per project on `events.log`.
- **Needs judgment** (user-customizable prose, ambiguous, or potentially lossy —
  most instruction / `zenmode.md` changes): add a `NeedsJudgment` sniffer. It is
  written to the findings file the orchestrator ingests at boot, and the
  orchestrator repairs its own copy with judgment, preserving customizations.
  When unsure, classify `NeedsJudgment` rather than risk a lossy auto-heal.

A PR that edits a `*.template` / default config (or a shipped workflow /
instructions file) but adds no config-upgrade sniffer is incomplete for existing
users. Ship both.

## Git discipline

- Never commit on `main`. At `shelbi init` (with disclosure) Shelbi installs a
  context-scoped pre-commit guard in the hub checkout; it blocks commits to a
  protected branch ONLY from inside a Shelbi-managed agent pane (which exports
  `SHELBI_MANAGED_CONTEXT`), so a human's plain-shell commits are never
  governed. It's refresh-only on later opens (never silently created), removable
  with `shelbi guard uninstall`, cleaned up on teardown, and never overwrites a
  user-authored hook. Work happens on task branches cut by dispatch (e.g.
  `jlong/<task-id>`) or `fix/<slug>` branches for hand fixes.
- `main` is protected: changes land only via squash-merged PRs.

## Conventions

- "Shelbi" capitalized in prose; lowercase `shelbi` for the binary, paths, and
  commands.
- No em dashes in site copy or docs prose.
- Releases: the tag `vX.Y.Z` must equal the workspace Cargo version (enforced
  by `scripts/release/check-version.sh`). Runbook: `docs/release.md`.

## Special branches

- `docs/planning` is an orphan branch holding the ContextStore mirror
  (markdown only, no code). Never rebase or merge it with `main`.
