//! Real-PTY integration tests for the `shelbi __session` body ([`shelbi_session::run`]).
//!
//! These drive `run()` on a background thread against a genuine PTY with a real
//! POSIX `sh` child (`/bin/sh`; Git for Windows' `sh.exe` under ConPTY on Windows;
//! no external agent binary), covering the acceptance criteria:
//! the on-disk layout and socket-path limit, the scrubbed child environment, the
//! query responder answering with **no client attached**, `exit.json` /
//! `final.txt` on child exit, process-group kill, and no descriptor leak.
//!
//! `run()` resolves `~/.shelbi/sessions` from `$SHELBI_HOME`, which is a
//! process-global env var, so the whole file runs under one serial lock.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use shelbi_core::platform::{self, ipc::UnixStream};
use shelbi_proto::{Attach, Frame, Hello, Kill};
#[cfg(unix)]
use shelbi_proto::{decode_any, AnyFrame, ClientColors, ExtFrame};
use shelbi_session::{layout::SessionPaths, RunArgs};

fn serial() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

/// A generous upper bound for polling a one-time condition to completion:
/// the socket binding, the child writing a file, fd/thread counts settling, the
/// run thread joining after a kill. Sized so a loaded host — several workers and
/// a parallel `cargo build --workspace` saturating every core — still satisfies
/// a healthy condition far inside it, while a genuine hang or leak never
/// satisfies it and still trips the caller's assertion at the deadline. A longer
/// deadline never weakens a check; it only removes the false failures that come
/// from scheduler starvation, not from the behavior under test.
const SETTLE: Duration = Duration::from_secs(30);

/// How long to wait for a protocol frame we expect to arrive (a hello reply, an
/// attach replay). Generous for the same load reasons as [`SETTLE`]: a reply
/// that is merely slow under load still reads cleanly, while one that never
/// comes still fails the caller's assertion once this elapses.
const FRAME_READ: Duration = Duration::from_secs(15);

/// Set `$SHELBI_HOME` to a fresh temp dir for this test; returns the guard that
/// cleans it up when dropped.
fn set_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("tempdir");
    std::env::set_var("SHELBI_HOME", home.path());
    home
}

/// Poll `f` until it returns `Some`, or the deadline passes.
fn wait_for<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn alive(pid: i32) -> bool {
    platform::pid_alive(pid as u32)
}

/// The POSIX shell the test children run under: `/bin/sh` on Unix, Git for
/// Windows' `sh.exe` on Windows.
fn sh() -> String {
    platform::posix_shell().to_string_lossy().into_owned()
}

/// A path as a POSIX shell word. `sh` reads `\` as an escape, so Windows paths
/// go `/`-separated (which MSYS accepts).
fn sh_path(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

/// Join a `run()` thread with a hard deadline, returning `None` if it does not
/// finish in time (rather than blocking forever on a broken kill path). The
/// handle is moved into a helper thread so a stuck join leaks that thread
/// instead of wedging the test; the process exits normally regardless.
fn join_within(
    handle: std::thread::JoinHandle<anyhow::Result<()>>,
    timeout: Duration,
) -> Option<anyhow::Result<()>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(handle.join());
    });
    rx.recv_timeout(timeout)
        .ok()
        .map(|joined| joined.expect("run thread panicked"))
}

/// Join with a hard deadline, failing loudly if the thread does not return: a
/// kill that never reached the child would otherwise hang the whole CI job.
fn join_run(
    handle: std::thread::JoinHandle<anyhow::Result<()>>,
    timeout: Duration,
) -> anyhow::Result<()> {
    join_within(handle, timeout).unwrap_or_else(|| {
        panic!("session run() did not return within {timeout:?}; the kill did not reach the child")
    })
}

struct RunningSession {
    paths: SessionPaths,
    handle: Option<std::thread::JoinHandle<anyhow::Result<()>>>,
    // Kept alive for the session's lifetime.
    _home: tempfile::TempDir,
}

impl RunningSession {
    /// Start `run()` on a thread with the given child argv and size, and wait for
    /// the socket to appear.
    fn start(name: &str, cwd: &Path, cols: u16, rows: u16, child_argv: Vec<String>) -> Self {
        Self::start_inner(name, cwd, cols, rows, child_argv, false, Vec::new(), None)
    }

    /// [`Self::start`] for a split pane's session: its extra variables and
    /// what it launched.
    fn start_pane(
        name: &str,
        cwd: &Path,
        child_argv: Vec<String>,
        env: Vec<(String, String)>,
        pane: shelbi_session::PaneMeta,
    ) -> Self {
        Self::start_inner(name, cwd, 80, 24, child_argv, false, env, Some(pane))
    }

    fn start_with_raw_log(
        name: &str,
        cwd: &Path,
        child_argv: Vec<String>,
    ) -> Self {
        Self::start_inner(name, cwd, 80, 24, child_argv, true, Vec::new(), None)
    }

    #[allow(clippy::too_many_arguments)]
    fn start_inner(
        name: &str,
        cwd: &Path,
        cols: u16,
        rows: u16,
        child_argv: Vec<String>,
        raw_output_log: bool,
        env: Vec<(String, String)>,
        pane: Option<shelbi_session::PaneMeta>,
    ) -> Self {
        let home = set_home();
        let id = shelbi_session::layout::derive_id_now(name);
        let paths = SessionPaths::new(&home.path().join("sessions"), &id);
        let args = RunArgs {
            colors: None,
            env,
            pane,
            id: id.clone(),
            name: name.to_string(),
            cwd: cwd.to_path_buf(),
            cols,
            rows,
            task: None,
            raw_output_log,
            child_argv,
            // No daemon watchdog in-process: it loops reading the global
            // `$SHELBI_HOME` this harness mutates per test, which would be a
            // data race (see `RunArgs::manage_daemon`).
            manage_daemon: false,
        };
        let handle = std::thread::spawn(move || shelbi_session::run(args));
        // Wait for the socket to be bound. `run()` binds it only after opening
        // the PTY, spawning the child, and starting three background threads
        // (session.rs); on a host under parallel-build load that cold startup can
        // take several seconds, so poll up to the generous `SETTLE` deadline
        // rather than a tight one that races scheduler starvation.
        let sock = paths.sock();
        wait_for(SETTLE, || sock.exists().then_some(()))
            .expect("session socket should appear");
        Self {
            paths,
            handle: Some(handle),
            _home: home,
        }
    }

    fn connect(&self) -> UnixStream {
        let stream = self.connect_raw();
        // Bound reads so a never-arriving frame surfaces as a prompt error rather
        // than a hang, but keep the bound generous (`FRAME_READ`): a reply that is
        // merely slow under load must still read cleanly.
        stream.set_read_timeout(Some(FRAME_READ)).unwrap();
        stream
    }

