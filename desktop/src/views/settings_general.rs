//! Settings ▸ General (`Plans/desktop-settings-redesign.md`, "General
//! (Global)"): Tools (Editor, Diff tool, Shelbi CLI) and Notifications, on the
//! Settings scaffold ([`crate::views::settings_ui`]). The state these rows
//! edit, and its saves, belong to the settings view ([`super`]); this draws
//! the page.
//!
//! ```text
//!  Global                                                ✓ Saved   ⋯
//!  General
//!
//!  Tools            Editor · Diff tool · Default shell (Windows) · Shelbi
//!                   CLI, the missing-shell and PATH callouts
//!  Notifications    three switches
//!  Tailscale        Use Tailscale for machine status · Connect with Tailscale
//!                   SSH · Shelbi tag, the machines' table
//!  Simulators       How many may run at once · idb_companion · Set Up
//!                   Simulators… (`settings_sims.rs`)
//! ```
//!
//! Tailscale's group is the shared model's (`shelbi_app::settings::tailscale`):
//! one quiet row without a `tailscale` to run or while it's stopped.
//!
//! Display (Contrast, the windows' translucency), the theme and the App
//! icon are on Settings ▸ Appearance (`settings_appearance.rs`).

use std::path::PathBuf;

use gpui::{deferred, div, prelude::*, px, AnyElement, Context, Focusable, SharedString, Window};
use gpui_kit::component::input::{Escape, Input};
use shelbi_app::settings::general::{SaveStatus, ToolSetting};
use shelbi_app::settings::tailscale::{self, Group};
use shelbi_state::shells;

use super::{SettingsView, Switch};
use crate::elements::controls;
use crate::elements::placed::placed;
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;
use crate::views::settings_ui::{self as ui, CalloutTone};
use crate::views::tool_select;

/// The page's id: its scroll, and the prefix of its parts' selectors
/// (`settings-general-column`, `settings-general-title`, ...).
pub const PAGE_ID: &str = "settings-general";

/// Shelbi CLI's description.
pub const CLI_DESCRIPTION: &str = "Found on your login PATH unless you choose one. Takes effect on next launch.";

/// The Shelbi CLI reset's tooltip: what reset means.
pub const CLI_RESET_TOOLTIP: &str = "Use the one found automatically";

/// The Default shell row's id, and its Select's (Windows only).
pub const DEFAULT_SHELL_ID: &str = "settings-default-shell";

/// The Other command… field's description, while a command is typed.
pub const COMMAND_DESCRIPTION: &str = "A command with any flags, like code --wait. Blank uses the default.";

/// The Notifications section's description.
pub const NOTIFICATIONS_DESCRIPTION: &str = if crate::keys::MAC {
    "Only for what isn't already on screen. macOS asks permission the first time."
} else {
    "Only for what isn't already on screen. Sent to your notification daemon."
};

/// The Startup switch's label, description and row id (`restore-session`).
pub const RESTORE_SESSION_LABEL: &str = "Restore previous session on launch";
pub const RESTORE_SESSION_DESCRIPTION: &str =
    "Reopens your windows, their project tabs and shells. Off, Shelbi opens one window and keeps what was saved.";
pub const RESTORE_SESSION_ID: &str = "settings-restore-session";

/// The header ⋯ menu's one item.
pub const OPEN_CONFIG: &str = "Open config.yaml";

