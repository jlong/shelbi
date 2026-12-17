//! Settings ▸ Appearance (`Plans/themes.md`, D5): Display (Contrast, the
//! windows' translucency), the mode switcher, a gallery per mode (the themes
//! that mode paints), and the App icon picker, on the Settings scaffold
//! ([`crate::views::settings_ui`]). The state these rows edit, and its
//! saves, belong to the settings view ([`super`]); this draws the page.
//!
//! ```text
//!  Global                                                ✓ Saved
//!  Appearance
//!
//!  Display
//!  ┌ Contrast · Window transparency · Background blur ┐
//!
//!  Theme
//!  Each mode keeps its own theme. ...
//!  [ Auto | Light | Dark | Omarchy ]
//!  the resolver's notice
//!  Light mode theme            (active in Light)
//!    Roadster Light, then the light palettes
//!  Dark mode theme  [Active]
//!    Roadster Dark, then the dark palettes
//!
//!  App icon
//!  Shown in the Dock and About while Shelbi runs.
//!  the four tiles
//! ```
//!
//! Display's sliders sit in a card, as the Settings rows do; nothing else on
//! the page does: the switcher, the galleries and the tiles are on the page
//! itself, each under its section's heading.

use gpui::{
    canvas, div, prelude::*, px, relative, AnyElement, Bounds, Context, Div, KeyDownEvent, Pixels, SharedString,
    Stateful, Window,
};
use shelbi_app::settings::general::{mode_label, SaveStatus};
use shelbi_app::settings::theme_gallery::{Card, CardId, Preview};
use shelbi_app::theme::{resolve::modes, Appearance, Rgb};
use shelbi_state::{AppIcon, ThemePreference};

use super::SettingsView;
use crate::app_icon;
use crate::elements::controls;
use crate::theme::motion;
use crate::theme::style::{self, Type, Typography};
use crate::theme::surface;
use crate::theme::window::WindowLook;
use crate::theme::Theme;
use crate::views::settings_ui::{self as ui, CalloutTone};

/// The page's id: its scroll, and the prefix of its parts' selectors
/// (`settings-appearance-column`, `settings-appearance-title`, ...).
pub const PAGE_ID: &str = "settings-appearance";

/// Contrast's description.
const CONTRAST_DESCRIPTION: &str = "Pushes text and backgrounds apart.";

/// Window transparency's description where the app can't set the blur (a
/// Linux compositor other than Hyprland blurs by its own rules).
const COMPOSITOR_BLURS: &str = "Your compositor blurs what shows through.";

/// The Theme section's footnote, where the TUI is installed.
pub const TUI_THEME_FOOTNOTE: &str = "The TUI has its own theme, in its own Settings ▸ Appearance.";

/// The Theme section's description: how the galleries preview and keep.
pub const THEME_DESCRIPTION: &str =
    "Each mode keeps its own theme. Hover over a theme or arrow to it to try it on; click it or press Return to keep it.";

/// A theme card's width, and the gap between cards, across and down.
pub const THEME_CARD_W: f32 = 182.0;
pub const THEME_CARD_GAP: f32 = 16.0;

/// The preview's sidebar: its width, as a share of the preview's.
const PREVIEW_SIDEBAR_W: f32 = 34.0;

/// A preview's corners. The sidebar rounds its own left two to match: gpui
/// clips children to a rectangle, not to the preview's rounded shape.
const PREVIEW_RADIUS: f32 = 6.0;

/// The well around a theme card's preview: the gap between them, all round.
pub const THEME_CARD_PAD: f32 = 6.0;

/// A picked card's glow: its width, outside the well's edge.
const PICKED_GLOW: f32 = 3.0;

/// A theme card's corners, concentric with the preview's: the well's curve
/// is the preview's carried out across the gap, so the gap is as wide at
/// the corners as along the sides. The picked ring sits on this edge, its
/// glow and the focus bands step out from it.
const THEME_CARD_RADIUS: f32 = PREVIEW_RADIUS + THEME_CARD_PAD;

/// A preview's vertical rhythm: the padding above and below each column, and
/// the gaps between its lines (sidebar rows, content lines). The card's
/// height lives here, not in its widths or line sizes: 109 tall, its well 121.
const PREVIEW_PAD_Y: f32 = 17.0;
const PREVIEW_SIDEBAR_GAP: f32 = 8.0;
const PREVIEW_CONTENT_GAP: f32 = 13.0;

