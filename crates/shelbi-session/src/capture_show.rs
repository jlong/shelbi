//! Replaying a [`capture`](crate::capture) to a moment: the screen the
//! session's emulator had then, what passed through the PTY just before it,
//! and every problem the capture recorded or that the replay itself finds.
//!
//! Behind `shelbi session capture-show`. The user notes the time they saw a
//! glitch; this shows the screen at that time and the bytes that built it.

use std::fmt::Write as _;

use chrono::{DateTime, Local, NaiveTime, TimeZone};

use crate::capture::{kind, Record};
use crate::emulator::{Emulator, ScreenGrid};

/// What to show.
#[derive(Debug, Clone, Default)]
pub struct ShowOptions {
    /// Replay up to this moment (µs since the epoch); the end if `None`.
    pub at: Option<u64>,
    /// Also list the records from this long (µs) before `at`.
    pub window: u64,
}

/// Something wrong the replay came across.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finding {
    /// The session's conhost check recorded conhost's screen and the
    /// emulator's disagreeing.
    Divergence { at: u64, detail: String },
    /// A client attached (or resynced) and the replay it was sent rebuilds a
    /// different screen than the session's: that client was off from then on.
    AttachDiffers {
        at: u64,
        session: ScreenGrid,
        client: ScreenGrid,
    },
}

/// The replay's result.
pub struct Shown {
    /// The emulator's screen at the moment, if the capture reached one.
    pub screen: Option<ScreenGrid>,
    /// Problems up to the moment, oldest first.
    pub findings: Vec<Finding>,
    /// The records in the window before the moment (outputs, inputs, resizes).
    pub recent: Vec<Record>,
    /// Each recording's header and the notes, as `(time, text)`.
    pub notes: Vec<(u64, String)>,
}

/// Replay `records` (one or more recordings, in order) as `opts` asks.
pub fn replay(records: &[Record], opts: &ShowOptions) -> Shown {
    let at = opts.at.unwrap_or(u64::MAX);
    let mut emu: Option<Emulator> = None;
    let mut findings = Vec::new();
    let mut recent = Vec::new();
    let mut notes = Vec::new();
    for rec in records.iter().take_while(|r| r.at <= at) {
        match rec.kind {
            // A new recording: nothing is known until its state record.
            kind::HEADER => {
                emu = None;
                notes.push((
                    rec.at,
                    format!("recording began: {}", String::from_utf8_lossy(&rec.payload)),
                ));
            }
            kind::NOTE => notes.push((rec.at, String::from_utf8_lossy(&rec.payload).into_owned())),
            kind::STATE => emu = state_emulator(&rec.payload),
            kind::OUTPUT | kind::RESIZE => {
                if let Some(e) = emu.as_mut() {
                    apply(e, rec);
                }
            }
            kind::ATTACH => {
                if let Some(e) = emu.as_ref() {
                    let (cols, rows) = e.size();
                    let mut client = Emulator::new(cols, rows);
                    client.feed(&rec.payload);
                    let (s, c) = (e.screen_grid(), client.screen_grid());
                    if s != c || e.wrap_pending() != client.wrap_pending() {
                        findings.push(Finding::AttachDiffers {
                            at: rec.at,
                            session: s,
                            client: c,
                        });
                    }
                }
            }
            kind::DIVERGENCE => findings.push(Finding::Divergence {
                at: rec.at,
                detail: String::from_utf8_lossy(&rec.payload).into_owned(),
            }),
            _ => {}
        }
        if matches!(rec.kind, kind::OUTPUT | kind::INPUT | kind::RESIZE)
            && at != u64::MAX
            && rec.at + opts.window >= at
        {
            recent.push(rec.clone());
        }
    }
    Shown {
        screen: emu.map(|e| e.screen_grid()),
        findings,
        recent,
        notes,
    }
}

