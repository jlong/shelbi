//! Printing on Linux and Windows: gpui offers no print dialog there, so the
//! page goes to the default browser, whose print dialog its one script opens
//! ([`shelbi_app::print::Mode::Browser`]).
//!
//! The page is a private temporary file ([`shelbi_app::print::spool`]: a
//! folder only this user can read, a random name). Pages older than
//! [`KEEP_FOR`](shelbi_app::print::spool::KEEP_FOR) go as the next is
//! written or the app quits; a younger one stays, since its browser may
//! still be opening it.
//!
//! A browser that can't be opened (no default app for `.html`, no
//! `xdg-open`) is a failure the window shows, never a silent nothing.

use gpui::{App, Global};

use super::{Outcome, PrintJob};

/// Marks that the pages are swept when the app quits.
struct SweepAtQuit;

impl Global for SweepAtQuit {}

/// Write `job`'s page and open it in the default browser. The outcome is a
/// failure when no browser opens it.
pub fn open(job: &PrintJob, cx: &mut App) -> Result<Outcome, String> {
    let path = shelbi_app::print::spool::write(&job.html)
        .map_err(|e| format!("Couldn\u{2019}t write the page to print: {e}"))?;
    if !cx.has_global::<SweepAtQuit>() {
        cx.set_global(SweepAtQuit);
        cx.on_app_quit(|_| {
            shelbi_app::print::spool::sweep();
            async {}
        })
        .detach();
    }
    Ok(open_page(path))
}

/// Why the browser didn't open, as the window's message says it.
fn not_opened(why: impl std::fmt::Display) -> String {
    format!("Couldn\u{2019}t open the page in a browser to print it: {why}")
}

/// Windows: the shell's association for `.html`, which says at once when
/// there is none.
#[cfg(windows)]
fn open_page(path: std::path::PathBuf) -> Outcome {
    match crate::platform::os::open(&path.to_string_lossy()) {
        Ok(()) => super::ended(Ok(true)),
        Err(why) => {
            let _ = std::fs::remove_file(&path);
            super::ended(Err(not_opened(why)))
        }
    }
}

/// How long `xdg-open` has to say it failed. Under a bare window manager it
/// can run the browser in the foreground until that exits, so one still
/// running then has opened it.
#[cfg(not(windows))]
const OPENER_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Linux (and the other Unixes): `xdg-open`, watched on a thread of its own
/// for [`OPENER_GRACE`]: one that exits with a failure (no browser, no
/// handler for `.html`) is the outcome's error.
#[cfg(not(windows))]
fn open_page(path: std::path::PathBuf) -> Outcome {
    use std::process::Stdio;
    let (tx, rx) = futures::channel::oneshot::channel();
    let child = shelbi_core::platform::command("xdg-open")
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            let _ = tx.send(Err(not_opened(format!("couldn\u{2019}t run xdg-open: {e}"))));
            return rx;
        }
    };
    let watcher = std::thread::Builder::new().name("shelbi-print-opener".into()).spawn(move || {
        let started = std::time::Instant::now();
        let mut tx = Some(tx);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let result = if status.success() {
                        Ok(true)
                    } else {
                        let _ = std::fs::remove_file(&path);
                        Err(not_opened(format!("xdg-open found no browser ({status})")))
                    };
                    if let Some(tx) = tx.take() {
                        let _ = tx.send(result);
                    }
                    return;
                }
                Ok(None) if started.elapsed() < OPENER_GRACE => {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                // Still running: the browser is up. Reap it when it ends.
                Ok(None) => {
                    if let Some(tx) = tx.take() {
                        let _ = tx.send(Ok(true));
                    }
                    let _ = child.wait();
                    return;
                }
                Err(e) => {
                    if let Some(tx) = tx.take() {
                        let _ = tx.send(Err(not_opened(e)));
                    }
                    return;
                }
            }
        }
    });
    if let Err(e) = watcher {
        tracing::warn!(%e, "print: couldn't watch xdg-open");
    }
    rx
}
