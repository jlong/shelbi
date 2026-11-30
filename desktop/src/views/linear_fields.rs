//! The Linear connection's fields as the desktop draws them, over
//! `shelbi_app::linear_setup::LinearChoice`, in two layouts.
//!
//! Settings ▸ Issues' Connection card ([`settings_rows`], for
//! `views/tracker_section.rs`): inline setting rows, each picker a Select
//! ([`LinearSelects`]).
//!
//! ```text
//!  Account                                  ● Ada Lovelace     [Change key]
//!  Team                                          [ Engineering          ⇅ ]
//!  Project                                       [ Any                  ⇅ ]
//!  Label                                         [ Any                  ⇅ ]
//!  Assignee                                      [ Me                   ⇅ ]
//! ```
//!
//! With no working key the Account row stacks: what to do, the masked key
//! field with Verify (and Cancel while changing a key), and where to make a
//! key. Team and the filters wait, disabled, until a key works; the filters
//! show once a team is picked.
//!
//! Connect to an Issue tracker's "Choose your Linear project" step
//! (`views/tracker_steps.rs`, also the new-project wizard's) lays the same pickers out its own way
//! ([`connect_fields`]): the key's Workspace (read-only), Team as
//! `Name · KEY`, and Project from "Any project", stacked at the frame's
//! width, with no label or assignee filter. Its key entry is its own Add API
//! key step.
//!
//! The host keeps the choice, the key field and which picker is open
//! ([`LinearUi`]), and hands in what a click does ([`Handlers`]); it runs
//! the reads the choice asks for (`LinearChoice::due`) itself.

use gpui::{div, prelude::*, px, AnyElement, App, ClickEvent, Context, Div, Entity, Focusable, SharedString, Window};
use gpui_kit::component::input::{Input, InputState};
use shelbi_app::linear_setup::{
    Filter, KeyState, LinearChoice, Loadable, PickOption, CHOOSE_TEAM, KEY_PLACEHOLDER, LOADING, PROJECT_LABEL,
    TEAM_LABEL, VERIFY,
};
use shelbi_app::tracker_connect::flow::{ANY_PROJECT, WORKSPACE_LABEL};

use super::harness_picker::picker_button;
use super::settings_ui as ui;
use super::workflow_editor::{dropdown, footnote};
use crate::elements::controls;
use crate::elements::select::{Select, SelectGroup, SelectOption};
use crate::elements::spinner;
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// Settings ▸ Issues' words for the Linear connection. The TUI and the
/// Connect window keep the shared `linear_setup` ones.
pub mod copy {
    pub const ACCOUNT: &str = "Account";
    /// The account while the stored key is checked.
    pub const CHECKING: &str = "Checking key…";
    /// The account when Linear didn't say whose the key is.
    pub const CONNECTED: &str = "Connected";
    pub const CHANGE_KEY: &str = "Change key";
    /// The key row with no working key, and while changing one.
    pub const NOT_CONNECTED: &str = "Paste a personal API key to connect.";
    pub const CHANGING: &str = "The current key stays until the new one is verified.";
    /// Where to make a key, under the key field.
    pub const KEY_HELP: &str = "Create one in Linear under Settings ▸ Account ▸ Security & access.";
    pub const VERIFYING: &str = "Verifying…";
    pub const CANCEL: &str = "Cancel";
    /// The teams' read failed (the error follows it).
    pub const TEAMS_FAILED: &str = "Couldn't load the teams.";
    pub const TRY_AGAIN: &str = "Try again";
    /// The form bar's action waits for a working key (its tooltip).
    pub const KEY_FIRST_SENTENCE: &str = "Verify an API key first.";
}

/// The account's status dot.
const DOT: f32 = 6.0;
/// The account's name, at most (the button after it keeps the row's
/// control within an inline row's 320).
const ACCOUNT_NAME_MAX_W: f32 = 200.0;
/// The key field and its buttons, at most (a stacked row's control).
const KEY_ROW_MAX_W: f32 = 440.0;
/// A Select's menu, at least (team names and members' emails run long).
const MENU_MIN_W: f32 = 280.0;


