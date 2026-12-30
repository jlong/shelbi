use std::cell::RefCell;
use std::path::PathBuf;
use std::process::{ExitStatus, Output};
use std::rc::Rc;

use serde_json::{json, Value};
use shelbi_core::{Column, IssuePr};

use super::*;
use crate::git::fake_gh;

const TICK: Duration = Duration::from_secs(30);

/// One check on a fake PR: name, status, conclusion.
type Check = (&'static str, &'static str, Option<&'static str>);

const PASSED: Check = ("build", "COMPLETED", Some("SUCCESS"));
const FAILED: Check = ("build", "COMPLETED", Some("FAILURE"));
const RUNNING: Check = ("build", "IN_PROGRESS", None);

#[derive(Clone)]
struct FakePr {
    number: u64,
    branch: String,
    head: String,
    merge_state: &'static str,
    /// GitHub Actions checks, all required.
    checks: Vec<Check>,
    /// A green status from something other than GitHub Actions, not required.
    third_party: bool,
    /// What GitHub says instead of this PR's checks.
    error: Option<&'static str>,
}

/// GitHub as the sweep sees it. Counts only what reaches it.
#[derive(Default)]
struct World {
    prs: Vec<FakePr>,
    /// The `gh` calls made, by subcommand.
    calls: Vec<String>,
    /// How many PRs' checks each CI query asked for.
    checks_asked: Vec<usize>,
    /// Fail every call with this on stderr.
    refuse: Option<String>,
}

impl World {
    fn pr(&mut self, number: u64) -> &mut FakePr {
        self.prs.iter_mut().find(|pr| pr.number == number).unwrap()
    }

    fn answer(&mut self, argv: &[&str]) -> Output {
        self.calls.push(argv[1..3].join(" "));
        if let Some(stderr) = &self.refuse {
            return output(1, "", stderr);
        }
        match &argv[1..3] {
            ["repo", "view"] => output(0, "R_1\no/r\nhttps://github.com/o/r\n", ""),
            ["api", "graphql"] => self.graphql(argv),
            other => panic!("unexpected gh call: {other:?}"),
        }
    }

    fn graphql(&mut self, argv: &[&str]) -> Output {
        let field = |name: &str| {
            let prefix = format!("{name}=");
            argv.iter().find_map(|a| a.strip_prefix(prefix.as_str()))
        };
        let query = field("query").unwrap();
        let mut repository = serde_json::Map::from_iter([("id".to_string(), json!("R_1"))]);
        let mut errors = Vec::new();
        let (mut lookups, mut snapshots) = (0, 0);
        while let Some(branch) = field(&format!("head{lookups}")) {
            let i = lookups;
            lookups += 1;
            let open: Vec<Value> = self
                .prs
                .iter()
                .filter(|pr| pr.branch == branch)
                .map(|pr| json!({ "number": pr.number, "url": format!("https://github.com/o/r/pull/{}", pr.number) }))
                .collect();
            repository.insert(format!("open{i}"), json!({ "nodes": open }));
            let Some((_, rest)) = query.split_once(&format!("pr{i}: pullRequest(number: ")) else {
                continue;
            };
            snapshots += 1;
            let number: u64 = rest.split(')').next().unwrap().parse().unwrap();
            assert!(rest.contains(&format!("isRequired(pullRequestNumber: {number})")));
            let pr = self.prs.iter().find(|pr| pr.number == number);
            let error = pr.map_or(Some("Could not resolve to a PullRequest"), |pr| pr.error);
            if let Some(message) = error {
                errors.push(json!({ "message": message, "path": ["repository", format!("pr{i}")] }));
                repository.insert(format!("pr{i}"), Value::Null);
            } else {
                repository.insert(format!("pr{i}"), pr.unwrap().to_json());
            }
        }
        self.checks_asked.push(snapshots);
        // GitHub's own arithmetic: connections opened (one a lookup, two a
        // snapshot) over 100, and never less than one.
        let cost = ((lookups + 2 * snapshots) as f64 / 100.0).round().max(1.0) as u64;
        let mut body = json!({ "data": {
            "rateLimit": { "cost": cost, "remaining": 4000, "resetAt": "2099-01-01T00:00:00Z" },
            "repository": repository,
        }});
        if errors.is_empty() {
            return output(0, &body.to_string(), "");
        }
        // `gh` prints the partial answer and still exits 1.
        body["errors"] = json!(errors);
        output(1, &body.to_string(), "gh: Could not resolve")
    }
}

impl FakePr {
    fn to_json(&self) -> Value {
        let mut nodes: Vec<Value> = self
            .checks
            .iter()
            .map(|(name, status, conclusion)| {
                json!({
                    "__typename": "CheckRun", "name": name, "status": status,
                    "conclusion": conclusion, "detailsUrl": "https://example/build",
                    "isRequired": true, "checkSuite": { "app": { "slug": "github-actions" } },
                })
            })
            .collect();
        if self.third_party {
            nodes.push(json!({
                "__typename": "StatusContext", "context": "Vercel", "state": "SUCCESS",
                "targetUrl": "https://example/vercel", "isRequired": false,
            }));
        }
        json!({
            "state": "OPEN", "baseRefName": "main", "baseRefOid": "base",
            "headRefOid": self.head, "headRepository": { "id": "R_1" },
            "mergeStateStatus": self.merge_state,
            "commits": { "nodes": [{ "commit": {
                "oid": self.head,
                "statusCheckRollup": { "contexts": {
                    "totalCount": nodes.len(), "pageInfo": { "hasNextPage": false }, "nodes": nodes,
                }},
            }}]},
        })
    }
}

#[cfg(unix)]
fn exit_status(code: i32) -> ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    ExitStatus::from_raw(code << 8)
}

