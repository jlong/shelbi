//! `shelbi docs` from a worker on another machine (`remote-docs-hub`), over the
//! two machines of [`two_machines`].

#![cfg(unix)]

mod two_machines;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use two_machines::{ok, text, Forward, Machines};

/// The hub's docs: the default orphan branch, with nothing syncing behind the
/// test's back.
const BLOCK: &str = "docs:\n  source: branch\n  sync: manual\n";

/// Two machines, the hub's repo with an origin to sync with. `block` is the
/// hub's `docs:` setting.
fn machines(tag: &str, registered: bool, block: &str) -> Machines {
    let m = Machines::new(tag, registered);
    std::fs::write(
        m.root.join("hub/.gitconfig"),
        "[user]\n\tname = Test\n\temail = test@example.invalid\n[init]\n\tdefaultBranch = main\n[commit]\n\tgpgsign = false\n",
    )
    .unwrap();
    git(&m, &m.root, &["init", "-q", "--bare", "origin.git"]);
    let work = m.root.join("work");
    git(&m, &work, &["init", "-q"]);
    git(&m, &work, &["remote", "add", "origin", m.root.join("origin.git").to_str().unwrap()]);
    std::fs::write(work.join("main.txt"), "code\n").unwrap();
    git(&m, &work, &["add", "-A"]);
    git(&m, &work, &["commit", "-q", "-m", "init"]);
    git(&m, &work, &["push", "-q", "origin", "main"]);
    let yaml = hub_yaml(&m);
    // The hub keeps the docs beside its own checkout.
    let local = format!("machines:\n  - {{ name: local, kind: local, work_dir: {} }}\n", work.display());
    let config = std::fs::read_to_string(&yaml).unwrap().replace("machines:\n", &local);
    std::fs::write(&yaml, config + block).unwrap();
    m
}

fn git(m: &Machines, dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", m.root.join("hub/.gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    ok(&out)
}

fn hub_yaml(m: &Machines) -> PathBuf {
    m.root.join("hub/projects/demo.yaml")
}

/// `shelbi docs <args>` in the worker's session.
fn docs(m: &Machines, args: &[&str]) -> Output {
    m.worker(&[&["docs"], args].concat()).output().unwrap()
}

/// The same, with `stdin` piped in.
fn docs_in(m: &Machines, args: &[&str], stdin: &str) -> Output {
    let mut child = m
        .worker(&[&["docs"], args].concat())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

/// What a person on the hub's machine reads.
fn on_hub(m: &Machines, args: &[&str]) -> String {
    ok(&m.on_hub(&[&["-p", "demo", "docs"], args].concat()).output().unwrap())
}

/// Every file under `dir`, with what is in it.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap()) {
            match entry.file_type().unwrap().is_dir() {
                true => dirs.push(entry.path()),
                false => drop(found.insert(entry.path(), std::fs::read(entry.path()).unwrap_or_default())),
            }
        }
    }
    found
}

/// The worker's machine started no daemon, and its project, if it has one, is as
/// it was.
fn assert_far_untouched(m: &Machines, projects: &BTreeMap<PathBuf, Vec<u8>>) {
    let far = m.root.join("far");
    assert_eq!(&files(&m.root.join("far/projects")), projects, "the worker's machine has docs or settings of its own");
    for left in ["hub.sock", "control.sock", "shelbi.pid"] {
        assert!(!far.join(left).exists(), "a daemon was started on the worker's machine: {left}");
    }
}

