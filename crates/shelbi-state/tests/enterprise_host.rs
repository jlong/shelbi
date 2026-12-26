//! A GitHub Enterprise host whose name doesn't say GitHub is recognized
//! wherever `gh` keeps the login that knows it. In its own test binary: it
//! changes the environment the lookup reads, on every platform's own rules.

use std::path::{Path, PathBuf};

use shelbi_state::git_host::{for_repo, url_is_github, Capabilities};

const HOST: &str = "git.corp.example";
const ORIGIN: &str = "git@git.corp.example:acme/widgets.git";
/// Every variable `gh` finds its settings or a login with.
const GH_VARS: [&str; 7] =
    ["GH_CONFIG_DIR", "XDG_CONFIG_HOME", "AppData", "GH_HOST", "GH_TOKEN", "GH_ENTERPRISE_TOKEN", "HOME"];

fn save_login(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let hosts = format!("github.com:\n    user: me\n{HOST}:\n    user: me\n    git_protocol: ssh\n");
    std::fs::write(dir.join("hosts.yml"), hosts).unwrap();
}

fn git(dir: &Path, args: &[&str]) {
    let out = shelbi_core::platform::command("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn an_enterprise_host_is_recognized_wherever_gh_keeps_the_login() {
    let root = std::env::temp_dir().join(format!("shelbi-enterprise-host-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["remote", "add", "origin", ORIGIN]);

    let mut wrong = Vec::new();
    let mut case = |name: &str, known: bool, vars: &[(&str, PathBuf)]| {
        for var in GH_VARS {
            std::env::remove_var(var);
        }
        // A home of its own, so this machine's login says nothing.
        std::env::set_var("HOME", root.join("empty-home"));
        for (var, value) in vars {
            std::env::set_var(var, value);
        }
        let found = for_repo(None, &repo);
        let expected = if known { Capabilities::Github } else { Capabilities::LocalGit { origin: true } };
        if found != expected || url_is_github("https://gitlab.com/acme/widgets.git") {
            wrong.push(format!("{name}: {found:?}"));
        }
    };

    let own = root.join("own");
    save_login(&own);
    case("GH_CONFIG_DIR", true, &[("GH_CONFIG_DIR", own.clone())]);

    let xdg = root.join("xdg");
    save_login(&xdg.join("gh"));
    case("XDG_CONFIG_HOME", true, &[("XDG_CONFIG_HOME", xdg.clone())]);
    case("GH_CONFIG_DIR wins over XDG_CONFIG_HOME", false, &[
        ("GH_CONFIG_DIR", root.join("nothing")),
        ("XDG_CONFIG_HOME", xdg.clone()),
    ]);
    case("an empty GH_CONFIG_DIR is no setting", true, &[
        ("GH_CONFIG_DIR", PathBuf::new()),
        ("XDG_CONFIG_HOME", xdg.clone()),
    ]);

    let app_data = root.join("AppData");
    save_login(&app_data.join("GitHub CLI"));
    case("the Windows folder, on Windows only", cfg!(windows), &[("AppData", app_data)]);

    // Windows finds the home folder in the account, not in `HOME`.
    if !cfg!(windows) {
        let home = root.join("home");
        save_login(&home.join(".config").join("gh"));
        case("~/.config/gh", true, &[("HOME", home)]);
    }

    // With no saved login, `gh` knows an Enterprise host by GH_HOST.
    case("a sign-in by token", true, &[
        ("GH_HOST", HOST.into()),
        ("GH_ENTERPRISE_TOKEN", "token".into()),
    ]);
    case("a token for another host", false, &[
        ("GH_HOST", "git.other.example".into()),
        ("GH_ENTERPRISE_TOKEN", "token".into()),
    ]);
    case("no sign-in", false, &[]);

    let _ = std::fs::remove_dir_all(&root);
    assert!(wrong.is_empty(), "recognized wrongly:\n{}", wrong.join("\n"));
}
