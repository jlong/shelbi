//! Codex's shared background server, when it carries one Shelbi worker's
//! identity.
//!
//! Since 0.157 a plain `codex` starts one server per `CODEX_HOME`
//! (`codex app-server daemon`) and runs every later session's commands in it,
//! with the environment of whichever session started it. Shelbi's own launches
//! opt out ([`shelbi_agent::launch_command`]), but a server that a worker
//! started before that keeps running through a Shelbi upgrade, and so does the
//! updater beside it, which hands its environment to each server it starts
//! after a Codex update. Restarting them can interrupt sessions Shelbi knows
//! nothing about, so it only says so: in `shelbi status`, in `shelbi doctor`,
//! and on `events.log` when the hub starts.

use std::path::{Path, PathBuf};

/// The pid files Codex keeps under `$CODEX_HOME/app-server-daemon/`, and
/// whether each is the updater's. An older Codex used the last two names.
const PID_FILES: [(&str, bool); 4] = [
    ("daemon.pid", false),
    ("daemon-updater.pid", true),
    ("app-server.pid", false),
    ("app-server-updater.pid", true),
];

/// A running Codex background process that carries a Shelbi identity.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StaleProcess {
    pid: u32,
    updater: bool,
    project: String,
    workspace: Option<String>,
}

/// The warning for this user's Codex, or `None` when no server is up, when it
/// carries no Shelbi identity, or when its environment can't be read (Windows
/// has no supported way to).
pub(crate) fn stale_line() -> Option<String> {
    warning(&stale_processes(&codex_home()?, process_text))
}

/// Disclose a stale server on `events.log`, once per hub start.
pub(crate) fn disclose_stale() {
    let Some(home) = codex_home() else { return };
    if let Some(first) = stale_processes(&home, process_text).first() {
        let reason = format!("started by {}; see shelbi doctor", first.starter());
        if let Err(e) = shelbi_state::append_daemon_event("codex-server-stale", &reason) {
            tracing::debug!(error = %e, "failed to disclose a stale Codex server");
        }
    }
}

impl StaleProcess {
    fn starter(&self) -> String {
        match &self.workspace {
            Some(ws) => format!("workspace `{ws}` of project `{}`", self.project),
            None => format!("a pane of project `{}`", self.project),
        }
    }
}

fn codex_home() -> Option<PathBuf> {
    match std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        Some(home) => Some(home.into()),
        None => shelbi_core::home_dir().map(|home| home.join(".codex")),
    }
}

/// The processes `home`'s pid files name that are Codex servers with a Shelbi
/// identity. `text` gives a process's command line and environment.
fn stale_processes(home: &Path, text: impl Fn(u32) -> Option<Vec<String>>) -> Vec<StaleProcess> {
    let dir = home.join("app-server-daemon");
    PID_FILES
        .iter()
        .filter_map(|(file, updater)| {
            let record: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join(file)).ok()?).ok()?;
            let pid = u32::try_from(record["pid"].as_u64()?).ok().filter(|pid| *pid > 1)?;
            let words = text(pid)?;
            // A pid file outlives its process, and the pid is then anyone's.
            words.iter().any(|w| w == "app-server").then_some(())?;
            let var = |key: &str| {
                let found = words.iter().find_map(|w| w.strip_prefix(key)?.strip_prefix('='))?;
                (!found.is_empty()).then(|| found.to_string())
            };
            Some(StaleProcess {
                pid,
                updater: *updater,
                project: var("SHELBI_PROJECT")?,
                workspace: var(shelbi_state::WORKSPACE_ENV),
            })
        })
        .collect()
}

fn warning(stale: &[StaleProcess]) -> Option<String> {
    let first = stale.first()?;
    // `restart` leaves the updater alone, and it would start the next server
    // with the same environment.
    let updaters: String = stale.iter().filter(|p| p.updater).map(|p| format!("kill {} && ", p.pid)).collect();
    Some(format!(
        "codex: ⚠ Codex's shared background server was started by {} and runs every command with that \
         identity, so `shelbi` commands in the Codex sessions that use it can act on the wrong project. \
         Workers Shelbi starts now don't use it; Codex workers started before Shelbi was updated, and a \
         `codex` you run yourself, do. To fix it, when no Codex session is busy, run this in a terminal \
         outside Shelbi: {updaters}codex app-server daemon restart",
        first.starter(),
    ))
}

/// The words of `pid`'s command line and environment.
#[cfg(target_os = "linux")]
fn process_text(pid: u32) -> Option<Vec<String>> {
    let mut words = Vec::new();
    for file in ["cmdline", "environ"] {
        let bytes = std::fs::read(format!("/proc/{pid}/{file}")).ok()?;
        words.extend(bytes.split(|b| *b == 0).map(|w| String::from_utf8_lossy(w).into_owned()));
    }
    Some(words)
}

