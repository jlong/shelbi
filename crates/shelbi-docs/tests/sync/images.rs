//! A document's images stay right whatever happens to it.

use super::*;
use shelbi_docs::markdown::compose::append_block;
use shelbi_docs::service::OpError;

/// Docs in a plain folder: what happens to images has nothing to do with git.
struct Docs {
    _fx: Fixture,
    svc: DocsService,
}

const BY: ChangeSource = ChangeSource::Agent;

impl Docs {
    fn new() -> Self {
        let fx = Fixture::new();
        let (svc, _) = DocsService::start(fx.spec(Layout::plain(fx.root.join("plain")), false), Arc::new(Recorder::default())).unwrap();
        Self { _fx: fx, svc }
    }

    fn doc(&self, path: &str, body: &str) {
        let title = path.rsplit('/').next().unwrap().trim_end_matches(".md");
        assert_eq!(self.svc.write(path, &format!("# {title}\n\n{body}\n"), Save::Replace, BY).unwrap().path, path);
    }

    fn put(&self, path: &str, bytes: &[u8]) {
        let abs = self.svc.root().join(path);
        std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
        std::fs::write(abs, bytes).unwrap();
    }

    fn attach(&self, doc: &str, name: &str, bytes: &[u8]) -> String {
        let embed = |text: &str, link: &str| Ok(append_block(text, None, &format!("![x]({link})")).unwrap());
        self.svc.attach_image(doc, name, bytes, BY, embed).unwrap().1
    }

    fn body(&self, path: &str) -> String {
        let text = self.svc.read(path).unwrap();
        text.split_once("\n\n").map_or("", |(_, body)| body).trim_end().to_string()
    }

    fn bytes(&self, path: &str) -> Option<Vec<u8>> {
        std::fs::read(self.svc.root().join(path)).ok()
    }

    fn there(&self, path: &str) -> bool {
        self.svc.root().join(path).exists()
    }
}

#[test]
fn an_attached_image_is_beside_the_document_and_never_replaces_another() {
    let d = Docs::new();
    d.doc("Plans/a.md", "Hi.");
    d.doc("top.md", "Hi.");
    assert_eq!(d.attach("Plans/a.md", "x.png", b"one"), "Plans/images/x.png");
    assert_eq!(d.attach("Plans/a.md", "X.png", b"two"), "Plans/images/X-2.png");
    assert_eq!(d.attach("Plans/a.md", "x.png", b"one"), "Plans/images/x.png", "the same picture is one file");
    assert_eq!(d.attach("top.md", "x.png", b"one"), "images/x.png");
    assert_eq!(d.body("Plans/a.md"), "Hi.\n\n![x](images/x.png)\n\n![x](images/X-2.png)\n\n![x](images/x.png)");
    assert_eq!((d.bytes("Plans/images/x.png"), d.bytes("Plans/images/X-2.png")), (Some(b"one".to_vec()), Some(b"two".to_vec())));
}

#[test]
fn an_image_that_cant_be_attached_changes_nothing() {
    let d = Docs::new();
    d.doc("Plans/a.md", "Hi.");
    d.put("Plans/data.txt", b"text");
    let refuse = |doc: &str| d.svc.attach_image(doc, "x.png", b"one", BY, |_, _| Err(OpError::NotFound("a section".into())));
    assert_eq!(refuse("Plans/a.md").unwrap_err(), OpError::NotFound("a section".into()));
    assert_eq!(refuse("Plans/gone.md").unwrap_err(), OpError::NotFound("Plans/gone.md".into()));
    for path in ["Plans", "Plans/data.txt", "../a.md"] {
        assert!(matches!(refuse(path), Err(OpError::Invalid(_))), "{path}");
    }
    assert!(!d.there("Plans/images"));
    assert_eq!(d.body("Plans/a.md"), "Hi.");
}

#[test]
fn a_renamed_document_keeps_its_images() {
    let d = Docs::new();
    d.doc("Plans/a.md", "Hi.");
    d.attach("Plans/a.md", "x.png", b"one");
    d.svc.rename("Plans/a.md", "Plans/b.md", BY).unwrap();
    assert_eq!(d.body("Plans/b.md"), "Hi.\n\n![x](images/x.png)");
    // And under a new title.
    let saved = d.svc.write("Plans/b.md", "# New name\n\n![x](images/x.png)\n", Save::Replace, BY).unwrap();
    assert_eq!((saved.path.as_str(), d.body(&saved.path).as_str()), ("Plans/new-name.md", "![x](images/x.png)"));
    assert_eq!(d.bytes("Plans/images/x.png"), Some(b"one".to_vec()));
}

