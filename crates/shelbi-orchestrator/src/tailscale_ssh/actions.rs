//! What Settings and its dialog call ([`SshActions`]), for real.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use shelbi_app::settings::tailscale_ssh::{Choice, Failed, Progress, SshActions};

use super::turn::{self, Turn};

/// The live actions, which reach machines over `ssh`.
pub fn actions() -> Arc<dyn SshActions> {
    Arc::new(Live { check_again: |_| "Press Check Again".into() })
}

/// [`actions`] for the command line, whose Check Again is the same command.
pub fn command_actions() -> impl SshActions {
    Live { check_again: |name| format!("Run `shelbi tailscale ssh {name} on` again") }
}

struct Live {
    /// How the user has Shelbi try to sign in again at a machine.
    check_again: fn(&str) -> String,
}

impl Live {
    fn failed(&self, stopped: turn::Stopped) -> Failed {
        let check_again = (self.check_again)(&stopped.name);
        stopped.into_failed(&check_again)
    }
}

impl SshActions for Live {
    fn busy(&self, host: &str, name: &str) -> Option<String> {
        super::working(host).map(|busy| busy.sentence(name))
    }

    fn choose(&self, choice: &Choice) -> Result<(), String> {
        super::choose(&choice.host, &choice.name, choice.choice).map_err(|e| e.to_string())
    }

    fn turn(
        &self,
        host: &str,
        name: &str,
        to: Turn,
        tell: &dyn Fn(Progress),
        cancel: &AtomicBool,
    ) -> Result<(), Failed> {
        turn::turn(host, name, to, tell, cancel).map_err(|stopped| self.failed(*stopped))
    }

    fn check(&self, host: &str, name: &str, tell: &dyn Fn(Progress), cancel: &AtomicBool) -> Result<(), Failed> {
        turn::check(host, name, tell, cancel).map_err(|stopped| self.failed(*stopped))
    }

    fn settle(&self) {
        super::settle_without_daemon();
    }
}
