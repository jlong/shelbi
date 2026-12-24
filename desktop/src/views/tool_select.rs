//! Settings ▸ General's Editor and Diff tool pickers: the Select
//! ([`crate::elements::select`]) over a [`ToolPicker`]'s entries.
//!
//! The menu lists the default (with what it runs now), the installed
//! command-line tools (with their command), the installed apps (with their
//! icons, as Finder shows them), the current setting when it is none of
//! those, then Browse… and Other command…, a check on the current one.
//! The Select's keys: Return, Space or ↓ on the closed trigger open it;
//! ↑ / ↓ move through it, typing jumps to a tool, Return picks and Escape
//! closes. A pick is announced as [`ToolSelectEvent::Picked`]; the settings
//! view carries it out through the shared model
//! (`shelbi_app::settings::general::GeneralForm`), which owns the entries,
//! the current choice and the save.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{prelude::*, Context, Entity, EventEmitter, FocusHandle, Focusable, Image, Subscription, Window};
use shelbi_app::settings::general::{PickerEntry, ToolPicker, ToolSetting};
use shelbi_state::tools::ToolOption;
use shelbi_state::ToolKind;

use crate::elements::select::{Leading, Select, SelectEvent, SelectGroup, SelectOption};

/// The open menu's least width: room for a tool's name and its command
/// beside it (the trigger itself is an inline row's 220).
const MENU_W: f32 = 320.0;

/// The apps' icons, by bundle path, as the pickers draw them.
pub type AppIcons = HashMap<PathBuf, Arc<Image>>;

/// The pixels an app icon is drawn at (16pt, 2x for Retina).
pub const APP_ICON_PX: u32 = 32;

/// What the picker tells its view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolSelectEvent {
    /// An entry was chosen from the menu.
    Picked(PickerEntry),
}

/// One tool setting's picker.
pub struct ToolSelect {
    setting: ToolSetting,
    picker: ToolPicker,
    icons: AppIcons,
    /// Whether it takes a pick (the config is read, no save in flight).
    enabled: bool,
    select: Entity<Select>,
    /// Whether the menu is open, as the Select last said.
    open: bool,
    _select_events: Subscription,
}

impl EventEmitter<ToolSelectEvent> for ToolSelect {}

impl Focusable for ToolSelect {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.select.read(cx).focus_handle(cx)
    }
}

/// The element ids' prefix for `setting`'s picker.
pub fn selector(setting: ToolSetting) -> &'static str {
    match setting {
        ToolSetting::Editor => "settings-editor",
        ToolSetting::DiffTool => "settings-diff-tool",
    }
}

impl ToolSelect {
    pub fn new(setting: ToolSetting, picker: ToolPicker, cx: &mut Context<Self>) -> Self {
        let select = cx.new(|cx| {
            let mut s = Select::new(selector(setting), cx);
            s.set_menu_width(MENU_W, cx);
            s.set_enabled(false, cx);
            s
        });
        let events = cx.subscribe(&select, |this: &mut Self, _, event: &SelectEvent, cx| match *event {
            SelectEvent::Picked(ix) => {
                if let Some(entry) = this.picker.entries().into_iter().nth(ix) {
                    cx.emit(ToolSelectEvent::Picked(entry));
                }
            }
            SelectEvent::OpenChanged(open) => this.open = open,
        });
        let mut this = ToolSelect {
            setting,
            picker,
            icons: AppIcons::new(),
            enabled: false,
            select,
            open: false,
            _select_events: events,
        };
        this.sync(cx);
        this
    }

    /// Show `picker` (the form changed: read, detected, saving, saved).
    pub fn set(&mut self, picker: ToolPicker, icons: &AppIcons, enabled: bool, cx: &mut Context<Self>) {
        if self.picker != picker || self.enabled != enabled || self.icons.len() != icons.len() {
            self.picker = picker;
            self.icons = icons.clone();
            self.enabled = enabled;
            self.sync(cx);
            cx.notify();
        }
    }

    /// The picker shown.
    #[cfg(test)]
    pub fn picker(&self) -> &ToolPicker {
        &self.picker
    }

