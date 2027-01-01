//! Headless scenario tests: every registry command, once, for both clients.
//!
//! Each test builds a [`CommandModel`] fixture, finds the command the way a
//! palette or menu does (by its registry id, through
//! [`CommandRegistry::resolve`]), invokes it, and asserts the [`Effect`] it
//! produces and the change it makes to the model. The TUI and the desktop app
//! both consume these effects unchanged, so the behavior asserted here is
//! asserted once for both; each client's smoke test then proves its own UI
//! path (palette Enter, the desktop's menus) reaches the same effects.
//!
//! The [`Scenario`] executor applies an effect's client-local half to a
//! [`ClientState`] the way both clients do (a view change focuses the main
//! area; the error log, add-project and reject-reason flows open their
//! overlay; a switch moves the client to the other project) and records the
//! rest: the lifecycle effects a host performs and the daemon mutations. The
//! flows that collect input before reaching the daemon (load a queued review,
//! reject with a reason, add a project) are driven through the same shared
//! state machines the clients drive.
//!
//! [`every_command_kind_has_a_scenario`] keeps this file complete: it matches
//! [`CommandKind`] with no wildcard arm, so a new command fails to compile
//! until it has a scenario here.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use shelbi_app::command::{
    CommandModel, EditItem, ProjectItem, ReviewItem, SessionSwitchItem, ViewItem, WorkspaceItem,
};
use shelbi_app::command_model::edit_target_path;
use shelbi_app::launch::shell::ShellPlace;
use shelbi_app::overlay::{add_project, review_reject};
use shelbi_app::panes::{
    Arranged, Axis, Direction, Layout, Metrics, Node, PaneCommand, PaneContent, PaneModel, Rect,
    Step,
};
use shelbi_app::review::{Bumped, LoadStep, ReviewInfo, ReviewLoader, ReviewTarget};
use shelbi_app::source::{ReviewSlot, ReviewSlotOccupant};
use shelbi_app::settings::{PageSet, SettingsNav, SettingsPage};
use shelbi_app::{
    ClientState, CommandKind, CommandRegistry, EditTarget, Effect, ExecOutcome, Executor, Focus,
    Mutation, Overlay, View,
};
use shelbi_core::ConfigMode;
use shelbi_state::keymap::{Key, KeyChord, Mods};

const PROJECT: &str = "alpha";

/// A project with every kind of row the registry enumerates: the three nav
/// views, a workspace, a review, another project, every edit target, and a
/// second attached client.
fn fixture() -> CommandModel {
    let view = |id: &str, title: &str, view: View| ViewItem {
        id: id.into(),
        title: title.into(),
        view,
        decoration: None,
        in_nav: true,
    };
    CommandModel {
        project: Some(PROJECT.into()),
        zen_on: false,
        zen_shortcut: None,
        views: vec![
            view("view:orch", "Orchestrator", View::Session("orch".into())),
            view("view:tasks", "Issues", View::Issues),
            view("view:changelog", "Changelog", View::Changelog),
            view("view:activity", "Activity", View::Activity),
            view("view:machines", "Machines", View::Machines),
            view("view:jobs", "Jobs", View::Jobs),
            view("view:reminders", "Reminders", View::Reminders),
        ],
        workspaces: vec![WorkspaceItem {
            name: "alpha-1".into(),
            subtitle: Some("T-1".into()),
            decoration: None,
        }],
        reviews: vec![ReviewItem {
            task_id: "T-9".into(),
            title: "Warm the cache".into(),
            subtitle: None,
            decoration: None,
        }],
        other_projects: vec![ProjectItem {
            slug: "beta".into(),
            label: "Beta".into(),
        }],
        edit_targets: vec![
            EditItem {
                target: EditTarget::Project,
                title: "Edit Project Settings".into(),
            },
            EditItem {
                target: EditTarget::Agent("developer".into()),
                title: "Edit developer Settings".into(),
            },
            EditItem {
                target: EditTarget::ZenMode,
                title: "Edit Zen Mode".into(),
            },
            EditItem {
                target: EditTarget::Workflows,
                title: "Edit Workflows".into(),
            },
            EditItem {
                target: EditTarget::ChangelogTemplate,
                title: "Edit Changelog Template".into(),
            },
        ],
        other_clients_attached: true,
        // The desktop's model: it opens windows, so New Window is listed.
        multi_window: true,
        // A client with the launch screen and the Connect dialog.
        launch_screen: true,
        remote_connect: true,
        remote_host: None,
        remote_agreement: None,
        // Another project is open: Close All Other Projects is listed.
        open_others: vec![ProjectItem {
            slug: "beta".into(),
            label: "Beta".into(),
        }],
        // A client with shell tabs, its selected workspace on this machine.
        shell_tabs: true,
        shell_host: None,
        shell_workspace: Some("alpha-1".into()),
        switch_session: Some(SessionSwitchItem {
            workspace: "alpha-1".into(),
            agent: "developer".into(),
        }),
        // A split tab with a session pane focused: every pane command.
        panes: Some(PaneModel {
            can_split: true,
            count: 2,
            focused_is_session: true,
            zoomed: false,
        }),
        // The desktop's machine switcher shows (a remote is held).
        switch_machine: true,
        // The focused pane shows a document: Print Document… is listed.
        print: Some(shelbi_app::print::PrintTarget {
            kind: shelbi_app::print::PrintKind::Document,
            name: "Plan".into(),
        }),
        print_shortcut: Some("⌘P".into()),
    }
}

/// What a host did with an effect besides changing the [`ClientState`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum Performed {
    /// A daemon mutation was sent.
    Mutation(Mutation),
    /// A lifecycle or host action ran (detach, quit, open an editor, load a
    /// review): the effect itself.
    Host(Effect),
    /// Only the client state changed.
    Nothing,
}

/// The reference executor: one client's state plus a log of what reached the
/// host and the daemon.
struct Scenario {
    model: CommandModel,
    client: ClientState,
    /// The settings sidebar's navigation, kept across visits as both clients
    /// keep it, and whether Settings is open over the view.
    settings: SettingsNav,
    settings_open: bool,
    effects: Vec<Effect>,
    performed: Vec<Performed>,
    /// The reference pane host: the shown tab's layout, which a pane effect
    /// runs on the way both clients' hosts run it ([`Layout::arrange`], then
    /// a split or close of their own).
    panes: Layout,
}

impl Scenario {
    fn new() -> Self {
        let mut client = ClientState::new(PROJECT);
        // Both clients land on the orchestrator chat with the sidebar focused
        // once the user steps back to it; start from a known non-default spot.
        client.set_view(View::Session("orch".into()));
        client.focus_sidebar();
        Scenario {
            model: fixture(),
            client,
            settings: SettingsNav::default(),
            settings_open: false,
            effects: Vec::new(),
            performed: Vec::new(),
            panes: Layout::project(),
        }
    }

    /// Invoke the command with registry id `id` (the palette's Enter, a menu
    /// item) and return its effect.
    fn invoke(&mut self, id: &str) -> Effect {
        let command = CommandRegistry::new()
            .resolve(id, &self.model)
            .unwrap_or_else(|| panic!("the registry offers {id}"));
        // The id round-trips, so a client that only kept the id (a menu item)
        // recovers the same command.
        assert_eq!(CommandKind::from_id(id).as_ref(), Some(command.kind()), "{id}");
        let effect = command.effect(PROJECT);
        self.run(effect.clone()).expect("the scenario executor never fails");
        effect
    }

    fn last(&self) -> &Performed {
        self.performed.last().expect("something was performed")
    }
}

