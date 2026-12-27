//! Settings ▸ Project (`settings-properties-page`, redesigned in
//! `settings-redesign-c08`, named Properties until `settings-project-rename`): the project YAML's own settings, over the shared
//! [`PropertiesForm`](shelbi_app::settings::properties::PropertiesForm) the
//! TUI's page draws too, on the Settings scaffold (`settings_ui`).
//!
//! ```text
//!  My project                                                    ✓ Saved   ⋯
//!  Project
//!
//!  Details
//!  ┌──────────────────────────────────────────────────────────────────────────┐
//!  │ Name                                          [ Shelbi                 ] │
//!  │ Renaming keeps the project's ID.                                         │
//!  │╶────────────────────────────────────────────────────────────────────────╴│
//!  │ Icon                            [ ▣ site/public/… ] [ Choose… ] [ Remove ] │
//!  │ Shows on the project's tab. A PNG, SVG, JPEG or ICO file.                │
//!  │╶────────────────────────────────────────────────────────────────────────╴│
//!  │ Dark icon                                  [ ▣ Same as Icon ] [ Choose… ] │
//!  │ Used in dark mode.                                                       │
//!  │╶────────────────────────────────────────────────────────────────────────╴│
//!  │ Repository                                    [ git@github.com:jlong/sh… │
//!  │╶────────────────────────────────────────────────────────────────────────╴│
//!  │ Default branch                                [ main                   ] │
//!  │ Where workspace branches start, unless a workflow sets its own.          │
//!  │╶────────────────────────────────────────────────────────────────────────╴│
//!  │ Default workflow                                  [ task             ⇅ ] │
//!  │ For new issues that don't name one.                                      │
//!  │╶────────────────────────────────────────────────────────────────────────╴│
//!  │ Code host                                         [ Automatic        ⇅ ] │
//!  │ Automatic reads the repository's origin. Local git merges without pull   │
//!  │ requests.                                                                │
//!  └──────────────────────────────────────────────────────────────────────────┘
//!
//!  Polling
//!  ┌──────────────────────────────────────────────────────────────────────────┐
//!  │ Check workspaces every                                     [   5   sec ] │
//!  │╶────────────────────────────────────────────────────────────────────────╴│
//!  │ Check GitHub for merged pull requests every                [ 900   sec ] │
//!  │ 0 turns it off.                                                          │
//!  └──────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! The project's config is read off the UI thread through the window's
//! source (`workflow_config`, which carries the project YAML), and read
//! again each time the page is shown. A field saves when it's committed
//! (Return, or focus leaving it) and the Default workflow and Code host
//! Selects when a choice is made, through the window's config store (the project's daemon,
//! here or on the far machine), as the Orchestrator and General pages'
//! controls do. A refused value shows its error on its row and isn't
//! written. The header's save indicator says Saving… and Saved; a failed
//! write is a callout under the header with Retry, a file that won't read
//! another, and the header's ⋯ menu opens the YAML ("Open {file}").
//!
//! The project's issue tracker has a page of its own, Settings ▸ Issues
//! (`issues_settings.rs`).

use std::collections::HashMap;
use std::path::PathBuf;

use gpui::{
    deferred, div, img, prelude::*, px, AnyElement, App, ClickEvent, Context, Entity, Focusable, MouseDownEvent, ScrollHandle, SharedString,
    Subscription, Task, Window,
};
use gpui_kit::component::input::{Input, InputEvent, InputState, MoveDown, MoveUp};
use shelbi_app::project_icon::{self, IconReply, IconRequest};
use shelbi_app::settings::orchestrator::SaveStatus;
use shelbi_app::settings::properties::{
    self as props, git_host_label, icon_help, icon_label, CodeHost, GitHostNote, PropertiesForm, Text, CHECK_AGAIN, DEFAULT_WORKFLOW_HELP, DEFAULT_WORKFLOW_LABEL,
    DETAILS_SECTION, GIT_HOST_LABEL, NO_ICON, POLLING_SECTION, SAME_AS_ICON, SECONDS_UNIT, TITLE,
};
use shelbi_app::settings::tracker::UNREADABLE;
use shelbi_app::source::{ProjectHandle, ProjectLink};
use shelbi_state::workflow_config::WorkflowConfig;

use super::settings_ui::{self as ui, CalloutTone, SaveIndicator};
use crate::elements::controls;
use crate::elements::placed::placed;
use crate::elements::middle_truncate::middle_truncate;
use crate::elements::select::{Search, Select, SelectEvent, SelectGroup, SelectOption, SelectWidth, TypedPick};
use crate::platform::open_panel;
use crate::project_icons::{self, PREVIEW_SIDE};
use crate::theme::style::{self, Anchor, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// The header ⋯ menu's width (the table's row menus').
const MENU_W: f32 = 200.0;
/// The header ⋯ menu's gap under its button.
const MENU_GAP: f32 = 4.0;

/// A text field's selector (its row's id: the row is `{selector}`, its
/// field `{selector}-field`, its error line `{selector}-error`).
pub fn text_selector(t: Text) -> &'static str {
    match t {
        Text::Label => "properties-name",
        Text::Repository => "properties-repository",
        Text::DefaultBranch => "properties-default-branch",
        Text::PollInterval => "properties-poll-interval",
        Text::ReconcileInterval => "properties-reconcile-interval",
    }
}

