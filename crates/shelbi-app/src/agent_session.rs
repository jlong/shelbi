//! The conversation a slot's agent runs, as `shelbi issue show`, `shelbi
//! status` and both clients' issue detail show it: `Claude Code 7d2c6c1e-… ·
//! resumes on relaunch`.
//!
//! The id is the harness's own, from the workspace's session ledger
//! ([`shelbi_state::agent_sessions`]). `shelbi_orchestrator::workspace::working_sessions`
//! reads it and decides what a relaunch does, by the rules the relaunch itself
//! goes by. The board read carries the result
//! ([`crate::board::BoardRead::sessions`]), so a remote project's come over the
//! same link.

use serde::{Deserialize, Serialize};
use shelbi_core::RunnerKind;

/// What the next relaunch of a session does about its conversation, as far as
/// the hub knows without asking the workspace's machine. A conversation that
/// has gone missing there still starts over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relaunch {
    /// Brings back this one, by its id.
    Resumes,
    /// Continues the runner's newest one in the folder (`--continue`): Shelbi
    /// has no id for it.
    Continues,
    /// Starts a new one.
    #[serde(other)]
    StartsOver,
}

impl Relaunch {
    pub fn label(self) -> &'static str {
        match self {
            Relaunch::Resumes => "resumes on relaunch",
            Relaunch::Continues => "continues the newest conversation on relaunch",
            Relaunch::StartsOver => "starts over on relaunch",
        }
    }
}

/// The session a slot's agent was last launched in for an issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSessionInfo {
    pub task_id: String,
    pub workspace: String,
    pub runner: RunnerKind,
    /// The harness's own session or thread id. `None` when Shelbi doesn't know
    /// it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub relaunch: Relaunch,
}

impl AgentSessionInfo {
    /// `Claude Code 7d2c6c1e-…`, or `Codex, no ID`.
    pub fn name(&self) -> String {
        let runner = crate::settings::agents::runner_label(self.runner);
        match &self.id {
            Some(id) => format!("{runner} {id}"),
            None => format!("{runner}, no ID"),
        }
    }

    /// The CLI's one line: `Claude Code 7d2c6c1e-… · resumes on relaunch`. A
    /// client puts the two parts under each other, or an id cuts off the second
    /// in a narrow window.
    pub fn label(&self) -> String {
        format!("{} · {}", self.name(), self.relaunch.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_names_the_runner_its_id_and_what_a_relaunch_does() {
        let line = |runner, id: Option<&str>, relaunch| {
            let (task_id, workspace) = ("fix".into(), "alpha".into());
            AgentSessionInfo { task_id, workspace, runner, id: id.map(str::to_string), relaunch }.label()
        };
        assert_eq!(line(RunnerKind::Claude, Some("7d2c"), Relaunch::Resumes), "Claude Code 7d2c · resumes on relaunch");
        assert_eq!(
            line(RunnerKind::Pi, None, Relaunch::Continues),
            "Pi, no ID · continues the newest conversation on relaunch"
        );
        assert_eq!(line(RunnerKind::Codex, None, Relaunch::StartsOver), "Codex, no ID · starts over on relaunch");
    }

    /// A newer hub may send an answer this client doesn't know.
    #[test]
    fn an_unknown_answer_promises_nothing() {
        let relaunch: Relaunch = serde_json::from_str("\"forks\"").unwrap();
        assert_eq!(relaunch, Relaunch::StartsOver);
    }
}