impl Executor for Scenario {
    fn run(&mut self, effect: Effect) -> ExecOutcome {
        self.effects.push(effect.clone());
        let performed = match &effect {
            Effect::ShowView(view) => {
                self.client.set_view(view.clone());
                self.client.focus_main();
                Performed::Nothing
            }
            Effect::FocusWorkspace { workspace, .. } => {
                self.client.set_view(View::Session(workspace.clone()));
                self.client.focus_main();
                Performed::Nothing
            }
            Effect::OpenErrorLog { .. } => {
                self.client.open_overlay(Overlay::ErrorLog);
                Performed::Nothing
            }
            // An issue's detail opens over whatever is showing, as a card
            // click's does over the board: the host draws it, the view stays.
            Effect::OpenIssue { .. } => Performed::Host(effect.clone()),
            // The Changelog takes the main area; the host brings the entry
            // into view.
            Effect::OpenChangelogEntry { .. } => {
                self.client.set_view(View::Changelog);
                self.client.focus_main();
                Performed::Host(effect.clone())
            }
            // The Documentation takes the main area; the host opens the document.
            Effect::OpenDoc { .. } => {
                self.client.set_view(View::Docs);
                self.client.focus_main();
                Performed::Host(effect.clone())
            }
            // Settings stands over the view (it isn't one): the client's view
            // is what its Back returns to, so it is left alone.
            Effect::OpenSettings => {
                self.settings.open(None);
                self.settings_open = true;
                Performed::Nothing
            }
            // About is each client's own surface (the desktop's window, the
            // TUI's overlay): the host shows it; the client's view stays.
            Effect::OpenAbout => Performed::Host(effect.clone()),
            // Acknowledgements likewise (the desktop's window, the TUI's
            // full-screen view, Done returning to what was under it).
            Effect::OpenAcknowledgements => Performed::Host(effect.clone()),
            // Change Theme… opens Settings on General, like Settings does,
            // and reaches the host, which brings its theme list or gallery
            // into view.
            Effect::ChangeTheme => {
                self.settings.open(Some(SettingsPage::General));
                self.settings_open = true;
                Performed::Host(effect.clone())
            }
            // The Connect dialog and the launch screen are each client's own
            // surface too; neither needs (or changes) the current project.
            Effect::ConnectRemote | Effect::ShowLaunchScreen => Performed::Host(effect.clone()),
            Effect::AddProject => {
                self.client.open_overlay(Overlay::AddProject);
                Performed::Nothing
            }
            // A bare switch opens the switcher (the palette's Projects column
            // in the TUI, the sidebar's switcher in the desktop app).
            Effect::SwitchProject { project } if project.is_empty() => {
                self.client.open_overlay(Overlay::Palette);
                Performed::Nothing
            }
            Effect::SwitchProject { project } => {
                self.client.switch_project(project.clone());
                Performed::Host(effect.clone())
            }
            // The palette's reject has no reason yet: ask for one.
            Effect::Mutate(Mutation::RejectReview { id, reason, .. }) if reason.trim().is_empty() => {
                self.client.open_overlay(Overlay::RejectReason {
                    task_id: id.clone(),
                });
                Performed::Nothing
            }
            Effect::Mutate(m) => Performed::Mutation(m.clone()),
            // The tab's pane host runs it (the TUI's `PaneHost`, the
            // desktop's `PaneSet`): the shared arrange, then a split or a
            // close of its own. The client's view, focus and overlays stay.
            Effect::Pane(command) => {
                let area = Rect::new(0u16, 0, 200, 60);
                let metrics = Metrics::cells();
                match self.panes.arrange(*command, Step::By(2), Some(area), &metrics) {
                    Arranged::Split(how) => {
                        self.panes
                            .split(how, PathBuf::from("/src/alpha"), area, &metrics)
                            .expect("room to split");
                    }
                    Arranged::Close => {
                        let focused = self.panes.focused().clone();
                        let _ = self.panes.close(&focused);
                    }
                    Arranged::Focused { .. } | Arranged::InPlace => {}
                }
                Performed::Host(effect.clone())
            }
            // Contact Us is the host's own dialog (the desktop's window modal;
            // the TUI's overlay): the view, focus and overlay stack stay put.
            Effect::LoadReview { .. }
            | Effect::SendFeedback
            | Effect::NewIssue { .. }
            // The tracker flow is each client's own (the desktop's dialog;
            // the TUI's Settings page).
            | Effect::ConnectTracker { .. }
            // The switch panel is each client's own, over its Orchestrator
            // view or the worker session it shows.
            | Effect::SwitchOrchestrator { .. }
            | Effect::SwitchSession { .. }
            | Effect::OpenEditor { .. }
            | Effect::Detach
            | Effect::DetachOtherClients
            | Effect::QuitProject { .. }
            | Effect::CloseOtherProjects { .. }
            | Effect::QuitShelbi
            | Effect::NewWindow { .. }
            // The machine switcher, over the tab bar's left.
            | Effect::SwitchMachine
            // The palette, on the machine's simulators.
            | Effect::ListSimulators
            // The system print dialog, over the window.
            | Effect::Print
            // The terminal window over `ssh -t`, beside this one.
            | Effect::OpenTerminalView { .. }
            // A shell tab beside this project's.
            | Effect::OpenShell { .. } => Performed::Host(effect.clone()),
        };
        self.performed.push(performed);
        Ok(())
    }
}

fn chord(c: char) -> KeyChord {
    KeyChord::new(Key::Char(c), Mods::NONE)
}

fn type_into(text: &str, mut feed: impl FnMut(KeyChord)) {
    for c in text.chars() {
        feed(chord(c));
    }
}

/// Exhaustive over [`CommandKind`], no wildcard: naming the scenario that
/// covers each variant. A new command fails to compile here until it has one.
fn scenario_for(kind: &CommandKind) -> &'static str {
    match kind {
        CommandKind::ShowView(_) => "nav_views_show_and_focus_the_main_area",
        CommandKind::FocusWorkspace { .. } => "a_workspace_opens_its_session_view",
        CommandKind::LoadReview { .. } => "a_review_resolves_then_opens_or_asks_for_a_slot",
        CommandKind::ToggleZen => "the_zen_toggle_is_a_daemon_mutation_and_relabels",
        CommandKind::OpenErrorLog => "the_error_log_opens_its_overlay",
        CommandKind::OpenSettings => "settings_opens_over_the_view_on_the_last_page",
        CommandKind::SendFeedback => "send_feedback_reaches_the_host_and_leaves_the_view",
        CommandKind::NewIssue => "new_issue_opens_the_new_task_dialog_over_the_view",
        CommandKind::ConnectTracker => "connect_tracker_reaches_the_host_with_a_project",
        CommandKind::SwitchOrchestrator => "switch_orchestrator_reaches_the_host_with_a_project",
        CommandKind::SwitchSession { .. } => "switch_session_names_the_shown_worker_session",
        CommandKind::OpenAbout => "about_reaches_the_host_with_or_without_a_project",
        CommandKind::OpenAcknowledgements => "acknowledgements_reach_the_host_with_or_without_a_project",
        CommandKind::ChangeTheme => "change_theme_opens_settings_on_general_and_reaches_the_host",
        CommandKind::SwitchProject { .. } => "switch_project_moves_the_client_or_opens_the_switcher",
        CommandKind::AddProject => "add_project_collects_the_form_then_mutates",
        CommandKind::NewWindow => "new_window_reaches_the_host_on_a_multi_window_client",
        CommandKind::SwitchMachine => "switch_machine_opens_the_switcher_only_on_the_desktop",
        CommandKind::ListSimulators => "simulators_reach_the_host_with_or_without_a_project_here_or_remote",
        CommandKind::Print => "print_reaches_the_host_only_while_something_printable_is_focused",
        CommandKind::OpenTerminalView => "open_in_terminal_view_reaches_the_host_only_in_a_remote_window",
        CommandKind::OpenShell { .. } => "open_shell_reaches_the_host_with_its_place",
        CommandKind::Pane(PaneCommand::SplitRight) => "split_right_reaches_both_clients_pane_hosts",
        CommandKind::Pane(_) => "pane_commands_are_listed_only_when_they_apply",
        CommandKind::ConnectRemote | CommandKind::ShowLaunchScreen => {
            "launch_commands_reach_the_host_only_on_a_client_that_has_them"
        }
        CommandKind::Detach => "detach_and_quit_reach_the_host",
        CommandKind::DetachOtherClients => "detach_and_quit_reach_the_host",
        CommandKind::QuitProject => "detach_and_quit_reach_the_host",
        CommandKind::CloseOtherProjects => "close_other_projects_keeps_the_current_one_and_needs_another_open",
        CommandKind::QuitShelbi => "detach_and_quit_reach_the_host",
        CommandKind::OpenEditor { .. } => "edit_targets_open_their_file_in_the_editor",
        CommandKind::OpenIssue { .. } => "a_searched_issue_opens_its_detail_over_the_view",
        CommandKind::OpenChangelogEntry { .. } => "a_searched_changelog_entry_opens_the_changelog_at_it",
        CommandKind::OpenDoc { .. } => "a_searched_docs_document_opens_the_docs_at_it",
        CommandKind::ApproveReview { .. } => "approve_is_sent_at_once",
        CommandKind::RejectReview { .. } => "reject_asks_for_a_reason_then_sends_it",
        CommandKind::MoveIssue { .. }
        | CommandKind::StartIssue { .. }
        | CommandKind::AssignIssue { .. }
        | CommandKind::EditIssue { .. }
        | CommandKind::AddIssue { .. }
        | CommandKind::PrioritizeIssue { .. }
        | CommandKind::SetIssueWorkflow { .. }
        | CommandKind::DeleteIssue { .. }
        | CommandKind::MoveIssueHome { .. } => "board_mutations_carry_the_project",
    }
}

