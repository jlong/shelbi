use anyhow::{Context, Result};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

mod commands;
mod issue_tracker_setup;
mod wizard;

#[derive(Debug, Parser)]
#[command(
    name = "shelbi",
    version,
    // We define our own `--version` flag below so we can bind the short `-v`
    // to it; disable the auto-generated one to avoid a duplicate flag.
    disable_version_flag = true,
    about = "Open-source agent orchestrator for the terminal",
    long_about = None,
)]
struct Cli {
    /// Print version information and exit.
    //
    // Heads-up for a future `--verbose` author: `-v` is conventionally
    // "verbose" in many CLIs, and clap's own default version short is `-V`
    // (uppercase). The user explicitly asked for `-v` -> version, so it lives
    // here (with `-V` kept as an alias). If you add `--verbose`, you'll need
    // to move version off `-v` to resolve the collision.
    #[arg(
        short = 'v',
        short_alias = 'V',
        long = "version",
        action = clap::ArgAction::Version,
    )]
    version: (),

    /// Override the shelbi root directory (default: baked at install time;
    /// also overridable via $SHELBI_ROOT). The flag wins over both env vars
    /// and the compile-time default; `~/.shelbi` is the final fallback. With
    /// `init`, place this before the subcommand; `init --root PATH` names the
    /// project root instead.
    #[arg(long, global = true, value_name = "PATH")]
    root: Option<std::path::PathBuf>,

    /// Project to operate on. Defaults to the project named in $SHELBI_PROJECT
    /// or the registered project whose work_dir contains the current
    /// directory (matched against ~/.shelbi/projects/*.yaml).
    #[arg(long, short = 'p', global = true, env = "SHELBI_PROJECT")]
    project: Option<String>,

    /// Accept the detected `shelbi init` plan without prompts. For other
    /// commands, assume "yes" when an optional confirmation supports it.
    #[arg(long, short = 'y', global = true)]
    yes: bool,

    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Print the orchestrator's bootstrap snapshot. Bare `shelbi status`
    /// emits a concise human summary; `--full` emits the LLM-consumable
    /// payload (board + workspaces + zen + handoff-presence);
    /// `--handoff` prints the project's `handoff.md`
    /// (`~/.shelbi/projects/<name>/handoff.md`) and deletes it. Both flags compose. The legacy `list` subcommand
    /// still prints the project-wide status catalogue.
    Status {
        #[command(subcommand)]
        cmd: Option<commands::status::StatusCmd>,
        /// Emit the full sectioned bootstrap payload (board, workspaces,
        /// zen, handoff-presence). Idempotent — safe to re-run.
        #[arg(long)]
        full: bool,
        /// Print the contents of the project's `handoff.md`
        /// (`~/.shelbi/projects/<name>/handoff.md`) and delete the file.
        /// No-op when absent.
        /// Destructive; separated from `--full` so bootstrap snapshots
        /// stay safe to re-run.
        #[arg(long)]
        handoff: bool,
    },
    /// Send a follow-up message to a running workspace (or legacy spawn
    /// agent). Resolves NAME against the project YAML's `workspaces:`
    /// block first, then falls back to the legacy spawn agent registry.
    Send { id: String, message: String },
    /// The built-in diff view's review threads: read them, and answer one where
    /// the reviewer reads it.
    Diff {
        #[command(subcommand)]
        cmd: commands::diff_comment::DiffCmd,
    },
    /// Push a message to a task's workspace via the file-based message log
    /// (`<worktree>/.shelbi/messages/<task-id>.log`). Distinct from `send`:
    /// `send` injects keystrokes into the agent session; `message` appends a
    /// durable JSON record the workspace tails and (best-effort) acks.
    ///
    /// The push being durable is NOT the same as the worker having read it:
    /// use `--wait` (blocks, exits non-zero if the ack window elapses) or
    /// `shelbi message status <msg-id>` to learn the real delivery outcome.
    #[command(args_conflicts_with_subcommands = true)]
    Message {
        /// Query a previously pushed message's delivery status instead of
        /// sending. `shelbi message status <msg-id>`.
        #[command(subcommand)]
        status: Option<commands::message::MessageStatusCmd>,
        /// Issue id whose assigned workspace receives the message.
        id: Option<String>,
        /// Message kind.
        #[arg(value_enum)]
        kind: Option<commands::message::MessageKind>,
        /// Message body.
        body: Option<String>,
        /// Question id this message replies to (sets `in_response_to`).
        /// Typically paired with `kind = reply`.
        #[arg(long = "in-response-to", value_name = "QUESTION-ID")]
        in_response_to: Option<String>,
        /// Block until the worker confirms delivery (an `ack=worker` event),
        /// polling the events stream. Optional value overrides the wait
        /// window in seconds (default 120). Exits non-zero if the window
        /// elapses without a confirmation — so a non-interactive caller can
        /// tell "delivered" from "queued but never read".
        #[arg(long, value_name = "SECS", num_args = 0..=1, default_missing_value = "120")]
        wait: Option<u64>,
    },
    /// Read the clarification questions workers have asked: the full text
    /// behind each `kind=clarification` events line, and which are still
    /// open. Answer with `shelbi message <task> reply --in-response-to <id>`.
    Question {
        #[command(subcommand)]
        cmd: commands::question::QuestionCmd,
    },
    /// Reminders for the orchestrator: `remind in 1h "..."`, `remind at 15:00
    /// "..."`, `list`, `cancel`. The hub writes a `reminder` line to
    /// `events.log` when one comes due.
    Remind {
        #[command(subcommand)]
        cmd: commands::remind::RemindCmd,
    },
    /// Watched jobs: `job run -- <cmd>` (detached), `job watch --pid | --ci |
    /// --pr`, `list [--all]`, `log <id> [-n N] [-f]`, `cancel`. The hub writes
    /// a `job` line to `events.log` when each finishes, and keeps it in the
    /// job history (`job list --all`).
    Job {
        #[command(subcommand)]
        cmd: commands::job::JobCmd,
    },
    /// Simulators: `sim list`, `start "iPhone 17"`, `install`, `launch`,
    /// `screenshot`, `tap`, `swipe`, `type`, `button`, `rotate`, `logs`,
    /// `stop`. Run an app and check it from the terminal.
    Sim {
        #[command(subcommand)]
        cmd: commands::sim::SimCmd,
    },
    /// Ensure a workspace's session is up so the TUI can show it: a no-op for a
    /// workspace mid-task (dispatch owns its agent session), or a plain
    /// interactive login shell in the worktree for an idle workspace.
    Open {
        /// Name of the workspace to open.
        name: String,
    },
    /// Read and write the project's docs (plans, designs, decisions): a CLI
    /// shaped like `cstore`, through the hub.
    // `shelbi wiki` (the command's name before Documentation was called
    // that) still works, as a hidden alias.
    #[command(help_template = commands::docs::HELP_TEMPLATE, alias = commands::docs::LEGACY_COMMAND)]
    Docs(commands::docs::DocsArgs),
    /// Manage the project's Kanban issue board.
    Issue {
        #[command(subcommand)]
        cmd: commands::issue::IssueCmd,
    },
    /// Deprecated alias for `issue`. Prints a deprecation notice and forwards
    /// to `shelbi issue`. Kept so existing scripts and muscle memory keep
    /// working through one release; prefer `shelbi issue`.
    #[command(hide = true)]
    Task {
        #[command(subcommand)]
        cmd: commands::issue::IssueCmd,
    },
    /// Record and read the project's changelog: a blog-style record of what
    /// has shipped, one entry per merge.
    #[command(after_long_help = commands::changelog::LINK_HELP)]
    Changelog {
        #[command(subcommand)]
        cmd: commands::changelog::ChangelogCmd,
    },
    /// Operate on the issue-tracker backend itself (e.g. `migrate` between
    /// `file_system`, `github` and `linear`).
    IssueStore {
        #[command(subcommand)]
        cmd: commands::issue_store::IssueStoreCmd,
    },
    /// Connect to an external issue tracker and inspect the connection:
    /// `shelbi tracker linear login|connect|status|sync|teams|projects|labels|users`,
    /// `shelbi tracker disconnect`.
    Tracker {
        #[command(subcommand)]
        cmd: commands::tracker::TrackerCmd,
    },
    /// Inspect and control the project's declared workspace pool.
    Workspace {
        #[command(subcommand)]
        cmd: commands::workspace::WorkspaceCmd,
    },
    /// Deprecated alias for `shelbi workspace`. Will be removed in a future
    /// release — see the stderr nag emitted on invocation.
    #[command(hide = true)]
    Worker {
        #[command(subcommand)]
        cmd: commands::workspace::WorkspaceCmd,
    },
    /// Inspect and manage the project's `agents/<name>/` workspaces:
    /// `list`, `show`, `new`, `edit`.
    Agent {
        #[command(subcommand)]
        cmd: commands::agent::AgentCmd,
    },
    /// Find or install a compatible `shelbi` binary on the project's remote
    /// machines: `setup <name>`, `status [<name>]`.
    Machine {
        #[command(subcommand)]
        cmd: commands::machine::MachineCmd,
    },
    /// Manage the project's workflow definitions (status sets).
    Workflow {
        #[command(subcommand)]
        cmd: commands::workflow::WorkflowCmd,
    },
    /// Manage projects (add, ...).
    Project {
        #[command(subcommand)]
        cmd: commands::project::ProjectCmd,
    },
    /// Discover and validate Shelbi-owned configuration. The existing
    /// keybinding commands remain available alongside `inventory` and `lint`.
    Config {
        #[command(subcommand)]
        cmd: commands::config::ConfigCmd,
    },
    /// Runtime health checks for the project: the machines it reaches over SSH,
    /// and its GitHub API budget: the observed
    /// request rate, remaining budget, projected time-to-exhaustion, and a
    /// warning (naming the top callers) when a budget would run out within 30
    /// minutes at the current rate.
    Doctor,
    /// How Shelbi uses Tailscale on this computer: what was found, each
    /// setting, and your tailnet's machines. `on` and `off` set "Use Tailscale
    /// for machine status", `ssh` connects with Tailscale SSH, and `tag` sets the
    /// tag whose machines are listed first when you add one. Also in Settings ▸
    /// General.
    // Hidden whether or not Tailscale is here, so help reads the same for
    // everyone and never looks for it.
    #[command(hide = true)]
    Tailscale {
        #[command(subcommand)]
        cmd: Option<commands::tailscale::TailscaleCmd>,
    },
    /// Inspect the hub-global workspace-state transition log.
    Events {
        #[command(subcommand)]
        cmd: commands::events::EventsCmd,
    },
    /// Run the hub-side daemon that listens on `~/.shelbi/hub.sock`
    /// (overridable via `$SHELBI_HUB_SOCK`) for worker messages and
    /// appends `event`-verb payloads to `~/.shelbi/events.log`. Bare
    /// `shelbi daemon` (no subcommand) is the foreground entry; clients start
    /// it on demand. `status`, `stop`, and `restart` act on the daemon of the
    /// current root only (the pid in its `shelbi.pid`).
    Daemon {
        #[command(subcommand)]
        cmd: Option<commands::daemon::DaemonCmd>,
    },
    /// Detach clients from the one running session, leaving every session and
    /// agent running in the background.
    ///
    /// Shelbi runs a single long-lived session that multiple clients (terminal
    /// windows today) can attach to at once. `shelbi detach` detaches every
    /// attached client and prints how many; `shelbi detach <client-id>` detaches
    /// just one; `shelbi detach --list` lists the attached clients without
    /// detaching. There is no `shelbi attach` — plain `shelbi` reattaches to the
    /// running session (or starts one). Exits 0 whether or not any client was
    /// attached.
    Detach {
        /// Detach only the client with this id (from `shelbi detach --list`).
        /// Omit to detach every attached client.
        #[arg(value_name = "CLIENT_ID")]
        client_id: Option<String>,
        /// List the attached clients without detaching any.
        #[arg(long)]
        list: bool,
    },
    /// Attach this terminal to a workspace's session, rendered full-screen.
    /// Detach with the configured key (default Ctrl+]).
    Attach {
        /// Name of the workspace (session) to attach to.
        workspace: String,
        /// Key that detaches from the session. Default `ctrl-]`.
        #[arg(long, default_value = "ctrl-]")]
        detach_key: String,
    },
    /// Initialize a Shelbi project. `shelbi init -y` detects the repository,
    /// runner, and workspace plan, then scaffolds it without prompts.
    /// If more than one supported runner is installed, add `--runner` with
    /// `claude`, `codex`, `opencode`, `grok`, `antigravity` (or `agy`) or `pi`.
    ///
    /// Without `-y`, Shelbi preserves the legacy config-location flow and
    /// offers a choice of *global* mode (config lives at
    /// ~/.shelbi/projects/<name>.yaml) or *in-repo* mode (shared config
    /// committed at <repo>/.shelbi/project.yaml so teammates get it on
    /// clone). Pass `--pick-up` on a cloned repo carrying an existing
    /// in-repo config to register it into your local registry. See
    /// `site/content/docs/concepts/config-modes.mdx` for the full
    /// on-disk layout, migration, and pick-up worked example.
    Init(commands::init::Args),
    /// Run the onboarding wizard. Walks through project setup (auto-filled
    /// from the current git checkout when present) and writes
    /// ~/.shelbi/projects/<name>.yaml. Idempotent — setup is skipped when a
    /// project is already on disk.
    Wizard,
    /// Start the orchestrator agent as the project's orchestrator session.
    Orchestrate(commands::orchestrate::Args),
    /// Machine-readable orchestrator transport primitives.
    Orchestrator {
        #[command(subcommand)]
        cmd: commands::orchestrator::OrchestratorCmd,
    },
    /// Respawn the shelbi-owned panes (sidebar + tasks/machines)
    /// AND the orchestrator pane in place so a freshly installed binary
    /// takes effect — and edits to the orchestrator's instructions /
    /// preamble land without a manual tear-down. The previous
    /// orchestrator is asked to write the project's `handoff.md`
    /// covering its in-flight state; the new instance ingests that
    /// file (then deletes it), so reload carries the orchestrator's
    /// mid-thought context forward. Workspace panes are left alone —
    /// they re-shell into shelbi on every call and pick up the new
    /// binary automatically.
    ///
    /// Pass a target to reload just one part in place without bouncing
    /// the whole hub: `chat` (the orchestrator pane — respawned with its
    /// handoff carried forward), `tasks`, `activity`, `sidebar`, or
    /// `workspace <name>` for a single worker pane. Omitting the target
    /// (or `all`) is the whole-hub reload above.
    Reload {
        /// What to reload: chat, tasks, activity, sidebar, workspace, or
        /// all (default). Omit for the whole hub.
        #[arg(value_name = "TARGET")]
        target: Option<String>,
        /// Workspace name — required when TARGET is `workspace`.
        #[arg(value_name = "NAME")]
        name: Option<String>,
    },
    /// Quit the current project: end its sessions (after the orchestrator
    /// writes its handoff so the next open resumes with context) and mark it
    /// closed. Other projects keep running. Worktrees and branches are left
    /// intact, so the work resumes on the next launch.
    ///
    /// Pass `--all` to quit Shelbi entirely: close every project, end all
    /// sessions, and stop the hub daemon (nothing restarts it).
    ///
    /// With no daemon running, nothing is open — this reports that and exits
    /// cleanly.
    Quit {
        /// Quit Shelbi entirely (every project + the hub daemon) instead of
        /// just the current project.
        #[arg(long)]
        all: bool,
    },
    /// (internal) Own the Codex app-server, exact orchestrator thread, and
    /// remote TUI for one project. Not for direct use.
    #[command(hide = true)]
    #[command(name = "__codex-orchestrator")]
    CodexOrchestrator {
        project: String,
        /// Carry the already-claimed first-project welcome into the native
        /// bridge. Hidden with the internal command and never set by users.
        #[arg(long, hide = true)]
        first_launch: bool,
    },
    /// Toggle Zen Mode or run its primitives. `shelbi zen on/off/pause` flip
    /// the trust boundary for auto-promotion and exact-provenance auto-merge.
    /// `probe` reports facts about a finished branch (checks,
    /// conflict, diff size, danger paths). `pr-create/ci-watch/pr-merge` are
    /// single-purpose PR primitives the orchestrator sequences per its
    /// Merge Conditions prompt policy.
    Zen {
        #[command(subcommand)]
        cmd: commands::zen::ZenCmd,
    },
    /// Build the workspace on the declared minimum Rust version (the
    /// `rust-version` in Cargo.toml), mirroring CI's `msrv` job
    /// (`cargo +<rust-version> check --workspace --all-targets --locked`). Meant
    /// as a `zen.checks.local` entry on Rust tracks so an MSRV break (a lockfile
    /// bump pulling in a dependency that needs newer Rust) is caught before
    /// handoff instead of only in CI. Reads the toolchain from the nearest
    /// Cargo.toml, installs it once if missing, and skips cleanly (exit 0) when
    /// the toolchain can't be provisioned rather than hard-failing.
    #[command(name = "msrv-check")]
    MsrvCheck,
    /// Manage the hub checkout's context-scoped default-branch commit guard
    /// (the Shelbi-managed `pre-commit` hook). `install`/`uninstall`/`status`.
    /// The hook only blocks commits from inside a Shelbi-managed agent pane —
    /// your own shell is never governed.
    Guard {
        #[command(subcommand)]
        cmd: commands::guard::GuardCmd,
    },
    /// Run a single-purpose workflow action primitive. `push-branch`,
    /// `open-pr`, `merge`, `close-pr`, `delete-branch`, and `restack`
    /// are the git/gh primitives the workflow `transitions:` block can
    /// sequence — each is idempotent and silently no-ops when there's
    /// nothing to do. `merge` also auto-fires `restack` on every
    /// not-`Done` child that depends on the merging task.
    Action {
        #[command(subcommand)]
        cmd: commands::action::ActionCmd,
    },
    /// (internal) Crash-recovery check the orchestrator pane wrapper
    /// runs once at start. Not for direct use.
    #[command(hide = true)]
    #[command(name = "__zen-orch-start")]
    ZenOrchStart { project: String },
    /// (internal) Per-tick heartbeat refresh from the orchestrator pane
    /// wrapper's background loop. Not for direct use.
    #[command(hide = true)]
    #[command(name = "__zen-heartbeat")]
    ZenHeartbeat { project: String },
    /// (internal) Start the on-demand hub daemon if it isn't already running,
    /// waiting for its socket. The CLI/TUI open paths call the same helper; this
    /// exposes it for ops and tests. Not for direct use.
    #[command(hide = true)]
    #[command(name = "__ensure-daemon")]
    EnsureDaemon,
    /// (internal) After Update Shelbi replaced this machine's binary: restart
    /// its daemon if it still runs the old one and nothing is in progress here.
    /// Prints what it did as JSON. Not for direct use.
    #[command(hide = true)]
    #[command(name = "__finish-update")]
    FinishUpdate {
        /// Only say what it would do.
        #[arg(long)]
        check: bool,
    },
    /// (internal) Print the control-socket protocol this binary speaks, one
    /// number on stdout. The desktop app asks the CLI it found, when a
    /// daemon's hello reports another protocol, to tell a stale daemon from an
    /// old CLI (they can share a version string). Not for direct use.
    #[command(hide = true)]
    #[command(name = "__control-protocol")]
    ControlProtocol,
    /// (internal) `nc -U <socket>` for hosts without one: send stdin to the
    /// Unix socket, half-close, and print the reply. Shelbi's `nc` shim on
    /// Windows runs it. Not for direct use.
    #[command(hide = true)]
    #[command(name = "__hub-send")]
    HubSend { socket: std::path::PathBuf },
    /// (internal) Graceful-exit clear the orchestrator pane wrapper
    /// runs after the agent returns. Not for direct use.
    #[command(hide = true)]
    #[command(name = "__zen-orch-exit")]
    ZenOrchExit { project: String },
    /// (internal) Best-effort crash-record capture the orchestrator pane
    /// wrapper runs on every exit path (agent return + SIGHUP trap). Writes a
    /// post-mortem only for a genuine crash. Not for direct use.
    #[command(hide = true)]
    #[command(name = "__orch-record-exit")]
    OrchRecordExit {
        project: String,
        /// Short exit token — `exit:<code>` or `signal:SIG<NAME>`.
        reason: String,
        /// Reserved; the orchestrator runs as a session now, so no pane id is
        /// captured. Absent/empty yields a record with no output tail.
        pane: Option<String>,
    },
    /// (internal) Launch wrapper the Review agent runs in place of a workflow
    /// `review:` serve command. Starts the command in its own session /
    /// process group and records its pgid to `$SHELBI_REVIEW_PGID_FILE` so any
    /// teardown path can reap the whole server tree (server + grandchildren)
    /// instead of orphaning it to launchd. Not for direct use.
    #[command(hide = true)]
    #[command(name = "__review-serve")]
    ReviewServe {
        /// The serve command and its args — everything after `--`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        cmd: Vec<String>,
    },
    /// (internal) The detached runner `shelbi job run` starts: runs the
    /// command with its output in the job's `output.log` and writes
    /// `result.json` when it exits. Not for direct use.
    #[command(hide = true)]
    #[command(name = "__job-exec")]
    JobExec {
        id: String,
        /// The command and its args, everything after `--`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        cmd: Vec<String>,
    },
    /// (internal) The runner of a job this machine runs for a hub on another:
    /// what a `shelbi job run` by a worker on a remote machine starts, as the
    /// child of a session. Reports the job's output and result to the hub. Not
    /// for direct use.
    #[command(hide = true)]
    #[command(name = "__job-remote")]
    JobRemote { dir: std::path::PathBuf },
    /// (internal) Tell the runner of a hub's job on this machine where the hub
    /// is now. Run by the hub over SSH after its daemon restarted. Not for
    /// direct use.
    #[command(hide = true)]
    #[command(name = "__job-hub")]
    JobHub { job: String, hub: String },
    /// (internal) The per-session process (remove-tmux backend): own one PTY
    /// and one headless terminal emulator, answer terminal queries with no
    /// client attached, serve clients on a Unix socket, and on child exit write
    /// `exit.json` + `final.txt`. Normally launched detached by a client via
    /// `shelbi_session::spawn_detached`, never run by hand. Not for direct use.
    #[command(hide = true)]
    #[command(name = "__session")]
    SessionProcess(commands::session::Args),
    /// (internal) Print the screen of the console process `pid` is attached
    /// to (a session's pseudoconsole) as JSON: what a session's PTY capture
    /// checks its emulator against on Windows. Not for direct use.
    #[command(hide = true)]
    #[command(name = "__conhost-screen")]
    ConhostScreen { pid: u32 },
    /// (internal) Bridge one stdio channel to every session on this machine
    /// (remove-tmux remote backend). Started by the hub over `ssh <host> shelbi
    /// relay`; it reads/writes the relay protocol on stdin/stdout and holds no
    /// session state. Not for direct use.
    #[command(hide = true)]
    Relay(commands::relay::Args),
    /// (internal) Turn this machine's Tailscale SSH server on or off for a hub,
    /// so that it's undone by itself when nobody can sign in afterwards. Not for
    /// direct use.
    #[command(hide = true)]
    #[command(name = shelbi_state::tailnet::lease::COMMAND)]
    TailnetLease {
        #[command(subcommand)]
        cmd: commands::tailnet_lease::LeaseCmd,
    },
    /// (internal) Ask the user for what an `ssh` prompt wants (a password, a
    /// passphrase, a yes/no) in a macOS dialog and print the answer for ssh.
    /// ssh runs Shelbi as its askpass program with `SHELBI_ASKPASS_HELPER=1`
    /// (handled before argument parsing); this is the same helper by name,
    /// for trying it by hand. Exits non-zero on Cancel.
    #[command(hide = true)]
    #[command(name = "ssh-askpass")]
    SshAskpass {
        /// The prompt to show.
        prompt: Option<String>,
    },
    /// What another machine's Connect to Remote Session dialog reads from
    /// this one over `ssh`: `shelbi remote list [--json]` prints the user,
    /// version, daemon state and projects. Read-only.
    Remote {
        #[command(subcommand)]
        cmd: commands::remote::RemoteCmd,
    },
    /// The clipboard of the device showing this pane, from a command in it, on
    /// whatever machine the pane runs: `copy` takes stdin, `paste` prints the
    /// clipboard once you allow it.
    Clipboard {
        #[command(subcommand)]
        cmd: commands::clipboard::ClipboardCmd,
    },
    /// Inspect and drive the session backend directly: `ls`, `new`, `kill`,
    /// `send`, `key`, `snapshot`. A debug surface over `shelbi-client` /
    /// `shelbi-session` (`shelbi attach <workspace>` is the rendered client).
    /// `history` reads an agent's earlier conversations.
    Session {
        #[command(subcommand)]
        cmd: commands::session_cli::SessionCmd,
    },
}