/// Every kind of command, on the hub's docs.
fn works_on_the_hubs_docs(tag: &str, registered: bool, forward: Forward) {
    let m = machines(tag, registered, BLOCK).over(forward).with_daemon();
    let far = files(&m.root.join("far/projects"));
    on_hub(&m, &["new", "Plans/", "--title", "The Plan", "--content", "## Goals\n\n- [ ] Ship it"]);

    // Reads.
    assert_eq!(ok(&docs(&m, &["read", "Plans/the-plan.md"])), "# The Plan\n\n## Goals\n\n- [ ] Ship it\n");
    assert_eq!(ok(&docs(&m, &["search", "ship"])), "Plans/the-plan.md:5: - [ ] Ship it\n");
    assert_eq!(ok(&docs(&m, &["ls", "Plans"])), "the-plan.md\n");
    assert!(ok(&docs(&m, &["tree", "--documents"])).contains("the-plan.md"));
    assert_eq!(ok(&docs(&m, &["tasks", "Plans/the-plan.md"])), "[ ] Ship it\n");

    // Writes, read back on the hub.
    ok(&docs(&m, &["append", "Plans/the-plan.md", "--section", "## Goals", "--content", "- [ ] As built"]));
    ok(&docs(&m, &["check", "Plans/the-plan.md", "ship"]));
    assert_eq!(on_hub(&m, &["tasks", "Plans/the-plan.md"]), "[x] Ship it\n[ ] As built\n");
    // A document longer than the hub reads as one line, with what a line can't
    // hold as it is.
    let long = format!("naïve \"quoted\"\n{}", "0123456789 abcdef\n".repeat(8_000));
    ok(&docs_in(&m, &["new", "Plans/long.md", "--title", "Long"], &long));
    assert_eq!(on_hub(&m, &["read", "Plans/long.md"]), format!("# Long\n\n{long}"));
    assert_eq!(ok(&docs(&m, &["read", "Plans/long.md"])), format!("# Long\n\n{long}"));
    let editor = m.root.join("bin/editor");
    shelbi_state::test_support::write_executable(&editor, "#!/bin/sh\nprintf '# Edited\\n' > \"$1\"\n");
    ok(&m.worker(&["docs", "edit", "Plans/long.md"]).env("EDITOR", &editor).output().unwrap());
    // The new title renamed it on the hub, and the far side hears where to.
    assert_eq!(on_hub(&m, &["read", "Plans/edited.md"]), "# Edited\n");
    let old = docs(&m, &["read", "Plans/long.md"]);
    assert_eq!(old.status.code(), Some(2));
    assert!(text(&old.stderr).contains("Plans/edited.md"), "{}", text(&old.stderr));

    // A picture on this machine goes to the hub whole, up to the largest a
    // document takes.
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.resize(10 * 1024 * 1024, 0xa7);
    let shot = m.root.join("Needs You.png");
    std::fs::write(&shot, &png).unwrap();
    let attached = docs(&m, &["attach", "Plans/the-plan.md", shot.to_str().unwrap(), "--section", "## Goals"]);
    assert_eq!(ok(&attached), "Attached Plans/images/Needs-You.png to Plans/the-plan.md\n");
    assert!(on_hub(&m, &["read", "Plans/the-plan.md"]).ends_with("As built\n\n![Needs You](images/Needs-You.png)\n"));
    let stored = std::fs::read(m.root.join("hub/projects/demo/docs/Plans/images/Needs-You.png")).unwrap();
    assert!(stored == png, "the image came through changed");
    let missing = docs(&m, &["attach", "Plans/the-plan.md", "gone.png"]);
    assert_eq!(missing.status.code(), Some(2), "{}", text(&missing.stderr));

    // The hub commits and syncs them.
    let status: serde_json::Value = serde_json::from_str(&ok(&docs(&m, &["sync", "now", "--agent"]))).unwrap();
    assert_eq!(status["state"], "synced", "{status}");
    let origin = m.root.join("origin.git");
    assert!(git(&m, &origin, &["show", "docs/planning:Plans/the-plan.md"]).contains("- [ ] As built"));
    let size = git(&m, &origin, &["cat-file", "-s", "docs/planning:Plans/images/Needs-You.png"]);
    assert_eq!(size.trim(), png.len().to_string());
    assert!(ok(&docs(&m, &["log", "Plans/the-plan.md"])).contains("Test"));

    // Failures keep their exit codes.
    let missing = docs(&m, &["read", "Plans/none.md"]);
    assert_eq!(missing.status.code(), Some(2), "{}", text(&missing.stderr));
    assert_eq!(docs(&m, &["new", "Plans/the-plan.md"]).status.code(), Some(3));

    assert_far_untouched(&m, &far);
}