#[test]
fn every_command_kind_has_a_scenario() {
    // Every command the registry offers for the full fixture maps to a
    // scenario (the match above is the compile-time half of this guard).
    let commands = CommandRegistry::new().commands(&fixture());
    assert!(!commands.is_empty());
    for c in &commands {
        assert!(!scenario_for(c.kind()).is_empty(), "{}", c.id());
    }
    // And the fixture is full: every registry-listed kind appears in it.
    let ids: Vec<&str> = commands.iter().map(|c| c.id()).collect();
    assert_eq!(
        ids,
        [
            "view:orch",
            "view:tasks",
            "view:changelog",
            "view:activity",
            "view:machines",
            "view:jobs",
            "view:reminders",
            "action:toggle-zen",
            "workspace:alpha-1",
            "review:T-9",
            "action:approve-review:T-9",
            "action:reject-review:T-9",
            "action:new-issue",
            "action:connect-tracker",
            "action:switch-orchestrator",
            "action:switch-session:alpha-1",
            "action:error-log",
            "action:settings",
            "action:send-feedback",
            "action:about",
            "action:acknowledgements",
            "action:change-theme",
            "action:switch-project",
            "action:switch-project:beta",
            "action:add-project",
            "action:connect-remote",
            "action:launch-screen",
            "action:new-window",
            "action:switch-machine",
            "action:simulators",
            "action:print",
            "pane:split-right",
            "pane:split-down",
            "pane:close",
            "pane:zoom",
            "pane:equalize",
            "pane:focus-left",
            "pane:focus-right",
            "pane:focus-up",
            "pane:focus-down",
            "pane:focus-next",
            "pane:focus-previous",
            "pane:resize-left",
            "pane:resize-right",
            "pane:resize-up",
            "pane:resize-down",
            "pane:swap-left",
            "pane:swap-right",
            "pane:swap-up",
            "pane:swap-down",
            "action:open-shell",
            "action:open-shell-project",
            "action:open-shell-workspace:alpha-1",
            "edit:project",
            "edit:agent:developer",
            "edit:zenmode",
            "edit:workflows",
            "edit:changelog-template",
            "action:detach",
            "action:detach-others",
            "action:quit-project",
            "action:close-other-projects",
            "action:quit-shelbi",
        ]
    );
}

#[test]
fn nav_views_show_and_focus_the_main_area() {
    for (id, view) in [
        ("view:tasks", View::Issues),
        ("view:changelog", View::Changelog),
        ("view:activity", View::Activity),
        ("view:machines", View::Machines),
        ("view:jobs", View::Jobs),
        ("view:reminders", View::Reminders),
        ("view:orch", View::Session("orch".into())),
    ] {
        let mut s = Scenario::new();
        s.client.set_view(View::Issues);
        s.client.focus_sidebar();
        assert_eq!(s.invoke(id), Effect::ShowView(view.clone()), "{id}");
        assert_eq!(s.client.view(), &view, "{id}");
        assert_eq!(s.client.focus(), Focus::Main, "{id}");
        assert_eq!(s.client.remembered_view(PROJECT), Some(&view), "{id} is remembered");
        assert_eq!(s.last(), &Performed::Nothing, "{id} is client-local");
    }
}

#[test]
fn a_workspace_opens_its_session_view() {
    let mut s = Scenario::new();
    assert_eq!(
        s.invoke("workspace:alpha-1"),
        Effect::FocusWorkspace {
            project: PROJECT.into(),
            workspace: "alpha-1".into()
        }
    );
    assert_eq!(s.client.view(), &View::Session("alpha-1".into()));
    assert_eq!(s.client.focus(), Focus::Main);
}

fn review_info() -> ReviewInfo {
    ReviewInfo {
        task_id: "T-9".into(),
        slot: "review-1".into(),
        title: "Warm the cache".into(),
        body: String::new(),
        worktree: "/w/review-1".into(),
        editor_name: "Vim".into(),
        apps: Default::default(),
        review_url: None,
        review_path: None,
        has_health_check: false,
        remote_machine: None,
        pr: None,
        branch: None,
    }
}

#[test]
fn a_review_resolves_then_opens_or_asks_for_a_slot() {
    let mut s = Scenario::new();
    let effect = s.invoke("review:T-9");
    assert_eq!(
        effect,
        Effect::LoadReview {
            project: PROJECT.into(),
            task_id: "T-9".into()
        }
    );
    assert_eq!(s.last(), &Performed::Host(effect));

    // Both clients run the shared loader for it. A serving review opens.
    let mut loader = ReviewLoader::default();
    assert_eq!(loader.open("T-9"), LoadStep::Resolve("T-9".into()));
    assert_eq!(
        loader.resolved("T-9", Ok(ReviewTarget::Serving(Box::new(review_info())))),
        LoadStep::Open(Box::new(review_info()))
    );

    // A queued one asks which free slot to load onto, loads it, then opens
    // when the daemon announces it serving.
    let mut loader = ReviewLoader::default();
    loader.open("T-9");
    let step = loader.resolved(
        "T-9",
        Ok(ReviewTarget::Queued {
            title: "Warm the cache".into(),
            slots: vec![ReviewSlot {
                name: "review-1".into(),
                ..ReviewSlot::default()
            }],
        }),
    );
    assert_eq!(
        step,
        LoadStep::AskSlot {
            task: "T-9".into(),
            title: "Warm the cache".into(),
            slots: vec![shelbi_app::overlay::review_confirm::Slot::free("review-1")],
        }
    );
    s.client.open_overlay(Overlay::ReviewConfirm {
        task_id: "T-9".into(),
    });
    assert_eq!(
        loader.slot_chosen("T-9", "review-1"),
        LoadStep::Load {
            task: "T-9".into(),
            slot: "review-1".into()
        }
    );
    assert_eq!(loader.loaded("T-9", Ok(())), LoadStep::None);
    assert_eq!(loader.review_opened("T-9"), LoadStep::Resolve("T-9".into()));

    // Every slot busy: the occupied slot is offered as a bump, which waits
    // for its agent's turn to end when that agent is mid-turn.
    let mut loader = ReviewLoader::default();
    loader.open("T-9");
    assert!(matches!(
        loader.resolved(
            "T-9",
            Ok(ReviewTarget::Queued {
                title: "Warm the cache".into(),
                slots: vec![ReviewSlot {
                    name: "review-1".into(),
                    occupant: Some(ReviewSlotOccupant {
                        task_id: "T-1".into(),
                        title: "Desktop app".into(),
                        busy: Some(true),
                    }),
                    pending: None,
                }],
            })
        ),
        LoadStep::AskSlot { .. }
    ));
    assert_eq!(
        loader.slot_chosen("T-9", "review-1"),
        LoadStep::Bump {
            task: "T-9".into(),
            title: "Warm the cache".into(),
            slot: "review-1".into()
        }
    );
    assert!(matches!(
        loader.bumped("T-9", "Warm the cache", "review-1", Ok(Bumped::Waiting)),
        LoadStep::Waiting { .. }
    ));
}

#[test]
fn the_zen_toggle_is_a_daemon_mutation_and_relabels() {
    let mut s = Scenario::new();
    let title = |m: &CommandModel| {
        CommandRegistry::new()
            .resolve("action:toggle-zen", m)
            .unwrap()
            .title()
            .to_string()
    };
    assert_eq!(title(&s.model), "Turn Zen Mode on");
    let effect = s.invoke("action:toggle-zen");
    let toggle = Mutation::ToggleZen {
        project: PROJECT.into(),
    };
    assert_eq!(effect, Effect::Mutate(toggle.clone()));
    assert_eq!(s.last(), &Performed::Mutation(toggle.clone()));
    // The next refresh reports Zen on; the same entry now turns it off.
    s.model.zen_on = true;
    assert_eq!(title(&s.model), "Turn Zen Mode off");
    assert_eq!(s.client.view(), &View::Session("orch".into()), "the view stays put");

    // A remote window runs it too: the far daemon makes the write
    // (`StateWrite::ToggleZen` over the relay), so nothing refuses it.
    s.model.remote_host = Some("jlong@devbox".into());
    assert_eq!(s.model.unavailable(&CommandKind::ToggleZen), None);
    assert_eq!(s.invoke("action:toggle-zen"), Effect::Mutate(toggle.clone()));
    assert_eq!(s.last(), &Performed::Mutation(toggle));
}

