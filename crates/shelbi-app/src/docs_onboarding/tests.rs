use std::sync::{Arc, Mutex};

use shelbi_core::{DocsSource, DocsSyncMode};

use super::*;
use crate::docs::{DocsReply, DocsRequest, DocsStatus, FailureKind};
use crate::settings::docs::Ask;
use crate::settings::store::{self, ConfigStore};

/// Run the state's work against `store` and `ask`, handing each back.
fn drain(state: &mut DocsOnboarding, store: &dyn ConfigStore, ask: &Ask) {
    while state.work_due() {
        for work in state.take_work() {
            state.done(work.run(store, ask));
        }
    }
}

/// A hub that records what it's asked; `Init` sets the docs up unless
/// `refuse` says why not.
fn hub(asked: Arc<Mutex<Vec<DocsRequest>>>, refuse: Arc<Mutex<Option<String>>>) -> Ask {
    let set_up = Arc::new(Mutex::new(false));
    Arc::new(move |req: DocsRequest| {
        asked.lock().unwrap().push(req.clone());
        if matches!(req, DocsRequest::Init) {
            if let Some(why) = refuse.lock().unwrap().clone() {
                return DocsReply::failed(FailureKind::Failed, why);
            }
            *set_up.lock().unwrap() = true;
        }
        let mut s = DocsStatus::not_set_up();
        s.set_up = *set_up.lock().unwrap();
        DocsReply::Status(s)
    })
}

fn home(tag: &str) -> crate::settings::agents::fixture::Home {
    let lock = crate::test_env::ENV_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::settings::agents::fixture::Home::new(tag, tag, lock)
}

#[test]
fn the_copy_matches_the_wireframe() {
    assert_eq!(INTRO_TITLE, "Your project’s docs");
    assert_eq!(CHOOSE_TITLE, "Where do you want to store your docs?");
    assert_eq!(
        SOURCES.map(option_title),
        ["A separate branch in this repo", "A folder in the repo", "Shelbi’s folder for the project"]
    );
    assert_eq!(SOURCES.map(field_label), [Some("Branch"), Some("Folder"), None]);
    let state = DocsOnboarding::new();
    assert_eq!(state.text(DocsSource::Branch), "docs/planning");
    assert_eq!(state.text(DocsSource::Folder), "docs/");
    assert_eq!(state.source(), DocsSource::Branch, "the branch is the default choice");
}

#[test]
fn the_steps_go_forward_and_back_keeping_the_choices() {
    let mut state = DocsOnboarding::new();
    assert_eq!(state.step(), DocsSetupStep::Intro);
    assert!(!state.can_set_up(), "nothing to set up from the intro");
    state.get_started();
    assert_eq!(state.step(), DocsSetupStep::Choose);
    state.choose(DocsSource::Folder);
    state.set_text(DocsSource::Folder, "handbook");
    state.back();
    assert_eq!(state.step(), DocsSetupStep::Intro);
    state.get_started();
    assert_eq!((state.source(), state.text(DocsSource::Folder)), (DocsSource::Folder, "handbook"));
    state.step_source(-1);
    assert_eq!(state.source(), DocsSource::Branch);
    state.step_source(-1);
    assert_eq!(state.source(), DocsSource::Branch, "the arrows stop at the ends");
    for _ in 0..3 {
        state.step_source(1);
    }
    assert_eq!(state.source(), DocsSource::State, "at both of them");
}

#[test]
fn a_bad_value_shows_its_error_and_blocks_setup() {
    let mut state = DocsOnboarding::new();
    assert!(matches!(state.take_work().as_slice(), [DocsWork::Load]), "only the config's read");
    state.config = Some(placeholder_config());
    state.get_started();
    assert!(state.can_set_up());

    state.set_text(DocsSource::Branch, "has space");
    assert_eq!(state.field_error(DocsSource::Branch).as_deref(), Some("A branch name can't have ` `"));
    assert!(!state.can_set_up());
    assert!(!state.set_up(), "a refused press queues nothing");
    assert!(!state.work_due());

    // Only the chosen field blocks the setup.
    state.choose(DocsSource::Folder);
    assert!(state.can_set_up());
    state.set_text(DocsSource::Folder, "../out");
    assert!(state.field_error(DocsSource::Folder).unwrap().contains("inside the repo"));
    assert!(!state.can_set_up());
    state.set_text(DocsSource::Folder, "/abs");
    assert!(state.field_error(DocsSource::Folder).unwrap().contains("relative"));

    // Empty is the default.
    state.set_text(DocsSource::Folder, "");
    assert_eq!(state.field_error(DocsSource::Folder), None);
    assert_eq!(state.block().path.as_deref(), Some("docs"));
}

