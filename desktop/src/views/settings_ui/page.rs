//! The page scaffold: the main area's scroll, the centered content column,
//! the header (eyebrow, title, description and the header's actions), the
//! callouts under it and the sections.
//!
//! ```text
//!  ↑ 40
//!  ┌──────────── content column, max 800, ≥ 40 each side ────────────┐
//!  │ My project                                          ✓ Saved  ⋯  │  eyebrow, save slot, ⋯
//!  │ Agents                                           [+ New agent]  │  title, primary action
//!  │ Roles, instructions and skills for this project.                │  description
//!  │                              ↕ 32                               │
//!  │ callouts (8 apart), ↕ 32, then sections 40 apart                │
//!  └─────────────────────────────────────────────────────────────────┘
//!  ↓ 80
//! ```
//!
//! The header's actions follow the spec's page wireframes: the save
//! indicator and the ⋯ menu ride the eyebrow's line, and the primary action
//! the title's, each right-aligned.
//!
//! A page with something [`pinned`](Page::pinned) under its header (the
//! Terminal page's preview) keeps the header and that in place: only the
//! sections scroll, sliding up under the pinned element's foot.

use gpui::{
    div, prelude::*, px, AnyElement, App, Div, ScrollHandle, SharedString, Stateful, Window,
};

use super::{
    CALLOUT_GAP, DESCRIPTION_MAX_W, EYEBROW_H, EYEBROW_TITLE_GAP, HEADER_ACTION_GAP, HEADER_GAP, MENU_BUTTON,
    PAGE_MAX_W, PAGE_PAD_BOTTOM, PAGE_PAD_TOP, PAGE_PAD_X, SECTION_GAP, TITLE_DESCRIPTION_GAP,
};
use crate::assets::icons;
use crate::theme::style::{icon_button, tooltip, IconButtonSize, Type, Typography};
use crate::theme::Theme;

/// A Settings page: `eyebrow` ("Global", the project's name, or
/// [`eyebrow`]'s "{project} · {host}") over `title`. `id` names the page's
/// scroll and prefixes its parts' debug selectors (`{id}-column`,
/// `{id}-title`, ...). Its sections go in as children.
pub fn page(
    id: impl Into<SharedString>,
    eyebrow: impl Into<SharedString>,
    title: impl Into<SharedString>,
    theme: &Theme,
) -> Page {
    Page {
        id: id.into(),
        eyebrow: eyebrow.into(),
        title: title.into(),
        description: None,
        action: None,
        save: None,
        menu: None,
        callouts: Vec::new(),
        pinned: None,
        sections: Vec::new(),
        scroll: None,
        theme: *theme,
    }
}

/// The eyebrow for a project page: the project's name, with the host it
/// lives on after a middle dot when it's a remote project's.
pub fn eyebrow(project: &str, host: Option<&str>) -> String {
    match host {
        Some(host) if !host.is_empty() => format!("{project} · {host}"),
        _ => project.to_string(),
    }
}

/// The header's ⋯ menu button: a 24pt quiet icon button, its fill held
/// while the menu is `open`. The caller opens the menu on click and
/// anchors it under the button.
pub fn menu_button(id: impl Into<SharedString>, open: bool, theme: &Theme) -> Stateful<Div> {
    // The vendored set has no horizontal ellipsis; the vertical one is the
    // ⋮ every other More menu (the board's header, table rows) draws.
    icon_button(id, icons::ELLIPSIS_VERTICAL, IconButtonSize::Small, open, theme)
        .aria_label("More")
        .tooltip(tooltip("More"))
}

/// A Settings page under construction. See [`page`].
#[derive(IntoElement)]
pub struct Page {
    id: SharedString,
    eyebrow: SharedString,
    title: SharedString,
    description: Option<SharedString>,
    action: Option<AnyElement>,
    save: Option<AnyElement>,
    menu: Option<AnyElement>,
    callouts: Vec<AnyElement>,
    pinned: Option<AnyElement>,
    sections: Vec<AnyElement>,
    scroll: Option<ScrollHandle>,
    theme: Theme,
}

impl Page {
    /// The one-line description under the title (`Base`, `muted`, at most
    /// 560 wide). Only when it says something the title can't.
    pub fn description(mut self, text: impl Into<SharedString>) -> Self {
        self.description = Some(text.into());
        self
    }

    /// The page's primary action, right of the title (a Small `Secondary`
    /// button with its icon, such as "New agent").
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }

    /// The save indicator's slot, right of the eyebrow and before the ⋯
    /// menu.
    pub fn save_indicator(mut self, indicator: impl IntoElement) -> Self {
        self.save = Some(indicator.into_any_element());
        self
    }

    /// The ⋯ menu ([`menu_button`], with its menu when open), last on the
    /// eyebrow's line.
    pub fn menu(mut self, menu: impl IntoElement) -> Self {
        self.menu = Some(menu.into_any_element());
        self
    }

    /// A callout under the header (a read or write failure): callouts stack
    /// 8 apart, between the header and the first section.
    pub fn callout(mut self, callout: impl IntoElement) -> Self {
        self.callouts.push(callout.into_any_element());
        self
    }

    /// `element` under the header (and its callouts), held there while the
    /// sections scroll under it: the header doesn't scroll away either. Its
    /// debug selector is `{id}-pinned`; the scrolling part's is
    /// `{id}-scroll`.
    pub fn pinned(mut self, element: impl IntoElement) -> Self {
        self.pinned = Some(element.into_any_element());
        self
    }

    /// Track the page's scroll with `handle`.
    pub fn track_scroll(mut self, handle: &ScrollHandle) -> Self {
        self.scroll = Some(handle.clone());
        self
    }
}