#[test]
fn the_error_log_opens_its_overlay() {
    let mut s = Scenario::new();
    assert_eq!(
        s.invoke("action:error-log"),
        Effect::OpenErrorLog {
            project: PROJECT.into()
        }
    );
    assert_eq!(s.client.overlay(), Some(&Overlay::ErrorLog));
}

#[test]
fn change_theme_opens_settings_on_general_and_reaches_the_host() {
    let mut s = Scenario::new();
    s.client.set_view(View::Activity);
    // Settings was last left on another page: Change Theme… still opens
    // General, where the theme is.
    s.settings.open(Some(SettingsPage::Terminal));
    assert_eq!(s.invoke("action:change-theme"), Effect::ChangeTheme);
    assert_eq!(s.last(), &Performed::Host(Effect::ChangeTheme), "nothing reaches the daemon");
    assert!(s.settings_open);
    assert_eq!(s.settings.page(), SettingsPage::General);
    assert_eq!(s.client.view(), &View::Activity, "the view under Settings stays for Back");
    // No project is needed: the theme is the client's own setting.
    let none = shelbi_app::command::CommandKind::from_id("action:change-theme");
    assert_eq!(none, Some(shelbi_app::command::CommandKind::ChangeTheme));
}

#[test]
fn settings_opens_over_the_view_on_the_last_page() {
    let mut s = Scenario::new();
    s.client.set_view(View::Activity);
    s.client.focus_sidebar();
    assert_eq!(s.invoke("action:settings"), Effect::OpenSettings);
    assert_eq!(s.last(), &Performed::Nothing, "client-local: nothing reaches the daemon");
    assert!(s.settings_open);
    assert_eq!(s.settings.page(), SettingsPage::General, "the first visit opens General");
    assert_eq!(s.client.view(), &View::Activity, "the view under Settings stays for Back");
    assert_eq!(s.client.overlay(), None, "Settings isn't an overlay");
    assert_eq!(s.client.remembered_view(PROJECT), Some(&View::Activity));

    // Leave on Terminal; the next visit reopens there.
    s.settings.show(SettingsPage::Terminal);
    s.settings_open = false;
    s.invoke("action:settings");
    assert_eq!(s.settings.page(), SettingsPage::Terminal);

    // With no project open it is still offered (its Global pages need none).
    let mut m = fixture();
    m.project = None;
    assert!(CommandRegistry::new().resolve("action:settings", &m).is_some());

    // A client that offers fewer pages (the TUI's first) never opens a page
    // it lacks, even one the other client left Settings on.
    let mut tui = SettingsNav::new(PageSet::of(&[SettingsPage::General]));
    tui.open(Some(SettingsPage::Terminal));
    assert_eq!(tui.page(), SettingsPage::General);
}

#[test]
fn send_feedback_reaches_the_host_and_leaves_the_view() {
    let mut s = Scenario::new();
    s.client.set_view(View::Activity);
    s.client.focus_sidebar();
    assert_eq!(s.invoke("action:send-feedback"), Effect::SendFeedback);
    assert_eq!(s.last(), &Performed::Host(Effect::SendFeedback), "the host opens Contact Us");
    assert_eq!(s.client.view(), &View::Activity, "the view under the dialog stays");
    assert_eq!(s.client.overlay(), None);
    assert!(!s.settings_open);
}

#[test]
fn new_issue_opens_the_new_task_dialog_over_the_view() {
    let mut s = Scenario::new();
    s.client.set_view(View::Activity);
    let want = Effect::NewIssue { project: PROJECT.to_string() };
    assert_eq!(s.invoke("action:new-issue"), want);
    assert_eq!(s.last(), &Performed::Host(want), "the host opens its dialog; nothing reaches the daemon yet");
    assert_eq!(s.client.view(), &View::Activity, "the view under the dialog stays");
    assert_eq!(s.client.overlay(), None);

    // There's nowhere to add an issue without a project.
    let mut m = fixture();
    m.project = None;
    assert!(CommandRegistry::new().resolve("action:new-issue", &m).is_none());
}

#[test]
fn connect_tracker_reaches_the_host_with_a_project() {
    let mut s = Scenario::new();
    s.client.set_view(View::Activity);
    let want = Effect::ConnectTracker { project: PROJECT.to_string() };
    assert_eq!(s.invoke("action:connect-tracker"), want);
    assert_eq!(s.last(), &Performed::Host(want), "the host opens its flow; nothing reaches the daemon yet");
    assert_eq!(s.client.view(), &View::Activity, "the view under the flow stays");
    assert_eq!(s.client.overlay(), None);

    // There's nothing to connect without a project.
    let mut m = fixture();
    m.project = None;
    assert!(CommandRegistry::new().resolve("action:connect-tracker", &m).is_none());
}

#[test]
fn switch_orchestrator_reaches_the_host_with_a_project() {
    let mut s = Scenario::new();
    s.client.set_view(View::Activity);
    let want = Effect::SwitchOrchestrator { project: PROJECT.to_string() };
    assert_eq!(s.invoke("action:switch-orchestrator"), want);
    assert_eq!(s.last(), &Performed::Host(want), "the host opens its panel; nothing reaches the daemon yet");
    assert_eq!(s.client.overlay(), None);
    // A remote window switches its far project's orchestrator.
    assert_eq!(
        shelbi_app::remote_window::command_unavailable(&CommandKind::SwitchOrchestrator, "devbox", None),
        None
    );

    // There's no orchestrator to switch without a project.
    let mut m = fixture();
    m.project = None;
    assert!(CommandRegistry::new().resolve("action:switch-orchestrator", &m).is_none());
}

#[test]
fn switch_session_names_the_shown_worker_session() {
    let mut s = Scenario::new();
    s.client.set_view(View::Session("alpha-1".into()));
    let reg = CommandRegistry::new();
    let listed = reg.resolve("action:switch-session:alpha-1", &s.model).expect("listed");
    assert_eq!(listed.title(), "Switch Provider · alpha-1 (Developer)");
    assert!(listed.hidden_until_query(), "found by typing, like the orchestrator's");
    let want = Effect::SwitchSession { project: PROJECT.to_string(), workspace: "alpha-1".into() };
    assert_eq!(s.invoke("action:switch-session:alpha-1"), want);
    assert_eq!(s.last(), &Performed::Host(want), "the host opens the session's panel; nothing reaches the daemon yet");
    assert_eq!(s.client.view(), &View::Session("alpha-1".into()), "the session stays shown under it");
    assert_eq!(s.client.overlay(), None);
    // The id carries the workspace back.
    assert_eq!(
        CommandKind::from_id("action:switch-session:alpha-1"),
        Some(CommandKind::SwitchSession { workspace: "alpha-1".into() })
    );
    assert_eq!(CommandKind::from_id("action:switch-session:"), None);
    // A remote window switches its far sessions too.
    assert_eq!(
        shelbi_app::remote_window::command_unavailable(
            &CommandKind::SwitchSession { workspace: "alpha-1".into() },
            "devbox",
            None
        ),
        None
    );

    // A review's Review agent.
    let mut m = fixture();
    m.switch_session = Some(SessionSwitchItem { workspace: "review-1".into(), agent: "review".into() });
    let review = reg.resolve("action:switch-session:review-1", &m).expect("listed");
    assert_eq!(review.title(), "Switch Provider · review-1 (Review)");

    // The Orchestrator view (no worker session shown) lists only the
    // orchestrator's switch.
    m.switch_session = None;
    let switches: Vec<String> = reg
        .commands(&m)
        .iter()
        .filter(|c| c.title().starts_with("Switch") && c.title().contains("Provider"))
        .map(|c| c.title().to_string())
        .collect();
    assert_eq!(switches, ["Switch Orchestrator Provider"]);

    // No project, no session to switch.
    let mut m = fixture();
    m.project = None;
    assert!(reg.resolve("action:switch-session:alpha-1", &m).is_none());
}

