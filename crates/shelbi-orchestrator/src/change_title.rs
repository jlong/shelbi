//! What a branch's change is called: the title of the PR Shelbi opens for it,
//! and the message of the squash commit Zen builds from it.
//!
//! The newest commit is no guide. It is as often a merge of the base, an empty
//! commit that keeps some history reachable, or the removal of a PR's
//! screenshots. So the title comes from the commits that make up the change:
//!
//! 1. Leave out merges, empty commits, `fixup!`-style commits, and commits none
//!    of whose files are in the branch's final diff (screenshots added, then
//!    removed). A commit and its rebased copy count once.
//! 2. One commit left: its subject, unless that is only a merge's (a merge that
//!    was squashed carries work, but its subject doesn't say which).
//! 3. Several left, all typed (`feat:`, `docs:`), and exactly one of them a
//!    `feat`, `fix` or `perf`: that one's subject. The others support it.
//! 4. Otherwise nothing says which commit speaks for the branch: the issue's title.

use std::collections::HashSet;

use shelbi_core::{Error, Host, Issue, Result};

use crate::git::run_in_dir;

/// The longest message a change gets, so a log pasted into a commit doesn't fill
/// the base's history. Several commits whose text is longer are listed by
/// subject; whatever is still longer is cut. Git takes a message on standard
/// input, so no platform's limit on a command line comes into it.
const MAX_MESSAGE: usize = 60_000;

/// Ends a message that was cut.
const CUT: &str = "\n\n(Cut here: the message was too long.)";

/// How a branch's change is described.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChangeTitle {
    /// One line: the PR's title.
    pub title: String,
    /// `title`, then the text of the commits behind it: a squash commit's message,
    /// of [`MAX_MESSAGE`] bytes at most. Too long for a Windows command line.
    pub message: String,
}

struct Commit {
    subject: String,
    message: String,
    files: Vec<String>,
}

/// Texts that make GitHub skip a commit's workflows, wherever they are in its
/// message. The squash commit is the one CI has to grade, so a skip meant for one
/// small commit of the branch must not reach it.
const SKIPS_CI: [&str; 6] =
    ["[skip ci]", "[ci skip]", "[no ci]", "[skip actions]", "[actions skip]", "skip-checks:"];

/// Describe what `head` adds over `base` (both anything git resolves in `wt`),
/// by the rule in this module's docs. A title never holds up a PR: when the
/// commits can't be read, it is the issue's.
pub(crate) fn describe_change(
    host: &Host,
    wt: &str,
    base: &str,
    head: &str,
    issue: &Issue,
) -> ChangeTitle {
    let mut change = read_and_choose(host, wt, base, head, issue).unwrap_or_else(|error| {
        tracing::warn!(issue = %issue.id, %error, "couldn't read the branch's commits; using the issue's title");
        let title = issue_title(issue);
        ChangeTitle { message: title.clone(), title }
    });
    cut(&mut change.message);
    change
}

/// Cut `message` to [`MAX_MESSAGE`], after its last whole line that fits.
fn cut(message: &mut String) {
    if message.len() <= MAX_MESSAGE {
        return;
    }
    let mut end = MAX_MESSAGE - CUT.len();
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    let end = message[..end].rfind('\n').unwrap_or(end);
    message.truncate(message[..end].trim_end().len());
    message.push_str(CUT);
}

fn read_and_choose(
    host: &Host,
    wt: &str,
    base: &str,
    head: &str,
    issue: &Issue,
) -> Result<ChangeTitle> {
    // `--no-renames` in both, so a file has the same name in each.
    let log = git(
        host,
        wt,
        &[
            "git", "log", "--no-show-signature", "--no-color", "--no-merges", "--no-renames",
            "--reverse", "--topo-order", "--name-only", "--format=%x1e%s%x1f%B%x1f",
            &format!("{base}..{head}"), "--",
        ],
    )?;
    let changed = git(
        host,
        wt,
        &[
            "git", "diff", "--no-color", "--no-renames", "--name-only",
            &format!("{base}...{head}"), "--",
        ],
    )?;
    Ok(choose(parse_log(&log), &changed.lines().collect(), issue))
}

