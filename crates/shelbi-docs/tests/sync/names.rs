//! A document's file is named after its title, against real git.

use super::*;
use shelbi_docs::service::OpError;

struct Docs {
    fx: Fixture,
    svc: DocsService,
    sink: Arc<Recorder>,
    /// The time titles settle on. It stands still until [`Docs::pass`], so
    /// how long the machine takes over anything never settles one.
    clock: Arc<Mutex<Instant>>,
}

/// How long a title stays the same before it names the file.
const SETTLES: Duration = Duration::from_secs(10);
/// Most of that, but not all.
const NEARLY: Duration = Duration::from_secs(9);

impl Docs {
    /// Docs with their first commit on origin, syncing only when told.
    fn new() -> Self {
        let fx = Fixture::new();
        let sink = Arc::new(Recorder::default());
        let clock = Arc::new(Mutex::new(Instant::now()));
        let reads = clock.clone();
        let mut spec = fx.spec(fx.branch_layout(), false);
        spec.timing.title_settles = SETTLES;
        spec.timing.title_clock = Clock::new(move || *reads.lock().unwrap());
        let (svc, _) = DocsService::start(spec, sink.clone()).unwrap();
        svc.sync_now(SYNC);
        assert!(fx.origin_file("docs/planning", "README.md").is_some());
        Self { fx, svc, sink, clock }
    }

    /// Let `time` go by for the titles being typed, and wait until the
    /// service has named the files of those it settled: its thread does that
    /// before the sync asked for here.
    fn pass(&self, time: Duration) {
        *self.clock.lock().unwrap() += time;
        self.sync();
    }

    fn save(&self, path: &str, content: &str) -> String {
        self.svc.write(path, content, Save::Replace, ChangeSource::Agent).unwrap().path
    }

    fn typed(&self, path: &str, content: &str) -> String {
        self.svc.write(path, content, Save::Typing, ChangeSource::Local).unwrap().path
    }

    fn there(&self, path: &str) -> bool {
        self.svc.root().join(path).exists()
    }

    fn sync(&self) -> SyncStatus {
        self.svc.sync_now(SYNC).status
    }

    fn subjects(&self, path: &str) -> Vec<String> {
        self.svc.log(Some(path), 50).unwrap().into_iter().map(|c| c.subject).collect()
    }

    fn moves(&self) -> Vec<(String, String)> {
        self.sink.moves.lock().unwrap().iter().map(|(m, _)| (m.from.clone(), m.to.clone())).collect()
    }

    fn settings(&self, text: &str) {
        std::fs::write(self.svc.root().join(".contextstore/settings.yml"), text).unwrap();
    }

    /// Another machine's checkout, with a commit identity of its own.
    fn elsewhere(&self) -> PathBuf {
        self.fx.elsewhere("other", "docs/planning")
    }

    fn push(&self, other: &Path, message: &str) {
        self.fx.git(other, &["add", "-A"]);
        self.fx.git(other, &["commit", "-q", "-m", message]);
        self.fx.git(other, &["push", "-q", "origin", "docs/planning"]);
    }
}

fn pair(from: &str, to: &str) -> (String, String) {
    (from.to_string(), to.to_string())
}

#[test]
fn a_new_document_is_named_after_its_title_and_never_takes_a_name_in_use() {
    let d = Docs::new();
    let new = |title: &str| {
        d.svc.create_titled("Plans/", title, &format!("# {title}\n"), ChangeSource::Agent).unwrap()
    };
    let first = new("API design");
    assert_eq!((first.path.as_str(), first.why), ("Plans/api-design.md", None));
    let second = new("API Design");
    assert_eq!(second.path, "Plans/api-design-1.md");
    assert_eq!(second.why.as_deref(), Some("`Plans/api-design.md` is taken"));
    assert_eq!(d.svc.read("Plans/api-design.md").unwrap(), "# API design\n");
}

