//! A native window for a project on another machine (remote-window P6,
//! the default since P10).
//!
//! Connect to Remote Session and a recent remote session open the full main
//! window for a host that shares what a window needs: sidebar, Orchestrator,
//! Issues, the task pane, Workspaces, Activity, Machines and Settings, read
//! through a [`RemoteSource`] and attached through a
//! [`RemoteSessionConnector`], both over the host's one shared relay link
//! ([`HostLink::shared`]). The two machines may run different versions, and
//! either may be the older one: they agree on features
//! ([`crate::launch::window`]), and the window explains in place what it opened
//! without ([`HostLink::agree`], [`crate::window_features`]). A host that lacks
//! something a window can't do without, or is too old to list its features,
//! opens the far machine's TUI in a terminal over `ssh -t`, with a line naming
//! both versions and the machine to update.
//!
//! This module is the toolkit-free half a client builds that window from:
//!
//! - [`choose`]: native or terminal, and the terminal view's one-line notice
//!   when it can't be native ([`RemoteListing::window_decision`]).
//! - [`reconnect_check`]: what every reconnect of a native window checks
//!   first. The far side may have been upgraded while the window was away, so
//!   the decision is made again, and the link holds to the new agreement; a
//!   host that no longer shares what a window needs refuses the
//!   reconnect ([`RemoteError::NoLongerNative`]) and the window closes its
//!   panes and offers Reopen (which decides again) rather than send commands
//!   to a daemon that may reject them.
//! - [`remote_handle`]: the window's [`ProjectHandle`] for a project on the
//!   host (its source, link and session connector).
//! - [`window_title`]: `jlong@devbox · Shelbi`.
//! - What a remote window can't do yet, each with the sentence a client shows
//!   instead of doing it: [`command_unavailable`] (the command registry
//!   carries it, [`crate::command::CommandModel::remote_host`], so menus draw
//!   the item disabled and the palette lists the reason). The project-state
//!   writes (the board's workspace filter and column overrides, Zen Mode, the
//!   error log and its read marks, a pane's reopen marker) go to the far
//!   daemon like issue mutations ([`crate::state_write`]).
//! - Open in Terminal View ([`crate::CommandKind::OpenTerminalView`]) keeps
//!   the terminal window reachable from a native one.
//!
//! What a remote window does on the far side instead of here (P8): Settings
//! saves its config through the far daemon (`SaveConfig`,
//! [`crate::settings::store`]); workspace and machine changes and machine
//! checks run from the far hub ([`crate::far`]); Edit opens the far file in
//! the far `$EDITOR`, in a terminal session there ([`crate::far::FarFile`]);
//! and what is dropped on a far terminal is copied to the machine its session
//! runs on and the paths there pasted ([`crate::drops`]).
//!
//! The far daemon is never started implicitly: the window's link only
//! reconnects after [`RemoteConnector::connect`] says the daemon runs, and a
//! stopped one is offered to the user to start ([`RemoteConnector::start_daemon`]).
//!
//! A workspace the far project runs on its own other machine (a second hop)
//! streams through the far side: the far relay's `session` service reaches it
//! over the far hub's own relay to that machine
//! ([`crate::session::remote::attach_through`]), so this machine needs no
//! route there.

use std::sync::Arc;

use crate::command::CommandKind;
use crate::launch::link::HostLink;
use crate::launch::remote::{RemoteConnector, RemoteError, RemoteSession};
use crate::launch::ssh::this_machine;
use crate::launch::window::{Update, WindowAgreement};
use crate::launch::{RemoteListing, WindowDecision};
use crate::session::remote::RemoteSessionConnector;
use crate::source::remote::{RelayLink, RemoteSource};
use crate::source::{ProjectHandle, ProjectLink};

/// Which window a remote session opens in.
#[derive(Debug, Clone, PartialEq)]
pub enum RemoteOpen {
    /// The full main window, for a host that shares what it needs. The
    /// listing it was decided on lists the host's projects (the window's
    /// project switcher) and their display names.
    Native(Box<RemoteListing>),
    /// The far TUI in a terminal (today's window), with the line saying why
    /// when the native one was wanted but the host can't have it.
    Terminal { notice: Option<String> },
}

