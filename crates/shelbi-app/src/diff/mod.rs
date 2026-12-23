//! Shelbi's own diff view, apart from any toolkit: the foundation both clients
//! draw (`desktop/src/views`, `crates/shelbi-tui/src/shell`). Its keys are
//! Skim's, in the rebindable `diff` keymap context
//! ([`shelbi_state::keymap::DiffAction`]).
//!
//! How the pieces fit, from the worktree up:
//!
//! - [`base`] is what a diff is compared with: by default the branch it will
//!   merge into (its PR's base, its workflow's merge target, the project's
//!   base), or another the reader picks.
//! - [`git`] reads a changeset out of a worktree on any machine, as a
//!   [`git::RawChangeset`]. [`backend`] chooses the path there: this machine,
//!   SSH to a workspace on another, or a far daemon for a window on a project
//!   that lives elsewhere ([`DiffTarget`] names what's being read).
//! - [`parse`] and [`intraline`] turn it into the [`model`]: files, hunks,
//!   numbered lines, word highlights. [`highlight`] adds syntax classes, off
//!   the UI thread, a file at a time.
//! - [`comments`] and [`store`] hold a task's threads and viewed marks, in the
//!   project's state directory, finding each thread's lines again after a
//!   refresh.
//! - [`image`] previews a changed image: its versions, and where they go in the
//!   rows.
//! - [`rows`] flattens all of it, through folds, the hunk filter and the view
//!   mode, into the row table a client virtualizes over. [`search`] and
//!   [`palette`] sit beside it.
//! - [`help`] is the `?` overlay's contents, from the live keymap.
//! - [`revert`] puts a file or a hunk back in a workspace's worktree, without
//!   touching a commit.
//! - [`pr`] is the task's pull request: the description block, checks, GitHub's
//!   review threads, and what goes back through `gh`.
//! - [`state`] is the state machine ([`DiffState`]): the cursor, the modes,
//!   what each action does. [`session`] runs it with the worker threads
//!   ([`DiffSession`]): this is what a client holds.
//!
//! A client's job is then: open a [`DiffSession`], pass it keys, draw
//! [`DiffState::visible_rows`], and carry out the [`DiffEffect`]s only it can
//! (copy, open the editor, ask for the reject prompt). Sending to the agent and
//! reverting are the session's, through the backend.

pub mod backend;
pub mod base;
pub mod comments;
pub mod draft;
pub mod git;
pub mod help;
pub mod highlight;
pub mod image;
pub mod intraline;
pub mod model;
pub mod palette;
pub mod parse;
pub mod pr;
pub mod revert;
pub mod rows;
pub mod search;
mod selection;
pub mod session;
pub mod state;
pub mod store;

pub use backend::{
    answer, backend_for, comment_access, AgentDelivery, AgentSend, DiffBackend, DiffOp, DiffReply, DiffRequest,
    DiffTarget, FarBackend, HostBackend, TargetKind,
};
pub use base::{BaseSource, BaseView, BranchList, DefaultBase};
pub use image::{ImageMode, ImagePreview, ImageSetup, ImageSpec, ImageVersion};
pub use model::{Changeset, CommitInfo, CommitScope, DiffLine, Eol, FileDiff, FileStatus, Hunk, LineKind, Side};
pub use pr::{PrPart, PrSpan, PrTone, PrWrite, ReviewEvent};
pub use rows::{Folds, HunkFilter, NoticeKind, Row, RowTable, ThreadPart, ViewMode};
pub use session::{DiffOptions, DiffSession, Wake, WORKSPACE_WATCH};
pub use shelbi_state::keymap::DiffAction;
pub use state::{DiffEffect, DiffState, FindKind, Mode};

#[cfg(test)]
mod state_tests;