/// A config for the tests that never write it.
fn placeholder_config() -> WorkflowConfig {
    let _home = home("docs-onb-placeholder");
    store::Disk::store("docs-onb-placeholder").workflows().unwrap()
}

#[test]
fn nothing_is_asked_of_the_hub_before_set_up_docs() {
    let _home = home("docs-onb-quiet");
    let store = store::Disk::store("docs-onb-quiet");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let ask = hub(asked.clone(), Arc::new(Mutex::new(None)));

    let mut state = DocsOnboarding::new();
    drain(&mut state, store.as_ref(), &ask);
    assert!(state.loaded());
    state.get_started();
    state.choose(DocsSource::Folder);
    state.set_text(DocsSource::Folder, "notes");
    state.back();
    state.get_started();
    drain(&mut state, store.as_ref(), &ask);
    assert!(asked.lock().unwrap().is_empty(), "no Init (or anything else) before the choice");
    assert!(shelbi_state::load_project("docs-onb-quiet").unwrap().docs.is_none(), "no block written");
}

#[test]
fn set_up_docs_writes_the_branch_block_and_asks_the_hub() {
    let _home = home("docs-onb-branch");
    let store = store::Disk::store("docs-onb-branch");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let ask = hub(asked.clone(), Arc::new(Mutex::new(None)));

    let mut state = DocsOnboarding::new();
    drain(&mut state, store.as_ref(), &ask);
    state.get_started();
    state.set_text(DocsSource::Branch, " team/docs ");
    assert!(state.set_up());
    assert!(state.busy());
    assert_eq!(state.step(), DocsSetupStep::SettingUp, "the steps show at once");
    assert_eq!(state.progress().steps().len(), 1, "the save is the first");
    state.set_text(DocsSource::Branch, "ignored");
    assert_eq!(state.text(DocsSource::Branch), " team/docs ", "no edits while it runs");
    drain(&mut state, store.as_ref(), &ask);
    assert!(state.finished() && !state.busy());
    assert_eq!(asked.lock().unwrap().as_slice(), [DocsRequest::Init]);
    let block = shelbi_state::load_project("docs-onb-branch").unwrap().docs.unwrap();
    assert_eq!(block.source, DocsSource::Branch);
    assert_eq!(block.branch.as_deref(), Some("team/docs"));
    assert_eq!(block.sync, DocsSyncMode::Auto);
}

#[test]
fn set_up_docs_writes_the_folder_block() {
    let _home = home("docs-onb-folder");
    let store = store::Disk::store("docs-onb-folder");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let ask = hub(asked.clone(), Arc::new(Mutex::new(None)));

    let mut state = DocsOnboarding::new();
    drain(&mut state, store.as_ref(), &ask);
    state.get_started();
    state.choose(DocsSource::Folder);
    assert!(state.set_up());
    drain(&mut state, store.as_ref(), &ask);
    assert!(state.finished());
    let block = shelbi_state::load_project("docs-onb-folder").unwrap().docs.unwrap();
    assert_eq!(block.source, DocsSource::Folder);
    assert_eq!(block.path.as_deref(), Some("docs"), "the default `docs/` names the folder plainly");
    assert_eq!(block.branch, None);
}

/// Shelbi's folder has nothing to fill in, and a bad value typed for another
/// choice doesn't hold it up.
#[test]
fn set_up_docs_writes_the_state_block() {
    let _home = home("docs-onb-state");
    let store = store::Disk::store("docs-onb-state");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let ask = hub(asked.clone(), Arc::new(Mutex::new(None)));

    let mut state = DocsOnboarding::new();
    drain(&mut state, store.as_ref(), &ask);
    state.get_started();
    state.set_text(DocsSource::Branch, "has space");
    state.choose(DocsSource::State);
    state.set_text(DocsSource::State, "ignored");
    assert_eq!((state.text(DocsSource::State), state.field_error(DocsSource::State)), ("", None));
    assert!(state.set_up());
    drain(&mut state, store.as_ref(), &ask);
    assert!(state.finished());
    let block = shelbi_state::load_project("docs-onb-state").unwrap().docs.unwrap();
    assert_eq!((block.source, block.branch, block.path), (DocsSource::State, None, None));
    assert!(asked.lock().unwrap().contains(&DocsRequest::Init));
}

