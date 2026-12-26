//! The written result an issue hands off instead of commits.
//!
//! A workflow that says `produces: result` (or reads as one, see
//! [`crate::Workflow::produces_no_branch`]) asks its worker to write
//! `.shelbi/result.md` in its workspace before the ready marker:
//!
//! ```markdown
//! ---
//! outcome: succeeded            # succeeded | failed | partial
//! links:
//!   - https://status.example.com/deploys/812
//!   - docs:Plans/auth.md
//! ---
//! Deployed v1.8.2 to production. Health checks pass.
//! ```
//!
//! The frontmatter is optional and `outcome` defaults to `succeeded`. The first
//! non-blank line of the body is the summary. The hub reads the file at
//! handoff, saves a copy per round and, for an issue that lives in a tracker,
//! posts it as a comment (`Plans/standalone-project-workflows.md` §2).

use serde::{Deserialize, Serialize};

/// The worktree-relative path a worker writes its result to. Shelbi's own
/// namespace in the worktree, covered by its git exclude like `pr-body.md`.
pub const RESULT_WORKTREE_PATH: &str = ".shelbi/result.md";

/// The env var a `run:` command on a `produces: result` workflow reads the
/// saved result's path from.
pub const RESULT_ENV_VAR: &str = "SHELBI_RESULT";

/// How the work the result describes went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResultOutcome {
    /// It did what the issue asked. The default.
    #[default]
    Succeeded,
    /// It didn't.
    Failed,
    /// Some of it.
    Partial,
}

impl ResultOutcome {
    /// The spelling in a result file.
    pub fn as_str(self) -> &'static str {
        match self {
            ResultOutcome::Succeeded => "succeeded",
            ResultOutcome::Failed => "failed",
            ResultOutcome::Partial => "partial",
        }
    }

    /// A one-character mark for a summary line: `✓`, `✗` or `◐`.
    pub fn glyph(self) -> &'static str {
        match self {
            ResultOutcome::Succeeded => "✓",
            ResultOutcome::Failed => "✗",
            ResultOutcome::Partial => "◐",
        }
    }
}

impl std::fmt::Display for ResultOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ResultOutcome {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim() {
            "succeeded" => Ok(ResultOutcome::Succeeded),
            "failed" => Ok(ResultOutcome::Failed),
            "partial" => Ok(ResultOutcome::Partial),
            other => Err(format!(
                "outcome `{other}` isn't one of succeeded, failed or partial"
            )),
        }
    }
}

/// A result as a worker wrote it: the frontmatter's two keys and the body.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IssueResult {
    pub outcome: ResultOutcome,
    /// URLs or `docs:` references, as written.
    pub links: Vec<String>,
    /// The Markdown after the frontmatter, trimmed.
    pub body: String,
}

/// The frontmatter a worker may write. Unknown keys are refused, so a typo
/// (`outcom: failed`) can't silently read as a success.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFrontmatter {
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default)]
    links: Vec<String>,
}

impl IssueResult {
    /// Parse a result file. `Err` names what is wrong, in words for the worker:
    /// an empty result, malformed frontmatter, an unknown outcome or key.
    pub fn parse(text: &str) -> std::result::Result<IssueResult, String> {
        let (front, body) = split_frontmatter(text)?;
        let raw: RawFrontmatter = match front {
            Some(yaml) if !yaml.trim().is_empty() => yaml_serde::from_str(yaml)
                .map_err(|e| format!("its frontmatter isn't valid: {e}"))?,
            _ => RawFrontmatter::default(),
        };
        let outcome = match raw.outcome.as_deref() {
            Some(o) => o.parse()?,
            None => ResultOutcome::default(),
        };
        let body = body.trim().to_string();
        if body.is_empty() {
            return Err("it has no text after the frontmatter; the first line is the summary".into());
        }
        let links = raw
            .links
            .into_iter()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        Ok(IssueResult { outcome, links, body })
    }

    /// The first non-blank line of the body, with a leading Markdown heading
    /// or list mark taken off.
    pub fn summary(&self) -> &str {
        summary_line(&self.body)
    }

    /// The result as a tracker comment: a heading line with the outcome and
    /// round, the body, then the links. A body too long for one comment is
    /// shortened, and says where the whole of it is.
    pub fn comment_body(&self, round: u32) -> String {
        let text = format!("**Result** · {} · round {round}\n\n{}\n", self.outcome, self.body);
        let mut links = String::new();
        if !self.links.is_empty() {
            links.push_str("\n**Links**\n\n");
            for link in &self.links {
                links.push_str(&format!("- {link}\n"));
            }
        }
        let note = format!(
            "_Shortened to fit in a comment. The full result is in Shelbi: \
             `shelbi issue result <issue> --round {round}`._"
        );
        crate::tracker_text::fit(&text, &links, &note)
    }
}

