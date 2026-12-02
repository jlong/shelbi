//! A plain login shell from the launch screen (`desktop-open-shell`), for a
//! client that draws terminals itself (the desktop app's New tab): Open Shell
//! opens the user's `$SHELL` as a login shell in their home folder, in a tab
//! of its own.
//!
//! It is no project and needs no daemon. Like a remote Shelbi's terminal
//! ([`super::terminal::TerminalConnector`]) it runs in a local Shelbi session
//! the client spawns (`shelbi __session`) and attaches to like any other pane.
//!
//! - [`offers_shell`] says where the button shows: on a New tab with
//!   something to list, never the launch window or the "No projects yet"
//!   first run (onboarding never shows the launch screen at all).
//! - [`ShellSpec`] is what runs: the shell, its name (the tab's label), and
//!   where.
//! - [`ShellPlace`] is where the palette's Open shell commands open one
//!   (`desktop-palette-open-shell`): the home folder, the current project's
//!   root, or a workspace's worktree on this machine; [`shell_dir`] finds
//!   the folder in the project's config.
//! - [`ShellConnector`] spawns the session on its first connect and attaches
//!   to it; once [`ShellConnector::end`]ed (its tab closed), it ends the
//!   session and never spawns another, even one whose spawn was still in
//!   flight.
//!
//! The session's name starts with a `/` ([`session_name`]): no project id can
//! (a project's first name component is its id), so nothing that walks a
//! project's sessions, the daemon watchdog among them, counts it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use shelbi_client::{ClientError, Connection, SpawnSpec};
use shelbi_core::{Machine, MachineKind, WorkspaceSpec};
use shelbi_proto::capability;

use super::LaunchState;
use crate::session::{ConnectFailure, Connected, Connector, GridSize, SessionRef};

/// The launch screen's button.
pub const OPEN_SHELL_LABEL: &str = "Open Shell";

/// The shell when `$SHELL` names none (on Windows, when neither
/// `$SHELBI_SHELL` nor `pwsh.exe` on PATH does).
pub const FALLBACK_SHELL: &str = if cfg!(target_os = "macos") {
    "/bin/zsh"
} else if cfg!(windows) {
    "powershell.exe"
} else {
    "/bin/sh"
};

/// The user's interactive shell on Windows: `$SHELBI_SHELL`, else `pwsh.exe`
/// on PATH (PowerShell 7), else `None` ([`FALLBACK_SHELL`]). There is no
/// `$SHELL` convention there.
#[cfg(windows)]
fn windows_shell() -> Option<PathBuf> {
    if let Some(shell) = std::env::var_os("SHELBI_SHELL").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(shell));
    }
    let dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    shelbi_state::tools::find_on_path("pwsh.exe", &dirs)
}

/// What ending a shell sends its process group: a hangup, as closing a
/// terminal does (an interactive shell ignores the session's default
/// SIGTERM).
const HANGUP: i32 = 1;

/// How long a just-spawned session may take to bind its socket.
const BIND_DEADLINE: Duration = Duration::from_secs(5);

/// Whether the launch screen offers Open Shell: only as a New tab's content
/// (`in_tab`), and only with projects or remote sessions to list. The
/// launch window and the "No projects yet" first run are where a new user
/// starts, so they keep to setting up a project.
pub fn offers_shell(in_tab: bool, state: LaunchState) -> bool {
    in_tab && state == LaunchState::Projects
}

/// Where a shell opens: the command palette's Open shell, Open shell in
/// current project and Open shell in current workspace.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ShellPlace {
    /// The user's home folder, as the New tab's Open Shell opens it.
    Home,
    /// The current project's root: its checkout on this machine (its local
    /// machine's `work_dir`).
    Project,
    /// Workspace `name`'s worktree, on this machine.
    Workspace(String),
}

/// The folder a shell at `place` opens in, from the project's `machines`
/// and `workspaces` (`None` for [`ShellPlace::Home`], whose folder is the
/// user's). The shell runs on this machine, so a project with no local
/// machine, or a workspace on another one, has no folder for it.
pub fn shell_dir(
    place: &ShellPlace,
    machines: &[Machine],
    workspaces: &[WorkspaceSpec],
) -> Result<Option<PathBuf>, String> {
    match place {
        ShellPlace::Home => Ok(None),
        ShellPlace::Project => machines
            .iter()
            .find(|m| m.kind == MachineKind::Local)
            .map(|m| Some(m.work_dir.clone()))
            .ok_or_else(|| "This project has no folder on this machine.".to_string()),
        ShellPlace::Workspace(name) => {
            let ws = workspaces
                .iter()
                .find(|w| &w.name == name)
                .ok_or_else(|| format!("There's no workspace named {name}."))?;
            let machine = machines
                .iter()
                .find(|m| m.name == ws.machine)
                .ok_or_else(|| format!("{name}'s machine, {}, isn't set up.", ws.machine))?;
            if machine.kind != MachineKind::Local {
                return Err(format!("{name}'s worktree is on {}, not this machine.", machine.name));
            }
            Ok(Some(shelbi_core::pool::workspace_worktree(machine, ws)))
        }
    }
}

