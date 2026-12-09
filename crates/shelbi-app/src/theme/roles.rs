//! The role mapping: a palette ([`ThemeColors`]) onto the roles both
//! clients paint.
//!
//! [`derive`] is the one place the rules live (`desktop/docs/theme.md`,
//! "The mapping"). Its [`Roles`] keep their alpha, so the desktop lays its
//! fills and tints over its window's glass; the desktop's palette takes
//! every role it shares from them and derives the few it adds (shadows) on
//! top. [`Theme::from_roles`] flattens them onto the shared tokens the TUI
//! paints, and [`Theme::from_colors`] is that with the contrast pass
//! ([`super::meet_contrast`]) run on the result.

use super::{contrast, Appearance, Rgb, Rgba, Swatch, TerminalColors, Theme, ThemeColors};

/// A fill at rest, under the pointer and pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fills {
    pub rest: Rgba,
    pub hover: Rgba,
    pub active: Rgba,
}

/// Every role a palette derives, before a client's contrast pass. Surfaces,
/// text and hues are opaque; fills, tints, rules and glows are translucent
/// (a hue or the neutral gray at an opacity), so they work over any surface
/// and over the desktop's glass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Roles {
    pub mode: Appearance,

    // ---- Surfaces (opaque) -------------------------------------------------
    /// The main area: the palette's `background`.
    pub canvas: Rgba,
    /// The leading column: `dark_background`.
    pub sidebar: Rgba,
    /// A card, and a textbox's well: `darker_background` in Dark, the canvas
    /// in Light.
    pub card: Rgba,
    /// A raised surface (a dialog, a popover): `lighter_background` in Dark,
    /// `dark_background` in Light.
    pub raised: Rgba,
    /// Inline code's background: `darker_background` in Dark,
    /// `dark_background` in Light.
    pub code_bg: Rgba,
    /// A card's workflow badge: `lighter_background` in Dark,
    /// `darker_background` in Light.
    pub workflow_badge: Rgba,

    // ---- Neutral fills (the secondary-text gray as a tint) ----------------
    /// A button, a hovered or selected row: Dark 18 / 28 / 40%, Light 12 /
    /// 22 / 32%.
    pub neutral: Fills,
    /// The toolbar band: 10% / 8%.
    pub toolbar: Rgba,
    /// The search box and a search match: 25% / 16%.
    pub search: Rgba,
    /// A raised card's ring: 10% / 6%.
    pub ring: Rgba,
    /// A rule: 10%.
    pub divider: Rgba,
    /// A stronger rule: 20%.
    pub divider_strong: Rgba,
    /// A text field's edge: 30% / 50%.
    pub input_border: Rgba,
    /// A checkbox's edge: 20% / 50%.
    pub check_border: Rgba,
    /// The palette's `selection`, as the least opaque tint that paints it
    /// over the canvas.
    pub selection: Rgba,

    // ---- Text (opaque) -------------------------------------------------------
    /// Titles: `bright_foreground`.
    pub text_loud: Rgba,
    /// Body text: `foreground`.
    pub foreground: Rgba,
    /// Secondary text and icons: halfway from `dark_foreground` to
    /// `foreground`. Also the hue of every neutral fill.
    pub gray: Rgba,
    /// Quiet text: `dark_foreground`.
    pub muted: Rgba,
    /// A button's icon: three quarters of the way from `dark_foreground` to
    /// `foreground`.
    pub button_icon: Rgba,

    // ---- Hues (opaque) ------------------------------------------------------
    pub accent: Rgba,
    pub red: Rgba,
    pub yellow: Rgba,
    pub green: Rgba,
    pub blue: Rgba,
    pub magenta: Rgba,
    pub cyan: Rgba,
    /// A hued button's fills, lighter than the neutral ones so its label (its
    /// own hue) can reach AA on them: Dark 14 / 20 / 26%, Light 10 / 16 /
    /// 22%.
    pub accent_fill: Fills,
    pub green_fill: Fills,
    pub red_fill: Fills,
    /// A chip's tint: its hue at the neutral rest opacity.
    pub green_tint: Rgba,
    pub yellow_tint: Rgba,
    pub cyan_tint: Rgba,
    pub blue_tint: Rgba,
    pub magenta_tint: Rgba,
    pub red_tint: Rgba,

    // ---- Glows, highlights, edges ------------------------------------------
    /// The focus ring's glow (and a checked box's): the accent at 20%.
    pub focus_glow: Rgba,
    /// A Success control's focus glow: green at 20% / 15%.
    pub success_focus_glow: Rgba,
    /// A Danger control's focus glow: red at 25% / 10%.
    pub danger_focus_glow: Rgba,
    /// The current search match: yellow at 40%.
    pub search_current: Rgba,
    /// A floating pane's edge and a keycap's: `darker_background` at 55% in
    /// Dark, `dark_foreground` at 60% in Light.
    pub edge: Rgba,
    /// The scrim behind a sheet: `darker_background` at 35% in Dark,
    /// `foreground` at 40% in Light.
    pub scrim: Rgba,
}

