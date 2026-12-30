//! `shelbi docs`: every command through a real hub.
//!
//! The test stands up an isolated `SHELBI_HOME` under `/tmp` (short socket
//! paths: macOS caps Unix-socket paths at ~104 bytes) holding one project
//! whose hub checkout is a clone of a local bare origin, with a `docs:`
//! block in manual sync (so nothing commits behind the test's back), spawns
//! a real `shelbi daemon` against it, and drives the `shelbi docs` binary.
//! The daemon's git runs under the test's own git config.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");

struct Fixture {
    home: PathBuf,
    root: PathBuf,
    hub_sock: PathBuf,
    control_sock: PathBuf,
    gitconfig: PathBuf,
    daemon: Option<Child>,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let base = tmp_dir().join(format!("shb-docs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("h");
        let root = base.join("r");
        std::fs::create_dir_all(home.join("projects/demo")).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let gitconfig = root.join("gitconfig");
        std::fs::write(
            &gitconfig,
            "[user]\n\tname = Test\n\temail = test@example.invalid\n[init]\n\tdefaultBranch = main\n\
             [commit]\n\tgpgsign = false\n",
        )
        .unwrap();
        let fx = Self {
            hub_sock: tmp_dir().join(format!("shb-docs-{tag}-{}-h.sock", std::process::id())),
            control_sock: tmp_dir().join(format!("shb-docs-{tag}-{}-c.sock", std::process::id())),
            home,
            root,
            gitconfig,
            daemon: None,
        };
        let _ = std::fs::remove_file(&fx.hub_sock);
        let _ = std::fs::remove_file(&fx.control_sock);
        fx.git(&fx.root, &["init", "-q", "--bare", "origin.git"]);
        fx.git(&fx.root, &["clone", "-q", "origin.git", "hub"]);
        let hub = fx.root.join("hub");
        std::fs::write(hub.join("main.txt"), "code\n").unwrap();
        fx.git(&hub, &["add", "-A"]);
        fx.git(&hub, &["commit", "-q", "-m", "init"]);
        fx.git(&hub, &["push", "-q", "origin", "main"]);
        std::fs::write(
            fx.home.join("projects/demo.yaml"),
            format!(
                "name: Demo\nrepo: {hub}\ndefault_branch: main\n\
                 orchestrator:\n  runner: claude\n\
                 agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
                 machines:\n  - name: local\n    kind: local\n    work_dir: {hub}\n\
                 workspaces:\n  - {{ name: dev, machine: local, runner: claude }}\n\
                 docs:\n  source: branch\n  sync: manual\n",
                hub = hub.display()
            ),
        )
        .unwrap();
        // Keep the daemon alive (it exits when no project is open).
        std::fs::write(fx.home.join("projects/demo/state.json"), br#"{"open":true}"#).unwrap();
        fx
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", &self.gitconfig)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn env(&self, cmd: &mut Command) {
        cmd.env("SHELBI_HOME", &self.home)
            .env("SHELBI_HUB_SOCK", &self.hub_sock)
            .env("SHELBI_CONTROL_SOCK", &self.control_sock)
            .env("GIT_CONFIG_GLOBAL", &self.gitconfig)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("SHELBI_NO_RETIRE_UNITS", "1")
            .env_remove("SHELBI_ROOT")
            .env_remove("SHELBI_HUB_ADDR")
            .env_remove("SHELBI_PROJECT")
            .env_remove("SHELBI_MANAGED_CONTEXT")
            .env_remove("SHELBI_WORKSPACE");
    }

    fn start_daemon(&mut self) {
        let mut cmd = Command::new(BIN);
        self.env(&mut cmd);
        let child = cmd
            .arg("daemon")
            .env("SHELBI_DAEMON_IDLE_GRACE_MS", "3000")
            .env("SHELBI_DAEMON_IDLE_POLL_MS", "500")
            .env("SHELBI_YES", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn shelbi daemon");
        self.daemon = Some(child);
        let start = Instant::now();
        while !(self.control_sock.exists() && shelbi_core::platform::ipc::UnixStream::connect(&self.control_sock).is_ok()) {
            assert!(start.elapsed() < Duration::from_secs(15), "control socket never came up");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// [`Self::start_daemon`], then wait for the hub to set up the docs the
    /// project's block asks for. It does so on its own; until it has, a status
    /// says it's at it.
    fn start_daemon_with_docs(&mut self) {
        self.start_daemon();
        let start = Instant::now();
        while self.json(&["sync", "status"])["set_up"] != true {
            assert!(start.elapsed() < Duration::from_secs(30), "the docs were never set up");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// `shelbi -p demo docs <args>`, with `stdin` piped in (else none).
    fn docs(&self, args: &[&str], stdin: Option<&str>) -> Output {
        self.docs_env(args, stdin, &[])
    }

    fn docs_env(&self, args: &[&str], stdin: Option<&str>, env: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(BIN);
        self.env(&mut cmd);
        cmd.args(["-p", "demo", "docs"])
            .args(args)
            .envs(env.iter().copied())
            .current_dir(&self.root)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() });
        let mut child = cmd.spawn().unwrap();
        if let Some(text) = stdin {
            child.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
        }
        child.wait_with_output().unwrap()
    }

    /// [`Self::docs`], requiring success, answering stdout.
    fn ok(&self, args: &[&str]) -> String {
        self.ok_in(args, None)
    }

    fn ok_in(&self, args: &[&str], stdin: Option<&str>) -> String {
        let out = self.docs(args, stdin);
        assert!(
            out.status.success(),
            "docs {args:?}: exit {:?}\nstdout: {}\nstderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        let mut args = args.to_vec();
        args.extend(["--format", "json"]);
        let out = self.ok(&args);
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("docs {args:?} isn't JSON ({e}): {out}"))
    }

    fn code(&self, args: &[&str]) -> i32 {
        self.docs(args, None).status.code().unwrap_or(-1)
    }

    fn docs_file(&self, rel: &str) -> String {
        std::fs::read_to_string(self.home.join("projects/demo/docs").join(rel)).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(mut d) = self.daemon.take() {
            // Our own child, never a pid read from anywhere else.
            let _ = d.kill();
            let _ = d.wait();
        }
        let _ = std::fs::remove_dir_all(self.home.parent().unwrap());
        let _ = std::fs::remove_file(&self.hub_sock);
        let _ = std::fs::remove_file(&self.control_sock);
    }
}

/// `shelbi docs attach`: the file beside the document, shown where it was asked
/// for, committed with it, and still shown wherever the document goes. A file
/// it can't take changes nothing.
#[test]
fn an_attached_image_stays_with_its_document() {
    let mut fx = Fixture::new("img");
    fx.start_daemon_with_docs();
    fx.ok(&["new", "Research/", "--title", "Remote design", "--content", "## Screens\n\nTwo of them.\n\n## Notes\n\nNone."]);
    let doc = "Research/remote-design.md";
    let before = fx.docs_file(doc);
    std::fs::write(fx.root.join("needs-you.png"), b"\x89PNG\r\n\x1a\none").unwrap();
    std::fs::write(fx.root.join("fake.png"), "not a picture").unwrap();
    std::fs::File::create(fx.root.join("big.png")).unwrap().set_len(11 * 1024 * 1024).unwrap();

    for (args, code, said) in [
        (&["attach", doc, "gone.png"][..], 2, "there's no file at gone.png"),
        (&["attach", doc, "fake.png"], 3, "fake.png isn't an image the docs can show (PNG, JPEG, GIF, WebP or SVG)"),
        (&["attach", doc, "big.png"], 3, "big.png is 11.0 MB; an image in the docs can be at most 10.0 MB"),
        (&["attach", doc, "."], 3, ". isn't a file"),
        (&["attach", doc, "needs-you.png", "--section", "## Gone"], 2, "not found: section `## Gone`"),
        (&["attach", "Research/gone.md", "needs-you.png"], 2, "not found: Research/gone.md"),
        (&["attach", "Research", "needs-you.png"], 3, "`Research` is a folder"),
    ] {
        let out = fx.docs(args, None);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!((out.status.code(), stderr.trim()), (Some(code), format!("shelbi docs: {said}").as_str()), "{args:?}");
    }
    assert_eq!(fx.docs_file(doc), before);
    assert!(!fx.home.join("projects/demo/docs/Research/images").exists());

    assert_eq!(
        fx.ok(&["attach", doc, "needs-you.png", "--alt", "Needs You, dark"]),
        "Attached Research/images/needs-you.png to Research/remote-design.md\n"
    );
    std::fs::write(fx.root.join("needs-you.png"), b"\x89PNG\r\n\x1a\ntwo").unwrap();
    let json = fx.json(&["attach", doc, "needs-you.png", "--section", "## Screens"]);
    assert_eq!(
        json,
        serde_json::json!({
            "ok": true, "attached": "Research/images/needs-you-2.png", "path": doc, "markdown": "![needs-you](images/needs-you-2.png)"
        })
    );
    assert_eq!(
        fx.docs_file(doc),
        "# Remote design\n\n## Screens\n\nTwo of them.\n\n![needs-you](images/needs-you-2.png)\n\n## Notes\n\nNone.\n\n\
         ![Needs You, dark](images/needs-you.png)\n"
    );
    assert_eq!(fx.ok(&["ls", "Research"]), "remote-design.md\n");

    // Renamed by a new title, then moved: both still show.
    fx.ok(&["write", doc, "--title", "Far away", "--content", &fx.docs_file(doc)]);
    fx.ok(&["mv", "Research/far-away.md", "Archive/2026/far-away.md"]);
    assert!(fx.docs_file("Archive/2026/far-away.md").contains("![Needs You, dark](images/needs-you.png)"));
    assert_eq!(fx.json(&["sync", "now"])["state"], "synced");
    let pushed = fx.git(&fx.root.join("origin.git"), &["ls-tree", "-r", "--name-only", "docs/planning"]);
    let images: Vec<&str> = pushed.lines().filter(|l| l.ends_with(".png")).collect();
    assert_eq!(images, ["Archive/2026/images/needs-you-2.png", "Archive/2026/images/needs-you.png"]);

    fx.ok(&["rm", "Archive/2026/far-away.md"]);
    assert!(!fx.home.join("projects/demo/docs/Archive/2026/images").exists());
    assert!(fx.ok(&["attach", "--help"]).contains("The docs can be public"));
}

#[test]
fn every_docs_command_works_through_the_hub() {
    let mut fx = Fixture::new("all");
    fx.start_daemon_with_docs();

    // sync status: set up, manual, on the default orphan branch.
    let status = fx.json(&["sync", "status"]);
    assert_eq!((status["set_up"].as_bool(), status["branch"].as_str()), (Some(true), Some("docs/planning")));
    assert!(fx.ok(&["sync"]).contains("(manual)"));

    // new: a document named after its title (content after it), one from
    // stdin titled after its file name, and a folder with a description.
    assert_eq!(
        fx.ok(&["new", "Plans/", "--title", "The Plan", "--content", "## Goals\n\n- [ ] Ship it\n- [ ] Tell people\n\n## Notes\n\nNone yet."]),
        "Created document: Plans/the-plan.md\n"
    );
    assert_eq!(fx.docs_file("Plans/the-plan.md"), "# The Plan\n\n## Goals\n\n- [ ] Ship it\n- [ ] Tell people\n\n## Notes\n\nNone yet.\n");
    fx.ok_in(&["new", "Plans/piped.md"], Some("Piped body."));
    assert_eq!(fx.docs_file("Plans/piped.md"), "# Piped\n\nPiped body.\n");
    assert_eq!(fx.ok(&["new", "Research", "--content", "Background reading"]), "Created folder: Research\n");
    assert!(fx.docs_file("Research/.contextstore/settings.yml").contains("Background reading"));
    let created = fx.json(&["new", "Research/r.md"]);
    assert_eq!(created["ok"], true);
    assert_eq!(fx.code(&["new", "Research/r.md"]), 3, "an existing document is invalid");

    // read: whole, one section, head/tail, JSON.
    assert!(fx.ok(&["read", "Plans/the-plan.md"]).starts_with("# The Plan\n"));
    assert_eq!(fx.ok(&["read", "Plans/the-plan.md", "--section", "## Notes"]), "## Notes\n\nNone yet.\n");
    assert_eq!(fx.ok(&["read", "Plans/the-plan.md", "--head", "1"]), "# The Plan\n");
    assert_eq!(fx.ok(&["read", "Plans/the-plan.md", "--tail", "1"]), "None yet.\n");
    let read = fx.json(&["read", "Plans/the-plan.md"]);
    assert_eq!((read["title"].as_str(), read["path"].as_str()), (Some("The Plan"), Some("Plans/the-plan.md")));

    // Frontmatter for the section commands to keep.
    fx.ok(&["write", "Plans/the-plan.md", "--content", "---\nstatus: draft\n---\n# The Plan\n\n## Goals\n\n- [ ] Ship it\n- [ ] Tell people\n\n## Notes\n\nNone yet.\n"]);

    // write a section, append/prepend to a section and to the document: the
    // frontmatter and the H1 stay put.
    fx.ok(&["write", "Plans/the-plan.md", "--section", "## Notes", "--content", "Rewritten."]);
    fx.ok(&["append", "Plans/the-plan.md", "--section", "## Goals", "--content", "- [x] Plan it"]);
    fx.ok(&["prepend", "Plans/the-plan.md", "--section", "## Notes", "--content", "First note."]);
    fx.ok_in(&["append", "Plans/the-plan.md"], Some("## Later\n\nAt the end."));
    fx.ok(&["prepend", "Plans/the-plan.md", "--content", "> Summary."]);
    let text = fx.docs_file("Plans/the-plan.md");
    assert!(text.starts_with("---\nstatus: draft\n---\n\n# The Plan\n\n> Summary.\n\n## Goals"), "{text}");
    assert!(text.contains("- [ ] Tell people\n- [x] Plan it\n\n## Notes"), "{text}");
    assert!(text.contains("## Notes\n\nFirst note.\n\nRewritten.\n"), "{text}");
    assert!(text.ends_with("At the end.\n"), "{text}");

    // rm a section keeps the rest (frontmatter and H1 included).
    fx.ok(&["rm", "Plans/the-plan.md", "--section", "## Later"]);
    let text = fx.docs_file("Plans/the-plan.md");
    assert!(!text.contains("At the end.") && text.starts_with("---\nstatus: draft\n---\n") && text.contains("# The Plan"), "{text}");

    // write the whole document without an H1 or frontmatter: both kept.
    fx.ok(&["write", "Plans/piped.md", "--content", "Replaced."]);
    assert_eq!(fx.docs_file("Plans/piped.md"), "# Piped\n\nReplaced.\n");
    // A new title renames the file, and the answer says so; the old path
    // names the new one.
    let renamed = fx.ok(&["write", "Plans/piped.md", "--content", "Again.", "--title", "Renamed"]);
    assert!(renamed.contains("Plans/renamed.md") && renamed.contains("Renamed from Plans/piped.md"), "{renamed}");
    assert_eq!(fx.docs_file("Plans/renamed.md"), "# Renamed\n\nAgain.\n");
    assert!(!fx.home.join("projects/demo/docs/Plans/piped.md").exists());
    let old = fx.docs(&["read", "Plans/piped.md"], None);
    assert_eq!(old.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&old.stderr).contains("Plans/renamed.md"), "{}", String::from_utf8_lossy(&old.stderr));
    let old = fx.docs(&["read", "Plans/piped.md", "--agent"], None);
    let err: serde_json::Value = serde_json::from_slice(&old.stderr).unwrap();
    assert_eq!(err["error"]["moved_to"], "Plans/renamed.md");

    // tasks, check, uncheck.
    assert_eq!(fx.ok(&["tasks", "Plans/the-plan.md", "--pending"]), "[ ] Ship it\n[ ] Tell people\n");
    fx.ok(&["check", "Plans/the-plan.md", "ship"]);
    fx.ok(&["uncheck", "Plans/the-plan.md", "Plan it", "--section", "## Goals"]);
    assert_eq!(fx.ok(&["tasks", "Plans/the-plan.md"]), "[x] Ship it\n[ ] Tell people\n[ ] Plan it\n");
    assert_eq!(fx.ok(&["tasks", "Plans/", "--pending"]), "Plans/the-plan.md: [ ] Tell people\nPlans/the-plan.md: [ ] Plan it\n");
    let tasks = fx.json(&["tasks", "Plans/the-plan.md"]);
    assert_eq!(tasks[0]["checked"], true);
    assert_eq!(fx.code(&["check", "Plans/the-plan.md", "nothing like it"]), 2);
    assert_eq!(fx.code(&["check", "Plans/the-plan.md", "t"]), 3, "more than one task matches");

    // ls: folders then documents, stats, a document's headings, JSON.
    let root = fx.ok(&["ls"]);
    assert!(root.contains("Plans/\n") && root.contains("Research/\n") && root.contains("README.md\n"), "{root}");
    assert_eq!(fx.ok(&["ls", "Plans"]), "renamed.md\nthe-plan.md\n");
    let stats = fx.ok(&["ls", "Plans", "--stats"]);
    assert!(stats.contains("lines") && stats.contains("2 documents"), "{stats}");
    assert_eq!(fx.ok(&["ls", "Plans/the-plan.md"]), "# The Plan\n## Goals\n## Notes\n");
    assert!(fx.ok(&["ls", "Plans/the-plan.md", "--stats"]).contains("## Goals"));
    let ls = fx.json(&["ls", "Plans", "--stats"]);
    assert_eq!(ls[0]["type"], "document");
    assert!(ls[0]["words"].as_u64().unwrap() > 0);

    // tree.
    let tree = fx.ok(&["tree", "--documents"]);
    assert!(tree.contains("├── Plans/") && tree.contains("│   ├── renamed.md") && tree.contains("README.md"), "{tree}");
    assert!(!fx.ok(&["tree"]).contains("README.md"));
    assert!(!fx.ok(&["tree", "--documents", "-L", "1"]).contains("renamed.md"));
    let tree = fx.json(&["tree", "Plans", "--documents"]);
    assert_eq!(tree[0]["kind"], "Document");

    // cat.
    let cat = fx.ok(&["cat", "Plans/", "--headers"]);
    assert!(cat.starts_with("--- Plans/renamed.md ---\n\n# Renamed") && cat.contains("--- Plans/the-plan.md ---"), "{cat}");
    let cat = fx.json(&["cat", "Plans/renamed.md", "Research/r.md"]);
    assert_eq!(cat.as_array().unwrap().len(), 2);

    // search.
    let line = fx.docs_file("Plans/the-plan.md").lines().position(|l| l == "Rewritten.").unwrap() + 1;
    let hit = format!("Plans/the-plan.md:{line}: Rewritten.\n");
    assert_eq!(fx.ok(&["search", "rewritten"]), hit);
    assert_eq!(fx.ok(&["search", "R[a-z]+en\\.", "--regex", "--folder", "Plans"]), hit);
    assert_eq!(fx.ok(&["search", "Again", "--document", "Plans/the-plan.md"]), "");
    let found = fx.json(&["search", "again"]);
    assert_eq!(found[0]["path"], "Plans/renamed.md");
    assert_eq!(fx.code(&["search", "(", "--regex"]), 3);

    // mv, cp, rm.
    assert_eq!(fx.ok(&["mv", "Plans/renamed.md", "Research/"]), "Moved Plans/renamed.md → Research\n");
    fx.ok(&["cp", "Research/renamed.md", "Plans/copy.md"]);
    assert_eq!(fx.docs_file("Plans/copy.md"), "# Renamed\n\nAgain.\n");
    fx.ok(&["rm", "Plans/copy.md"]);
    assert!(!fx.home.join("projects/demo/docs/Plans/copy.md").exists());
    assert_eq!(fx.code(&["rm", "Plans/copy.md"]), 2);

    // edit, through an "editor" that rewrites the file.
    let editor = fx.root.join("editor.sh");
    std::fs::write(&editor, "#!/bin/sh\nprintf '# Edited\\n\\nBy the editor.\\n' > \"$1\"\n").unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&editor, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    // Windows runs no `#!` script by path: a batch file hands it to Git's `sh`.
    #[cfg(not(unix))]
    let editor = {
        let wrapper = fx.root.join("editor.cmd");
        let sh = shelbi_core::platform::posix_shell();
        std::fs::write(&wrapper, format!("@\"{}\" \"{}\" %*\r\n", sh.display(), editor.display())).unwrap();
        wrapper
    };
    let out = fx.docs_env(&["edit", "Research/r.md"], None, &[("EDITOR", editor.to_str().unwrap())]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(fx.docs_file("Research/edited.md"), "# Edited\n\nBy the editor.\n");

    // open: announced (no app launched here); a missing path is not found.
    assert!(fx.ok(&["open", "Plans/the-plan.md", "--no-launch"]).contains("Plans/the-plan.md"));
    assert_eq!(fx.code(&["open", "Nope.md", "--no-launch"]), 2);

    // diff: the uncommitted change (manual sync), new files included.
    let diff = fx.ok(&["diff"]);
    assert!(diff.contains("Plans/the-plan.md") && diff.contains("+Rewritten."), "{diff}");
    let one = fx.ok(&["diff", "Research/edited.md"]);
    assert!(one.contains("+By the editor.") && !one.contains("plan.md"), "{one}");
    assert!(fx.json(&["diff"])["diff"].as_str().unwrap().contains("Rewritten."));

    // sync now commits and pushes; log shows it; diff is empty after.
    let synced = fx.json(&["sync", "now"]);
    assert_eq!(synced["state"], "synced", "{synced}");
    assert_eq!(fx.ok(&["diff"]), "");
    let log = fx.ok(&["log"]);
    assert!(log.lines().count() >= 2, "{log}");
    let commits = fx.json(&["log", "Plans/the-plan.md", "-n", "1"]);
    assert_eq!(commits.as_array().unwrap().len(), 1);
    assert!(commits[0]["paths"].as_array().unwrap().iter().any(|p| p == "Plans/the-plan.md"), "{commits}");
    let pushed = fx.git(&fx.root.join("origin.git"), &["show", "docs/planning:Plans/the-plan.md"]);
    assert!(pushed.contains("Rewritten."), "{pushed}");

    // A new title keeps the document's history, and the links to it.
    fx.ok(&["new", "Notes.md", "--content", "See [the plan](Plans/the-plan.md)."]);
    fx.ok(&["sync", "now"]);
    let json = fx.json(&["write", "Plans/the-plan.md", "--title", "The Road Ahead", "--content", "Shorter."]);
    assert_eq!((json["path"].as_str(), json["renamed_from"].as_str()), (Some("Plans/the-road-ahead.md"), Some("Plans/the-plan.md")), "{json}");
    assert_eq!(fx.docs_file("Notes.md"), "# Notes\n\nSee [the plan](Plans/the-road-ahead.md).\n");
    fx.ok(&["sync", "now"]);
    let log = fx.json(&["log", "Plans/the-road-ahead.md"]);
    assert!(log.as_array().unwrap().len() >= 3, "the history from before the rename is there: {log}");

    // Made under a name that isn't its title's: saved under the title's, and
    // both outputs say so. A name in use gets a free one.
    let made = fx.ok(&["new", "Plans/api.md", "--title", "API design"]);
    assert!(made.starts_with("Created document: Plans/api-design.md\n") && made.contains("Not Plans/api.md"), "{made}");
    let made = fx.json(&["new", "Plans/", "--title", "API design"]);
    assert_eq!((made["path"].as_str(), made["ok"].as_bool()), (Some("Plans/api-design-1.md"), Some(true)), "{made}");
    assert_eq!(fx.docs_file("Plans/api-design.md"), "# API design\n");

    // pause / resume.
    assert_eq!(fx.json(&["sync", "pause"])["paused"], true);
    assert_eq!(fx.json(&["sync", "resume"])["paused"], false);

    // Exit codes: a missing document is 2 (text and JSON), bad arguments 3.
    let missing = fx.docs(&["read", "Plans/nope.md", "--agent"], None);
    assert_eq!(missing.status.code(), Some(2));
    let err: serde_json::Value = serde_json::from_slice(&missing.stderr).unwrap();
    assert_eq!(err["error"]["kind"], "not_found");
    assert_eq!(fx.code(&["read", "Plans/the-road-ahead.md", "--section", "## Missing"]), 2);
    assert_eq!(fx.code(&["read"]), 3);
    assert_eq!(fx.code(&["frobnicate"]), 3);
    assert_eq!(fx.code(&["write", "Plans/the-road-ahead.md"]), 3, "no content");
    assert_eq!(fx.code(&["write", "Plans/nope.md", "--content", "x"]), 2);
    assert_eq!(fx.code(&["read", "../outside.md"]), 3);

    // `shelbi wiki`, the command's old name, is a hidden alias: it reads and
    // writes the same documents, keeps the bad-command-line exit code, and
    // stays out of `shelbi --help`.
    let legacy = |args: &[&str]| {
        let mut cmd = Command::new(BIN);
        fx.env(&mut cmd);
        cmd.args(["-p", "demo", "wiki"]).args(args).current_dir(&fx.root).stdin(Stdio::null());
        cmd.output().unwrap()
    };
    assert!(legacy(&["new", "Plans/legacy.md", "--content", "Old habits."]).status.success());
    assert_eq!(fx.docs_file("Plans/legacy.md"), "# Legacy\n\nOld habits.\n");
    let read = legacy(&["read", "Plans/legacy.md", "--head", "1"]);
    assert!(read.status.success(), "{}", String::from_utf8_lossy(&read.stderr));
    assert_eq!(String::from_utf8_lossy(&read.stdout), "# Legacy\n");
    assert_eq!(fx.ok(&["read", "Plans/legacy.md", "--tail", "1"]), "Old habits.\n", "the same document");
    assert_eq!(legacy(&["frobnicate"]).status.code(), Some(3));
    let mut help = Command::new(BIN);
    fx.env(&mut help);
    let help = help.arg("--help").output().unwrap();
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(help.contains("docs") && !help.contains("wiki"), "{help}");
}

#[test]
fn init_writes_the_block_and_the_hub_sets_the_docs_up() {
    let mut fx = Fixture::new("init");
    // A project with no docs yet: no block.
    let yaml = fx.home.join("projects/demo.yaml");
    let text = std::fs::read_to_string(&yaml).unwrap();
    std::fs::write(&yaml, text.replace("docs:\n  source: branch\n  sync: manual\n", "")).unwrap();
    fx.start_daemon();
    assert_eq!(fx.json(&["sync", "status"])["set_up"].as_bool(), Some(false));
    assert!(fx.ok(&["sync"]).contains("`shelbi docs init` sets them up"));

    // A bad path is refused (3) before anything is written.
    assert_eq!(fx.code(&["init", "--source", "folder", "--path", "../out"]), 3);
    assert!(!std::fs::read_to_string(&yaml).unwrap().contains("docs:"));

    let out = fx.ok(&["init", "--branch", "team-docs"]);
    assert!(out.starts_with("The docs are set up on the orphan branch team-docs."), "{out}");
    let text = std::fs::read_to_string(&yaml).unwrap();
    assert!(text.contains("docs:\n  source: branch\n  branch: team-docs\n  sync: auto\n"), "{text}");
    assert!(fx.docs_file(".contextstore/settings.yml").contains("name:"), "the starter space is there");
    let status = fx.json(&["sync", "status"]);
    assert_eq!((status["set_up"].as_bool(), status["branch"].as_str()), (Some(true), Some("team-docs")));
    // The orphan branch reaches origin on the first sync.
    fx.ok(&["sync", "now"]);
    let origin = fx.root.join("origin.git");
    let heads = fx.git(&origin, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]);
    assert!(heads.lines().any(|h| h == "team-docs"), "{heads}");

    // Again: already set up, nothing rewritten.
    let out = fx.ok(&["init"]);
    assert!(out.starts_with("The docs were already set up on the orphan branch team-docs."), "{out}");
}

/// `source: state` for a project whose folder is no git repository: the docs
/// are set up and edited, with no history and no sync.
#[test]
fn state_docs_need_no_repo_and_have_no_history_or_sync() {
    let mut fx = Fixture::new("state");
    let yaml = fx.home.join("projects/demo.yaml");
    let plain = fx.root.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let text = std::fs::read_to_string(&yaml).unwrap();
    let text = text
        .replace("docs:\n  source: branch\n  sync: manual\n", "")
        .replace(&*fx.root.join("hub").to_string_lossy(), &plain.to_string_lossy());
    std::fs::write(&yaml, text).unwrap();
    fx.start_daemon();

    assert_eq!(fx.code(&["init", "--source", "state", "--branch", "x"]), 3);
    let out = fx.ok(&["init", "--source", "state"]);
    assert!(out.starts_with("The docs are set up in Shelbi's project state folder."), "{out}");
    assert!(std::fs::read_to_string(&yaml).unwrap().contains("docs:\n  source: state\n"));
    let dir = fx.home.join("projects/demo/docs-state");
    assert!(dir.join("README.md").is_file() && !dir.join(".git").exists());

    fx.ok(&["new", "Plans/", "--title", "Auth", "--content", "Short-lived tokens."]);
    assert!(std::fs::read_to_string(dir.join("Plans/auth.md")).unwrap().contains("Short-lived tokens."));
    assert!(fx.ok(&["search", "tokens"]).contains("Plans/auth.md"));
    let status = fx.ok(&["sync"]);
    assert!(status.contains("no history or sync") && !status.contains("Status:"), "{status}");
    for refused in [&["log"][..], &["diff"], &["sync", "now"], &["sync", "pause"]] {
        assert_eq!(fx.code(refused), 3, "{refused:?}");
    }
    assert!(!plain.join(".git").exists());
}

mod common;
use common::tmp_dir;

/// The hub as the desktop app starts it on macOS: from a thread that blocks
/// SIGTERM. Its git reaches an origin with no docs branch over an `ssh` that
/// exits only when told to, so with the mask passed on the setup would hang;
/// and the hub itself still stops when asked.
#[cfg(unix)]
#[test]
fn a_hub_started_with_sigterm_blocked_sets_the_docs_up_and_stops_when_asked() {
    let mut fx = Fixture::new("mask");
    let ssh = fx.root.join("ssh.sh");
    std::fs::write(&ssh, "for far; do :; done\nexec sh -c \"$far\"\n").unwrap();
    let url = format!("ssh://stand-in{}", fx.root.join("origin.git").display());
    fx.git(&fx.root.join("hub"), &["remote", "set-url", "origin", &url]);
    let config = format!(
        "{}[core]\n\tsshCommand = sh '{}'\n[ssh]\n\tvariant = ssh\n",
        std::fs::read_to_string(&fx.gitconfig).unwrap(),
        ssh.display()
    );
    std::fs::write(&fx.gitconfig, config).unwrap();

    let mut fx = std::thread::spawn(move || {
        // SAFETY: plain mask calls on this thread, which ends here.
        unsafe {
            let mut term: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut term);
            libc::sigaddset(&mut term, libc::SIGTERM);
            libc::pthread_sigmask(libc::SIG_BLOCK, &term, std::ptr::null_mut());
        }
        fx.start_daemon_with_docs();
        fx
    })
    .join()
    .unwrap();
    assert_eq!(fx.json(&["sync", "now"])["state"], "synced");
    assert!(fx.git(&fx.root.join("origin.git"), &["branch", "--list"]).contains("docs/planning"));

    let hub = fx.daemon.as_mut().unwrap();
    // SAFETY: our own child, not yet reaped.
    unsafe { libc::kill(hub.id() as libc::pid_t, libc::SIGTERM) };
    let start = Instant::now();
    while hub.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < Duration::from_secs(15), "the hub never heard SIGTERM");
        std::thread::sleep(Duration::from_millis(50));
    }
}
