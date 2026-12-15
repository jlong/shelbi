//! Windows: the shell's file associations (`ShellExecuteW`), Git for
//! Windows' `sh.exe`, a console window for terminal editors.
//!
//! There are no prebuilt Windows packages yet: the CLI is built from source
//! with Cargo, so the app never downloads one, and a missing or old CLI is
//! reported with the `cargo install` command that builds it.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use shelbi_core::platform::command;

/// The well-known install directories, in search order: `cargo install`
/// (`%USERPROFILE%\.cargo\bin`, how the CLI is installed on Windows today),
/// then `~\bin` (where `scripts/install.sh` puts it on the other OSes).
pub fn known_cli_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = home {
        dirs.push(home.join(".cargo").join("bin"));
        dirs.push(home.join("bin"));
    }
    dirs
}

/// No release archive for Windows exists to download: a missing CLI is
/// reported with the install command.
pub const INSTALLS_CLI: bool = false;

/// The words before [`INSTALL_COMMAND`].
pub const INSTALL_LABEL: &str = "Build and install it with Cargo:";
/// The same, offered after another fix.
pub const OR_INSTALL_LABEL: &str = "Or build and install it with Cargo:";
/// The CLI's install command.
pub const INSTALL_COMMAND: &str = "cargo install --locked --git https://github.com/jlong/shelbi shelbi";
/// The CLI's upgrade command (`--force` rebuilds over the installed one).
pub const UPGRADE_COMMAND: &str = "cargo install --locked --force --git https://github.com/jlong/shelbi shelbi";
/// The app's own upgrade command. Both crates, so the app and the CLI stay
/// the same version.
pub const APP_UPGRADE_COMMAND: &str =
    "cargo install --locked --force --git https://github.com/jlong/shelbi shelbi shelbi-desktop";

/// The `curl` the update check runs: the one Windows ships in System32
/// (Windows 10 1803 and later), by its full path so a `curl` alias or an
/// older copy on `PATH` isn't picked up.
pub fn curl() -> PathBuf {
    let root = std::env::var_os("SystemRoot").filter(|r| !r.is_empty());
    PathBuf::from(root.unwrap_or_else(|| r"C:\Windows".into())).join("System32").join("curl.exe")
}

/// Where Settings' Browse… starts: the installed programs.
pub const BROWSE_START: &str = r"C:\Program Files";

/// Where the save panel for a download starts: `%USERPROFILE%\Downloads`.
pub fn downloads_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .filter(|h| !h.is_empty())
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join("Downloads")
}

/// Open a URL, file or folder with its default app (a folder in Explorer),
/// through the shell's associations.
pub fn open(target: &str) -> Result<(), String> {
    shell_execute(target, None).map_err(|code| format!("Windows couldn't open {target} (error {code})"))
}

/// Open `path` in the default app for its type, or in Notepad when its type
/// (YAML, usually) has none.
pub fn open_text(path: &Path) -> Result<(), String> {
    match shell_execute(&path.to_string_lossy(), None) {
        Ok(()) => Ok(()),
        Err(code) if code == NO_ASSOCIATION => {
            let mut cmd = command("notepad.exe");
            cmd.arg(path);
            spawn_detached(cmd)
        }
        Err(code) => Err(format!("Windows couldn't open {} (error {code})", path.display())),
    }
}

/// Open `file` in `app`, a program (`code.exe`, `C:\...\idea64.exe`); an
/// `.app` or a desktop entry from another OS's `config.yaml` means nothing
/// here.
pub fn open_with_app(app: &Path, file: &Path) -> Result<(), String> {
    if !crate::platform::discovery::is_executable_file(app) {
        return Err(format!(
            "{} isn't a program this computer can run: choose an editor command in Settings",
            app.display()
        ));
    }
    // An editor's launcher is often a script (`code.cmd`), which runs in a
    // console of its own.
    let mut cmd = command(app);
    cmd.arg(file);
    spawn_detached(cmd)
}

/// Run the shell command line `command` (a terminal editor: `vim file`) in
/// a new console window, through the POSIX shell Shelbi runs every command
/// line with (Git for Windows' `sh.exe`). The window is the user's default
/// terminal (Windows Terminal or the console host), and it closes when the
/// command exits.
///
/// Started through the shell rather than as a child: a child would get the
/// app's own streams, which are its log file, where this gets its console's.
pub fn run_in_terminal(command: &str) -> Result<(), String> {
    let sh = shelbi_core::platform::posix_shell();
    shell_execute(&sh.to_string_lossy(), Some(&format!("-c {}", quoted(command)))).map_err(|code| {
        format!("launching a terminal for `{command}` with {}: error {code}", sh.display())
    })
}