#[test]
fn a_new_documents_title_wins_over_the_name_it_was_given() {
    let d = Docs::new();
    let new = |path: &str, content: &str| d.svc.create_document(path, content, true, ChangeSource::Agent);
    let saved = new("Plans/foo.md", "# API design\n").unwrap();
    assert_eq!(saved.path, "Plans/api-design.md");
    assert!(saved.why.unwrap().contains("named after its title"));
    assert!(!d.there("Plans/foo.md"));
    assert_eq!(d.svc.moved_to("Plans/foo.md").as_deref(), Some("Plans/api-design.md"));

    let saved = new("Plans/bar.md", "# API design\n").unwrap();
    assert_eq!(saved.path, "Plans/api-design-1.md");
    assert!(saved.why.unwrap().contains("`Plans/api-design.md` is taken"));

    // The very name asked for, taken: nothing to guess at.
    assert_eq!(new("Plans/api-design.md", "# API design\n"), Err(OpError::Exists("Plans/api-design.md".into())));
    // Names the docs never rename, and documents with no title.
    assert_eq!(new("Plans/README.md", "# About plans\n").unwrap().path, "Plans/README.md");
    assert_eq!(new("Plans/notes.md", "No title.\n").unwrap().path, "Plans/notes.md");
    // A title made from the file name leaves the name as given.
    let plain = d.svc.create_document("Plans/v1.2 notes.md", "# V1.2 notes\n", false, ChangeSource::Agent).unwrap();
    assert_eq!(plain.path, "Plans/v1.2 notes.md");
}

#[test]
fn a_write_that_makes_a_document_names_it_once() {
    let d = Docs::new();
    assert_eq!(d.save("Plans/foo.md", "# Auth plan\n\nOne.\n"), "Plans/auth-plan.md");
    // The writer comes back with the name it made up.
    let again = d.svc.write("Plans/foo.md", "# Auth plan\n\nTwo.\n", Save::Replace, ChangeSource::Agent);
    assert_eq!(again, Err(OpError::NotFound("Plans/foo.md".into())));
    assert_eq!(d.svc.moved_to("Plans/foo.md").as_deref(), Some("Plans/auth-plan.md"));
    // Even one that never heard where it went makes no second document.
    let other = d.svc.write("Plans/bar.md", "# Auth plan\n\nThree.\n", Save::Replace, ChangeSource::Agent);
    assert!(matches!(&other, Err(OpError::Exists(m)) if m.contains("Plans/auth-plan.md")), "{other:?}");
    assert_eq!(d.svc.read("Plans/auth-plan.md").unwrap(), "# Auth plan\n\nOne.\n");
}

#[test]
fn a_new_title_renames_the_file_and_keeps_its_history() {
    let d = Docs::new();
    // Short enough that git wouldn't take the two for one document.
    d.save("Plans/auth.md", "# Auth\n\nTokens.\n");
    d.sync();
    let saved = d
        .svc
        .write("Plans/auth.md", "# Signing in\n\nSomething else.\n", Save::Replace, ChangeSource::Agent)
        .unwrap();
    assert_eq!(saved.path, "Plans/signing-in.md");
    assert!(!d.there("Plans/auth.md"));
    assert_eq!(d.moves(), vec![pair("Plans/auth.md", "Plans/signing-in.md")]);
    // Its history is there before the rename is committed, and after.
    assert_eq!(d.subjects("Plans/signing-in.md"), vec!["Add auth.md"]);
    assert_eq!(d.sync(), SyncStatus::Synced);
    assert_eq!(
        d.subjects("Plans/signing-in.md"),
        vec!["Update signing-in.md", "Rename auth.md to signing-in.md", "Add auth.md"]
    );
    assert!(d.fx.origin_file("docs/planning", "Plans/auth.md").is_none());

    // The old path says where it went: from memory, then from the history.
    assert_eq!(d.svc.log(Some("Plans/auth.md"), 5), Err(OpError::NotFound("Plans/auth.md".into())));
    assert_eq!(d.svc.moved_to("Plans/auth.md").as_deref(), Some("Plans/signing-in.md"));
    d.save("Plans/signing-in.md", "# Accounts\n\nSomething else.\n");
    d.sync();
    let Docs { fx, svc, .. } = d;
    drop(svc);
    let (svc, _) = DocsService::start(fx.spec(fx.branch_layout(), false), Arc::new(Recorder::default())).unwrap();
    assert_eq!(svc.moved_to("Plans/auth.md").as_deref(), Some("Plans/accounts.md"), "through both renames");
    assert_eq!(svc.moved_to("Plans/nope.md"), None);
    // A name used again is the new document's.
    svc.create_document("Plans/auth.md", "# Auth\n", true, ChangeSource::Agent).unwrap();
    assert_eq!(svc.moved_to("Plans/auth.md"), None);
    svc.sync_now(SYNC);
    svc.remove("Plans/auth.md", ChangeSource::Agent).unwrap();
    assert_eq!(svc.moved_to("Plans/auth.md"), None, "that one was deleted");
    svc.sync_now(SYNC);
    assert_eq!(svc.moved_to("Plans/auth.md"), None, "and is, once committed");
}