/// A picker that can be open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Team,
    Filter(Filter),
}

/// What a click asks of the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    /// Verify (or Enter in the key field): check the pasted key and store it.
    Verify,
    ChangeKey,
    CancelChangeKey,
    /// Ask Linear again for the lists whose read failed.
    Retry,
    /// A team row (its value).
    Team(String),
    /// A filter row (its value; empty: no filter).
    Filter(Filter, String),
}

/// Whose fields these are: their element ids and test selectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    Settings,
    /// Connect to an Issue tracker's Choose your Linear project step.
    Connect,
}

impl Host {
    fn prefix(self) -> &'static str {
        match self {
            Host::Settings => "tracker-linear",
            Host::Connect => "tracker-connect-linear",
        }
    }

    /// A picker's id (and its menu's, with `-menu`).
    pub fn pick_id(self, pick: Pick) -> &'static str {
        match (self, pick) {
            (Host::Settings, Pick::Team) => "tracker-linear-team",
            (Host::Settings, Pick::Filter(Filter::Project)) => "tracker-linear-project",
            (Host::Settings, Pick::Filter(Filter::Label)) => "tracker-linear-label",
            (Host::Settings, Pick::Filter(Filter::Assignee)) => "tracker-linear-assignee",
            (Host::Connect, Pick::Team) => "tracker-connect-linear-team",
            (Host::Connect, Pick::Filter(Filter::Project)) => "tracker-connect-linear-project",
            (Host::Connect, Pick::Filter(Filter::Label)) => "tracker-connect-linear-label",
            (Host::Connect, Pick::Filter(Filter::Assignee)) => "tracker-connect-linear-assignee",
        }
    }

    fn menu_id(self, pick: Pick) -> &'static str {
        match (self, pick) {
            (Host::Settings, Pick::Team) => "tracker-linear-team-menu",
            (Host::Settings, Pick::Filter(Filter::Project)) => "tracker-linear-project-menu",
            (Host::Settings, Pick::Filter(Filter::Label)) => "tracker-linear-label-menu",
            (Host::Settings, Pick::Filter(Filter::Assignee)) => "tracker-linear-assignee-menu",
            (Host::Connect, Pick::Team) => "tracker-connect-linear-team-menu",
            (Host::Connect, Pick::Filter(Filter::Project)) => "tracker-connect-linear-project-menu",
            (Host::Connect, Pick::Filter(Filter::Label)) => "tracker-connect-linear-label-menu",
            (Host::Connect, Pick::Filter(Filter::Assignee)) => "tracker-connect-linear-assignee-menu",
        }
    }

    fn id(self, what: &str) -> SharedString {
        format!("{}-{what}", self.prefix()).into()
    }
}

/// The host's half of the fields: the key field and the open picker.
pub struct LinearUi {
    /// The API key field (masked).
    pub key_input: Entity<InputState>,
    pub menu: Option<Pick>,
    pub anchor: style::Anchor,
}

impl LinearUi {
    pub fn new<V: 'static>(window: &mut Window, cx: &mut Context<V>) -> Self {
        Self::with_placeholder(KEY_PLACEHOLDER, window, cx)
    }

    /// The fields with the key field's own placeholder (Connect to an Issue
    /// tracker's Add API key step: `lin_api…`).
    pub fn with_placeholder<V: 'static>(placeholder: &'static str, window: &mut Window, cx: &mut Context<V>) -> Self {
        LinearUi {
            key_input: cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(placeholder)),
            menu: None,
            anchor: Default::default(),
        }
    }

    /// Show `text` in the key field when it holds something else (the
    /// choice cleared it after a login).
    pub fn sync_key(&self, text: &str, window: &mut Window, cx: &mut App) {
        if self.key_input.read(cx).value() != text {
            let text = text.to_string();
            self.key_input.update(cx, |s, cx| s.set_value(text, window, cx));
        }
    }

    /// Open `pick`'s menu, or close it when it's the one open.
    pub fn toggle(&mut self, pick: Pick) {
        self.menu = if self.menu == Some(pick) { None } else { Some(pick) };
    }
}

