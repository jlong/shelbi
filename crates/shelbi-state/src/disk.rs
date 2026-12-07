//! Free-space probe for the volume a path lives on.
//!
//! A full data volume is the failure mode that looks like a wedged hub —
//! probes hang, heartbeats stop, CLI calls take minutes — so the heartbeat
//! line and `shelbi status` surface how much room is left on the volume
//! holding a project's `work_dir`. This is the one primitive both read.
//!
//! The probe is best-effort: it returns `None` rather than erroring when the
//! syscall fails, so a disk read can never
//! block a heartbeat or a status print.

use std::path::Path;

/// Bytes of free space available to an unprivileged process on the filesystem
/// that contains `path`, or `None` if it cannot be determined.
///
/// Read through [`shelbi_core::platform::disk_space`]: `statvfs(2)` on Unix,
/// reporting `f_bavail * f_frsize`, the blocks available to a non-root caller,
/// which is the number that matches what a worker's build can actually use
/// (not the root-reserved `f_bfree`); `GetDiskFreeSpaceExW`'s bytes available
/// to this user on Windows. Returns `None` when the call fails (a path with an
/// interior NUL included, which can't name a real file).
pub fn free_space_bytes(path: &Path) -> Option<u64> {
    shelbi_core::platform::disk_space(path).ok().map(|(free, _total)| free)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_space_of_an_existing_dir_is_some_and_positive() {
        // The temp dir always exists on a test host; a live filesystem
        // reports a positive, plausible free-byte count.
        let free = free_space_bytes(std::env::temp_dir().as_path());
        assert!(free.is_some(), "statvfs on the temp dir should succeed");
        assert!(free.unwrap() > 0, "a live volume has some free space");
    }

    #[test]
    fn free_space_of_a_missing_path_is_none() {
        let missing = std::path::Path::new("/this/path/should/not/exist/anywhere-xyz");
        assert_eq!(free_space_bytes(missing), None);
    }

    #[cfg(unix)] // builds the path from raw bytes
    #[test]
    fn free_space_of_a_path_with_interior_nul_is_none() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let bad = std::path::PathBuf::from(OsStr::from_bytes(b"/tmp/\0bad"));
        assert_eq!(free_space_bytes(&bad), None);
    }
}
