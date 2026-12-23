//! Helpers shared by the integration tests in this directory. Each test binary
//! that wants them declares `mod common;`.

use std::path::PathBuf;
use std::time::Duration;

/// How long a wait lasts at most. Each ends as soon as what it waits for happens, so only
/// a stuck test gets there.
#[allow(dead_code)] // Not every test binary here waits.
pub const TEST_WAIT: Duration = Duration::from_secs(60);

/// A short base for sockets and homes: `/tmp` on Unix, where macOS caps a socket
/// path near 104 bytes; the temp dir on Windows, which has no `/tmp`.
pub fn tmp_dir() -> PathBuf {
    if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    }
}