/// Decide where `host`'s project opens: `listing` is read, and a host that
/// has what a window needs (and needs nothing this build lacks) opens
/// natively; any other opens the terminal view with the notice naming both
/// versions and the machine to update. A
/// listing that can't be read opens the terminal view, which says what's
/// wrong on its own. Blocking (`listing` runs `ssh`).
pub fn choose(host: &str, listing: impl FnOnce() -> Result<RemoteListing, RemoteError>) -> RemoteOpen {
    match listing() {
        Ok(listing) => {
            let decision = listing.window_decision(host);
            if decision.is_native() {
                RemoteOpen::Native(Box::new(listing))
            } else {
                RemoteOpen::Terminal {
                    notice: decision.notice(host),
                }
            }
        }
        Err(error) => {
            tracing::info!(host, %error, "no listing: the remote session opens in its terminal view");
            RemoteOpen::Terminal { notice: None }
        }
    }
}

/// What a native window checks before its link to `session`'s host comes
/// back up (a pane's reconnect, the window's own watch, Start Shelbi): the
/// host answers, still has the project and its daemon runs
/// ([`RemoteConnector::connect`], which never starts it), and then the
/// decision again, from a fresh listing, since the far Shelbi may have been
/// upgraded meanwhile: `link` holds to what the two agree on now. A host that
/// no longer opens natively refuses with [`RemoteError::NoLongerNative`]
/// carrying the line to show. Blocking (`ssh`).
pub fn reconnect_check(
    remote: &dyn RemoteConnector,
    session: &RemoteSession,
    link: &HostLink,
) -> Result<(), RemoteError> {
    remote.connect(session)?;
    let listing = remote.listing(&session.host)?;
    match listing.window_decision(&session.host) {
        WindowDecision::Native(agreement) => {
            link.agree(*agreement);
            Ok(())
        }
        WindowDecision::Fallback { local, remote, why } => Err(RemoteError::NoLongerNative {
            message: changed_notice(bare_host(&session.host), &local, &remote, why.update()),
            host: session.host.clone(),
        }),
    }
}

/// The line the terminal view shows when `host`'s listing said it could have
/// the full window but its link wouldn't open: what went wrong, where the
/// project opened instead, and what to do about it.
pub fn link_failed_notice(host: &str, error: &RemoteError) -> String {
    if let RemoteError::AuthFailed { reason, asked, .. } = error {
        let or = if *asked {
            "open it again and sign in"
        } else {
            "load your key with `ssh-add`"
        };
        return format!(
            "Shelbi couldn't sign in to {host} for the full window, so it opens in its terminal view. \
             To get the full window, set up SSH key login to {host} (`ssh-copy-id {host}`) or {or}. \
             ssh said: {reason}"
        );
    }
    let said = error.to_string();
    let said = said.trim_end().trim_end_matches('.');
    let next = match error {
        // It already says what to do.
        RemoteError::HostKey { .. } => String::new(),
        RemoteError::NeedsApproval { .. } => " Then open it again.".to_string(),
        RemoteError::Unreachable { .. } => format!(" Open it again once {host} answers."),
        RemoteError::DaemonStopped { .. } => " Start Shelbi there, then open it again.".to_string(),
        _ => " Open it again to retry.".to_string(),
    };
    format!("Shelbi couldn't open the full window for {host}: {said}. It opens in its terminal view.{next}")
}

/// The line a native window shows beside [`crate::launch::remote::SIGN_IN_LABEL`]
/// after a refused sign-in on reconnect.
pub fn sign_in_notice(error: &RemoteError) -> String {
    let said = error.to_string();
    match error {
        RemoteError::AuthFailed { host, .. } => format!(
            "{said} Sign in again, or set up SSH key login to {host} (`ssh-copy-id {host}`)."
        ),
        _ => said,
    }
}

/// The line a native window shows once its host no longer shares what a
/// window needs: the far version when it moved, which machine to update, and
/// what Reopen does.
pub fn changed_notice(host: &str, local: &str, remote: &str, update: Update) -> String {
    let here = this_machine();
    let side = match update {
        Update::Here => here,
        Update::There => host,
    };
    let changed = if local == remote {
        format!("Shelbi on {host} changed since this window opened.")
    } else {
        format!("Shelbi on {host} is now {remote} and {here} has {local}.")
    };
    format!("{changed} Update Shelbi on {side} to keep the full window, or reopen to continue in its terminal view.")
}

/// `host` without a `user@` the user typed.
pub fn bare_host(host: &str) -> &str {
    host.rsplit_once('@').map_or(host, |(_, h)| h)
}

/// A native remote window's title: who and where, and the project
/// (`jlong@devbox · Shelbi`).
pub fn window_title(user: &str, host: &str, project_label: &str) -> String {
    format!("{user}@{} · {project_label}", bare_host(host))
}