/// The first non-blank line of `body`, without a leading `#`/`-`/`*` mark.
pub fn summary_line(body: &str) -> &str {
    let line = body.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let line = line.trim_start_matches('#').trim_start();
    line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")).unwrap_or(line).trim()
}

/// Split `text` into its optional YAML frontmatter and the rest. A file that
/// opens a `---` block and never closes it is malformed, not all body.
fn split_frontmatter(text: &str) -> std::result::Result<(Option<&str>, &str), String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = text.strip_prefix("---\n").or_else(|| text.strip_prefix("---\r\n")) else {
        return Ok((None, text));
    };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return Ok((Some(&rest[..offset]), &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    Err("its frontmatter opens with `---` but never closes".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_body_is_a_success_with_its_first_line_as_summary() {
        let r = IssueResult::parse("\nDeployed v1.8.2.\n\nHealth checks pass.\n").unwrap();
        assert_eq!(r.outcome, ResultOutcome::Succeeded);
        assert!(r.links.is_empty());
        assert_eq!(r.summary(), "Deployed v1.8.2.");
        assert_eq!(r.body, "Deployed v1.8.2.\n\nHealth checks pass.");
    }

    #[test]
    fn frontmatter_sets_the_outcome_and_links() {
        let r = IssueResult::parse(
            "---\noutcome: failed\nlinks:\n  - https://x.example/1\n  - docs:Plans/auth.md\n---\n# Deploy failed\n\nRolled back.\n",
        )
        .unwrap();
        assert_eq!(r.outcome, ResultOutcome::Failed);
        assert_eq!(r.links, ["https://x.example/1", "docs:Plans/auth.md"]);
        assert_eq!(r.summary(), "Deploy failed");
        let comment = r.comment_body(2);
        assert!(comment.starts_with("**Result** · failed · round 2\n\n# Deploy failed"), "{comment}");
        assert!(comment.contains("- docs:Plans/auth.md\n"), "{comment}");
    }

    #[test]
    fn a_long_result_is_shortened_as_a_comment_and_keeps_its_links() {
        let r = IssueResult::parse(&format!(
            "---\nlinks: [docs:Plans/auth.md]\n---\nAudited.\n\n{}",
            "One more finding.\n".repeat(10_000)
        ))
        .unwrap();
        let comment = r.comment_body(3);
        assert!(comment.starts_with("**Result** · succeeded · round 3\n\nAudited.\n"));
        assert!(comment.contains("`shelbi issue result <issue> --round 3`._\n"), "it says where the rest is");
        assert!(comment.ends_with("**Links**\n\n- docs:Plans/auth.md\n"));
        assert!(comment.len() < 65_536, "{}", comment.len());
    }

    #[test]
    fn a_list_mark_is_taken_off_the_summary() {
        assert_eq!(summary_line("\n- Shipped it\n"), "Shipped it");
        assert_eq!(summary_line("* Shipped it"), "Shipped it");
        assert_eq!(summary_line("## Plan"), "Plan");
    }

    #[test]
    fn empty_frontmatter_is_fine() {
        let r = IssueResult::parse("---\n---\nPartial notes\n").unwrap();
        assert_eq!(r.outcome, ResultOutcome::Succeeded);
        assert_eq!(r.summary(), "Partial notes");
    }

    #[test]
    fn mistakes_are_refused_with_a_reason() {
        for (text, needle) in [
            ("", "no text"),
            ("---\noutcome: failed\n---\n\n", "no text"),
            ("---\noutcome: done\n---\nx", "succeeded, failed or partial"),
            ("---\noutcom: failed\n---\nx", "frontmatter"),
            ("---\noutcome: failed\nx", "never closes"),
        ] {
            let err = IssueResult::parse(text).unwrap_err();
            assert!(err.contains(needle), "{text:?}: {err}");
        }
    }

    #[test]
    fn outcomes_round_trip_their_spelling() {
        for o in [ResultOutcome::Succeeded, ResultOutcome::Failed, ResultOutcome::Partial] {
            assert_eq!(o.as_str().parse::<ResultOutcome>().unwrap(), o);
        }
    }
}
