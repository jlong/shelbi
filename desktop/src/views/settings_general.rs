//! Settings ▸ General (`Plans/desktop-settings-redesign.md`, "General
//! (Global)"): Theme (a gallery of every theme, `Plans/themes.md`
//! "Desktop"), Appearance (Contrast, the window's translucency, App
//! icon), Tools (Editor, Diff tool, Shelbi CLI) and Notifications, on the
//! Settings scaffold ([`crate::views::settings_ui`]). The state these rows
//! edit, and its saves, belong to the settings view ([`super`]); this draws
//! the page.
//!
//! ```text
//!  Global                                                ✓ Saved   ⋯
//!  General
//!  How Shelbi looks and works on this Mac.
//!
//!  Theme            the resolver's notice; the gallery: Roadster (with
//!                   Auto / Dark / Light), Follow Omarchy (on Omarchy),
//!                   the 22 palettes, dark then light
//!  Appearance       Contrast · Window transparency · Background blur ·
//!                   App icon (stacked, the card's last row)
//!  Tools            Editor · Diff tool · Shelbi CLI, the PATH callout
//!  Notifications    three switches
//! ```

use std::path::PathBuf;

use gpui::{
    canvas, deferred, div, prelude::*, px, relative, AnyElement, Bounds, Context, Div, Focusable, KeyDownEvent, Pixels,
    SharedString, Stateful, Window,
};
use gpui_kit::component::input::{Escape, Input};
use shelbi_app::settings::general::{theme_label, Change, SaveStatus, ToolSetting, THEMES};
use shelbi_app::settings::theme_gallery::{mode_label, Card, Preview};
use shelbi_app::theme::{Rgb, ThemeChoice};
use shelbi_state::{AppIcon, ThemePreference};

use super::{SettingsView, Switch};
use crate::app_icon;
use crate::elements::controls;
use crate::elements::placed::placed;
use crate::theme::motion;
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::window::WindowLook;
use crate::theme::Theme;
use crate::views::settings_ui::{self as ui, CalloutTone};
use crate::views::tool_select;

/// The page's id: its scroll, and the prefix of its parts' selectors
/// (`settings-general-column`, `settings-general-title`, ...).
pub const PAGE_ID: &str = "settings-general";

/// The page's one-line description: its scope, said once so no row has to.
pub const DESCRIPTION: &str = if crate::keys::MAC {
    "How Shelbi looks and works on this Mac."
} else {
    "How Shelbi looks and works on this computer."
};

/// The Appearance section's footnote, where the TUI is installed: the one
/// useful fact from the Theme row's old helper.
pub const TUI_THEME_FOOTNOTE: &str = "The TUI picks up a new theme when it next starts.";

/// The Theme section's description: how the gallery previews and keeps.
pub const THEME_DESCRIPTION: &str = "Hover over a theme or arrow to it to try it on. Click it or press Return to keep it.";

/// A theme card's width, and the gap between cards, across and down.
pub const THEME_CARD_W: f32 = 182.0;
pub const THEME_CARD_GAP: f32 = 16.0;

/// A theme card's corners: the icon tiles' well.
const THEME_CARD_RADIUS: f32 = 10.0;

/// A theme card's selector (and element id): `settings-theme-card-<id>`.
pub fn theme_card_selector(choice: ThemeChoice) -> String {
    format!("settings-theme-card-{}", choice.id())
}

/// Contrast's description.
const CONTRAST_DESCRIPTION: &str = "Pushes text and backgrounds apart. Terminals keep their own colors.";

/// Window transparency's description where the app can't set the blur (a
/// Linux compositor other than Hyprland blurs by its own rules).
const COMPOSITOR_BLURS: &str = "Your compositor blurs what shows through.";

/// App icon's description: where the picked icon shows. macOS draws it in
/// the Dock; Linux saves it into the user's icon theme, ahead of the
/// package's own (`platform::dock_icon`).
pub const APP_ICON_DESCRIPTION: &str = if crate::keys::MAC {
    "Shown in the Dock and About while Shelbi runs."
} else {
    "Shown in the launcher, the window switcher and About."
};

/// Shelbi CLI's description.
pub const CLI_DESCRIPTION: &str = "Found on your login PATH unless you choose one. Takes effect on next launch.";