/// What the host does when the fields are used.
pub struct Handlers<V> {
    pub msg: fn(&mut V, Msg, &mut Window, &mut Context<V>),
    /// Open a picker's menu (`Some`, from its button) or close it.
    pub menu: fn(&mut V, Option<Pick>, &mut Context<V>),
}

impl<V> Clone for Handlers<V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<V> Copy for Handlers<V> {}

/// A field: its label over the control, then the help.
fn field(label: impl Into<SharedString>, control: impl IntoElement, help: Option<SharedString>, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .w_full()
        .child(div().type_style(Type::BaseMedium).text_color(theme.text_loud).child(label.into()))
        .child(control)
        .children(help.map(|h| footnote(h, theme)))
}

fn error_text(selector: SharedString, text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .debug_selector(move || selector.to_string())
        .type_style(Type::Small)
        .text_color(theme.error)
        .child(text.into())
}

/// The Choose your Linear project step's pickers, each `width` wide:
/// Workspace (the key's, read-only), Team (required, `Name · KEY`) and
/// Project ("Any project" first).
#[allow(clippy::too_many_arguments)]
pub fn connect_fields<V: 'static>(
    choice: &LinearChoice,
    ui: &LinearUi,
    enabled: bool,
    on: Handlers<V>,
    width: f32,
    theme: &Theme,
    cx: &mut Context<V>,
) -> Div {
    let host = Host::Connect;
    let (workspace, faded) = match choice.workspace() {
        Loadable::Loaded(name) => (name.clone(), false),
        Loadable::Failed(_) => ("Couldn't load".to_string(), true),
        Loadable::Idle | Loadable::Loading => (LOADING.to_string(), true),
    };
    let workspace = picker_button("tracker-connect-linear-workspace", workspace, None, false, theme)
        .aria_label(WORKSPACE_LABEL)
        .cursor_default()
        .when(faded, |d| d.opacity(0.6));

    // Team: `Name · KEY`.
    let team_row = |row: &PickOption| PickOption {
        label: match row.detail.as_deref().filter(|d| !d.is_empty()) {
            Some(name) => format!("{name} · {}", row.label),
            None => row.label.clone(),
        },
        detail: None,
        ..row.clone()
    };
    let teams = choice.teams();
    let picked = choice.team_option().map(team_row);
    let mut label = shown(teams, picked.as_ref(), CHOOSE_TEAM);
    if choice.needs_key() && teams.loaded().is_none() {
        label = (KEY_FIRST.to_string(), None);
    }
    let rows = teams.loaded().map(|rows| rows.iter().map(team_row).collect());
    let team = picker(host, Pick::Team, rows, picked, label, ui.menu == Some(Pick::Team), false, enabled, ui, on, width, theme, cx);
    let team_error = teams
        .error()
        .filter(|_| !choice.needs_key())
        .map(|e| error_text(host.id("teams-error"), format!("Couldn't load the teams: {e}"), theme));

    // Project: "Any project", then the team's.
    let project_row = |row: PickOption| {
        if row.value.is_empty() {
            PickOption { label: ANY_PROJECT.into(), ..row }
        } else {
            PickOption { detail: None, ..row }
        }
    };
    let list = choice.filter_options(Filter::Project);
    let picked = choice.filter_option(Filter::Project).map(project_row);
    let mut label = (shown(&list, picked.as_ref(), ANY_PROJECT).0, None);
    if picked.is_none() && list.loaded().is_some() {
        label = (choice.filter(Filter::Project).unwrap_or(ANY_PROJECT).to_string(), None);
    }
    let rows = list.loaded().map(|rows| rows.iter().cloned().map(project_row).collect());
    let pick = Pick::Filter(Filter::Project);
    let project = picker(host, pick, rows, picked, label, ui.menu == Some(pick), false, enabled, ui, on, width, theme, cx);
    let project_error =
        list.error().map(|e| error_text(SharedString::from(format!("{}-error", host.pick_id(pick))), e.to_string(), theme));
    let failed = teams.error().is_some() || list.error().is_some() || choice.workspace().error().is_some();

    div()
        .debug_selector(move || host.prefix().into())
        .flex()
        .flex_col()
        .gap(px(16.0))
        .w(px(width))
        .child(field(WORKSPACE_LABEL, workspace, None, theme).gap(px(8.0)))
        .child(field(TEAM_LABEL, team, None, theme).gap(px(8.0)).children(team_error))
        .child(field(PROJECT_LABEL, project, None, theme).gap(px(8.0)).children(project_error))
        .children((failed && !choice.needs_key()).then(|| retry(host, enabled, on, theme, cx)))
}

