//! A result issue's review in the window (`result-review-ui`): its row opens
//! the result card in the main area with no review workspace (no slot
//! prompt, no load, no review panel in the sidebar's column), the card shows
//! the result with no diff, branch or pull request, and Accept on a failed
//! result asks first.
//!
//! The window is the smoke test's headless one ([`Harness`]) with the review
//! tests' fake daemon ops answering the resolve with the result.

use std::sync::Arc;

use gpui::TestAppContext;
use shelbi_app::review::result::{FolderReview, ResultInfo, ResultRound, ACCEPT_FAILED_QUESTION};
use shelbi_app::review::ReviewTarget;
use shelbi_app::view::{ReviewRow, ReviewRowResult, ReviewState};
use shelbi_core::ResultOutcome;
use shelbi_state::folder_listing::{Change, ChangeKind, FolderChanges};

use super::smoke::Harness;
use super::*;
use crate::views::review::tests::{fake_deps, FakeOps};

/// Result issue `t-9`, its one round `outcome`.
fn result_info(outcome: ResultOutcome) -> ResultInfo {
    ResultInfo {
        task_id: "t-9".into(),
        title: "Deploy v1.8.2".into(),
        rounds: vec![ResultRound {
            round: 1,
            outcome,
            links: vec!["https://example.com/deploys/41".into(), "docs:Runbooks/deploy.md".into()],
            body: "Deployed v1.8.2 to production.\n\nHealth checks are green.".into(),
            workspace: Some("bravo".into()),
            saved_at: chrono::Utc::now() - chrono::Duration::minutes(4),
        }],
        ..Default::default()
    }
}

/// The same issue in a project with No Git: `total` files changed in
/// `/w/handbook`, `named` of them listed, and no result.
fn folder_info(named: usize, total: usize) -> ResultInfo {
    ResultInfo {
        task_id: "t-9".into(),
        title: "Update the onboarding checklist".into(),
        result_optional: true,
        folder: Some(FolderReview {
            path: "/w/handbook".into(),
            label: "~/Work/handbook".into(),
            changes: Some(FolderChanges {
                total,
                files: (0..named).map(|n| Change { path: format!("notes/{n:03}.md"), kind: ChangeKind::Added }).collect(),
                gave_up: false,
            }),
        }),
        ..Default::default()
    }
}

/// Its sidebar row, as the hub builds it.
fn result_row(outcome: ResultOutcome) -> ReviewRow {
    let info = result_info(outcome);
    ReviewRow {
        task_id: "t-9".into(),
        title: info.title.clone(),
        branch: String::new(),
        location: None,
        workspace: None,
        state: ReviewState::Serving,
        number: None,
        pr: None,
        review_path: None,
        result: Some(ReviewRowResult {
            outcome: Some(outcome),
            summary: info.rounds[0].summary().to_string(),
            files: None,
        }),
    }
}

struct Rig {
    h: Harness,
    ops: Arc<FakeOps>,
}

impl Rig {
    fn open(cx: &mut TestAppContext, outcome: ResultOutcome) -> Rig {
        let mut h = Harness::open(cx);
        let (deps, _sessions, ops) = fake_deps();
        *ops.resolve_with.lock().unwrap() = Some(Ok(ReviewTarget::Result(Box::new(result_info(outcome)))));
        let o = ops.clone();
        h.window.update(&mut h.cx, |w, _| {
            w.review_ops = Some(o);
            w.review_deps = Some(deps);
            w.model.reviews = vec![result_row(outcome)];
        });
        h.draw();
        Rig { h, ops }
    }

    fn update<R>(&mut self, f: impl FnOnce(&mut ShelbiWindow, &mut Window, &mut Context<ShelbiWindow>) -> R) -> R {
        let window = self.h.window.clone();
        let r = self.h.cx.update(|win, cx| window.update(cx, |w, cx| f(w, win, cx)));
        self.h.cx.run_until_parked();
        r
    }

    fn read<R>(&self, f: impl FnOnce(&ShelbiWindow, &App) -> R) -> R {
        self.h.window.read_with(&self.h.cx, f)
    }

    fn drawn(&mut self, selector: &'static str) -> bool {
        self.h.draw();
        self.h.cx.debug_bounds(selector).is_some()
    }

    /// Ask for the review, as the row, the card and the palette all do.
    fn open_review(&mut self) {
        self.update(|w, window, cx| w.perform(HostCall::LoadReview("t-9".into()), window, cx));
        self.h.draw();
    }

    fn card(&self) -> Entity<ResultReviewView> {
        self.read(|w, _| w.result_review.clone().expect("the result card opened"))
    }

    fn tapped(&self) -> Vec<HostCall> {
        self.h.tap.borrow().clone()
    }
}

/// An issue of a project with No Git: its card lists the files it changed,
/// with no result part, and Open Folder shows the folder.
#[gpui::test]
fn a_folder_issue_lists_its_changed_files_and_opens_the_folder(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx, ResultOutcome::Succeeded);
    *r.ops.resolve_with.lock().unwrap() = Some(Ok(ReviewTarget::Result(Box::new(folder_info(3, 3)))));
    r.open_review();
    assert!(r.read(|w, _| matches!(w.route, Route::Result)), "the card is up");
    assert!(r.drawn("result-files") && r.drawn("result-files-folder") && r.drawn("result-files-note"));
    assert!(r.drawn("result-file-0") && r.drawn("result-file-2") && !r.drawn("result-file-3"));
    for absent in ["result-heading", "result-body", "result-open-workspace"] {
        assert!(!r.drawn(absent), "{absent} is drawn");
    }
    assert!(r.ops.ops.lock().unwrap().is_empty(), "no session op reached the hub");

    let card = r.card();
    let open = shelbi_app::review::result::ResultControl::OpenFolder;
    r.update(|_, _, cx| card.update(cx, |c, cx| c.click(open, cx)));
    assert_eq!(*r.ops.opened.lock().unwrap(), ["/w/handbook"]);
    assert!(r.read(|w, _| matches!(w.route, Route::Result)), "the card stays");
}

