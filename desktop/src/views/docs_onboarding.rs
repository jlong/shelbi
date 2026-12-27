//! The Documentation pane's first run (`docs-setup-onboarding`): the two
//! steps a project with no docs shows in the main area, in place of the
//! document, after the Orchestrator's onboarding
//! ([`super::onboarding`]). The state, its copy and its save are
//! `shelbi_app::docs_onboarding`'s, shared with the TUI; this only draws it
//! and turns clicks and keys into its calls.
//!
//! ```text
//!                          ( 📄 )
//!                 Your project’s docs
//!    Plans, designs and decisions that you and your agents …
//!                      [ Get started ]
//!
//!   Where do you want to store your docs?
//!   You can change this later in Settings ▸ Documentation.
//!   ┌ (●) A separate branch in this repo ──────────────────┐
//!   │     Kept on their own orphan branch, …               │
//!   │     Branch  [ docs/planning ]                        │
//!   └──────────────────────────────────────────────────────┘
//!   ┌ ( ) A folder in the repo ────────────────────────────┐
//!   │     Kept beside the code on the default branch, …    │
//!   │     Folder  [ docs/ ]                                │
//!   └──────────────────────────────────────────────────────┘
//!   ──────────────────────────────────────────────────────────
//!                                            [ Set up docs ]
//!
//!   Setting up your docs
//!   ✓ Saved the project’s settings
//!   ◌ Checking GitHub for docs/planning…
//!   ○ Create the docs branch
//! ```
//!
//! The last replaces either step while the docs are being set up, by this
//! client or by the hub on its own; a failed setup says where and why, over
//! Back and Try Again. [`steps`] draws its lines, here and in Settings ▸
//! Documentation.
//!
//! A click on a card (its field included) chooses it; Return in a field
//! presses Set up docs, ↑ ↓ choose a card, Esc goes back to the intro. With
//! the keyboard on the pane itself (Ctrl+L) Return presses the step's button
//! ([`DocsSetupView::key`]). The config's read and
//! the setup run off the UI thread; once the hub has the docs set up the
//! view emits [`DocsSetupEvent::SetUp`], and the Documentation reads them
//! and shows the tree with the README open.

use std::time::Instant;

use gpui::{
    div, prelude::*, px, AnyElement, App, ClickEvent, Context, Div, Entity, EventEmitter, FocusHandle, Focusable,
    ScrollHandle, Subscription, Window,
};
use gpui_kit::component::input::{Escape, InputEvent, InputState, MoveDown, MoveUp};
use shelbi_app::docs_onboarding::{
    self as model, DocsOnboarding, DocsSetupStep, CHOOSE_BODY, CHOOSE_TITLE, GET_STARTED, INTRO_BODY, INTRO_TITLE,
    LOADING, SET_UP, SOURCES,
};
use shelbi_app::docs_setup::{SetupProgress, BACK, TRY_AGAIN};
use shelbi_app::settings::docs::Ask;
use shelbi_app::settings::machine_check::StageState;
use shelbi_app::settings::store::Store;
use shelbi_core::DocsSource;
use shelbi_state::keymap::Key;

use super::{host_setup, scroll_keys};
use super::properties::input_field;
use super::workflow_editor::error_line;
use crate::assets::{heroicon, icons};
use crate::elements::controls;
use crate::elements::option_list::{self, CARD_GAP, CARD_PAD_X, CARD_PAD_Y, CARD_RADIUS};
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// The main area's inset around the steps.
const INSET: f32 = 40.0;
/// The intro's column.
const INTRO_W: f32 = 520.0;
/// Step 2's column.
const COLUMN_W: f32 = 620.0;
/// The intro's disc.
const DISC: f32 = 56.0;

/// A choice's card's selector.
pub fn card_selector(source: DocsSource) -> &'static str {
    match source {
        DocsSource::Branch => "docs-setup-branch",
        DocsSource::Folder => "docs-setup-folder",
        DocsSource::State => "docs-setup-state",
    }
}

/// A choice's field's selector (its error line is `{field}-error`). `None`
/// for one with no field.
pub fn field_selector(source: DocsSource) -> Option<&'static str> {
    match source {
        DocsSource::Branch => Some("docs-setup-branch-field"),
        DocsSource::Folder => Some("docs-setup-folder-field"),
        DocsSource::State => None,
    }
}

/// What the onboarding tells the Documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocsSetupEvent {
    /// The hub has the docs set up: read them, the README open.
    SetUp,
}

