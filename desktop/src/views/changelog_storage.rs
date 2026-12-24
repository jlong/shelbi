//! Where the Changelog is stored, drawn twice over the shared
//! [`StorageForm`] (`shelbi_app::changelog_storage`, which the TUI draws
//! too):
//!
//! - **Set up** (`changelog-setup`): the Changelog page of a project with no
//!   changelog yet, in place of the entries.
//! - **Settings** (`settings-changelog`): Settings ▸ Changelog, next to
//!   Documentation ([`ChangelogSettingsPage`]).
//!
//! ```text
//!  Where the changelog is stored
//!  ┌ (•) A branch of the repository ───────────────────────────────┐
//!  │     Kept on its own orphan branch, …                          │
//!  │     Branch  [ docs/changelog        ]                         │
//!  └───────────────────────────────────────────────────────────────┘
//!  ┌ ( ) A folder in the repository ───────────────────────────────┐
//!  │     Folder  [ changelog             ]                         │
//!  └───────────────────────────────────────────────────────────────┘
//!  ┌ ( ) Shelbi's project settings (this machine only) ────────────┐
//!  └───────────────────────────────────────────────────────────────┘
//!  42 entries will be moved to the new location.
//!                              [ Switch without moving ] [ Move ]
//! ```
//!
//! A click on a card (its field included) picks it; Return in a field
//! presses the main button. The hub where the project lives does the work
//! (through the window's link), off the UI thread; when it lands the view
//! emits [`StorageEvent::Applied`] and the Changelog reads its entries again.

use gpui::{
    div, prelude::*, px, AnyElement, ClickEvent, Context, Div, Entity, EventEmitter, Focusable, Role, ScrollHandle,
    Subscription, Window,
};
use gpui_kit::component::input::{InputEvent, InputState};
use shelbi_app::changelog_storage::{
    self as model, Ask, StorageDone, StorageForm, StorageReply, LOADING, MOVE, NOT_SET_UP, SETUP_BODY, SETUP_TITLE,
    SET_UP, SOURCES, STORAGE_TITLE, SWITCH, SWITCH_ONLY, TITLE, WORKING,
};
use shelbi_app::source::ProjectHandle;
use shelbi_core::ChangelogSource;

use super::properties::input_field;
use super::settings_ui as ui;
use super::workflow_editor::error_line;
use crate::elements::controls;
use crate::elements::option_list::{self, CARD_GAP, CARD_PAD_X, CARD_PAD_Y, CARD_RADIUS};
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// The set-up screen's inset and column.
const INSET: f32 = 40.0;
const COLUMN_W: f32 = 620.0;

/// An option's card's selector.
pub fn card_selector(source: ChangelogSource) -> &'static str {
    match source {
        ChangelogSource::Branch => "changelog-storage-branch",
        ChangelogSource::Folder => "changelog-storage-folder",
        ChangelogSource::State => "changelog-storage-state",
    }
}

/// An option's field's selector (its error line is `{field}-error`).
pub fn field_selector(source: ChangelogSource) -> &'static str {
    match source {
        ChangelogSource::Branch => "changelog-storage-branch-field",
        ChangelogSource::Folder => "changelog-storage-folder-field",
        ChangelogSource::State => "changelog-storage-state-field",
    }
}

/// Which screen draws the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageMode {
    /// The Changelog page's set-up screen.
    SetUp,
    /// Settings ▸ Changelog.
    Settings,
}

/// What the view tells its host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageEvent {
    /// The hub stored the changelog somewhere new: read it again.
    Applied,
}

