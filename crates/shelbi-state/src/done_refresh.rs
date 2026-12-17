//! Refreshing the saved done history (`done-history.json`) behind the reads
//! that serve it.
//!
//! A tracker project's closed issues are read a page at a time, and the first
//! page is saved ([`crate::done_history`]). A saved page is worth showing
//! whatever its age, so nothing that has one waits for the tracker: the read
//! serves it and asks for a [`refresh`](DoneHistoryCache::refresh), which runs
//! on its own thread and publishes into the file when it lands. This module
//! owns that refresh: at most one per project at a time, what the last one
//! failed with, and when the next may start.
//!
//! - A refresh that failed waits out the board's refresh cadence before the
//!   next one (the boards read their history every second or so), unless the
//!   user asks for one. A rate limit needs nothing more here: the tracker
//!   clients park on one themselves, and a parked read fails without touching
//!   the network.
//! - A failure is remembered against the page it failed to replace. Once any
//!   process publishes a newer page, that page has nothing wrong with it.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use shelbi_core::{IssueTrackerBackend, IssueTrackerConfig, Result};

use crate::done_history::{self, DoneHistory, StaleHistory};
use crate::issue_store::ClosedPage;
use crate::IssueFile;

/// Reads the history's first page from the tracker, on the refresh's thread.
pub(crate) type FetchHistory = Arc<dyn Fn() -> Result<ClosedPage> + Send + Sync>;

/// How long a one-shot read (the CLI, a Zen judgment) waits for an old page's
/// refresh before it takes the page as it is.
const ONE_SHOT_WAIT: Duration = Duration::from_secs(10);

/// One project's saved history and its refresh.
pub(crate) struct DoneHistoryCache {
    project: String,
    /// The tracker the project uses now, as the board index stamps it
    /// ([`crate::board_index::expected_board_repo`]).
    repo: Option<String>,
    backend: IssueTrackerBackend,
    /// How long after a failure the next refresh may start.
    pub(crate) retry_after: Duration,
    /// How long [`page_for_one_shot`](Self::page_for_one_shot) waits.
    pub(crate) one_shot_wait: Duration,
    pub(crate) fetch: FetchHistory,
}

/// A refresh's shared state, per saved page ([`slot`]).
#[derive(Default)]
struct Slot {
    state: Mutex<SlotState>,
    settled: Condvar,
}

#[derive(Default)]
struct SlotState {
    running: bool,
    /// The running refresh is one the user asked for.
    asked: bool,
    failure: Option<Failure>,
}

struct Failure {
    /// The page it failed to replace (its `fetched_at`); `None` when there
    /// was none.
    page: Option<String>,
    error: String,
    at: Instant,
}

impl Slot {
    fn lock(&self) -> MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A refresh under way. Settles its slot when it finishes, or on drop when it
/// couldn't (its thread didn't start, or panicked), so no refresh is ever
/// left "running" with nothing behind it.
struct Run {
    slot: Arc<Slot>,
    page: Option<String>,
    outcome: Option<std::result::Result<(), String>>,
}

impl Run {
    /// The refresh ended with `outcome` (the drop settles the slot with it).
    fn finish(mut self, outcome: std::result::Result<(), String>) {
        self.outcome = Some(outcome);
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let outcome = self
            .outcome
            .take()
            .unwrap_or_else(|| Err("the refresh stopped before it finished".into()));
        let mut state = self.slot.lock();
        state.running = false;
        state.asked = false;
        state.failure = outcome.err().map(|error| Failure {
            page: self.page.take(),
            error,
            at: Instant::now(),
        });
        drop(state);
        self.slot.settled.notify_all();
    }
}

impl DoneHistoryCache {
    pub(crate) fn new(project: &str, cfg: &IssueTrackerConfig) -> Self {
        let fetch: FetchHistory = {
            // Its own store, as the open board's refresh builds: the trait
            // carries no `Send + Sync` bound to share one across threads.
            let (project, cfg) = (project.to_string(), cfg.clone());
            Arc::new(move || crate::issue_store::build_store(&project, &cfg)?.closed_page(None))
        };
        Self {
            project: project.to_string(),
            repo: crate::board_index::expected_board_repo(cfg),
            backend: cfg.backend,
            retry_after: Duration::from_secs(cfg.refresh_interval_secs()),
            one_shot_wait: ONE_SHOT_WAIT,
            fetch,
        }
    }