#[cfg(windows)]
fn exit_status(code: i32) -> ExitStatus {
    use std::os::windows::process::ExitStatusExt;
    ExitStatus::from_raw(code as u32)
}

fn output(code: i32, stdout: &str, stderr: &str) -> Output {
    Output {
        status: exit_status(code),
        stdout: stdout.into(),
        stderr: stderr.into(),
    }
}

/// A project with a checkout of `github.com/o/r`, a home of its own, and a fake
/// GitHub, with a clock that moves one sweep at a time.
struct Rig {
    project: Project,
    state: ScopedCiState,
    world: Rc<RefCell<World>>,
    now: Instant,
    home: PathBuf,
    _gh: fake_gh::Installed,
    _checkout: tempfile::TempDir,
    _origin: crate::git::test_origin::Remembering,
    _shared: Option<crate::test_lock::SharedHome>,
    alone: Option<crate::test_lock::IsolatedHome>,
}

impl Rig {
    fn new() -> Self {
        Self::in_home(Some(crate::test_lock::shared_home()), None)
    }

    /// With the parking's side effects on, which is a process-wide setting.
    fn with_parking() -> Self {
        let rig = Self::in_home(None, Some(crate::test_lock::isolated_home()));
        shelbi_state::set_test_park_side_effects(true);
        rig
    }

    fn in_home(
        shared: Option<crate::test_lock::SharedHome>,
        alone: Option<crate::test_lock::IsolatedHome>,
    ) -> Self {
        let home = shelbi_state::root().unwrap();
        let checkout = tempfile::tempdir().unwrap();
        let repo = checkout.path().to_path_buf();
        for args in [
            vec!["init", "-q", repo.to_str().unwrap()],
            vec!["-C", repo.to_str().unwrap(), "remote", "add", "origin", "git@github.com:o/r.git"],
        ] {
            assert!(std::process::Command::new("git").args(args).status().unwrap().success());
        }
        let mut project = crate::transition::fixture_project();
        project.machines[0].work_dir = repo;
        let world = Rc::new(RefCell::new(World::default()));
        let github = world.clone();
        Rig {
            project,
            state: ScopedCiState::new(),
            world,
            now: Instant::now(),
            home,
            _gh: fake_gh::install(move |argv| github.borrow_mut().answer(argv)),
            _checkout: checkout,
            _origin: crate::git::test_origin::remember_once_read(),
            _shared: shared,
            alone,
        }
    }

