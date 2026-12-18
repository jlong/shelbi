//! POSIX tools Shelbi's agents expect that Git Bash (their shell on Windows)
//! lacks, provided as small scripts at the front of every session's `PATH`.
//!
//! Today that is only `nc`, for the `nc -U <socket>` hub sends in agent
//! instructions and the Stop hook (see [`super::hub_send`]). The scripts live in
//! `<shelbi home>/bin/win-shims` and are rewritten whenever a session
//! environment is built and they differ, so an upgrade replaces them.

use std::path::{Path, PathBuf};

/// The `nc` script. No extension: Git Bash runs a `#!` script by its bare name.
pub const NC_SCRIPT: &str = include_str!("win_shims_nc.sh");

/// Put the shim directory first on every session child's `PATH` built by this
/// process (Windows only; elsewhere the real tools are there).
pub fn install() {
    #[cfg(windows)]
    shelbi_core::login_env::set_path_prefix(|| shim_dir_ready().into_iter().collect());
}

/// The shim directory under the resolved Shelbi home, with its scripts written.
/// `None` (no shims on `PATH`) when the home can't be resolved or written: the
/// session still starts, and an `nc -U` in it fails as it would have anyway.
#[cfg_attr(not(windows), allow(dead_code))]
fn shim_dir_ready() -> Option<PathBuf> {
    let dir = shelbi_state::shelbi_home().ok()?.join("bin").join("win-shims");
    match write_shims(&dir) {
        Ok(()) => Some(dir),
        Err(e) => {
            tracing::warn!(dir = %dir.display(), error = %e, "could not write the Windows tool shims");
            None
        }
    }
}

/// Write each shim into `dir` unless it already holds exactly that content.
/// Written to a temporary name and renamed into place, so a shell starting
/// meanwhile never runs half a script.
pub fn write_shims(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("nc");
    if std::fs::read(&path).is_ok_and(|have| have == NC_SCRIPT.as_bytes()) {
        return Ok(());
    }
    let tmp = dir.join(format!(".nc.{}.tmp", std::process::id()));
    std::fs::write(&tmp, NC_SCRIPT)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp, &path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shims_are_written_once_and_repaired() {
        let dir = tempfile::tempdir().unwrap();
        let shims = dir.path().join("bin").join("win-shims");
        write_shims(&shims).unwrap();
        let nc = shims.join("nc");
        assert_eq!(std::fs::read_to_string(&nc).unwrap(), NC_SCRIPT);
        let before = std::fs::metadata(&nc).unwrap().modified().unwrap();
        write_shims(&shims).unwrap();
        assert_eq!(std::fs::metadata(&nc).unwrap().modified().unwrap(), before, "unchanged content is left alone");
        std::fs::write(&nc, "stale").unwrap();
        write_shims(&shims).unwrap();
        assert_eq!(std::fs::read_to_string(&nc).unwrap(), NC_SCRIPT);
    }

    #[test]
    fn the_script_is_lf_only() {
        // `sh` reads a CR as part of each line.
        assert!(!NC_SCRIPT.contains('\r'));
    }
}
