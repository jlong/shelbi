//! System notifications: when to post one, and when not to.
//!
//! The rules live in `shelbi_app::notify`, shared with the remote API's
//! "needs you" list so a phone and the desktop give the same answers. This
//! module re-exports them under their old path.

pub use shelbi_app::notify::*;
