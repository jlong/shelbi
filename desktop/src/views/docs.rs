//! The Documentation (`docs-desktop-tree`): its tree in the leading column, pushed
//! in place of the sidebar as Settings' and a workspace's panels are
//! (`column_swap`), and the shown document (or the set-up screen) in the
//! main area.
//!
//! ```text
//! ┌────────────────────────┬──────────────────────────────────────────────┐
//! │ ‹  Documentation          ＋ 🗀 ◧ │  Plans › OpenCode integration                │
//! │ 🔍 Search               │ ──────────────────────────────────────────── │
//! │ ▾ 🗀 Plans              │  # OpenCode integration                      │
//! │ │   📄 Awareness v2     │                                              │
//! │ │   📄 OpenCode integ…  │  ## Context                                  │
//! │ │ ▸ 🗀 Archive          │                                              │
//! │ ▸ 🗀 Research           │                                              │
//! │   📄 README             │                                              │
//! │ ● Synced · 2m ago      │                                              │
//! └────────────────────────┴──────────────────────────────────────────────┘
//! ```
//!
//! The tree is VS Code's: chevrons and indent guides; a folder's emoji icon
//! (its `.contextstore/settings.yml`) or the folder drawing, a document's
//! drawing; rows show a document's title, its file name in the tooltip. A
//! click or Enter opens a document (Enter on the one already open, or F2,
//! renames it in place), ↑ ↓ move, ← → close and open folders (VS Code's
//! rules, [`shelbi_app::docs_tree`]); Delete trashes with an Undo bar; ⌘N
//! and ⇧⌘N make a document and a folder in the selected folder and rename
//! them in place; a drag moves into a folder, and between folders reorders
//! them (the docs' `folderOrder`); the context menu has New Document, New
//! Folder, Rename, Duplicate, Move to…, Reveal in Finder, Copy Path and
//! Delete; the filter box narrows the rows. The open folders and the open
//! document are kept per project (the window's view state).
//!
//! Opening the Documentation puts the keyboard in Search
//! ([`DocsView::focus_search`]), which walks the tree too: ↑ ↓ move the
//! selection, Return opens it and goes to it in the content pane (on the
//! document already open it does nothing more, and it never renames) or
//! opens and closes a folder, ← → close and open folders while Search is
//! empty, Esc clears the text, then goes back, F2 renames and ⇧⌘N makes a
//! folder. Every other key edits the text, so nothing typed there deletes a
//! document. Coming back to a Documentation that was showing gives the
//! keyboard to whichever part had it ([`DocsView::take_keys`]).
//!
//! The focus keys step between the column and the content pane. Ctrl+L goes
//! to the open document, or to the pane itself while none shows
//! ([`DocsView::focus_content`]), where ↑ ↓, Page Up, Page Down, Home and
//! End scroll a conflict, the set-up screen has its own keys and Esc goes to
//! the tree. Ctrl+H goes back to Search or the tree, whichever had it last
//! ([`DocsView::focus_column`]).
//!
//! Every read and write goes to the hub's docs service through the window's
//! link ([`shelbi_app::docs::ask`]): this machine's hub, or the far one for a
//! remote project tab. While the Documentation shows, its pushed changes
//! ([`shelbi_app::docs_sub`]) re-read the tree, the open document and the
//! footer's sync status, so `shelbi docs new` shows up within moments. A
//! finished sync and a reconnected stream read the tree again too, so a
//! pull's change the stream missed (the hub restarted) still shows. The
//! view also tells the hub it is shown ([`SyncOp::Active`]), so the hub
//! pulls on its faster clock.
//!
//! A project without docs shows its first run in the main area
//! ([`super::docs_onboarding`]): an intro, then where the docs should live,
//! and nothing is created until its Set up docs is pressed. The open document is edited in place, its
//! saves going through the hub ([`doc`]). A document the sync couldn't merge
//! is resolved in the conflict inspector ([`conflict`]), from the notice over
//! the footer or the bar over the document.
//!
//! The main area looks like the pages beside it: it sits on the canvas, as
//! they do, and the document's body is the terminal font size
//! ([`doc::body_size`], `TerminalSettings::font_size`) with headings and code
//! scaled from it, following ⌘+ ⌘− ⌘0 and Settings live. It keeps the prose
//! font; the tree column and the header keep the UI's sizes.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, AnyElement, App, ClickEvent, ClipboardItem, Context, DragMoveEvent, Entity, EventEmitter, Focusable,
    FocusHandle, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, ScrollHandle, SharedString, Subscription, Task, Window,
};
use gpui_kit::component::input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveLeft, MoveRight, MoveUp};
use shelbi_app::nav::View;
use shelbi_app::settings::store::Store;
use shelbi_app::settings::docs::{self as wk, Ask, Tone};
use shelbi_app::source::{ProjectHandle, ProjectKey};
use shelbi_app::docs::{Author, DocsFailure, DocsReply, DocsRequest, DocsStatus, FailureKind, NodeKind, SaveKind, SyncOp};
use shelbi_app::docs_sub::{DocsMove, DocsWake, SyncWatch};
use shelbi_app::docs_tree::{TreeRow, DocsTree};
use shelbi_app::docs_tree_edit::{self as edit, DropAt};
use shelbi_state::keymap::Key;

use super::{scroll_keys, sidebar, task_panel};
use crate::assets::{heroicon, icons, Icon};
use crate::elements::placed::placed;
use crate::elements::terminal::settings::TerminalSettings;
use crate::panes::header::PaneHeader;
use crate::theme::fold::{self, Folds};
use crate::theme::motion::{self, SharedTrack, SlideTrack};
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography, ROW_RADIUS};
use crate::theme::Theme;
use crate::keys::chord_from_keystroke;
use crate::window_state::DocsKeys;

#[path = "docs_document.rs"]
pub mod doc;
#[path = "docs_conflict.rs"]
pub mod conflict;
#[path = "docs_contents.rs"]
pub mod contents;

use doc::History;

/// A tree row's height.
pub const ROW_H: f32 = 26.0;
/// How far each level steps in.
pub const INDENT: f32 = 12.0;
/// The column's inset either side of the rows.
const PAD_X: f32 = 8.0;
/// How long the Undo bar stays after a delete.
pub const UNDO_FOR: Duration = Duration::from_secs(8);
/// How often a shown Documentation tells the hub so (its fast pull clock lasts a
/// minute and a half).
const ACTIVE_EVERY: Duration = Duration::from_secs(60);
/// The context menu's width.
const MENU_W: f32 = 220.0;
/// The document a just-set-up docs opens on.
const README: &str = "README.md";

/// The hub (and config store) a test's or the visual check's Documentation uses
/// instead of the window's link, set as a global before the Documentation is built.
/// Under `cfg(test)` without one, the Documentation asks no hub at all: asking a
/// real one would start a daemon on demand.
#[cfg(any(test, feature = "visual-check"))]
#[derive(Clone)]
pub struct DocsPorts {
    pub ask: Ask,
    pub store: Store,
}

#[cfg(any(test, feature = "visual-check"))]
impl gpui::Global for DocsPorts {}

/// What the Documentation asks of the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocsEvent {
    /// The ‹ button, or Esc in the tree or an empty Search: back to the view it was opened over.
    Back,
    /// The header's Toggle sidebar.
    Collapse,
    /// The open folders or the open document changed: worth remembering.
    Remember,
    /// Return in Search gave the content pane the keyboard: the main pane
    /// has the window's focus now, whichever pane had it.
    ToContent,
    /// The document menu's Print…: print the open document.
    Print,
}

/// What the context menu is about, and which list it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Menu {
    /// The row it was opened on; `None` for the empty space under the rows
    /// (the docs' top level).
    pub path: Option<String>,
    /// Showing Move to…'s folders instead of the actions.
    pub moving: bool,
}

/// A rename in place.
struct Rename {
    path: String,
    input: Entity<InputState>,
    error: Option<String>,
    /// A document just made: what's typed is its title, which names its file.
    titles: bool,
    /// Asked for from Search, which has the keyboard again after.
    from_search: bool,
    _sub: Subscription,
}

/// The Undo bar after a delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undo {
    pub token: String,
    pub label: String,
    pub until: Instant,
    /// The deleted documents' tables of contents the user showed or hid.
    contents: Vec<(String, bool)>,
}

/// What a dragged row carries.
#[derive(Debug, Clone)]
pub struct DocsDrag {
    pub path: String,
    title: SharedString,
    icon: Icon,
}

/// The row that follows the pointer during a drag.
pub struct DocsDragGhost {
    title: SharedString,
    icon: Icon,
}

impl Render for DocsDragGhost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).opaque();
        style::popover(div(), &theme)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .h(px(ROW_H))
            .px(px(8.0))
            .type_style(Type::Base)
            .text_color(theme.foreground)
            .child(heroicon(self.icon).text_color(theme.icon))
            .child(self.title.clone())
    }
}

/// The Documentation: the tree's state, the open document, the sync status and the
/// set-up form, for one project.
pub struct DocsView {
    focus: FocusHandle,
    /// The content pane's own focus: it has the keyboard there while no
    /// document's editor shows to take it.
    content: FocusHandle,
    /// Which part had the keyboard last: where it goes back to.
    keys: DocsKeys,
    /// Which part of the column had it last, Search or the tree: where
    /// Ctrl+H goes.
    column_keys: DocsKeys,
    /// Search isn't there yet (the docs are still being read): the tree
    /// holds the keyboard for it.
    keys_wait: bool,
    /// The tree's scroll.
    scroll: ScrollHandle,
    /// The open document's headings, as last read.
    outlined: contents::Outlined,
    ask: Ask,
    /// The project's config (the set-up writes its `docs:` block).
    store: Store,
    /// Whose docs these are.
    project: ProjectKey,
    /// The project's machine is this one (Reveal in Finder needs it).
    local: bool,
    tree: DocsTree,
    /// Whether a sync just finished, from the pushed statuses: the tree is
    /// read again then.
    sync_watch: SyncWatch,
    /// The hub's answer to the last Status: `None` before one lands.
    status: Option<Result<DocsStatus, String>>,
    /// Why the tree couldn't be read.
    tree_error: Option<String>,
    /// The last edit's failure, shown over the footer.
    notice: Option<String>,
    filter: Entity<InputState>,
    rename: Option<Rename>,
    /// A new entry made by ⌘N / ⇧⌘N, renamed once the tree shows it.
    rename_when_shown: Option<String>,
    menu: Option<Menu>,
    menu_anchor: style::Anchor,
    /// Where the selection goes once the next tree read shows it (after a
    /// move).
    pending_select: Option<String>,
    /// The row and edge a drag hovers.
    drop_target: Option<(String, DropAt)>,
    undo: Option<Undo>,
    /// The document shown in the main area; whether its read landed (or
    /// why it failed).
    open: Option<String>,
    doc: Option<Result<(), String>>,
    /// The open document's editor and its saves, once read.
    pane: Option<doc::DocPane>,
    /// Who last changed the open document, and when.
    updated: Option<shelbi_app::docs_document::Updated>,
    /// The document's history, while its list is open.
    history: Option<History>,
    /// Where the header's ⋮ is.
    history_anchor: style::Anchor,
    /// The save debounce's wake.
    save_timer: Option<Task<()>>,
    /// The conflict inspector, over the main area in place of the document.
    conflict: Option<conflict::ConflictPane>,
    /// The first run, while the project has no docs (built when the hub
    /// first says so).
    onboarding: Option<(Entity<super::docs_onboarding::DocsSetupView>, Subscription)>,
    /// Open the README once the tree just set up reads in.
    open_readme: bool,
    /// Increments on every reload, so a stale answer is dropped.
    generation: u64,
    shown: bool,
    live: Option<(shelbi_app::changes::ChangeSubscription, Task<()>)>,
    last_active: Option<Instant>,
    /// The link, for its subscription; `None` in a test.
    handle: Option<ProjectHandle>,
    /// Its images, when it's on another machine.
    pub(super) far: Option<crate::far_files::Using>,
    /// The selected row's chip sliding between rows: the main sidebar's
    /// slide ([`SlideTrack`]), measured over the tree's rows.
    track: SharedTrack,
    /// The folders folding open or closed, by path: the main sidebar's
    /// section fold ([`Folds`]).
    folds: Folds<String>,
    /// The filter the chip last saw: a change of it snaps the chip to its
    /// row instead of sliding it.
    chip_filter: String,
    /// The leading column is moving (the window's push, its hide or show):
    /// the chip is placed on its row, not slid.
    placing: bool,
    /// The frame's time and the Reduce Motion setting: the window's, so a
    /// test drives both.
    clock: Rc<dyn Fn() -> Instant>,
    reduce_motion: Rc<dyn Fn() -> bool>,
    _subs: Vec<Subscription>,
}

/// How one tree row is drawn this frame.
#[derive(Debug, Clone, Copy)]
struct RowMotion {
    /// The row's index in [`DocsTree::rows`]; `None` while it folds away
    /// (drawn, but no longer clickable).
    ix: Option<usize>,
    /// The selection chip rests on its row (it isn't sliding).
    chip_inline: bool,
    /// How open a folder's body is (its chevron's turn): 0 to 1.
    openness: f32,
}

impl EventEmitter<DocsEvent> for DocsView {}

