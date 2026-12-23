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
    let vk0_up: &[u8] = b"\x1b[0;0;0;0;0;1_";
    let cases: [(&str, bool, &[u8], u64); 7] = [
        ("msys, bare key, 10ms after the resize", false, b"", 10),
        ("msys, bare key, 1000ms after", false, b"", 1000),
        ("native, bare key, 10ms after", true, b"", 10),
        ("msys, shift-up before the key, 10ms after", false, shift_up, 10),
        ("msys, shift-up before the key, 1000ms after", false, shift_up, 1000),
        ("msys, vk0-up before the key, 10ms after", false, vk0_up, 10),
        ("native, shift-up before the key, 10ms after", true, shift_up, 10),
    ];
    let dir = tempfile::tempdir().unwrap();
    let ids = Arc::new(AtomicUsize::new(0));
    let pick: Vec<usize> = std::env::var("DIAG_CASES").unwrap().split(',').map(|c| c.parse().unwrap()).collect();
    for (what, native, before, delay) in pick.into_iter().map(|i| cases[i]) {
        let secs = if delay >= 1000 { 60 } else { 30 };
        let end = Instant::now() + Duration::from_secs(secs);
        let (tries, lost, odd) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(Vec::new())));
        let threads: Vec<_> = (0..if delay >= 1000 { 16 } else { 8 })
            .map(|_| {
                let (dir, ids, tries, lost, odd) = (dir.path().to_path_buf(), ids.clone(), tries.clone(), lost.clone(), odd.clone());
                std::thread::spawn(move || {
                    let id = ids.fetch_add(1, Ordering::SeqCst);
                    let mut p = start(native, &dir, id);
                    let wait = Instant::now() + Duration::from_secs(20);
                    while !has(&p, b"ready") && Instant::now() < wait {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    if id == 0 {
                        println!("DIAG first output: {}", p.out.lock().unwrap().escape_ascii());
                    }
                    std::thread::sleep(Duration::from_millis(300));
                    let mut seen = std::fs::read(&p.log).unwrap_or_default().len();
                    let mut round = 0u16;
                    while Instant::now() < end {
                        round += 1;
                        p.master.resize(PtySize { rows: 24 + round % 2 * 6, cols: 60 + round % 7, pixel_width: 0, pixel_height: 0 }).unwrap();
                        std::thread::sleep(Duration::from_millis(delay));
                        let mut key = before.to_vec();
                        key.push(b'X');
                        p.writer.lock().unwrap().write_all(&key).unwrap();
                        std::thread::sleep(Duration::from_millis(4));
                        p.writer.lock().unwrap().write_all(b"yz").unwrap();
                        let wait = Instant::now() + Duration::from_secs(5);
                        let got = loop {
                            let all = std::fs::read(&p.log).unwrap_or_default();
                            let got = all[seen.min(all.len())..].to_vec();
                            if got.ends_with(b"yz") || Instant::now() > wait {
                                seen = all.len();
                                break got;
                            }
                            std::thread::sleep(Duration::from_millis(5));
                        };
                        tries.fetch_add(1, Ordering::SeqCst);
                        if got == b"yz" {
                            lost.fetch_add(1, Ordering::SeqCst);
                        } else if got != b"Xyz" {
                            odd.lock().unwrap().push(got.escape_ascii().to_string());
                        }
                    }
                    let _ = p.child.kill();
                    std::mem::forget(p);
                })
            })
            .collect();
        for t in threads {
            let _ = t.join();
        }
        let odd = odd.lock().unwrap();
        println!("DIAG {what}: {} resizes, {} lost the key, {} other {:?}", tries.load(Ordering::SeqCst), lost.load(Ordering::SeqCst), odd.len(), odd.iter().take(5).collect::<Vec<_>>());
    }
    std::process::exit(0);
}
