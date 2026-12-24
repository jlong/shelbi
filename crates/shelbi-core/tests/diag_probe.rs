//! Throwaway: which step of the version probe gets stuck on Windows?
use shelbi_core::platform::ipc::{PeerReader, UnixListener, UnixStream};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::sync::atomic::{AtomicU8, Ordering::SeqCst};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const HELLO: &[u8] = b"{\"hello\":\"shelbi-daemon\",\"version\":\"0.1.0\",\"protocol\":1}\n";

#[derive(Default, Debug)]
struct Tally {
    runs: u32,
    /// The stand-in was still waiting 3 s after the client was done, by step
    /// (0 accept, 1 reading to the end).
    stuck_accept: u32,
    stuck_read: u32,
    /// Of those stuck reading, a second read on the same socket said EOF.
    eof_was_there: u32,
    /// The client gave up with no hello; and the hello was there all along.
    no_hello: u32,
    hello_was_there: u32,
    /// No hello though the stand-in had answered before the client gave up.
    slow_client: u32,
}

/// `shelbi_state::probe_daemon_hello`, call for call.
fn client(sock: &std::path::Path) -> (UnixStream, bool, Duration) {
    let t = Instant::now();
    let stream = UnixStream::connect(sock).unwrap();
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = stream.shutdown(Shutdown::Write);
    let mut buf = Vec::new();
    let got = BufReader::new(&stream).take(4096).read_until(b'\n', &mut buf);
    let ok = matches!(got, Ok(n) if n > 0);
    (stream, ok, t.elapsed())
}

fn lane(polled: bool, lane: usize, secs: u64) -> Tally {
    let mut t = Tally::default();
    let end = Instant::now() + Duration::from_secs(secs);
    let dir = std::env::temp_dir();
    while Instant::now() < end {
        let sock = dir.join(format!("d{}-{lane}-{}-{}.sock", polled as u8, std::process::id(), t.runs));
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();
        let step = Arc::new(AtomicU8::new(0));
        let at = step.clone();
        let (clone_tx, clone_rx) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = clone_tx.send(stream.try_clone().unwrap());
            at.store(1, SeqCst);
            let mut request = Vec::new();
            let read = if polled {
                PeerReader(&stream).read_to_end(&mut request)
            } else {
                stream.read_to_end(&mut request)
            };
            at.store(2, SeqCst);
            let _ = read;
            let _ = stream.write_all(HELLO);
            let _ = stream.shutdown(Shutdown::Both);
            let _ = done_tx.send(());
        });
        let (conn, ok, took) = client(&sock);
        t.runs += 1;
        if !ok {
            t.no_hello += 1;
            conn.set_nonblocking(true).unwrap();
            let there = matches!((&conn).read(&mut [0u8; 64]), Ok(n) if n > 0);
            t.hello_was_there += there as u32;
            t.slow_client += (step.load(SeqCst) == 2) as u32;
            println!("lane {lane} polled={polled} run {}: no hello after {took:?}, there={there}, step {}", t.runs, step.load(SeqCst));
        }
        drop(conn);
        if done.recv_timeout(Duration::from_secs(3)).is_err() {
            match step.load(SeqCst) {
                0 => t.stuck_accept += 1,
                _ => {
                    t.stuck_read += 1;
                    let clone = clone_rx.recv().unwrap();
                    clone.set_nonblocking(true).unwrap();
                    let again = (&clone).read(&mut [0u8; 8]);
                    println!("lane {lane} polled={polled} run {}: stuck reading; a second read says {again:?}", t.runs);
                    t.eof_was_there += matches!(again, Ok(0)) as u32;
                }
            }
        }
        let _ = std::fs::remove_file(&sock);
    }
    t
}

#[test]
fn diag() {
    let secs = std::env::var("DIAG_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(3);
    for polled in [false, true] {
        let lanes: Vec<_> = (0..4).map(|n| std::thread::spawn(move || lane(polled, n, secs))).collect();
        for l in lanes {
            println!("TALLY polled={polled} {:?}", l.join().unwrap());
        }
    }
}
