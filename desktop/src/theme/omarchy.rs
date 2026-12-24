//! The active Omarchy theme as the desktop's palette.
//!
//! The palette engine is shared with the TUI ([`shelbi_app::theme`]): the
//! `colors.toml` parser ([`ThemeColors`]), the role mapping
//! ([`shelbi_app::theme::derive`]), the contrast pass, the terminal's
//! colors and the reader of Omarchy's active theme
//! ([`shelbi_app::theme::omarchy`]). This module lays those over the
//! desktop's [`Palette`] and keeps what only the desktop does: its polling
//! loop and Omarchy's monospace font.
//!
//! While `desktop.theme` is `omarchy` (or unset on Omarchy), the desktop
//! paints from Omarchy's active `colors.toml`, and a catalog palette
//! ([`catalog_theme`]) goes the same way: [`derive`] takes every role of
//! [`Palette`] from the shared roles (the hover and pressed fills, the
//! borders and the tints Omarchy doesn't define, by the rules
//! `desktop/docs/theme.md` records),
//! and [`meet_contrast`] then moves any text, icon or edge that falls short
//! of the pairing rules `pairing_list` checks until it passes, so every
//! theme Omarchy ships reads as well as the built-in one. The terminal takes
//! the theme's own terminal colors, as Omarchy's Alacritty and Ghostty
//! templates lay them out ([`terminal`]).
//!
//! [`follow`] polls the file (a few cheap `stat`s four times a second) and
//! re-resolves the theme when it changes, so a switch recolors every window
//! within a second. It also follows Omarchy's monospace font
//! (`omarchy-font-set` rewrites fontconfig's `monospace` alias; [`font`]),
//! which the terminal uses unless `desktop.terminal_font_family` names one.
//!
//! Off Omarchy (no `current/theme/colors.toml`), there's nothing to follow:
//! `omarchy` falls back to Roadster.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use shelbi_app::theme::omarchy::{self as reader, signature, Signature, Watch, POLL};
use shelbi_app::theme::{Appearance, Contrast, Rgb, TerminalColors, ThemeColors};
use shelbi_term::render::Rgb as TermRgb;

use super::palette::{pairing_list, Palette, Rgba};
use super::TerminalPalette;

/// What the desktop paints from while it follows an Omarchy theme, or paints
/// a catalog palette: the palette ([`palette`]) and the terminal's colors
/// ([`terminal`]), derived from the theme's colors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SystemTheme {
    /// The palette it was derived from.
    pub colors: ThemeColors,
    pub palette: Palette,
    pub terminal: TerminalPalette,
}

impl SystemTheme {
    pub fn from_colors(colors: &ThemeColors) -> Self {
        let palette = palette(colors);
        Self {
            colors: *colors,
            palette,
            terminal: terminal(colors, &palette),
        }
    }
}

/// A catalog palette as the desktop paints it, derived once per thread and
/// kept: the Theme gallery previews one per hover or arrow, and the
/// contrast pass is the costly part.
pub fn catalog_theme(p: &'static shelbi_app::theme::PaletteTheme) -> SystemTheme {
    thread_local! {
        static DERIVED: RefCell<std::collections::HashMap<&'static str, SystemTheme>> =
            RefCell::new(std::collections::HashMap::new());
    }
    DERIVED.with(|d| *d.borrow_mut().entry(p.id).or_insert_with(|| SystemTheme::from_colors(&p.colors())))
}

/// The palette for an Omarchy theme: [`derive`], then [`meet_contrast`].
pub fn palette(colors: &ThemeColors) -> Palette {
    meet_contrast(derive(colors))
}