/// The first run's view. See the module docs.
pub struct DocsSetupView {
    state: DocsOnboarding,
    /// The branch's and the folder's fields.
    fields: [Entity<InputState>; 2],
    store: Store,
    ask: Ask,
    /// The pane's own focus, which has the keyboard while no field does.
    pane: FocusHandle,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DocsSetupEvent> for DocsSetupView {}

impl DocsSetupView {
    /// The first run, its config read through `store` at once; the setup
    /// asks `ask`. `pane` is the focus of the content pane it shows in.
    pub fn new(store: Store, ask: Ask, pane: FocusHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = DocsOnboarding::new();
        let mut subscriptions = Vec::new();
        let fields = [DocsSource::Branch, DocsSource::Folder].map(|source| {
            let text = state.text(source).to_string();
            let input = cx.new(|cx| {
                let mut s = InputState::new(window, cx);
                s.set_value(text, window, cx);
                s
            });
            subscriptions.push(cx.subscribe_in(&input, window, move |this, input, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Change => {
                        let text = input.read(cx).value().to_string();
                        this.state.set_text(source, &text);
                        this.state.choose(source);
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.set_up(window, cx),
                    _ => {}
                }
            }));
            input
        });
        let mut view = DocsSetupView {
            state,
            fields,
            store,
            ask,
            pane,
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        view.run(window, cx);
        view
    }

    #[cfg(test)]
    pub fn state(&self) -> &DocsOnboarding {
        &self.state
    }

    #[cfg(test)]
    pub fn set_ask_for_test(&mut self, ask: Ask) {
        self.ask = ask;
    }

    /// `source`'s field, when it has one.
    pub fn input(&self, source: DocsSource) -> Option<&Entity<InputState>> {
        match source {
            DocsSource::Branch => Some(&self.fields[0]),
            DocsSource::Folder => Some(&self.fields[1]),
            DocsSource::State => None,
        }
    }

    /// Put the fields on the state's text (after its read, or a setup that
    /// ignored typing while it ran). A value set in code sends no Change.
    fn sync_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for source in SOURCES {
            let text = self.state.text(source).to_string();
            let Some(input) = self.input(source).cloned() else {
                continue;
            };
            if input.read(cx).value() != text.as_str() {
                input.update(cx, |s, cx| s.set_value(text, window, cx));
            }
        }
    }

    pub fn get_started(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.get_started();
        // The chosen field takes the keys, so Return sets up at once.
        self.focus_choice(window, cx);
        cx.notify();
    }

    /// The chosen source's field, while it shows.
    pub fn field_focus(&self, cx: &App) -> Option<FocusHandle> {
        let input = self.input(self.state.source()).filter(|_| self.state.step() == DocsSetupStep::Choose)?;
        Some(input.read(cx).focus_handle(cx))
    }

    /// Whether the keyboard is in a field that doesn't show any more (Esc
    /// went back to the intro, or the setup started).
    pub fn hidden_field_has_keys(&self, window: &Window, cx: &App) -> bool {
        self.state.step() != DocsSetupStep::Choose
            && self.fields.iter().any(|f| f.read(cx).focus_handle(cx).is_focused(window))
    }

    /// Give the keyboard to the chosen source's field, or to the pane for one
    /// without a field.
    fn focus_choice(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.field_focus(cx).unwrap_or_else(|| self.pane.clone()), cx);
    }

    /// Choose the source `steps` cards down.
    fn step_choice(&mut self, steps: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.state.step_source(steps);
        self.focus_choice(window, cx);
        cx.notify();
    }

    /// A key while the pane itself has the keyboard. Return presses the
    /// step's button, ↑ ↓ choose a card, Esc goes back to the intro, and the
    /// scrolling keys scroll what doesn't fit. Whether it was one of them.
    pub fn key(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let choosing = self.state.step() == DocsSetupStep::Choose;
        match key {
            Key::Enter if self.state.step() == DocsSetupStep::Intro => self.get_started(window, cx),
            Key::Enter => self.set_up(window, cx),
            Key::Up if choosing => self.step_choice(-1, window, cx),
            Key::Down if choosing => self.step_choice(1, window, cx),
            Key::Esc if choosing => self.back(cx),
            _ => return scroll_keys::scroll(&self.scroll, key),
        }
        true
    }

    pub fn back(&mut self, cx: &mut Context<Self>) {
        self.state.back();
        cx.notify();
    }

    pub fn choose(&mut self, source: DocsSource, cx: &mut Context<Self>) {
        self.state.choose(source);
        cx.notify();
    }

    /// The hub's status was read ([`DocsOnboarding::hub_status`]).
    pub fn hub_status(&mut self, status: &shelbi_app::docs::DocsStatus, cx: &mut Context<Self>) -> bool {
        cx.notify();
        self.state.hub_status(status)
    }

    /// The hub's status couldn't be read.
    pub fn hub_status_failed(&mut self) {
        self.state.hub_status_failed();
    }

    /// Whether to read the hub's status now, for where its setup is
    /// ([`DocsOnboarding::poll_due`]).
    pub fn poll_due(&mut self, now: Instant) -> bool {
        self.state.poll_due(now)
    }

    /// Set up docs, or a failed setup's Try Again.
    pub fn set_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.set_up() {
            self.run(window, cx);
        }
        cx.notify();
    }

    /// Run the waiting work off the UI thread.
    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.state.work_due() {
            return;
        }
        let work = self.state.take_work();
        let store = self.store.clone();
        let ask = self.ask.clone();
        cx.spawn_in(window, async move |this, cx| {
            for item in work {
                let (store, ask) = (store.clone(), ask.clone());
                let done = cx.background_executor().spawn(async move { item.run(store.as_ref(), &ask) }).await;
                let alive = this
                    .update_in(cx, |this, window, cx| {
                        let before = this.state.finished();
                        this.state.done(done);
                        this.sync_fields(window, cx);
                        if this.state.finished() && !before {
                            cx.emit(DocsSetupEvent::SetUp);
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    return;
                }
            }
            this.update_in(cx, |this, window, cx| this.run(window, cx)).ok();
        })
        .detach();
    }
}

