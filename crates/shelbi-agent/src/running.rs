//! Which runner a session is running, read off its own command line.
//!
//! Every session answers an attach with the command it was started with, so
//! this is what the session *is* running, not what the settings would start
//! next: an issue can launch on another runner than its agent's, and settings
//! change under a session that is already up.
//!
//! Shelbi starts an agent through a shell, in one of a few shapes: the
//! environment and `cd` first, then `exec` of the runner, or of the user's
//! login shell running it.
//!
//! ```text
//! zsh -lc 'cd <dir> && SHELBI_PROJECT=demo … exec claude --plugin-dir …'
//! zsh -lc 'TASK_ID=fix … exec /bin/zsh -lc '\''codex "$(cat …)"'\'''
//! sh  -c  'env OPENCODE_CONFIG_CONTENT=… opencode --standalone …'
//! ```

use shelbi_core::RunnerKind;

/// The hidden command a Codex orchestrator's session runs: Shelbi's bridge,
/// which starts Codex itself.
pub const CODEX_ORCHESTRATOR_COMMAND: &str = "__codex-orchestrator";

/// The runner `argv` runs. `None` when it runs none Shelbi knows by name: a
/// shell, an editor, a custom runner, a wrapper around one.
pub fn runner_in_argv<S: AsRef<str>>(argv: &[S]) -> Option<RunnerKind> {
    let words: Vec<String> = argv.iter().map(|w| w.as_ref().to_string()).collect();
    runner_in_command(&words)
}

/// The runner one simple command runs.
fn runner_in_command(words: &[String]) -> Option<RunnerKind> {
    let mut words = words;
    let mut after_env = false;
    let (program, args) = loop {
        let (first, rest) = words.split_first()?;
        words = match first.as_str() {
            "exec" | "{" | "!" | "if" | "then" | "else" | "do" => rest,
            "env" => {
                after_env = true;
                rest
            }
            "-u" if after_env => rest.get(1..)?,
            flag if after_env && flag.starts_with('-') => rest,
            word if is_assignment(word) => rest,
            _ => break (first, rest),
        };
    };
    match RunnerKind::from_command(program) {
        RunnerKind::Generic => {}
        kind => return Some(kind),
    }
    if args.first().is_some_and(|a| a == CODEX_ORCHESTRATOR_COMMAND) {
        return Some(RunnerKind::Codex);
    }
    if !is_shell(program) {
        return None;
    }
    let at = args.iter().position(|a| a.starts_with('-') && !a.starts_with("--") && a.ends_with('c'))?;
    let script = args.get(at + 1)?;
    runner_in_script(script).or_else(|| {
        // `sh -c '… shift; exec "$@"' sh <line> <argv…>`: a pane that says
        // something first, then runs its arguments.
        let handed_over = script.contains(r#"exec "$@""#);
        let skipped = 1 + script.matches("shift").count();
        handed_over.then(|| args.get(at + 2 + skipped..)).flatten().and_then(runner_in_command)
    })
}

/// The first runner `script` runs.
fn runner_in_script(script: &str) -> Option<RunnerKind> {
    commands(script).iter().find_map(|words| runner_in_command(words))
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// `/bin/zsh`, `sh.exe`, `${SHELL:-/bin/sh}`.
fn is_shell(program: &str) -> bool {
    let name = program.trim_end_matches('}').rsplit(['/', '\\']).next().unwrap_or_default();
    matches!(name.strip_suffix(".exe").unwrap_or(name), "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish")
}

/// `script`'s simple commands, each as its words with their quotes removed.
/// Expansions stay as they are written. It knows as much of the shell's
/// grammar as the launch lines use.
fn commands(script: &str) -> Vec<Vec<String>> {
    let mut commands = vec![Vec::new()];
    let mut word: Option<String> = None;
    let mut chars = script.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => word.get_or_insert_default().extend(chars.by_ref().take_while(|c| *c != '\'')),
            '"' => {
                let word = word.get_or_insert_default();
                while let Some(c) = chars.next().filter(|c| *c != '"') {
                    match c {
                        '\\' => word.extend(chars.next()),
                        '$' if chars.peek() == Some(&'(') => substitution(&mut chars, word),
                        c => word.push(c),
                    }
                }
            }
            '\\' => word.get_or_insert_default().extend(chars.next()),
            '$' if chars.peek() == Some(&'(') => substitution(&mut chars, word.get_or_insert_default()),
            // `2>&1` is one word's, not the end of a command.
            '&' if word.as_ref().is_some_and(|w| w.ends_with(['>', '<'])) => word.get_or_insert_default().push(c),
            c if c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')') => {
                commands.last_mut().expect("never empty").extend(word.take());
                if !matches!(c, ' ' | '\t') {
                    commands.push(Vec::new());
                }
            }
            c => word.get_or_insert_default().push(c),
        }
    }
    commands.last_mut().expect("never empty").extend(word);
    commands
}

