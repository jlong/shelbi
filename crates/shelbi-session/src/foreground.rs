//! Which program the session's shell has in the foreground, for the pushed
//! `event-foreground`.
//!
//! The terminal says which process group holds it
//! ([`crate::procinfo::foreground_pgrp`], the lookup the live `cwd` answer
//! uses). While that is the session's own child, a shell at its prompt, no
//! program is in front. Otherwise it is the group's leader, or, once the
//! leader of a pipeline is gone (`ls | less`), another of the group's.
//!
//! Nothing tells a session when the group changes, so [`spawn_watcher`] looks
//! every [`TICK`] while a client that wants to know is attached. A program is
//! reported once two looks in a row see it: a prompt's own `git status`, or a
//! forked shell that is about to become `vim`, never is. The shell being back
//! is reported at the first look.
//!
//! On Windows a ConPTY has no foreground group, so no program is ever in
//! front there.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use shelbi_proto::ForegroundProgram;

use crate::procinfo;
use crate::session::Shared;

/// How often a watched session looks who holds its terminal.
const TICK: Duration = Duration::from_millis(100);

/// The longest name reported, in characters: what a process calls itself is
/// up to it.
const MAX_NAME: usize = 64;

/// What the session last said is in front, and what it is about to.
#[derive(Debug, Default)]
pub struct Watch {
    reported: Option<ForegroundProgram>,
    /// Seen at the last look, and not reported yet.
    candidate: Option<ForegroundProgram>,
}

impl Watch {
    /// Take in a look at the terminal. Whether what is reported changed.
    pub fn see(&mut self, seen: Option<ForegroundProgram>) -> bool {
        if seen == self.reported {
            self.candidate = None;
            return false;
        }
        if seen.is_some() && seen != self.candidate {
            self.candidate = seen;
            return false;
        }
        self.settle(seen)
    }

    /// Report `seen` without a second look: a client just attached, and is told
    /// what is in front now. Whether that changed what is reported.
    pub fn settle(&mut self, seen: Option<ForegroundProgram>) -> bool {
        self.candidate = None;
        std::mem::replace(&mut self.reported, seen) != self.reported
    }

    /// What is in front, as reported.
    pub fn reported(&self) -> Option<&ForegroundProgram> {
        self.reported.as_ref()
    }
}

/// Look at the terminal every [`TICK`] while a client wants to know what is in
/// front, until the session winds down. Only this thread looks: reading
/// another process can block, and nothing else waits for it.
pub fn spawn_watcher(shared: Arc<Shared>) {
    std::thread::spawn(move || {
        let mut watch = Watch::default();
        while !shared.is_closed() {
            std::thread::sleep(TICK);
            if !shared.clients.wants_foreground() {
                continue;
            }
            let due = shared.clients.foreground_due();
            let seen = shared.live_dir.group_in_front().and_then(program_of_group);
            let changed = if due { watch.settle(seen) } else { watch.see(seen) };
            if due || changed {
                shared.clients.push_event_foreground(watch.reported(), changed);
            }
        }
    });
}

/// The program of process group `pgrp`: its leader's, else (the leader gone)
/// that of the oldest of its processes that can be read.
pub fn program_of_group(pgrp: i32) -> Option<ForegroundProgram> {
    program_of(pgrp).or_else(|| {
        let mut members = procinfo::group_members(pgrp);
        members.sort_unstable();
        members.into_iter().filter(|pid| *pid != pgrp).find_map(program_of)
    })
}

fn program_of(pid: i32) -> Option<ForegroundProgram> {
    name_program(procinfo::process_argv0(pid).as_deref(), procinfo::process_exe(pid).as_deref())
}

/// Name a program from what it was run as (its `argv[0]`) and its executable
/// file.
///
/// The name it was run by comes first: the file's own can be a version
/// (`.../claude/versions/2.1.5`), a variant (`vim.basic`) or every command at
/// once (`busybox`). A program can also write over its `argv[0]` (`npm run
/// dev`, `sshd: me@pts/0`), so one with a space in it names nothing.
fn name_program(argv0: Option<&str>, exe: Option<&Path>) -> Option<ForegroundProgram> {
    let exe = exe.and_then(Path::file_name).and_then(|name| tidy(&name.to_string_lossy()));
    // A login shell's starts with a dash.
    let ran = argv0
        .map(|a| a.strip_prefix('-').unwrap_or(a))
        .filter(|a| !a.contains(char::is_whitespace))
        .and_then(|a| a.rsplit('/').next())
        .and_then(tidy);
    Some(match (ran, exe) {
        // The same file, however it was typed on a file system that ignores
        // case: spelled as it is on disk.
        (Some(ran), Some(exe)) if ran.eq_ignore_ascii_case(&exe) => ForegroundProgram { name: exe, executable: None },
        (Some(name), executable) => ForegroundProgram { name, executable },
        (None, Some(name)) => ForegroundProgram { name, executable: None },
        (None, None) => return None,
    })
}

