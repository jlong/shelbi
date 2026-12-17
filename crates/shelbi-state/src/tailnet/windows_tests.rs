//! What the tailnet code does differently on Windows. The rest of its tests
//! run `#!/bin/sh` stubs as `tailscale` (`tests.rs`, Unix only).

use std::path::PathBuf;

#[test]
fn the_cli_is_looked_for_where_the_installer_puts_it() {
    let dir = std::env::temp_dir().join(format!("shelbi-tailnet-win-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("tailscale.exe");
    std::fs::write(&exe, b"").unwrap();
    // `PATHEXT` spells the extension, so compare paths as Windows does.
    let found = super::cli::find_in(None, Vec::new, std::slice::from_ref(&dir), None).expect("found");
    assert!(found.to_string_lossy().eq_ignore_ascii_case(&exe.to_string_lossy()), "{}", found.display());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ssh_config_includes_match_wildcards() {
    let dir = std::env::temp_dir().join(format!("shelbi-ssh-include-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["a.conf", "b.conf", "c.txt"] {
        std::fs::write(dir.join(name), "").unwrap();
    }
    let found = super::hosts::matching(&dir.join("*.conf"));
    assert_eq!(found, [dir.join("a.conf"), dir.join("b.conf")]);
    assert_eq!(super::hosts::matching(&dir.join("c.txt")), [dir.join("c.txt")]);
    assert_eq!(super::hosts::matching(&dir.join("none")), Vec::<PathBuf>::new());
    let _ = std::fs::remove_dir_all(&dir);
}