impl DocsView {
    /// The Documentation of `handle`'s project, with `expanded` folders open and
    /// `open` shown (where the project was left). Reads nothing until
    /// [`Self::show`].
    pub fn new(
        handle: &ProjectHandle,
        expanded: Vec<String>,
        open: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(any(test, feature = "visual-check"))]
        if let Some(ports) = cx.try_global::<DocsPorts>().cloned() {
            let mut view = Self::with_ask(ports.ask, ports.store, !handle.link.is_remote(), window, cx);
            view.project = handle.key().clone();
            view.tree.set_expanded(expanded);
            view.open = open;
            view.far = crate::far_files::using(&handle.link, cx);
            return view;
        }
        let link = handle.link.clone();
        let ask: Ask = if cfg!(test) {
            Arc::new(|_| DocsReply::failed(shelbi_app::docs::FailureKind::Failed, "no hub in a test"))
        } else {
            Arc::new(move |req| shelbi_app::docs::ask(&link, req))
        };
        let store: Store = Arc::new(handle.clone());
        let mut view = Self::with_ask(ask, store, !handle.link.is_remote(), window, cx);
        view.project = handle.key().clone();
        view.handle = Some(handle.clone());
        view.far = crate::far_files::using(&handle.link, cx);
        view.tree.set_expanded(expanded);
        view.open = open;
        view
    }

    /// A Documentation that asks `ask` (a test's fake hub) and follows nothing.
    pub fn with_ask(ask: Ask, store: Store, local: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let mut subs = vec![cx.subscribe_in(&filter, window, |this, input, event: &InputEvent, _, cx| {
            match event {
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    this.tree.set_filter(text);
                    this.tree.select_first_match();
                    this.scroll_to_selected();
                    cx.notify();
                }
                InputEvent::Focus => this.took_keys(DocsKeys::Search),
                InputEvent::PressEnter { .. } | InputEvent::Blur => {}
            }
        })];
        let focus = cx.focus_handle();
        subs.push(cx.on_focus(&focus, window, |this, _, _| {
            if !this.keys_wait {
                this.took_keys(DocsKeys::Tree);
            }
        }));
        // On itself or on a control in it (the set-up screen's fields).
        let content = cx.focus_handle();
        subs.push(cx.on_focus_in(&content, window, |this, _, _| this.took_keys(DocsKeys::Document)));
        // ⌘+ ⌘− ⌘0 and Settings' terminal font size resize the open
        // document as they do the terminals.
        subs.push(cx.observe_global::<TerminalSettings>(|this, cx| this.apply_body_size(cx)));
        // Another window of the project may show the same document.
        subs.push(cx.observe_global::<contents::Shown>(|_, cx| cx.notify()));
        DocsView {
            focus,
            content,
            keys: DocsKeys::default(),
            column_keys: DocsKeys::default(),
            keys_wait: false,
            scroll: ScrollHandle::new(),
            outlined: Default::default(),
            ask,
            store,
            project: ProjectKey::local(""),
            local,
            tree: DocsTree::new(),
            sync_watch: SyncWatch::default(),
            status: None,
            tree_error: None,
            notice: None,
            filter,
            rename: None,
            rename_when_shown: None,
            menu: None,
            menu_anchor: Default::default(),
            pending_select: None,
            drop_target: None,
            undo: None,
            open: None,
            doc: None,
            pane: None,
            updated: None,
            history: None,
            history_anchor: Default::default(),
            save_timer: None,
            conflict: None,
            onboarding: None,
            open_readme: false,
            generation: 0,
            shown: false,
            live: None,
            last_active: None,
            handle: None,
            far: None,
            track: SlideTrack::shared(),
            folds: Folds::default(),
            chip_filter: String::new(),
            placing: false,
            clock: Rc::new(Instant::now),
            reduce_motion: Rc::new(crate::platform::motion::reduce_motion),
            _subs: subs,
        }
    }

    /// Run the tree's motion on `clock` and `reduce_motion` (the window's).
    pub fn set_motion(&mut self, clock: Rc<dyn Fn() -> Instant>, reduce_motion: Rc<dyn Fn() -> bool>) {
        self.clock = clock;
        self.reduce_motion = reduce_motion;
    }

    /// The leading column is moving (or the tree isn't its occupant): the
    /// chip is placed on its row rather than slid. Set by the window each
    /// frame it draws the tree.
    pub fn set_placing(&mut self, placing: bool) {
        self.placing = placing;
    }

    /// Change the tree's open folders with `change`, folding each folder
    /// it opens or closes as the sidebar folds a section. A filter opens
    /// what it shows itself, so nothing folds while one is typed.
    fn fold(&mut self, change: impl FnOnce(&mut DocsTree)) {
        let before: BTreeSet<String> = self.tree.expanded().map(str::to_string).collect();
        change(&mut self.tree);
        if !self.tree.filter().trim().is_empty() {
            return;
        }
        let after: BTreeSet<String> = self.tree.expanded().map(str::to_string).collect();
        let (now, reduce) = ((self.clock)(), (self.reduce_motion)());
        for path in before.symmetric_difference(&after) {
            self.folds.toggle(path.clone(), !after.contains(path), now, reduce);
        }
    }

    /// Whether folder `path` is folding open or closed at the view's clock.
    #[cfg(test)]
    pub fn is_folding(&self, path: &str) -> bool {
        let now = (self.clock)();
        let key = path.to_string();
        self.folds.is_folding(&key, true, now) || self.folds.is_folding(&key, false, now)
    }

    /// Whether the selection chip is sliding between rows.
    #[cfg(test)]
    pub fn chip_sliding(&self) -> bool {
        self.track.borrow().is_sliding()
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    #[cfg(any(test, feature = "visual-check"))]
    pub fn tree(&self) -> &DocsTree {
        &self.tree
    }

    /// The document shown in the main area.
    pub fn open_path(&self) -> Option<&str> {
        self.open.as_deref()
    }

    /// The open folders, for the window to remember.
    pub fn expanded(&self) -> Vec<String> {
        self.tree.expanded().map(str::to_string).collect()
    }

    #[cfg(test)]
    pub fn menu(&self) -> Option<&Menu> {
        self.menu.as_ref()
    }

    #[cfg(test)]
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// The path a rename in place is open on.
    #[cfg(test)]
    pub fn renaming(&self) -> Option<&str> {
        self.rename.as_ref().map(|r| r.path.as_str())
    }

    /// Ask `ask` from now on (a test's hub that changes its answers).
    #[cfg(test)]
    pub fn set_ask_for_test(&mut self, ask: Ask, cx: &mut Context<Self>) {
        if let Some((view, _)) = &self.onboarding {
            view.update(cx, |v, _| v.set_ask_for_test(ask.clone()));
        }
        self.ask = ask;
    }

    #[cfg(test)]
    pub fn rename_input(&self) -> Option<Entity<InputState>> {
        self.rename.as_ref().map(|r| r.input.clone())
    }

    // --- the keyboard --------------------------------------------------------

    /// Search's focus.
    #[cfg(test)]
    pub fn search_focus(&self, cx: &App) -> FocusHandle {
        self.filter.read(cx).focus_handle(cx)
    }

    /// The content pane's own focus.
    #[cfg(test)]
    pub fn content_handle(&self) -> &FocusHandle {
        &self.content
    }

    /// Which part had the keyboard last.
    pub fn keys(&self) -> DocsKeys {
        self.keys
    }

    /// Which part of the column had the keyboard last.
    pub fn column_keys(&self) -> DocsKeys {
        self.column_keys
    }

    /// The part the keyboard goes to when the window hands it over
    /// ([`Self::take_keys`]), and the one Ctrl+H goes to: where the project
    /// was left.
    pub fn set_keys(&mut self, keys: DocsKeys, column: DocsKeys) {
        self.note_keys(column);
        self.note_keys(keys);
    }

    fn note_keys(&mut self, keys: DocsKeys) {
        self.keys = keys;
        if keys != DocsKeys::Document {
            self.column_keys = keys;
        }
    }

    fn took_keys(&mut self, keys: DocsKeys) {
        self.note_keys(keys);
        self.keys_wait = false;
    }

    fn is_set_up(&self) -> bool {
        matches!(&self.status, Some(Ok(s)) if s.set_up)
    }

    /// The Documentation was opened: the keyboard goes to Search, its text
    /// selected so typing replaces it. A project without docs has no Search
    /// (the tree keeps the keyboard), and one whose docs are still being
    /// read gets it once they're in.
    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.note_keys(DocsKeys::Search);
        self.keys_wait = !self.is_set_up();
        if self.keys_wait {
            self.focus.focus(window, cx);
            self.settle_keys(window, cx);
            return;
        }
        self.filter.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        cx.notify();
    }

    /// The keyboard goes to the tree.
    pub fn focus_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.took_keys(DocsKeys::Tree);
        self.focus.focus(window, cx);
    }

    /// The keyboard comes back to the Documentation (the palette or a dialog
    /// closed, a tab was switched to): the part that had it takes it, as it
    /// was left.
    pub fn take_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A field over a row or in the content pane already has it.
        if !self.renaming_has_keys(window, cx) && !self.content_has_keys(window, cx) {
            self.give_keys(window, cx);
        }
    }

    /// Focus the part in `keys`, or what holds the keyboard for it.
    fn give_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.keys_wait = self.keys == DocsKeys::Search && !self.is_set_up();
        let part = match self.keys {
            DocsKeys::Search if !self.keys_wait => self.filter.read(cx).focus_handle(cx),
            DocsKeys::Search | DocsKeys::Tree => self.focus.clone(),
            DocsKeys::Document => self.content_focus(cx),
        };
        window.focus(&part, cx);
        self.settle_keys(window, cx);
    }

    /// Give the column the keyboard (Ctrl+H): the part of it that had it
    /// last, as it was left. One that has it keeps it.
    pub fn focus_column(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.column_has_keys(window, cx) {
            return;
        }
        // A name that couldn't be used is still being edited.
        if let Some(rename) = &self.rename {
            window.focus(&rename.input.read(cx).focus_handle(cx), cx);
            return;
        }
        self.keys = self.column_keys;
        self.give_keys(window, cx);
        cx.notify();
    }

    /// Give the content pane the keyboard (Ctrl+L, a press on its header),
    /// unless something in it has it: the open document's editor, or the
    /// pane itself while none shows. A document still being read has it once
    /// it's in ([`Self::keep_content_keys`]).
    pub fn focus_content(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.took_keys(DocsKeys::Document);
        self.menu = None;
        if !self.content_has_keys(window, cx) {
            window.focus(&self.content_focus(cx), cx);
        }
        cx.notify();
    }

    /// Whether the keyboard is in the column: Search, the tree or a row's
    /// name being edited.
    pub fn column_has_keys(&self, window: &Window, cx: &App) -> bool {
        self.focus.is_focused(window)
            || self.filter.read(cx).focus_handle(cx).is_focused(window)
            || self.renaming_has_keys(window, cx)
    }

    fn renaming_has_keys(&self, window: &Window, cx: &App) -> bool {
        self.rename.as_ref().is_some_and(|r| r.input.read(cx).focus_handle(cx).is_focused(window))
    }

    fn content_has_keys(&self, window: &Window, cx: &App) -> bool {
        self.content.contains_focused(window, cx)
            || self.document_focus(cx).is_some_and(|f| f.contains_focused(window, cx))
    }

    /// What has the keyboard while the content pane does: the document's
    /// editor (or its find field, when that had it), the set-up's field, or
    /// the pane itself.
    fn content_focus(&self, cx: &App) -> FocusHandle {
        self.document_focus(cx)
            .and_then(|_| Some(self.pane.as_ref()?.editor.read(cx).keys_handle(cx)))
            .or_else(|| self.setup().and_then(|setup| setup.read(cx).field_focus(cx)))
            .unwrap_or_else(|| self.content.clone())
    }

    /// The open document's editor, while it shows.
    fn document_focus(&self, cx: &App) -> Option<FocusHandle> {
        let shows = self.conflict.is_none() && self.is_set_up() && matches!(self.doc, Some(Ok(())));
        let pane = self.pane.as_ref().filter(|p| shows && self.open.as_ref() == Some(&p.path))?;
        Some(pane.editor.read(cx).focus_handle(cx))
    }

    /// The set-up screen, while it shows.
    fn setup(&self) -> Option<&Entity<super::docs_onboarding::DocsSetupView>> {
        let shows = matches!(&self.status, Some(Ok(s)) if !s.set_up);
        self.onboarding.as_ref().filter(|_| shows).map(|(view, _)| view)
    }

    /// What the content pane shows changed while it has the keyboard: a
    /// document that came in takes it from the pane, and the pane takes it
    /// from an editor or a field that went away. `lost`: nothing has it (what
    /// had it is gone, or a press on something in the pane left it on the
    /// window). The window asks before each frame, unless something else may
    /// have the keyboard.
    pub fn keep_content_keys(&mut self, lost: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.keys != DocsKeys::Document {
            return;
        }
        let target = match window.focused(cx) {
            _ if lost => self.content_focus(cx),
            None => return,
            Some(f) if f == self.content => match self.document_focus(cx) {
                Some(editor) => editor,
                None => return,
            },
            Some(_) => {
                let editor = self.pane.as_ref().map(|p| p.editor.read(cx).focus_handle(cx));
                let behind = self.document_focus(cx).is_none()
                    && editor.is_some_and(|f| f.contains_focused(window, cx));
                let gone = self.onboarding.as_ref().is_some_and(|(v, _)| v.read(cx).hidden_field_has_keys(window, cx));
                if !behind && !gone {
                    return;
                }
                self.content.clone()
            }
        };
        window.focus(&target, cx);
    }

    /// The docs were read: Search takes the keyboard the tree holds for it,
    /// unless it went elsewhere meanwhile. Without docs there is no Search,
    /// and the tree keeps it.
    fn settle_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.keys_wait || !matches!(self.status, Some(Ok(_))) {
            return;
        }
        if !self.is_set_up() {
            return self.took_keys(DocsKeys::Tree);
        }
        self.keys_wait = false;
        if self.focus.is_focused(window) {
            self.take_keys(window, cx);
        }
    }

    /// Scroll the tree so the selected row shows. The rows are all
    /// [`ROW_H`] tall.
    fn scroll_to_selected(&self) {
        let Some(ix) = self.tree.selected_index() else {
            return;
        };
        let (top, height) = (px(ROW_H * ix as f32), self.scroll.bounds().size.height);
        let mut offset = self.scroll.offset();
        if top + offset.y < px(0.0) {
            offset.y = -top;
        } else if top + px(ROW_H) + offset.y > height {
            offset.y = height - top - px(ROW_H);
        }
        self.scroll.set_offset(offset);
    }

    /// The Documentation is shown: read the status and the tree, follow the hub's
    /// changes while it stays shown, and tell the hub so.
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let first = !self.shown;
        self.shown = true;
        self.recheck_images(cx);
        if first {
            self.follow(window, cx);
        }
        self.reload(window, cx);
    }

    /// Ask a far project's machine about its images again as they're drawn.
    fn recheck_images(&self, cx: &mut Context<Self>) {
        if let Some(far) = &self.far {
            crate::far_files::recheck(far.project(), cx);
        }
    }

    /// The Documentation is no longer shown: stop following the hub.
    pub fn hide(&mut self) {
        self.shown = false;
        self.live = None;
    }

    #[cfg(test)]
    pub fn is_shown(&self) -> bool {
        self.shown
    }

    /// Follow the hub's docs change (not in a test: its fake has none).
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(handle) = self.handle.clone() else {
            return;
        };
        if cfg!(test) {
            return;
        }
        let (subscription, rx) = handle.link.subscribe_docs();
        let rx = Arc::new(std::sync::Mutex::new(rx));
        let task = cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            let wakes: Vec<DocsWake> = {
                let rx = rx.lock().unwrap_or_else(|p| p.into_inner());
                std::iter::from_fn(|| rx.try_recv().ok()).collect()
            };
            let alive = this
                .update_in(cx, |this, window, cx| {
                    if !wakes.is_empty() {
                        this.woke(wakes, window, cx);
                    }
                    this.tick(window, cx);
                })
                .is_ok();
            if !alive {
                return;
            }
        });
        self.live = Some((subscription, task));
    }

    /// The hub pushed changes.
    pub fn woke(&mut self, wakes: Vec<DocsWake>, window: &mut Window, cx: &mut Context<Self>) {
        let mut tree = false;
        let mut doc = false;
        let mut status = false;
        let mut log = false;
        for wake in wakes {
            match wake {
                DocsWake::Changed { paths, source, moves } => {
                    tree = true;
                    self.follow_moves(&moves, window, cx);
                    self.conflict_changed(&paths, window, cx);
                    if self.open.as_ref().is_some_and(|open| paths.iter().any(|p| p == open)) {
                        doc = true;
                        // Who changed it: the change says (a pull's commit
                        // does).
                        match shelbi_app::docs_document::Updated::of_change(&source, chrono::Utc::now()) {
                            Some(u) => self.updated = Some(u),
                            None => log = true,
                        }
                    }
                }
                DocsWake::Status(word) => {
                    status = true;
                    // A sync just finished: read the tree (and the open
                    // document) again even if its pull's change never
                    // arrived. Once per sync, not per status.
                    if self.sync_watch.finished(&word) {
                        tree = true;
                        doc |= self.open.is_some();
                    }
                }
                // The stream was down: what the hub said meanwhile is lost.
                DocsWake::Reconnected => {
                    status = true;
                    tree = true;
                    doc |= self.open.is_some();
                }
                DocsWake::Open(path) => {
                    if let Some(path) = path {
                        self.reveal(&path, window, cx);
                    }
                }
            }
        }
        // An image may have changed with it, or only now be one the saved
        // document has.
        if tree {
            self.recheck_images(cx);
        }
        if status {
            self.read_status(window, cx);
            // A commit may have landed: it says who.
            log = true;
        }
        if tree {
            self.read_tree(window, cx);
        }
        if doc {
            self.read_doc(window, cx);
        }
        if log && self.pane.is_some() {
            self.read_updated(window, cx);
        }
    }

    /// The clock: the Undo bar's expiry, the hub's Active ping, and where the
    /// hub's setup of the docs is while one shows.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        if self.undo.as_ref().is_some_and(|u| now >= u.until) {
            self.undo = None;
            cx.notify();
        }
        let poll = self.onboarding.as_ref().is_some_and(|(view, _)| view.update(cx, |v, _| v.poll_due(now)));
        if poll {
            self.read_status(window, cx);
        }
        let set_up = matches!(&self.status, Some(Ok(s)) if s.set_up);
        if self.shown && set_up && self.last_active.is_none_or(|at| now.duration_since(at) >= ACTIVE_EVERY) {
            self.last_active = Some(now);
            self.request(DocsRequest::Sync(SyncOp::Active), window, cx, |_, _, _, _| {});
        }
    }

    /// Read everything again.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.generation += 1;
        self.read_status(window, cx);
    }

    fn read_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.generation;
        self.request(DocsRequest::Status, window, cx, move |this, reply, window, cx| {
            if this.generation != generation {
                return;
            }
            let was_set_up = matches!(&this.status, Some(Ok(s)) if s.set_up);
            this.status = Some(match reply {
                DocsReply::Status(s) => Ok(s),
                DocsReply::Failed(f) => Err(f.message),
                other => Err(format!("the hub answered {other:?}")),
            });
            // No docs: the first run, which also shows a setup the hub runs.
            // Nothing is set up here: it only reads the config, and the hub is
            // asked to set the docs up only from its Set up docs.
            if matches!(&this.status, Some(Ok(s)) if !s.set_up) && this.onboarding.is_none() {
                this.start_onboarding(window, cx);
            }
            if let Some((view, _)) = &this.onboarding {
                let mine = view.update(cx, |v, cx| match &this.status {
                    Some(Ok(s)) => v.hub_status(s, cx),
                    _ => {
                        v.hub_status_failed();
                        false
                    }
                });
                this.open_readme |= mine;
            }
            this.conflict_status_landed();
            this.apply_image_base(cx);
            this.settle_keys(window, cx);
            let set_up = matches!(&this.status, Some(Ok(s)) if s.set_up);
            if set_up && (!was_set_up || !this.tree.is_loaded()) {
                this.read_tree(window, cx);
                this.last_active = None;
            }
        });
    }

    fn read_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.generation;
        self.request(DocsRequest::Tree { path: None }, window, cx, move |this, reply, window, cx| {
            if this.generation != generation {
                return;
            }
            match reply {
                DocsReply::Tree(nodes) => this.take_tree(nodes, window, cx),
                DocsReply::Failed(f) => this.tree_error = Some(f.message),
                other => this.tree_error = Some(format!("the hub answered {other:?}")),
            }
        });
    }

    /// A tree read in: keep the selection on its path, open what was asked
    /// to be renamed, and show the remembered document.
    pub fn take_tree(&mut self, nodes: Vec<shelbi_app::docs::DocsNode>, window: &mut Window, cx: &mut Context<Self>) {
        let first = !self.tree.is_loaded();
        let selected = self.tree.selected_path().map(str::to_string);
        self.tree.set_nodes(nodes);
        self.tree_error = None;
        if first {
            if self.tree.expanded().next().is_none() {
                self.tree.set_expanded(edit::first_level_folders(self.tree.nodes()));
            }
            match self.open.clone() {
                Some(open) if self.tree.select_path(&open) => self.read_doc(window, cx),
                // Below: where it is, or that it's gone.
                _ => {}
            }
        } else if let Some(path) = self.pending_select.take().or(selected) {
            self.tree.select_path(&path);
        }
        // Just set up from the first run: the README the hub seeds, open.
        if std::mem::take(&mut self.open_readme) {
            self.onboarding = None;
            if self.tree.node(README).is_some() {
                self.tree.select_path(README);
                self.open_doc(README, window, cx);
            }
        }
        if let Some(path) = self.rename_when_shown.take() {
            if self.tree.select_path(&path) {
                // What's in Search would leave the new row, and its name's
                // field, out.
                if self.tree.selected_index().is_none() {
                    self.clear_filter(window, cx);
                }
                self.begin_rename(&path, window, cx);
                let titles = self.tree.node(&path).is_some_and(|n| n.kind == NodeKind::Document);
                if let Some(rename) = self.rename.as_mut() {
                    rename.titles = titles;
                }
            }
        }
        // The open document isn't where it was: removed elsewhere, or renamed.
        if let Some(path) = self.open.clone().filter(|p| self.tree.node(p).is_none()) {
            self.find_open(path, first, window, cx);
        }
        cx.notify();
    }

    /// The tree doesn't show the open document at `path`: ask the hub where
    /// it is and go with it, or close it when it's gone.
    fn find_open(&mut self, path: String, say: bool, window: &mut Window, cx: &mut Context<Self>) {
        let req = DocsRequest::Read {
            path: path.clone(),
            section: None,
        };
        self.request(req, window, cx, move |this, reply, window, cx| {
            if this.open.as_deref() != Some(path.as_str()) {
                return;
            }
            let DocsReply::Failed(f) = reply else {
                return;
            };
            if let Some(now) = f.moved_to {
                this.follow_moves(&[DocsMove { from: path, to: now.clone() }], window, cx);
                this.select_after_reload(now);
            } else if f.kind == FailureKind::NotFound {
                if say {
                    this.notice = Some(format!("There's no {path} in these docs."));
                }
                this.close_doc();
                cx.emit(DocsEvent::Remember);
            }
        });
    }

    /// Documents and folders are somewhere else now: the selection, the open
    /// folders and the open document go with them. The editor stays, with its
    /// text, caret and undo, and saves to the new path.
    pub(super) fn follow_moves(&mut self, moves: &[DocsMove], window: &mut Window, cx: &mut Context<Self>) {
        if moves.is_empty() {
            return;
        }
        self.tree.follow(moves);
        contents::follow(&self.project, moves, cx);
        for path in [&mut self.pending_select, &mut self.rename_when_shown].into_iter().flatten() {
            if let Some(now) = edit::followed(path, moves) {
                *path = now;
            }
        }
        if let Some(now) = self.open.as_deref().and_then(|p| edit::followed(p, moves)) {
            if let Some(pane) = self.pane.as_mut() {
                pane.path = now.clone();
                pane.sync.moved_to(now.clone());
                pane.title_typed = false;
            }
            self.open = Some(now);
            self.apply_image_base(cx);
            self.read_doc(window, cx);
        }
        cx.emit(DocsEvent::Remember);
    }

    fn read_doc(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.open.clone() else {
            return;
        };
        let req = DocsRequest::Read {
            path: path.clone(),
            section: None,
        };
        self.request(req, window, cx, move |this, reply, window, cx| {
            if this.open.as_deref() != Some(path.as_str()) {
                return;
            }
            match reply {
                DocsReply::Doc { content, .. } => this.take_doc(path, content, window, cx),
                DocsReply::Failed(DocsFailure { moved_to: Some(now), .. }) => {
                    this.follow_moves(&[DocsMove { from: path, to: now }], window, cx)
                }
                DocsReply::Failed(f) => this.doc = Some(Err(f.message)),
                other => this.doc = Some(Err(format!("the hub answered {other:?}"))),
            }
        });
    }

    /// Ask the hub `req` off the UI thread and hand its answer to `then`.
    fn request(
        &mut self,
        req: DocsRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, DocsReply, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let ask = self.ask.clone();
        cx.spawn_in(window, async move |this, cx| {
            let reply = cx.background_executor().spawn(async move { ask(req) }).await;
            this.update_in(cx, |this, window, cx| {
                then(this, reply, window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Ask for an edit; on success read the tree again (a pushed change
    /// will too, but the edit's author shouldn't wait for it), on failure
    /// say why.
    fn edit(
        &mut self,
        req: DocsRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, DocsReply, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.notice = None;
        self.request(req, window, cx, move |this, reply, window, cx| {
            if let DocsReply::Failed(f) = &reply {
                this.notice = Some(f.message.clone());
            }
            this.read_tree(window, cx);
            then(this, reply, window, cx);
        });
    }

    // --- the tree's actions ------------------------------------------------

    /// Open the selected row: a document shows in the main area; a folder
    /// opens or closes.
    pub fn activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.tree.selected_row() else {
            return;
        };
        if row.is_folder() {
            self.fold(DocsTree::toggle_shown);
            cx.emit(DocsEvent::Remember);
        } else {
            self.open_doc(&row.path, window, cx);
        }
        cx.notify();
    }

    /// Return in Search: [`Self::activate`], and a document it opens gets
    /// the keyboard. On a folder, the document already open or no match, the
    /// keyboard stays in Search.
    fn activate_from_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let opens = self.tree.selected_row().is_some_and(|r| !r.is_folder() && self.open.as_deref() != Some(r.path.as_str()));
        self.activate(window, cx);
        if opens {
            self.focus_content(window, cx);
            cx.emit(DocsEvent::ToContent);
        }
    }

    /// Show the document at `path` in the main area.
    pub fn open_doc(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        // Picking a document leaves the inspector.
        self.conflict = None;
        if self.open.as_deref() != Some(path) {
            // What's typed in the one open now saves first.
            self.flush_save(window, cx);
            // The keyboard in it (or in its find field) waits in the pane for
            // the next one ([`Self::keep_content_keys`]).
            if self.document_focus(cx).is_some_and(|f| f.contains_focused(window, cx)) {
                window.focus(&self.content, cx);
            }
            self.close_doc();
            self.open = Some(path.to_string());
            self.read_doc(window, cx);
            cx.emit(DocsEvent::Remember);
        }
        cx.notify();
    }

    /// Select and show `path` (a `shelbi docs open`), its folders opened.
    pub fn reveal(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mut found = false;
        self.fold(|tree| found = tree.select_path(path));
        if found {
            if self.tree.node(path).is_some_and(|n| n.kind == NodeKind::Document) {
                self.open_doc(path, window, cx);
            }
            cx.emit(DocsEvent::Remember);
        }
        cx.notify();
    }

    /// Make a document (or a folder) in the selected folder and name it in
    /// place once the tree shows it: a folder by its name, a document by its
    /// title ([`Self::title_new`]).
    pub fn create(&mut self, kind: NodeKind, window: &mut Window, cx: &mut Context<Self>) {
        let folder = match &self.menu {
            Some(Menu { path: None, .. }) => String::new(),
            _ => self.tree.folder_for_new(),
        };
        self.menu = None;
        let path = edit::new_path(self.tree.nodes(), &folder, kind);
        if !folder.is_empty() {
            let mut open: Vec<String> = self.expanded();
            open.push(folder.clone());
            self.fold(|tree| tree.set_expanded(open));
        }
        let req = DocsRequest::New {
            path: path.clone(),
            content: None,
            title: None,
            by: Author::Person,
        };
        self.rename_when_shown = Some(path.clone());
        self.edit(req, window, cx, move |this, reply, window, cx| {
            if matches!(reply, DocsReply::Failed(_)) {
                this.rename_when_shown = None;
            } else if kind == NodeKind::Document {
                this.open_doc(&path, window, cx);
            }
        });
    }

    /// Rename `path` in place: its name in a field over the row.
    pub fn begin_rename(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(node) = self.tree.node(path) else {
            return;
        };
        self.menu = None;
        let draft = edit::rename_draft(node);
        let from_search = self.filter.read(cx).focus_handle(cx).is_focused(window);
        let input = cx.new(|cx| InputState::new(window, cx));
        input.update(cx, |s, cx| {
            s.set_value(draft, window, cx);
            s.select_all(window, cx);
        });
        let sub = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.commit_rename(window, cx),
            InputEvent::Blur if this.rename.is_some() => this.commit_rename(window, cx),
            _ => {}
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        self.rename = Some(Rename {
            path: path.to_string(),
            input,
            error: None,
            titles: false,
            from_search,
            _sub: sub,
        });
        cx.notify();
    }

    /// The rename's field was committed (Return, or it lost focus).
    pub fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.rename.as_ref() else {
            return;
        };
        let typed = rename.input.read(cx).value().to_string();
        let (path, titles) = (rename.path.clone(), rename.titles);
        let Some(node) = self.tree.node(&path) else {
            self.rename = None;
            cx.notify();
            return;
        };
        if titles && !typed.trim().is_empty() {
            let title = edit::typed_title(&typed);
            let same = title == edit::rename_draft(node);
            self.end_rename(window, cx);
            if !same {
                self.title_new(&path, title, window, cx);
            }
            cx.notify();
            return;
        }
        match edit::rename_target(node, &typed) {
            Err(why) => {
                if let Some(r) = self.rename.as_mut() {
                    r.error = Some(why);
                }
            }
            Ok(None) => self.end_rename(window, cx),
            Ok(Some(to)) => {
                self.end_rename(window, cx);
                self.move_path(&path, &to, window, cx);
            }
        }
        cx.notify();
    }

    /// Title the document just made at `path`. The hub names its file after
    /// the title; where the docs don't work that way (their setting is off,
    /// or the hub is older), the file takes the name as it was typed.
    fn title_new(&mut self, path: &str, title: String, window: &mut Window, cx: &mut Context<Self>) {
        let from = path.to_string();
        let read = DocsRequest::Read {
            path: from.clone(),
            section: None,
        };
        self.request(read, window, cx, move |this, reply, window, cx| {
            let content = match reply {
                DocsReply::Doc { content, .. } => content,
                DocsReply::Failed(f) => {
                    this.notice = Some(f.message);
                    return;
                }
                _ => return,
            };
            let req = DocsRequest::Write {
                path: from.clone(),
                content: edit::retitled(&content, &title),
                section: None,
                by: Author::Person,
                save: SaveKind::Edited,
            };
            this.edit(req, window, cx, move |this, reply, window, cx| match reply {
                DocsReply::Saved { path: now, .. } => this.follow_moves(&[DocsMove { from, to: now }], window, cx),
                DocsReply::Done => {
                    let to = this.tree.node(&from).and_then(|n| {
                        let same = title.eq_ignore_ascii_case(&edit::rename_draft(n));
                        edit::rename_target(n, &title).ok().flatten().filter(|_| !same)
                    });
                    match to {
                        Some(to) => this.move_path(&from, &to, window, cx),
                        None => this.read_doc(window, cx),
                    }
                }
                _ => {}
            });
        });
    }

    /// Close the rename (Esc keeps the old name).
    pub fn end_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(rename) = self.rename.take() {
            // Back where it was asked for. A field left for something else
            // (a click in the document) has already lost the keyboard.
            if rename.input.read(cx).focus_handle(cx).is_focused(window) {
                if rename.from_search {
                    self.filter.update(cx, |s, cx| s.focus(window, cx));
                } else {
                    self.focus.focus(window, cx);
                }
            }
        }
        cx.notify();
    }

    /// Move (or rename) `from` to `to`, keeping the selection, the open
    /// folders and the open document on what moved.
    fn move_path(&mut self, from: &str, to: &str, window: &mut Window, cx: &mut Context<Self>) {
        let req = DocsRequest::Move {
            from: from.to_string(),
            to: to.to_string(),
            by: Author::Person,
        };
        let (from, to) = (from.to_string(), to.to_string());
        self.edit(req, window, cx, move |this, reply, window, cx| {
            if matches!(reply, DocsReply::Failed(_)) {
                return;
            }
            this.rename_when_shown = None;
            this.follow_moves(&[DocsMove { from, to }], window, cx);
        });
    }

    /// Select `path` once the next tree read shows it.
    fn select_after_reload(&mut self, path: String) {
        // The tree read that follows every edit keeps the selection on the
        // path it holds; pointing it at the new path first does the rest.
        if !self.tree.select_path(&path) {
            self.pending_select = Some(path);
        }
    }

    /// Copy `path` beside itself (`plan copy.md`).
    pub fn duplicate(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let to = edit::duplicate_path(self.tree.nodes(), path);
        let req = DocsRequest::Copy {
            from: path.to_string(),
            to,
            by: Author::Person,
        };
        self.edit(req, window, cx, |_, _, _, _| {});
    }

    /// Move `path` into `folder` (Move to…).
    pub fn move_into(&mut self, path: &str, folder: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let to = if folder.is_empty() {
            edit::name_of(path).to_string()
        } else {
            format!("{folder}/{}", edit::name_of(path))
        };
        if to != path {
            self.move_path(path, &to, window, cx);
        }
        cx.notify();
    }

    /// Trash `path`, offering Undo for [`UNDO_FOR`].
    pub fn delete(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some(node) = self.tree.node(path) else {
            return;
        };
        let label = format!("Deleted “{}”", node.title);
        let req = DocsRequest::Trash {
            path: path.to_string(),
            by: Author::Person,
        };
        let path = path.to_string();
        self.edit(req, window, cx, move |this, reply, _, cx| {
            if let DocsReply::Trashed { token } = reply {
                this.undo = Some(Undo {
                    token,
                    label,
                    until: Instant::now() + UNDO_FOR,
                    contents: contents::take(&this.project, &path, cx),
                });
                if this.open.as_ref().is_some_and(|o| *o == path || o.starts_with(&format!("{path}/"))) {
                    this.close_doc();
                    cx.emit(DocsEvent::Remember);
                }
            }
        });
    }

    /// Undo the last delete.
    pub fn undo_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(undo) = self.undo.take() else {
            return;
        };
        let req = DocsRequest::Untrash {
            token: undo.token,
            by: Author::Person,
        };
        let contents = undo.contents;
        self.edit(req, window, cx, move |this, reply, _, cx| {
            if !matches!(reply, DocsReply::Failed(_)) {
                contents::put_back(&this.project, contents, cx);
            }
        });
    }

    /// Drop `dragged` on `target` at `at`: the moves and folder order it
    /// makes ([`edit::drop_plan`]).
    pub fn drop_on(&mut self, dragged: &str, target: &str, at: DropAt, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_target = None;
        let plan = match edit::drop_plan(self.tree.nodes(), dragged, target, at) {
            Ok(plan) => plan,
            Err(why) => {
                self.notice = Some(why);
                cx.notify();
                return;
            }
        };
        let order = plan.order.clone();
        let then_order = move |this: &mut Self, reply: DocsReply, window: &mut Window, cx: &mut Context<Self>| {
            if matches!(reply, DocsReply::Failed(_)) {
                return;
            }
            if let Some((folder, order)) = order {
                let req = DocsRequest::Reorder {
                    folder,
                    order,
                    by: Author::Person,
                };
                this.edit(req, window, cx, |_, _, _, _| {});
            }
        };
        match plan.moves {
            Some((from, to)) => {
                if !edit::folder_of(&to).is_empty() {
                    let mut open = self.expanded();
                    open.push(edit::folder_of(&to).to_string());
                    self.fold(|tree| tree.set_expanded(open));
                }
                let req = DocsRequest::Move {
                    from: from.clone(),
                    to: to.clone(),
                    by: Author::Person,
                };
                self.edit(req, window, cx, move |this, reply, window, cx| {
                    if !matches!(reply, DocsReply::Failed(_)) {
                        this.follow_moves(&[DocsMove { from, to: to.clone() }], window, cx);
                        this.select_after_reload(to);
                    }
                    then_order(this, reply, window, cx);
                });
            }
            None => then_order(self, DocsReply::Done, window, cx),
        }
        cx.notify();
    }

    /// The docs' folder on disk (Reveal in Finder).
    fn local_path(&self, path: &str) -> Option<PathBuf> {
        let Some(Ok(status)) = &self.status else {
            return None;
        };
        (self.local && !status.root.is_empty()).then(|| PathBuf::from(&status.root).join(path))
    }

    /// Open the context menu on `path` (`None`: the space under the rows).
    pub fn open_menu(&mut self, path: Option<String>, at: gpui::Point<gpui::Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = &path {
            self.tree.select_path(p);
        }
        self.menu_anchor.set(Some(gpui::Bounds::new(at, gpui::Size::default())));
        self.menu = Some(Menu { path, moving: false });
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub fn close_menu(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        cx.notify();
    }

    /// Run one of the context menu's actions.
    pub fn menu_action(&mut self, action: MenuAction, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.menu.as_ref().and_then(|m| m.path.clone());
        match (action, path) {
            (MenuAction::NewDocument, _) => self.create(NodeKind::Document, window, cx),
            (MenuAction::NewFolder, _) => self.create(NodeKind::Folder, window, cx),
            (MenuAction::Rename, Some(p)) => self.begin_rename(&p, window, cx),
            (MenuAction::Duplicate, Some(p)) => self.duplicate(&p, window, cx),
            (MenuAction::MoveTo, Some(_)) => {
                if let Some(menu) = self.menu.as_mut() {
                    menu.moving = true;
                }
            }
            (MenuAction::Reveal, p) => {
                self.menu = None;
                if let Some(abs) = self.local_path(p.as_deref().unwrap_or("")) {
                    cx.reveal_path(&abs);
                }
            }
            (MenuAction::CopyPath, Some(p)) => {
                self.menu = None;
                cx.write_to_clipboard(ClipboardItem::new_string(p));
            }
            (MenuAction::Delete, Some(p)) => self.delete(&p, window, cx),
            (_, None) => self.menu = None,
        }
        cx.notify();
    }

    /// The actions the context menu lists, and why each can't run (`None`
    /// when it can).
    pub fn menu_actions(&self) -> Vec<(MenuAction, Option<&'static str>)> {
        let on_row = self.menu.as_ref().is_some_and(|m| m.path.is_some());
        MenuAction::ALL
            .iter()
            .copied()
            .filter(|a| on_row || matches!(a, MenuAction::NewDocument | MenuAction::NewFolder | MenuAction::Reveal))
            .map(|a| {
                let refusal = match a {
                    MenuAction::Reveal if !self.local => Some("The docs are on another machine"),
                    _ => None,
                };
                (a, refusal)
            })
            .collect()
    }

    /// The folders Move to… offers for `path`: the top level and every
    /// folder, minus where it is and what's inside it.
    pub fn move_targets(&self, path: &str) -> Vec<(String, String, usize)> {
        let mut out = vec![(String::new(), "Top level".to_string(), 0)];
        fn walk(nodes: &[shelbi_app::docs::DocsNode], depth: usize, out: &mut Vec<(String, String, usize)>) {
            for n in nodes.iter().filter(|n| n.kind == NodeKind::Folder) {
                out.push((n.path.clone(), n.title.clone(), depth));
                walk(&n.children, depth + 1, out);
            }
        }
        walk(self.tree.nodes(), 1, &mut out);
        let here = edit::folder_of(path).to_string();
        out.retain(|(p, _, _)| *p != here && *p != path && !p.starts_with(&format!("{path}/")));
        out
    }

    /// Show the first run (the project has no docs).
    fn start_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (store, ask) = (self.store(), self.ask.clone());
        let content = self.content.clone();
        let view = cx.new(|cx| super::docs_onboarding::DocsSetupView::new(store, ask, content, window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, event: &super::docs_onboarding::DocsSetupEvent, window, cx| {
            match event {
                super::docs_onboarding::DocsSetupEvent::SetUp => {
                    this.open_readme = true;
                    this.reload(window, cx);
                }
            }
        });
        self.onboarding = Some((view, sub));
    }

    /// The first run, while it shows.
    #[cfg(any(test, feature = "visual-check"))]
    pub fn onboarding(&self) -> Option<Entity<super::docs_onboarding::DocsSetupView>> {
        self.onboarding.as_ref().map(|(v, _)| v.clone())
    }

    fn store(&self) -> Store {
        self.store.clone()
    }
}

/// One of the context menu's actions, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    NewDocument,
    NewFolder,
    Rename,
    Duplicate,
    MoveTo,
    Reveal,
    CopyPath,
    Delete,
}

impl MenuAction {
    pub const ALL: [MenuAction; 8] = [
        MenuAction::NewDocument,
        MenuAction::NewFolder,
        MenuAction::Rename,
        MenuAction::Duplicate,
        MenuAction::MoveTo,
        MenuAction::Reveal,
        MenuAction::CopyPath,
        MenuAction::Delete,
    ];

    pub fn label(self) -> &'static str {
        match self {
            MenuAction::NewDocument => "New Document",
            MenuAction::NewFolder => "New Folder",
            MenuAction::Rename => "Rename",
            MenuAction::Duplicate => "Duplicate",
            MenuAction::MoveTo => "Move to…",
            MenuAction::Reveal => reveal_label(),
            MenuAction::CopyPath => "Copy Path",
            MenuAction::Delete => "Delete",
        }
    }

    /// Its row's selector (`docs-menu-<slug>`).
    pub fn slug(self) -> &'static str {
        match self {
            MenuAction::NewDocument => "new-document",
            MenuAction::NewFolder => "new-folder",
            MenuAction::Rename => "rename",
            MenuAction::Duplicate => "duplicate",
            MenuAction::MoveTo => "move-to",
            MenuAction::Reveal => "reveal",
            MenuAction::CopyPath => "copy-path",
            MenuAction::Delete => "delete",
        }
    }

    /// The key that does the same in the tree.
    fn hint(self) -> &'static str {
        match self {
            MenuAction::NewFolder if cfg!(target_os = "macos") => "⇧⌘N",
            MenuAction::NewFolder => "Ctrl+Shift+N",
            MenuAction::Rename => "F2",
            MenuAction::Delete if cfg!(target_os = "macos") => "⌘⌫",
            MenuAction::Delete => "Delete",
            _ => "",
        }
    }
}