/// The team picker while there's no working key.
const KEY_FIRST: &str = "Verify an API key first";

/// What a picker's button shows for `list`'s state and the row picked.
fn shown(list: &Loadable<Vec<PickOption>>, picked: Option<&PickOption>, empty: &str) -> (String, Option<String>) {
    match (list, picked) {
        (_, Some(row)) => (row.label.clone(), row.detail.clone()),
        (Loadable::Loading, None) => (LOADING.to_string(), None),
        (Loadable::Failed(_), None) => ("Couldn't load".to_string(), None),
        _ => (empty.to_string(), None),
    }
}

/// A picker: its button, and its rows in a menu under it while open.
#[allow(clippy::too_many_arguments)]
fn picker<V: 'static>(
    host: Host,
    pick: Pick,
    rows: Option<Vec<PickOption>>,
    selected: Option<PickOption>,
    label: (String, Option<String>),
    open: bool,
    ring: bool,
    enabled: bool,
    ui: &LinearUi,
    on: Handlers<V>,
    width: f32,
    theme: &Theme,
    cx: &mut Context<V>,
) -> Div {
    let id = host.pick_id(pick);
    let button = picker_button(id, label.0, label.1, ring, theme).aria_label(match pick {
        Pick::Team => TEAM_LABEL,
        Pick::Filter(f) => f.label(),
    });
    let Some(rows) = rows.filter(|_| enabled) else {
        return div().w_full().child(button.opacity(0.4).cursor_default());
    };
    let (msg, menu) = (on.msg, on.menu);
    dropdown(
        open,
        &ui.anchor,
        host.menu_id(pick),
        button,
        move |cx| {
            let theme = *cx.global::<Theme>();
            rows.into_iter()
                .enumerate()
                .map(|(i, row)| {
                    let on_row = selected.as_ref() == Some(&row);
                    let value = row.value.clone();
                    style::menu_row(format!("{id}-{i}"), on_row, &theme)
                        .child(div().flex_1().min_w_0().truncate().child(row.label))
                        .children(row.detail.map(|d| {
                            div().flex_none().type_style(Type::Small).text_color(theme.muted).child(d)
                        }))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            menu(this, None, cx);
                            let m = match pick {
                                Pick::Team => Msg::Team(value.clone()),
                                Pick::Filter(f) => Msg::Filter(f, value.clone()),
                            };
                            msg(this, m, window, cx);
                        }))
                        .into_any_element()
                })
                .collect()
        },
        width,
        false,
        move |this: &mut V, cx| menu(this, Some(pick), cx),
        move |this: &mut V, cx| menu(this, None, cx),
        cx,
    )
    .w_full()
}


fn retry<V: 'static>(host: Host, enabled: bool, on: Handlers<V>, theme: &Theme, cx: &mut Context<V>) -> AnyElement {
    let msg = on.msg;
    if !enabled {
        return style::disabled_button(host.id("retry"), copy::TRY_AGAIN, ButtonKind::Secondary, ButtonSize::Small, theme)
            .into_any_element();
    }
    div()
        .flex()
        .child(
            style::button(host.id("retry"), copy::TRY_AGAIN, ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| msg(this, Msg::Retry, window, cx))),
        )
        .into_any_element()
}

