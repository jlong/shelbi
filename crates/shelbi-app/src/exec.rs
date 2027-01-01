//! The executor seam.
//!
//! A command in the [registry](crate::command) does not *do* anything by
//! itself — invoking it yields an [`Effect`], a piece of plain data that
//! names what should happen. The host (the CLI today, the daemon-backed TUI
//! later) turns an `Effect` into real work through the [`Executor`] trait.
//!
//! This indirection is the point: the mutating effects are carried as
//! [`Effect::Mutate`] with a typed [`Mutation`], so `rt-mutations-daemon`
//! can implement [`Executor`] by routing those to the daemon's control
//! socket, while a local implementation runs the same library / CLI path
//! Shelbi uses today. Nothing in this module performs IO.

use crate::nav::View;

/// A resolved command's side effect — what the host should do. Pure data,
/// no behavior. The navigation effects are client-local view changes; the
/// launch/lifecycle effects are things the host performs (possibly with
/// UI); [`Effect::Mutate`] is the daemon-routable issue/state mutation set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Change the main view (a client-local navigation change). Carries the
    /// target [`View`]; `Session` views name the session to bind.
    ShowView(View),
    /// Focus a workspace, launching its pane lazily if needed.
    FocusWorkspace { project: String, workspace: String },
    /// Load a task into a review slot and show it.
    LoadReview { project: String, task_id: String },
    /// Open an editable config/instructions target in the user's editor.
    OpenEditor { target: EditTarget },
    /// Open the per-project error log.
    OpenErrorLog { project: String },
    /// Open issue `id`'s detail over the main area, as clicking its card on
    /// the board does (a client-local view).
    OpenIssue { project: String, id: String },
    /// Show the Changelog with entry `id` in view (a client-local view
    /// change).
    OpenChangelogEntry { project: String, id: String },
    /// Show the Documentation with document `path` open (a client-local view
    /// change).
    OpenDoc { project: String, path: String },
    /// Open Settings in place of the navigation column, on the page last
    /// used (a client-local view change; nothing stops).
    OpenSettings,
    /// Open Contact Us, the feedback dialog (a client-local dialog; the
    /// send is the dialog's own).
    SendFeedback,
    /// Show About Shelbi: this build's version and the project's links (a
    /// client-local view; nothing stops).
    OpenAbout,
    /// Show Acknowledgements: the bundled software and each license (a
    /// client-local view; nothing stops).
    OpenAcknowledgements,
    /// Change Theme…: open Settings on General with its theme list (a
    /// client-local view; picking a theme is the page's own save).
    ChangeTheme,
    /// Open the New task dialog over the current view (a client-local
    /// dialog; its create is a [`Mutation::AddIssue`]).
    NewIssue { project: String },
    /// Connect `project` to an issue tracker (a client-local dialog, or the
    /// TUI's Settings page; the connection is the dialog's own
    /// [`crate::far::Request::ConnectTracker`]).
    ConnectTracker { project: String },
    /// Open the Orchestrator view's Switch provider panel for `project` (a
    /// client-local panel; the switch is its own
    /// [`crate::state_write::StateWrite::SwitchOrchestrator`]).
    SwitchOrchestrator { project: String },
    /// Open the Switch provider panel of the worker session in `workspace`
    /// that the main area shows (a client-local panel; the switch is its own
    /// [`crate::state_write::StateWrite::SwitchSession`]).
    SwitchSession { project: String, workspace: String },
    /// Switch the client to another project.
    SwitchProject { project: String },
    /// Begin the add-project flow (the host collects the form, then calls
    /// [`Mutation::AddProject`]).
    AddProject,
    /// Open the Connect to Remote Session dialog (a client-local dialog;
    /// its searches and connection go through
    /// [`crate::launch::RemoteConnector`]).
    ConnectRemote,
    /// Show the launch screen (a client-local view; nothing stops).
    ShowLaunchScreen,
    /// Open another window (a multi-window client only; the registry never
    /// offers it to the TUI). The desktop opens it on a New tab, not on
    /// `project`.
    NewWindow { project: String },
    /// Open the window's machine switcher (a client that switches a window
    /// between machines only, [`crate::CommandModel::switch_machine`]; the
    /// TUI's model never lists it). Nothing reaches a daemon.
    SwitchMachine,
    /// List this machine's simulators in the palette, to open one in a pane
    /// (a client that draws them) or stop one. Nothing reaches a daemon: the
    /// store is read, and a stop marks it there.
    ListSimulators,
    /// Print what the focused pane shows, through the system print dialog
    /// (a client that prints only, [`crate::CommandModel::print`]; the TUI's
    /// model never lists it). Nothing reaches a daemon.
    Print,
    /// Open `project`, a project on another machine shown in a native
    /// window, in its terminal view: that machine's own Shelbi over `ssh -t`
    /// (the registry lists it only in a remote window,
    /// [`crate::CommandModel::remote_host`]). Nothing reaches a daemon.
    OpenTerminalView { project: String },
    /// Open a login shell at `place` (the home folder, `project`'s root, a
    /// workspace's worktree) in a tab of its own: a client that draws shell
    /// tabs only ([`crate::CommandModel::shell_tabs`]). Nothing reaches a
    /// daemon.
    OpenShell {
        project: String,
        place: crate::launch::shell::ShellPlace,
    },
    /// Run a split-pane command on the client's shown tab (its pane host
    /// calls the shared [`crate::panes::Layout`] operation). Client-local: a
    /// new pane's session is spawned by the client, or on a remote tab's
    /// machine by its relay, never by this daemon.
    Pane(crate::panes::PaneCommand),
    /// Detach this client: stop rendering and drop its connections, leaving
    /// every session and agent running (the palette's "Detach"; the same
    /// client-local stop `q` performs).
    Detach,
    /// Detach every *other* client attached to this session, leaving this one
    /// running (the palette's "Detach Other Clients"). A daemon round-trip.
    DetachOtherClients,
    /// Quit a project: end its sessions and mark it closed. The host
    /// confirms first.
    QuitProject { project: String },
    /// Close every open project but `keep` (the client's current one): end
    /// their sessions and mark them closed. The host confirms once for all
    /// of them first, then quits each through its Quit Project path.
    CloseOtherProjects { keep: String },
    /// Quit Shelbi entirely: end all sessions and stop the daemon. The host
    /// confirms first.
    QuitShelbi,
    /// A daemon-routable mutation (issue moves, review decisions, Zen
    /// toggle, project creation). This is the variant `rt-mutations-daemon`
    /// routes to the daemon.
    Mutate(Mutation),
}