    #[cfg(any(test, feature = "visual-check"))]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Open the menu, the current choice as the keyboard's row.
    #[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.select.update(cx, |s, cx| s.open(window, cx));
    }

    /// Close the menu.
    #[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.select.update(cx, |s, cx| s.close(cx));
    }

    fn icon(&self, tool: &ToolOption) -> Leading {
        match tool.app_path.as_ref().and_then(|p| self.icons.get(p)) {
            Some(image) => Leading::Image(image.clone()),
            None => Leading::Loading,
        }
    }

    /// A tool as a row: an app with its icon, a command-line tool with its
    /// command after it.
    fn tool_option(&self, tool: &ToolOption) -> SelectOption {
        let label = PickerEntry::Tool(tool.clone()).label(self.setting);
        let option = SelectOption::new(label);
        match tool.kind {
            ToolKind::App => option.leading(self.icon(tool)),
            ToolKind::Cli => match tool.choice.command() {
                Some(command) => option.detail(command.to_string()),
                None => option,
            },
        }
    }

    /// Hand the Select the picker's entries, in the menu's groups (their
    /// order is the entries' order, so a pick's index is the entry's), the
    /// current one, and the trigger's label.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let picker = &self.picker;
        let default = SelectOption::new(PickerEntry::Default.label(self.setting));
        let default = match &picker.default_detail {
            Some(detail) => default.detail(detail.clone()),
            None => default,
        };
        let tools = |list: &[ToolOption]| list.iter().map(|t| self.tool_option(t)).collect::<Vec<_>>();
        let groups = vec![
            SelectGroup::new(vec![default]),
            SelectGroup::new(tools(&picker.cli)).heading("Terminal"),
            SelectGroup::new(tools(&picker.apps)).heading("Applications"),
            SelectGroup::new(picker.custom.iter().map(|t| self.tool_option(t)).collect()).heading("Yours"),
            SelectGroup::new(vec![
                SelectOption::new(PickerEntry::Browse.label(self.setting)),
                SelectOption::new(PickerEntry::OtherCommand.label(self.setting)),
            ])
            .rule_before()
            .pinned(),
        ];
        // The trigger: the current choice in words, an app with its icon.
        let selected = picker.selected();
        let current_icon = match picker.entries().into_iter().nth(selected) {
            Some(PickerEntry::Tool(t)) if matches!(t.kind, ToolKind::App) => Some(self.icon(&t)),
            _ => None,
        };
        let mut value = SelectOption::new(picker.current_label());
        value.leading = current_icon;
        let enabled = self.enabled;
        self.select.update(cx, |s, cx| {
            s.set_groups(groups, cx);
            s.set_selected(Some(selected), cx);
            s.set_value(Some(value), cx);
            s.set_enabled(enabled, cx);
        });
    }
}

impl Render for ToolSelect {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.select.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;
    use gpui::{div, px};
    use gpui::{Entity, TestAppContext, VisualTestContext, WindowAppearance};
    use shelbi_app::settings::general::{GeneralForm, Preferences};
    use shelbi_state::tools::DetectedTools;
    use shelbi_state::{ThemePreference, ToolChoice};
    use std::cell::RefCell;
    use std::rc::Rc;

    fn option(name: &str, choice: ToolChoice) -> ToolOption {
        ToolOption { name: name.into(), ..ToolOption::custom(&choice) }
    }

    pub(crate) fn detected() -> DetectedTools {
        DetectedTools {
            editors: vec![
                option("Neovim", ToolChoice::Command("nvim".into())),
                option("Zed", ToolChoice::app("/Applications/Zed.app")),
            ],
            diff_tools: vec![],
            git_difftool: Some("vimdiff".into()),
            ..DetectedTools::default()
        }
    }

