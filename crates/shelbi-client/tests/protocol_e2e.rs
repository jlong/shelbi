//! End-to-end tests of the full session protocol: `shelbi-client`'s
//! [`Connection`] driving a real [`shelbi_session::run`] process over a Unix
//! socket, with a genuine PTY and a POSIX `sh` child (`/bin/sh`; Git for
//! Windows' `sh.exe` under ConPTY on Windows).
//!
//! These cover the `rt-protocol-client` acceptance criteria: every request and
//! event end to end, sequence-numbered output with ordered `resized`, a slow
//! client dropped to a fresh snapshot without stalling the PTY or other clients,
//! non-interleaved concurrent input, the most-recently-active client's size
//! winning (debounced), capability fallback/gating, keepalive, and discovery
//! reaping dead session directories.
//!
//! `run()` resolves `~/.shelbi/sessions` from `$SHELBI_HOME`, a process-global
//! env var, so the whole file runs under one serial lock.

use std::io::{Read, Write};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use shelbi_client::{Connection, SessionEvent};
use shelbi_core::platform::{self, ipc::{accept_within, UnixListener, UnixStream}};
use shelbi_proto::{
    capability, decode_any, AnyFrame, ExtFrame, Frame, Hello, PROTOCOL_VERSION,
};
use shelbi_session::{layout::SessionPaths, RunArgs};

// --- harness ---------------------------------------------------------------

/// A generous deadline for condition-based waits. On a loaded hub several
/// workers (and `shelbi zen probe`) hammer the build tool at once, so threads
/// competing to be scheduled can take far longer than they do idle. Every
/// positive wait polls for the expected state up to this bound and reports what
/// it actually saw on timeout, rather than sleeping a fixed amount and hoping.
const DEADLINE: Duration = Duration::from_secs(10);
/// How long a stand-in server waits for its client. It ends as soon as one connects.
const TEST_WAIT: Duration = Duration::from_secs(60);

fn serial() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

fn wait_for<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The POSIX shell the test children run under: `/bin/sh` on Unix, Git for
/// Windows' `sh.exe` on Windows.
fn sh() -> String {
    platform::posix_shell().to_string_lossy().into_owned()
}

/// A child argv running `script` under [`sh`].
fn sh_c(script: &str) -> Vec<String> {
    vec![sh(), "-c".to_string(), script.to_string()]
}

/// An idle child whose terminal echoes what is typed. On Unix the tty line
/// discipline echoes for any child. A ConPTY console echoes only while a
/// program is reading it, so on Windows the child has to read (`cat`).
#[cfg(unix)]
const ECHO_IDLE: &str = "exec sleep 30";
#[cfg(windows)]
const ECHO_IDLE: &str = "exec cat";

/// A running in-process session, with its on-disk paths.
struct Session {
    paths: SessionPaths,
    handle: Option<std::thread::JoinHandle<anyhow::Result<()>>>,
    _home: tempfile::TempDir,
}

impl Session {
    fn start(name: &str, cols: u16, rows: u16, child_argv: Vec<String>) -> Self {
        Self::start_in(name, &std::env::temp_dir(), cols, rows, child_argv)
    }

    /// [`start`](Self::start), with the child spawned in `cwd`.
    fn start_in(
        name: &str,
        cwd: &std::path::Path,
        cols: u16,
        rows: u16,
        child_argv: Vec<String>,
    ) -> Self {
        let home = tempfile::tempdir().expect("tempdir");
        std::env::set_var("SHELBI_HOME", home.path());
        let id = shelbi_session::layout::derive_id_now(name);
        let paths = SessionPaths::new(&home.path().join("sessions"), &id);
        let args = RunArgs {
            colors: None,
            env: Vec::new(),
            pane: None,
            id: id.clone(),
            name: name.to_string(),
            cwd: cwd.to_path_buf(),
            cols,
            rows,
            task: None,
            raw_output_log: false,
            child_argv,
            // No daemon watchdog in-process: it loops reading the global
            // `$SHELBI_HOME` this harness mutates per test, which would be a
            // data race (see `RunArgs::manage_daemon`).
            manage_daemon: false,
        };
        let handle = std::thread::spawn(move || shelbi_session::run(args));
        // Wait until the listener is actually accepting, not merely until the
        // socket file exists: `bind()` creates the file before `listen()` runs,
        // so a connect in that window is refused (ECONNREFUSED), and the window
        // widens under load. Probing with a real connect (immediately dropped)
        // proves the session is accepting before any test connects for real.
        wait_for(DEADLINE, || UnixStream::connect(paths.sock()).ok().map(|_| ()))
            .expect("session socket should accept connections");
        Self {
            paths,
            handle: Some(handle),
            _home: home,
        }
    }

    fn sock(&self) -> std::path::PathBuf {
        self.paths.sock()
    }

    /// A connected client that announces every capability.
    fn client(&self) -> (Connection, shelbi_client::SessionEvents) {
        Connection::open(&self.sock(), None, capability::ALL).expect("connect")
    }

    fn kill_and_join(&mut self) {
        if let Ok(mut s) = UnixStream::connect(self.sock()) {
            let _ = s.write_all(
                &Frame::Kill(shelbi_proto::Kill {
                    signal: Some(platform::signal::SIGKILL),
                })
                .encode()
                .unwrap(),
            );
        }
        if let Some(h) = self.handle.take() {
            join_within(h, Duration::from_secs(10));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            if let Ok(mut s) = UnixStream::connect(self.sock()) {
                let _ = s.write_all(
                    &Frame::Kill(shelbi_proto::Kill {
                        signal: Some(platform::signal::SIGKILL),
                    })
                    .encode()
                    .unwrap(),
                );
            }
            join_within(h, Duration::from_secs(10));
        }
    }
}

fn join_within(handle: std::thread::JoinHandle<anyhow::Result<()>>, timeout: Duration) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(handle.join());
    });
    let _ = rx.recv_timeout(timeout);
}

/// Read events until `pred` returns `Some`, or the deadline passes.
fn recv_until<T>(
    events: &shelbi_client::SessionEvents,
    timeout: Duration,
    mut pred: impl FnMut(&SessionEvent) -> Option<T>,
) -> Option<T> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(ev) = events.try_recv() {
            if let Some(v) = pred(&ev) {
                return Some(v);
            }
        } else {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    None
}

/// Accumulate [`SessionEvent::Output`] payloads across events until `needle`
/// appears in the running buffer, or the deadline passes. Returns the sequence
/// number of the `Output` event that completed the match, and the bytes seen so
/// far on timeout so the caller can report what actually arrived.
///
/// A single typed token's echo can split across two `Output` frames (the PTY
/// master read, or a relay re-read, lands on a byte boundary mid-token), so a
/// per-event `windows()` check races the framing and flakes. Matching against
/// the accumulated stream is boundary-independent.
fn recv_output_contains(
    events: &shelbi_client::SessionEvents,
    timeout: Duration,
    needle: &[u8],
) -> Result<u64, Vec<u8>> {
    let mut acc: Vec<u8> = Vec::new();
    let found = recv_until(events, timeout, |ev| match ev {
        SessionEvent::Output { seq, data } => {
            acc.extend_from_slice(data);
            acc.windows(needle.len()).any(|w| w == needle).then_some(*seq)
        }
        _ => None,
    });
    found.ok_or(acc)
}