/// Act as if a client attached before every `stride`th output record: build
/// it from the attach replay the session would have sent then, and feed it
/// the next `horizon` output and resize records in lockstep with the
/// session's own emulator, comparing after each. A replay has to rebuild
/// every piece of state later output relies on (pending wrap, modes, saved
/// cursors), not just the screen; this shows whether it did, for the output
/// the capture actually holds. Returns at most `limit` findings, each where a
/// client first parted from the session.
pub fn check_replays(
    records: &[Record],
    stride: usize,
    horizon: usize,
    limit: usize,
) -> Vec<Finding> {
    struct Client {
        emu: Emulator,
        left: usize,
    }
    let stride = stride.max(1);
    let mut findings = Vec::new();
    let mut session: Option<Emulator> = None;
    let mut clients: Vec<Client> = Vec::new();
    let mut outputs = 0usize;
    for rec in records {
        match rec.kind {
            kind::HEADER => {
                session = None;
                clients.clear();
            }
            kind::STATE => {
                session = state_emulator(&rec.payload);
                clients.clear();
            }
            kind::OUTPUT | kind::RESIZE => {
                let Some(s) = session.as_mut() else { continue };
                if rec.kind == kind::OUTPUT {
                    if outputs.is_multiple_of(stride) {
                        let (cols, rows) = s.size();
                        let mut emu = Emulator::new(cols, rows);
                        emu.feed(&s.replay());
                        clients.push(Client { emu, left: horizon });
                    }
                    outputs += 1;
                }
                apply(s, rec);
                let (want, wrap) = (s.screen_grid(), s.wrap_pending());
                clients.retain_mut(|c| {
                    apply(&mut c.emu, rec);
                    let got = c.emu.screen_grid();
                    if got != want || c.emu.wrap_pending() != wrap {
                        findings.push(Finding::AttachDiffers {
                            at: rec.at,
                            session: want.clone(),
                            client: got,
                        });
                        return false;
                    }
                    c.left -= 1;
                    c.left > 0
                });
                if findings.len() >= limit {
                    findings.truncate(limit);
                    return findings;
                }
            }
            _ => {}
        }
    }
    findings
}

fn state_emulator(payload: &[u8]) -> Option<Emulator> {
    let nl = payload.iter().position(|&b| b == b'\n')?;
    let (cols, rows) = parse_size(&String::from_utf8_lossy(&payload[..nl]))?;
    let mut e = Emulator::new(cols, rows);
    e.feed(&payload[nl + 1..]);
    Some(e)
}

fn apply(e: &mut Emulator, rec: &Record) {
    match rec.kind {
        kind::OUTPUT => e.feed(&rec.payload),
        kind::RESIZE => {
            if let Some((cols, rows)) = parse_size(&String::from_utf8_lossy(&rec.payload)) {
                e.resize(cols, rows);
            }
        }
        _ => {}
    }
}

fn parse_size(s: &str) -> Option<(u16, u16)> {
    let mut it = s.split_whitespace();
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

/// Parse a moment: an RFC 3339 time, or a local wall-clock time
/// (`HH:MM:SS[.fff]`) on the day the capture began (`day_of`, µs).
pub fn parse_moment(s: &str, day_of: u64) -> Option<u64> {
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Some(t.timestamp_micros() as u64);
    }
    let time = NaiveTime::parse_from_str(s, "%H:%M:%S%.f")
        .or_else(|_| NaiveTime::parse_from_str(s, "%H:%M"))
        .ok()?;
    let day = local(day_of).date_naive();
    let t = Local.from_local_datetime(&day.and_time(time)).single()?;
    Some(t.timestamp_micros() as u64)
}

fn local(at: u64) -> DateTime<Local> {
    Local
        .timestamp_micros(at as i64)
        .single()
        .unwrap_or_else(Local::now)
}

/// A record time as local `HH:MM:SS.mmm`.
pub fn clock(at: u64) -> String {
    local(at).format("%H:%M:%S%.3f").to_string()
}

