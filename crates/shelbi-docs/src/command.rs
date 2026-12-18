//! Starting the tools the docs run (`git`, `gh`).

use std::process::Command;

/// A [`Command`] for `program`. On Windows it never opens a console window:
/// a process with no console of its own (the desktop app) would otherwise get
/// one on screen for each `git`. The docs' tools never prompt, so they have no
/// use for the caller's console either. (This crate stands alone, so it
/// doesn't use `shelbi_core::platform::command`.)
pub(crate) fn command(program: &str) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}
