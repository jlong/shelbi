//! The Documentation's open document (`docs-desktop-document`): the main area's header,
//! the in-place editor, and its saves through the hub.
//!
//! ```text
//! ┌──────────────────────────────────────────────────────────────────────┐
//! │ Plans › OpenCode integration      Updated by an agent · 2m ago   ⋯  │
//! │ ⚠ Changed elsewhere while you were editing.     Keep mine   Reload  │
//! │ ──────────────────────────────────────────────────────────────────── │
//! │  # OpenCode integration                                              │
//! │  ## Context                                                          │
//! │  OpenCode is a terminal coding agent …▏                              │
//! └──────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! The document is the task pane's editor ([`DocEditor`], over
//! `shelbi_app::markdown_edit`): no edit mode, the caret goes where you
//! click. Typing saves through the hub's docs service (a whole-document
//! [`DocsRequest::Write`]) once it pauses for
//! [`shelbi_app::docs_document::SAVE_AFTER`], at once on ⌘S
//! or when the editor loses the keys; the hub commits it on its own clock.
//! A new title names the file: at once on ⌘S or when the editor loses the
//! keys, and while typing once the title has rested a moment (the hub's
//! clock). The editor stays where it is and saves to the new path.
//! [`DocSync`] keeps the hub's side: when the hub announces a change to the
//! open document it is read again, our own save's echo changes nothing, a
//! clean document takes the change in place, and a dirty one shows the
//! changed-elsewhere bar (Reload / Keep mine), saving nothing until it's
//! answered.
//!
//! The header: the breadcrumb (folders › the document's title), "Updated
//! by you / an agent / <git author> · 2m ago" (the document's last commit,
//! whose `Shelbi-By` trailer says who, or a change seen since), and ⋯ with
//! Open in Editor (this machine's file, in the user's editor), Copy Path
//! (the docs path `shelbi docs` takes) and Show History (its commits; not for
//! docs outside git, which have none). Beside it, the button of the table of
//! contents ([`super::contents`]).

use std::time::Instant;

use gpui::{
    div, prelude::*, px, AnyElement, App, ClickEvent, ClipboardItem, Context, Entity, MouseButton, MouseDownEvent,
    ScrollHandle, Subscription, Window,
};
use shelbi_app::docs::{Author, DocsCommit, DocsReply, DocsRequest, SaveKind};
use shelbi_app::docs_sub::DocsMove;
use shelbi_app::docs_document::{DocSync, ImageBase, Read, Updated, Who};
use shelbi_app::docs_tree_edit as edit;

use super::DocsView;
use crate::views::doc_editor::layout::Field as DocField;
use crate::views::doc_editor::{DocEditor, DocEvent};
use crate::views::{external_edit, tab_bar};
use crate::assets::{heroicon, icons};
use crate::elements::placed::placed;
use crate::elements::terminal::settings::TerminalSettings;
use crate::panes::header::{self, MenuEntry, PaneHeader};
use crate::theme::style::{self, ButtonKind, ButtonSize, Headings, Type, Typography};
use crate::theme::Theme;
use crate::window_state::DocsKeys;

/// The document's body size: the terminal font size
/// ([`TerminalSettings::font_size`]), so the Documentation reads at the size of the
/// panes beside it. Code and the room between blocks scale from it
/// ([`DocEditor::set_body_size`]); headings keep the document scale's sizes
/// ([`Headings::Document`]), and the header and bars the UI's.
pub fn body_size(cx: &App) -> f32 {
    TerminalSettings::current(cx).font_size
}

/// The document's body text's line height over its size (Type::Base's
/// 14 on 18 reads cramped at length).
pub const BODY_LINE_HEIGHT: f32 = 1.4;

/// How many commits Show History lists.
pub const HISTORY_LIMIT: usize = 30;
/// The history list's width.
const HISTORY_W: f32 = 360.0;
/// The document column's widest at the UI's base size ([`Type::Base`]).
const MAX_W: f32 = 760.0;
/// The room either side of the column when the main area is narrower than
/// it.
const SIDE_PAD: f32 = 32.0;

/// The document column's widest with the body at `size` points:
/// [`MAX_W`] scaled as the text is, so a line holds about as many
/// characters at any font size.
pub fn column_width(size: f32) -> f32 {
    MAX_W * (size / Type::Base.size()).max(0.1)
}