#[test]
fn a_document_moved_to_another_folder_takes_its_images() {
    let d = Docs::new();
    d.doc("Plans/a.md", "Hi.");
    d.doc("Plans/b.md", "Hi.");
    for name in ["mine.png", "taken.png", "shared.png"] {
        d.attach("Plans/a.md", name, name.as_bytes());
    }
    d.attach("Plans/b.md", "shared.png", b"shared.png");
    d.put("Archive/images/taken.png", b"another");
    d.put("Plans/logo.png", b"logo");
    d.svc.update("Plans/a.md", BY, |t| Ok(format!("{t}\n![l](logo.png)\n"))).unwrap();

    d.svc.rename("Plans/a.md", "Archive", BY).unwrap();
    assert_eq!(
        d.body("Archive/a.md"),
        "Hi.\n\n![x](images/mine.png)\n\n![x](images/taken-2.png)\n\n![x](images/shared.png)\n\n![l](../Plans/logo.png)"
    );
    assert_eq!(d.bytes("Archive/images/taken-2.png"), Some(b"taken.png".to_vec()));
    assert_eq!(d.bytes("Archive/images/taken.png"), Some(b"another".to_vec()));
    assert!(!d.there("Plans/images/mine.png") && !d.there("Plans/images/taken.png"));
    // The other document still shows its own.
    assert_eq!(d.body("Plans/b.md"), "Hi.\n\n![x](images/shared.png)");
    assert!(d.there("Plans/images/shared.png") && d.there("Archive/images/shared.png"));
    // Its last document gone, a folder of images goes too.
    d.svc.rename("Plans/b.md", "Archive/b.md", BY).unwrap();
    assert!(!d.there("Plans/images"));
    assert_eq!(d.body("Archive/b.md"), "Hi.\n\n![x](images/shared.png)");
}

#[test]
fn a_moved_or_copied_folder_and_the_documents_around_it_keep_their_images() {
    let d = Docs::new();
    d.doc("Plans/a.md", "![up](../Logos/images/logo.png)");
    d.attach("Plans/a.md", "x.png", b"one");
    d.doc("Logos/l.md", "![x](../Plans/images/x.png)");
    d.attach("Logos/l.md", "logo.png", b"logo");

    d.svc.copy("Plans", "Old/Plans", BY).unwrap();
    assert_eq!(d.body("Old/Plans/a.md"), "![up](../../Logos/images/logo.png)\n\n![x](images/x.png)");
    assert_eq!(d.body("Plans/a.md"), "![up](../Logos/images/logo.png)\n\n![x](images/x.png)");

    d.svc.rename("Plans", "Work/Plans", BY).unwrap();
    assert_eq!(d.body("Work/Plans/a.md"), "![up](../../Logos/images/logo.png)\n\n![x](images/x.png)");
    assert_eq!(d.body("Logos/l.md"), "![x](../Work/Plans/images/x.png)\n\n![x](images/logo.png)");
    // An image moved by itself is followed too.
    d.svc.rename("Logos/images/logo.png", "Logos/images/mark.png", BY).unwrap();
    assert!(d.body("Work/Plans/a.md").starts_with("![up](../../Logos/images/mark.png)"));
}

#[test]
fn a_copy_has_images_of_its_own() {
    let d = Docs::new();
    d.doc("Plans/a.md", "Hi.");
    d.attach("Plans/a.md", "x.png", b"one");
    d.svc.copy("Plans/a.md", "Archive/a.md", BY).unwrap();
    d.svc.copy("Plans/a.md", "Plans/beside.md", BY).unwrap();
    d.svc.remove("Plans/a.md", BY).unwrap();
    assert!(d.there("Plans/images/x.png"), "the copy beside it shows it");
    d.svc.remove("Plans/beside.md", BY).unwrap();
    assert!(!d.there("Plans/images"));
    assert_eq!(d.body("Archive/a.md"), "Hi.\n\n![x](images/x.png)");
    assert!(d.there("Archive/images/x.png"));
}