#[test]
fn about_reaches_the_host_with_or_without_a_project() {
    let mut s = Scenario::new();
    s.client.set_view(View::Activity);
    assert_eq!(s.invoke("action:about"), Effect::OpenAbout);
    assert_eq!(s.last(), &Performed::Host(Effect::OpenAbout), "nothing reaches the daemon");
    assert_eq!(s.client.view(), &View::Activity, "the view under About stays");

    let mut m = fixture();
    m.project = None;
    assert!(CommandRegistry::new().resolve("action:about", &m).is_some());
}

#[test]
fn acknowledgements_reach_the_host_with_or_without_a_project() {
    let mut s = Scenario::new();
    s.client.set_view(View::Issues);
    assert_eq!(s.invoke("action:acknowledgements"), Effect::OpenAcknowledgements);
    assert_eq!(s.last(), &Performed::Host(Effect::OpenAcknowledgements), "nothing reaches the daemon");
    assert_eq!(s.client.view(), &View::Issues, "the view under it stays");

    let mut m = fixture();
    m.project = None;
    assert!(CommandRegistry::new().resolve("action:acknowledgements", &m).is_some());
}

/// The palette's search results: never listed by the registry (they come
/// from the issue and Changelog search), only resolved from their ids.
impl Scenario {
    fn invoke_search_result(&mut self, id: &str) -> Effect {
        assert!(
            CommandRegistry::new().resolve(id, &self.model).is_none(),
            "{id} is a search result, not a listed command"
        );
        let kind = CommandKind::from_id(id).unwrap_or_else(|| panic!("{id} resolves"));
        let effect = kind.effect_with_project(PROJECT);
        self.run(effect.clone()).expect("the scenario executor never fails");
        effect
    }
}

#[test]
fn a_searched_issue_opens_its_detail_over_the_view() {
    let mut s = Scenario::new();
    s.client.set_view(View::Changelog);
    let effect = s.invoke_search_result("action:open-issue:1931");
    assert_eq!(
        effect,
        Effect::OpenIssue {
            project: PROJECT.into(),
            id: "1931".into()
        }
    );
    assert_eq!(s.last(), &Performed::Host(effect), "nothing reaches the daemon");
    assert_eq!(s.client.view(), &View::Changelog, "the detail opens over the view");
}

#[test]
fn a_searched_changelog_entry_opens_the_changelog_at_it() {
    let mut s = Scenario::new();
    let effect = s.invoke_search_result("action:open-changelog-entry:2026-10-28-login");
    assert_eq!(
        effect,
        Effect::OpenChangelogEntry {
            project: PROJECT.into(),
            id: "2026-10-28-login".into()
        }
    );
    assert_eq!(s.client.view(), &View::Changelog);
    assert_eq!(s.client.focus(), Focus::Main);
    assert_eq!(s.last(), &Performed::Host(effect), "the host brings the entry into view");
}

#[test]
fn a_searched_docs_document_opens_the_docs_at_it() {
    let mut s = Scenario::new();
    let effect = s.invoke_search_result("action:open-docs-doc:Plans/docs.md");
    assert_eq!(
        effect,
        Effect::OpenDoc {
            project: PROJECT.into(),
            path: "Plans/docs.md".into()
        }
    );
    assert_eq!(s.client.view(), &View::Docs);
    assert_eq!(s.client.focus(), Focus::Main);
    assert_eq!(s.last(), &Performed::Host(effect), "the host opens the document");
}

#[test]
fn switch_project_moves_the_client_or_opens_the_switcher() {
    let mut s = Scenario::new();
    s.client.set_view(View::Activity);
    assert_eq!(
        s.invoke("action:switch-project:beta"),
        Effect::SwitchProject {
            project: "beta".into()
        }
    );
    assert_eq!(s.client.project(), Some("beta"));
    assert_eq!(s.client.view(), &View::default_for_project(), "a first visit lands on the default");
    assert_eq!(s.client.remembered_view(PROJECT), Some(&View::Activity));

    let mut s = Scenario::new();
    assert_eq!(
        s.invoke("action:switch-project"),
        Effect::SwitchProject {
            project: String::new()
        }
    );
    assert_eq!(s.client.project(), Some(PROJECT), "a bare switch moves nowhere");
    assert_eq!(s.client.overlay(), Some(&Overlay::Palette));
}

#[test]
fn add_project_collects_the_form_then_mutates() {
    let mut s = Scenario::new();
    assert_eq!(s.invoke("action:add-project"), Effect::AddProject);
    assert_eq!(s.client.overlay(), Some(&Overlay::AddProject));

    // The shared form, over the steps every front end walks: the path
    // prefills to the working directory; type a name, Continue (the host
    // checks the folder, then validates), choose the agent defaults, the
    // board, then Create Project.
    let mut form = add_project::Form::new(Path::new("/src/web"));
    type_into("Web App", |c| {
        form.handle_key(c);
    });
    let enter = KeyChord::new(Key::Enter, Mods::NONE);
    assert_eq!(form.handle_key(enter), add_project::Step::Validate);
    let path = std::path::PathBuf::from("/src/web");
    let check = shelbi_app::new_project::FolderCheck {
        in_repo_dir: path.join(".shelbi"),
        path: path.clone(),
        name: Some("Web App".into()),
        slug: Some("web-app".into()),
        repo: Some(shelbi_app::new_project::Repo::Git),
        problem: None,
        global_dir: None,
        facts: shelbi_app::new_project::Facts {
            default_branch: "trunk".into(),
            ..Default::default()
        },
    };
    assert_eq!(form.folder_checked(check), add_project::Step::Validate);
    form.folder_valid();
    assert_eq!(form.page(), add_project::Page::Defaults);
    form.select_runner(shelbi_core::RunnerKind::Codex);
    form.select_model(Some("gpt-5"));
    assert_eq!(form.handle_key(enter), add_project::Step::Continue);
    assert_eq!(form.page(), add_project::Page::Issues);
    assert_eq!(form.handle_key(enter), add_project::Step::Continue);
    assert_eq!(form.handle_key(enter), add_project::Step::Submit);
    let plan = form.plan().expect("the folder was checked");
    let m = Mutation::AddProject { plan: Box::new(plan) };
    s.run(Effect::Mutate(m.clone())).unwrap();
    assert_eq!(
        s.last(),
        &Performed::Mutation(Mutation::AddProject {
            plan: Box::new(shelbi_app::new_project::NewProject {
                root: path,
                name: "Web App".into(),
                pick_up: false,
                git: shelbi_app::new_project::GitSetup::Existing,
                commit_anyway: Vec::new(),
                defaults: shelbi_core::AgentDefaults {
                    runner: shelbi_core::RunnerKind::Codex,
                    model: Some("gpt-5".into()),
                },
                issue_tracker: shelbi_core::IssueTrackerConfig::default(),
                mode: ConfigMode::Global,
                default_branch: "trunk".into(),
                remote: None,
            }),
        })
    );
}

#[test]
fn detach_and_quit_reach_the_host() {
    for (id, effect) in [
        ("action:detach", Effect::Detach),
        ("action:detach-others", Effect::DetachOtherClients),
        (
            "action:quit-project",
            Effect::QuitProject {
                project: PROJECT.into(),
            },
        ),
        ("action:quit-shelbi", Effect::QuitShelbi),
    ] {
        let mut s = Scenario::new();
        assert_eq!(s.invoke(id), effect, "{id}");
        assert_eq!(s.last(), &Performed::Host(effect), "{id}");
        assert_eq!(s.client.project(), Some(PROJECT), "{id} leaves the client state alone");
        assert_eq!(s.client.overlay(), None, "{id}");
    }
    // Detach Other Clients is only offered while another client is attached.
    let mut m = fixture();
    m.other_clients_attached = false;
    assert!(CommandRegistry::new().resolve("action:detach-others", &m).is_none());
}