/// `name` without control characters, and no longer than [`MAX_NAME`]. `None`
/// when nothing is left.
fn tidy(name: &str) -> Option<String> {
    let name: String = name.chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(name: &str) -> Option<ForegroundProgram> {
        Some(ForegroundProgram { name: name.into(), executable: None })
    }

    fn named(argv0: &str, exe: &str) -> (String, Option<String>) {
        let exe = Some(exe).filter(|e| !e.is_empty()).map(Path::new);
        let p = name_program(Some(argv0), exe).unwrap();
        (p.name, p.executable)
    }

    #[test]
    fn a_program_is_named_without_its_path_or_arguments() {
        assert_eq!(named("vim", "/usr/bin/vim"), ("vim".into(), None));
        assert_eq!(named("ls", "/bin/ls"), ("ls".into(), None));
        assert_eq!(named("/opt/tools/MyTool", "/opt/tools/MyTool"), ("MyTool".into(), None));
        assert_eq!(named("./MyTool", ""), ("MyTool".into(), None));
        assert_eq!(named("-zsh", "/bin/zsh"), ("zsh".into(), None), "a login shell");
        assert_eq!(name_program(None, Some(Path::new("/usr/bin/top"))), program("top"));
        assert_eq!(name_program(None, None), None);
        assert_eq!(name_program(Some(""), None), None);
    }

    #[test]
    fn the_name_it_was_run_by_wins_over_its_files() {
        let both = |ran: &str, exe: &str| (ran.to_string(), Some(exe.to_string()));
        assert_eq!(named("vi", "/usr/bin/vim"), both("vi", "vim"));
        assert_eq!(named("vim", "/usr/bin/vim.basic"), both("vim", "vim.basic"));
        assert_eq!(named("claude", "/home/me/.local/share/claude/versions/2.1.5"), both("claude", "2.1.5"));
        assert_eq!(named("ls", "/bin/busybox"), both("ls", "busybox"));
    }

    #[test]
    fn a_title_written_over_argv_names_nothing() {
        assert_eq!(named("npm run dev", "/usr/local/bin/node"), ("node".into(), None));
        assert_eq!(named("sshd: me@pts/0", "/usr/sbin/sshd"), ("sshd".into(), None));
        assert_eq!(named("/Apps/My App/bin/MyTool", "/Apps/My App/bin/MyTool"), ("MyTool".into(), None));
    }

    #[test]
    fn a_name_is_spelled_as_its_file_is() {
        assert_eq!(named("mytool", "/opt/MyTool"), ("MyTool".into(), None));
    }

    #[test]
    fn a_name_is_kept_short_and_plain() {
        assert_eq!(named("a\u{1b}]0;b\u{7}", ""), ("a]0;b".into(), None));
        assert_eq!(named(&"x".repeat(500), "").0.len(), MAX_NAME);
    }

    #[test]
    fn a_program_is_reported_at_the_second_look_and_the_shell_at_the_first() {
        let mut w = Watch::default();
        assert!(!w.see(None));
        assert!(!w.see(program("vim")), "it may be a passing one");
        assert!(w.see(program("vim")));
        assert_eq!(w.reported(), program("vim").as_ref());
        assert!(!w.see(program("vim")));
        assert!(w.see(None), "the shell is back");
        assert_eq!(w.reported(), None);
    }

    #[test]
    fn a_passing_program_changes_nothing() {
        let mut w = Watch::default();
        for seen in ["zsh", "git", "starship"] {
            assert!(!w.see(program(seen)));
        }
        assert!(!w.see(None));
        // One look, the shell between, one look again: still passing.
        assert!(!w.see(program("git")));
        assert!(!w.see(None));
        assert!(!w.see(program("git")));
        assert_eq!(w.reported(), None);
    }

    #[test]
    fn one_program_after_another_is_reported_in_turn() {
        let mut w = Watch::default();
        w.settle(program("make"));
        assert!(!w.see(program("less")));
        assert_eq!(w.reported(), program("make").as_ref());
        assert!(w.see(program("less")));
        assert_eq!(w.reported(), program("less").as_ref());
        assert!(!w.settle(program("less")));
        assert!(w.settle(None));
    }
}