/// A setup's steps, each with its mark (the running one's spinner turns, a
/// failed one's reason is under it), then the note that it's slow. Selectors:
/// `docs-setup-step-<n>`, `docs-setup-reason` and `docs-setup-slow`.
pub fn steps(progress: &SetupProgress, theme: &Theme) -> Div {
    let rows = progress.steps().into_iter().enumerate().map(|(ix, step)| {
        let detail = step.detail.map(|why| {
            div()
                .debug_selector(|| "docs-setup-reason".into())
                .type_style(Type::Small)
                .text_color(theme.muted)
                .child(why)
        });
        let failed = step.state == StageState::Failed;
        let text = div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(div().when(failed, |d| d.text_color(theme.error)).child(step.text))
            .children(detail);
        host_setup::row(format!("docs-setup-step-{ix}"), step.state, text, theme)
    });
    let slow = progress.slow_note(Instant::now()).map(|note| {
        div()
            .debug_selector(|| "docs-setup-slow".into())
            .pt(px(8.0))
            .type_style(Type::Small)
            .text_color(theme.muted)
            .child(note)
    });
    div().flex().flex_col().gap(px(8.0)).w_full().children(rows).children(slow)
}

impl Render for DocsSetupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        self.render_steps(&theme, window, cx)
    }
}

