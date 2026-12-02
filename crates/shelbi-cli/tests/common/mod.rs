//! Helpers shared by the integration tests in this directory. Each test binary
//! that wants them declares `mod common;`.

use std::path::PathBuf;

/// A short base for sockets and homes: `/tmp` on Unix, where macOS caps a socket
/// path near 104 bytes; the temp dir on Windows, which has no `/tmp`.
pub fn tmp_dir() -> PathBuf {
    if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    }
}
