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
        "author": v.get("user").cloned().unwrap_or(serde_json::Value::Null),
        "milestone": v.get("milestone").cloned().unwrap_or(serde_json::Value::Null),
        "issueType": v.get("type").cloned().unwrap_or(serde_json::Value::Null),
    })
    .to_string()
}

/// [`rest_issue_to_gql_node`] for a board read, with the issue's GitHub
/// Projects (the stub keeps them as `projects: [{number, title, owner}]`)
/// when the query selects `projectItems`.
fn board_node(v: &serde_json::Value, with_projects: bool) -> serde_json::Value {
    let mut node: serde_json::Value =
        serde_json::from_str(&rest_issue_to_gql_node(v)).expect("node is JSON");
    if with_projects {
        let items: Vec<serde_json::Value> = v
            .get("projects")
            .and_then(|p| p.as_array())
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|p| json!({ "project": p }))
            .collect();
        node["projectItems"] = json!({ "nodes": items });
    }
    node
}

/// The JSON string literal starting at `text` (the `"..."` after `query: `).
fn string_literal(text: &str) -> Option<String> {
    serde_json::Deserializer::from_str(text).into_iter::<String>().next()?.ok()
}

/// Answer a `BoardRulesCheck` name check from the world: each aliased
/// `nI: <connection>(query: "...")` lists the matching objects.
fn rules_check_response(w: &GhWorld, query: &str) -> String {
    let mut repo = serde_json::Map::new();
    let mut root = serde_json::Map::new();
    for line in query.lines().map(str::trim) {
        let Some((alias, rest)) = line.split_once(": ") else { continue };
        if !alias.starts_with('n') || !alias[1..].chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Some(lit) = rest.find("query: ").and_then(|i| string_literal(&rest[i + 7..])) else { continue };
        let (key, values, at_root): (&str, Vec<String>, bool) = if rest.starts_with("labels(") {
            ("name", w.label_names(), false)
        } else if rest.starts_with("milestones(") {
            ("title", w.field_values(|i| i["milestone"]["title"].as_str().map(str::to_string)), false)
        } else if rest.starts_with("assignableUsers(") {
            ("login", w.logins(), false)
        } else if rest.starts_with("search(") {
            ("login", w.logins(), true)
        } else {
            continue;
        };
        let term = lit.trim_end_matches(" in:login").to_lowercase();
        let nodes: Vec<serde_json::Value> = values
            .into_iter()
            .filter(|v| v.to_lowercase().contains(&term))
            .map(|v| json!({ key: v }))
            .collect();
        let entry = json!({ "nodes": nodes });
        if at_root {
            root.insert(alias.to_string(), entry);
        } else {
            repo.insert(alias.to_string(), entry);
        }
    }
    if query.contains("issueTypes(") {
        let types: Vec<serde_json::Value> = w
            .field_values(|i| i["type"]["name"].as_str().map(str::to_string))
            .into_iter()
            .chain(w.issue_types.iter().cloned())
            .map(|n| json!({ "name": n }))
            .collect();
        repo.insert("issueTypes".into(), json!({ "nodes": types }));
    }
    root.insert("rateLimit".into(), json!({ "cost": 1, "remaining": 4999 }));
    root.insert("repository".into(), serde_json::Value::Object(repo));
    json!({ "data": root }).to_string()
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
    /// The name of every GraphQL query answered (`BoardIndex`,
    /// `BoardIndexDelta`, `BoardRulesCheck`, ...), in order.
    pub graphql_calls: Vec<String>,
    /// Issue numbers changed since the last board read: what the next
    /// `BoardIndexDelta` returns (a stand-in for `filterBy: { since }`).
    /// [`GhWorld::touch`] marks one; the stub's own writes mark theirs.
    pub touched: std::collections::BTreeSet<i64>,
    /// Labels the repository has beyond those on its issues.
    pub labels: Vec<String>,
    /// Issue types the repository has beyond those on its issues.
    pub issue_types: Vec<String>,
    /// The repository's GitHub Projects (v2): `{number, title, owner: {login}}`.
    pub projects: Vec<serde_json::Value>,
    /// The token lacks `read:project`: project reads fail with
    /// `INSUFFICIENT_SCOPES`.
    pub no_project_scope: bool,
    /// The repository's milestones: `{number, title}`.
    pub milestones: Vec<serde_json::Value>,
    /// Labels a create drops, as GitHub does for an account without push
    /// access (a test of the warning when a new issue misses its rule).
    pub drop_labels: Vec<String>,
    /// The query of every search a `BoardSearch` started (its first page), in
    /// order: what a test counts to assert one search per cold read.
    pub searches: Vec<String>,
}