// ---- Settings ▸ Issues ------------------------------------------------------

/// Settings ▸ Issues' four pickers, each a Select: Team, then the
/// Project, Label and Assignee filters. The host subscribes to each
/// ([`Self::all`]) and turns a pick into its [`Msg`] ([`Self::msg`]).
pub struct LinearSelects {
    team: Entity<Select>,
    filters: [Entity<Select>; 3],
    /// Each Select's option values in order (Team's, then the filters' in
    /// [`Filter::ALL`] order): a pick's index names one.
    values: [Vec<String>; 4],
}

impl LinearSelects {
    pub fn new<V: 'static>(cx: &mut Context<V>) -> Self {
        let host = Host::Settings;
        let select = |pick: Pick, cx: &mut Context<V>| {
            cx.new(|cx| {
                let mut s = Select::new(host.pick_id(pick), cx);
                s.set_menu_width(MENU_MIN_W, cx);
                s
            })
        };
        let team = select(Pick::Team, cx);
        let filters = Filter::ALL.map(|f| select(Pick::Filter(f), cx));
        LinearSelects { team, filters, values: Default::default() }
    }

    fn slot(pick: Pick) -> usize {
        match pick {
            Pick::Team => 0,
            Pick::Filter(f) => 1 + Filter::ALL.iter().position(|x| *x == f).unwrap_or(0),
        }
    }

    /// The Select for `pick`.
    pub fn get(&self, pick: Pick) -> &Entity<Select> {
        match pick {
            Pick::Team => &self.team,
            Pick::Filter(_) => &self.filters[Self::slot(pick) - 1],
        }
    }

    /// Every Select with its picker.
    pub fn all(&self) -> Vec<(Pick, Entity<Select>)> {
        let mut out = vec![(Pick::Team, self.team.clone())];
        out.extend(Filter::ALL.iter().map(|f| (Pick::Filter(*f), self.get(Pick::Filter(*f)).clone())));
        out
    }

    /// What picking option `ix` of `pick`'s Select asks.
    pub fn msg(&self, pick: Pick, ix: usize) -> Option<Msg> {
        let value = self.values[Self::slot(pick)].get(ix)?.clone();
        Some(match pick {
            Pick::Team => Msg::Team(value),
            Pick::Filter(f) => Msg::Filter(f, value),
        })
    }

    /// Show `choice` in the Selects: their options, picks and placeholders.
    /// `enabled` false holds every one (a connection running);
    /// `team_invalid` gives Team its error edge.
    pub fn sync(&mut self, choice: &LinearChoice, enabled: bool, team_invalid: bool, cx: &mut App) {
        // Team: its name, its key as the detail.
        let teams = choice.teams();
        let named = |row: &PickOption| PickOption {
            label: row.detail.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| row.label.clone()),
            detail: row.detail.as_deref().filter(|d| !d.is_empty()).map(|_| row.label.clone()),
            ..row.clone()
        };
        let rows: Option<Vec<PickOption>> = teams.loaded().map(|rows| rows.iter().map(named).collect());
        let picked = choice.team_option().map(named);
        let mut placeholder = shown(teams, None, CHOOSE_TEAM).0;
        if choice.needs_key() && teams.loaded().is_none() {
            placeholder = KEY_FIRST.to_string();
        }
        // A team the list doesn't name (typed by hand in the YAML).
        let typed = (picked.is_none() && rows.is_some() && !choice.team().is_empty()).then(|| choice.team().to_string());
        let shown_as = Shown { rows: rows.as_deref(), picked: picked.as_ref(), placeholder, typed };
        sync_one(&self.team, &mut self.values[0], shown_as, enabled, team_invalid, cx);

        for (i, f) in Filter::ALL.into_iter().enumerate() {
            let list = choice.filter_options(f);
            let picked = choice.filter_option(f);
            let placeholder = shown(&list, None, shelbi_app::linear_setup::ANY).0;
            let typed = (picked.is_none() && list.loaded().is_some())
                .then(|| choice.filter(f).unwrap_or(shelbi_app::linear_setup::ANY).to_string());
            let shown_as = Shown { rows: list.loaded().map(Vec::as_slice), picked: picked.as_ref(), placeholder, typed };
            sync_one(&self.filters[i], &mut self.values[i + 1], shown_as, enabled, false, cx);
        }
    }
}

