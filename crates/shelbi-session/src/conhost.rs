//! The ConPTY behind a Windows session, and conhost's own screen as the
//! reference for what the session's emulator should show.
//!
//! A ConPTY is conhost running headless: the app writes into conhost's screen
//! buffer, and conhost sends the session a redraw of that buffer. So conhost's
//! buffer is the ground truth the session's emulator is meant to mirror. A
//! process attached to the pseudoconsole can read that buffer with the
//! ordinary console API, and [`probe`] does that through a short-lived helper
//! (`shelbi __conhost-screen <pid>`). The helper can't be the session process
//! itself: attaching a process to a console makes it receive that console's
//! Ctrl+C and close events, and the session must never be at their mercy.
//!
//! [`conpty_in_use`] reports which ConPTY the session loaded: `portable-pty`
//! prefers a `conpty.dll` found on the DLL search path (beside the exe first)
//! and falls back to the one built into Windows.

#![cfg(windows)]

use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use windows_sys::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Console::*;
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};

use crate::emulator::ScreenGrid;

/// The hidden subcommand that runs [`helper_main`].
pub const HELPER_COMMAND: &str = "__conhost-screen";

/// How long [`probe`] waits for the helper.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Which ConPTY this process uses: the path of a side-loaded `conpty.dll`, or
/// `inbox` for the one built into Windows. Meaningful once a pseudoconsole has
/// been opened (`portable-pty` loads it then).
pub fn conpty_in_use() -> String {
    unsafe {
        let module = GetModuleHandleW(wide("conpty.dll").as_ptr());
        if module.is_null() {
            return "inbox".to_string();
        }
        let mut buf = vec![0u16; 1024];
        let n = GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) as usize;
        std::ffi::OsString::from_wide(&buf[..n])
            .to_string_lossy()
            .into_owned()
    }
}

/// Read conhost's screen through the helper: `exe` is the `shelbi` binary,
/// `pid` a process attached to the session's pseudoconsole (its child).
///
/// The helper never shows a window. The session runs detached with a console
/// that has no window, and [`shelbi_core::platform::command`] lets the helper
/// share it; a caller with no console at all gets `CREATE_NO_WINDOW` from it
/// instead. The helper leaves whichever console it starts on before it
/// attaches to the session's pseudoconsole, and ignores Ctrl+C while it reads.
pub fn probe(exe: &Path, pid: u32) -> Result<ScreenGrid> {
    let mut child = shelbi_core::platform::command(exe)
        .args([HELPER_COMMAND, &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("starting the conhost helper")?;
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("the conhost helper timed out");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("the conhost helper failed: {}", out.status);
    }
    serde_json::from_slice(&out.stdout).context("reading the conhost helper's screen")
}

/// The helper's body: attach to `pid`'s console, read its visible screen and
/// cursor, print them as JSON. Returns the process exit code.
pub fn helper_main(pid: u32) -> i32 {
    use std::io::Write;
    // Our stdout is the parent's pipe. Take it before the console changes
    // under us, and write the answer to it at the end.
    let screen = read_console_of(pid);
    match screen {
        Ok(screen) => {
            let json = serde_json::to_vec(&screen).unwrap_or_default();
            let mut out = std::io::stdout();
            let _ = out.write_all(&json);
            let _ = out.flush();
            0
        }
        Err(e) => {
            eprintln!("{e:#}");
            1
        }
    }
}

fn read_console_of(pid: u32) -> Result<ScreenGrid> {
    unsafe {
        // Ignore Ctrl+C while attached: it would otherwise end us mid-read.
        SetConsoleCtrlHandler(None, 1);
        FreeConsole();
        if AttachConsole(pid) == 0 {
            bail!(
                "attaching to the console of pid {pid}: {}",
                std::io::Error::last_os_error()
            );
        }
        let result = read_attached();
        FreeConsole();
        result
    }
}

unsafe fn read_attached() -> Result<ScreenGrid> {
    let out = CreateFileW(
        wide("CONOUT$").as_ptr(),
        GENERIC_READ | GENERIC_WRITE,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        std::ptr::null(),
        OPEN_EXISTING,
        0,
        std::ptr::null_mut(),
    );
    if out == INVALID_HANDLE_VALUE {
        bail!("opening CONOUT$: {}", std::io::Error::last_os_error());
    }
    let result = read_buffer(out);
    CloseHandle(out);
    result
}

unsafe fn read_buffer(out: windows_sys::Win32::Foundation::HANDLE) -> Result<ScreenGrid> {
    let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
    if GetConsoleScreenBufferInfo(out, &mut info) == 0 {
        bail!(
            "reading the screen buffer info: {}",
            std::io::Error::last_os_error()
        );
    }
    let mut cursor_info: CONSOLE_CURSOR_INFO = std::mem::zeroed();
    GetConsoleCursorInfo(out, &mut cursor_info);
    let win = info.srWindow;
    let cols = (win.Right - win.Left + 1).max(1) as usize;
    let rows = (win.Bottom - win.Top + 1).max(1) as usize;
    let mut cells: Vec<CHAR_INFO> = vec![std::mem::zeroed(); cols * rows];
    let mut region = win;
    if ReadConsoleOutputW(
        out,
        cells.as_mut_ptr(),
        COORD {
            X: cols as i16,
            Y: rows as i16,
        },
        COORD { X: 0, Y: 0 },
        &mut region,
    ) == 0
    {
        bail!("reading the screen: {}", std::io::Error::last_os_error());
    }
    Ok(grid_from_cells(
        &cells,
        cols,
        &info,
        cursor_info.bVisible != 0,
    ))
}

/// Build a [`ScreenGrid`] from a console's cells: a wide glyph's trailing cell
/// becomes [`WIDE_TAIL`](crate::emulator::WIDE_TAIL), as in the emulator's.
fn grid_from_cells(
    cells: &[CHAR_INFO],
    cols: usize,
    info: &CONSOLE_SCREEN_BUFFER_INFO,
    cursor_visible: bool,
) -> ScreenGrid {
    let mut rows = Vec::new();
    for row in cells.chunks(cols) {
        let mut units = Vec::with_capacity(cols);
        for cell in row {
            if cell.Attributes & COMMON_LVB_TRAILING_BYTE != 0 {
                units.push(crate::emulator::WIDE_TAIL as u16);
                continue;
            }
            units.push(unsafe { cell.Char.UnicodeChar });
        }
        let text = String::from_utf16_lossy(&units);
        rows.push(text.trim_end().to_string());
    }
    let win = info.srWindow;
    let c = info.dwCursorPosition;
    ScreenGrid {
        rows,
        cursor: (
            (c.X - win.Left).max(0) as u16,
            (c.Y - win.Top).max(0) as u16,
        ),
        cursor_visible,
    }
}