/// The form's view. See the module docs.
pub struct ChangelogStorageView {
    mode: StorageMode,
    form: StorageForm,
    /// The branch's and the folder's fields.
    fields: [Entity<InputState>; 2],
    ask: Ask,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<StorageEvent> for ChangelogStorageView {}

impl ChangelogStorageView {
    /// The form, the hub asked where the changelog is at once (a test's
    /// asks nothing until [`Self::set_ask_for_test`]).
    pub fn new(mode: StorageMode, ask: Ask, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let form = StorageForm::new();
        let mut subscriptions = Vec::new();
        let fields = [ChangelogSource::Branch, ChangelogSource::Folder].map(|source| {
            let text = form.field(source).to_string();
            let input = cx.new(|cx| {
                let mut s = InputState::new(window, cx);
                s.set_value(text, window, cx);
                s
            });
            subscriptions.push(cx.subscribe_in(&input, window, move |this, input, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Change => {
                        let text = input.read(cx).value().to_string();
                        if this.form.field(source) != text {
                            this.form.set_field(source, text);
                            this.form.select(source);
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        let move_entries = this.form.entries_to_move() > 0;
                        this.apply(move_entries, window, cx);
                    }
                    _ => {}
                }
            }));
            input
        });
        let mut view = ChangelogStorageView {
            mode,
            form,
            fields,
            ask,
            _subscriptions: subscriptions,
        };
        if cfg!(test) {
            view.form.take_work();
        } else {
            view.run(window, cx);
        }
        view
    }

    /// Ask `ask` from now on, and read where the changelog is through it
    /// (a test's hub).
    #[cfg(test)]
    pub fn set_ask_for_test(&mut self, ask: Ask, window: &mut Window, cx: &mut Context<Self>) {
        self.ask = ask;
        self.form.reload();
        self.run(window, cx);
    }

    #[cfg(test)]
    pub fn form(&self) -> &StorageForm {
        &self.form
    }

    /// Ask the hub again (the page was shown again).
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form.reload();
        self.run(window, cx);
    }

    fn input(&self, source: ChangelogSource) -> Option<&Entity<InputState>> {
        match source {
            ChangelogSource::Branch => Some(&self.fields[0]),
            ChangelogSource::Folder => Some(&self.fields[1]),
            ChangelogSource::State => None,
        }
    }

    /// Put the fields on the form's text (after the hub's answer). A value
    /// set in code sends no Change.
    fn sync_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for source in [ChangelogSource::Branch, ChangelogSource::Folder] {
            let text = self.form.field(source).to_string();
            let input = self.input(source).expect("a field").clone();
            if input.read(cx).value() != text.as_str() {
                input.update(cx, |s, cx| s.set_value(text, window, cx));
            }
        }
    }

    pub fn choose(&mut self, source: ChangelogSource, window: &mut Window, cx: &mut Context<Self>) {
        self.form.select(source);
        if let Some(input) = self.input(source) {
            let focus = input.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    /// Set up, Move, Switch or Switch without moving.
    pub fn apply(&mut self, move_entries: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.can_apply() {
            self.form.apply(move_entries);
            self.run(window, cx);
        }
        cx.notify();
    }

    /// Run the queued work off the UI thread.
    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let work = self.form.take_work();
        if work.is_empty() {
            return;
        }
        let ask = self.ask.clone();
        cx.spawn_in(window, async move |this, cx| {
            for item in work {
                let ask = ask.clone();
                let done = cx.background_executor().spawn(async move { item.run(&ask) }).await;
                let applied = matches!(&done, StorageDone::Applied(StorageReply::Status(_)));
                let alive = this
                    .update_in(cx, |this, window, cx| {
                        this.form.done(done);
                        this.sync_fields(window, cx);
                        if applied {
                            cx.emit(StorageEvent::Applied);
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    return;
                }
            }
        })
        .detach();
    }
}

impl Render for ChangelogStorageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        match self.mode {
            StorageMode::SetUp => self.render_setup(&theme, window, cx),
            StorageMode::Settings => self.render_settings(&theme, window, cx),
        }
    }
}

