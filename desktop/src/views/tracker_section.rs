//! Settings ▸ Issues (`linear-settings-ui`, redrawn by `settings-redesign`
//! c09), over the shared [`TrackerForm`] the TUI's Issues page draws too.
//! The section draws the whole page on the Settings scaffold
//! ([`super::settings_ui`]); [`super::issues_settings`] reads the project
//! and hands it in.
//!
//! ```text
//!  My project                                                         ⋯
//!  Issues                                                [Guided setup…]
//!
//!  Tracker
//!  ┌──────────────────────────────────────────────────────────────┐
//!  │ (●) ▤  Local board                                           │  full-width
//!  │        Markdown files on this Mac.                           │  cards, one
//!  └──────────────────────────────────────────────────────────────┘  under another
//!  ┌──────────────────────────────────────────────────────────────┐
//!  │ ( )   GitHub Issues                                         │
//!  │        Issues in a GitHub repository.                        │
//!  └──────────────────────────────────────────────────────────────┘
//!  ┌──────────────────────────────────────────────────────────────┐
//!  │ ( ) ◩  Linear                                                │
//!  │        Issues in a Linear team.                              │
//!  └──────────────────────────────────────────────────────────────┘
//!
//!  Connection                     (GitHub: Repository; Linear: Account,
//!  ┌──────────────────────────────  Team, Project, Label, Assignee, and
//!  │ Repository      [ jlong/shelbi ]   the scope sentence as its footnote)
//!  └──────────────────────────────
//!
//!  Agent rules                    (an external tracker only)
//!  ┌──────────────────────────────────────────────────────────────┐
//!  │ Require review before work starts                       ( ●) │
//!  │ Only issues assigned to me                              (● ) │
//!  └──────────────────────────────────────────────────────────────┘
//!  ════════════════════════════════════════════════════════════════  form bar, while
//!   Unsaved changes                              [Cancel] [Connect]    the draft differs
//! ```
//!
//! Nothing is written until the form bar's action (Connect, Save for the
//! same board's new filters or rules, Use local board): the connection runs
//! off the UI thread through the section's [`TrackerService`] (this
//! machine's, or the far daemon's for a project on another one), and the
//! page reads the project again when it lands ([`TrackerEvent::Connected`]).
//! Its outcome shows as a callout under the header. A switch refused
//! because the current board has issues shows the refusal's migrate hint
//! there and offers Switch anyway in the bar.

use std::path::PathBuf;

use gpui::{
    deferred, div, prelude::*, px, AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    Focusable, MouseDownEvent, Role, ScrollHandle, SharedString, Subscription, Window,
};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use shelbi_app::linear_setup::{LinearRequest, TEAM_REQUIRED};
use shelbi_app::new_project::{self as np, Tracker};
use shelbi_app::settings::tracker::{
    self as tr, choice_body, choice_title, OutcomeTone, TrackerForm, TrackerService, CHOICES, CONNECTING,
};
use shelbi_app::settings::SettingsPage;
use shelbi_app::source::ProjectHandle;
use shelbi_app::tracker_connect::rules_copy;
use shelbi_app::tracker_connect::starter::{self, StarterKind};
use shelbi_core::IssueTrackerConfig;

mod board_rules;

use super::linear_fields::{self, LinearSelects, LinearUi, Pick};
use super::settings_ui::{self as ui, CalloutTone};
use crate::assets::{icons, Icon};
use crate::elements::controls;
use crate::elements::option_list::{option_list, OptionItem};
use crate::elements::placed::placed;
use crate::elements::select::SelectEvent;
use crate::theme::style::{self, ButtonKind, ButtonSize};
use crate::theme::Theme;

/// The header ⋯ menu's width (the table's row menus').
const MENU_W: f32 = 200.0;
/// The header ⋯ menu's gap under its button.
const MENU_GAP: f32 = 4.0;

