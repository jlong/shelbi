//! Which macOS login session an orchestrator is started in.
//!
//! Whoever opens a project starts its orchestrator, as a detached process of
//! their own. Over SSH that is the wrong login session: the orchestrator would
//! run for its whole life without the keychain, notifications and the
//! `ssh-agent` that signs commits. So from there it is started in the login
//! session at the screen, through the same one-shot launchd job as the daemon
//! ([`shelbi_core::login_session`]).
//!
//! What launchd runs is `shelbi session new`, not the session itself. That
//! reads the login shell's environment over there, so the orchestrator gets
//! what it would have had if the project had been opened at the Mac, down to an
//! `SSH_AUTH_SOCK` the user's own shell setup chooses.
//!
//! Every way of starting one comes through here: opening a project, a reload, a
//! restart, a provider switch, and the daemon replacing one that died.
//!
//! When it can't be done (nobody is logged in at the screen, or macOS refuses)
//! the orchestrator is started right here, with a warning. It works as far as
//! anything does over SSH.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::time::Duration;

use shelbi_core::login_session::{self, LoginLaunch, LoginSession, RunError, SessionManager};
use shelbi_core::Result;
use shelbi_session::SpawnSpec;

use crate::session_process_backend::SessionProcessBackend;

/// How long `shelbi session new` gets. It reads the login shell's environment
/// first, which alone may take 10 seconds before it is given up on.
const START_LIMIT: Duration = Duration::from_secs(30);

const NOBODY_AT_THE_SCREEN: &str = "nobody is logged in at the screen";

/// Start the orchestrator session `spec` for `project`.
pub(crate) fn start(project: &str, spec: SpawnSpec) -> Result<()> {
    let elsewhere = shelbi_state::login_session_in_use()
        .filter(|session| belongs_elsewhere(&session.manager(), std::env::var_os("SSH_CONNECTION")));
    start_in(project, spec, elsewhere, &Sessions)
}

/// Whether this process isn't in the login session at the screen, or is but
/// carries an SSH login's environment: a tmux server started at the Mac gives a
/// shell opened over SSH that login's variables.
fn belongs_elsewhere(manager: &SessionManager, ssh_connection: Option<OsString>) -> bool {
    *manager != SessionManager::Aqua || ssh_connection.is_some_and(|v| !v.is_empty())
}

/// This process's own way of starting a session. A seam for the tests.
trait Here {
    fn spawn(&self, spec: SpawnSpec) -> Result<()>;
    /// Whether the session `name` is up, given a moment to appear.
    fn came_up(&self, name: &str) -> bool;
}

struct Sessions;

impl Here for Sessions {
    fn spawn(&self, spec: SpawnSpec) -> Result<()> {
        SessionProcessBackend.spawn_session(spec).map(drop)
    }
    fn came_up(&self, name: &str) -> bool {
        SessionProcessBackend.wait_to_attach(name)
    }
}

/// `elsewhere` is the login session to start it in, `None` to start it here.
fn start_in(
    project: &str,
    spec: SpawnSpec,
    elsewhere: Option<&dyn LoginSession>,
    here: &dyn Here,
) -> Result<()> {
    let Some(session) = elsewhere else {
        return here.spawn(spec);
    };
    let why = if session.user_at_screen() {
        let started = session_new(&spec)
            .map_err(RunError::from)
            .and_then(|what| login_session::run(session, &what, START_LIMIT));
        match started {
            Ok(()) => {
                // Not this process's child, so nothing else says it is there.
                here.came_up(&spec.name);
                return Ok(());
            }
            // Never start a second one beside it.
            Err(e) if e.cut_short && here.came_up(&spec.name) => return Ok(()),
            Err(e) => e.why,
        }
    } else {
        NOBODY_AT_THE_SCREEN.to_string()
    };
    here.spawn(spec)?;
    warn_outside(project, &why);
    Ok(())
}