    /// Connect with no read timeout set: the caller picks its own bound.
    fn connect_raw(&self) -> UnixStream {
        // Retry a transient connect failure rather than panic. The leak probes
        // fire connects in rapid bursts; on a loaded host the accept thread can be
        // starved long enough for the listen backlog to fill, and the kernel then
        // refuses a connect (`ECONNREFUSED` on macOS) even though the session is
        // perfectly healthy and draining — a test artifact of the burst, not the
        // behavior under test. A not-yet-visible socket file (`NotFound`) is the
        // same kind of transient startup race. Poll past both up to `SETTLE`; a
        // genuinely dead listener keeps refusing and still fails at the deadline.
        let sock = self.paths.sock();
        wait_for(SETTLE, || match UnixStream::connect(&sock) {
            Ok(s) => Some(s),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                ) =>
            {
                None
            }
            // Windows doesn't report a missing socket file as `NotFound`.
            Err(_) if !sock.exists() => None,
            Err(e) => panic!("connect: {e:?}"),
        })
        .expect("session accepts a connection within the deadline")
    }

    /// Send a kill frame to end the child, then join the run thread.
    fn kill_and_join(&mut self) -> anyhow::Result<()> {
        send_kill(&self.paths.sock());
        join_run(self.handle.take().expect("joined once"), SETTLE)
    }
}

/// Best-effort: connect to the session socket and send a `SIGKILL` frame. Retries
/// a transient connection refusal (a momentarily full accept backlog under load)
/// for a short window so the kill still reaches a healthy session; a *missing*
/// socket means the session already exited (nothing to kill), so that returns at
/// once rather than waiting out the window.
fn send_kill(sock: &Path) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        // Checked first: on Windows a connect to a missing socket file fails
        // with a refusal, not `NotFound`, and would be retried.
        if !sock.exists() {
            return;
        }
        match UnixStream::connect(sock) {
            Ok(mut s) => {
                if let Ok(frame) = Frame::Kill(Kill {
                    signal: Some(platform::signal::SIGKILL),
                })
                .encode()
                {
                    let _ = s.write_all(&frame);
                }
                return;
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::ConnectionRefused
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            // Socket gone (session exited) or any other error: best effort, done.
            Err(_) => return,
        }
    }
}

impl Drop for RunningSession {
    fn drop(&mut self) {
        // Backstop: if a test returned early, make sure the run thread is not
        // left waiting on a live child.
        if let Some(handle) = self.handle.take() {
            send_kill(&self.paths.sock());
            // Bounded join: never let a stuck run thread hang teardown, and
            // never panic from Drop (a double-panic would abort the process).
            let _ = join_within(handle, SETTLE);
        }
    }
}

/// Read one frame from a stream (helper for the hello handshake).
fn read_frame(stream: &mut UnixStream) -> Option<Frame> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let deadline = Instant::now() + FRAME_READ;
    loop {
        match Frame::decode(&buf) {
            Ok((frame, _)) => return Some(frame),
            Err(shelbi_proto::ProtoError::Incomplete { .. }) => {}
            Err(_) => return None,
        }
        if Instant::now() >= deadline {
            return None;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => return None,
        }
    }
}

#[test]
fn creates_layout_and_answers_hello_then_exits_on_kill() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let mut sess = RunningSession::start(
        "demo/ws/alpha",
        dir.path(),
        90,
        30,
        vec![sh(), "-c".into(), "exec sleep 10".into()],
    );

    // meta.json, lock, sock all present; socket path under the limit.
    assert!(sess.paths.meta().exists(), "meta.json written");
    assert!(shelbi_session::lock::is_held(&sess.paths.lock()), "lock held while alive");
    sess.paths.check_socket_fits().expect("socket path fits");

    let meta = shelbi_session::Meta::from_json(
        &std::fs::read_to_string(sess.paths.meta()).unwrap(),
    )
    .unwrap();
    assert_eq!(meta.name, "demo/ws/alpha");
    assert_eq!(meta.argv, vec![sh().as_str(), "-c", "exec sleep 10"]);
    assert_eq!(meta.protocol_version, shelbi_proto::PROTOCOL_VERSION);

    // Hello handshake over the socket.
    let mut stream = sess.connect();
    let hello = Frame::Hello(Hello {
        protocol_version: shelbi_proto::PROTOCOL_VERSION,
        colors: None,
        capabilities: vec![],
    })
    .encode()
    .unwrap();
    stream.write_all(&hello).unwrap();
    match read_frame(&mut stream) {
        Some(Frame::Hello(reply)) => {
            assert_eq!(reply.protocol_version, shelbi_proto::PROTOCOL_VERSION)
        }
        other => panic!("expected a Hello reply, got {other:?}"),
    }
    drop(stream);

    // Kill ends the child; run() returns and writes exit.json + final.txt.
    sess.kill_and_join().unwrap();
    assert!(sess.paths.exit().exists(), "exit.json written on exit");
    assert!(sess.paths.final_txt().exists(), "final.txt written on exit");
    assert!(!sess.paths.sock().exists(), "socket file removed on exit");
    // The lock is released once run() returns.
    assert!(!shelbi_session::lock::is_held(&sess.paths.lock()));
}

#[test]
fn child_gets_scrubbed_login_environment_with_shelbi_term_vars() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("env.txt");
    // Only shell builtins (echo) so this does not depend on the child's PATH.
    let script = format!(
        "echo \"T=$TERM C=$COLORTERM P=$TERM_PROGRAM M=${{TMUX:-none}}\" > {}; exec sleep 10",
        sh_path(&out)
    );
    let mut sess = RunningSession::start(
        "demo/shell/alpha",
        dir.path(),
        80,
        24,
        vec![sh(), "-c".into(), script],
    );

    let body = wait_for(SETTLE, || {
        std::fs::read_to_string(&out).ok().filter(|s| !s.is_empty())
    })
    .expect("child should write its environment");

    assert!(body.contains("T=xterm-256color"), "TERM set: {body}");
    assert!(body.contains("C=truecolor"), "COLORTERM set: {body}");
    assert!(body.contains("P=shelbi"), "TERM_PROGRAM set: {body}");
    assert!(body.contains("M=none"), "TMUX scrubbed: {body}");

    sess.kill_and_join().unwrap();
}