/// Every role from Omarchy's colors, before the contrast pass: the shared
/// roles ([`shelbi_app::theme::derive`], whose doc and
/// `desktop/docs/theme.md`, "Omarchy themes", give the rules), each on the
/// desktop role that paints it. The desktop's own additions:
///
/// - The neutral fills, as the shared roles' tints, work over any of the
///   surfaces and over the window's glass.
/// - A row is selected with the rest fill in Dark and Omarchy's selection
///   in Light.
/// - The accent is the selected nav icon, links, the focus ring, a checked
///   box, the Primary and Select buttons; the background reads on it
///   (`text_on_color`).
/// - Shadows keep the built-in values.
/// - The sidebar keeps a visible step from the canvas
///   ([`Palette::told_apart`]), since the two tell which region has the
///   focus; the near-black themes' own are closer than that.
pub fn derive(c: &ThemeColors) -> Palette {
    let dark = c.mode == Appearance::Dark;
    let builtin = Palette::for_appearance(c.mode);
    let r = shelbi_app::theme::derive(c);
    Palette {
        appearance: c.mode,
        canvas: r.canvas,
        sidebar: r.sidebar,
        card: r.card,
        raised: r.raised,
        well: r.canvas,
        toolbar: r.toolbar,
        textbox: r.card,

        background: r.neutral.rest,
        background_hover: r.neutral.hover,
        background_active: r.neutral.active,
        surface_depth_20: r.neutral.rest,
        select_fill: r.accent_fill.rest,
        select_fill_hover: r.accent_fill.hover,
        select_fill_active: r.accent_fill.active,
        select_label: r.accent,
        selection: r.selection,
        search: r.search,
        keycap: r.canvas,
        button_keycap_edge: r.edge,

        text_loud: r.text_loud,
        foreground: r.foreground,
        gray: r.gray,
        form_text: r.foreground,
        form_hint: r.muted,
        muted: r.muted,
        // On the accent: the background reads on it the way the theme's own
        // selected items do.
        text_on_color: r.canvas,
        log_text: r.gray,
        table_text: r.gray,
        code_bg: r.code_bg,
        code_fg: r.foreground,

        icon: r.gray,
        button_icon: r.button_icon,
        accent: r.accent,
        icon_cyan: r.cyan,
        icon_green: r.green,
        icon_yellow: r.yellow,
        icon_purple: r.magenta,
        icon_red: r.red,
        progress: r.accent,

        divider: r.divider,
        divider_strong: r.divider_strong,
        input_border: r.input_border,
        check_border: r.check_border,

        link: r.accent,
        link_hover: r.text_loud,
        focus_ring: r.accent,
        focus_glow: r.focus_glow,
        success_focus_ring: r.green,
        success_focus_glow: r.success_focus_glow,
        danger_focus_ring: r.red,
        danger_focus_glow: r.danger_focus_glow,
        check_fill: r.accent,
        check_glow: r.focus_glow,

        success: r.green,
        warning: r.yellow,
        info: r.blue,
        error: r.red,

        theme_green: r.green,
        theme_cyan: r.cyan,
        theme_red: r.red,
        green: r.green,
        yellow: r.yellow,
        blue: r.blue,
        magenta: r.magenta,
        cyan: r.cyan,
        dark_gray: r.muted,
        red: r.red,

        green_tint: r.green_tint,
        yellow_tint: r.yellow_tint,
        cyan_tint: r.cyan_tint,
        blue_tint: r.blue_tint,
        magenta_tint: r.magenta_tint,
        red_tint: r.red_tint,
        workflow_badge: r.workflow_badge,
        workflow_badge_text: r.foreground,

        primary_fill: r.accent_fill.rest,
        primary_fill_hover: r.accent_fill.hover,
        primary_fill_active: r.accent_fill.active,
        primary_label: r.accent,
        success_fill: r.green_fill.rest,
        success_fill_hover: r.green_fill.hover,
        success_fill_active: r.green_fill.active,
        success_label: r.green,
        danger_fill: r.red_fill.rest,
        danger_fill_hover: r.red_fill.hover,
        danger_fill_active: r.red_fill.active,

        zen: r.green_fill.rest,
        zen_hover: r.green_fill.hover,
        zen_active: r.green_fill.active,
        notice: r.yellow_tint,

        nav_selected: r.canvas,
        row_selected: if dark { r.neutral.rest } else { r.selection },
        text_selection: r.selection,
        search_match: r.search,
        search_current: r.search_current,

        ring: r.ring,
        shadow: builtin.shadow,
        shadow_ring: builtin.shadow_ring,
        palette_shadow: builtin.palette_shadow,
        pane_shadow: r.edge,
        scrim: r.scrim,
        // Split panes: the bell is the theme's yellow.
        pane_bell: r.yellow,
    }
    .told_apart()
}

