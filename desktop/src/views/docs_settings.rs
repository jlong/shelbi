//! Settings ▸ Documentation (`docs-settings`): where the project's docs live and
//! where its sync stands, over the shared
//! [`DocsForm`](shelbi_app::settings::docs::DocsForm) the TUI's Documentation page
//! draws too, on the Settings scaffold (`settings_ui`).
//!
//! ```text
//!  My project                                                ✓ Saved   ⋯
//!  Documentation
//!
//!  Sync
//!  ┌──────────────────────────────────────────────────────────────────────┐
//!  │ ● Synced · 2m ago                                       [Sync now]   │
//!  │ docs/planning, at ~/.shelbi/projects/shelbi/docs                     │
//!  │╶────────────────────────────────────────────────────────────────────╴│
//!  │ Auto-sync                                                      ( ●)  │
//!  │ Commits after each change and syncs on a timer. Off, only Sync now   │
//!  │ syncs.                                                               │
//!  └──────────────────────────────────────────────────────────────────────┘
//!
//!  Storage
//!  ( ) Orphan branch / Repo folder option cards
//!  ┌──────────────────────────────────────────────────────────────────────┐
//!  │ Branch                                    [ docs/planning          ] │
//!  │ Created and pushed if origin doesn't have it.                        │
//!  └──────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! Status comes first: it's what people open this page to check. Before the
//! project has docs, the Sync card is an empty state with Set up docs (then the
//! setup's steps, as the Documentation shows them), and Storage is the setup's
//! draft: nothing is written until it's pressed.
//!
//! Docs in Shelbi's folder have no history or sync: once they're set up there
//! is no Sync section, and Storage's card says where the folder is.
//!
//! The project's config is read off the UI thread through the window's
//! config store (the project's daemon, here or on the far machine), and the
//! status from that machine's hub docs service through the window's link
//! ([`shelbi_app::docs::ask`]); both are read again each time the page is
//! shown. Once the project has docs the option list and the switch save as
//! they're picked and the field when it's committed (Return, or focus
//! leaving it), as the Properties page's do. The header's save indicator
//! says when a write lands, a failed one is a callout under the header, and
//! the ⋯ menu's Open {file} opens the project's YAML in an editor (an
//! editor session on the far machine for a remote project).

use gpui::{
    div, prelude::*, px, AnyElement, ClickEvent, Context, Entity, FocusHandle, Hsla, Role, ScrollHandle, Subscription,
    Toggled, Window,
};
use gpui_kit::component::input::{InputEvent, InputState};
use shelbi_app::docs_setup::{BACK, TRY_AGAIN};
use shelbi_app::settings::docs::{
    self as wk, Ask, DocsDone, DocsForm, Tone, AUTO_SYNC_HELP, AUTO_SYNC_LABEL, BLOCK_UNREADABLE, EMPTY_HINT,
    EMPTY_TITLE, SOURCES, STORAGE_TITLE, SYNC_TITLE, TITLE,
};
use shelbi_app::settings::general::SaveStatus;
use shelbi_app::settings::store::Store;
use shelbi_app::settings::tracker::UNREADABLE;
use shelbi_app::source::ProjectHandle;
use shelbi_core::DocsSource;

use super::docs_onboarding::steps;
use super::properties::{input_field, FileMenu};
use super::settings_ui::{self as ui, CalloutTone, SaveIndicator, Skeleton};
use crate::assets::icons;
use crate::elements::controls;
use crate::elements::middle_truncate::middle_truncate;
use crate::elements::option_list::{option_list, OptionItem, CARD_GAP};
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// The status dot.
const DOT: f32 = 8.0;
/// The status dot to its text.
const DOT_GAP: f32 = 8.0;
/// The status line to the line under it (where the docs are).
const STATUS_LINE_GAP: f32 = 2.0;

/// How often the page's clock runs during a setup.
const CLOCK: std::time::Duration = std::time::Duration::from_millis(250);

/// A source's option card's selector.
pub fn source_selector(source: DocsSource) -> &'static str {
    match source {
        DocsSource::Branch => "docs-source-branch",
        DocsSource::Folder => "docs-source-folder",
        DocsSource::State => "docs-source-state",
    }
}