#[test]
fn close_other_projects_keeps_the_current_one_and_needs_another_open() {
    // The host gets the project to keep (the current one) and confirms once
    // before closing the rest; the client's own state is untouched.
    let mut s = Scenario::new();
    let effect = Effect::CloseOtherProjects { keep: PROJECT.into() };
    assert_eq!(s.invoke("action:close-other-projects"), effect);
    assert_eq!(s.last(), &Performed::Host(effect));
    assert_eq!(s.client.project(), Some(PROJECT));
    assert_eq!(s.client.overlay(), None);
    // Searching "close other" (or "close all") finds it.
    let entries = CommandRegistry::new().entries(&fixture());
    for query in ["close other", "close all"] {
        let first = shelbi_palette::search(&entries, query).into_iter().next().map(|(e, _)| e.id);
        assert_eq!(first.as_deref(), Some("action:close-other-projects"), "{query}");
    }
    // With no other project open it isn't offered.
    let mut m = fixture();
    m.open_others.clear();
    assert!(CommandRegistry::new().resolve("action:close-other-projects", &m).is_none());
    // Nor without a project.
    let mut m = fixture();
    m.project = None;
    assert!(CommandRegistry::new().resolve("action:close-other-projects", &m).is_none());
}

#[test]
fn new_window_reaches_the_host_on_a_multi_window_client() {
    // The desktop opens another window on the current project; this client's
    // own state (its project, view and focus) is untouched.
    let mut s = Scenario::new();
    let effect = Effect::NewWindow {
        project: PROJECT.into(),
    };
    assert_eq!(s.invoke("action:new-window"), effect);
    assert_eq!(s.last(), &Performed::Host(effect));
    assert_eq!(s.client.project(), Some(PROJECT));
    assert_eq!(s.client.view(), &View::Session("orch".into()));
    assert_eq!(s.client.overlay(), None);
    // The TUI's model never lists it: it is one terminal, with no window to
    // open.
    let mut m = fixture();
    m.multi_window = false;
    assert!(CommandRegistry::new().resolve("action:new-window", &m).is_none());
}

#[test]
fn simulators_reach_the_host_with_or_without_a_project_here_or_remote() {
    // Simulators… lists the machine's simulators in each client's palette:
    // the store is read there, and nothing reaches a daemon.
    let mut s = Scenario::new();
    s.client.set_view(View::Issues);
    assert_eq!(s.invoke("action:simulators"), Effect::ListSimulators);
    assert_eq!(s.last(), &Performed::Host(Effect::ListSimulators));
    assert_eq!(s.client.view(), &View::Issues);
    let reg = CommandRegistry::new();
    let mut m = fixture();
    m.project = None;
    assert!(reg.resolve("action:simulators", &m).is_some(), "they are the machine's, not a project's");
    // A remote window's are its machine's, asked through its relay.
    m.remote_host = Some("jlong@devbox".into());
    let command = reg.resolve("action:simulators", &m).unwrap();
    assert_eq!(m.unavailable(command.kind()), None);
    assert_eq!(command.to_entry().subtitle.as_deref(), Some("This project's simulators on devbox: open or stop one"));
}

#[test]
fn print_reaches_the_host_only_while_something_printable_is_focused() {
    // Print… opens the system print dialog over the window: the host's own.
    // Nothing reaches a daemon, and the project, view and overlays stay.
    let mut s = Scenario::new();
    s.client.set_view(View::Docs);
    assert_eq!(s.invoke("action:print"), Effect::Print);
    assert_eq!(s.last(), &Performed::Host(Effect::Print));
    assert_eq!(s.client.project(), Some(PROJECT));
    assert_eq!(s.client.view(), &View::Docs);
    assert_eq!(s.client.overlay(), None);
    let reg = CommandRegistry::new();
    let command = reg.resolve("action:print", &s.model).unwrap();
    assert_eq!(command.title(), "Print Document\u{2026}");
    assert_eq!(command.to_entry().shortcut.as_deref(), Some("⌘P"));
    // A remote window prints what it shows, on this computer's printers.
    let mut m = fixture();
    m.remote_host = Some("jlong@devbox".into());
    assert_eq!(m.unavailable(command.kind()), None);
    // Nothing printable focused (a terminal, the board): not listed. The
    // TUI never sets it, so never lists it.
    m.print = None;
    assert!(reg.resolve("action:print", &m).is_none());
    let tui = shelbi_app::command_model::command_model_from(
        PROJECT,
        &shelbi_app::view::SidebarModel::skeleton(PROJECT),
        false,
        Vec::new(),
        Vec::new(),
    );
    assert!(tui.print.is_none());
}

#[test]
fn switch_machine_opens_the_switcher_only_on_the_desktop() {
    // Switch Machine… opens the window's machine switcher: the host's own
    // menu over its tab bar. Nothing reaches a daemon and this client's
    // project, view and overlays stay.
    let mut s = Scenario::new();
    s.client.set_view(View::Issues);
    assert_eq!(s.invoke("action:switch-machine"), Effect::SwitchMachine);
    assert_eq!(s.last(), &Performed::Host(Effect::SwitchMachine));
    assert_eq!(s.client.project(), Some(PROJECT));
    assert_eq!(s.client.view(), &View::Issues);
    assert_eq!(s.client.overlay(), None);
    let reg = CommandRegistry::new();
    // A window with no project yet (a machine still connecting) has it.
    let mut m = fixture();
    m.project = None;
    assert!(reg.resolve("action:switch-machine", &m).is_some());
    // A window on a remote runs it: it is the way back to this machine.
    m.remote_host = Some("jlong@devbox".into());
    let command = reg.resolve("action:switch-machine", &m).unwrap();
    assert_eq!(m.unavailable(command.kind()), None);
    // The desktop lists it only while its switcher shows, and the TUI (one
    // machine per terminal) never sets the field, so never lists it.
    let mut m = fixture();
    m.switch_machine = false;
    assert!(reg.resolve("action:switch-machine", &m).is_none());
    let tui = shelbi_app::command_model::command_model_from(
        PROJECT,
        &shelbi_app::view::SidebarModel::skeleton(PROJECT),
        false,
        Vec::new(),
        Vec::new(),
    );
    assert!(!tui.switch_machine);
    assert!(reg.resolve("action:switch-machine", &tui).is_none());
}

#[test]
fn split_right_reaches_both_clients_pane_hosts() {
    // Split Right is one effect for both clients: each one's exhaustive arm
    // hands it to its pane host, which splits the focused pane. Here the
    // reference host does what both do: the new pane goes right of the main
    // pane, choosing what to load, and takes focus. The client's project,
    // view and overlays stay (the load menu is the host's palette).
    let mut s = Scenario::new();
    s.client.set_view(View::Issues);
    let main = s.panes.focused().clone();
    assert_eq!(s.invoke("pane:split-right"), Effect::Pane(PaneCommand::SplitRight));
    assert_eq!(s.last(), &Performed::Host(Effect::Pane(PaneCommand::SplitRight)));
    assert_eq!(s.panes.len(), 2);
    let new = s.panes.focused().clone();
    assert_ne!(new, main);
    assert!(matches!(s.panes.focused_content(), PaneContent::Choosing { .. }));
    match s.panes.root() {
        Node::Split { axis, children } => {
            assert_eq!(*axis, Axis::Row, "Split Right puts the pane beside");
            assert_eq!(children.len(), 2);
        }
        Node::Leaf(_) => panic!("the tab split"),
    }
    assert_eq!(s.panes.leaves(), vec![main.clone(), new.clone()], "the new pane is on the right");
    assert_eq!(s.client.project(), Some(PROJECT));
    assert_eq!(s.client.view(), &View::Issues);
    assert_eq!(s.client.overlay(), None);
    // The other ways in are the same command: the TUI's Alt+\ action, and
    // the id the desktop's Window ▸ Panes item carries.
    assert_eq!(
        PaneCommand::from(shelbi_state::keymap::PaneAction::SplitRight),
        PaneCommand::SplitRight
    );
    assert_eq!(CommandKind::from_id("pane:split-right"), Some(CommandKind::Pane(PaneCommand::SplitRight)));
    // The host's layout feeds the registry back: two panes, the new one a
    // pane still choosing (not a session), so Close Pane waits for a load.
    s.model.panes = Some(s.panes.pane_model());
    let reg = CommandRegistry::new();
    assert!(reg.resolve("pane:focus-left", &s.model).is_some());
    assert!(reg.resolve("pane:close", &s.model).is_none());
    // Focus Pane Left reaches the host the same way and moves its focus.
    assert_eq!(s.invoke("pane:focus-left"), Effect::Pane(PaneCommand::Focus(Direction::Left)));
    assert_eq!(s.panes.focused(), &main);
    // A remote window splits too: its panes run on its machine.
    let mut remote = fixture();
    remote.remote_host = Some("jlong@devbox".into());
    let command = reg.resolve("pane:split-right", &remote).unwrap();
    assert_eq!(remote.unavailable(command.kind()), None);
}