/// The desktop's pairings ([`pairing_list`]) for the shared contrast pass.
impl Contrast for Palette {
    fn pairings(&self) -> Vec<shelbi_app::theme::Pairing> {
        pairing_list(self)
            .into_iter()
            .map(|x| shelbi_app::theme::Pairing {
                role: x.fg_role().to_string(),
                fg: x.fg,
                bg: x.bg.rgb,
                min: x.min,
                what: x.what,
            })
            .collect()
    }

    fn map_role(self, role: &str, f: impl Fn(Rgba) -> Rgba) -> Self {
        self.map_named(|name, c| if name == role { f(c) } else { c })
    }
}

/// Move every role drawn in front (text, icons, edges, rings) that falls
/// short of one of the desktop's pairings just far enough to meet it: the
/// shared contrast pass ([`shelbi_app::theme::meet_contrast`]) over
/// [`pairing_list`]. Surfaces and fills never move, so the theme's
/// backgrounds stay its own.
pub fn meet_contrast(p: Palette) -> Palette {
    shelbi_app::theme::meet_contrast(p)
}

/// The terminal's colors for an Omarchy theme: the shared mapping
/// ([`TerminalColors`]), as Omarchy's own terminal templates
/// (`alacritty.toml`, `ghostty.conf`) lay them out, with bold text
/// `bright_foreground`. The selection and the search highlights are the
/// palette's, flattened.
pub fn terminal(c: &ThemeColors, palette: &Palette) -> TerminalPalette {
    let t = |rgb: Rgb| TermRgb::new(rgb.r, rgb.g, rgb.b);
    let flat = |role: Rgba| t(role.over(c.background));
    let colors = TerminalColors::from_colors(c);
    TerminalPalette {
        foreground: t(colors.foreground),
        bold_foreground: t(c.bright_foreground),
        dim_foreground: flat(palette.muted),
        background: t(colors.background),
        cursor: t(colors.cursor),
        cursor_text: t(colors.cursor_text),
        selection: flat(palette.text_selection),
        search_match: flat(palette.search_match),
        search_current: flat(palette.search_current),
        ansi: colors.ansi.map(t),
    }
}

// ---- The live theme ---------------------------------------------------------

/// Omarchy's state directory ([`reader::state_dir`]). Never in a test
/// build: tests paint the built-in palette whatever the machine runs. Never
/// on Windows, which Omarchy doesn't run on.
pub fn state_dir() -> Option<PathBuf> {
    if cfg!(test) || cfg!(windows) {
        return None;
    }
    reader::state_dir()
}

/// The theme in `dir` now, and its name (`theme.name`), or `None` off
/// Omarchy or when its colors file can't be read as a theme.
pub fn load(dir: &Path) -> Option<(String, SystemTheme)> {
    reader::load(dir).map(|a| (a.name, SystemTheme::from_colors(&a.colors)))
}

/// The active theme, read once (startup).
pub fn load_current() -> Option<SystemTheme> {
    load(&state_dir()?).map(|(_, theme)| theme)
}

