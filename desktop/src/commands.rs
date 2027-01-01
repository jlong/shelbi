//! Exhaustive dispatch over the shared command and view enums.
//!
//! This is the desktop half of the plan's parity rule: every front end
//! matches [`CommandKind`] and [`View`] with **no wildcard arm**, so adding a
//! variant upstream in `shelbi-app` fails to compile here until the desktop
//! handles it. Do not add a `_ =>` arm to either match.
//!
//! Every arm is real: there is no not-implemented path. A command either
//! routes to a view, runs through the board, or asks the [`CommandHost`] (the
//! window) for one specific action, which the window performs with its
//! context in hand. `dt-parity-audit` removed the foundation's stub once the
//! last arms (`OpenEditor`, and `FocusSession`, retired upstream with the
//! tmux-era legacy agents it focused) were done.


use shelbi_app::launch::shell::ShellPlace;
use shelbi_app::panes::PaneCommand;
use shelbi_app::{CommandKind, EditTarget, Mutation, View};

/// What dispatch needs from its caller. The window implements it; tests
/// implement it with a recorder, so dispatch is exercised without a gpui
/// context.
pub trait CommandHost {
    /// Route the main area to `view` (`ClientState::set_view`) and focus it.
    fn show_view(&mut self, view: &View);
    /// Run an issue mutation (`MoveIssue`, `StartIssue`, `AssignIssue`,
    /// `EditIssue`, `AddIssue`) through the board, which captures the state
    /// the user was looking at and sends it with `execute_mutation` off the UI
    /// thread.
    fn issue_command(&mut self, kind: &CommandKind);
    /// Switch this window to `project` (in place: no new window).
    fn switch_project(&mut self, project: &str);
    /// Open another window, on a New tab.
    fn new_window(&mut self);
    /// Open the machine switcher's menu, the keyboard on the window's
    /// machine.
    fn switch_machine(&mut self);
    /// List this machine's simulators in the palette, to open one in a
    /// pane or stop it.
    fn list_simulators(&mut self);
    /// File ▸ Print… (⌘P): the focused page (a document, an issue, a
    /// result, a Changelog entry) in the system's print dialog.
    fn print(&mut self);
    /// Run a split-pane command in the shown tab, as its chord does (the
    /// tab's `PaneSet`: a split and its load menu, Close Pane, the shared
    /// arrange).
    fn pane(&mut self, command: PaneCommand);
    /// Show the project switcher.
    fn open_project_switcher(&mut self);
    /// Leave: close the app, leaving every session and agent running.
    fn detach(&mut self);
    /// Tell every other attached client to detach.
    fn detach_other_clients(&mut self);
    /// Confirm, then quit this window's project (its agents stop).
    fn quit_project(&mut self);
    /// Confirm once, then quit every other project this window has a tab
    /// for, keeping its own.
    fn close_other_projects(&mut self);
    /// Confirm, then quit Shelbi (every agent stops, the daemon exits).
    fn quit_shelbi(&mut self);
    /// Toggle Zen Mode (through the first-run intro on a first off-to-on).
    fn toggle_zen(&mut self);
    /// Open the project's error log.
    fn open_error_log(&mut self);
    /// Open Settings (on the page last used), as ⌘, does.
    fn open_settings(&mut self);
    /// Change Theme…: Settings ▸ General with the Theme gallery taking the
    /// keys, so the arrows preview at once.
    fn change_theme(&mut self);
    /// Open Contact Us over the window.
    fn send_feedback(&mut self);
    /// Open New task over the window.
    fn new_issue(&mut self);
    /// Open Connect to an Issue tracker for the window's project.
    fn connect_tracker(&mut self);
    /// Show the Orchestrator view with Switch orchestrator open over it.
    fn switch_orchestrator(&mut self);
    /// Open the Switch panel of the worker session `workspace` shows.
    fn switch_session(&mut self, workspace: &str);
    /// Show the About Shelbi window (or the open one to the front).
    fn open_about(&mut self);
    /// Show the Acknowledgements window (or the open one to the front).
    fn open_acknowledgements(&mut self);
    /// Open the add-project form.
    fn open_add_project(&mut self);
    /// Open the Connect to Remote Session dialog.
    fn connect_remote(&mut self);
    /// Show the launch screen.
    fn show_launch_screen(&mut self);
    /// Open this remote window's project in its terminal view: the far TUI
    /// in a terminal window of its own.
    fn open_terminal_view(&mut self);
    /// Open a login shell at `place` (the home folder, this project's root,
    /// a workspace's worktree) in a new tab after the others.
    fn open_shell(&mut self, place: &ShellPlace);
    /// Open a review task: a queued one asks which slot to load it onto.
    fn load_review(&mut self, task_id: &str);
    /// Approve (accept and merge) a review task.
    fn approve_review(&mut self, id: &str);
    /// Ask for the reason to reject a review task with.
    fn ask_reject_reason(&mut self, id: &str);
    /// Reject a review task with `reason`.
    fn reject_review(&mut self, id: &str, reason: &str);
    /// Open an `edit:*` target (project settings, an agent's instructions,
    /// `zenmode.md`, the workflows directory) in the user's editor.
    fn open_editor(&mut self, target: &EditTarget);
    /// Open issue `id`'s detail on the board, as clicking its card does (the
    /// palette's issue result).
    fn open_issue(&mut self, id: &str);
    /// Show the Changelog scrolled to entry `id` (the palette's Changelog
    /// result).
    fn open_changelog_entry(&mut self, id: &str);
    /// Show the Documentation with document `path` open (the palette's docs search
    /// results, a `docs:` link in a task body).
    fn open_doc(&mut self, path: &str);
}

