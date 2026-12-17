//! The desktop app opened from Finder or the Dock: launchd's bare `PATH`, and
//! a `gh` only the login shell knows about. In a test binary of its own, since
//! it changes the process's environment and the `gh` lookup for good.

use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;

/// What launchd gives an app opened from Finder or the Dock.
#[cfg(unix)]
const FINDER_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// Write an executable script. Through `cp`, so no forked child can be
/// holding the script open for writing when it runs (`ETXTBSY` on Linux).
#[cfg(unix)]
fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let source = path.with_extension("src");
    std::fs::write(&source, body).unwrap();
    assert!(Command::new("/bin/cp").arg(&source).arg(path).status().unwrap().success());
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

// Runs `#!/bin/sh` stubs and a login shell; Windows has neither, and its
// lookup is `gh_cli`'s own unit tests.
#[cfg(unix)]
#[test]
fn github_works_with_a_finder_launchs_path() {
    let root = std::env::temp_dir().join(format!("shelbi-gh-from-finder-{}", std::process::id()));
    let (home, brew, empty) = (root.join("home"), root.join("homebrew/bin"), root.join("empty"));
    for dir in [&home, &brew, &empty] {
        std::fs::create_dir_all(dir).unwrap();
    }
    script(
        &brew.join("gh"),
        "#!/bin/sh\n\
         if [ \"$1 $2\" = 'auth token' ]; then echo keychain-token; exit 0; fi\n\
         echo \"{\\\"data\\\":{\\\"token\\\":\\\"$GH_TOKEN\\\",\\\"host\\\":\\\"$GH_HOST\\\"}}\"\n",
    );
    let shell = root.join("login-shell");
    script(
        &shell,
        &format!("#!/bin/sh\nPATH='{}':/usr/bin:/bin\nGH_HOST=ghe.example\nexport PATH GH_HOST\nexec env\n", brew.display()),
    );
    std::env::set_var("SHELBI_HOME", &home);
    std::env::set_var("SHELL", &shell);
    for var in ["GH_TOKEN", "GITHUB_TOKEN", "GH_HOST"] {
        std::env::remove_var(var);
    }
    let query = ["api", "graphql", "-f", "query=query ShelbiDiffPr { x }"];

    // No `gh` at all: both the token lookup and the calls after it say that.
    std::env::set_var("PATH", &empty);
    let err = shelbi_state::resolve_github_token_by_name("p").unwrap_err();
    assert!(matches!(err, shelbi_core::Error::GhNotFound), "{err:?}");
    std::env::set_var("GH_TOKEN", "from-env");
    let err = shelbi_state::graphql_read("p", &query).unwrap_err();
    assert!(matches!(err, shelbi_core::Error::GhNotFound), "{err:?}");
    std::env::remove_var("GH_TOKEN");

    // As the app's `main` does.
    std::env::set_var("PATH", FINDER_PATH);
    shelbi_core::gh_cli::use_login_env();
    let token = shelbi_state::resolve_github_token_by_name("p").unwrap();
    assert_eq!(token.expose(), "keychain-token");
    let answer = shelbi_state::graphql_read("p", &query).unwrap();
    assert!(answer.contains("keychain-token") && answer.contains("ghe.example"), "{answer}");

    let _ = std::fs::remove_dir_all(&root);
}

/// A `gh` started any other way than `gh_cli::command` isn't found in an app
/// opened from Finder (or, on Windows, from the Start menu).
#[test]
fn every_gh_call_goes_through_the_shared_lookup() {
    fn visit(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, found);
            } else if path.extension().is_some_and(|e| e == "rs")
                && !path.ends_with("shelbi-core/src/gh_cli.rs")
                && starts_gh_by_hand(&std::fs::read_to_string(&path).unwrap())
            {
                found.push(path);
            }
        }
    }
    // `platform::command("gh")` is the console-free spawn, still not the lookup.
    fn starts_gh_by_hand(text: &str) -> bool {
        text.contains("Command::new(\"gh\")") || text.contains("command(\"gh\")")
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = Vec::new();
    for krate in std::fs::read_dir(repo.join("crates")).unwrap() {
        let src = krate.unwrap().path().join("src");
        if src.is_dir() {
            visit(&src, &mut found);
        }
    }
    visit(&repo.join("desktop/src"), &mut found);
    assert!(found.is_empty(), "start `gh` with shelbi_core::gh_cli::command() in {found:?}");
}
