//! The Windows stand-in for sending the hub daemon SIGTERM.
//!
//! `platform::send_signal` can only terminate a Windows process, which skips the
//! daemon's drain (control jobs, in-flight hub handlers, socket and pid-file
//! cleanup). So each daemon creates a named event, `Local\shelbi-daemon-stop-<pid>`,
//! and treats it being set exactly like its first SIGTERM on Unix. `shelbi daemon
//! stop|restart` sets it for the pid this root recorded, waits for the drain, and
//! only then falls back to terminating. The name is per-session (`Local\`) and
//! per-pid, so it reaches only that daemon.

use std::io;
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CreateEventW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
};

fn event_name(pid: u32) -> Vec<u16> {
    format!("Local\\shelbi-daemon-stop-{pid}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

/// This daemon's stop event, closed on drop.
pub(super) struct StopEvent(HANDLE);

// SAFETY: an event handle is a kernel object reference, usable from any thread.
unsafe impl Send for StopEvent {}

impl StopEvent {
    /// Create (auto-reset, unset) the event named for this process's pid.
    pub(super) fn create_for_self() -> io::Result<Self> {
        let name = event_name(std::process::id());
        // SAFETY: `name` is NUL-terminated and outlives the call; null security
        // attributes mean the default (owner-only) DACL.
        let h = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
        if h.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(StopEvent(h))
        }
    }

    /// Wait up to `timeout` for a stop request; true when one arrived.
    pub(super) fn wait(&self, timeout: Duration) -> bool {
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: the handle is ours and open.
        unsafe { WaitForSingleObject(self.0, ms) == WAIT_OBJECT_0 }
    }
}

impl Drop for StopEvent {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and still open.
        unsafe { CloseHandle(self.0) };
    }
}

/// Ask the daemon `pid` to stop. False when it has no stop event (gone, or a
/// build that predates it), so the caller falls back to terminating it.
pub(super) fn request(pid: u32) -> bool {
    let name = event_name(pid);
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let h = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if h.is_null() {
        return false;
    }
    // SAFETY: `h` was just opened with modify rights; closed right after.
    let ok = unsafe { SetEvent(h) } != 0;
    unsafe { CloseHandle(h) };
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_reaches_this_process_event() {
        let ev = StopEvent::create_for_self().unwrap();
        assert!(!ev.wait(Duration::from_millis(10)));
        assert!(request(std::process::id()));
        assert!(ev.wait(Duration::from_millis(1000)));
    }

    #[test]
    fn a_pid_without_an_event_is_not_requested() {
        // Pid 4 is the System process, which never creates one.
        assert!(!request(4));
    }
}
