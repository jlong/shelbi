//! A file's modification time, as one machine tells it to another.

use std::fs::Metadata;
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

/// When a file was last modified, to the nanosecond, on any machine. A window
/// sends back the time a hub gave it, and the hub compares it with the file's:
/// a [`SystemTime`](std::time::SystemTime) can't carry it, because Windows
/// keeps those in steps of 100 ns and would return another time than it was
/// given. On the wire it is what serde writes for a `SystemTime`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FileTime {
    // In this order: it is the order of time.
    secs_since_epoch: u64,
    nanos_since_epoch: u32,
}

impl FileTime {
    /// When the file `meta` is of was last modified. `None` where the system
    /// doesn't say, or says it was before 1970.
    pub fn modified(meta: &Metadata) -> Option<FileTime> {
        let since = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some(FileTime { secs_since_epoch: since.as_secs(), nanos_since_epoch: since.subsec_nanos() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    #[test]
    fn a_time_from_another_machine_comes_back_to_the_nanosecond() {
        let sent = r#"{"secs_since_epoch":1798832025,"nanos_since_epoch":162658395}"#;
        let read: FileTime = serde_json::from_str(sent).unwrap();
        assert_eq!(serde_json::to_string(&read).unwrap(), sent);
    }

    #[test]
    fn it_reads_and_writes_as_a_system_time_and_sorts_as_one() {
        // In whole microseconds, which every system keeps.
        let at = |secs, micros: u32| UNIX_EPOCH + Duration::new(secs, micros * 1000);
        let times = [at(1, 999_999), at(2, 0), at(2, 1)];
        let as_file_time = |time: &SystemTime| -> FileTime {
            let json = serde_json::to_string(time).unwrap();
            let read = serde_json::from_str(&json).unwrap();
            assert_eq!(serde_json::to_string(&read).unwrap(), json);
            read
        };
        assert!(times.iter().map(as_file_time).is_sorted());

        let file = std::env::current_exe().unwrap();
        let meta = std::fs::metadata(file).unwrap();
        assert_eq!(FileTime::modified(&meta), Some(as_file_time(&meta.modified().unwrap())));
    }
}