/// Scan `out` for well-formed 32-byte application frames (`<` + 30 identical
/// bytes + `>`), the shape each client sends. Returns the count of whole frames,
/// or the offending 32 bytes if a window is delimited exactly like a frame but
/// carries mixed letters — a genuine mid-write interleave.
///
/// A `<` that is not the start of a well-formed frame is skipped, not treated as
/// interleaving: a drop-to-resync (correct backpressure under load) discards a
/// run of bytes and can truncate a frame, and a loss-truncated fragment must not
/// be mistaken for interleaved input.
fn scan_frames(out: &[u8]) -> Result<usize, Vec<u8>> {
    let mut i = 0;
    let mut blocks = 0;
    while i + 32 <= out.len() {
        if out[i] == b'<' && out[i + 31] == b'>' {
            let payload = &out[i + 1..i + 31];
            if payload.iter().all(|&c| c == payload[0]) {
                blocks += 1;
                i += 32;
                continue;
            }
            return Err(out[i..i + 32].to_vec());
        }
        i += 1;
    }
    Ok(blocks)
}

/// Read one frame of either kind from a raw socket, with a deadline.
fn read_any(stream: &mut UnixStream, buf: &mut Vec<u8>) -> Option<AnyFrame> {
    let mut chunk = [0u8; 8192];
    let deadline = Instant::now() + DEADLINE;
    loop {
        match decode_any(buf) {
            Ok((frame, consumed)) => {
                buf.drain(..consumed);
                return Some(frame);
            }
            Err(shelbi_proto::ProtoError::Incomplete { .. }) => {}
            Err(_) => return None,
        }
        if Instant::now() >= deadline {
            return None;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

// --- tests -----------------------------------------------------------------

#[test]
fn handshake_announces_the_full_capability_set() {
    let _g = serial();
    let mut sess = Session::start("demo/ws/caps", 80, 24, sh_c("exec sleep 30"));
    let (conn, _events) = sess.client();
    assert_eq!(conn.session_protocol_version(), PROTOCOL_VERSION);
    for cap in capability::ALL {
        assert!(conn.supports(cap), "session should announce `{cap}`");
    }
    assert!(!conn.supports("no-such-capability"));
    sess.kill_and_join();
}

#[test]
fn attach_replays_a_snapshot_then_streams_live_output() {
    let _g = serial();
    // The child prints a marker, then idles; tty echo returns anything we type.
    let mut sess = Session::start(
        "demo/ws/attach",
        80,
        24,
        sh_c(&format!("printf READYMARK; {ECHO_IDLE}")),
    );
    let (conn, events) = sess.client();

    // The reader thread feeds the child's first output into the emulator a short
    // moment after the socket appears — longer when the machine is loaded (the
    // reader is just another thread competing to be scheduled). Wait for the
    // marker to be drawn *before* attaching so the resync replay is guaranteed to
    // carry it; otherwise a snapshot raced in that window is legitimately empty.
    wait_for(DEADLINE, || {
        conn.snapshot(None).ok().filter(|s| s.text.contains("READYMARK"))
    })
    .expect("child output should be drawn into the session");
    conn.attach(None).unwrap();

    // The attach replay is a byte stream reconstructing the emulator; the cells
    // the child already drew are painted into it verbatim.
    let replay = recv_until(&events, DEADLINE, |ev| match ev {
        SessionEvent::Resync { replay, .. } => Some(replay.clone()),
        _ => None,
    })
    .expect("attach should deliver a resync replay first");
    assert!(
        replay.windows(9).any(|w| w == b"READYMARK"),
        "replay should carry the child output: {replay:?}"
    );

    // Live output: typed bytes are echoed by the tty and streamed as Output.
    conn.input(b"echoback").unwrap();
    let got = recv_output_contains(&events, DEADLINE, b"echoback");
    assert!(
        got.is_ok(),
        "typed input should stream back as live output; saw: {:?}",
        got.map_err(|b| String::from_utf8_lossy(&b).into_owned())
    );
    sess.kill_and_join();
}

#[test]
fn output_is_sequenced_and_resized_arrives_in_order() {
    let _g = serial();
    let mut sess = Session::start(
        "demo/ws/seq",
        80,
        24,
        sh_c(ECHO_IDLE),
    );
    let (conn, events) = sess.client();
    conn.attach(None).unwrap();
    // Drain the initial resync.
    recv_until(&events, DEADLINE, |ev| {
        matches!(ev, SessionEvent::Resync { .. }).then_some(())
    });

    // Generate some output, then resize, then generate more.
    conn.input(b"aaa").unwrap();
    std::thread::sleep(Duration::from_millis(50));
    conn.resize(100, 40).unwrap();
    // Wait for the in-band resized marker.
    let resized_seq = recv_until(&events, DEADLINE, |ev| match ev {
        SessionEvent::Resized { seq, cols, rows } if *cols == 100 && *rows == 40 => Some(*seq),
        _ => None,
    })
    .expect("an in-band resized marker should arrive in the output stream");
    conn.input(b"bbb").unwrap();
    let later_output = recv_output_contains(&events, DEADLINE, b"bbb")
        .expect("output after the resize should arrive");

    assert!(
        later_output > resized_seq,
        "output after a resize must carry a higher sequence number ({later_output} > {resized_seq})"
    );
    sess.kill_and_join();
}

#[test]
fn slow_client_is_dropped_to_a_resync_without_stalling_others() {
    let _g = serial();
    // A child that floods output so a non-reading client overflows quickly.
    let mut sess = Session::start(
        "demo/ws/slow",
        80,
        24,
        sh_c("while :; do printf 'flood-line-of-output\\n'; done"),
    );

    // A normal, draining client — must keep receiving despite the slow one.
    let (fast, fast_events) = sess.client();
    fast.attach(None).unwrap();

    // A slow raw client: handshake + attach, then never read.
    let mut slow = UnixStream::connect(sess.sock()).unwrap();
    slow.write_all(
        &Frame::Hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            colors: None,
            capabilities: capability::ALL.iter().map(|s| s.to_string()).collect(),
        })
        .encode()
        .unwrap(),
    )
    .unwrap();
    slow.write_all(&Frame::Attach(shelbi_proto::Attach { since_seq: None }).encode().unwrap())
        .unwrap();
    slow.flush().unwrap();

    // The fast client keeps getting output (the PTY reader is not stalled).
    let fast_ok = recv_until(&fast_events, Duration::from_secs(10), |ev| {
        matches!(ev, SessionEvent::Output { data, .. } if !data.is_empty()).then_some(())
    });
    assert!(fast_ok.is_some(), "the draining client must keep receiving output");

    // The slow client, once it reads, finds a resync somewhere in its stream:
    // its queued output was dropped and the screen refreshed.
    slow.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut buf = Vec::new();
    let mut saw_resync = false;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        match read_any(&mut slow, &mut buf) {
            Some(AnyFrame::Ext(ExtFrame::Resync(_))) => {
                saw_resync = true;
                break;
            }
            Some(_) => continue,
            None => break,
        }
    }
    assert!(saw_resync, "a lagging client should be dropped to a resync snapshot");

    // The fast client is still alive and receiving after all that.
    let still_ok = recv_until(&fast_events, DEADLINE, |ev| {
        matches!(ev, SessionEvent::Output { .. }).then_some(())
    });
    assert!(still_ok.is_some(), "the fast client must survive the slow client's drop");

    sess.kill_and_join();
}