/// The Shelbi CLI reset's tooltip: what reset means.
pub const CLI_RESET_TOOLTIP: &str = "Use the one found automatically";

/// The Other command… field's description, while a command is typed.
pub const COMMAND_DESCRIPTION: &str = "A command with any flags, like code --wait. Blank uses the default.";

/// The Notifications section's description.
pub const NOTIFICATIONS_DESCRIPTION: &str = if crate::keys::MAC {
    "Only for what isn't already on screen. macOS asks permission the first time."
} else {
    "Only for what isn't already on screen. Sent to your notification daemon."
};

/// The header ⋯ menu's one item.
pub const OPEN_CONFIG: &str = "Open config.yaml";

/// A tool setting's description.
pub fn tool_description(setting: ToolSetting) -> &'static str {
    match setting {
        ToolSetting::Editor => "Opens files from Edit in…. Terminal editors open in a pane.",
        ToolSetting::DiffTool => "Used by View Diff. A project's own diff command comes first.",
    }
}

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

/// A notification switch: its label, its description, and its row's id
/// (also its selector and hover group).
fn notification(switch: Switch) -> (&'static str, Option<&'static str>, &'static str) {
    match switch {
        Switch::WorkspaceBlocked => (
            "A workspace needs you",
            Some("Waiting for input or a permission."),
            "settings-notify-A workspace needs you",
        ),
        Switch::ReviewReady => ("A task is ready for review", None, "settings-notify-A task is ready for review"),
        Switch::OrchestratorWaiting => {
            ("The orchestrator has a question", None, "settings-notify-The orchestrator has a question")
        }
    }
}

impl Switch {
    /// The switch's place among the three (its focus handle's index).
    pub(super) fn index(self) -> usize {
        match self {
            Switch::WorkspaceBlocked => 0,
            Switch::ReviewReady => 1,
            Switch::OrchestratorWaiting => 2,
        }
    }
}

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

/// What a failure's callout says: its first sentence ("Couldn't save
/// config.yaml.") and the error after it. A failure the model words as
/// "Couldn't {verb} {file}: {error}" splits there; anything else is one
/// sentence.
pub fn failure_parts(failure: &str) -> (String, Option<String>) {
    match failure.split_once(": ") {
        Some((head, detail)) if head.starts_with("Couldn't ") && !detail.trim().is_empty() => {
            (format!("{head}."), Some(detail.trim().to_string()))
        }
        _ => (failure.to_string(), None),
    }
}

/// The callout under the Tools card when the CLI the app runs is one a
/// terminal won't find by name (an install in `~/bin` on a shell whose
/// `PATH` lacks it): what's wrong, and the line that fixes it. `None` when
/// the terminal finds it, or no CLI runs. The app never edits shell startup
/// files itself.
pub fn cli_path_warning(running: Option<(PathBuf, bool)>, home: Option<PathBuf>) -> Option<(String, String)> {
    let (cli, false) = running? else {
        return None;
    };
    let dir = cli.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let shown = match home.as_deref().and_then(|h| dir.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "$HOME".to_string(),
        Some(rest) => format!("$HOME/{}", rest.display()),
        None => dir.display().to_string(),
    };
    Some((
        format!("Terminals won't find shelbi: {} isn't on your shell's PATH.", dir.display()),
        format!("Add export PATH=\"{shown}:$PATH\" to ~/.zshrc or your shell's startup file."),
    ))
}

impl SettingsView {
    /// The General page. `theme_chip`: Theme's sliding selection while it
    /// moves to a new choice.
    pub(super) fn render_general(
        &mut self,
        theme_chip: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = *cx.global::<Theme>();
        // A config that won't read leaves the page read-only.
        let unread = !self.loaded && matches!(self.state, SaveStatus::Failed(_));
        let page = ui::page(PAGE_ID, "Global", "General", &theme)
            .description(DESCRIPTION)
            .track_scroll(&self.scroll)
            .save_indicator(self.save_indicator.clone())
            .menu(self.render_general_menu(&theme, cx));
        let page = match self.failure_callout(unread, &theme, cx) {
            Some(callout) => page.callout(callout),
            None => page,
        };
        page.child(self.render_theme(theme_chip, unread, &theme, window, cx))
            .child(self.render_appearance(unread, &theme, cx))
            .child(self.render_tools(unread, &theme, window, cx))
            .child(self.render_notifications(unread, &theme, window, cx))
            .into_any_element()
    }

