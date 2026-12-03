//! A stateful `gh` stub: a repository's issues and comments in memory, the
//! REST calls `GitHubStore` makes applied to them, and its GraphQL reads
//! answered from the same table, so a real `GitHubStore` round-trips.
//!
//! [`gh_world_store`] builds one store on it; [`install_gh_world`] routes
//! every `gh` call in the process to it (a store resolved from project config
//! included), like [`crate::set_test_gh_runner`].

use serde_json::json;

/// Reshape one canned REST issue object (the first non-blank JSONL line, or
/// `""` for "no issue") into the GraphQL response the reworked `get` /
/// `fetch` / `search` path expects, dispatching on the query name in `args`.
/// This lets the existing REST-shaped fake runners keep driving `get` now
/// that it resolves through GraphQL: a `search` gets the issue's number, a
/// single or aliased `Issue` gets the mapped node.
pub fn rest_to_graphql(args: &[&str], rest_issue: &str) -> String {
    let joined = args.join(" ");
    let first = rest_issue
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let value: Option<serde_json::Value> =
        serde_json::from_str(first).ok().filter(serde_json::Value::is_object);
    if joined.contains("IdSearch") {
        let number = value
            .as_ref()
            .and_then(|v| v.get("number"))
            .and_then(serde_json::Value::as_i64);
        return match number {
            Some(n) => format!(
                r#"{{"data":{{"rateLimit":{{"remaining":4999}},"search":{{"nodes":[{{"number":{n}}}]}}}}}}"#
            ),
            None => r#"{"data":{"rateLimit":{"remaining":4999},"search":{"nodes":[]}}}"#
                .to_string(),
        };
    }
    let node = value.as_ref().map(rest_issue_to_gql_node);
    if joined.contains("IssuesByNumber") {
        return match node {
            Some(n) => format!(
                r#"{{"data":{{"rateLimit":{{"remaining":4999}},"repository":{{"i0":{n}}}}}}}"#
            ),
            None => r#"{"data":{"rateLimit":{"remaining":4999},"repository":{}}}"#.to_string(),
        };
    }
    match node {
        Some(n) => format!(
            r#"{{"data":{{"rateLimit":{{"remaining":4999}},"repository":{{"issue":{n}}}}}}}"#
        ),
        None => r#"{"data":{"rateLimit":{"remaining":4999},"repository":{"issue":null}}}"#
            .to_string(),
    }
}

/// Map a REST issue object onto the GraphQL node shape [`GhIssueNode`] parses
/// (camelCase keys, `labels { nodes { name } }`, upper-cased `state`).
fn rest_issue_to_gql_node(v: &serde_json::Value) -> String {
    let label_nodes: Vec<serde_json::Value> = v
        .get("labels")
        .and_then(|l| l.as_array())
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|l| serde_json::json!({ "name": l.get("name").cloned().unwrap_or(serde_json::Value::Null) }))
        .collect();
    // Map the REST `assignees: [{login}]` array onto the GraphQL
    // `assignees { nodes { login } }` shape so the GraphQL board path carries
    // tracker assignees through in tests exactly as the live reader does.
    let assignee_nodes: Vec<serde_json::Value> = v
        .get("assignees")
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|a| serde_json::json!({ "login": a.get("login").cloned().unwrap_or(serde_json::Value::Null) }))
        .collect();
    serde_json::json!({
        "number": v.get("number").cloned().unwrap_or(serde_json::json!(0)),
        "title": v.get("title").cloned().unwrap_or(serde_json::json!("")),
        "state": v.get("state").and_then(|s| s.as_str()).unwrap_or("open").to_uppercase(),
        "stateReason": v.get("state_reason").cloned().unwrap_or(serde_json::Value::Null),
        "createdAt": v.get("created_at").cloned().unwrap_or(serde_json::json!("2026-01-01T00:00:00Z")),
        "updatedAt": v.get("updated_at").cloned().unwrap_or(serde_json::json!("2026-01-01T00:00:00Z")),
        "body": v.get("body").cloned().unwrap_or(serde_json::json!("")),
        "assignees": { "nodes": assignee_nodes },
        "labels": { "nodes": label_nodes },
    })
    .to_string()
}
/// A stateful `gh` stub: a repository's issues and comments in memory, the
/// REST calls `GitHubStore` makes applied to them, and its GraphQL id search
/// answered from the same table.
#[derive(Default)]
pub struct GhWorld {
    pub issues: Vec<serde_json::Value>,
    pub comments: std::collections::BTreeMap<i64, Vec<serde_json::Value>>,
    clock: i64,
    /// Every call the stub had no answer for (a test asserts it stays empty).
    pub unknown: Vec<String>,
}

impl GhWorld {
    fn tick(&mut self) -> String {
        self.clock += 1;
        let t0 = chrono::DateTime::parse_from_rfc3339("2026-08-01T00:00:00Z").expect("t0");
        (t0 + chrono::Duration::seconds(self.clock)).to_utc().format("%Y-%m-%dT%H:%M:%SZ").to_string()
    }

    fn issue_mut(&mut self, n: i64) -> Option<&mut serde_json::Value> {
        self.issues.iter_mut().find(|i| i["number"] == n)
    }

    fn by_label(&self, label: &str) -> Option<&serde_json::Value> {
        self.issues
            .iter()
            .find(|i| i["labels"].as_array().is_some_and(|l| l.iter().any(|x| x["name"] == label)))
    }
}

/// A [`GhWorld`] shared between a test and the runner answering from it.
pub type GhShared = std::sync::Arc<std::sync::Mutex<GhWorld>>;

