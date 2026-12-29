//! The open document's table of contents (`docs-table-of-contents`): a panel
//! at the document's right, and the header button that shows or hides it.
//!
//! ```text
//! │ Plans › OpenCode integration      Updated by an agent · 2m ago  ☰  ⋮ │
//! ├──────────────────────────────────────────────────┬───────────────────┤
//! │  # OpenCode integration                          │ Contents          │
//! │  ## Overview                                     │ Overview          │
//! │  …                                               │ Configuration     │
//! │                                                  │   Remote hosts    │
//! ```
//!
//! What it lists, and which documents show it when the user hasn't said, is
//! [`shelbi_app::docs_outline`]. It is read from the editor's own rows each
//! time the document draws, so it follows the typing. What the user shows or
//! hides is remembered per project and document in a global ([`Shown`]): it
//! outlives a tab and a window, every window agrees on it, and it is gone
//! when the app quits. Nothing saves it.

use gpui::{div, prelude::*, px, relative, AnyElement, App, ClickEvent, Context, MouseButton, Role, SharedString, Window};
use shelbi_app::docs_outline::{self as outline, ContentsShown, Heading};
use shelbi_app::docs_sub::DocsMove;
use shelbi_app::source::ProjectKey;

use super::DocsView;
use crate::assets::{heroicon, icons};
use crate::theme::style::{self, Type, Typography};
use crate::theme::Theme;

/// The panel's width, in a pane with the room for it.
pub const WIDTH: f32 = 240.0;
/// The most of a narrow pane it takes.
const MOST: f32 = 0.4;
/// An entry's height.
const ENTRY_H: f32 = 28.0;
/// How far each level steps in.
pub const INDENT: f32 = 12.0;
/// The panel's inset either side of its entries, and an entry's of its text.
const PAD: f32 = 8.0;

/// The tables of contents the user showed or hid since the app started, in
/// every window.
#[derive(Default)]
pub struct Shown(ContentsShown);

impl gpui::Global for Shown {}

/// Documents and folders of `project` moved: what was chosen for them goes
/// along.
pub(super) fn follow(project: &ProjectKey, moves: &[DocsMove], cx: &mut App) {
    if cx.has_global::<Shown>() {
        cx.global_mut::<Shown>().0.follow(project, moves);
    }
}

/// `path` was deleted: what was chosen for it and what it holds, for Undo.
pub(super) fn take(project: &ProjectKey, path: &str, cx: &mut App) -> Vec<(String, bool)> {
    if !cx.has_global::<Shown>() {
        return Vec::new();
    }
    cx.global_mut::<Shown>().0.take(project, path)
}

/// The delete was undone.
pub(super) fn put_back(project: &ProjectKey, shown: Vec<(String, bool)>, cx: &mut App) {
    if !shown.is_empty() {
        cx.default_global::<Shown>().0.put_back(project, shown);
    }
}

impl DocsView {
    /// The headings of the document at `path`, once it's read.
    fn headings(&self, path: &str, cx: &App) -> Option<Vec<Heading>> {
        let pane = self.pane.as_ref().filter(|p| p.path == path && matches!(self.doc, Some(Ok(()))))?;
        let editor = pane.editor.read(cx);
        Some(outline::headings(editor.model.doc(), editor.text()))
    }

    /// Whether the document at `path`, with `count` headings under its title,
    /// shows its table of contents.
    fn shows_contents(&self, path: &str, count: usize, cx: &App) -> bool {
        cx.try_global::<Shown>()
            .and_then(|s| s.0.get(&self.project, path))
            .unwrap_or_else(|| outline::shown_by_default(count))
    }

    /// Show the open document's table of contents, or hide it, until the app
    /// quits.
    pub fn toggle_contents(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.open.clone() else {
            return;
        };
        let Some(count) = self.headings(&path, cx).map(|h| h.len()) else {
            return;
        };
        let shown = !self.shows_contents(&path, count, cx);
        cx.default_global::<Shown>().0.set(&self.project, &path, shown);
        cx.notify();
    }

    /// Go to the heading at `source`.
    fn go_to_heading(&mut self, source: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pane) = &self.pane {
            pane.editor.update(cx, |e, cx| e.go_to(source, window, cx));
        }
    }

    /// The header's button, once the document is read.
    pub(super) fn render_contents_toggle(&self, path: &str, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let count = self.headings(path, cx)?.len();
        let shown = self.shows_contents(path, count, cx);
        let label = if shown { "Hide table of contents" } else { "Show table of contents" };
        Some(
            style::toolbar_icon_button("docs-contents-toggle", heroicon(icons::LIST_BULLET), shown, theme)
                .role(Role::Button)
                .aria_label(label)
                .aria_expanded(shown)
                .tooltip(style::tooltip(label))
                // The document keeps the keyboard if it has it.
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_contents(cx)))
                .into_any_element(),
        )
    }

    /// The panel, while the document at `path` shows it.
    pub(super) fn render_contents(&self, path: &str, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let headings = self.headings(path, cx)?;
        if !self.shows_contents(path, headings.len(), cx) {
            return None;
        }
        let none = headings.is_empty().then(|| {
            div()
                .debug_selector(|| "docs-contents-empty".into())
                .px(px(PAD))
                .type_style(Type::Small)
                .text_color(theme.muted)
                .child("No headings yet.")
        });
        let entries: Vec<AnyElement> =
            headings.into_iter().enumerate().map(|(ix, h)| render_entry(ix, h, theme, cx)).collect();
        Some(
            div()
                // Its own scroll for each document.
                .id(SharedString::from(format!("docs-contents-{path}")))
                .debug_selector(|| "docs-contents".into())
                .role(Role::Navigation)
                .aria_label("Table of contents")
                .flex()
                .flex_col()
                .flex_none()
                .w(px(WIDTH))
                .max_w(relative(MOST))
                .overflow_y_scroll()
                .px(px(PAD))
                .py(px(16.0))
                .border_l_1()
                .border_color(theme.divider)
                .child(
                    div()
                        .flex_none()
                        .px(px(PAD))
                        .pb(px(8.0))
                        .type_style(Type::XSmall)
                        .text_color(theme.muted)
                        .child("Contents"),
                )
                .children(none)
                .children(entries)
                .into_any_element(),
        )
    }
}

/// One entry, `ix` in the list.
fn render_entry(ix: usize, heading: Heading, theme: &Theme, cx: &mut Context<DocsView>) -> AnyElement {
    let Heading { text, depth, source } = heading;
    let id = SharedString::from(format!("docs-contents-entry-{ix}"));
    let (key, selector) = (id.clone(), id.clone());
    let text = SharedString::from(text);
    style::row_state_rounded(div().id(id), key, false, false, false, px(style::NAV_RADIUS), theme)
        .debug_selector(move || selector.to_string())
        .role(Role::Link)
        .aria_label(text.clone())
        .flex()
        .flex_none()
        .items_center()
        .h(px(ENTRY_H))
        .pl(px(PAD + depth as f32 * INDENT))
        .pr(px(PAD))
        .rounded(px(style::NAV_RADIUS))
        .type_style(Type::Small)
        .text_color(theme.foreground)
        .cursor_pointer()
        .child(
            div()
                .debug_selector(move || format!("docs-contents-label-{ix}"))
                .min_w_0()
                .truncate()
                .child(text.clone()),
        )
        .tooltip(style::tooltip(text))
        // The editor takes the keyboard on the click, from wherever it is.
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.go_to_heading(source, window, cx)))
        .into_any_element()
}
