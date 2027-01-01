//! `shelbi remote`: Shelbi on another machine.
//!
//! - `shelbi remote list` is this machine's Shelbi as another machine sees
//!   it. Another machine's Connect to Remote Session dialog runs
//!   `shelbi remote list --json` here over `ssh` (see
//!   `shelbi_app::launch::ssh`): the user Shelbi runs as, its version,
//!   whether the daemon is running, and the registered projects. It only
//!   reads: it never starts the daemon or touches a project.
//! - `shelbi remote connect <host> [project]` is the Connect dialog without
//!   the dialog: find the host's sessions, connect, remember it in the recent
//!   remote sessions, and hand this terminal to the host's Shelbi, reconnecting
//!   when `ssh` drops.
//! - `shelbi remote pair` and `shelbi remote phones` pair phones (Shelbi
//!   Remote) with this machine, list them and remove one
//!   ([`super::remote_phones`]).

use anyhow::{anyhow, bail, Context, Result};
use clap::Subcommand;
use shelbi_app::launch::remote::{RemoteConnector, RemoteError, RemoteSession};
use shelbi_app::launch::{connect_remote, LaunchError, RecentRemotes, RemoteListing, SshRemote};

use super::hub_version::ASSUME_YES_ENV;

#[derive(Debug, Subcommand)]
pub enum RemoteCmd {
    /// List this machine's projects for a remote client: the user, the
    /// version, whether the daemon is running, and each project's name and
    /// folder. Starts nothing.
    List {
        /// Print the listing as JSON (what a remote client reads).
        #[arg(long)]
        json: bool,
    },
    /// Open a project of Shelbi on another machine in this terminal, over
    /// your own `ssh` (keys, agent and `~/.ssh/config`; on macOS a password or
    /// passphrase is asked for in a dialog when ssh needs one).
    /// Reconnects when the connection drops; Esc stops. If Shelbi isn't
    /// running there, asks before starting it (`--yes` starts it).
    Connect {
        /// An SSH alias or `user@hostname`.
        host: String,
        /// The project on that machine. Optional when it has just one.
        project: Option<String>,
    },
    /// Pair a phone (Shelbi Remote) with this machine: show a code to scan.
    /// The code works once, for 10 minutes. The phone's key is added to
    /// `authorized_keys`, limited to `shelbi relay`.
    Pair(super::remote_phones::PairArgs),
    /// What a pairing code's one-time key runs (sshd starts it): reads the
    /// phone's key on stdin and puts it in place of the one-time key.
    #[command(hide = true, name = "pair-accept")]
    PairAccept {
        /// The pairing.
        id: String,
    },
    /// The phones paired with this machine, with when each last connected.
    Phones {
        #[command(subcommand)]
        cmd: Option<super::remote_phones::PhonesCmd>,
    },
}

pub fn run(cmd: RemoteCmd) -> Result<()> {
    match cmd {
        RemoteCmd::List { json } => {
            print!("{}", list(json)?);
            Ok(())
        }
        RemoteCmd::Connect { host, project } => connect(&host, project.as_deref()),
        RemoteCmd::Pair(args) => super::remote_phones::pair(args),
        RemoteCmd::PairAccept { id } => super::remote_phones::pair_accept(&id),
        RemoteCmd::Phones { cmd } => super::remote_phones::phones(cmd),
    }
}

fn connect(host: &str, project: Option<&str>) -> Result<()> {
    shelbi_orchestrator::tailscale_ssh::settle_before_connecting(host);
    let remote = SshRemote::new();
    let (_, sessions) = remote.find_sessions(host).map_err(|e| anyhow!(e.said()))?;
    let session = pick(host, &sessions, project)?.clone();
    let recents = RecentRemotes::live();
    let session = match connect_remote(session.clone(), &remote, &recents) {
        Ok(session) => session,
        Err(LaunchError::Remote(RemoteError::DaemonStopped { host })) => {
            if !start_accepted(&host)? {
                bail!("Shelbi isn't running on {host}. Run again with --yes to start it.");
            }
            eprintln!("Starting Shelbi on {host}…");
            remote.start_daemon(&host)?;
            connect_remote(session, &remote, &recents)?
        }
        Err(e) => bail!(e.said()),
    };
    let status = shelbi_tui::run_remote_session(&session, &remote);
    eprintln!("{status}");
    Ok(())
}

/// The session `project` names, or the only one.
fn pick<'a>(
    host: &str,
    sessions: &'a [RemoteSession],
    project: Option<&str>,
) -> Result<&'a RemoteSession> {
    match (project, sessions) {
        (_, []) => bail!("Shelbi on {host} has no projects."),
        (Some(name), _) => sessions
            .iter()
            .find(|s| s.project == name)
            .ok_or_else(|| anyhow!("{host} has no Shelbi project named {name}. {}", names(sessions))),
        (None, [only]) => Ok(only),
        (None, _) => bail!("Name a project on {host}. {}", names(sessions)),
    }
}