#[test]
fn pane_env_reaches_the_child() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("env.txt");
    let script = format!(
        "echo \"PANE=$SHELBI_PANE PROJECT=$SHELBI_PROJECT T=$TERM_PROGRAM\" > '{}'; exec sleep 10",
        out.display()
    );
    let mut sess = RunningSession::start_pane(
        "demo/pane/k3v7q2xa",
        dir.path(),
        vec![sh(), "-c".into(), script],
        vec![
            ("SHELBI_PANE".into(), "k3v7q2xa".into()),
            ("SHELBI_PROJECT".into(), "demo".into()),
            // A spawner's variable wins over the login environment's.
            ("TERM_PROGRAM".into(), "pane-test".into()),
        ],
        shelbi_session::PaneMeta { kind: "shell".into(), dir: dir.path().to_path_buf() },
    );

    let body = wait_for(SETTLE, || {
        std::fs::read_to_string(&out).ok().filter(|s| !s.is_empty())
    })
    .expect("child should write its environment");
    assert!(body.contains("PANE=k3v7q2xa"), "{body}");
    assert!(body.contains("PROJECT=demo"), "{body}");
    assert!(body.contains("T=pane-test"), "{body}");

    // `meta.json` records what the pane launched.
    let meta = shelbi_session::Meta::from_json(&std::fs::read_to_string(sess.paths.meta()).unwrap()).unwrap();
    assert_eq!(meta.pane.map(|p| p.kind), Some("shell".to_string()));

    sess.kill_and_join().unwrap();
}

/// An OSC interrupted by an ESC used to wedge the splitter and the responder
/// together: the query never reached the responder, which would have ignored it
/// anyway, so a program waiting on its cursor position hung.
// Unix only (with the next test): ConPTY answers DSR/DA queries itself from
// conhost's buffer and never forwards them, so the session's responder isn't
// what replies there.
#[cfg(unix)]
#[test]
fn a_query_after_an_esc_interrupted_osc_is_answered() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("reply.bin");
    let script = format!(
        "stty raw -echo 2>/dev/null; printf '\\033]0;x\\033[31m\\033[6n'; /usr/bin/head -c 6 > {}; sleep 10",
        sh_path(&out)
    );
    let mut sess = RunningSession::start(
        "demo/ws/wedge",
        dir.path(),
        80,
        24,
        vec![sh(), "-c".into(), script],
    );

    let reply = wait_for(SETTLE, || std::fs::read(&out).ok().filter(|b| b.len() >= 6));
    sess.kill_and_join().unwrap();

    assert_eq!(
        reply.expect("the query after the interrupted OSC must be answered"),
        b"\x1b[1;1R"
    );
}

#[cfg(unix)]
#[test]
fn responder_answers_queries_with_no_client_attached() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("reply.bin");
    // Emit a DSR cursor-position query and a primary-DA query, then read exactly
    // the 15 reply bytes the session writes back onto our stdin. No client is
    // ever attached — the session answers from its own emulator.
    //   DSR-6 reply for cursor 1;1 => ESC [ 1 ; 1 R           (6 bytes)
    //   DA1 reply                  => ESC [ ? 6 2 ; 2 2 c     (9 bytes)
    // Put the tty in raw mode first: in the default canonical mode the line
    // discipline withholds the reply (it has no newline) and `head` would block
    // forever. A real agent raw-modes the tty before querying for the same reason.
    let script = format!(
        "stty raw -echo 2>/dev/null; printf '\\033[6n\\033[c'; /usr/bin/head -c 15 > {}; sleep 10",
        sh_path(&out)
    );
    let mut sess = RunningSession::start(
        "demo/ws/query",
        dir.path(),
        80,
        24,
        vec![sh(), "-c".into(), script],
    );

    let reply = wait_for(SETTLE, || {
        std::fs::read(&out).ok().filter(|b| b.len() >= 15)
    });
    sess.kill_and_join().unwrap();

    let reply = reply.expect("session must answer the queries with no client attached");
    assert!(
        reply.windows(6).any(|w| w == b"\x1b[1;1R"),
        "expected a DSR cursor-position reply in {reply:?}"
    );
    assert!(
        reply.windows(9).any(|w| w == b"\x1b[?62;22c"),
        "expected a primary-DA reply in {reply:?}"
    );
}

#[test]
fn kill_reaches_the_whole_process_group() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("gc.txt");
    // The child starts a grandchild in the same group and records its pid. MSYS
    // `$!` is an MSYS pid; `/proc/<pid>/winpid` maps it to the Windows one.
    let pid_of_bg = if cfg!(windows) { "cat /proc/$!/winpid" } else { "echo $!" };
    let script = format!(
        "sleep 300 & {pid_of_bg} > {}; exec sleep 300",
        sh_path(&out)
    );
    let mut sess = RunningSession::start(
        "demo/ws/group",
        dir.path(),
        80,
        24,
        vec![sh(), "-c".into(), script],
    );

    let gc: i32 = wait_for(SETTLE, || {
        std::fs::read_to_string(&out)
            .ok()
            .and_then(|s| s.trim().parse().ok())
    })
    .expect("grandchild pid recorded");
    assert!(alive(gc), "grandchild alive before kill");

    sess.kill_and_join().unwrap();

    // After the session reaps the group, the grandchild is gone.
    let reaped = wait_for(SETTLE, || (!alive(gc)).then_some(()));
    assert!(reaped.is_some(), "grandchild survived the group kill");
}

// Unix only: it counts the child's char-device fds via `/dev/fd`. A ConPTY child
// holds console handles, not the master's descriptors, so there is no
// equivalent leak to look for.
#[cfg(unix)]
#[test]
fn no_descriptor_leaks_into_the_child() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("fds.txt");
    // Count char-device fds the child holds. The three pty fds (0/1/2) are char
    // devices; a leaked master would show as a fourth.
    // Write the fd list via a dedicated fd (3 → the file) so stdout (fd 1) stays
    // the pty during enumeration; otherwise redirecting the whole loop to a file
    // moves fd 1 and the shell saves the tty onto a high fd, skewing the count.
    let script = format!(
        "exec 3> {}; for f in /dev/fd/*; do n=${{f##*/}}; [ -c \"$f\" ] && echo $n >&3; done; exec 3>&-; exec sleep 10",
        sh_path(&out)
    );
    let mut sess = RunningSession::start(
        "demo/ws/fds",
        dir.path(),
        80,
        24,
        vec![sh(), "-c".into(), script],
    );

    let body = wait_for(SETTLE, || {
        std::fs::read_to_string(&out).ok().filter(|s| !s.is_empty())
    })
    .expect("child should list its fds");
    sess.kill_and_join().unwrap();

    let mut fds: Vec<i32> = body.lines().filter_map(|l| l.trim().parse().ok()).collect();
    fds.sort_unstable();
    fds.dedup();
    assert_eq!(
        fds,
        vec![0, 1, 2],
        "child should hold exactly the three pty fds as char devices; a fourth is a leaked master:\n{body}"
    );
}