/// The open document's editor and the hub's side of it.
pub(super) struct DocPane {
    pub(super) path: String,
    pub(super) editor: Entity<DocEditor>,
    pub(super) sync: DocSync,
    /// Its title was typed over, and its file may not have the new name yet.
    pub(super) title_typed: bool,
    /// Open it in the user's editor once the save on its way has landed.
    open_when_saved: bool,
    scroll: ScrollHandle,
    _sub: Subscription,
}

/// Show History's list: the document's commits, newest first, once read.
pub type History = Option<Result<Vec<DocsCommit>, String>>;

/// The document's own rows of its header's ⋮ menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocAction {
    OpenInEditor,
    CopyPath,
    ShowHistory,
    /// The document as it shows, unsaved edits too, in the print dialog.
    Print,
}

impl DocAction {
    pub const ALL: [DocAction; 4] =
        [DocAction::OpenInEditor, DocAction::CopyPath, DocAction::ShowHistory, DocAction::Print];

    pub fn label(self) -> &'static str {
        match self {
            DocAction::OpenInEditor => "Open in Editor",
            DocAction::CopyPath => "Copy Path",
            DocAction::ShowHistory => "Show History",
            DocAction::Print => "Print\u{2026}",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            DocAction::OpenInEditor => "open-in-editor",
            DocAction::CopyPath => "copy-path",
            DocAction::ShowHistory => "show-history",
            DocAction::Print => "print",
        }
    }
}

impl DocsView {
    // --- the document's state ----------------------------------------------

    /// Nothing open any more (it was deleted, or went away elsewhere).
    pub(super) fn close_doc(&mut self) {
        self.open = None;
        self.doc = None;
        self.pane = None;
        self.updated = None;
        self.history = None;
        self.save_timer = None;
    }

    /// Open `path` from outside the tree (the palette's docs result, a
    /// `docs:` link): selected and shown now when the tree is in, else once
    /// it is read.
    pub fn open_at(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tree.is_loaded() {
            if self.open.as_deref() != Some(path) {
                self.flush_save(window, cx);
                self.close_doc();
                self.open = Some(path.to_string());
            }
            return;
        }
        if self.tree.node(path).is_none() {
            // An old path (an issue's link): the hub knows where it went.
            let path = path.to_string();
            let req = DocsRequest::Read {
                path: path.clone(),
                section: None,
            };
            self.request(req, window, cx, move |this, reply, window, cx| {
                let now = match reply {
                    DocsReply::Doc { path, .. } => Some(path),
                    DocsReply::Failed(f) => f.moved_to,
                    _ => None,
                };
                let Some(now) = now else {
                    this.notice = Some(format!("There's no {path} in these docs."));
                    return;
                };
                if this.tree.node(&now).is_some() {
                    this.reveal(&now, window, cx);
                } else {
                    this.select_after_reload(now.clone());
                    this.open_doc(&now, window, cx);
                    this.read_tree(window, cx);
                }
            });
            return;
        }
        self.reveal(path, window, cx);
    }

    /// A read of the open document landed: the editor's first text, or the
    /// hub's text after a change it announced.
    pub(super) fn take_doc(&mut self, path: String, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.doc = Some(Ok(()));
        if let Some(pane) = self.pane.as_mut().filter(|p| p.path == path) {
            let ours = pane.editor.read(cx).text().to_string();
            match pane.sync.read(text, &ours) {
                Read::Same | Read::Elsewhere => {}
                Read::Reload(theirs) => pane.editor.update(cx, |e, cx| e.set_from_outside(&theirs, cx)),
            }
            cx.notify();
            return;
        }
        let scroll = ScrollHandle::new();
        let editor = cx.new(|cx| {
            DocEditor::new(&text, DocField::Body, "Write something…", "Document", Some(scroll.clone()), window, cx)
        });
        let size = body_size(cx);
        let images = self.image_base(&path);
        editor.update(cx, |e, cx| {
            e.set_body_size(size, cx);
            e.set_body_line_height(BODY_LINE_HEIGHT, cx);
            e.set_headings(Headings::Document, cx);
            e.set_image_base(Some(images), cx);
        });
        let sub = cx.subscribe_in(&editor, window, |this, _, ev: &DocEvent, window, cx| this.doc_event(ev, window, cx));
        self.pane = Some(DocPane {
            sync: DocSync::new(path.clone(), text),
            title_typed: false,
            open_when_saved: false,
            path,
            editor,
            scroll,
            _sub: sub,
        });
        self.read_updated(window, cx);
        cx.notify();
    }