#[test]
fn concurrent_input_from_two_clients_is_never_interleaved() {
    let _g = serial();
    // Raw-mode cat echoes exactly what it reads, with no tty cooking, so the
    // observer sees precisely the bytes each client wrote.
    let mut sess = Session::start(
        "demo/ws/arb",
        200,
        50,
        sh_c("stty raw -echo 2>/dev/null; exec cat"),
    );

    let (observer, obs_events) = sess.client();
    observer.attach(None).unwrap();
    recv_until(&obs_events, DEADLINE, |ev| {
        matches!(ev, SessionEvent::Resync { .. }).then_some(())
    });

    const REPS: usize = 40;
    // Two clients send distinct 32-byte framed blocks concurrently.
    let (a, _ae) = sess.client();
    let (b, _be) = sess.client();
    let make = |c: u8| {
        let mut v = vec![b'<'];
        v.extend(std::iter::repeat_n(c, 30));
        v.push(b'>');
        v
    };
    let ta = std::thread::spawn(move || {
        let frame = make(b'A');
        for _ in 0..REPS {
            a.input(&frame).unwrap();
        }
    });
    let tb = std::thread::spawn(move || {
        let frame = make(b'B');
        for _ in 0..REPS {
            b.input(&frame).unwrap();
        }
    });
    ta.join().unwrap();
    tb.join().unwrap();

    // Echoed output is a sequence of intact 32-byte frames in some order — the
    // per-target injection lock guarantees each client's write lands contiguously,
    // never spliced into another's. Collect until every sent frame has been seen
    // (the fast path), the observer is dropped to a resync, or the deadline
    // passes, then verify none is interleaved.
    //
    // The count is deliberately tolerant rather than exact. Two effects perturb
    // it under load without touching the invariant under test: a lagging observer
    // may be dropped to a resync (the same backpressure the slow-client test
    // asserts), and the child's `stty raw -echo` can momentarily lose the race
    // with the first echoed bytes so the tty cooks a few frames twice. Both only
    // ever add or drop *whole, single-letter* frames; neither can splice one
    // client's bytes into another's. So we count whole frames with `scan_frames`
    // (which skips a duplicate- or loss-perturbed fragment instead of mistaking
    // it for interleaving) and require a healthy floor, not the exact total.
    let sent = REPS * 2;
    let mut out: Vec<u8> = Vec::new();
    let _ = recv_until(&obs_events, DEADLINE, |ev| match ev {
        SessionEvent::Output { data, .. } => {
            out.extend_from_slice(data);
            (scan_frames(&out).unwrap_or(0) >= sent).then_some(())
        }
        // Overflowed and dropped: the rest is gone, so stop and verify the clean
        // prefix that arrived before the drop.
        SessionEvent::Resync { .. } => Some(()),
        _ => None,
    });

    let blocks = scan_frames(&out).unwrap_or_else(|sample| {
        panic!(
            "a frame was interleaved mid-write: {:?}",
            String::from_utf8_lossy(&sample)
        )
    });
    // We proved non-interleaving on every whole frame observed; require a healthy
    // number (half of what was sent) so the concurrency was genuinely exercised.
    assert!(
        blocks >= REPS,
        "should have observed many whole frames, saw {blocks} of {sent} sent"
    );
    sess.kill_and_join();
}

#[test]
fn most_recently_active_client_size_wins_debounced() {
    let _g = serial();
    let mut sess = Session::start("demo/ws/size", 80, 24, sh_c("exec sleep 30"));
    let (a, _ae) = sess.client();
    let (b, _be) = sess.client();
    a.attach(None).unwrap();
    b.attach(None).unwrap();

    a.resize(100, 30).unwrap();
    b.resize(120, 40).unwrap();

    // A types: the PTY follows A's viewport.
    a.input(b"x").unwrap();
    let a_size = wait_for(DEADLINE, || {
        let info = a.info().ok()?;
        (info.cols == 100 && info.rows == 30).then_some(())
    });
    assert!(a_size.is_some(), "PTY should follow the client that last sent input (A: 100x30)");

    // B types: now the PTY follows B's viewport.
    b.input(b"y").unwrap();
    let b_size = wait_for(DEADLINE, || {
        let info = a.info().ok()?;
        (info.cols == 120 && info.rows == 40).then_some(())
    });
    assert!(b_size.is_some(), "PTY should follow the newly active client (B: 120x40)");

    // Debounce: a burst of resizes from the active client settles on the last.
    b.resize(130, 45).unwrap();
    b.resize(140, 50).unwrap();
    b.resize(150, 55).unwrap();
    let settled = wait_for(DEADLINE, || {
        let info = a.info().ok()?;
        (info.cols == 150 && info.rows == 55).then_some(())
    });
    assert!(settled.is_some(), "a burst of resizes should settle on the last size");
    sess.kill_and_join();
}

/// Wait for the session to be `cols`x`rows`.
fn wait_for_size(conn: &Connection, cols: u16, rows: u16, why: &str) {
    let mut last = None;
    let got = wait_for(DEADLINE, || {
        let info = conn.info().ok()?;
        last = Some((info.cols, info.rows));
        (last == Some((cols, rows))).then_some(())
    });
    assert!(got.is_some(), "{why}: want {cols}x{rows}, the session is {last:?}");
}