fn git(host: &Host, wt: &str, args: &[&str]) -> Result<String> {
    let out = run_in_dir(host, wt, args)?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("{} (in {wt})", args.join(" ")),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn parse_log(log: &str) -> Vec<Commit> {
    log.split('\x1e')
        .filter_map(|record| {
            let mut fields = record.splitn(3, '\x1f');
            Some(Commit {
                subject: fields.next()?.trim().to_string(),
                message: fields.next()?.trim().to_string(),
                files: fields.next()?.lines().filter(|f| !f.is_empty()).map(str::to_string).collect(),
            })
        })
        .collect()
}

fn choose(commits: Vec<Commit>, changed: &HashSet<&str>, issue: &Issue) -> ChangeTitle {
    let mut seen = HashSet::new();
    let commits: Vec<Commit> = commits
        .into_iter()
        .filter(|c| c.files.iter().any(|f| changed.contains(f.as_str())))
        .filter(|c| !c.subject.is_empty() && !is_fixup(&c.subject))
        .filter(|c| seen.insert(c.subject.clone()))
        .collect();

    match commits.as_slice() {
        [only] if !is_merge_subject(&only.subject) => {
            return ChangeTitle { title: only.subject.clone(), message: only.message.clone() };
        }
        _ => {}
    }
    let title = main_commit(&commits).map_or_else(|| issue_title(issue), |c| c.subject.clone());
    let list = |text: fn(&Commit) -> &str| {
        commits
            .iter()
            .filter(|c| !SKIPS_CI.iter().any(|skip| c.message.contains(skip)))
            .fold(title.clone(), |all, c| format!("{all}\n\n* {}", text(c)))
    };
    let full = list(|c| &c.message);
    let message = if full.len() <= MAX_MESSAGE { full } else { list(|c| &c.subject) };
    ChangeTitle { title, message }
}

/// The one `feat`, `fix` or `perf` among commits that all have a type.
fn main_commit(commits: &[Commit]) -> Option<&Commit> {
    let mut main = None;
    for commit in commits {
        match commit_type(&commit.subject)? {
            "feat" | "fix" | "perf" if main.is_some() => return None,
            "feat" | "fix" | "perf" => main = Some(commit),
            _ => {}
        }
    }
    main
}

/// `feat` for `feat: …`, `feat(desktop): …` and `feat!: …`. Only the usual types
/// count, so prose with a colon in it isn't taken for one.
fn commit_type(subject: &str) -> Option<&str> {
    let (prefix, _) = subject.split_once(": ")?;
    let prefix = prefix.strip_suffix('!').unwrap_or(prefix);
    let kind = match prefix.split_once('(') {
        Some((kind, scope)) if scope.ends_with(')') => kind,
        Some(_) => return None,
        None => prefix,
    };
    const TYPES: [&str; 10] =
        ["feat", "fix", "perf", "docs", "test", "chore", "style", "refactor", "ci", "build"];
    TYPES.contains(&kind).then_some(kind)
}

/// Made by `git commit --fixup` and its kin, to be folded into another commit.
fn is_fixup(subject: &str) -> bool {
    ["fixup! ", "squash! ", "amend! "].iter().any(|p| subject.starts_with(p))
}

/// A merge's subject, as git writes it or as people do (`Merge main into topic`).
/// `--no-merges` still lists such a commit when the merge was squashed.
fn is_merge_subject(subject: &str) -> bool {
    const GIT: [&str; 4] = [
        "Merge branch '", "Merge remote-tracking branch '", "Merge commit '",
        "Merge pull request #",
    ];
    GIT.iter().any(|p| subject.starts_with(p))
        // One word on each side, so `Merge the two lists into one` is a change.
        || matches!(
            subject.split_whitespace().collect::<Vec<_>>().as_slice(),
            ["Merge", _, "into", _]
        )
}

fn issue_title(issue: &Issue) -> String {
    let title = issue.title.lines().next().unwrap_or_default().trim();
    if title.is_empty() { issue.id.clone() } else { title.to_string() }
}

#[cfg(test)]
#[path = "change_title/tests.rs"]
mod tests;