#[test]
fn an_edit_that_keeps_the_title_never_renames() {
    let d = Docs::new();
    // From before titles named files.
    std::fs::create_dir_all(d.svc.root().join("Plans")).unwrap();
    std::fs::write(d.svc.root().join("Plans/old-name.md"), "# A new title\n\nBody.\n").unwrap();
    d.sync();
    assert_eq!(d.save("Plans/old-name.md", "# A new title\n\nMore.\n"), "Plans/old-name.md");
    let kept = d.svc.update("Plans/old-name.md", ChangeSource::Agent, |c| Ok(format!("{c}\nAnd more.\n"))).unwrap();
    assert_eq!((kept.path.as_str(), kept.why), ("Plans/old-name.md", None));
    // No title, or one only in a code block.
    assert_eq!(d.save("Plans/old-name.md", "Body.\n\n```sh\n# comment\n```\n"), "Plans/old-name.md");
    // Any edit that changes it does, by section or whole.
    let moved = d.svc.update("Plans/old-name.md", ChangeSource::Agent, |c| Ok(format!("# Titled\n\n{c}"))).unwrap();
    assert_eq!(moved.path, "Plans/titled.md");
    // A move is to the name asked for.
    d.svc.rename("Plans/titled.md", "Plans/other.md", ChangeSource::Local).unwrap();
    assert_eq!(d.save("Plans/other.md", "# Titled\n"), "Plans/other.md");
    assert_eq!(d.save("README.md", "# Something else\n"), "README.md");
}

#[test]
fn the_docs_settings_decide() {
    let d = Docs::new();
    d.settings("name: Demo\nsyncFileNameWithHeading: false\n");
    assert_eq!(d.save("Plans/a.md", "# One\n"), "Plans/a.md");
    assert_eq!(d.save("Plans/a.md", "# Two\n"), "Plans/a.md");
    let titled = d.svc.create_titled("Plans", "Three words here", "# Three words here\n", ChangeSource::Agent).unwrap();
    assert_eq!(titled.path, "Plans/three-words-here.md", "with no name given, the title is all there is");

    d.settings("name: Demo\nfileNameStyle: camelCase\nrenameIgnoredFiles: [keep.md]\n");
    assert_eq!(d.save("Plans/a.md", "# Three small words\n"), "Plans/threeSmallWords.md");
    assert_eq!(d.save("Plans/keep.md", "# One\n"), "Plans/keep.md");
    assert_eq!(d.save("Plans/keep.md", "# Two\n"), "Plans/keep.md");
}

#[test]
fn an_edit_outside_shelbi_keeps_its_name() {
    let d = Docs::new();
    d.save("Plans/auth.md", "# Auth\n");
    std::fs::write(d.svc.root().join("Plans/auth.md"), "# Signing in\n").unwrap();
    wait_for("the watched edit", SYNC, || {
        d.sink.changes.lock().unwrap().iter().any(|(p, s)| p == &["Plans/auth.md"] && *s == ChangeSource::Local)
    });
    d.pass(SETTLES);
    assert!(d.there("Plans/auth.md") && d.moves().is_empty());
    assert_eq!(d.save("Plans/auth.md", "# Signing in\n\nMore.\n"), "Plans/auth.md");
}

#[test]
fn links_to_a_renamed_document_follow_it() {
    let d = Docs::new();
    d.save("Plans/auth.md", "# Auth\n");
    d.save("Research/notes.md", "# Notes\n\n[a](../Plans/auth.md#x), docs:Plans/auth.md and [[auth]].\n");
    d.save("Plans/index.md", "# Plans\n\n- [Auth](auth.md)\n");
    d.save("Plans/auth.md", "# Signing in\n");
    assert_eq!(
        d.svc.read("Research/notes.md").unwrap(),
        "# Notes\n\n[a](../Plans/signing-in.md#x), docs:Plans/signing-in.md and [[signing-in]].\n"
    );
    assert_eq!(d.svc.read("Plans/index.md").unwrap(), "# Plans\n\n- [Auth](signing-in.md)\n");
    let last = d.sink.changes.lock().unwrap().last().unwrap().0.clone();
    assert_eq!(last, vec!["Plans/auth.md", "Plans/index.md", "Plans/signing-in.md", "Research/notes.md"]);
}

