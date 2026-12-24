//! A small stateful Linear simulator: `Issues` is answered by evaluating the
//! request's filter over an in-memory team, and the mutations apply to it, so
//! every `LinearStore` call round-trips for real. Workspace reads (viewer,
//! teams, states, members) come from the bundled fixtures
//! (`tests/fixtures/linear/`).
//!
//! Use [`Sim::client`] for one store, or [`Sim::install`] to route every
//! `LinearClient` in the process to it (the CLI, the daemon, a store resolved
//! from project config), as [`crate::linear_client::FakeLinear::install`]
//! does for the stateless fixtures.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};
use serde_json::{json, Value};

use crate::linear_client::{
    fixture, LinearClient, LinearRequest, LinearResponse, LinearRunner, RetryPolicy, TransportFailure,
};
use crate::SecretToken;


/// What the runner does with the next request for an operation.
pub enum Fault {
    /// Answer with this response instead.
    Reply(LinearResponse),
    /// Apply the request, then fail as a timeout (the write landed, the
    /// response was lost).
    ApplyThenTimeout,
    /// Fail as a timeout without applying anything.
    Timeout,
}

#[derive(Default)]
pub struct World {
    pub issues: Vec<Value>,
    pub comments: BTreeMap<String, Vec<Value>>,
    calls: Vec<LinearRequest>,
    faults: BTreeMap<String, VecDeque<Fault>>,
    next_number: i64,
    /// Seconds past [`t0`] of the last write.
    pub clock: i64,
}

/// The stateful Linear simulator, shared with other modules' tests (a
/// migration onto Linear from another backend).
#[derive(Clone)]
pub struct Sim(Arc<Mutex<World>>);

pub fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 10, 0, 0, 0).unwrap()
}

fn states() -> Vec<Value> {
    let v: Value = serde_json::from_str(fixture("TeamStates").unwrap()).unwrap();
    v["data"]["team"]["states"]["nodes"].as_array().unwrap().clone()
}

pub fn state(id: &str) -> Value {
    let s = states().into_iter().find(|s| s["id"] == id).expect("known state");
    json!({ "id": s["id"], "name": s["name"], "type": s["type"] })
}

pub fn user(id: &str) -> Value {
    let v: Value = serde_json::from_str(fixture("TeamMembers").unwrap()).unwrap();
    let u = v["data"]["team"]["members"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == id)
        .cloned()
        .expect("known member");
    json!({ "id": u["id"], "name": u["name"], "displayName": u["displayName"], "email": u["email"] })
}

impl Default for Sim {
    fn default() -> Self {
        Self::new()
    }
}

impl Sim {
    pub fn new() -> Self {
        let world = World {
            next_number: 1,
            ..Default::default()
        };
        Sim(Arc::new(Mutex::new(world)))
    }