/// Say once that this orchestrator runs outside the login session: in the feed,
/// and on the terminal of whoever ran the command. (The daemon was started from
/// the same place, so its banner is up as well.)
fn warn_outside(project: &str, why: &str) {
    tracing::warn!(
        project,
        "the orchestrator was started outside this Mac's login session ({why}), so it may not \
         reach your keychain or SSH keys. Once you are logged in at the Mac's screen, restart it \
         with `shelbi reload`"
    );
    let _ = shelbi_state::append_supervision_event(project, None, "outside-login-session", why);
}

/// `shelbi session new` for `spec`, as launchd is to run it: with this process's
/// environment, less what names a project ([`login_session::launch`] leaves out
/// what belongs to this session).
fn session_new(spec: &SpawnSpec) -> std::result::Result<LoginLaunch, String> {
    let exe = std::env::current_exe().map_err(|e| format!("finding the shelbi program: {e}"))?;
    let mut env: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    env.retain(|key, _| !shelbi_core::PROJECT_SCOPED_VARS.iter().any(|v| key == v));
    let args = crate::remote_session::session_new_args(spec);
    Ok(LoginLaunch { exe, args, env, stderr: None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_core::login_session::Launched;
    use shelbi_core::Error;
    use std::cell::{Cell, RefCell};

    /// How a [`Screen`] answers a launch. It never runs anything.
    #[derive(Clone, Copy)]
    enum Answer {
        /// The program ran and succeeded.
        Works,
        /// It was stopped before it said how it went.
        CutShort,
        /// launchd wouldn't take the job.
        Refuses,
    }

    /// A login session that records what it is asked to start.
    struct Screen {
        user_there: bool,
        answer: Answer,
        asked: RefCell<Vec<LoginLaunch>>,
    }

    impl Screen {
        fn that(answer: Answer) -> Self {
            Self { user_there: true, answer, asked: Default::default() }
        }
        fn empty() -> Self {
            Self { user_there: false, ..Self::that(Answer::Works) }
        }
    }

    impl LoginSession for Screen {
        fn manager(&self) -> SessionManager {
            SessionManager::Other("Background".into())
        }
        fn user_at_screen(&self) -> bool {
            self.user_there
        }
        fn launch(&self, what: &LoginLaunch) -> std::result::Result<Launched, String> {
            self.asked.borrow_mut().push(what.clone());
            match self.answer {
                Answer::Works => {
                    let status = what.args.iter().find(|a| a.ends_with("status")).unwrap();
                    std::fs::write(status, "0\n").unwrap();
                    Ok(Launched { pid: std::process::id() })
                }
                Answer::CutShort => Ok(Launched { pid: 0 }),
                Answer::Refuses => {
                    Err("launchctl bootstrap: Bootstrap failed: 5: Input/output error".into())
                }
            }
        }
    }

    #[derive(Default)]
    struct FakeHere {
        spawned: RefCell<Vec<String>>,
        up: Cell<bool>,
        fails: bool,
    }

    impl Here for FakeHere {
        fn spawn(&self, spec: SpawnSpec) -> Result<()> {
            self.spawned.borrow_mut().push(spec.name);
            if self.fails {
                return Err(Error::Other("no such folder".into()));
            }
            Ok(())
        }
        fn came_up(&self, _name: &str) -> bool {
            self.up.get()
        }
    }

    fn spec() -> SpawnSpec {
        crate::orchestrator_session_spec("p", "shelbi-p", std::path::Path::new("/w"), "claude 'a b'")
    }

    fn warnings() -> Vec<String> {
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();
        log.lines().filter(|l| l.contains("outside-login-session")).map(str::to_string).collect()
    }

    #[test]
    fn only_a_process_at_the_screen_with_no_ssh_login_starts_it_itself() {
        let ssh = || Some(OsString::from("10.0.0.1 50000 10.0.0.2 22"));
        let background = SessionManager::Other("Background".into());
        assert!(!belongs_elsewhere(&SessionManager::Aqua, None));
        assert!(!belongs_elsewhere(&SessionManager::Aqua, Some("".into())));
        assert!(belongs_elsewhere(&SessionManager::Aqua, ssh()), "tmux, attached over SSH");
        assert!(belongs_elsewhere(&background, ssh()));
        assert!(belongs_elsewhere(&background, None), "a daemon started over SSH");
        assert!(belongs_elsewhere(&SessionManager::Unreadable, None));
    }

    #[test]
    fn at_the_screen_it_is_started_here_and_nothing_is_said() {
        let _home = crate::test_lock::isolated_home();
        let here = FakeHere::default();
        start_in("p", spec(), None, &here).unwrap();
        assert_eq!(*here.spawned.borrow(), ["p/orch"]);
        assert!(warnings().is_empty());
    }

    #[test]
    fn over_ssh_the_login_session_is_asked_to_run_session_new() {
        let _home = crate::test_lock::isolated_home();
        std::env::set_var("SHELBI_PROJECT", "another");
        let (screen, here) = (Screen::that(Answer::Works), FakeHere::default());
        start_in("p", spec(), Some(&screen), &here).unwrap();
        std::env::remove_var("SHELBI_PROJECT");

        assert!(here.spawned.borrow().is_empty(), "not as a child of this process");
        let asked = screen.asked.borrow();
        let args = &asked[0].args;
        let at = args.iter().position(|a| a == "session").expect("the shelbi command");
        assert_eq!(args[at..at + 4], ["session", "new", "--name", "p/orch"]);
        assert!(args.last().unwrap().contains("exec claude 'a b'"), "{args:?}");
        assert!(asked[0].env.contains_key(std::ffi::OsStr::new("SHELBI_HOME")));
        assert!(!asked[0].env.contains_key(std::ffi::OsStr::new("SHELBI_PROJECT")));
        assert!(warnings().is_empty());
    }

    #[test]
    fn with_nobody_at_the_screen_it_is_started_here_with_one_warning() {
        let _home = crate::test_lock::isolated_home();
        let (screen, here) = (Screen::empty(), FakeHere::default());
        start_in("p", spec(), Some(&screen), &here).unwrap();
        assert!(screen.asked.borrow().is_empty(), "there is no session to ask");
        assert_eq!(*here.spawned.borrow(), ["p/orch"]);
        let said = warnings();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("project=p") && said[0].contains("nobody"), "{said:?}");
    }

    #[test]
    fn a_refused_start_falls_back_to_here_and_says_why() {
        let _home = crate::test_lock::isolated_home();
        let (screen, here) = (Screen::that(Answer::Refuses), FakeHere::default());
        start_in("p", spec(), Some(&screen), &here).unwrap();
        assert_eq!(screen.asked.borrow().len(), 1);
        assert_eq!(*here.spawned.borrow(), ["p/orch"]);
        let said = warnings();
        assert!(said.len() == 1 && said[0].contains("Input/output_error"), "{said:?}");
    }

    #[test]
    fn a_start_cut_short_is_repeated_here_only_when_no_session_came_up() {
        let _home = crate::test_lock::isolated_home();
        for (up, spawned) in [(true, 0), (false, 1)] {
            let here = FakeHere::default();
            here.up.set(up);
            start_in("p", spec(), Some(&Screen::that(Answer::CutShort)), &here).unwrap();
            assert_eq!((here.spawned.borrow().len(), warnings().len()), (spawned, spawned));
        }
    }

    #[test]
    fn a_start_that_fails_here_too_is_an_error_not_a_warning() {
        let _home = crate::test_lock::isolated_home();
        let here = FakeHere { fails: true, ..Default::default() };
        let err = start_in("p", spec(), Some(&Screen::empty()), &here).unwrap_err();
        assert!(err.to_string().contains("no such folder"), "{err}");
        assert!(warnings().is_empty());
    }
}