/// Every role from a palette's colors, by the rules `desktop/docs/theme.md`
/// records ("The mapping"):
///
/// - Surfaces are the palette's backgrounds (see each [`Roles`] field).
/// - The neutral fills (buttons, hovered and selected rows, the search box,
///   the toolbar band, dividers and edges) are the secondary-text gray as a
///   tint, as Roadster's are its icon slate, at Roadster's opacities, so
///   they work over any of the surfaces and over the desktop's glass.
/// - The palette's `selection` becomes the tint that paints it over the
///   background, so a translucent window still shows through it.
/// - Text: titles `bright_foreground`, body `foreground`, quiet text
///   `dark_foreground`, secondary text and icons halfway between the two.
/// - The accent and the hues keep their meanings (green success, yellow
///   warning, blue info, red errors); each tinted fill is its hue at the
///   neutral fill's opacities, a hued button's a little lighter.
/// - The scrim is `darker_background` (Dark) or `foreground` (Light).
pub fn derive(c: &ThemeColors) -> Roles {
    let dark = c.mode == Appearance::Dark;
    let o = Rgba::opaque;
    let at = |rgb: Rgb, percent: u8| o(rgb).alpha(percent);
    let (rest, hover, active) = if dark { (18, 28, 40) } else { (12, 22, 32) };
    let gray = c.dark_foreground.lerp(c.foreground, 0.5);
    let neutral = gray;
    let (hue_rest, hue_hover, hue_active) = if dark { (14, 20, 26) } else { (10, 16, 22) };
    let fills = |hue: Rgb| Fills {
        rest: at(hue, hue_rest),
        hover: at(hue, hue_hover),
        active: at(hue, hue_active),
    };
    let tint = |hue: Rgb| at(hue, rest);
    Roles {
        mode: c.mode,
        canvas: o(c.background),
        sidebar: o(c.dark_background),
        card: if dark { o(c.darker_background) } else { o(c.background) },
        raised: if dark { o(c.lighter_background) } else { o(c.dark_background) },
        code_bg: if dark { o(c.darker_background) } else { o(c.dark_background) },
        workflow_badge: if dark { o(c.lighter_background) } else { o(c.darker_background) },

        neutral: Fills {
            rest: at(neutral, rest),
            hover: at(neutral, hover),
            active: at(neutral, active),
        },
        toolbar: at(neutral, if dark { 10 } else { 8 }),
        search: at(neutral, if dark { 25 } else { 16 }),
        ring: at(neutral, if dark { 10 } else { 6 }),
        divider: at(neutral, 10),
        divider_strong: at(neutral, 20),
        input_border: at(neutral, if dark { 30 } else { 50 }),
        check_border: at(neutral, if dark { 20 } else { 50 }),
        selection: tint_over(c.selection, c.background),

        text_loud: o(c.bright_foreground),
        foreground: o(c.foreground),
        gray: o(gray),
        muted: o(c.dark_foreground),
        button_icon: o(c.dark_foreground.lerp(c.foreground, 0.75)),

        accent: o(c.accent),
        red: o(c.red),
        yellow: o(c.yellow),
        green: o(c.green),
        blue: o(c.blue),
        magenta: o(c.magenta),
        cyan: o(c.cyan),
        accent_fill: fills(c.accent),
        green_fill: fills(c.green),
        red_fill: fills(c.red),
        green_tint: tint(c.green),
        yellow_tint: tint(c.yellow),
        cyan_tint: tint(c.cyan),
        blue_tint: tint(c.blue),
        magenta_tint: tint(c.magenta),
        red_tint: tint(c.red),

        focus_glow: at(c.accent, 20),
        success_focus_glow: at(c.green, if dark { 20 } else { 15 }),
        danger_focus_glow: at(c.red, if dark { 25 } else { 10 }),
        search_current: at(c.yellow, 40),
        edge: if dark { at(c.darker_background, 55) } else { at(c.dark_foreground, 60) },
        scrim: if dark { at(c.darker_background, 35) } else { at(c.foreground, 40) },
    }
}