/// The Documentation page.
pub struct DocsSettingsPage {
    handle: ProjectHandle,
    form: DocsForm,
    store: Store,
    ask: Ask,
    input: Entity<InputState>,
    /// The header's "Saving…" / "Saved".
    save: Entity<SaveIndicator>,
    /// Shown while the config is first read.
    skeleton: Option<Entity<Skeleton>>,
    /// The option list's and the Auto-sync row's keyboard focus.
    source_focus: FocusHandle,
    auto_focus: FocusHandle,
    /// The header's ⋯: Open {file}.
    menu: FileMenu,
    /// The project's display name (the eyebrow), once read; its key's
    /// name until then.
    project_label: Option<String>,
    scroll: ScrollHandle,
    /// Re-read the page on the next draw (it was shown again).
    reload: bool,
    /// Asks the hub where its setup of the docs is, while one runs.
    clock: Option<gpui::Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl DocsSettingsPage {
    pub fn new(handle: &ProjectHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            match event {
                InputEvent::Change => this.typed(cx),
                InputEvent::PressEnter { .. } | InputEvent::Blur => this.commit(window, cx),
                _ => {}
            }
        })];
        let link = handle.link.clone();
        let mut page = DocsSettingsPage {
            handle: handle.clone(),
            form: DocsForm::default(),
            store: std::sync::Arc::new(handle.clone()),
            ask: std::sync::Arc::new(move |req| shelbi_app::docs::ask(&link, req)),
            input,
            save: cx.new(SaveIndicator::new),
            skeleton: None,
            source_focus: cx.focus_handle().tab_stop(true),
            auto_focus: cx.focus_handle().tab_stop(true),
            menu: FileMenu::default(),
            project_label: None,
            scroll: ScrollHandle::new(),
            reload: false,
            clock: None,
            _subscriptions: subscriptions,
        };
        // A test's page never reads the real `~/.shelbi`.
        if !cfg!(test) {
            page.visit_page(window, cx);
        }
        page
    }

    /// The page's scroll, which the window's scrolling keys move.
    pub fn scroll(&self) -> &ScrollHandle {
        &self.scroll
    }

    /// Read the page again when next drawn (it was shown again). A test's
    /// page reads nothing unless told to.
    pub fn reload_when_drawn(&mut self) {
        self.reload = !cfg!(test);
    }

    /// Read through `store` and ask `ask` instead (a test's).
    #[cfg(test)]
    pub fn set_ports(&mut self, store: Store, ask: Ask) {
        self.store = store;
        self.ask = ask;
    }

    /// Read the config and the hub's status now (a test's first visit).
    #[cfg(test)]
    pub fn visit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.visit_page(window, cx);
    }

    /// Read through the window's store with `block` as the project's
    /// `docs:` block (none: as the file has it), and ask `ask` for the
    /// hub's status, from a fresh visit (a visual frame's fixture).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_ports(
        &mut self,
        block: Option<shelbi_core::DocsConfig>,
        ask: Ask,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.store = std::sync::Arc::new(offscreen::WithDocs { inner: self.store.clone(), block });
        self.ask = ask;
        self.form.reset();
        self.visit_page(window, cx);
    }

    /// Type `text` into the location field and commit it (a visual frame's
    /// refused value).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_type(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
        self.commit(window, cx);
    }

    #[cfg(any(test, feature = "visual-check"))]
    pub fn form(&self) -> &DocsForm {
        &self.form
    }

    #[cfg(test)]
    pub fn input(&self) -> Entity<InputState> {
        self.input.clone()
    }

    /// The header's save indicator.
    #[cfg(test)]
    pub fn save_indicator(&self) -> Entity<SaveIndicator> {
        self.save.clone()
    }

    /// Run the form's waiting work off the UI thread, in order, handing each
    /// result back as it lands.
    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.follow_save(cx);
        self.follow_setup(window, cx);
        if !self.form.work_due() {
            return;
        }
        let generation = self.form.generation();
        let work = self.form.take_work();
        let (store, ask) = (self.store.clone(), self.ask.clone());
        cx.spawn_in(window, async move |this, cx| {
            for item in work {
                let (store, ask) = (store.clone(), ask.clone());
                let done: DocsDone = cx
                    .background_executor()
                    .spawn(async move { item.run(store.as_ref(), &ask) })
                    .await;
                let alive = this
                    .update_in(cx, |this, window, cx| {
                        this.form.done(generation, done);
                        this.fill(window, cx);
                        this.follow_save(cx);
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    return;
                }
            }
            // A result may queue more (a save reads the status again).
            this.update_in(cx, |this, window, cx| this.run(window, cx)).ok();
        })
        .detach();
    }

    /// Keep asking the hub where its setup is, until it's over.
    fn follow_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.form.setting_up() || self.clock.is_some() {
            return;
        }
        self.clock = Some(cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(CLOCK).await;
            let on = this.update_in(cx, |this, window, cx| {
                if !this.form.setting_up() {
                    this.clock = None;
                    return false;
                }
                if this.form.tick(std::time::Instant::now()) {
                    this.run(window, cx);
                }
                true
            });
            if !on.unwrap_or(false) {
                return;
            }
        }));
    }

    /// Point the header's indicator at the form's last save.
    fn follow_save(&mut self, cx: &mut Context<Self>) {
        if let Some(c) = self.form.config() {
            self.menu.set_file(c.project_path());
        }
        let status = self.form.status().clone();
        self.save.update(cx, |s, cx| s.follow(&status, cx));
    }

    /// Show the form's text in the field when it doesn't hold it already.
    fn fill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.form.text();
        if self.input.read(cx).value() != text.as_str() {
            self.input.update(cx, |s, cx| s.set_value(text, window, cx));
        }
    }

    /// The field's text changed.
    fn typed(&mut self, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        if text != self.form.text() {
            self.form.set_text(&text);
            cx.notify();
        }
    }

    /// Check the field and save it when it changed.
    pub fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What the field holds now (a paste or a programmatic set sends no
        // Change).
        self.typed(cx);
        self.form.commit_text();
        self.after(window, cx);
    }

    fn after(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fill(window, cx);
        self.run(window, cx);
        cx.notify();
    }

    pub fn choose_source(&mut self, source: DocsSource, window: &mut Window, cx: &mut Context<Self>) {
        self.form.choose_source(source);
        self.after(window, cx);
    }

    pub fn toggle_auto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form.toggle_auto();
        self.after(window, cx);
    }

    /// Sync now, or Set up docs.
    pub fn press(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What's typed goes with it.
        self.typed(cx);
        self.form.press();
        self.after(window, cx);
    }

    /// Back on a failed setup.
    fn dismiss_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form.dismiss_setup();
        self.after(window, cx);
    }

    /// Read the config and the hub's status again (a callout's Retry).
    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.visit_page(window, cx);
        cx.notify();
    }

    /// A visit: read the config, the hub's status and the project's display
    /// name again.
    fn visit_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu.clear_error();
        self.form.visit();
        self.run(window, cx);
        let source = self.handle.source.clone();
        let read = cx.background_executor().spawn(async move { source.config_skeleton().map(|m| m.project_label) });
        cx.spawn_in(window, async move |this, cx| {
            if let Some(label) = read.await {
                this.update(cx, |this, cx| {
                    this.project_label = Some(label);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    // --- drawing ----------------------------------------------------------------

    /// The callouts under the header: the config didn't read, its `docs:`
    /// block didn't, the last save failed, the hub is out of reach, the
    /// YAML didn't open.
    fn callouts(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let f = &self.form;
        let retry = |id: &'static str, cx: &mut Context<Self>| {
            style::button(id, "Retry", ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.retry(window, cx)))
        };
        let mut out = Vec::new();
        if let Some(e) = f.unreadable() {
            out.push(
                ui::callout("docs-unreadable", CalloutTone::Error, UNREADABLE, theme)
                    .detail(e.to_string())
                    .action(retry("docs-unreadable-retry", cx))
                    .into_any_element(),
            );
        }
        if let Some(e) = f.block_unreadable() {
            out.push(
                ui::callout("docs-block-unreadable", CalloutTone::Warning, BLOCK_UNREADABLE, theme)
                    .detail(e.to_string())
                    .into_any_element(),
            );
        }
        if let SaveStatus::Failed(e) = f.status() {
            let file = self.menu.file_name().unwrap_or_else(|| "the project's settings".into());
            out.push(
                ui::callout("docs-save-error", CalloutTone::Error, format!("Couldn't save {file}."), theme)
                    .detail(e.clone())
                    .into_any_element(),
            );
        }
        if let Some(Err(e)) = f.hub() {
            out.push(
                ui::callout("docs-hub-error", CalloutTone::Error, wk::HUB_UNREACHABLE, theme)
                    .detail(e.clone())
                    .action(retry("docs-hub-retry", cx))
                    .into_any_element(),
            );
        }
        out.extend(self.menu.callout("settings-docs", theme));
        out
    }

    /// The status row: the tone dot and the sync's state, where the docs
    /// are and the rolling pull request under it, Sync now on the right.
    fn status_row(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let f = &self.form;
        let status = f.status_line(chrono::Utc::now());
        let (button, enabled) = f.button();
        let action = style::button("docs-sync-button", button.label(), ButtonKind::Secondary, ButtonSize::Small, false, theme)
            .role(Role::Button)
            .aria_label(button.label())
            .flex_none()
            .when(!enabled, |d| d.opacity(ui::DISABLED_OPACITY))
            .when(enabled, |d| d.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.press(window, cx))));
        let state = div()
            .id("docs-status")
            .debug_selector(|| "docs-status".into())
            .flex()
            .flex_row()
            .items_center()
            .gap(px(DOT_GAP))
            .min_w_0()
            .child(div().flex_none().size(px(DOT)).rounded_full().bg(tone_color(status.tone, theme)))
            .child(div().min_w_0().truncate().type_style(Type::Base).text_color(theme.foreground).child(status.text));
        let root = f.root_line().map(|(location, root)| {
            div()
                .debug_selector(|| "docs-root".into())
                .flex()
                .flex_row()
                .min_w_0()
                .type_style(Type::Small)
                .text_color(theme.muted)
                .child(div().flex_none().child(format!("{location}, at ")))
                .child(middle_truncate(root))
        });
        let pull_request = f.pull_request().map(|url| {
            let url = url.to_string();
            div()
                .id("docs-pull-request")
                .debug_selector(|| "docs-pull-request".into())
                .role(Role::Link)
                .cursor_pointer()
                .type_style(Type::Small)
                .text_color(theme.link)
                .hover(|d| d.underline())
                .child(wk::pull_request_label(&url))
                .on_click(move |_, window, cx| crate::links::open(&url, window, cx))
        });
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(ui::ROW_CONTROL_GAP))
            .w_full()
            .min_h(px(ui::ROW_MIN_H))
            .px(px(ui::ROW_PAD_X))
            .py(px(ui::ROW_PAD_Y))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(STATUS_LINE_GAP))
                    .child(state)
                    .children(root)
                    .children(pull_request),
            )
            .child(action)
    }

    /// The Auto-sync row: a switch.
    fn auto_row(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let f = &self.form;
        let editable = f.editable();
        let id = "docs-auto-sync";
        let switch = controls::settings_switch(id, f.auto(), self.auto_focus.is_focused(window), Some(id.into()), theme);
        let content = ui::row_inline("docs-auto-sync-row", AUTO_SYNC_LABEL, theme)
            .description(AUTO_SYNC_HELP)
            .control(switch)
            .disabled(!editable);
        let this = cx.entity().downgrade();
        controls::toggle_row(id, &self.auto_focus, !editable, content, move |window, cx| {
            let _ = this.update(cx, |this, cx| this.toggle_auto(window, cx));
        })
        .role(Role::Switch)
        .aria_label(AUTO_SYNC_LABEL)
        .aria_toggled(if f.auto() { Toggled::True } else { Toggled::False })
        .into_any_element()
    }

    /// The Sync section: the status and Auto-sync once the docs are set up;
    /// before, the empty state with Set up docs. While the hub is out of
    /// reach (its callout says so) only Auto-sync, when the file has a
    /// block to save it in.
    fn sync_section(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let f = &self.form;
        if !f.shows_status() {
            return None;
        }
        let section = ui::section("settings-docs-sync", theme).title(SYNC_TITLE);
        let content = match f.hub() {
            _ if f.progress().shows() => ui::card("docs-sync", theme).child(self.setup_steps(theme, cx)).into_any_element(),
            Some(Ok(s)) if !s.set_up => {
                let (button, enabled) = f.button();
                let label = button.label();
                let action = style::button("docs-sync-button", label, ButtonKind::Primary, ButtonSize::Small, false, theme)
                    .role(Role::Button)
                    .aria_label(label)
                    .when(!enabled, |d| d.opacity(ui::DISABLED_OPACITY))
                    .when(enabled, |d| d.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.press(window, cx))));
                ui::card("docs-sync", theme)
                    .child(ui::empty_state(
                        "docs-setup-empty",
                        icons::BOOK_OPEN,
                        EMPTY_TITLE,
                        EMPTY_HINT,
                        Some(action.into_any_element()),
                        theme,
                    ))
                    .into_any_element()
            }
            Some(Err(_)) => {
                if !f.live() {
                    return None;
                }
                ui::card("docs-sync", theme).child(self.auto_row(theme, window, cx)).into_any_element()
            }
            _ => ui::card("docs-sync", theme)
                .child(self.status_row(theme, cx))
                .child(self.auto_row(theme, window, cx))
                .into_any_element(),
        };
        let section = section.child(content);
        // Why the last Sync now failed, in the section it ran in.
        let section = match f.sync_error() {
            Some(e) => section.child(
                div()
                    .mt(px(ui::FOOTNOTE_GAP))
                    .child(ui::callout("docs-sync-error", CalloutTone::Error, e.to_string(), theme)),
            ),
            None => section,
        };
        Some(section.into_any_element())
    }

    /// The docs' setup: its steps, and a failed one's Back and Try Again.
    fn setup_steps(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let progress = self.form.progress();
        let (_, enabled) = self.form.button();
        let buttons = progress.failed().then(|| {
            let back = style::button("docs-setup-back", BACK, ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .role(Role::Button)
                .aria_label(BACK)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.dismiss_setup(window, cx)));
            let again = style::button("docs-setup-retry", TRY_AGAIN, ButtonKind::Primary, ButtonSize::Small, false, theme)
                .role(Role::Button)
                .aria_label(TRY_AGAIN)
                .when(!enabled, |d| d.opacity(ui::DISABLED_OPACITY))
                .when(enabled, |d| d.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.press(window, cx))));
            div().flex().flex_row().justify_end().gap(px(8.0)).child(back).child(again)
        });
        div()
            .debug_selector(|| "docs-setup-progress".into())
            .flex()
            .flex_col()
            .gap(px(12.0))
            .w_full()
            .px(px(ui::ROW_PAD_X))
            .py(px(CARD_GAP))
            .child(div().type_style(Type::BaseMedium).text_color(theme.text_loud).child(progress.title()))
            .child(steps(progress, theme).type_style(Type::Small))
            .children(buttons)
    }

    /// The location field: the branch or the folder, monospace.
    fn location_field(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let f = &self.form;
        let placeholder = Some(wk::placeholder(f.source()).into());
        let (input, focused) = input_field(&self.input, placeholder, true, window, cx);
        let field = if f.error().is_some() {
            controls::invalid_field(input, focused, theme)
        } else {
            controls::field(input, focused, theme)
        };
        field.w(px(controls::FIELD_W)).debug_selector(|| "docs-location-field".into())
    }

    /// The Storage section: the source's option cards, then a card with the
    /// branch or the folder.
    fn storage_section(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let f = &self.form;
        let editable = f.editable();
        let current = f.source();
        let options = SOURCES
            .iter()
            .map(|&source| {
                OptionItem::new(wk::source_label(source))
                    .description(wk::source_help(source))
                    .id(source_selector(source))
            })
            .collect();
        let selected = SOURCES.iter().position(|s| *s == current).unwrap_or(0);
        let this = cx.entity().downgrade();
        let sources = option_list("docs-sources", options, selected, theme)
            .focus(&self.source_focus)
            .disabled(!editable)
            .on_select(move |ix, window, cx| {
                let _ = this.update(cx, |this, cx| this.choose_source(SOURCES[ix], window, cx));
            });
        let location = match wk::location_label(current) {
            Some(label) => {
                // `docs-location-error` is its error line.
                let row = ui::row_inline("docs-location", label, theme)
                    .description(wk::location_help(current))
                    .control(self.location_field(theme, window, cx))
                    .error(f.error().map(str::to_string))
                    .disabled(!editable);
                Some((label, row))
            }
            // Nothing to edit: only where the folder is, once there is one.
            None => f.state_folder().map(|folder| {
                let label = wk::STATE_FOLDER_LABEL;
                (label, ui::row_inline("docs-state-folder", label, theme).description(folder))
            }),
        };
        let location = location.map(|(label, row)| {
            div().mt(px(CARD_GAP)).child(
                ui::card("docs-location-card", theme).child(
                    div()
                        .id("docs-location-row")
                        .debug_selector(|| "docs-location-row".into())
                        .role(Role::Group)
                        .aria_label(label)
                        .child(row),
                ),
            )
        });
        ui::section("settings-docs-storage", theme)
            .title(STORAGE_TITLE)
            .child(
                div()
                    .id("docs-source")
                    .debug_selector(|| "docs-source".into())
                    .role(Role::RadioGroup)
                    .aria_label(STORAGE_TITLE)
                    .w_full()
                    .child(sources),
            )
            .children(location)
            .into_any_element()
    }
}