    /// The saved page, whatever its age. `None` when there is none to show:
    /// nothing saved, a torn file, one whose age can't be told, or the history
    /// of a tracker the project no longer uses.
    fn saved(&self) -> Option<DoneHistory> {
        done_history::read_done_history(&self.project)
            .filter(|h| h.fetched_at().is_some() && h.belongs_to(self.repo.as_deref(), self.backend))
    }

    /// The first page for a surface that stays up (a board): the saved page at
    /// once, refreshed behind it when it's old. Only with nothing saved does it
    /// wait for the tracker. `asked` is the user's Retry, which doesn't wait
    /// out the last failure.
    pub(crate) fn page_for_board(&self, asked: bool) -> Result<ClosedPage> {
        let Some(saved) = self.saved() else {
            self.refresh(asked, None);
            self.wait(None);
            return match self.saved() {
                Some(history) => Ok(history.to_page()),
                None => Err(shelbi_core::Error::Other(
                    self.slot()
                        .lock()
                        .failure
                        .as_ref()
                        .map_or_else(|| "the history couldn't be saved".into(), |f| f.error.clone()),
                )),
            };
        };
        let mut page = saved.to_page();
        if !saved.is_fresh() {
            self.refresh(asked, Some(&saved.fetched_at));
            page.stale = self.stale(&saved);
        }
        Ok(page)
    }

    /// The first page for a process that ends with the read (the CLI), or a
    /// judgment made on it (Zen): an old page is read again first, and served
    /// as it is (saying so, [`ClosedPage::stale`]) when the tracker fails or
    /// takes too long. `live` reads the tracker when nothing is saved.
    pub(crate) fn page_for_one_shot(&self, live: impl FnOnce() -> Result<ClosedPage>) -> Result<ClosedPage> {
        let Some(old) = self.saved() else {
            let before = done_history::read_done_history(&self.project);
            let page = live()?;
            // Best-effort: on a publish failure serve what was fetched.
            return Ok(self.publish(before.as_ref(), &page).unwrap_or(page));
        };
        if old.is_fresh() {
            return Ok(old.to_page());
        }
        self.refresh(false, Some(&old.fetched_at));
        self.wait(Some(self.one_shot_wait));
        // Read again either way: an issue finished meanwhile is in the file.
        let saved = self.saved().unwrap_or(old);
        let mut page = saved.to_page();
        if !saved.is_fresh() {
            page.stale = self.stale(&saved).or_else(|| {
                Some(StaleHistory {
                    fetched_at: saved.fetched_at()?,
                    error: format!("no answer after {}s", self.one_shot_wait.as_secs()),
                    retrying: false,
                })
            });
        }
        Ok(page)
    }

    /// What to say about `saved`, an old page: `None` until a refresh of it
    /// has failed, so one that's merely running says nothing.
    fn stale(&self, saved: &DoneHistory) -> Option<StaleHistory> {
        let slot = self.slot();
        let state = slot.lock();
        let failure = state
            .failure
            .as_ref()
            .filter(|f| f.page.as_deref() == Some(saved.fetched_at.as_str()))?;
        Some(StaleHistory {
            fetched_at: saved.fetched_at()?,
            error: failure.error.clone(),
            retrying: state.running && state.asked,
        })
    }

