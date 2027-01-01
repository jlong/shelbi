//! The task pane's in-place editors: the title and the Markdown body, typed
//! into where they're read (`dt-task-wysiwyg-editor`).
//!
//! There is no edit mode. A [`DocEditor`] draws its text formatted (the
//! body's headings, lists, checklists, code and links as the frames set
//! them) whether or not it has the keys, so clicking into it puts a caret in
//! the text you were reading and nothing moves. The editing itself is
//! `shelbi_app::markdown_edit::Editor`'s, over the Markdown source: typing,
//! Enter and Backspace keep the Markdown well formed, the formatting
//! commands (⌘B, ⌘I, ⌘E, ⌥⌘X / ⇧⌘X, ⌘K, ⌥⌘0–6, ⇧⌘B, ⌥⌘C, ⌥⌘7/8, ⇧⌘7/8/9,
//! and a small toolbar over a selection, its Heading control a menu of the
//! six levels and Text) rewrite only the syntax they touch, and a click on a
//! checkbox checks it. ContextStore's typed triggers (`## `, `> `, `[ ] `,
//! `|3x4| `, ...) and chords work as they do there
//! (`docs-contextstore-shortcuts`, `markdown_edit::rules`): Tab / ⌘] and
//! ⇧Tab / ⌘[ nest list items or step through a table's cells, Return leaves
//! a table, and ⌘F opens a find field over the text.
//! Headings are set in the editor's heading scale ([`Headings`]): the task
//! pane's compact one, or a document's (the Docs view's). The view emits [`DocEvent`]s; the board hands each change to
//! the issue's draft, which saves itself.
//!
//! With the keys, the editor keeps them: every key it handles stops there
//! (so `s`, `a`, `e`, `h`/`j`/`k`/`l` and the arrows never reach the
//! board), typed text arrives through the platform's input method
//! (compositions included), and Esc hands the keys back to the pane.
//!
//! A fenced code block reads as rendered code: its lines highlighted in the
//! language its fence names, the fence lines left out unless the editor has
//! the keys and the selection is in the block
//! (`shelbi_app::markdown_edit::code`). Moving the caret in (an arrow, a
//! click on a code line) shows them to be edited; moving out hides them.
//!
//! A GFM table reads as a grid the same way: its cells' Markdown formatted,
//! its columns aligned and sized to their content, long cells wrapping in
//! their column and a table too wide for the editor scrolling sideways in its
//! own box (`shelbi_app::markdown_edit::table`). It's edited there: a click
//! on a cell (or a caret moved in) puts the caret in the cell's text, Tab and
//! the arrows go from cell to cell, and a bar under the table adds and
//! removes rows and columns round the cell ([`table_bar`]). Its Markdown
//! button shows the table's source lines to be edited instead, until the
//! caret leaves them.
//!
//! A document's images (`![alt](src)`, the Docs view's, once it hands the
//! editor where to read them from: [`DocEditor::set_image_base`]) draw in
//! place at their own size, never wider than the column, and an image that
//! can't be drawn as its alt text in a small box
//! (`shelbi_app::markdown_edit::images`, `layout::Figure`). A row holding
//! images shows its source while the caret is in it or the selection runs
//! over it, so a click on an image puts the caret at its source to edit.

mod element;
mod keep;
pub mod layout;
#[cfg(any(test, feature = "visual-check"))]
pub mod sample;
mod table_bar;
pub mod work;

#[cfg(test)]
mod long_tests;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    anchored, deferred, div, point, prelude::*, px, AnyElement, App, Bounds, ClickEvent, ClipboardItem, Context,
    Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton, MouseDownEvent,
    Pixels, Point, Role, ScrollHandle, SharedString, Subscription, Task, UTF16Selection, Window,
};
use gpui_kit::component::input::{Enter, Escape, Input, InputEvent, InputState, Search};
use shelbi_app::diff::highlight::SyntaxSpan;
use shelbi_app::docs_document::ImageBase;
use shelbi_app::markdown_edit::{BlockKind, CodeHighlights, Doc, Editor, MarkKind, RowKind};

use self::element::DocElement;
use self::layout::{DocLayout, Field};
use crate::menus;
use crate::assets::{heroicon, icons, Icon};
use crate::theme::style::{self, Headings, IconButtonSize, Type, Typography};
use crate::theme::Theme;

/// The toolbar's Heading menu's rows: each one's id, label, level (`None`
/// for Text, a paragraph) and chord (⌥⌘N, Ctrl+Alt+N on Linux, as
/// [`crate::keys::text_chord`] maps it and [`editing_mods`] reads it).
pub(crate) const HEADING_CHOICES: [(&str, &str, Option<u8>, &str); 7] = [
    ("fmt-heading-text", "Text", None, "alt-super-0"),
    ("fmt-heading-1", "Heading 1", Some(1), "alt-super-1"),
    ("fmt-heading-2", "Heading 2", Some(2), "alt-super-2"),
    ("fmt-heading-3", "Heading 3", Some(3), "alt-super-3"),
    ("fmt-heading-4", "Heading 4", Some(4), "alt-super-4"),
    ("fmt-heading-5", "Heading 5", Some(5), "alt-super-5"),
    ("fmt-heading-6", "Heading 6", Some(6), "alt-super-6"),
];
/// The Heading menu's width.
const HEADING_MENU_W: f32 = 200.0;

/// The find field's width, and the room it takes at the top of the text.
const FIND_W: f32 = 380.0;
const FIND_ROOM: f32 = 64.0;

/// How long the caret shows, and hides, while it blinks.
const BLINK: Duration = Duration::from_millis(530);

/// What the editor tells its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocEvent {
    /// The text changed (typing, a command, a checkbox).
    Changed,
    /// The editor took the keys.
    Focused,
    /// The keys left it.
    Blurred,
    /// Enter in the title.
    Submit,
    /// Esc (with no prompt open).
    Escape,
    /// Tab (or Shift+Tab, `back`) wasn't the editor's.
    Tab { back: bool },
    /// Cmd+S.
    Save,
}

/// The last layout painted, for the pointer, the input method and the
/// vertical moves.
pub struct Painted {
    pub bounds: Bounds<Pixels>,
    pub layout: Rc<DocLayout>,
}

/// Which of the doc's rows show as what, an entry per row in each (empty for
/// none): [`DocEditor::shows`].
#[derive(Clone)]
struct Shows {
    hidden: Rc<Vec<bool>>,
    grid: Rc<Vec<bool>>,
    images: Rc<Vec<bool>>,
}

/// What [`Shows`] goes by: the doc, and the selection as the fences, the
/// tables and (when they draw) the images take it.
struct ShowsBy {
    doc: Arc<Doc>,
    fences: Option<std::ops::Range<usize>>,
    selection: Option<std::ops::Range<usize>>,
    images: Option<Option<std::ops::Range<usize>>>,
}

impl PartialEq for ShowsBy {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.doc, &other.doc)
            && self.fences == other.fences
            && self.selection == other.selection
            && self.images == other.images
    }
}

/// The link prompt (⌘K): a URL field under the selection.
struct LinkPrompt {
    input: Entity<InputState>,
    _sub: Subscription,
}

/// Find in the document (⌘F): a field at the editor's top, the match it's
/// on selected in the text, and every match highlighted.
struct FindBar {
    input: Entity<InputState>,
    /// What `matches` are of: the field's text, and the text's revision.
    query: String,
    searched: u64,
    /// Every match's source range, in order.
    matches: Vec<std::ops::Range<usize>>,
    /// The one selected.
    current: Option<usize>,
    /// The field had the keyboard last, rather than the text under it.
    typing: bool,
    _sub: Subscription,
}

