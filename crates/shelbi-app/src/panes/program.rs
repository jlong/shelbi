//! What a shell pane's header and its tab say about the program in front of
//! the shell: its name, and the icon beside it.
//!
//! The session says which program that is, by the names of its files
//! ([`shelbi_proto::ForegroundProgram`], resolved on the machine the shell
//! runs on). [`Program::shown`] turns that into what is shown, the same on
//! every surface: a program in [`KNOWN`] by the name its maintainers publish,
//! any other by its own, as it is spelled.
//!
//! The icons are glyphs of Symbols Nerd Font Mono v3.4.0, which the desktop
//! bundles. A program without one that is recognizable at 14 points keeps the
//! shell's icon.

use shelbi_core::RunnerKind;
use shelbi_proto::ForegroundProgram;

use crate::settings::agents::runner_label;

/// A program as a shell pane and its tab show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub name: String,
    /// Its icon, in Symbols Nerd Font Mono. `None` keeps the shell's.
    pub glyph: Option<char>,
}

/// A program Shelbi knows by its executables' names.
#[derive(Debug, Clone, Copy)]
pub struct Known {
    /// In lower case.
    pub executables: &'static [&'static str],
    /// How its maintainers write it. `None` is as its executable is.
    pub name: Option<&'static str>,
    pub glyph: Option<char>,
}

const fn named(executables: &'static [&'static str], name: &'static str) -> Known {
    Known { executables, name: Some(name), glyph: None }
}

const fn drawn(executables: &'static [&'static str], name: &'static str, glyph: char) -> Known {
    Known { executables, name: Some(name), glyph: Some(glyph) }
}

/// Only an icon: the tool is called what it is typed as.
const fn icon(executables: &'static [&'static str], glyph: char) -> Known {
    Known { executables, name: None, glyph: Some(glyph) }
}

/// The programs with a published name or an icon of their own. The coding
/// CLIs are named by [`runner_label`]. Each glyph's comment is its name in the
/// Nerd Fonts inventory. The desktop's `elements/pane_icon.rs` checks that the
/// bundled font draws every one.
pub const KNOWN: &[Known] = &[
    // Editors.
    drawn(&["vim", "vimdiff"], "Vim", '\u{e62b}'),          // custom-vim
    drawn(&["nvim"], "Neovim", '\u{f36f}'),                 // linux-neovim
    drawn(&["emacs"], "Emacs", '\u{e632}'),                 // custom-emacs
    named(&["hx", "helix"], "Helix"),
    // Version control.
    drawn(&["git"], "Git", '\u{e702}'),                     // dev-git
    drawn(&["gh"], "GitHub CLI", '\u{f09b}'),               // fa-github
    // Languages and their tools.
    drawn(&["python"], "Python", '\u{e73c}'),               // dev-python
    drawn(&["node", "nodejs"], "Node.js", '\u{ed0d}'),                // fa-node_js
    drawn(&["deno"], "Deno", '\u{e7c0}'),                   // dev-denojs
    drawn(&["bun"], "Bun", '\u{e76f}'),                     // dev-bun
    icon(&["pnpm"], '\u{e865}'),                            // dev-pnpm
    drawn(&["ruby"], "Ruby", '\u{f0d2d}'),                  // md-language_ruby
    drawn(&["perl"], "Perl", '\u{e67e}'),                   // seti-perl
    drawn(&["php"], "PHP", '\u{f031f}'),                    // md-language_php
    drawn(&["lua"], "Lua", '\u{e620}'),                     // seti-lua
    drawn(&["go"], "Go", '\u{f07d3}'),                      // md-language_go
    drawn(&["cargo"], "Cargo", '\u{e7a8}'),                 // dev-rust
    icon(&["rustc", "rustup"], '\u{e7a8}'),                 // dev-rust
    drawn(&["java"], "Java", '\u{e738}'),                   // dev-java
    drawn(&["swift"], "Swift", '\u{e755}'),                 // dev-swift
    drawn(&["zig"], "Zig", '\u{e6a9}'),                     // seti-zig
    drawn(&["julia"], "Julia", '\u{e624}'),                 // seti-julia
    drawn(&["cmake"], "CMake", '\u{e794}'),                 // dev-cmake
    named(&["gdb"], "GDB"),
    named(&["lldb"], "LLDB"),
    // Containers and infrastructure.
    drawn(&["docker"], "Docker", '\u{f0868}'),              // md-docker
    named(&["podman"], "Podman"),
    icon(&["kubectl"], '\u{f10fe}'),                        // md-kubernetes
    named(&["k9s"], "K9s"),
    drawn(&["terraform"], "Terraform", '\u{e69a}'),         // seti-terraform
    // Databases' own clients go by the command's name.
    icon(&["psql"], '\u{e76e}'),                            // dev-postgresql
    icon(&["mysql"], '\u{e704}'),                           // dev-mysql
    icon(&["sqlite3"], '\u{e7c4}'),                         // dev-sqlite
    icon(&["redis-cli"], '\u{e76d}'),                       // dev-redis
    icon(&["mongosh"], '\u{e7a4}'),                         // dev-mongodb
    // Shells inside the shell, and multiplexers.
    drawn(&["bash"], "Bash", '\u{ebca}'),                   // cod-terminal_bash
    named(&["zsh"], "Zsh"),
    named(&["nu"], "Nushell"),
    drawn(&["pwsh"], "PowerShell", '\u{e86c}'),             // dev-powershell
    icon(&["tmux"], '\u{ebc8}'),                            // cod-terminal_tmux
    named(&["zellij"], "Zellij"),
];