#[test]
fn pane_commands_are_listed_only_when_they_apply() {
    let reg = CommandRegistry::new();
    let listed = |panes: Option<PaneModel>| -> Vec<String> {
        let mut m = fixture();
        m.panes = panes;
        reg.commands(&m)
            .iter()
            .map(|c| c.id().to_string())
            .filter(|id| id.starts_with("pane:"))
            .collect()
    };
    // Something that can't split (the New tab, the chooser, a machine
    // screen; a client before it has panes): none.
    assert!(listed(None).is_empty());
    let tui = shelbi_app::command_model::command_model_from(
        PROJECT,
        &shelbi_app::view::SidebarModel::skeleton(PROJECT),
        false,
        Vec::new(),
        Vec::new(),
    );
    assert_eq!(tui.panes, None, "each client fills it from its tab");
    // A tab of one pane: only the splits.
    let one = PaneModel { can_split: true, count: 1, focused_is_session: false, zoomed: false };
    assert_eq!(listed(Some(one)), ["pane:split-right", "pane:split-down"]);
    // Two panes, the main one focused: everything but Close Pane.
    let two = PaneModel { count: 2, ..one };
    let ids = listed(Some(two));
    assert!(!ids.iter().any(|id| id == "pane:close"), "the main pane never closes");
    assert_eq!(ids.len(), PaneCommand::all().len() - 1);
    // A session pane focused: Close Pane too.
    let session = PaneModel { focused_is_session: true, ..two };
    assert_eq!(listed(Some(session)).len(), PaneCommand::all().len());
    // At the cap: no split.
    let full = PaneModel { can_split: false, count: shelbi_app::panes::MAX_PANES, ..session };
    let ids = listed(Some(full));
    assert!(!ids.iter().any(|id| id.starts_with("pane:split-")));
    assert!(ids.iter().any(|id| id == "pane:close"));
    // Zoomed: the toggle says what it does now.
    let mut m = fixture();
    m.panes = Some(PaneModel { zoomed: true, ..session });
    assert_eq!(reg.resolve("pane:zoom", &m).unwrap().title(), "Unzoom Pane");
    m.panes = Some(session);
    assert_eq!(reg.resolve("pane:zoom", &m).unwrap().title(), "Zoom Pane");
    // Resize and swap wait for a query; the rest are in the default list.
    for c in reg.commands(&m).iter().filter(|c| c.id().starts_with("pane:")) {
        let typed = c.id().starts_with("pane:resize-") || c.id().starts_with("pane:swap-");
        assert_eq!(c.hidden_until_query(), typed, "{}", c.id());
    }
    // Each runs through its host: a close after a load, the rest in place.
    let mut s = Scenario::new();
    s.invoke("pane:split-down");
    let pane = s.panes.focused().clone();
    s.panes
        .load(&pane, shelbi_app::panes::PaneLaunch {
            kind: shelbi_app::panes::LaunchKind::Shell,
            dir: PathBuf::from("/src/alpha"),
        })
        .unwrap();
    s.model.panes = Some(s.panes.pane_model());
    for id in ["pane:zoom", "pane:zoom", "pane:equalize", "pane:resize-up", "pane:swap-up", "pane:focus-next"] {
        assert!(matches!(s.invoke(id), Effect::Pane(_)), "{id}");
        assert!(matches!(s.last(), Performed::Host(Effect::Pane(_))), "{id}");
        s.panes.check().unwrap();
        s.model.panes = Some(s.panes.pane_model());
    }
    if !s.panes.focused_content().is_session() {
        s.invoke("pane:focus-next");
        s.model.panes = Some(s.panes.pane_model());
    }
    s.invoke("pane:close");
    assert_eq!(s.panes.len(), 1, "Close Pane closed the session pane");
    s.model.panes = Some(s.panes.pane_model());
    assert!(reg.resolve("pane:close", &s.model).is_none());
    assert!(reg.resolve("pane:focus-next", &s.model).is_none());
}

#[test]
fn open_in_terminal_view_reaches_the_host_only_in_a_remote_window() {
    // A native remote window (its project on devbox) opens the project in
    // its terminal view too: the host's own window over `ssh -t`. Nothing
    // reaches a daemon and this client's project, view and overlays stay.
    let mut s = Scenario::new();
    s.model.remote_host = Some("jlong@devbox".into());
    s.client.set_view(View::Issues);
    let effect = Effect::OpenTerminalView {
        project: PROJECT.into(),
    };
    assert_eq!(s.invoke("action:open-terminal-view"), effect);
    assert_eq!(s.last(), &Performed::Host(effect));
    assert_eq!(s.client.project(), Some(PROJECT));
    assert_eq!(s.client.view(), &View::Issues);
    assert_eq!(s.client.overlay(), None);
    // It runs there (it is what keeps the terminal view reachable), so the
    // palette lists it with its own line, not a reason.
    let command = CommandRegistry::new()
        .resolve("action:open-terminal-view", &s.model)
        .unwrap();
    assert_eq!(s.model.unavailable(command.kind()), None);
    assert_eq!(command.title(), "Open in Terminal View");
    // A window on this machine (the TUI, a local desktop window) never
    // lists it, nor does a remote window before it has a project.
    let reg = CommandRegistry::new();
    assert!(reg.resolve("action:open-terminal-view", &fixture()).is_none());
    let mut m = s.model.clone();
    m.project = None;
    assert!(reg.resolve("action:open-terminal-view", &m).is_none());
}

#[test]
fn launch_commands_reach_the_host_only_on_a_client_that_has_them() {
    // Connect to Remote Session… and Show Launch Screen open the client's own
    // dialog and screen: nothing reaches the daemon and this client's
    // project, view and overlays stay as they were.
    for (id, effect) in [
        ("action:connect-remote", Effect::ConnectRemote),
        ("action:launch-screen", Effect::ShowLaunchScreen),
    ] {
        let mut s = Scenario::new();
        s.client.set_view(View::Issues);
        assert_eq!(s.invoke(id), effect, "{id}");
        assert_eq!(s.last(), &Performed::Host(effect), "{id}");
        assert_eq!(s.client.project(), Some(PROJECT), "{id}");
        assert_eq!(s.client.view(), &View::Issues, "{id}");
        assert_eq!(s.client.overlay(), None, "{id}");
    }
    // No project needed (the launch screen has none open).
    let mut m = fixture();
    m.project = None;
    let reg = CommandRegistry::new();
    assert!(reg.resolve("action:connect-remote", &m).is_some());
    assert!(reg.resolve("action:launch-screen", &m).is_some());
    // A client without them lists neither.
    m.launch_screen = false;
    m.remote_connect = false;
    assert!(reg.resolve("action:connect-remote", &m).is_none());
    assert!(reg.resolve("action:launch-screen", &m).is_none());
}

#[test]
fn open_shell_reaches_the_host_with_its_place() {
    // The three Open shell commands open a shell tab beside this one: the
    // host's own, so nothing reaches the daemon and this client's project,
    // view and overlays stay as they were.
    for (id, place) in [
        ("action:open-shell", ShellPlace::Home),
        ("action:open-shell-project", ShellPlace::Project),
        ("action:open-shell-workspace:alpha-1", ShellPlace::Workspace("alpha-1".into())),
    ] {
        let mut s = Scenario::new();
        s.client.set_view(View::Issues);
        let effect = Effect::OpenShell {
            project: PROJECT.into(),
            place,
        };
        assert_eq!(s.invoke(id), effect, "{id}");
        assert_eq!(s.last(), &Performed::Host(effect), "{id}");
        assert_eq!(s.client.project(), Some(PROJECT), "{id}");
        assert_eq!(s.client.view(), &View::Issues, "{id}");
        assert_eq!(s.client.overlay(), None, "{id}");
    }
    let reg = CommandRegistry::new();
    // With no project, only the home folder's.
    let mut m = fixture();
    m.project = None;
    assert!(reg.resolve("action:open-shell", &m).is_some());
    assert!(reg.resolve("action:open-shell-project", &m).is_none());
    assert!(reg.resolve("action:open-shell-workspace:alpha-1", &m).is_none());
    // No workspace selected here: no workspace shell.
    let mut m = fixture();
    m.shell_workspace = None;
    assert!(reg.resolve("action:open-shell-project", &m).is_some());
    assert!(reg.resolve("action:open-shell-workspace:alpha-1", &m).is_none());
    // A window on a remote runs all three there, with the same effects.
    let mut m = fixture();
    m.remote_host = Some("devbox".into());
    m.shell_host = Some("devbox".into());
    for id in ["action:open-shell", "action:open-shell-project", "action:open-shell-workspace:alpha-1"] {
        assert!(reg.resolve(id, &m).is_some(), "{id}");
    }
    // The TUI is a terminal already: it lists none.
    let mut m = fixture();
    m.shell_tabs = false;
    assert!(reg.resolve("action:open-shell", &m).is_none());
}