pub struct DocEditor {
    pub model: Editor,
    focus: FocusHandle,
    field: Field,
    placeholder: SharedString,
    label: SharedString,
    painted: Option<Painted>,
    /// The layout kept between frames.
    keep: Rc<RefCell<keep::Keep>>,
    /// Which rows show as what, and what that was worked out from.
    shows: Option<(ShowsBy, Shows)>,
    /// The rows in view as last painted.
    seen: std::ops::Range<usize>,
    /// The x a run of vertical moves keeps to.
    goal_x: Option<Pixels>,
    dragging: bool,
    caret_on: bool,
    focused: bool,
    /// Scroll the caret into view at the next paint.
    reveal: bool,
    /// Put it at the view's top then, not just inside it ([`Self::go_to`]).
    reveal_top: bool,
    /// The scroll the editor sits in.
    scroll: Option<ScrollHandle>,
    link: Option<LinkPrompt>,
    find: Option<FindBar>,
    /// The body's code blocks' highlights, a block at a time.
    code: CodeHighlights,
    /// Each row's spans, for the text revision they were read at.
    code_spans: Option<(u64, Rc<Vec<Vec<SyntaxSpan>>>)>,
    /// Every text size, line height, gap and inset over the UI's own:
    /// 1 (the task pane), or the Documentation's body size over [`Type::Base`]'s
    /// ([`Self::set_body_size`]).
    scale: f32,
    /// Body text's line height over its size, or `None` for
    /// [`Type::Base`]'s (scaled): Documentation's 1.4
    /// ([`Self::set_body_line_height`]).
    body_line_height: Option<f32>,
    /// Each table's sideways scroll, by its block (a grid wider than the
    /// editor).
    table_scroll: HashMap<usize, Pixels>,
    /// The scale headings are set in ([`Self::set_headings`]).
    headings: Headings,
    /// The toolbar's Heading menu, open on the selection it was opened for
    /// (a different selection, a closed toolbar, closes it).
    heading_menu: Option<std::ops::Range<usize>>,
    /// Where the body's images are read from, when it draws them
    /// ([`Self::set_image_base`]).
    images: Option<ImageBase>,
    /// What each had to draw, last frame.
    pictures: Rc<HashMap<String, layout::Picture>>,
    /// What the table control under the pointer is about: the cell's row, or
    /// (true) its column, tinted while it's there.
    table_hint: Option<bool>,
    /// Where the table controls were last put ([`table_bar`]).
    table_bar_at: Option<Point<Pixels>>,
    /// Where the find field was last put, and its width.
    find_at: Option<(Point<Pixels>, Pixels)>,
    _subs: Vec<Subscription>,
    _blink: Task<()>,
}

impl EventEmitter<DocEvent> for DocEditor {}