/// The handle a native window holds for `name` on `session`'s host: a
/// [`RemoteSource`] and a [`ProjectLink::remote`] over `link` (the host's
/// shared relay link), whose panes attach through the returned
/// [`RemoteSessionConnector`] (its [`RemoteSessionConnector::refusal`] says
/// when the far daemon was found stopped). A reconnect checks the host with
/// `remote` first, so it never starts the far daemon.
pub fn remote_handle(
    session: &RemoteSession,
    name: &str,
    link: Arc<HostLink>,
    remote: Arc<dyn RemoteConnector>,
) -> (ProjectHandle, Arc<RemoteSessionConnector>) {
    let project = RemoteSession {
        project: name.to_string(),
        ..session.clone()
    };
    let relay: Arc<dyn RelayLink> = link.clone();
    let sessions = Arc::new(RemoteSessionConnector::new(link, project, remote));
    let source = Arc::new(RemoteSource::new(name, relay.clone()));
    let handle = ProjectHandle::new(source, ProjectLink::remote(name, relay, sessions.clone()));
    (handle, sessions)
}

/// Why `kind` can't run in a window on a project on `host`, or `None` when it
/// can. `agreed` is what the two machines have in common (`None`: not known
/// yet, which refuses nothing): a command whose feature one of them lacks says
/// which to update. These are the actions that still write this machine's files or
/// command this machine's daemon, and the ones a remote window never sends
/// (Quit Shelbi, denylisted by the relay). Issue mutations, project-state
/// writes (Zen Mode among them), reviews, Quit Project and Edit (an editor
/// session on the far machine) go to the far side.
pub fn command_unavailable(kind: &CommandKind, host: &str, agreed: Option<&WindowAgreement>) -> Option<String> {
    if let (Some(agreed), Some(feature)) = (agreed, crate::window_features::of_command(kind)) {
        if let Err(why) = agreed.check(feature) {
            return Some(why);
        }
    }
    let host = bare_host(host);
    let reason = match kind {
        CommandKind::AddProject => format!("Add a project on {host} from Shelbi there."),
        CommandKind::QuitShelbi => format!("Quit Shelbi on {host} from Shelbi there."),
        CommandKind::DetachOtherClients => {
            format!("Detaching {host}'s other clients isn't available in a remote window.")
        }
        CommandKind::OpenEditor { .. }
        | CommandKind::ShowView(_)
        | CommandKind::ToggleZen
        | CommandKind::FocusWorkspace { .. }
        | CommandKind::LoadReview { .. }
        | CommandKind::OpenErrorLog
        | CommandKind::OpenSettings
        | CommandKind::SendFeedback
        | CommandKind::OpenAbout
        | CommandKind::OpenAcknowledgements
        // The theme is this machine's client setting.
        | CommandKind::ChangeTheme
        | CommandKind::SwitchProject { .. }
        | CommandKind::ConnectRemote
        | CommandKind::ShowLaunchScreen
        // A window on a New tab: nothing of the remote project's.
        | CommandKind::NewWindow
        // The switcher is how a window on a remote gets home.
        | CommandKind::SwitchMachine
        | CommandKind::OpenTerminalView
        // A login shell on the window's machine, through the relay's pane
        // service.
        | CommandKind::OpenShell { .. }
        // A remote tab's panes run on its machine, through the relay's
        // pane service.
        | CommandKind::Pane(_)
        // Its machine's simulators, through the relay's simulator service.
        | CommandKind::ListSimulators
        // The far document this window shows, on this computer's printers.
        | CommandKind::Print
        | CommandKind::Detach
        | CommandKind::QuitProject
        | CommandKind::CloseOtherProjects
        | CommandKind::OpenIssue { .. }
        | CommandKind::OpenChangelogEntry { .. }
        | CommandKind::OpenDoc { .. }
        | CommandKind::MoveIssue { .. }
        | CommandKind::StartIssue { .. }
        | CommandKind::AssignIssue { .. }
        | CommandKind::ApproveReview { .. }
        | CommandKind::RejectReview { .. }
        | CommandKind::EditIssue { .. }
        | CommandKind::AddIssue { .. }
        | CommandKind::NewIssue
        | CommandKind::ConnectTracker
        // The agents read through the window's source and the switch is a
        // far state write.
        | CommandKind::SwitchOrchestrator
        | CommandKind::SwitchSession { .. }
        | CommandKind::PrioritizeIssue { .. }
        | CommandKind::SetIssueWorkflow { .. }
        | CommandKind::DeleteIssue { .. }
        | CommandKind::MoveIssueHome { .. } => return None,
    };
    Some(reason)
}