#[test]
fn a_title_being_typed_renames_once_it_settles() {
    let d = Docs::new();
    d.save("Plans/auth.md", "# Auth\n");
    let mut at = String::from("# Auth");
    for c in " keys".chars() {
        at.push(c);
        assert_eq!(d.typed("Plans/auth.md", &format!("{at}\n")), "Plans/auth.md");
        d.pass(NEARLY);
        assert!(d.moves().is_empty(), "not while it's typed: {at}");
    }
    // Typing goes on below the title, which has settled all the same.
    assert_eq!(d.typed("Plans/auth.md", &format!("{at}\n\nx\n")), "Plans/auth.md");
    d.pass(SETTLES - NEARLY);
    assert_eq!(d.moves(), vec![pair("Plans/auth.md", "Plans/auth-keys.md")]);
    // An editor that hasn't heard yet loses nothing.
    let late = d.svc.write("Plans/auth.md", &format!("{at}\n\nLate.\n"), Save::Typing, ChangeSource::Local).unwrap();
    assert_eq!(late.path, "Plans/auth-keys.md");
    assert_eq!(d.svc.read("Plans/auth-keys.md").unwrap(), "# Auth keys\n\nLate.\n");
    assert!(!d.there("Plans/auth.md"));
}

#[test]
fn a_title_typed_and_put_back_renames_nothing() {
    let d = Docs::new();
    d.save("Plans/drifted.md", "Text.\n");
    std::fs::write(d.svc.root().join("Plans/drifted.md"), "# Another name\n").unwrap();
    for text in ["# Another nam\n", "\n", "# Another name\n"] {
        d.typed("Plans/drifted.md", text);
        d.pass(NEARLY);
    }
    d.pass(SETTLES);
    assert!(d.there("Plans/drifted.md") && d.moves().is_empty(), "{:?}", d.moves());
}

#[test]
fn a_title_still_settling_names_the_file_before_the_hub_stops() {
    let d = Docs::new();
    d.save("Plans/auth.md", "# Auth\n");
    d.typed("Plans/auth.md", "# Tokens\n");
    d.pass(NEARLY);
    assert!(d.moves().is_empty(), "still settling");
    let root = d.svc.root().to_path_buf();
    drop(d.svc);
    assert!(root.join("Plans/tokens.md").exists() && !root.join("Plans/auth.md").exists());
}

#[test]
fn a_rename_pulled_from_elsewhere_is_announced_as_one() {
    let d = Docs::new();
    d.save("Plans/auth.md", "# Auth\n\nTokens and more.\n");
    d.sync();
    let other = d.elsewhere();
    d.fx.git(&other, &["mv", "Plans/auth.md", "Plans/tokens.md"]);
    d.push(&other, "rename");
    assert_eq!(d.sync(), SyncStatus::Synced);
    assert_eq!(d.moves(), vec![pair("Plans/auth.md", "Plans/tokens.md")]);
    // The title is what it was: this hub doesn't name it back.
    assert_eq!(d.save("Plans/tokens.md", "# Auth\n\nTokens.\n"), "Plans/tokens.md");
}

#[test]
fn a_rename_here_and_an_edit_elsewhere_are_one_document() {
    let d = Docs::new();
    d.save("Plans/auth.md", "# Auth\n\nOne.\n\nTwo.\n\nThree.\n");
    d.sync();
    let other = d.elsewhere();
    std::fs::write(other.join("Plans/auth.md"), "# Auth\n\nOne.\n\nTwo.\n\nThree, edited.\n").unwrap();
    d.push(&other, "edit");
    d.save("Plans/auth.md", "# Tokens\n\nOne.\n\nTwo.\n\nThree.\n");
    assert_eq!(d.sync(), SyncStatus::Synced);
    assert_eq!(d.svc.read("Plans/tokens.md").unwrap(), "# Tokens\n\nOne.\n\nTwo.\n\nThree, edited.\n");
    assert!(!d.there("Plans/auth.md"));
}

/// A document so short that, retitled and edited, git doesn't know it.
#[test]
fn a_short_document_renamed_here_and_edited_elsewhere_is_still_one() {
    let d = Docs::new();
    d.save("Plans/auth.md", "# Auth\n\nOne.\n");
    d.sync();
    let other = d.elsewhere();
    std::fs::write(other.join("Plans/auth.md"), "# Auth\n\nOne.\n\nFrom elsewhere, at some length.\n").unwrap();
    d.push(&other, "edit");
    d.save("Plans/auth.md", "# Signing in with tokens\n\nOne.\n");
    d.sync();
    assert!(!d.there("Plans/auth.md"));
    let here = d.svc.read("Plans/signing-in-with-tokens.md").unwrap();
    assert!(here.starts_with("# Signing in with tokens"), "{here}");
    let held = d.svc.conflict("Plans/signing-in-with-tokens.md");
    let theirs = held.and_then(|c| c.theirs).unwrap_or_else(|| here.clone());
    assert!(theirs.contains("From elsewhere"), "{theirs}");
}