/// What one Select shows.
struct Shown<'a> {
    rows: Option<&'a [PickOption]>,
    picked: Option<&'a PickOption>,
    /// With nothing picked (or nothing to pick from yet).
    placeholder: String,
    /// A value none of the rows names, shown as it is.
    typed: Option<String>,
}

fn sync_one(select: &Entity<Select>, values: &mut Vec<String>, shown: Shown, enabled: bool, invalid: bool, cx: &mut App) {
    let options: Vec<SelectOption> = shown
        .rows
        .unwrap_or_default()
        .iter()
        .map(|row| {
            let option = SelectOption::new(row.label.clone());
            match row.detail.clone().filter(|d| !d.is_empty()) {
                Some(detail) => option.detail(detail),
                None => option,
            }
        })
        .collect();
    *values = shown.rows.unwrap_or_default().iter().map(|r| r.value.clone()).collect();
    let selected = shown.picked.and_then(|p| shown.rows?.iter().position(|r| r == p));
    let takes = enabled && shown.rows.is_some();
    select.update(cx, |s, cx| {
        s.set_groups(vec![SelectGroup::new(options)], cx);
        s.set_selected(selected, cx);
        s.set_value(shown.typed.map(SelectOption::new), cx);
        s.set_placeholder(shown.placeholder, cx);
        s.set_enabled(takes, cx);
        s.set_invalid(invalid, cx);
    });
}

/// Settings ▸ Issues' Linear rows, for the Connection card: the account,
/// the team and, once one is picked, the three filters. `team_error` is
/// why the team is needed (the form's own "Choose a team."); `enabled`
/// false holds the buttons (a connection running).
#[allow(clippy::too_many_arguments)]
pub fn settings_rows<V: 'static>(
    choice: &LinearChoice,
    ui: &LinearUi,
    selects: &LinearSelects,
    team_error: Option<&str>,
    enabled: bool,
    on: Handlers<V>,
    theme: &Theme,
    window: &Window,
    cx: &mut Context<V>,
) -> Vec<AnyElement> {
    let mut rows = vec![settings_account(choice, ui, enabled, on, theme, window, cx)];
    let teams_failed = choice.teams().error().filter(|_| !choice.needs_key());
    let error = teams_failed.map(|e| format!("{} {e}", copy::TEAMS_FAILED)).or(team_error.map(str::to_string));
    rows.push(pick_row(Pick::Team, TEAM_LABEL, selects, error, teams_failed.is_some(), enabled, on, theme, cx));
    if choice.team_option().is_some() {
        for f in Filter::ALL {
            let error = choice.filter_options(f).error().map(str::to_string);
            let failed = error.is_some();
            rows.push(pick_row(Pick::Filter(f), f.label(), selects, error, failed, enabled, on, theme, cx));
        }
    }
    rows
}

/// A picker's inline row: its Select (with Try again before it while its
/// list failed to read) and the row's error line.
#[allow(clippy::too_many_arguments)]
fn pick_row<V: 'static>(
    pick: Pick,
    label: &'static str,
    selects: &LinearSelects,
    error: Option<String>,
    failed: bool,
    enabled: bool,
    on: Handlers<V>,
    theme: &Theme,
    cx: &mut Context<V>,
) -> AnyElement {
    let host = Host::Settings;
    let id = host.pick_id(pick);
    let control = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .children(failed.then(|| retry(host, enabled, on, theme, cx)))
        .child(div().debug_selector(move || id.into()).child(selects.get(pick).clone()));
    ui::row_inline(format!("{id}-row"), label, theme).control(control).error(error).into_any_element()
}

