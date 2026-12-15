//! Windows: the shell's file associations (`ShellExecuteW`), Git for
//! Windows' `sh.exe`, a console window for terminal editors.
//!
//! There are no prebuilt Windows packages yet: the CLI is built from source
//! with Cargo, so the app never downloads one, and a missing or old CLI is
//! reported with the `cargo install` command that builds it.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
    shell_execute(target).map_err(|code| format!("Windows couldn't open {target} (error {code})"))
}

/// Open `path` in the default app for its type, or in Notepad when its type
/// (YAML, usually) has none.
pub fn open_text(path: &Path) -> Result<(), String> {
    match shell_execute(&path.to_string_lossy()) {
        Ok(()) => Ok(()),
        Err(code) if code == NO_ASSOCIATION => {
            let mut cmd = Command::new("notepad.exe");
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
    let mut cmd = Command::new(app);
    cmd.arg(file);
    spawn_detached(cmd)
}

/// Run the shell command line `command` (a terminal editor: `vim file`) in
/// a new console window, through the POSIX shell Shelbi runs every command
/// line with (Git for Windows' `sh.exe`). The window is the user's default
/// terminal (Windows Terminal or the console host), and it closes when the
/// command exits.
pub fn run_in_terminal(command: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    let mut cmd = shelbi_core::platform::sh_command(command);
    cmd.creation_flags(CREATE_NEW_CONSOLE);
    let program = cmd.get_program().to_string_lossy().into_owned();
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("launching a terminal for `{command}` with {program}: {e}"))?;
    reap(child.id(), move || child.wait());
    Ok(())
}

/// The command that starts a fresh instance of the app: the executable
/// itself (Windows can't replace a running `.exe`, so a rebuilt one is
/// already at `exe` by the time the old one asks to relaunch).
pub fn relaunch_command(exe: &Path) -> Command {
    Command::new(exe)
}

/// Name the app's process to the shell (its AppUserModelID), which groups
/// its windows on the taskbar and names its notifications.
pub fn set_identity(cx: &mut gpui::App) {
    cx.set_app_identity(super::APP_ID, super::APP_NAME);
}

/// Windows has no login shell to name: the environment comes from the
/// registry at logon, so the launcher's is already the user's.
pub fn adopt_login_shell() {}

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

/// `ShellExecuteW(open)` on `target`; the shell's error code when it fails
/// (the call returns a value above 32 on success).
fn shell_execute(target: &str) -> Result<(), isize> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (verb, file) = (wide("open"), wide(target));
    // SAFETY: both strings are NUL-terminated and outlive the call; the
    // other pointers may be null.
    let code = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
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
    fn downloads_are_under_the_profile() {
        assert!(downloads_dir().ends_with("Downloads"));
    }
}