/// A tool setting's description.
pub fn tool_description(setting: ToolSetting) -> &'static str {
    match setting {
        ToolSetting::Editor => "Opens files from Edit in…. Terminal editors open in a pane.",
        ToolSetting::DiffTool => "Used by View Diff. A project's own diff command comes first.",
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
    /// The General page.
    pub(super) fn render_general(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx);
        // A config that won't read leaves the page read-only.
        let unread = !self.loaded && matches!(self.state, SaveStatus::Failed(_));
        let page = ui::page(PAGE_ID, "Global", "General", &theme)
            .track_scroll(&self.scroll)
            .save_indicator(self.save_indicator.clone())
            .menu(self.render_general_menu(&theme, cx));
        let page = match self.failure_callout(unread, &theme, cx) {
            Some(callout) => page.callout(callout),
            None => page,
        };
        page.child(self.render_tools(unread, &theme, window, cx))
            .child(self.render_startup(unread, &theme, window, cx))
            .child(self.render_notifications(unread, &theme, window, cx))
            .children(self.render_tailscale(unread, &theme, window, cx))
            .child(self.render_sims(unread, &theme, cx))
            .into_any_element()
    }

    /// A failed read or write, as a callout under the header with Retry;
    /// a Browse… refusal shows on its row instead.
    pub(super) fn failure_callout(
        &self,
        unread: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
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
                    .children(self.render_default_shell(unread, theme))
                    .child(
                        ui::row_inline("settings-general-cli", "Shelbi CLI", theme)
                            .description(CLI_DESCRIPTION)
                            .control(cli),
                    ),
            )
            .children(self.default_shell_notice(theme))
            .children(warning)
    }

    /// Default shell (Windows only): the installed shells, in a Select.
    fn render_default_shell(&self, unread: bool, theme: &Theme) -> Option<impl IntoElement> {
        (shells::offers_setting() && !self.tools.detected().shells.is_empty()).then(|| {
            ui::row_inline("settings-default-shell-row", shells::SETTING_LABEL, theme)
                .description(shells::SETTING_HINT)
                .disabled(unread)
                .control(self.shell_select())
        })
    }

    /// Why new terminals don't run the saved Default shell: it isn't
    /// installed any more.
    fn default_shell_notice(&self, theme: &Theme) -> Option<impl IntoElement> {
        if !shells::offers_setting() {
            return None;
        }
        let notice = self.tools.shell_picker().notice()?;
        Some(ui::callout("settings-default-shell-missing", CalloutTone::Warning, notice, theme))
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

    /// Startup: Restore previous session on launch, the whole row its hit
    /// area (`restore-session`).
    fn render_startup(&self, unread: bool, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focus = &self.restore_focus;
        let row = ui::row_inline(SharedString::from(format!("{RESTORE_SESSION_ID}-row")), RESTORE_SESSION_LABEL, theme)
            .disabled(unread)
            .description(RESTORE_SESSION_DESCRIPTION)
            .control(controls::settings_switch(
                RESTORE_SESSION_ID,
                self.restore_session,
                focus.is_focused(window),
                Some(SharedString::from(RESTORE_SESSION_ID)),
                theme,
            ));
        let weak = cx.entity().downgrade();
        let card = ui::card("settings-general-startup-card", theme).child(controls::toggle_row(
            RESTORE_SESSION_ID,
            focus,
            unread,
            row,
            move |_, cx| {
                let _ = weak.update(cx, |this, cx| this.toggle_restore_session(cx));
            },
        ));
        ui::section("settings-general-startup", theme).title("Startup").child(card)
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

    /// The Tailscale group, once the config and the first look for Tailscale
    /// are in: the switch, and while it's on and running the one for Tailscale
    /// SSH, the tag and the machines ([`super::tailscale_ssh`]). Without
    /// Tailscale, or while it's stopped, one row stands for all of it.
    fn render_tailscale(
        &mut self,
        unread: bool,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let group = self.tools.tailscale_group()?;
        let found = group != Group::NotFound;
        let label = group.line().unwrap_or(tailscale::STATUS_LABEL);
        let inert = unread || !found;
        let row = ui::row_inline("settings-tailscale-status-row", label, theme)
            .disabled(inert)
            .control(controls::settings_switch(
                TAILSCALE_SWITCH,
                found && self.tools.tailscale().enabled(),
                self.tailscale_focus.is_focused(window),
                Some(TAILSCALE_SWITCH.into()),
                theme,
            ));
        let row = if group.line().is_none() { row.description(tailscale::STATUS_HELP) } else { row };
        let weak = cx.entity().downgrade();
        let status = controls::toggle_row(TAILSCALE_SWITCH, &self.tailscale_focus, inert, row, move |_, cx| {
            let _ = weak.update(cx, |this, cx| this.toggle_tailscale(cx));
        });
        let mut card = ui::card("settings-general-tailscale-card", theme).child(status);
        let mut machines = Vec::new();
        if group == Group::On {
            card = card
                .child(self.render_ssh_switch(unread, theme, window, cx))
                .child(self.render_tailscale_tag(unread, theme, window, cx));
            machines = self.render_ssh_table(theme, window, cx);
        }
        let section = ui::section("settings-general-tailscale", theme).child(card).children(machines);
        Some(if group.line().is_none() {
            section.title(tailscale::TITLE).footnote(tailscale::SCOPE_NOTE)
        } else {
            section
        })
    }

    /// The Shelbi tag's row: a field saved on Return and when it loses the
    /// keyboard; Esc puts the saved tag back.
    fn render_tailscale_tag(
        &mut self,
        unread: bool,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.follow_tag(window, cx);
        let focused = self.tag_input.read(cx).focus_handle(cx).is_focused(window);
        let error = self.tools.draft_error().map(str::to_string);
        let input = Input::new(&self.tag_input)
            .appearance(false)
            .h_full()
            .px_0()
            .type_style(Type::Base)
            .text_color(theme.form_text);
        let field = match &error {
            Some(_) => controls::invalid_field(input, focused, theme),
            None => controls::field(input, focused, theme),
        };
        let field = controls::mono(field)
            .id("settings-tailscale-tag")
            .debug_selector(|| "settings-tailscale-tag".into())
            .w(px(ui::control_w::TEXT))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                this.cancel_tag(window, cx);
                cx.stop_propagation();
            }));
        ui::row_inline("settings-tailscale-tag-row", tailscale::TAG_LABEL, theme)
            .description(tailscale::TAG_HELP)
            .error(error)
            .disabled(unread)
            .control(field)
    }
}

/// The Tailscale switch's row: its id and selector, and the switch's hover.
const TAILSCALE_SWITCH: &str = "settings-tailscale-switch";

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