/// The Default workflow Select's id: its trigger is
/// `properties-default-workflow-button`, its options
/// `properties-default-workflow-option-{ix}`.
const WORKFLOW_SELECT: &str = "properties-default-workflow";

/// The Code host Select's id: its trigger is `properties-git-host-button`,
/// its options `properties-git-host-option-{ix}` in
/// [`PropertiesForm::git_host_choices`]' order.
const GIT_HOST_SELECT: &str = "properties-git-host";

/// An icon row's id. Its parts: `{id}-preview`, `{id}-path`, `{id}-choose`
/// (on another machine's project `{id}-files-button`, a Select of the images
/// there), `{id}-remove`.
fn icon_selector(dark: bool) -> &'static str {
    if dark { "properties-dark-icon" } else { "properties-icon" }
}

/// An icon row's control's width with an icon to show, and in a window
/// narrower than [`ICON_NARROW_WINDOW`]. With none it's as wide as a field.
const ICON_W: f32 = 380.0;
const ICON_NARROW_W: f32 = 320.0;
const ICON_NARROW_WINDOW: f32 = 1100.0;
/// Its preview's, on a chip of its own when it's the other mode's.
const PREVIEW_CHIP: f32 = PREVIEW_SIDE + 4.0;
/// The Choose… Select's trigger's width, and its menu's.
const FILES_W: f32 = 104.0;
const FILES_MENU_W: f32 = 420.0;

/// The project page header's ⋯ menu, shared by Properties and Orchestrator
/// (both write the project YAML): "Open {file}", and the callout when the
/// file didn't open.
#[derive(Default)]
pub(super) struct FileMenu {
    open: bool,
    anchor: Anchor,
    /// The project's YAML, once read.
    file: Option<PathBuf>,
    /// Why the YAML didn't open in an editor.
    error: Option<String>,
}

impl FileMenu {
    /// The YAML the page read (kept when a later read fails).
    pub(super) fn set_file(&mut self, file: &std::path::Path) {
        self.file = Some(file.to_path_buf());
    }

    /// The YAML's file name ("my-project.yaml").
    pub(super) fn file_name(&self) -> Option<String> {
        let file = self.file.as_ref()?;
        Some(file.file_name().map_or_else(|| file.display().to_string(), |n| n.to_string_lossy().into_owned()))
    }

    /// Forget why the YAML last didn't open (a new visit to the page).
    pub(super) fn clear_error(&mut self) {
        self.error = None;
    }

    /// Whether the menu is open.
    #[cfg(test)]
    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    /// Open the menu (a visual state).
    #[cfg(feature = "visual-check")]
    pub(super) fn offscreen_open(&mut self) {
        self.open = true;
    }

    /// The ⋯ button and, while open, its menu. `id` prefixes its parts
    /// (`{id}-menu`, `{id}-open-file`), `panel` is its menu's id; `get`
    /// finds the menu on the page.
    pub(super) fn render<V: 'static>(
        &self,
        id: &'static str,
        panel: &'static str,
        link: &ProjectLink,
        theme: &Theme,
        cx: &mut Context<V>,
        get: fn(&mut V) -> &mut FileMenu,
    ) -> Option<AnyElement> {
        let file = self.file_name()?;
        let button = ui::menu_button(SharedString::from(format!("{id}-menu")), self.open, theme).on_click(
            cx.listener(move |this, _: &ClickEvent, _, cx| {
                let menu = get(this);
                menu.open = !menu.open;
                cx.notify();
            }),
        );
        let menu = self.open.then(|| {
            let link = link.clone();
            let item = style::menu_item(SharedString::from(format!("{id}-open-file")), false, theme)
                .child(div().flex_1().min_w_0().truncate().child(format!("Open {file}")))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    get(this).open = false;
                    open_file(this, get, &link, window, cx);
                    cx.notify();
                }));
            let panel = style::menu_panel(panel, MENU_W, theme).child(item);
            deferred(placed(&self.anchor, panel).gap(MENU_GAP).align_right().on_dismiss(cx.listener(
                move |this, _: &MouseDownEvent, _, cx| {
                    get(this).open = false;
                    cx.notify();
                },
            )))
            .with_priority(1)
        });
        Some(
            div()
                .relative()
                .child(button)
                .child(style::anchor_probe(&self.anchor))
                .children(menu)
                .into_any_element(),
        )
    }

    /// The callout when the YAML didn't open.
    pub(super) fn callout(&self, id: &str, theme: &Theme) -> Option<AnyElement> {
        let e = self.error.as_ref()?;
        let file = self.file_name().unwrap_or_else(|| "the project's settings".into());
        Some(
            ui::callout(format!("{id}-open-error"), CalloutTone::Error, format!("Couldn't open {file}."), theme)
                .detail(e.clone())
                .into_any_element(),
        )
    }
}

