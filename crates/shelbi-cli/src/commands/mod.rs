pub mod action;
pub mod agent;
pub mod changelog;
pub mod clipboard;
pub(crate) mod codex_server;
pub mod config;
pub mod doctor;
mod doctor_remotes;
mod config_surfaces;
mod config_upgrade;
mod config_upgrade_apply;
pub mod daemon;
pub mod detach;
pub mod diff_comment;
pub mod events;
pub mod guard;
pub mod hub_send;
mod hub_session;
pub mod hub_version;
pub mod win_shims;
pub mod init;
pub mod issue;
mod issue_editor;
pub mod issue_store;
pub mod job;
pub mod sim;
mod linear_health;
pub mod machine;
pub mod message;
pub mod msrv_check;
pub mod mutate_client;
pub mod open;
pub mod orchestrate;
pub mod orchestrator;
pub mod project;
pub mod project_icon;
pub mod question;
pub mod quit;
pub mod reload;
pub mod reload_session;
pub mod relay;
pub mod remind;
pub mod remote;
pub mod remote_phones;
pub mod review_serve;
pub mod send;
pub mod session;
pub mod session_attach;
pub mod session_cli;
mod session_history_cli;
pub mod status;
pub mod tailnet_lease;
pub mod tailscale;
mod temp_dir;
pub mod tracker;
pub mod tracker_rules;
pub mod docs;
pub mod wizard;
pub mod workflow;
pub mod workflow_serve;
pub mod workspace;
pub mod zen;
pub mod zen_lifecycle;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{anyhow, Result};

/// Whether stdin is a terminal a person could answer a prompt on.
///
/// Never true inside this crate's test binary: `cargo test` run from a
/// developer's terminal (or a Shelbi job, which runs in a PTY) inherits a
/// real TTY on fd 0/2, so a prompt gated only on `is_terminal()` would sit
/// waiting for an answer nobody gives, holding whatever lock the test took.
/// On 2026-11-24 that wedged `cargo test -p shelbi` on the hub Mac: the hub
/// version gate's "Restart the daemon now?" prompt hung under `ENV_LOCK`
/// and every test behind that lock reported "running for over 60 seconds".
/// CI has no TTY, so it never showed there.
///
/// Use this (or [`can_prompt`]) to decide whether to *prompt*. Code that
/// decides whether to *read piped stdin* must keep its own `is_terminal()`
/// check: under a test it would otherwise block reading the terminal.
pub(crate) fn stdin_is_interactive() -> bool {
    use std::io::IsTerminal;
    !cfg!(test) && std::io::stdin().is_terminal()
}

/// Whether an `inquire` prompt can run: stdin is interactive (see
/// [`stdin_is_interactive`]) and stderr, where the prompt draws, is a
/// terminal too.
pub(crate) fn can_prompt() -> bool {
    use std::io::IsTerminal;
    stdin_is_interactive() && std::io::stderr().is_terminal()
}

/// Set once by `main`: this run has no `--project`, so a project it gets came
/// from the environment. Clap folds `$SHELBI_PROJECT` into the same option.
static PROJECT_NOT_GIVEN: AtomicBool = AtomicBool::new(false);

/// Record whether `--project` was on the command line.
pub fn note_project_flag(given: bool) {
    PROJECT_NOT_GIVEN.store(!given, Ordering::Relaxed);
}

/// Refuse to take the project from an environment that names a worker other
/// than the one whose directory this runs in ([`shelbi_state::identity_conflict`]).
/// Acting on it would read or change someone else's project. `--project`
/// always goes ahead.
pub(crate) fn refuse_foreign_identity() -> Result<()> {
    if !PROJECT_NOT_GIVEN.load(Ordering::Relaxed) {
        return Ok(());
    }
    match shelbi_state::identity_conflict() {
        Some(conflict) => Err(foreign_identity_error(&conflict)),
        None => Ok(()),
    }
}

fn foreign_identity_error(conflict: &shelbi_state::IdentityConflict) -> anyhow::Error {
    let name = conflict.project.as_deref().unwrap_or("NAME");
    // A state error, so a bare `shelbi` reports it rather than taking it for a
    // folder with no project and offering to set one up.
    anyhow!(shelbi_core::Error::Other(format!(
        "{conflict}. Nothing was done, because it can't tell which one you mean.\n\
         To go ahead, name the project: --project {name}\n\
         Codex's shared background server causes this: it runs every session's commands with the \
         environment of the session that started it. `shelbi doctor --project {name}` says whether \
         one is running and how to restart it."
    )))
}