/// What a shell tab runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellSpec {
    /// The shell's path (`/bin/zsh`).
    pub shell: PathBuf,
    /// Its working directory: the user's home folder, unless it was opened
    /// somewhere else ([`Self::in_dir`]).
    pub cwd: PathBuf,
    /// What it was opened in, when not the home folder (a project's name, a
    /// workspace's): its tab says so after the shell's name.
    pub place: Option<String>,
}

impl ShellSpec {
    /// The user's login shell (`$SHELL`, else [`FALLBACK_SHELL`]) in their
    /// home folder (`$HOME`, else `/`).
    /// On Windows: [`windows_shell`] in `%USERPROFILE%`.
    pub fn login() -> Self {
        #[cfg(windows)]
        return Self::from_env(windows_shell(), std::env::var_os("USERPROFILE").map(PathBuf::from));
        #[cfg(not(windows))]
        Self::from_env(std::env::var_os("SHELL").map(PathBuf::from), std::env::var_os("HOME").map(PathBuf::from))
    }

    /// [`Self::login`] over given `$SHELL` and `$HOME` values.
    pub fn from_env(shell: Option<PathBuf>, home: Option<PathBuf>) -> Self {
        ShellSpec {
            shell: shell
                .filter(|s| !s.as_os_str().is_empty())
                .unwrap_or_else(|| PathBuf::from(FALLBACK_SHELL)),
            cwd: home.filter(|h| !h.as_os_str().is_empty()).unwrap_or_else(|| PathBuf::from("/")),
            place: None,
        }
    }

    /// The same shell in `dir` instead, named `place` on its tab (a
    /// project's name, a workspace's).
    pub fn in_dir(self, dir: PathBuf, place: impl Into<String>) -> Self {
        ShellSpec {
            cwd: dir,
            place: Some(place.into()).filter(|p: &String| !p.is_empty()),
            ..self
        }
    }

    /// The user's login shell at `place` in `project` (`None` for no
    /// project, which only [`ShellPlace::Home`] needs): the project's config
    /// says where its root and workspaces are. Blocking (one config read).
    pub fn at(project: Option<&str>, place: &ShellPlace) -> Result<Self, String> {
        let login = Self::login();
        if *place == ShellPlace::Home {
            return Ok(login);
        }
        let project = project.ok_or_else(|| "There's no project open.".to_string())?;
        let config = shelbi_state::load_project(project).map_err(|e| e.to_string())?;
        let dir = shell_dir(place, &config.machines, &config.workspaces)?;
        let label = match place {
            ShellPlace::Workspace(name) => name.clone(),
            _ => config.display_label().to_string(),
        };
        Ok(match dir {
            Some(dir) => login.in_dir(dir, label),
            None => login,
        })
    }

    /// The shell's name (`zsh`).
    pub fn name(&self) -> String {
        shell_name(&self.shell)
    }

    /// What its tab says: the shell's name, then where it was opened when
    /// that isn't the home folder (`zsh · alpha`).
    pub fn label(&self) -> String {
        match &self.place {
            Some(place) => format!("{} · {place}", self.name()),
            None => self.name(),
        }
    }

    /// The command the session runs: the shell, as a login shell. Windows
    /// shells have no login mode (`powershell.exe` rejects `-l`), so there it
    /// is the shell alone.
    pub fn argv(&self) -> Vec<String> {
        let shell = self.shell.to_string_lossy().into_owned();
        if cfg!(windows) {
            vec![shell]
        } else {
            vec![shell, "-l".to_string()]
        }
    }

    /// The [`SessionRef`] a view of the shell shows (its notices name the
    /// shell: "Connecting to zsh…").
    pub fn target(&self) -> SessionRef {
        SessionRef::Workspace(self.name())
    }
}

/// A shell path's name: its last component (`/usr/local/bin/fish` is `fish`).
pub fn shell_name(shell: &Path) -> String {
    shell
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| shell.to_string_lossy().into_owned())
}

