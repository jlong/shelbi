//! Running the GitHub CLI.
//!
//! Every `gh` this process starts itself comes from [`command`], so they all
//! find the same binary. In the CLI, the TUI and the daemon that is a plain
//! `gh` on the process's own `PATH`: a terminal started them, or (the daemon)
//! they overlaid the login shell's environment at startup.
//!
//! The desktop app can do neither. Finder and the Dock start it with launchd's
//! `PATH=/usr/bin:/bin:/usr/sbin:/sbin`, which has no Homebrew, and by the time
//! a login shell has answered the app has threads reading the environment, so
//! changing it isn't safe. It calls [`use_login_env`] instead, and from then
//! on each `gh` is looked up, and run, with the login shell's environment
//! filling in what the app's own lacks.
//!
//! Windows has no login shell: an app opened from the Start menu gets
//! Explorer's environment, which is the registry's as of sign-in. A `gh`
//! installed since then is on neither, so there [`command`] also looks in the
//! user's and the system's `PATH` as the registry has them now, and in the
//! folders `gh`'s installers use. Every `gh` starts without a console window
//! ([`crate::platform::command`]).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::login_env::login_shell_env_retrying;

/// Whether [`use_login_env`] was called.
static LOGIN_ENV: AtomicBool = AtomicBool::new(false);

/// How long after a failed login-shell capture a `gh` lookup goes without one.
const RETRY_CAPTURE_AFTER: Duration = Duration::from_secs(300);

/// Have [`command`] and [`var`] use the login shell's environment from now on,
/// for a process that may not have been started from a shell. Returns at once:
/// the capture starts on its own thread, and a `gh` call that comes before it
/// is done waits for it (so keep those off a UI thread).
pub fn use_login_env() {
    LOGIN_ENV.store(true, Ordering::Relaxed);
    let _ = std::thread::Builder::new()
        .name("shelbi-login-env".into())
        .spawn(login_env);
}

fn login_env() -> BTreeMap<String, String> {
    login_shell_env_retrying(RETRY_CAPTURE_AFTER)
}

/// A `gh` command, ready for its arguments. When `gh` is nowhere to be found,
/// starting it fails with [`std::io::ErrorKind::NotFound`] (report that as
/// [`crate::Error::GhNotFound`]).
pub fn command() -> Command {
    if !LOGIN_ENV.load(Ordering::Relaxed) {
        return crate::platform::command(GH);
    }
    #[cfg_attr(unix, allow(unused_mut))]
    let mut own_path = std::env::var_os("PATH");
    #[cfg(windows)]
    {
        own_path = windows::search_path(own_path);
    }
    command_in(login_env(), own_path, |name| std::env::var_os(name).is_some())
}

/// `gh`'s file name on this platform.
const GH: &str = if cfg!(windows) { "gh.exe" } else { "gh" };

/// The variable `name` as a [`command`] would see it: this process's, else
/// (after [`use_login_env`]) the login shell's.
pub fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().or_else(|| {
        LOGIN_ENV
            .load(Ordering::Relaxed)
            .then(|| login_env().remove(name))
            .flatten()
    })
}