/// Resolve the active project name. Precedence:
///
/// 1. The `--project` / `$SHELBI_PROJECT` value passed in. One from the
///    environment is refused when it is another worker's
///    ([`refuse_foreign_identity`]).
/// 2. Reverse-lookup: scan `~/.shelbi/projects/*.yaml` and match the
///    current directory (or an ancestor) against each project's local
///    `work_dir`, deepest match wins. See
///    [`shelbi_state::resolve_project_for_cwd`].
///
/// Errors if nothing resolves.
pub fn require_project(explicit: Option<String>) -> Result<String> {
    if let Some(p) = explicit {
        refuse_foreign_identity()?;
        return Ok(p);
    }
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(name) = shelbi_state::resolve_project_for_cwd(&cwd).map_err(|e| anyhow!(e))? {
            return Ok(name);
        }
    }
    Err(anyhow!(
        "no project specified — pass --project NAME, set SHELBI_PROJECT, or run from inside a \
         registered project's work_dir (see ~/.shelbi/projects/*.yaml)"
    ))
}

/// Refuse a project that isn't registered before touching any of its state.
/// Commands that write under the project's state dir (the awareness store, the
/// event cursor) call this first, so a mistyped `--project` or a stale
/// `SHELBI_PROJECT` errors out instead of creating a stray project folder whose
/// entries no orchestrator reads.
pub(crate) fn ensure_registered(project: &str) -> Result<()> {
    shelbi_state::load_project(project)
        .map(|_| ())
        .map_err(|e| anyhow!("project `{project}` is not registered: {e}"))
}

/// [`require_project`], then [`ensure_registered`].
pub(crate) fn require_registered_project(explicit: Option<String>) -> Result<String> {
    let project = require_project(explicit)?;
    ensure_registered(&project)?;
    Ok(project)
}

/// Read a project's **open** board for a CLI listing through the daemon-owned
/// `board-index.json` (the consumer half of
/// `Plans/github-issue-caching-and-rate-limits.md` §5), never the backend.
///
/// On a hub the daemon is the single board reader, so `shelbi issue list`
/// renders from the published file and issues no `gh api` list of its own. When
/// the index is lagging — a stopped or wedged daemon, so its `fetched_at` has
/// aged past the refresh cadence — a one-line note is printed to **stderr** so
/// the listing on stdout stays clean and pipeable while the operator still
/// learns the data may be old. A `file_system` project has no daemon and reads
/// its local board straight from disk (always warm, no note).
///
/// When the index is genuinely **cold** (no daemon has ever published one — a
/// bare CLI on a machine with no hub), this falls back to a direct backend read
/// so a script still lists the board, exactly as before the daemon owned it
/// (§5's "behaviour is unchanged for scripts"). That is the one path here that
/// may touch the backend, and only when there is no hub to read from.
///
/// Returns the issues to display.
pub(crate) fn read_open_board_for_cli(project: &str) -> Result<Vec<shelbi_state::IssueFile>> {
    use shelbi_state::BoardState;
    match shelbi_state::read_board(project).map_err(|e| anyhow!(e))? {
        BoardState::Warm(board) => Ok(board),
        BoardState::Stale(board) => {
            eprintln!(
                "note: the board index is stale (the hub daemon may be stopped) — \
                 showing the last published board"
            );
            Ok(board)
        }
        // No hub has published an index. Fall back to a direct backend read so a
        // bare CLI still lists the board (the daemon, once running, takes over).
        BoardState::Cold => shelbi_state::issue_store_for(project)
            .and_then(|s| s.list_open())
            .map_err(|e| anyhow!(e)),
    }
}