/// Reveal in Finder on a Mac, Show in Files elsewhere.
fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Reveal in Finder"
    } else {
        "Show in Files"
    }
}

/// A key the focused tree takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeKey {
    Up,
    Down,
    First,
    Last,
    Collapse,
    Expand,
    Enter,
    Open,
    Rename,
    Delete,
    NewFolder,
    Filter,
    Undo,
    Escape,
}

impl TreeKey {
    /// What `event` is to the tree, if anything. `secondary` is the app
    /// modifier (⌘ on a Mac, Ctrl elsewhere).
    pub fn of(key: &str, secondary: bool, shift: bool, alt: bool) -> Option<TreeKey> {
        if alt {
            return None;
        }
        Some(match (key, secondary, shift) {
            ("up", false, false) => TreeKey::Up,
            ("down", false, false) => TreeKey::Down,
            ("home", false, false) | ("up", true, false) => TreeKey::First,
            ("end", false, false) | ("down", true, false) => TreeKey::Last,
            ("left", false, false) => TreeKey::Collapse,
            ("right", false, false) => TreeKey::Expand,
            ("enter", false, false) => TreeKey::Enter,
            ("space", false, false) => TreeKey::Open,
            ("f2", false, false) => TreeKey::Rename,
            ("delete", false, false) | ("backspace", true, false) => TreeKey::Delete,
            // ⌘N is New Window everywhere (the window's): New Document is
            // the button's and the menu's. ⇧⌘N, no longer a window chord,
            // stays New Folder.
            ("n", true, true) => TreeKey::NewFolder,
            ("f", true, false) => TreeKey::Filter,
            ("z", true, false) => TreeKey::Undo,
            ("escape", false, false) => TreeKey::Escape,
            _ => return None,
        })
    }
}