    /// The open document's name, for Print's title (its first H1, else its
    /// file's name without `.md`): `None` with no document open. Cheap
    /// enough for every frame.
    pub fn print_name(&self, cx: &gpui::App) -> Option<String> {
        let pane = self.pane.as_ref()?;
        let name = std::path::Path::new(&pane.path).file_stem()?.to_string_lossy().into_owned();
        // Its title when it opens with one: only the head is read, so a long
        // document with no H1 costs nothing.
        let text = pane.editor.read(cx).text();
        let mut end = text.len().min(4096);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        Some(title_of(&text[..end]).map_or(name, str::to_string))
    }

    /// The open document as a page to print: its text as the editor holds
    /// it (unsaved edits too), and where its images are read from.
    pub fn print_doc(&self, cx: &gpui::App) -> Option<(shelbi_app::print::PrintDoc, ImageBase)> {
        let pane = self.pane.as_ref()?;
        let text = pane.editor.read(cx).text().to_string();
        let stem = std::path::Path::new(&pane.path).file_stem()?.to_string_lossy().into_owned();
        let title = title_of(&text).map_or(stem, str::to_string);
        Some((shelbi_app::print::PrintDoc::markdown(title, text), self.image_base(&pane.path)))
    }

    /// Where document `path`'s images are read from: its folder in the docs
    /// space when the space is on this machine, or its project's machine.
    pub(super) fn image_base(&self, path: &str) -> ImageBase {
        ImageBase {
            root: self.local_path(""),
            doc: path.to_string(),
            far: self.far.as_ref().map(|far| far.project().clone()),
        }
    }

    /// Hand the open document's editor where its images are (again: the
    /// docs' status landed).
    pub(super) fn apply_image_base(&mut self, cx: &mut Context<Self>) {
        let Some(pane) = &self.pane else {
            return;
        };
        let base = self.image_base(&pane.path);
        pane.editor.update(cx, |e, cx| e.set_image_base(Some(base), cx));
    }

    /// Set the open document's text at [`body_size`] again (the terminal
    /// font size changed).
    pub(super) fn apply_body_size(&mut self, cx: &mut Context<Self>) {
        if let Some(pane) = &self.pane {
            let size = body_size(cx);
            pane.editor.update(cx, |e, cx| e.set_body_size(size, cx));
        }
    }

