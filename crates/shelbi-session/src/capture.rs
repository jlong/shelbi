//! The opt-in PTY capture: a timestamped recording of everything that passes
//! through a session's PTY, for finding a rendering glitch after the fact.
//!
//! On Windows the PTY is a ConPTY, and ConPTY is a whole emulator: an app's
//! output goes into conhost's buffer and conhost sends the session a *redraw*
//! of it, sending only the cells it thinks changed. When conhost and Shelbi's
//! emulator disagree about where the cursor is, a character lands in the wrong
//! cell and stays there. That is brief and timing-dependent, so it is caught by
//! recording, not by watching: the user leaves a capture on while working,
//! notes the time of a glitch, and the capture is replayed to that moment
//! (`shelbi session capture-show`).
//!
//! ## Switching it on
//!
//! Off by default. It is on for a session while any of these holds, checked
//! at most once a second, so it can be switched on and off in a session that
//! is already running:
//!
//! - the session's marker file exists (`shelbi session capture <session>`),
//! - the global marker exists (`shelbi session capture --all`), or
//! - the session process was started with `SHELBI_PTY_CAPTURE=1`.
//!
//! ## What it records
//!
//! One file per session, `~/.shelbi/captures/<id>.cap`. Past
//! [`DEFAULT_MAX_BYTES`] (`SHELBI_PTY_CAPTURE_MAX_MB` overrides) the file is
//! renamed to `<id>.1.cap`, replacing an older one, and a new file is begun,
//! so a capture left on never holds more than about twice the cap.
//!
//! The file is a sequence of records, each a line `<kind> <unix-µs> <len>`, the
//! `len` payload bytes, and a newline:
//!
//! - `h` header (JSON: session, child, which ConPTY is loaded),
//! - `s` the emulator's state when recording began (`<cols> <rows>\n` and an
//!   attach replay), so a capture switched on mid-session replays from there,
//! - `o` output read from the PTY, `i` input written to it,
//! - `r` a resize (`<cols> <rows>`), applied to the emulator at this point,
//! - `a` a client attach or resync (the replay it was sent),
//! - `d` a divergence: conhost's screen and the emulator's disagreed (JSON),
//! - `n` a note.
//!
//! It records what is typed and pasted into the session as well as what the
//! session prints, so it holds anything sensitive that passes through.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};

/// The environment variable that switches the capture on for every session a
/// process starts (`1`).
pub const CAPTURE_ENV: &str = "SHELBI_PTY_CAPTURE";
/// Overrides the per-file size cap, in MiB.
pub const MAX_MB_ENV: &str = "SHELBI_PTY_CAPTURE_MAX_MB";
/// `0` turns off the conhost check (Windows) while a capture runs.
pub const CHECK_ENV: &str = "SHELBI_PTY_CAPTURE_CHECK";
/// The default cap on one capture file before it rotates.
pub const DEFAULT_MAX_BYTES: u64 = 64 << 20;
/// The first line of every capture file.
pub const MAGIC: &str = "shelbi-pty-capture 1";
/// How often the on/off switches are re-read.
const SWITCH_CHECK: Duration = Duration::from_secs(1);

/// Record kinds.
pub mod kind {
    pub const HEADER: u8 = b'h';
    pub const STATE: u8 = b's';
    pub const OUTPUT: u8 = b'o';
    pub const INPUT: u8 = b'i';
    pub const RESIZE: u8 = b'r';
    pub const ATTACH: u8 = b'a';
    pub const DIVERGENCE: u8 = b'd';
    pub const NOTE: u8 = b'n';
}

/// `~/.shelbi/captures`.
pub fn captures_dir() -> Result<PathBuf> {
    Ok(shelbi_state::shelbi_home()
        .map_err(|e| anyhow::anyhow!(e))?
        .join("captures"))
}

/// The marker that switches the capture on for every session.
pub fn global_marker(captures_dir: &Path) -> PathBuf {
    captures_dir.join("all.on")
}

/// The marker that switches the capture on for one session.
pub fn session_marker(session_dir: &Path) -> PathBuf {
    session_dir.join("capture.on")
}