impl DocsView {
    /// A key while the tree has focus, or one Search hands it. Returns
    /// whether it took it.
    pub fn key(&mut self, key: TreeKey, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.menu.is_some() {
            if key == TreeKey::Escape {
                self.close_menu(cx);
                return true;
            }
            self.menu = None;
        }
        let selected = self.tree.selected_path().map(str::to_string);
        match key {
            TreeKey::Up | TreeKey::Down | TreeKey::First | TreeKey::Last => {
                match key {
                    TreeKey::Up => self.tree.move_up(),
                    TreeKey::Down => self.tree.move_down(),
                    TreeKey::First => self.tree.move_to_first(),
                    _ => self.tree.move_to_last(),
                }
                self.scroll_to_selected();
            }
            TreeKey::Collapse => {
                self.fold(DocsTree::collapse);
                cx.emit(DocsEvent::Remember);
            }
            TreeKey::Expand => {
                self.fold(DocsTree::expand);
                cx.emit(DocsEvent::Remember);
            }
            // VS Code's Enter: open what's selected; on the document already
            // open, rename it.
            TreeKey::Enter => match self.tree.selected_row() {
                Some(row) if !row.is_folder() && self.open.as_deref() == Some(row.path.as_str()) => {
                    self.begin_rename(&row.path, window, cx)
                }
                Some(_) => self.activate(window, cx),
                None => return false,
            },
            TreeKey::Open => self.activate(window, cx),
            TreeKey::Rename => match selected {
                Some(p) => self.begin_rename(&p, window, cx),
                None => return false,
            },
            TreeKey::Delete => match selected {
                Some(p) => self.delete(&p, window, cx),
                None => return false,
            },
            TreeKey::NewFolder => self.create(NodeKind::Folder, window, cx),
            TreeKey::Filter => self.filter.update(cx, |s, cx| s.focus(window, cx)),
            TreeKey::Undo => {
                if self.undo.is_none() {
                    return false;
                }
                self.undo_delete(window, cx);
            }
            TreeKey::Escape => {
                if !self.tree.filter().is_empty() {
                    self.clear_filter(window, cx);
                } else {
                    cx.emit(DocsEvent::Back);
                }
            }
        }
        cx.notify();
        true
    }

    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.update(cx, |s, cx| s.set_value("", window, cx));
        self.tree.set_filter("");
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // A field (Search, a rename) takes its own keys. Search leaves the
        // tree two it has no use for, and hands it others as the field's
        // actions ([`Self::render_filter`]).
        let in_search = self.filter.read(cx).focus_handle(cx).is_focused(window);
        if !in_search && !self.focus.is_focused(window) {
            return;
        }
        let m = &event.keystroke.modifiers;
        if let Some(key) = TreeKey::of(&event.keystroke.key, m.secondary(), m.shift, m.alt || (m.control && cfg!(target_os = "macos"))) {
            if in_search && !matches!(key, TreeKey::Rename | TreeKey::NewFolder) {
                return;
            }
            if self.key(key, window, cx) {
                cx.stop_propagation();
            }
        }
    }

    /// A key while the content pane itself has the keyboard: the set-up
    /// screen's, a scrolling one, or Esc, which hands the keyboard to the
    /// tree as the editor's does.
    fn on_content_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.content.is_focused(window) {
            return;
        }
        let Some(chord) = chord_from_keystroke(&event.keystroke).filter(|c| c.mods.is_empty()) else {
            return;
        };
        let setup = self.setup().cloned();
        let taken = match &setup {
            Some(setup) => setup.update(cx, |v, cx| v.key(chord.code, window, cx)),
            None => self.conflict.as_ref().is_some_and(|c| scroll_keys::scroll(&c.scroll, chord.code)),
        };
        if !taken && chord.code == Key::Esc {
            self.focus_tree(window, cx);
        } else if !taken {
            return;
        }
        cx.stop_propagation();
        cx.notify();
    }

    // --- rendering ---------------------------------------------------------

    /// The main area: the set-up screen, the open document, or a prompt to
    /// pick one.
    pub fn render_main(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx);
        // A document and a conflict have their own, with where it is.
        let own = matches!(&self.status, Some(Ok(s)) if s.set_up) && (self.conflict.is_some() || self.open.is_some());
        let header = (!own).then(|| PaneHeader::page(&View::Docs).render(&theme, cx));
        let body = match &self.status {
            None => note("docs-main-loading", "Loading the docs…", None, &theme).into_any_element(),
            Some(Err(e)) => note("docs-main-error", "Couldn't reach the docs", Some(e.clone()), &theme).into_any_element(),
            Some(Ok(s)) if !s.set_up => match &self.onboarding {
                Some((view, _)) => view.clone().into_any_element(),
                None => note("docs-main-loading", "Loading the docs…", None, &theme).into_any_element(),
            },
            Some(Ok(_)) if self.conflict.is_some() => self.render_conflict(&theme, cx),
            Some(Ok(_)) => match &self.open {
                Some(path) => self.render_doc(path.clone(), &theme, cx),
                None => {
                    let count = edit::document_count(self.tree.nodes());
                    let detail = match count {
                        0 => "There are no documents yet. ⌘N makes one.".to_string(),
                        1 => "1 document. Pick it in the tree.".to_string(),
                        n => format!("{n} documents. Pick one in the tree."),
                    };
                    note("docs-main-empty", "No document open", Some(detail), &theme).into_any_element()
                }
            },
        };
        div()
            .id("docs-main")
            .debug_selector(|| "docs-main".into())
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            // Its region's canvas, as the Issues board and the
            // Orchestrator's chat paint.
            .bg(theme.nested(theme.canvas))
            // The editor has a focus of its own: a press beside it isn't to
            // take the keyboard from it.
            .when(self.document_focus(cx).is_none(), |d| {
                d.track_focus(&self.content).on_key_down(cx.listener(Self::on_content_key_down))
            })
            .children(header)
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_header(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let back = task_panel::back_button("docs-back", false, theme)
            .tooltip(style::tooltip("Back (Esc)"))
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(DocsEvent::Back)));
        let title = div()
            .debug_selector(|| "docs-title".into())
            .flex_1()
            .min_w_0()
            .truncate()
            .type_style(Type::LargeSemibold)
            .text_color(theme.foreground)
            .child("Documentation");
        let set_up = matches!(&self.status, Some(Ok(s)) if s.set_up);
        let new_doc = sidebar::toolbar_button("docs-new-document", heroicon(icons::DOCUMENT_PLUS), theme)
            .tooltip(style::tooltip(format!("New Document ({})", MenuAction::NewDocument.hint())))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.create(NodeKind::Document, window, cx)));
        let new_folder = sidebar::toolbar_button("docs-new-folder", heroicon(icons::FOLDER_PLUS), theme)
            .tooltip(style::tooltip(format!("New Folder ({})", MenuAction::NewFolder.hint())))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.create(NodeKind::Folder, window, cx)));
        let lead = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(12.0))
            .child(back)
            .child(title)
            .when(set_up, |d| d.child(div().flex().flex_row().gap(px(2.0)).child(new_doc).child(new_folder)));
        sidebar::header_row(
            lead,
            sidebar::HEADER_PAD_LEFT,
            None,
            sidebar::toggle_button("docs-toggle", Some(true), theme)
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(DocsEvent::Collapse))),
        )
        .debug_selector(|| "docs-header".into())
    }

    fn render_filter(&self, window: &Window, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let empty = self.tree.filter().is_empty();
        let focus = self.filter.read(cx).focus_handle(cx);
        let focused = focus.is_focused(window);
        let field = div()
            .debug_selector(|| "docs-filter-field".into())
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .type_style(Type::Base)
            .text_color(theme.form_text)
            .child(
                Input::new(&self.filter)
                    .appearance(false)
                    .px(px(0.0))
                    .py(px(0.0))
                    .h_full()
                    .type_style(Type::Base),
            );
        div()
            .flex_none()
            .px(px(12.0))
            .pb(px(8.0))
            .child(
                style::search_box_base("docs-filter", field, focused, theme)
                    .w_full()
                    .on_click(move |_, window, cx| window.focus(&focus, cx))
                    .when(!empty, |d| {
                        d.child(style::search_clear("docs-filter-clear", theme).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| {
                                this.clear_filter(window, cx);
                                cx.stop_propagation();
                            },
                        )))
                    })
                    .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                        this.key(TreeKey::Escape, window, cx);
                        cx.stop_propagation();
                    }))
                    // Opens or folds, never renames as the tree's Enter can.
                    .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                        this.activate_from_search(window, cx);
                        cx.stop_propagation();
                    }))
                    .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                        this.key(TreeKey::Up, window, cx);
                        cx.stop_propagation();
                    }))
                    .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                        this.key(TreeKey::Down, window, cx);
                        cx.stop_propagation();
                    }))
                    // With text, ← and → are the cursor's.
                    .capture_action(cx.listener(|this, _: &MoveLeft, window, cx| {
                        if this.tree.filter().is_empty() {
                            this.key(TreeKey::Collapse, window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &MoveRight, window, cx| {
                        if this.tree.filter().is_empty() {
                            this.key(TreeKey::Expand, window, cx);
                            cx.stop_propagation();
                        }
                    })),
            )
            .into_any_element()
    }

    /// One row of the tree.
    fn render_row(&self, row: &TreeRow, m: RowMotion, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let path = row.path.clone();
        let selected = self.tree.selected_path() == Some(path.as_str());
        let open = self.open.as_deref() == Some(path.as_str());
        let id = SharedString::from(row_key(&path));
        let folder_icon = self.tree.node(&path).and_then(|n| n.icon.clone());
        let icon = match (row.kind, row.expanded) {
            (NodeKind::Folder, true) => icons::FOLDER_OPEN_MENU,
            (NodeKind::Folder, false) => icons::FOLDER_MENU,
            (NodeKind::Document, _) => icons::DOCUMENT_TEXT_MENU,
        };
        let chevron = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(16.0))
            // It turns to point right as the folder folds closed, as a
            // sidebar section's does.
            .when(row.is_folder() && row.has_children, |d| {
                d.child(
                    heroicon(icons::DISCLOSURE_OPEN_MENU)
                        .text_color(theme.icon)
                        .with_transformation(fold::chevron(m.openness)),
                )
            });
        let mark = match folder_icon {
            Some(emoji) => div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(16.0))
                .type_style(Type::Small)
                .child(emoji)
                .into_any_element(),
            None => heroicon(icon)
                .text_color(if open { theme.accent } else { theme.icon })
                .into_any_element(),
        };
        // The indent guides: one 1pt rule per level, centred on its parent's
        // chevron.
        let guides = (0..row.depth).map(|level| {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(PAD_X + 6.0 + 7.5 + level as f32 * INDENT))
                .debug_selector(move || format!("docs-guide-{level}"))
                .w(px(1.0))
                .bg(theme.divider)
        });
        let renaming = self.rename.as_ref().filter(|r| r.path == path);
        let label: AnyElement = match renaming {
            Some(r) => div()
                .flex_1()
                .min_w_0()
                .h(px(ROW_H - 4.0))
                .px(px(4.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(if r.error.is_some() { theme.error } else { theme.accent })
                .bg(theme.background)
                .flex()
                .items_center()
                .debug_selector(|| "docs-rename".into())
                .child(
                    Input::new(&r.input)
                        .appearance(false)
                        .px(px(0.0))
                        .py(px(0.0))
                        .h_full()
                        .type_style(Type::Base),
                )
                .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                    this.end_rename(window, cx);
                    cx.stop_propagation();
                }))
                .into_any_element(),
            None => div()
                .flex_1()
                .min_w_0()
                .truncate()
                // The selected row's label takes the chip's loud, medium text.
                .when(!selected, |d| d.text_color(if open { theme.text_loud } else { theme.foreground }))
                .child(row.title.clone())
                .into_any_element(),
        };
        let drag = DocsDrag {
            path: path.clone(),
            title: row.title.clone().into(),
            icon,
        };
        let drop_edge = self
            .drop_target
            .as_ref()
            .filter(|(p, _)| *p == path)
            .map(|(_, at)| *at);
        let (click, menu_path, drop_path, move_path) = (path.clone(), path.clone(), path.clone(), path.clone());
        let is_folder = row.is_folder();
        let tip = row.name.clone();
        // Painted as the sidebar's nav items are: the raised chip on the
        // selected row (focused or not, as the sidebar's), the hover fill
        // fading in on the others. Painted first, so its hover layer sits
        // under the guides and the content. While the chip slides, the
        // floating one stands in for the row's own; every row is measured
        // for its slide.
        let key = id.clone();
        let probe_key = id.clone();
        let row_el = style::row_state_rounded(div().id(id.clone()), key, selected, false, m.chip_inline, px(ROW_RADIUS), theme)
            .debug_selector(move || id.to_string())
            .child(motion::probe(&self.track, probe_key))
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(4.0))
            .h(px(ROW_H))
            .pl(px(PAD_X + 6.0 + row.depth as f32 * INDENT))
            .pr(px(8.0))
            .mx(px(PAD_X))
            .rounded(px(ROW_RADIUS))
            .type_style(Type::Base)
            .cursor_pointer()
            .when(drop_edge == Some(DropAt::Into), |d| d.bg(theme.accent.opacity(0.18)))
            .children(guides)
            .when(selected, |d| d.child(div().debug_selector(|| "docs-selection".into()).absolute().size_0()))
            .when(open, |d| d.child(div().debug_selector(|| "docs-open-row".into()).absolute().size_0()))
            .child(chevron)
            .child(mark)
            .child(label)
            .children(drop_edge.filter(|a| *a != DropAt::Into).map(|at| {
                div()
                    .absolute()
                    .left(px(0.0))
                    .right(px(0.0))
                    .h(px(2.0))
                    .bg(theme.accent)
                    .when(at == DropAt::Before, |d| d.top(px(-1.0)))
                    .when(at == DropAt::After, |d| d.bottom(px(-1.0)))
            }))
            .tooltip(style::tooltip(tip));
        // A row folding away is drawn but no longer takes clicks or drops.
        let Some(ix) = m.ix else {
            return row_el.into_any_element();
        };
        row_el
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.focus.focus(window, cx);
                this.tree.select_index(ix);
                if this.rename.as_ref().is_some_and(|r| r.path == click) {
                    return;
                }
                this.activate(window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_menu(Some(menu_path.clone()), e.position, window, cx);
                }),
            )
            .on_drag(drag, |drag: &DocsDrag, _offset, _window, cx: &mut App| {
                let (title, icon) = (drag.title.clone(), drag.icon);
                cx.new(|_| DocsDragGhost { title, icon })
            })
            .on_drag_move(cx.listener(move |this, e: &DragMoveEvent<DocsDrag>, _, cx| {
                if !e.bounds.contains(&e.event.position) {
                    if this.drop_target.as_ref().is_some_and(|(p, _)| *p == move_path) {
                        this.drop_target = None;
                        cx.notify();
                    }
                    return;
                }
                let at = drop_at(e.event.position.y, e.bounds, is_folder);
                let target = Some((move_path.clone(), at));
                if this.drop_target != target {
                    this.drop_target = target;
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(move |this, drag: &DocsDrag, window, cx| {
                let at = this
                    .drop_target
                    .as_ref()
                    .filter(|(p, _)| *p == drop_path)
                    .map_or(DropAt::Into, |(_, at)| *at);
                this.drop_on(&drag.path, &drop_path, at, window, cx);
            }))
            .into_any_element()
    }

    /// The context menu, while open: at the pointer, over everything.
    fn render_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.menu.as_ref()?;
        let theme = Theme::of(cx).opaque();
        let mut items: Vec<AnyElement> = Vec::new();
        if menu.moving {
            let path = menu.path.clone().unwrap_or_default();
            items.push(
                div()
                    .px(px(10.0))
                    .py(px(4.0))
                    .type_style(Type::XSmall)
                    .text_color(theme.muted)
                    .child("Move to")
                    .into_any_element(),
            );
            for (folder, title, depth) in self.move_targets(&path) {
                let id = SharedString::from(format!("docs-move-{folder}"));
                let (p, f) = (path.clone(), folder.clone());
                items.push(
                    style::menu_item(id, false, &theme)
                        .child(div().w(px(depth as f32 * 12.0)).flex_none())
                        .child(heroicon(icons::FOLDER_MENU).text_color(theme.icon))
                        .child(div().flex_1().min_w_0().truncate().child(title))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.move_into(&p, &f, window, cx)))
                        .into_any_element(),
                );
            }
        } else {
            for (action, refusal) in self.menu_actions() {
                if matches!(action, MenuAction::Rename | MenuAction::Reveal | MenuAction::Delete) && !items.is_empty() {
                    items.push(style::menu_divider(&theme).into_any_element());
                }
                let id = SharedString::from(format!("docs-menu-{}", action.slug()));
                let base = match refusal {
                    Some(why) => style::disabled_menu_item(id, &theme).tooltip(style::tooltip(why)),
                    None => style::menu_item(id, false, &theme).on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| this.menu_action(action, window, cx),
                    )),
                };
                let base = if action == MenuAction::Delete { base.text_color(theme.error) } else { base };
                items.push(
                    base.child(div().flex_1().min_w_0().truncate().child(action.label()))
                        .child(div().flex_none().type_style(Type::XSmall).text_color(theme.muted).child(action.hint()))
                        .into_any_element(),
                );
            }
        }
        let panel = style::menu_panel("docs-menu", MENU_W, &theme).child(
            div()
                .id("docs-menu-scroll")
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .children(items),
        );
        let menu = placed(&self.menu_anchor, panel)
            .gap(super::tab_bar::CONTEXT_GAP)
            .on_dismiss(cx.listener(|this, _: &MouseDownEvent, _, cx| this.close_menu(cx)));
        Some(gpui::deferred(menu).with_priority(1).into_any_element())
    }

    fn render_footer(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let line = match &self.status {
            None => Some(wk::StatusLine { tone: Tone::Busy, text: "Checking…".into() }),
            Some(Err(e)) => Some(wk::StatusLine { tone: Tone::Bad, text: format!("Couldn't reach the hub: {e}") }),
            Some(Ok(s)) if s.setting_up => Some(wk::StatusLine { tone: Tone::Busy, text: wk::SETTING_UP.into() }),
            Some(Ok(s)) if !s.set_up => Some(wk::StatusLine { tone: Tone::Muted, text: "Not set up".into() }),
            // Nothing syncs, so there's nothing to say.
            Some(Ok(s)) if !s.in_git() => None,
            Some(Ok(s)) => Some(wk::status_line(s, chrono::Utc::now())),
        };
        let undo = self.undo.as_ref().map(|u| {
            div()
                .debug_selector(|| "docs-undo".into())
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .mx(px(12.0))
                .mb(px(8.0))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(theme.nested(theme.background_hover))
                .type_style(Type::Small)
                .child(div().flex_1().min_w_0().truncate().text_color(theme.foreground).child(u.label.clone()))
                .child(
                    style::button("docs-undo-button", "Undo", ButtonKind::Ghost, ButtonSize::XSmall, false, theme)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.undo_delete(window, cx))),
                )
        });
        let notice = self.notice.as_ref().map(|n| {
            div()
                .debug_selector(|| "docs-notice".into())
                .mx(px(12.0))
                .mb(px(6.0))
                .type_style(Type::XSmall)
                .text_color(theme.error)
                .child(n.clone())
        });
        let sync = line.map(|line| {
            div()
                .debug_selector(|| "docs-footer".into())
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .h(px(36.0))
                .px(px(20.0))
                .border_t_1()
                .border_color(theme.divider)
                .type_style(Type::XSmall)
                .child(div().size(px(8.0)).rounded_full().flex_none().bg(tone_color(line.tone, theme)))
                .child(div().debug_selector(|| "docs-sync-status".into()).min_w_0().truncate().text_color(theme.muted).child(line.text))
        });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .children(notice)
            .children(self.render_conflict_notice(theme, cx))
            .children(undo)
            .children(sync)
            .into_any_element()
    }
}