/// An editable on-disk target the palette's `edit:*` commands open.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditTarget {
    /// The project settings YAML.
    Project,
    /// A named agent's `instructions.md`.
    Agent(String),
    /// The project's `zenmode.md`.
    ZenMode,
    /// The project's `workflows/` directory.
    Workflows,
    /// The project's `changelog-template.md`, the layout new changelog
    /// entries are written from.
    ChangelogTemplate,
}

/// A state mutation routed through the [`Executor`]. These are the
/// operations the plan moves behind the daemon's control socket with
/// per-issue queuing, expected state, and recheck before irreversible
/// steps. `rt-mutations-daemon` owns the daemon-side routing; here they are
/// just typed requests.
///
/// The issue mutations (`MoveIssue` … `PrioritizeIssue`) are the generic set the
/// plan names. They are not surfaced in the tmux palette today — the
/// registry carries them so the single-process TUI and the desktop app can
/// bind them without a second definition — while [`Mutation::ToggleZen`]
/// and [`Mutation::AddProject`] are the lifecycle mutations the current
/// palette already performs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mutation {
    /// Move an issue to another status, running the workflow's gated merge
    /// when the move crosses a merge edge.
    MoveIssue {
        project: String,
        id: String,
        to_status: String,
    },
    /// Start an issue: dispatch it to a workspace agent.
    StartIssue { project: String, id: String },
    /// Assign an issue to a named workspace.
    AssignIssue {
        project: String,
        id: String,
        workspace: String,
    },
    /// Approve (accept) a review task, running the gated merge.
    ApproveReview { project: String, id: String },
    /// Reject a review task with a reason.
    RejectReview {
        project: String,
        id: String,
        reason: String,
    },
    /// Edit an issue's fields (title/body/workflow). A `None` field is left
    /// as it is.
    EditIssue {
        project: String,
        id: String,
        title: Option<String>,
        body: Option<String>,
        /// Move the issue to another workflow (the daemon validates it).
        workflow: Option<String>,
        /// The title / body this edit replaces: the daemon refuses the edit
        /// as changed elsewhere if the stored one differs, so an editor's
        /// save never overwrites a change it hasn't seen (`issue_edit`).
        expect_title: Option<String>,
        expect_body: Option<String>,
    },
    /// Add a new issue (the New task dialog's create, `shelbi issue add`'s
    /// fields): its title, its Markdown body (`None` defaults it to the
    /// title), the workflow (`None` follows the project's default), the
    /// status it starts in (`None` is `backlog`), and whether it lands at the
    /// top of that status's queue rather than the end.
    AddIssue {
        project: String,
        title: String,
        body: Option<String>,
        workflow: Option<String>,
        status: Option<String>,
        top: bool,
        /// The board rule and the values picked for it
        /// ([`shelbi_proto::control::AddSpec::rule_ask`]).
        rule_ask: shelbi_proto::control::RuleAsk,
    },
    /// Reorder an issue within its status column: land it at absolute slot
    /// `position` (0 is the top) of the column's priority order.
    PrioritizeIssue {
        project: String,
        id: String,
        position: u32,
    },
    /// Delete an issue (`shelbi issue rm`): a remote tracker that can't
    /// delete closes or cancels it ([`crate::issue_delete::DeleteEffect`]).
    DeleteIssue { project: String, id: String },
    /// Move an issue between the project's tracker and Shelbi's own board
    /// (`shelbi issue track` / `untrack`, [`crate::issue_home`]).
    MoveIssueHome {
        project: String,
        id: String,
        to: crate::issue_home::IssueHomeTarget,
    },
    /// Toggle Zen Mode for a project.
    ToggleZen { project: String },
    /// Create and open a new project: the answers the host's new-project
    /// flow collected (the steps every front end shares,
    /// [`crate::new_project`]), for the one creation engine.
    AddProject { plan: Box<crate::new_project::NewProject> },
}