impl DocsSetupView {
    /// The main area while the project has no docs.
    fn render_steps(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let intro = self.state.step() == DocsSetupStep::Intro;
        let step = match self.state.step() {
            DocsSetupStep::Intro => self.render_intro(theme, cx),
            DocsSetupStep::Choose => self.render_choose(theme, window, cx),
            DocsSetupStep::SettingUp => self.render_progress(theme, cx),
        };
        div()
            .id("docs-setup")
            .debug_selector(|| "docs-setup".into())
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .p(px(INSET))
            .when(intro, |d| d.pb(px(INSET * 2.0)))
            // Esc in a field goes back to the intro.
            .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                if this.state.step() == DocsSetupStep::Choose {
                    this.back(cx);
                    cx.stop_propagation();
                }
            }))
            // ↑ ↓ in a field, which has one line, choose a card.
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                this.step_choice(-1, window, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                this.step_choice(1, window, cx);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .id("docs-setup-pane")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .justify_center()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(step),
            )
            .into_any_element()
    }

    /// Step 1: the disc, the title, the intro and Get started.
    fn render_intro(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let disc = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(DISC))
            .rounded_full()
            .bg(theme.search)
            .child(heroicon(icons::DOCUMENT_TEXT).text_color(theme.accent));
        let start = style::button("docs-setup-get-started", GET_STARTED, ButtonKind::Primary, ButtonSize::Large, false, theme)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.get_started(window, cx)));
        div()
            .debug_selector(|| "docs-setup-intro".into())
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .gap(px(24.0))
            .w_full()
            .max_w(px(INTRO_W))
            .child(disc)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .w_full()
                    .text_center()
                    .child(
                        div()
                            .debug_selector(|| "docs-setup-title".into())
                            .type_style(Type::Title)
                            .text_color(theme.text_loud)
                            .child(INTRO_TITLE),
                    )
                    .child(
                        div()
                            .type_style(Type::Base)
                            .text_size(px(18.0))
                            .line_height(px(18.0 * 1.4))
                            .text_color(theme.muted)
                            .child(INTRO_BODY),
                    ),
            )
            .child(start)
    }

    /// The setup's steps, and a failed one's Back and Try Again.
    fn render_progress(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let progress = self.state.progress();
        let buttons = progress.failed().then(|| {
            let back = style::button("docs-setup-back", BACK, ButtonKind::Secondary, ButtonSize::Large, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.back(cx)));
            let again = if self.state.can_set_up() {
                style::button("docs-setup-retry", TRY_AGAIN, ButtonKind::Primary, ButtonSize::Large, false, theme)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.set_up(window, cx)))
            } else {
                style::disabled_button("docs-setup-retry", TRY_AGAIN, ButtonKind::Primary, ButtonSize::Large, theme)
            };
            div().flex().flex_row().w_full().justify_end().gap(px(12.0)).child(back).child(again)
        });
        div()
            .debug_selector(|| "docs-setup-progress".into())
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(24.0))
            .w_full()
            .max_w(px(INTRO_W))
            .child(
                div()
                    .debug_selector(|| "docs-setup-title".into())
                    .type_style(Type::Title)
                    .text_color(theme.text_loud)
                    .child(progress.title()),
            )
            .child(steps(progress, theme).type_style(Type::Base))
            .children(buttons)
    }

    /// Step 2: the question, the two choices and Set up docs.
    fn render_choose(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let st = &self.state;
        let heading = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .w_full()
            .child(
                div()
                    .debug_selector(|| "docs-setup-title".into())
                    .type_style(Type::Title)
                    .text_color(theme.text_loud)
                    .child(CHOOSE_TITLE),
            )
            .child(div().type_style(Type::Base).text_color(theme.muted).child(CHOOSE_BODY));
        let cards = div()
            .flex()
            .flex_col()
            .gap(px(CARD_GAP))
            .w_full()
            .children(SOURCES.map(|source| self.render_choice(source, theme, window, cx)));
        let button = if st.can_set_up() {
            style::button("docs-setup-button", SET_UP, ButtonKind::Primary, ButtonSize::Large, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.set_up(window, cx)))
        } else {
            let label = if st.loaded() { SET_UP } else { LOADING };
            style::disabled_button("docs-setup-button", label, ButtonKind::Primary, ButtonSize::Large, theme)
        };
        let error = st.error().map(|e| {
            div()
                .debug_selector(|| "docs-setup-status".into())
                .w_full()
                .text_right()
                .type_style(Type::Small)
                .text_color(theme.error)
                .child(e.to_string())
        });
        div()
            .debug_selector(|| "docs-setup-choose".into())
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(32.0))
            .w_full()
            .max_w(px(COLUMN_W))
            .child(heading)
            .child(cards)
            .child(div().flex_none().h(px(1.0)).w_full().bg(theme.divider))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .w_full()
                    .child(div().flex().flex_row().w_full().justify_end().child(button))
                    .children(error),
            )
    }

    /// A choice's card: the radio, the title, the line under it, and its
    /// field (when it has one) with its error.
    fn render_choice(&self, source: DocsSource, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let st = &self.state;
        let picked = st.source() == source;
        let id = card_selector(source);
        let field = self.render_field(source, theme, window, cx).into_iter().flatten();
        let tint = |of: gpui::Hsla| theme.check_fill.opacity(of.a);
        div()
            .id(id)
            .debug_selector(move || id.into())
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
            .cursor_pointer()
            .hover(|s| s.bg(if picked { tint(theme.background) } else { theme.toolbar }))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.choose(source, cx)))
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

    /// A choice's field with its label, and its error under it.
    fn render_field(
        &self,
        source: DocsSource,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Vec<AnyElement>> {
        let (input, focused) = input_field(
            self.input(source)?,
            Some(model::placeholder(source).into()),
            true,
            window,
            cx,
        );
        let error = self.state.field_error(source);
        let field = if error.is_some() {
            controls::invalid_field(input, focused, theme)
        } else {
            controls::field(input, focused, theme)
        };
        let field_id = field_selector(source)?;
        let field_row = div()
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
                    .child(model::field_label(source)?),
            )
            .child(field.w(px(controls::FIELD_W)).debug_selector(move || field_id.into()));
        let error = error.map(|e| error_line(format!("{field_id}-error"), &e, theme).pl(px(64.0)));
        Some([field_row.into_any_element()].into_iter().chain(error.map(|e| e.into_any_element())).collect())
    }
}