/// A preview's height, from the content column's padding, lines and gaps:
/// the title (6), the body line (4), the selected row (14) and the accent
/// row (2 above a 10 high pill), three gaps between them.
#[cfg(test)]
pub const THEME_PREVIEW_H: f32 = 2.0 * PREVIEW_PAD_Y + 6.0 + 4.0 + 14.0 + 12.0 + 3.0 * PREVIEW_CONTENT_GAP;

/// A theme card's well: the preview, [`THEME_CARD_PAD`] above and below.
#[cfg(test)]
pub const THEME_WELL_H: f32 = THEME_PREVIEW_H + 2.0 * THEME_CARD_PAD;

/// App icon's description: where the picked icon shows. macOS draws it in
/// the Dock; Linux saves it into the user's icon theme, ahead of the
/// package's own (`platform::dock_icon`).
pub const APP_ICON_DESCRIPTION: &str = if crate::keys::MAC {
    "Shown in the Dock and About while Shelbi runs."
} else {
    "Shown in the launcher, the window switcher and About."
};

/// Background blur's description: what the slider does here, `None` where
/// the label and the readout say it (macOS), and `None` while Hyprland's
/// blur is off (the callout under the card says why instead).
pub fn blur_help(look: WindowLook) -> Option<&'static str> {
    if look.compositor_blur_off {
        None
    } else {
        crate::platform::blur::blur_help()
    }
}

/// A mode's word in selectors: `light`, `dark`.
fn mode_key(mode: Appearance) -> &'static str {
    match mode {
        Appearance::Light => "light",
        Appearance::Dark => "dark",
    }
}

/// A theme card's selector (and element id):
/// `settings-theme-card-<mode>-<id>`.
pub fn theme_card_selector(card: CardId) -> String {
    format!("settings-theme-card-{}-{}", mode_key(card.mode), card.choice.id())
}

/// A mode's gallery's selector: `settings-theme-section-<mode>`.
pub fn theme_section_selector(mode: Appearance) -> String {
    format!("settings-theme-section-{}", mode_key(mode))
}

/// A mode segment's selector: `settings-theme-<Label>`.
pub fn mode_selector(mode: ThemePreference) -> String {
    format!("settings-theme-{}", mode_label(mode))
}

/// The gap between the Theme section's parts: the switcher, the notice and
/// the galleries (the galleries' own gap, one to the next).
const THEME_PARTS_GAP: f32 = 20.0;

/// A control dimmed while the config won't read (the settings rows' 40%).
const UNREAD_OPACITY: f32 = 0.4;

/// An app icon tile's selector (and element id).
fn app_icon_selector(icon: AppIcon) -> &'static str {
    match icon {
        AppIcon::CommandGrille => "settings-app-icon-command-grille",
        AppIcon::Retro => "settings-app-icon-retro",
        AppIcon::RacingS => "settings-app-icon-racing-s",
        AppIcon::RetroRacingS => "settings-app-icon-retro-racing-s",
    }
}

/// An icon's name under its tile: "Racing S" kept on one line, so a long
/// name wraps before it ("Retro / Racing S", as the wireframe draws it).
fn tile_name(label: &str) -> String {
    label.replace(" S", "\u{a0}S")
}