    /// Start a refresh of `page` (the saved page's `fetched_at`), unless one is
    /// running or the last one failed too recently. `asked` skips that wait.
    fn refresh(&self, asked: bool, page: Option<&str>) {
        let slot = self.slot();
        let mut state = slot.lock();
        if state.running {
            state.asked |= asked;
            return;
        }
        let waiting = state
            .failure
            .as_ref()
            .is_some_and(|f| f.page.as_deref() == page && f.at.elapsed() < self.retry_after);
        if waiting && !asked {
            return;
        }
        state.running = true;
        state.asked = asked;
        drop(state);

        let run = Run {
            slot,
            page: page.map(str::to_string),
            outcome: None,
        };
        let job = Self {
            project: self.project.clone(),
            repo: self.repo.clone(),
            fetch: Arc::clone(&self.fetch),
            ..*self
        };
        // A thread that can't start drops `run`, which settles the slot.
        let _ = std::thread::Builder::new()
            .name("shelbi-done-history".into())
            .spawn(move || {
                let before = done_history::read_done_history(&job.project);
                let outcome = (job.fetch)().and_then(|page| job.publish(before.as_ref(), &page));
                if let Err(e) = &outcome {
                    tracing::debug!(project = %job.project, error = %e, "done history refresh failed");
                }
                run.finish(outcome.map(|_| ()).map_err(|e| reason(job.backend, &e)));
            });
    }

    /// Wait for the running refresh, if any, up to `limit`.
    fn wait(&self, limit: Option<Duration>) {
        let slot = self.slot();
        let state = slot.lock();
        match limit {
            Some(limit) => drop(slot.settled.wait_timeout_while(state, limit, |s| s.running)),
            None => drop(slot.settled.wait_while(state, |s| s.running)),
        }
    }

    /// Publish `page`, fetched with no lock held, over the saved one, keeping
    /// any issue finished while the fetch ran. `before` is the file as it was
    /// when the fetch started: an id in the file now, but in neither `before`
    /// nor `page`, was written through by
    /// [`done_history::patch_done_history_issue`] meanwhile, and is exactly the
    /// just-merged issue to keep. Answers the page as published.
    fn publish(&self, before: Option<&DoneHistory>, page: &ClosedPage) -> Result<ClosedPage> {
        let seen: HashSet<&str> = before
            .iter()
            .flat_map(|h| h.issues.iter())
            .chain(&page.issues)
            .map(|f| f.task.id.as_str())
            .collect();
        done_history::update_done_history(&self.project, |current| {
            let mut history = DoneHistory::from_page(page);
            history.repo.clone_from(&self.repo);
            // A file another tracker's fetch replaced meanwhile has none of
            // this tracker's issues to keep.
            let current = current.filter(|c| {
                before.is_some_and(|b| b.fetched_at == c.fetched_at)
                    || c.belongs_to(self.repo.as_deref(), self.backend)
            });
            if let Some(current) = current {
                // Newest-closed first, in their order in the file.
                let mut merged: Vec<IssueFile> = current
                    .issues
                    .into_iter()
                    .filter(|f| !seen.contains(f.task.id.as_str()))
                    .collect();
                merged.append(&mut history.issues);
                history.issues = merged;
            }
            let out = history.to_page();
            Ok((history, out))
        })
    }

    /// This project's refresh state, shared by every store on it in the
    /// process. Keyed by the file and the tracker, so a tracker the project
    /// just left has no say in the new one's refresh.
    fn slot(&self) -> Arc<Slot> {
        static SLOTS: OnceLock<Mutex<HashMap<String, Arc<Slot>>>> = OnceLock::new();
        let file = done_history::done_history_path(&self.project)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| self.project.clone());
        let key = format!("{file}\n{}", self.repo.as_deref().unwrap_or_default());
        let mut slots = SLOTS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Arc::clone(slots.entry(key).or_default())
    }
}