impl Roles {
    /// Every role as `(name, value)`, in declaration order. Exhaustive by
    /// construction: a new field won't compile until it's listed.
    pub fn named(&self) -> Vec<(&'static str, Rgba)> {
        let Roles {
            mode: _,
            canvas,
            sidebar,
            card,
            raised,
            code_bg,
            workflow_badge,
            neutral,
            toolbar,
            search,
            ring,
            divider,
            divider_strong,
            input_border,
            check_border,
            selection,
            text_loud,
            foreground,
            gray,
            muted,
            button_icon,
            accent,
            red,
            yellow,
            green,
            blue,
            magenta,
            cyan,
            accent_fill,
            green_fill,
            red_fill,
            green_tint,
            yellow_tint,
            cyan_tint,
            blue_tint,
            magenta_tint,
            red_tint,
            focus_glow,
            success_focus_glow,
            danger_focus_glow,
            search_current,
            edge,
            scrim,
        } = *self;
        let mut out = vec![
            ("canvas", canvas),
            ("sidebar", sidebar),
            ("card", card),
            ("raised", raised),
            ("code_bg", code_bg),
            ("workflow_badge", workflow_badge),
        ];
        let mut push_fills = |name: [&'static str; 3], f: Fills| {
            out.extend([(name[0], f.rest), (name[1], f.hover), (name[2], f.active)]);
        };
        push_fills(["neutral.rest", "neutral.hover", "neutral.active"], neutral);
        push_fills(["accent_fill.rest", "accent_fill.hover", "accent_fill.active"], accent_fill);
        push_fills(["green_fill.rest", "green_fill.hover", "green_fill.active"], green_fill);
        push_fills(["red_fill.rest", "red_fill.hover", "red_fill.active"], red_fill);
        out.extend([
            ("toolbar", toolbar),
            ("search", search),
            ("ring", ring),
            ("divider", divider),
            ("divider_strong", divider_strong),
            ("input_border", input_border),
            ("check_border", check_border),
            ("selection", selection),
            ("text_loud", text_loud),
            ("foreground", foreground),
            ("gray", gray),
            ("muted", muted),
            ("button_icon", button_icon),
            ("accent", accent),
            ("red", red),
            ("yellow", yellow),
            ("green", green),
            ("blue", blue),
            ("magenta", magenta),
            ("cyan", cyan),
            ("green_tint", green_tint),
            ("yellow_tint", yellow_tint),
            ("cyan_tint", cyan_tint),
            ("blue_tint", blue_tint),
            ("magenta_tint", magenta_tint),
            ("red_tint", red_tint),
            ("focus_glow", focus_glow),
            ("success_focus_glow", success_focus_glow),
            ("danger_focus_glow", danger_focus_glow),
            ("search_current", search_current),
            ("edge", edge),
            ("scrim", scrim),
        ]);
        out
    }
}

/// The least opaque tint that paints `solid` over `under` (the inverse of
/// [`Rgba::over`]): per channel the alpha that reaches it with the tint at 0
/// or 255, the largest of the three.
pub fn tint_over(solid: Rgb, under: Rgb) -> Rgba {
    let need = |f: u8, u: u8| -> f32 {
        let (f, u) = (f32::from(f), f32::from(u));
        if f > u {
            (f - u) / (255.0 - u)
        } else if f < u {
            (u - f) / u
        } else {
            0.0
        }
    };
    let a = need(solid.r, under.r)
        .max(need(solid.g, under.g))
        .max(need(solid.b, under.b))
        .clamp(0.0, 1.0);
    if a <= f32::EPSILON {
        return Rgba { rgb: solid, a: 0 };
    }
    let channel = |f: u8, u: u8| {
        let (f, u) = (f32::from(f), f32::from(u));
        (u + (f - u) / a).round().clamp(0.0, 255.0) as u8
    };
    Rgba {
        rgb: Rgb::new(channel(solid.r, under.r), channel(solid.g, under.g), channel(solid.b, under.b)),
        a: (a * 255.0).round() as u8,
    }
}

