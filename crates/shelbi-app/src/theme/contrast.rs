//! The contrast pass: move what's drawn in front until every pairing reads.
//!
//! A client lists what it draws on what ([`Contrast::pairings`]) and how to
//! move one role ([`Contrast::map_role`]); [`meet_contrast`] then moves each
//! role that falls short just far enough. It's client-neutral so either
//! client runs it on its final colors: the desktop on its palette (with its
//! own pairings), the TUI on the shared tokens ([`Theme`]'s pairings, here),
//! and again after it has quantized them to 256 colors.

use super::{Rgb, Rgba, Swatch, Theme};

/// WCAG AA for text.
pub const AA: f64 = 4.5;
/// WCAG 1.4.11 for icons, focus rings and a field's edge.
pub const NON_TEXT: f64 = 3.0;

/// One color drawn on another, and the ratio it must reach.
#[derive(Debug, Clone, PartialEq)]
pub struct Pairing {
    /// `fg on bg`, for messages.
    pub what: String,
    /// The role drawn in front: what [`meet_contrast`] moves.
    pub role: String,
    pub fg: Rgba,
    /// Opaque: the background flattened onto what it sits on.
    pub bg: Rgb,
    pub min: f64,
}

impl Pairing {
    /// The contrast `fg` reaches on `bg`.
    pub fn ratio(&self) -> f64 {
        self.fg.over(self.bg).contrast_ratio(self.bg)
    }
}

/// Colors a contrast pass can move: a client's palette.
pub trait Contrast: Sized {
    /// Every pairing drawn.
    fn pairings(&self) -> Vec<Pairing>;
    /// This palette with the role `role` replaced by `f` of it.
    fn map_role(self, role: &str, f: impl Fn(Rgba) -> Rgba) -> Self;
}

/// Move every role drawn in front (text, icons, edges, rings) that falls
/// short of a pairing's minimum just far enough to meet it: toward white
/// when it is lighter than what it sits on, toward black when darker (or the
/// other way when that end can't reach it), its alpha toward opaque as it
/// goes. Surfaces and fills never move, so a palette's backgrounds stay its
/// own. Repeats until nothing falls short, since a role moved for one
/// background can be a background itself (a checked box under its mark).
pub fn meet_contrast<T: Contrast>(mut colors: T) -> T {
    for _ in 0..32 {
        let short: Vec<_> = colors.pairings().into_iter().filter(|x| x.ratio() < x.min).collect();
        if short.is_empty() {
            break;
        }
        for x in short {
            colors = colors.map_role(&x.role, |c| raise(c, x.bg, x.min));
        }
    }
    colors
}

/// `c` moved the least distance that reaches `min` (with a small margin
/// over rounding) on the opaque `bg`.
pub fn raise(c: Rgba, bg: Rgb, min: f64) -> Rgba {
    let target = min + 0.02;
    let passes = |c: Rgba| c.over(bg).contrast_ratio(bg) >= target;
    if passes(c) {
        return c;
    }
    let (white, black) = (Rgb::hex(0xffffff), Rgb::hex(0x000000));
    let lighter = c.over(bg).relative_luminance() >= bg.relative_luminance();
    let ends = if lighter { [white, black] } else { [black, white] };
    for end in ends {
        for step in 1..=200u16 {
            let t = f32::from(step) / 200.0;
            let a = f32::from(c.a) + (255.0 - f32::from(c.a)) * t;
            let moved = Rgba {
                rgb: c.rgb.lerp(end, t),
                a: a.round() as u8,
            };
            if passes(moved) {
                return moved;
            }
        }
    }
    c
}

/// Tokens drawn as text on the background and the canvas.
const TEXT_TOKENS: &[&str] = &[
    "foreground",
    "gray",
    "white",
    "muted",
    "cyan",
    "green",
    "red",
    "yellow",
    "divider_active",
    "error_marker",
    "ansi_white",
    "ansi_gray",
    "ansi_dark_gray",
    "ansi_red",
    "ansi_light_red",
    "ansi_green",
    "ansi_yellow",
    "ansi_blue",
    "ansi_magenta",
    "ansi_cyan",
];