fn fields(args: &[&str]) -> Vec<(String, String)> {
    args.windows(2)
        .filter(|w| w[0] == "-f" || w[0] == "-F")
        .filter_map(|w| w[1].split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect()
}

/// A `GitHubStore` on `owner/repo` answered by `world`.
#[cfg(test)]
pub fn gh_world_store(world: GhShared) -> crate::github_store::GitHubStore {
    crate::github_store::GitHubStore::with_runner("owner/repo", gh_world_runner(world))
}

/// Route every `GitHubStore` in the process (a store resolved from project
/// config, the cache's refresh thread) to `world` until
/// [`crate::clear_test_gh_runner`]. The project's repo must be `owner/repo`.
pub fn install_gh_world(world: GhShared) {
    crate::set_test_gh_runner(gh_world_runner(world));
}

/// The `gh` runner answering from `world`.
pub fn gh_world_runner(world: GhShared) -> impl Fn(&[&str]) -> crate::Result<String> + Send + Sync + 'static {
    move |args: &[&str]| {
        let joined = args.join(" ");
        let mut w = world.lock().unwrap();
        if args == ["api", "user", "--jq", ".login"] {
            return Ok("ada\n".into());
        }
        if args.contains(&"graphql") {
            let hit = w
                .issues
                .iter()
                .find(|i| {
                    i["labels"].as_array().is_some_and(|l| {
                        l.iter().any(|x| x["name"].as_str().is_some_and(|n| n.starts_with("shelbi:id/") && joined.contains(&format!("label:\"{n}\""))))
                    }) || joined.contains(&format!("number={}", i["number"]))
                })
                .map(|i| i.to_string())
                .unwrap_or_default();
            return Ok(rest_to_graphql(args, &hit));
        }
        let method = args
            .iter()
            .position(|a| *a == "-X")
            .and_then(|i| args.get(i + 1))
            .copied()
            .unwrap_or("GET");
        let path = args.iter().find(|a| a.starts_with("repos/owner/repo")).copied().unwrap_or("");
        let route = path.split('?').next().unwrap_or("");
        let segs: Vec<&str> = route.split('/').collect();
        let number = segs.get(4).and_then(|s| s.parse::<i64>().ok());
        let f = fields(args);
        let at = w.tick();
        match (method, segs.get(3).copied(), number, segs.get(5).copied()) {
            ("POST", Some("labels"), _, _) => Ok("{}".into()),
            ("GET", Some("labels"), _, _) => Ok(String::new()),
            ("POST", Some("issues"), None, _) => {
                let n = w.issues.len() as i64 + 1;
                let mut labels = Vec::new();
                let (mut title, mut body) = (String::new(), String::new());
                for (k, v) in &f {
                    match k.as_str() {
                        "title" => title = v.clone(),
                        "body" => body = v.clone(),
                        "labels[]" => labels.push(json!({ "name": v })),
                        _ => {}
                    }
                }
                let issue = json!({
                    "number": n, "title": title, "body": body, "state": "open", "labels": labels,
                    "assignees": [{ "login": "ada" }], "html_url": format!("https://github.com/owner/repo/issues/{n}"),
                    "created_at": at, "updated_at": at,
                });
                w.issues.push(issue.clone());
                Ok(issue.to_string())
            }
            ("PATCH", Some("issues"), Some(n), None) => {
                let issue = w.issue_mut(n).expect("patched issue exists");
                let labels: Vec<serde_json::Value> =
                    f.iter().filter(|(k, _)| k == "labels[]").map(|(_, v)| json!({ "name": v })).collect();
                if !labels.is_empty() {
                    issue["labels"] = json!(labels);
                }
                for (k, v) in &f {
                    match k.as_str() {
                        "state" | "state_reason" | "title" | "body" => issue[k.as_str()] = json!(v),
                        _ => {}
                    }
                }
                if issue["state"] == "open" {
                    issue["state_reason"] = json!(null);
                }
                issue["updated_at"] = json!(at);
                Ok(issue.to_string())
            }
            ("POST", Some("issues"), Some(n), Some("comments")) => {
                let id = w.comments.values().map(Vec::len).sum::<usize>() as i64 + 100;
                let body = f.iter().find(|(k, _)| k == "body").map(|(_, v)| v.clone()).unwrap_or_default();
                let c = json!({ "id": id, "body": body, "created_at": at, "user": { "login": "ada" } });
                w.comments.entry(n).or_default().push(c.clone());
                Ok(c.to_string())
            }
            ("GET", Some("issues"), Some(n), Some("comments")) => Ok(w
                .comments
                .get(&n)
                .map(|cs| cs.iter().map(|c| c.to_string()).collect::<Vec<_>>().join("\n"))
                .unwrap_or_default()),
            ("GET", Some("issues"), Some(n), None) => {
                Ok(w.issues.iter().find(|i| i["number"] == n).map(|i| i.to_string()).unwrap_or_default())
            }
            ("GET", Some("issues"), None, _) => {
                if let Some(label) = args.iter().find_map(|a| a.strip_prefix("labels=")) {
                    return Ok(w.by_label(label).map(|i| i.to_string()).unwrap_or_default());
                }
                let state = if joined.contains("state=closed") {
                    Some("closed")
                } else if joined.contains("state=all") {
                    None
                } else {
                    Some("open")
                };
                Ok(w.issues
                    .iter()
                    .filter(|i| state.is_none_or(|s| i["state"] == s))
                    .map(|i| i.to_string())
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            _ => {
                w.unknown.push(joined);
                Ok(String::new())
            }
        }
    }
}
