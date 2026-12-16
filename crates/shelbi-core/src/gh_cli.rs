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
        return Command::new("gh");
    }
    command_in(login_env(), std::env::var_os("PATH"), |name| std::env::var_os(name).is_some())
}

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
    let found = dirs.iter().map(|d| d.join("gh")).find(|p| is_executable(p));
    let mut cmd = Command::new(found.unwrap_or_else(|| PathBuf::from("gh")));
    cmd.envs(login.into_iter().filter(|(k, _)| !k.starts_with("SHELBI_") && !own(k)));
    if let Ok(path) = std::env::join_paths(&dirs) {
        cmd.env("PATH", path);
    }
    cmd
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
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