impl ChangelogStorageView {
    /// The Changelog page's set-up screen.
    fn render_setup(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let f = &self.form;
        let heading = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .w_full()
            .child(
                div()
                    .debug_selector(|| "changelog-setup-title".into())
                    .type_style(Type::Title)
                    .text_color(theme.text_loud)
                    .child(SETUP_TITLE),
            )
            .child(div().type_style(Type::Base).text_color(theme.muted).child(SETUP_BODY));
        let label = if f.busy() {
            WORKING
        } else if f.loaded() {
            SET_UP
        } else {
            LOADING
        };
        let button = if f.can_apply() {
            style::button("changelog-setup-button", label, ButtonKind::Primary, ButtonSize::Large, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.apply(false, window, cx)))
        } else {
            style::disabled_button("changelog-setup-button", label, ButtonKind::Primary, ButtonSize::Large, theme)
        };
        let error = f.error().or(f.load_error()).map(|e| {
            div()
                .debug_selector(|| "changelog-setup-status".into())
                .w_full()
                .text_right()
                .type_style(Type::Small)
                .text_color(theme.error)
                .child(e.to_string())
        });
        let column = div()
            .debug_selector(|| "changelog-setup-column".into())
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(32.0))
            .w_full()
            .max_w(px(COLUMN_W))
            .child(heading)
            .child(self.render_cards(theme, window, cx))
            .child(div().flex_none().h(px(1.0)).w_full().bg(theme.divider))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .w_full()
                    .child(div().flex().flex_row().w_full().justify_end().child(button))
                    .children(error),
            );
        div()
            .id("changelog-setup")
            .debug_selector(|| "changelog-setup".into())
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .p(px(INSET))
            .child(
                div()
                    .id("changelog-setup-pane")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .justify_center()
                    .overflow_y_scroll()
                    .child(column),
            )
            .into_any_element()
    }

    /// Settings ▸ Changelog's section: the options and what applying them
    /// does.
    fn render_settings(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let f = &self.form;
        let mut actions = div().flex().flex_row().gap(px(8.0)).justify_end().w_full();
        let busy = f.busy();
        let live = f.can_apply();
        let button = |id: &'static str, label: &'static str, kind: ButtonKind, move_entries: bool, cx: &mut Context<Self>| {
            let label = if busy { WORKING } else { label };
            if live {
                style::button(id, label, kind, ButtonSize::Base, false, theme)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.apply(move_entries, window, cx)))
                    .into_any_element()
            } else {
                style::disabled_button(id, label, kind, ButtonSize::Base, theme).into_any_element()
            }
        };
        let moving = f.entries_to_move();
        let line = if !f.loaded() {
            Some(f.load_error().map_or(LOADING.to_string(), str::to_string))
        } else if !f.is_set_up() {
            actions = actions.child(button("changelog-storage-set-up", SET_UP, ButtonKind::Primary, false, cx));
            Some(NOT_SET_UP.to_string())
        } else if moving > 0 && f.changes_place() {
            actions = actions
                .child(button("changelog-storage-switch-only", SWITCH_ONLY, ButtonKind::Secondary, false, cx))
                .child(button("changelog-storage-move", MOVE, ButtonKind::Primary, true, cx));
            Some(model::move_line(moving))
        } else {
            actions = actions.child(button("changelog-storage-switch", SWITCH, ButtonKind::Primary, false, cx));
            f.status().map(|s| {
                let place = s.config.as_ref().map(|c| c.describe()).unwrap_or_default();
                match s.entries {
                    1 => format!("1 entry, on {place}."),
                    n => format!("{n} entries, on {place}."),
                }
            })
        };
        let footer = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.0))
            .w_full()
            .child(
                div()
                    .debug_selector(|| "changelog-storage-line".into())
                    .flex_1()
                    .min_w_0()
                    .type_style(Type::Small)
                    .text_color(theme.muted)
                    .children(line),
            )
            .child(div().flex_none().child(actions));
        let note = f.error().map(|e| ("changelog-storage-error", e, theme.error)).or(f
            .notice()
            .map(|n| ("changelog-storage-notice", n, theme.muted)));
        let note = note.map(|(id, text, color)| {
            div()
                .debug_selector(move || id.into())
                .type_style(Type::Small)
                .text_color(color)
                .child(text.to_string())
        });
        ui::section("settings-changelog-storage", theme)
            .title(STORAGE_TITLE)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
                    .w_full()
                    .child(self.render_cards(theme, window, cx))
                    .child(footer)
                    .children(note),
            )
            .into_any_element()
    }

    fn render_cards(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(CARD_GAP))
            .w_full()
            .children(SOURCES.map(|source| self.render_card(source, theme, window, cx)))
    }

    /// An option's card: the radio, the title, the line under it, and its
    /// field with its error.
    fn render_card(&self, source: ChangelogSource, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let f = &self.form;
        let picked = f.source() == source;
        let busy = f.busy();
        let id = card_selector(source);
        let field = self.input(source).map(|input| {
            let (content, focused) =
                input_field(input, Some(model::placeholder(source).into()), true, window, cx);
            let error = f.field_error(source);
            let field = if error.is_some() {
                controls::invalid_field(content, focused, theme)
            } else {
                controls::field(content, focused, theme)
            };
            let field_id = field_selector(source);
            let row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .pt(px(8.0))
                .child(
                    div()
                        .w(px(52.0))
                        .flex_none()
                        .type_style(Type::SmallMedium)
                        .text_color(theme.foreground)
                        .children(model::field_label(source)),
                )
                .child(field.w(px(controls::FIELD_W)).debug_selector(move || field_id.into()));
            let error = error.map(|e| error_line(format!("{field_id}-error"), &e, theme).pl(px(64.0)));
            div().flex().flex_col().child(row).children(error)
        });
        let tint = |of: gpui::Hsla| theme.check_fill.opacity(of.a);
        div()
            .id(id)
            .debug_selector(move || id.into())
            .role(Role::RadioButton)
            .aria_label(model::option_title(source))
            .flex()
            .flex_row()
            .items_start()
            .gap(px(12.0))
            .w_full()
            .px(px(CARD_PAD_X))
            .py(px(CARD_PAD_Y))
            .rounded(px(CARD_RADIUS))
            .border_1()
            .border_color(if picked { theme.check_fill } else { theme.divider })
            .bg(if picked { tint(theme.toolbar) } else { theme.toolbar.opacity(0.0) })
            .when(busy, |d| d.opacity(0.6))
            .when(!busy, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(if picked { tint(theme.background) } else { theme.toolbar }))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.choose(source, window, cx)))
            })
            .child(div().flex().flex_none().items_center().h(px(18.0)).child(option_list::radio(
                picked,
                format!("{id}-dot").into(),
                theme,
            )))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(div().type_style(Type::BaseMedium).text_color(theme.text_loud).child(model::option_title(source)))
                    .child(div().type_style(Type::Small).text_color(theme.muted).child(model::option_body(source)))
                    .children(field),
            )
            .into_any_element()
    }
}