    pub fn w(&self) -> std::sync::MutexGuard<'_, World> {
        self.0.lock().unwrap()
    }

    pub fn client(&self) -> LinearClient {
        let sim = self.clone();
        let runner: LinearRunner = Arc::new(move |req, _| sim.answer(req));
        LinearClient::with_runner(
            SecretToken::new("lin_api_sim".into(), crate::issue_auth::TokenSource::Keychain),
            runner,
        )
        .retry_policy(RetryPolicy {
            attempts: 2,
            base_delay: std::time::Duration::ZERO,
        })
    }

    /// Route every `LinearClient` in the process to this simulator (and put
    /// the fake key in a fake keychain) until the guard drops, so a store
    /// resolved from project config, the CLI and the daemon all see one team.
    /// Serialize on the crate's test lock, as with `FakeLinear::install`.
    pub fn install(&self) -> crate::linear_client::FakeLinearGuard {
        let sim = self.clone();
        crate::linear_client::install_runner(move |req, _| sim.answer(req))
    }

    pub fn fault(&self, op: &str, fault: Fault) {
        self.w().faults.entry(op.into()).or_default().push_back(fault);
    }

    pub fn calls(&self, op: &str) -> Vec<LinearRequest> {
        self.w().calls.iter().filter(|c| c.operation == op).cloned().collect()
    }

    fn tick(w: &mut World) -> String {
        w.clock += 1;
        (t0() + ChronoDuration::seconds(w.clock)).to_rfc3339()
    }

    /// Seed an issue straight into the team (as if made in Linear).
    pub fn seed(&self, title: &str, state_id: &str, sort: f64, extra: Value) -> String {
        let mut w = self.w();
        let n = w.next_number;
        w.next_number += 1;
        let at = Self::tick(&mut w);
        let mut issue = json!({
            "id": format!("uuid-{n}"),
            "identifier": format!("ENG-{n}"),
            "number": n,
            "title": title,
            "description": "",
            "sortOrder": sort,
            "url": format!("https://linear.app/acme/issue/ENG-{n}"),
            "createdAt": at,
            "updatedAt": at,
            "archivedAt": null,
            "state": state(state_id),
            "assignee": user("user-ada"),
            "labels": { "nodes": [] },
            "project": null,
            "attachments": { "nodes": [] },
            "team": { "id": "team-eng" },
        });
        if let Value::Object(extra) = extra {
            for (k, v) in extra {
                issue[k] = v;
            }
        }
        let id = issue["id"].as_str().unwrap().to_string();
        w.issues.push(issue);
        id
    }

    /// Change an issue in place (as if edited in Linear), bumping updatedAt.
    pub fn edit(&self, uuid: &str, f: impl FnOnce(&mut Value)) {
        let mut w = self.w();
        let at = Self::tick(&mut w);
        let issue = w.issues.iter_mut().find(|i| i["id"] == uuid).unwrap();
        f(issue);
        issue["updatedAt"] = json!(at);
    }

    pub fn issue(&self, uuid: &str) -> Value {
        self.w().issues.iter().find(|i| i["id"] == uuid).cloned().unwrap()
    }

    /// Answer one request: apply it to the team, or play a queued fault.
    pub fn answer(&self, req: &LinearRequest) -> std::result::Result<LinearResponse, TransportFailure> {
        let fault = {
            let mut w = self.w();
            w.calls.push(req.clone());
            w.faults.get_mut(&req.operation).and_then(VecDeque::pop_front)
        };
        match fault {
            Some(Fault::Reply(r)) => return Ok(r),
            Some(Fault::Timeout) => return Err(TransportFailure::Timeout("sim".into())),
            Some(Fault::ApplyThenTimeout) => {
                let _ = self.apply(req);
                return Err(TransportFailure::Timeout("sim".into()));
            }
            None => {}
        }
        Ok(LinearResponse::ok(self.apply(req).to_string()))
    }

    fn apply(&self, req: &LinearRequest) -> Value {
        let v = &req.variables;
        let data = match req.operation.as_str() {
            "Issues" => self.issues(v),
            "SearchIssues" => self.search(v),
            "IssueCreate" => self.create(v),
            "IssueUpdate" => {
                let issue = self.update(v["id"].as_str().unwrap(), &v["input"]);
                json!({ "issueUpdate": { "success": true, "issue": issue } })
            }
            "AttachmentCreate" => {
                let att = self.attach(&v["input"]);
                json!({ "attachmentCreate": { "success": true, "attachment": att } })
            }
            "IssueComments" => self.comments(v),
            "CommentCreate" => self.comment(&v["input"]),
            op => {
                let body: Value = serde_json::from_str(fixture(op).expect("fixture")).unwrap();
                return body;
            }
        };
        json!({ "data": data })
    }

    fn issues(&self, v: &Value) -> Value {
        let w = self.w();
        let mut hits: Vec<&Value> = w
            .issues
            .iter()
            .filter(|i| v["includeArchived"] == true || i["archivedAt"].is_null())
            .filter(|i| v["filter"].is_null() || eval(i, &v["filter"]))
            .collect();
        let key = if v["orderBy"] == "updatedAt" { "updatedAt" } else { "createdAt" };
        hits.sort_by(|a, b| b[key].as_str().cmp(&a[key].as_str()).then(b["number"].as_i64().cmp(&a["number"].as_i64())));
        let start: usize = v["after"].as_str().map(|c| c.parse().unwrap()).unwrap_or(0);
        let first = v["first"].as_u64().unwrap_or(50) as usize;
        let page: Vec<Value> = hits.iter().skip(start).take(first).map(|i| (*i).clone()).collect();
        let end = start + page.len();
        json!({ "issues": { "nodes": page, "pageInfo": {
            "hasNextPage": end < hits.len(), "endCursor": end.to_string() } } })
    }

    /// `searchIssues`: a case-insensitive substring match on title or
    /// description within the filter, newest first, with `totalCount`.
    fn search(&self, v: &Value) -> Value {
        let term = v["term"].as_str().unwrap().to_lowercase();
        let w = self.w();
        let mut hits: Vec<&Value> = w
            .issues
            .iter()
            .filter(|i| i["archivedAt"].is_null())
            .filter(|i| v["filter"].is_null() || eval(i, &v["filter"]))
            .filter(|i| {
                ["title", "description"]
                    .iter()
                    .any(|f| i[*f].as_str().unwrap_or("").to_lowercase().contains(&term))
            })
            .collect();
        hits.sort_by(|a, b| b["number"].as_i64().cmp(&a["number"].as_i64()));
        let start: usize = v["after"].as_str().map(|c| c.parse().unwrap()).unwrap_or(0);
        let first = v["first"].as_u64().unwrap_or(50) as usize;
        let page: Vec<Value> = hits.iter().skip(start).take(first).map(|i| (*i).clone()).collect();
        let end = start + page.len();
        json!({ "searchIssues": { "totalCount": hits.len(), "nodes": page, "pageInfo": {
            "hasNextPage": end < hits.len(), "endCursor": end.to_string() } } })
    }

    fn create(&self, v: &Value) -> Value {
        let input = &v["input"];
        let mut w = self.w();
        let n = w.next_number;
        w.next_number += 1;
        let at = Self::tick(&mut w);
        let labels: Vec<Value> = input["labelIds"]
            .as_array()
            .map(|ls| ls.iter().map(|l| json!({ "id": l })).collect())
            .unwrap_or_default();
        let issue = json!({
            "id": input["id"],
            "identifier": format!("ENG-{n}"),
            "number": n,
            "title": input["title"],
            "description": input["description"],
            "sortOrder": input["sortOrder"],
            "url": format!("https://linear.app/acme/issue/ENG-{n}"),
            "createdAt": at,
            "updatedAt": at,
            "archivedAt": null,
            "state": state(input["stateId"].as_str().unwrap()),
            "assignee": input["assigneeId"].as_str().map(user),
            "labels": { "nodes": labels },
            "project": input["projectId"].as_str().map(|p| json!({ "id": p })),
            "projectMilestone": input["projectMilestoneId"].as_str().map(|m| json!({ "id": m })),
            "cycle": input["cycleId"].as_str().map(|c| json!({ "id": c })),
            "priority": input["priority"].as_u64().unwrap_or(0),
            "creator": user("user-ada"),
            "attachments": { "nodes": [] },
            "team": { "id": input["teamId"] },
        });
        w.issues.push(issue.clone());
        drop(w);
        let mut data = json!({ "issueCreate": { "success": true, "issue": issue } });
        if !v["attachment"].is_null() {
            data["attachmentCreate"] = json!({ "success": true, "attachment": self.attach(&v["attachment"]) });
        }
        data
    }

    fn update(&self, id: &str, input: &Value) -> Value {
        let mut w = self.w();
        let at = Self::tick(&mut w);
        let issue = w
            .issues
            .iter_mut()
            .find(|i| i["id"] == id || i["identifier"] == id)
            .expect("issue to update");
        for (k, val) in input.as_object().unwrap() {
            match k.as_str() {
                "stateId" => issue["state"] = state(val.as_str().unwrap()),
                "assigneeId" => issue["assignee"] = user(val.as_str().unwrap()),
                other => issue[other] = val.clone(),
            }
        }
        issue["updatedAt"] = json!(at);
        issue.clone()
    }

    fn attach(&self, input: &Value) -> Value {
        let mut w = self.w();
        let issue = w
            .issues
            .iter_mut()
            .find(|i| i["id"] == input["issueId"])
            .expect("issue to attach to");
        let att = json!({
            "id": format!("att-{}", input["url"].as_str().unwrap()),
            "url": input["url"],
            "metadata": input["metadata"],
        });
        let nodes = issue["attachments"]["nodes"].as_array_mut().unwrap();
        nodes.retain(|a| a["url"] != input["url"]);
        nodes.push(att.clone());
        att
    }

    fn comments(&self, v: &Value) -> Value {
        let w = self.w();
        let nodes: Vec<Value> = w
            .comments
            .get(v["id"].as_str().unwrap())
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|c| v["filter"].is_null() || eval(c, &v["filter"]))
            .collect();
        json!({ "issue": { "comments": { "nodes": nodes,
            "pageInfo": { "hasNextPage": false, "endCursor": null } } } })
    }

    fn comment(&self, input: &Value) -> Value {
        let mut w = self.w();
        let at = Self::tick(&mut w);
        let c = json!({ "id": input["id"], "body": input["body"], "createdAt": at, "user": user("user-ada") });
        let issue_id = input["issueId"].as_str().unwrap().to_string();
        w.comments.entry(issue_id.clone()).or_default().push(c.clone());
        if let Some(i) = w.issues.iter_mut().find(|i| i["id"] == issue_id) {
            i["updatedAt"] = json!(at);
        }
        json!({ "commentCreate": { "success": true, "comment": c } })
    }
}