/// [`Cli::parse`], except that a bad `shelbi docs` command line exits 3
/// ("invalid", as `cstore` does) instead of clap's 2, which `shelbi docs`
/// uses for "not found". Also says whether `--project` was given
/// ([`project_flag_given`]).
fn parse_cli() -> (Cli, bool) {
    match try_parse_cli(std::env::args_os()) {
        Ok(parsed) => parsed,
        Err(e) => {
            let code = if e.use_stderr() && commands::docs::is_docs_invocation(std::env::args_os().skip(1)) {
                3
            } else {
                e.exit_code()
            };
            let _ = e.print();
            std::process::exit(code);
        }
    }
}

/// Windows: stop every child from inheriting this process's own stdio handles.
///
/// A spawn there inherits every inheritable handle the parent holds, and the
/// std handles a caller hands `shelbi` are inheritable. So a session or daemon
/// this run starts detached (with null stdio of its own) still held the
/// caller's stdout pipe open, and `$(shelbi session new ...)` or any capture of
/// a command that started the daemon waited until that child exited. std gives
/// a child that inherits stdio its own inheritable duplicate, so nothing that
/// should get these handles loses them.
#[cfg(windows)]
fn keep_stdio_out_of_children() {
    use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: plain values; the handle stays this process's, only its
        // inherit flag changes.
        unsafe {
            let handle = GetStdHandle(which);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

fn main() -> Result<()> {
    #[cfg(windows)]
    keep_stdio_out_of_children();
    // Before any thread starts, so all of them, and every tool this process
    // runs (the hub's git, ssh and gh), begin with no signal blocked, whatever
    // started it.
    shelbi_core::platform::unblock_signals();
    // The clock the startup phases in `tui.log` are measured against.
    shelbi_tui::startup::mark_launch();
    // ssh running Shelbi as its askpass program: exactly `shelbi "<prompt>"`,
    // with `SHELBI_ASKPASS_HELPER=1` and `SSH_ASKPASS_REQUIRE` set. Before anything parses, logs or touches
    // state: this process only shows the dialog.
    if let Some(code) = shelbi_ssh::askpass::helper_requested() {
        std::process::exit(code);
    }
    // A session's capture reading conhost's screen (Windows): it runs every
    // few hundred milliseconds while a capture records, so before anything
    // else starts. (`Cmd::ConhostScreen` keeps the name parsed and hidden.)
    #[cfg(windows)]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if let [cmd, pid] = args.as_slice() {
            if cmd == shelbi_session::conhost::HELPER_COMMAND {
                if let Ok(pid) = pid.parse() {
                    std::process::exit(shelbi_session::conhost::helper_main(pid));
                }
            }
        }
    }
    let (cli, project_given) = parse_cli();
    commands::note_project_flag(project_given);
    let init_has_project_root = matches!(cli.cmd.as_ref(), Some(Cmd::Init(_)))
        && init_project_root_was_explicit(std::env::args_os());
    // `init` has historically used `--root` for the project root while the
    // top-level CLI uses the same global spelling for Shelbi's state root.
    // clap exposes that shared value in both structs. Preserve conventional
    // scope: before `init` it is the global state root; after `init` it is the
    // project root. `$SHELBI_ROOT` can express a separate state root when the
    // project-root form is used.
    if !init_has_project_root {
        if let Some(root) = cli.root.clone() {
            // Stash before any helper reads the resolved root. `expand_tilde_*`
            // happens inside `resolve()` so the user can pass `~/scratch`.
            shelbi_state::set_root_override(root);
        }
    }
    // Tools located outside the login PATH (`config.yaml` `tools:`, set by
    // the startup requirements check) join the PATH every login environment
    // this process builds: the daemon's own, its sessions', tool detection.
    shelbi_state::tool_paths::install_path_extension();
    // Windows: sessions' PATH leads with Shelbi's stand-ins for POSIX tools Git
    // Bash lacks (`nc -U` for hub sends). A no-op elsewhere.
    commands::win_shims::install();
    if cli.yes {
        // Carried through the environment (like `--root` via the override
        // stash) so deep call sites — the daemon-restart offer in the
        // version gate — don't need `--yes` plumbed through every
        // subcommand's argument struct.
        std::env::set_var(commands::hub_version::ASSUME_YES_ENV, "1");
    }
    init_tracing(cli.cmd.as_ref());
    // Run by a worker's Codex: say which of its threads that worker is in.
    shelbi_orchestrator::workspace::report_codex_thread();

    match cli.cmd {
        None => default_entry(cli.project.clone()),
        Some(Cmd::Status { cmd, full, handoff }) => {
            commands::status::run(cli.project, cmd, full, handoff)
        }
        Some(Cmd::Send { id, message }) => commands::send::run(cli.project, id, message),
        Some(Cmd::Diff { cmd }) => commands::diff_comment::run(cli.project, cmd),
        Some(Cmd::Message {
            status,
            id,
            kind,
            body,
            in_response_to,
            wait,
        }) => commands::message::run(cli.project, status, id, kind, body, in_response_to, wait),
        Some(Cmd::Question { cmd }) => commands::question::run(cli.project, cmd),
        Some(Cmd::Remind { cmd }) => commands::remind::run(cli.project, cmd),
        Some(Cmd::Job { cmd }) => commands::job::run(cli.project, cmd),
        Some(Cmd::Sim { cmd }) => commands::sim::run(cli.project, cmd),
        Some(Cmd::JobRemote { dir }) => commands::job::exec_remote(&dir),
        Some(Cmd::JobHub { job, hub }) => {
            shelbi_orchestrator::job_remote::set_hub(&job, &hub).map_err(|e| anyhow::anyhow!(e))
        }
        Some(Cmd::JobExec { id, cmd }) => commands::job::exec(cli.project, id, cmd),
        Some(Cmd::Open { name }) => commands::open::run(cli.project, name),
        Some(Cmd::Docs(args)) => commands::docs::run(cli.project, args),
        Some(Cmd::Issue { cmd }) => commands::issue::run(cli.project, cmd),
        Some(Cmd::Task { cmd }) => {
            eprintln!(
                "warning: `shelbi task` is deprecated and will be removed in a future \
                 release — use `shelbi issue` instead."
            );
            commands::issue::run(cli.project, cmd)
        }
        Some(Cmd::Changelog { cmd }) => commands::changelog::run(cli.project, cmd),
        Some(Cmd::IssueStore { cmd }) => commands::issue_store::run(cli.project, cmd),
        Some(Cmd::Tracker { cmd }) => commands::tracker::run(cli.project, cmd, cli.yes),
        Some(Cmd::Workspace { cmd }) => commands::workspace::run(cli.project, cmd),
        Some(Cmd::Worker { cmd }) => {
            eprintln!("shelbi: 'worker' is deprecated; use 'workspace' instead.");
            commands::workspace::run(cli.project, cmd)
        }
        Some(Cmd::Agent { cmd }) => commands::agent::run(cli.project, cmd),
        Some(Cmd::Machine { cmd }) => commands::machine::run(cli.project, cmd),
        Some(Cmd::Workflow { cmd }) => commands::workflow::run(cli.project, cmd),
        Some(Cmd::Project { cmd }) => commands::project::run(cli.project, cmd),
        Some(Cmd::Config { cmd }) => {
            // `--project` carries `[env: SHELBI_PROJECT]`, so `cli.project` is
            // `Some` in every Shelbi session even without a CLI flag. `config`
            // needs to distinguish an env-derived project from an explicit one
            // so `--all` doesn't spuriously collide with the ambient value.
            commands::config::run(cli.project, project_given, cmd)
        }
        Some(Cmd::Doctor) => commands::doctor::run(cli.project),
        Some(Cmd::Tailscale { cmd }) => commands::tailscale::run(cmd, cli.yes),
        Some(Cmd::Events { cmd }) => commands::events::run(cmd),
        Some(Cmd::Daemon { cmd }) => commands::daemon::run(cmd),
        Some(Cmd::Zen { cmd }) => commands::zen::run(cli.project, cmd),
        Some(Cmd::MsrvCheck) => commands::msrv_check::run(),
        Some(Cmd::Guard { cmd }) => commands::guard::run(cli.project, cmd),
        Some(Cmd::Action { cmd }) => commands::action::run(cli.project, cmd),
        Some(Cmd::Detach { client_id, list }) => commands::detach::run(list, client_id),
        Some(Cmd::Attach {
            workspace,
            detach_key,
        }) => commands::session_cli::attach_workspace(cli.project, workspace, detach_key),
        Some(Cmd::Init(mut args)) => {
            if !init_has_project_root {
                // A global `--root` is propagated into the subcommand's field
                // by clap because both intentionally share the spelling.
                args.root = None;
            }
            commands::init::run(args, cli.yes)
        }
        Some(Cmd::Wizard) => commands::wizard::run(false).map(|_| ()),
        Some(Cmd::Orchestrate(args)) => commands::orchestrate::run(cli.project, args),
        Some(Cmd::Orchestrator { cmd }) => commands::orchestrator::run(cli.project, cmd),
        Some(Cmd::Reload { target, name }) => commands::reload::run(cli.project, target, name),
        Some(Cmd::Quit { all }) => commands::quit::run(cli.project, all),
        Some(Cmd::CodexOrchestrator {
            project,
            first_launch,
        }) => {
            shelbi_orchestrator::wake::run_codex_bridge(&project, first_launch)
                .map_err(|e| anyhow::anyhow!(e.to_string()))
        }
        Some(Cmd::ReviewServe { cmd }) => commands::review_serve::run(cmd),
        Some(Cmd::SessionProcess(args)) => commands::session::run(args),
        #[cfg(windows)]
        Some(Cmd::ConhostScreen { pid }) => {
            std::process::exit(shelbi_session::conhost::helper_main(pid))
        }
        #[cfg(not(windows))]
        Some(Cmd::ConhostScreen { .. }) => anyhow::bail!("conhost exists only on Windows"),
        Some(Cmd::SshAskpass { prompt }) => {
            std::process::exit(shelbi_ssh::askpass::run_helper(prompt.as_deref().unwrap_or_default()))
        }
        Some(Cmd::Relay(args)) => commands::relay::run(args),
        Some(Cmd::TailnetLease { cmd }) => commands::tailnet_lease::run(cmd),
        Some(Cmd::Remote { cmd }) => commands::remote::run(cmd),
        Some(Cmd::Clipboard { cmd }) => commands::clipboard::run(cmd),
        Some(Cmd::Session { cmd }) => commands::session_cli::run(cli.project, cmd),
        Some(Cmd::ZenOrchStart { project }) => commands::zen_lifecycle::orch_start(&project),
        Some(Cmd::ZenHeartbeat { project }) => commands::zen_lifecycle::heartbeat(&project),
        Some(Cmd::EnsureDaemon) => {
            shelbi_state::ensure_daemon_running().map_err(|e| anyhow::anyhow!(e.to_string()))
        }
        Some(Cmd::FinishUpdate { check }) => commands::daemon::finish_update(check),
        Some(Cmd::ControlProtocol) => {
            println!("{}", shelbi_proto::control::CONTROL_PROTOCOL_VERSION);
            Ok(())
        }
        Some(Cmd::HubSend { socket }) => commands::hub_send::run(&socket),
        Some(Cmd::ZenOrchExit { project }) => commands::zen_lifecycle::orch_exit(&project),
        Some(Cmd::OrchRecordExit {
            project,
            reason,
            pane,
        }) => commands::zen_lifecycle::orch_record_exit(
            &project,
            &reason,
            pane.as_deref().filter(|s| !s.is_empty()),
        ),
    }
}