#[test]
fn raw_output_log_is_written_only_when_enabled() {
    let _g = serial();

    // Enabled: the raw log captures the child's output.
    {
        let dir = tempfile::tempdir().unwrap();
        let mut sess = RunningSession::start_with_raw_log(
            "demo/ws/rawon",
            dir.path(),
            vec![sh(), "-c".into(), "printf RAWMARKER; exec sleep 10".into()],
        );
        let has_marker = wait_for(SETTLE, || {
            std::fs::read(sess.paths.raw_log())
                .ok()
                .filter(|b| b.windows(9).any(|w| w == b"RAWMARKER"))
                .map(|_| ())
        });
        sess.kill_and_join().unwrap();
        assert!(has_marker.is_some(), "raw log should capture child output when enabled");
    }

    // Disabled (default): no raw log file is created.
    {
        let dir = tempfile::tempdir().unwrap();
        let mut sess = RunningSession::start(
            "demo/ws/rawoff",
            dir.path(),
            80,
            24,
            vec![sh(), "-c".into(), "printf RAWMARKER; exec sleep 10".into()],
        );
        // Give the child a moment to produce output.
        std::thread::sleep(Duration::from_millis(300));
        let raw_exists = sess.paths.raw_log().exists();
        sess.kill_and_join().unwrap();
        assert!(!raw_exists, "raw log must not exist when the project did not enable it");
    }
}

/// A capture switched on in a running session (its marker file) records the
/// screen it began on and the output after, and replaying the file rebuilds
/// the session's screen. Without the marker nothing is written.
#[test]
fn capture_switched_on_mid_session_replays_to_the_screen() {
    use shelbi_session::{capture, capture_show};
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let mut sess = RunningSession::start_with_raw_log(
        "demo/ws/capture",
        dir.path(),
        vec![
            sh(),
            "-c".into(),
            "printf BEFORE; sleep 3; printf AFTER; exec sleep 10".into(),
        ],
    );
    let saw = |marker: &'static [u8]| {
        let raw = sess.paths.raw_log();
        move || {
            std::fs::read(&raw)
                .ok()
                .filter(|b| b.windows(marker.len()).any(|w| w == marker))
                .map(|_| ())
        }
    };
    assert!(
        wait_for(SETTLE, saw(b"BEFORE")).is_some(),
        "the child never printed"
    );
    let captures = capture::captures_dir().unwrap();
    let (file, _) = capture::capture_files(&captures, &sess.paths.id);
    assert!(!file.exists(), "a capture must be off until asked for");

    std::fs::write(capture::session_marker(&sess.paths.dir), b"").unwrap();
    assert!(
        wait_for(SETTLE, || file.exists().then_some(())).is_some(),
        "the capture never began"
    );
    assert!(
        wait_for(SETTLE, saw(b"AFTER")).is_some(),
        "the child never printed AFTER"
    );
    let records = wait_for(SETTLE, || {
        let recs = capture::read_file(&file).ok()?;
        let after = recs.iter().any(|r| {
            r.kind == capture::kind::OUTPUT && r.payload.windows(5).any(|w| w == b"AFTER")
        });
        after.then_some(recs)
    })
    .expect("the capture never recorded AFTER");
    sess.kill_and_join().unwrap();

    assert_eq!(records[0].kind, capture::kind::HEADER);
    let header: serde_json::Value = serde_json::from_slice(&records[0].payload).unwrap();
    assert_eq!(header["session"], "demo/ws/capture");
    assert!(header["conpty"].is_string());
    let state = records.iter().position(|r| r.kind == capture::kind::STATE);
    let first_output = records.iter().position(|r| r.kind == capture::kind::OUTPUT);
    assert!(
        state.is_some() && state < first_output,
        "the state must come before any output"
    );

    let shown = capture_show::replay(&records, &capture_show::ShowOptions::default());
    let screen = shown.screen.expect("the replay reaches the end");
    assert!(
        screen.rows.iter().any(|r| r.contains("BEFOREAFTER")),
        "replayed screen: {screen}"
    );
    assert!(
        !shown
            .findings
            .iter()
            .any(|f| matches!(f, capture_show::Finding::AttachDiffers { .. })),
        "{:?}",
        shown.findings
    );
}

// --- connection lifecycle: no thread/fd leak on repeated attach, and a slow or
// dead client never wedges its handler or blocks others
// (`rt-review-session-wedges-after-repeated-attaches`). ---

/// Count the file descriptors this process currently has open. The session runs
/// in-process (on a `run()` thread), so a leaked per-connection handler shows up
/// here as held descriptors. Portable across the session's platforms: Linux
/// exposes `/proc/self/fd`, macOS `/dev/fd`. Reading the directory opens one
/// transient fd, but it is counted identically on every call so deltas cancel.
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

/// Send the client hello (negotiating every capability, so the session treats
/// this as a full client — resync backpressure included) and read the session's
/// hello reply.
fn client_hello(stream: &mut UnixStream) {
    let hello = Frame::Hello(Hello {
        protocol_version: shelbi_proto::PROTOCOL_VERSION,
        colors: None,
        capabilities: shelbi_proto::capability::ALL
            .iter()
            .map(|s| s.to_string())
            .collect(),
    })
    .encode()
    .unwrap();
    stream.write_all(&hello).unwrap();
    stream.flush().unwrap();
    read_frame(stream).expect("session answers the hello");
}

/// Subscribe this client to the output stream.
fn client_attach(stream: &mut UnixStream) {
    let frame = Frame::Attach(Attach { since_seq: None }).encode().unwrap();
    stream.write_all(&frame).unwrap();
    stream.flush().unwrap();
}