impl Focusable for DocEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl DocEditor {
    /// An editor on `text`: the title's one plain line, or the Markdown
    /// body. `scroll` is the scroll it sits in (the caret is kept in view).
    pub fn new(
        text: &str,
        field: Field,
        placeholder: impl Into<SharedString>,
        label: impl Into<SharedString>,
        scroll: Option<ScrollHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let subs = vec![
            cx.on_focus_in(&focus, window, |this, _, cx| {
                if !this.focused {
                    this.focused = true;
                    this.caret_on = true;
                    cx.emit(DocEvent::Focused);
                    cx.notify();
                }
            }),
            cx.on_focus_out(&focus, window, |this, _, _, cx| {
                this.focused = false;
                this.link = None;
                this.heading_menu = None;
                this.table_hint = None;
                this.dragging = false;
                cx.emit(DocEvent::Blurred);
                cx.notify();
            }),
        ];
        let blink = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(BLINK).await;
            let alive = this.update(cx, |e, cx| {
                if e.focused {
                    e.caret_on = !e.caret_on;
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        });
        // A body with a code block will want the grammars: load them off the
        // UI thread before the first paint asks.
        if field == Field::Body && (text.contains("```") || text.contains("~~~")) {
            cx.background_executor()
                .spawn(async { shelbi_app::diff::highlight::warm() })
                .detach();
        }
        DocEditor {
            model: if field == Field::Title {
                Editor::plain(text)
            } else {
                Editor::markdown(text)
            },
            focus,
            field,
            placeholder: placeholder.into(),
            label: label.into(),
            painted: None,
            keep: Rc::default(),
            shows: None,
            seen: 0..0,
            goal_x: None,
            dragging: false,
            caret_on: true,
            focused: false,
            reveal: false,
            reveal_top: false,
            scroll,
            link: None,
            find: None,
            code: CodeHighlights::default(),
            code_spans: None,
            scale: 1.0,
            body_line_height: None,
            table_scroll: HashMap::new(),
            headings: Headings::Compact,
            heading_menu: None,
            images: None,
            pictures: Rc::default(),
            table_hint: None,
            table_bar_at: None,
            find_at: None,
            _subs: subs,
            _blink: blink,
        }
    }

    pub fn text(&self) -> &str {
        self.model.text()
    }

    /// Set the body text at `size` points (the UI's is [`Type::Base`]'s):
    /// code, list gutters and the room between blocks scale with it. Headings
    /// keep their level's size ([`Headings::style`]), and the toolbar its
    /// own sizes.
    pub fn set_body_size(&mut self, size: f32, cx: &mut Context<Self>) {
        let scale = (size / Type::Base.size()).max(0.1);
        if scale != self.scale {
            self.scale = scale;
            self.goal_x = None;
            cx.notify();
        }
    }

    /// Set body text (paragraphs, list items, quotes) on lines `ratio` times
    /// its size, at any body size. Headings, code and the title keep theirs.
    pub fn set_body_line_height(&mut self, ratio: f32, cx: &mut Context<Self>) {
        if self.body_line_height != Some(ratio) {
            self.body_line_height = Some(ratio);
            self.goal_x = None;
            cx.notify();
        }
    }

    /// Set headings in `headings`' scale: a document's (the Docs view) or
    /// the task pane's compact one (the default).
    pub fn set_headings(&mut self, headings: Headings, cx: &mut Context<Self>) {
        if self.headings != headings {
            self.headings = headings;
            self.goal_x = None;
            cx.notify();
        }
    }

    /// Draw the body's images, read from where `base` resolves them (a
    /// document's folder in the docs space), or leave them as their source
    /// (`None`, the task pane's).
    pub fn set_image_base(&mut self, base: Option<ImageBase>, cx: &mut Context<Self>) {
        if self.images != base {
            self.images = base;
            self.pictures = Rc::default();
            cx.notify();
        }
    }

    /// The docs-relative path of the document this edits, which its relative
    /// links resolve from: its image base's (kept as it's renamed), or `None`
    /// for Markdown that isn't a document (the task pane).
    fn doc_path(&self) -> Option<&str> {
        self.images.as_ref().map(|b| b.doc.as_str())
    }

    /// What [`Self::set_headings`] set.
    #[cfg(test)]
    pub fn headings(&self) -> Headings {
        self.headings
    }

    /// Whether the toolbar's Heading menu is open.
    pub fn heading_menu_open(&self) -> bool {
        self.heading_menu.as_ref() == Some(&self.model.selection())
    }

    /// Open the toolbar's Heading menu on the selection, or close it.
    pub fn toggle_heading_menu(&mut self, cx: &mut Context<Self>) {
        self.heading_menu = if self.heading_menu_open() {
            None
        } else {
            Some(self.model.selection())
        };
        cx.notify();
    }

    /// Set the caret's block to `kind` from the Heading menu, closing it.
    fn pick_block(&mut self, kind: BlockKind, cx: &mut Context<Self>) {
        self.heading_menu = None;
        self.edit(cx, |e| e.set_block(kind));
    }

    /// What [`Self::set_body_line_height`] set.
    #[cfg(test)]
    pub fn body_line_height(&self) -> Option<f32> {
        self.body_line_height
    }

    /// What [`Self::set_body_size`] set: the sizes over the UI's.
    #[cfg(test)]
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// How the doc's rows show: the ones left out (each fenced block's
    /// fences, unless the editor has the keys, `focused`, and the selection
    /// is in the block; a grid's delimiter line), the ones drawn as a
    /// table's grid (every table's, but one shown as its source while the
    /// editor has the keys), and the ones that draw their images (none
    /// without an image base; with one, each row holding images but the ones
    /// the selection touches while it shows). Read again when the document
    /// or the selection they go by changes.
    fn shows(&mut self, focused: bool) -> Shows {
        let doc = self.model.shared_doc();
        let revealing = self.model.revealing();
        let selection = revealing.clone().filter(|_| focused);
        // Find's match on a fence shows it, as the caret on it does.
        let on_fence = self.find.is_some()
            && doc.rows.get(self.model.caret_row()).is_some_and(|r| matches!(r.kind, RowKind::Fence { .. }));
        let fences = if on_fence { Some(self.model.selection()) } else { selection.clone() };
        let plain = self.model.is_plain();
        // Images show while the selection is elsewhere, by the test the
        // selection paints by.
        let images = (self.images.is_some() && !plain).then(|| revealing.filter(|_| focused || self.find.is_some()));
        let by = ShowsBy { doc, fences, selection, images };
        if let Some((_, shows)) = self.shows.as_ref().filter(|(was, _)| *was == by) {
            return shows.clone();
        }
        let shows = Shows {
            hidden: Rc::new(by.doc.hidden_rows(by.fences.clone())),
            grid: Rc::new(if plain { Vec::new() } else { by.doc.grid_rows(by.selection.clone()) }),
            images: Rc::new(by.images.clone().map_or_else(Vec::new, |selection| by.doc.image_rows(selection))),
        };
        self.shows = Some((by, shows.clone()));
        shows
    }

    /// Each row's syntax spans: read again only when the text changes, and
    /// then only the blocks that changed.
    fn spans(&mut self) -> Rc<Vec<Vec<SyntaxSpan>>> {
        let rev = self.model.revision();
        if let Some((_, spans)) = self.code_spans.as_ref().filter(|(at, _)| *at == rev) {
            return spans.clone();
        }
        let spans = Rc::new(if self.model.is_plain() { Vec::new() } else { self.code.rows(self.model.doc()) });
        self.code_spans = Some((rev, spans.clone()));
        spans
    }

    /// Scroll table `block` sideways by `dx` (a scroll's delta), within
    /// `0..=max`.
    fn scroll_table(&mut self, block: usize, dx: Pixels, max: Pixels, cx: &mut Context<Self>) {
        let at = self.table_scroll.entry(block).or_insert(px(0.0));
        let to = (*at - dx).max(px(0.0)).min(max);
        if to != *at {
            *at = to;
            cx.notify();
        }
    }

    pub fn is_focused(&self) -> bool {
        self.focused
    }

    /// Take the keys with the caret at the end (the Edit command) or the
    /// start.
    pub fn focus_at(&mut self, end: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.model.move_to_edge(end, false);
        self.reveal = true;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Go to source offset `src` (a heading picked from the table of
    /// contents): the caret there with the keys, its line at the top of the
    /// view, or as near as the document's end lets it be.
    pub fn go_to(&mut self, src: usize, window: &mut Window, cx: &mut Context<Self>) {
        let src = self.model.doc().snap(src.min(self.model.text().len()));
        self.goal_x = None;
        self.model.move_to(src, false);
        self.caret_on = true;
        self.reveal = true;
        self.reveal_top = true;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// The theme the editor paints from: the solid one, as the task pane
    /// it sits in is solid over whatever it floats on.
    fn theme(&self, cx: &App) -> Theme {
        Theme::of(cx).solid()
    }

    /// The text changed from outside (a read, the draft store): put it in
    /// as one splice, the caret and undo kept. Not while the input method
    /// is composing.
    pub fn set_from_outside(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.model.is_composing() {
            return;
        }
        if self.model.replace_from_outside(text) {
            cx.notify();
        }
    }

    /// Run an edit: the change is announced, the caret shown and kept in
    /// view.
    fn edit(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Editor)) {
        let before = self.model.revision();
        f(&mut self.model);
        if self.model.revision() != before {
            cx.emit(DocEvent::Changed);
        }
        self.caret_on = true;
        self.reveal = true;
        cx.notify();
    }

    /// A caret move (the goal x is kept only by vertical moves).
    fn moved(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Editor)) {
        self.goal_x = None;
        self.edit(cx, f);
    }

    // ---- keys -----------------------------------------------------------------

    fn key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // An input method mid-composition owns the keys, and a field over
        // the text (the link prompt, find) its own.
        if self.model.is_composing() || !self.focus.is_focused(window) {
            return;
        }
        // The pane chords on arrows (focus, resize and swap a pane) are the
        // window's: Linux's Ctrl+Alt arrows would otherwise move by word.
        if matches!(ev.keystroke.key.as_str(), "left" | "right" | "up" | "down")
            && crate::keys::chord_from_keystroke(&ev.keystroke)
                .as_ref()
                .and_then(crate::keys::pane_chord)
                .is_some()
        {
            return;
        }
        let k = &crate::keys::normalized(&ev.keystroke);
        let m = &k.modifiers;
        let (cmd, alt, ctrl, shift) = editing_mods(&k.key, m);
        let body = self.field == Field::Body;
        let handled = match k.key.as_str() {
            "escape" if !cmd && !alt && !ctrl && self.heading_menu_open() => {
                self.heading_menu = None;
                cx.notify();
                true
            }
            "escape" if !cmd && !alt && !ctrl && self.find.is_some() => {
                self.close_find(window, cx);
                true
            }
            "escape" if !cmd && !alt && !ctrl => {
                cx.emit(DocEvent::Escape);
                true
            }
            // ⌘Return leaves a table, else checks the task.
            "enter" if cmd && body => {
                self.edit(cx, |e| {
                    if !e.leave_table() {
                        e.toggle_task_at_caret();
                    }
                });
                true
            }
            "enter" if !body => {
                cx.emit(DocEvent::Submit);
                true
            }
            "enter" if shift => {
                self.edit(cx, |e| e.line_break());
                true
            }
            "enter" => {
                self.edit(cx, |e| {
                    e.enter();
                });
                true
            }
            "tab" if !cmd && !alt && !ctrl => {
                if !(body && self.nest(shift, cx)) {
                    cx.emit(DocEvent::Tab { back: shift });
                }
                true
            }
            // ⌘] / ⌘[: Tab's indent and outdent (and table cells) as
            // chords.
            "]" | "[" if cmd && body && !alt && !shift => {
                self.nest(k.key == "[", cx);
                true
            }
            "backspace" if cmd => {
                let start = self.line_edge(false);
                self.edit(cx, |e| e.delete_back_to(start));
                true
            }
            "backspace" => {
                self.edit(cx, |e| e.backspace(alt));
                true
            }
            "delete" => {
                self.edit(cx, |e| e.delete(alt));
                true
            }
            // ⌘ arrows (⇧ to select) by their exact modifiers: ⌥⌘ and ⌃⌘
            // arrows are the window's (focus and resize a pane), so they go
            // on to it.
            "left" if cmd && !alt && !ctrl => {
                let to = self.line_edge(false);
                self.moved(cx, |e| e.move_to(to, shift));
                true
            }
            "right" if cmd && !alt && !ctrl => {
                let to = self.line_edge(true);
                self.moved(cx, |e| e.move_to(to, shift));
                true
            }
            "left" if !cmd => {
                self.moved(cx, |e| e.move_left(alt, shift));
                true
            }
            "right" if !cmd => {
                self.moved(cx, |e| e.move_right(alt, shift));
                true
            }
            "up" if cmd && !alt && !ctrl => {
                self.moved(cx, |e| e.move_to_edge(false, shift));
                true
            }
            "down" if cmd && !alt && !ctrl => {
                self.moved(cx, |e| e.move_to_edge(true, shift));
                true
            }
            "up" if !cmd => {
                self.vertical(-1, shift, cx);
                true
            }
            "down" if !cmd => {
                self.vertical(1, shift, cx);
                true
            }
            // Not with Ctrl: Ctrl+PageUp / Ctrl+PageDown step the window's
            // tabs (`keys.yaml`'s `previous_tab` / `next_tab` off macOS).
            "pageup" if !k.modifiers.control => {
                self.vertical(-15, shift, cx);
                true
            }
            "pagedown" if !k.modifiers.control => {
                self.vertical(15, shift, cx);
                true
            }
            // Ctrl+Home / Ctrl+End: the document's ends (Linux's keys for
            // macOS's ⌘↑ / ⌘↓).
            "home" | "end" if cmd => {
                let end = k.key == "end";
                self.moved(cx, |e| e.move_to_edge(end, shift));
                true
            }
            "home" => {
                let to = self.line_edge(false);
                self.moved(cx, |e| e.move_to(to, shift));
                true
            }
            "end" => {
                let to = self.line_edge(true);
                self.moved(cx, |e| e.move_to(to, shift));
                true
            }
            "a" if ctrl => {
                let to = self.line_edge(false);
                self.moved(cx, |e| e.move_to(to, shift));
                true
            }
            "e" if ctrl => {
                let to = self.line_edge(true);
                self.moved(cx, |e| e.move_to(to, shift));
                true
            }
            // (⌥ makes these the formatting chords: ⌥⌘C a code block, ⌥⌘X
            // strikethrough.)
            "z" if cmd && shift => {
                self.edit(cx, |e| {
                    e.redo();
                });
                true
            }
            "z" if cmd => {
                self.edit(cx, |e| {
                    e.undo();
                });
                true
            }
            // The other Redo.
            "y" if cmd && !alt && !shift => {
                self.edit(cx, |e| {
                    e.redo();
                });
                true
            }
            "a" if cmd && !alt && !shift => {
                self.moved(cx, |e| e.select_all());
                true
            }
            "c" if cmd && !alt && !shift => {
                self.copy(cx);
                true
            }
            "x" if cmd && !alt && !shift => {
                self.cut(cx);
                true
            }
            "v" if cmd && !alt && !shift => {
                self.paste(cx);
                true
            }
            "s" if cmd => {
                cx.emit(DocEvent::Save);
                true
            }
            "f" if cmd && body && !alt && !shift => {
                self.open_find(window, cx);
                true
            }
            key if cmd && body => self.format_key(key, alt, shift, window, cx),
            _ => false,
        };
        if handled {
            cx.stop_propagation();
        }
    }

    /// Tab (Shift+Tab, `back`) in the body: the next (previous) table
    /// cell, or the list item in (out) a level. False when it's neither's.
    fn nest(&mut self, back: bool, cx: &mut Context<Self>) -> bool {
        let before = self.model.revision();
        let ours = if self.model.step_cell(back) {
            self.reveal = true;
            self.caret_on = true;
            true
        } else if back {
            self.model.outdent()
        } else {
            self.model.indent()
        };
        if self.model.revision() != before {
            cx.emit(DocEvent::Changed);
        }
        cx.notify();
        ours
    }

    /// The formatting chords.
    fn format_key(&mut self, key: &str, alt: bool, shift: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match (key, alt, shift) {
            ("b", false, false) => self.edit(cx, |e| e.toggle_mark(MarkKind::Bold)),
            ("i", false, false) => self.edit(cx, |e| e.toggle_mark(MarkKind::Italic)),
            ("e", false, false) => self.edit(cx, |e| e.toggle_mark(MarkKind::Code)),
            // ⌥⌘X (ContextStore's) and ⇧⌘X.
            ("x", true, false) | ("x", false, true) => self.edit(cx, |e| e.toggle_mark(MarkKind::Strike)),
            ("k", false, false) => self.open_link(window, cx),
            ("1", true, false) => self.edit(cx, |e| e.set_block(BlockKind::Heading(1))),
            ("2", true, false) => self.edit(cx, |e| e.set_block(BlockKind::Heading(2))),
            ("3", true, false) => self.edit(cx, |e| e.set_block(BlockKind::Heading(3))),
            ("4", true, false) => self.edit(cx, |e| e.set_block(BlockKind::Heading(4))),
            ("5", true, false) => self.edit(cx, |e| e.set_block(BlockKind::Heading(5))),
            ("6", true, false) => self.edit(cx, |e| e.set_block(BlockKind::Heading(6))),
            ("0", true, false) => self.edit(cx, |e| e.set_block(BlockKind::Paragraph)),
            ("c", true, false) => self.edit(cx, |e| e.set_block(BlockKind::Code)),
            ("b", false, true) => self.edit(cx, |e| e.set_block(BlockKind::Quote)),
            // ⌥⌘7 / ⌥⌘8 (ContextStore's) and ⇧⌘7 / ⇧⌘8.
            ("7", true, false) | ("7", false, true) => self.edit(cx, |e| e.set_block(BlockKind::Ordered)),
            ("8", true, false) | ("8", false, true) => self.edit(cx, |e| e.set_block(BlockKind::Bullet)),
            ("9", false, true) => self.edit(cx, |e| e.set_block(BlockKind::Task)),
            _ => return false,
        }
        true
    }

    /// Where the caret's visual line starts (or ends).
    fn line_edge(&self, end: bool) -> usize {
        let doc = self.model.doc();
        if let Some(cell) = self.model.cell().and_then(|at| doc.cell(at)) {
            let d = cell.display_of(self.model.head());
            let line = self.cell_layout().map(|c| {
                let visuals = c.visuals();
                visuals[c.visual_of(&visuals, d)]
            });
            let to = match line {
                Some(v) if !end => v.start,
                // Before the space the line wraps at.
                Some(v) if v.wraps && v.end > v.start => {
                    shelbi_app::markdown_edit::prev_boundary(&cell.display, v.end)
                }
                Some(v) => v.end,
                None if end => cell.display.len(),
                None => 0,
            };
            return cell.source_of(to);
        }
        let (row, d) = doc.locate(self.model.head());
        let r = &doc.rows[row];
        let Some(p) = &self.painted else {
            return r.source_of(if end { r.display.len() } else { 0 });
        };
        let v = p.layout.visual_of(row, d);
        let last = p.layout.visuals(v.row).last().is_none_or(|o| o.top <= v.top);
        let to = if !end {
            v.start
        } else if last || v.end == v.start {
            v.end
        } else {
            shelbi_app::markdown_edit::prev_boundary(&r.display, v.end)
        };
        r.source_of(to)
    }

    /// Up or down `lines` visual lines, keeping to the goal x.
    fn vertical(&mut self, lines: i32, extend: bool, cx: &mut Context<Self>) {
        let Some(p) = &self.painted else {
            return;
        };
        let doc = self.model.doc();
        let (row, d) = doc.locate(self.model.head());
        let v = p.layout.visual_of(row, d);
        let cell = self.model.cell();
        let x = self
            .goal_x
            .unwrap_or_else(|| p.layout.caret_at(doc, self.model.head(), cell).origin.x);
        // A line at a time through a cell's own lines first.
        let in_cell = cell.filter(|_| lines.abs() == 1).and_then(|at| {
            let (c, text) = (p.layout.cell(at)?, doc.cell(at)?);
            let own = c.visuals();
            let to = c.visual_of(&own, text.display_of(self.model.head())).checked_add_signed(lines as isize)?;
            Some(text.source_of(c.offset_at_x(own.get(to)?, x, &text.display)))
        });
        if let Some(src) = in_cell {
            self.edit(cx, |e| e.move_to(src, extend));
            self.goal_x = Some(x);
            return;
        }
        let to = p.layout.step(&v, lines).map(|t| {
            // Up into a grid row: its cell's last line.
            let y = if lines < 0 { t.top + t.height - px(1.0) } else { t.top };
            let y = if p.layout.table_of(t.row).is_some() { y } else { t.top };
            let at = point(x, y);
            (p.layout.source_at(doc, &t, at), p.layout.cell_near(t.row, at))
        });
        let goal = Some(x);
        self.edit(cx, |e| match to {
            Some((src, cell)) => e.place(src, cell, extend),
            None => e.move_to_edge(lines > 0, extend),
        });
        self.goal_x = goal;
    }

    // ---- pointer ---------------------------------------------------------------

    fn mouse_down(&mut self, e: &MouseDownEvent, on_check: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.painted else {
            return;
        };
        let rel = e.position - p.bounds.origin;
        if on_check {
            if let Some(row) = p.layout.check_at(rel) {
                self.edit(cx, |m| {
                    m.toggle_task(row);
                });
                return;
            }
        }
        let src = p.layout.hit(self.model.doc(), rel);
        let cell = p.layout.cell_near(p.layout.visual_at_y(rel.y).row, rel);
        if crate::keys::link_mod(&e.modifiers) {
            if let Some(url) = self.model.link_at(src) {
                // A `docs:` link, or a path from this document's folder,
                // opens the document in the Documentation.
                crate::links::open_from(&url, self.doc_path(), window, cx);
                return;
            }
        }
        window.focus(&self.focus, cx);
        self.goal_x = None;
        self.dragging = true;
        match e.click_count {
            2 => self.model.select_word(src),
            n if n >= 3 => self.model.select_row(src),
            _ => self.model.place(src, cell, e.modifiers.shift),
        }
        self.caret_on = true;
        cx.notify();
    }

    fn mouse_drag(&mut self, pos: Point<Pixels>, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.dragging {
            return;
        }
        let Some(p) = &self.painted else {
            return;
        };
        let src = p.layout.hit(self.model.doc(), pos - p.bounds.origin);
        if src != self.model.head() {
            self.model.move_to(src, true);
            self.reveal = true;
            cx.notify();
        }
    }

    fn mouse_up(&mut self, cx: &mut Context<Self>) {
        if self.dragging {
            self.dragging = false;
            cx.notify();
        }
    }

    /// Keep the caret inside the scroll it sits in (after a keyboard move
    /// or an edit).
    fn reveal_caret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let to_top = std::mem::take(&mut self.reveal_top);
        if !std::mem::take(&mut self.reveal) || !(to_top || self.focused || self.find.is_some()) {
            return;
        }
        // Find's match, where its highlight is (in a table's grid, or beside
        // an image), else the caret.
        let found = self
            .find
            .as_ref()
            .filter(|_| !self.focus.is_focused(window))
            .and_then(|f| f.matches.get(f.current?))
            .zip(self.painted.as_ref())
            .and_then(|(m, p)| p.layout.found(self.model.doc(), std::slice::from_ref(m)).into_iter().next());
        // (A match in a cell scrolls its table itself, below.)
        if found.is_none() {
            self.reveal_cell(cx);
        }
        let (Some(scroll), Some(p)) = (&self.scroll, &self.painted) else {
            return;
        };
        let (c, table) = match found {
            Some(found) => (found.bounds, found.table.and_then(|t| p.layout.tables.get(t))),
            None => (p.layout.caret_at(self.model.doc(), self.model.head(), self.model.cell()), None),
        };
        // A match past the side of a table wider than the editor.
        let aside = table.filter(|t| t.max_scroll > px(0.0)).and_then(|t| {
            let room = px(16.0);
            let at = self.table_scroll.get(&t.block).copied().unwrap_or(px(0.0)).min(t.max_scroll);
            let to = if c.left() < t.bounds.left() + room {
                at - (t.bounds.left() + room - c.left())
            } else if c.right() > t.bounds.right() - room {
                at + (c.right() - (t.bounds.right() - room))
            } else {
                at
            };
            let to = to.max(px(0.0)).min(t.max_scroll);
            (to != at).then_some((t.block, to))
        });
        let top = p.bounds.origin.y + c.origin.y;
        let bottom = top + c.size.height;
        let view = scroll.bounds();
        if view.size.height <= px(0.0) {
            return;
        }
        let margin = px(24.0);
        // Below the find field, which floats over the top.
        let head = if self.find.is_some() { px(FIND_ROOM) } else { margin };
        let mut off = scroll.offset();
        if to_top || top < view.top() + head {
            off.y += view.top() + head - top;
        } else if bottom > view.bottom() - margin {
            off.y -= bottom - (view.bottom() - margin);
        }
        off.y = off.y.min(px(0.0)).max(-scroll.max_offset().y);
        if off != scroll.offset() {
            scroll.set_offset(off);
            window.refresh();
        }
        if let Some((block, to)) = aside {
            self.table_scroll.insert(block, to);
            window.refresh();
        }
    }