/// A tone's color.
fn tone_color(tone: Tone, theme: &Theme) -> Hsla {
    match tone {
        Tone::Good => theme.icon_green,
        Tone::Busy => theme.icon_yellow,
        Tone::Muted => theme.muted,
        Tone::Bad => theme.error,
    }
}

/// A visual frame's store: the window's, with a `docs:` block of the
/// frame's own.
#[cfg(feature = "visual-check")]
mod offscreen {
    use shelbi_app::settings::store::{ConfigStore, Store, WriteFailure};
    use shelbi_core::DocsConfig;
    use shelbi_state::config_write::Plan;
    use shelbi_state::workflow_config::WorkflowConfig;

    pub struct WithDocs {
        pub inner: Store,
        pub block: Option<DocsConfig>,
    }

    impl ConfigStore for WithDocs {
        fn write(&self, _: &Plan) -> Result<(), WriteFailure> {
            Err(WriteFailure::Failed("a visual frame writes nothing".into()))
        }

        fn workflows(&self) -> Result<WorkflowConfig, String> {
            let config = self.inner.workflows()?;
            match &self.block {
                Some(block) => config.set_docs(Some(block.clone())).map_err(|e| e.to_string()),
                None => Ok(config),
            }
        }

        fn agents(&self) -> Result<shelbi_state::agents_config::AgentsConfig, String> {
            self.inner.agents()
        }
    }
}