fn try_parse_cli<I, S>(args: I) -> Result<(Cli, bool), clap::Error>
where
    I: IntoIterator<Item = S>,
    S: Into<std::ffi::OsString> + Clone,
{
    let mut matches = Cli::command().try_get_matches_from(args)?;
    let given = project_flag_given(&matches);
    let cli = Cli::from_arg_matches_mut(&mut matches).map_err(|e| e.format(&mut Cli::command()))?;
    Ok((cli, given))
}

/// Did `--project` / `-p` appear on the command line (as opposed to being
/// resolved from `$SHELBI_PROJECT`)? The top-level flag declares
/// `[env: SHELBI_PROJECT]`, so `cli.project` is `Some` in every Shelbi
/// session; a command that must treat an env-derived project differently from
/// an explicit one can't tell from it. Asked of clap, not of the raw
/// arguments, which also hold the command a `job run` is given
/// (`shelbi job run -- cargo test -p foo`).
fn project_flag_given(matches: &clap::ArgMatches) -> bool {
    matches.value_source("project") == Some(clap::parser::ValueSource::CommandLine)
}

fn init_project_root_was_explicit<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let args = args
        .into_iter()
        .map(|arg| arg.as_ref().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--root" | "--project" | "-p" => index += 2,
            "--yes" | "-y" => index += 1,
            "init" => {
                return args[index + 1..]
                    .iter()
                    .any(|arg| arg == "--root" || arg.starts_with("--root="));
            }
            _ => index += 1,
        }
    }
    false
}