/// Settings ▸ Changelog: the storage form on the Settings scaffold.
pub struct ChangelogSettingsPage {
    handle: ProjectHandle,
    storage: Entity<ChangelogStorageView>,
    scroll: ScrollHandle,
    /// Ask the hub again on the next draw (the page was shown again).
    reload: bool,
}

impl ChangelogSettingsPage {
    pub fn new(handle: &ProjectHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let link = handle.link.clone();
        let ask: Ask = std::sync::Arc::new(move |req| model::ask(&link, req));
        let storage = cx.new(|cx| ChangelogStorageView::new(StorageMode::Settings, ask, window, cx));
        ChangelogSettingsPage {
            handle: handle.clone(),
            storage,
            scroll: ScrollHandle::new(),
            reload: false,
        }
    }

    /// The page's scroll, which the window's scrolling keys move.
    pub fn scroll(&self) -> &ScrollHandle {
        &self.scroll
    }

    /// Read the page again when next drawn. A test's page reads nothing
    /// unless told to.
    pub fn reload_when_drawn(&mut self) {
        self.reload = !cfg!(test);
    }

    #[cfg(test)]
    pub fn storage(&self) -> Entity<ChangelogStorageView> {
        self.storage.clone()
    }
}

impl Render for ChangelogSettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        if std::mem::take(&mut self.reload) {
            self.storage.update(cx, |s, cx| s.reload(window, cx));
        }
        let eyebrow = ui::eyebrow(self.handle.name(), self.handle.key().host());
        let page = ui::page("settings-changelog", eyebrow, TITLE, &theme)
            .track_scroll(&self.scroll)
            .child(self.storage.clone());
        div()
            .id("settings-changelog-page")
            .debug_selector(|| "settings-changelog".into())
            .role(Role::Group)
            .aria_label(TITLE)
            .size_full()
            .child(page)
    }
}