/// Open `path` in the user's editor, honoring the conventional
/// `$VISUAL` → `$EDITOR` → `vi` precedence and splitting an editor value
/// that carries arguments (`VISUAL="code --wait"`,
/// `EDITOR="emacsclient -t"`) into program + args before the file is
/// appended. The split is whitespace-based (matching the git/less
/// convention); no shell is spawned, so the file path is never re-parsed
/// for metacharacters. Shared by `task edit` and `agent edit` so the
/// argument-handling and precedence rules stay in one place (F14).
pub fn launch_editor(path: &Path) -> Result<()> {
    let (program, args) = resolve_editor_command();
    let status = std::process::Command::new(program_on_path(&program))
        .args(&args)
        .arg(path)
        .status()
        .map_err(|e| anyhow!("launching editor `{program}`: {e}"))?;
    if !status.success() {
        return Err(anyhow!("editor `{program}` exited with {status}"));
    }
    Ok(())
}

/// Resolve the editor command as `(program, leading-args)`, honoring
/// `$VISUAL` before `$EDITOR` (the traditional Unix precedence) and
/// falling back to `vi`. A blank or whitespace-only value is skipped so
/// `EDITOR=` falls through to the next candidate. Split out from
/// [`launch_editor`] so the parsing can be unit-tested without spawning a
/// process.
pub fn resolve_editor_command() -> (String, Vec<String>) {
    for var in ["VISUAL", "EDITOR"] {
        if let Ok(val) = std::env::var(var) {
            let mut parts = val.split_whitespace();
            if let Some(program) = parts.next() {
                let args = parts.map(str::to_string).collect();
                return (program.to_string(), args);
            }
        }
    }
    (DEFAULT_EDITOR.to_string(), Vec::new())
}

/// The editor when neither `$VISUAL` nor `$EDITOR` names one: POSIX `vi`, or
/// Notepad on Windows, which has no `vi` on its `PATH`.
#[cfg(not(windows))]
pub const DEFAULT_EDITOR: &str = "vi";
#[cfg(windows)]
pub const DEFAULT_EDITOR: &str = "notepad";

/// `program` as [`std::process::Command::new`] should get it. Windows runs only
/// `.exe` files by bare name, so an editor installed as `code.cmd` is looked up
/// on `PATH` with `PATHEXT` there; elsewhere the name is used as is.
pub fn program_on_path(program: &str) -> std::path::PathBuf {
    #[cfg(windows)]
    if !program.contains(['/', '\\']) {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs: Vec<_> = std::env::split_paths(&path).collect();
        if let Some(found) = shelbi_state::tools::find_on_path(program, &dirs) {
            return found;
        }
    }
    std::path::PathBuf::from(program)
}

#[cfg(test)]
mod editor_tests {
    use super::resolve_editor_command;
    use crate::commands::test_support::ENV_LOCK;

    #[test]
    fn splits_args_and_honors_visual_before_editor() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        std::env::remove_var("EDITOR");
        std::env::remove_var("VISUAL");
        // Nothing set → POSIX `vi` (Notepad on Windows), no args.
        assert_eq!(resolve_editor_command(), (super::DEFAULT_EDITOR.to_string(), vec![]));

        // Multi-word EDITOR splits into program + args.
        std::env::set_var("EDITOR", "code --wait");
        assert_eq!(
            resolve_editor_command(),
            ("code".to_string(), vec!["--wait".to_string()]),
        );

        // VISUAL wins over EDITOR when both are set.
        std::env::set_var("VISUAL", "emacsclient -t");
        assert_eq!(
            resolve_editor_command(),
            ("emacsclient".to_string(), vec!["-t".to_string()]),
        );

        // Blank VISUAL falls through to EDITOR.
        std::env::set_var("VISUAL", "   ");
        assert_eq!(
            resolve_editor_command(),
            ("code".to_string(), vec!["--wait".to_string()]),
        );

        std::env::remove_var("EDITOR");
        std::env::remove_var("VISUAL");
    }
}

#[cfg(test)]
mod board_cli_tests {
    use crate::commands::test_support::ENV_LOCK;

