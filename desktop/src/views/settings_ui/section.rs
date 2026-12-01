//! A section (its head over its content, a footnote under it) and the card
//! its setting rows sit in.
//!
//! Whitespace does the grouping: sections are 40 apart with a heading and
//! no rule. Rules appear only between the rows inside a card.

use gpui::{div, prelude::*, px, AnyElement, App, Div, SharedString, Window};

use super::{
    CARD_RADIUS, FOOTNOTE_GAP, RULE_INSET, SECTION_HEAD_GAP, SECTION_TITLE_DESCRIPTION_GAP,
};
use crate::elements::clamped_text::clamped_text;
use crate::theme::style::{Type, Typography};
use crate::theme::Theme;

/// A section of a page, `id` its debug selector (and its parts'
/// prefix: `{id}-title`, `{id}-footnote`). Its content (a card, a table,
/// a flat surface) goes in as children.
pub fn section(id: impl Into<SharedString>, theme: &Theme) -> Section {
    Section {
        id: id.into(),
        title: None,
        description: None,
        action: None,
        footnote: None,
        content: Vec::new(),
        theme: *theme,
    }
}

/// A section under construction. See [`section`].
#[derive(IntoElement)]
pub struct Section {
    id: SharedString,
    title: Option<SharedString>,
    description: Option<SharedString>,
    action: Option<AnyElement>,
    footnote: Option<AnyElement>,
    content: Vec<AnyElement>,
    theme: Theme,
}

impl Section {
    /// The section's title (`BaseSemibold`, `text_loud`).
    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// The line under the title (`Small`, `muted`, at most two lines).
    pub fn description(mut self, text: impl Into<SharedString>) -> Self {
        self.description = Some(text.into());
        self
    }

    /// The section's action, right of its title (a Small button, such as
    /// "New status").
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }

    /// The footnote under the content, 8 below it ([`footnote`]). At most
    /// one per section.
    pub fn footnote(mut self, text: impl Into<SharedString>) -> Self {
        self.footnote = Some(footnote(text, &self.theme).into_any_element());
        self
    }

    /// A footnote holding more than plain text (a link in `link`), styled
    /// as [`footnote`] by the caller.
    pub fn footnote_element(mut self, footnote: impl IntoElement) -> Self {
        self.footnote = Some(footnote.into_any_element());
        self
    }
}

impl ParentElement for Section {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.content.extend(elements);
    }
}

impl RenderOnce for Section {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let id = self.id;
        let sel = |part: &str| -> SharedString { format!("{id}-{part}").into() };
        let selector = |name: SharedString| move || name.to_string();
        let has_head = self.title.is_some() || self.description.is_some() || self.action.is_some();
        let text = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(px(SECTION_TITLE_DESCRIPTION_GAP))
            .children(self.title.map(|title| section_title(sel("title"), title, &theme)))
            .children(self.description.map(|text| {
                div()
                    .debug_selector(selector(sel("description")))
                    .type_style(Type::Small)
                    .text_color(theme.muted)
                    .child(clamped_text(text, 2))
            }));
        let head = has_head.then(|| {
            div()
                .flex()
                .flex_row()
                .items_start()
                .justify_between()
                .gap(px(16.0))
                .child(text)
                .children(self.action.map(|a| div().flex_none().debug_selector(selector(sel("action"))).child(a)))
        });
        let body = div().flex().flex_col().gap(px(FOOTNOTE_GAP)).children(self.content).children(self.footnote);
        div()
            .debug_selector(selector(id.clone()))
            .flex()
            .flex_col()
            .gap(px(SECTION_HEAD_GAP))
            .children(head)
            .child(body)
    }
}

/// A section's title (`BaseSemibold`, `text_loud`), `selector` its debug
/// selector: a section's, and a page's aside's over it.
pub(super) fn section_title(selector: SharedString, title: SharedString, theme: &Theme) -> Div {
    div()
        .debug_selector(move || selector.to_string())
        .type_style(Type::BaseSemibold)
        .text_color(theme.text_loud)
        .child(title)
}

/// A footnote under a section's content: `Small`, `muted`.
pub fn footnote(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div().type_style(Type::Small).text_color(theme.muted).child(text.into())
}

/// The frame setting rows sit in: a 1px `divider` edge, 10pt corners and
/// no fill in either theme (so it sits on the window's glass without a
/// tint), its rows separated by 1px `divider` rules inset 16 from both
/// edges. `id` is its debug selector. Its rows go in as children.
pub fn card(id: impl Into<SharedString>, theme: &Theme) -> Card {
    Card {
        id: id.into(),
        rows: Vec::new(),
        theme: *theme,
    }
}

/// A card under construction. See [`card`].
#[derive(IntoElement)]
pub struct Card {
    id: SharedString,
    rows: Vec<AnyElement>,
    theme: Theme,
}

impl ParentElement for Card {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.rows.extend(elements);
    }
}

/// The card's frame with nothing in it: the edge and the corners.
pub(super) fn frame(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .border_1()
        .border_color(theme.divider)
        .rounded(px(CARD_RADIUS))
}

/// The rule between two rows of a card.
pub(super) fn rule(theme: &Theme) -> Div {
    div().flex_none().h(px(1.0)).mx(px(RULE_INSET)).bg(theme.divider)
}

impl RenderOnce for Card {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let id = self.id;
        let mut children = Vec::with_capacity(self.rows.len() * 2);
        for (i, row) in self.rows.into_iter().enumerate() {
            if i > 0 {
                children.push(rule(&theme).into_any_element());
            }
            children.push(row);
        }
        frame(&theme).debug_selector(move || id.to_string()).children(children)
    }
}