/// The tracker service for `handle`'s project: this machine's, or its far
/// daemon's.
pub fn tracker_service(handle: &ProjectHandle) -> TrackerService {
    let service = if handle.link.is_remote() {
        TrackerService::far(&handle.link)
    } else {
        shelbi_orchestrator::tracker_connect::local_service(handle.name())
    };
    // A test's page counts its board rules over canned issues, never `gh`.
    #[cfg(test)]
    let service = TrackerService {
        rules: std::sync::Arc::new(shelbi_app::settings::board_rules::fixture::answer),
        ..service
    };
    service
}

/// What the section asks of the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackerEvent {
    /// A connection was written: read the project again.
    Connected,
    /// The project's settings didn't read: read them again.
    Retry,
    /// Guided setup…: open the Connect to Issue Tracker window.
    GuidedSetup,
    /// The ⋯ menu's Open {file}: open the project's YAML in an editor.
    OpenFile,
}

/// What the page knows about the project, for the header.
#[derive(Debug, Clone, Default)]
pub struct PageInfo {
    /// "My project", or "My project · devbox" for a remote one.
    pub eyebrow: String,
    /// The project's YAML, once read (the ⋯ menu's Open item).
    pub file: Option<PathBuf>,
    /// Why the project's settings didn't read.
    pub unreadable: Option<String>,
    /// Why the project's YAML didn't open in an editor.
    pub open_error: Option<String>,
}

impl PageInfo {
    /// The YAML's file name ("my-project.yaml").
    pub fn file_name(&self) -> Option<String> {
        let file = self.file.as_ref()?;
        Some(file.file_name().map_or_else(|| file.display().to_string(), |n| n.to_string_lossy().into_owned()))
    }
}

/// A board's option card id.
pub fn choice_selector(tracker: Tracker) -> &'static str {
    match tracker {
        Tracker::FileSystem => "tracker-choice-local",
        Tracker::Github => "tracker-choice-github",
        Tracker::Linear => "tracker-choice-linear",
    }
}

/// A board's icon on its card (the local board's is the Issues page's own).
fn choice_icon(tracker: Tracker) -> Icon {
    match tracker {
        Tracker::FileSystem => icons::RECTANGLE_STACK,
        Tracker::Github => icons::GITHUB,
        Tracker::Linear => icons::LINEAR,
    }
}

