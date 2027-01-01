//! The shared Shelbi application model.
//!
//! This crate is the toolkit-independent core that both the single-process
//! TUI and the later desktop app render. It owns:
//!
//! - [`nav`] — the model of what a client is looking at: the current
//!   project, the sidebar selection, the current main view, focus, and
//!   overlay state. Per-client state ([`nav::ClientState`]) is separate
//!   from global one-shot flags ([`nav::GlobalFlags`]).
//! - [`command`] — a real typed command registry that replaces the
//!   palette's string-prefix dispatch. Each command has an id, a title,
//!   typed arguments, an availability check against the current model, and
//!   an [`Effect`](exec::Effect) it produces.
//! - [`changelog`] — the Changelog page: the project's shipped entries with
//!   their links resolved, search, paging, and a watch that says when to
//!   read again.
//! - [`board`] — the issues board's shared semantics (columns, status
//!   resolution, legal moves, card order, filters) and its background reads.
//! - [`view`] — plain-data view models for the sidebar, issues board,
//!   activity feed, machines list, review panel, and error log, built from
//!   the existing `shelbi-state` readers.
//! - [`review`] — the review interface: the panel's model and navigation,
//!   and the load / queue flow that opens a review.
//! - [`overlay`] — the overlays' state machines (palette, error log,
//!   review load, reject reason, Zen intro, add project), keyed on
//!   toolkit-free chords so both clients drive the same decision tables;
//!   [`command_model`] builds the palette's inputs from live state.
//! - [`settings`] — Settings' pages and sections, the settings sidebar's
//!   navigation over the pages a client offers, and the hooks a page uses
//!   for background loads and saves and the unsaved-edits leave prompt.
//! - [`new_task`] — the New task dialog: the draft, its pickers, the
//!   create request and the orchestrator write-up hand-off, shared by both
//!   clients' dialogs.
//! - [`feedback`] — Contact Us: the form's state, what a report sends
//!   and how, shared by the desktop's dialog and the TUI's.
//! - [`text_area`] — a multi-line text buffer with a caret, for the editors
//!   both clients' toolkit-free states type into.
//! - [`theme`] — the named color tokens (dark and light) both clients
//!   paint with, and the `theme:` preference resolution.
//! - [`diff`] — Shelbi's own diff view: reading a changeset on any machine,
//!   its model, comments, keys and state machine, for both clients to draw.
//! - [`refresh`] — a runtime-agnostic background refresh worker that reads
//!   state off the caller's thread and publishes immutable snapshots over a
//!   channel. Threads and channels only, so a gpui client can consume it
//!   without tokio. [`changes`] is its wake source: a hub-socket subscriber
//!   for the daemon's board/workspace change notifications; [`layout_sub`]
//!   is the same for its layout events (a review slot opening or closing).
//! - [`session`] — showing a session in a main area: naming
//!   ([`session::SessionRef`]), attach with the relaunch-tolerant connect
//!   classification, and the per-pane restart controller over
//!   [`supervision`], the crash-loop core the daemon poller shares.
//! - [`launch`] — the launch screen: the startup routing between it and a
//!   project, its model (local projects, recent remote sessions), the recent
//!   remote sessions store, and the remote connection seam.
//! - [`task_session`] — which running agent session belongs to a task (the
//!   workspace working it, or the review slot it is loaded onto), for a
//!   task detail that shows it.
//! - [`about`] — About Shelbi's words and links (the tagline, the project's
//!   URLs, the copyright and license), so both clients' About screens read
//!   the same.
//! - [`source`] — the seam between a client's views and every read they
//!   make of a project ([`source::ProjectSource`]), named by a
//!   [`source::ProjectKey`], and the window's link for everything that isn't
//!   a read ([`source::ProjectLink`]).
//! - [`panes`] — split panes: a tab's layout tree of panes (the main pane
//!   and session panes), its operations, the solver that places panes and
//!   dividers in points or cells, and the per-project `panes.json` store.
//! - [`licenses`] — Acknowledgements: the bundled software's entries and
//!   license tables, the search / selection browser over them, and a
//!   license text's paragraph layout.
//!
//! # No UI toolkit
//!
//! Nothing here depends on ratatui, crossterm, or gpui, directly or
//! transitively. The key-chord type it leans on lives in `shelbi-state`,
//! which was moved off crossterm for exactly this reason; the conversion to
//! and from a terminal toolkit happens in the renderer crates
//! (`shelbi-tui`, `shelbi-cli`). The `tests/no_ui_deps.rs` integration test
//! asserts the invariant against the resolved dependency tree.