    // ---- clipboard ---------------------------------------------------------------

    fn copy(&mut self, cx: &mut Context<Self>) {
        if self.model.has_selection() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.model.selected_markdown()));
        }
    }

    fn cut(&mut self, cx: &mut Context<Self>) {
        if self.model.has_selection() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.model.selected_markdown()));
            self.edit(cx, |e| e.delete_selection());
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
            self.edit(cx, |e| e.insert(&text));
        }
    }

    // ---- links -------------------------------------------------------------------

    /// ⌘K: the link prompt for the link at the caret, or the selection.
    fn open_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.model.link_target() else {
            return;
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Paste or type a link")
                .default_value(target.url.clone())
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        let sub = cx.subscribe_in(&input, window, |this, input, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                let url = input.read(cx).value().to_string();
                this.link = None;
                this.edit(cx, |e| {
                    e.set_link(&url);
                });
                window.focus(&this.focus, cx);
            }
        });
        self.link = Some(LinkPrompt { input, _sub: sub });
        cx.notify();
    }

    fn close_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.link = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    // ---- find ----------------------------------------------------------------------

    /// ⌘F: the find field, holding the selection's text (within a line) or
    /// the last search.
    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sel = self.model.selection();
        let picked = &self.model.text()[sel.clone()];
        let query = if !sel.is_empty() && !picked.contains('\n') {
            picked.to_string()
        } else {
            self.find_query(cx)
        };
        if let Some(find) = &self.find {
            find.input.clone().update(cx, |s, cx| s.set_value(query, window, cx));
        } else {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in document…").default_value(query));
            let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| match ev {
                InputEvent::Change => this.search(true, cx),
                InputEvent::Focus => {
                    if let Some(find) = &mut this.find {
                        find.typing = true;
                    }
                }
                _ => {}
            });
            self.find = Some(FindBar {
                input,
                query: String::new(),
                searched: 0,
                matches: Vec::new(),
                current: None,
                typing: true,
                _sub: sub,
            });
        }
        self.focus_find(window, cx);
        self.search(true, cx);
    }

    /// The keyboard to the find field, its text selected so typing replaces
    /// it.
    fn focus_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(find) = &self.find {
            find.input.clone().update(cx, |s, cx| {
                s.focus(window, cx);
                s.select_all(window, cx);
            });
        }
    }

    /// What has the keyboard while the editor does: the text, or the find
    /// field over it when that had it last.
    pub fn keys_handle(&self, cx: &App) -> FocusHandle {
        match &self.find {
            Some(find) if find.typing => find.input.read(cx).focus_handle(cx),
            _ => self.focus.clone(),
        }
    }

    fn find_query(&self, cx: &App) -> String {
        self.find
            .as_ref()
            .map(|f| f.input.read(cx).value().to_string())
            .unwrap_or_default()
    }

    /// Search again for the find field's text, selecting the first match at
    /// or after the selection (`from_here`) or the one it was on.
    fn search(&mut self, from_here: bool, cx: &mut Context<Self>) {
        let query = self.find_query(cx);
        let matches = self.model.find_all(&query);
        let start = self.model.selection().start;
        let revision = self.model.revision();
        let Some(find) = &mut self.find else {
            return;
        };
        // The last search's match was selected for it: with nothing found
        // it's an ordinary place in the text again.
        let let_go = matches.is_empty() && find.current.is_some();
        let current = if matches.is_empty() {
            None
        } else if from_here {
            Some(matches.iter().position(|m| m.start >= start).unwrap_or(0))
        } else {
            find.current.map(|c| c.min(matches.len() - 1))
        };
        find.matches = matches;
        find.current = current;
        find.query = query;
        find.searched = revision;
        if let_go {
            self.model.select(start, start);
        }
        self.show_match();
        cx.notify();
    }

    /// The text changed under an open find (typed, or read again): its
    /// matches are found again, the selection left where it is.
    fn follow_text(&mut self) {
        let revision = self.model.revision();
        let Some(find) = self.find.as_mut().filter(|f| f.searched != revision) else {
            return;
        };
        find.searched = revision;
        find.matches = self.model.find_all(&find.query);
        let (sel, model) = (self.model.selection(), &self.model);
        find.current = find.matches.iter().position(|m| {
            m.start <= sel.end && sel.start <= m.end && model.snap(m.start) == sel.start && model.snap(m.end) == sel.end
        });
    }

    /// Return in the find field (Shift+Return, `back`): the next (previous)
    /// match, round the end. From the caret when it's on none.
    fn find_step(&mut self, back: bool, cx: &mut Context<Self>) {
        self.follow_text();
        let at = self.model.selection().start;
        let Some(find) = &mut self.find else {
            return;
        };
        let n = find.matches.len();
        if n == 0 {
            return;
        }
        find.current = Some(match find.current {
            None if back => find.matches.iter().rposition(|m| m.end <= at).unwrap_or(n - 1),
            None => find.matches.iter().position(|m| m.start >= at).unwrap_or(0),
            Some(c) if back => (c + n - 1) % n,
            Some(c) => (c + 1) % n,
        });
        self.show_match();
        cx.notify();
    }

    /// Select the current match and keep it in view.
    fn show_match(&mut self) {
        let Some(m) = self
            .find
            .as_ref()
            .and_then(|f| f.current.and_then(|c| f.matches.get(c)).cloned())
        else {
            return;
        };
        self.model.select(m.start, m.end);
        self.goal_x = None;
        self.reveal = true;
    }

    /// Esc in the find field: it closes, the keys back in the text with the
    /// match selected.
    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Whether the find field is open, and "n of m" for it (nothing while
    /// it's empty).
    pub fn find_status(&self) -> Option<String> {
        let f = self.find.as_ref()?;
        if f.query.is_empty() {
            return Some(String::new());
        }
        Some(match (f.current, f.matches.len()) {
            (_, 0) => "No matches".to_string(),
            (Some(c), n) => format!("{} of {n}", c + 1),
            (None, 1) => "1 match".to_string(),
            (None, n) => format!("{n} matches"),
        })
    }

    /// Every match of the open find, in order.
    #[cfg(test)]
    pub fn find_matches(&self) -> &[std::ops::Range<usize>] {
        self.find.as_ref().map_or(&[], |f| &f.matches)
    }

    /// The caret's (or the selection start's) box in window coordinates.
    fn anchor_box(&self) -> Option<Bounds<Pixels>> {
        let p = self.painted.as_ref()?;
        let c = p.layout.caret_at(self.model.doc(), self.model.selection().start, self.model.cell());
        Some(Bounds {
            origin: p.bounds.origin + c.origin,
            size: c.size,
        })
    }

    // ---- the floating controls -------------------------------------------------------

    /// The format toolbar over a selection in the body.
    fn toolbar(&self, focused: bool, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.field != Field::Body || !focused || !self.model.has_selection() || self.dragging || self.link.is_some()
        {
            return None;
        }
        let at = self.anchor_box()?;
        let s = self.model.style_at_caret();
        let row = self
            .model
            .doc()
            .rows
            .get(self.model.caret_row())
            .map(|r| r.kind.clone());
        let heading = matches!(row, Some(RowKind::Heading(_)));
        let menu_open = self.heading_menu_open();
        let task = self
            .model
            .doc()
            .rows
            .get(self.model.caret_row())
            .and_then(|r| r.task())
            .is_some();
        let button =
            |id: &'static str, label: &'static str, tip: String, on: bool, ty: Type, f: fn(&mut Editor)| {
                div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(26.0))
                    .min_w(px(26.0))
                    .px(px(6.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .type_style(ty)
                    .text_color(if on { theme.text_loud } else { theme.foreground })
                    .when(on, |d| d.bg(theme.background_active))
                    .hover(|d| d.bg(theme.background_hover))
                    .role(Role::Button)
                    .aria_label(tip.clone())
                    .tooltip(style::tooltip(tip))
                    .child(label)
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.edit(cx, f);
                    }))
            };
        let bar = div()
            .debug_selector(|| "doc-toolbar".into())
            .occlude()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0))
            .p(px(3.0))
            .border_1()
            .border_color(theme.divider)
            .child(button(
                "fmt-bold",
                "B",
                format!("Bold ({})", crate::keys::text_label("super-b")),
                s.bold,
                Type::BaseSemibold,
                |e| e.toggle_mark(MarkKind::Bold),
            ))
            .child(button("fmt-italic", "I", format!("Italic ({})", crate::keys::text_label("super-i")), s.italic, Type::Base, |e| {
                e.toggle_mark(MarkKind::Italic)
            }))
            .child(button(
                "fmt-strike",
                "S",
                format!("Strikethrough ({})", crate::keys::text_label("alt-super-x")),
                s.strike,
                Type::Base,
                |e| e.toggle_mark(MarkKind::Strike),
            ))
            .child(button("fmt-code", "</>", format!("Code ({})", crate::keys::text_label("super-e")), s.code, Type::XSmall, |e| {
                e.toggle_mark(MarkKind::Code)
            }))
            .child(
                div()
                    .id("fmt-link")
                    .debug_selector(|| "fmt-link".into())
                    .flex()
                    .items_center()
                    .h(px(26.0))
                    .px(px(6.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .type_style(Type::Small)
                    .text_color(if s.link { theme.text_loud } else { theme.foreground })
                    .hover(|d| d.bg(theme.background_hover))
                    .role(Role::Button)
                    .aria_label(format!("Link ({})", crate::keys::text_label("super-k")))
                    .tooltip(style::tooltip(format!("Link ({})", crate::keys::text_label("super-k"))))
                    .child("Link")
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_link(window, cx))),
            );
        // A table's cell holds text, no blocks.
        let bar = if self.model.cell().is_some() {
            bar
        } else {
            bar.child(div().w(px(1.0)).h(px(16.0)).mx(px(2.0)).bg(theme.divider))
            .child(
                div()
                    .id("fmt-heading")
                    .debug_selector(|| "fmt-heading".into())
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .h(px(26.0))
                    .min_w(px(26.0))
                    .pl(px(6.0))
                    .pr(px(3.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .type_style(Type::BaseSemibold)
                    .text_color(if heading || menu_open { theme.text_loud } else { theme.foreground })
                    .when(heading || menu_open, |d| d.bg(theme.background_active))
                    .hover(|d| d.bg(theme.background_hover))
                    .role(Role::Button)
                    .aria_label("Heading")
                    .tooltip(style::tooltip("Heading"))
                    .child("H")
                    .child(
                        heroicon(icons::CHEVRON_DOWN_SMALL)
                            .size(px(14.0))
                            .text_color(if heading || menu_open { theme.text_loud } else { theme.icon }),
                    )
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_heading_menu(cx))),
            )
            .child(button(
                "fmt-list",
                "•",
                format!("Bulleted list ({})", crate::keys::text_label("alt-super-8")),
                false,
                Type::Base,
                |e| e.set_block(BlockKind::Bullet),
            ))
            .child(button(
                "fmt-task",
                "☐",
                format!("Checklist ({})", crate::keys::text_label("shift-super-9")),
                task,
                Type::Base,
                |e| e.set_block(BlockKind::Task),
            ))
        };
        let bar = style::popover(bar, theme);
        Some(
            deferred(
                anchored()
                    .position(point(at.origin.x - px(8.0), at.origin.y - px(40.0)))
                    .snap_to_window()
                    .child(bar),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// The toolbar's Heading menu, under the selection's line: Text, then
    /// Heading 1-6 with their chords, the caret's block checked.
    fn heading_menu(&self, focused: bool, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.field != Field::Body || !focused || !self.heading_menu_open() || self.dragging || self.link.is_some() {
            return None;
        }
        let at = self.anchor_box()?;
        let current = self.model.doc().rows.get(self.model.caret_row()).map(|r| match r.kind {
            RowKind::Heading(l) => Some(l),
            _ => None,
        });
        let theme = theme.opaque();
        let items = HEADING_CHOICES.iter().map(|&(id, label, level, chord)| {
            let checked = match (level, current) {
                (Some(l), Some(Some(c))) => l == c,
                (None, Some(None)) => true,
                _ => false,
            };
            let kind = level.map_or(BlockKind::Paragraph, BlockKind::Heading);
            style::menu_item(id, false, &theme)
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.pick_block(kind, cx)))
                .child(
                    div().w(px(16.0)).flex_none().when(checked, |d| {
                        d.child(heroicon(icons::CHECK).size(px(16.0)).text_color(theme.text_loud))
                    }),
                )
                .child(div().flex_1().min_w_0().truncate().child(label))
                .child(style::hotkey(&crate::keys::text_label(chord), &theme))
                .into_any_element()
        });
        let panel = style::menu_panel("fmt-heading-menu", HEADING_MENU_W, &theme)
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .children(items);
        Some(
            deferred(
                anchored()
                    .position(point(at.origin.x - px(8.0), at.origin.y + at.size.height + px(6.0)))
                    .snap_to_window()
                    .child(panel),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// Where the find field goes, in window coordinates, and its width: the
    /// top right of the editor's visible part.
    fn find_point(&self) -> Option<(Point<Pixels>, Pixels)> {
        self.find.as_ref()?;
        let p = self.painted.as_ref()?;
        let view = self
            .scroll
            .as_ref()
            .map(|s| s.bounds())
            .filter(|b| b.size.height > px(0.0))
            .unwrap_or(p.bounds);
        let width = px(FIND_W).min(view.size.width - px(16.0)).max(px(200.0));
        let right = view.origin.x.max(p.bounds.origin.x) + view.size.width.min(p.bounds.size.width);
        let top = view.origin.y.max(p.bounds.origin.y);
        Some((point(right - width - px(8.0), top + px(8.0)), width))
    }

    /// The field was drawn by where the text was in the last frame: draw it
    /// again if this one moved it (a jump from the top of the document).
    fn settle_find(&mut self, cx: &mut Context<Self>) {
        if self.find_point() != self.find_at {
            let editor = cx.entity().downgrade();
            // (After the frame this is part of, which wouldn't draw it.)
            cx.defer(move |cx| {
                editor.update(cx, |_, cx| cx.notify()).ok();
            });
        }
    }

    /// The find field.
    fn find_bar(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.find_at = self.find_point();
        let (at, width) = self.find_at?;
        let find = self.find.as_ref()?;
        let status = self.find_status().unwrap_or_default();
        type Press = fn(&mut DocEditor, &mut Window, &mut Context<DocEditor>);
        let button = |id: &'static str, icon: Icon, label: &'static str, press: Press| {
            style::icon_button(id, icon, IconButtonSize::Small, false, theme)
                .role(Role::Button)
                .aria_label(label)
                .tooltip(style::tooltip(label))
                // The keyboard stays in the field.
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| press(this, window, cx)))
        };
        let panel = div()
            .debug_selector(|| "doc-find".into())
            .occlude()
            .w(width)
            .p(px(8.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .border_1()
            .border_color(theme.divider)
            .key_context("DocFind")
            // Stopped here: the field would type Return over its selection.
            .capture_action(cx.listener(|this, enter: &Enter, _, cx| {
                this.find_step(enter.shift, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &Search, window, cx| this.focus_find(window, cx)))
            .on_action(cx.listener(|this, _: &Escape, window, cx| this.close_find(window, cx)))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    this.close_find(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(div().flex_1().min_w_0().child(Input::new(&find.input)))
            .child(
                div()
                    .debug_selector(|| "doc-find-count".into())
                    .flex_none()
                    .px(px(4.0))
                    .text_color(theme.muted)
                    .type_style(Type::Small)
                    .child(status),
            )
            .child(button("doc-find-previous", icons::CHEVRON_UP, "Previous match (Shift+Enter)", |this, _, cx| this.find_step(true, cx)))
            .child(button("doc-find-next", icons::CHEVRON_DOWN, "Next match (Enter)", |this, _, cx| this.find_step(false, cx)))
            .child(button("doc-find-close", icons::X_MARK, "Close (Esc)", |this, window, cx| this.close_find(window, cx)));
        let panel = style::popover(panel, theme);
        Some(
            deferred(
                anchored()
                    .position(at)
                    .snap_to_window()
                    .child(panel),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// The link prompt under the selection.
    fn link_prompt(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let prompt = self.link.as_ref()?;
        let at = self.anchor_box()?;
        let panel = div()
            .debug_selector(|| "doc-link-prompt".into())
            .occlude()
            .w(px(320.0))
            .p(px(8.0))
            .border_1()
            .border_color(theme.divider)
            .key_context("DocLinkPrompt")
            .on_action(cx.listener(|this, _: &Escape, window, cx| this.close_link(window, cx)))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    this.close_link(window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.link = None;
                cx.notify();
            }))
            .child(Input::new(&prompt.input));
        let panel = style::popover(panel, theme);
        Some(
            deferred(
                anchored()
                    .position(point(at.origin.x - px(8.0), at.origin.y + at.size.height + px(6.0)))
                    .snap_to_window()
                    .child(panel),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}

/// The editing modifiers a key carries, as the macOS keys read them:
/// `(cmd, alt, ctrl, shift)`. On macOS the modifiers themselves. On Linux
/// (GTK's text keys) Ctrl is the command modifier (Ctrl+B, Ctrl+Z, Ctrl+A),
/// except on the word keys, where Ctrl moves and deletes by word as macOS's
/// Option does (Ctrl+←, Ctrl+Backspace); there is no Emacs Ctrl layer.
fn editing_mods(key: &str, m: &gpui::Modifiers) -> (bool, bool, bool, bool) {
    editing_mods_in(key, m, crate::keys::MAC)
}

fn editing_mods_in(key: &str, m: &gpui::Modifiers, mac: bool) -> (bool, bool, bool, bool) {
    if mac {
        return (m.platform, m.alt, m.control, m.shift);
    }
    let word = matches!(key, "left" | "right" | "backspace" | "delete");
    (m.control && !word, m.alt || (m.control && word), false, m.shift)
}

#[cfg(test)]
impl DocEditor {
    /// Row `row`'s text as last painted: its top (in the editor) and line
    /// height, in points.
    pub fn row_metrics(&self, row: usize) -> Option<(f32, f32)> {
        let r = self.painted.as_ref()?.layout.rows.get(row)?;
        Some((f32::from(r.top), f32::from(r.line_height)))
    }

    /// What row `row` drew in place of its text, as last painted: each
    /// piece's kind (`text`, `image`, or `placeholder: <its line>`) and
    /// bounds in window coordinates. Empty for a row drawn as its text.
    pub fn figures(&self, row: usize) -> Vec<(String, gpui::Bounds<Pixels>)> {
        let Some(p) = self.painted.as_ref() else {
            return Vec::new();
        };
        let Some(r) = p.layout.rows.get(row) else {
            return Vec::new();
        };
        r.figures
            .iter()
            .map(|f| {
                let kind = match f {
                    layout::Figure::Text { .. } => "text".to_string(),
                    layout::Figure::Image { .. } => "image".to_string(),
                    layout::Figure::Placeholder { label, .. } => format!("placeholder: {}", label.text),
                };
                let b = f.bounds();
                (kind, gpui::Bounds { origin: p.bounds.origin + b.origin, size: b.size })
            })
            .collect()
    }

    /// Each of find's highlights as last painted: its match's index and its
    /// bounds in window coordinates.
    pub fn found_boxes(&self) -> Vec<(usize, Bounds<Pixels>)> {
        let (Some(p), Some(find)) = (self.painted.as_ref(), self.find.as_ref()) else {
            return Vec::new();
        };
        let found = p.layout.found(self.model.doc(), &find.matches);
        found.into_iter().map(|f| (f.index, Bounds { origin: p.bounds.origin + f.bounds.origin, size: f.bounds.size })).collect()
    }

    /// The width the editor was last painted at.
    pub fn painted_width(&self) -> Option<f32> {
        Some(self.painted.as_ref()?.bounds.size.width.as_f32())
    }

    /// Where row `row`'s checkbox is painted, in window coordinates.
    pub fn check_point(&self, row: usize) -> Option<Point<Pixels>> {
        let p = self.painted.as_ref()?;
        let (_, g) = p.layout.rows.get(row)?.gutter.as_ref()?;
        Some(p.bounds.origin + layout::check_box(*g).center())
    }

    /// Where source offset `src` is painted (the caret's middle), in window
    /// coordinates.
    pub fn point_of(&self, src: usize) -> Option<Point<Pixels>> {
        let p = self.painted.as_ref()?;
        let c = p.layout.caret_at(self.model.doc(), src, None);
        Some(p.bounds.origin + c.center())
    }

    /// The text of each row painted (left-out rows aren't), top to bottom.
    pub fn shown_rows(&self) -> Vec<String> {
        let Some(p) = self.painted.as_ref() else {
            return Vec::new();
        };
        self.model
            .doc()
            .rows
            .iter()
            .zip(&p.layout.rows)
            .filter(|(_, l)| !l.hidden)
            .map(|(r, _)| r.display.clone())
            .collect()
    }

    /// The colors the row showing `text` is set in (its runs, with the
    /// highlights last painted).
    pub fn row_colors(&self, text: &str, cx: &App) -> Vec<gpui::Hsla> {
        let doc = self.model.doc();
        let Some(i) = doc.rows.iter().position(|r| r.display == text) else {
            return Vec::new();
        };
        let spans = self.code_spans.as_ref().and_then(|(_, s)| s.get(i).cloned()).unwrap_or_default();
        layout::run_colors(&doc.rows[i], self.field, &spans, &self.theme(cx))
    }

    /// Each table row painted as a grid: its cells' text.
    pub fn grid_cells(&self) -> Vec<Vec<String>> {
        let Some(p) = self.painted.as_ref() else {
            return Vec::new();
        };
        self.model
            .doc()
            .rows
            .iter()
            .zip(&p.layout.rows)
            .filter(|(_, l)| !l.cells.is_empty())
            .filter_map(|(r, _)| r.table())
            .map(|t| t.cells.iter().map(|c| c.display.clone()).collect())
            .collect()
    }

    /// Each table painted as a grid: its box (window coordinates), its
    /// grid's full width, and how far it's scrolled.
    pub fn table_boxes(&self) -> Vec<(Bounds<Pixels>, Pixels, Pixels)> {
        let Some(p) = self.painted.as_ref() else {
            return Vec::new();
        };
        p.layout
            .tables
            .iter()
            .map(|t| {
                let b = Bounds {
                    origin: p.bounds.origin + t.bounds.origin,
                    size: t.bounds.size,
                };
                (b, t.grid.size.width, -t.grid.origin.x)
            })
            .collect()
    }

    /// Grid row `row`'s cell `col`: its box (window coordinates), and how
    /// many visual lines its text takes.
    pub fn cell_box(&self, row: usize, col: usize) -> Option<(Bounds<Pixels>, usize)> {
        let p = self.painted.as_ref()?;
        let c = p.layout.rows.get(row)?.cells.get(col)?;
        let lines = c.lines.iter().map(layout::Line::count).sum();
        Some((
            Bounds {
                origin: p.bounds.origin + c.cell.origin,
                size: c.cell.size,
            },
            lines,
        ))
    }

    /// The editor's box, in window coordinates.
    pub fn painted_bounds(&self) -> Option<Bounds<Pixels>> {
        self.painted.as_ref().map(|p| p.bounds)
    }

    /// The height painted.
    pub fn painted_height(&self) -> Pixels {
        self.painted.as_ref().map_or(px(0.0), |p| p.layout.height)
    }
}

impl Render for DocEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme(cx);
        let focused = self.focus.is_focused(window);
        self.follow_text();
        if let Some(find) = self.find.as_mut().filter(|_| focused) {
            find.typing = false;
        }
        let toolbar = self.toolbar(focused, &theme, cx);
        let menu = self.heading_menu(focused, &theme, cx);
        let table = self.table_bar(focused, &theme, window, cx);
        let prompt = self.link_prompt(&theme, cx);
        let find = self.find_bar(&theme, cx);
        let selector: &'static str = if self.field == Field::Title {
            "pane-title-editor"
        } else {
            "pane-body-editor"
        };
        div()
            .id(selector)
            .debug_selector(move || selector.into())
            .track_focus(&self.focus)
            .key_context("DocEditor")
            .role(if self.field == Field::Title {
                Role::TextInput
            } else {
                Role::MultilineTextInput
            })
            .aria_label(self.label.clone())
            .relative()
            .w_full()
            .min_w_0()
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(|this, _: &menus::Copy, _, cx| this.copy(cx)))
            .on_action(cx.listener(|this, _: &menus::Cut, _, cx| this.cut(cx)))
            .on_action(cx.listener(|this, _: &menus::Paste, _, cx| this.paste(cx)))
            .on_action(cx.listener(|this, _: &menus::SelectAll, _, cx| this.moved(cx, |e| e.select_all())))
            .child(DocElement::new(cx.entity()))
            .children(toolbar)
            .children(menu)
            .children(table)
            .children(prompt)
            .children(find)
    }
}

impl EntityInputHandler for DocEditor {
    fn text_for_range(
        &mut self,
        range: std::ops::Range<usize>,
        adjusted: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (a, b) = (self.model.from_utf16(range.start), self.model.from_utf16(range.end));
        let b = b.max(a);
        *adjusted = Some(self.model.to_utf16(a)..self.model.to_utf16(b));
        Some(self.model.text()[a..b].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let sel = self.model.selection();
        Some(UTF16Selection {
            range: self.model.to_utf16(sel.start)..self.model.to_utf16(sel.end),
            reversed: self.model.head() < self.model.anchor(),
        })
    }

    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<std::ops::Range<usize>> {
        self.model
            .marked()
            .map(|m| self.model.to_utf16(m.start)..self.model.to_utf16(m.end))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.edit(cx, |e| e.unmark());
        cx.emit(DocEvent::Changed);
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range.map(|r| self.model.from_utf16(r.start)..self.model.from_utf16(r.end));
        let composing = self.model.is_composing();
        self.goal_x = None;
        self.edit(cx, |e| e.commit(range, text));
        if composing {
            cx.emit(DocEvent::Changed);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        new_text: &str,
        new_selected_range: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range.map(|r| self.model.from_utf16(r.start)..self.model.from_utf16(r.end));
        // The selection inside the new text, from UTF-16 to bytes.
        let to_bytes = |units: usize| {
            let mut seen = 0;
            for (i, c) in new_text.char_indices() {
                if seen >= units {
                    return i;
                }
                seen += c.len_utf16();
            }
            new_text.len()
        };
        let selected = new_selected_range.map(|r| to_bytes(r.start)..to_bytes(r.end));
        self.model.set_marked(range, new_text, selected);
        self.caret_on = true;
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let p = self.painted.as_ref()?;
        let src = self.model.from_utf16(range_utf16.start);
        let c = p.layout.caret_at(self.model.doc(), src, self.model.cell());
        Some(Bounds {
            origin: element_bounds.origin + c.origin,
            size: gpui::size(px(2.0), c.size.height),
        })
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let p = self.painted.as_ref()?;
        let src = p.layout.hit(self.model.doc(), point - p.bounds.origin);
        Some(self.model.to_utf16(src))
    }
}

#[cfg(test)]
mod mods_tests {
    use super::editing_mods_in;

    fn mods(control: bool, platform: bool) -> gpui::Modifiers {
        gpui::Modifiers { control, platform, ..Default::default() }
    }

    #[test]
    fn save_is_cmd_s_on_macos_and_ctrl_s_on_linux() {
        // (cmd, alt, ctrl, shift): `cmd` is what the `"s" if cmd` Save arm reads.
        assert!(editing_mods_in("s", &mods(false, true), true).0);
        assert!(!editing_mods_in("s", &mods(true, false), true).0);
        assert!(editing_mods_in("s", &mods(true, false), false).0);
        // Ctrl still moves by word on Linux rather than commanding.
        assert_eq!(editing_mods_in("left", &mods(true, false), false), (false, true, false, false));
    }

    #[test]
    fn the_heading_chords_are_alt_cmd_on_macos_and_ctrl_alt_on_linux() {
        // `format_key` sets a heading on (cmd, alt) and a digit.
        let with_alt = |control, platform| gpui::Modifiers { alt: true, ..mods(control, platform) };
        for digit in ["0", "1", "6"] {
            assert_eq!(editing_mods_in(digit, &with_alt(false, true), true), (true, true, false, false), "⌥⌘{digit}");
            assert_eq!(editing_mods_in(digit, &with_alt(true, false), false), (true, true, false, false), "Ctrl+Alt+{digit}");
            // macOS's ⌥⌘ isn't Linux's: Super is the desktop's there.
            assert!(!editing_mods_in(digit, &with_alt(false, true), false).0, "Super+Alt+{digit}");
        }
    }

    /// Every chord the editor takes, pressed on Linux (⌘ as plain Ctrl), as
    /// gpui's Linux keyboard reports it (Ctrl+Shift+7 as Ctrl+`&`) and
    /// `key_down` reads it: the same key and (cmd, alt, ctrl, shift) as the
    /// macOS chord, so a macOS run of the key tests covers Linux too.
    #[test]
    fn every_editor_chord_reads_the_same_on_linux() {
        use crate::keys::normalized_in;
        use crate::menus::tree::keystroke_in;
        use shelbi_state::keymap::{KeyChord, Mods};
        let read = |chord: &KeyChord, mac: bool| {
            let spec = keystroke_in(chord, mac).unwrap_or_else(|| panic!("{chord:?}: no keystroke"));
            let ks = normalized_in(&gpui::Keystroke::parse(&spec).unwrap(), mac);
            let m = editing_mods_in(&ks.key, &ks.modifiers, mac);
            (ks.key, m)
        };
        for spec in [
            "super-b", "super-i", "super-e", "super-k", "super-f", "super-s",
            "alt-super-x", "shift-super-x", "shift-super-b", "alt-super-c",
            "alt-super-0", "alt-super-1", "alt-super-6",
            "alt-super-7", "alt-super-8", "shift-super-7", "shift-super-8", "shift-super-9",
            "super-]", "super-[", "super-enter",
            "super-z", "shift-super-z", "super-y",
            "super-a", "super-c", "super-x", "super-v",
        ] {
            let mac = KeyChord::parse(spec).unwrap();
            let linux = KeyChord { mods: mac.mods.without(Mods::SUPER) | Mods::CONTROL, ..mac };
            assert_eq!(read(&linux, false), read(&mac, true), "{spec}");
        }
    }
}
