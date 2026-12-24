//! Throwaway: does a hub command lose an answer whose close Windows lost?
use shelbi_core::platform::ipc::{PeerReader, UnixListener, UnixStream};
use shelbi_state::hub_link::HubAddr;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(2);

#[test]
fn diag() {
    let secs = std::env::var("DIAG_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(2);
    let mode = std::env::var("DIAG_MODE").unwrap_or_default();
    for new in [false, true] {
        if mode == if new { "old" } else { "new" } { continue; }
        let lanes: Vec<_> = (0..4).map(|lane| std::thread::spawn(move || {
            let sock = std::env::temp_dir().join(format!("ask{lane}-{}-{}.sock", new as u8, std::process::id()));
            let _ = std::fs::remove_file(&sock);
            let listener = UnixListener::bind(&sock).unwrap();
            std::thread::spawn(move || for s in listener.incoming() {
                let mut s = s.unwrap();
                let _ = PeerReader(&s).read_to_end(&mut Vec::new());
                let _ = s.write_all(b"{\"ok\":true}\n");
            });
            let addr = HubAddr::new(sock.to_str().unwrap());
            let (mut runs, mut failed, mut slow) = (0u32, 0u32, 0u32);
            let end = Instant::now() + Duration::from_secs(secs);
            while Instant::now() < end {
                let t = Instant::now();
                let ok = if new {
                    addr.ask(&serde_json::json!({"verb": "x"}), WAIT).map(drop).map_err(|e| e.to_string())
                } else {
                    let mut s = UnixStream::connect(&sock).unwrap();
                    s.set_read_timeout(Some(WAIT)).unwrap();
                    s.write_all(b"{\"verb\":\"x\"}\n").unwrap();
                    s.shutdown(Shutdown::Write).unwrap();
                    let mut text = String::new();
                    s.read_to_string(&mut text).map(drop).map_err(|e| format!("{e}, holding {text:?}"))
                };
                runs += 1;
                slow += (t.elapsed() >= WAIT) as u32;
                if let Err(e) = ok { failed += 1; if failed < 4 { println!("lane {lane} new={new} run {runs}: {e}"); } }
            }
            println!("TALLY new={new} runs {runs} failed {failed} slow {slow}");
        })).collect();
        for l in lanes { l.join().unwrap(); }
    }
}
