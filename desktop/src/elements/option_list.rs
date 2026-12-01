//! The option list: one choice from a few, as stacked radio cards
//! (`Plans/desktop-settings-redesign.md`, Control set). It replaces the
//! horizontal radios (the Orchestrator's runner, Docs' source, the Issues
//! trackers) where each option needs a line saying what it means.
//!
//! ```text
//!  ┌──────────────────────────────────────────────┐
//!  │ ◉  [icon]  Label                             │  ← picked: check_fill edge and tint
//!  │            Description.                      │
//!  └──────────────────────────────────────────────┘
//!                      ↕ 8
//!  ┌──────────────────────────────────────────────┐
//!  │ ○  [icon]  Label                             │  ← hover: toolbar fill
//!  └──────────────────────────────────────────────┘
//! ```
//!
//! Each card is a 1px `divider` box (10pt corners, 12 × 16 inside) with a
//! 16pt radio, the label in Base Medium and an optional Small, `muted`
//! description; an optional 20pt icon sits before the label (the trackers).
//! Picked, the card takes one hue, the radio's: its edge in `check_fill`
//! and its fill `check_fill` at the chip tint (cyan in Dark, pink in
//! Light); unpicked, the `toolbar` fill fades in on hover. ↑ / ↓ move the pick
//! while the list has the keyboard, and the picked card wears the focus
//! ring.
// Built ahead of the Settings pages that use it; until then the visual
// frames and tests draw it.
#![cfg_attr(not(feature = "visual-check"), allow(dead_code))]

use std::rc::Rc;

use gpui::{div, prelude::*, px, AnyElement, App, Div, FocusHandle, KeyDownEvent, SharedString, Window};

use crate::assets::{heroicon, Icon};
use crate::theme::motion::fill_layer;
use crate::theme::style::{focus_bands_in, FocusColors, Type, Typography};
use crate::theme::Theme;

/// A card's corners.
pub const CARD_RADIUS: f32 = 10.0;
/// Between cards.
pub const CARD_GAP: f32 = 8.0;
/// A card's padding above and below.
pub const CARD_PAD_Y: f32 = 12.0;
/// A card's padding either side.
pub const CARD_PAD_X: f32 = 16.0;
/// The radio's side.
pub const RADIO: f32 = 16.0;
/// The picked radio's dot.
const RADIO_DOT: f32 = 6.0;
/// An option's icon.
pub const OPTION_ICON: f32 = 20.0;
/// The radio (and the icon) to the text.
const PART_GAP: f32 = 12.0;
/// The label's line, which the radio and the icon center on.
const LINE: f32 = 18.0;

/// One option: its label, an optional line under it, an optional icon
/// before it.
#[derive(Debug, Clone)]
pub struct OptionItem {
    pub label: SharedString,
    pub description: Option<SharedString>,
    pub icon: Option<Icon>,
    /// The card's own id (and debug selector) in place of `{list}-{ix}`.
    pub id: Option<SharedString>,
}