/// The capture file for session `id`, and the one it rotates to.
pub fn capture_files(captures_dir: &Path, id: &str) -> (PathBuf, PathBuf) {
    (
        captures_dir.join(format!("{id}.cap")),
        captures_dir.join(format!("{id}.1.cap")),
    )
}

fn now_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

fn encode(kind: u8, at: u64, payload: &[u8]) -> Vec<u8> {
    let mut rec = Vec::with_capacity(payload.len() + 32);
    rec.push(kind);
    rec.extend_from_slice(format!(" {at} {}\n", payload.len()).as_bytes());
    rec.extend_from_slice(payload);
    rec.push(b'\n');
    rec
}

/// One session's capture. Every method is cheap while it is off: an atomic
/// load, plus a look at two marker files once a second.
pub struct Capture {
    on: AtomicBool,
    /// Output records since the capture began, and when the last one came:
    /// how the conhost check knows the screen has settled.
    outputs: AtomicU64,
    last_output: Mutex<Option<Instant>>,
    st: Mutex<State>,
}

struct State {
    /// Marker files: any present switches the capture on.
    markers: Vec<PathBuf>,
    /// Switched on for the process's life (the environment).
    forced: bool,
    checked: Option<Instant>,
    file: Option<File>,
    path: PathBuf,
    rotated: PathBuf,
    written: u64,
    max: u64,
    header: String,
    /// A state record is owed before the next output (just switched on, or
    /// rotated into a fresh file).
    needs_state: bool,
}

impl Capture {
    /// A capture that never switches on (tests, and a session whose captures
    /// directory can't be resolved).
    pub fn disabled() -> Self {
        Self::with(
            Vec::new(),
            false,
            PathBuf::new(),
            PathBuf::new(),
            String::new(),
        )
    }

    /// The capture for session `id` whose directory is `session_dir`.
    /// `header` is the JSON recorded at the top of each file.
    pub fn for_session(session_dir: &Path, id: &str, header: serde_json::Value) -> Self {
        let Ok(dir) = captures_dir() else {
            return Self::disabled();
        };
        let (path, rotated) = capture_files(&dir, id);
        let markers = vec![session_marker(session_dir), global_marker(&dir)];
        let forced = std::env::var(CAPTURE_ENV).is_ok_and(|v| v == "1");
        Self::with(markers, forced, path, rotated, header.to_string())
    }

    /// A capture writing to `path`, switched on by `markers` or `forced`.
    pub fn with(
        markers: Vec<PathBuf>,
        forced: bool,
        path: PathBuf,
        rotated: PathBuf,
        header: String,
    ) -> Self {
        let max = std::env::var(MAX_MB_ENV)
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&mb| mb > 0)
            .map(|mb| mb << 20)
            .unwrap_or(DEFAULT_MAX_BYTES);
        let cap = Self {
            on: AtomicBool::new(false),
            outputs: AtomicU64::new(0),
            last_output: Mutex::new(None),
            st: Mutex::new(State {
                markers,
                forced,
                checked: None,
                file: None,
                path,
                rotated,
                written: 0,
                max,
                header,
                needs_state: false,
            }),
        };
        cap.refresh();
        cap
    }

    /// Set the per-file cap (tests).
    pub fn set_max_bytes(&self, max: u64) {
        self.st.lock().unwrap().max = max;
    }

    /// Whether the capture is recording.
    pub fn is_on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    /// Re-read the switches if a second has passed since the last look, opening
    /// or closing the file to match. Returns whether the capture is on.
    pub fn refresh(&self) -> bool {
        let mut st = self.st.lock().unwrap();
        if st.checked.is_some_and(|t| t.elapsed() < SWITCH_CHECK) {
            return st.file.is_some();
        }
        st.checked = Some(Instant::now());
        let want =
            !st.path.as_os_str().is_empty() && (st.forced || st.markers.iter().any(|m| m.exists()));
        match (want, st.file.is_some()) {
            (true, false) => {
                if open(&mut st).is_ok() {
                    st.needs_state = true;
                    self.on.store(true, Ordering::Relaxed);
                }
            }
            (false, true) => {
                write_record(&mut st, kind::NOTE, b"capture switched off");
                st.file = None;
                self.on.store(false, Ordering::Relaxed);
            }
            _ => {}
        }
        st.file.is_some()
    }

    /// Whether a state record is owed before the next output. The caller then
    /// passes the emulator's state to [`Capture::state`] before recording.
    pub fn needs_state(&self) -> bool {
        self.is_on() && self.st.lock().unwrap().needs_state
    }

    /// Record the emulator's state: its size and an attach replay of it.
    pub fn state(&self, cols: u16, rows: u16, replay: &[u8]) {
        let mut payload = format!("{cols} {rows}\n").into_bytes();
        payload.extend_from_slice(replay);
        let mut st = self.st.lock().unwrap();
        st.needs_state = false;
        write_record(&mut st, kind::STATE, &payload);
    }

    /// Record output read from the PTY (before it reaches the emulator).
    pub fn output(&self, bytes: &[u8]) {
        if !self.is_on() {
            return;
        }
        self.record(kind::OUTPUT, bytes);
        self.outputs.fetch_add(1, Ordering::Relaxed);
        *self.last_output.lock().unwrap() = Some(Instant::now());
    }

    /// Record a record of `kind` (no-op while off).
    pub fn record(&self, kind: u8, payload: &[u8]) {
        if !self.is_on() {
            return;
        }
        let mut st = self.st.lock().unwrap();
        write_record(&mut st, kind, payload);
        if st.written > st.max {
            rotate(&mut st);
        }
    }

    /// Output records so far, and how long since the last.
    pub fn output_activity(&self) -> (u64, Option<Duration>) {
        let n = self.outputs.load(Ordering::Relaxed);
        let since = self.last_output.lock().unwrap().map(|t| t.elapsed());
        (n, since)
    }
}