impl SettingsView {
    /// The Appearance page. `mode_chip`: the Mode switcher's sliding
    /// selection while it moves to a new mode.
    pub(super) fn render_appearance_page(
        &mut self,
        mode_chip: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx);
        // A config that won't read leaves the page read-only.
        let unread = !self.loaded && matches!(self.state, SaveStatus::Failed(_));
        let page = ui::page(PAGE_ID, "Global", "Appearance", &theme)
            .track_scroll(&self.scroll)
            .save_indicator(self.save_indicator.clone());
        let page = match self.failure_callout(unread, &theme, cx) {
            Some(callout) => page.callout(callout),
            None => page,
        };
        page.child(self.render_display(unread, &theme, cx))
            .child(self.render_theme(mode_chip, unread, &theme, window, cx))
            .child(self.render_app_icon(unread, &theme, cx))
            .into_any_element()
    }

    /// Display: Contrast, Window transparency and Background blur (where
    /// the app sets it), and a callout under the card while the windows are
    /// held opaque or Hyprland's blur is off.
    fn render_display(&self, unread: bool, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let look = WindowLook::current(cx);
        // Reduce Transparency (or a desktop that can't be translucent)
        // holds the windows opaque: the sliders are disabled, and one
        // callout under the card says why in place of their descriptions.
        let reduced = look.reduce_transparency;
        let adjustable = crate::platform::blur::radius_adjustable();
        let blur_off = look.compositor_blur_off;
        let opacity = ui::row_inline("settings-appearance-opacity", "Window transparency", theme)
            .control(self.opacity_slider.clone())
            .disabled(unread);
        let opacity = match (reduced, adjustable) {
            (false, false) => opacity.description(COMPOSITOR_BLURS),
            _ => opacity,
        };
        let blur = adjustable.then(|| {
            let row = ui::row_inline("settings-appearance-blur", "Background blur", theme)
                .control(self.blur_slider.clone())
                .disabled(unread);
            match blur_help(look).filter(|_| !reduced) {
                Some(help) => row.description(help),
                None => row,
            }
        });
        let card = ui::card("settings-appearance-display-card", theme)
            .child(
                ui::row_inline("settings-appearance-contrast", "Contrast", theme)
                    .description(CONTRAST_DESCRIPTION)
                    .control(self.contrast_slider.clone())
                    .disabled(unread),
            )
            .child(opacity)
            .children(blur);
        let (note, note_detail, note_selector) = if reduced {
            let (message, detail) = crate::platform::blur::opaque_note();
            (Some(message), detail, "settings-reduce-transparency")
        } else if adjustable && blur_off {
            let (message, detail) = crate::platform::blur::BLUR_OFF_NOTE;
            (Some(message), Some(detail), "settings-blur-off")
        } else {
            (None, None, "")
        };
        let note = note.map(|message| {
            let callout = ui::callout(note_selector, CalloutTone::Warning, message, theme);
            match note_detail {
                Some(detail) => callout.detail(detail),
                None => callout,
            }
        });
        ui::section("settings-appearance-display", theme)
            .title("Display")
            .child(card)
            .children(note)
    }

    /// Theme: the mode switcher (Auto, Light, Dark, and Omarchy where it
    /// runs) on its own under the section's description, the resolver's
    /// notice, then a gallery per mode, each its
    /// mode's themes with the one kept for it picked, the one the mode
    /// shown paints tagged Active. Hovering a card or arrowing to it
    /// previews it in its mode's slot (the app repaints when that mode is
    /// the one painted); leaving the galleries or Esc puts the kept theme
    /// back; a click or Return keeps it for its mode.
    fn render_theme(
        &mut self,
        mode_chip: Option<Bounds<Pixels>>,
        unread: bool,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let sections = self.theme_sections(cx);
        let resolved = self.resolved_theme(cx);
        let active = resolved.section;
        let kept = self.kept_theme();
        let focused = self.gallery_focus().is_focused(window);
        let cursor = self.gallery.cursor();
        let mode = self.theme_mode(cx);
        let omarchy_present = Theme::of(cx).environment().omarchy.is_some();

        let chip = |value: ThemePreference, cx: &mut Context<Self>| {
            let id = SharedString::from(mode_selector(value));
            controls::segment(id.clone(), mode_label(value), value == mode, mode_chip.is_none(), theme)
                .child(motion::probe(&self.theme_track, id))
                .when(!unread, |d| {
                    d.on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.set_mode(value, window, cx)
                    }))
                })
        };
        let floating = |bounds| motion::floating_chip(bounds, |d| controls::selected_segment(d, theme));
        let switcher = controls::segmented_track(theme)
            .debug_selector(|| "settings-theme-mode".into())
            .child(motion::origin_probe(&self.theme_track))
            .children(mode_chip.map(floating))
            .children(modes(omarchy_present).iter().map(|m| chip(*m, cx)))
            .when(unread, |d| d.opacity(UNREAD_OPACITY));
        // The switcher at its own width, not stretched across the page.
        let switcher = div().flex().flex_row().child(switcher);

        let width = self.gallery_width();
        let galleries = sections.iter().enumerate().map(|(n, section)| {
            let is_active = active == Some(section.mode);
            let badge = is_active.then(|| {
                let (text, fill) = theme.hue(crate::theme::Hue::Neutral);
                div()
                    .debug_selector({
                        let mode = section.mode;
                        move || format!("{}-active", theme_section_selector(mode))
                    })
                    .flex_none()
                    .flex()
                    .items_center()
                    .h(px(20.0))
                    .px(px(6.0))
                    .rounded(px(4.0))
                    .bg(fill)
                    .type_style(Type::XSmallMedium)
                    .text_color(text)
                    .child("Active")
            });
            let heading = div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .min_h(px(20.0))
                .child(
                    div()
                        .type_style(Type::SmallMedium)
                        .text_color(if is_active { theme.text_loud } else { theme.form_text })
                        .child(section.title()),
                )
                .children(badge);
            let picked = kept.slot(section.mode);
            let grid = div()
                .relative()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(THEME_CARD_GAP))
                // Room for the picked card's glow and the focus bands.
                .p(px(4.0))
                .when(n == 0, |d| {
                    let width = width.clone();
                    d.child(
                        canvas(move |bounds, _, _| width.set(f32::from(bounds.size.width) - 8.0), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                })
                .children(section.cards.iter().map(|card| {
                    let id = CardId::new(section.mode, card.choice);
                    let at_cursor = focused && cursor == Some(id);
                    theme_card(card, id, card.choice == picked, at_cursor, theme).when(!unread, |d| {
                        d.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                            if *hovered {
                                this.hover_theme(id, cx);
                            }
                        }))
                        .on_click(cx.listener(move |this, _, window, cx| this.pick_theme(id, window, cx)))
                    })
                }));
            let selector = theme_section_selector(section.mode);
            div()
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector.clone())
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(heading)
                .child(grid)
        });
        let galleries: Vec<_> = galleries.collect();
        let gallery = div()
            .id("settings-theme-gallery")
            .debug_selector(|| "settings-theme-gallery".into())
            .w_full()
            .flex()
            .flex_col()
            .gap(px(20.0))
            .children(galleries)
            .when(!unread, |d| {
                d.track_focus(self.gallery_focus())
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        if !*hovered {
                            this.end_theme_preview(cx);
                        }
                    }))
                    .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                        if this.gallery_key(&e.keystroke.key, window, cx) {
                            cx.stop_propagation();
                        }
                    }))
            })
            .when(unread, |d| d.opacity(UNREAD_OPACITY));
        let notice = resolved
            .notice
            .map(|n| ui::callout("settings-theme-notice", CalloutTone::Warning, n.message(), theme));
        let parts = div()
            .flex()
            .flex_col()
            .gap(px(THEME_PARTS_GAP))
            .child(switcher)
            .children(notice)
            .child(gallery);
        let section = ui::section("settings-appearance-theme", theme)
            .title("Theme")
            .description(THEME_DESCRIPTION)
            .child(parts);
        if crate::app::running_cli(cx).is_some() {
            section.footnote(TUI_THEME_FOOTNOTE)
        } else {
            section
        }
    }

    /// App icon: its heading and description styled as Theme's, then a tile
    /// per icon on the page, the one picked ringed.
    fn render_app_icon(&self, unread: bool, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let shown_icon = self.app_icon.unwrap_or_default();
        let tiles = controls::icon_choices().children(AppIcon::ALL.map(|icon| {
            controls::icon_choice(
                app_icon_selector(icon),
                app_icon::tile_image(icon),
                tile_name(icon.label()),
                icon == shown_icon,
                theme,
            )
            .when(!unread, |d| d.on_click(cx.listener(move |this, _, _, cx| this.set_app_icon(icon, cx))))
        }));
        let tiles = tiles
            .debug_selector(|| "settings-appearance-app-icon-tiles".into())
            .when(unread, |d| d.opacity(UNREAD_OPACITY));
        ui::section("settings-appearance-app-icon", theme)
            .title("App icon")
            .description(APP_ICON_DESCRIPTION)
            .child(tiles)
    }
}