impl Render for DocsSettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        if std::mem::take(&mut self.reload) {
            self.visit_page(window, cx);
        }
        // The skeleton while the config is first read (it shows only once
        // the read has taken a moment).
        if self.form.loaded() {
            self.skeleton = None;
        } else if self.skeleton.is_none() {
            self.skeleton = Some(cx.new(Skeleton::new));
        }
        let name = self.project_label.as_deref().unwrap_or(self.handle.name());
        let eyebrow = ui::eyebrow(name, self.handle.key().host());
        let mut page = ui::page("settings-docs", eyebrow, TITLE, &theme)
            .save_indicator(self.save.clone())
            .track_scroll(&self.scroll);
        if let Some(menu) = self.menu.render(
            "settings-docs",
            "settings-docs-menu-panel",
            &self.handle.link,
            &theme,
            cx,
            |p: &mut Self| &mut p.menu,
        ) {
            page = page.menu(menu);
        }
        for callout in self.callouts(&theme, cx) {
            page = page.callout(callout);
        }
        let page = if self.form.config().is_some() {
            page.children(self.sync_section(&theme, window, cx))
                .child(self.storage_section(&theme, window, cx))
        } else {
            page.children(self.skeleton.clone())
        };
        div()
            .id("settings-docs-page")
            .debug_selector(|| "settings-docs".into())
            .role(Role::Group)
            .aria_label(TITLE)
            .size_full()
            .child(page)
    }
}