fn open(st: &mut State) -> Result<()> {
    if let Some(parent) = st.path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&st.path)
        .with_context(|| format!("opening capture {}", st.path.display()))?;
    st.written = file.metadata().map(|m| m.len()).unwrap_or(0);
    st.file = Some(file);
    let magic = format!("{MAGIC}\n");
    if let Some(f) = st.file.as_mut() {
        let _ = f.write_all(magic.as_bytes());
    }
    st.written += magic.len() as u64;
    let header = st.header.clone();
    write_record(st, kind::HEADER, header.as_bytes());
    Ok(())
}

fn write_record(st: &mut State, kind: u8, payload: &[u8]) {
    let rec = encode(kind, now_micros(), payload);
    if let Some(f) = st.file.as_mut() {
        // Best effort: a failed write must never take the session down.
        if f.write_all(&rec).is_ok() {
            st.written += rec.len() as u64;
        }
    }
}

fn rotate(st: &mut State) {
    st.file = None;
    let _ = std::fs::remove_file(&st.rotated);
    let _ = std::fs::rename(&st.path, &st.rotated);
    if open(st).is_ok() {
        st.needs_state = true;
    }
}

// ------------------------------------------------------------------ reading

/// One record read back from a capture file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub kind: u8,
    /// Microseconds since the Unix epoch.
    pub at: u64,
    pub payload: Vec<u8>,
}

/// Read every record of a capture file. A file can hold several recordings
/// (the capture switched off and on again): each begins with the magic line
/// and a header record.
pub fn read_file(path: &Path) -> Result<Vec<Record>> {
    let mut bytes = Vec::new();
    File::open(path)
        .with_context(|| format!("opening {}", path.display()))?
        .read_to_end(&mut bytes)?;
    parse(&bytes)
}