/// Render [`Shown`] for a terminal.
pub fn render(shown: &Shown, opts: &ShowOptions) -> String {
    let mut out = String::new();
    for (at, note) in &shown.notes {
        let _ = writeln!(out, "{} {note}", clock(*at));
    }
    if shown.findings.is_empty() {
        let _ = writeln!(
            out,
            "No divergences recorded and every attach replay matched."
        );
    }
    for f in &shown.findings {
        match f {
            Finding::Divergence { at, detail } => {
                let _ = writeln!(
                    out,
                    "== {} divergence: conhost's screen and the session's differ",
                    clock(*at)
                );
                match serde_json::from_str::<serde_json::Value>(detail) {
                    Ok(v) => {
                        for side in ["conhost", "emulator"] {
                            if let Ok(g) = serde_json::from_value::<ScreenGrid>(v[side].clone()) {
                                let _ = writeln!(out, "-- {side}\n{g}");
                            }
                        }
                        if v["emulator_wrap_pending"].as_bool() == Some(true) {
                            let _ = writeln!(out, "(the emulator's cursor had a wrap pending)");
                        }
                    }
                    Err(_) => {
                        let _ = writeln!(out, "{detail}");
                    }
                }
            }
            Finding::AttachDiffers {
                at,
                session,
                client,
            } => {
                let _ = writeln!(
                    out,
                    "== {} a client attached and its replay builds a different screen\n-- session\n{session}-- client\n{client}",
                    clock(*at)
                );
            }
        }
    }
    if let Some(at) = opts.at {
        let _ = writeln!(out, "\n== the session's screen at {}", clock(at));
        match &shown.screen {
            Some(g) => {
                let _ = write!(out, "{g}");
            }
            None => {
                let _ = writeln!(
                    out,
                    "(the capture has no recording that reaches this moment)"
                );
            }
        }
        if !shown.recent.is_empty() {
            let _ = writeln!(
                out,
                "\n== what passed through the PTY in the {} ms before",
                opts.window / 1000
            );
            for r in &shown.recent {
                let label = match r.kind {
                    kind::OUTPUT => "out",
                    kind::INPUT => "in ",
                    _ => "rsz",
                };
                let text = String::from_utf8_lossy(&r.payload);
                let _ = writeln!(out, "{} {label} {}", clock(r.at), text.escape_debug());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(kind: u8, at: u64, payload: &[u8]) -> Record {
        Record {
            kind,
            at,
            payload: payload.to_vec(),
        }
    }

    #[test]
    fn replays_to_a_moment_from_the_state_record() {
        let recs = vec![
            rec(kind::HEADER, 1, b"{}"),
            rec(kind::STATE, 2, b"20 4\n\x1b[Hstart"),
            rec(kind::OUTPUT, 3, b"\r\nfirst"),
            rec(kind::INPUT, 4, b"x"),
            rec(kind::RESIZE, 5, b"10 4"),
            rec(kind::OUTPUT, 6, b"\r\nlater"),
        ];
        let opts = ShowOptions {
            at: Some(4),
            window: 2,
        };
        let shown = replay(&recs, &opts);
        let screen = shown.screen.unwrap();
        assert_eq!(screen.rows[..2], ["start".to_string(), "first".to_string()]);
        assert_eq!(
            shown.recent.iter().map(|r| r.at).collect::<Vec<_>>(),
            vec![3, 4]
        );
        let all = replay(&recs, &ShowOptions::default());
        assert_eq!(all.screen.unwrap().rows[2], "later");
    }

    #[test]
    fn an_attach_replay_that_rebuilds_the_screen_is_no_finding() {
        let mut session = Emulator::new(20, 4);
        session.feed(b"\x1b[Hhello\r\nworld");
        let recs = vec![
            rec(kind::HEADER, 1, b"{}"),
            rec(kind::STATE, 2, b"20 4\n\x1b[Hhello\r\nworld"),
            rec(kind::ATTACH, 3, &session.replay()),
            // A replay that leaves the cursor elsewhere is one.
            rec(kind::ATTACH, 4, b"\x1b[Hhello\r\nworld\x1b[1;1H"),
        ];
        let shown = replay(&recs, &ShowOptions::default());
        assert_eq!(shown.findings.len(), 1);
        assert!(matches!(
            shown.findings[0],
            Finding::AttachDiffers { at: 4, .. }
        ));
    }

    #[test]
    fn the_replay_check_finds_a_client_that_parts_from_the_session() {
        // Plain output: a client attached anywhere stays with the session.
        let plain = vec![
            rec(kind::HEADER, 1, b"{}"),
            rec(kind::STATE, 2, b"10 3\n"),
            rec(kind::OUTPUT, 3, b"\x1b[2;3Hab"),
            rec(kind::OUTPUT, 4, b"\x1b[1;1Hcd\r\nx"),
        ];
        assert!(check_replays(&plain, 1, 10, 5).is_empty());
        // A glyph in the last column leaves a wrap pending, which an attach
        // replay can't carry: a client attached then puts the next glyph on
        // the wrong row.
        let wrap = vec![
            rec(kind::HEADER, 1, b"{}"),
            rec(kind::STATE, 2, b"10 3\n"),
            rec(kind::OUTPUT, 3, b"0123456789"),
            rec(kind::OUTPUT, 4, b"X"),
        ];
        let found = check_replays(&wrap, 1, 10, 5);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(matches!(found[0], Finding::AttachDiffers { at: 4, .. }));
    }

    #[test]
    fn local_clock_times_parse_on_the_capture_day() {
        let start = Local.with_ymd_and_hms(2026, 12, 17, 5, 20, 0).unwrap();
        let day_of = start.timestamp_micros() as u64;
        let t = parse_moment("05:24:26.5", day_of).unwrap();
        assert_eq!(t - day_of, (4 * 60 + 26) * 1_000_000 + 500_000);
        assert_eq!(clock(t), "05:24:26.500");
    }
}