pub mod about;
pub mod activity;
pub mod add_project_wizard;
pub mod agent_session;
mod base64;
pub mod board;
pub mod board_search;
pub mod changelog;
pub mod changelog_files;
pub mod changelog_storage;
pub mod changes;
pub mod clipboard;
pub mod close_others;
pub mod daemon_link;
pub mod command;
pub mod command_model;
pub mod diff;
pub mod drops;
pub mod estimate;
pub mod exec;
pub mod exec_daemon;
pub mod far;
pub mod far_files;
pub mod issue_delete;
pub mod issue_home;
pub mod issue_edit;
pub mod jobs;
pub mod reminders;
pub mod new_task;
pub mod feedback;
pub mod first_commit;
pub mod github_setup;
pub mod harness_picker;
pub mod launch;
pub mod layout_sub;
pub mod licenses;
pub mod linear_setup;
pub mod markdown_edit;
pub mod nav;
pub mod new_project;
pub mod notify;
pub mod onboarding;
pub mod orchestrator_switch;
pub mod opencode_models;
pub mod overlay;
pub mod panes;
pub mod phones;
pub mod prereqs;
pub mod print;
pub mod project_icon;
pub mod reachability;
pub mod refresh;
pub mod remote_window;
pub mod review;
pub mod runner_models;
pub mod session;
pub mod settings;
pub mod sim_pane;
pub mod sim_remote;
pub mod sim_setup;
pub mod source;
pub mod state_write;
pub mod supervision;
pub mod task_properties;
pub mod task_rows;
pub mod task_session;
pub mod text_area;
pub mod theme;
pub mod toast;
pub mod tracker_connect;
pub mod view;
pub mod docs;
pub mod docs_conflict;
pub mod docs_onboarding;
pub mod docs_setup;
pub mod docs_document;
pub mod docs_image;
pub mod docs_outline;
pub mod docs_sub;
pub mod docs_tree;
pub mod docs_tree_edit;
pub mod window_features;
pub mod wire;
pub mod workspace_panel;
pub mod zen;

pub use command::{Command, CommandKind, CommandModel, CommandRegistry};
pub use exec::{EditTarget, Effect, ExecError, ExecOutcome, Executor, Mutation};
pub use exec_daemon::{
    execute_mutation, execute_mutation_expecting, review_session, workspace_session, write_state,
};
pub use shelbi_proto::control::{ExpectedState, ReviewRole, ReviewSessionOp, WorkspaceSessionOp};
pub use nav::{ClientState, Focus, GlobalFlags, Overlay, View};
pub use refresh::{inline_worker, spawn_refresher, spawn_worker, RefreshHandle, Refresher, Snapshot};
pub use view::{
    BoardFilters, ErrorLogModel, IssueCard, IssueColumn, IssuesModel,
    MachinesModel, ReviewPanelModel, SidebarModel, TaskDetailModel,
};

/// How long a test waits for real background work (a thread, a process, `git init`)
/// before it gives up. Long, so a slow machine doesn't fail the test. A passing one takes
/// no longer for it: each wait ends as soon as the thing happens. A test that always runs
/// into its limit needs a short one of its own.
#[cfg(test)]
pub(crate) const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Serializes the tests that point the process-global `SHELBI_HOME` at a
/// throwaway directory: every such test in the crate takes this one lock.
#[cfg(test)]
pub(crate) mod test_env {
    pub(crate) static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
}