    /// The theme and widgets set up, and the Editor's picker as detected.
    fn editor_picker(cx: &mut TestAppContext) -> ToolPicker {
        cx.update(|cx| {
            cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let mut form = GeneralForm::default();
        form.load(Ok(Preferences::default()), None);
        form.set_detected(detected());
        form.picker(ToolSetting::Editor)
    }

    fn select(cx: &mut TestAppContext) -> (Entity<ToolSelect>, VisualTestContext, Rc<RefCell<Vec<PickerEntry>>>) {
        let picker = editor_picker(cx);
        let window = cx.add_window(|_, cx| {
            let mut s = ToolSelect::new(ToolSetting::Editor, picker.clone(), cx);
            s.set(picker, &AppIcons::new(), true, cx);
            s
        });
        let select = window.root(cx).unwrap();
        let picked = Rc::new(RefCell::new(Vec::new()));
        let sink = picked.clone();
        cx.update(|cx| {
            cx.subscribe(&select, move |_, event: &ToolSelectEvent, _| match event {
                ToolSelectEvent::Picked(e) => sink.borrow_mut().push(e.clone()),
            })
            .detach()
        });
        let vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();
        (select, vcx, picked)
    }

    #[gpui::test]
    fn the_keyboard_opens_moves_and_picks(cx: &mut TestAppContext) {
        let (select, mut cx, picked) = select(cx);
        select.update_in(&mut cx, |s, window, cx| s.open(window, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-editor-menu").is_some(), "the menu draws");
        // Default is current: ↓ moves to Neovim, ↓ again to Zed.
        cx.simulate_keystrokes("down down enter");
        cx.run_until_parked();
        assert_eq!(
            *picked.borrow(),
            [PickerEntry::Tool(option("Zed", ToolChoice::app("/Applications/Zed.app")))]
        );
        assert!(!select.read_with(&cx, |s, _| s.is_open()), "a pick closes the menu");
    }

    #[gpui::test]
    fn the_menu_lists_default_tools_apps_browse_and_other(cx: &mut TestAppContext) {
        let (select, mut cx, picked) = select(cx);
        select.update_in(&mut cx, |s, window, cx| s.open(window, cx));
        cx.run_until_parked();
        for row in ["0", "1", "2", "3", "4"].map(|ix| &*format!("settings-editor-option-{ix}").leak()) {
            assert!(cx.debug_bounds(row).is_some(), "{row} draws");
        }
        assert!(cx.debug_bounds("settings-editor-option-5").is_none());
        // Other command… is the last row; Escape closes without a pick.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(picked.borrow().is_empty());
        select.update_in(&mut cx, |s, window, cx| s.open(window, cx));
        cx.run_until_parked();
        let other = cx.debug_bounds("settings-editor-option-4").unwrap();
        cx.simulate_click(other.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(*picked.borrow(), [PickerEntry::OtherCommand]);
    }

    #[gpui::test]
    fn a_disabled_picker_doesnt_open(cx: &mut TestAppContext) {
        let (select, mut cx, _) = select(cx);
        select.update_in(&mut cx, |s, window, cx| {
            let picker = s.picker().clone();
            s.set(picker, &AppIcons::new(), false, cx);
            s.open(window, cx);
        });
        assert!(!select.read_with(&cx, |s, _| s.is_open()));
    }

    /// A picker `top` down a window `height` tall, as Settings ▸ General
    /// lays one out further down the page.
    struct Page {
        select: Entity<ToolSelect>,
        top: f32,
    }

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().pt(px(self.top)).pl(px(16.0)).child(self.select.clone())
        }
    }

    fn on_page(cx: &mut TestAppContext, top: f32, height: f32) -> (Entity<ToolSelect>, VisualTestContext) {
        let picker = editor_picker(cx);
        let window = cx.add_window(|_, cx| {
            let select = cx.new(|cx| {
                let mut s = ToolSelect::new(ToolSetting::Editor, picker.clone(), cx);
                s.set(picker, &AppIcons::new(), true, cx);
                s
            });
            Page { select, top }
        });
        let select = window.root(cx).unwrap().read_with(cx, |p, _| p.select.clone());
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.simulate_resize(gpui::size(px(800.0), px(height)));
        vcx.run_until_parked();
        select.update_in(&mut vcx, |s, window, cx| s.open(window, cx));
        vcx.run_until_parked();
        (select, vcx)
    }

    #[gpui::test]
    fn near_the_windows_bottom_the_menu_opens_above_its_button(cx: &mut TestAppContext) {
        let (_, mut cx) = on_page(cx, 520.0, 600.0);
        let button = cx.debug_bounds("settings-editor-button").unwrap();
        let menu = cx.debug_bounds("settings-editor-menu").unwrap();
        assert!(menu.bottom() <= button.top(), "above the button: {menu:?} over {button:?}");
        assert!(menu.top() >= px(8.0), "inside the window: {menu:?}");
    }

    #[gpui::test]
    fn near_the_windows_top_the_menu_still_opens_below(cx: &mut TestAppContext) {
        let (_, mut cx) = on_page(cx, 16.0, 600.0);
        let button = cx.debug_bounds("settings-editor-button").unwrap();
        let menu = cx.debug_bounds("settings-editor-menu").unwrap();
        assert_eq!(menu.top(), button.bottom() + px(4.0), "4pt under the button");
    }

    #[gpui::test]
    fn in_a_short_window_the_menu_scrolls_and_the_keyboard_keeps_its_row_in_view(cx: &mut TestAppContext) {
        // Room for a few rows below; the menu has five entries, two
        // headings and a rule.
        let (_, mut cx) = on_page(cx, 16.0, 180.0);
        let menu = cx.debug_bounds("settings-editor-menu").unwrap();
        assert!(menu.bottom() <= px(172.0), "capped 8pt from the window's edge: {menu:?}");
        // Down to Other command…, the last row: it scrolls into view (the
        // headings before it count among the menu's children).
        cx.simulate_keystrokes("down down down down");
        cx.run_until_parked();
        let other = cx.debug_bounds("settings-editor-option-4").unwrap();
        assert!(
            other.top() >= menu.top() && other.bottom() <= menu.bottom(),
            "the keyboard's row shows: {other:?} in {menu:?}"
        );
        // And back up to the top.
        cx.simulate_keystrokes("up up up up");
        cx.run_until_parked();
        let default = cx.debug_bounds("settings-editor-option-0").unwrap();
        assert!(default.top() >= menu.top(), "the first row shows again: {default:?} in {menu:?}");
    }
}