/// A fresh shell session's name: `/shell/<pid>-<n>`, unique to this client
/// process (a session outlives its client, so a crashed client's shells
/// never answer to a new one's names).
pub fn session_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("/shell/{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// A shell tab's session. See the module docs.
pub struct ShellConnector {
    spec: ShellSpec,
    name: String,
    /// The `shelbi` that runs the session (`shelbi __session`).
    exe: PathBuf,
    /// The terminal's size at spawn.
    size: GridSize,
    /// The spawned session's socket, once there is one.
    sock: Mutex<Option<PathBuf>>,
    /// Its tab closed: nothing spawns, and a session spawned meanwhile ends.
    ended: AtomicBool,
}

impl ShellConnector {
    pub fn new(spec: ShellSpec, exe: PathBuf, size: GridSize) -> Self {
        ShellConnector {
            spec,
            name: session_name(),
            exe,
            size,
            sock: Mutex::new(None),
            ended: AtomicBool::new(false),
        }
    }

    pub fn spec(&self) -> &ShellSpec {
        &self.spec
    }

    /// The session's name ([`session_name`]).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The socket to attach to: the session spawned on the first call.
    fn socket(&self) -> Result<PathBuf, ConnectFailure> {
        let mut sock = self.sock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sock) = sock.as_ref() {
            return Ok(sock.clone());
        }
        if self.ended.load(Ordering::SeqCst) {
            return Err(ConnectFailure::Message("The shell was closed.".into()));
        }
        let spec = SpawnSpec {
            name: self.name.clone(),
            cwd: self.spec.cwd.clone(),
            cols: self.size.cols.max(1),
            rows: self.size.rows.max(1),
            task: None,
            raw_output_log: false,
            child_argv: self.spec.argv(),
        };
        let spawned = shelbi_client::spawn_with_exe(&self.exe, &spec)
            .map_err(|e| ConnectFailure::Message(e.to_string()))?;
        *sock = Some(spawned.sock.clone());
        Ok(spawned.sock)
    }

    /// End the session (its tab closed): the shell gets a hangup, and no
    /// later connect spawns another. Blocking, briefly (one local socket).
    pub fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
        let sock = self.sock.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(sock) = sock {
            end_session(&sock, &self.name);
        }
    }
}

/// End the session listening on `sock` (`name` for the log).
fn end_session(sock: &Path, name: &str) {
    match Connection::open(sock, None, capability::ALL) {
        Ok((conn, _events)) => {
            if let Err(error) = conn.kill(Some(HANGUP)) {
                tracing::warn!(session = %name, %error, "couldn't end the shell's session");
            }
        }
        // Gone already: the shell exited.
        Err(error) => tracing::debug!(session = %name, %error, "the shell's session was gone"),
    }
}