/// The words of `pid`'s command line and environment, which `ps` prints on
/// one line. A value with spaces comes apart; the ones read here have none.
#[cfg(all(unix, not(target_os = "linux")))]
fn process_text(pid: u32) -> Option<Vec<String>> {
    let out = shelbi_core::platform::command("ps")
        .args(["eww", "-o", "command=", "-p", &pid.to_string()])
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).split_whitespace().map(str::to_string).collect())
}

#[cfg(windows)]
fn process_text(_pid: u32) -> Option<Vec<String>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(files: &[(&str, u32)]) -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("app-server-daemon");
        std::fs::create_dir_all(&dir).unwrap();
        for (file, pid) in files {
            std::fs::write(dir.join(file), format!(r#"{{"pid":{pid},"processStartTime":"x"}}"#)).unwrap();
        }
        home
    }

    fn words(text: &str) -> Option<Vec<String>> {
        Some(text.split(' ').map(str::to_string).collect())
    }

    #[test]
    fn a_server_and_updater_with_a_workers_identity_are_named_with_the_fix() {
        let home = home(&[("daemon.pid", 41), ("daemon-updater.pid", 42)]);
        let stale = stale_processes(home.path(), |_| {
            words("/x/codex app-server --listen unix:// HOME=/h SHELBI_PROJECT=a SHELBI_WORKSPACE=alpha")
        });
        assert_eq!(stale.iter().map(|p| (p.pid, p.updater)).collect::<Vec<_>>(), [(41, false), (42, true)]);
        let line = warning(&stale).unwrap();
        assert!(line.contains("started by workspace `alpha` of project `a`"), "{line}");
        assert!(line.ends_with("kill 42 && codex app-server daemon restart"), "{line}");
        assert!(!line.contains('\n'));
    }

    #[test]
    fn a_restarted_server_beside_a_stale_updater_still_warns() {
        let home = home(&[("daemon.pid", 41), ("daemon-updater.pid", 42)]);
        let stale = stale_processes(home.path(), |pid| {
            words(if pid == 41 { "codex app-server HOME=/h" } else { "codex app-server SHELBI_PROJECT=a" })
        });
        assert_eq!(stale.iter().map(|p| p.pid).collect::<Vec<_>>(), [42]);
        assert!(warning(&stale).unwrap().contains("started by a pane of project `a`"));
    }

    #[test]
    fn nothing_to_say_about_a_clean_server_a_reused_pid_or_none() {
        let running = home(&[("daemon.pid", 41)]);
        for text in ["codex app-server HOME=/h", "vim SHELBI_PROJECT=a", "codex app-server SHELBI_PROJECT="] {
            assert_eq!(warning(&stale_processes(running.path(), |_| words(text))), None, "{text}");
        }
        assert_eq!(stale_processes(running.path(), |_| None), []);
        assert_eq!(stale_processes(&running.path().join("absent"), |_| words("codex app-server")), []);
    }

    /// What the stand-in prints once it is up.
    #[cfg(unix)]
    const STAND_IN_IS_UP: &str = "the stand-in is up";

    /// Not a test: the process [`a_live_processs_identity_is_read`] starts. It
    /// says when it is up, and stays up until its stdin closes.
    #[cfg(unix)]
    #[test]
    fn stands_in_for_a_codex_server() {
        if std::env::var_os("SHELBI_TEST_STAND_IN").is_some() {
            println!("\n{STAND_IN_IS_UP}");
            let _ = std::io::stdin().read_line(&mut String::new());
        }
    }

    /// The real reading, of a process this test starts. It is this test binary
    /// because macOS's `ps` keeps the environment of Apple's own (`/bin/sh`)
    /// to itself.
    ///
    /// It reads the process only once that says it is up: on Linux, `spawn` can
    /// return a moment before `/proc` has the new program's words, and its
    /// files are mostly empty until then.
    #[cfg(unix)]
    #[test]
    fn a_live_processs_identity_is_read() {
        use std::io::BufRead;

        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "commands::codex_server::tests::stands_in_for_a_codex_server", "app-server", "--nocapture"])
            .env("SHELBI_TEST_STAND_IN", "1")
            .env("SHELBI_PROJECT", "a")
            .env("SHELBI_WORKSPACE", "alpha")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // The lines end if the child dies first, so this can't hang on it. The
        // pipe stays open past the wait, for what libtest prints at the end.
        let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let up = lines.by_ref().map_while(Result::ok).any(|line| line == STAND_IN_IS_UP);
        let home = home(&[("daemon.pid", child.id())]);
        let stale = stale_processes(home.path(), process_text);
        drop(child.stdin.take());
        let status = child.wait().unwrap();
        assert!(up, "the stand-in ended before it was up: {status}");
        assert_eq!(
            stale,
            [StaleProcess { pid: child.id(), updater: false, project: "a".into(), workspace: Some("alpha".into()) }]
        );
    }
}