/// The session stays `cols`x`rows` for well over the resize debounce.
fn assert_size_stays(conn: &Connection, cols: u16, rows: u16, why: &str) {
    let until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < until {
        let info = conn.info().unwrap();
        assert_eq!((info.cols, info.rows), (cols, rows), "{why}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A phone beside a desktop: it types without resizing the session, takes the
/// size when asked to, and gives it back by releasing it or by going away. A
/// client that knows nothing of this (the desktop) works as it always has.
#[test]
fn a_client_that_claims_the_size_itself_types_without_taking_it() {
    let _g = serial();
    let mut sess = Session::start("demo/ws/phone", 80, 24, sh_c("exec cat"));
    let (desktop, _de) = sess.client();
    desktop.resize(160, 50).unwrap();
    desktop.attach(None).unwrap();
    desktop.input(b"d").unwrap();
    wait_for_size(&desktop, 160, 50, "the desktop typed");

    let (phone, phone_events) = sess.client();
    phone.release_size().unwrap();
    phone.resize(45, 39).unwrap();
    phone.attach(None).unwrap();
    phone.input(b"typed-on-the-phone").unwrap();
    phone.paste("and-pasted").unwrap();
    recv_output_contains(&phone_events, DEADLINE, b"and-pasted").expect("the program gets both");
    assert_size_stays(&desktop, 160, 50, "the phone typed");

    phone.hold_size().unwrap();
    wait_for_size(&desktop, 45, 39, "the phone claimed the size");
    phone.release_size().unwrap();
    wait_for_size(&desktop, 160, 50, "the phone gave it back");

    phone.hold_size().unwrap();
    wait_for_size(&desktop, 45, 39, "the phone claimed it again");
    drop(phone);
    wait_for_size(&desktop, 160, 50, "the phone is gone");
    sess.kill_and_join();
}

#[test]
fn a_client_that_claims_the_size_itself_needs_no_claim_when_alone() {
    let _g = serial();
    let mut sess = Session::start("demo/ws/phone-alone", 80, 24, sh_c("exec cat"));
    let (phone, _pe) = sess.client();
    phone.release_size().unwrap();
    phone.resize(45, 39).unwrap();
    phone.attach(None).unwrap();
    wait_for_size(&phone, 45, 39, "nobody else is attached");

    let (desktop, _de) = sess.client();
    desktop.resize(160, 50).unwrap();
    desktop.attach(None).unwrap();
    wait_for_size(&phone, 160, 50, "a desktop came");
    drop(desktop);
    wait_for_size(&phone, 45, 39, "and went");
    sess.kill_and_join();
}

/// A session built before `size-claim` would drop a client that sent it the
/// frame. It is never sent: a claim is the empty input that session knows, and
/// a client can tell that there is no typing without taking the size.
#[test]
fn an_old_session_without_size_claims_is_sent_only_what_it_knows() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("old.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let mut stream = accept_within(&listener, TEST_WAIT).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        let mut buf = Vec::new();
        assert!(matches!(read_any(&mut stream, &mut buf), Some(AnyFrame::Core(Frame::Hello(_)))));
        let known = capability::ALL.iter().filter(|c| **c != capability::SIZE_CLAIM);
        let hello = Hello {
            protocol_version: PROTOCOL_VERSION,
            colors: None,
            capabilities: known.map(|c| c.to_string()).collect(),
        };
        stream.write_all(&Frame::Hello(hello).encode().unwrap()).unwrap();
        [read_any(&mut stream, &mut buf), read_any(&mut stream, &mut buf)]
    });

    let (conn, _events) = Connection::open(&sock, None, capability::ALL).unwrap();
    assert!(matches!(
        conn.release_size(),
        Err(shelbi_client::ClientError::Unsupported(capability::SIZE_CLAIM))
    ));
    conn.hold_size().unwrap();
    conn.input(b"x").unwrap();
    let input = |data: &[u8]| Some(AnyFrame::Core(Frame::Input(shelbi_proto::Input { data: data.to_vec() })));
    assert_eq!(server.join().unwrap(), [input(b""), input(b"x")]);
}

#[test]
fn pushed_events_are_gated_by_announced_capabilities() {
    let _g = serial();
    // The child re-sets the title on a loop, so a client that attaches after
    // startup reliably catches a title event (pushed events are not replayed).
    let mut sess = Session::start(
        "demo/ws/events",
        80,
        24,
        sh_c("while :; do printf '\\033]0;NEWTITLE\\007'; sleep 0.2; done"),
    );

    // One client that understands events, one that announced none of them.
    let (full, full_events) = Connection::open(&sess.sock(), None, capability::ALL).unwrap();
    let (bare, bare_events) =
        Connection::open(&sess.sock(), None, &[capability::RESYNC]).unwrap();
    full.attach(None).unwrap();
    bare.attach(None).unwrap();

    // The full client receives the title (and the bell) events.
    // Wait for the child's title, not just any: ConPTY first reports its own
    // (the shell's path) on Windows.
    let title = recv_until(&full_events, DEADLINE, |ev| match ev {
        SessionEvent::Title(t) if t == "NEWTITLE" => Some(t.clone()),
        _ => None,
    });
    assert_eq!(title.as_deref(), Some("NEWTITLE"), "a title-capable client gets the title event");

    // The bare client gets no title event (it did not announce the capability),
    // though it still receives output/resync on the core.
    let bare_title = recv_until(&bare_events, Duration::from_millis(800), |ev| {
        matches!(ev, SessionEvent::Title(_)).then_some(())
    });
    assert!(bare_title.is_none(), "a client that did not announce events must not receive them");
    sess.kill_and_join();
}

#[test]
fn info_snapshot_setmeta_and_detach_work() {
    let _g = serial();
    let mut sess = Session::start(
        "demo/ws/reqs",
        90,
        30,
        sh_c("printf HELLOINFO; exec sleep 30"),
    );
    let (conn, events) = sess.client();

    // info: title/size/metadata/child state.
    let info = wait_for(DEADLINE, || conn.info().ok()).expect("info");
    assert_eq!(info.cols, 90);
    assert_eq!(info.rows, 30);
    assert_eq!(info.name, "demo/ws/reqs");
    assert!(info.child_running);
    assert_eq!(info.argv.first(), Some(&sh()));

    // snapshot: the visible screen text. Poll rather than taking a single shot:
    // the reader thread may not have fed the child's first output into the
    // emulator yet at this instant, especially under load (it did within ~16ms in
    // practice). The marker is delivered reliably — the test just has to wait for
    // it instead of racing the reader.
    let snap = wait_for(DEADLINE, || {
        conn.snapshot(None).ok().filter(|s| s.text.contains("HELLOINFO"))
    })
    .expect("snapshot should show child output");
    assert!(snap.text.contains("HELLOINFO"), "snapshot should show child output: {:?}", snap.text);

    // set-meta: update name + task, reflected in meta.json and a later info.
    conn.set_meta(Some("demo/ws/renamed".into()), Some("t-42".into())).unwrap();
    let updated = wait_for(DEADLINE, || {
        let info = conn.info().ok()?;
        (info.name == "demo/ws/renamed" && info.task.as_deref() == Some("t-42")).then_some(())
    });
    assert!(updated.is_some(), "set-meta should update name and task");
    let on_disk =
        shelbi_session::Meta::from_json(&std::fs::read_to_string(sess.paths.meta()).unwrap())
            .unwrap();
    assert_eq!(on_disk.name, "demo/ws/renamed");
    assert_eq!(on_disk.task.as_deref(), Some("t-42"));

    // detach: after detaching, no further output is delivered.
    conn.attach(None).unwrap();
    recv_until(&events, DEADLINE, |ev| {
        matches!(ev, SessionEvent::Resync { .. }).then_some(())
    });
    conn.detach().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    // Drain anything already in flight.
    while events.try_recv().is_some() {}
    conn.input(b"after-detach").unwrap();
    let leaked = recv_until(&events, Duration::from_millis(600), |ev| {
        matches!(ev, SessionEvent::Output { .. }).then_some(())
    });
    assert!(leaked.is_none(), "a detached client must not receive output");
    sess.kill_and_join();
}

#[test]
fn paste_uses_bracketed_paste_when_the_program_enabled_it() {
    let _g = serial();
    // Enable bracketed paste, raw mode, then echo input back verbatim.
    let mut sess = Session::start(
        "demo/ws/paste",
        80,
        24,
        sh_c("stty raw -echo 2>/dev/null; printf '\\033[?2004h'; exec cat"),
    );
    let (conn, events) = sess.client();
    conn.attach(None).unwrap();
    recv_until(&events, DEADLINE, |ev| {
        matches!(ev, SessionEvent::Resync { .. }).then_some(())
    });
    // Give the child a moment to enable bracketed paste.
    std::thread::sleep(Duration::from_millis(200));

    conn.paste("pasted-text").unwrap();
    // The child echoes the bracketed-paste wrapper the session added. ConPTY's
    // input parser consumes the wrapper before the child reads, so on Windows
    // only the pasted text itself can come back.
    let needle: &[u8] = if cfg!(windows) { b"pasted-text" } else { b"\x1b[200~" };
    let mut out: Vec<u8> = Vec::new();
    let found = recv_until(&events, DEADLINE, |ev| {
        if let SessionEvent::Output { data, .. } = ev {
            out.extend_from_slice(data);
        }
        out.windows(needle.len()).any(|w| w == needle).then_some(())
    });
    assert!(
        found.is_some(),
        "paste should be wrapped in bracketed-paste markers: {:?}",
        String::from_utf8_lossy(&out)
    );
    sess.kill_and_join();
}

#[test]
fn session_answers_a_keepalive_ping_with_a_pong() {
    let _g = serial();
    let mut sess = Session::start("demo/ws/ka", 80, 24, sh_c("exec sleep 30"));
    let mut raw = UnixStream::connect(sess.sock()).unwrap();
    raw.set_read_timeout(Some(DEADLINE)).unwrap();
    raw.write_all(
        &Frame::Hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            colors: None,
            capabilities: vec![capability::KEEPALIVE.to_string()],
        })
        .encode()
        .unwrap(),
    )
    .unwrap();
    let mut buf = Vec::new();
    // Session hello first.
    assert!(matches!(read_any(&mut raw, &mut buf), Some(AnyFrame::Core(Frame::Hello(_)))));
    // Ping → Pong.
    raw.write_all(&ExtFrame::Ping.encode().unwrap()).unwrap();
    raw.flush().unwrap();
    let pong = read_any(&mut raw, &mut buf);
    assert!(matches!(pong, Some(AnyFrame::Ext(ExtFrame::Pong))), "expected a Pong, got {pong:?}");
    sess.kill_and_join();
}

