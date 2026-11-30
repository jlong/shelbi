//! Settings ▸ General: Theme, Contrast, the window's translucency, App
//! icon, Shelbi CLI, Editor, Diff tool and Notifications, and their copy.
//! The state these rows edit, and its saves, belong to the settings view
//! ([`super`]); this draws the page.

use std::path::PathBuf;

use gpui::{div, prelude::*, px, App, Bounds, Context, Div, Focusable, Pixels, SharedString, Stateful, Window};
use gpui_kit::component::input::{Escape, Input};
use shelbi_app::settings::general::{theme_label, ToolSetting, THEMES};
use shelbi_state::{AppIcon, ThemePreference};

use super::{SettingsView, Switch};
use crate::app_icon;
use crate::elements::controls;
use crate::theme::motion;
use crate::theme::style::{Type, Typography};
use crate::theme::window::WindowLook;
use crate::theme::Theme;
use crate::views::tool_select;

/// General's App icon help: where the picked icon shows. macOS draws it in
/// the Dock; Linux saves it into the user's icon theme, ahead of the
/// package's own (`platform::dock_icon`).
const APP_ICON_HELP: &str = if crate::keys::MAC {
    "Shown in the Dock while Shelbi runs and in About. Finder, and the Dock before launch, show the app's \
     own icon, Command Grille."
} else {
    "Shown in the app launcher, the window switcher and About, from your icon theme \
     (~/.local/share/icons). Command Grille is the package's own."
};

/// General's Notifications help.
const NOTIFICATIONS_HELP: &str = if crate::keys::MAC {
    "Not shown for what’s already on screen in the front window. macOS asks for permission the first time."
} else {
    "Not shown for what’s already on screen in the front window. Sent to your notification daemon \
     (mako on Omarchy)."
};

/// Background blur's helper: what it does here, or, while the compositor
/// blurs nothing (Hyprland's global blur off), why it is disabled and how to
/// turn the blur on.
pub fn blur_help(look: WindowLook) -> &'static str {
    if look.compositor_blur_off {
        crate::platform::blur::BLUR_OFF_HELP
    } else {
        crate::platform::blur::blur_help()
    }
}