/// Where a drag over a row lands: its top and bottom quarters are before
/// and after it (a folder's; a document's halves, since nothing drops into
/// one), the rest into it.
pub fn drop_at(y: gpui::Pixels, bounds: gpui::Bounds<gpui::Pixels>, folder: bool) -> DropAt {
    let h = bounds.size.height.as_f32().max(1.0);
    let t = ((y - bounds.origin.y).as_f32() / h).clamp(0.0, 1.0);
    if !folder {
        return if t < 0.5 { DropAt::Before } else { DropAt::After };
    }
    if t < 0.25 {
        DropAt::Before
    } else if t > 0.75 {
        DropAt::After
    } else {
        DropAt::Into
    }
}

fn tone_color(tone: Tone, theme: &Theme) -> Hsla {
    match tone {
        Tone::Good => theme.icon_green,
        Tone::Busy => theme.icon_yellow,
        Tone::Muted => theme.form_hint,
        Tone::Bad => theme.error,
    }
}

/// A centred note in the main area.
fn note(selector: &'static str, title: &'static str, detail: Option<String>, theme: &Theme) -> gpui::Div {
    div()
        .debug_selector(move || selector.into())
        .flex()
        .flex_col()
        .flex_1()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .p(px(24.0))
        .child(div().type_style(Type::BaseMedium).text_color(theme.text_loud).child(title))
        .children(detail.map(|d| div().type_style(Type::Small).text_color(theme.muted).child(d)))
}

/// A tree row's element key: its debug selector, the chip's key for it.
fn row_key(path: &str) -> String {
    format!("docs-row-{path}")
}

/// Whether `path` sits under one of the folders in `closing`.
fn under_any(path: &str, closing: &BTreeSet<String>) -> bool {
    path.match_indices('/').any(|(i, _)| closing.contains(&path[..i]))
}

/// The rows a frame draws at `now`: the tree's, plus the rows of each
/// folder still folding closed, so they close rather than vanish (the
/// sidebar's sections do the same). A closing folder's own row shows it
/// closed. Beside each row, its index in [`DocsTree::rows`], or `None` for a
/// row folding away. A filter shows what it shows, with nothing folding.
fn drawn_rows(tree: &DocsTree, folds: &Folds<String>, now: Instant) -> (Vec<TreeRow>, Vec<Option<usize>>) {
    let mut closing = BTreeSet::new();
    if tree.filter().trim().is_empty() && folds.animating(now) {
        fn walk(nodes: &[shelbi_app::docs::DocsNode], f: &mut impl FnMut(&str)) {
            for n in nodes.iter().filter(|n| n.kind == NodeKind::Folder) {
                f(&n.path);
                walk(&n.children, f);
            }
        }
        walk(tree.nodes(), &mut |path| {
            let key = path.to_string();
            if !tree.is_expanded(path) && folds.is_folding(&key, true, now) {
                closing.insert(key);
            }
        });
    }
    let rows = if closing.is_empty() {
        tree.rows()
    } else {
        let mut open = tree.clone();
        open.set_expanded(tree.expanded().map(str::to_string).chain(closing.iter().cloned()));
        let mut rows = open.rows();
        for row in rows.iter_mut().filter(|r| closing.contains(&r.path)) {
            row.expanded = false;
        }
        rows
    };
    let mut next = 0;
    let ixs = rows
        .iter()
        .map(|r| {
            (!under_any(&r.path, &closing)).then(|| {
                next += 1;
                next - 1
            })
        })
        .collect();
    (rows, ixs)
}

impl DocsView {
    /// Point the selection chip at the selected row and give its floating
    /// bounds while it slides: from row to row as the sidebar's does;
    /// placed while the column moves, and snapped when the filter changes
    /// the rows. A selection with no row drawn (or one folding away) has no
    /// chip, so a slide never heads for a row that isn't there.
    fn chip_frame(
        &mut self,
        rows: &[TreeRow],
        ixs: &[Option<usize>],
        now: Instant,
        window: &mut Window,
    ) -> Option<gpui::Bounds<gpui::Pixels>> {
        let key = self
            .tree
            .selected_path()
            .filter(|p| rows.iter().zip(ixs).any(|(r, ix)| ix.is_some() && r.path == *p))
            .map(|p| SharedString::from(row_key(p)));
        let refiltered = self.chip_filter != self.tree.filter();
        if refiltered {
            self.chip_filter = self.tree.filter().to_string();
        }
        let mut track = self.track.borrow_mut();
        if refiltered {
            track.select(None, now, || true);
        }
        let place = self.placing;
        let reduce = self.reduce_motion.clone();
        track.select(key, now, move || place || reduce());
        let chip = track.frame(now);
        if chip.is_some() {
            crate::frame_trace::request(window, "docs-pill");
        }
        chip
    }

    /// How open folder `row`'s body is at `now` (1 for a document).
    fn openness(&self, row: &TreeRow, now: Instant) -> f32 {
        if !row.is_folder() {
            1.0
        } else if !self.tree.filter().trim().is_empty() {
            if row.expanded { 1.0 } else { 0.0 }
        } else {
            self.folds.openness(&row.path, !self.tree.is_expanded(&row.path), now)
        }
    }

    /// The drawn rows, each folder's children in its fold body.
    fn render_rows(
        &self,
        rows: &[TreeRow],
        ixs: &[Option<usize>],
        chip_inline: bool,
        now: Instant,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut at = 0;
        self.render_level(rows, ixs, &mut at, chip_inline, now, theme, cx)
    }

    /// The rows from `at` at its depth and under: each row, and after a
    /// folder its children's body, folded as open as it is this frame.
    #[allow(clippy::too_many_arguments)]
    fn render_level(
        &self,
        rows: &[TreeRow],
        ixs: &[Option<usize>],
        at: &mut usize,
        chip_inline: bool,
        now: Instant,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out = Vec::new();
        let Some(depth) = rows.get(*at).map(|r| r.depth) else {
            return out;
        };
        while let Some(row) = rows.get(*at).filter(|r| r.depth >= depth) {
            let ix = ixs[*at];
            *at += 1;
            let openness = self.openness(row, now);
            out.push(self.render_row(row, RowMotion { ix, chip_inline, openness }, theme, cx));
            if rows.get(*at).is_some_and(|next| next.depth > row.depth) {
                let children = self.render_level(rows, ixs, at, chip_inline, now, theme, cx);
                let selector = format!("docs-body-{}", row.path);
                out.push(
                    self.folds
                        .body(row.path.clone(), openness, div().flex().flex_col().children(children))
                        .debug_selector(move || selector)
                        .into_any_element(),
                );
            }
        }
        out
    }
}