/// A palette color as gpui's.
fn rgb(c: Rgb) -> gpui::Hsla {
    gpui::rgb(u32::from_be_bytes([0, c.r, c.g, c.b])).into()
}

/// A card's preview, drawn from its palette alone: a narrow sidebar down
/// the left edge in the theme's sidebar color (a few item lines, one
/// highlighted in its selection color), and beside it the background with a
/// title line and a body line in the foreground colors, a selection band,
/// the accent chip and five ANSI hues.
pub fn theme_preview(p: &Preview) -> Div {
    let line = |width: f32, height: f32, color: Rgb| {
        div().flex_none().w(relative(width)).h(px(height)).rounded(px(height / 2.0)).bg(rgb(color))
    };
    let item = |width: f32, lit: bool| {
        let color = if lit { p.title } else { p.sidebar_item };
        div()
            .flex()
            .items_center()
            .h(px(9.0))
            .px(px(3.0))
            .rounded(px(2.0))
            .when(lit, |d| d.bg(rgb(p.selection)))
            .child(line(width, 3.0, color))
    };
    let sidebar = div()
        .debug_selector(|| "theme-preview-sidebar".into())
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(PREVIEW_SIDEBAR_GAP))
        .w(px(PREVIEW_SIDEBAR_W))
        .px(px(3.0))
        .py(px(PREVIEW_PAD_Y))
        .rounded_l(px(PREVIEW_RADIUS))
        // As far from the background as the app would put it.
        .bg(rgb(surface::set_apart(p.sidebar, p.background, surface::MIN_STEP)))
        .child(item(0.8, false))
        .child(item(0.65, true))
        .child(item(0.75, false))
        .child(item(0.55, false));
    let content = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap(px(PREVIEW_CONTENT_GAP))
        .px(px(10.0))
        .py(px(PREVIEW_PAD_Y))
        .child(line(0.55, 6.0, p.title))
        .child(line(0.8, 4.0, p.body))
        .child(
            div()
                .flex()
                .items_center()
                .h(px(14.0))
                .px(px(6.0))
                .rounded(px(3.0))
                .bg(rgb(p.selection))
                .child(line(0.6, 4.0, p.body)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .pt(px(2.0))
                .child(div().w(px(22.0)).h(px(10.0)).rounded(px(5.0)).bg(rgb(p.accent)))
                .child(
                    div()
                        .flex()
                        .gap(px(3.0))
                        .children(p.hues.map(|h| div().size(px(7.0)).rounded_full().bg(rgb(h)))),
                ),
        );
    div()
        .flex()
        .flex_row()
        .w_full()
        .rounded(px(PREVIEW_RADIUS))
        .overflow_hidden()
        .bg(rgb(p.background))
        .child(sidebar)
        .child(content)
}