/// `shelbi` with no subcommand. Dispatches based on what's on disk:
///
/// - `--project` / `SHELBI_PROJECT`, or a cwd inside a registered
///   project's `work_dir`, that resolves to a local registration → boot that
///   project's TUI.
/// - an explicit `--project` / `SHELBI_PROJECT` names a project with no
///   YAML on this machine → print a friendly note and fall through to
///   onboarding so the user can set up the project locally. We
///   deliberately re-derive the project name from the chosen root's
///   basename rather than re-using the missing name.
/// - cwd does not resolve to a registered project and no daemon is running
///   (in a terminal) → the launch screen: this machine's projects, the
///   recent remote sessions, Add project and Connect to remote. A project
///   opened there boots its TUI.
/// - first (in a terminal), the startup requirements check
///   ([`shelbi_tui::prereqs::gate`]): nothing shows when every tool that
///   opening the project (or picking one) takes is found; a missing one shows
///   the requirements screen.
/// - cwd does not resolve to a registered project otherwise → onboarding for
///   this cwd, even when other projects already exist. The banner appears
///   only when the Shelbi home itself is new.
fn default_entry(explicit: Option<String>) -> Result<()> {
    let resolved = resolve_or_onboard(commands::require_project(explicit))?;
    let missing_project = match classify_default_route(resolved, project_registration_exists) {
        DefaultRoute::Dashboard(name) => {
            shelbi_tui::startup::log_phase("resolve project", shelbi_tui::startup::since_launch());
            return shelbi_tui::run_main(&name).context("launching shelbi");
        }
        DefaultRoute::Onboarding { missing_project } => missing_project,
    };
    // The startup requirements check with no project to open yet (`run_main`
    // checks for the one it opens).
    if is_interactive() {
        let checked = shelbi_tui::prereqs::gate(None).context("checking your tools")?;
        if checked == shelbi_tui::prereqs::PrereqExit::Quit {
            return Ok(());
        }
    }
    if shows_launch_screen(shelbi_app::launch::route::daemon_state(), is_interactive()) {
        let note = missing_project
            .as_ref()
            .map(|name| format!("There's no local registration for project {name} on this machine."));
        return match shelbi_tui::launch::run(note).context("showing the launch screen")? {
            shelbi_tui::launch::LaunchExit::Open(name) => {
                shelbi_tui::run_main(&name).context("launching shelbi")
            }
            shelbi_tui::launch::LaunchExit::OpenRemote(session) => shelbi_tui::launch::open_remote(&session),
            shelbi_tui::launch::LaunchExit::Quit => Ok(()),
        };
    }
    if let Some(name) = missing_project {
        eprintln!(
            "No local registration for project `{name}` on this machine — \
             let's set up a project here.\n"
        );
    }

    let home = shelbi_state::shelbi_home().map_err(|e| anyhow::anyhow!(e))?;
    let home_existed = home.exists();
    run_wizard_then_dispatch(!home_existed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DefaultRoute {
    Dashboard(String),
    Onboarding { missing_project: Option<String> },
}

/// Whether `shelbi` outside a registered project shows the launch screen:
/// the shared launch routing's call (no daemon running), in a terminal that
/// can show it. Otherwise it onboards as before.
fn shows_launch_screen(daemon: shelbi_app::launch::DaemonState, interactive: bool) -> bool {
    use shelbi_app::launch::{route, Client, LaunchRoute};
    interactive && route(Client::Tui, daemon, None) == LaunchRoute::LaunchScreen
}

fn is_interactive() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

fn classify_default_route<F>(resolved: Option<String>, is_registered: F) -> DefaultRoute
where
    F: FnOnce(&str) -> bool,
{
    match resolved {
        Some(name) if is_registered(&name) => DefaultRoute::Dashboard(name),
        missing_project => DefaultRoute::Onboarding { missing_project },
    }
}

/// Treat the ordinary "no project specified" miss as an onboarding route,
/// while preserving structured state errors. In particular, a cloned
/// in-repo project without its user-local registration must keep directing
/// the user to `shelbi init --pick-up`; silently replacing that config with a
/// new global project would corrupt the established config-mode workflow.
fn resolve_or_onboard(resolved: Result<String>) -> Result<Option<String>> {
    match resolved {
        Ok(name) => Ok(Some(name)),
        Err(error) if error.downcast_ref::<shelbi_core::Error>().is_some() => Err(error),
        Err(_) => Ok(None),
    }
}

/// Whether either supported local registration for `name` is on this
/// machine: the flat global YAML or an in-repo project's split local half.
/// The launch routing's own check (path-only, so the configured-repository
/// bypass does not trigger the migrations performed by `load_project`).
fn project_registration_exists(name: &str) -> bool {
    shelbi_app::launch::route::project_registered(name)
}

/// Onboarding dispatcher when `default_entry` cannot resolve this cwd to a
/// locally registered project.
/// Prints the brand banner (only on a truly-fresh install), then runs the
/// shared new-project flow (the steps `shelbi init`, the TUI and the desktop
/// app walk) and launches the TUI only when that flow creates a project.
///
/// `first_run` is true when `~/.shelbi/` did not exist before this
/// invocation; the banner only prints in that case.
///
/// Cancellation (`Ctrl-C` / `Esc` at a prompt) resolves to
/// `SetupOutcome::Quit` and exits cleanly without launching.
fn run_wizard_then_dispatch(first_run: bool) -> Result<()> {
    if first_run {
        wizard::print_banner();
    }
    commands::wizard::run_one_project_and_launch()
}

/// Initialize the tracing subscriber.
///
/// For the single-process TUI (bare `shelbi`) and the internal
/// `__codex-orchestrator` process we route output to `~/.shelbi/logs/tui.log`
/// instead of stderr. The process shares its TTY with ratatui's draw cycle, and
/// any stray stderr write corrupts the cursor position — leaving raw `tracing`
/// lines bleeding across the screen until the next full repaint (e.g. a
/// resize).
///
/// Every other command logs to **stderr**, never stdout. `tracing_subscriber`'s
/// `fmt()` default writer is stdout, which silently corrupts the
/// machine-readable stdout of commands a caller parses — `zen probe` (JSON),
/// `zen scan` / `zen pr-create` / `zen ci-watch` (a line), `orchestrator events
/// next`. A single `tracing` line emitted mid-run (e.g. the probe's
/// "cleared shared cargo target over cap" cap-cleanup info) ahead of the JSON
/// makes `jq` / the orchestrator's merge flow fail with a parse error. Pinning
/// the writer to stderr keeps stdout clean for every command.
fn init_tracing(cmd: Option<&Cmd>) {
    use tracing_subscriber::{fmt, EnvFilter};
    let filter = EnvFilter::try_from_env("SHELBI_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    let is_tui = matches!(cmd, None | Some(Cmd::CodexOrchestrator { .. }));
    if is_tui {
        if let Some(file) = open_tui_log_file() {
            let _ = fmt()
                .with_env_filter(filter)
                .with_target(false)
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(file))
                .try_init();
        } else {
            // Couldn't open the log file. Sink to nowhere rather than stderr
            // — silence is strictly better than bleeding onto the TUI.
            let _ = fmt()
                .with_env_filter(filter)
                .with_target(false)
                .with_writer(std::io::sink)
                .try_init();
        }
    } else {
        let _ = fmt()
            .with_env_filter(filter)
            .with_target(false)
            .with_writer(std::io::stderr)
            .try_init();
    }
}

fn open_tui_log_file() -> Option<std::fs::File> {
    let home = shelbi_state::shelbi_home().ok()?;
    let dir = home.join("logs");
    std::fs::create_dir_all(&dir).ok()?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("tui.log"))
        .ok()
}

/// How long a test waits for real background work (a thread, a process, `git init`)
/// before it gives up. Long, so a slow machine doesn't fail the test. A passing one takes
/// no longer for it: each wait ends as soon as the thing happens. A test that always runs
/// into its limit needs a short one of its own.
#[cfg(test)]
pub(crate) const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(test)]
mod cli_tests {
    use super::*;
    use clap::error::ErrorKind;
    use clap::Parser;
    use commands::workspace::WorkspaceCmd;

