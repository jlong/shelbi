//! The desktop app opened from the Start menu: Explorer's environment, which
//! can predate a `gh` install. In a test binary of its own, since it changes
//! the process's `PATH` and the `gh` lookup for good.
#![cfg(windows)]

use std::path::PathBuf;

/// A `gh.exe` on `path`, as a terminal would find it.
fn on_path(path: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path).map(|dir| dir.join("gh.exe")).find(|p| p.is_file())
}

#[test]
fn gh_is_found_without_it_on_the_apps_own_path() {
    let path = std::env::var_os("PATH").unwrap_or_default();
    if on_path(&path).is_none() {
        eprintln!("no gh.exe on PATH here: nothing to look for");
        return;
    }
    // What an app gets whose environment is older than the `gh` install.
    let windows = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| r"C:\Windows".into());
    std::env::set_var("PATH", windows.join("System32"));
    shelbi_core::gh_cli::use_login_env();

    let mut gh = shelbi_core::gh_cli::command();
    let program = PathBuf::from(gh.get_program());
    assert!(program.is_absolute() && program.is_file(), "not found: {}", program.display());
    let out = gh.arg("--version").output().expect("gh starts");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("gh version"));
}