/// Run a command. Every [`CommandKind`] variant has its own arm.
pub fn dispatch_command(kind: &CommandKind, host: &mut impl CommandHost) {
    match kind {
        CommandKind::ShowView(view) => dispatch_view(view, host),
        // dt-workspace-view: the Workspace view. Selecting it attaches the
        // agent; an idle workspace shows the TUI's idle placeholder (nothing
        // is launched from here: the daemon dispatches agents).
        CommandKind::FocusWorkspace { workspace } => {
            host.show_view(&View::Session(workspace.clone()))
        }
        // A serving task opens the Review view (dt-review-view); a queued one
        // asks which free slot to load it onto first.
        CommandKind::LoadReview { task_id } => host.load_review(task_id),
        CommandKind::ToggleZen => host.toggle_zen(),
        CommandKind::OpenErrorLog => host.open_error_log(),
        // The registry's Settings: the same Settings ⌘, opens.
        CommandKind::OpenSettings => host.open_settings(),
        // The sidebar footer's megaphone, Help ▸ Send Feedback… and the
        // palette's entry: Contact Us.
        CommandKind::SendFeedback => host.send_feedback(),
        // The board's New issue and `n`, File ▸ New Issue… and the
        // palette's entry: New task, over the window.
        CommandKind::NewIssue => host.new_issue(),
        // The Issues header's ⋮ ▸ Connect to issue tracker…, File ▸ Connect
        // to Issue Tracker… and the palette's entry: the guided flow's
        // window, on this window's project.
        CommandKind::ConnectTracker => host.connect_tracker(),
        // The Orchestrator view's header button and the palette's entry:
        // the panel over the view.
        CommandKind::SwitchOrchestrator => host.switch_orchestrator(),
        // The palette's Switch Provider · <workspace> (<Agent>) and View ▸
        // Switch Provider… over a worker session: its panel.
        CommandKind::SwitchSession { workspace } => host.switch_session(workspace),
        // Shelbi ▸ About Shelbi: its own small window.
        CommandKind::OpenAbout => host.open_about(),
        // About's Acknowledgements link, Help ▸ Acknowledgements: its own
        // window.
        CommandKind::OpenAcknowledgements => host.open_acknowledgements(),
        // Change Theme…: Settings ▸ General, the Theme gallery taking the
        // keys.
        CommandKind::ChangeTheme => host.change_theme(),
        // The window switches in place (dt-switch-project-in-window). A bare
        // switch (no target) opens the switcher (the desktop's New tab).
        CommandKind::SwitchProject { project } => {
            if project.is_empty() {
                host.open_project_switcher()
            } else {
                host.switch_project(project)
            }
        }
        CommandKind::AddProject => host.open_add_project(),
        // Shelbi ▸ Connect to Remote Session… and the launch screen
        // (`CommandModel::remote_connect` / `launch_screen`).
        CommandKind::ConnectRemote => host.connect_remote(),
        CommandKind::ShowLaunchScreen => host.show_launch_screen(),
        // View ▸ Open in Terminal View (a native remote window's): the far
        // machine's TUI over `ssh -t`, beside this window.
        CommandKind::OpenTerminalView => host.open_terminal_view(),
        // The palette's Open shell, in the home folder, the project's root
        // or the selected workspace's worktree: a shell tab of its own.
        CommandKind::OpenShell { place } => host.open_shell(place),
        // File ▸ New Window (⌘⇧N): another window, on this project, that
        // switches on its own.
        CommandKind::NewWindow => host.new_window(),
        // View ▸ Switch Machine… (⇧⌘M): the switcher's menu at the tab
        // bar's left (`CommandModel::switch_machine`, while it shows).
        CommandKind::SwitchMachine => host.switch_machine(),
        // View ▸ Simulators…: the palette, on this Mac's simulators.
        CommandKind::ListSimulators => host.list_simulators(),
        // File ▸ Print… (⌘P), the palette's Print Document…, the doc and
        // issue menus' Print…: the system's print dialog on the focused
        // page.
        CommandKind::Print => host.print(),
        // Window ▸ Panes and the palette's pane rows (Split Right, Close
        // Pane, Focus Pane Left ...): the shown tab's pane host, as the
        // pane chords reach it.
        CommandKind::Pane(command) => host.pane(*command),
        CommandKind::Detach => host.detach(),
        CommandKind::DetachOtherClients => host.detach_other_clients(),
        CommandKind::QuitProject => host.quit_project(),
        // File ▸ Close All Other Projects…, the palette's, a tab's context
        // menu (with that tab's project kept).
        CommandKind::CloseOtherProjects => host.close_other_projects(),
        // Not the app's Cmd+Q: that only closes this client. This is the
        // registry's "stop every agent and shut Shelbi down".
        CommandKind::QuitShelbi => host.quit_shelbi(),
        // The same path the TUI opens (`edit_target_path`), in the user's
        // editor: a terminal editor in Terminal.app, a GUI one directly.
        CommandKind::OpenEditor { target } => host.open_editor(target),
        // The palette's search results: the issue's detail on the board (as
        // a Changelog issue chip opens it), the Changelog at the entry.
        CommandKind::OpenIssue { id } => host.open_issue(id),
        CommandKind::OpenChangelogEntry { id } => host.open_changelog_entry(id),
        CommandKind::OpenDoc { path } => host.open_doc(path),
        // The board's issue mutations (dt-issues-board; drag and drop reuses
        // MoveIssue and adds PrioritizeIssue in dt-board-dnd).
        CommandKind::MoveIssue { .. }
        | CommandKind::StartIssue { .. }
        | CommandKind::AssignIssue { .. }
        | CommandKind::PrioritizeIssue { .. }
        // The task pane's Workflow property (dt-task-inline-properties).
        | CommandKind::SetIssueWorkflow { .. }
        // The task pane's More ▸ Delete issue…, once its confirm is answered.
        | CommandKind::DeleteIssue { .. }
        // The card menu's and pane's Move to Linear / Make local (tpw-move).
        | CommandKind::MoveIssueHome { .. } => host.issue_command(kind),
        // Approve has no confirmation, in either client.
        CommandKind::ApproveReview { id } => host.approve_review(id),
        // The palette's reject carries no reason: ask for one first.
        CommandKind::RejectReview { id, reason } => {
            if reason.trim().is_empty() {
                host.ask_reject_reason(id)
            } else {
                host.reject_review(id, reason)
            }
        }
        CommandKind::EditIssue { .. } | CommandKind::AddIssue { .. } => host.issue_command(kind),
    }
}