impl GhWorld {
    /// Mark issue `n` changed (its `updated_at` bumped), so the next board
    /// delta returns it.
    pub fn touch(&mut self, n: i64) {
        let at = self.tick();
        if let Some(issue) = self.issue_mut(n) {
            issue["updated_at"] = json!(at);
        }
        self.touched.insert(n);
    }

    /// Every label name the repository has (on an issue or listed).
    fn label_names(&self) -> Vec<String> {
        let mut out: Vec<String> = self.labels.clone();
        for i in &self.issues {
            for l in i["labels"].as_array().into_iter().flatten() {
                if let Some(n) = l["name"].as_str() {
                    out.push(n.to_string());
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// Every login on an issue (author or assignee).
    fn logins(&self) -> Vec<String> {
        let mut out = vec!["ada".to_string()];
        for i in &self.issues {
            out.extend(i["user"]["login"].as_str().map(str::to_string));
            for a in i["assignees"].as_array().into_iter().flatten() {
                out.extend(a["login"].as_str().map(str::to_string));
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// One value per issue, deduplicated.
    fn field_values(&self, f: impl Fn(&serde_json::Value) -> Option<String>) -> Vec<String> {
        let mut out: Vec<String> = self.issues.iter().filter_map(f).collect();
        out.sort();
        out.dedup();
        out
    }

    /// A board-read response: `issues` as GraphQL nodes on one page, with
    /// their count as the connection's `totalCount`.
    fn board_response(&self, issues: Vec<&serde_json::Value>, with_projects: bool) -> String {
        let nodes: Vec<serde_json::Value> = issues.into_iter().map(|i| board_node(i, with_projects)).collect();
        json!({ "data": {
            "rateLimit": { "cost": 1, "remaining": 4999, "resetAt": "2026-08-01T01:00:00Z" },
            "viewer": { "login": "ada" },
            "repository": { "issues": {
                "totalCount": nodes.len(),
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": nodes,
            }},
        }})
        .to_string()
    }

    /// One page of a `BoardSearch`: the open issues `q` matches, most
    /// recently updated first, 100 a page from the `after` offset, and no more
    /// than GitHub's 1,000 in all; `issueCount` is every match.
    fn search_response(&self, q: &str, after: Option<usize>, with_projects: bool) -> String {
        let expr = search::parse(q);
        let mut hits: Vec<&serde_json::Value> = self
            .issues
            .iter()
            .filter(|i| i["pull_request"].is_null() && search::matches(&expr, i))
            .collect();
        hits.sort_by(|a, b| {
            b["updated_at"].as_str().cmp(&a["updated_at"].as_str()).then(b["number"].as_i64().cmp(&a["number"].as_i64()))
        });
        let total = hits.len();
        let start = after.unwrap_or(0);
        let end = (start + 100).min(total).min(1_000);
        let nodes: Vec<serde_json::Value> =
            hits.get(start..end).unwrap_or(&[]).iter().map(|i| board_node(i, with_projects)).collect();
        let more = end < total.min(1_000);
        let open = self.issues.iter().filter(|i| i["state"] == "open").count();
        json!({ "data": {
            "rateLimit": { "cost": 1, "remaining": 4999, "resetAt": "2026-08-01T01:00:00Z" },
            "viewer": { "login": "ada" },
            "repository": { "issues": { "totalCount": open } },
            "search": {
                "issueCount": total,
                "pageInfo": { "hasNextPage": more, "endCursor": more.then(|| end.to_string()) },
                "nodes": nodes,
            },
        }})
        .to_string()
    }

    fn tick(&mut self) -> String {
        self.clock += 1;
        let t0 = chrono::DateTime::parse_from_rfc3339("2026-08-01T00:00:00Z").expect("t0");
        (t0 + chrono::Duration::seconds(self.clock)).to_utc().format("%Y-%m-%dT%H:%M:%SZ").to_string()
    }

    fn issue_mut(&mut self, n: i64) -> Option<&mut serde_json::Value> {
        self.issues.iter_mut().find(|i| i["number"] == n)
    }

    fn by_label(&self, label: &str) -> Vec<&serde_json::Value> {
        self.issues
            .iter()
            .filter(|i| i["labels"].as_array().is_some_and(|l| l.iter().any(|x| x["name"] == label)))
            .collect()
    }

    /// `BoardIssues` and `IssuesByNumber`: each `iN: issue(number: n)` alias
    /// answered from the table, null for a number that names nothing.
    fn issues_by_number(&self, query: &str, with_projects: bool) -> String {
        let mut repo = serde_json::Map::new();
        for line in query.lines().map(str::trim) {
            let Some((alias, rest)) = line.split_once(": issue(number: ") else { continue };
            let n = rest.split(')').next().and_then(|n| n.parse::<i64>().ok());
            let node = self
                .issues
                .iter()
                .find(|i| n.is_some_and(|n| i["number"] == n))
                .map(|i| board_node(i, with_projects))
                .unwrap_or(serde_json::Value::Null);
            repo.insert(alias.to_string(), node);
        }
        json!({ "data": {
            "rateLimit": { "cost": 1, "remaining": 4999, "resetAt": "2026-08-01T01:00:00Z" },
            "repository": repo,
        }})
        .to_string()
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
            let query = args.iter().find_map(|a| a.strip_prefix("query=")).unwrap_or("");
            let name = query
                .trim_start()
                .strip_prefix("query ")
                .or_else(|| query.trim_start().strip_prefix("mutation "))
                .and_then(|q| q.split(['(', ' ', '{']).next())
                .unwrap_or("")
                .to_string();
            w.graphql_calls.push(name.clone());
            let with_projects = query.contains("projectItems");
            if (with_projects || name == "BoardRulesProjects") && w.no_project_scope {
                return Err(shelbi_core::Error::Other(
                    "gh: Your token has not been granted the required scopes to execute this query. \
                     The 'number' field requires one of the following scopes: ['read:project'] \
                     (INSUFFICIENT_SCOPES)"
                        .into(),
                ));
            }
            match name.as_str() {
                "BoardIndex" => {
                    w.touched.clear();
                    let open = w.issues.iter().filter(|i| i["state"] == "open").collect();
                    return Ok(w.board_response(open, with_projects));
                }
                "BoardIndexDelta" => {
                    let touched = std::mem::take(&mut w.touched);
                    let hits = w.issues.iter().filter(|i| i["number"].as_i64().is_some_and(|n| touched.contains(&n))).collect();
                    return Ok(w.board_response(hits, with_projects));
                }
                "BoardClosed" => {
                    let closed = w.issues.iter().filter(|i| i["state"] == "closed").take(50).collect();
                    return Ok(w.board_response(closed, with_projects));
                }
                "BoardRulesCheck" => return Ok(rules_check_response(&w, query)),
                "BoardSearch" => {
                    let f = fields(args);
                    let get = |k: &str| f.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
                    let q = get("q").unwrap_or_default();
                    let after = get("after").and_then(|a| a.parse::<usize>().ok());
                    if after.is_none() {
                        w.searches.push(q.clone());
                        w.touched.clear();
                    }
                    return Ok(w.search_response(&q, after, with_projects));
                }
                "BoardIssues" | "IssuesByNumber" => return Ok(w.issues_by_number(query, with_projects)),
                // GitHub answers with every issue that has the label, up to the
                // query's `first: 2`.
                "IdSearch" => {
                    let q = fields(args).into_iter().find(|(k, _)| k == "q").map(|(_, v)| v).unwrap_or_default();
                    let label = q.split_once("label:\"").and_then(|(_, l)| l.split('"').next()).unwrap_or("");
                    let nodes: Vec<serde_json::Value> =
                        w.by_label(label).into_iter().take(2).map(|i| json!({ "number": i["number"] })).collect();
                    return Ok(json!({ "data": { "rateLimit": { "remaining": 4999 }, "search": { "nodes": nodes } } })
                        .to_string());
                }
                "IssueWhy" => {
                    let f = fields(args);
                    let number = f.iter().find(|(k, _)| k == "number").and_then(|(_, v)| v.parse::<i64>().ok());
                    let hit = w.issues.iter().find(|i| number.is_some_and(|n| i["number"] == n));
                    let node = match hit {
                        None => {
                            return Ok(json!({
                                "data": { "repository": { "issueOrPullRequest": null } },
                                "errors": [{ "type": "NOT_FOUND", "message": "Could not resolve to an issue or pull request" }],
                            })
                            .to_string())
                        }
                        Some(i) if !i["pull_request"].is_null() => json!({ "__typename": "PullRequest" }),
                        Some(i) => {
                            let mut node = board_node(i, with_projects);
                            node["__typename"] = json!("Issue");
                            node
                        }
                    };
                    return Ok(json!({ "data": {
                        "rateLimit": { "cost": 1, "remaining": 4999, "resetAt": "2026-08-01T01:00:00Z" },
                        "repository": { "issueOrPullRequest": node },
                    }})
                    .to_string());
                }
                "NewIssueProjects" => {
                    let nodes: Vec<serde_json::Value> = w
                        .projects
                        .iter()
                        .map(|p| {
                            let mut p = p.clone();
                            p["id"] = json!(format!("PVT_{}", p["number"]));
                            p
                        })
                        .collect();
                    return Ok(json!({ "data": { "repository": { "projectsV2": { "nodes": nodes } } } }).to_string());
                }
                "AddToProject" => {
                    let f = fields(args);
                    let get = |k: &str| f.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone()).unwrap_or_default();
                    let (project, content) = (get("project"), get("content"));
                    let Some(p) = w.projects.iter().find(|p| format!("PVT_{}", p["number"]) == project).cloned() else {
                        return Ok(json!({ "errors": [{ "message": format!("no project {project}") }] }).to_string());
                    };
                    let Some(issue) = w.issues.iter_mut().find(|i| i["node_id"] == content.as_str()) else {
                        return Ok(json!({ "errors": [{ "message": format!("no issue {content}") }] }).to_string());
                    };
                    let mut list = issue["projects"].as_array().cloned().unwrap_or_default();
                    list.push(p);
                    issue["projects"] = json!(list);
                    let n = issue["number"].as_i64().unwrap_or_default();
                    w.touched.insert(n);
                    return Ok(json!({ "data": { "addProjectV2ItemById": { "item": { "id": "PVTI_1" } } } }).to_string());
                }
                "BoardRulesProjects" => {
                    return Ok(json!({ "data": {
                        "rateLimit": { "cost": 1, "remaining": 4999 },
                        "repository": { "projectsV2": { "nodes": w.projects.clone() } },
                    }})
                    .to_string());
                }
                _ => {}
            }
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
            ("GET", Some("milestones"), _, _) => {
                Ok(w.milestones.iter().map(|m| m.to_string()).collect::<Vec<_>>().join("\n"))
            }
            ("POST", Some("issues"), None, _) => {
                let n = w.issues.len() as i64 + 1;
                let mut labels = Vec::new();
                let mut assignees = Vec::new();
                let (mut title, mut body) = (String::new(), String::new());
                let (mut milestone, mut kind) = (serde_json::Value::Null, serde_json::Value::Null);
                for (k, v) in &f {
                    match k.as_str() {
                        "title" => title = v.clone(),
                        "body" => body = v.clone(),
                        "labels[]" if !w.drop_labels.contains(v) => labels.push(json!({ "name": v })),
                        "assignees[]" => assignees.push(json!({ "login": v })),
                        "milestone" => {
                            milestone = w
                                .milestones
                                .iter()
                                .find(|m| m["number"].as_i64().is_some_and(|n| v.parse() == Ok(n)))
                                .cloned()
                                .unwrap_or(serde_json::Value::Null)
                        }
                        "type" => kind = json!({ "name": v }),
                        _ => {}
                    }
                }
                let issue = json!({
                    "number": n, "node_id": format!("I_{n}"), "title": title, "body": body, "state": "open",
                    "labels": labels, "assignees": assignees, "user": { "login": "ada" },
                    "milestone": milestone, "type": kind,
                    "html_url": format!("https://github.com/owner/repo/issues/{n}"),
                    "created_at": at, "updated_at": at,
                });
                w.issues.push(issue.clone());
                w.touched.insert(n);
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
                let out = issue.to_string();
                w.touched.insert(n);
                Ok(out)
            }
            ("POST", Some("issues"), Some(n), Some("assignees")) => {
                let issue = w.issue_mut(n).expect("assigned issue exists");
                let mut assignees = issue["assignees"].as_array().cloned().unwrap_or_default();
                for (_, login) in f.iter().filter(|(k, _)| k == "assignees[]") {
                    if !assignees.iter().any(|a| a["login"] == login.as_str()) {
                        assignees.push(json!({ "login": login }));
                    }
                }
                issue["assignees"] = json!(assignees);
                issue["updated_at"] = json!(at);
                let out = issue.to_string();
                w.touched.insert(n);
                Ok(out)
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
                    let hits = w.by_label(label);
                    return Ok(hits.iter().map(|i| i.to_string()).collect::<Vec<_>>().join("\n"));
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

/// The stub's GitHub search: just enough `ISSUE_ADVANCED` syntax for the
/// queries board rules compile to (`AND` by juxtaposition, `OR`, parentheses,
/// `-` negation, quoted values, and the qualifiers in
/// [`crate::github_search`]).
mod search {
    /// A parsed query.
    pub enum Expr {
        Term { negated: bool, qualifier: String, value: String },
        And(Vec<Expr>),
        Or(Vec<Expr>),
    }

    fn tokens(q: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut quoted = false;
        for c in q.chars() {
            match c {
                '"' => quoted = !quoted,
                '(' | ')' if !quoted => {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                    out.push(c.to_string());
                }
                c if c.is_whitespace() && !quoted => {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                }
                c => cur.push(c),
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
        out
    }

    /// Parse `q` (panics on syntax the stub doesn't know: a test bug).
    pub fn parse(q: &str) -> Expr {
        let toks = tokens(q);
        let mut pos = 0;
        let e = or(&toks, &mut pos);
        assert_eq!(pos, toks.len(), "unparsed search syntax in {q:?}");
        e
    }

    fn or(t: &[String], pos: &mut usize) -> Expr {
        let mut items = vec![and(t, pos)];
        while t.get(*pos).is_some_and(|s| s == "OR") {
            *pos += 1;
            items.push(and(t, pos));
        }
        Expr::Or(items)
    }

    fn and(t: &[String], pos: &mut usize) -> Expr {
        let mut items = Vec::new();
        while let Some(tok) = t.get(*pos) {
            match tok.as_str() {
                "OR" | ")" => break,
                "(" => {
                    *pos += 1;
                    items.push(or(t, pos));
                    assert_eq!(t.get(*pos).map(String::as_str), Some(")"), "unbalanced parentheses");
                    *pos += 1;
                }
                term => {
                    *pos += 1;
                    let (negated, term) = match term.strip_prefix('-') {
                        Some(rest) => (true, rest),
                        None => (false, term),
                    };
                    let (qualifier, value) = term.split_once(':').expect("qualifier:value");
                    items.push(Expr::Term { negated, qualifier: qualifier.into(), value: value.into() });
                }
            }
        }
        Expr::And(items)
    }

    fn names(v: &serde_json::Value, key: &str) -> Vec<String> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x[key].as_str().map(str::to_lowercase))
            .collect()
    }

    fn term(qualifier: &str, value: &str, issue: &serde_json::Value) -> bool {
        let value = value.to_lowercase();
        let value = if value == "@me" { "ada".to_string() } else { value };
        let one = |v: &serde_json::Value| v.as_str().map(str::to_lowercase);
        match qualifier {
            "repo" | "sort" => true,
            "is" => match value.as_str() {
                "issue" => issue["pull_request"].is_null(),
                "open" => issue["state"] == "open",
                other => panic!("stub search: is:{other}"),
            },
            "label" => names(&issue["labels"], "name").contains(&value),
            "assignee" => names(&issue["assignees"], "login").contains(&value),
            "author" => one(&issue["user"]["login"]).as_deref() == Some(value.as_str()),
            "milestone" => one(&issue["milestone"]["title"]).as_deref() == Some(value.as_str()),
            "type" => one(&issue["type"]["name"]).as_deref() == Some(value.as_str()),
            "project" => issue["projects"].as_array().into_iter().flatten().any(|p| {
                format!("{}/{}", p["owner"]["login"].as_str().unwrap_or("owner"), p["number"]).to_lowercase() == value
            }),
            "no" => match value.as_str() {
                "label" => names(&issue["labels"], "name").is_empty(),
                "assignee" => names(&issue["assignees"], "login").is_empty(),
                "milestone" => issue["milestone"].is_null(),
                "project" => issue["projects"].as_array().is_none_or(Vec::is_empty),
                other => panic!("stub search: no:{other}"),
            },
            other => panic!("stub search: unknown qualifier {other}:"),
        }
    }

    /// Whether `issue` (the stub's REST shape) matches `e`.
    pub fn matches(e: &Expr, issue: &serde_json::Value) -> bool {
        match e {
            Expr::Term { negated, qualifier, value } => term(qualifier, value, issue) != *negated,
            Expr::And(items) => items.iter().all(|i| matches(i, issue)),
            Expr::Or(items) => items.iter().any(|i| matches(i, issue)),
        }
    }
}