impl Connector for ShellConnector {
    fn connect(&self, _: &str, _: &SessionRef) -> Result<Connected, ConnectFailure> {
        let sock = self.socket()?;
        let deadline = Instant::now() + BIND_DEADLINE;
        let (conn, events) = loop {
            match Connection::open(&sock, None, capability::ALL) {
                Ok(opened) => break opened,
                Err(ClientError::Io(e))
                    if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused)
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(50))
                }
                Err(e) => return Err(ConnectFailure::Message(e.to_string())),
            }
        };
        // Closed while it was coming up: it ends here rather than lingering.
        if self.ended.load(Ordering::SeqCst) {
            let _ = conn.kill(Some(HANGUP));
            return Err(ConnectFailure::Message("The shell was closed.".into()));
        }
        let size = match conn.info() {
            Ok(info) => GridSize::new(info.cols.max(1), info.rows.max(1)),
            Err(_) => self.size,
        };
        conn.attach(None).map_err(|e| ConnectFailure::Message(e.to_string()))?;
        Ok(Connected { conn, events, size })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_new_tab_with_something_to_list_offers_a_shell() {
        assert!(offers_shell(true, LaunchState::Projects));
        assert!(!offers_shell(false, LaunchState::Projects), "the launch window");
        assert!(!offers_shell(true, LaunchState::NoProjects), "first run");
        assert!(!offers_shell(false, LaunchState::NoProjects));
    }

    #[test]
    fn the_shell_is_shell_as_a_login_shell_in_home() {
        let spec = ShellSpec::from_env(Some("/usr/local/bin/fish".into()), Some("/Users/me".into()));
        if cfg!(windows) {
            assert_eq!(spec.argv(), ["/usr/local/bin/fish"]);
        } else {
            assert_eq!(spec.argv(), ["/usr/local/bin/fish", "-l"]);
        }
        assert_eq!(spec.cwd, PathBuf::from("/Users/me"));
        assert_eq!(spec.name(), "fish");
        assert_eq!(spec.target(), SessionRef::Workspace("fish".into()));
    }

    #[test]
    fn with_no_shell_or_home_set_it_falls_back() {
        let spec = ShellSpec::from_env(None, Some("".into()));
        assert_eq!(spec.shell, PathBuf::from(FALLBACK_SHELL));
        assert_eq!(spec.cwd, PathBuf::from("/"));
        let spec = ShellSpec::from_env(Some("".into()), None);
        assert_eq!(spec.shell, PathBuf::from(FALLBACK_SHELL));
    }

    fn machine(name: &str, kind: MachineKind, work_dir: &str) -> Machine {
        Machine {
            name: name.into(),
            kind,
            work_dir: work_dir.into(),
            host: (kind == MachineKind::Ssh).then(|| name.to_string()),
            tags: vec![],
            forward: None,
        }
    }

    fn workspace(name: &str, machine: &str) -> WorkspaceSpec {
        WorkspaceSpec {
            name: name.into(),
            machine: machine.into(),
            tags: vec![],
            slot: None,
        }
    }

    fn pool() -> (Vec<Machine>, Vec<WorkspaceSpec>) {
        (
            vec![
                machine("devbox", MachineKind::Ssh, "/home/me/shelbi"),
                machine("hub", MachineKind::Local, "/Users/me/shelbi"),
            ],
            vec![workspace("alpha", "hub"), workspace("charlie", "devbox"), workspace("lost", "gone")],
        )
    }

    #[test]
    fn home_needs_no_project() {
        assert_eq!(shell_dir(&ShellPlace::Home, &[], &[]), Ok(None));
    }

    #[test]
    fn the_project_shell_opens_in_its_local_checkout() {
        let (machines, workspaces) = pool();
        assert_eq!(
            shell_dir(&ShellPlace::Project, &machines, &workspaces),
            Ok(Some(PathBuf::from("/Users/me/shelbi"))),
            "the local machine's work_dir, not the devbox's listed first"
        );
        let remote_only = vec![machine("devbox", MachineKind::Ssh, "/home/me/shelbi")];
        assert!(shell_dir(&ShellPlace::Project, &remote_only, &[]).is_err());
    }

    #[test]
    fn the_workspace_shell_opens_in_its_worktree_on_this_machine_only() {
        let (machines, workspaces) = pool();
        assert_eq!(
            shell_dir(&ShellPlace::Workspace("alpha".into()), &machines, &workspaces),
            Ok(Some(PathBuf::from("/Users/me/shelbi/.shelbi/wt/alpha")))
        );
        let far = shell_dir(&ShellPlace::Workspace("charlie".into()), &machines, &workspaces).unwrap_err();
        assert!(far.contains("devbox"), "{far}");
        assert!(shell_dir(&ShellPlace::Workspace("lost".into()), &machines, &workspaces).is_err());
        assert!(shell_dir(&ShellPlace::Workspace("nope".into()), &machines, &workspaces).is_err());
    }

    #[test]
    fn a_shell_opened_somewhere_says_where_on_its_tab() {
        let home = ShellSpec::from_env(Some("/bin/zsh".into()), Some("/Users/me".into()));
        assert_eq!(home.label(), "zsh");
        let there = home.clone().in_dir("/Users/me/shelbi/.shelbi/wt/alpha".into(), "alpha");
        assert_eq!(there.cwd, PathBuf::from("/Users/me/shelbi/.shelbi/wt/alpha"));
        assert_eq!(there.label(), "zsh · alpha");
        assert_eq!(there.argv(), home.argv());
        // Its notices still name the shell.
        assert_eq!(there.target(), SessionRef::Workspace("zsh".into()));
    }

    #[test]
    fn a_shell_at_home_reads_no_project() {
        // No project is loaded (or needed) for the home folder.
        let spec = ShellSpec::at(None, &ShellPlace::Home).unwrap();
        assert_eq!(spec, ShellSpec::login());
        assert!(ShellSpec::at(None, &ShellPlace::Project).is_err());
    }

    #[test]
    fn a_shell_session_is_no_projects() {
        let a = session_name();
        let b = session_name();
        assert_ne!(a, b);
        assert!(a.starts_with("/shell/"), "{a}");
        // A project's sessions are named `<project>/…`: an empty first
        // component is no project.
        assert_eq!(a.split('/').next(), Some(""));
    }

    #[test]
    fn an_ended_shell_spawns_nothing() {
        let c = ShellConnector::new(
            ShellSpec::from_env(Some("/bin/sh".into()), Some("/".into())),
            PathBuf::from("/nonexistent/shelbi"),
            GridSize::new(80, 24),
        );
        c.end();
        match c.connect("", &c.spec().target()) {
            Err(ConnectFailure::Message(m)) => assert_eq!(m, "The shell was closed."),
            Err(other) => panic!("{other:?}"),
            Ok(_) => panic!("connected"),
        }
    }
}