    /// Regression: `tracing_subscriber::fmt()`'s default writer is stdout, so
    /// the probe's cap-cleanup `tracing::info!` landed on stdout ahead of the
    /// JSON report — any caller parsing stdout (`jq`, the orchestrator's merge
    /// flow) then failed with `parse error: Invalid numeric literal`.
    ///
    /// `init_tracing` now pins non-TUI logs to stderr. This builds a subscriber
    /// the same way (env filter + no target), routes it to a capture buffer
    /// standing in for stderr, emits the exact cap-cleanup line mid-run, and
    /// writes the probe's JSON report to a separate stdout buffer. stdout must
    /// stay valid JSON while the log lands on the stderr sink.
    #[test]
    fn probe_stdout_stays_json_when_cap_cleanup_logs() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::fmt::MakeWriter;
        use tracing_subscriber::EnvFilter;

        #[derive(Clone)]
        struct BufWriter(Arc<Mutex<Vec<u8>>>);
        impl Write for BufWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> MakeWriter<'a> for BufWriter {
            type Writer = BufWriter;
            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        let stderr_sink = BufWriter(Arc::new(Mutex::new(Vec::new())));
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(EnvFilter::new("info"))
            .with_target(false)
            .with_writer(stderr_sink.clone())
            .finish();

        // Stands in for the process's stdout, where the probe prints its report.
        let mut stdout = Vec::new();
        tracing::subscriber::with_default(subscriber, || {
            // The exact cap-cleanup info the probe emits before building; with
            // the old stdout default writer this line corrupted the report.
            tracing::info!(
                target_dir = "/Users/jlong/Workspaces/shelbi/target",
                cap_gib = 20u64,
                "zen: cleared shared cargo target over cap before probe build",
            );
            let report = serde_json::json!({ "ok": true, "step": "probe" });
            writeln!(stdout, "{}", serde_json::to_string_pretty(&report).unwrap()).unwrap();
        });

        // stdout carries only the JSON report — it parses cleanly.
        let stdout = String::from_utf8(stdout).unwrap();
        let parsed: serde_json::Value =
            serde_json::from_str(&stdout).expect("probe stdout must be valid JSON");
        assert_eq!(parsed["ok"], serde_json::json!(true));