#[test]
fn removing_a_document_deletes_only_images_nothing_else_shows() {
    let d = Docs::new();
    d.doc("Plans/a.md", "Hi.");
    for name in ["mine.png", "shared.png", "html.png"] {
        d.attach("Plans/a.md", name, name.as_bytes());
    }
    d.put("Plans/images/unused.png", b"unused");
    d.put("logo.png", b"logo");
    d.svc.update("Plans/a.md", BY, |t| Ok(format!("{t}\n![l](../logo.png)\n"))).unwrap();
    d.doc("Notes/n.md", "![s](../Plans/images/shared.png) <img src=\"../Plans/images/html.png\">");
    d.svc.remove("Plans/a.md", BY).unwrap();
    assert!(!d.there("Plans/images/mine.png"));
    for kept in ["Plans/images/shared.png", "Plans/images/html.png", "Plans/images/unused.png", "logo.png"] {
        assert!(d.there(kept), "{kept}");
    }
}

#[test]
fn removing_a_folder_leaves_a_document_outside_it_its_images() {
    let d = Docs::new();
    d.doc("Plans/a.md", "Hi.");
    d.attach("Plans/a.md", "x.png", b"one");
    d.doc("Notes/n.md", "![s](../Plans/images/x.png)");
    d.put("Notes/images/x.png", b"another");
    let token = d.svc.trash("Plans", BY).unwrap();
    assert!(!d.there("Plans"));
    assert_eq!(d.body("Notes/n.md"), "![s](images/x-2.png)");
    assert_eq!(d.bytes("Notes/images/x-2.png"), Some(b"one".to_vec()));
    d.svc.untrash(&token, BY).unwrap();
    assert_eq!(d.bytes("Plans/images/x.png"), Some(b"one".to_vec()));
}

#[test]
fn undoing_a_removal_brings_the_images_back() {
    let d = Docs::new();
    d.doc("Plans/a.md", "Hi.");
    d.attach("Plans/a.md", "x.png", b"one");
    let token = d.svc.trash("Plans/a.md", BY).unwrap();
    assert!(!d.there("Plans/images"));
    d.svc.untrash(&token, BY).unwrap();
    assert_eq!((d.body("Plans/a.md").as_str(), d.bytes("Plans/images/x.png")), ("Hi.\n\n![x](images/x.png)", Some(b"one".to_vec())));

    // Another image has the name by then.
    let token = d.svc.trash("Plans/a.md", BY).unwrap();
    d.doc("Plans/b.md", "Hi.");
    d.attach("Plans/b.md", "x.png", b"two");
    d.svc.untrash(&token, BY).unwrap();
    assert_eq!(d.body("Plans/a.md"), "Hi.\n\n![x](images/x-2.png)");
    assert_eq!(d.bytes("Plans/images/x-2.png"), Some(b"one".to_vec()));
    assert_eq!(d.bytes("Plans/images/x.png"), Some(b"two".to_vec()));
}

/// The version from elsewhere shows an image the one here doesn't: it isn't
/// deleted while either may be kept.
#[test]
fn an_image_a_held_document_may_show_is_kept() {
    let fx = Fixture::new();
    let (svc, _sink, other) = diverge_setup(&fx, TWO_SECTIONS);
    let embed = |text: &str, link: &str| Ok(format!("{text}\n![x]({link})\n"));
    svc.write("note.md", "# Note\n", Save::Replace, BY).unwrap();
    svc.attach_image("note.md", "x.png", b"\x89PNG\xff", BY, embed).unwrap();
    assert_eq!(svc.sync_now(SYNC).status, SyncStatus::Synced);
    let blob = fx.git(&fx.origin(), &["cat-file", "-s", "docs/planning:images/x.png"]);
    assert_eq!(blob.trim(), "5", "committed and pushed as it is");
    fx.git(&other, &["pull", "-q", "origin", "docs/planning"]);
    push_from(&fx, &other, "Plan.md", &TWO_SECTIONS.replace("Alpha text.", "![x](images/x.png)"));
    svc.write("Plan.md", &TWO_SECTIONS.replace("Alpha text.", "Ours."), Save::Replace, BY).unwrap();
    assert_eq!(svc.sync_now(SYNC).status, SyncStatus::Conflict);
    svc.remove("note.md", BY).unwrap();
    assert!(fx.worktree().join("images/x.png").exists());
}