/// The result of running an [`Effect`].
pub type ExecOutcome = Result<(), ExecError>;

/// Why running an effect failed. The host maps real errors (IO, `gh`, git,
/// a daemon round-trip) into these; the variants stay coarse so the app
/// model does not couple to any one backend's error type.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ExecError {
    /// The command referenced something that no longer exists (a task that
    /// moved, a workspace that was removed).
    #[error("not found: {0}")]
    NotFound(String),
    /// The command's expected precondition no longer holds (optimistic
    /// concurrency: another client changed the state first).
    #[error("state changed: {0}")]
    Conflict(String),
    /// The backend refused or failed the operation.
    #[error("{0}")]
    Backend(String),
    /// The daemon is shutting down and took no new work: nothing was changed,
    /// and the same request can be sent again. What a caller sees only once the
    /// client's own retries (`exec_daemon::retry_through_drain`) ran out.
    #[error("{0}")]
    ShuttingDown(String),
    /// The daemon didn't answer in time. Unlike the others this says nothing
    /// about the change itself: it may still land.
    #[error("no answer from the daemon")]
    NoAnswer,
}

impl ExecError {
    /// This error with the far machine it came from named in its message: the
    /// message a remote window shows, the kind (and so any retry) unchanged.
    pub(crate) fn with_host(self, host: &str) -> Self {
        match self {
            ExecError::ShuttingDown(m) => ExecError::ShuttingDown(format!("{host}: {m}")),
            other => ExecError::Backend(format!("{host}: {other}")),
        }
    }
}

/// The seam the registry calls to perform a command's [`Effect`].
///
/// A host implements this once. The local implementation (CLI / in-process
/// TUI) runs the same library or CLI path used today; `rt-mutations-daemon`
/// will implement it by routing [`Effect::Mutate`] to the daemon while
/// handling the navigation effects client-side.
pub trait Executor {
    /// Perform `effect`. Returns `Ok(())` when the effect was carried out
    /// (or scheduled, for async daemon work the host tracks separately).
    fn run(&mut self, effect: Effect) -> ExecOutcome;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A recording executor used by the command-registry tests: it captures
    /// the effects it is handed and reports a configurable outcome.
    #[derive(Default)]
    pub struct RecordingExecutor {
        pub seen: Vec<Effect>,
        pub fail_next: Option<ExecError>,
    }

    impl Executor for RecordingExecutor {
        fn run(&mut self, effect: Effect) -> ExecOutcome {
            self.seen.push(effect);
            match self.fail_next.take() {
                Some(e) => Err(e),
                None => Ok(()),
            }
        }
    }

    #[test]
    fn recording_executor_captures_effects_in_order() {
        let mut ex = RecordingExecutor::default();
        assert!(ex.run(Effect::ShowView(View::Issues)).is_ok());
        assert!(ex
            .run(Effect::Mutate(Mutation::ToggleZen {
                project: "alpha".into()
            }))
            .is_ok());
        assert_eq!(ex.seen.len(), 2);
        assert_eq!(ex.seen[0], Effect::ShowView(View::Issues));
    }

    #[test]
    fn executor_surfaces_a_configured_failure_once() {
        let mut ex = RecordingExecutor {
            fail_next: Some(ExecError::Conflict("moved".into())),
            ..Default::default()
        };
        let out = ex.run(Effect::QuitShelbi);
        assert!(matches!(out, Err(ExecError::Conflict(_))));
        // The failure is one-shot; the next effect succeeds.
        assert!(ex.run(Effect::QuitShelbi).is_ok());
    }
}