/// A long list scrolls in its own box: the note and the buttons stay in the
/// window.
#[gpui::test]
fn a_long_list_of_files_keeps_the_buttons_in_view(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx, ResultOutcome::Succeeded);
    *r.ops.resolve_with.lock().unwrap() = Some(Ok(ReviewTarget::Result(Box::new(folder_info(500, 1_502)))));
    r.open_review();
    r.h.draw();
    let bounds = |r: &mut Rig, id: &'static str| r.h.cx.debug_bounds(id).unwrap_or_else(|| panic!("{id} is drawn"));
    let (card, note, accept) =
        (bounds(&mut r, "result-review"), bounds(&mut r, "result-files-note"), bounds(&mut r, "result-accept"));
    assert!(note.bottom() < accept.top() && accept.bottom() < card.bottom(), "{note:?} {accept:?} {card:?}");
}

#[gpui::test]
fn a_result_row_opens_its_card_with_no_review_workspace(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx, ResultOutcome::Succeeded);
    // The row's second line is the result's summary, in place of a branch.
    assert!(r.drawn("sidebar-review-result-t-9"), "the row shows its result");

    r.open_review();
    assert!(r.read(|w, _| matches!(w.route, Route::Result)), "the card is up");
    assert!(r.drawn("result-review"));
    assert!(r.drawn("result-heading") && r.drawn("result-round") && r.drawn("result-link-0"));
    assert!(r.drawn("result-accept") && r.drawn("result-send-back") && r.drawn("result-open-workspace"));
    // No review workspace: nothing loaded, no panel took the sidebar's
    // column, no slot prompt, and no diff.
    assert!(r.ops.ops.lock().unwrap().is_empty(), "no session op reached the hub");
    assert!(r.read(|w, _| w.overlay.is_none()), "no slot prompt");
    assert!(r.drawn("sidebar"), "the sidebar stays");
    assert!(!r.drawn("review-panel") && !r.drawn("column-review"));
    assert!(r.read(|w, _| w.review.is_none()), "no review view was built");
    let card = r.card();
    r.h.cx.read(|cx| {
        let review = card.read(cx).review();
        assert_eq!(review.heading(), "✓ Result · succeeded");
        assert_eq!(review.round_label(), "Round 1 of 1");
    });
    // The sidebar's selection is on the result's row.
    assert_eq!(
        r.read(|w, cx| w.selected(cx)),
        Some(SidebarTarget::Review("t-9".into()))
    );

    // Accept decides at once; Open Workspace shows the workspace that
    // handed it off.
    r.h.click_selector("result-accept");
    assert!(r.tapped().contains(&HostCall::ApproveReview("t-9".into())), "{:?}", r.tapped());
}

#[gpui::test]
fn accepting_a_failed_result_asks_first(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx, ResultOutcome::Failed);
    r.open_review();
    let card = r.card();
    r.h.cx.read(|cx| assert_eq!(card.read(cx).review().heading(), "✗ Result · failed"));

    r.h.click_selector("result-accept");
    assert!(!r.tapped().contains(&HostCall::ApproveReview("t-9".into())), "nothing decided yet");
    assert!(r.drawn("result-note") && r.drawn("result-accept-anyway") && r.drawn("result-cancel"));
    r.h.cx.read(|cx| assert!(card.read(cx).review().is_confirming(), "{ACCEPT_FAILED_QUESTION}"));

    // Cancel backs out; Accept Anyway decides.
    r.h.click_selector("result-cancel");
    assert!(r.drawn("result-accept") && !r.drawn("result-accept-anyway"));
    r.h.click_selector("result-accept");
    r.h.click_selector("result-accept-anyway");
    assert!(r.tapped().contains(&HostCall::ApproveReview("t-9".into())), "{:?}", r.tapped());

    // Send Back asks for the reason, as a review's Reject does.
    r.h.click_selector("result-send-back");
    assert!(r.tapped().contains(&HostCall::AskRejectReason("t-9".into())), "{:?}", r.tapped());
}

#[gpui::test]
fn a_decision_leaves_the_card_and_reaches_the_hub(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx, ResultOutcome::Succeeded);
    let decided = Arc::new(std::sync::Mutex::new(Vec::new()));
    let d = decided.clone();
    r.update(|w, _, _| {
        w.review_mutation = Some(Arc::new(move |m| {
            d.lock().unwrap().push(m.clone());
            Ok(())
        }))
    });
    r.open_review();
    r.update(|w, window, cx| w.perform(HostCall::ApproveReview("t-9".into()), window, cx));
    assert!(r.read(|w, _| matches!(w.route, Route::View)), "the card was left");
    let decided = decided.lock().unwrap().clone();
    assert!(
        matches!(&decided[..], [Mutation::ApproveReview { id, .. }] if id == "t-9"),
        "{decided:?}"
    );
}