    /// A failed read or write, as a callout under the header with Retry;
    /// a Browse… refusal shows on its row instead.
    fn failure_callout(&self, unread: bool, theme: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let SaveStatus::Failed(failure) = &self.state else {
            return None;
        };
        if self.refused.is_some() {
            return None;
        }
        let (message, detail) = failure_parts(failure);
        let retry = failure.starts_with("Couldn't save") || unread;
        let callout = ui::callout("settings-general-failed", CalloutTone::Error, message, theme);
        let callout = match detail {
            Some(detail) => callout.detail(detail),
            None => callout,
        };
        Some(if retry {
            callout.action(
                style::button("settings-general-retry", "Retry", ButtonKind::Secondary, ButtonSize::Small, false, theme)
                    .on_click(cx.listener(move |this, _, window, cx| this.retry_general(unread, window, cx))),
            )
        } else {
            callout
        })
    }

    /// The header's ⋯: Open config.yaml, the file every row writes.
    fn render_general_menu(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.general_menu;
        let button = ui::menu_button("settings-general-menu", open, theme)
            .relative()
            .when(open, |d| d.child(style::anchor_probe(&self.general_menu_anchor)))
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.general_menu = !this.general_menu;
                cx.notify();
            }));
        let menu = open.then(|| {
            let item = style::menu_item("settings-general-open-config", false, theme)
                .child(OPEN_CONFIG)
                .on_click(cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.general_menu = false;
                    this.open_config(cx);
                }));
            let panel = style::menu_panel("settings-general-menu-panel", 200.0, theme).child(item);
            let menu = placed(&self.general_menu_anchor, panel)
                .gap(4.0)
                .align_right()
                .on_dismiss(cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| {
                    this.general_menu = false;
                    cx.notify();
                }));
            deferred(menu).with_priority(1)
        });
        div().child(button).children(menu)
    }

    /// Theme: the resolver's notice (a `desktop.theme` Shelbi doesn't ship,
    /// Follow Omarchy off Omarchy) above the gallery, a card per theme.
    /// Hovering a card or arrowing to it paints the whole app in it;
    /// leaving the gallery or Esc puts the kept theme back; a click or
    /// Return keeps it and saves `desktop.theme`. Roadster's card carries
    /// its Auto / Dark / Light control (`theme_chip`: its sliding
    /// selection while it moves), with no segment picked while another
    /// theme is kept; a segment keeps Roadster in that appearance.
    fn render_theme(
        &mut self,
        theme_chip: Option<Bounds<Pixels>>,
        unread: bool,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let cards = self.theme_cards(cx);
        let resolved = self.resolved_theme(cx);
        let kept = resolved.choice;
        let focused = self.gallery_focus().is_focused(window);
        let cursor = self.gallery.cursor();
        let roadster_kept = kept == ThemeChoice::Roadster;
        let chip = |label: &'static str, value: ThemePreference, current: ThemePreference, cx: &mut Context<Self>| {
            let id = SharedString::from(format!("settings-theme-{label}"));
            controls::segment(id.clone(), label, roadster_kept && value == current, theme_chip.is_none(), theme)
                .child(motion::probe(&self.theme_track, id))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.set_theme(value, window, cx)
                }))
        };
        let current = self.theme_appearance();
        let floating = |bounds| motion::floating_chip(bounds, |d| controls::selected_segment(d, theme));
        let segmented = controls::segmented_track(theme)
            .debug_selector(|| "settings-theme-appearance".into())
            .child(motion::origin_probe(&self.theme_track))
            .children(theme_chip.filter(|_| roadster_kept).map(floating))
            .children(THEMES.map(|t| chip(theme_label(t), t, current, cx)));
        let mut segmented = Some(segmented);

        let width = self.gallery_width();
        let grid = div()
            .id("settings-theme-gallery")
            .debug_selector(|| "settings-theme-gallery".into())
            .relative()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(THEME_CARD_GAP))
            // Room for the picked card's glow and the focus bands.
            .p(px(4.0))
            .child(
                canvas(move |bounds, _, _| width.set(f32::from(bounds.size.width) - 8.0), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .children(cards.iter().map(|card| {
                let control = (card.choice == ThemeChoice::Roadster).then(|| segmented.take()).flatten();
                let picked = card.choice == kept;
                let at_cursor = focused && cursor == Some(card.choice);
                theme_card(card, picked, at_cursor, control.map(|c| c.into_any_element()), theme)
                    .when(!unread, |d| {
                        let choice = card.choice;
                        d.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                            if *hovered {
                                this.hover_theme(choice, cx);
                            }
                        }))
                        .on_click(cx.listener(move |this, _, window, cx| this.pick_theme(choice, window, cx)))
                    })
            }))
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
            .when(unread, |d| d.opacity(0.4));
        let notice = resolved
            .notice
            .map(|n| ui::callout("settings-theme-notice", CalloutTone::Warning, n.message(), theme));
        let section = ui::section("settings-general-theme", theme)
            .title("Theme")
            .description(THEME_DESCRIPTION)
            .children(notice)
            .child(grid);
        if crate::app::running_cli(cx).is_some() {
            section.footnote(TUI_THEME_FOOTNOTE)
        } else {
            section
        }
    }

    /// Appearance: Contrast, Window transparency, Background blur (where
    /// the app sets it) and App icon, and a callout under the card while
    /// the windows are held opaque or Hyprland's blur is off.
    fn render_appearance(&self, unread: bool, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let look = WindowLook::current(cx);
        // Reduce Transparency (or a desktop that can't be translucent)
        // holds the windows opaque: the sliders are disabled, and one
        // callout under the card says why in place of their descriptions.
        let reduced = look.reduce_transparency;
        let adjustable = crate::platform::blur::radius_adjustable();
        let blur_off = look.compositor_blur_off;
        let opacity = ui::row_inline("settings-general-opacity", "Window transparency", theme)
            .control(self.opacity_slider.clone())
            .disabled(unread);
        let opacity = match (reduced, adjustable) {
            (false, false) => opacity.description(COMPOSITOR_BLURS),
            _ => opacity,
        };
        let blur = adjustable.then(|| {
            let row = ui::row_inline("settings-general-blur", "Background blur", theme)
                .control(self.blur_slider.clone())
                .disabled(unread);
            match blur_help(look).filter(|_| !reduced) {
                Some(help) => row.description(help),
                None => row,
            }
        });
        let shown_icon = self.app_icon.unwrap_or_default();
        let tiles = controls::icon_choices().children(AppIcon::ALL.map(|icon| {
            controls::icon_choice(
                app_icon_selector(icon),
                app_icon::tile_image(icon),
                tile_name(icon.label()),
                icon == shown_icon,
                theme,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.set_app_icon(icon, cx)))
        }));

        let card = ui::card("settings-general-appearance-card", theme)
            .child(
                ui::row_inline("settings-general-contrast", "Contrast", theme)
                    .description(CONTRAST_DESCRIPTION)
                    .control(self.contrast_slider.clone())
                    .disabled(unread),
            )
            .child(opacity)
            .children(blur)
            .child(
                ui::row_stacked("settings-general-app-icon", "App icon", theme)
                    .description(APP_ICON_DESCRIPTION)
                    .control(tiles)
                    .disabled(unread),
            );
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
        ui::section("settings-general-appearance", theme)
            .title("Appearance")
            .child(card)
            .children(note)
    }

    /// Tools: Editor, Diff tool and Shelbi CLI, and the callout under the
    /// card when a terminal won't find the CLI.
    fn render_tools(&self, unread: bool, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.cli_shown(cx);
        let path = (shown != super::CLI_NOT_FOUND).then(|| SharedString::from(shown));
        let cli = controls::path_field("settings-cli-path", path, theme)
            .part_selectors("settings-cli-reset", "settings-cli-browse")
            .disabled(unread)
            .on_choose(cx.listener(|this, _, window, cx| this.browse_cli(window, cx)));
        let cli = if self.cli_path.trim().is_empty() {
            cli
        } else {
            cli.on_reset(CLI_RESET_TOOLTIP, cx.listener(|this, _, _, cx| this.reset_cli(cx)))
        };
        let warning = cli_path_warning(crate::app::running_cli(cx), std::env::var_os("HOME").map(PathBuf::from)).map(
            |(message, detail)| {
                ui::callout("settings-cli-off-path", CalloutTone::Warning, message, theme).detail(detail)
            },
        );
        ui::section("settings-general-tools", theme)
            .title("Tools")
            .child(
                ui::card("settings-general-tools-card", theme)
                    .child(self.render_tool(ToolSetting::Editor, unread, theme, window, cx))
                    .child(self.render_tool(ToolSetting::DiffTool, unread, theme, window, cx))
                    .child(
                        ui::row_inline("settings-general-cli", "Shelbi CLI", theme)
                            .description(CLI_DESCRIPTION)
                            .control(cli),
                    ),
            )
            .children(warning)
    }

    /// A tool setting's row: its Select, the command field under it while
    /// Other command… is typed for it, and a Browse… refusal as its error.
    fn render_tool(
        &self,
        setting: ToolSetting,
        unread: bool,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let prefix = tool_select::selector(setting);
        let typing = self.tools.draft_setting() == Some(setting);
        let field = typing.then(|| {
            let focused = self.command_input.read(cx).focus_handle(cx).is_focused(window);
            let input = Input::new(&self.command_input)
                .appearance(false)
                .h_full()
                .px_0()
                .type_style(Type::Base)
                .text_color(theme.form_text);
            let hints = div()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(4.0))
                .child(style::button_hotkey("↵", theme))
                .child(style::button_hotkey("esc", theme));
            let field = controls::mono(
                controls::field(
                    div()
                        .flex()
                        .flex_row()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.0))
                        .child(div().flex_1().min_w_0().child(input))
                        .child(hints),
                    focused,
                    theme,
                ),
            )
            .id(SharedString::from(format!("{prefix}-command")))
            .debug_selector(move || format!("{prefix}-command"))
            .flex_1()
            .min_w_0()
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                let setting = this.tools.draft_setting();
                this.cancel_command(cx);
                if let Some(setting) = setting {
                    let focus = this.tool_select(setting).read(cx).focus_handle(cx);
                    window.focus(&focus, cx);
                }
                cx.stop_propagation();
            }));
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(controls::CONTROL_GAP))
                .w(px(ui::control_w::PATH))
                .child(field)
                .child(
                    style::button(
                        SharedString::from(format!("{prefix}-command-save")),
                        "Save",
                        ButtonKind::Secondary,
                        ButtonSize::Small,
                        false,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.commit_command(window, cx))),
                )
        });
        let description = if typing { COMMAND_DESCRIPTION } else { tool_description(setting) };
        let error = match (&self.state, self.refused) {
            (SaveStatus::Failed(e), Some(refused)) if refused == setting => Some(SharedString::from(e.clone())),
            _ => None,
        };
        ui::row_inline(SharedString::from(format!("{prefix}-row")), setting.label(), theme)
            .description(description)
            .error(error)
            .disabled(unread)
            .control(
                div()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(controls::CONTROL_GAP))
                    .child(self.tool_select(setting))
                    .children(field),
            )
    }

    /// Notifications: a switch for each, the whole row its hit area.
    fn render_notifications(
        &self,
        unread: bool,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let card = ui::card("settings-general-notifications-card", theme).children(
            [Switch::WorkspaceBlocked, Switch::ReviewReady, Switch::OrchestratorWaiting].map(|switch| {
                let (label, description, id) = notification(switch);
                let focus = &self.notify_focus[switch.index()];
                let on = self.notifications.get(switch);
                let row = ui::row_inline(SharedString::from(format!("{id}-row")), label, theme)
                    .disabled(unread)
                    .control(controls::settings_switch(
                        id,
                        on,
                        focus.is_focused(window),
                        Some(SharedString::from(id)),
                        theme,
                    ));
                let row = match description {
                    Some(description) => row.description(description),
                    None => row,
                };
                let weak = cx.entity().downgrade();
                controls::toggle_row(id, focus, unread, row, move |_, cx| {
                    let _ = weak.update(cx, |this, cx| this.toggle_switch(switch, cx));
                })
            }),
        );
        ui::section("settings-general-notifications", theme)
            .title("Notifications")
            .description(NOTIFICATIONS_DESCRIPTION)
            .child(card)
    }
}