/// Roadster's never-drawn inline-image marker ([`Theme::image_sentinel`]),
/// kept by every palette: it only has to differ from every other cell's
/// underline color.
const IMAGE_SENTINEL: u32 = 0x5f005f;

impl Theme {
    /// The shared tokens for a palette: [`derive`] flattened onto them
    /// ([`Theme::from_roles`]), then the contrast pass
    /// ([`super::meet_contrast`]) over every pairing the clients draw
    /// ([`Theme::pairings`](super::Contrast::pairings)).
    pub fn from_colors(c: &ThemeColors) -> Self {
        contrast::meet_contrast(Self::from_roles(&derive(c), &TerminalColors::from_colors(c)))
    }

    /// The shared tokens for `roles`, before the contrast pass. Every token
    /// is an exact RGB (no terminal slot): translucent roles are flattened
    /// onto the surface the token is drawn on (the canvas unless its doc
    /// says otherwise). The `ansi_*` tokens are the palette's terminal
    /// colors ([`TerminalColors`]), as the TUI's dark tokens are the
    /// terminal's own slots.
    ///
    /// Fills that carry text in the canvas's color ([`Theme::on_color`] on
    /// the Zen band, the unread-errors button and the notice band; a focused
    /// button's label) are their hue moved, if it must be, until the canvas
    /// reads on it ([`contrast::raise`]), as a palette's own selected items
    /// read. The contrast pass never moves a fill, so it happens here.
    pub fn from_roles(r: &Roles, term: &TerminalColors) -> Self {
        let canvas = r.canvas.rgb;
        let raised = r.raised.rgb;
        let flat = |c: Rgba| Swatch::from_rgb(c.over(canvas));
        let on_raised = |c: Rgba| Swatch::from_rgb(c.over(raised));
        let solid = |c: Rgba| Swatch::from_rgb(c.rgb);
        let ansi = |i: usize| Swatch::from_rgb(term.ansi[i]);
        let carries_canvas = |c: Rgba| contrast::raise(c, canvas, contrast::AA).rgb;
        let error_button = carries_canvas(r.red);
        Theme {
            appearance: r.mode,
            background: solid(r.sidebar),
            canvas: solid(r.canvas),
            foreground: solid(r.foreground),
            gray: solid(r.gray),
            white: solid(r.text_loud),
            muted: solid(r.muted),
            cyan: solid(r.accent),
            green: solid(r.green),
            red: solid(r.red),
            yellow: solid(r.yellow),
            selection: flat(r.selection),
            search: flat(r.search),
            input: flat(r.search),
            input_focus: flat(r.accent_fill.rest),
            input_invalid: flat(r.red_fill.rest),
            input_disabled: flat(r.toolbar),
            table_rule: flat(r.input_border),
            row_hover: flat(r.neutral.rest),
            dialog: solid(r.raised),
            dialog_control: on_raised(r.neutral.rest),
            segment: solid(r.canvas),
            primary: on_raised(r.accent_fill.rest),
            primary_label: solid(r.accent),
            magenta_tint: on_raised(r.magenta_tint),
            input_well: solid(r.card),
            button: flat(r.neutral.rest),
            button_lit: flat(r.neutral.hover),
            button_primary: flat(r.accent_fill.rest),
            button_primary_lit: flat(r.accent_fill.hover),
            button_primary_text: solid(r.accent),
            button_danger: flat(r.red_fill.rest),
            button_danger_lit: flat(r.red_fill.hover),
            button_danger_text: solid(r.red),
            button_focus: Swatch::from_rgb(carries_canvas(r.accent)),
            button_danger_focus: Swatch::from_rgb(error_button),
            button_focus_text: solid(r.canvas),
            divider: flat(r.divider_strong),
            zen: Swatch::from_rgb(carries_canvas(r.green)),

            divider_active: solid(r.accent),
            workflow_badge_bg: solid(r.workflow_badge),
            workflow_badge_fg: solid(r.foreground),
            on_color: solid(r.canvas),
            button_hover: flat(r.neutral.hover),
            error_button: Swatch::from_rgb(error_button),
            error_button_hover: Swatch::from_rgb(error_button.lerp(r.text_loud.rgb, 0.15)),
            error_marker: solid(r.red),
            notice: Swatch::from_rgb(carries_canvas(r.yellow)),
            status_bar: flat(r.toolbar),
            code_bg: solid(r.code_bg),
            code_fg: solid(r.foreground),
            pulse_trough: Swatch::from_rgb(r.green.alpha(10).over(r.search.over(canvas))),
            pulse_peak: solid(r.green),
            image_sentinel: Swatch::rgb(IMAGE_SENTINEL),

            ansi_white: ansi(15),
            ansi_gray: ansi(7),
            ansi_dark_gray: ansi(8),
            ansi_red: ansi(1),
            ansi_light_red: ansi(9),
            ansi_green: ansi(2),
            ansi_yellow: ansi(3),
            ansi_blue: ansi(4),
            ansi_magenta: ansi(5),
            ansi_cyan: ansi(6),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::catalog;

    #[test]
    fn surfaces_text_and_hues_come_from_the_palette() {
        let c = catalog::palette("tokyo-night").unwrap().colors();
        let r = derive(&c);
        assert_eq!(r.canvas, Rgba::opaque(c.background));
        assert_eq!(r.sidebar, Rgba::opaque(c.dark_background));
        assert_eq!(r.card, Rgba::opaque(c.darker_background), "Dark: a card is the darker background");
        assert_eq!(r.raised, Rgba::opaque(c.lighter_background));
        assert_eq!(r.text_loud.rgb, c.bright_foreground);
        assert_eq!(r.muted.rgb, c.dark_foreground);
        assert_eq!(r.gray.rgb, c.dark_foreground.lerp(c.foreground, 0.5));
        assert_eq!(r.accent.rgb, c.accent);
        // Neutral fills are the gray at Roadster's opacities.
        assert_eq!(r.neutral.rest, r.gray.alpha(18));
        assert_eq!(r.neutral.active, r.gray.alpha(40));
        assert_eq!(r.accent_fill.rest, r.accent.alpha(14));
        assert_eq!(r.red_tint, r.red.alpha(18));

        let latte = catalog::palette("catppuccin-latte").unwrap().colors();
        let l = derive(&latte);
        assert_eq!(l.card, l.canvas, "Light: a card is the canvas");
        assert_eq!(l.raised, Rgba::opaque(latte.dark_background));
        assert_eq!(l.neutral.hover, l.gray.alpha(22));
        assert_eq!(l.input_border, l.gray.alpha(50));
        assert_eq!(l.scrim, Rgba::opaque(latte.foreground).alpha(40));
    }

    #[test]
    fn selection_is_a_tint_that_paints_the_palettes_selection() {
        for p in catalog::PALETTES {
            let c = p.colors();
            let painted = tint_over(c.selection, c.background).over(c.background);
            for (a, b) in [(painted.r, c.selection.r), (painted.g, c.selection.g), (painted.b, c.selection.b)] {
                assert!(a.abs_diff(b) <= 1, "{}: {painted:?} vs {:?}", p.id, c.selection);
            }
        }
        assert_eq!(tint_over(Rgb::hex(0x202020), Rgb::hex(0x202020)).a, 0, "no tint for the same color");
    }

    #[test]
    fn named_lists_every_role_once() {
        let r = derive(&catalog::palette("nord").unwrap().colors());
        let names: Vec<_> = r.named().into_iter().map(|(n, _)| n).collect();
        let mut unique = names.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), names.len());
        assert_eq!(names.len(), 50);
    }

    #[test]
    fn tokens_are_exact_colors_from_the_roles() {
        let c = catalog::palette("gruvbox").unwrap().colors();
        let r = derive(&c);
        let t = Theme::from_roles(&r, &TerminalColors::from_colors(&c));
        for (name, s) in t.tokens() {
            assert_eq!(s.term, None, "{name} is an exact RGB");
        }
        assert_eq!(t.canvas.rgb, c.background);
        assert_eq!(t.background.rgb, c.dark_background);
        assert_eq!(t.button.rgb, r.neutral.rest.over(c.background));
        assert_eq!(t.dialog_control.rgb, r.neutral.rest.over(r.raised.rgb));
        assert_eq!(t.ansi_dark_gray.rgb, c.muted, "ANSI 8 is the palette's muted");
        assert_eq!(t.ansi_light_red.rgb, c.bright_red);
        assert_eq!(t.ansi_white.rgb, c.bright_foreground);
    }
}
