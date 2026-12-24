//! The colors a session's program is told it's drawn in: its default
//! foreground and background, which it asks for (OSC 10 / 11) to pick a light
//! or dark theme of its own.
//!
//! While a client shows a session, that client says ([`shelbi_client::colors`]),
//! from what it paints. Before any does, the session answers with
//! [`configured`]: what the desktop app would paint it in on this machine, so
//! an agent dispatched to a workspace nobody is looking at already matches
//! when its pane is opened.

use shelbi_proto::ClientColors;
use shelbi_state::{ThemeClient, ThemePreference, UserConfig};

use super::resolve::{resolve, setting, ClientTheme, Environment, Paint};
use super::{Appearance, Rgb, TerminalColors};

/// Roadster's terminal in the desktop app: its foreground, flattened onto its
/// canvas. The desktop derives them from its own palette, and a test there
/// holds the two together.
pub fn roadster(appearance: Appearance) -> ClientColors {
    match appearance {
        Appearance::Dark => report(Rgb::hex(0xd2d4d9), Rgb::hex(0x1e2330)),
        Appearance::Light => report(Rgb::hex(0x4e4f4f), Rgb::hex(0xffffff)),
    }
}

/// A foreground and background as the session protocol reports them.
pub fn report(foreground: Rgb, background: Rgb) -> ClientColors {
    let rgb = |c: Rgb| shelbi_proto::Rgb { r: c.r, g: c.g, b: c.b };
    ClientColors { foreground: rgb(foreground), background: rgb(background) }
}

/// A resolved theme's session colors.
pub fn painted(paint: Paint) -> ClientColors {
    match paint.colors() {
        Some(palette) => {
            let t = TerminalColors::from_colors(&palette);
            report(t.foreground, t.background)
        }
        None => roadster(paint.appearance()),
    }
}

/// The colors for a session launched on this machine with no client showing
/// it: `~/.shelbi/config.yaml`'s theme, with `auto` the system appearance.
pub fn configured() -> ClientColors {
    let cfg = shelbi_state::load_user_config().unwrap_or_default();
    in_config(&cfg, Environment::current(None).omarchy, shelbi_core::system_appearance::is_dark)
}

/// [`configured`] for `cfg`, on a machine with this Omarchy theme.
/// `system_is_dark` is asked only when the answer matters.
fn in_config(
    cfg: &UserConfig,
    omarchy: Option<super::ThemeColors>,
    system_is_dark: impl FnOnce() -> Option<bool>,
) -> ClientColors {
    // The desktop app's theme, unless only the TUI's was ever set.
    let tui_only = cfg.theme_keys(ThemeClient::Desktop).is_empty() && !cfg.theme_keys(ThemeClient::Tui).is_empty();
    let client = if tui_only { ThemeClient::Tui } else { ThemeClient::Desktop };
    let (theme, _) = ClientTheme::read(&setting(cfg, client));
    let system = match theme.mode_or_default(omarchy.is_some()) {
        ThemePreference::Light | ThemePreference::Dark => None,
        ThemePreference::Omarchy if omarchy.is_some() => None,
        ThemePreference::Auto | ThemePreference::Omarchy => system_is_dark(),
    };
    painted(resolve(theme, &Environment { omarchy, system_is_dark: system }).paint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::catalog;

    use shelbi_state::ThemeSetting;

    fn keys(mode: ThemePreference, light: Option<&str>, dark: Option<&str>) -> ThemeSetting {
        ThemeSetting {
            theme: None,
            appearance: Some(mode),
            light_theme: light.map(String::from),
            dark_theme: dark.map(String::from),
        }
    }

    fn mode(mode: ThemePreference) -> ThemeSetting {
        keys(mode, None, None)
    }

    fn cfg(tui: ThemeSetting, desktop: ThemeSetting) -> UserConfig {
        let mut cfg = UserConfig::default();
        cfg.set_theme_keys(ThemeClient::Tui, tui);
        cfg.set_theme_keys(ThemeClient::Desktop, desktop);
        cfg
    }

    fn colors(tui: ThemeSetting, desktop: ThemeSetting, system_is_dark: Option<bool>) -> ClientColors {
        in_config(&cfg(tui, desktop), None, || system_is_dark)
    }

    #[test]
    fn auto_is_the_system_appearances_theme() {
        let none = ThemeSetting::default;
        let auto = || mode(ThemePreference::Auto);
        assert_eq!(colors(none(), auto(), Some(false)), roadster(Appearance::Light));
        assert_eq!(colors(none(), auto(), Some(true)), roadster(Appearance::Dark));
        assert_eq!(colors(none(), auto(), None), roadster(Appearance::Dark), "no appearance to read");
        assert_eq!(colors(none(), none(), Some(false)), roadster(Appearance::Light), "unset is auto");

        let picked = || keys(ThemePreference::Auto, Some("catppuccin-latte"), Some("tokyo-night"));
        let palette = |id| painted(Paint::Palette(catalog::palette(id).unwrap()));
        assert_eq!(colors(none(), picked(), Some(false)), palette("catppuccin-latte"));
        assert_eq!(colors(none(), picked(), Some(true)), palette("tokyo-night"));
    }

    #[test]
    fn a_pinned_appearance_doesnt_ask_the_system() {
        for (pinned, want) in [(ThemePreference::Light, Appearance::Light), (ThemePreference::Dark, Appearance::Dark)] {
            let cfg = cfg(ThemeSetting::default(), mode(pinned));
            let got = in_config(&cfg, None, || panic!("{pinned:?} doesn't depend on the system"));
            assert_eq!(got, roadster(want));
        }
    }

    #[test]
    fn the_tuis_theme_counts_only_without_a_desktop_one() {
        let light = || mode(ThemePreference::Light);
        let dark = || mode(ThemePreference::Dark);
        assert_eq!(colors(light(), ThemeSetting::default(), Some(true)), roadster(Appearance::Light));
        assert_eq!(colors(dark(), light(), Some(true)), roadster(Appearance::Light));
    }

    #[test]
    fn omarchys_theme_wins_where_it_is_followed() {
        let nord = catalog::palette("nord").unwrap().colors();
        let got = in_config(&UserConfig::default(), Some(nord), || panic!("Omarchy says"));
        assert_eq!(got, painted(Paint::Omarchy(nord)));
    }

    /// What a program is told (light or dark) is the mode Shelbi files the
    /// theme under, for every theme it ships.
    #[test]
    fn every_theme_reads_as_its_own_mode() {
        for appearance in [Appearance::Light, Appearance::Dark] {
            assert_eq!(roadster(appearance).is_dark(), appearance == Appearance::Dark);
        }
        for p in catalog::PALETTES {
            assert_eq!(painted(Paint::Palette(p)).is_dark(), p.mode == Appearance::Dark, "{}", p.id);
        }
    }
}
