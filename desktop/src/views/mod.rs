//! Views: the gpui renderings of `shelbi-app`'s navigation and view models.
//! Each is filled by its own subtask:
//!
//! - sidebar, project switching, the refresh pipeline into gpui, settings:
//!   **`dt-shell-sidebar`**
//! - chat (the orchestrator's terminal, full height): **`dt-chat-view`**
//!   (landed: `chat.rs`)
//! - issues board and task detail: **`dt-issues-board`** (landed:
//!   `issues.rs` draws the board over the toolkit-free `board_state.rs`,
//!   `task_detail.rs` the detail, `external_edit.rs` its body helper;
//!   `markdown.rs` renders the Changelog's descriptions; drag and drop:
//!   **`dt-board-dnd`**; which gesture scrolls the board and which a
//!   column: **`dt-board-scroll-axes`**,
//!   `board_scroll.rs`; each column a virtualized list so a board of a
//!   thousand cards stays at frame rate: **`dt-board-perf`**, `board_list.rs`)
//! - activity feed and machines: **`dt-activity-machines`** (landed:
//!   `activity.rs` over the toolkit-free `activity_state.rs`, `machines.rs`
//!   over `machines_state.rs`, both from `shelbi-app`'s shared models)
//! - workspace (agent terminal + header, remote workspaces):
//!   **`dt-workspace-view`** (landed: `workspace.rs`; the
//!   attach/restart/reconnect machine both it and the chat use is
//!   `session_view.rs`)
//! - review panel with the editor and diff sessions: **`dt-review-view`**
//!   (landed: `review.rs`, over `shelbi_app::review`'s panel model, its
//!   navigation, and the load flow the window drives)
//! - command palette and overlays (error log, review load, reject reason,
//!   Zen intro, add project): **`dt-palette-overlays`** (landed: `palette.rs`
//!   and `overlay/`, over the shared `shelbi_app::overlay` state machines)
//! - the project list the switcher's menu and the palette's Projects column
//!   share, with its open-project dots: **`dt-switcher-palette-icons`**
//!   (`project_menu`)
//! - the review panel taking the sidebar's column, with the push between
//!   them: **`dt-review-replaces-sidebar`** (`column_swap`)
//! - the Workspace and Review panels drawn to the Navigation component's
//!   task states, with the pieces they share: **`dt-figma-task-panels`**
//!   (`task_panel`)
//! - Settings split into pages, with its own sidebar in the column:
//!   **`dt-settings-sections`** (`settings_nav`); the redesign's scaffold
//!   every page is built from (page, section, card, rows, callout, empty
//!   and loading states): **`settings-redesign-c01`** (`settings_ui`)
//! - Settings ▸ Workflows and the workflow editor: **`dt-wf-settings-index`**
//!   (`workflows`), **`dt-wf-editor-form`** (`workflow_editor`, its Form),
//!   **`dt-wf-editor-builder`** (`workflow_builder`, the Builder canvas over
//!   `workflow_graph`'s layout and `workflow_builder_state`, both shared
//!   with the TUI's Builder since `tui-workflow-editor-builder`)
//! - Settings ▸ Workspaces, the pool and its machines as configuration:
//!   **`dt-workspace-settings-index`** (`workspaces`, over
//!   `shelbi_app::settings::workspaces`); its New / Edit workspace dialogs
//!   and the removal confirmation: **`dt-workspace-settings-forms`**
//!   (`workspace_dialog`, over `shelbi_app::settings::workspace_form`; both
//!   states shared with the TUI since `tui-settings-workspaces`)
//!
//! - bootstrap progress, failure screens, and the relaunch bar:
//!   **`dt-platform-bootstrap`** (`bootstrap`)
//! - the first launch's CLI check, install, and Ready before the Add Project
//!   wizard: **`dt-wizard-cli-setup`** (`cli_setup`)
//! - the new-release notice: **`dt-packaging`** (`update`)
//! - About Shelbi and the Acknowledgements window it opens:
//!   **`dt-about-bundled-software`** (`about`, `bundled_software`, over
//!   `crate::licenses`)
//! - Contact Us, the feedback dialog the sidebar footer's megaphone and
//!   Help ▸ Send Feedback… open: **`dt-feedback-dialog`** (`feedback`, over
//!   the shared `shelbi_app::feedback` and `crate::platform::feedback`)
//! - the launch window a start with no daemon opens, and the Connect to
//!   Remote Session dialog: **`launch-desktop`** (`launch`, `connect_remote`,
//!   over `shelbi_app::launch` and `crate::platform::launch`)
//! - a remote Shelbi's project in its own window, reconnecting when `ssh`
//!   drops: **`launch-remote-connect`** (`remote_session`, over
//!   `shelbi_app::launch::terminal`)
//!
//! Views read view models and invoke registry commands through
//! `crate::commands`; they never hold domain logic of their own.