/// Evaluate the subset of Linear's filter language the store sends
/// (including what compiled board rules use: `or`, `every`, `length`, `null`,
/// `neq` and the number comparators).
pub fn eval(value: &Value, filter: &Value) -> bool {
    let Some(conds) = filter.as_object() else {
        return true;
    };
    let num = |v: &Value| v.as_f64();
    conds.iter().all(|(k, cond)| match k.as_str() {
        "and" => cond.as_array().unwrap().iter().all(|c| eval(value, c)),
        "or" => cond.as_array().unwrap().iter().any(|c| eval(value, c)),
        "eq" => same(value, cond),
        "neq" => !same(value, cond),
        "in" => cond.as_array().unwrap().iter().any(|c| same(value, c)),
        "nin" => !cond.as_array().unwrap().iter().any(|c| same(value, c)),
        "null" => value.is_null() == cond.as_bool().unwrap(),
        "gt" => match (num(value), num(cond)) {
            (Some(a), Some(b)) => a > b,
            _ => date(value) > date(cond),
        },
        "gte" => match (num(value), num(cond)) {
            (Some(a), Some(b)) => a >= b,
            _ => date(value) >= date(cond),
        },
        "lt" => num(value).zip(num(cond)).is_some_and(|(a, b)| a < b),
        "lte" => num(value).zip(num(cond)).is_some_and(|(a, b)| a <= b),
        "startsWith" => value.as_str().is_some_and(|s| s.starts_with(cond.as_str().unwrap())),
        "endsWith" => value.as_str().is_some_and(|s| s.ends_with(cond.as_str().unwrap())),
        "some" => value.as_array().is_some_and(|a| a.iter().any(|e| eval(e, cond))),
        "every" => value.as_array().is_none_or(|a| a.iter().all(|e| eval(e, cond))),
        "length" => eval(&json!(value.as_array().map_or(0, Vec::len)), cond),
        "labels" | "attachments" => eval(&value[k]["nodes"], cond),
        field => {
            let v = &value[field];
            if v.is_null() {
                unset_passes(cond)
            } else {
                eval(v, cond)
            }
        }
    })
}

/// Linear's answer for a filter on an unset relation (no assignee, no
/// project): `null: true` holds, and so do the negations (`neq`, `nin`),
/// which "is not X" includes; every positive test fails.
fn unset_passes(filter: &Value) -> bool {
    let Some(conds) = filter.as_object() else {
        return true;
    };
    conds.iter().all(|(k, cond)| match k.as_str() {
        "null" => cond.as_bool() == Some(true),
        "neq" | "nin" => true,
        "and" => cond.as_array().unwrap().iter().all(unset_passes),
        "or" => cond.as_array().unwrap().iter().any(unset_passes),
        "id" | "number" | "name" => unset_passes(cond),
        _ => false,
    })
}

fn same(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

fn date(v: &Value) -> DateTime<Utc> {
    v.as_str().unwrap().parse().unwrap()
}
