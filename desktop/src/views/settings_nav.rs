//! The settings sidebar: it stands in the app sidebar's column while
//! Settings is open, as the task panels do (`column_swap`). Its layout is the
//! Settings redesign's Navigation (`docs:Plans/desktop-settings-redesign.md`).
//!
//! It starts under the window's tab bar, like the app sidebar. Top to
//! bottom: the header row (the back button beside the Settings title, in
//! Large/Semibold, then Search and Toggle sidebar, as the app sidebar's),
//! then each section of `shelbi_app::settings::SECTIONS` in order: its header and its pages' nav rows,
//! each with its ⌃N. The Global section (General, Keybindings, Terminal:
//! this Mac's `config.yaml` and `keys.yaml`), then the project section,
//! headed by the shown project's name (the tab bar switches projects, and a
//! switch reopens Settings on the new project): Project, Orchestrator,
//! Agents, Issues, Documentation, Workflows, Workspaces and Navigation (the
//! tenth and eleventh pages, so they have no ⌃N). With no project open, the
//! project section is left out. Both headers share one quiet style, and a 24pt gap
//! separates the sections, with no divider. No footer: no Zen pill and no
//! settings gear.
//!
//! [`SettingsNav`] (from `shelbi_app::settings`, shared with the TUI) is the
//! toolkit-free part: the page shown and the row the keys moved to.

use gpui::{div, prelude::*, px, AnyElement, Bounds, Context, Pixels, SharedString};

use super::sidebar::{self, nav_item, SidebarEvent, SidebarHost};
use super::task_panel;
use crate::assets::{icons, Icon};
use crate::keys::row_hotkey;
use crate::theme::motion::{self, SharedTrack};
use crate::theme::style::{self, Type, Typography, ROW_RADIUS};
use crate::theme::Theme;

// The pages, their sections and numbers, and the sidebar's navigation are
// shared with the TUI (`shelbi_app::settings`); this client offers every page
// (`SettingsNav::default`).
pub use shelbi_app::settings::{Header, PageSet, SettingsNav, SettingsPage};

/// How a page looks in this client: its icon and its nav row's selector.
pub trait PageLook {
    fn icon(self) -> Icon;
    fn selector(self) -> &'static str;
}

impl PageLook for SettingsPage {
    fn icon(self) -> Icon {
        match self {
            SettingsPage::General => icons::WRENCH_SCREWDRIVER,
            SettingsPage::Appearance => icons::SWATCH,
            SettingsPage::Keybindings => icons::KEYBOARD_KEY,
            SettingsPage::Terminal => icons::COMMAND_LINE,
            SettingsPage::Phones => icons::DEVICE_PHONE_MOBILE,
            SettingsPage::Workspaces => icons::FOLDER,
            SettingsPage::Workflows => icons::VIEW_COLUMNS,
            SettingsPage::Agents => icons::ROBOT,
            SettingsPage::Orchestrator => icons::CHAT_BUBBLE_OVAL_LEFT_ELLIPSIS,
            SettingsPage::Properties => icons::FOLDER,
            // The sidebar's Issues view's stack.
            SettingsPage::Issues => icons::RECTANGLE_STACK,
            SettingsPage::Docs => icons::BOOK_OPEN,
            // The sidebar's Changelog row's rocket.
            SettingsPage::Changelog => icons::ROCKET_LAUNCH,
            // The sidebar's own list.
            SettingsPage::Navigation => icons::QUEUE_LIST,
        }
    }

    fn selector(self) -> &'static str {
        match self {
            SettingsPage::General => "settings-nav-general",
            SettingsPage::Appearance => "settings-nav-appearance",
            SettingsPage::Keybindings => "settings-nav-keybindings",
            SettingsPage::Terminal => "settings-nav-terminal",
            SettingsPage::Phones => "settings-nav-phones",
            SettingsPage::Workspaces => "settings-nav-workspaces",
            SettingsPage::Workflows => "settings-nav-workflows",
            SettingsPage::Agents => "settings-nav-agents",
            SettingsPage::Orchestrator => "settings-nav-orchestrator",
            SettingsPage::Properties => "settings-nav-properties",
            SettingsPage::Issues => "settings-nav-issues",
            SettingsPage::Docs => "settings-nav-docs",
            SettingsPage::Changelog => "settings-nav-changelog",
            SettingsPage::Navigation => "settings-nav-navigation",
        }
    }
}