/// A scratch Shelbi root shared by the tests in this binary (set once, so
/// parallel tests never race on it).
fn scratch_home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("shelbi-app-scenarios-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Set once, before any reader. `SHELBI_ROOT` wins over
        // `SHELBI_HOME`, so a pane that exports it can't leak in.
        std::env::set_var("SHELBI_ROOT", &dir);
        dir
    })
}

#[test]
fn edit_targets_open_their_file_in_the_editor() {
    scratch_home();
    let projects = shelbi_state::projects_dir().unwrap();
    let base = projects.join(PROJECT);
    for (id, target, path) in [
        (
            "edit:project",
            EditTarget::Project,
            projects.join(format!("{PROJECT}.yaml")),
        ),
        (
            "edit:agent:developer",
            EditTarget::Agent("developer".into()),
            base.join("agents").join("developer").join("instructions.md"),
        ),
        ("edit:zenmode", EditTarget::ZenMode, base.join("zenmode.md")),
        ("edit:workflows", EditTarget::Workflows, base.join("workflows")),
        (
            "edit:changelog-template",
            EditTarget::ChangelogTemplate,
            base.join("changelog-template.md"),
        ),
    ] {
        let mut s = Scenario::new();
        let effect = s.invoke(id);
        assert_eq!(effect, Effect::OpenEditor { target: target.clone() }, "{id}");
        assert_eq!(s.last(), &Performed::Host(effect), "{id} runs on the host");
        // Both clients open this one path.
        assert_eq!(edit_target_path(PROJECT, &target), Some(path), "{id}");
        assert_eq!(s.client.view(), &View::Session("orch".into()), "{id} keeps the view");
    }
}

#[test]
fn approve_is_sent_at_once() {
    let mut s = Scenario::new();
    let approve = Mutation::ApproveReview {
        project: PROJECT.into(),
        id: "T-9".into(),
    };
    assert_eq!(s.invoke("action:approve-review:T-9"), Effect::Mutate(approve.clone()));
    assert_eq!(s.last(), &Performed::Mutation(approve), "no confirmation in either client");
}

#[test]
fn reject_asks_for_a_reason_then_sends_it() {
    let mut s = Scenario::new();
    let effect = s.invoke("action:reject-review:T-9");
    assert_eq!(
        effect,
        Effect::Mutate(Mutation::RejectReview {
            project: PROJECT.into(),
            id: "T-9".into(),
            reason: String::new(),
        })
    );
    assert_eq!(s.last(), &Performed::Nothing, "nothing is sent without a reason");
    assert_eq!(
        s.client.overlay(),
        Some(&Overlay::RejectReason {
            task_id: "T-9".into()
        })
    );

    // The shared prompt: type a reason, submit with Ctrl+D.
    let mut prompt = review_reject::RejectPrompt::new();
    type_into("flaky test", |c| {
        prompt.handle_key(c);
    });
    assert_eq!(
        prompt.handle_key(KeyChord::new(Key::Char('d'), Mods::CONTROL)),
        review_reject::Step::Submit
    );
    s.client.close_overlay();
    let reject = Mutation::RejectReview {
        project: PROJECT.into(),
        id: "T-9".into(),
        reason: prompt.reason(),
    };
    s.run(Effect::Mutate(reject.clone())).unwrap();
    assert_eq!(
        s.last(),
        &Performed::Mutation(Mutation::RejectReview {
            project: PROJECT.into(),
            id: "T-9".into(),
            reason: "flaky test".into(),
        })
    );
}

#[test]
fn board_mutations_carry_the_project() {
    // The board's mutations aren't palette entries (they act on a card), so
    // the board builds the kind; the effect is the same for both clients.
    let s = |v: &str| v.to_string();
    for (kind, mutation) in [
        (
            CommandKind::MoveIssue {
                id: s("T-1"),
                to_status: s("done"),
            },
            Mutation::MoveIssue {
                project: s(PROJECT),
                id: s("T-1"),
                to_status: s("done"),
            },
        ),
        (
            CommandKind::StartIssue { id: s("T-1") },
            Mutation::StartIssue {
                project: s(PROJECT),
                id: s("T-1"),
            },
        ),
        (
            CommandKind::AssignIssue {
                id: s("T-1"),
                workspace: s("alpha-1"),
            },
            Mutation::AssignIssue {
                project: s(PROJECT),
                id: s("T-1"),
                workspace: s("alpha-1"),
            },
        ),
        (
            CommandKind::EditIssue { id: s("T-1") },
            Mutation::EditIssue {
                project: s(PROJECT),
                id: s("T-1"),
                title: None,
                body: None,
                workflow: None,
                expect_title: None,
                expect_body: None,
            },
        ),
        // The New task dialog's create: every field rides the one add.
        (
            CommandKind::AddIssue {
                title: s("New"),
                body: Some(s("The body")),
                workflow: Some(s("subtask")),
                status: Some(s("todo")),
                top: true,
                rule_ask: shelbi_proto::control::RuleAsk {
                    rule: Some(s("My work")),
                    picks: vec![shelbi_proto::control::FieldPick { field: s("project"), value: s("Desktop") }],
                },
            },
            Mutation::AddIssue {
                project: s(PROJECT),
                title: s("New"),
                body: Some(s("The body")),
                workflow: Some(s("subtask")),
                status: Some(s("todo")),
                top: true,
                rule_ask: shelbi_proto::control::RuleAsk {
                    rule: Some(s("My work")),
                    picks: vec![shelbi_proto::control::FieldPick { field: s("project"), value: s("Desktop") }],
                },
            },
        ),
        (
            CommandKind::PrioritizeIssue {
                id: s("T-1"),
                position: 0,
            },
            Mutation::PrioritizeIssue {
                project: s(PROJECT),
                id: s("T-1"),
                position: 0,
            },
        ),
        // The task pane's Workflow property: the daemon's validated edit,
        // touching nothing but the workflow.
        (
            CommandKind::SetIssueWorkflow {
                id: s("T-1"),
                workflow: s("subtask"),
            },
            Mutation::EditIssue {
                project: s(PROJECT),
                id: s("T-1"),
                title: None,
                body: None,
                workflow: Some(s("subtask")),
                expect_title: None,
                expect_body: None,
            },
        ),
        // The task pane's More ▸ Delete issue…, after its confirm: the
        // daemon's delete, `shelbi issue rm`'s path.
        (
            CommandKind::DeleteIssue { id: s("T-1") },
            Mutation::DeleteIssue {
                project: s(PROJECT),
                id: s("T-1"),
            },
        ),
        // The card menu's and issue pane's Move to Linear / Make local:
        // the daemon's move-home, `shelbi issue track` / `untrack`'s path.
        (
            CommandKind::MoveIssueHome {
                id: s("T-1"),
                to: shelbi_app::issue_home::IssueHomeTarget::Tracker,
            },
            Mutation::MoveIssueHome {
                project: s(PROJECT),
                id: s("T-1"),
                to: shelbi_app::issue_home::IssueHomeTarget::Tracker,
            },
        ),
        (
            CommandKind::MoveIssueHome {
                id: s("ENG-4"),
                to: shelbi_app::issue_home::IssueHomeTarget::Local,
            },
            Mutation::MoveIssueHome {
                project: s(PROJECT),
                id: s("ENG-4"),
                to: shelbi_app::issue_home::IssueHomeTarget::Local,
            },
        ),
    ] {
        let mut sc = Scenario::new();
        let effect = kind.effect_with_project(PROJECT);
        assert_eq!(effect, Effect::Mutate(mutation.clone()), "{kind:?}");
        sc.run(effect).unwrap();
        assert_eq!(sc.last(), &Performed::Mutation(mutation), "{kind:?}");
        // Not in the palette or the menus: no registry id parses to them.
        assert!(CommandRegistry::new()
            .commands(&fixture())
            .iter()
            .all(|c| c.kind() != &kind));
    }
}