/// Copy `$(…)`, from its parenthesis on, into `word`: what runs inside it is
/// not what the line runs.
fn substitution(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, word: &mut String) {
    word.push('$');
    let (mut depth, mut quote) = (0, None);
    while let Some(c) = chars.next() {
        word.push(c);
        match (quote, c) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            (None | Some('"'), '\\') => word.extend(chars.next()),
            (None, '(') => depth += 1,
            (None, ')') => {
                depth -= 1;
                if depth == 0 {
                    return;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(line: &str) -> Option<RunnerKind> {
        runner_in_argv(&["/bin/zsh", "-lc", line])
    }

    fn quoted(line: &str) -> String {
        crate::shell_escape(line).to_string()
    }

    #[test]
    fn the_runner_is_the_command_the_line_ends_in() {
        let orchestrator = "cd '/Users/me/my app' && SHELBI_PROJECT=demo SHELBI_MANAGED_CONTEXT=1 exec claude \
                            --append-system-prompt \"$(cat .claude/instructions.md)\" 'Start codex; then \"grok\" && pi'";
        assert_eq!(sh(orchestrator), Some(RunnerKind::Claude), "the prompt's own words are not commands");
        assert_eq!(
            sh("cd /p && SHELBI_PROJECT=demo exec /Users/me/bin/shelbi __codex-orchestrator demo"),
            Some(RunnerKind::Codex),
            "Shelbi's bridge starts Codex"
        );
        // A worker: the login shell runs the runner's own line.
        for (line, kind) in [
            ("claude \"$(cat .shelbi/startup-prompt.md)\"", RunnerKind::Claude),
            ("/opt/homebrew/bin/codex \"$(cat .shelbi/startup-prompt.md)\"", RunnerKind::Codex),
            ("agy --prompt 'it'\\''s claude'", RunnerKind::Antigravity),
            ("pi", RunnerKind::Pi),
            ("grok -c", RunnerKind::Grok),
        ] {
            let here = format!("TASK_ID=x IDENTITY=\"$(cat a b)\" LANG=C.UTF-8 exec /bin/zsh -lc {}", quoted(line));
            assert_eq!(sh(&here), Some(kind), "{here}");
            let there = format!("cd /srv/wt && LANG=C.UTF-8 exec \"${{SHELL:-/bin/sh}}\" -lc {}", quoted(line));
            assert_eq!(runner_in_argv(&["/bin/sh", "-c", there.as_str()]), Some(kind), "{there}");
        }
    }

    #[test]
    fn every_runners_own_launch_line_reads_back() {
        for kind in [
            RunnerKind::Claude,
            RunnerKind::Codex,
            RunnerKind::OpenCode,
            RunnerKind::Grok,
            RunnerKind::Antigravity,
            RunnerKind::Pi,
        ] {
            let spec = shelbi_core::AgentRunnerSpec {
                command: kind.default_command().unwrap().to_string(),
                flags: vec!["--model".into(), "a b".into()],
                prompt_injection: None,
                dialog_signatures: Vec::new(),
                integration: None,
            };
            let line = crate::launch_command(&spec);
            assert_eq!(sh(&line), Some(kind), "{line}");
        }
    }

    #[test]
    fn a_pane_that_says_something_first_still_runs_what_it_is_handed() {
        let say = r#"printf '%s\n' "$1"; shift; exec "$@""#;
        let argv = ["sh", "-c", say, "sh", "claude is gone; using /", "sh", "-c", "codex --model x"];
        assert_eq!(runner_in_argv(&argv), Some(RunnerKind::Codex));
        assert_eq!(runner_in_argv(&["sh", "-c", say, "sh", "codex is gone", "/bin/zsh", "-l"]), None);
        assert_eq!(sh("printf '%s\\n' 'no claude here'; my-agent --fast"), None);
    }

    #[test]
    fn anything_else_is_no_runner() {
        assert_eq!(runner_in_argv::<&str>(&[]), None);
        assert_eq!(runner_in_argv(&["/bin/zsh", "-l"]), None);
        assert_eq!(runner_in_argv(&["/bin/zsh", "-c"]), None);
        for line in [
            "",
            "exec",
            "env -u",
            "aider --model claude",
            "my-claude",
            "cd claude && ls",
            "cat codex",
            "vim claude",
            "echo $(claude --help)",
            "echo \"$(printf ')' ; codex)\" 'unclosed",
        ] {
            assert_eq!(sh(line), None, "{line:?}");
        }
        assert_eq!(sh("make 2>&1 claude"), None, "a redirection doesn't start a command");
        assert_eq!(sh("true || { env -u A B=1 claude; }"), Some(RunnerKind::Claude));
    }
}