impl Program {
    /// How `program` is shown. `None` when it has no name to show.
    ///
    /// It is looked up by the name it was run by, then by its executable
    /// file's (`vi`, where that is a link to `vim`), each without its version
    /// if need be (`python3.12`).
    pub fn shown(program: &ForegroundProgram) -> Option<Program> {
        // Names only, whatever a session sent.
        let name = program.name.rsplit('/').next().unwrap_or_default().trim();
        if name.is_empty() {
            return None;
        }
        let found = known(name).or_else(|| program.executable.as_deref().and_then(known));
        let (shown, glyph) = found.unwrap_or((None, None));
        Some(Program { name: shown.unwrap_or(name).to_string(), glyph })
    }
}

/// The published name (`None`: as it is typed) and glyph of the program whose
/// executable is `name`.
fn known(name: &str) -> Option<(Option<&'static str>, Option<char>)> {
    let name = name.to_ascii_lowercase();
    let plain = name.trim_end_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | '-'));
    let found = [name.as_str(), plain].into_iter().find_map(|name| {
        let program = KNOWN.iter().find(|k| k.executables.contains(&name)).map(|k| (k.name, k.glyph));
        program.or_else(|| coding_cli(name).map(|label| (Some(label), None)))
    });
    found
}

/// The coding CLI whose command is `name`, as Settings names it.
fn coding_cli(name: &str) -> Option<&'static str> {
    use RunnerKind::*;
    let all = [Claude, Codex, OpenCode, Grok, Antigravity, Pi];
    all.into_iter().find(|kind| kind.default_command().is_some_and(|c| c == name)).map(runner_label)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(name: &str, executable: Option<&str>) -> (String, Option<char>) {
        let program = ForegroundProgram { name: name.into(), executable: executable.map(Into::into) };
        let p = Program::shown(&program).unwrap();
        (p.name, p.glyph)
    }

    fn name(name: &str) -> String {
        shown(name, None).0
    }

    #[test]
    fn a_known_program_has_its_published_name_and_its_icon() {
        assert_eq!(shown("vim", None), ("Vim".into(), Some('\u{e62b}')));
        assert_eq!(shown("git", None), ("Git".into(), Some('\u{e702}')));
        for (typed, published) in [("nvim", "Neovim"), ("node", "Node.js"), ("gh", "GitHub CLI"), ("cmake", "CMake")] {
            assert_eq!(name(typed), published);
        }
    }

    #[test]
    fn an_unknown_program_keeps_its_name_and_the_shells_icon() {
        for own in ["ls", "less", "MyTool", "make", "top", "7z", "ssh"] {
            assert_eq!(shown(own, None), (own.to_string(), None));
        }
        assert_eq!(shown("frob", Some("frob-2.1")), ("frob".into(), None));
    }

    #[test]
    fn a_program_is_also_known_by_its_file() {
        assert_eq!(name("vi"), "vi", "not every vi is Vim");
        assert_eq!(shown("vi", Some("vim")).0, "Vim");
        assert_eq!(shown("vi", Some("busybox")).0, "vi");
        assert_eq!(shown("vim", Some("vim.basic")).0, "Vim");
        assert_eq!(shown("claude", Some("2.1.5")).0, "Claude Code");
    }

    #[test]
    fn a_version_doesnt_hide_a_known_program() {
        for python in ["python3", "python3.12", "Python"] {
            assert_eq!(name(python), "Python", "{python}");
        }
        assert_eq!(name("lldb-18"), "LLDB");
        assert_eq!(name("sqlite3"), "sqlite3");
        assert_eq!(name("mytool3"), "mytool3", "one that isn't known keeps it");
    }

    #[test]
    fn only_a_name_is_shown() {
        assert_eq!(name("/opt/bin/MyTool"), "MyTool");
        for empty in ["", " ", "/opt/bin/"] {
            assert_eq!(Program::shown(&ForegroundProgram { name: empty.into(), executable: None }), None);
        }
    }

    #[test]
    fn the_coding_clis_are_named_as_in_settings() {
        for (typed, label) in [("claude", "Claude Code"), ("codex", "Codex"), ("opencode", "OpenCode")] {
            assert_eq!(name(typed), label);
        }
    }

    #[test]
    fn every_executable_is_listed_once_in_lower_case() {
        let mut all: Vec<&str> = KNOWN.iter().flat_map(|k| k.executables).copied().collect();
        assert!(all.iter().all(|e| e.to_ascii_lowercase() == *e && !e.is_empty()));
        let count = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), count);
    }
}