/// A section's header (the redesign's Navigation): "Global" and the
/// project's name alike, in Small/Medium `muted`, 28pt tall. It sits 12pt in
/// like the rows' column, its label on the rows' 8pt left padding so it
/// lines up with their icons; 8pt above the first section's and 24pt above
/// the next (counting the rows' 8pt below), with no divider between them.
fn section_header(label: SharedString, first: bool, project: bool, theme: &Theme) -> impl IntoElement {
    div()
        .flex()
        .flex_none()
        .px(px(12.0))
        .pt(px(if first { 8.0 } else { SECTION_GAP - ROWS_PAD_Y }))
        .when(project, |d| d.debug_selector(|| "settings-project".into()))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_1()
                .min_w_0()
                .items_center()
                .h(px(SECTION_HEADER_H))
                .px(px(sidebar::NAV_ITEM_PAD_LEFT))
                .when(project, |d| d.debug_selector(|| "settings-project-label".into()))
                .truncate()
                .type_style(Type::SmallMedium)
                .text_color(theme.muted)
                .child(div().debug_selector(|| "settings-section-text".into()).min_w_0().truncate().child(label)),
        )
}

/// A section header's height.
const SECTION_HEADER_H: f32 = 28.0;
/// The space between one section's last row and the next section's header.
const SECTION_GAP: f32 = 24.0;
/// The rows' column's padding above its first row and below its last.
const ROWS_PAD_Y: f32 = 8.0;