/// Open {file}: the project's YAML in the user's editor, or in an editor
/// session on the far machine for a remote project (as Settings ▸ Issues'
/// ⋯ does). A failure shows as the menu's callout.
fn open_file<V: 'static>(
    this: &mut V,
    get: fn(&mut V) -> &mut FileMenu,
    link: &ProjectLink,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    let menu = get(this);
    let Some(path) = menu.file.clone() else { return };
    let name = menu.file_name().unwrap_or_default();
    menu.error = None;
    if link.is_remote() {
        let file = shelbi_app::far::FarFile::path(path.to_string_lossy().into_owned());
        super::far_editor::open_from(link, file, name, cx, move |this: &mut V, e, cx| {
            get(this).error = Some(e);
            cx.notify();
        });
        return;
    }
    let open = cx.background_executor().spawn(async move { super::external_edit::open_file(&path) });
    cx.spawn_in(window, async move |this, cx| {
        if let Err(e) = open.await {
            this.update(cx, |this, cx| {
                get(this).error = Some(e);
                cx.notify();
            })
            .ok();
        }
    })
    .detach();
}

/// A settings text field around `input`: the field treatment (its error
/// `placeholder` while it's empty, the value in the monospace face when
/// it's code. The caller wraps it in its field (with the error edge when
/// it's refused); the second value is whether it has focus.
pub(super) fn input_field(
    input: &Entity<InputState>,
    placeholder: Option<SharedString>,
    mono: bool,
    window: &Window,
    cx: &App,
) -> (gpui::Div, bool) {
    let theme = Theme::of(cx);
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    let empty = input.read(cx).value().is_empty();
    let field = Input::new(input).appearance(false).h_full().px_0().text_color(theme.form_text);
    let field = if mono { controls::mono(field).into_any_element() } else { field.type_style(Type::Base).into_any_element() };
    let hint = placeholder.filter(|_| empty).map(|text| {
        let hint = div()
            .absolute()
            .left_0()
            .top_0()
            .h_full()
            .flex()
            .items_center()
            .text_color(theme.form_hint)
            .child(text);
        if mono { controls::mono(hint) } else { hint.type_style(Type::Base) }
    });
    let content = div().relative().flex().flex_1().min_w_0().h_full().items_center().child(field).children(hint);
    (content, focused)
}

/// The Properties page.
pub struct PropertiesPage {
    /// The page's scroll.
    scroll: ScrollHandle,
    form: PropertiesForm,
    handle: ProjectHandle,
    inputs: HashMap<Text, Entity<InputState>>,
    workflow: Entity<Select>,
    /// The workflows the Select lists, in its order: a pick's index names one.
    workflows: Vec<String>,
    /// A Default workflow pick is being written (the Select's spinner).
    workflow_pending: bool,
    git_host: Entity<Select>,
    /// A Code host pick is being written (the Select's spinner).
    git_host_pending: bool,
    /// The light and the dark icon's choosers for a project on another
    /// machine: a Select of the images there, and those, in its order.
    files: [Entity<Select>; 2],
    listed: [Vec<String>; 2],
    /// The look at the code host in flight: a later one replaces it.
    check: Option<Task<()>>,
    save: Entity<SaveIndicator>,
    menu: FileMenu,
    /// Re-read the config on the next draw (the page was shown again).
    reload: bool,
    _subscriptions: Vec<Subscription>,
}