    /// What the editor said.
    fn doc_event(&mut self, ev: &DocEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            DocEvent::Changed => {
                if let Some(pane) = self.pane.as_mut() {
                    let text = pane.editor.read(cx).text().to_string();
                    pane.sync.edited(&text, Instant::now());
                    pane.title_typed |= title_of(&text) != title_of(pane.sync.base());
                }
                self.schedule_save(window, cx);
            }
            // ⌘S, and the keys leaving the document, save what's typed now.
            DocEvent::Save | DocEvent::Blurred => self.flush_save(window, cx),
            // Esc hands the keys back to the tree, saving what's typed.
            DocEvent::Escape => {
                self.flush_save(window, cx);
                self.focus.focus(window, cx);
            }
            DocEvent::Focused => self.took_keys(DocsKeys::Document),
            DocEvent::Submit | DocEvent::Tab { .. } => {}
        }
        cx.notify();
    }

    /// Wake when the waiting save is due. Each edit replaces the timer, so
    /// the one that fires is the last edit's: the pause ran out.
    fn schedule_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(due) = self.pane.as_ref().and_then(|p| p.sync.due_at()) else {
            self.save_timer = None;
            return;
        };
        let wait = due.saturating_duration_since(Instant::now());
        self.save_timer = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update_in(cx, |this, window, cx| this.save(SaveKind::Typing, window, cx)).ok();
        }));
    }

    /// Save whatever is typed now (unless a save is on its way, or the
    /// changed-elsewhere bar waits). The edit is finished: a new title names
    /// the file at once.
    pub fn flush_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save(SaveKind::Edited, window, cx);
    }

    /// Save what's typed. In the middle of typing ([`SaveKind::Typing`]) the
    /// hub waits for a new title to settle before it renames the file.
    fn save(&mut self, save: SaveKind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.pane.as_mut() else {
            return;
        };
        let text = pane.editor.read(cx).text().to_string();
        let mut content = pane.sync.take_save(&text, Instant::now(), true);
        if save == SaveKind::Edited && std::mem::take(&mut pane.title_typed) && content.is_none() {
            content = pane.sync.finish(&text);
        }
        let Some(content) = content else {
            return;
        };
        self.save_timer = None;
        let editor = pane.editor.entity_id();
        let path = pane.path.clone();
        let retitled = title_of(&content) != self.tree.node(&path).map(|n| n.title.as_str());
        let req = DocsRequest::Write {
            path: path.clone(),
            content,
            section: None,
            by: Author::Person,
            save,
        };
        self.request(req, window, cx, move |this, reply, window, cx| {
            if let DocsReply::Saved { path: now, .. } = &reply {
                // Named after its title, or renamed elsewhere meanwhile.
                this.follow_moves(&[DocsMove { from: path, to: now.clone() }], window, cx);
                this.read_tree(window, cx);
            }
            // The same editor, wherever its document is by now.
            let Some(pane) = this.pane.as_mut().filter(|p| p.editor.entity_id() == editor) else {
                return;
            };
            let ok = matches!(reply, DocsReply::Done | DocsReply::Saved { .. });
            pane.sync.saved(match reply {
                DocsReply::Done | DocsReply::Saved { .. } => Ok(()),
                DocsReply::Failed(f) => Err(f.message),
                other => Err(format!("the hub answered {other:?}")),
            });
            if ok {
                this.updated = Some(Updated {
                    who: Who::You,
                    at: chrono::Utc::now(),
                });
                // A new title is the tree's label.
                if retitled {
                    this.read_tree(window, cx);
                }
            }
            if this.pane.as_mut().is_some_and(|p| std::mem::take(&mut p.open_when_saved)) {
                this.open_externally();
            }
            // Typing went on while it was on its way.
            this.schedule_save(window, cx);
        });
    }

    /// Open the document's file in the user's editor.
    fn open_externally(&mut self) {
        let Some(path) = self.open.clone() else {
            return;
        };
        if let Some(abs) = self.local_path(&path) {
            if let Err(e) = external_edit::open_file(&abs) {
                self.notice = Some(format!("Couldn't open {path}: {e}"));
            }
        }
    }

    /// The bar's Reload: the hub's text, ours dropped.
    pub fn reload_theirs(&mut self, cx: &mut Context<Self>) {
        if let Some(pane) = self.pane.as_mut() {
            if let Some(theirs) = pane.sync.take_theirs() {
                pane.editor.update(cx, |e, cx| e.set_from_outside(&theirs, cx));
            }
        }
        self.save_timer = None;
        cx.notify();
    }

    /// The bar's Keep mine: ours saves over theirs.
    pub fn keep_mine(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.pane.as_mut() else {
            return;
        };
        if pane.sync.keep_mine(Instant::now()) {
            self.flush_save(window, cx);
        }
        cx.notify();
    }

    /// Whether the docs live in git, which their history and sync come from
    /// (until the hub's status says they don't).
    pub(super) fn in_git(&self) -> bool {
        !matches!(&self.status, Some(Ok(s)) if !s.in_git())
    }

    /// Who last changed the open document: its last commit, unless a
    /// change seen since is newer.
    pub(super) fn read_updated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.open.clone().filter(|_| self.in_git()) else {
            return;
        };
        let req = DocsRequest::Log {
            path: Some(path.clone()),
            limit: 1,
        };
        self.request(req, window, cx, move |this, reply, _, _| {
            if this.open.as_deref() != Some(path.as_str()) {
                return;
            }
            if let DocsReply::Log(commits) = reply {
                let committed = commits.first().and_then(Updated::of_commit);
                this.updated = match (this.updated.take(), committed) {
                    (Some(seen), Some(c)) => Some(if seen.at > c.at { seen } else { c }),
                    (seen, c) => seen.or(c),
                };
            }
        });
    }

    // --- the document menu ---------------------------------------------------

    pub fn close_history(&mut self, cx: &mut Context<Self>) {
        self.history = None;
        cx.notify();
    }

    #[cfg(test)]
    pub fn history(&self) -> Option<&History> {
        self.history.as_ref()
    }

    /// Why `action` can't run, or `None` when it can.
    pub fn doc_action_refusal(&self, action: DocAction) -> Option<&'static str> {
        match action {
            DocAction::OpenInEditor if !self.local => Some("The docs are on another machine"),
            _ => None,
        }
    }

    pub fn doc_action(&mut self, action: DocAction, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.open.clone() else {
            return;
        };
        match action {
            DocAction::OpenInEditor => {
                // What's typed goes to the file first, which a new title
                // renames; the editor's saves come back through the hub's
                // watcher.
                self.flush_save(window, cx);
                match self.pane.as_mut().filter(|p| p.sync.is_saving()) {
                    Some(pane) => pane.open_when_saved = true,
                    None => self.open_externally(),
                }
            }
            DocAction::CopyPath => {
                cx.write_to_clipboard(ClipboardItem::new_string(path));
            }
            // The window prints it (`print-documents`): the same path as
            // File ▸ Print… with this document focused.
            DocAction::Print => cx.emit(crate::views::docs::DocsEvent::Print),
            DocAction::ShowHistory => {
                self.history = Some(None);
                let req = DocsRequest::Log {
                    path: Some(path.clone()),
                    limit: HISTORY_LIMIT,
                };
                self.request(req, window, cx, move |this, reply, _, _| {
                    if this.open.as_deref() != Some(path.as_str()) || this.history.is_none() {
                        return;
                    }
                    this.history = Some(Some(match reply {
                        DocsReply::Log(commits) => Ok(commits),
                        DocsReply::Failed(f) => Err(f.message),
                        other => Err(format!("the hub answered {other:?}")),
                    }));
                });
            }
        }
        cx.notify();
    }

    /// Type `text` at the end of the open document, as the visual check's
    /// changed-elsewhere scene needs (no keys reach an offscreen window's
    /// editor).
    #[cfg(feature = "visual-check")]
    pub fn edit_for_visual(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.pane.as_ref() else {
            return;
        };
        let editor = pane.editor.clone();
        editor.update(cx, |e, cx| {
            let mut next = e.text().trim_end().to_string();
            next.push_str(text);
            next.push('\n');
            e.set_from_outside(&next, cx);
            e.focus_at(true, window, cx);
        });
        let next = editor.read(cx).text().to_string();
        if let Some(pane) = self.pane.as_mut() {
            pane.sync.edited(&next, Instant::now());
        }
        cx.notify();
    }

    // --- test reads ----------------------------------------------------------

    #[cfg(any(test, feature = "visual-check"))]
    pub fn doc_editor(&self) -> Option<Entity<DocEditor>> {
        self.pane.as_ref().map(|p| p.editor.clone())
    }

    #[cfg(test)]
    pub fn changed_elsewhere(&self) -> bool {
        self.pane.as_ref().is_some_and(|p| p.sync.changed_elsewhere())
    }

    /// The header's "Updated by …" line at `now`.
    pub fn updated_line(&self, now: chrono::DateTime<chrono::Utc>) -> Option<String> {
        self.updated.as_ref().map(|u| u.line(now))
    }

    // --- rendering -------------------------------------------------------------

    /// The open document: its header, the changed-elsewhere bar, the
    /// editor.
    pub(super) fn render_doc(&self, path: String, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let contents = self.render_contents(&path, theme, cx);
        let body = match (&self.doc, &self.pane) {
            (Some(Ok(())), Some(pane)) if pane.path == path => {
                // The room under the text: a click there puts the caret at
                // the end, as in any editor.
                let editor = pane.editor.clone();
                let rest = div()
                    .id("docs-doc-rest")
                    .flex_1()
                    .min_h(px(160.0))
                    .cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_, _: &MouseDownEvent, window, cx| {
                            editor.update(cx, |e, cx| e.focus_at(true, window, cx));
                        }),
                    );
                div()
                    .id("docs-doc-body")
                    .debug_selector(|| "docs-doc-body".into())
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&pane.scroll)
                    // The column sits in the middle; the scroll container
                    // keeps the main area's width, so the scrollbar stays
                    // at its right edge.
                    .items_center()
                    .px(px(SIDE_PAD))
                    .pt(px(24.0))
                    .child(
                        div()
                            .debug_selector(|| "docs-doc-column".into())
                            .flex()
                            .flex_col()
                            .flex_1()
                            .w_full()
                            .max_w(px(column_width(body_size(cx))))
                            .child(div().w_full().min_w_0().child(pane.editor.clone()))
                            .child(rest),
                    )
                    .into_any_element()
            }
            (Some(Err(e)), _) => super::note("docs-doc-error", "Couldn't read this document", Some(e.clone()), theme)
                .into_any_element(),
            _ => super::note("docs-doc-loading", "Loading…", None, theme).into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(self.render_doc_header(&path, theme, cx))
            .children(self.render_held_bar(&path, theme, cx))
            .children(self.render_elsewhere(theme, cx))
            // The table of contents beside it, under the header and the bars.
            .child(div().flex().flex_row().flex_1().min_h_0().child(body).children(contents))
            .children(self.render_history(cx))
            .into_any_element()
    }

    /// The breadcrumb, who last changed it, the table of contents' button,
    /// and ⋯.
    fn render_doc_header(&self, path: &str, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let crumbs = edit::breadcrumb(self.tree.nodes(), path);
        let name = crumbs.last().cloned().unwrap_or_default();
        let crumbs = breadcrumb(crumbs, theme);
        let error = self.pane.as_ref().and_then(|p| p.sync.error()).map(str::to_string);
        let saving = self.pane.as_ref().is_some_and(|p| p.sync.is_saving());
        let line = match (error, self.updated_line(chrono::Utc::now())) {
            (Some(e), _) => Some((format!("Couldn't save: {e}"), theme.error)),
            (None, _) if saving => Some(("Saving…".to_string(), theme.muted)),
            (None, Some(u)) => Some((u, theme.muted)),
            (None, None) => None,
        };
        let mut head = PaneHeader::drawn(icons::BOOK_OPEN, name, crumbs).items(self.doc_items(cx)).anchor(&self.history_anchor);
        if let Some((text, color)) = line {
            head = head.right_note(
                header::note("docs-doc-updated", text, theme).max_w(px(320.0)).type_style(Type::Small).text_color(color),
            );
        }
        if let Some(toggle) = self.render_contents_toggle(path, theme, cx) {
            head = head.right(toggle);
        }
        head.render(theme, cx)
    }

    /// The document's own rows of its ⋮ menu.
    pub(super) fn doc_items(&self, cx: &Context<Self>) -> Vec<MenuEntry> {
        DocAction::ALL
            .into_iter()
            .filter(|&action| action != DocAction::ShowHistory || self.in_git())
            .map(|action| {
                MenuEntry::on_view(
                    format!("docs-doc-menu-{}", action.slug()),
                    action.label(),
                    cx,
                    move |this: &mut Self, window, cx| this.doc_action(action, window, cx),
                )
                .refused(self.doc_action_refusal(action))
            })
            .collect()
    }

    /// "Changed elsewhere": the hub's text changed under unsaved edits.
    fn render_elsewhere(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pane = self.pane.as_ref()?;
        if !pane.sync.changed_elsewhere() {
            return None;
        }
        Some(
            div()
                .debug_selector(|| "docs-changed-elsewhere".into())
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(8.0))
                .px(px(24.0))
                .py(px(8.0))
                .border_b_1()
                .border_color(theme.divider)
                .bg(theme.nested(theme.background_hover))
                .type_style(Type::Small)
                .child(heroicon(icons::EXCLAMATION_TRIANGLE).text_color(theme.icon_yellow))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.foreground)
                        .child("Changed elsewhere while you were editing."),
                )
                .child(
                    style::button("docs-keep-mine", "Keep mine", ButtonKind::Secondary, ButtonSize::XSmall, false, theme)
                        .tooltip(style::tooltip("Save your version over it"))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.keep_mine(window, cx))),
                )
                .child(
                    style::button("docs-reload", "Reload", ButtonKind::Primary, ButtonSize::XSmall, false, theme)
                        .tooltip(style::tooltip("Show the new version, dropping your edits"))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reload_theirs(cx))),
                )
                .into_any_element(),
        )
    }

    /// Show History's list, under the ⋮ it was chosen from.
    fn render_history(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let commits = self.history.as_ref()?;
        let theme = Theme::of(cx).opaque();
        let now = chrono::Utc::now();
        let rows: Vec<AnyElement> = match commits {
            None => vec![history_note("Reading the history…", &theme)],
            Some(Err(e)) => vec![history_note(&format!("Couldn't read the history: {e}"), &theme)],
            Some(Ok(c)) if c.is_empty() => vec![history_note("Not committed yet.", &theme)],
            Some(Ok(c)) => c
                .iter()
                .map(|commit| {
                    let who = Updated::of_commit(commit)
                        .map(|u| u.line(now).trim_start_matches("Updated by ").to_string())
                        .unwrap_or_else(|| commit.author.clone());
                    let short: String = commit.sha.chars().take(7).collect();
                    div()
                        .debug_selector(|| "docs-history-row".into())
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .child(
                            div()
                                .type_style(Type::Small)
                                .text_color(theme.foreground)
                                .truncate()
                                .child(commit.subject.clone()),
                        )
                        .child(
                            div()
                                .type_style(Type::XSmall)
                                .text_color(theme.muted)
                                .truncate()
                                .child(format!("{who} · {short}")),
                        )
                        .into_any_element()
                })
                .collect(),
        };
        let panel = style::menu_panel("docs-history", HISTORY_W, &theme).child(
            div()
                .id("docs-history-scroll")
                .debug_selector(|| "docs-history".into())
                .flex()
                .flex_col()
                .max_h(px(420.0))
                .overflow_y_scroll()
                .child(
                    div()
                        .px(px(10.0))
                        .py(px(4.0))
                        .type_style(Type::XSmall)
                        .text_color(theme.muted)
                        .child("History"),
                )
                .children(rows),
        );
        let menu = placed(&self.history_anchor, panel)
            .gap(tab_bar::CONTEXT_GAP)
            .align_right()
            .on_dismiss(cx.listener(|this, _: &MouseDownEvent, _, cx| this.close_history(cx)));
        Some(gpui::deferred(menu).with_priority(1).into_any_element())
    }
}