/// Whether `kind` asks the daemon to do something (start, change, or stop
/// work), as opposed to only showing what is already there. While a relaunch
/// is required (the CLI was upgraded under the app) these are refused; views,
/// including attached session views, keep working. No wildcard arm.
pub fn sends_to_daemon(kind: &CommandKind) -> bool {
    match kind {
        CommandKind::ShowView(_) => false,
        CommandKind::OpenErrorLog => false,
        // Settings itself is local; its pages' saves are their own.
        CommandKind::OpenSettings => false,
        // The dialog's send goes to the feedback endpoint, not the daemon.
        CommandKind::SendFeedback => false,
        // Opens the dialog; its Create Task is its own add.
        CommandKind::NewIssue => false,
        // Opens the flow; its connection is its own request (and it reads
        // the project's config over the window's source).
        CommandKind::ConnectTracker => false,
        // Opens the panel; its Switch & reload is its own daemon write.
        CommandKind::SwitchOrchestrator => false,
        CommandKind::SwitchSession { .. } => false,
        // Only shows this build's version and the project's links.
        CommandKind::OpenAbout => false,
        // Only shows the bundled software's licenses, built in.
        CommandKind::OpenAcknowledgements => false,
        // Opens Settings; picking a theme is a config.yaml write.
        CommandKind::ChangeTheme => false,
        // Edits a local file in the user's editor.
        CommandKind::OpenEditor { .. } => false,
        // Show what is already read.
        CommandKind::OpenIssue { .. } => false,
        CommandKind::OpenChangelogEntry { .. } => false,
        // Reads the document; its edits are the Documentation's own saves.
        CommandKind::OpenDoc { .. } => false,
        // Only this client lets go.
        CommandKind::Detach => false,
        // Another window on a project already open.
        CommandKind::NewWindow => false,
        // Opens a menu; a pick connects over SSH, not to this daemon.
        CommandKind::SwitchMachine => false,
        // Reads the simulators' store; Stop marks it there, not the daemon.
        CommandKind::ListSimulators => false,
        // Prints what the window already shows, on this computer.
        CommandKind::Print => false,
        // The window's own panes: a new pane's session is spawned by this
        // client (or on a remote tab's machine by its relay), never by the
        // daemon.
        CommandKind::Pane(_) => false,
        // A dialog whose searches and connection go over SSH, not to this
        // daemon.
        CommandKind::ConnectRemote => false,
        // Only lists the projects and the recent remote sessions.
        CommandKind::ShowLaunchScreen => false,
        // A terminal window over SSH to the far machine, not this daemon.
        CommandKind::OpenTerminalView => false,
        // A local session of its own, not the daemon's.
        CommandKind::OpenShell { .. } => false,
        // May launch the workspace's agent.
        CommandKind::FocusWorkspace { .. } => true,
        CommandKind::LoadReview { .. } => true,
        CommandKind::ToggleZen => true,
        // Starts the target project's orchestrator.
        CommandKind::SwitchProject { .. } => true,
        CommandKind::AddProject => true,
        CommandKind::DetachOtherClients => true,
        CommandKind::QuitProject => true,
        CommandKind::CloseOtherProjects => true,
        CommandKind::QuitShelbi => true,
        CommandKind::MoveIssue { .. } => true,
        CommandKind::StartIssue { .. } => true,
        CommandKind::AssignIssue { .. } => true,
        CommandKind::ApproveReview { .. } => true,
        CommandKind::RejectReview { .. } => true,
        CommandKind::EditIssue { .. } => true,
        CommandKind::AddIssue { .. } => true,
        CommandKind::PrioritizeIssue { .. } => true,
        CommandKind::SetIssueWorkflow { .. } => true,
        CommandKind::DeleteIssue { .. } => true,
        CommandKind::MoveIssueHome { .. } => true,
    }
}