/// A tool setting's helper line.
fn tool_help(setting: ToolSetting) -> &'static str {
    match setting {
        ToolSetting::Editor => {
            "Used by Edit in … for workspaces and reviews. A command-line editor opens as a pane; \
             an app opens in its own window. Shared with the TUI."
        }
        ToolSetting::DiffTool => {
            "Used by View Diff. A command-line tool opens as a pane; an app opens in its own window. \
             A project's review.diff_command comes first."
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

impl SettingsView {
    /// The General page's rows, top to bottom, under `page`. `theme_chip`:
    /// Theme's sliding selection while it moves to a new choice.
    pub(super) fn render_general(
        &self,
        page: Stateful<Div>,
        theme_chip: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = *cx.global::<Theme>();
        let chip = |label: &'static str, value: ThemePreference, current: ThemePreference, cx: &mut Context<Self>| {
            let id = SharedString::from(format!("settings-theme-{label}"));
            controls::segment(id.clone(), label, value == current, theme_chip.is_none(), &theme)
                .child(motion::probe(&self.theme_track, id))
                .on_click(cx.listener(move |this, _, window, cx| this.set_theme(value, window, cx)))
        };
        let current = self.theme;
        let floating = |bounds| motion::floating_chip(bounds, |d| controls::selected_segment(d, &theme));
        // The disabled Textbox (the Textbox at half opacity, as the
        // workspace dialog's Worktree location): plain text, nothing to
        // focus or type in. Browse sets the override, Reset clears it.
        let cli = controls::picker(
            div()
                .id("settings-cli-path")
                .debug_selector(|| "settings-cli-path".into())
                .flex_1()
                .min_w_0()
                .opacity(0.5)
                .child(controls::textbox(
                    div().flex_1().min_w_0().truncate().child(self.cli_shown(cx)),
                    false,
                    &theme,
                )),
            controls::form_button("settings-cli-browse", "Browse", &theme)
                .on_click(cx.listener(|this, _, window, cx| this.browse_cli(window, cx))),
        )
        .when(!self.cli_path.trim().is_empty(), |d| {
            d.child(
                controls::form_button("settings-cli-reset", "Reset", &theme)
                    .on_click(cx.listener(|this, _, _, cx| this.reset_cli(cx))),
            )
        });
        let switches = self.notifications;
        let toggle = |label: &'static str, switch: Switch, cx: &mut Context<Self>| {
            controls::checkbox(format!("settings-notify-{label}"), label, switches.get(switch), false, &theme)
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_switch(switch, cx)))
        };

        let shown_icon = self.app_icon.unwrap_or_default();
        page
            .child(controls::labeled_control(
                "Theme",
                // The frame's track hugs its items (2238:25533).
                controls::segmented_track(&theme)
                    .child(motion::origin_probe(&self.theme_track))
                    .children(theme_chip.map(floating))
                    .children(THEMES.map(|t| chip(theme_label(t), t, current, cx))),
                Some(theme_helper(theme.follows_omarchy().then(crate::theme::omarchy::current_name).flatten()).into()),
                &theme,
            ))
            .child(controls::labeled_control(
                "Contrast",
                self.contrast_slider.clone(),
                Some(
                    "Separates text and icons from the backgrounds: darker backgrounds and brighter \
                     text in Dark, lighter backgrounds and darker text in Light. Terminals keep their \
                     colors."
                        .into(),
                ),
                &theme,
            ))
            .child(self.render_translucency(&theme, cx))
            .child(controls::labeled_control(
                "App icon",
                controls::icon_choices().children(AppIcon::ALL.map(|icon| {
                    controls::icon_choice(
                        app_icon_selector(icon),
                        app_icon::tile_image(icon),
                        icon.label(),
                        icon == shown_icon,
                        &theme,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.set_app_icon(icon, cx)))
                })),
                Some(APP_ICON_HELP.into()),
                &theme,
            ))
            .child(controls::labeled_control(
                "Shelbi CLI",
                cli,
                Some(cli_help(crate::app::running_cli(cx), std::env::var_os("HOME").map(PathBuf::from)).into()),
                &theme,
            ))
            .child(self.render_tool(ToolSetting::Editor, &theme, window, cx))
            .child(self.render_tool(ToolSetting::DiffTool, &theme, window, cx))
            .child(controls::labeled_control(
                "Notifications",
                controls::checkbox_list()
                    .child(toggle(
                        "A workspace is waiting for input or permission",
                        Switch::WorkspaceBlocked,
                        cx,
                    ))
                    .child(toggle("A task is ready for review", Switch::ReviewReady, cx))
                    .child(toggle(
                        "The orchestrator is waiting for an answer",
                        Switch::OrchestratorWaiting,
                        cx,
                    )),
                Some(NOTIFICATIONS_HELP.into()),
                &theme,
            ))
    }

    /// A tool setting: its picker, the command field under it while Other
    /// command… is being typed for it, and its helper.
    fn render_tool(&self, setting: ToolSetting, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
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
            controls::picker(
                controls::textbox(div().flex_1().min_w_0().child(input), focused, theme)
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
                    })),
                controls::form_button(SharedString::from(format!("{prefix}-command-save")), "Save", theme)
                    .on_click(cx.listener(|this, _, window, cx| this.commit_command(window, cx))),
            )
        });
        let help = if typing {
            "A command line, with any flags (code --wait). Return saves it; Escape cancels; a blank \
             command uses the default."
        } else {
            tool_help(setting)
        };
        controls::labeled_control(
            setting.label(),
            div().flex().flex_col().gap(px(controls::CONTROL_GAP)).child(self.tool_select(setting)).children(field),
            Some(help.into()),
            theme,
        )
    }

    /// Window transparency and Background blur: a slider each, with a note
    /// in place of their helpers while Reduce Transparency holds the
    /// windows opaque.
    fn render_translucency(&self, theme: &Theme, cx: &App) -> impl IntoElement {
        let look = WindowLook::current(cx);
        let reduced = look.reduce_transparency;
        let help = |text: &'static str| (!reduced).then(|| SharedString::from(text));
        let adjustable = crate::platform::blur::radius_adjustable();
        let opacity_help = if adjustable {
            "How much of the desktop shows through the window. 100% is opaque."
        } else {
            // A compositor other than Hyprland blurs by its own rules.
            "How much of the desktop shows through the window. 100% is opaque. \
             Your compositor blurs what shows through."
        };
        // Hyprland's global blur is off: the slider is disabled, and its
        // helper says how to turn the blur on (the app never does).
        let blur_off = look.compositor_blur_off;
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(controls::labeled_control(
                "Window transparency",
                self.opacity_slider.clone(),
                help(opacity_help),
                theme,
            ))
            .when(adjustable, |d| {
                d.child(
                    div()
                        .when(blur_off, |d| d.debug_selector(|| "settings-blur-off".into()))
                        .child(controls::labeled_control(
                            "Background blur",
                            self.blur_slider.clone(),
                            help(blur_help(look)),
                            theme,
                        )),
                )
            })
            .when(reduced, |d| {
                d.child(
                    div()
                        .debug_selector(|| "settings-reduce-transparency".into())
                        .mt(px(-18.0))
                        .child(controls::helper(crate::platform::blur::opaque_note(), theme)),
                )
            })
    }
}

/// The Shelbi CLI field's helper line. `running`: the CLI the app runs and
/// whether a terminal finds it by name; one it doesn't (an install in
/// `~/bin` on a shell whose `PATH` lacks it) gets the line that fixes that.
/// The app never edits shell startup files itself.
pub fn cli_help(running: Option<(PathBuf, bool)>, home: Option<PathBuf>) -> String {
    let mut help = format!(
        "The `shelbi` binary the app runs, found on your login PATH, {} unless you pick one. \
         Takes effect on the next launch.",
        crate::platform::os::KNOWN_CLI_PLACES,
    );
    if let Some((cli, false)) = running {
        let dir = cli.parent().map(|d| d.to_path_buf()).unwrap_or_default();
        let shown = match home.as_deref().and_then(|h| dir.strip_prefix(h).ok()) {
            Some(rest) if rest.as_os_str().is_empty() => "$HOME".to_string(),
            Some(rest) => format!("$HOME/{}", rest.display()),
            None => dir.display().to_string(),
        };
        help.push_str(&format!(
            " Your shell's PATH doesn't include {}, so a terminal won't find shelbi: \
             add `export PATH=\"{shown}:$PATH\"` to ~/.zshrc (or your shell's startup file).",
            dir.display()
        ));
    }
    help
}

/// The Theme row's helper: on Omarchy, `Auto` paints from the active
/// Omarchy theme (named when known), and says so.
fn theme_helper(omarchy: Option<String>) -> String {
    let shared = "Shared with the TUI, which picks it up when it starts or opens Settings.";
    match omarchy {
        Some(name) if !name.is_empty() => format!("Auto follows the Omarchy theme ({name}). {shared}"),
        Some(_) => format!("Auto follows the Omarchy theme. {shared}"),
        None => shared.to_string(),
    }
}