/// The devbox case: the worker's machine has no project of that name.
#[test]
fn a_remote_worker_reads_and_writes_the_hubs_docs() {
    works_on_the_hubs_docs("dnone", false, Forward::Unix);
}

/// The mac2 case: the worker's machine has a project of that name, with no docs.
#[test]
fn a_project_registered_on_the_workers_machine_never_answers_for_the_hubs_docs() {
    works_on_the_hubs_docs("dsame", true, Forward::Unix);
}

/// Over a loopback port, as on a machine reached over Tailscale SSH.
#[test]
fn a_remote_worker_over_a_tcp_forward_reads_and_writes_the_hubs_docs() {
    works_on_the_hubs_docs("dtcp", false, Forward::Tcp);
}

/// Where the docs live is settled on the hub, and a session has no say in
/// another project's.
#[test]
fn setting_up_the_docs_is_not_a_remote_workers() {
    let m = machines("dinit", true, "").with_daemon();
    let far = files(&m.root.join("far/projects"));
    let before = std::fs::read_to_string(hub_yaml(&m)).unwrap();
    for args in [&["init", "--branch", "docs/elsewhere"][..], &["init"]] {
        let out = docs(&m, args);
        assert_eq!(out.status.code(), Some(3), "{}", text(&out.stderr));
        assert!(text(&out.stderr).contains("Run `shelbi docs init` on the hub's machine"), "{}", text(&out.stderr));
    }
    assert_eq!(std::fs::read_to_string(hub_yaml(&m)).unwrap(), before);

    on_hub(&m, &["init"]);
    ok(&docs(&m, &["new", "a.md"]));
    assert_eq!(on_hub(&m, &["read", "a.md"]), "# A\n");
    ok(&docs(&m, &["open", "a.md", "--no-launch"]));
    let launched = docs(&m, &["open", "a.md"]);
    assert_eq!(launched.status.code(), Some(3));
    assert!(text(&launched.stderr).contains("can't start the desktop app"), "{}", text(&launched.stderr));
    assert_far_untouched(&m, &far);

    let other = m.worker(&["-p", "other", "docs", "ls"]).output().unwrap();
    assert_eq!(other.status.code(), Some(1));
    let said = "this session belongs to project `demo`, so it can't use the docs of `other`";
    assert!(text(&other.stderr).contains(said), "{}", text(&other.stderr));
}

#[test]
fn with_the_hub_out_of_reach_every_docs_command_says_so_and_changes_nothing() {
    for registered in [false, true] {
        let m = Machines::new(if registered { "ddown1" } else { "ddown0" }, registered);
        let before = files(&m.root.join("far"));
        let shot = m.root.join("shot.png");
        std::fs::write(&shot, b"\x89PNG\r\n\x1a\n").unwrap();
        for args in [
            &["attach", "Plans/plan.md", shot.to_str().unwrap()][..],
            &["read", "Plans/plan.md"],
            &["search", "plan"],
            &["ls"],
            &["new", "Plans/new.md", "--content", "x"],
            &["append", "Plans/plan.md", "--content", "x"],
            &["check", "Plans/plan.md", "x"],
            &["edit", "Plans/plan.md"],
            &["sync", "status"],
            &["open", "--no-launch"],
            &["init"],
        ] {
            let out = docs(&m, args);
            let said = text(&out.stderr);
            assert_eq!(out.status.code(), Some(1), "{args:?}: {said}");
            assert!(said.contains("the hub can't be reached") && said.contains(m.landing.to_str().unwrap()), "{args:?}: {said}");
            assert!(!said.contains("docs init") && !said.contains("daemon"), "{args:?}: {said}");
        }
        assert_eq!(files(&m.root.join("far")), before, "something was written on the worker's machine");
    }
}