    /// A task in review on branch `b<n>`.
    fn task(&self, n: u64) {
        self.save_task(n, None);
    }

    // `board_seam_gate` reads this file by itself, so it can't see that the whole
    // module is test-only.
    #[cfg(test)]
    fn save_task(&self, n: u64, pr: Option<IssuePr>) {
        let at = chrono::Utc::now();
        let task = Issue {
            id: format!("t{n}"),
            title: format!("t{n}"),
            column: Column::review(),
            priority: 0,
            assigned_to: None,
            workflow: None,
            branch: Some(format!("b{n}")),
            pr,
            depends_on: vec![],
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: at,
            updated_at: at,
            params: Default::default(),
        };
        shelbi_state::save_task(&self.project.name, &task, "").unwrap();
    }

    /// PR `n`, open for branch `b<n>` with head `h<n>`.
    fn open_pr(&self, n: u64, merge_state: &'static str, checks: &[Check]) {
        self.world.borrow_mut().prs.push(FakePr {
            number: n,
            branch: format!("b{n}"),
            head: format!("h{n}"),
            merge_state,
            checks: checks.to_vec(),
            third_party: false,
            error: None,
        });
    }

    fn change_pr(&self, n: u64, change: impl FnOnce(&mut FakePr)) {
        change(self.world.borrow_mut().pr(n));
    }

    fn sweep(&mut self) {
        scoped_ci_poll_at(&self.project, &mut self.state, self.now, CI_SETTLE_GRACE).unwrap();
        self.now += TICK;
    }

    /// Sweep for `time`, and return how many calls that made.
    fn sweep_for(&mut self, time: Duration) -> usize {
        let before = self.calls();
        for _ in 0..time.as_secs() / TICK.as_secs() {
            self.sweep();
        }
        self.calls() - before
    }

    fn calls(&self) -> usize {
        self.world.borrow().calls.len()
    }

    /// The `ci` events so far, as `task conclusion head`.
    fn events(&self) -> Vec<String> {
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();
        log.lines()
            .filter(|line| line.contains(" ci pr="))
            .map(|line| {
                let field = |key: &str| line.split_whitespace().find_map(|w| w.strip_prefix(key)).unwrap();
                format!("{} {} {}", field("task="), field("conclusion="), field("head_sha="))
            })
            .collect()
    }

    fn request_log(&self) -> String {
        std::fs::read_to_string(self.home.join("gh-requests.log")).unwrap_or_default()
    }

    /// GraphQL points the request log accounts for, a call with no cost of its
    /// own counting as one (as `shelbi doctor` does).
    fn points(&self) -> u64 {
        self.request_log()
            .lines()
            .map(|line| line.split("cost=").nth(1).map_or(1, |cost| cost.parse().unwrap()))
            .sum()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if self.alone.is_some() {
            shelbi_state::set_test_park_side_effects(false);
        }
    }
}

#[test]
fn an_hour_of_finished_checks_costs_the_same_for_one_pr_as_for_25() {
    let hour = |prs: u64| {
        let mut rig = Rig::new();
        for n in 1..=prs {
            rig.task(n);
            // Finished isn't always a verdict: a PR that passed but waits for a
            // review, or is behind its base, has nothing left to report either.
            match n % 4 {
                0 => rig.open_pr(n, "BLOCKED", &[PASSED]),
                1 => rig.open_pr(n, "CLEAN", &[PASSED]),
                2 => rig.open_pr(n, "BLOCKED", &[FAILED]),
                _ => rig.open_pr(n, "BEHIND", &[PASSED]),
            }
        }
        rig.sweep_for(Duration::from_secs(3600));
        let reported = (1..=prs).filter(|n| matches!(n % 4, 1 | 2)).count();
        assert_eq!(rig.events().len(), reported, "one event per verdict");
        let log = rig.request_log();
        assert_eq!(log.lines().count(), rig.calls(), "every call is recorded: {log}");
        assert_eq!(log.matches("caller=ci-poll").count(), rig.calls() - 1, "{log}");
        assert_eq!(log.matches("caller=repo-view").count(), 1, "{log}");
        rig.points()
    };
    let (one, many) = (hour(1), hour(25));
    // 30 full sweeps, the repository lookup, and the first minute or so.
    assert!(many < 40, "25 PRs spent {many} points in an hour");
    // The blocked ones take until the settle grace to count as settled.
    assert!(many - one <= 2, "1 PR spent {one} points, 25 spent {many}");
}