/// What a failed tool write retries: the same setting and choice.
pub(super) fn retry_change(change: &Change) -> Option<(ToolSetting, Option<shelbi_state::ToolChoice>)> {
    match change {
        Change::Editor(choice) => Some((ToolSetting::Editor, choice.clone())),
        Change::DiffTool(choice) => Some((ToolSetting::DiffTool, choice.clone())),
        Change::Theme(_) | Change::AppIcon(_) => None,
    }
}

/// Open `config.yaml` in a text editor, writing it first when there is
/// none (an editor won't open a missing file).
pub fn open_config_yaml() -> Result<(), String> {
    let failed = |e: &dyn std::fmt::Display| format!("Couldn't open config.yaml: {e}");
    let path = shelbi_state::user_config_path().map_err(|e| failed(&e))?;
    if !path.exists() {
        shelbi_state::update_user_config(|_| ()).map_err(|e| failed(&e))?;
    }
    crate::platform::os::open_text(&path).map_err(|e| failed(&e))
}

/// A palette color as gpui's.
fn rgb(c: Rgb) -> gpui::Hsla {
    gpui::rgb(u32::from_be_bytes([0, c.r, c.g, c.b])).into()
}

/// A card's preview, drawn from its palette alone: the background, a title
/// line and a body line in the foreground colors, a selection band, the
/// accent chip and five ANSI hues.
pub fn theme_preview(p: &Preview) -> Div {
    let line = |width: f32, height: f32, color: Rgb| {
        div().flex_none().w(relative(width)).h(px(height)).rounded(px(height / 2.0)).bg(rgb(color))
    };
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .w_full()
        .p(px(12.0))
        .rounded(px(6.0))
        .bg(rgb(p.background))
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
                .child(div().w(px(28.0)).h(px(10.0)).rounded(px(5.0)).bg(rgb(p.accent)))
                .child(
                    div()
                        .flex()
                        .gap(px(4.0))
                        .children(p.hues.map(|h| div().size(px(8.0)).rounded_full().bg(rgb(h)))),
                ),
        )
}