#[test]
fn exited_event_is_pushed_when_the_child_dies() {
    let _g = serial();
    let mut sess = Session::start("demo/ws/exit", 80, 24, sh_c("exec sleep 30"));
    let (conn, events) = sess.client();
    conn.attach(None).unwrap();
    recv_until(&events, DEADLINE, |ev| {
        matches!(ev, SessionEvent::Resync { .. }).then_some(())
    });
    // Kill the child; the session pushes the frozen-core exited event.
    conn.kill(Some(platform::signal::SIGKILL)).unwrap();
    let exited = recv_until(&events, DEADLINE, |ev| match ev {
        SessionEvent::Exited(e) => Some(e.clone()),
        _ => None,
    });
    assert!(exited.is_some(), "an exited event should be pushed when the child dies");
    // By the time any client hears `exited`, the session has marked itself as
    // exiting on disk, so discovery never hands a reattaching client this dying
    // session while it still holds its lock through the flush grace
    // (`client-connect-skips-exited-sessions`).
    assert!(
        sess.paths.exiting().exists(),
        "the exiting marker must be written before `exited` is pushed",
    );
    let root = sess.paths.dir.parent().unwrap().to_path_buf();
    let listed = shelbi_client::list(&root).unwrap();
    assert!(
        shelbi_client::choose_session(&listed, "demo/ws/exit").is_none(),
        "a session that has pushed `exited` is never chosen",
    );
    // run() returns on its own now the child is gone.
    if let Some(h) = sess.handle.take() {
        join_within(h, Duration::from_secs(10));
    }
}

#[test]
fn client_falls_back_to_core_when_a_capability_was_not_announced() {
    let _g = serial();
    // A mock session that announces NO capabilities. The client must then send a
    // paste as a core Input frame, not a Paste ext frame.
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("mock.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let mut stream = accept_within(&listener, TEST_WAIT).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        let mut buf = Vec::new();
        // Read the client hello.
        assert!(matches!(read_any(&mut stream, &mut buf), Some(AnyFrame::Core(Frame::Hello(_)))));
        // Reply announcing nothing.
        stream
            .write_all(
                &Frame::Hello(Hello {
                    protocol_version: PROTOCOL_VERSION,
                    colors: None,
                    capabilities: vec![],
                })
                .encode()
                .unwrap(),
            )
            .unwrap();
        // The next frame the client sends for a paste must be a core Input.
        match read_any(&mut stream, &mut buf) {
            Some(AnyFrame::Core(Frame::Input(i))) => String::from_utf8_lossy(&i.data).into_owned(),
            other => panic!("expected a core Input fallback, got {other:?}"),
        }
    });

    let (conn, _events) = Connection::open(&sock, None, capability::ALL).unwrap();
    assert!(!conn.supports(capability::PASTE), "mock announced no capabilities");
    conn.paste("falls-back").unwrap();
    let delivered = server.join().unwrap();
    assert_eq!(delivered, "falls-back", "paste should fall back to raw input");
    // info has no core fallback: it errors rather than sending a frame.
    assert!(matches!(
        conn.info(),
        Err(shelbi_client::ClientError::Unsupported(_))
    ));
}

// --- live cwd (`sp-session-cwd`) ---------------------------------------------

/// An interactive POSIX shell with a clean environment, so no rc file or
/// prompt integration emits an OSC 7 the test didn't ask for. `env` execs the
/// shell, which leads the PTY's foreground group like a user's would.
#[cfg(unix)]
fn plain_shell() -> Vec<String> {
    ["/usr/bin/env", "-i", "PATH=/usr/bin:/bin", "PS1=$ ", "/bin/sh", "-i"]
        .map(String::from)
        .to_vec()
}

#[cfg(unix)]
fn canon(p: impl AsRef<std::path::Path>) -> std::path::PathBuf {
    p.as_ref()
        .canonicalize()
        .unwrap_or_else(|e| panic!("canonicalize {}: {e}", p.as_ref().display()))
}

/// Poll the session's `cwd` answer until `want` holds, returning the last
/// answer either way so a failure says what the session actually reported.
#[cfg(unix)]
fn wait_for_cwd(
    conn: &Connection,
    want: impl Fn(&shelbi_proto::CwdData) -> bool,
) -> (bool, Option<shelbi_proto::CwdData>) {
    let mut last = None;
    let hit = wait_for(DEADLINE, || {
        let data = conn.cwd_data().ok()?;
        let ok = want(&data);
        last = Some(data);
        ok.then_some(())
    });
    (hit.is_some(), last)
}

/// Run `line` in the shell, then wait until its `marker` output (spelled
/// `MA""RK`-style in `line` so the echo of the typed command can't match) shows
/// on screen: every byte printed before it has then been through the session.
#[cfg(unix)]
fn run_and_wait(conn: &Connection, line: &str, marker: &str) {
    conn.input(format!("{line}\n").as_bytes()).unwrap();
    wait_for(DEADLINE, || {
        conn.snapshot(None).ok().filter(|s| s.text.contains(marker))
    })
    .unwrap_or_else(|| panic!("{marker:?} never appeared after {line:?}"));
}