/// The tracker section: the Issues page.
pub struct TrackerSection {
    form: TrackerForm,
    service: TrackerService,
    linear: LinearUi,
    selects: LinearSelects,
    repo_input: Entity<InputState>,
    /// The starter board rule's label, and its options' keyboard focus.
    label_input: Entity<InputState>,
    starter_focus: FocusHandle,
    choices_focus: FocusHandle,
    /// The agent rules' rows: review, assigned only.
    rule_focus: [FocusHandle; 2],
    skeleton: Entity<ui::Skeleton>,
    page: PageInfo,
    menu_open: bool,
    menu_anchor: style::Anchor,
    scroll: ScrollHandle,
    /// The Board rules card ([`board_rules`]).
    board: board_rules::BoardRulesUi,
    /// The machine a far project lives on (Grant access runs there).
    host: Option<String>,
    /// A confirm dialog's keyboard focus.
    dialog_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TrackerEvent> for TrackerSection {}

impl TrackerSection {
    pub fn new(service: TrackerService, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let linear = LinearUi::new(window, cx);
        let label_input = cx.new(|cx| InputState::new(window, cx).placeholder("a label's name"));
        let selects = LinearSelects::new(cx);
        let repo_input = cx.new(|cx| InputState::new(window, cx).placeholder("owner/repo"));
        let mut subscriptions = vec![
            cx.subscribe_in(&repo_input, window, |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    this.form.set_repo(&text);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.connect(false, window, cx),
                _ => {}
            }),
            cx.subscribe_in(&label_input, window, |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    this.form.set_starter_label(&text);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.connect(false, window, cx),
                _ => {}
            }),
            cx.subscribe_in(&linear.key_input, window, |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    this.form.set_key_input(&text);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.msg(linear_fields::Msg::Verify, window, cx),
                _ => {}
            }),
        ];
        for (pick, select) in selects.all() {
            subscriptions.push(cx.subscribe_in(&select, window, move |this, _, event: &SelectEvent, window, cx| {
                if let SelectEvent::Picked(ix) = event {
                    if let Some(msg) = this.selects.msg(pick, *ix) {
                        this.msg(msg, window, cx);
                    }
                }
            }));
        }
        TrackerSection {
            form: TrackerForm::default(),
            service,
            linear,
            selects,
            repo_input,
            label_input,
            starter_focus: cx.focus_handle().tab_stop(true),
            choices_focus: cx.focus_handle().tab_stop(true),
            rule_focus: [cx.focus_handle().tab_stop(true), cx.focus_handle().tab_stop(true)],
            skeleton: cx.new(ui::Skeleton::new),
            page: PageInfo::default(),
            menu_open: false,
            menu_anchor: Default::default(),
            scroll: ScrollHandle::new(),
            board: Default::default(),
            host: None,
            dialog_focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    /// The section's state (tests and the visual check).
    #[cfg(any(test, feature = "visual-check"))]
    pub fn form(&self) -> &TrackerForm {
        &self.form
    }

    /// Swap the tracker service (a test's or the visual check's canned one).
    #[cfg(any(test, feature = "visual-check"))]
    pub fn set_service(&mut self, service: TrackerService) {
        self.service = service;
    }

    /// Type `text` into the GitHub repo field (the visual check's draft).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_type_repo(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.to_string();
        self.repo_input.update(cx, |s, cx| s.set_value(text.clone(), window, cx));
        self.form.set_repo(&text);
        cx.notify();
    }

    /// The page's scroll, which the window's scrolling keys move.
    pub fn scroll(&self) -> &ScrollHandle {
        &self.scroll
    }

    /// Show the page scrolled so the Board rules card leads (the visual
    /// check's frames): past the tracker cards and the connection.
    #[cfg(feature = "visual-check")]
    pub fn offscreen_scroll_to_board(&mut self, cx: &mut Context<Self>) {
        let max = self.scroll.max_offset();
        self.scroll.set_offset(gpui::point(px(0.0), -max.y.min(px(330.0))));
        cx.notify();
    }

    /// Show the page scrolled to its end (the visual check's frames).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_scroll_to_end(&mut self, cx: &mut Context<Self>) {
        let max = self.scroll.max_offset();
        self.scroll.set_offset(gpui::point(px(0.0), -max.y));
        cx.notify();
    }

    /// What the page knows about the project (its header's eyebrow, file
    /// and read failure).
    pub fn set_page(&mut self, page: PageInfo, cx: &mut Context<Self>) {
        self.page = page;
        cx.notify();
    }

    pub fn page(&self) -> &PageInfo {
        &self.page
    }

    /// The YAML didn't open in an editor (`None` clears it).
    pub fn set_open_error(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        self.page.open_error = error;
        cx.notify();
    }

    /// The machine a far project lives on.
    pub fn set_host(&mut self, host: Option<String>) {
        self.host = host;
    }

    /// The project's connection was read (or read again).
    pub fn load(&mut self, cfg: &IssueTrackerConfig, window: &mut Window, cx: &mut Context<Self>) {
        self.form.load(cfg);
        self.board.list.load(cfg);
        self.run_board(window, cx);
        self.after_change(window, cx);
    }

    fn after_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let repo = self.form.issues().repo().to_string();
        if self.repo_input.read(cx).value() != repo.as_str() {
            self.repo_input.update(cx, |s, cx| s.set_value(repo, window, cx));
        }
        let label = self.form.starter().label().to_string();
        if self.label_input.read(cx).value() != label.as_str() {
            self.label_input.update(cx, |s, cx| s.set_value(label, window, cx));
        }
        let key = self.form.linear().key_input().to_string();
        self.linear.sync_key(&key, window, cx);
        self.run_linear(window, cx);
        let team_invalid = self.form.tracker() == Tracker::Linear && self.form.field_error().is_some();
        self.selects.sync(self.form.linear(), self.form.editable(), team_invalid, cx);
        cx.notify();
    }

    /// Run the Linear reads the choice has due off the UI thread, each
    /// answer back to the form.
    fn run_linear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while let Some(request) = self.form.linear_due() {
            self.spawn_linear(request, window, cx);
        }
        if let Some(request) = self.form.github_due() {
            let github = self.service.github.clone();
            let task = cx.background_executor().spawn(async move { github(request) });
            cx.spawn_in(window, async move |this, cx| {
                let answer = task.await;
                this.update_in(cx, |this, _, cx| {
                    this.form.github_answer(answer);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    /// Flip an agent rule (a click on its row, or Space).
    pub fn toggle_rule(&mut self, assigned_only: bool, cx: &mut Context<Self>) {
        if assigned_only {
            self.form.toggle_assigned_only();
        } else {
            self.form.toggle_require_review();
        }
        cx.notify();
    }

    fn spawn_linear(&mut self, request: LinearRequest, window: &mut Window, cx: &mut Context<Self>) {
        let linear = self.service.linear.clone();
        let task = cx.background_executor().spawn(async move { linear(request) });
        cx.spawn_in(window, async move |this, cx| {
            let answer = task.await;
            this.update_in(cx, |this, window, cx| {
                this.form.linear_answer(answer);
                this.after_change(window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Pick a board.
    pub fn select(&mut self, tracker: Tracker, window: &mut Window, cx: &mut Context<Self>) {
        self.form.select(tracker);
        self.after_change(window, cx);
    }

    /// A click in the Linear fields.
    pub fn msg(&mut self, msg: linear_fields::Msg, window: &mut Window, cx: &mut Context<Self>) {
        use linear_fields::Msg;
        match msg {
            Msg::Verify => {
                self.form.submit_key();
            }
            Msg::ChangeKey => {
                self.form.change_key();
                let focus = self.linear.key_input.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
            }
            Msg::CancelChangeKey => self.form.cancel_change_key(),
            Msg::Retry => self.form.retry_linear(),
            Msg::Team(team) => self.form.select_team(&team),
            Msg::Filter(filter, value) => self.form.select_filter(filter, Some(&value)),
        }
        self.after_change(window, cx);
    }

    /// Connect (or Save); `force` is Switch anyway.
    pub fn connect(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self.form.submit(force) else {
            self.after_change(window, cx);
            return;
        };
        let connect = self.service.connect.clone();
        let task = cx.background_executor().spawn(async move { connect(request) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                let ok = result.is_ok();
                this.form.connected(result);
                if ok {
                    cx.emit(TrackerEvent::Connected);
                }
                this.after_change(window, cx);
            })
            .ok();
        })
        .detach();
        self.after_change(window, cx);
    }

    pub fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form.cancel();
        self.after_change(window, cx);
    }

    /// Why the form bar's action can't run yet, as its tooltip.
    fn blocked(&self) -> Option<&'static str> {
        let f = &self.form;
        if f.tracker() != Tracker::Linear {
            return None;
        }
        if f.linear().needs_key() {
            Some(linear_fields::copy::KEY_FIRST_SENTENCE)
        } else if f.linear().busy() {
            Some(linear_fields::copy::CHECKING)
        } else if f.wanted().is_none() {
            Some(TEAM_REQUIRED)
        } else {
            None
        }
    }

    /// The Tracker section: the three boards as option cards, stacked
    /// full width so each description keeps to one line.
    fn trackers(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let content = if !self.form.loaded() && self.page.unreadable.is_none() {
            // Still reading: the skeleton, once the read has taken 150ms.
            self.skeleton.clone().into_any_element()
        } else {
            // Nothing picked while the project's settings don't read.
            let selected = if self.form.loaded() {
                CHOICES.iter().position(|t| *t == self.form.tracker()).unwrap_or(0)
            } else {
                CHOICES.len()
            };
            let options = CHOICES
                .iter()
                .map(|&t| {
                    OptionItem::new(choice_title(t))
                        .description(choice_body(t))
                        .icon(choice_icon(t))
                        .id(choice_selector(t))
                })
                .collect();
            let this = cx.entity().downgrade();
            option_list("tracker-choices", options, selected, theme)
                .focus(&self.choices_focus)
                .disabled(!self.form.editable())
                .on_select(move |ix, window, cx| {
                    let _ = this.update(cx, |this, cx| this.select(CHOICES[ix], window, cx));
                })
                .into_any_element()
        };
        ui::section("tracker-trackers", theme)
            .title(tr::TITLE)
            .child(
                div()
                    .id("tracker-choices-group")
                    .role(Role::RadioGroup)
                    .aria_label(tr::TITLE)
                    .relative()
                    .w_full()
                    .child(content),
            )
            .into_any_element()
    }

    /// The GitHub connection's one row: the repository.
    fn repo_row(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.repo_input.read(cx).focus_handle(cx).is_focused(window);
        let error = self.form.field_error();
        let input = div().flex_1().min_w_0().child(controls::mono(
            Input::new(&self.repo_input).appearance(false).h_full().px_0().text_color(theme.form_text),
        ));
        let field = if error.is_some() {
            controls::invalid_field(input, focused, theme)
        } else {
            controls::field(input, focused, theme)
        }
        .w(px(controls::FIELD_W))
        .debug_selector(|| "tracker-github-repo".into());
        ui::row_inline("tracker-github-repo-row", tr::REPO_LABEL, theme)
            .description(np::GITHUB_NEEDS)
            .control(field)
            .error(error.map(str::to_string))
    }

    /// The Connection section: the chosen tracker's fields (none for the
    /// local board).
    fn connection(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.form.loaded() {
            return None;
        }
        let section = ui::section("tracker-connection", theme).title(tr::CONNECTION_TITLE);
        match self.form.tracker() {
            Tracker::FileSystem => None,
            Tracker::Github => Some(
                section
                    .child(ui::card("tracker-github", theme).child(self.repo_row(theme, window, cx)))
                    .into_any_element(),
            ),
            Tracker::Linear => {
                let rows = linear_fields::settings_rows(
                    self.form.linear(),
                    &self.linear,
                    &self.selects,
                    self.form.field_error(),
                    self.form.editable(),
                    linear_fields::Handlers {
                        msg: |this: &mut Self, msg, window, cx| this.msg(msg, window, cx),
                        menu: |_: &mut Self, _: Option<Pick>, _| {},
                    },
                    theme,
                    window,
                    cx,
                );
                let section = section.child(ui::card("tracker-linear", theme).children(rows));
                let section = match self.form.scope_line() {
                    Some(scope) => section.footnote_element(
                        ui::footnote(scope, theme).debug_selector(|| "tracker-linear-scope".into()),
                    ),
                    None => section,
                };
                Some(section.into_any_element())
            }
        }
    }

    /// The board rule a new connection starts with (while the tracker picked
    /// isn't the project's yet; then Board rules takes over): its options,
    /// and the label's field under Labelled.
    fn starter(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.form.shows_starter() {
            return None;
        }
        let picked = self.form.starter().kind();
        let selected = StarterKind::ALL.iter().position(|k| *k == picked).unwrap_or(0);
        let options = StarterKind::ALL
            .into_iter()
            .map(|kind| OptionItem::new(self.form.starter_title(kind)).id(super::tracker_steps::starter_id(kind)))
            .collect();
        let this = cx.entity().downgrade();
        let list = option_list("tracker-starter", options, selected, theme)
            .focus(&self.starter_focus)
            .disabled(!self.form.editable())
            .on_select(move |ix, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.form.select_starter(StarterKind::ALL[ix]);
                    this.after_change(window, cx);
                });
            });
        let label = (picked == StarterKind::Labelled).then(|| {
            let focused = self.label_input.read(cx).focus_handle(cx).is_focused(window);
            let error = self.form.starter_error();
            let input = div()
                .flex_1()
                .min_w_0()
                .child(Input::new(&self.label_input).appearance(false).h_full().px_0().text_color(theme.form_text));
            let field = if error.is_some() {
                controls::invalid_field(input, focused, theme)
            } else {
                controls::field(input, focused, theme)
            }
            .w(px(controls::FIELD_W))
            .debug_selector(|| "tracker-starter-label".into());
            ui::card("tracker-starter-label-card", theme).child(
                ui::row_inline("tracker-starter-label-row", starter::LABEL_FIELD, theme)
                    .control(field)
                    .error(error.map(str::to_string)),
            )
        });
        let group = div()
            .id("tracker-starter-group")
            .role(Role::RadioGroup)
            .aria_label(starter::HEADING)
            .relative()
            .w_full()
            .child(list);
        Some(
            ui::section("tracker-starter", theme)
                .title(starter::HEADING)
                .child(group)
                .children(label)
                .footnote_element(ui::footnote(starter::SETTINGS_NOTE, theme))
                .into_any_element(),
        )
    }

    /// The Agent rules section: a switch each (an external tracker only).
    fn rules(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.form.loaded() || !self.form.shows_rules() {
            return None;
        }
        let rules = self.form.rules();
        let editable = self.form.editable();
        let assigned_help = self.form.assigned_help();
        let rows = [
            ("tracker-rule-review", rules_copy::REVIEW_TITLE, rules_copy::REVIEW_HELP.to_string(), rules.require_review, false),
            ("tracker-rule-assigned", rules_copy::ASSIGNED_TITLE, assigned_help, rules.assigned_only, true),
        ];
        let rows: Vec<AnyElement> = rows
            .into_iter()
            .zip(self.rule_focus.iter())
            .map(|((id, title, help, on, assigned_only), focus)| {
                let switch = controls::settings_switch(id, on, focus.is_focused(window), Some(id.into()), theme);
                let content = ui::row_inline(format!("{id}-row"), title, theme)
                    .description(help)
                    .control(switch)
                    .disabled(!editable);
                let this = cx.entity().downgrade();
                controls::toggle_row(id, focus, !editable, content, move |_, cx| {
                    let _ = this.update(cx, |this, cx| this.toggle_rule(assigned_only, cx));
                })
                .role(Role::Switch)
                .aria_label(title)
                .aria_selected(on)
                .into_any_element()
            })
            .collect();
        Some(
            ui::section("tracker-rules-section", theme)
                .title(tr::RULES_TITLE)
                .child(ui::card("tracker-rules", theme).children(rows))
                .into_any_element(),
        )
    }

    /// The header's ⋯ button and, while open, its menu: Open {file}.
    fn menu(&self, file: String, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let button = ui::menu_button("settings-issues-menu", self.menu_open, theme).on_click(cx.listener(
            |this, _: &ClickEvent, _, cx| {
                this.menu_open = !this.menu_open;
                cx.notify();
            },
        ));
        let menu = self.menu_open.then(|| {
            let item = style::menu_item("settings-issues-open-file", false, theme)
                .child(div().flex_1().min_w_0().truncate().child(format!("Open {file}")))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.menu_open = false;
                    cx.emit(TrackerEvent::OpenFile);
                    cx.notify();
                }));
            let panel = style::menu_panel("settings-issues-menu-panel", MENU_W, theme).child(item);
            deferred(
                placed(&self.menu_anchor, panel)
                    .gap(MENU_GAP)
                    .align_right()
                    .on_dismiss(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.menu_open = false;
                        cx.notify();
                    })),
            )
            .with_priority(1)
        });
        div()
            .relative()
            .child(button)
            .child(style::anchor_probe(&self.menu_anchor))
            .children(menu)
            .into_any_element()
    }

    /// The callouts under the header: the project's settings didn't read,
    /// its YAML didn't open, the last connection's refusal or outcome.
    fn callouts(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if let Some(e) = &self.page.unreadable {
            let retry = style::button("issues-settings-retry", "Retry", ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(TrackerEvent::Retry)));
            out.push(
                ui::callout("issues-settings-unreadable", CalloutTone::Error, tr::UNREADABLE, theme)
                    .detail(e.clone())
                    .action(retry)
                    .into_any_element(),
            );
        }
        if let Some(e) = &self.page.open_error {
            let file = self.page.file_name().unwrap_or_else(|| "the project's settings".into());
            out.push(
                ui::callout("issues-settings-open-error", CalloutTone::Error, format!("Couldn't open {file}."), theme)
                    .detail(e.clone())
                    .into_any_element(),
            );
        }
        if let Some(refusal) = self.form.refusal() {
            out.push(ui::callout("tracker-error", CalloutTone::Error, refusal, theme).into_any_element());
        }
        if let Some(outcome) = self.form.outcome() {
            let tone = match outcome.tone {
                OutcomeTone::Success => CalloutTone::Success,
                OutcomeTone::Warning => CalloutTone::Warning,
            };
            let callout = ui::callout("tracker-status", tone, outcome.message, theme);
            let callout = match outcome.detail {
                Some(detail) => callout.detail(detail),
                None => callout,
            };
            out.push(callout.into_any_element());
        }
        out
    }

    /// The form bar, while the draft differs from the project (or its
    /// connection runs).
    fn form_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<ui::FormBar> {
        let f = &self.form;
        if !f.dirty() && !f.connecting() {
            return None;
        }
        let (cancel, action, force) = (cx.entity().downgrade(), cx.entity().downgrade(), cx.entity().downgrade());
        let switch = f.offers_force().then_some(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            let _ = force.update(cx, |this, cx| this.connect(true, window, cx));
        });
        Some(
            ui::form_bar("tracker", f.primary_label(), theme)
                .on_cancel(move |_, window, cx| {
                    let _ = cancel.update(cx, |this, cx| this.cancel(window, cx));
                })
                .on_action(move |_, window, cx| {
                    let _ = action.update(cx, |this, cx| this.connect(false, window, cx));
                })
                .switch_anyway(switch)
                .action_disabled(self.blocked())
                .busy(f.connecting().then_some(CONNECTING)),
        )
    }
}