/// One theme's card: the preview in the icon tiles' well (picked, ringed in
/// `check_fill` with its glow, as a picked icon tile; under the keyboard's
/// cursor, the focus bands), then the name (Small, `text_loud` when picked)
/// with its Light / Dark badge, Follow Omarchy's active theme under it, and
/// `control` (Roadster's Auto / Dark / Light) last.
fn theme_card(card: &Card, picked: bool, at_cursor: bool, control: Option<AnyElement>, theme: &Theme) -> Stateful<Div> {
    let id = theme_card_selector(card.choice);
    let selector = id.clone();
    let well = div()
        .id(SharedString::from(format!("{id}-well")))
        .relative()
        .p(px(6.0))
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
                .top(px(-3.0))
                .left(px(-3.0))
                .right(px(-3.0))
                .bottom(px(-3.0))
                .rounded(px(THEME_CARD_RADIUS + 3.0))
                .border(px(3.0))
                .border_color(theme.check_glow),
        )
    })
    .when(at_cursor && !picked, |d| d.children(style::focus_bands(THEME_CARD_RADIUS, theme)));
    let badge = card.mode.map(|mode| {
        let (text, fill) = theme.hue(crate::theme::Hue::Neutral);
        div()
            .flex_none()
            .flex()
            .items_center()
            .h(px(20.0))
            .px(px(6.0))
            .rounded(px(4.0))
            .bg(fill)
            .type_style(Type::XSmallMedium)
            .text_color(text)
            .child(mode_label(mode))
    });
    let name = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .min_h(px(20.0))
        .child(
            div()
                .min_w_0()
                .truncate()
                .type_style(Type::Small)
                .text_color(if picked { theme.text_loud } else { theme.form_text })
                .child(card.name),
        )
        .children(badge);
    let detail = card.detail.clone().map(|d| {
        div()
            .truncate()
            .type_style(Type::Small)
            .text_color(theme.muted)
            .child(d)
    });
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
        .child(div().flex().flex_col().gap(px(2.0)).child(name).children(detail))
        .children(control)
}