#[test]
fn nothing_in_review_makes_no_call() {
    let mut rig = Rig::new();
    rig.open_pr(1, "CLEAN", &[PASSED]);
    assert_eq!(rig.sweep_for(Duration::from_secs(600)), 0);
}

#[test]
fn a_check_that_finishes_is_reported_on_the_next_sweep_and_once() {
    let mut rig = Rig::new();
    rig.task(1);
    rig.open_pr(1, "BLOCKED", &[RUNNING]);
    rig.sweep_for(Duration::from_secs(600));
    assert!(rig.events().is_empty());

    rig.change_pr(1, |pr| (pr.merge_state, pr.checks) = ("CLEAN", vec![PASSED]));
    rig.sweep();
    assert_eq!(rig.events(), ["t1 success h1"]);
    rig.sweep_for(Duration::from_secs(600));
    assert_eq!(rig.events().len(), 1);
}

#[test]
fn a_rerun_check_is_noticed_and_its_new_result_reported() {
    let mut rig = Rig::new();
    rig.task(1);
    rig.open_pr(1, "BLOCKED", &[FAILED]);
    rig.sweep_for(Duration::from_secs(600));
    assert_eq!(rig.events(), ["t1 failure h1"]);

    rig.change_pr(1, |pr| pr.checks = vec![RUNNING]);
    rig.sweep_for(FULL_SWEEP_CADENCE);
    assert_eq!(rig.events().len(), 1, "a restart is no verdict");
    // Noticed: it is read on every sweep again, so the result comes promptly.
    rig.change_pr(1, |pr| (pr.merge_state, pr.checks) = ("CLEAN", vec![PASSED]));
    rig.sweep();
    assert_eq!(rig.events(), ["t1 failure h1", "t1 success h1"]);
}

#[test]
fn a_new_head_is_reported_and_waits_out_the_settle_grace_again() {
    let mut rig = Rig::new();
    rig.task(1);
    rig.open_pr(1, "CLEAN", &[]);
    rig.change_pr(1, |pr| pr.third_party = true);
    // Only a third-party status so far: GitHub Actions may not have attached
    // its run to the head yet.
    rig.sweep();
    let ci = || shelbi_state::pr_status::load("fixture").prs[&1].ci;
    assert_eq!(ci(), Some(PrCi::Pending));
    rig.sweep();
    assert!(rig.events().is_empty(), "green inside the settle grace");
    rig.sweep();
    assert_eq!(rig.events(), ["t1 success h1"]);
    assert_eq!(ci(), Some(PrCi::Passing));
    rig.sweep_for(Duration::from_secs(600));

    rig.change_pr(1, |pr| pr.head = "h2".into());
    while rig.state.watches["t1"].head.as_ref().unwrap().0 != "h2" {
        rig.sweep();
    }
    assert_eq!(rig.events().len(), 1, "green the moment the new head was seen");
    rig.sweep();
    assert_eq!(rig.events().len(), 1);
    rig.sweep();
    assert_eq!(rig.events(), ["t1 success h1", "t1 success h2"]);
}

#[test]
fn only_the_unsettled_prs_are_read_between_full_sweeps() {
    let mut rig = Rig::new();
    for n in 1..=3 {
        rig.task(n);
        rig.open_pr(n, "CLEAN", &[PASSED]);
    }
    rig.change_pr(3, |pr| (pr.merge_state, pr.checks) = ("BLOCKED", vec![RUNNING]));
    // The first sweep finds the PRs, then reads their checks.
    rig.sweep_for(Duration::from_secs(150));
    assert_eq!(rig.world.borrow().checks_asked, [0, 3, 1, 1, 1, 3]);
}

