//! A task's review entry point: the page the review browser opens on.
//!
//! A task may carry a `review_path:` (an issue param, so it round-trips on
//! every tracker): a path, optionally with a query and fragment, such as
//! `/about`, `/settings?tab=billing` or `/docs#install`. It is only ever the
//! entry point. It is joined onto the review server's own URL (the workflow's
//! `review:` template with the slot's port substituted), never opened alone,
//! so a value naming a scheme or another host is refused rather than followed.

use std::fmt;

use crate::Issue;

/// The issue param holding a task's review entry point ([`Issue::review_path`]).
pub const ISSUE_REVIEW_PATH_KEY: &str = "review_path";

/// Why a review path was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewPathError {
    /// It names a scheme (`https:`, `javascript:`, `localhost:3000/...`).
    Scheme,
    /// It names a host (`//host/x`), which a browser reads as another origin.
    Host,
    /// It holds a backslash, which browsers read as a slash.
    Backslash,
    /// It holds whitespace or a control character.
    Whitespace,
}

impl fmt::Display for ReviewPathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ReviewPathError::Scheme => {
                "a review path is a path on the review server (like `/about`), not a URL with a scheme"
            }
            ReviewPathError::Host => {
                "a review path can't name a host (`//host/...`): it always opens on the review server"
            }
            ReviewPathError::Backslash => "a review path can't hold a backslash",
            ReviewPathError::Whitespace => "a review path can't hold spaces or control characters",
        })
    }
}

impl std::error::Error for ReviewPathError {}

/// Check and tidy a review path as written: trimmed, given a leading `/` when
/// it has none. `Ok(None)` for a blank value (no entry point). Refuses
/// anything that could leave the review server's origin: a scheme, a `//host`
/// prefix, a backslash, whitespace or a control character.
pub fn normalize_review_path(raw: &str) -> Result<Option<String>, ReviewPathError> {
    let path = raw.trim();
    if path.is_empty() {
        return Ok(None);
    }
    if path.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ReviewPathError::Whitespace);
    }
    if path.contains('\\') {
        return Err(ReviewPathError::Backslash);
    }
    if path.starts_with("//") {
        return Err(ReviewPathError::Host);
    }
    // A colon before the first `/`, `?` or `#` is a scheme (`https:`,
    // `javascript:`), or a `host:port` a browser would take as one.
    let head = path.split(['/', '?', '#']).next().unwrap_or("");
    if head.contains(':') {
        return Err(ReviewPathError::Scheme);
    }
    Ok(Some(if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }))
}

/// `url` split into the part before its query, its query and its fragment
/// (each without its `?` / `#`; an empty one reads as none).
fn split_url(url: &str) -> (&str, Option<&str>, Option<&str>) {
    let (rest, fragment) = match url.split_once('#') {
        Some((rest, f)) => (rest, Some(f)),
        None => (url, None),
    };
    let (main, query) = match rest.split_once('?') {
        Some((main, q)) => (main, Some(q)),
        None => (rest, None),
    };
    (main, query.filter(|q| !q.is_empty()), fragment.filter(|f| !f.is_empty()))
}

/// The review URL for an entry point: `path` (as [`normalize_review_path`]
/// returns it) joined onto the server's `base` URL. The base's own path is
/// kept as a prefix (`http://localhost:4101/app` + `/about` is
/// `http://localhost:4101/app/about`), with one slash between them. A query
/// on both is combined (base's first); the path's fragment wins over the
/// base's.
pub fn join_review_url(base: &str, path: &str) -> String {
    let (base_main, base_query, base_fragment) = split_url(base);
    let (path_main, path_query, path_fragment) = split_url(path);
    let mut out = base_main.trim_end_matches('/').to_string();
    if path_main.starts_with('/') {
        out.push_str(path_main);
    } else {
        out.push('/');
        out.push_str(path_main);
    }
    match (base_query, path_query) {
        (Some(b), Some(p)) => {
            out.push('?');
            out.push_str(b);
            out.push('&');
            out.push_str(p);
        }
        (Some(q), None) | (None, Some(q)) => {
            out.push('?');
            out.push_str(q);
        }
        (None, None) => {}
    }
    if let Some(f) = path_fragment.or(base_fragment) {
        out.push('#');
        out.push_str(f);
    }
    out
}

/// The URL the review browser opens for `issue`: `base` with the issue's
/// review path joined on, or `base` itself when it has none (or only an
/// invalid one, which is never followed).
pub fn review_url_for_issue(base: &str, issue: &Issue) -> String {
    match issue.review_path() {
        Some(path) => join_review_url(base, &path),
        None => base.to_string(),
    }
}

impl Issue {
    /// The review entry point as stored (the `review_path:` param), before
    /// any checking. `None` when unset or not a string.
    pub fn review_path_raw(&self) -> Option<&str> {
        self.param_str(ISSUE_REVIEW_PATH_KEY)
    }

    /// The review entry point, checked and tidied
    /// ([`normalize_review_path`]). `None` when unset, blank, or refused: a
    /// hand-edited value naming another host is ignored, never opened.
    pub fn review_path(&self) -> Option<String> {
        normalize_review_path(self.review_path_raw()?).ok().flatten()
    }