#[test]
#[cfg(unix)] // No foreground-process cwd lookup on Windows.
fn cwd_follows_cd_in_a_shell_without_osc7() {
    let _g = serial();
    let spawn = tempfile::tempdir().unwrap();
    let sub = tempfile::tempdir().unwrap();
    let mut sess = Session::start_in("demo/pane/cwd-cd", spawn.path(), 100, 30, plain_shell());
    let (conn, _events) = sess.client();
    assert!(conn.supports(capability::CWD));

    // Before any cd: the shell's own cwd, the spawn dir.
    let (ok, last) = wait_for_cwd(&conn, |d| {
        d.source == shelbi_proto::CwdSource::Process && canon(&d.path) == canon(spawn.path())
    });
    assert!(ok, "the shell starts in its spawn dir, got {last:?}");

    // `cd /tmp` with no OSC 7 anywhere: read off the foreground process.
    conn.input(b"cd /tmp\n").unwrap();
    let (ok, last) = wait_for_cwd(&conn, |d| {
        d.source == shelbi_proto::CwdSource::Process && canon(&d.path) == canon("/tmp")
    });
    assert!(ok, "cwd should follow `cd /tmp`, got {last:?}");
    assert_eq!(conn.cwd().map(canon), Some(canon("/tmp")));

    // A program in front of the shell answers with its own directory (the
    // `vim` in a subdirectory case): a subshell job leads the foreground group.
    let sub_path = sub.path().to_str().unwrap();
    conn.input(format!("(cd '{sub_path}' && exec sleep 30)\n").as_bytes()).unwrap();
    let (ok, last) = wait_for_cwd(&conn, |d| canon(&d.path) == canon(sub.path()));
    assert!(ok, "the foreground job's directory should answer, got {last:?}");
    // Interrupt it: the shell, still in /tmp, is back in front.
    conn.input(b"\x03").unwrap();
    let (ok, last) = wait_for_cwd(&conn, |d| canon(&d.path) == canon("/tmp"));
    assert!(ok, "the shell's cwd answers again once the job ends, got {last:?}");

    // `info` keeps reporting the spawn cwd, for compatibility.
    let info = conn.info().unwrap();
    assert_eq!(canon(&info.cwd), canon(spawn.path()));
    sess.kill_and_join();
}

/// Wait for the session to say `want` is in front, returning what it said
/// meanwhile.
#[cfg(unix)]
fn wait_for_front(events: &shelbi_client::SessionEvents, want: Option<&str>) -> Vec<Option<String>> {
    let mut said = Vec::new();
    let hit = wait_for(DEADLINE, || {
        while let Some(ev) = events.try_recv() {
            if let SessionEvent::Foreground(program) = ev {
                said.push(program.map(|p| p.name));
            }
        }
        (said.last().map(Option::as_deref) == Some(want)).then_some(())
    });
    assert!(hit.is_some(), "expected {want:?} in front, heard {said:?}");
    said
}

/// What the program below runs: a while of nothing. No test of its own.
#[test]
#[ignore = "run by the_program_in_front_is_pushed_as_it_changes"]
fn idles_as_a_program_in_front() {
    std::thread::sleep(Duration::from_secs(60));
}

/// The session names the program in front of its shell, by its own name, as
/// it starts and ends, and to a client that attaches while it runs.
#[test]
#[cfg(unix)] // A ConPTY has no foreground process group.
fn the_program_in_front_is_pushed_as_it_changes() {
    let _g = serial();
    // An executable of an unknown name, with a path and arguments: this one,
    // since macOS runs no copy of its own.
    let dir = tempfile::tempdir().unwrap();
    let tool = dir.path().join("MyTool");
    std::fs::copy(std::env::current_exe().unwrap(), &tool).unwrap();
    let mut sess = Session::start("demo/pane/front", 100, 30, plain_shell());
    let (conn, events) = sess.client();
    assert!(conn.supports(capability::EVENT_FOREGROUND));
    conn.attach(None).unwrap();
    assert_eq!(wait_for_front(&events, None), [None], "the shell is in front as it attaches");

    let line = format!("'{}' --ignored --exact idles_as_a_program_in_front\n", tool.display());
    conn.input(line.as_bytes()).unwrap();
    assert_eq!(wait_for_front(&events, Some("MyTool")), [Some("MyTool".to_string())]);

    // Another client hears of it as it attaches.
    let (second, second_events) = sess.client();
    second.attach(None).unwrap();
    assert_eq!(wait_for_front(&second_events, Some("MyTool")), [Some("MyTool".to_string())]);

    conn.input(b"\x03").unwrap();
    assert_eq!(wait_for_front(&events, None), [None], "the shell is back");
    wait_for_front(&second_events, None);
    sess.kill_and_join();
}

/// A pipeline's leader may be gone while the rest of it runs (`ls | less`):
/// the rest names it.
#[test]
#[cfg(unix)]
fn a_pipeline_is_named_after_its_leader_is_gone() {
    let _g = serial();
    let mut sess = Session::start("demo/pane/pipe", 100, 30, plain_shell());
    let (conn, events) = sess.client();
    conn.attach(None).unwrap();
    wait_for_front(&events, None);
    conn.input(b"true | tail -f /dev/null\n").unwrap();
    wait_for_front(&events, Some("tail"));
    conn.input(b"\x03").unwrap();
    wait_for_front(&events, None);
    sess.kill_and_join();
}

/// A client from before the event is never sent one.
#[test]
#[cfg(unix)]
fn a_client_without_the_capability_hears_nothing_of_the_foreground() {
    let _g = serial();
    let mut sess = Session::start("demo/pane/front-old", 100, 30, plain_shell());
    let caps: Vec<&str> = capability::ALL.iter().copied().filter(|c| *c != capability::EVENT_FOREGROUND).collect();
    let (old, old_events) = Connection::open(&sess.sock(), None, &caps).unwrap();
    let (new, new_events) = sess.client();
    old.attach(None).unwrap();
    new.attach(None).unwrap();
    new.input(b"sleep 30\n").unwrap();
    wait_for_front(&new_events, Some("sleep"));
    while let Some(ev) = old_events.try_recv() {
        assert!(!matches!(ev, SessionEvent::Foreground(_)), "{ev:?}");
    }
    sess.kill_and_join();
}

