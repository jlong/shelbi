//! TEMPORARY DIAGNOSTICS (never merged): who eats the key after a resize?
#![cfg(windows)]
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Console::*;

#[test]
fn native_child() {
    let Ok(log) = std::env::var("DIAG_NATIVE_LOG") else { return };
    let mut log = std::fs::File::create(log).unwrap();
    unsafe {
        let h = GetStdHandle(STD_INPUT_HANDLE);
        assert!(SetConsoleMode(h, ENABLE_VIRTUAL_TERMINAL_INPUT | ENABLE_WINDOW_INPUT) != 0);
        println!("ready");
        print!("{}", std::env::var("DIAG_GREETING").unwrap_or_default());
        std::io::stdout().flush().unwrap();
        loop {
            let mut recs: [INPUT_RECORD; 16] = std::mem::zeroed();
            let mut n = 0;
            if ReadConsoleInputW(h, recs.as_mut_ptr(), 16, &mut n) == 0 {
                return;
            }
            for r in &recs[..n as usize] {
                if r.EventType as u32 == KEY_EVENT as u32 {
                    let k = r.Event.KeyEvent;
                    if k.bKeyDown != 0 && k.uChar.UnicodeChar != 0 {
                        log.write_all(&[k.uChar.UnicodeChar as u8]).unwrap();
                        print!("{}", k.uChar.UnicodeChar as u8 as char);
                        std::io::stdout().flush().unwrap();
                    }
                }
            }
            log.flush().unwrap();
        }
    }
}

struct Pty {
    master: Box<dyn portable_pty::MasterPty + Send>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    out: Arc<Mutex<Vec<u8>>>,
    log: PathBuf,
}

fn start(native: bool, dir: &Path, id: usize) -> Pty {
    let log = dir.join(format!("{id}.log"));
    let pair = native_pty_system().openpty(PtySize { rows: 24, cols: 100, pixel_width: 0, pixel_height: 0 }).unwrap();
    let cmd = if native {
        let mut c = CommandBuilder::new(std::env::current_exe().unwrap());
        c.args(["--exact", "native_child", "--nocapture"]);
        c.env("DIAG_NATIVE_LOG", &log);
        c
    } else {
        let mut c = CommandBuilder::new(shelbi_core::platform::posix_shell());
        c.args(["-c", &format!("stty raw -echo; printf ready; exec tee '{}'", log.to_string_lossy().replace('\\', "/"))]);
        c
    };
    let child = pair.slave.spawn_command(cmd).unwrap();
    let mut reader = pair.master.try_clone_reader().unwrap();
    let writer = Arc::new(Mutex::new(pair.master.take_writer().unwrap()));
    let out: Arc<Mutex<Vec<u8>>> = Arc::default();
    let (o, w) = (out.clone(), writer.clone());
    std::thread::spawn(move || {
        let mut b = [0u8; 4096];
        while let Ok(n) = reader.read(&mut b) {
            if n == 0 {
                break;
            }
            if b[..n].windows(4).any(|w| w == b"\x1b[6n") {
                w.lock().unwrap().write_all(b"\x1b[1;1R").unwrap();
            }
            o.lock().unwrap().extend_from_slice(&b[..n]);
        }
    });
    Pty { master: pair.master, writer, child, out, log }
}

fn has(p: &Pty, what: &[u8]) -> bool {
    p.out.lock().unwrap().windows(what.len()).any(|w| w == what)
}

#[test]
#[ignore]
fn diag_resize() {
    let shift_up: &[u8] = b"\x1b[16;42;0;0;0;1_";
    let cases: [(&str, bool, &[u8], u64); 5] = [
        ("msys, bare key, 10ms after", false, b"", 10),
        ("msys, shift-up before the key, 10ms after", false, shift_up, 10),
        ("native, bare key, 10ms after", true, b"", 10),
        ("msys, bare key, 1500ms after", false, b"", 1500),
        ("msys, shift-up before the key, 1500ms after", false, shift_up, 1500),
    ];
    let (what, native, before, delay) = cases[std::env::var("DIAG_CASE").unwrap().parse::<usize>().unwrap()];
    let dir = tempfile::tempdir().unwrap();
    let ids = Arc::new(AtomicUsize::new(0));
    // Per resize of a fresh console, in order: tries and keys lost.
    let tally: Arc<Mutex<[(usize, usize); 4]>> = Arc::default();
    let odd: Arc<Mutex<Vec<String>>> = Arc::default();
    let end = Instant::now() + Duration::from_secs(100);
    let threads: Vec<_> = (0..if delay > 1000 { 12 } else { 4 })
        .map(|_| {
            let (dir, ids, tally, odd) = (dir.path().to_path_buf(), ids.clone(), tally.clone(), odd.clone());
            std::thread::spawn(move || {
                while Instant::now() < end {
                    let id = ids.fetch_add(1, Ordering::SeqCst);
                    let mut p = start(native, &dir, id);
                    let wait = Instant::now() + Duration::from_secs(20);
                    while !(has(&p, b"ready") && p.log.exists()) && Instant::now() < wait {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    std::thread::sleep(Duration::from_millis(40 + (id as u64 * 37) % 400));
                    let mut seen = 0;
                    for (nth, (cols, rows)) in [(40, 24), (100, 48), (40, 24), (100, 48)].into_iter().enumerate() {
                        p.master.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).unwrap();
                        std::thread::sleep(Duration::from_millis(delay));
                        p.writer.lock().unwrap().write_all(&[before, b"X"].concat()).unwrap();
                        std::thread::sleep(Duration::from_millis(4));
                        p.writer.lock().unwrap().write_all(b"yz").unwrap();
                        let wait = Instant::now() + Duration::from_secs(4);
                        let got = loop {
                            let all = std::fs::read(&p.log).unwrap_or_default();
                            let got = all[seen..].to_vec();
                            if got.ends_with(b"yz") || Instant::now() > wait {
                                seen = all.len();
                                break got;
                            }
                            std::thread::sleep(Duration::from_millis(3));
                        };
                        let mut t = tally.lock().unwrap();
                        t[nth].0 += 1;
                        t[nth].1 += usize::from(got == b"yz");
                        if got != b"yz" && got != b"Xyz" {
                            odd.lock().unwrap().push(format!("{nth}:{}", got.escape_ascii()));
                        }
                    }
                    let _ = p.child.kill();
                    std::thread::spawn(move || drop(p));
                }
            })
        })
        .collect();
    for t in threads {
        let _ = t.join();
    }
    let odd = odd.lock().unwrap();
    println!("DIAG fresh console, {what}: (tries, lost) by resize {:?}; other {} {:?}", tally.lock().unwrap(), odd.len(), odd.iter().take(6).collect::<Vec<_>>());
    std::process::exit(0);
}