    /// Why the stored review path is ignored, when it is set but refused.
    pub fn review_path_problem(&self) -> Option<ReviewPathError> {
        normalize_review_path(self.review_path_raw()?).err()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn norm(raw: &str) -> Result<Option<String>, ReviewPathError> {
        normalize_review_path(raw)
    }

    #[test]
    fn normalize_keeps_paths_queries_and_fragments() {
        assert_eq!(norm("/about"), Ok(Some("/about".into())));
        assert_eq!(norm("/settings?tab=billing"), Ok(Some("/settings?tab=billing".into())));
        assert_eq!(norm("/docs#install"), Ok(Some("/docs#install".into())));
        assert_eq!(norm("/"), Ok(Some("/".into())));
        // A colon after the first slash is part of the path, not a scheme.
        assert_eq!(norm("/a:b?x=y:z"), Ok(Some("/a:b?x=y:z".into())));
    }

    #[test]
    fn normalize_adds_a_missing_leading_slash() {
        assert_eq!(norm("about"), Ok(Some("/about".into())));
        assert_eq!(norm("  docs/intro  "), Ok(Some("/docs/intro".into())));
        assert_eq!(norm("?tab=1"), Ok(Some("/?tab=1".into())));
        assert_eq!(norm("#top"), Ok(Some("/#top".into())));
        // Without a leading slash `@host` would read as userinfo once joined.
        assert_eq!(norm("@evil.example"), Ok(Some("/@evil.example".into())));
    }

    #[test]
    fn normalize_blank_is_none() {
        assert_eq!(norm(""), Ok(None));
        assert_eq!(norm("   "), Ok(None));
    }

    #[test]
    fn normalize_refuses_other_origins() {
        assert_eq!(norm("https://evil.example/"), Err(ReviewPathError::Scheme));
        assert_eq!(norm("HTTP://evil.example"), Err(ReviewPathError::Scheme));
        assert_eq!(norm("javascript:alert(1)"), Err(ReviewPathError::Scheme));
        assert_eq!(norm("mailto:a@b.c"), Err(ReviewPathError::Scheme));
        assert_eq!(norm("localhost:3000/x"), Err(ReviewPathError::Scheme));
        assert_eq!(norm("//host/x"), Err(ReviewPathError::Host));
        assert_eq!(norm("/\\evil.example"), Err(ReviewPathError::Backslash));
        assert_eq!(norm("\\\\evil.example"), Err(ReviewPathError::Backslash));
        assert_eq!(norm("/a b"), Err(ReviewPathError::Whitespace));
        assert_eq!(norm("/a\nb"), Err(ReviewPathError::Whitespace));
    }

    #[test]
    fn join_onto_a_bare_origin() {
        assert_eq!(join_review_url("http://localhost:4101", "/about"), "http://localhost:4101/about");
        assert_eq!(join_review_url("http://localhost:4101/", "/about"), "http://localhost:4101/about");
        assert_eq!(join_review_url("http://localhost:4101", "/"), "http://localhost:4101/");
    }

    #[test]
    fn join_keeps_the_base_path_prefix() {
        assert_eq!(
            join_review_url("http://localhost:4101/app", "/about"),
            "http://localhost:4101/app/about"
        );
        assert_eq!(
            join_review_url("http://localhost:4101/app/", "/about/"),
            "http://localhost:4101/app/about/"
        );
        assert_eq!(join_review_url("http://localhost:4101/app", "/"), "http://localhost:4101/app/");
    }

    #[test]
    fn join_carries_query_and_fragment() {
        assert_eq!(
            join_review_url("http://localhost:4101", "/settings?tab=billing"),
            "http://localhost:4101/settings?tab=billing"
        );
        assert_eq!(
            join_review_url("http://localhost:4101", "/docs#install"),
            "http://localhost:4101/docs#install"
        );
        assert_eq!(
            join_review_url("http://localhost:4101/?token=abc", "/about?tab=2#x"),
            "http://localhost:4101/about?token=abc&tab=2#x"
        );
        assert_eq!(
            join_review_url("http://localhost:4101/#home", "/about"),
            "http://localhost:4101/about#home"
        );
        assert_eq!(
            join_review_url("http://localhost:4101/#home", "/about#team"),
            "http://localhost:4101/about#team"
        );
    }

    #[test]
    fn join_never_leaves_the_base_origin() {
        // Whatever slipped through stays a path on the base's host.
        assert_eq!(
            join_review_url("http://localhost:4101", "@evil.example"),
            "http://localhost:4101/@evil.example"
        );
    }

    fn issue_with(path: Option<&str>) -> Issue {
        let mut issue: Issue = yaml_serde::from_str(
            "id: t\ntitle: T\ncolumn: review\npriority: 0\ncreated_at: 2026-01-01T00:00:00Z\nupdated_at: 2026-01-01T00:00:00Z\n",
        )
        .unwrap();
        if let Some(p) = path {
            issue.params.insert(ISSUE_REVIEW_PATH_KEY.into(), yaml_serde::Value::from(p));
        }
        issue
    }

    #[test]
    fn issue_review_url_joins_or_falls_back_to_the_base() {
        let base = "http://localhost:4101";
        assert_eq!(review_url_for_issue(base, &issue_with(Some("/about"))), "http://localhost:4101/about");
        assert_eq!(review_url_for_issue(base, &issue_with(Some("about"))), "http://localhost:4101/about");
        assert_eq!(review_url_for_issue(base, &issue_with(None)), base);
        // A refused value is ignored, never opened.
        let evil = issue_with(Some("https://evil.example/"));
        assert_eq!(review_url_for_issue(base, &evil), base);
        assert_eq!(evil.review_path(), None);
        assert_eq!(evil.review_path_problem(), Some(ReviewPathError::Scheme));
    }

    #[test]
    fn review_path_round_trips_through_frontmatter() {
        let issue = issue_with(Some("/settings?tab=billing"));
        let yaml = yaml_serde::to_string(&issue).unwrap();
        assert!(yaml.contains("review_path: /settings?tab=billing"), "{yaml}");
        let back: Issue = yaml_serde::from_str(&yaml).unwrap();
        assert_eq!(back.review_path().as_deref(), Some("/settings?tab=billing"));
        assert!(back.validate_params().is_empty(), "a string param raises no diagnostic");
    }
}