/// `info` tells a shell at its prompt from one with a command in front: the
/// clients end a shell with its page only when it is known to be idle.
#[test]
#[cfg(unix)] // A ConPTY has no foreground process group.
fn info_says_whether_the_shell_itself_is_in_front() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let mut sess = Session::start_in("demo/pane/front", dir.path(), 100, 30, plain_shell());
    let (conn, _events) = sess.client();
    let becomes = |want: Option<bool>| {
        let deadline = Instant::now() + TEST_WAIT;
        loop {
            let got = conn.info().unwrap().child_in_front;
            if got == want || Instant::now() >= deadline {
                return got;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    assert_eq!(becomes(Some(true)), Some(true), "a fresh shell waits at its prompt");
    conn.input(b"sleep 30\n").unwrap();
    assert_eq!(becomes(Some(false)), Some(false), "a plain command, no full screen");
    conn.input(b"\x03").unwrap();
    assert_eq!(becomes(Some(true)), Some(true), "back at the prompt");
    sess.kill_and_join();
}

#[test]
#[cfg(unix)]
fn cwd_prefers_a_local_osc7() {
    let _g = serial();
    let spawn = tempfile::tempdir().unwrap();
    let reported = tempfile::tempdir().unwrap();
    let mut sess = Session::start_in("demo/pane/cwd-osc7", spawn.path(), 100, 30, plain_shell());
    let (conn, _events) = sess.client();

    // The shell really is in /tmp...
    conn.input(b"cd /tmp\n").unwrap();
    let (ok, last) = wait_for_cwd(&conn, |d| canon(&d.path) == canon("/tmp"));
    assert!(ok, "cwd should follow `cd /tmp`, got {last:?}");

    // ...but its prompt integration says otherwise, with an empty host: the
    // OSC 7 is the fresher answer and wins.
    let dir = reported.path().to_str().unwrap();
    conn.input(format!("printf '\\033]7;file://%s\\007' '{dir}'\n").as_bytes()).unwrap();
    let (ok, last) = wait_for_cwd(&conn, |d| {
        d.source == shelbi_proto::CwdSource::Osc7 && d.path == dir
    });
    assert!(ok, "a local OSC 7 should win over the process cwd, got {last:?}");

    // This machine's own name counts as local too; `cd /tmp` plus an OSC 7 for
    // /tmp is what a prompt that emits one does on every directory change.
    let host = shelbi_session::cwd::local_hostname();
    if !host.is_empty() {
        conn.input(format!("cd / && printf '\\033]7;file://%s/tmp\\007' '{host}'\n").as_bytes())
            .unwrap();
        let (ok, last) = wait_for_cwd(&conn, |d| {
            d.source == shelbi_proto::CwdSource::Osc7 && d.path == "/tmp"
        });
        assert!(ok, "an OSC 7 naming {host:?} should be read, got {last:?}");
    }
    sess.kill_and_join();
}

#[test]
#[cfg(unix)]
fn osc7_from_another_host_is_ignored() {
    let _g = serial();
    let spawn = tempfile::tempdir().unwrap();
    // A directory that exists here, so only the host can rule the OSC 7 out.
    let elsewhere = tempfile::tempdir().unwrap();
    let mut sess = Session::start_in("demo/pane/cwd-ssh", spawn.path(), 100, 30, plain_shell());
    let (conn, _events) = sess.client();

    conn.input(b"cd /tmp\n").unwrap();
    let (ok, last) = wait_for_cwd(&conn, |d| canon(&d.path) == canon("/tmp"));
    assert!(ok, "cwd should follow `cd /tmp`, got {last:?}");

    // What a shell inside `ssh far-away` prints at its prompt. Wait for the
    // marker printed after it, twice over, so the OSC 7 has surely been read.
    let dir = elsewhere.path().to_str().unwrap();
    run_and_wait(
        &conn,
        &format!("printf '\\033]7;file://far-away.invalid%s\\007' '{dir}'; echo OS\"\"C7SENT"),
        "OSC7SENT",
    );
    run_and_wait(&conn, "echo AF\"\"TER", "AFTER");

    let data = conn.cwd_data().unwrap();
    assert_eq!(data.source, shelbi_proto::CwdSource::Process, "got {data:?}");
    assert_eq!(canon(&data.path), canon("/tmp"));
    sess.kill_and_join();
}

#[test]
fn an_old_session_without_cwd_falls_back_to_its_spawn_dir() {
    let _g = serial();
    // A mock of a session built before `cwd`: it announces everything else. The
    // client must not send it a `cwd` frame (an unknown type to that session),
    // and `dir()` falls back to the spawn cwd `info` reports.
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("old.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let mut stream = accept_within(&listener, TEST_WAIT).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        let mut buf = Vec::new();
        assert!(matches!(read_any(&mut stream, &mut buf), Some(AnyFrame::Core(Frame::Hello(_)))));
        let old_caps = capability::ALL
            .iter()
            .filter(|c| **c != capability::CWD)
            .map(|c| c.to_string())
            .collect();
        stream
            .write_all(
                &Frame::Hello(Hello {
                    protocol_version: PROTOCOL_VERSION,
                    colors: None,
                    capabilities: old_caps,
                })
                .encode()
                .unwrap(),
            )
            .unwrap();
        // The first request to reach it is `info`, never `cwd`.
        match read_any(&mut stream, &mut buf) {
            Some(AnyFrame::Ext(ExtFrame::Info(_))) => {}
            other => panic!("an old session must only be asked for info, got {other:?}"),
        }
        let info = shelbi_proto::InfoData {
            title: None,
            cols: 80,
            rows: 24,
            alt_screen: false,
            bracketed_paste: false,
            kitty_flags: 0,
            name: "demo/pane/old".into(),
            task: None,
            argv: vec!["/bin/sh".into()],
            cwd: "/spawned/here".into(),
            child_running: true,
            child_in_front: None,
        };
        stream.write_all(&ExtFrame::InfoData(info).encode().unwrap()).unwrap();
        // Hold the connection until the client is done with it.
        let _ = read_any(&mut stream, &mut buf);
    });

    let (conn, _events) = Connection::open(&sock, None, capability::ALL).unwrap();
    assert!(!conn.supports(capability::CWD));
    assert_eq!(conn.cwd(), None, "an old session can't name its live cwd");
    assert!(matches!(
        conn.cwd_data(),
        Err(shelbi_client::ClientError::Unsupported(capability::CWD))
    ));
    assert_eq!(conn.dir(), Some(std::path::PathBuf::from("/spawned/here")));
    drop(conn);
    server.join().unwrap();
}

#[test]
fn discovery_lists_sessions_and_reaps_dead_directories() {
    let _g = serial();
    let mut sess = Session::start("demo/ws/disco", 80, 24, sh_c("exec sleep 30"));
    let root = sess.paths.dir.parent().unwrap().to_path_buf();

    // A dead session directory: meta.json + an unheld lock file.
    let dead = root.join("deaddeaddeaddead");
    std::fs::create_dir_all(&dead).unwrap();
    std::fs::write(
        dead.join("meta.json"),
        shelbi_session::Meta {
            pane: None,
            id: "deaddeaddeaddead".into(),
            name: "demo/ws/gone".into(),
            argv: vec!["claude".into()],
            cwd: "/tmp".into(),
            task: None,
            launched_at: "2026-10-03T00:00:00Z".into(),
            protocol_version: PROTOCOL_VERSION,
            pid: 0,
        }
        .to_json()
        .unwrap(),
    )
    .unwrap();
    std::fs::write(dead.join("lock"), b"").unwrap(); // present but nobody holds it

    // list sees both; the live one is alive, the dead one is not.
    let listed = shelbi_client::list(&root).unwrap();
    let live = listed.iter().find(|s| s.meta.name == "demo/ws/disco").expect("live listed");
    assert!(live.alive, "the running session's lock is held");
    let gone = listed.iter().find(|s| s.meta.name == "demo/ws/gone").expect("dead listed");
    assert!(!gone.alive, "the dead session's lock is not held");

    // reap_dead removes the dead directory but leaves the live one.
    let reaped = shelbi_client::reap_dead(&root).unwrap();
    assert!(reaped.contains(&"deaddeaddeaddead".to_string()), "dead dir reaped: {reaped:?}");
    assert!(!dead.exists(), "dead directory should be gone");
    assert!(sess.paths.dir.exists(), "the live session directory must survive");
    assert!(shelbi_session::lock::is_held(&sess.paths.lock()), "live session still alive");

    sess.kill_and_join();
}

/// Count the file descriptors this process currently has open. The session runs
/// in-process (on a `run()` thread), so a client connection that is dropped
/// without winding down leaves *both* ends held in this one process — the
/// client's reader thread (parked on `read`, holding the socket) and the
/// session's per-connection handler — and both show up here. Portable across the
/// crate's platforms: Linux exposes `/proc/self/fd`, macOS `/dev/fd`. The read
/// opens one transient fd, counted identically every call so deltas cancel.
/// On Windows, the process's open handle count (sockets and thread handles
/// included).
#[cfg(windows)]
fn open_fd_count() -> usize {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut n = 0u32;
    // SAFETY: the pseudo-handle needs no closing; `n` is ours.
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) };
    n as usize
}