    fn fresh_home() -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "shelbi-cli-board-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn register_github_project(home: &std::path::Path, name: &str) {
        let projects = home.join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::write(
            projects.join(format!("{name}.yaml")),
            format!(
                "name: {name}\nrepo: /tmp/{name}\ndefault_branch: main\n\
orchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\n    flags: []\n\
machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/{name}\nworkspaces: []\n\
issue_tracker:\n  backend: github\n  github:\n    repo: owner/repo\n"
            ),
        )
        .unwrap();
    }

    fn ifile(id: &str, column: &str) -> shelbi_state::IssueFile {
        let task: shelbi_core::Issue = yaml_serde::from_str(&format!(
            "id: {id}\ntitle: {id}\ncolumn: {column}\npriority: 0\n\
             created_at: 2026-01-01T00:00:00Z\nupdated_at: 2026-01-01T00:00:00Z\n"
        ))
        .unwrap();
        shelbi_state::IssueFile {
            task,
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }
    }

    #[test]
    fn read_open_board_for_cli_serves_the_index_without_a_backend_list() {
        // `shelbi issue list` (and `status`/`workspace list`) read the board
        // from the daemon-owned `board-index.json` (§5). A `github` project with
        // a seeded index and no `gh` reachable still lists — the sentinel id
        // exists on no backend, so returning it proves the file was the source.
        let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        register_github_project(&home, "g");
        let mut idx =
            shelbi_state::BoardIndex::fresh(vec![ifile("sentinel-only-in-index", "todo")]);
        idx.repo = Some(shelbi_state::github_board_repo("owner/repo"));
        shelbi_state::write_board_index("g", &idx).unwrap();

        let board = super::read_open_board_for_cli("g").unwrap();
        assert_eq!(board.len(), 1);
        assert_eq!(board[0].task.id, "sentinel-only-in-index");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn issue_list_status_done_serves_a_fresh_page_without_a_backend_request() {
        // `shelbi issue list --status done` reads the on-demand done-history page
        // (§4): a page under the 10-minute TTL is served from `done-history.json`
        // with no `gh` request. A sentinel id that exists on no backend proves
        // the cached file was the source (any live fetch would fail, `gh` being
        // unreachable, and never return it).
        let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        register_github_project(&home, "g");
        shelbi_state::write_done_history(
            "g",
            &shelbi_state::DoneHistory::from_page(&shelbi_state::ClosedPage {
                issues: vec![ifile("sentinel-done-card", "done")],
                next_cursor: None,
                remaining: None,
                reset: None,
                stale: None,
            })
            .from_tracker(Some(shelbi_state::github_board_repo("owner/repo"))),
        )
        .unwrap();

        let done = shelbi_state::issue_store_for("g")
            .unwrap()
            .list_in_status(&shelbi_core::Column::done())
            .unwrap();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].task.id, "sentinel-done-card");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    /// Shared mutex for any test in this binary that mutates `SHELBI_HOME`.
    /// Tests across the `task` and `workspace` modules race on this env var,
    /// so they must all lock the *same* static — per-module locks would
    /// silently interleave and produce flaky failures.
    ///
    /// Acquire it with `.lock().unwrap_or_else(|p| p.into_inner())`, never a
    /// bare `.unwrap()`: a single panicking test (e.g. a timing-sensitive
    /// assertion) would otherwise poison this static and cascade into a
    /// PoisonError failure in every later test that touches it — turning one
    /// red test into dozens. Recovering the guard from the poison keeps the
    /// seed failure isolated to the one test that actually failed.
    pub static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// A short directory for test sockets: `/tmp` on Unix, where macOS caps a
    /// socket path near 104 bytes; the temp dir on Windows, which has no `/tmp`.
    pub fn sock_dir() -> PathBuf {
        #[cfg(unix)]
        return PathBuf::from("/tmp");
        #[cfg(not(unix))]
        return std::env::temp_dir();
    }

    /// An `$EDITOR` value that exits 0 and leaves the file alone.
    pub fn noop_editor() -> String {
        #[cfg(unix)]
        return "/usr/bin/true".to_string();
        // No `true` on a Windows PATH: a one-line batch file stands in.
        #[cfg(not(unix))]
        {
            let path = std::env::temp_dir().join(format!("shelbi-noop-editor-{}.cmd", std::process::id()));
            if !path.exists() {
                std::fs::write(&path, "@exit /b 0\r\n").unwrap();
            }
            path.to_string_lossy().into_owned()
        }
    }

    /// An `$EDITOR` value that runs the sh script `script` on the file
    /// (`sh <script> <file>`). On Windows a batch file next to it runs the
    /// script through Git's `sh`, whose path has a space an `$EDITOR` split on
    /// whitespace would cut.
    pub fn sh_editor(script: &Path) -> String {
        #[cfg(unix)]
        return format!("sh {}", script.display());
        #[cfg(not(unix))]
        {
            let wrapper = script.with_extension("cmd");
            let sh = shelbi_core::platform::posix_shell();
            std::fs::write(&wrapper, format!("@\"{}\" \"{}\" %*\r\n", sh.display(), script.display())).unwrap();
            wrapper.to_string_lossy().into_owned()
        }
    }

    /// Restores process environment variables on drop.
    ///
    /// Caller must hold `ENV_LOCK`; this guard only makes cleanup
    /// panic-safe for tests that intentionally set or clear env vars.
    pub struct EnvGuard {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvGuard {
        pub fn new(keys: &[&'static str]) -> Self {
            Self {
                saved: keys
                    .iter()
                    .copied()
                    .map(|key| (key, std::env::var_os(key)))
                    .collect(),
            }
        }

        pub fn set<K, V>(&self, key: K, value: V)
        where
            K: AsRef<std::ffi::OsStr>,
            V: AsRef<std::ffi::OsStr>,
        {
            std::env::set_var(key, value);
        }

        pub fn remove<K>(&self, key: K)
        where
            K: AsRef<std::ffi::OsStr>,
        {
            std::env::remove_var(key);
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in self.saved.iter().rev() {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    /// Provision a real git repo + project YAML at `<home>/projects/<name>.yaml`
    /// pointing the hub machine at the repo. Used by tests that exercise CLI
    /// paths now gated on `shelbi_orchestrator::lifecycle` running a
    /// hub-side `git branch` — the lifecycle hook needs both a loadable
    /// project YAML and a real git repo at the hub workdir to succeed.
    ///
    /// Caller must hold `ENV_LOCK` and have `SHELBI_HOME` pointing at
    /// `home`. Initializes a single commit on `main` so cuts off `main`
    /// have something to resolve against. Returns the repo path so the
    /// test can drive further git operations against it.
    pub fn provision_hub_repo_for_project(home: &Path, project_name: &str) -> PathBuf {
        use shelbi_core::{
            AgentRunnerSpec, GitConfig, HeartbeatConfig, Machine, MachineKind, OrchestratorSpec,
            Project, ZenConfig,
        };
        use std::collections::BTreeMap;
        use std::process::Command;

        let repo = home.join(format!("{project_name}-repo"));
        std::fs::create_dir_all(&repo).unwrap();

        let run = |args: &[&str]| {
            let ok = Command::new("git")
                .current_dir(&repo)
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?} failed in {}", repo.display());
        };
        run(&["init", "-q", "-b", "main", "."]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        std::fs::write(repo.join("README.md"), "hi\n").unwrap();
        run(&["add", "README.md"]);
        run(&["commit", "-q", "-m", "init"]);

        let mut runners = BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            AgentRunnerSpec {
                command: "claude".into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        let project = Project { session: Default::default(),
            name: project_name.into(),
            label: None,
            display_name: None,
            repo: repo.to_string_lossy().into(),
            default_branch: "main".into(),
            // Mirror a fresh `shelbi init`: default to the shipped `task`
            // workflow, which `scaffold_project_workflow` materializes below as
            // `workflows/task.yaml`. Leaving this unset would resolve to the
            // built-in `default` name, whose YAML the scaffold no longer writes.
            default_workflow: Some(shelbi_core::TASK_WORKFLOW_NAME.into()),
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: repo.clone(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: Vec::new(),
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("auto".into()),
            workspace_settings_template: None,
            zen: ZenConfig::default(),
            heartbeat: HeartbeatConfig::default(),
            runners: Default::default(),
            agents: Default::default(),
            issue_tracker: Default::default(),
            disk: shelbi_core::DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: None,
            git: GitConfig::default(),
            review: shelbi_core::ReviewConfig::default(),
        };
        shelbi_state::save_project(&project).unwrap();
        shelbi_state::scaffold_project_statuses(project_name).unwrap();
        shelbi_state::scaffold_project_workflow(project_name).unwrap();
        repo
    }
}

// Project-resolution unit tests live in `shelbi_state::resolve` now that
// the walk-up logic moved into the state crate.
