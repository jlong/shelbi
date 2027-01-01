//! Which feature of a remote window ([`crate::launch::window`]) each thing it
//! asks of the far machine belongs to.
//!
//! The link checks these before it asks ([`RelayLink::allows`]), so a window
//! whose machines don't both have a feature says so where it would be used, and
//! names the machine to update, instead of sending what the other side can't
//! read. None of the matches has a wildcard arm: a new query, request or write
//! has to say what it belongs to, and one an older side wouldn't know belongs
//! to a **new** feature (see [`crate::launch::window`]).
//!
//! [`RelayLink::allows`]: crate::source::remote::RelayLink::allows

use shelbi_proto::control::StateWrite;
use shelbi_proto::RelayService;

use crate::command::CommandKind;
use crate::far::Request;
use crate::launch::window::*;
use crate::source::wire::Query;

/// The feature `query` belongs to.
pub fn of_query(query: &Query) -> &'static str {
    match query {
        Query::Sidebar { .. }
        | Query::ConfigSkeleton { .. }
        | Query::ProjectExists { .. }
        | Query::ProjectSummary { .. }
        | Query::OpenBoard { .. }
        | Query::ClosedPage { .. }
        | Query::MoreClosed { .. }
        | Query::Search { .. }
        | Query::IssueState { .. }
        | Query::ActivityWindow { .. }
        | Query::SearchCorpus { .. }
        | Query::Errors { .. }
        | Query::ZenState { .. }
        | Query::WorkspaceDetails { .. }
        | Query::ReviewOpenTarget { .. }
        | Query::ReviewSlots { .. }
        | Query::Machines { .. }
        | Query::MachineReachability { .. } => READ,
        Query::Changelog { .. } => CHANGELOG,
        Query::Jobs { .. } | Query::JobOutput { .. } => JOBS,
        Query::EditTargets { .. } => EDITOR,
        Query::WorkspacesConfig { .. } | Query::TailnetPeers { .. } => WORKSPACES,
        Query::WorkflowConfig { .. }
        | Query::ProjectGit { .. }
        | Query::CodeHost { .. }
        | Query::AgentsConfig { .. }
        | Query::ProjectKeymap { .. } => SETTINGS,
    }
}

/// The feature a far daemon's `request` belongs to.
pub fn of_request(request: &Request) -> &'static str {
    match request {
        Request::AddWorkspace(_)
        | Request::UpdateWorkspace(_)
        | Request::RemoveWorkspace(_)
        | Request::AddMachine(_)
        | Request::UpdateMachine(_)
        | Request::CheckMachine(_)
        | Request::RecordMachine(_) => WORKSPACES,
        Request::OpenEditor { .. } => EDITOR,
        Request::Diff(_) => DIFF,
        Request::ConnectTracker(_)
        | Request::Linear(_)
        | Request::Github(_)
        | Request::SyncStatuses
        | Request::ImportPreview(_)
        | Request::LocalIssues
        | Request::MoveIssues(_) => TRACKER,
        Request::Docs(_) => DOCS,
        Request::BoardRules(_) => BOARD_RULES,
        Request::Changelog(_) => CHANGELOG,
        Request::Switch(_) => SWITCH,
        Request::File(_) | Request::Icon(_) => FILES,
        Request::CancelJob { .. } => JOBS,
    }
}

/// The feature a write to the far project's state belongs to.
pub fn of_write(write: &StateWrite) -> &'static str {
    match write {
        StateWrite::SetWorkspaceFilter { .. }
        | StateWrite::SetColumnOverride { .. }
        | StateWrite::ToggleZen { .. }
        | StateWrite::SetZen { .. }
        | StateWrite::AppendError { .. }
        | StateWrite::ClearErrors
        | StateWrite::MarkErrorsRead
        | StateWrite::RequestRelaunch { .. }
        | StateWrite::RestartOrchestrator => COMMAND,
        StateWrite::SwitchOrchestrator { .. } | StateWrite::SwitchSession { .. } => SWITCH,
    }
}

/// The optional feature one of the relay's services is. `None` for what every
/// window has, and for the phone's service, which agrees for itself.
pub fn of_service(service: &RelayService) -> Option<&'static str> {
    match service {
        RelayService::Pane { .. } => Some(PANES),
        RelayService::Simulator { .. } => Some(SIMULATORS),
        RelayService::Drop { .. } => Some(DROPS),
        RelayService::Query
        | RelayService::Control { .. }
        | RelayService::Changes { .. }
        | RelayService::Session { .. }
        | RelayService::Remote { .. }
        | RelayService::Unknown => None,
    }
}

/// The optional feature `kind` needs to do anything in a remote window, so a
/// menu can draw it disabled and the palette say why. A command that only
/// shows a screen isn't here: the screen says it.
pub fn of_command(kind: &CommandKind) -> Option<&'static str> {
    match kind {
        CommandKind::OpenEditor { .. } => Some(EDITOR),
        CommandKind::OpenShell { .. } | CommandKind::Pane(_) => Some(PANES),
        CommandKind::ListSimulators => Some(SIMULATORS),
        CommandKind::ConnectTracker => Some(TRACKER),
        CommandKind::SwitchOrchestrator | CommandKind::SwitchSession { .. } => Some(SWITCH),
        CommandKind::OpenDoc { .. } => Some(DOCS),
        CommandKind::OpenChangelogEntry { .. } => Some(CHANGELOG),
        CommandKind::AddProject
        | CommandKind::QuitShelbi
        | CommandKind::DetachOtherClients
        | CommandKind::ShowView(_)
        | CommandKind::ToggleZen
        | CommandKind::FocusWorkspace { .. }
        | CommandKind::LoadReview { .. }
        | CommandKind::OpenErrorLog
        | CommandKind::OpenSettings
        | CommandKind::Print // what the window already shows, on this machine
        | CommandKind::SendFeedback
        | CommandKind::OpenAbout
        | CommandKind::OpenAcknowledgements
        | CommandKind::ChangeTheme
        | CommandKind::SwitchProject { .. }
        | CommandKind::ConnectRemote
        | CommandKind::ShowLaunchScreen
        | CommandKind::NewWindow
        | CommandKind::SwitchMachine
        | CommandKind::OpenTerminalView
        | CommandKind::Detach
        | CommandKind::QuitProject
        | CommandKind::CloseOtherProjects
        | CommandKind::OpenIssue { .. }
        | CommandKind::MoveIssue { .. }
        | CommandKind::StartIssue { .. }
        | CommandKind::AssignIssue { .. }
        | CommandKind::ApproveReview { .. }
        | CommandKind::RejectReview { .. }
        | CommandKind::EditIssue { .. }
        | CommandKind::AddIssue { .. }
        | CommandKind::NewIssue
        | CommandKind::PrioritizeIssue { .. }
        | CommandKind::SetIssueWorkflow { .. }
        | CommandKind::DeleteIssue { .. }
        | CommandKind::MoveIssueHome { .. } => None,
    }
}