impl ParentElement for Page {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.sections.extend(elements);
    }
}

impl RenderOnce for Page {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let id = self.id;
        let sel = |part: &str| -> SharedString { format!("{id}-{part}").into() };
        let selector = |name: SharedString| move || name.to_string();

        let actions = |slot: Vec<AnyElement>| {
            div()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(HEADER_ACTION_GAP))
                .children(slot)
        };
        // The eyebrow's line is 18 tall; the 24pt ⋯ button hangs 3 above
        // and below it rather than pushing the title down.
        let eyebrow_actions: Vec<AnyElement> = [self.save, self.menu.map(|m| div().my(px(-(MENU_BUTTON - EYEBROW_H) / 2.0)).child(m).into_any_element())]
            .into_iter()
            .flatten()
            .collect();
        let eyebrow_line = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(HEADER_ACTION_GAP))
            .h(px(EYEBROW_H))
            .child(
                div()
                    .debug_selector(selector(sel("eyebrow")))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_style(Type::Small)
                    .text_color(theme.muted)
                    .child(self.eyebrow),
            )
            .when(!eyebrow_actions.is_empty(), |d| {
                d.child(actions(eyebrow_actions).debug_selector(selector(sel("header-actions"))))
            });
        let title_line = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(HEADER_ACTION_GAP))
            .child(
                div()
                    .debug_selector(selector(sel("title")))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_style(Type::Title)
                    .text_color(theme.text_loud)
                    .child(self.title),
            )
            .children(
                self.action
                    .map(|a| actions(vec![a]).debug_selector(selector(sel("action")))),
            );
        let header = div()
            .debug_selector(selector(sel("header")))
            .flex()
            .flex_col()
            .child(eyebrow_line)
            .child(div().mt(px(EYEBROW_TITLE_GAP)).child(title_line))
            .children(self.description.map(|text| {
                div()
                    .debug_selector(selector(sel("description")))
                    .mt(px(TITLE_DESCRIPTION_GAP))
                    .max_w(px(DESCRIPTION_MAX_W))
                    .truncate()
                    .type_style(Type::Base)
                    .text_color(theme.muted)
                    .child(text)
            }));
        let callouts = (!self.callouts.is_empty()).then(|| {
            div()
                .debug_selector(selector(sel("callouts")))
                .flex()
                .flex_col()
                .gap(px(CALLOUT_GAP))
                .children(self.callouts)
        });
        let sections = div().flex().flex_col().gap(px(SECTION_GAP)).children(self.sections);

        if let Some(pinned) = self.pinned {
            // The header, the callouts and the pinned element stay; the
            // sections scroll in what's left, from the pinned element's foot
            // (so they slide up under it), a section's gap below it.
            let top = div()
                .debug_selector(selector(sel("column")))
                .flex()
                .flex_col()
                .gap(px(HEADER_GAP))
                .w_full()
                .max_w(px(PAGE_MAX_W))
                .child(header)
                .children(callouts)
                .child(div().debug_selector(selector(sel("pinned"))).child(pinned));
            let scroller = div()
                .id(sel("scroll"))
                .debug_selector(selector(sel("scroll")))
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll();
            let scroller = match &self.scroll {
                Some(handle) => scroller.track_scroll(handle),
                None => scroller,
            };
            let centered = |pad: Div| pad.flex().flex_row().justify_center().w_full().px(px(PAGE_PAD_X));
            return div()
                .id(id.clone())
                .debug_selector(selector(id.clone()))
                .flex()
                .flex_col()
                .size_full()
                .type_style(Type::Base)
                .text_color(theme.foreground)
                .child(centered(div()).flex_none().pt(px(PAGE_PAD_TOP)).child(top))
                .child(scroller.child(
                    centered(div())
                        .pt(px(SECTION_GAP))
                        .pb(px(PAGE_PAD_BOTTOM))
                        .child(div().w_full().max_w(px(PAGE_MAX_W)).child(sections)),
                ));
        }

        let column = div()
            .debug_selector(selector(sel("column")))
            .flex()
            .flex_col()
            .gap(px(HEADER_GAP))
            .w_full()
            .max_w(px(PAGE_MAX_W))
            .child(header)
            .children(callouts)
            .child(sections);
        let scroller = div()
            .id(id.clone())
            .debug_selector(selector(id.clone()))
            .size_full()
            .overflow_y_scroll()
            .type_style(Type::Base)
            .text_color(theme.foreground);
        let scroller = match &self.scroll {
            Some(handle) => scroller.track_scroll(handle),
            None => scroller,
        };
        // The column's 40 either side are the padding, so it shrinks below
        // an 880 main area and keeps them (`column_width`).
        scroller.child(
            div()
                .flex()
                .flex_row()
                .justify_center()
                .w_full()
                .px(px(PAGE_PAD_X))
                .pt(px(PAGE_PAD_TOP))
                .pb(px(PAGE_PAD_BOTTOM))
                .child(column),
        )
    }
}