#[cfg(unix)]
fn open_fd_count() -> usize {
    for dir in ["/proc/self/fd", "/dev/fd"] {
        if let Ok(rd) = std::fs::read_dir(dir) {
            return rd.count();
        }
    }
    0
}

#[test]
fn dropping_a_throwaway_connection_leaks_nothing() {
    // The `rt-find-the-5s-connection-to-the-review-session` leak: a caller that
    // opens a `Connection`, makes one request, and drops it — exactly what the
    // backend's per-tick `snapshot`/`info`/`title`/liveness polls do, about every
    // 5 s against a serving review slot. Each such connection completes the hello
    // (so the server's handshake timeout never reaps it) and then goes idle. If
    // dropping the `Connection` doesn't actively close the channel, its reader
    // thread stays parked on `read` holding the socket open, which keeps the
    // session's handler and its three descriptors alive — one leaked set per poll,
    // until the session runs out of descriptors. `Connection`'s `Drop` must shut
    // the channel down so both ends wind up; 200 open/request/drop cycles then
    // leave the fd count flat.
    let _g = serial();
    let mut sess = Session::start("demo/ws/dropconn", 80, 24, sh_c("exec sleep 60"));

    // One open + request + drop, mirroring a backend poll.
    let cycle = |sess: &Session| {
        let (conn, _events) = sess.client();
        let _ = conn.info().expect("info reply");
        drop(conn);
    };

    // Warm up so first-connection lazy allocations settle, then baseline once the
    // fd count stops moving.
    for _ in 0..5 {
        cycle(&sess);
    }
    let base = wait_for(DEADLINE, {
        let mut last = 0usize;
        let mut stable = 0u8;
        move || {
            let now = open_fd_count();
            if now == last {
                stable += 1;
            } else {
                stable = 0;
                last = now;
            }
            (stable >= 2).then_some(last)
        }
    })
    .expect("fd count settles before the run");

    for _ in 0..200 {
        cycle(&sess);
    }

    // Both the client reader threads and the session handlers must have wound
    // down, so the fd count returns to the baseline. A per-connection leak would
    // grow it by several descriptors each cycle — hundreds total.
    let after = wait_for(DEADLINE, || {
        let now = open_fd_count();
        (now <= base + 8).then_some(now)
    })
    .unwrap_or_else(open_fd_count);
    assert!(
        after <= base + 8,
        "descriptors leaked across 200 open/request/drop cycles: base={base}, after={after}",
    );

    sess.kill_and_join();
}

/// Best-effort live thread count for this process (the in-process session shares
/// it). `ps` is portable enough for a diagnostic: Linux exposes `thcount`, macOS
/// lists one line per thread under `ps -M`. Returns `None` if neither works.
#[cfg(test)]
fn live_thread_count() -> Option<usize> {
    use std::process::Command;
    let pid = std::process::id().to_string();
    if let Ok(o) = Command::new("ps").args(["-o", "thcount=", "-p", &pid]).output() {
        if o.status.success() {
            if let Ok(n) = String::from_utf8_lossy(&o.stdout).trim().parse::<usize>() {
                return Some(n);
            }
        }
    }
    if let Ok(o) = Command::new("ps").args(["-M", "-p", &pid]).output() {
        if o.status.success() {
            // One header line plus one line per thread.
            let lines = String::from_utf8_lossy(&o.stdout).lines().count();
            return Some(lines.saturating_sub(1));
        }
    }
    None
}

/// Live soak: drive the production review-slot poll (open a `Connection`,
/// `snapshot`+`info`, drop) against a real session at the ~5 s poll cadence for
/// several minutes, sampling the process fd and thread counts. This is the
/// automated stand-in for the task's "leave a review open in the TUI for 30
/// minutes" check — same shape, compressed so it fits a test run. Ignored by
/// default (it is a timed soak); run with:
///   cargo test -p shelbi-client --test protocol_e2e -- --ignored --nocapture live_review_poll_soak_stays_flat
#[test]
#[ignore = "timed soak; run explicitly to capture live fd/thread numbers"]
fn live_review_poll_soak_stays_flat() {
    let _g = serial();
    let mut sess = Session::start("demo/ws/soak", 80, 24, sh_c("exec sleep 600"));

    let poll = |sess: &Session| {
        let (conn, _events) = sess.client();
        let _ = conn.snapshot(None);
        let _ = conn.info();
        drop(conn);
    };

    // Warm up, then baseline.
    for _ in 0..3 {
        poll(&sess);
    }
    std::thread::sleep(Duration::from_millis(500));
    let base_fds = open_fd_count();
    let base_threads = live_thread_count();
    eprintln!("SOAK baseline: fds={base_fds} threads={base_threads:?}");

    // 36 polls at a 5 s cadence ~= 3 minutes (shortened from 30 at the real
    // cadence to keep the run tractable; the per-poll shape is identical).
    let polls = 36usize;
    for i in 0..polls {
        poll(&sess);
        if i % 6 == 0 {
            eprintln!(
                "SOAK t={}s: fds={} threads={:?}",
                i * 5,
                open_fd_count(),
                live_thread_count(),
            );
        }
        std::thread::sleep(Duration::from_secs(5));
    }

    let after_fds = open_fd_count();
    let after_threads = live_thread_count();
    eprintln!("SOAK final: fds={after_fds} threads={after_threads:?}");
    assert!(
        after_fds <= base_fds + 8,
        "fds grew over the soak: base={base_fds}, after={after_fds}",
    );
    if let (Some(b), Some(a)) = (base_threads, after_threads) {
        assert!(a <= b + 4, "threads grew over the soak: base={b}, after={a}");
    }

    sess.kill_and_join();
}