/// Why a panel's open-in-app or reveal-folder does nothing in a remote
/// window: the worktree is on `host`, not this machine.
pub fn local_open_unavailable(host: &str) -> String {
    format!(
        "That folder is on {}: opening it from a remote window isn't available yet.",
        bare_host(host)
    )
}

#[cfg(test)]
mod link_notice_tests {
    use super::*;

    fn denied(asked: bool) -> RemoteError {
        RemoteError::AuthFailed {
            host: "alex@studio".into(),
            reason: "alex@studio: Permission denied (publickey,password,keyboard-interactive).".into(),
            asked,
        }
    }

    #[test]
    fn a_refused_sign_in_says_what_to_do_in_plain_words() {
        assert_eq!(
            link_failed_notice("alex@studio", &denied(false)),
            "Shelbi couldn't sign in to alex@studio for the full window, so it opens in its terminal view. \
             To get the full window, set up SSH key login to alex@studio (`ssh-copy-id alex@studio`) or load \
             your key with `ssh-add`. ssh said: alex@studio: Permission denied (publickey,password,keyboard-interactive)."
        );
        // Asked and refused (a wrong password, a Cancel): asking again can work.
        let asked = link_failed_notice("alex@studio", &denied(true));
        assert!(asked.contains("`ssh-copy-id alex@studio`"), "{asked}");
        assert!(asked.contains("open it again and sign in"), "{asked}");
        assert!(!asked.contains("ssh-add"), "{asked}");
    }

    #[test]
    fn every_other_failure_also_says_what_next() {
        let down = RemoteError::Unreachable {
            host: "devbox".into(),
            reason: "Connection refused".into(),
        };
        assert_eq!(
            link_failed_notice("devbox", &down),
            "Shelbi couldn't open the full window for devbox: Couldn't connect to devbox: Connection refused. \
             It opens in its terminal view. Open it again once devbox answers."
        );
        let stopped = link_failed_notice("devbox", &RemoteError::DaemonStopped { host: "devbox".into() });
        assert!(stopped.contains("Shelbi isn't running on devbox. "), "{stopped}");
        assert!(stopped.ends_with("Start Shelbi there, then open it again."), "{stopped}");
        let key = link_failed_notice("devbox", &RemoteError::HostKey { host: "devbox".into() });
        assert!(key.contains("Run `ssh devbox` in a terminal"), "{key}");
        assert!(key.ends_with("It opens in its terminal view."), "{key}");
        let other = link_failed_notice("devbox", &RemoteError::Failed("Something broke.".into()));
        assert!(other.contains("Something broke. It opens"), "{other}");
        assert!(other.ends_with("Open it again to retry."), "{other}");
    }