#[test]
fn repeated_attach_detach_does_not_leak_descriptors() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let mut sess = RunningSession::start(
        "demo/ws/cycle",
        dir.path(),
        80,
        24,
        vec![sh(), "-c".into(), "exec sleep 60".into()],
    );

    // One full attach/detach: connect, handshake, subscribe, read the attach
    // replay, then drop the connection (a clean close).
    let cycle = |sess: &RunningSession| {
        let mut s = sess.connect();
        client_hello(&mut s);
        client_attach(&mut s);
        let _ = read_frame(&mut s); // the attach Resync replay
        drop(s);
    };

    // Warm up so first-connection lazy allocations settle, then take a baseline
    // once the fd count stops moving.
    for _ in 0..5 {
        cycle(&sess);
    }
    let base = wait_for(SETTLE, {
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

    // After 200 clean cycles the session must have wound every handler down, so
    // the fd count returns to the baseline (a per-connection leak would grow it
    // by a few descriptors each cycle — hundreds total).
    let after = wait_for(SETTLE, || {
        let now = open_fd_count();
        (now <= base + 8).then_some(now)
    });
    let after = after.unwrap_or_else(open_fd_count);
    assert!(
        after <= base + 8,
        "descriptors leaked across 200 attach/detach cycles: base={base}, after={after}",
    );

    sess.kill_and_join().unwrap();
}

#[test]
fn a_silent_client_does_not_block_another_clients_hello() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let mut sess = RunningSession::start(
        "demo/ws/indep",
        dir.path(),
        80,
        24,
        vec![sh(), "-c".into(), "exec yes".into()],
    );

    // One client attaches and then stops reading, wedging its own writer on the
    // flood of output.
    let mut stuck = sess.connect();
    client_hello(&mut stuck);
    client_attach(&mut stuck);
    // Let output pile up against the silent client so its writer is parked on a
    // full socket buffer before the second client arrives. `yes` fills the kernel
    // buffer near-instantly, so this only ever under-wedges on a pathologically
    // slow host — which would make the test trivially pass, never falsely fail.
    std::thread::sleep(Duration::from_millis(300));

    // A second client's hello must still complete promptly — each connection has
    // its own handler threads and the broadcast holds no lock across a blocking
    // write, so the stuck client cannot stall it.
    let mut fresh = sess.connect();
    let hello = Frame::Hello(Hello {
        protocol_version: shelbi_proto::PROTOCOL_VERSION,
        colors: None,
        capabilities: shelbi_proto::capability::ALL
            .iter()
            .map(|s| s.to_string())
            .collect(),
    })
    .encode()
    .unwrap();
    let start = Instant::now();
    fresh.write_all(&hello).unwrap();
    fresh.flush().unwrap();
    // `read_frame` waits up to the generous `FRAME_READ` window, so a reply that
    // is merely slow under load is still read rather than lost to a tight read
    // timeout — we rely on the measured `elapsed`, not the read bound, to catch a
    // regression.
    let reply = read_frame(&mut fresh);
    let elapsed = start.elapsed();
    assert!(
        matches!(reply, Some(Frame::Hello(_))),
        "the second client must get its hello reply (got {reply:?} after {elapsed:?})",
    );
    // The discriminator. A correct session answers the fresh hello on that
    // connection's own handler/writer threads in milliseconds. The only
    // regression this guards — serializing the broadcast's socket writes behind a
    // held registry lock — would stall the fresh client's registration behind the
    // stuck client's blocked write for at least the 2 s client write timeout (and,
    // under the continuous `yes` flood, on every broadcast cycle after). The 1.5 s
    // bound sits with clear margin on both sides: far above the millisecond-scale
    // healthy path even on a loaded host (two thread wake-ups), and below the 2 s
    // regression floor.
    assert!(
        elapsed < Duration::from_millis(1500),
        "a silent client blocked a second client's hello ({elapsed:?})",
    );

    drop(stuck);
    drop(fresh);
    sess.kill_and_join().unwrap();
}

/// Count this process's live threads. Linux exposes them under
/// `/proc/self/task`; macOS has no equally portable equivalent here, so on macOS
/// the leak signal is the fd count alone (a leaked per-connection handler holds
/// three descriptors as well as its two threads). Returns `None` when the count
/// can't be read, so the caller skips the thread assertion on an unsupported
/// platform rather than failing — the fd assertion still carries the leak check,
/// and CI (Linux) exercises the thread count.
fn thread_count() -> Option<usize> {
    std::fs::read_dir("/proc/self/task").ok().map(|rd| rd.count())
}

/// Wait for the live thread count to fall back to within `slack` of `base`, then
/// return the settled count. Returns `None` only where `thread_count()` itself is
/// unavailable (non-Linux), so callers skip the thread assertion exactly as they
/// would with a bare `thread_count()`.
///
/// Why this isn't a bare sample: a handler winds down by *returning* from
/// `serve_client` / `client_writer`, which drops its sockets — so the fd count
/// falls back the instant the threads finish. But Linux reclaims a returned
/// thread's `/proc/self/task` entry asynchronously, a little after the function
/// returns and the client has already seen EOF. A sample taken the moment the
/// last probe's fds settle can still count handler threads that have returned but
/// whose task entries the kernel hasn't reaped yet, so the thread count lags the
/// (already-flat) fd count on Linux. Polling it the same way the fd check does
/// lets that lag drain without loosening the bound: a genuine thread leak never
/// settles and still trips the assertion after `timeout`.
fn settled_thread_count(base: usize, slack: usize, timeout: Duration) -> Option<usize> {
    thread_count()?; // availability gate: None on platforms without /proc/self/task
    Some(
        wait_for(timeout, || thread_count().filter(|&n| n <= base + slack))
            .or_else(thread_count)
            .unwrap_or(0),
    )
}