impl Render for TrackerSection {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        let guided = style::button("issues-settings-guided", tr::GUIDED_SETUP, ButtonKind::Secondary, ButtonSize::Small, false, &theme)
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(TrackerEvent::GuidedSetup)));
        let mut page = ui::page("settings-issues", SharedString::from(self.page.eyebrow.clone()), SettingsPage::Issues.label(), &theme)
            .action(guided)
            .track_scroll(&self.scroll);
        if let Some(file) = self.page.file_name() {
            page = page.menu(self.menu(file, &theme, cx));
        }
        for callout in self.callouts(&theme, cx) {
            page = page.callout(callout);
        }
        let page = page
            .child(self.trackers(&theme, cx))
            .children(self.connection(&theme, window, cx))
            .children(self.starter(&theme, window, cx))
            .children(self.board_section(&theme, window, cx))
            .children(self.rules(&theme, window, cx));
        let bar = self.form_bar(&theme, cx);
        let overlay = self.board_overlay(&theme, cx);
        div()
            .id("tracker-section")
            .debug_selector(|| "tracker-section".into())
            .role(Role::Group)
            .aria_label(SettingsPage::Issues.label())
            .relative()
            .size_full()
            .child(ui::with_form_bar(page, bar))
            .children(overlay)
    }
}