impl PropertiesPage {
    pub fn new(handle: &ProjectHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let form = PropertiesForm::default();
        let mut inputs = HashMap::new();
        let mut subscriptions = Vec::new();
        for t in props::TEXTS {
            let input = cx.new(|cx| InputState::new(window, cx));
            subscriptions.push(cx.subscribe_in(&input, window, move |this, _, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Change => this.typed(t, cx),
                    InputEvent::PressEnter { .. } | InputEvent::Blur => this.commit(window, cx),
                    _ => {}
                }
            }));
            inputs.insert(t, input);
        }
        let workflow = cx.new(|cx| Select::new(WORKFLOW_SELECT, cx));
        subscriptions.push(cx.subscribe_in(&workflow, window, |this, _, event: &SelectEvent, window, cx| {
            if let SelectEvent::Picked(ix) = event {
                if let Some(name) = this.workflows.get(*ix).cloned() {
                    this.choose_workflow(&name, window, cx);
                }
            }
        }));
        let git_host = cx.new(|cx| Select::new(GIT_HOST_SELECT, cx));
        subscriptions.push(cx.subscribe_in(&git_host, window, |this, _, event: &SelectEvent, window, cx| {
            if let SelectEvent::Picked(ix) = event {
                if let Some(choice) = this.form.git_host_choices().get(*ix).copied() {
                    this.choose_git_host(choice, window, cx);
                }
            }
        }));
        let files = [false, true].map(|dark| {
            let select = cx.new(|cx| {
                let mut select = Select::new(format!("{}-files", icon_selector(dark)), cx);
                select.set_width(SelectWidth::Fixed(FILES_W), cx);
                select.set_menu_width(FILES_MENU_W, cx);
                select.set_search(Search::Always, "Search or type a path", cx);
                select.set_empty("No images", cx);
                select.set_typed(|path| SelectOption::new(path.to_string()), cx);
                select
            });
            subscriptions.push(cx.subscribe_in(&select, window, move |this, _, event: &SelectEvent, window, cx| match event {
                SelectEvent::OpenChanged(true) => this.list_icons(dark, cx),
                SelectEvent::OpenChanged(false) => {}
                SelectEvent::Picked(ix) => {
                    if let Some(path) = this.listed[usize::from(dark)].get(*ix).cloned() {
                        this.choose_icon(dark, path, window, cx);
                    }
                }
            }));
            subscriptions.push(cx.subscribe_in(&select, window, move |this, _, typed: &TypedPick, window, cx| {
                this.choose_icon(dark, typed.0.clone(), window, cx);
            }));
            select
        });
        let mut page = PropertiesPage {
            scroll: ScrollHandle::new(),
            form,
            handle: handle.clone(),
            inputs,
            workflow,
            workflows: Vec::new(),
            workflow_pending: false,
            git_host,
            git_host_pending: false,
            files,
            listed: Default::default(),
            check: None,
            save: cx.new(SaveIndicator::new),
            menu: FileMenu::default(),
            reload: false,
            _subscriptions: subscriptions,
        };
        page.sync_workflow(cx);
        // A test's page never reads the real `~/.shelbi`.
        if !cfg!(test) {
            page.load(window, cx);
        }
        page
    }

    /// The config changed under the page: read it again, if it was read at
    /// all (a page not shown yet reads it when it is).
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.loaded() {
            self.load(window, cx);
        }
    }

    /// Read the project's config off the UI thread and show it.
    pub fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.handle.source.clone();
        let read = cx.background_executor().spawn(async move { source.workflow_config() });
        cx.spawn_in(window, async move |this, cx| {
            let config = read.await;
            this.update_in(cx, |this, window, cx| this.loaded(config, window, cx)).ok();
        })
        .detach();
        self.check_code_host(cx);
    }

    /// Look at the project's code host off the UI thread (it starts `git` and
    /// `gh`, on the far machine for a remote project). The last answer shows
    /// until this one lands.
    fn check_code_host(&mut self, cx: &mut Context<Self>) {
        let source = self.handle.source.clone();
        let read = cx.background_executor().spawn(async move { source.code_host() });
        self.check = Some(cx.spawn(async move |this, cx| {
            let found = read.await;
            this.update(cx, |this, cx| this.code_host_checked(found, cx)).ok();
        }));
    }

    /// The code host was looked at (a test hands it in).
    pub fn code_host_checked(&mut self, found: Option<CodeHost>, cx: &mut Context<Self>) {
        self.form.code_host_checked(found);
        cx.notify();
    }

    /// The config was read (a test hands it in).
    pub fn loaded(&mut self, config: Result<WorkflowConfig, String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(c) = &config {
            self.menu.set_file(c.project_path());
        }
        self.form.load(config);
        self.fill(window, cx);
        self.sync_workflow(cx);
        cx.notify();
    }

    /// Show the form's text in every field that doesn't hold it already.
    fn fill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (t, input) in &self.inputs {
            let text = self.form.text(*t).to_string();
            if input.read(cx).value() != text.as_str() {
                input.update(cx, |s, cx| s.set_value(text, window, cx));
            }
        }
    }

    /// Point the Default workflow and Code host Selects at the form: their
    /// choices, the current one, whether they take a pick and whether one is
    /// being saved.
    fn sync_workflow(&mut self, cx: &mut Context<Self>) {
        self.workflows = self.form.workflows();
        let current = self.workflows.iter().position(|w| w == self.form.default_workflow());
        let options = self.workflows.iter().map(|w| SelectOption::new(w.clone())).collect();
        let value = (current.is_none() && !self.form.default_workflow().is_empty())
            .then(|| SelectOption::new(self.form.default_workflow().to_string()));
        let (enabled, pending) = (self.form.editable(), self.workflow_pending);
        self.workflow.update(cx, |s, cx| {
            s.set_groups(vec![SelectGroup::new(options)], cx);
            s.set_selected(current, cx);
            s.set_value(value, cx);
            s.set_enabled(enabled, cx);
            s.set_pending(pending, cx);
        });
        let choices = self.form.git_host_choices();
        let options = choices.iter().map(|c| SelectOption::new(git_host_label(*c))).collect();
        let current = choices.iter().position(|c| *c == self.form.git_host());
        let pending = self.git_host_pending;
        self.git_host.update(cx, |s, cx| {
            s.set_groups(vec![SelectGroup::new(options)], cx);
            s.set_selected(current, cx);
            s.set_enabled(enabled, cx);
            s.set_pending(pending, cx);
        });
        for dark in [false, true] {
            let enabled = self.form.takes_icon(dark);
            self.files[usize::from(dark)].update(cx, |s, cx| s.set_enabled(enabled, cx));
        }
    }

    /// The save indicator follows the form's status.
    fn sync_save(&mut self, cx: &mut Context<Self>) {
        let status = self.form.status().clone();
        self.save.update(cx, |s, cx| s.follow(&status, cx));
    }

    /// The page's scroll, which the window's scrolling keys move.
    pub fn scroll(&self) -> &ScrollHandle {
        &self.scroll
    }

    /// Re-read the config when next drawn (the page was shown again), and
    /// forget the last visit's save outcome. A test's page reads no disk.
    pub fn reload_when_drawn(&mut self) {
        self.form.clear_status();
        self.menu.clear_error();
        self.reload = !cfg!(test);
    }

    #[cfg(any(test, feature = "visual-check"))]
    pub fn form(&self) -> &PropertiesForm {
        &self.form
    }

    /// `t`'s field.
    #[cfg(test)]
    pub fn input(&self, t: Text) -> Entity<InputState> {
        self.inputs[&t].clone()
    }

    /// The light, or the `dark`, icon's list of its machine's images.
    #[cfg(test)]
    pub fn icon_files(&self, dark: bool) -> Entity<Select> {
        self.files[usize::from(dark)].clone()
    }

    /// Whether the header's ⋯ menu is open.
    #[cfg(test)]
    pub fn menu_open(&self) -> bool {
        self.menu.is_open()
    }

    /// Type `text` into `t` and commit it (a visual state: a refused
    /// value's error line).
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_enter(&mut self, t: Text, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.inputs[&t].update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
        self.commit(window, cx);
    }

    /// Show `found` as the project's code host, in place of a look still in
    /// flight (the fixture project's folder isn't the frame's subject).
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_code_host(&mut self, found: shelbi_state::git_host::Capabilities, cx: &mut Context<Self>) {
        self.check = None;
        self.code_host_checked(Some(CodeHost { setting: self.form.git_host(), found }), cx);
    }

    /// Show the project with the icons `light` and `dark`, unsaved (a visual
    /// state). Its key, for their pictures.
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_icons(&mut self, light: &str, dark: &str, cx: &mut Context<Self>) -> shelbi_app::source::ProjectKey {
        let _ = self.form.choose_icon(false, light);
        let _ = self.form.choose_icon(true, dark);
        self.sync_workflow(cx);
        cx.notify();
        self.handle.key().clone()
    }

    /// Show a failed write's callout and the ⋯ menu open (a visual state):
    /// a Repository edit whose write failed.
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_failed(&mut self, error: &str, window: &mut Window, cx: &mut Context<Self>) {
        let repo = "git@github.com:jlong/shelbi.git";
        self.inputs[&Text::Repository].update(cx, |s, cx| s.set_value(repo.to_string(), window, cx));
        self.form.set_text(Text::Repository, repo);
        if self.form.commit().is_some() {
            let _ = self.form.saved_result(Err(error.to_string()));
        }
        self.menu.offscreen_open();
        self.sync_save(cx);
        cx.notify();
    }

    /// A field's text changed.
    fn typed(&mut self, t: Text, cx: &mut Context<Self>) {
        let text = self.inputs[&t].read(cx).value().to_string();
        if text != self.form.text(t) {
            self.form.set_text(t, &text);
            cx.notify();
        }
    }

    /// ↑ / ↓ in an interval field: step its number by 1, or 10 with ⇧
    /// (never below 0). It saves when committed, as typing does.
    fn step(&mut self, t: Text, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let key = if up { "up" } else { "down" };
        let Some(by) = controls::number_step(key, window.modifiers().shift) else { return };
        let input = self.inputs[&t].clone();
        let now = input.read(cx).value().trim().parse::<i64>().unwrap_or(0);
        let next = (now + by).max(0).to_string();
        input.update(cx, |s, cx| s.set_value(next.clone(), window, cx));
        self.form.set_text(t, &next);
        cx.notify();
    }

    /// Check the fields and save what changed.
    pub fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What each field holds now (a paste or a programmatic set sends no
        // Change).
        for t in props::TEXTS {
            let text = self.inputs[&t].read(cx).value().to_string();
            if text != self.form.text(t) {
                self.form.set_text(t, &text);
            }
        }
        let next = self.form.commit();
        self.sync_save(cx);
        cx.notify();
        if let Some(config) = next {
            self.save(config, window, cx);
        }
    }

    /// Retry a failed write: read the file again (a write refused as stale
    /// needs its new hash), then save what's still changed.
    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.handle.source.clone();
        let read = cx.background_executor().spawn(async move { source.workflow_config() });
        cx.spawn_in(window, async move |this, cx| {
            let config = read.await;
            this.update_in(cx, |this, window, cx| {
                this.loaded(config, window, cx);
                this.commit(window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Write `config` off the UI thread; a commit queued behind it follows.
    fn save(&mut self, config: WorkflowConfig, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.handle.clone();
        let label_before = self.form.config().and_then(|c| c.properties().label.clone());
        let icon_before = self.form.config().and_then(|c| c.properties().icon.clone());
        let save = cx.background_executor().spawn(async move { props::save(&store, &config) });
        cx.spawn_in(window, async move |this, cx| {
            let done = save.await;
            this.update_in(cx, |this, window, cx| {
                let next = this.form.saved_result(done);
                this.workflow_pending = false;
                this.git_host_pending = false;
                this.fill(window, cx);
                this.sync_workflow(cx);
                this.sync_save(cx);
                cx.notify();
                // A new name shows on the tab and the sidebar header: the
                // catalog reads it again (the shown project's model follows
                // on its next refresh).
                let label_after = this.form.config().and_then(|c| c.properties().label.clone());
                if label_after != label_before {
                    if let Some(catalog) = cx.try_global::<crate::projects::Catalog>().cloned() {
                        catalog.refresh(|| {});
                    }
                }
                // And a new icon on the project's tab in every window.
                if this.form.config().and_then(|c| c.properties().icon.clone()) != icon_before {
                    project_icons::recheck(this.handle.key(), cx);
                }
                match next {
                    Some(next) => this.save(next, window, cx),
                    None => this.check_code_host(cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Pick `name` as the default workflow.
    pub fn choose_workflow(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(config) = self.form.choose_workflow(name) {
            self.workflow_pending = true;
            self.save(config, window, cx);
        }
        self.sync_workflow(cx);
        self.sync_save(cx);
        cx.notify();
    }

    /// Pick where the repository lives (`None`: automatic).
    pub fn choose_git_host(&mut self, choice: Option<shelbi_core::GitHost>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(config) = self.form.choose_git_host(choice) {
            self.git_host_pending = true;
            self.save(config, window, cx);
        }
        self.sync_workflow(cx);
        self.sync_save(cx);
        cx.notify();
    }

    /// Choose the light, or the `dark`, icon in the native panel, which starts
    /// in the project's folder and takes only images. (A project on another
    /// machine lists the images there instead, [`Self::list_icons`].)
    fn browse_icon(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.handle.key().name.clone();
        let folder = cx.background_executor().spawn(async move { project_icon::folder_of(&project) });
        cx.spawn_in(window, async move |this, cx| {
            let picked = match folder.await {
                Ok(folder) => {
                    let message = "Choose an image in the project\u{2019}s folder.";
                    let panel = this.update(cx, |_, _| open_panel::choose_file(&folder, message, open_panel::Kind::Icon));
                    let Ok(panel) = panel else { return };
                    panel.await.ok().flatten().map(Ok)
                }
                Err(why) => Some(Err(why)),
            };
            let Some(picked) = picked else { return };
            this.update_in(cx, |this, window, cx| match picked {
                Ok(path) => this.choose_icon(dark, path.to_string_lossy().into_owned(), window, cx),
                Err(why) => this.refuse_icon(dark, why, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Fill the light, or the `dark`, icon's list with the images in the
    /// project's folder on its machine.
    fn list_icons(&mut self, dark: bool, cx: &mut Context<Self>) {
        let files = self.files[usize::from(dark)].clone();
        files.update(cx, |s, cx| s.set_note(Some("Looking for images\u{2026}".into()), cx));
        let link = self.handle.link.clone();
        let read = cx.background_executor().spawn(async move { project_icon::ask(&link, IconRequest::Candidates) });
        cx.spawn(async move |this, cx| {
            let (found, note) = match read.await {
                Ok(IconReply::Candidates(found)) => (found, None),
                Ok(IconReply::Checked(_)) => return,
                Err(why) => (Vec::new(), Some(SharedString::from(why))),
            };
            this.update(cx, |this, cx| {
                let options = found.iter().map(|path| SelectOption::new(path.clone())).collect();
                this.listed[usize::from(dark)] = found;
                files.update(cx, |s, cx| {
                    s.set_groups(vec![SelectGroup::new(options)], cx);
                    s.set_note(note, cx);
                });
            })
            .ok();
        })
        .detach();
    }

    /// Make the file at `path` the light, or the `dark`, icon, once its
    /// project's machine has checked it: it's saved, or the row says why it
    /// can't be one.
    pub fn choose_icon(&mut self, dark: bool, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.form.refuse_icon(dark, None);
        cx.notify();
        let link = self.handle.link.clone();
        let check = cx.background_executor().spawn(async move { project_icon::ask(&link, IconRequest::Check { path }) });
        cx.spawn_in(window, async move |this, cx| {
            let checked = match check.await {
                Ok(IconReply::Checked(checked)) => checked.map_err(|e| e.to_string()),
                Ok(IconReply::Candidates(_)) => return,
                Err(why) => Err(why),
            };
            this.update_in(cx, |this, window, cx| match checked {
                Ok(path) => {
                    let next = this.form.choose_icon(dark, &path);
                    this.save_icon(next, window, cx);
                }
                Err(why) => this.refuse_icon(dark, why, cx),
            })
            .ok();
        })
        .detach();
    }

    fn refuse_icon(&mut self, dark: bool, why: String, cx: &mut Context<Self>) {
        self.form.refuse_icon(dark, Some(why));
        cx.notify();
    }

    /// Take the light, or the `dark`, icon away.
    fn remove_icon(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.form.remove_icon(dark);
        self.save_icon(next, window, cx);
    }

    fn save_icon(&mut self, next: Option<WorkflowConfig>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(config) = next {
            self.save(config, window, cx);
        }
        self.sync_workflow(cx);
        self.sync_save(cx);
        cx.notify();
    }

    /// The eyebrow: the project's name (its ID until the YAML reads), with
    /// its host for a remote project.
    fn eyebrow(&self) -> String {
        let key = self.handle.key();
        let name = self
            .form
            .config()
            .and_then(|c| c.properties().label.clone())
            .unwrap_or_else(|| key.name.clone());
        ui::eyebrow(&name, key.host())
    }

    /// A text field's row: an inline row, its field 280 wide (an interval's
    /// a number field with "sec" inside it).
    fn text_row(&self, t: Text, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let selector = text_selector(t);
        let input = &self.inputs[&t];
        let placeholder = Some(SharedString::from(self.form.placeholder(t)));
        let invalid = self.form.error(t).is_some();
        let (content, focused) = input_field(input, placeholder, t.mono(), window, cx);
        let field = if t.numeric() {
            controls::number_field(content, SECONDS_UNIT, focused, invalid, theme)
                .capture_action(cx.listener(move |this, _: &MoveUp, window, cx| {
                    cx.stop_propagation();
                    this.step(t, true, window, cx);
                }))
                .capture_action(cx.listener(move |this, _: &MoveDown, window, cx| {
                    cx.stop_propagation();
                    this.step(t, false, window, cx);
                }))
        } else {
            let field = if invalid {
                controls::invalid_field(content, focused, theme)
            } else {
                controls::field(content, focused, theme)
            };
            field.w(px(ui::control_w::TEXT))
        };
        let field_selector = format!("{selector}-field");
        let row = ui::row_inline(selector, t.label(), theme)
            .control(field.debug_selector(move || field_selector))
            .error(self.form.error(t).map(str::to_string))
            .disabled(!self.form.editable());
        match t.help() {
            Some(help) => row.description(help).into_any_element(),
            None => row.into_any_element(),
        }
    }

    /// The Icon or the Dark icon row: its picture and path in a field, then
    /// Choose… and, once it's set, Remove. Why it isn't on the tab goes under
    /// the label.
    fn icon_row(&self, dark: bool, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let id = icon_selector(dark);
        let part = |name: &str| SharedString::from(format!("{id}-{name}"));
        let selector = |name: SharedString| move || name.to_string();
        let key = self.handle.key();
        let path = self.form.icon_path(dark).map(|path| SharedString::from(path.to_string()));
        let own = path.is_some();
        let two = self.form.icon_path(true).is_some();
        let picture = self.form.icon().and_then(|_| project_icons::preview(key, dark && own, window.scale_factor(), cx));
        let preview = picture.map(|icon| {
            div()
                .debug_selector(selector(part("preview")))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(PREVIEW_CHIP))
                .rounded(px(4.0))
                // The other mode's icon may not show on this one's
                // background.
                .when(two && dark != theme.is_dark(), |d| d.bg(theme.text_loud))
                .child(img(icon.whole).size(px(PREVIEW_SIDE)))
        });
        let said = if dark && self.form.icon().is_some() { SAME_AS_ICON } else { NO_ICON };
        let text = match &path {
            Some(path) => controls::mono(div()).flex().flex_1().min_w_0().child(middle_truncate(path.clone()).keep_file_name()),
            None => div().flex_1().min_w_0().truncate().text_color(theme.muted).child(said),
        };
        let content = div().flex().flex_row().flex_1().min_w_0().items_center().gap(px(6.0)).children(preview).child(text);
        let why = self.form.icon_refused(dark).map(str::to_string);
        let why = why.or_else(|| project_icons::problem(key, dark, cx).filter(|_| own));
        let field = if why.is_some() { controls::invalid_field(content, false, theme) } else { controls::field(content, false, theme) };
        let field = field
            .pl(px(6.0))
            .flex_1()
            .min_w_0()
            .id(part("path"))
            .debug_selector(selector(part("path")))
            .when_some(path, |d, path| d.tooltip(style::tooltip(path)));
        let button = |name, label| style::button(part(name), label, ButtonKind::Secondary, ButtonSize::Small, false, theme).whitespace_nowrap();
        let choose = if self.handle.link.is_remote() {
            self.files[usize::from(dark)].clone().into_any_element()
        } else {
            button("choose", "Choose\u{2026}")
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.browse_icon(dark, window, cx)))
                .into_any_element()
        };
        let remove = own.then(|| {
            button("remove", "Remove").on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.remove_icon(dark, window, cx)))
        });
        // Room for the row's help beside it.
        let narrow = window.viewport_size().width < px(ICON_NARROW_WINDOW);
        let width = if !own { ui::control_w::TEXT } else if narrow { ICON_NARROW_W } else { ICON_W };
        let control = div().flex().flex_row().items_center().gap(px(8.0)).w(px(width)).child(field).child(choose).children(remove);
        ui::row_inline(id, icon_label(dark), theme)
            .description(icon_help(dark))
            .control(control)
            .error(why)
            .disabled(!self.form.takes_icon(dark))
            .into_any_element()
    }

    /// The Default workflow row: the Select, 220 wide.
    fn workflow_row(&self, theme: &Theme) -> AnyElement {
        ui::row_inline(WORKFLOW_SELECT, DEFAULT_WORKFLOW_LABEL, theme)
            .description(DEFAULT_WORKFLOW_HELP)
            .control(self.workflow.clone())
            .into_any_element()
    }

    /// The Code host row: its Select, over what the choice means or why it
    /// doesn't work, with Check Again.
    fn git_host_row(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let row = ui::row_inline(GIT_HOST_SELECT, GIT_HOST_LABEL, theme).control(self.git_host.clone());
        match self.form.git_host_note() {
            GitHostNote::Help(help) => row.description(help),
            GitHostNote::Warning(why) => {
                let again = style::button("properties-check-again", CHECK_AGAIN, ButtonKind::Secondary, ButtonSize::Small, false, theme)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.check_code_host(cx)));
                row.warning(why, Some(again.into_any_element()))
            }
        }
        .into_any_element()
    }

    /// The callouts under the header: the YAML didn't read, the last write
    /// failed, the YAML didn't open.
    fn callouts(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        let file = self.menu.file_name();
        if let Some(e) = self.form.unreadable() {
            let retry = style::button("properties-retry-read", "Retry", ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.load(window, cx)));
            let message = file.as_ref().map_or_else(|| UNREADABLE.to_string(), |f| format!("Couldn't read {f}."));
            out.push(
                ui::callout("properties-unreadable", CalloutTone::Error, message, theme)
                    .detail(e.to_string())
                    .action(retry)
                    .into_any_element(),
            );
        }
        if let SaveStatus::Failed(e) = self.form.status() {
            let retry = style::button("properties-retry-save", "Retry", ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.retry(window, cx)));
            let message = match &file {
                Some(f) => format!("Couldn't save {f}."),
                None => "Couldn't save the project's settings.".to_string(),
            };
            out.push(
                ui::callout("properties-save-error", CalloutTone::Error, message, theme)
                    .detail(e.clone())
                    .action(retry)
                    .into_any_element(),
            );
        }
        out.extend(self.menu.callout("properties", theme));
        out
    }
}

impl Render for PropertiesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        if std::mem::take(&mut self.reload) {
            self.load(window, cx);
        }
        let mut page = ui::page("settings-properties", self.eyebrow(), TITLE, &theme)
            .track_scroll(&self.scroll)
            .save_indicator(self.save.clone());
        if let Some(menu) = self.menu.render("settings-properties", "settings-properties-menu-panel", &self.handle.link, &theme, cx, |p: &mut Self| &mut p.menu) {
            page = page.menu(menu);
        }
        for c in self.callouts(&theme, cx) {
            page = page.callout(c);
        }
        let project = ui::card("properties-project-card", &theme)
            .child(self.text_row(Text::Label, &theme, window, cx))
            .children([false, true].map(|dark| self.icon_row(dark, &theme, window, cx)))
            .children([Text::Repository, Text::DefaultBranch].map(|t| self.text_row(t, &theme, window, cx)))
            .child(self.workflow_row(&theme))
            .child(self.git_host_row(&theme, cx));
        let polling = ui::card("properties-polling-card", &theme)
            .children([Text::PollInterval, Text::ReconcileInterval].map(|t| self.text_row(t, &theme, window, cx)));
        page.child(ui::section("properties-project", &theme).title(DETAILS_SECTION).child(project))
            .child(ui::section("properties-polling", &theme).title(POLLING_SECTION).child(polling))
    }
}