/// Run a `Mutation::AddProject` the add-project wizard produced: its answers
/// through the one creation engine, reporting each stage and warning to
/// `out`. `attempt` says whether this finishes an earlier failed run of the
/// same request. Returns the new project's id. Blocking.
pub fn run_add_project(
    mutation: &Mutation,
    attempt: shelbi_orchestrator::project_create::Attempt,
    out: &mut dyn shelbi_orchestrator::project_create::ScaffoldReporter,
) -> Result<String, shelbi_orchestrator::project_create::AddProjectError> {
    use shelbi_orchestrator::project_create::{create_project, AddProjectError};
    match mutation {
        Mutation::AddProject { plan } => create_project(plan, attempt, out),
        other => Err(AddProjectError::Failed(format!("not an add-project mutation: {other:?}"))),
    }
}

/// Show a view in the main area. Every [`View`] variant has its own arm; each
/// routes through the window's `ClientState`, and the main area draws it
/// natively (the board, the feed, the machines, the chat, a workspace).
pub fn dispatch_view(view: &View, host: &mut impl CommandHost) {
    match view {
        View::Issues => host.show_view(view),
        View::Changelog => host.show_view(view),
        View::Docs => host.show_view(view),
        View::Activity => host.show_view(view),
        View::Machines => host.show_view(view),
        View::Jobs => host.show_view(view),
        View::Reminders => host.show_view(view),
        View::Session(_) => host.show_view(view),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records what dispatch asked of the host: the call as `<call>:<arg>`,
    /// or `issue:<kind>` for an issue mutation.
    #[derive(Default)]
    struct Recorder(Vec<String>);

    impl CommandHost for Recorder {
        fn issue_command(&mut self, kind: &CommandKind) {
            self.0.push(format!("issue:{kind:?}"));
        }
        fn show_view(&mut self, view: &View) {
            self.0.push(format!("show:{}", view.as_view_id()));
        }
        fn switch_project(&mut self, project: &str) {
            self.0.push(format!("switch:{project}"));
        }
        fn open_project_switcher(&mut self) {
            self.0.push("switcher".into());
        }
        fn new_window(&mut self) {
            self.0.push("new-window".into());
        }
        fn switch_machine(&mut self) {
            self.0.push("switch-machine".into());
        }
        fn list_simulators(&mut self) {
            self.0.push("list-simulators".into());
        }
        fn print(&mut self) {
            self.0.push("print".into());
        }
        fn pane(&mut self, command: PaneCommand) {
            self.0.push(command.id());
        }
        fn detach(&mut self) {
            self.0.push("detach".into());
        }
        fn detach_other_clients(&mut self) {
            self.0.push("detach-others".into());
        }
        fn quit_project(&mut self) {
            self.0.push("quit-project".into());
        }
        fn close_other_projects(&mut self) {
            self.0.push("close-other-projects".into());
        }
        fn quit_shelbi(&mut self) {
            self.0.push("quit-shelbi".into());
        }
        fn toggle_zen(&mut self) {
            self.0.push("toggle-zen".into());
        }
        fn open_error_log(&mut self) {
            self.0.push("error-log".into());
        }
        fn open_settings(&mut self) {
            self.0.push("settings".into());
        }
        fn change_theme(&mut self) {
            self.0.push("change-theme".into());
        }
        fn send_feedback(&mut self) {
            self.0.push("send-feedback".into());
        }
        fn new_issue(&mut self) {
            self.0.push("new-issue".into());
        }
        fn connect_tracker(&mut self) {
            self.0.push("connect-tracker".into());
        }
        fn switch_orchestrator(&mut self) {
            self.0.push("switch-orchestrator".into());
        }
        fn switch_session(&mut self, workspace: &str) {
            self.0.push(format!("switch-session:{workspace}"));
        }
        fn open_about(&mut self) {
            self.0.push("about".into());
        }
        fn open_acknowledgements(&mut self) {
            self.0.push("acknowledgements".into());
        }
        fn open_add_project(&mut self) {
            self.0.push("add-project".into());
        }
        fn connect_remote(&mut self) {
            self.0.push("connect-remote".into());
        }
        fn show_launch_screen(&mut self) {
            self.0.push("launch-screen".into());
        }
        fn open_terminal_view(&mut self) {
            self.0.push("open-terminal-view".into());
        }
        fn open_shell(&mut self, place: &ShellPlace) {
            self.0.push(format!("open-shell:{place:?}"));
        }
        fn load_review(&mut self, task_id: &str) {
            self.0.push(format!("load-review:{task_id}"));
        }
        fn approve_review(&mut self, id: &str) {
            self.0.push(format!("approve:{id}"));
        }
        fn ask_reject_reason(&mut self, id: &str) {
            self.0.push(format!("reject-reason:{id}"));
        }
        fn reject_review(&mut self, id: &str, reason: &str) {
            self.0.push(format!("reject:{id}:{reason}"));
        }
        fn open_editor(&mut self, target: &EditTarget) {
            let id = match target {
                EditTarget::Project => "edit:project".to_string(),
                EditTarget::Agent(agent) => format!("edit:agent:{agent}"),
                EditTarget::ZenMode => "edit:zenmode".to_string(),
                EditTarget::Workflows => "edit:workflows".to_string(),
                EditTarget::ChangelogTemplate => "edit:changelog-template".to_string(),
            };
            self.0.push(format!("editor:{id}"));
        }
        fn open_issue(&mut self, id: &str) {
            self.0.push(format!("open-issue:{id}"));
        }
        fn open_changelog_entry(&mut self, id: &str) {
            self.0.push(format!("open-changelog-entry:{id}"));
        }
        fn open_doc(&mut self, path: &str) {
            self.0.push(format!("open-docs-doc:{path}"));
        }
    }

    fn id_for(kind: CommandKind) -> String {
        let mut host = Recorder::default();
        dispatch_command(&kind, &mut host);
        assert_eq!(host.0.len(), 1, "{kind:?} must reach the host exactly once");
        host.0.remove(0)
    }

    /// One sample of every variant. Kept exhaustive by hand; the compiler
    /// keeps `dispatch_command` exhaustive.
    fn every_command() -> Vec<(CommandKind, &'static str)> {
        let s = |v: &str| v.to_string();
        vec![
            (CommandKind::ShowView(View::Issues), "show:tasks"),
            (CommandKind::ShowView(View::Changelog), "show:changelog"),
            (CommandKind::ShowView(View::Docs), "show:docs"),
            (CommandKind::ShowView(View::Activity), "show:activity"),
            (CommandKind::ShowView(View::Machines), "show:machines"),
            (CommandKind::ShowView(View::Jobs), "show:jobs"),
            (CommandKind::ShowView(View::Reminders), "show:reminders"),
            (CommandKind::ShowView(View::Session(s("orch"))), "show:orch"),
            (
                CommandKind::FocusWorkspace {
                    workspace: s("alpha"),
                },
                "show:alpha",
            ),
            (CommandKind::LoadReview { task_id: s("t1") }, "load-review:t1"),
            (CommandKind::ToggleZen, "toggle-zen"),
            (CommandKind::OpenErrorLog, "error-log"),
            (CommandKind::OpenSettings, "settings"),
            (CommandKind::SendFeedback, "send-feedback"),
            (CommandKind::NewIssue, "new-issue"),
            (CommandKind::ConnectTracker, "connect-tracker"),
            (CommandKind::SwitchOrchestrator, "switch-orchestrator"),
            (CommandKind::SwitchSession { workspace: s("alpha") }, "switch-session:alpha"),
            (CommandKind::OpenAbout, "about"),
            (CommandKind::OpenAcknowledgements, "acknowledgements"),
            (CommandKind::ChangeTheme, "change-theme"),
            (
                CommandKind::SwitchProject {
                    project: String::new(),
                },
                "switcher",
            ),
            (CommandKind::SwitchProject { project: s("web") }, "switch:web"),
            (CommandKind::AddProject, "add-project"),
            (CommandKind::ConnectRemote, "connect-remote"),
            (CommandKind::ShowLaunchScreen, "launch-screen"),
            (CommandKind::OpenTerminalView, "open-terminal-view"),
            (CommandKind::OpenShell { place: ShellPlace::Home }, "open-shell:Home"),
            (CommandKind::OpenShell { place: ShellPlace::Project }, "open-shell:Project"),
            (
                CommandKind::OpenShell {
                    place: ShellPlace::Workspace(s("alpha")),
                },
                "open-shell:Workspace(\"alpha\")",
            ),
            (CommandKind::NewWindow, "new-window"),
            (CommandKind::SwitchMachine, "switch-machine"),
            (CommandKind::ListSimulators, "list-simulators"),
            (CommandKind::Print, "print"),
            (CommandKind::Pane(PaneCommand::SplitRight), "pane:split-right"),
            (CommandKind::Pane(PaneCommand::Close), "pane:close"),
            (
                CommandKind::Pane(PaneCommand::Swap(shelbi_app::panes::Direction::Up)),
                "pane:swap-up",
            ),
            (CommandKind::Detach, "detach"),
            (CommandKind::DetachOtherClients, "detach-others"),
            (CommandKind::QuitProject, "quit-project"),
            (CommandKind::CloseOtherProjects, "close-other-projects"),
            (CommandKind::QuitShelbi, "quit-shelbi"),
            (
                CommandKind::OpenEditor {
                    target: EditTarget::Project,
                },
                "editor:edit:project",
            ),
            (
                CommandKind::OpenEditor {
                    target: EditTarget::Agent(s("dev")),
                },
                "editor:edit:agent:dev",
            ),
            (
                CommandKind::OpenEditor {
                    target: EditTarget::ZenMode,
                },
                "editor:edit:zenmode",
            ),
            (
                CommandKind::OpenEditor {
                    target: EditTarget::Workflows,
                },
                "editor:edit:workflows",
            ),
            (
                CommandKind::OpenEditor {
                    target: EditTarget::ChangelogTemplate,
                },
                "editor:edit:changelog-template",
            ),
            (CommandKind::OpenIssue { id: s("1931") }, "open-issue:1931"),
            (CommandKind::OpenChangelogEntry { id: s("e1") }, "open-changelog-entry:e1"),
            (CommandKind::OpenDoc { path: s("Plans/a.md") }, "open-docs-doc:Plans/a.md"),
            (
                CommandKind::MoveIssue {
                    id: s("t1"),
                    to_status: s("done"),
                },
                "issue:move:t1:done",
            ),
            (CommandKind::StartIssue { id: s("t1") }, "issue:start:t1"),
            (
                CommandKind::AssignIssue {
                    id: s("t1"),
                    workspace: s("alpha"),
                },
                "issue:assign:t1:alpha",
            ),
            (CommandKind::ApproveReview { id: s("t1") }, "approve:t1"),
            (
                CommandKind::RejectReview {
                    id: s("t1"),
                    reason: String::new(),
                },
                "reject-reason:t1",
            ),
            (
                CommandKind::RejectReview {
                    id: s("t1"),
                    reason: s("nope"),
                },
                "reject:t1:nope",
            ),
            (CommandKind::EditIssue { id: s("t1") }, "issue:edit:t1"),
            (
                CommandKind::AddIssue {
                    title: s("New"),
                    body: None,
                    workflow: None,
                    status: None,
                    top: false,
                    rule_ask: Default::default(),
                },
                "issue:add",
            ),
            (
                CommandKind::PrioritizeIssue {
                    id: s("t1"),
                    position: 0,
                },
                "issue:prioritize:t1",
            ),
            (
                CommandKind::SetIssueWorkflow {
                    id: s("t1"),
                    workflow: s("subtask"),
                },
                "issue:workflow:t1",
            ),
            (CommandKind::DeleteIssue { id: s("t1") }, "issue:delete:t1"),
            (
                CommandKind::MoveIssueHome {
                    id: s("t1"),
                    to: shelbi_app::issue_home::IssueHomeTarget::Tracker,
                },
                "issue:move-home:t1",
            ),
        ]
    }

    #[test]
    fn only_views_and_local_actions_run_while_a_relaunch_is_pending() {
        let allowed: Vec<&str> = every_command()
            .into_iter()
            .filter(|(kind, _)| !sends_to_daemon(kind))
            .map(|(_, id)| id)
            .collect();
        assert_eq!(
            allowed,
            [
                "show:tasks",
                "show:changelog",
                "show:docs",
                "show:activity",
                "show:machines",
                "show:jobs",
                "show:reminders",
                "show:orch",
                "error-log",
                "settings",
                "send-feedback",
                "new-issue",
                "connect-tracker",
                "switch-orchestrator",
                "switch-session:alpha",
                "about",
                "acknowledgements",
                "change-theme",
                "connect-remote",
                "launch-screen",
                "open-terminal-view",
                "open-shell:Home",
                "open-shell:Project",
                "open-shell:Workspace(\"alpha\")",
                "new-window",
                "switch-machine",
                "list-simulators",
                "print",
                "pane:split-right",
                "pane:close",
                "pane:swap-up",
                "detach",
                "editor:edit:project",
                "editor:edit:agent:dev",
                "editor:edit:zenmode",
                "editor:edit:workflows",
                "editor:edit:changelog-template",
                "open-issue:1931",
                "open-changelog-entry:e1",
                "open-docs-doc:Plans/a.md",
            ]
        );
    }

    #[test]
    fn every_command_reaches_the_host_once() {
        for (kind, expected) in every_command() {
            let reached = id_for(kind.clone());
            if is_board_command(&kind) {
                assert_eq!(reached, format!("issue:{kind:?}"), "{expected} runs on the board");
            } else {
                assert_eq!(reached, expected);
            }
        }
    }

    fn is_board_command(kind: &CommandKind) -> bool {
        matches!(
            kind,
            CommandKind::MoveIssue { .. }
                | CommandKind::StartIssue { .. }
                | CommandKind::AssignIssue { .. }
                | CommandKind::EditIssue { .. }
                | CommandKind::AddIssue { .. }
                | CommandKind::PrioritizeIssue { .. }
                | CommandKind::SetIssueWorkflow { .. }
                | CommandKind::DeleteIssue { .. }
                | CommandKind::MoveIssueHome { .. }
        )
    }

    #[test]
    fn registry_ids_match_the_shared_id_scheme() {
        // Where the registry has an id for a command, the recorded call names
        // that same id.
        for (kind, expected) in every_command() {
            let expected = expected.strip_prefix("editor:").unwrap_or(expected);
            if let Some(parsed) = CommandKind::from_id(expected) {
                assert_eq!(parsed, kind, "{expected} round-trips through the registry");
            }
        }
    }

    #[test]
    fn every_view_routes_to_the_main_area() {
        for view in [
            View::Issues,
            View::Changelog,
            View::Docs,
            View::Activity,
            View::Machines,
            View::Jobs,
            View::Reminders,
            View::Session("orch".into()),
            View::Session("alpha".into()),
        ] {
            let mut host = Recorder::default();
            dispatch_view(&view, &mut host);
            assert_eq!(host.0, vec![format!("show:{}", view.as_view_id())]);
        }
    }
}