/// The account row: whose the working key is (and Change key), or, with no
/// working key, a stacked row with the key field and Verify.
#[allow(clippy::too_many_arguments)]
fn settings_account<V: 'static>(
    choice: &LinearChoice,
    ui: &LinearUi,
    enabled: bool,
    on: Handlers<V>,
    theme: &Theme,
    window: &Window,
    cx: &mut Context<V>,
) -> AnyElement {
    let host = Host::Settings;
    let msg = on.msg;
    if !choice.needs_key() {
        let (text, known) = match choice.key_state() {
            // The name alone ("Ada Lovelace", not "… <ada@example.com>"):
            // the assigned-only rule under it names the whole account.
            KeyState::Valid { viewer: Some(v) } => (v.split(" <").next().unwrap_or(v).trim().to_string(), true),
            KeyState::Valid { viewer: None } => (copy::CONNECTED.to_string(), true),
            _ => (copy::CHECKING.to_string(), false),
        };
        let change = (known && enabled).then(|| {
            style::button(host.id("change-key"), copy::CHANGE_KEY, ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| msg(this, Msg::ChangeKey, window, cx)))
        });
        let who = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .min_w_0()
            .max_w(px(ACCOUNT_NAME_MAX_W))
            .children(known.then(|| div().flex_none().size(px(DOT)).rounded_full().bg(theme.icon_green)))
            .child(
                div()
                    .debug_selector(move || format!("{}-account", host.prefix()))
                    .min_w_0()
                    .truncate()
                    .type_style(Type::Base)
                    .text_color(if known { theme.form_text } else { theme.muted })
                    .child(text),
            );
        let control = div().flex().flex_row().items_center().gap(px(12.0)).child(who).children(change);
        return ui::row_inline("tracker-linear-account-row", copy::ACCOUNT, theme).control(control).into_any_element();
    }

    let focused = ui.key_input.read(cx).focus_handle(cx).is_focused(window);
    let input = div().flex_1().min_w_0().child(controls::mono(
        Input::new(&ui.key_input).appearance(false).h_full().px_0().text_color(theme.form_text),
    ));
    let rejected = choice.key_error();
    let field = if rejected.is_some() {
        controls::invalid_field(input, focused, theme)
    } else {
        controls::field(input, focused, theme)
    }
    .debug_selector(move || format!("{}-key", host.prefix()))
    .flex_1()
    .min_w_0();
    let verify = if choice.logging_in() {
        let color = style::button_colors(ButtonKind::Secondary, theme).text;
        let spinner = spinner::spinner_sized(host.id("verify-spinner"), color, 16.0);
        style::pending_button(host.id("verify"), copy::VERIFYING, spinner, ButtonKind::Secondary, ButtonSize::Base, theme)
    } else if enabled {
        style::button(host.id("verify"), VERIFY, ButtonKind::Secondary, ButtonSize::Base, false, theme)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| msg(this, Msg::Verify, window, cx)))
    } else {
        style::disabled_button(host.id("verify"), VERIFY, ButtonKind::Secondary, ButtonSize::Base, theme)
    };
    let cancel = (choice.changing_key() && !choice.logging_in()).then(|| {
        style::button(host.id("cancel-key"), copy::CANCEL, ButtonKind::Ghost, ButtonSize::Base, false, theme)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| msg(this, Msg::CancelChangeKey, window, cx)))
    });
    let note = if choice.changing_key() { copy::CHANGING } else { copy::NOT_CONNECTED };
    let control = div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .w_full()
        .max_w(px(KEY_ROW_MAX_W))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .w_full()
                .child(field)
                .child(verify)
                .children(cancel),
        )
        .child(
            div()
                .debug_selector(move || format!("{}-key-help", host.prefix()))
                .type_style(Type::Small)
                .text_color(theme.muted)
                .child(copy::KEY_HELP),
        );
    ui::row_stacked("tracker-linear-key-row", copy::ACCOUNT, theme)
        .description(note)
        .error(rejected.map(str::to_string))
        .control(control)
        .into_any_element()
}