/// One theme's card: the preview in the icon tiles' well (picked, ringed in
/// `check_fill` with its glow, as a picked icon tile; under the keyboard's
/// cursor, the focus bands), then the name (Small, `text_loud` when
/// picked).
fn theme_card(card: &Card, id: CardId, picked: bool, at_cursor: bool, theme: &Theme) -> Stateful<Div> {
    let id = theme_card_selector(id);
    let selector = id.clone();
    let well = div()
        .id(SharedString::from(format!("{id}-well")))
        .relative()
        .p(px(THEME_CARD_PAD))
        .rounded(px(THEME_CARD_RADIUS))
        .bg(theme.search);
    let clear = theme.background_hover.opacity(0.0);
    let well = motion::fill_layer(
        well,
        SharedString::from(id.clone()),
        px(THEME_CARD_RADIUS),
        [clear, theme.background_hover, theme.background_active],
    )
    .child(theme_preview(&card.preview))
    .when(picked, |d| {
        d.child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .rounded(px(THEME_CARD_RADIUS))
                .border(px(2.0))
                .border_color(theme.check_fill),
        )
        .child(
            div()
                .absolute()
                .top(px(-PICKED_GLOW))
                .left(px(-PICKED_GLOW))
                .right(px(-PICKED_GLOW))
                .bottom(px(-PICKED_GLOW))
                .rounded(px(THEME_CARD_RADIUS + PICKED_GLOW))
                .border(px(PICKED_GLOW))
                .border_color(theme.check_glow),
        )
    })
    .when(at_cursor && !picked, |d| d.children(style::focus_bands(THEME_CARD_RADIUS, theme)));
    let name = div()
        .min_w_0()
        .min_h(px(20.0))
        .truncate()
        .type_style(Type::Small)
        .text_color(if picked { theme.text_loud } else { theme.form_text })
        .child(card.name);
    div()
        .id(SharedString::from(id))
        .debug_selector(move || selector.clone())
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(8.0))
        .w(px(THEME_CARD_W))
        .cursor_pointer()
        .child(well)
        .child(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_names_its_parts() {
        assert_eq!(mode_selector(ThemePreference::Auto), "settings-theme-Auto");
        assert_eq!(
            theme_card_selector(CardId::new(Appearance::Dark, shelbi_app::theme::ThemeChoice::Roadster)),
            "settings-theme-card-dark-roadster"
        );
        assert_eq!(shelbi_app::settings::theme_gallery::section_title(Appearance::Light), "Light mode theme");
    }
}
