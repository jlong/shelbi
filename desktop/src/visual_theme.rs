//! The visual runs' shared setup (feature `visual-check`): the output
//! directory, the once-per-theme re-run and the theme a run paints with.
//! Cross-platform (unlike the offscreen modes, which need gpui's
//! macOS-only `VisualTestAppContext`), because `--visual-figma-fixtures`
//! writes the run's theme into its `config.yaml`.

use std::path::{Path, PathBuf};

use shelbi_app::theme::{ClientTheme, ThemeChoice, ThemePreference};

use crate::theme::Theme;

/// Parse `--visual-check <dir>` (and the other `--visual-*` modes' dir).
///
/// Every visual run renders in both themes: with `SHELBI_VISUAL_THEME`
/// unset, this runs the same command twice as child processes, once per
/// theme (`dark`, then `light`: Roadster's two), and exits with the
/// combined result; each child renders into `<dir>/<theme>/` and paints
/// with [`theme`]. Set the variable to render one theme only: `dark`,
/// `light`, or a catalog palette's id (`tokyo-night`, `catppuccin-latte`),
/// which renders into `<dir>/<id>/`.
pub fn out_dir(arg: Option<String>) -> PathBuf {
    let (dir, theme) = per_theme(arg);
    dir.join(theme)
}

/// [`out_dir`]'s re-run, for a mode that names its frames by theme itself
/// (`--visual-figma`'s `<screen>-<theme>.png`): the directory as given and
/// the theme this run paints.
pub fn per_theme(arg: Option<String>) -> (PathBuf, &'static str) {
    let dir = arg
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new("visual-check").to_path_buf());
    if let Some(theme) = theme_name() {
        return (dir, theme);
    }
    let mut failed = false;
    for theme in ["dark", "light"] {
        println!("==== {theme} theme ====");
        let status = std::process::Command::new(std::env::current_exe().expect("own path"))
            .args(std::env::args_os().skip(1))
            .env(THEME_VAR, theme)
            .status()
            .expect("run the themed visual check");
        failed |= !status.success();
    }
    std::process::exit(if failed { 1 } else { 0 })
}

const THEME_VAR: &str = "SHELBI_VISUAL_THEME";

fn theme_name() -> Option<&'static str> {
    match std::env::var(THEME_VAR).ok()?.as_str() {
        "light" => Some("light"),
        id => Some(shelbi_app::theme::catalog::palette(id).map_or("dark", |p| p.id)),
    }
}

/// The desktop theme setting a visual run paints and saves: Roadster in
/// `dark` or `light`, or the catalog palette `SHELBI_VISUAL_THEME` names.
pub fn theme_setting() -> ClientTheme {
    match theme_name() {
        Some("light") => ClientTheme::roadster(ThemePreference::Light),
        Some(id) if id != "dark" => ClientTheme {
            choice: ThemeChoice::parse(id),
            appearance: ThemePreference::Auto,
        },
        _ => ClientTheme::roadster(ThemePreference::Dark),
    }
}

/// Install the run's theme with gpui-kit's widgets in step, as the app does
/// (the views' harnesses; the terminal check needs only [`theme`]).
pub fn install_theme(cx: &mut gpui::App) {
    gpui_kit::init(cx);
    crate::theme::install(theme(), cx);
}

/// The theme a visual run paints with: `SHELBI_VISUAL_THEME` (dark unless
/// `light`), at `SHELBI_VISUAL_CONTRAST` percent contrast (0 unless set),
/// its surfaces at `SHELBI_VISUAL_OPACITY` percent (opaque unless set: a
/// translucent window's frames, for QA).
pub fn theme() -> Theme {
    let contrast = std::env::var("SHELBI_VISUAL_CONTRAST")
        .ok()
        .and_then(|v| v.parse::<i32>().ok())
        .map_or(0, crate::theme::contrast::clamped);
    let setting = theme_setting();
    // The window's own appearance: the palette's mode, so a pinned chrome
    // and the window agree.
    let window = match setting.choice {
        Some(ThemeChoice::Palette(p)) if p.mode == shelbi_app::theme::Appearance::Light => gpui::WindowAppearance::Light,
        Some(ThemeChoice::Palette(_)) => gpui::WindowAppearance::Dark,
        _ if setting.appearance == ThemePreference::Light => gpui::WindowAppearance::Light,
        _ => gpui::WindowAppearance::Dark,
    };
    let theme = Theme::resolve_in(None, setting, contrast, window);
    let opacity = std::env::var("SHELBI_VISUAL_OPACITY")
        .ok()
        .and_then(|v| v.parse::<i32>().ok())
        .map(|v| crate::theme::window::Translucency::clamped(v, 0).alpha());
    theme.with_opacity(opacity.unwrap_or(1.0))
}