/// A document's place in its header: its folders, muted, then its title in
/// the header's own type. A narrow pane shortens the folders before it.
pub(super) fn breadcrumb(crumbs: Vec<String>, theme: &Theme) -> gpui::Div {
    let last = crumbs.len().saturating_sub(1);
    header::gives_way_first(div())
        .debug_selector(|| "docs-breadcrumb".into())
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .type_style(Type::Base)
        .children(crumbs.into_iter().enumerate().flat_map(|(i, c)| {
            let sep = (i > 0).then(|| div().flex_none().text_color(theme.muted).child("›").into_any_element());
            let label = div().min_w_0().truncate().child(c);
            let label = if i == last {
                label.flex_shrink(1.0).type_style(Type::BaseSemibold).text_color(theme.text_loud)
            } else {
                label.flex_shrink(8.0).text_color(theme.muted)
            };
            sep.into_iter().chain([label.into_any_element()])
        }))
}

/// A muted line in the history list.
fn history_note(text: &str, theme: &Theme) -> AnyElement {
    div()
        .px(px(10.0))
        .py(px(6.0))
        .type_style(Type::Small)
        .text_color(theme.muted)
        .child(text.to_string())
        .into_any_element()
}

/// A document's title: its first H1, as the tree labels it.
fn title_of(text: &str) -> Option<&str> {
    let body = without_frontmatter(text);
    body.lines()
        .map(str::trim_end)
        .find_map(|l| l.strip_prefix("# "))
        .map(str::trim)
}

/// `text` past a leading frontmatter block.
fn without_frontmatter(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("---\n") else {
        return text;
    };
    match rest.find("\n---\n") {
        Some(end) => &rest[end + 5..],
        None => text,
    }
}