fn names(sessions: &[RemoteSession]) -> String {
    let names: Vec<&str> = sessions.iter().map(|s| s.project.as_str()).collect();
    format!("Its projects: {}.", names.join(", "))
}

/// Whether to start the far daemon: `--yes`, or a yes at the prompt.
fn start_accepted(host: &str) -> Result<bool> {
    if std::env::var(ASSUME_YES_ENV).as_deref() == Ok("1") {
        return Ok(true);
    }
    if !super::can_prompt() {
        return Ok(false);
    }
    inquire::Confirm::new(&format!("Shelbi isn't running on {host}. Start it?"))
        .with_default(true)
        .prompt()
        .context("confirm prompt `Start it?`")
}

/// What `shelbi remote list` prints: the listing as JSON (with `--json`, what
/// another machine reads over `ssh`) or as plain text.
fn list(json: bool) -> Result<String> {
    let listing = RemoteListing::local().map_err(|e| anyhow!(e))?;
    Ok(if json {
        format!("{}\n", serde_json::to_string_pretty(&listing)?)
    } else {
        human(&listing)
    })
}

/// The plain-text listing.
fn human(listing: &RemoteListing) -> String {
    let daemon = if listing.daemon_running { "running" } else { "not running" };
    let mut out = format!(
        "Shelbi {} as {} (daemon {daemon})\n",
        listing.version, listing.user
    );
    if listing.projects.is_empty() {
        out.push_str("No projects.\n");
    }
    let width = listing
        .projects
        .iter()
        .map(|p| p.name.chars().count())
        .max()
        .unwrap_or(0);
    for p in &listing.projects {
        out.push_str(&format!("  {:width$}  {}\n", p.name, p.path));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_app::launch::ssh::{RemoteProject, REMOTE_PROTOCOL};

    fn session(project: &str) -> RemoteSession {
        RemoteSession {
            host: "devbox".into(),
            user: "jlong".into(),
            project: project.into(),
            label: None,
            path: format!("~/{project}"),
        }
    }

    #[test]
    fn a_project_is_named_or_the_only_one() {
        let one = [session("shelbi")];
        assert_eq!(pick("devbox", &one, None).unwrap().project, "shelbi");
        let two = [session("shelbi"), session("web")];
        assert_eq!(pick("devbox", &two, Some("web")).unwrap().project, "web");
        assert_eq!(
            pick("devbox", &two, None).unwrap_err().to_string(),
            "Name a project on devbox. Its projects: shelbi, web."
        );
        assert_eq!(
            pick("devbox", &two, Some("gone")).unwrap_err().to_string(),
            "devbox has no Shelbi project named gone. Its projects: shelbi, web."
        );
        assert_eq!(
            pick("devbox", &[], None).unwrap_err().to_string(),
            "Shelbi on devbox has no projects."
        );
    }

    #[test]
    fn the_plain_listing_names_the_user_daemon_and_projects() {
        let listing = RemoteListing {
            protocol: REMOTE_PROTOCOL,
            version: "0.42.0".into(),
            user: "jlong".into(),
            daemon_running: false,
            projects: vec![
                RemoteProject {
                    name: "shelbi".into(),
                    label: Some("Shelbi".into()),
                    path: "~/Workspaces/shelbi".into(),
                    open: true,
                },
                RemoteProject {
                    name: "web".into(),
                    label: None,
                    path: "/srv/web".into(),
                    open: false,
                },
            ],
            tab_order: None,
            selected_tab: None,
            shells: Vec::new(),
            open_tabs: None,
            open_selected: None,
            native: None,
            features: None,
            binary: None,
        };
        assert_eq!(
            human(&listing),
            "Shelbi 0.42.0 as jlong (daemon not running)\n  shelbi  ~/Workspaces/shelbi\n  web     /srv/web\n"
        );
    }

    /// `--json` says which projects are open, from the same open records
    /// the desktop's tabs follow, for open and closed projects alike.
    #[test]
    fn the_json_listing_says_which_projects_are_open() {
        use crate::commands::test_support::{EnvGuard, ENV_LOCK};
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let env = EnvGuard::new(&["SHELBI_HOME"]);
        let home = tempfile::tempdir().unwrap();
        env.set("SHELBI_HOME", home.path());
        let projects = home.path().join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        for name in ["api", "web"] {
            std::fs::write(
                projects.join(format!("{name}.yaml")),
                format!(
                    "repo: /srv/{name}\nmachines: []\norchestrator:\n  runner: claude\nagent_runners: {{}}\n"
                ),
            )
            .unwrap();
        }
        shelbi_state::set_project_open("api", true).unwrap();
        // Open but unregistered: not a project, so not listed.
        shelbi_state::set_project_open("ghost", true).unwrap();

        let text = list(true).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        let mut rows: Vec<(String, serde_json::Value)> = json["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (p["name"].as_str().unwrap().to_string(), p["open"].clone()))
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            rows,
            [
                ("api".to_string(), serde_json::Value::Bool(true)),
                ("web".to_string(), serde_json::Value::Bool(false)),
            ],
            "{text}"
        );
        // The typed read agrees, and the protocol is unchanged.
        let listing: RemoteListing = serde_json::from_str(&text).unwrap();
        assert_eq!(listing.protocol, REMOTE_PROTOCOL);
        assert_eq!(listing.features, Some(shelbi_app::launch::window::current()));
        assert!(listing.window_decision("devbox").is_native(), "this build opens its own projects in full");
        assert!(listing.projects.iter().any(|p| p.name == "api" && p.open));
        assert!(listing.projects.iter().any(|p| p.name == "web" && !p.open));

        // No desktop app here: the listing says nothing of its tabs' order.
        assert_eq!(listing.tab_order, None);
        assert!(json.get("tab_order").is_none(), "{text}");

        // With one, its tabs' order, the listed projects only.
        let windows = home.path().join(shelbi_app::launch::desktop_windows::SESSION_FILE_NAME);
        std::fs::write(&windows, r#"{"slots": [{"open": true, "tabs": ["web", "ghost", "api"]}]}"#).unwrap();
        let listing: RemoteListing = serde_json::from_str(&list(true).unwrap()).unwrap();
        assert_eq!(listing.tab_order, Some(vec!["web".to_string(), "api".to_string()]));
        // One that can't be read costs the order, not the listing.
        std::fs::write(&windows, "{ torn").unwrap();
        let listing: RemoteListing = serde_json::from_str(&list(true).unwrap()).unwrap();
        assert_eq!((listing.projects.len(), listing.tab_order), (2, None));

        // Closing it shows on the next listing.
        shelbi_state::set_project_open("api", false).unwrap();
        let listing: RemoteListing = serde_json::from_str(&list(true).unwrap()).unwrap();
        assert!(listing.projects.iter().all(|p| !p.open), "{:?}", listing.projects);
    }

    /// The shells open in this machine's desktop app are listed while their
    /// sessions run, in their places between the projects.
    #[test]
    #[cfg(unix)]
    fn the_json_listing_has_the_shells_that_still_run() {
        use crate::commands::test_support::{EnvGuard, ENV_LOCK};
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let env = EnvGuard::new(&["SHELBI_HOME"]);
        // Short: a session's socket is under it.
        let home = tempfile::Builder::new().prefix("rl").tempdir_in("/tmp").unwrap();
        env.set("SHELBI_HOME", home.path());
        let projects = home.path().join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        let yaml = "repo: /srv/web\nmachines: []\norchestrator:\n  runner: claude\nagent_runners: {}\n";
        std::fs::write(projects.join("web.yaml"), yaml).unwrap();

        let name = "/pane/aaaaaaaa";
        let root = shelbi_state::sessions_dir().unwrap();
        let id = shelbi_session::layout::derive_id_now(name);
        let sock = shelbi_session::layout::SessionPaths::new(&root, &id).sock();
        let args = shelbi_session::RunArgs {
            colors: None,
            env: Vec::new(),
            pane: None,
            id,
            name: name.into(),
            cwd: home.path().to_path_buf(),
            cols: 80,
            rows: 24,
            task: None,
            raw_output_log: false,
            child_argv: vec!["/bin/cat".into()],
            manage_daemon: false,
        };
        let session = std::thread::spawn(move || shelbi_session::run(args));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while std::os::unix::net::UnixStream::connect(&sock).is_err() {
            assert!(!session.is_finished() && std::time::Instant::now() < deadline, "the session never came up");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let shell = |index: usize, id: &str, selected: bool| {
            serde_json::json!({
                "index": index, "label": "zsh", "selected": selected,
                "layout": { "root": id, "panes": { id: { "kind": "shell", "dir": "/src" } }, "focused": id },
            })
        };
        let windows = serde_json::json!({ "slots": [{
            "open": true, "tabs": ["web"], "shell_tabs": [shell(0, "bbbbbbbb", false), shell(1, "aaaaaaaa", true)],
        }] });
        std::fs::write(
            home.path().join(shelbi_app::launch::desktop_windows::SESSION_FILE_NAME),
            serde_json::to_vec(&windows).unwrap(),
        )
        .unwrap();
        let json = || serde_json::from_str::<serde_json::Value>(&list(true).unwrap()).unwrap();
        let running = json();
        assert_eq!(running["open_tabs"], serde_json::json!([{ "shell": "aaaaaaaa" }, { "project": "web" }]));
        assert_eq!(running["open_selected"], serde_json::json!({ "shell": "aaaaaaaa" }));
        assert_eq!(running["shells"].as_array().unwrap().len(), 1, "the other one's session is gone");
        assert_eq!(running["tab_order"], serde_json::json!(["web"]));

        let (conn, _events) = shelbi_client::Connection::open(&sock, None, shelbi_proto::capability::ALL).unwrap();
        conn.kill(None).unwrap();
        session.join().unwrap().unwrap();
        let ended = json();
        assert_eq!(ended["open_tabs"], serde_json::json!([{ "project": "web" }]));
        assert!(ended.get("shells").is_none() && ended.get("open_selected").is_none(), "{ended}");
    }
}