/// What the clients draw on what, by token: `(fg, [bg...], min)`.
const TOKEN_PAIRINGS: &[(&str, &[&str], f64)] = &[
    ("workflow_badge_fg", &["workflow_badge_bg"], AA),
    ("code_fg", &["code_bg"], AA),
    // A selected or hovered row, a field in any state, a dialog's controls.
    (
        "white",
        &[
            "selection", "search", "button_hover", "input", "input_focus", "input_invalid", "input_disabled",
            "row_hover", "dialog", "dialog_control", "segment", "input_well", "button", "button_lit",
        ],
        AA,
    ),
    (
        "foreground",
        &[
            "selection", "search", "button_hover", "input", "input_focus", "input_invalid", "input_disabled",
            "row_hover", "dialog", "dialog_control", "segment", "input_well",
        ],
        AA,
    ),
    (
        "gray",
        &[
            "selection", "search", "button_hover", "input", "input_focus", "input_invalid", "input_disabled",
            "row_hover", "dialog", "dialog_control", "segment",
        ],
        AA,
    ),
    // A placeholder, a read-only field's text, a hovered row's muted cells.
    ("muted", &["row_hover", "input_well", "input", "input_disabled", "dialog_control", "dialog"], NON_TEXT),
    // Buttons' labels.
    ("button_primary_text", &["button_primary", "button_primary_lit"], AA),
    ("button_danger_text", &["button_danger", "button_danger_lit"], AA),
    ("button_focus_text", &["button_focus", "button_danger_focus"], AA),
    // Contact Us's badges.
    ("primary_label", &["primary"], AA),
    ("ansi_magenta", &["magenta_tint"], NON_TEXT),
    // Text on a saturated fill.
    ("on_color", &["zen", "error_button", "error_button_hover", "notice", "ansi_red", "ansi_green", "green"], AA),
    ("ansi_gray", &["status_bar"], AA),
];

impl Contrast for Theme {
    fn pairings(&self) -> Vec<Pairing> {
        let tokens = self.tokens();
        let get = |name: &str| {
            tokens
                .iter()
                .find(|(n, _)| *n == name)
                .unwrap_or_else(|| panic!("no token {name}"))
                .1
                .rgb
        };
        let mut out = Vec::new();
        let mut check = |fg: &str, bg: &str, min: f64| {
            out.push(Pairing {
                what: format!("{fg} on {bg}"),
                role: fg.to_string(),
                fg: Rgba::opaque(get(fg)),
                bg: get(bg),
                min,
            });
        };
        for fg in TEXT_TOKENS {
            check(fg, "background", AA);
            check(fg, "canvas", AA);
        }
        for (fg, bgs, min) in TOKEN_PAIRINGS {
            for bg in *bgs {
                check(fg, bg, *min);
            }
        }
        out
    }

    /// Replace the token `role`. A moved token loses its terminal slot: it
    /// is an exact color now.
    fn map_role(self, role: &str, f: impl Fn(Rgba) -> Rgba) -> Self {
        self.map_named(|name, s: Swatch| {
            if name != role {
                return s;
            }
            let moved = f(Rgba::opaque(s.rgb));
            if moved == Rgba::opaque(s.rgb) {
                s
            } else {
                Swatch::from_rgb(moved.rgb)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Appearance;

    #[test]
    fn raise_moves_the_least_distance_that_passes() {
        let bg = Rgb::hex(0x1a1b26);
        let fg = Rgba::hex(0x414868);
        let moved = raise(fg, bg, AA);
        assert!(moved.over(bg).contrast_ratio(bg) >= AA);
        assert!(moved.rgb.relative_luminance() > fg.rgb.relative_luminance(), "lighter on a dark background");
        // One step less wouldn't pass.
        let back = fg.rgb.lerp(Rgb::hex(0xffffff), 0.0);
        assert!(back.contrast_ratio(bg) < AA);
        // A passing color stays.
        assert_eq!(raise(Rgba::hex(0xffffff), bg, AA), Rgba::hex(0xffffff));
        // On a light background, toward black; a translucent one turns opaque as it goes.
        let light = Rgb::hex(0xffffff);
        let tint = Rgba::hex(0xaaaaaa).alpha(50);
        let moved = raise(tint, light, NON_TEXT);
        assert!(moved.a > tint.a && moved.over(light).contrast_ratio(light) >= NON_TEXT);
    }

    /// Roadster is designed to its pairings, so the pass leaves it be.
    /// Roadster Dark leaves its background and its saturated fills to the
    /// terminal, so it is held to the background only.
    #[test]
    fn roadster_meets_its_pairings_as_designed() {
        for theme in [Theme::dark(), Theme::light()] {
            let dark = theme.appearance == Appearance::Dark;
            for x in theme.pairings() {
                if dark && (x.what.ends_with(" on canvas") || x.role == "on_color") {
                    continue;
                }
                assert!(x.ratio() >= x.min, "{:?}: {} {:.2} < {}", theme.appearance, x.what, x.ratio(), x.min);
            }
        }
        assert_eq!(meet_contrast(Theme::light()), Theme::light());
    }

    #[test]
    fn map_role_moves_one_token_and_drops_its_terminal_slot() {
        let t = Theme::dark();
        let moved = t.map_role("divider_active", |_| Rgba::hex(0x123456));
        assert_eq!(moved.divider_active, Swatch::rgb(0x123456));
        assert_eq!(moved.ansi_cyan, t.ansi_cyan);
        let same = t.map_role("divider_active", |c| c);
        assert_eq!(same.divider_active, t.divider_active, "an unmoved token keeps its slot");
    }

    #[test]
    fn every_pairing_names_a_token() {
        let t = Theme::light();
        let names: Vec<_> = t.tokens().into_iter().map(|(n, _)| n).collect();
        for x in t.pairings() {
            assert!(names.contains(&x.role.as_str()), "{}", x.what);
        }
    }
}