    #[test]
    fn the_sign_in_bar_names_both_ways_on() {
        assert_eq!(
            sign_in_notice(&denied(true)),
            "Couldn't sign in to alex@studio: alex@studio: Permission denied \
             (publickey,password,keyboard-interactive). Sign in again, or set up SSH key login to alex@studio \
             (`ssh-copy-id alex@studio`)."
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::{window, FakeRemote, RemoteConnector};

    #[test]
    fn a_host_that_shares_the_features_opens_natively_and_an_older_one_in_the_terminal_with_a_notice() {
        let fake = FakeRemote::new().with_host("devbox", "jlong", &[("shelbi", "~/shelbi")]);
        match choose("devbox", || fake.listing("devbox")) {
            RemoteOpen::Native(listing) => {
                assert_eq!(listing.user, "jlong");
                assert_eq!(listing.projects[0].name, "shelbi");
            }
            other => panic!("expected native, got {other:?}"),
        }

        // Another version with the same features is no different.
        let other = FakeRemote::new()
            .with_host("devbox", "jlong", &[("shelbi", "~/shelbi")])
            .with_far_version("devbox", "0.0.1", Some(window::current()));
        assert!(matches!(choose("devbox", || other.listing("devbox")), RemoteOpen::Native(_)));

        let older = FakeRemote::new()
            .with_host("devbox", "jlong", &[("shelbi", "~/shelbi")])
            .with_far_version("devbox", "0.0.1", None);
        let RemoteOpen::Terminal { notice: Some(notice) } = choose("devbox", || older.listing("devbox")) else {
            panic!("one from before the features opens the terminal view with a notice");
        };
        assert!(notice.starts_with("Shelbi on devbox is 0.0.1 and "), "{notice}");
        assert!(notice.contains(env!("CARGO_PKG_VERSION")), "{notice}");
        assert!(
            notice.ends_with("so it opens in its terminal view. Update Shelbi on devbox to get the full window."),
            "{notice}"
        );

        let unreachable = FakeRemote::new();
        assert_eq!(
            choose("nowhere", || unreachable.listing("nowhere")),
            RemoteOpen::Terminal { notice: None }
        );
    }

    #[test]
    fn the_title_names_who_where_and_the_project() {
        assert_eq!(window_title("jlong", "devbox", "Shelbi"), "jlong@devbox · Shelbi");
        assert_eq!(window_title("jlong", "root@devbox", "web"), "jlong@devbox · web");
    }

    #[test]
    fn far_writes_and_local_only_actions_are_unavailable_with_a_reason() {
        let unavailable = [
            CommandKind::AddProject,
            CommandKind::QuitShelbi,
            CommandKind::DetachOtherClients,
        ];
        for kind in unavailable {
            let reason = command_unavailable(&kind, "jlong@devbox", None).unwrap_or_else(|| panic!("{kind:?}"));
            assert!(reason.ends_with('.'), "{reason}");
            assert!(!reason.contains("not implemented"), "{reason}");
        }
        for kind in [
            CommandKind::MoveIssue {
                id: "1".into(),
                to_status: "todo".into(),
            },
            CommandKind::QuitProject,
            // Each other far project quits over its own control stream.
            CommandKind::CloseOtherProjects,
            // A far state write, through the far daemon (P7).
            CommandKind::ToggleZen,
            CommandKind::ShowView(crate::nav::View::Issues),
            CommandKind::OpenSettings,
            // An editor session on the far machine.
            CommandKind::OpenEditor {
                target: crate::exec::EditTarget::ZenMode,
            },
            // A window on a New tab, nothing of the far project's.
            CommandKind::NewWindow,
            // The way home: a window on devbox opens the switcher.
            CommandKind::SwitchMachine,
            // Panes on devbox, spawned there by its relay.
            CommandKind::Pane(crate::panes::PaneCommand::SplitRight),
            // What the window shows, printed here.
            CommandKind::Print,
        ] {
            assert_eq!(command_unavailable(&kind, "devbox", None), None, "{kind:?}");
        }
        assert!(command_unavailable(&CommandKind::QuitShelbi, "jlong@devbox", None)
            .unwrap()
            .contains("on devbox"));
    }

    fn agreed(without: &str) -> WindowAgreement {
        let fake = FakeRemote::new().with_host("devbox", "jlong", &[]).with_far_version(
            "devbox",
            "0.0.1",
            Some(window::current().into_iter().filter(|f| f.name() != without).collect()),
        );
        fake.listing("devbox").unwrap().window_decision("devbox").agreement().expect("still opens in full")
    }

    #[test]
    fn a_command_whose_feature_is_missing_says_which_machine_to_update() {
        let split = CommandKind::Pane(crate::panes::PaneCommand::SplitRight);
        let without = agreed(window::PANES);
        assert_eq!(
            command_unavailable(&split, "devbox", Some(&without)).as_deref(),
            Some("Shelbi on devbox (0.0.1) can't do this yet. Update Shelbi on devbox to use it.")
        );
        assert_eq!(command_unavailable(&CommandKind::ToggleZen, "devbox", Some(&without)), None);
        assert_eq!(command_unavailable(&split, "devbox", Some(&agreed(window::DOCS))), None);
    }

    #[test]
    fn a_reconnect_takes_the_new_agreement_or_refuses() {
        let fake = FakeRemote::new().with_host("devbox", "jlong", &[("shelbi", "~/shelbi")]);
        let session = fake.find_sessions("devbox").unwrap().1.remove(0);
        let link = HostLink::over_ssh("devbox");
        reconnect_check(&fake, &session, &link).unwrap();
        use crate::source::remote::RelayLink;
        assert_eq!(link.allows(window::JOBS), Ok(()));

        // The host came back older, without jobs.
        let fewer = window::current().into_iter().filter(|f| f.name() != window::JOBS).collect();
        fake.set_far_version("devbox", "0.0.1", Some(fewer));
        reconnect_check(&fake, &session, &link).unwrap();
        assert!(link.allows(window::JOBS).unwrap_err().contains("devbox"));

        // And then from before the lists.
        fake.set_far_version("devbox", "0.0.1", None);
        let refused = reconnect_check(&fake, &session, &link).unwrap_err().to_string();
        assert!(refused.contains("is now 0.0.1"), "{refused}");
        assert!(
            refused.ends_with(
                "Update Shelbi on devbox to keep the full window, or reopen to continue in its terminal view."
            ),
            "{refused}"
        );
    }
}