#[test]
fn a_check_stuck_for_an_hour_stops_holding_the_fast_cadence() {
    let mut rig = Rig::new();
    rig.task(1);
    rig.open_pr(1, "BLOCKED", &[RUNNING]);
    rig.sweep_for(STUCK_CHECK + TICK);
    assert_eq!(rig.sweep_for(Duration::from_secs(600)), 5);
}

#[test]
fn a_found_pr_is_recorded_on_its_task() {
    let mut rig = Rig::new();
    rig.task(1);
    rig.open_pr(1, "BLOCKED", &[RUNNING]);
    rig.sweep();
    let task = shelbi_state::load_task(&rig.project.name, "t1").unwrap().task;
    assert_eq!(task.pr, Some(IssuePr::new(1, Some("https://github.com/o/r/pull/1".into()))));
}

#[test]
fn a_pr_opened_after_the_task_settled_is_read_at_once() {
    let mut rig = Rig::new();
    rig.task(1);
    while rig.calls() == 0 || !rig.state.watches["t1"].settled {
        rig.sweep();
    }
    rig.open_pr(1, "CLEAN", &[PASSED]);
    rig.save_task(1, Some(IssuePr::new(1, None)));
    rig.sweep();
    assert_eq!(rig.events(), ["t1 success h1"]);
}

#[test]
fn a_replaced_pr_is_followed_and_a_branch_with_two_is_left_alone() {
    let mut rig = Rig::new();
    rig.task(1);
    rig.open_pr(1, "BLOCKED", &[RUNNING]);
    rig.sweep();

    let second = FakePr { number: 7, head: "h7".into(), ..rig.world.borrow_mut().pr(1).clone() };
    rig.world.borrow_mut().prs.push(second);
    rig.change_pr(1, |pr| (pr.merge_state, pr.checks) = ("CLEAN", vec![PASSED]));
    rig.sweep();
    assert!(rig.events().is_empty(), "which of the two is the task's?");

    rig.world.borrow_mut().prs.remove(0);
    rig.change_pr(7, |pr| (pr.merge_state, pr.checks) = ("CLEAN", vec![PASSED]));
    rig.sweep();
    assert_eq!(rig.events(), ["t1 success h7"]);
}

#[test]
fn one_unreadable_pr_does_not_hold_up_the_rest() {
    let mut rig = Rig::new();
    for n in 1..=3 {
        rig.task(n);
        rig.open_pr(n, "CLEAN", &[PASSED]);
    }
    rig.change_pr(2, |pr| pr.error = Some("Resource not accessible"));
    rig.sweep();
    assert_eq!(rig.events(), ["t1 success h1", "t3 success h3"]);
    // Nor does it keep the sweep at its fast cadence for good.
    rig.sweep_for(Duration::from_secs(300));
    assert_eq!(rig.sweep_for(Duration::from_secs(600)), 5);
}

#[test]
fn more_prs_than_fit_one_query_are_all_read() {
    let mut rig = Rig::new();
    for n in 1..=30 {
        rig.task(n);
        rig.open_pr(n, "CLEAN", &[PASSED]);
    }
    rig.sweep();
    assert_eq!(rig.events().len(), 30);
    assert_eq!(rig.world.borrow().checks_asked, [0, 0, 25, 5]);
}

#[test]
fn a_rate_limit_parks_the_sweep_with_everything_else() {
    let mut rig = Rig::with_parking();
    rig.task(1);
    rig.open_pr(1, "BLOCKED", &[RUNNING]);
    rig.sweep();
    let before = rig.calls();

    rig.world.borrow_mut().refuse = Some("gh: API rate limit exceeded for user ID 1.".into());
    assert_eq!(rig.sweep_for(Duration::from_secs(600)), 1, "one refusal, then parked");
    assert_eq!(rig.calls(), before + 1);
    assert!(rig.request_log().ends_with("caller=ci-poll outcome=err:ratelimit\n"));
    let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
    assert_eq!(log.matches("board rate-limited").count(), 1, "{log}");
}