#[test]
fn a_failed_setup_shows_the_hubs_error_and_keeps_the_choices() {
    let _home = home("docs-onb-fail");
    let store = store::Disk::store("docs-onb-fail");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let refuse = Arc::new(Mutex::new(Some("origin refused the push".to_string())));
    let ask = hub(asked.clone(), refuse.clone());

    let mut state = DocsOnboarding::new();
    drain(&mut state, store.as_ref(), &ask);
    state.get_started();
    state.choose(DocsSource::Folder);
    state.set_text(DocsSource::Folder, "handbook");
    assert!(state.set_up());
    drain(&mut state, store.as_ref(), &ask);
    assert!(!state.finished() && !state.busy());
    assert_eq!(state.step(), DocsSetupStep::SettingUp);
    assert!(state.progress().failed());
    let last = state.progress().steps().pop().unwrap();
    assert_eq!(last.detail.as_deref(), Some("Origin refused the push"));

    // Back is the form, as it was filled in.
    let mut back = state.clone();
    back.back();
    assert_eq!(back.step(), DocsSetupStep::Choose);
    assert_eq!((back.source(), back.text(DocsSource::Folder)), (DocsSource::Folder, "handbook"));
    assert!(back.can_set_up());

    // Try Again: the block is already written, so only the hub is asked.
    *refuse.lock().unwrap() = None;
    assert!(state.set_up());
    assert!(matches!(state.work.as_slice(), [DocsWork::SetUp]));
    drain(&mut state, store.as_ref(), &ask);
    assert!(state.finished());
    assert_eq!(state.error(), None);
    assert_eq!(asked.lock().unwrap().as_slice(), [DocsRequest::Init, DocsRequest::Init]);
}

#[test]
fn a_block_already_in_the_file_is_where_the_choices_start() {
    let _home = home("docs-onb-block");
    let store = store::Disk::store("docs-onb-block");
    let config = store.workflows().unwrap();
    let block = DocsConfig {
        source: DocsSource::Folder,
        path: Some("handbook".into()),
        sync: DocsSyncMode::Manual,
        ..DocsConfig::default()
    };
    store::save_workflows(store.as_ref(), &config.set_docs(Some(block)).unwrap()).unwrap();

    let mut state = DocsOnboarding::new();
    let ask = hub(Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(None)));
    drain(&mut state, store.as_ref(), &ask);
    assert_eq!((state.source(), state.text(DocsSource::Folder)), (DocsSource::Folder, "handbook"));
    assert_eq!(state.text(DocsSource::Branch), "docs/planning");
    assert_eq!(state.block().sync, DocsSyncMode::Manual, "the file's sync is kept");
}

#[test]
fn an_unreadable_config_says_so_and_blocks_setup() {
    let mut state = DocsOnboarding::new();
    state.done(DocsDone::Loaded(Err("no daemon".into())));
    state.get_started();
    assert!(state.loaded());
    assert_eq!(state.error(), Some("Couldn’t read the project’s settings: No daemon"));
    assert!(!state.can_set_up());
}

/// On Choose with Set up docs pressed, and the hub answering that it's
/// already setting the docs up.
fn waiting() -> (crate::settings::agents::fixture::Home, DocsOnboarding) {
    let home = home("docs-onb-wait");
    let ask: Ask = Arc::new(|_| DocsReply::Status(DocsStatus::in_setup()));
    let store = store::Disk::store("docs-onb-wait");
    let mut state = DocsOnboarding::new();
    drain(&mut state, store.as_ref(), &ask);
    state.get_started();
    assert!(state.set_up());
    drain(&mut state, store.as_ref(), &ask);
    (home, state)
}

#[test]
fn a_setup_the_hub_had_begun_is_waited_for_not_failed() {
    let (_home, mut state) = waiting();
    assert!(state.busy() && !state.finished());
    assert!(!state.hub_status(&DocsStatus::in_setup()));
    assert!(state.busy(), "still at it");
    let mut done = DocsStatus::not_set_up();
    done.set_up = true;
    assert!(state.hub_status(&done));
    assert!(state.finished() && !state.busy());
}

#[test]
fn a_waited_for_setup_that_fails_says_why_and_can_be_retried() {
    let (_home, mut state) = waiting();
    assert!(!state.hub_status(&DocsStatus::setup_failed("git fetch took longer than 120s")));
    let last = state.progress().steps().pop().unwrap();
    assert_eq!(last.detail.as_deref(), Some("Git fetch took longer than 120s"));
    assert!(state.can_set_up() && !state.finished());
}

#[test]
fn a_page_opened_during_a_setup_follows_it_but_a_form_being_filled_in_stays() {
    let mut state = DocsOnboarding::new();
    let mut form = state.clone();
    state.hub_status(&DocsStatus::not_set_up());
    assert_eq!(state.step(), DocsSetupStep::Intro);
    state.hub_status(&DocsStatus::in_setup());
    assert_eq!(state.step(), DocsSetupStep::SettingUp);
    state.hub_status(&DocsStatus::setup_failed("no network"));
    assert!(state.progress().failed(), "and shows how it ended");
    assert!(!state.can_set_up(), "Try Again waits for the project's settings");

    form.get_started();
    form.hub_status(&DocsStatus::in_setup());
    assert_eq!(form.step(), DocsSetupStep::Choose);
}