// The font the follow loop last read. The loop's updates and the terminal
// settings both run on the UI thread, so it is per thread: each gpui test
// (one thread each) keeps its own.
thread_local! {
    static FONT: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Omarchy's monospace font family (`JetBrainsMono Nerd Font`), or `None`
/// off Omarchy or before it has been read. The terminal uses it unless
/// `desktop.terminal_font_family` is set.
pub fn font() -> Option<String> {
    FONT.with(|f| f.borrow().clone())
}

/// Omarchy's monospace font as `omarchy-font-current` reads it: fontconfig's
/// `monospace` match, the first of its family names.
fn read_font() -> Option<String> {
    let out = shelbi_core::platform::command("fc-match")
        .args(["monospace", "-f", "%{family}"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    first_family(&String::from_utf8_lossy(&out.stdout))
}

/// The first family of an `fc-match` alias list (`A,A NF`).
fn first_family(list: &str) -> Option<String> {
    let first = list.lines().next()?.split(',').next()?.trim();
    (!first.is_empty()).then(|| first.to_string())
}

/// Where `omarchy-font-set` writes the `monospace` alias.
fn fontconfig_path() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(config.join("fontconfig/fonts.conf"))
}

/// Follow the active Omarchy theme and font while the app runs: re-resolve
/// the theme when `colors.toml` changes (every window repaints), and the
/// terminal settings when the monospace font does. Does nothing off
/// Omarchy. Call once at startup, after the theme and the terminal settings
/// are installed.
pub fn follow(cx: &mut gpui::App) {
    let Some(dir) = state_dir() else { return };
    watch(dir, fontconfig_path(), read_font, cx);
}

/// [`follow`] for the state directory `dir`, with the fontconfig file
/// `fonts` and the font reader `read_font` (tests pass their own).
fn watch(dir: PathBuf, fonts: Option<PathBuf>, read_font: fn() -> Option<String>, cx: &mut gpui::App) {
    cx.spawn(async move |cx| {
        let mut theme = Watch::new(dir);
        let mut font_seen: Option<(Signature, bool)> = None;
        loop {
            if let Some(active) = theme.poll() {
                let loaded = active.map(|a| (a.name, SystemTheme::from_colors(&a.colors)));
                let present = loaded.is_some();
                if let Some((name, _)) = &loaded {
                    tracing::info!(theme = %name, "following the Omarchy theme");
                }
                let system = loaded.map(|(_, t)| t);
                cx.update(|cx| super::set_system(system, cx));
                // The font only means something while Omarchy is there.
                font_seen = font_seen.filter(|(_, was)| *was == present);
            }
            let present = theme.present();
            let font_now = fonts.as_deref().and_then(signature);
            if font_seen != Some((font_now, present)) {
                font_seen = Some((font_now, present));
                let family = if present {
                    cx.background_executor().spawn(async move { read_font() }).await
                } else {
                    None
                };
                let changed = FONT.with(|f| f.replace(family.clone()) != family);
                if changed {
                    tracing::info!(font = ?font(), "following the Omarchy font");
                    cx.update(crate::elements::terminal::TerminalSettings::reload);
                }
            }
            cx.background_executor().timer(POLL).await;
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::palette::{AA, NON_TEXT};
    use shelbi_app::theme::catalog::{self, PALETTES};
    use shelbi_app::theme::Hues;

    /// The palettes Shelbi ships ([`catalog::PALETTES`]): Omarchy's themes
    /// except Ristretto (Monokai Pro's colors, which we can't redistribute).
    /// A user whose own Omarchy theme is Ristretto still gets it: [`follow`]
    /// reads their local file.
    fn colors(id: &str) -> ThemeColors {
        catalog::palette(id).unwrap().colors()
    }

    /// A palette that leaves a hue out takes Roadster's, which are the
    /// built-in palette's.
    #[test]
    fn the_shared_fallback_hues_are_the_builtin_palettes() {
        for mode in [Appearance::Dark, Appearance::Light] {
            let (b, h) = (Palette::for_appearance(mode), Hues::roadster(mode));
            let builtin = [b.red, b.yellow, b.green, b.cyan, b.blue, b.magenta].map(|c| c.rgb);
            assert_eq!(builtin, [h.red, h.yellow, h.green, h.cyan, h.blue, h.magenta], "{mode:?}");
        }
    }

    /// The acceptance bar: on every palette Shelbi ships, every pairing the
    /// desktop draws meets its minimum (AA for text, 3:1 for icons, rings
    /// and edges), with no exceptions.
    #[test]
    fn every_shipped_theme_passes_every_contrast_pairing() {
        let mut failures = Vec::new();
        for theme in PALETTES {
            let p = palette(&theme.colors());
            for x in pairing_list(&p) {
                if x.ratio() < x.min {
                    failures.push(format!("{}: {} {:.2} < {}", theme.id, x.what, x.ratio(), x.min));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// The terminal's default foreground and dim text read on its background
    /// on every shipped theme (the ANSI hues are the theme's own, as its
    /// other terminals show them).
    #[test]
    fn every_shipped_theme_has_a_readable_terminal() {
        let t = |c: TermRgb| Rgb::new(c.r, c.g, c.b);
        for theme in PALETTES {
            let term = SystemTheme::from_colors(&theme.colors()).terminal;
            let bg = t(term.background);
            let fg = t(term.foreground).contrast_ratio(bg);
            assert!(fg >= AA, "{}: foreground {fg:.2}", theme.id);
            let dim = t(term.dim_foreground).contrast_ratio(bg);
            assert!(dim >= NON_TEXT, "{}: dim {dim:.2}", theme.id);
        }
    }

    /// The contrast pass moves only what it must: surfaces and fills are the
    /// theme's own, and a role that already passes keeps its color.
    #[test]
    fn the_contrast_pass_keeps_the_themes_surfaces_and_passing_roles() {
        for theme in PALETTES {
            let c = theme.colors();
            let (before, after) = (derive(&c), palette(&c));
            for role in ["canvas", "sidebar", "card", "raised", "background", "selection", "toolbar", "workflow_badge"] {
                let get = |p: &Palette| p.roles().into_iter().find(|(n, _)| *n == role).unwrap().1;
                assert_eq!(get(&before), get(&after), "{}: {role} moved", theme.id);
            }
            assert_eq!(after.canvas.rgb, c.background, "{}", theme.id);
        }
        // Tokyo Night's body text passes as Omarchy draws it.
        let c = colors("tokyo-night");
        assert_eq!(palette(&c).foreground.rgb, c.foreground);
    }

    #[test]
    fn every_pairing_names_a_role_in_front() {
        let p = palette(&colors("tokyo-night"));
        let roles: Vec<_> = p.roles().into_iter().map(|(n, _)| n).collect();
        for x in pairing_list(&p) {
            assert!(roles.contains(&x.fg_role()), "{}: {}", x.what, x.fg_role());
        }
    }

    /// The desktop's roles are the shared ones where they share a meaning.
    #[test]
    fn the_palette_is_built_on_the_shared_roles() {
        let c = colors("kanagawa");
        let (p, r) = (derive(&c), shelbi_app::theme::derive(&c));
        assert_eq!((p.canvas, p.sidebar, p.card, p.raised), (r.canvas, r.sidebar, r.card, r.raised));
        assert_eq!((p.background, p.background_active), (r.neutral.rest, r.neutral.active));
        assert_eq!((p.primary_fill, p.danger_fill_hover), (r.accent_fill.rest, r.red_fill.hover));
        assert_eq!((p.text_selection, p.notice, p.scrim), (r.selection, r.yellow_tint, r.scrim));
        assert_eq!(p.row_selected, r.neutral.rest, "Dark selects a row with the rest fill");
        let light = colors("white");
        assert_eq!(derive(&light).row_selected, shelbi_app::theme::derive(&light).selection);
    }

    #[test]
    fn the_terminal_follows_omarchys_template() {
        let c = colors("tokyo-night");
        let term = SystemTheme::from_colors(&c).terminal;
        let t = |rgb: Rgb| TermRgb::new(rgb.r, rgb.g, rgb.b);
        assert_eq!(term.background, t(c.background));
        assert_eq!(term.foreground, t(c.foreground));
        assert_eq!(term.bold_foreground, t(c.bright_foreground));
        assert_eq!(term.cursor, t(c.bright_foreground));
        assert_eq!(term.cursor_text, t(c.background));
        assert_eq!(term.ansi, TerminalColors::from_colors(&c).ansi.map(t));
        assert_eq!(term.ansi[0], t(c.background));
        assert_eq!(term.ansi[1], t(c.red));
        assert_eq!(term.ansi[8], t(c.muted));
        assert_eq!(term.ansi[15], t(c.bright_foreground));
    }

    /// A switch (Omarchy's swap of the whole theme directory) recolors the
    /// app on the next poll, the font follows, and Omarchy going away brings
    /// the built-in palette back.
    #[gpui::test]
    fn a_theme_switch_recolors_the_app_on_the_next_poll(cx: &mut gpui::TestAppContext) {
        use crate::theme::{hsla, Theme};
        use gpui::WindowAppearance;
        use shelbi_app::theme::ClientTheme;

        // The desktop's default theme (no `desktop.theme`): it follows
        // Omarchy while Omarchy is there, and is Roadster after.
        let default = || Theme::resolve_in(None, ClientTheme::default(), 0, WindowAppearance::Dark);
        let dir = std::env::temp_dir().join(format!("shelbi-omarchy-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let switch_to = |name: &str| {
            let next = dir.join("next-theme");
            std::fs::create_dir_all(&next).unwrap();
            std::fs::write(next.join("colors.toml"), catalog::palette(name).unwrap().source).unwrap();
            let _ = std::fs::remove_dir_all(dir.join("theme"));
            std::fs::rename(&next, dir.join("theme")).unwrap();
            std::fs::write(dir.join("theme.name"), name).unwrap();
        };
        switch_to("tokyo-night");
        cx.update(|cx| {
            cx.set_global(default());
            gpui_kit::init(cx);
            crate::elements::terminal::TerminalSettings::init(cx);
            watch(dir.clone(), None, || Some("Omarchy Mono".into()), cx);
        });
        let canvas = |cx: &mut gpui::TestAppContext| cx.update(|cx| cx.global::<Theme>().canvas);
        cx.run_until_parked();
        assert_eq!(canvas(cx), hsla(Rgba::hex(0x1a1b26)));
        assert_eq!(font().as_deref(), Some("Omarchy Mono"));

        switch_to("catppuccin-latte");
        cx.executor().advance_clock(POLL);
        cx.run_until_parked();
        assert_eq!(canvas(cx), hsla(Rgba::hex(0xeff1f5)));
        assert!(!cx.update(|cx| cx.global::<Theme>().is_dark()));

        std::fs::remove_dir_all(dir.join("theme")).unwrap();
        cx.executor().advance_clock(POLL);
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| *cx.global::<Theme>()), default());
        assert_eq!(font(), None, "no Omarchy, no Omarchy font");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every shipped palette's desktop roles and terminal colors, checked in
    /// (`src/theme/omarchy_golden.txt`), so a change to the mapping, the
    /// contrast pass or the terminal shows as a diff. It was first written
    /// when the mapping moved into `shelbi_app::theme`, from output checked
    /// identical to the desktop's own mapping before the move.
    /// `SHELBI_UPDATE_GOLDEN=1` rewrites it.
    #[test]
    fn every_shipped_theme_matches_the_golden_palettes() {
        let mut now = String::from("# The desktop's Omarchy palettes. Regenerate with SHELBI_UPDATE_GOLDEN=1.\n");
        for theme in PALETTES {
            let t = SystemTheme::from_colors(&theme.colors());
            now.push_str(&format!("\n[{}]\n", theme.id));
            for (name, c) in t.palette.roles() {
                now.push_str(&format!("{name} {}\n", c.css()));
            }
            now.push_str(&format!("terminal {:?}\n", t.terminal));
        }
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/theme/omarchy_golden.txt");
        if std::env::var_os("SHELBI_UPDATE_GOLDEN").is_some() {
            std::fs::write(&path, &now).unwrap();
        }
        let golden = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(golden == now, "the Omarchy palettes changed; check the diff, then rerun with SHELBI_UPDATE_GOLDEN=1");
    }

    #[test]
    fn reads_the_first_fc_match_family() {
        assert_eq!(first_family("JetBrainsMono Nerd Font,JetBrainsMono NF\n").as_deref(), Some("JetBrainsMono Nerd Font"));
        assert_eq!(first_family("\n"), None);
    }

    #[test]
    fn loads_a_state_directory() {
        let dir = std::env::temp_dir().join(format!("shelbi-omarchy-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("theme")).unwrap();
        assert!(load(&dir).is_none(), "no colors.toml is off Omarchy");
        std::fs::write(dir.join("theme/colors.toml"), catalog::palette("catppuccin").unwrap().source).unwrap();
        std::fs::write(dir.join("theme.name"), "catppuccin\n").unwrap();
        let (name, theme) = load(&dir).unwrap();
        assert_eq!(name, "catppuccin");
        assert_eq!(theme.palette.canvas.rgb, Rgb::hex(0x1e1e2e));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(state_dir().is_none(), "tests never read the machine's theme");
    }
}