/// `arg` as one quoted word of a Windows command line, as the C runtime
/// splits it: a quote is escaped, and so is each backslash before one.
fn quoted(arg: &str) -> String {
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes + 1));
                backslashes = 0;
            }
            _ => backslashes = 0,
        }
        out.push(c);
    }
    out.push_str(&"\\".repeat(backslashes));
    out.push('"');
    out
}

/// The command that starts a fresh instance of the app: the executable
/// itself (Windows can't replace a running `.exe`, so a rebuilt one is
/// already at `exe` by the time the old one asks to relaunch).
pub fn relaunch_command(exe: &Path) -> Command {
    command(exe)
}

/// Name the app's process to the shell (its AppUserModelID), which groups
/// its windows on the taskbar and names its notifications.
pub fn set_identity(cx: &mut gpui::App) {
    cx.set_app_identity(super::APP_ID, super::APP_NAME);
}

/// Windows has no login shell to name: the environment comes from the
/// registry at logon, so the launcher's is already the user's.
pub fn adopt_login_shell() {}

/// How large the log grows before a launch starts a new one.
const LOG_LIMIT: u64 = 4 * 1024 * 1024;

/// Where the app logs: `<SHELBI_HOME>/logs/desktop.log`.
pub fn log_path() -> Option<PathBuf> {
    shelbi_state::shelbi_home().ok().map(|home| home.join("logs").join("desktop.log"))
}

/// Open the log to append to, the previous one kept as `desktop.log.old` once
/// it is larger than `limit`.
fn open_log(path: &Path, limit: u64) -> std::io::Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > limit) {
        // Another instance may hold it open: then it just grows on.
        let _ = std::fs::rename(path, path.with_extension("log.old"));
    }
    std::fs::OpenOptions::new().create(true).append(true).open(path)
}

/// Send the process's stdout and stderr to the log file, whether it did.
///
/// The app is a GUI program: started from the Start menu it has no streams at
/// all, and from Git Bash it has the terminal's pipes, which break when that
/// terminal closes (and `eprintln!` panics on a broken pipe). Replacing the
/// process's own handles catches everything: the log, a panic's message, and
/// what the shared crates or a child print. A stream redirected to a file
/// (`2> log.txt`) is left alone.
pub fn log_to_file() -> bool {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::Storage::FileSystem::FILE_TYPE_DISK;
    use windows_sys::Win32::System::Console::{SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};

    if stream_type(STD_ERROR_HANDLE) == FILE_TYPE_DISK {
        return true;
    }
    let Some(log) = log_path().and_then(|p| open_log(&p, LOG_LIMIT).ok()) else {
        return false;
    };
    // Never closed: the streams use it until the process exits.
    let handle = log.into_raw_handle();
    // SAFETY: `handle` is a live file handle this process owns.
    unsafe {
        SetStdHandle(STD_ERROR_HANDLE, handle);
        if stream_type(STD_OUTPUT_HANDLE) != FILE_TYPE_DISK {
            SetStdHandle(STD_OUTPUT_HANDLE, handle);
        }
    }
    true
}

/// Print to the terminal the process was started from, for a mode that prints
/// (`--version`) or a usage error. A GUI program isn't given its parent's
/// console, so attach to it and open the streams that lead nowhere. One that
/// is redirected or piped already works and stays as it is. With no parent
/// console there is nowhere to print, and nothing changes.
pub fn use_terminal() {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::Storage::FileSystem::FILE_TYPE_UNKNOWN;
    use windows_sys::Win32::System::Console::{
        AttachConsole, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    };

    // SAFETY: no pointers; it fails when there is no console to attach to.
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } == 0 {
        return;
    }
    for stream in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        if stream_type(stream) != FILE_TYPE_UNKNOWN {
            continue;
        }
        // Read access too: without it the console's mode can't be asked,
        // which is how std tells a console from a file.
        if let Ok(console) = std::fs::OpenOptions::new().read(true).write(true).open("CONOUT$") {
            // SAFETY: a live handle this process owns, never closed.
            unsafe { SetStdHandle(stream, console.into_raw_handle()) };
        }
    }
}

/// What one of the process's standard streams is (`FILE_TYPE_*`); unknown when
/// it has none.
fn stream_type(stream: windows_sys::Win32::System::Console::STD_HANDLE) -> u32 {
    // SAFETY: a null or stale handle only makes the type unknown.
    unsafe {
        windows_sys::Win32::Storage::FileSystem::GetFileType(windows_sys::Win32::System::Console::GetStdHandle(stream))
    }
}