/// A `gh` found on `login`'s `PATH` then on `own_path`, run with both, and
/// with each of `login`'s variables the process doesn't set (`own`).
///
/// The login shell's `PATH` comes first, as it does for the daemon and the
/// startup requirements check, so all three run the same `gh`. `SHELBI_*`
/// variables are left alone: the app's own say which Shelbi it talks to.
fn command_in(
    mut login: BTreeMap<String, String>,
    own_path: Option<OsString>,
    own: impl Fn(&str) -> bool,
) -> Command {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for path in [login.remove("PATH").map(OsString::from), own_path].into_iter().flatten() {
        for dir in std::env::split_paths(&path) {
            if !dir.as_os_str().is_empty() && !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    let found = dirs.iter().map(|d| d.join(GH)).find(|p| is_executable(p));
    let mut cmd = crate::platform::command(found.unwrap_or_else(|| PathBuf::from(GH)));
    cmd.envs(login.into_iter().filter(|(k, _)| !k.starts_with("SHELBI_") && !own(k)));
    if let Ok(path) = std::env::join_paths(&dirs) {
        cmd.env("PATH", path);
    }
    cmd
}

#[cfg(windows)]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(windows)]
mod windows {
    //! Where a `gh` can be that an app opened from the Start menu doesn't see.

    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;

    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
    };

    /// `own` (this process's `PATH`), then the user's and the system's `PATH`
    /// as the registry has them now, then the folders `gh`'s installers use.
    pub(super) fn search_path(own: Option<OsString>) -> Option<OsString> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        let registry = [
            registry_string(HKEY_CURRENT_USER, "Environment", "Path"),
            registry_string(
                HKEY_LOCAL_MACHINE,
                r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
                "Path",
            ),
        ];
        for path in own.into_iter().chain(registry.into_iter().flatten()) {
            dirs.extend(std::env::split_paths(&path));
        }
        dirs.extend(install_dirs(|name| std::env::var_os(name)));
        std::env::join_paths(dirs).ok().or_else(|| std::env::var_os("PATH"))
    }

    /// The folders `gh`'s installers put it in: the MSI (per machine), winget's
    /// per-user install, Scoop and Chocolatey.
    pub(super) fn install_dirs(var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
        let under = |name: &str, rest: &str| var(name).map(|base| PathBuf::from(base).join(rest));
        [
            under("ProgramFiles", "GitHub CLI"),
            under("ProgramFiles(x86)", "GitHub CLI"),
            under("LOCALAPPDATA", r"Programs\gh\bin"),
            under("LOCALAPPDATA", r"Programs\GitHub CLI"),
            under("USERPROFILE", r"scoop\shims"),
            under("ProgramData", r"chocolatey\bin"),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// A string value from the registry, `%VARIABLES%` expanded.
    fn registry_string(root: HKEY, key: &str, value: &str) -> Option<OsString> {
        let wide = |s: &str| std::ffi::OsStr::new(s).encode_wide().chain([0]).collect::<Vec<u16>>();
        let (key, value) = (wide(key), wide(value));
        let mut len: u32 = 0;
        // SAFETY: the names are NUL-terminated; a null buffer asks for the size.
        let status = unsafe {
            RegGetValueW(root, key.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), std::ptr::null_mut(), &mut len)
        };
        if status != 0 || len == 0 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2)];
        let mut len = (buf.len() * 2) as u32;
        // SAFETY: `buf` holds `len` bytes.
        let status = unsafe {
            RegGetValueW(
                root,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut len,
            )
        };
        if status != 0 {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(OsString::from_wide(&buf[..end]))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_installers_folders_follow_the_users_variables() {
            let vars = |name: &str| match name {
                "ProgramFiles" => Some(OsString::from(r"C:\Program Files")),
                "LOCALAPPDATA" => Some(OsString::from(r"C:\Users\u\AppData\Local")),
                _ => None,
            };
            assert_eq!(
                install_dirs(vars),
                [PathBuf::from(r"C:\Program Files\GitHub CLI"), PathBuf::from(r"C:\Users\u\AppData\Local\Programs\gh\bin"), PathBuf::from(r"C:\Users\u\AppData\Local\Programs\GitHub CLI")]
            );
        }

        #[test]
        fn the_registry_path_is_read_and_expanded() {
            // Every Windows install has a system PATH, and it names System32.
            let system = registry_string(
                HKEY_LOCAL_MACHINE,
                r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
                "Path",
            )
            .expect("the system PATH");
            let system = system.to_string_lossy().to_ascii_lowercase();
            assert!(system.contains(r"\system32"), "{system}");
            assert!(!system.contains('%'), "not expanded: {system}");
        }

        #[test]
        fn the_search_path_keeps_the_processs_own_first() {
            let own = OsString::from(r"C:\first;C:\second");
            let path = search_path(Some(own)).unwrap();
            let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
            assert_eq!(dirs[..2], [PathBuf::from(r"C:\first"), PathBuf::from(r"C:\second")]);
            assert!(dirs.len() > 2);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// What launchd gives an app opened from Finder or the Dock.
    const FINDER_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

    /// A directory holding a `gh` with `mode`, removed on drop.
    struct Bin(PathBuf);

    impl Bin {
        fn with_gh(tag: &str, mode: u32) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = std::env::temp_dir().join(format!("shelbi-gh-cli-{tag}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let gh = dir.join("gh");
            std::fs::write(&gh, "").unwrap();
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(mode)).unwrap();
            Bin(dir)
        }
    }

    impl Drop for Bin {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn env_of(cmd: &Command, name: &str) -> Option<String> {
        cmd.get_envs()
            .find(|(k, _)| *k == name)
            .and_then(|(_, v)| v)
            .map(|v| v.to_string_lossy().into_owned())
    }

    #[test]
    fn a_finder_launch_finds_the_login_shells_gh() {
        let brew = Bin::with_gh("finder", 0o755);
        let brew = brew.0.to_str().unwrap();
        let login = BTreeMap::from([("PATH".to_string(), format!("{brew}:/usr/bin:/bin"))]);
        let cmd = command_in(login, Some(FINDER_PATH.into()), |_| false);
        assert_eq!(cmd.get_program().to_str().unwrap(), format!("{brew}/gh"));
        // `gh` runs git and its extensions by name, so it gets the same PATH.
        assert_eq!(env_of(&cmd, "PATH").unwrap(), format!("{brew}:/usr/bin:/bin:/usr/sbin:/sbin"));
    }

    #[test]
    fn the_apps_own_path_still_counts() {
        let own = Bin::with_gh("own", 0o755);
        let login = BTreeMap::from([("PATH".to_string(), "/nonexistent".to_string())]);
        let cmd = command_in(login, Some(own.0.clone().into()), |_| false);
        assert_eq!(cmd.get_program(), own.0.join("gh"));
    }

    #[test]
    fn a_file_that_cant_run_isnt_gh() {
        let dir = Bin::with_gh("not-executable", 0o644);
        let cmd = command_in(BTreeMap::new(), Some(dir.0.clone().into()), |_| false);
        assert_eq!(cmd.get_program(), "gh");
    }

    #[test]
    fn the_login_shell_fills_in_only_what_the_app_lacks() {
        let login = BTreeMap::from(
            [("GH_HOST", "ghe.example"), ("GH_CONFIG_DIR", "/login"), ("SHELBI_HOME", "/login")]
                .map(|(k, v)| (k.to_string(), v.to_string())),
        );
        let cmd = command_in(login, None, |name| name == "GH_CONFIG_DIR");
        assert_eq!(env_of(&cmd, "GH_HOST").as_deref(), Some("ghe.example"));
        assert_eq!(env_of(&cmd, "GH_CONFIG_DIR"), None);
        assert_eq!(env_of(&cmd, "SHELBI_HOME"), None);
    }
}
