//! Print's platform half (`print-documents`): a finished page
//! ([`shelbi_app::print::build`]) goes to the system's print dialog, and the
//! window hears how it ended.
//!
//! - **macOS** ([`mac`]): an offscreen `WKWebView` loads the page (no
//!   JavaScript, no persistent data, the light appearance), and its print
//!   operation runs as a sheet on the window with the print panel shown. The
//!   web view lives until the panel closes. Nothing blocks the main thread:
//!   the load and the sheet are AppKit's own asynchronous work.
//! - **Linux and Windows** ([`browser`]): the page is written to a private
//!   temporary file ([`shelbi_app::print::spool`]) and opened in the default
//!   browser, where its one script opens the browser's print dialog. A
//!   browser that doesn't open is the outcome's error, which the window
//!   shows.
//!
//! Everything goes through [`send`], the seam: a test installs a
//! [`PrintPort`] (or, with none, the test build records the page), so no test
//! ever opens a dialog or reaches a printer.

#[cfg(target_os = "macos")]
#[cfg_attr(test, allow(dead_code))]
pub mod mac;

pub mod images;

#[cfg(not(target_os = "macos"))]
#[cfg_attr(test, allow(dead_code))]
pub mod browser;

use std::rc::Rc;

use futures::channel::oneshot;
use gpui::{App, Global, Window};
use shelbi_app::print::Mode;

/// A page to print.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintJob {
    /// The job's name (the print dialog's title, a PDF's name).
    pub title: String,
    /// The page: built for [`mode`].
    pub html: String,
}

/// How a print ended: `Ok(true)` printed (or saved), `Ok(false)` cancelled,
/// `Err` with a line to show.
pub type Ended = Result<bool, String>;

/// How the platform's print ends, once it does.
pub type Outcome = oneshot::Receiver<Ended>;

/// How a print starts: the page handed over, its outcome to come.
pub type Sender = dyn Fn(PrintJob, &mut Window, &mut App) -> Result<Outcome, String>;

/// Stands in for the platform's print dialog (tests).
#[derive(Clone)]
pub struct PrintPort(pub Rc<Sender>);

impl Global for PrintPort {}

/// What the page is built for here: the native panel's (no script) on macOS,
/// the browser's (its print script) elsewhere.
pub fn mode() -> Mode {
    if cfg!(target_os = "macos") {
        Mode::Native
    } else {
        Mode::Browser { nonce: shelbi_app::print::spool::random_token() }
    }
}

/// An outcome that has already happened.
#[cfg(any(test, windows))]
pub fn ended(result: Ended) -> Outcome {
    let (tx, rx) = oneshot::channel();
    let _ = tx.send(result);
    rx
}

/// Hand `job` to the print dialog over `window`. `Err` when it couldn't even
/// start (no window to put the sheet on, a file that couldn't be written).
pub fn send(job: PrintJob, window: &mut Window, cx: &mut App) -> Result<Outcome, String> {
    if let Some(port) = cx.try_global::<PrintPort>().cloned() {
        return (port.0)(job, window, cx);
    }
    platform(job, window, cx)
}

#[cfg(test)]
fn platform(job: PrintJob, _: &mut Window, _: &mut App) -> Result<Outcome, String> {
    // A test with no port of its own never reaches the system: the page is
    // kept for it to read.
    tests::PRINTED.with(|p| p.borrow_mut().push(job));
    Ok(ended(Ok(true)))
}

#[cfg(all(not(test), target_os = "macos"))]
fn platform(job: PrintJob, window: &mut Window, _: &mut App) -> Result<Outcome, String> {
    let ns_window = crate::drops::ns_window_of(window).ok_or("This window can\u{2019}t show a print dialog")?;
    let (tx, rx) = oneshot::channel();
    mac::start(
        job,
        ns_window,
        Box::new(move |result| {
            let _ = tx.send(result);
        }),
    )?;
    Ok(rx)
}

#[cfg(all(not(test), not(target_os = "macos")))]
fn platform(job: PrintJob, _: &mut Window, cx: &mut App) -> Result<Outcome, String> {
    browser::open(&job, cx)
}

#[cfg(test)]
pub mod tests {
    use std::cell::RefCell;

    use super::PrintJob;

    thread_local! {
        /// The pages a test build "printed" with no port installed.
        pub static PRINTED: RefCell<Vec<PrintJob>> = const { RefCell::new(Vec::new()) };
    }

    /// The pages printed so far on this thread, taken.
    pub fn take_printed() -> Vec<PrintJob> {
        PRINTED.with(|p| std::mem::take(&mut *p.borrow_mut()))
    }
}