/// Wait for the open-fd count to stop moving, then return it — the baseline a
/// leak check measures deltas against (lazy first-connection allocations settle
/// first). Falls back to a bare sample if it never fully settles.
fn settled_fd_count() -> usize {
    wait_for(SETTLE, {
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
    .unwrap_or_else(open_fd_count)
}

#[test]
fn bare_connect_and_drop_probes_do_not_leak() {
    // A peer that connects and drops at once without ever sending a hello (an
    // aborted probe). The session sees the EOF and must wind its handler down
    // immediately; 200 of them leave the thread and fd counts flat
    // (`rt-find-the-5s-connection-to-the-review-session`).
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let mut sess = RunningSession::start(
        "demo/ws/dropprobe",
        dir.path(),
        80,
        24,
        vec![sh(), "-c".into(), "exec sleep 60".into()],
    );

    // Run the probes in bounded batches, draining each batch's handlers back to
    // the baseline before the next. This caps how many connections are in flight
    // at once (a tight unpaced `connect(); drop();` loop can outrun the session's
    // accept-and-reap and pile up handlers past the process's own fd limit — a
    // test artifact, not the behavior under test), while still exercising 200
    // connect-and-drops and proving none of them leaves a handler behind.
    let drop_batch = |sess: &RunningSession, n: usize| {
        let probes: Vec<UnixStream> = (0..n).map(|_| sess.connect()).collect();
        drop(probes);
    };

    // Warm up so first-connection lazy allocations settle, then baseline.
    drop_batch(&sess, 5);
    let base_fds = settled_fd_count();
    let base_threads = thread_count();

    let (total, batch) = (200usize, 20usize);
    let mut done = 0;
    while done < total {
        let n = batch.min(total - done);
        drop_batch(&sess, n);
        // The session must reap this batch (EOF on each dropped probe) back to the
        // baseline before we add more, or a real leak would be masked by the cap.
        let settled = wait_for(SETTLE, || {
            let now = open_fd_count();
            (now <= base_fds + 8).then_some(now)
        });
        assert!(
            settled.is_some(),
            "a connect-and-drop batch did not wind its handlers down (base={base_fds}, now={})",
            open_fd_count(),
        );
        done += n;
    }

    let after_fds = wait_for(SETTLE, || {
        let now = open_fd_count();
        (now <= base_fds + 8).then_some(now)
    })
    .unwrap_or_else(open_fd_count);
    assert!(
        after_fds <= base_fds + 8,
        "descriptors leaked across 200 connect-and-drop probes: base={base_fds}, after={after_fds}",
    );
    if let Some(base) = base_threads {
        // Poll the thread count down, same as the fd check above: on Linux the
        // reaped handler threads' task entries drain a beat after their fds do.
        let after = settled_thread_count(base, 4, SETTLE)
            .expect("thread_count is available since base was Some");
        assert!(
            after <= base + 4,
            "threads leaked across 200 connect-and-drop probes: base={base}, after={after}",
        );
    }

    sess.kill_and_join().unwrap();
}

/// The handshake window [`connect_and_hang_probes_do_not_leak`] gives the
/// session (`SHELBI_HELLO_TIMEOUT_MS`), short so the test doesn't wait out the
/// 5 s default.
const HANG_WINDOW: Duration = Duration::from_millis(300);

/// How long a hang probe waits for the session to close it before the test
/// calls it a leak: [`SETTLE`], 100 times [`HANG_WINDOW`]. The bound only
/// matters when the session never closes the probe, so it can be generous; a
/// tight one fails when a loaded runner merely delays the close.
const HANG_BACKSTOP: Duration = SETTLE;

/// Sets `SHELBI_HELLO_TIMEOUT_MS` for one test and clears it on drop, so a
/// failing test can't leave the short window on for the tests after it.
struct HelloWindow;

impl HelloWindow {
    fn set(window: Duration) -> Self {
        std::env::set_var("SHELBI_HELLO_TIMEOUT_MS", window.as_millis().to_string());
        HelloWindow
    }
}

impl Drop for HelloWindow {
    fn drop(&mut self) {
        std::env::remove_var("SHELBI_HELLO_TIMEOUT_MS");
    }
}

/// Connect a probe that will never send a byte. Returns when it connected and
/// the stream, set non-blocking for [`wait_for_close`]. The mode is set at once,
/// long before the session's deadline can close the connection.
fn connect_probe(sess: &RunningSession) -> (Instant, UnixStream) {
    let connected = Instant::now();
    let stream = sess.connect_raw();
    stream
        .set_nonblocking(true)
        .expect("a just-connected probe goes non-blocking");
    (connected, stream)
}

/// Wait until the session closes `stream` (non-blocking), up to
/// [`HANG_BACKSTOP`]. `Err` says what the probe saw instead.
///
/// It polls rather than blocking in `read`: on Windows, a blocking `recv` on an
/// AF_UNIX socket occasionally never returns after the peer has closed. On the
/// runner about one probe in a thousand sat in `recv` for the whole bound (90 s
/// in one run) while the session had accepted, timed out, closed and released
/// every connection on time, and the same socket polled non-blocking reported
/// the close every time. That lost wakeup was the `WSAETIMEDOUT` (10060) this
/// test used to fail with: its own read timeout, not the session's.
///
/// A close reads as EOF. On Windows, AF_UNIX can also report it as a reset or
/// abort (`WSAECONNRESET` 10054, `WSAECONNABORTED` 10053), and so can Unix
/// when a close races unread data, so those count too.
fn wait_for_close(stream: &mut UnixStream) -> Result<(), String> {
    let deadline = Instant::now() + HANG_BACKSTOP;
    let mut b = [0u8; 1];
    loop {
        match stream.read(&mut b) {
            Ok(0) => return Ok(()),
            Ok(n) => return Err(format!("the session sent {n} byte(s) to a silent probe")),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                ) =>
            {
                return Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(format!("still open after {HANG_BACKSTOP:?}"));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(format!("read failed: {e:?}")),
        }
    }
}

#[test]
fn connect_and_hang_probes_do_not_leak() {
    // A peer that connects, sends no hello, and holds its socket open past the
    // handshake window (it wedged mid-handshake, or opened the socket and walked
    // away). Without a server-side bound each one parks a reader thread and holds
    // the handler and its three fds forever, until the session hits EMFILE. The
    // session must close such a connection on its own clock. We drive that clock
    // short (`SHELBI_HELLO_TIMEOUT_MS`) so the test doesn't wait out the 5 s
    // default, and confirm the SESSION closes each probe while the client still
    // holds its end open, leaving the thread and fd counts flat across 200
    // (`rt-find-the-5s-connection-to-the-review-session`).
    //
    // The evidence is the close itself, not a wall-clock window: each probe
    // waits for the close up to a generous backstop, and the close must come no
    // sooner than the handshake window after the probe connected, which only the
    // session's own deadline explains (the probe never sends a byte, and the
    // session holds a silent connection open until that deadline passes).
    let _g = serial();
    let _window = HelloWindow::set(HANG_WINDOW);
    let dir = tempfile::tempdir().unwrap();
    let mut sess = RunningSession::start(
        "demo/ws/hangprobe",
        dir.path(),
        80,
        24,
        vec![sh(), "-c".into(), "exec sleep 60".into()],
    );

    // Warm up (each probe held until the session reaps it), then baseline with no
    // probe outstanding.
    let one_batch = |sess: &RunningSession, n: usize| {
        let mut probes: Vec<_> = (0..n).map(|_| connect_probe(sess)).collect();
        for (connected, probe) in &mut probes {
            if let Err(why) = wait_for_close(probe) {
                panic!(
                    "the session must close an un-handshaken probe on its own clock; \
                     {:?} after connecting it had not: {why}",
                    connected.elapsed(),
                );
            }
            // The close happened no later than now, and the session's deadline
            // can't close a probe sooner than the window after it connected.
            let after = connected.elapsed();
            assert!(
                after >= HANG_WINDOW,
                "a silent probe was closed {after:?} after connecting, inside the \
                 {HANG_WINDOW:?} handshake window: something other than the \
                 session's deadline closed it",
            );
        }
        drop(probes);
    };

    one_batch(&sess, 10);
    let base_fds = settled_fd_count();
    let base_threads = thread_count();

    // 200 probes, batched so at most ~20 handlers are alive at once (the test
    // process stays well under its own descriptor limit).
    let (total, batch) = (200usize, 20usize);
    let mut done = 0;
    while done < total {
        let n = batch.min(total - done);
        one_batch(&sess, n);
        done += n;
    }

    let after_fds = wait_for(SETTLE, || {
        let now = open_fd_count();
        (now <= base_fds + 8).then_some(now)
    })
    .unwrap_or_else(open_fd_count);
    assert!(
        after_fds <= base_fds + 8,
        "descriptors leaked across 200 connect-and-hang probes: base={base_fds}, after={after_fds}",
    );
    if let Some(base) = base_threads {
        // Poll the thread count down, same as the fd check above: on Linux the
        // reaped handler threads' task entries drain a beat after their fds do.
        let after = settled_thread_count(base, 4, SETTLE)
            .expect("thread_count is available since base was Some");
        assert!(
            after <= base + 4,
            "threads leaked across 200 connect-and-hang probes: base={base}, after={after}",
        );
    }

    sess.kill_and_join().unwrap();
}

/// An empty `input` frame claims the PTY size: it makes its sender the active
/// (sizing) client without writing anything to the child. Clients send one
/// when they take focus, so the PTY follows the viewer the user is looking at
/// even before they type (`dt-terminal-bottom-clipped`); every session binary
/// already behaves this way, which is what lets a new client rely on it.
/// Send one encoded frame.
#[cfg(unix)]
fn send(stream: &mut UnixStream, frame: Vec<u8>) {
    stream.write_all(&frame).unwrap();
}

/// Read frames until one matches, or `timeout` passes with none.
#[cfg(unix)]
fn read_until<T>(
    stream: &mut UnixStream,
    timeout: Duration,
    mut pick: impl FnMut(AnyFrame) -> Option<T>,
) -> Option<T> {
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        while let Ok((frame, used)) = decode_any(&buf) {
            buf.drain(..used);
            if let Some(found) = pick(frame) {
                return Some(found);
            }
        }
        let left = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
        stream.set_read_timeout(Some(left)).unwrap();
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

/// A child that prints `mode` and a line, then reads nothing until `go`
/// exists; from then on its input lands in `got`.
#[cfg(unix)]
fn deaf_child(dir: &Path, mode: &str) -> Vec<String> {
    let script = format!(
        "stty raw -echo; printf '{mode}still here'; : > {d}/ready; \
         while [ ! -e {d}/go ]; do sleep 0.05; done; exec cat > {d}/got",
        d = sh_path(dir),
    );
    vec![sh(), "-c".into(), script]
}

/// Type at a child that isn't reading until a write to it blocks. Returns the
/// client whose write that is, and how many bytes it typed.
#[cfg(unix)]
fn fill_input(sess: &RunningSession) -> (UnixStream, usize) {
    let mut client = sess.connect();
    client_hello(&mut client);
    let mut typed = 0;
    // The session handles a client's frames in order, so an input that blocks
    // is one whose `ping` goes unanswered.
    while typed < 4 << 20 {
        let data = vec![b'x'; 32 * 1024];
        typed += data.len();
        send(&mut client, Frame::Input(shelbi_proto::Input { data }).encode().unwrap());
        send(&mut client, ExtFrame::Ping.encode().unwrap());
        let pong = read_until(&mut client, Duration::from_secs(2), |f| {
            matches!(f, AnyFrame::Ext(ExtFrame::Pong)).then_some(())
        });
        if pong.is_none() {
            return (client, typed);
        }
    }
    panic!("the child's input took {typed} bytes without blocking");
}

/// What a session launched with no colors has.
#[cfg(unix)]
const DARK: ClientColors = shelbi_session::responder::DARK;

#[cfg(unix)]
const LIGHT: ClientColors =
    ClientColors { foreground: DARK.background, background: DARK.foreground };

/// Attach as a pane does (its colors, then `attach`) and read the replay.
#[cfg(unix)]
fn attach_with_colors(sess: &RunningSession, colors: ClientColors) -> (UnixStream, String) {
    let mut client = sess.connect();
    client_hello(&mut client);
    send(&mut client, ExtFrame::Colors(colors).encode().unwrap());
    client_attach(&mut client);
    let replay = read_until(&mut client, FRAME_READ, |f| match f {
        AnyFrame::Ext(ExtFrame::Resync(r)) => Some(r.replay),
        _ => None,
    })
    .expect("a client attaching to a stuck child gets its replay");
    (client, String::from_utf8_lossy(&replay).into_owned())
}

/// A program that stopped reading must not lock its viewers out: a client that
/// reports new colors and attaches still sees the screen and can end it.
#[cfg(unix)]
#[test]
fn a_child_that_stops_reading_can_still_be_viewed_and_killed() {
    let _g = serial();
    for (name, mode) in [("off", ""), ("on", "\\033[?2031h")] {
        let dir = tempfile::tempdir().unwrap();
        let mut sess = RunningSession::start(
            &format!("demo/ws/deaf-{name}"),
            dir.path(),
            80,
            24,
            deaf_child(dir.path(), mode),
        );
        wait_for(SETTLE, || dir.path().join("ready").exists().then_some(()))
            .expect("the child is up");
        let (_typist, _) = fill_input(&sess);

        let (mut viewer, replay) = attach_with_colors(&sess, LIGHT);
        assert!(replay.contains("still here"), "2031 {name}: {replay:?}");

        send(&mut viewer, Frame::Snapshot(shelbi_proto::Snapshot { history_lines: None }).encode().unwrap());
        let text = read_until(&mut viewer, FRAME_READ, |f| match f {
            AnyFrame::Core(Frame::SnapshotData(s)) => Some(s.text),
            _ => None,
        })
        .expect("a snapshot is answered");
        assert!(text.contains("still here"), "2031 {name}: {text:?}");

        let kill = Kill { signal: Some(platform::signal::SIGKILL) };
        send(&mut viewer, Frame::Kill(kill).encode().unwrap());
        join_run(sess.handle.take().expect("joined once"), SETTLE).unwrap();
    }
}

/// Colors that changed while the child wasn't reading reach it when it reads
/// again: once, as they are then, after the input that was already going in.
#[cfg(unix)]
#[test]
fn a_child_that_reads_again_is_told_the_latest_colors_once() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let mut sess = RunningSession::start(
        "demo/ws/deaf-then-reads",
        dir.path(),
        80,
        24,
        deaf_child(dir.path(), "\\033[?2031h"),
    );
    wait_for(SETTLE, || dir.path().join("ready").exists().then_some(())).expect("the child is up");
    let (_typist, typed) = fill_input(&sess);

    // The first keeps the session dark until it disconnects; then the second's
    // light colors take over.
    let (first, _) = attach_with_colors(&sess, DARK);
    let (mut second, _) = attach_with_colors(&sess, LIGHT);
    drop(first);
    let got = dir.path().join("got");
    std::fs::write(dir.path().join("go"), "").unwrap();

    let read = || std::fs::read(&got).unwrap_or_default();
    wait_for(SETTLE, || read().ends_with(b"n").then_some(())).expect("the child is told");
    // A change after it, so a repeat of the first would show in between.
    send(&mut second, ExtFrame::Colors(DARK).encode().unwrap());
    wait_for(SETTLE, || read().ends_with(b"\x1b[?997;1n").then_some(()))
        .expect("the child is told again");
    let input = read();
    let (xs, told) = input.split_at(typed.min(input.len()));
    assert!(xs.iter().all(|&b| b == b'x'), "the input arrived whole");
    assert_eq!(String::from_utf8_lossy(told), "\x1b[?997;2n\x1b[?997;1n");

    sess.kill_and_join().unwrap();
}

#[test]
fn an_empty_input_claims_the_pty_size() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let size_file = dir.path().join("size");
    let script = format!(
        "while :; do stty size > {f}.tmp 2>/dev/null && mv {f}.tmp {f}; sleep 0.05; done",
        f = sh_path(&size_file)
    );
    let mut sess = RunningSession::start(
        "demo/ws/claim",
        dir.path(),
        80,
        24,
        vec![sh(), "-c".into(), script],
    );
    let pty_size = || std::fs::read_to_string(&size_file).ok().map(|s| s.trim().to_string());
    let send = |stream: &mut UnixStream, frame: Frame| {
        stream.write_all(&frame.encode().unwrap()).unwrap();
        stream.flush().unwrap();
    };
    let resize = |cols, rows| Frame::Resize(shelbi_proto::Resize { cols, rows });
    let claim = || Frame::Input(shelbi_proto::Input { data: Vec::new() });

    // Client A: a tall viewer that types, so the PTY takes its size.
    let mut a = sess.connect();
    client_hello(&mut a);
    send(&mut a, resize(100, 50));
    send(&mut a, claim());
    wait_for(SETTLE, || (pty_size()? == "50 100").then_some(()))
        .expect("the active client's size reaches the PTY");

    // Client B reports a shorter viewport: A is still active, so nothing moves.
    let mut b = sess.connect();
    client_hello(&mut b);
    send(&mut b, resize(90, 30));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(pty_size().as_deref(), Some("50 100"), "a resize alone doesn't take the size");

    // B claims with an empty input: the PTY follows B.
    send(&mut b, claim());
    wait_for(SETTLE, || (pty_size()? == "30 90").then_some(()))
        .expect("an empty input makes its sender the sizing client");

    sess.kill_and_join().expect("session exits on kill");
}

/// Where [`drops_the_record_after_each_resize`] writes what it read. Unset in a
/// normal test run, where that test does nothing.
#[cfg(windows)]
const RESIZE_CHILD_LOG: &str = "SHELBI_TEST_RESIZE_CHILD_LOG";

/// The child of [`a_key_typed_after_a_resize_reaches_its_program`]: logs the
/// characters it reads and a `#` per resize, and throws away the record after
/// each resize. The MSYS2 runtime does that to `sh`, `vim` and the rest of Git
/// for Windows, but only when its two input threads race (see
/// `shelbi_session::resize_spacer`); this does it every time.
#[cfg(windows)]
#[test]
fn drops_the_record_after_each_resize() {
    use windows_sys::Win32::System::Console::*;
    let Some(log) = std::env::var_os(RESIZE_CHILD_LOG) else { return };
    unsafe {
        let input = GetStdHandle(STD_INPUT_HANDLE);
        assert_ne!(SetConsoleMode(input, ENABLE_WINDOW_INPUT | ENABLE_VIRTUAL_TERMINAL_INPUT), 0);
        let mut log = std::fs::File::create(log).unwrap();
        let next = || {
            let mut record: INPUT_RECORD = std::mem::zeroed();
            let mut n = 0;
            assert_ne!(ReadConsoleInputW(input, &mut record, 1, &mut n), 0);
            record
        };
        loop {
            let record = next();
            if record.EventType as u32 == WINDOW_BUFFER_SIZE_EVENT {
                log.write_all(b"#").unwrap();
                next();
            } else if record.EventType as u32 == KEY_EVENT {
                let key = record.Event.KeyEvent;
                if key.bKeyDown != 0 && key.uChar.UnicodeChar != 0 {
                    log.write_all(&[key.uChar.UnicodeChar as u8]).unwrap();
                }
            }
        }
    }
}

/// A resize costs the program no key, typed at once or well after: reopening
/// the TUI resizes each pane, and the first letter typed into one went missing.
#[cfg(windows)]
#[test]
fn a_key_typed_after_a_resize_reaches_its_program() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("read");
    let exe = std::env::current_exe().unwrap().to_string_lossy().into_owned();
    let mut sess = RunningSession::start_inner(
        "demo/resize-key",
        dir.path(),
        80,
        24,
        vec![exe, "--exact".into(), "drops_the_record_after_each_resize".into()],
        false,
        vec![(RESIZE_CHILD_LOG.into(), log.to_string_lossy().into_owned())],
        None,
    );
    let read = || std::fs::read_to_string(&log).unwrap_or_default();
    wait_for(SETTLE, || log.exists().then_some(())).expect("the child reads its console");

    let mut client = sess.connect();
    client_hello(&mut client);
    let mut send = |frame: Frame| client.write_all(&frame.encode().unwrap()).unwrap();
    let mut want = String::new();
    for (cols, pause) in [(100, 0), (60, 0), (90, 1500), (70, 3000)] {
        send(Frame::Resize(shelbi_proto::Resize { cols, rows: 30 }));
        want.push('#');
        wait_for(SETTLE, || (read() == want).then_some(()))
            .unwrap_or_else(|| panic!("the resize reaches the child: {:?}, not {want:?}", read()));
        std::thread::sleep(Duration::from_millis(pause));
        for key in ["a", "b", "c"] {
            send(Frame::Input(shelbi_proto::Input { data: key.into() }));
            want.push_str(key);
        }
        wait_for(Duration::from_secs(10), || (read() == want).then_some(()))
            .unwrap_or_else(|| panic!("typed {want:?}, the program read {:?}", read()));
    }
    sess.kill_and_join().unwrap();
}