/// Parse a capture's bytes (see [`read_file`]). A record cut short at the end
/// (the session was still writing) is dropped.
pub fn parse(bytes: &[u8]) -> Result<Vec<Record>> {
    let magic = format!("{MAGIC}\n");
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(magic.as_bytes()) {
            i += magic.len();
            continue;
        }
        let Some(nl) = bytes[i..].iter().position(|&b| b == b'\n') else {
            break;
        };
        let line = std::str::from_utf8(&bytes[i..i + nl]).context("record line")?;
        let mut parts = line.split(' ');
        let (Some(k), Some(at), Some(len), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            bail!("malformed record at byte {i}: {line:?}");
        };
        if k.len() != 1 {
            bail!("malformed record kind at byte {i}: {k:?}");
        }
        let at: u64 = at
            .parse()
            .with_context(|| format!("record time at byte {i}"))?;
        let len: usize = len
            .parse()
            .with_context(|| format!("record length at byte {i}"))?;
        let start = i + nl + 1;
        if start + len + 1 > bytes.len() {
            break;
        }
        out.push(Record {
            kind: k.as_bytes()[0],
            at,
            payload: bytes[start..start + len].to_vec(),
        });
        i = start + len + 1;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capture(dir: &Path, forced: bool) -> (Capture, PathBuf, PathBuf) {
        let (path, rotated) = capture_files(dir, "abc");
        let marker = dir.join("capture.on");
        let cap = Capture::with(
            vec![marker.clone()],
            forced,
            path.clone(),
            rotated,
            "{}".into(),
        );
        (cap, path, marker)
    }

    #[test]
    fn off_by_default_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (cap, path, _) = capture(dir.path(), false);
        assert!(!cap.is_on());
        cap.output(b"hello");
        cap.record(kind::INPUT, b"x");
        assert!(!path.exists());
    }

    #[test]
    fn records_round_trip_with_a_state_record_owed_first() {
        let dir = tempfile::tempdir().unwrap();
        let (cap, path, _) = capture(dir.path(), true);
        assert!(cap.is_on());
        assert!(cap.needs_state());
        cap.state(80, 24, b"\x1b[H");
        assert!(!cap.needs_state());
        cap.output(b"a\nb");
        cap.record(kind::INPUT, b"");
        cap.record(kind::RESIZE, b"100 30");
        let recs = read_file(&path).unwrap();
        let kinds: Vec<u8> = recs.iter().map(|r| r.kind).collect();
        assert_eq!(kinds, b"hsoir");
        assert_eq!(recs[1].payload, b"80 24\n\x1b[H");
        assert_eq!(recs[2].payload, b"a\nb");
        assert!(recs.windows(2).all(|w| w[0].at <= w[1].at));
        assert_eq!(cap.output_activity().0, 1);
    }

    #[test]
    fn the_marker_switches_it_on_and_off() {
        let dir = tempfile::tempdir().unwrap();
        let (cap, path, marker) = capture(dir.path(), false);
        std::fs::write(&marker, b"").unwrap();
        cap.st.lock().unwrap().checked = None;
        assert!(cap.refresh());
        cap.output(b"on");
        std::fs::remove_file(&marker).unwrap();
        cap.st.lock().unwrap().checked = None;
        assert!(!cap.refresh());
        cap.output(b"off");
        let recs = read_file(&path).unwrap();
        let outputs: Vec<&[u8]> = recs
            .iter()
            .filter(|r| r.kind == kind::OUTPUT)
            .map(|r| r.payload.as_slice())
            .collect();
        assert_eq!(outputs, vec![b"on".as_slice()]);
        assert_eq!(recs.last().unwrap().kind, kind::NOTE);
    }

    #[test]
    fn rotates_past_the_cap_and_owes_a_new_state() {
        let dir = tempfile::tempdir().unwrap();
        let (cap, path, _) = capture(dir.path(), true);
        cap.set_max_bytes(200);
        cap.state(80, 24, b"");
        for _ in 0..10 {
            cap.output(&[b'x'; 50]);
        }
        let rotated = dir.path().join("abc.1.cap");
        assert!(rotated.exists());
        assert!(std::fs::metadata(&path).unwrap().len() < 400);
        assert!(std::fs::metadata(&rotated).unwrap().len() < 400);
        // A fresh file starts with its header and owes a state record.
        assert_eq!(read_file(&path).unwrap()[0].kind, kind::HEADER);
        assert!(cap.needs_state());
    }

    #[test]
    fn a_record_cut_short_is_dropped() {
        let mut bytes = format!("{MAGIC}\n").into_bytes();
        bytes.extend(encode(kind::OUTPUT, 1, b"whole"));
        bytes.extend(&encode(kind::OUTPUT, 2, b"cut short")[..8]);
        let recs = parse(&bytes).unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].payload, b"whole");
    }
}