pub mod about;
pub mod add_project;
pub mod activity;
pub mod sim_view;
pub mod activity_labels;
mod activity_list;
pub mod activity_reader;
pub mod activity_state;
pub mod agents;
pub mod agents_state;
pub mod agent_editor;
pub mod agent_editor_state;
pub mod board_list;
pub mod board_scroll;
pub mod bootstrap;
pub mod bundled_software;
pub mod changelog;
pub mod changelog_storage;
pub mod changelog_strip;
pub mod changelog_video;
pub mod cli_setup;
pub mod board_state;
pub mod chat;
pub mod column_swap;
pub mod diff_view;
pub mod connect_remote;
pub mod host_setup;
pub mod doc_editor;
pub mod estimate_bar;
pub mod scroll_keys;
pub mod session_view;
pub mod toast;
pub mod workspace;
pub mod external_edit;
pub mod far_editor;
pub mod feedback;
pub mod floating_pane;
pub mod harness_picker;
pub mod image_menu;
pub mod sim_pill_menu;
pub mod new_task;
pub mod font_picker;
pub mod issues;
pub mod issues_settings;
pub mod docs;
pub mod docs_onboarding;
pub mod docs_settings;
pub mod job_panel;
pub mod jobs;
pub mod jobs_reminders;
pub mod list_screen;
pub mod keybindings;
pub mod launch;
pub mod linear_fields;
pub mod machines;
pub mod machines_state;
pub mod machine_form;
pub mod machine_form_state;
pub mod machine_switcher;
pub mod markdown;
pub mod onboarding;
pub mod prereqs;
pub mod name_field;
pub mod navigation;
pub mod orchestrator;
pub mod orchestrator_switch;
pub mod overlay;
pub mod pane_session;
pub mod pane_split;
pub mod pane_width;
pub mod palette;
// Installed only off macOS (`main`), where gpui has no native alert; its
// tests still run on a Mac.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub mod prompt;
pub mod properties;
pub mod project_menu;
pub mod reminders;
pub mod remote_session;
pub mod result_review;
pub mod review;
pub mod tab_bar;
pub mod tab_drag;
pub mod tab_tearoff;
pub mod tailnet_menu;
pub mod task_detail;
pub mod task_panel;
pub mod settings;
pub mod sim_setup;
pub mod ssh_dialog;
pub mod settings_nav;
pub mod settings_phones;
pub mod settings_ui;
pub mod shell_tab;
pub mod terminal_preview;
pub mod tool_select;
pub mod tracker_connect;
mod tracker_steps;
pub mod rule_sheet;
pub mod tracker_section;
pub mod sidebar;
pub mod sidebar_reveal;
pub mod update;
mod version_tag;
pub mod workflows;
pub mod workflows_state;
pub mod workspace_dialog;
pub mod workspaces;
pub mod workflow_editor;
pub mod workflow_editor_state;
mod workflow_builder;
pub mod workflow_builder_state;
pub mod workflow_graph;