/// Why the tracker couldn't be read, in one line for a person: a `gh` failure
/// carries the whole command, query included, which the log has.
fn reason(backend: IssueTrackerBackend, e: &shelbi_core::Error) -> String {
    let why = match backend {
        IssueTrackerBackend::Github => crate::github_store::gh_failure_reason(e),
        _ => e.to_string(),
    };
    crate::board_index::sanitize_refresh_error(&why)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    use shelbi_core::{GithubConnection, Issue, LinearConnection};

    use super::*;
    use crate::linear_client::test_home;
    use crate::IssueHome;

    const P: &str = "p";

    fn github(repo: &str) -> IssueTrackerConfig {
        IssueTrackerConfig {
            backend: IssueTrackerBackend::Github,
            github: Some(GithubConnection { repo: repo.into() }),
            ..Default::default()
        }
    }

    fn linear() -> IssueTrackerConfig {
        IssueTrackerConfig {
            backend: IssueTrackerBackend::Linear,
            linear: Some(LinearConnection::for_team("ENG")),
            ..Default::default()
        }
    }

    fn done(id: &str, backend: IssueTrackerBackend) -> IssueFile {
        let task: Issue = yaml_serde::from_str(&format!(
            "id: {id}\ntitle: {id}\ncolumn: done\npriority: 0\n\
             created_at: 2026-01-01T00:00:00Z\nupdated_at: 2026-01-01T00:00:00Z\n"
        ))
        .expect("issue fixture parses");
        IssueFile {
            task,
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: IssueHome::Tracker {
                backend,
                identifier: None,
                url: None,
                rank: None,
            },
        }
    }

    fn page(ids: &[&str]) -> ClosedPage {
        ClosedPage {
            issues: ids.iter().map(|id| done(id, IssueTrackerBackend::Github)).collect(),
            ..ClosedPage::default()
        }
    }

    fn ids(page: &ClosedPage) -> Vec<&str> {
        page.issues.iter().map(|f| f.task.id.as_str()).collect()
    }

    /// Save `ids` as read `minutes` ago from the tracker `cfg` names.
    fn save(cfg: &IssueTrackerConfig, ids: &[&str], minutes: i64) -> DoneHistory {
        let mut history = DoneHistory::from_page(&ClosedPage {
            issues: ids.iter().map(|id| done(id, cfg.backend)).collect(),
            ..ClosedPage::default()
        })
        .from_tracker(crate::board_index::expected_board_repo(cfg));
        history.fetched_at = (chrono::Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339();
        done_history::write_done_history(P, &history).unwrap();
        history
    }

    /// `P`'s history on `owner/repo`, read by `fetch`, and how often it was.
    fn cache(fetch: impl Fn() -> Result<ClosedPage> + Send + Sync + 'static) -> (DoneHistoryCache, Arc<AtomicUsize>) {
        let fetches = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&fetches);
        let cache = DoneHistoryCache {
            fetch: Arc::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
                fetch()
            }),
            ..DoneHistoryCache::new(P, &github("owner/repo"))
        };
        (cache, fetches)
    }

    fn broken() -> Result<ClosedPage> {
        Err(shelbi_core::Error::Other("no `gh`\non this PATH".into()))
    }

    #[test]
    fn a_failing_tracker_leaves_the_saved_page_up_and_says_so() {
        let _home = test_home::fresh();
        save(&github("owner/repo"), &["a", "b"], 27);
        let (cache, fetches) = cache(broken);

        let first = cache.page_for_board(false).unwrap();
        assert_eq!(ids(&first), ["a", "b"], "the saved page, at once");
        cache.wait(None);
        let page = cache.page_for_board(false).unwrap();
        assert_eq!(ids(&page), ["a", "b"], "and still, after the refresh failed");
        let stale = page.stale.expect("it says the page is old");
        assert_eq!(stale.error, "no `gh` on this PATH");
        assert_eq!(stale.age(chrono::Utc::now()), "27m");
        assert!(!stale.retrying);
        // Every repaint reads the page; none of them starts another refresh.
        for _ in 0..20 {
            cache.page_for_board(false).unwrap();
        }
        cache.wait(None);
        assert_eq!(fetches.load(Ordering::SeqCst), 1, "a failure is left alone for the cadence");
        // The user's Retry doesn't wait that out.
        cache.page_for_board(true).unwrap();
        cache.wait(None);
        assert_eq!(fetches.load(Ordering::SeqCst), 2);
        // Nor does the cadence coming round again.
        let due = DoneHistoryCache { retry_after: Duration::ZERO, ..cache };
        due.page_for_board(false).unwrap();
        due.wait(None);
        assert_eq!(fetches.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_slow_tracker_never_holds_up_a_saved_page() {
        let _home = test_home::fresh();
        save(&github("owner/repo"), &["old"], 11);
        let (answer, answers) = mpsc::channel::<Result<ClosedPage>>();
        let answers = Mutex::new(answers);
        let (cache, fetches) = cache(move || answers.lock().unwrap().recv().unwrap());

        for _ in 0..5 {
            let shown = cache.page_for_board(false).unwrap();
            assert_eq!(ids(&shown), ["old"]);
            assert_eq!(shown.stale, None, "a refresh that's merely running says nothing");
        }
        assert!(fetches.load(Ordering::SeqCst) <= 1, "one refresh at a time");
        // An issue finished while it runs shows at once, and stays.
        done_history::patch_done_history_issue(P, &done("merged", IssueTrackerBackend::Github)).unwrap();
        assert_eq!(ids(&cache.page_for_board(false).unwrap()), ["merged", "old"]);
        answer.send(Ok(page(&["new", "old"]))).unwrap();
        cache.wait(None);
        let shown = cache.page_for_board(false).unwrap();
        assert_eq!(ids(&shown), ["merged", "new", "old"]);
        assert_eq!(shown.stale, None);
        assert!(cache.saved().unwrap().is_fresh());
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_retry_shows_as_one_until_it_settles() {
        let _home = test_home::fresh();
        save(&github("owner/repo"), &["old"], 11);
        let (answer, answers) = mpsc::channel::<Result<ClosedPage>>();
        let answers = Mutex::new(answers);
        let (cache, _) = cache(move || answers.lock().unwrap().recv().unwrap());
        cache.page_for_board(false).unwrap();
        answer.send(broken()).unwrap();
        cache.wait(None);

        assert!(cache.page_for_board(true).unwrap().stale.unwrap().retrying);
        assert!(cache.page_for_board(false).unwrap().stale.unwrap().retrying);
        answer.send(broken()).unwrap();
        cache.wait(None);
        assert!(!cache.page_for_board(false).unwrap().stale.unwrap().retrying);
        cache.page_for_board(true).unwrap();
        answer.send(Ok(page(&["new"]))).unwrap();
        cache.wait(None);
        let shown = cache.page_for_board(false).unwrap();
        assert_eq!((ids(&shown), &shown.stale), (vec!["new"], &None));
    }

    #[test]
    fn with_nothing_saved_a_board_waits_and_gets_the_error() {
        let _home = test_home::fresh();
        let works = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let on = Arc::clone(&works);
        let (cache, fetches) =
            cache(move || if on.load(Ordering::SeqCst) { Ok(page(&["a"])) } else { broken() });
        for _ in 0..3 {
            let err = cache.page_for_board(false).unwrap_err().to_string();
            assert_eq!(err, "no `gh` on this PATH");
        }
        assert_eq!(fetches.load(Ordering::SeqCst), 1, "not once a repaint");
        works.store(true, Ordering::SeqCst);
        assert_eq!(ids(&cache.page_for_board(true).unwrap()), ["a"], "Retry reads it");
    }

    #[test]
    fn a_fetch_that_dies_settles_its_refresh() {
        let _home = test_home::fresh();
        let (cache, _) = cache(|| panic!("boom (expected by this test)"));
        let err = cache.page_for_board(false).unwrap_err().to_string();
        assert!(err.contains("stopped before it finished"), "{err}");
    }

    #[test]
    fn another_process_publishing_a_page_clears_the_failure() {
        let _home = test_home::fresh();
        let cfg = github("owner/repo");
        save(&cfg, &["a"], 30);
        let (cache, _) = cache(broken);
        cache.page_for_board(false).unwrap();
        cache.wait(None);
        assert!(cache.page_for_board(false).unwrap().stale.is_some());
        save(&cfg, &["b"], 0);
        let shown = cache.page_for_board(false).unwrap();
        assert_eq!((ids(&shown), &shown.stale), (vec!["b"], &None));
    }

    #[test]
    fn a_one_shot_reads_an_old_page_again_before_it_settles_for_it() {
        let _home = test_home::fresh();
        let cfg = github("owner/repo");
        let unused = || -> Result<ClosedPage> { panic!("a saved page never reads live") };

        save(&cfg, &["old"], 11);
        let (ok, _) = cache(|| Ok(page(&["new"])));
        let shown = ok.page_for_one_shot(unused).unwrap();
        assert_eq!((ids(&shown), &shown.stale), (vec!["new"], &None), "the tracker answered");

        save(&cfg, &["old"], 11);
        let (bad, _) = cache(broken);
        let shown = bad.page_for_one_shot(unused).unwrap();
        assert_eq!(ids(&shown), ["old"]);
        assert_eq!(shown.stale.unwrap().error, "no `gh` on this PATH");

        // A tracker that doesn't answer in time.
        save(&cfg, &["older"], 12);
        let (answer, answers) = mpsc::channel::<()>();
        let answers = Mutex::new(answers);
        let (slow, _) = cache(move || {
            let _ = answers.lock().unwrap().recv();
            broken()
        });
        let slow = DoneHistoryCache { one_shot_wait: Duration::from_millis(50), ..slow };
        let shown = slow.page_for_one_shot(unused).unwrap();
        assert_eq!(ids(&shown), ["older"]);
        assert!(shown.stale.unwrap().error.starts_with("no answer after"));
        answer.send(()).unwrap();
        slow.wait(None);
    }

    #[test]
    fn a_one_shot_with_nothing_saved_reads_live_and_saves_it() {
        let _home = test_home::fresh();
        let (cache, fetches) = cache(broken);
        assert!(cache.page_for_one_shot(broken).is_err());
        assert_eq!(ids(&cache.page_for_one_shot(|| Ok(page(&["a"]))).unwrap()), ["a"]);
        assert_eq!(ids(&cache.page_for_board(false).unwrap()), ["a"], "saved for the next read");
        assert_eq!(fetches.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn another_trackers_history_is_never_shown_or_kept() {
        let _home = test_home::fresh();
        for old in [linear(), github("other/repo")] {
            // Fresh or not, it isn't this tracker's.
            save(&old, &["theirs"], 1);
            let (bad, _) = cache(broken);
            assert!(bad.page_for_board(true).is_err(), "nothing of it stands in");
            let (ok, _) = cache(|| {
                // An issue finished on the new tracker during its first read.
                done_history::patch_done_history_issue(P, &done("merged", IssueTrackerBackend::Github)).unwrap();
                Ok(page(&["ours"]))
            });
            assert_eq!(ids(&ok.page_for_board(true).unwrap()), ["merged", "ours"]);
        }
    }

    #[test]
    fn a_page_saved_before_pages_named_their_tracker_is_judged_by_its_issues() {
        let _home = test_home::fresh();
        let unstamped = |ids: &[&str], cfg: &IssueTrackerConfig| {
            let history = save(cfg, ids, 27);
            done_history::write_done_history(P, &DoneHistory { repo: None, ..history }).unwrap();
        };
        let (cache, _) = cache(broken);
        unstamped(&["a"], &github("owner/repo"));
        assert_eq!(cache.saved().map(|h| h.issues.len()), Some(1), "GitHub's own");
        unstamped(&["a"], &linear());
        assert!(cache.saved().is_none(), "Linear's");
        unstamped(&[], &github("owner/repo"));
        assert!(cache.saved().is_none(), "nothing to tell by");
    }

    /// The board's read of `P` through the store its config resolves to, and
    /// the refresh behind it waited out.
    fn board(cfg: &IssueTrackerConfig, retry: bool) -> Result<ClosedPage> {
        let shown = crate::resolve_issue_store(P, cfg).unwrap().board_history(retry);
        DoneHistoryCache::new(P, cfg).wait(None);
        shown
    }

    #[test]
    fn github_history_survives_a_gh_that_cant_run() {
        let home = test_home::fresh();
        std::fs::create_dir_all(home.path.join("projects/p")).unwrap();
        let cfg = github("owner/repo");
        crate::set_test_gh_runner(|_| Err(shelbi_core::Error::Other("gh isn't installed".into())));
        assert!(board(&cfg, false).unwrap_err().to_string().contains("gh isn't installed"));

        save(&cfg, &["a"], 27);
        assert_eq!(ids(&board(&cfg, false).unwrap()), ["a"]);
        let shown = board(&cfg, false).unwrap();
        assert_eq!(ids(&shown), ["a"]);
        assert!(shown.stale.unwrap().error.contains("gh isn't installed"));
        let listed = crate::resolve_issue_store(P, &cfg).unwrap();
        assert_eq!(listed.list_in_status(&shelbi_core::Column::done()).unwrap().len(), 1, "the CLI's read");
        assert_eq!(listed.list_closed().unwrap().len(), 1, "Zen's read");

        // `gh` is back.
        crate::set_test_gh_runner(|args| {
            assert!(args.contains(&"graphql"), "{args:?}");
            Ok(r#"{"data":{"rateLimit":{"remaining":4999,"resetAt":"2026-09-08T12:00:00Z"},
            "repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":null},
            "nodes":[{"number":7,"title":"t","state":"CLOSED","stateReason":"COMPLETED",
            "createdAt":"2026-06-01T00:00:00Z","updatedAt":"2026-06-02T00:00:00Z","body":"",
            "labels":{"nodes":[{"name":"shelbi:id/dt"},{"name":"shelbi:status/done"}]}}]}}}}"#
                .into())
        });
        board(&cfg, true).unwrap();
        let shown = board(&cfg, false).unwrap();
        assert_eq!((ids(&shown), &shown.stale), (vec!["dt"], &None));
        crate::clear_test_gh_runner();
    }

    #[test]
    fn linear_history_survives_a_linear_that_doesnt_answer() {
        use crate::tracker_sim::linear::{Fault, Sim};
        let home = test_home::fresh();
        std::fs::create_dir_all(home.path.join("projects/p")).unwrap();
        let sim = Sim::new();
        let _fake = sim.install();
        sim.seed("one", "state-done", 1.0, serde_json::json!({}));
        let cfg = linear();
        assert_eq!(ids(&board(&cfg, false).unwrap()), ["eng-1"]);

        // The page ages, Linear gains an issue, then stops answering.
        let mut history = done_history::read_done_history(P).unwrap();
        history.fetched_at = (chrono::Utc::now() - chrono::Duration::minutes(27)).to_rfc3339();
        done_history::write_done_history(P, &history).unwrap();
        sim.seed("two", "state-done", 2.0, serde_json::json!({}));
        for _ in 0..8 {
            sim.fault("Issues", Fault::Timeout);
        }
        assert_eq!(ids(&board(&cfg, false).unwrap()), ["eng-1"]);
        let shown = board(&cfg, false).unwrap();
        assert_eq!(ids(&shown), ["eng-1"]);
        assert_eq!(shown.stale.unwrap().age(chrono::Utc::now()), "27m");

        // It answers again (once the queued timeouts are spent).
        for _ in 0..8 {
            board(&cfg, true).unwrap();
        }
        let shown = board(&cfg, false).unwrap();
        assert_eq!((ids(&shown), &shown.stale), (vec!["eng-2", "eng-1"], &None));
    }
}