impl Render for DocsView {
    /// The leading column's Documentation sidebar.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        let header = self.render_header(&theme, cx);
        let set_up = matches!(&self.status, Some(Ok(s)) if s.set_up);
        let now = (self.clock)();
        // The folders folding open or closed.
        self.folds.settle(now);
        if self.folds.animating(now) {
            crate::frame_trace::request(window, "docs-folds");
        }
        let (rows, ixs) = drawn_rows(&self.tree, &self.folds, now);
        let chip = self.chip_frame(&rows, &ixs, now, window);
        let body: AnyElement = if !set_up {
            let text = match &self.status {
                None => "Loading…",
                Some(Err(_)) => "The docs' hub is out of reach.",
                Some(Ok(s)) if s.setting_up => shelbi_app::docs_onboarding::SETTING_UP_DOCS,
                Some(Ok(_)) => "This project has no docs yet. Set them up from the main area.",
            };
            div()
                .debug_selector(|| "docs-tree-empty".into())
                .flex_1()
                .px(px(20.0))
                .py(px(8.0))
                .type_style(Type::Small)
                .text_color(theme.muted)
                .child(text)
                .into_any_element()
        } else {
            let empty = rows.is_empty().then(|| {
                let text = if self.tree.filter().is_empty() {
                    if self.tree_error.is_some() { "Couldn't read the docs." } else { "No documents yet." }
                } else {
                    "Nothing matches."
                };
                div()
                    .debug_selector(|| "docs-tree-empty".into())
                    .px(px(20.0))
                    .py(px(8.0))
                    .type_style(Type::Small)
                    .text_color(theme.muted)
                    .child(text)
            });
            let row_elements = self.render_rows(&rows, &ixs, chip.is_none(), now, &theme, cx);
            // While the selection chip slides it is drawn here, under every
            // row, as the sidebar draws its own.
            let floating = chip.map(|bounds| {
                style::sliding_nav_chip(bounds, &theme)
            });
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(self.render_filter(window, &theme, cx))
                .child(
                    div()
                        .id("docs-tree")
                        .debug_selector(|| "docs-tree".into())
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .relative()
                        .pb(px(8.0))
                        .child(motion::origin_probe(&self.track))
                        .children(floating)
                        .children(row_elements)
                        .children(empty)
                        // The space under the rows: the top level's menu, and
                        // a drop there moves to the top level.
                        .child(
                            div()
                                .id("docs-tree-rest")
                                .flex_1()
                                .min_h(px(24.0))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(|this, e: &MouseDownEvent, window, cx| {
                                        this.open_menu(None, e.position, window, cx)
                                    }),
                                )
                                .on_drop(cx.listener(|this, drag: &DocsDrag, window, cx| {
                                    this.drop_target = None;
                                    let path = drag.path.clone();
                                    if !edit::folder_of(&path).is_empty() {
                                        this.move_into(&path, "", window, cx);
                                    }
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element()
        };
        div()
            .id("docs-sidebar")
            .debug_selector(|| "docs-sidebar".into())
            .track_focus(&self.focus)
            .key_context("DocsTree")
            .on_key_down(cx.listener(Self::on_key_down))
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.nested(theme.sidebar))
            .text_color(theme.foreground)
            .type_style(Type::Base)
            .child(header)
            .child(body)
            .child(self.render_footer(&theme, cx))
            .children(self.render_menu(cx))
    }
}

#[cfg(test)]
#[path = "docs_document_tests.rs"]
mod doc_tests;

#[cfg(test)]
#[path = "docs_conflict_tests.rs"]
mod conflict_tests;

#[cfg(test)]
#[path = "docs_contents_tests.rs"]
mod contents_tests;

#[cfg(test)]
#[path = "docs_images_tests.rs"]
mod images_tests;

/// A fake hub for the tests and the visual check: docs in memory.
#[cfg(any(test, feature = "visual-check"))]
pub(crate) mod fake {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use shelbi_app::settings::docs::Ask;
    use shelbi_app::docs::{NodeKind, SaveKind, SyncState, DocsCommit, DocsNode, DocsReply, DocsRequest, DocsStatus};
    use shelbi_app::docs_tree_edit as edit;

    /// A hub over a flat list of entries (`Plans/a.md`, `Plans`), answering
    /// what the Documentation asks and recording it.
    /// An entry: folder?, title, text.
    type Entry = (bool, String, String);

    #[derive(Default)]
    pub(crate) struct FakeHub {
        pub status: Option<DocsStatus>,
        /// path → (folder?, title, text).
        pub entries: BTreeMap<String, Entry>,
        pub icons: BTreeMap<String, String>,
        /// Each document's commits, newest first (`Log`).
        pub commits: BTreeMap<String, Vec<DocsCommit>>,
        /// Refuse writes with this.
        pub refuse_writes: Option<String>,
        /// Held documents' sides (`ours` is the entry's text).
        pub conflicts: BTreeMap<String, shelbi_app::docs::DocsConflict>,
        /// Where renamed documents went, by the path they had.
        pub moved: BTreeMap<String, String>,
        /// The docs' setting is off (or the hub is older): titles name no
        /// files.
        pub keeps_names: bool,
        /// Documents whose typed title hasn't named their file yet.
        pub settling: std::collections::BTreeSet<String>,
        pub asked: Vec<DocsRequest>,
        trashed: Vec<Vec<(String, Entry)>>,
    }

    impl FakeHub {
        pub(crate) fn sample() -> FakeHub {
            let mut hub = FakeHub {
                status: Some(DocsStatus {
                    set_up: true,
                    state: SyncState::Synced,
                    auto: true,
                    source: "branch".into(),
                    branch: "docs/planning".into(),
                    root: "/tmp/docs".into(),
                    ..DocsStatus::not_set_up()
                }),
                ..FakeHub::default()
            };
            for folder in ["Plans", "Plans/Archive", "Research"] {
                hub.entries.insert(folder.into(), (true, edit::name_of(folder).into(), String::new()));
            }
            for (path, title) in [
                ("Plans/awareness-v2.md", "Awareness v2"),
                ("Plans/opencode-integration.md", "OpenCode integration"),
                ("Plans/Archive/old.md", "Old plan"),
                ("README.md", "Read me"),
            ] {
                hub.entries.insert(path.into(), (false, title.into(), format!("# {title}\n\nBody of {path}.\n")));
            }
            hub.icons.insert("Research".into(), "🔬".into());
            hub
        }

        /// Hold `path` (a document of the sample): its text is ours, and
        /// `theirs` came from elsewhere.
        pub(crate) fn hold(&mut self, path: &str, ours: &str, theirs: &str) {
            let title = ours.lines().find_map(|l| l.strip_prefix("# ")).unwrap_or(path).to_string();
            self.entries.insert(path.into(), (false, title, ours.into()));
            self.conflicts.insert(
                path.into(),
                shelbi_app::docs::DocsConflict {
                    path: path.into(),
                    base: None,
                    ours: Some(ours.into()),
                    theirs: Some(theirs.into()),
                    detected_at: "2026-11-27T00:00:00Z".into(),
                },
            );
            self.sync_conflicts();
        }

        fn sync_conflicts(&mut self) {
            if let Some(status) = self.status.as_mut() {
                status.conflicts = self.conflicts.keys().cloned().collect();
                status.state = if status.conflicts.is_empty() { SyncState::Synced } else { SyncState::Conflict };
            }
        }

        fn nodes(&self, under: &str) -> Vec<DocsNode> {
            let mut folders = Vec::new();
            let mut docs = Vec::new();
            for (path, (folder, title, _)) in &self.entries {
                if edit::folder_of(path) != under {
                    continue;
                }
                let node = DocsNode {
                    path: path.clone(),
                    name: edit::name_of(path).into(),
                    title: title.clone(),
                    kind: if *folder { NodeKind::Folder } else { NodeKind::Document },
                    icon: self.icons.get(path).cloned(),
                    children: if *folder { self.nodes(path) } else { Vec::new() },
                };
                if *folder { folders.push(node) } else { docs.push(node) }
            }
            folders.extend(docs);
            folders
        }

        /// Rename the document at `path` after `title`, as the hub does.
        pub(crate) fn name_after(&mut self, path: &str, title: &str) -> String {
            let to = shelbi_app::docs_tree::join(edit::folder_of(path), &format!("{}.md", title.to_lowercase().replace(' ', "-")));
            let entry = self.entries.remove(path).expect("the document");
            self.entries.insert(to.clone(), entry);
            self.moved.insert(path.to_string(), to.clone());
            to
        }

        fn under(&self, path: &str) -> Vec<String> {
            self.entries
                .keys()
                .filter(|p| *p == path || p.starts_with(&format!("{path}/")))
                .cloned()
                .collect()
        }

        #[cfg(test)]
        pub(crate) fn answer_for_test(&mut self, req: DocsRequest) -> DocsReply {
            self.answer(req)
        }

        fn answer(&mut self, req: DocsRequest) -> DocsReply {
            self.asked.push(req.clone());
            let Some(status) = self.status.clone() else {
                return DocsReply::failed(shelbi_app::docs::FailureKind::Failed, "hub down");
            };
            match req {
                DocsRequest::Status | DocsRequest::Sync(_) | DocsRequest::Init => DocsReply::Status(status),
                DocsRequest::Tree { .. } => DocsReply::Tree(self.nodes("")),
                DocsRequest::Read { path, .. } => match self.entries.get(&path) {
                    Some((false, _, text)) => DocsReply::Doc { path, content: text.clone() },
                    _ => {
                        let moved_to = self.moved.get(&path).cloned();
                        let mut reply = DocsReply::failed(shelbi_app::docs::FailureKind::NotFound, path);
                        if let DocsReply::Failed(f) = &mut reply {
                            f.moved_to = moved_to;
                        }
                        reply
                    }
                },
                DocsRequest::Write { path, content, save, .. } => {
                    if let Some(why) = self.refuse_writes.clone() {
                        return DocsReply::failed(shelbi_app::docs::FailureKind::Conflict, why);
                    }
                    let title = content
                        .lines()
                        .find_map(|l| l.strip_prefix("# "))
                        .map(str::to_string)
                        .unwrap_or_else(|| edit::name_of(&path).trim_end_matches(".md").to_string());
                    let asked = path;
                    let path = self.moved.get(&asked).cloned().unwrap_or_else(|| asked.clone());
                    let was = self.entries.insert(path.clone(), (false, title.clone(), content));
                    // A finished edit's new title names the file.
                    let retitled = was.is_none_or(|(_, before, _)| before != title);
                    if self.keeps_names || save != SaveKind::Edited || !(retitled || self.settling.remove(&path)) {
                        if retitled {
                            self.settling.insert(path.clone());
                        }
                        return if path == asked { DocsReply::Done } else { DocsReply::Saved { path, why: None } };
                    }
                    DocsReply::Saved { path: self.name_after(&path, &title), why: None }
                }
                DocsRequest::Log { path, limit } => DocsReply::Log(
                    path.and_then(|p| self.commits.get(&p).cloned())
                        .unwrap_or_default()
                        .into_iter()
                        .take(limit)
                        .collect(),
                ),
                DocsRequest::Search { query, .. } => {
                    let q = query.to_lowercase();
                    DocsReply::Matches(
                        self.entries
                            .iter()
                            .filter(|(_, (folder, _, _))| !folder)
                            .flat_map(|(path, (_, _, text))| {
                                text.lines().enumerate().filter(|(_, l)| l.to_lowercase().contains(&q)).map(|(i, l)| {
                                    shelbi_app::docs::DocsMatch {
                                        path: path.clone(),
                                        line: i + 1,
                                        text: l.to_string(),
                                        start: 0,
                                        end: 0,
                                    }
                                })
                            })
                            .collect(),
                    )
                }
                DocsRequest::New { path, .. } => {
                    let folder = !path.ends_with(".md");
                    let title = edit::name_of(&path).trim_end_matches(".md").to_string();
                    self.entries.insert(path, (folder, title.clone(), format!("# {title}\n")));
                    DocsReply::Done
                }
                DocsRequest::Move { from, to, .. } | DocsRequest::Copy { from, to, .. } => {
                    if self.entries.contains_key(&to) {
                        return DocsReply::failed(shelbi_app::docs::FailureKind::Exists, to);
                    }
                    let copy = matches!(self.asked.last(), Some(DocsRequest::Copy { .. }));
                    for p in self.under(&from) {
                        let entry = if copy { self.entries[&p].clone() } else { self.entries.remove(&p).unwrap() };
                        self.entries.insert(edit::moved(&p, &from, &to), entry);
                    }
                    DocsReply::Done
                }
                DocsRequest::Trash { path, .. } => {
                    let gone: Vec<_> = self
                        .under(&path)
                        .into_iter()
                        .map(|p| {
                            let e = self.entries.remove(&p).unwrap();
                            (p, e)
                        })
                        .collect();
                    self.trashed.push(gone);
                    DocsReply::Trashed { token: format!("t{}", self.trashed.len()) }
                }
                DocsRequest::Conflict { path } => match self.conflicts.get(&path) {
                    Some(c) => {
                        let mut c = c.clone();
                        c.ours = self.entries.get(&path).map(|e| e.2.clone());
                        DocsReply::Conflict(c)
                    }
                    None => DocsReply::failed(shelbi_app::docs::FailureKind::Conflict, format!("`{path}` isn't in conflict")),
                },
                DocsRequest::Resolve { path, resolution, .. } => {
                    let Some(mut held) = self.conflicts.get(&path).cloned() else {
                        return DocsReply::failed(shelbi_app::docs::FailureKind::Conflict, format!("`{path}` isn't in conflict"));
                    };
                    held.ours = self.entries.get(&path).map(|e| e.2.clone());
                    match shelbi_app::docs_conflict::resolve(&held, &resolution) {
                        Ok(content) => {
                            self.conflicts.remove(&path);
                            self.sync_conflicts();
                            match content {
                                Some(text) => {
                                    let title = self.entries.get(&path).map(|e| e.1.clone()).unwrap_or_default();
                                    self.entries.insert(path, (false, title, text));
                                }
                                None => {
                                    self.entries.remove(&path);
                                }
                            }
                            DocsReply::Done
                        }
                        Err(e) => DocsReply::failed(shelbi_app::docs::FailureKind::Conflict, e),
                    }
                }
                DocsRequest::Untrash { token, .. } => {
                    let ix: usize = token[1..].parse().unwrap();
                    for (p, e) in self.trashed[ix - 1].clone() {
                        self.entries.insert(p, e);
                    }
                    DocsReply::Done
                }
                _ => DocsReply::Done,
            }
        }
    }

    pub(crate) fn ask_of(hub: &Arc<Mutex<FakeHub>>) -> Ask {
        let hub = hub.clone();
        Arc::new(move |req| hub.lock().unwrap().answer(req))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use gpui::{Modifiers, TestAppContext, VisualTestContext};

    pub(crate) use super::fake::{ask_of, FakeHub};
    use super::*;

    pub(super) struct T {
        pub(super) cx: VisualTestContext,
        pub(super) view: Entity<DocsView>,
        pub(super) hub: Arc<Mutex<FakeHub>>,
        /// The view's clock and Reduce Motion setting.
        pub(super) now: Rc<std::cell::Cell<Instant>>,
        pub(super) reduce_motion: Rc<std::cell::Cell<bool>>,
    }

    impl T {
        /// The tree under Reduce Motion, so its folds and chip land at once:
        /// what the behavior tests check is where things end up.
        pub(super) fn open(cx: &mut TestAppContext, hub: FakeHub) -> T {
            let t = T::animated(cx, hub);
            t.reduce_motion.set(true);
            t
        }

        /// The tree with its motion on, on a clock the test moves
        /// ([`Self::advance`]).
        pub(super) fn animated(cx: &mut TestAppContext, hub: FakeHub) -> T {
            super::super::about::tests::init(cx);
            let hub = Arc::new(Mutex::new(hub));
            let ask = ask_of(&hub);
            let store = shelbi_app::settings::store::Disk::store("alpha");
            let mut slot = None;
            let window = cx.add_window(|window, cx| {
                let view = cx.new(|cx| DocsView::with_ask(ask, store, true, window, cx));
                slot = Some(view.clone());
                Host(view)
            });
            let mut cx = VisualTestContext::from_window(window.into(), cx);
            let view = slot.unwrap();
            let now = Rc::new(std::cell::Cell::new(Instant::now()));
            let reduce_motion = Rc::new(std::cell::Cell::new(false));
            let (n, r) = (now.clone(), reduce_motion.clone());
            cx.update(|window, cx| view.update(cx, |v, cx| {
                v.set_motion(Rc::new(move || n.get()), Rc::new(move || r.get()));
                v.show(window, cx);
                v.focus.focus(window, cx);
            }));
            cx.run_until_parked();
            let mut t = T { cx, view, hub, now, reduce_motion };
            t.draw();
            t
        }

        /// Draw a frame at the clock's time.
        pub(super) fn draw(&mut self) {
            self.cx.update(|window, cx| window.draw(cx).clear(cx));
            self.cx.run_until_parked();
        }

        /// Move the clock on by `by`, and draw the frame then.
        pub(super) fn advance(&mut self, by: Duration) {
            self.now.set(self.now.get() + by);
            self.draw();
        }

        pub(super) fn bounds(&mut self, selector: &str) -> Option<gpui::Bounds<gpui::Pixels>> {
            self.cx.debug_bounds(Box::leak(selector.to_string().into_boxed_str()))
        }

        pub(super) fn height(&mut self, selector: &str) -> f32 {
            self.bounds(selector).map_or(0.0, |b| b.size.height.as_f32())
        }

        pub(super) fn top(&mut self, selector: &str) -> f32 {
            self.bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn")).top().as_f32()
        }

        pub(super) fn read<R>(&mut self, f: impl FnOnce(&DocsView) -> R) -> R {
            self.view.read_with(&self.cx, |v, _| f(v))
        }

        pub(super) fn update<R>(&mut self, f: impl FnOnce(&mut DocsView, &mut Window, &mut Context<DocsView>) -> R) -> R {
            let view = self.view.clone();
            let r = self.cx.update(|window, cx| view.update(cx, |v, cx| f(v, window, cx)));
            self.cx.run_until_parked();
            r
        }

        pub(super) fn keys(&mut self, keys: &str) {
            self.cx.simulate_keystrokes(keys);
            self.cx.run_until_parked();
        }

        pub(super) fn titles(&mut self) -> Vec<String> {
            self.read(|v| v.tree.rows().iter().map(|r| r.title.clone()).collect())
        }

        pub(super) fn selected(&mut self) -> Option<String> {
            self.read(|v| v.tree.selected_path().map(str::to_string))
        }

        pub(super) fn asked(&self) -> Vec<DocsRequest> {
            std::mem::take(&mut self.hub.lock().unwrap().asked)
        }

        pub(super) fn drawn(&mut self, selector: &str) -> bool {
            self.cx.run_until_parked();
            self.cx.debug_bounds(Box::leak(selector.to_string().into_boxed_str())).is_some()
        }

        pub(super) fn click(&mut self, selector: &str) {
            let b = self.cx.debug_bounds(Box::leak(selector.to_string().into_boxed_str())).unwrap_or_else(|| panic!("{selector} isn't drawn"));
            self.cx.simulate_click(b.center(), Modifiers::none());
            self.cx.run_until_parked();
        }
    }

    /// The tree beside the main area, as the window lays them out.
    struct Host(Entity<DocsView>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let main = self.0.update(cx, |v, cx| v.render_main(cx));
            div()
                .flex()
                .flex_row()
                .size_full()
                .child(div().w(px(280.0)).h_full().child(self.0.clone()))
                .child(div().flex_1().min_w_0().h_full().child(main))
        }
    }

    #[gpui::test]
    fn the_tree_shows_titles_folders_first_with_its_first_level_open(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        assert_eq!(
            t.titles(),
            ["Plans", "Archive", "Awareness v2", "OpenCode integration", "Research", "Read me"]
        );
        assert!(t.drawn("docs-row-Plans/awareness-v2.md"));
        assert!(t.drawn("docs-sync-status"));
        // Archive is closed: its document isn't drawn.
        assert!(!t.drawn("docs-row-Plans/Archive/old.md"));
        assert_eq!(t.read(|v| v.expanded()), ["Plans", "Research"]);
    }

    #[gpui::test]
    fn arrows_walk_and_fold_the_tree_and_enter_opens_a_document(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        assert_eq!(t.selected().as_deref(), Some("Plans"));
        t.keys("down right");
        assert_eq!(t.selected().as_deref(), Some("Plans/Archive"));
        assert!(t.drawn("docs-row-Plans/Archive/old.md"));
        t.keys("left");
        assert!(!t.drawn("docs-row-Plans/Archive/old.md"));
        t.keys("left");
        assert_eq!(t.selected().as_deref(), Some("Plans"));
        t.keys("left");
        assert_eq!(t.titles(), ["Plans", "Research", "Read me"]);
        t.keys("down down enter");
        assert_eq!(t.read(|v| v.open_path().map(str::to_string)).as_deref(), Some("README.md"));
        assert!(t.drawn("docs-breadcrumb"));
        assert!(t.drawn("docs-doc-body"));
        // Enter on the open document renames it in place.
        t.keys("enter");
        assert_eq!(t.read(|v| v.renaming().map(str::to_string)).as_deref(), Some("README.md"));
        assert!(t.drawn("docs-rename"));
    }

    #[gpui::test]
    fn a_click_opens_a_document_and_a_folder_opens_or_closes(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        t.click("docs-row-Plans/opencode-integration.md");
        assert_eq!(t.read(|v| v.open_path().map(str::to_string)).as_deref(), Some("Plans/opencode-integration.md"));
        assert!(t.drawn("docs-open-row"));
        t.click("docs-row-Plans");
        assert_eq!(t.titles(), ["Plans", "Research", "Read me"]);
    }

    #[gpui::test]
    fn f2_renames_in_place_keeping_the_extension_and_esc_cancels(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        t.update(|v, window, cx| {
            v.tree.select_path("Plans/awareness-v2.md");
            v.open_doc("Plans/awareness-v2.md", window, cx);
        });
        t.asked();
        t.keys("f2");
        let input = t.read(|v| v.rename_input()).expect("the rename field");
        assert_eq!(input.read_with(&t.cx, |s, _| s.value().to_string()), "awareness-v2");
        t.cx.simulate_input("awareness");
        t.keys("enter");
        let moved = t.asked().into_iter().find(|r| matches!(r, DocsRequest::Move { .. }));
        assert_eq!(
            moved,
            Some(DocsRequest::Move { from: "Plans/awareness-v2.md".into(), to: "Plans/awareness.md".into(), by: Author::Person })
        );
        assert_eq!(t.selected().as_deref(), Some("Plans/awareness.md"));
        assert_eq!(t.read(|v| v.open_path().map(str::to_string)).as_deref(), Some("Plans/awareness.md"));

        t.keys("f2");
        t.cx.simulate_input("x");
        t.keys("escape");
        assert_eq!(t.read(|v| v.renaming().map(str::to_string)), None);
        assert!(t.asked().iter().all(|r| !matches!(r, DocsRequest::Move { .. })));
    }

    #[gpui::test]
    fn new_document_makes_one_in_the_selected_folder_and_renames_it(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        t.update(|v, _, _| {
            v.tree.select_path("Plans/opencode-integration.md");
        });
        t.asked();
        // ⌘N is the window's New Window: the tree leaves it alone.
        t.keys(if cfg!(target_os = "macos") { "cmd-n" } else { "ctrl-n" });
        assert!(!t.asked().iter().any(|r| matches!(r, DocsRequest::New { .. })));
        t.update(|v, window, cx| v.create(NodeKind::Document, window, cx));
        let asked = t.asked();
        assert!(asked.contains(&DocsRequest::New {
            path: "Plans/Untitled.md".into(),
            content: None,
            title: None,
            by: Author::Person
        }));
        assert_eq!(t.read(|v| v.renaming().map(str::to_string)).as_deref(), Some("Plans/Untitled.md"));
        assert_eq!(t.read(|v| v.open_path().map(str::to_string)).as_deref(), Some("Plans/Untitled.md"));
        // What's typed is its title, and the hub names the file after it.
        t.cx.simulate_input("API design");
        t.keys("enter");
        assert_eq!(t.hub.lock().unwrap().entries["Plans/api-design.md"].2, "# API design\n");
        assert!(!t.hub.lock().unwrap().entries.contains_key("Plans/Untitled.md"));
        assert_eq!(t.read(|v| v.open_path().map(str::to_string)).as_deref(), Some("Plans/api-design.md"));
        assert_eq!(t.selected().as_deref(), Some("Plans/api-design.md"));
        let editor = t.read(|v| v.doc_editor()).unwrap();
        assert_eq!(editor.read_with(&t.cx, |e, _| e.text().to_string()), "# API design\n");
        assert!(t.asked().iter().all(|r| !matches!(r, DocsRequest::Move { .. })));
        // ⇧⌘N: a folder.
        t.keys(if cfg!(target_os = "macos") { "cmd-shift-n" } else { "ctrl-shift-n" });
        assert!(t.asked().iter().any(|r| matches!(r, DocsRequest::New { path, .. } if path == "Plans/New Folder")));
    }

    /// Docs whose files aren't named after titles: the file takes the name
    /// as it was typed.
    #[gpui::test]
    fn a_new_document_is_named_as_typed_where_titles_name_no_files(cx: &mut TestAppContext) {
        let mut hub = FakeHub::sample();
        hub.keeps_names = true;
        let mut t = T::open(cx, hub);
        t.update(|v, window, cx| {
            v.tree.select_path("Plans/opencode-integration.md");
            v.create(NodeKind::Document, window, cx);
        });
        t.cx.simulate_input("API design");
        t.keys("enter");
        assert_eq!(t.hub.lock().unwrap().entries["Plans/API design.md"].2, "# API design\n");
        assert_eq!(t.read(|v| v.open_path().map(str::to_string)).as_deref(), Some("Plans/API design.md"));
    }

    #[gpui::test]
    fn delete_trashes_and_undo_puts_it_back(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        t.update(|v, window, cx| {
            v.tree.select_path("Plans/awareness-v2.md");
            v.open_doc("Plans/awareness-v2.md", window, cx);
        });
        t.keys("delete");
        assert!(!t.titles().contains(&"Awareness v2".to_string()));
        assert!(t.drawn("docs-undo"));
        assert_eq!(t.read(|v| v.open_path().map(str::to_string)), None, "the open document went with it");
        t.click("docs-undo-button");
        assert!(t.titles().contains(&"Awareness v2".to_string()));
        assert!(t.asked().iter().any(|r| matches!(r, DocsRequest::Untrash { token, .. } if token == "t1")));
        assert!(!t.drawn("docs-undo"));
    }

    #[gpui::test]
    fn the_context_menu_lists_its_actions_and_moves_to_a_folder(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        let b = t.cx.debug_bounds("docs-row-README.md").unwrap();
        t.cx.simulate_event(gpui::MouseDownEvent {
            position: b.center(),
            button: MouseButton::Right,
            modifiers: Modifiers::none(),
            click_count: 1,
            first_mouse: false,
        });
        t.cx.run_until_parked();
        for action in MenuAction::ALL {
            assert!(t.drawn(&format!("docs-menu-{}", action.slug())), "{action:?}");
        }
        assert_eq!(t.selected().as_deref(), Some("README.md"));
        t.click("docs-menu-move-to");
        assert!(t.drawn("docs-move-Plans/Archive"));
        assert!(!t.drawn("docs-move-"), "it's at the top level already");
        t.asked();
        t.click("docs-move-Research");
        assert!(t.asked().contains(&DocsRequest::Move {
            from: "README.md".into(),
            to: "Research/README.md".into(),
            by: Author::Person
        }));
        assert_eq!(t.selected().as_deref(), Some("Research/README.md"));
        assert!(t.read(|v| v.menu().is_none()));

        // On the empty space: the top level's New and Reveal only.
        t.update(|v, window, cx| v.open_menu(None, gpui::point(px(10.0), px(400.0)), window, cx));
        assert!(t.drawn("docs-menu-new-document"));
        assert!(!t.drawn("docs-menu-delete"));
        t.keys("escape");
        assert!(t.read(|v| v.menu().is_none()));
    }

    #[gpui::test]
    fn the_header_has_back_new_document_new_folder_and_the_toggle_only(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        for shown in ["docs-back", "docs-title", "docs-new-document", "docs-new-folder", "docs-toggle"] {
            assert!(t.drawn(shown), "{shown}");
        }
        assert!(!t.drawn("docs-more"));
        assert!(!t.drawn("docs-search"));
        // 12pt in, the filter's edge: not the main sidebar's 8pt.
        let header = t.bounds("docs-header").unwrap();
        assert_eq!(t.bounds("docs-back").unwrap().left() - header.left(), px(12.0));
        t.asked();
        t.click("docs-new-document");
        assert!(t.asked().iter().any(|r| matches!(r, DocsRequest::New { .. })), "New Document makes one");
        assert!(t.read(|v| v.menu().is_none()));
    }

    #[gpui::test]
    fn duplicate_copies_beside_and_copy_path_takes_the_docs_path(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        t.update(|v, window, cx| {
            v.open_menu(Some("Plans/awareness-v2.md".into()), gpui::point(px(10.0), px(10.0)), window, cx);
            v.menu_action(MenuAction::Duplicate, window, cx);
        });
        assert!(t.asked().contains(&DocsRequest::Copy {
            from: "Plans/awareness-v2.md".into(),
            to: "Plans/awareness-v2 copy.md".into(),
            by: Author::Person
        }));
        t.update(|v, window, cx| {
            v.open_menu(Some("Plans/awareness-v2.md".into()), gpui::point(px(10.0), px(10.0)), window, cx);
            v.menu_action(MenuAction::CopyPath, window, cx);
        });
        let copied = t.cx.update(|_, cx| cx.read_from_clipboard()).and_then(|c| c.text());
        assert_eq!(copied.as_deref(), Some("Plans/awareness-v2.md"));
    }

    #[gpui::test]
    fn a_drop_moves_into_a_folder_and_between_folders_reorders(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        t.update(|v, window, cx| v.drop_on("README.md", "Plans", DropAt::Into, window, cx));
        assert!(t.asked().contains(&DocsRequest::Move {
            from: "README.md".into(),
            to: "Plans/README.md".into(),
            by: Author::Person
        }));
        t.update(|v, window, cx| v.drop_on("Research", "Plans", DropAt::Before, window, cx));
        let asked = t.asked();
        assert!(asked.contains(&DocsRequest::Reorder {
            folder: String::new(),
            order: vec!["Research".into(), "Plans".into()],
            by: Author::Person
        }), "{asked:?}");
        t.update(|v, window, cx| v.drop_on("Plans", "Plans/Archive", DropAt::Into, window, cx));
        assert!(t.read(|v| v.notice().is_some()), "a folder can't go into itself");
    }

    #[test]
    fn a_rows_edges_drop_before_and_after_and_its_middle_drops_in() {
        let b = gpui::Bounds::new(gpui::point(px(0.0), px(100.0)), gpui::size(px(200.0), px(20.0)));
        assert_eq!(drop_at(px(102.0), b, true), DropAt::Before);
        assert_eq!(drop_at(px(110.0), b, true), DropAt::Into);
        assert_eq!(drop_at(px(118.0), b, true), DropAt::After);
        assert_eq!(drop_at(px(108.0), b, false), DropAt::Before);
        assert_eq!(drop_at(px(112.0), b, false), DropAt::After);
    }

    #[gpui::test]
    fn the_filter_narrows_the_rows_and_esc_clears_it(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        t.keys(if cfg!(target_os = "macos") { "cmd-f" } else { "ctrl-f" });
        t.cx.simulate_input("old");
        assert_eq!(t.titles(), ["Plans", "Archive", "Old plan"]);
        t.keys("escape");
        assert_eq!(t.read(|v| v.tree.filter().to_string()), "");
        assert!(t.titles().len() > 3);
    }

    impl T {
        /// Open the Documentation as the window does: the keyboard in Search.
        fn search(&mut self) {
            self.update(|v, window, cx| v.focus_search(window, cx));
            self.draw();
            assert!(self.in_search());
        }

        fn in_search(&mut self) -> bool {
            let filter = self.read(|v| v.filter.clone());
            self.cx.update(|window, cx| filter.read(cx).focus_handle(cx).is_focused(window))
        }

        fn searched(&mut self) -> String {
            let filter = self.read(|v| v.filter.clone());
            filter.read_with(&self.cx, |s, _| s.value().to_string())
        }

        fn open_path(&mut self) -> Option<String> {
            self.read(|v| v.open_path().map(str::to_string))
        }
    }

    #[gpui::test]
    fn arrows_in_search_walk_the_rows_and_typing_goes_on(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        t.search();
        t.keys("down down");
        assert_eq!(t.selected().as_deref(), Some("Plans/awareness-v2.md"));
        t.keys("up");
        assert_eq!(t.selected().as_deref(), Some("Plans/Archive"));
        assert_eq!(t.open_path(), None, "moving only selects");
        // Typing selects the first match, not the folder shown over it.
        t.cx.simulate_input("plan");
        assert_eq!(t.titles(), ["Plans", "Archive", "Old plan"]);
        assert_eq!(t.selected().as_deref(), Some("Plans"), "a folder that matches is one");
        t.cx.simulate_input("x");
        t.keys("backspace backspace backspace backspace backspace");
        t.cx.simulate_input("awa");
        assert_eq!(t.titles(), ["Plans", "Awareness v2"]);
        assert_eq!(t.selected().as_deref(), Some("Plans/awareness-v2.md"));
        // The rows move under the cursor, which stays where it is.
        t.keys("left up");
        assert_eq!(t.selected().as_deref(), Some("Plans"));
        t.keys("down down");
        assert_eq!(t.selected().as_deref(), Some("Plans/awareness-v2.md"));
        t.cx.simulate_input("x");
        assert_eq!(t.searched(), "awxa");
        assert!(t.in_search());
    }

    #[gpui::test]
    fn arrows_scroll_the_selected_row_into_view(cx: &mut TestAppContext) {
        let mut hub = FakeHub::sample();
        for i in 0..80 {
            hub.entries.insert(format!("n{i:02}.md"), (false, format!("Note {i:02}"), String::new()));
        }
        let mut t = T::open(cx, hub);
        let shows = |t: &mut T, when: &str| {
            t.draw();
            let selected = t.selected().unwrap();
            let (tree, row) = (t.bounds("docs-tree").unwrap(), t.bounds(&row_key(&selected)).unwrap());
            assert!(row.top() >= tree.top() && row.bottom() <= tree.bottom(), "{when}: {selected} {row:?} in {tree:?}");
        };
        t.search();
        for text in ["", "note"] {
            t.cx.simulate_input(text);
            t.draw();
            t.keys(&["down"; 90].join(" "));
            assert_eq!(t.selected().as_deref(), Some("n79.md"));
            shows(&mut t, "down");
            t.keys(&["up"; 90].join(" "));
            shows(&mut t, "up");
        }
    }

    #[gpui::test]
    fn return_in_search_opens_or_folds_and_never_renames(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        t.search();
        t.keys("enter");
        assert_eq!(t.titles(), ["Plans", "Research", "Read me"]);
        assert!(t.in_search(), "a folder leaves the keyboard there");
        t.keys("enter down down enter");
        assert_eq!(t.open_path().as_deref(), Some("Plans/awareness-v2.md"));
        assert_eq!(t.read(|v| v.keys()), DocsKeys::Document);
        assert!(!t.in_search(), "the document it opened has the keyboard");
        // On the document already open the keyboard stays.
        t.search();
        t.keys("enter");
        assert_eq!(t.read(|v| v.renaming().map(str::to_string)), None);
        assert!(t.in_search());
        t.keys("down");
        assert_eq!(t.selected().as_deref(), Some("Plans/opencode-integration.md"));
        // With no match there is nothing to open.
        t.cx.simulate_input("zzz");
        t.keys("enter");
        assert_eq!(t.open_path().as_deref(), Some("Plans/awareness-v2.md"));
        assert!(t.in_search());
        t.keys("escape");
        // Typed, then Return: the match, under its closed folder.
        t.cx.simulate_input("old");
        t.keys("enter");
        assert_eq!(t.open_path().as_deref(), Some("Plans/Archive/old.md"));
        assert!(!t.in_search());
        // A folder folds under the text too.
        assert_eq!(t.searched(), "old");
        t.search();
        t.keys("up enter");
        assert_eq!(t.titles(), ["Plans", "Archive"]);
        t.keys("enter");
        assert_eq!(t.titles(), ["Plans", "Archive", "Old plan"]);
        assert!(t.in_search());
    }

    #[gpui::test]
    fn left_and_right_fold_only_while_search_is_empty(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        t.search();
        t.keys("left");
        assert_eq!(t.titles(), ["Plans", "Research", "Read me"]);
        t.keys("right");
        assert_eq!(t.titles().len(), 6);
        t.cx.simulate_input("ab");
        t.keys("left");
        t.cx.simulate_input("x");
        t.keys("right");
        t.cx.simulate_input("y");
        assert_eq!(t.searched(), "axby");
        t.keys("escape");
        assert_eq!(t.searched(), "");
        assert_eq!(t.read(|v| v.expanded()), ["Plans", "Research"], "the text's ← → folded nothing");
        assert!(t.in_search());
    }

    #[gpui::test]
    fn search_renames_and_makes_a_folder_and_has_the_keys_again(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        t.search();
        t.keys("down down f2");
        assert_eq!(t.read(|v| v.renaming().map(str::to_string)).as_deref(), Some("Plans/awareness-v2.md"));
        t.keys("escape");
        assert!(t.in_search());
        // A new folder shows whatever is typed, to be named.
        t.cx.simulate_input("awa");
        t.keys(if cfg!(target_os = "macos") { "cmd-shift-n" } else { "ctrl-shift-n" });
        t.draw();
        assert_eq!(t.read(|v| v.renaming().map(str::to_string)).as_deref(), Some("Plans/New Folder"));
        assert!(t.drawn("docs-rename"));
        t.cx.simulate_input("Notes");
        t.keys("enter");
        assert_eq!(t.selected().as_deref(), Some("Plans/Notes"));
        assert!(t.in_search());
    }

    #[gpui::test]
    fn no_key_in_search_deletes_or_undoes_a_delete(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        t.update(|v, window, cx| v.delete("README.md", window, cx));
        t.search();
        t.asked();
        let edits = if cfg!(target_os = "macos") {
            "delete cmd-backspace cmd-delete backspace space cmd-z"
        } else {
            "delete ctrl-backspace ctrl-delete backspace space ctrl-z"
        };
        for text in ["", "awa"] {
            t.cx.simulate_input(text);
            t.keys(edits);
        }
        let changed = |r: &DocsRequest| matches!(r, DocsRequest::Trash { .. } | DocsRequest::Untrash { .. });
        assert!(!t.asked().iter().any(changed));
        assert_eq!(t.open_path(), None, "Space opens nothing");
        assert!(t.in_search());
    }

    #[gpui::test]
    fn opening_again_selects_the_text_left_in_search(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        t.search();
        t.cx.simulate_input("awa");
        t.update(|v, window, cx| v.focus_tree(window, cx));
        t.draw();
        t.search();
        assert_eq!(t.searched(), "awa");
        t.cx.simulate_input("old");
        assert_eq!(t.searched(), "old");
    }

    #[gpui::test]
    fn a_click_in_the_document_ends_a_rename_and_keeps_the_keyboard(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        t.search();
        t.cx.update(|window, _| window.activate_window());
        t.keys("down down enter");
        t.search();
        t.keys("f2");
        t.draw();
        assert!(t.read(|v| v.renaming().is_some()));
        t.click("docs-doc-column");
        t.draw();
        assert_eq!(t.read(|v| v.renaming().map(str::to_string)), None);
        assert!(!t.in_search());
        assert_eq!(t.read(|v| v.keys()), DocsKeys::Document);
    }

    /// Whether the chip rests on `row`: the `docs-selection` marker (a
    /// zero-size point inside the selected row) is drawn there, and no
    /// floating chip stands in for it.
    fn chip_on(t: &mut T, row: &str) -> bool {
        let marker = t.bounds("docs-selection").expect("a selected row").origin;
        let row = t.bounds(row).unwrap_or_else(|| panic!("{row} is drawn"));
        t.bounds("sliding-chip").is_none() && row.contains(&marker)
    }

    #[gpui::test]
    fn the_chip_slides_to_the_newly_selected_row(cx: &mut TestAppContext) {
        let mut t = T::animated(cx, FakeHub::sample());
        let from = t.top("docs-row-Plans");
        assert!(chip_on(&mut t, "docs-row-Plans"), "it rests on Plans");
        assert!(!t.read(|v| v.chip_sliding()));

        t.keys("down down");
        t.draw();
        let to = t.top("docs-row-Plans/awareness-v2.md");
        assert!(t.read(|v| v.chip_sliding()), "the chip slides");
        assert!(t.bounds("sliding-chip").is_some(), "the floating chip stands in for the row's");
        t.advance(Duration::from_millis(60));
        let mid = t.top("sliding-chip");
        assert!(mid > from + 1.0 && mid < to + 2.0, "part-way: {mid} from {from} to {to}");

        // Two rows' slide is settled within 400ms, on its row.
        t.advance(Duration::from_millis(400));
        assert!(!t.read(|v| v.chip_sliding()), "settled");
        assert!(chip_on(&mut t, "docs-row-Plans/awareness-v2.md"));
    }

    #[gpui::test]
    fn the_chip_lands_at_once_under_reduce_motion_and_snaps_on_a_filter(cx: &mut TestAppContext) {
        let mut t = T::animated(cx, FakeHub::sample());
        t.reduce_motion.set(true);
        t.keys("down down");
        t.draw();
        assert!(!t.read(|v| v.chip_sliding()), "Reduce Motion: no slide");
        t.reduce_motion.set(false);

        // A filter that moves the selection to another row snaps the chip.
        t.keys(if cfg!(target_os = "macos") { "cmd-f" } else { "ctrl-f" });
        t.cx.simulate_input("read");
        t.draw();
        assert_eq!(t.selected().as_deref(), Some("README.md"));
        assert!(!t.read(|v| v.chip_sliding()), "a filter snaps the chip");
        assert!(chip_on(&mut t, "docs-row-README.md"));
    }

    #[gpui::test]
    fn a_folder_folds_closed_and_the_rows_below_glide_up(cx: &mut TestAppContext) {
        let mut t = T::animated(cx, FakeHub::sample());
        let full = t.height("docs-body-Plans");
        assert!(full > ROW_H * 2.0, "the open body has its rows' height: {full}");
        let below = t.top("docs-row-Research");

        t.click("docs-row-Plans");
        t.draw();
        assert!(t.read(|v| v.is_folding("Plans")), "the fold runs");
        assert_eq!(t.titles(), ["Plans", "Research", "Read me"], "the tree has closed it");
        assert!(t.drawn("docs-row-Plans/awareness-v2.md"), "its rows are drawn while it closes");
        assert!((t.height("docs-body-Plans") - full).abs() < 0.5, "it starts at its full height");

        t.advance(Duration::from_millis(50));
        let mid = t.height("docs-body-Plans");
        assert!(mid > 0.0 && mid < full - 1.0, "part-way: {mid} of {full}");
        assert!(t.top("docs-row-Research") < below, "the rows below glide up");

        t.advance(fold::FOLD);
        assert!(!t.read(|v| v.is_folding("Plans")), "settled");
        assert!(!t.drawn("docs-row-Plans/awareness-v2.md"), "closed: its rows are gone");
        assert!((below - t.top("docs-row-Research") - full).abs() < 0.5, "up by the body's height");
    }

    #[gpui::test]
    fn a_folder_folds_open_from_closed_and_its_rows_wait_to_be_clickable(cx: &mut TestAppContext) {
        let mut t = T::animated(cx, FakeHub::sample());
        let full = t.height("docs-body-Plans");
        t.keys("left");
        // Mid-close its rows are drawn but take no click: the click lands
        // on nothing, the selection stays on the folder.
        t.draw();
        t.click("docs-row-Plans/awareness-v2.md");
        assert_eq!(t.selected().as_deref(), Some("Plans"));
        t.advance(fold::FOLD);

        t.keys("right");
        t.draw();
        assert!(t.read(|v| v.is_folding("Plans")));
        assert!(t.drawn("docs-row-Plans/awareness-v2.md"), "drawn at once, clipped");
        assert!(t.height("docs-body-Plans") < 0.5, "from nothing");
        t.advance(Duration::from_millis(50));
        let mid = t.height("docs-body-Plans");
        assert!(mid > 0.5 && mid < full, "part-way: {mid} of {full}");
        t.advance(fold::FOLD);
        assert!((t.height("docs-body-Plans") - full).abs() < 0.5, "back to its height");
    }

    #[gpui::test]
    fn a_folder_folding_over_the_selection_leaves_no_chip_behind(cx: &mut TestAppContext) {
        let mut t = T::animated(cx, FakeHub::sample());
        t.keys("down down");
        t.advance(Duration::from_millis(400));
        assert_eq!(t.selected().as_deref(), Some("Plans/awareness-v2.md"));
        // Its folder closes with the selection inside (the window's restore,
        // an edit): the chip folds away with its row and isn't drawn after.
        t.update(|v, _, _| v.fold(|tree| tree.set_expanded(vec!["Research".to_string()])));
        t.draw();
        assert!(!t.read(|v| v.chip_sliding()), "nothing to slide to");
        t.advance(fold::FOLD);
        assert!(t.bounds("docs-selection").is_none() && t.bounds("sliding-chip").is_none());
        // Selecting a row again places the chip there rather than sliding
        // it in from where the hidden row was.
        t.keys("down");
        t.draw();
        assert!(!t.read(|v| v.chip_sliding()));
        assert!(t.bounds("docs-selection").is_some());
    }

    #[gpui::test]
    fn a_rename_lands_the_chip_on_the_renamed_row(cx: &mut TestAppContext) {
        let mut t = T::animated(cx, FakeHub::sample());
        t.keys("down down");
        t.advance(Duration::from_millis(400));
        assert!(chip_on(&mut t, "docs-row-Plans/awareness-v2.md"));
        // Renamed to sort last in its folder: the selection follows it to a
        // row the chip has never measured, so it is placed there, not slid
        // from where the old row was.
        t.update(|v, window, cx| v.move_path("Plans/awareness-v2.md", "Plans/zz.md", window, cx));
        t.draw();
        assert_eq!(t.selected().as_deref(), Some("Plans/zz.md"));
        assert!(!t.read(|v| v.chip_sliding()));
        t.draw();
        assert!(chip_on(&mut t, "docs-row-Plans/zz.md"));
        assert!(!t.drawn("docs-row-Plans/awareness-v2.md"));
    }

    #[gpui::test]
    fn a_pushed_change_reads_the_tree_and_the_open_document_again(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        t.update(|v, window, cx| v.open_doc("README.md", window, cx));
        {
            let mut hub = t.hub.lock().unwrap();
            hub.entries.insert("Plans/new.md".into(), (false, "From an agent".into(), "# From an agent\n".into()));
            hub.entries.get_mut("README.md").unwrap().2 = "# Read me\n\nChanged.\n".into();
        }
        t.asked();
        t.update(|v, window, cx| {
            let paths = vec!["Plans/new.md".into(), "README.md".into()];
            v.woke(vec![DocsWake::Changed { paths, source: "agent".into(), moves: Vec::new() }], window, cx)
        });
        assert!(t.titles().contains(&"From an agent".to_string()));
        let asked = t.asked();
        assert!(asked.iter().any(|r| matches!(r, DocsRequest::Read { path, .. } if path == "README.md")), "{asked:?}");
        let editor = t.read(|v| v.doc_editor()).unwrap();
        assert_eq!(editor.read_with(&t.cx, |e, _| e.text().to_string()), "# Read me\n\nChanged.\n");
        // A status change reads the status (its last-synced time) again.
        t.update(|v, window, cx| v.woke(vec![DocsWake::Status("syncing".into())], window, cx));
        assert!(t.asked().contains(&DocsRequest::Status));
    }

    /// A pull the stream never announced (the hub restarted between the
    /// pull and the client's reconnect): the sync finishing, and the
    /// stream coming back, each read the tree again, keeping the reader's
    /// place.
    #[gpui::test]
    fn a_pull_the_stream_missed_shows_once_the_sync_finishes_or_it_reconnects(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        t.update(|v, window, cx| {
            v.tree.set_expanded(["Plans".to_string(), "Plans/Archive".to_string(), "Research".to_string()]);
            v.tree.select_path("Plans/opencode-integration.md");
            v.open_doc("Plans/opencode-integration.md", window, cx);
        });
        assert_eq!(t.selected().as_deref(), Some("Plans/opencode-integration.md"));
        t.asked();

        // Status alone reads no tree: only a sync that just finished does.
        t.update(|v, window, cx| v.woke(vec![DocsWake::Status("synced".into())], window, cx));
        t.update(|v, window, cx| v.woke(vec![DocsWake::Status("syncing".into())], window, cx));
        let asked = t.asked();
        assert!(!asked.iter().any(|r| matches!(r, DocsRequest::Tree { .. })), "{asked:?}");

        // Another machine added, renamed, deleted and edited; its pull's
        // `Changed` never arrives.
        {
            let mut hub = t.hub.lock().unwrap();
            hub.entries.insert("Research/notes.md".into(), (false, "Notes".into(), "# Notes\n".into()));
            let moved = hub.entries.remove("Plans/awareness-v2.md").unwrap();
            hub.entries.insert("Plans/awareness-v3.md".into(), (false, "Awareness v3".into(), moved.2));
            hub.entries.remove("README.md");
            hub.entries.get_mut("Plans/opencode-integration.md").unwrap().2 = "# OpenCode integration\n\nPulled.\n".into();
        }
        t.update(|v, window, cx| v.woke(vec![DocsWake::Status("synced".into())], window, cx));
        let titles = t.titles();
        assert_eq!(
            titles,
            ["Plans", "Archive", "Old plan", "Awareness v3", "OpenCode integration", "Research", "Notes"],
            "added, renamed and deleted, the open folders still open"
        );
        assert_eq!(t.selected().as_deref(), Some("Plans/opencode-integration.md"), "the selection stays");
        let editor = t.read(|v| v.doc_editor()).unwrap();
        assert_eq!(editor.read_with(&t.cx, |e, _| e.text().to_string()), "# OpenCode integration\n\nPulled.\n");
        // Once per sync: the next status reads no tree.
        t.asked();
        t.update(|v, window, cx| v.woke(vec![DocsWake::Status("synced".into())], window, cx));
        assert!(!t.asked().iter().any(|r| matches!(r, DocsRequest::Tree { .. })));

        // The stream drops and comes back: everything is read again. The
        // open document went away meanwhile: it closes, and nothing breaks.
        {
            let mut hub = t.hub.lock().unwrap();
            hub.entries.remove("Plans/opencode-integration.md");
            hub.entries.insert("Plans/late.md".into(), (false, "Late".into(), "# Late\n".into()));
        }
        t.update(|v, window, cx| v.woke(vec![DocsWake::Reconnected], window, cx));
        let asked = t.asked();
        assert!(asked.contains(&DocsRequest::Status), "{asked:?}");
        assert!(t.titles().contains(&"Late".to_string()));
        assert!(!t.titles().contains(&"OpenCode integration".to_string()));
        assert_eq!(t.read(|v| v.open_path().map(str::to_string)), None);
        assert!(t.read(|v| v.tree.is_expanded("Plans/Archive")));
        assert!(t.drawn("docs-row-Plans/late.md"));
    }

    #[gpui::test]
    fn a_folders_emoji_stands_in_for_its_drawing(cx: &mut TestAppContext) {
        let mut t = T::open(cx, FakeHub::sample());
        let icon = t.read(|v| v.tree.node("Research").and_then(|n| n.icon.clone()));
        assert_eq!(icon.as_deref(), Some("🔬"));
        assert!(t.drawn("docs-row-Research"));
    }

    #[gpui::test]
    fn a_project_without_docs_shows_the_first_run_and_asks_for_nothing(cx: &mut TestAppContext) {
        let mut hub = FakeHub::sample();
        hub.status = Some(DocsStatus::not_set_up());
        let mut t = T::open(cx, hub);
        assert!(t.drawn("docs-setup") && t.drawn("docs-setup-intro"));
        assert!(!t.drawn("docs-setup-branch"), "the question comes after Get started");
        assert!(t.drawn("docs-tree-empty"));
        assert!(!t.drawn("docs-new-document"), "nothing to add to yet");
        t.click("docs-setup-get-started");
        t.draw();
        assert!(t.drawn("docs-setup-choose"));
        assert!(t.drawn("docs-setup-branch") && t.drawn("docs-setup-folder"));
        t.click("docs-setup-folder");
        t.cx.run_until_parked();
        t.draw();
        // Opening the pane, reading it and choosing ask the hub for its
        // status only: nothing is set up before Set up docs.
        let asked = t.asked();
        assert!(!asked.contains(&DocsRequest::Init), "{asked:?}");
        assert!(asked.iter().all(|r| matches!(r, DocsRequest::Status)), "{asked:?}");
    }

    /// The hub on its first step, `ms` into it.
    fn checking(ms: u64) -> DocsStatus {
        use shelbi_app::docs::{DocsSetup, DocsSetupLine};
        use shelbi_app::settings::machine_check::StageState;
        let line = |text: &str, state| DocsSetupLine { text: text.into(), state, detail: None, limit_secs: 120 };
        DocsStatus::in_setup().with_setup(Some(DocsSetup {
            steps: vec![
                line("Checking GitHub for docs/planning…", StageState::Running),
                line("Create the docs branch", StageState::Waiting),
            ],
            running_ms: ms,
        }))
    }

    /// Opened (or come back to) while the hub sets the docs up: the page shows
    /// its steps, asks for the next, and shows the docs once they're there.
    #[gpui::test]
    fn a_setup_already_running_shows_until_the_docs_are_there(cx: &mut TestAppContext) {
        let mut hub = FakeHub::sample();
        let ready = hub.status.clone();
        hub.status = Some(checking(12_000));
        let mut t = T::open(cx, hub);
        t.draw();
        assert!(t.drawn("docs-setup-progress") && t.drawn("docs-setup-step-1"));
        assert!(t.drawn("docs-setup-slow"), "12 seconds is slow");
        assert!(!t.drawn("docs-main-loading") && !t.drawn("docs-setup-intro"));
        assert!(!t.drawn("docs-setup-retry") && !t.drawn("docs-setup-back"));

        // The clock asks the hub where it is: the next step isn't slow yet.
        t.asked();
        t.hub.lock().unwrap().status = Some(checking(0));
        t.now.set(t.now.get() + shelbi_app::docs_setup::POLL * 2);
        t.update(|v, window, cx| v.tick(window, cx));
        t.draw();
        assert!(t.asked().contains(&DocsRequest::Status));
        assert!(!t.drawn("docs-setup-slow"));

        // It failed: the step and the reason, over Back and Try Again.
        t.hub.lock().unwrap().status = Some(DocsStatus::setup_failed("no network"));
        t.update(|v, window, cx| v.woke(vec![DocsWake::Status("error no network".into())], window, cx));
        t.draw();
        assert!(t.drawn("docs-setup-reason") && t.drawn("docs-setup-retry"));
        t.click("docs-setup-back");
        t.draw();
        assert!(t.drawn("docs-setup-choose") && !t.drawn("docs-setup-progress"));

        t.hub.lock().unwrap().status = ready;
        t.update(|v, window, cx| v.woke(vec![DocsWake::Status("synced".into())], window, cx));
        assert!(!t.drawn("docs-setup"));
        assert!(!t.titles().is_empty(), "the tree is read");
    }

    #[test]
    fn tree_keys_read_as_vs_codes() {
        let mac = cfg!(target_os = "macos");
        let _ = mac;
        assert_eq!(TreeKey::of("down", false, false, false), Some(TreeKey::Down));
        assert_eq!(TreeKey::of("f2", false, false, false), Some(TreeKey::Rename));
        assert_eq!(TreeKey::of("backspace", true, false, false), Some(TreeKey::Delete));
        assert_eq!(TreeKey::of("backspace", false, false, false), None, "a plain ⌫ is the filter's");
        assert_eq!(TreeKey::of("n", true, true, false), Some(TreeKey::NewFolder));
        assert_eq!(TreeKey::of("n", true, false, false), None, "⌘N is New Window");
        assert_eq!(TreeKey::of("n", false, false, false), None);
        assert_eq!(TreeKey::of("down", false, false, true), None);
    }
}