        // The cap-cleanup line was emitted — to the (stderr) log sink, not stdout.
        let logged = String::from_utf8(stderr_sink.0.lock().unwrap().clone()).unwrap();
        assert!(
            logged.contains("cleared shared cargo target over cap"),
            "cap-cleanup log should reach the stderr sink, got: {logged:?}"
        );
        assert!(
            !stdout.contains("cleared shared cargo target over cap"),
            "no tracing output may reach stdout, got: {stdout:?}"
        );
    }

    #[test]
    fn init_yes_parses_every_detected_plan_override() {
        let cli = Cli::parse_from([
            "shelbi",
            "init",
            "-y",
            "--project",
            "demo",
            "--root",
            "/tmp/demo",
            "--runner",
            "codex",
            "--default-branch",
            "develop",
            "--github-url",
            "https://github.com/example/demo.git",
            "--orchestrator-runner",
            "claude",
            "--issue-tracker",
            "github",
            "--github-repo",
            "example/demo",
        ]);
        assert!(cli.yes);
        assert_eq!(cli.root.as_deref(), Some(std::path::Path::new("/tmp/demo")));
        assert!(init_project_root_was_explicit([
            "shelbi",
            "init",
            "--root",
            "/tmp/demo"
        ]));
        let Some(Cmd::Init(args)) = cli.cmd else {
            panic!("expected init command");
        };
        assert_eq!(args.project.as_deref(), Some("demo"));
        assert_eq!(
            args.root.as_deref(),
            Some(std::path::Path::new("/tmp/demo"))
        );
        assert_eq!(args.runner, Some(wizard::Runner::Codex));
        assert_eq!(args.default_branch.as_deref(), Some("develop"));
        assert_eq!(
            args.github_url.as_deref(),
            Some("https://github.com/example/demo.git")
        );
        assert_eq!(args.orchestrator_runner, Some(wizard::Runner::Claude));
        assert_eq!(
            args.issue_tracker,
            Some(commands::init::IssueTrackerArg::Github)
        );
        assert_eq!(args.github_repo.as_deref(), Some("example/demo"));
    }

    #[test]
    fn init_root_scope_distinguishes_global_state_from_project_root() {
        assert!(!init_project_root_was_explicit([
            "shelbi", "--root", "/tmp/state", "init", "-y"
        ]));
        assert!(!init_project_root_was_explicit([
            "shelbi",
            "--project",
            "init",
            "init",
            "-y"
        ]));
        assert!(init_project_root_was_explicit([
            "shelbi",
            "init",
            "-y",
            "--root=/tmp/project"
        ]));
    }

    #[test]
    fn project_flag_given_only_for_cli_forms() {
        let given = |args: &[&str]| try_parse_cli(args).unwrap().1;
        // On the command line, in every spelling and position.
        for args in [
            &["shelbi", "config", "lint", "--project", "demo"][..],
            &["shelbi", "config", "lint", "--project=demo"],
            &["shelbi", "config", "lint", "-p", "demo"],
            &["shelbi", "config", "lint", "-pdemo"],
            &["shelbi", "-p", "demo", "job", "list"],
        ] {
            assert!(given(args), "{args:?}");
        }
        // From the environment, or not at all. A job's own command can have a
        // `-p` too.
        for args in [
            &["shelbi", "config", "lint", "--all"][..],
            &["shelbi", "config", "inventory"],
            &["shelbi", "job", "run", "--", "cargo", "test", "-p", "demo"],
        ] {
            assert!(!given(args), "{args:?}");
        }
    }

    #[test]
    fn init_help_is_copyable_and_documents_detected_plan_flags() {
        let error = Cli::try_parse_from(["shelbi", "init", "--help"]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::DisplayHelp);
        let help = error.to_string();
        for expected in [
            "shelbi init -y",
            "shelbi init -y --runner codex",
            "-y, --yes",
            "--runner <RUNNER>",
            "--project <PROJECT>",
            "--root <ROOT>",
            "--default-branch <BRANCH>",
            "--github-url <URL>",
            "--model <MODEL>",
            "--mode <MODE>",
            "--issue-tracker <BACKEND>",
        ] {
            assert!(help.contains(expected), "missing `{expected}` in:\n{help}");
        }
        assert!(!help.contains("--orchestrator-runner"), "the retired flag stays hidden:\n{help}");
        assert!(
            help.contains("claude"),
            "runner values missing from:\n{help}"
        );
        assert!(
            help.contains("codex"),
            "runner values missing from:\n{help}"
        );
    }

    /// `shelbi worker list` resolves to the same handler as
    /// `shelbi workspace list` — clap parses both into the dispatch
    /// chain that ends in `commands::workspace::run`. The deprecation
    /// nag is a stderr side effect of the `Cmd::Worker` arm in `main`;
    /// the parse-side guarantee tested here is that the alias accepts
    /// every `WorkspaceCmd` subcommand.
    #[test]
    fn worker_alias_parses_into_workspace_subcommands() {
        for verb in ["list", "stop"] {
            let cli = match verb {
                "stop" => Cli::parse_from(["shelbi", "worker", verb, "alpha"]),
                _ => Cli::parse_from(["shelbi", "worker", verb]),
            };
            match cli.cmd {
                Some(Cmd::Worker {
                    cmd: WorkspaceCmd::List,
                }) if verb == "list" => {}
                Some(Cmd::Worker {
                    cmd: WorkspaceCmd::Stop { name, .. },
                }) if verb == "stop" && name == "alpha" => {}
                other => panic!("expected Cmd::Worker for `{verb}`, got {other:?}"),
            }
        }
    }

    /// The board-rule flags on `issue add` and `issue track` parse into the
    /// rule and picks the daemon's add takes; `--tracker-project` is the
    /// tracker's project, never the global `--project`.
    #[test]
    fn issue_add_and_track_parse_the_board_rule_flags() {
        use commands::issue::IssueCmd;
        use shelbi_proto::control::{FieldPick, RuleAsk};
        let pick = |f: &str, v: &str| FieldPick { field: f.into(), value: v.into() };

        let cli = Cli::parse_from([
            "shelbi", "-p", "alpha", "issue", "add", "Title", "--rule", "My work", "--label", "bug", "--label",
            "from-support", "--assignee", "me", "--tracker-project", "Desktop", "--milestone", "v1", "--type",
            "Feature",
        ]);
        assert_eq!(cli.project.as_deref(), Some("alpha"));
        let Some(Cmd::Issue { cmd: IssueCmd::Add(args) }) = cli.cmd else { panic!("expected Issue::Add") };
        assert_eq!(
            args.rule.ask(),
            RuleAsk {
                rule: Some("My work".into()),
                picks: vec![
                    pick("label", "bug"),
                    pick("label", "from-support"),
                    pick("assignee", "me"),
                    pick("project", "Desktop"),
                    pick("milestone", "v1"),
                    pick("type", "Feature"),
                ],
            }
        );

        let cli = Cli::parse_from(["shelbi", "issue", "track", "t1", "--rule", "Triage"]);
        let Some(Cmd::Issue { cmd: IssueCmd::Track { id, rule } }) = cli.cmd else { panic!("expected Issue::Track") };
        assert_eq!(id, "t1");
        assert_eq!(rule.ask(), RuleAsk { rule: Some("Triage".into()), picks: Vec::new() });
    }

    /// `shelbi issue edit <id>` with no field flags parses into an `EditArgs`
    /// whose optional fields are all unset — the signal `edit` uses to fall
    /// back to `$EDITOR`. With field flags, the two-value `--sub`/`--sub-regex`
    /// options parse their pairs and the frontmatter flags populate.
    #[test]
    fn issue_edit_parses_bare_and_with_field_flags() {
        use commands::issue::IssueCmd;

        let bare = Cli::parse_from(["shelbi", "issue", "edit", "t1"]);
        match bare.cmd {
            Some(Cmd::Issue {
                cmd: IssueCmd::Edit(args),
            }) => {
                assert_eq!(args.id, "t1");
                assert!(args.title.is_none());
                assert!(args.body.is_none());
                assert!(!args.append);
                assert!(args.sub.is_empty());
                assert!(args.sub_regex.is_empty());
            }
            other => panic!("expected Issue::Edit, got {other:?}"),
        }

        let flags = Cli::parse_from([
            "shelbi",
            "issue",
            "edit",
            "t2",
            "--title",
            "New",
            "--sub",
            "a",
            "b",
            "--sub-regex",
            "c(\\d)",
            "d$1",
            "--branch",
            "feat/x",
        ]);
        match flags.cmd {
            Some(Cmd::Issue {
                cmd: IssueCmd::Edit(args),
            }) => {
                assert_eq!(args.title.as_deref(), Some("New"));
                assert_eq!(args.branch.as_deref(), Some("feat/x"));
                assert_eq!(args.sub, vec!["a", "b"]);
                assert_eq!(args.sub_regex, vec!["c(\\d)", "d$1"]);
            }
            other => panic!("expected Issue::Edit, got {other:?}"),
        }

        // `--sub` requires exactly two values.
        assert!(Cli::try_parse_from(["shelbi", "issue", "edit", "t3", "--sub", "only"]).is_err());
    }

    /// The deprecated `shelbi task` alias still parses into the same `IssueCmd`
    /// tree as `shelbi issue`, so existing scripts keep working through the
    /// deprecation window. The runtime notice is emitted in `run`.
    #[test]
    fn task_alias_still_parses_into_issue_cmd() {
        use commands::issue::IssueCmd;

        let aliased = Cli::parse_from(["shelbi", "task", "edit", "t1"]);
        match aliased.cmd {
            Some(Cmd::Task {
                cmd: IssueCmd::Edit(args),
            }) => assert_eq!(args.id, "t1"),
            other => panic!("expected Task::Edit (deprecated alias), got {other:?}"),
        }
    }

    /// `shelbi issue comment <id> "<text>"` parses into the id + text the store
    /// posts (plan Decision D4).
    #[test]
    fn issue_comment_parses_id_and_text() {
        use commands::issue::IssueCmd;

        let cli = Cli::parse_from(["shelbi", "issue", "comment", "fix-login", "looks good"]);
        match cli.cmd {
            Some(Cmd::Issue {
                cmd: IssueCmd::Comment { id, text },
            }) => {
                assert_eq!(id, "fix-login");
                assert_eq!(text, "looks good");
            }
            other => panic!("expected Issue::Comment, got {other:?}"),
        }

        // Both the id and the text are required positionals.
        assert!(Cli::try_parse_from(["shelbi", "issue", "comment", "fix-login"]).is_err());
    }

    /// `shelbi tracker rules ...` parses every subcommand; the global
    /// `--project` stays the Shelbi project (`--tracker-project` is the
    /// tracker's), and `mv` needs exactly one place.
    #[test]
    fn tracker_rules_subcommands_parse() {
        use commands::tracker::TrackerCmd;
        use commands::tracker_rules::RulesCmd;

        let cli = Cli::parse_from([
            "shelbi", "-p", "app", "tracker", "rules", "add", "My work", "--assignee", "me", "--no-label", "wontfix",
            "--all-labels", "bug,from-support", "--tracker-project", "Shelbi", "--require-review", "--after", "Triage",
        ]);
        assert_eq!(cli.project.as_deref(), Some("app"));
        let Some(Cmd::Tracker { cmd: TrackerCmd::Rules { cmd: RulesCmd::Add(add) } }) = cli.cmd else {
            panic!("not rules add");
        };
        assert_eq!(add.name, "My work");
        assert_eq!(add.all_labels, ["bug", "from-support"]);
        assert_eq!(add.tracker_project, ["Shelbi"]);
        assert!(add.require_review && add.at.after.as_deref() == Some("Triage"));
        assert!(Cli::try_parse_from(["shelbi", "tracker", "rules", "add", "x", "--first", "--after", "y"]).is_err());
        let both = ["shelbi", "tracker", "rules", "add", "x", "--priority", "high", "--priority-at-least", "low"];
        assert!(Cli::try_parse_from(both).is_err());

        for args in [
            vec!["list", "--format", "json"],
            vec!["show", "Triage"],
            vec!["edit", "Triage", "--from", "-"],
            vec!["on", "Triage"],
            vec!["off", "Triage"],
            vec!["mv", "Triage", "--first"],
            vec!["mv", "Triage", "--before", "My work"],
            vec!["rename", "Triage", "Needs triage"],
            vec!["cp", "Triage", "Triage 2"],
            vec!["rm", "Triage"],
            vec!["test"],
            vec!["test", "Triage", "--file", "draft.yaml", "--limit", "3", "--refresh", "--format", "json"],
        ] {
            let full: Vec<&str> = ["shelbi", "tracker", "rules"].into_iter().chain(args.iter().copied()).collect();
            Cli::try_parse_from(&full).unwrap_or_else(|e| panic!("{args:?}: {e}"));
        }
        assert!(Cli::try_parse_from(["shelbi", "tracker", "rules", "mv", "Triage"]).is_err(), "mv needs a place");
        assert!(Cli::try_parse_from(["shelbi", "tracker", "rules", "mv", "Triage", "--first", "--last"]).is_err());
        let cli = Cli::parse_from(["shelbi", "config", "lint", "--offline"]);
        assert!(matches!(cli.cmd, Some(Cmd::Config { cmd: commands::config::ConfigCmd::Lint { offline: true, .. } })));
    }

    /// `shelbi tracker linear ...` parses its subcommands and flags.
    #[test]
    fn tracker_linear_subcommands_parse() {
        use commands::tracker::{LinearCmd, TrackerCmd};

        let cli = Cli::parse_from(["shelbi", "tracker", "linear", "login", "--key-stdin"]);
        assert!(matches!(
            cli.cmd,
            Some(Cmd::Tracker { cmd: TrackerCmd::Linear { cmd: LinearCmd::Login { key_stdin: true } } })
        ));
        let cli = Cli::parse_from(["shelbi", "tracker", "linear", "status", "--refresh", "--json"]);
        assert!(matches!(
            cli.cmd,
            Some(Cmd::Tracker {
                cmd: TrackerCmd::Linear { cmd: LinearCmd::Status { refresh: true, json: true } }
            })
        ));
        for sub in ["teams", "projects", "labels", "users"] {
            Cli::try_parse_from(["shelbi", "tracker", "linear", sub, "--json"])
                .unwrap_or_else(|e| panic!("{sub}: {e}"));
        }
        Cli::try_parse_from(["shelbi", "tracker", "linear", "labels", "--team", "ENG"]).unwrap();
        Cli::try_parse_from([
            "shelbi", "-p", "app", "tracker", "linear", "connect", "--team", "ENG", "--linear-project", "Shelbi",
            "--label", "bug", "--assignee", "me", "--force", "-y",
        ])
        .unwrap();
        let cli = Cli::parse_from(["shelbi", "tracker", "disconnect", "--force"]);
        assert!(matches!(cli.cmd, Some(Cmd::Tracker { cmd: TrackerCmd::Disconnect { force: true } })));
        assert!(Cli::try_parse_from(["shelbi", "tracker", "linear", "teams", "--team", "ENG"]).is_err());

        let cli = Cli::parse_from(["shelbi", "tracker", "linear", "sync", "--rewrite-workflows", "--yes"]);
        assert!(matches!(
            cli.cmd,
            Some(Cmd::Tracker {
                cmd: TrackerCmd::Linear {
                    cmd: LinearCmd::Sync { dry_run: false, rewrite_workflows: true, yes: true }
                }
            })
        ));
        Cli::try_parse_from(["shelbi", "tracker", "linear", "sync", "--dry-run"]).unwrap();
        // --yes only means something with --rewrite-workflows, and never with --dry-run.
        assert!(Cli::try_parse_from(["shelbi", "tracker", "linear", "sync", "--yes"]).is_err());
        assert!(Cli::try_parse_from([
            "shelbi", "tracker", "linear", "sync", "--rewrite-workflows", "--yes", "--dry-run"
        ])
        .is_err());
    }

    /// `shelbi issue-store migrate` parses its target, an optional source, the
    /// write switch (previews by default), pacing and the connection flags.
    #[test]
    fn issue_store_migrate_parses_target_and_apply() {
        use commands::issue_store::{IssueStoreCmd, MigrateArgs, MigrateTarget};

        let parse = |argv: &[&str]| -> MigrateArgs {
            let mut full = vec!["shelbi", "issue-store", "migrate"];
            full.extend_from_slice(argv);
            match Cli::parse_from(full).cmd {
                Some(Cmd::IssueStore { cmd: IssueStoreCmd::Migrate(args) }) => args,
                other => panic!("expected IssueStore::Migrate, got {other:?}"),
            }
        };

        let a = parse(&["--to", "github"]);
        assert_eq!(a.to, MigrateTarget::Github);
        assert_eq!(a.from, None);
        assert!(!a.apply, "a migration previews unless --apply is given");
        assert_eq!(a.pace_secs, None, "pacing defaults per target");

        // `--dry-run` is still accepted (the default anyway), as is `--pace-secs 0`.
        let a = parse(&["--to", "file_system", "--dry-run", "--pace-secs", "0"]);
        assert_eq!(a.to, MigrateTarget::FileSystem);
        assert!(a.dry_run && !a.apply);
        assert_eq!(a.pace_secs, Some(0.0));

        // github → linear, with the Linear side's filters from flags.
        let a = parse(&[
            "--from", "github", "--to", "linear", "--apply", "--linear-team", "ENG",
            "--linear-project", "Shelbi",
        ]);
        assert_eq!((a.from, a.to, a.apply), (Some(MigrateTarget::Github), MigrateTarget::Linear, true));
        assert_eq!(a.linear_team.as_deref(), Some("ENG"));
        assert_eq!(a.linear_project.as_deref(), Some("Shelbi"));

        // `--to` is required; jira isn't a backend it migrates; --apply and
        // --dry-run contradict; a Linear filter needs its team.
        assert!(Cli::try_parse_from(["shelbi", "issue-store", "migrate"]).is_err());
        assert!(
            Cli::try_parse_from(["shelbi", "issue-store", "migrate", "--to", "jira"]).is_err()
        );
        assert!(Cli::try_parse_from([
            "shelbi", "issue-store", "migrate", "--to", "linear", "--apply", "--dry-run"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "shelbi", "issue-store", "migrate", "--to", "linear", "--linear-label", "bug"
        ])
        .is_err());
    }

    /// `shelbi workspace list` is the canonical form and parses into
    /// `Cmd::Workspace` (no alias path).
    #[test]
    fn workspace_canonical_form_parses() {
        let cli = Cli::parse_from(["shelbi", "workspace", "list"]);
        match cli.cmd {
            Some(Cmd::Workspace {
                cmd: WorkspaceCmd::List,
            }) => {}
            other => panic!("expected Cmd::Workspace::List, got {other:?}"),
        }
    }

    /// `shelbi open <name>` is the top-level focus-or-create entry point
    /// used by the sidebar's Enter handler and the dispatch path. The
    /// `--as-pane` re-entry flag is hidden from `--help` but still
    /// parseable so the wrapper-spawn line from focus_or_create lands.
    #[test]
    fn open_parses_a_workspace_name() {
        let plain = Cli::parse_from(["shelbi", "open", "alpha"]);
        match plain.cmd {
            Some(Cmd::Open { ref name }) if name == "alpha" => {}
            other => panic!("expected Open {{ alpha }}, got {other:?}"),
        }
    }

    #[test]
    fn attach_parses_a_workspace_and_detach_key() {
        let a = Cli::parse_from(["shelbi", "attach", "alpha"]);
        match a.cmd {
            Some(Cmd::Attach {
                ref workspace,
                ref detach_key,
            }) if workspace == "alpha" && detach_key == "ctrl-]" => {}
            other => panic!("expected Attach {{ alpha, ctrl-] }}, got {other:?}"),
        }
        let b = Cli::parse_from(["shelbi", "attach", "beta", "--detach-key", "ctrl-q"]);
        match b.cmd {
            Some(Cmd::Attach {
                ref workspace,
                ref detach_key,
            }) if workspace == "beta" && detach_key == "ctrl-q" => {}
            other => panic!("expected Attach {{ beta, ctrl-q }}, got {other:?}"),
        }
    }

    /// The hidden `__session` process entry still parses after being renamed
    /// off the `Session` variant (now the user-facing `shelbi session` group),
    /// and it stays out of `--help`.
    #[test]
    fn session_process_entry_is_hidden_but_parseable() {
        let cli = Cli::parse_from([
            "shelbi",
            "__session",
            "--id",
            "abc",
            "--name",
            "demo/orch",
            "--cwd",
            "/tmp",
            "--cols",
            "80",
            "--rows",
            "24",
            "--",
            "/bin/sh",
        ]);
        assert!(matches!(cli.cmd, Some(Cmd::SessionProcess(_))));
        let help = Cli::try_parse_from(["shelbi", "--help"])
            .expect_err("--help exits through clap")
            .to_string();
        assert!(!help.contains("__session"), "internal entry leaked into help: {help}");
    }

    /// The desktop app's protocol probe parses and stays out of `--help`.
    #[test]
    fn control_protocol_entry_is_hidden_but_parseable() {
        let cli = Cli::parse_from(["shelbi", "__control-protocol"]);
        assert!(matches!(cli.cmd, Some(Cmd::ControlProtocol)));
        let help = Cli::try_parse_from(["shelbi", "--help"])
            .expect_err("--help exits through clap")
            .to_string();
        assert!(!help.contains("__control-protocol"), "internal entry leaked into help: {help}");
    }

    /// The user-facing `shelbi session` group parses each debug subcommand.
    #[test]
    fn session_group_parses_its_subcommands() {
        use commands::session_cli::SessionCmd;
        use shelbi_orchestrator::session_backend::Key;

        let ls = Cli::parse_from(["shelbi", "session", "ls"]);
        assert!(matches!(ls.cmd, Some(Cmd::Session { cmd: SessionCmd::Ls })));

        let new = Cli::parse_from([
            "shelbi", "session", "new", "--name", "demo/orch", "--", "/bin/sh", "-c", "exec cat",
        ]);
        match new.cmd {
            Some(Cmd::Session {
                cmd: SessionCmd::New { name, command, cols, rows, .. },
            }) => {
                assert_eq!(name, "demo/orch");
                assert_eq!(command, vec!["/bin/sh", "-c", "exec cat"]);
                assert_eq!((cols, rows), (80, 24), "defaults apply");
            }
            other => panic!("expected session new, got {other:?}"),
        }

        let send = Cli::parse_from(["shelbi", "session", "send", "alpha", "hi", "--enter"]);
        assert!(matches!(
            send.cmd,
            Some(Cmd::Session { cmd: SessionCmd::Send { enter: true, .. } })
        ));

        let key = Cli::parse_from(["shelbi", "session", "key", "alpha", "Esc", "down", "C-c"]);
        match key.cmd {
            Some(Cmd::Session { cmd: SessionCmd::Key { session, keys } }) => {
                assert_eq!(session, "alpha");
                assert_eq!(keys, vec![Key::Escape, Key::Down, Key::CtrlC]);
            }
            other => panic!("expected session key, got {other:?}"),
        }
        assert!(Cli::try_parse_from(["shelbi", "session", "key", "alpha"]).is_err(), "a key is required");
        assert!(Cli::try_parse_from(["shelbi", "session", "key", "alpha", "F13"]).is_err());
    }

    #[test]
    fn codex_orchestrator_bridge_command_is_hidden_but_parseable() {
        let cli = Cli::parse_from(["shelbi", "__codex-orchestrator", "myapp"]);
        match cli.cmd {
            Some(Cmd::CodexOrchestrator {
                project,
                first_launch,
            }) if project == "myapp" && !first_launch => {}
            other => panic!("expected CodexOrchestrator {{ myapp }}, got {other:?}"),
        }

        let first = Cli::parse_from([
            "shelbi",
            "__codex-orchestrator",
            "myapp",
            "--first-launch",
        ]);
        assert!(matches!(
            first.cmd,
            Some(Cmd::CodexOrchestrator {
                project,
                first_launch: true,
            }) if project == "myapp"
        ));

        let help = Cli::try_parse_from(["shelbi", "--help"])
            .expect_err("--help exits through clap")
            .to_string();
        assert!(
            !help.contains("__codex-orchestrator"),
            "internal bridge command leaked into help: {help}"
        );
    }

    #[test]
    fn relay_command_is_hidden_but_parseable() {
        let cli = Cli::parse_from(["shelbi", "relay"]);
        assert!(
            matches!(cli.cmd, Some(Cmd::Relay(_))),
            "`shelbi relay` should parse as the relay command"
        );

        let help = Cli::try_parse_from(["shelbi", "--help"])
            .expect_err("--help exits through clap")
            .to_string();
        assert!(
            !help.contains("relay"),
            "the machine-facing relay command leaked into help: {help}"
        );
    }

    /// `project_registration_exists` is the predicate `default_entry` uses
    /// to decide whether an explicitly-named project is live (boot it) or
    /// missing on this machine (fall through to first-run). Both supported
    /// registry layouts count: a flat global YAML and the local half of an
    /// in-repo split project.
    #[test]
    fn project_registration_exists_supports_both_config_modes() {
        let _g = commands::test_support::ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = std::env::temp_dir().join(format!(
            "shelbi-stale-marker-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(home.join("projects")).unwrap();
        let env = commands::test_support::EnvGuard::new(&["SHELBI_HOME"]);
        env.set("SHELBI_HOME", &home);

        assert!(
            !project_registration_exists("nope"),
            "missing registration should be stale"
        );
        assert!(
            !project_registration_exists("../live"),
            "invalid project names must not escape the registry directory"
        );
        std::fs::write(home.join("projects/live.yaml"), "name: live\n").unwrap();
        assert!(
            project_registration_exists("live"),
            "flat global YAML should be live"
        );

        std::fs::create_dir_all(home.join("projects/split")).unwrap();
        std::fs::write(
            home.join("projects/split/local.yaml"),
            "repo: /tmp/split\nmachines: []\n",
        )
        .unwrap();
        assert!(
            project_registration_exists("split"),
            "split local registration should be live"
        );

        std::fs::create_dir_all(home.join("projects/incomplete")).unwrap();
        assert!(
            !project_registration_exists("incomplete"),
            "a project directory without local.yaml is not registered"
        );

        assert_eq!(
            classify_default_route(Some("live".to_string()), |_| true),
            DefaultRoute::Dashboard("live".to_string())
        );
        assert_eq!(
            classify_default_route(None, |_| true),
            DefaultRoute::Onboarding {
                missing_project: None
            },
            "an unresolved cwd must onboard instead of selecting an unrelated project"
        );
        assert_eq!(
            classify_default_route(Some("missing".to_string()), |_| false),
            DefaultRoute::Onboarding {
                missing_project: Some("missing".to_string())
            }
        );
    }

    #[test]
    fn outside_a_project_the_launch_screen_shows_only_without_a_daemon_in_a_terminal() {
        use shelbi_app::launch::DaemonState::{NotRunning, Running};
        assert!(shows_launch_screen(NotRunning, true));
        assert!(!shows_launch_screen(Running, true), "a running daemon onboards as before");
        assert!(!shows_launch_screen(NotRunning, false), "no terminal to draw it in");
    }

    #[test]
    fn onboarding_resolution_preserves_pick_up_errors() {
        let missing_local = shelbi_core::Error::ProjectNotPickedUp {
            name: "shared".into(),
            config_path: "/tmp/shared/.shelbi/project.yaml".into(),
            expected_local: "/tmp/home/projects/shared/local.yaml".into(),
        };
        let error = resolve_or_onboard(Err(anyhow::anyhow!(missing_local))).unwrap_err();
        assert!(error.to_string().contains("shelbi init --pick-up"));

        assert_eq!(
            resolve_or_onboard(Err(anyhow::anyhow!("no project specified"))).unwrap(),
            None
        );
        assert_eq!(
            resolve_or_onboard(Ok("configured".to_string())).unwrap(),
            Some("configured".to_string())
        );
    }

    /// A mistyped subcommand must be a parse *error*, not silently
    /// absorbed. Before F8 a bare `session` positional swallowed the typo
    /// (`shelbi statsu` parsed as `session = "statsu"`, `cmd = None`) and
    /// `default_entry` booted the TUI instead of erroring. With the dead
    /// positional gone, clap rejects the unknown token.
    #[test]
    fn mistyped_subcommand_is_a_parse_error() {
        for argv in [vec!["shelbi", "statsu"], vec!["shelbi", "tsk", "list"]] {
            assert!(
                Cli::try_parse_from(&argv).is_err(),
                "expected `{argv:?}` to be rejected, not parsed",
            );
        }
        // Bare `shelbi` (no subcommand) is still valid — it drives the
        // default TUI/first-run entry.
        assert!(Cli::try_parse_from(["shelbi"]).is_ok());
    }

    #[test]
    fn zen_pr_flow_commands_require_the_complete_probe_identity() {
        let required = [
            ("--match-repository", "github.com/acme/widgets"),
            ("--match-repository-id", "R_123"),
            ("--match-base-branch", "feature/app"),
            ("--match-base-commit", "base123"),
            ("--match-integration-commit", "integration123"),
            ("--match-head-commit", "head123"),
        ];
        for command in [
            ["shelbi", "zen", "pr-create", "task-1"],
            ["shelbi", "zen", "ci-watch", "42"],
            ["shelbi", "zen", "pr-merge", "42"],
        ] {
            for (omitted, _) in required {
                let mut argv = command.to_vec();
                for (flag, value) in required {
                    if flag != omitted {
                        argv.extend([flag, value]);
                    }
                }
                let err = Cli::try_parse_from(&argv).expect_err(
                    "a Zen PR flow operation with incomplete provenance must fail parsing",
                );
                assert_eq!(err.kind(), ErrorKind::MissingRequiredArgument, "{err}");
                assert!(err.to_string().contains(omitted), "{err}");
            }
        }

        let create = Cli::parse_from([
            "shelbi",
            "zen",
            "pr-create",
            "task-1",
            "--match-repository",
            "github.com/acme/widgets",
            "--match-repository-id",
            "R_123",
            "--match-base-branch",
            "feature/app",
            "--match-base-commit",
            "base123",
            "--match-integration-commit",
            "integration123",
            "--match-head-commit",
            "head123",
        ]);
        assert!(matches!(
            create.cmd,
            Some(Cmd::Zen {
                cmd: commands::zen::ZenCmd::PrCreate {
                    task_id,
                    identity,
                },
            }) if task_id == "task-1"
                && identity.match_repository == "github.com/acme/widgets"
                && identity.match_repository_id == "R_123"
                && identity.match_base_branch == "feature/app"
                && identity.match_base_commit == "base123"
                && identity.match_integration_commit == "integration123"
                && identity.match_head_commit == "head123"
        ));

        let watch = Cli::parse_from([
            "shelbi",
            "zen",
            "ci-watch",
            "42",
            "--match-repository",
            "github.com/acme/widgets",
            "--match-repository-id",
            "R_123",
            "--match-base-branch",
            "feature/app",
            "--match-base-commit",
            "base123",
            "--match-integration-commit",
            "integration123",
            "--match-head-commit",
            "head123",
        ]);
        assert!(matches!(
            watch.cmd,
            Some(Cmd::Zen {
                cmd: commands::zen::ZenCmd::CiWatch {
                    pr_number: 42,
                    identity,
                    ..
                },
            }) if identity.match_repository == "github.com/acme/widgets"
                && identity.match_repository_id == "R_123"
                && identity.match_base_branch == "feature/app"
                && identity.match_base_commit == "base123"
                && identity.match_integration_commit == "integration123"
                && identity.match_head_commit == "head123"
        ));

        let merge = Cli::parse_from([
            "shelbi",
            "zen",
            "pr-merge",
            "42",
            "--match-repository",
            "github.com/acme/widgets",
            "--match-repository-id",
            "R_123",
            "--match-base-branch",
            "feature/app",
            "--match-base-commit",
            "base123",
            "--match-integration-commit",
            "integration123",
            "--match-head-commit",
            "head123",
        ]);
        assert!(matches!(
            merge.cmd,
            Some(Cmd::Zen {
                cmd: commands::zen::ZenCmd::PrMerge {
                    pr_number: 42,
                    identity,
                },
            }) if identity.match_repository == "github.com/acme/widgets"
                && identity.match_repository_id == "R_123"
                && identity.match_base_branch == "feature/app"
                && identity.match_base_commit == "base123"
                && identity.match_integration_commit == "integration123"
                && identity.match_head_commit == "head123"
        ));
    }

    /// `--root <path>` is a top-level global flag — accepted before *or*
    /// after the subcommand, and stashed into [`Cli::root`] either way.
    /// The actual override wiring is exercised in `shelbi-state`'s
    /// `root` module tests; this test just pins the parse surface.
    #[test]
    fn root_flag_parses_before_and_after_subcommand() {
        let pre = Cli::parse_from(["shelbi", "--root", "/tmp/r1", "status"]);
        assert_eq!(pre.root.as_deref(), Some(std::path::Path::new("/tmp/r1")));
        assert!(matches!(pre.cmd, Some(Cmd::Status { .. })));
        let post = Cli::parse_from(["shelbi", "status", "--root", "/tmp/r2"]);
        assert_eq!(post.root.as_deref(), Some(std::path::Path::new("/tmp/r2")));
        assert!(matches!(post.cmd, Some(Cmd::Status { .. })));
        let absent = Cli::parse_from(["shelbi", "status"]);
        assert!(absent.root.is_none());
    }
}