impl OptionItem {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            description: None,
            icon: None,
            id: None,
        }
    }

    pub fn description(mut self, text: impl Into<SharedString>) -> Self {
        self.description = Some(text.into());
        self
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Name the card `id` (its element id and debug selector, its radio
    /// dot `{id}-dot`) rather than `{list}-{ix}`.
    pub fn id(mut self, id: impl Into<SharedString>) -> Self {
        self.id = Some(id.into());
        self
    }
}

/// The index `delta` from `selected` among `count` options, stopping at
/// the ends.
pub fn step(selected: usize, delta: isize, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    (selected as isize + delta).clamp(0, count as isize - 1) as usize
}

type OnSelect = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// An option list `id` over `options`, `selected` picked. Its cards are
/// `{id}-{ix}` to a test, the picked one's radio dot `{id}-{ix}-dot`.
pub fn option_list(id: impl Into<SharedString>, options: Vec<OptionItem>, selected: usize, theme: &Theme) -> OptionList {
    OptionList {
        id: id.into(),
        options,
        selected,
        focus: None,
        disabled: false,
        across: false,
        on_select: None,
        theme: *theme,
    }
}

/// An option list under construction. See [`option_list`].
#[derive(IntoElement)]
pub struct OptionList {
    id: SharedString,
    options: Vec<OptionItem>,
    selected: usize,
    focus: Option<FocusHandle>,
    disabled: bool,
    across: bool,
    on_select: Option<OnSelect>,
    theme: Theme,
}

impl OptionList {
    /// The keyboard focus the list tracks (↑ / ↓ move the pick while it has
    /// it). The owner keeps the handle across frames.
    pub fn focus(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    /// Dim the list to 40% and make it inert.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Lay the cards side by side, sharing the list's width (a few short
    /// options: the Issues trackers), rather than stacked. ← / → move the
    /// pick too.
    pub fn across(mut self, across: bool) -> Self {
        self.across = across;
        self
    }

    /// What a pick runs, with the option's index (a click, or ↑ / ↓).
    pub fn on_select(mut self, f: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(f));
        self
    }
}

/// The radio: a 16pt circle, unpicked a 1px `check_border` edge, picked
/// filled `check_fill` with a 6pt `text_on_color` dot.
pub(crate) fn radio(picked: bool, dot_selector: SharedString, theme: &Theme) -> Div {
    let d = div().flex().flex_none().items_center().justify_center().size(px(RADIO)).rounded_full();
    if picked {
        d.bg(theme.check_fill).child(
            div()
                .debug_selector(move || dot_selector.to_string())
                .size(px(RADIO_DOT))
                .rounded_full()
                .bg(theme.text_on_color),
        )
    } else {
        d.border_1().border_color(theme.check_border)
    }
}

/// `content` centered on the label's 18pt line.
fn on_line(content: impl IntoElement) -> Div {
    div().flex().flex_none().items_center().h(px(LINE)).child(content)
}

impl RenderOnce for OptionList {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let id = self.id;
        let count = self.options.len();
        let selected = self.selected;
        let focused = !self.disabled && self.focus.as_ref().is_some_and(|f| f.is_focused(window));
        let interactive = !self.disabled;
        let across = self.across;
        let cards: Vec<AnyElement> = self
            .options
            .into_iter()
            .enumerate()
            .map(|(ix, option)| {
                let picked = ix == selected;
                let card_id = option.id.clone().unwrap_or_else(|| SharedString::from(format!("{id}-{ix}")));
                let selector = card_id.clone();
                let card = div()
                    .id(card_id.clone())
                    .debug_selector(move || selector.to_string())
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(PART_GAP))
                    .when(!across, |d| d.w_full())
                    // Side by side, the cards share the row evenly.
                    .when(across, |d| d.flex_1().flex_basis(px(0.0)).min_w_0())
                    .px(px(CARD_PAD_X))
                    .py(px(CARD_PAD_Y))
                    .rounded(px(CARD_RADIUS))
                    .border_1()
                    .border_color(if picked { theme.check_fill } else { theme.divider })
                    .when(interactive, |d| d.cursor_pointer());
                // One hue for a picked card: the radio's (`check_fill`, cyan
                // in Dark and pink in Light) on its edge and, faintly, as its
                // fill: at rest the `toolbar` tier (8% in Light, where the
                // chip tint's 12% pink was loud), then the Default button's
                // rest and hover opacities. `select_fill` is cyan in both
                // themes, so it would clash with Light's pink radio.
                let tint = |of: gpui::Hsla| theme.check_fill.opacity(of.a);
                let fills = if picked {
                    [tint(theme.toolbar), tint(theme.background), tint(theme.background_hover)]
                } else {
                    [theme.toolbar.opacity(0.0), theme.toolbar, theme.background]
                };
                let card = if interactive {
                    fill_layer(card, card_id.clone(), px(CARD_RADIUS - 1.0), fills)
                } else {
                    card.bg(fills[0])
                };
                let text = div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(
                        div()
                            .type_style(Type::BaseMedium)
                            .text_color(theme.text_loud)
                            .child(option.label),
                    )
                    .children(option.description.map(|d| {
                        div().type_style(Type::Small).text_color(theme.muted).child(d)
                    }));
                card.child(on_line(radio(picked, format!("{card_id}-dot").into(), &theme)))
                    .children(option.icon.map(|icon| {
                        on_line(heroicon(icon).size(px(OPTION_ICON)).text_color(theme.icon))
                    }))
                    .child(text)
                    // The keyboard's ring goes round the picked card, out
                    // past its 1px edge, in the card's own hue (the
                    // checkbox's focus): the default cyan ring clashed with
                    // Light's pink card.
                    .when(focused && picked, |d| {
                        let colors = FocusColors { ring: theme.check_fill, glow: theme.check_glow };
                        d.children(focus_bands_in(CARD_RADIUS, 1.0, colors))
                    })
                    .when_some(self.on_select.clone().filter(|_| interactive), |d, on_select| {
                        d.on_click(move |_, window, cx| on_select(ix, window, cx))
                    })
                    .into_any_element()
            })
            .collect();

        let selector = id.clone();
        let on_select = self.on_select.filter(|_| interactive);
        div()
            .id(id.clone())
            .debug_selector(move || selector.to_string())
            .flex()
            .when(!across, |d| d.flex_col())
            .when(across, |d| d.flex_row())
            .gap(px(CARD_GAP))
            .w_full()
            .when(self.disabled, |d| d.opacity(0.4))
            .when_some(self.focus.filter(|_| interactive), |d, focus| d.track_focus(&focus))
            .when_some(on_select, |d, on_select| {
                d.on_key_down(move |e: &KeyDownEvent, window, cx| {
                    let delta = match e.keystroke.key.as_str() {
                        "up" => -1,
                        "down" => 1,
                        "left" if across => -1,
                        "right" if across => 1,
                        _ => return,
                    };
                    cx.stop_propagation();
                    let next = step(selected, delta, count);
                    if next != selected {
                        on_select(next, window, cx);
                    }
                })
            })
            .children(cards)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, TestAppContext, VisualTestContext, WindowAppearance};
    use shelbi_app::theme::ThemePreference;

    #[test]
    fn the_arrows_stop_at_the_ends() {
        assert_eq!((step(0, -1, 3), step(0, 1, 3), step(2, 1, 3)), (0, 1, 2));
        assert_eq!(step(0, 1, 0), 0, "no options");
    }

    struct Fixture {
        selected: usize,
        focus: FocusHandle,
    }

    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = *cx.global::<Theme>();
            let options = vec![
                OptionItem::new("GitHub").description("Issues on the repository."),
                OptionItem::new("Linear").description("Issues in a Linear team."),
                OptionItem::new("Local board"),
            ];
            let this = cx.entity().downgrade();
            div().w(px(400.0)).child(
                option_list("settings-test-tracker", options, self.selected, &theme)
                    .focus(&self.focus)
                    .on_select(move |ix, _, cx| {
                        let _ = this.update(cx, |f, cx| {
                            f.selected = ix;
                            cx.notify();
                        });
                    }),
            )
        }
    }

    #[gpui::test]
    fn a_click_or_an_arrow_picks(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark)));
        let window = cx.add_window(|_, cx| Fixture { selected: 0, focus: cx.focus_handle() });
        let fixture = window.root(cx).unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-test-tracker-0-dot").is_some(), "the first is picked");
        let card = cx.debug_bounds("settings-test-tracker-2").unwrap();
        cx.simulate_click(card.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(fixture.read_with(&cx, |f, _| f.selected), 2);
        assert!(cx.debug_bounds("settings-test-tracker-2-dot").is_some());

        fixture.update_in(&mut cx, |f, window, cx| window.focus(&f.focus, cx));
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        assert_eq!(fixture.read_with(&cx, |f, _| f.selected), 1);
        cx.simulate_keystrokes("down down");
        cx.run_until_parked();
        assert_eq!(fixture.read_with(&cx, |f, _| f.selected), 2, "stops at the last");
    }
}