/// Whether the cursor is over `window` now, its frame included, with no
/// other window between.
#[cfg_attr(test, allow(dead_code))]
pub fn pointer_over(window: &gpui::Window) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, WindowFromPoint};

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return false;
    };
    let mut at = POINT { x: 0, y: 0 };
    // SAFETY: `at` is a live POINT for the call to fill; WindowFromPoint
    // takes any point and returns a handle that is only compared.
    unsafe { GetCursorPos(&mut at) != 0 && WindowFromPoint(at) as isize == win32.hwnd.get() }
}

/// `SE_ERR_NOASSOC`: no app is associated with the file's type.
const NO_ASSOCIATION: isize = 31;

/// `ShellExecuteW(open)` on `target`, with a program's command line `params`;
/// the shell's error code when it fails
/// (the call returns a value above 32 on success).
fn shell_execute(target: &str, params: Option<&str>) -> Result<(), isize> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (verb, file, params) = (wide("open"), wide(target), params.map(wide));
    // SAFETY: the strings are NUL-terminated and outlive the call; the other
    // pointers may be null.
    let code = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            params.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(code)
    }
}

/// Start `cmd` with no stdio and reap it on a thread of its own, so it never
/// blocks the caller.
fn spawn_detached(mut cmd: Command) -> Result<(), String> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("couldn't run `{program}`: {e}"))?;
    reap(child.id(), move || child.wait());
    Ok(())
}

/// Wait for a child on a thread of its own, logging a failed exit.
fn reap(pid: u32, wait: impl FnOnce() -> std::io::Result<std::process::ExitStatus> + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("shelbi-desktop-opener".into())
        .spawn(move || match wait() {
            Ok(status) if !status.success() => tracing::warn!(pid, %status, "the opener failed"),
            Err(e) => tracing::warn!(pid, %e, "couldn't wait for the opener"),
            Ok(_) => {}
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cli_is_searched_in_cargo_bin_then_home_bin() {
        let dirs = known_cli_dirs(Some(Path::new(r"C:\Users\me")));
        assert_eq!(dirs, [PathBuf::from(r"C:\Users\me\.cargo\bin"), PathBuf::from(r"C:\Users\me\bin")]);
        assert!(known_cli_dirs(None).is_empty());
    }

    #[test]
    fn the_log_is_appended_to_and_replaced_once_large() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("shelbi-desktop-log-{}", std::process::id()));
        let path = dir.join("logs").join("desktop.log");
        open_log(&path, 8).unwrap().write_all(b"first").unwrap();
        open_log(&path, 8).unwrap().write_all(b" second").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first second");
        open_log(&path, 8).unwrap().write_all(b"third").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "third");
        assert_eq!(std::fs::read_to_string(dir.join("logs").join("desktop.log.old")).unwrap(), "first second");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// What [`a_panic_reaches_the_log_file`] runs in a process of its own.
    #[test]
    #[ignore = "a helper, run by another test"]
    fn log_helper() {
        if std::env::var_os("SHELBI_TEST_LOG_HELPER").is_none() {
            return;
        }
        assert!(log_to_file());
        eprintln!("a line on stderr");
        println!("a line on stdout");
        let _ = std::thread::spawn(|| panic!("a panic on a thread")).join();
    }

    #[test]
    fn a_panic_reaches_the_log_file() {
        let home = std::env::temp_dir().join(format!("shelbi-desktop-panic-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let out = command(std::env::current_exe().unwrap())
            .args(["--exact", "platform::os::imp::tests::log_helper", "--ignored", "--nocapture"])
            .env("SHELBI_TEST_LOG_HELPER", "1")
            .env("SHELBI_HOME", &home)
            .env_remove("SHELBI_ROOT")
            .output()
            .unwrap();
        let log = std::fs::read_to_string(home.join("logs").join("desktop.log")).unwrap_or_default();
        for line in ["a line on stderr", "a line on stdout", "a panic on a thread"] {
            assert!(log.contains(line), "no {line:?} in the log: {log}\nthe helper printed: {out:?}");
        }
        std::fs::remove_dir_all(&home).unwrap();
    }


    #[test]
    fn a_terminal_command_is_one_quoted_argument() {
        assert_eq!(quoted("vim '/c/My File'"), r#""vim '/c/My File'""#);
        assert_eq!(quoted(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quoted(r#"C:\a\"b" c\"#), r#""C:\a\\\"b\" c\\""#);
    }

    #[test]
    fn downloads_are_under_the_profile() {
        assert!(downloads_dir().ends_with("Downloads"));
    }
}