/// Both machines retitled it before either saw the other's: one document
/// under the name that was pushed first, its titles held for someone to pick.
#[test]
fn a_document_renamed_on_two_machines_ends_up_with_one_name() {
    let d = Docs::new();
    d.save("Plans/auth.md", "# Auth\n\nOne.\n\nTwo.\n\nThree.\n");
    d.save("Plans/index.md", "# Plans\n\n[Auth](auth.md)\n");
    d.sync();
    let other = d.elsewhere();
    d.fx.git(&other, &["mv", "Plans/auth.md", "Plans/sessions.md"]);
    std::fs::write(other.join("Plans/sessions.md"), "# Sessions\n\nOne.\n\nTwo.\n\nThree.\n").unwrap();
    std::fs::write(other.join("Plans/index.md"), "# Plans\n\n[Auth](sessions.md)\n").unwrap();
    d.push(&other, "their title");

    assert_eq!(d.save("Plans/auth.md", "# Tokens\n\nOne.\n\nTwo.\n\nThree, here.\n"), "Plans/tokens.md");
    assert_eq!(d.sync(), SyncStatus::Conflict);
    let mut plans: Vec<String> = std::fs::read_dir(d.svc.root().join("Plans"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    plans.sort();
    assert_eq!(plans, vec!["index.md", "sessions.md"]);
    assert_eq!(d.svc.status().conflicts, vec!["Plans/sessions.md"]);
    let held = d.svc.conflict("Plans/sessions.md").unwrap();
    assert!(held.base.unwrap().starts_with("# Auth"));
    assert!(held.ours.unwrap().contains("Three, here."));
    assert!(held.theirs.unwrap().starts_with("# Sessions"));
    assert!(d.svc.read("Plans/index.md").unwrap().contains("(sessions.md)"));
    assert_eq!(d.svc.moved_to("Plans/tokens.md").as_deref(), Some("Plans/sessions.md"));
    assert!(d.moves().contains(&pair("Plans/tokens.md", "Plans/sessions.md")), "{:?}", d.moves());

    // Settling on this machine's title gives it this machine's name again.
    let ours = d.svc.read("Plans/sessions.md").unwrap();
    d.svc.resolve("Plans/sessions.md", Some(&ours)).unwrap();
    assert!(d.there("Plans/tokens.md") && !d.there("Plans/sessions.md"));
    assert_eq!(d.sync(), SyncStatus::Synced);
    assert!(d.fx.origin_file("docs/planning", "Plans/tokens.md").unwrap().contains("Three, here."));
    assert!(d.fx.origin_file("docs/planning", "Plans/index.md").unwrap().contains("(tokens.md)"));
}

#[test]
fn two_names_for_edits_that_merge_need_nobody() {
    let d = Docs::new();
    let body = "One.\n\nTwo.\n\nThree.\n\nFour.\n";
    d.save("Plans/auth.md", &format!("# Auth\n\n{body}"));
    d.sync();
    let other = d.elsewhere();
    // Moved by hand there: the title is still the old one.
    d.fx.git(&other, &["mv", "Plans/auth.md", "Plans/2026-auth.md"]);
    d.push(&other, "their name");
    d.save("Plans/auth.md", &format!("# Tokens\n\n{body}"));
    assert_eq!(d.sync(), SyncStatus::Synced);
    assert_eq!(d.svc.read("Plans/2026-auth.md").unwrap(), format!("# Tokens\n\n{body}"));
    assert!(!d.there("Plans/tokens.md") && !d.there("Plans/auth.md"));
}

#[test]
fn a_changelogs_entries_keep_their_dated_names() {
    let fx = Fixture::new();
    let layout = fx.branch_layout().with_content(shelbi_docs::sync::Content::Changelog);
    let (svc, _) = DocsService::start(fx.spec(layout, false), Arc::new(Recorder::default())).unwrap();
    for title in ["# One\n", "# Two\n"] {
        let saved = svc.write("2026-12-22-one.md", title, Save::Replace, ChangeSource::Agent).unwrap();
        assert_eq!(saved.path, "2026-12-22-one.md");
    }
}