/// The settings sidebar. `chip` is the sliding selection while it moves
/// (measured on `track`); `project` is the shown project's name (`None` with
/// no project open, which leaves its section out);
/// `palette_chord` the header's Search names.
pub fn render<H: SidebarHost>(
    nav: SettingsNav,
    chip: Option<Bounds<Pixels>>,
    track: &SharedTrack,
    project: Option<SharedString>,
    palette_chord: &str,
    theme: &Theme,
    cx: &mut Context<H>,
) -> AnyElement {
    let back = task_panel::back_button("settings-back", false, theme)
        .tooltip(style::tooltip("Back (Esc)"))
        .on_click(cx.listener(|this, _, window, cx| {
            this.sidebar_event(SidebarEvent::LeaveSettings, window, cx)
        }));
    let title = div()
        .flex()
        .flex_row()
        .flex_1()
        .min_w_0()
        .items_center()
        .h(px(24.0))
        // Large/Semibold, the project name's style below and the app
        // sidebar's header's.
        .debug_selector(|| "settings-title".into())
        .truncate()
        .type_style(Type::LargeSemibold)
        .text_color(theme.foreground)
        .child("Settings");
    // The header row (2252:27533): the back button and the title 12pt
    // apart, 12pt in, then Search and Toggle sidebar.
    let header = sidebar::header_row(
        div().flex().flex_row().flex_1().min_w_0().items_center().gap(px(12.0)).child(back).child(title),
        sidebar::HEADER_PAD_LEFT,
        Some(sidebar::search_button("settings-search", palette_chord, theme).on_click(cx.listener(
            |this, _, window, cx| this.sidebar_event(SidebarEvent::OpenSearch, window, cx),
        ))),
        sidebar::toggle_button("settings-toggle", Some(true), theme).on_click(cx.listener(
            |this, _, window, cx| this.sidebar_event(SidebarEvent::Collapse, window, cx),
        )),
    )
    .debug_selector(|| "settings-header".into());
    let selected = nav.selected();
    let inline = chip.is_none();
    let sections = nav
        .available()
        .sections()
        .into_iter()
        .filter_map(|section| {
            let title = match section.header {
                Header::Title(title) => title.into(),
                Header::Project => project.clone()?,
            };
            Some((section, title))
        })
        .enumerate()
        .map(|(ix, (section, title))| {
            let rows: Vec<_> = section
                .pages
                .iter()
                .map(|&page| {
                    let id = page.selector();
                    let on = page == selected;
                    let painted = style::row_state_rounded(
                        div()
                            .id(id)
                            .debug_selector(move || id.into())
                            .text_color(theme.foreground),
                        id,
                        on,
                        false,
                        inline,
                        px(ROW_RADIUS),
                        theme,
                    )
                    .child(motion::probe(track, id))
                    .when(on, |d| {
                        d.child(
                            div()
                                .debug_selector(|| "settings-nav-selection".into())
                                .absolute()
                                .size_0(),
                        )
                    });
                    // The frame's hotkeys sit at the row's padding, no inset of their own.
                    // A page past the ninth has no number.
                    let hotkey = page
                        .shortcut()
                        .map(|n| style::hotkey(&row_hotkey(n), theme).px_0().into_any_element());
                    nav_item(painted, page.icon(), page.label(), hotkey, on, theme).on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.sidebar_event(SidebarEvent::ShowSettingsPage(page), window, cx)
                        }),
                    )
                })
                .collect();
            let first = ix == 0;
            let header = section_header(title, first, section.header == Header::Project, theme);
            div()
                .flex()
                .flex_col()
                .flex_none()
                .child(header)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .gap(px(4.0))
                        .px(px(12.0))
                        .pt(px(4.0))
                        .pb(px(ROWS_PAD_Y))
                        .children(rows),
                )
        })
        .collect::<Vec<_>>();
    // One layer under every section's rows, so the chip slides between
    // sections as within one.
    let sections = div()
        .relative()
        .flex()
        .flex_col()
        .flex_none()
        .child(motion::origin_probe(track))
        .children(chip.map(|b| {
            style::sliding_nav_chip(b, theme)
        }))
        .children(sections);
    div()
        .id("settings-sidebar")
        .debug_selector(|| "settings-sidebar".into())
        .flex()
        .flex_col()
        .size_full()
        .bg(theme.nested(theme.sidebar))
        .text_color(theme.foreground)
        .type_style(Type::Base)
        .child(header)
        .child(sections)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_has_its_own_selector_and_icon_but_project_shares_the_folder() {
        let all: Vec<_> = shelbi_app::settings::pages().collect();
        let selectors: std::collections::HashSet<_> = all.iter().map(|p| p.selector()).collect();
        assert_eq!(selectors.len(), all.len());
        // Project (`settings-project-rename`) took the folder Workspaces
        // already draws, until Workspaces gets an icon of its own: the one
        // pair that may share.
        let icons: Vec<String> = all
            .iter()
            .filter(|p| **p != SettingsPage::Workspaces)
            .map(|p| format!("{:?}", p.icon()))
            .collect();
        let distinct: std::collections::HashSet<_> = icons.iter().collect();
        assert_eq!(distinct.len(), all.len() - 1);
        // This client offers every page, numbered ⌃1 to ⌃9 in sidebar order
        // (the last five have no number).
        assert_eq!(SettingsNav::default().available(), shelbi_app::settings::PageSet::ALL);
        assert_eq!(
            all.iter().map(|p| p.shortcut()).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5, 6, 7, 8, 9].map(Some).into_iter().chain([None; 5]).collect::<Vec<_>>()
        );
        assert_eq!(SettingsPage::Appearance.icon(), icons::SWATCH);
        assert_eq!(SettingsPage::Appearance.selector(), "settings-nav-appearance");
        // The redesign's icons: Project's folder, Agents' robot (John's drawing).
        assert_eq!(SettingsPage::Properties.icon(), icons::FOLDER);
        assert_eq!(SettingsPage::Agents.icon(), icons::ROBOT);
        assert_eq!(SettingsPage::Orchestrator.icon(), icons::CHAT_BUBBLE_OVAL_LEFT_ELLIPSIS);
        assert_eq!(SettingsPage::Workspaces.icon(), icons::FOLDER);
        assert_eq!(SettingsPage::Workflows.icon(), icons::VIEW_COLUMNS);
        assert_eq!(SettingsPage::Issues.icon(), icons::RECTANGLE_STACK);
        assert_eq!(SettingsPage::Docs.icon(), icons::BOOK_OPEN);
        assert_eq!(SettingsPage::Changelog.icon(), icons::ROCKET_LAUNCH);
        assert_eq!(SettingsPage::Navigation.icon(), icons::QUEUE_LIST);
    }
}
