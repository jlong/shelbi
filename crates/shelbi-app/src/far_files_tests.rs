use std::fs;

use super::*;
use crate::settings::agents::fixture::Home;
use crate::test_env::ENV_LOCK;
use shelbi_state::changelog;

const P: &str = "p";

/// A project whose changelog has one entry, `e`, over real files, and the
/// changelog's folder.
fn far(tag: &str) -> (Home, PathBuf) {
    let home = Home::new(tag, P, ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner()));
    let dir = changelog::changelog_dir(P).unwrap();
    fs::create_dir_all(dir.join("assets/e")).unwrap();
    fs::write(dir.join("assets/e/a b.png"), b"picture").unwrap();
    fs::write(dir.join("assets/e/unused.png"), b"unused").unwrap();
    fs::write(dir.join("assets/e/bench.csv"), "a,b\n").unwrap();
    fs::write(home.root.join("secret.png"), b"secret").unwrap();
    (home, dir)
}

/// Write entry `e`, its description `body` and its attachments at `paths`.
fn entry(dir: &Path, body: &str, paths: &[&str]) {
    let files: String = paths.iter().map(|p| format!("  - path: '{p}'\n    name: f\n")).collect();
    let files = if files.is_empty() { files } else { format!("attachments:\n{files}") };
    let text = format!("---\ntitle: E\ndate: 2026-12-01T10:00:00Z\nauthor: a\n{files}---\n{body}\n");
    fs::write(dir.join("e.md"), text).unwrap();
}

fn no_docs(_: &str) -> Result<(PathBuf, String), String> {
    panic!("a changelog file reads no document")
}

fn image(url: &str) -> FileRef {
    FileRef::ChangelogImage { entry: "e".into(), url: url.into() }
}

fn attachment(path: &str) -> FileRef {
    FileRef::ChangelogAttachment { entry: "e".into(), path: path.into() }
}

fn first(file: FileRef) -> FileRequest {
    FileRequest { file, have: None, at: 0 }
}

/// The whole of `file`, asked for piece by piece as over the wire.
fn fetch(file: &FileRef, doc: &ReadDoc<'_>) -> Result<Vec<u8>, FileRefusal> {
    match copy_with(file, None, &mut |request| Ok(over_the_wire(answer(P, &over_the_wire(request), doc)))) {
        Ok(copied) => Ok(copied.expect("nothing here yet").bytes),
        Err(CopyError::Fetch(FetchError::Refused(why))) => Err(why),
        Err(_) => panic!("neither a file nor a refusal"),
    }
}

fn over_the_wire<T: Serialize + serde::de::DeserializeOwned>(it: T) -> T {
    serde_json::from_str(&serde_json::to_string(&it).unwrap()).unwrap()
}

#[test]
fn an_entrys_images_and_attachments_are_sent() {
    let (_home, dir) = far("ff-sent");
    entry(&dir, "![A](assets/e/a%20b.png)", &["assets/e/bench.csv"]);
    assert_eq!(fetch(&image("assets/e/a%20b.png"), &no_docs).unwrap(), b"picture");
    assert_eq!(fetch(&attachment("assets/e/bench.csv"), &no_docs).unwrap(), b"a,b\n");
}

#[test]
fn a_video_the_entry_shows_is_sent_with_an_attachments_limit() {
    let (_home, dir) = far("ff-video");
    // Over an image's limit.
    let big = vec![7; MAX_IMAGE_BYTES + 1];
    fs::write(dir.join("assets/e/demo.mp4"), &big).unwrap();
    fs::write(dir.join("assets/e/hidden.mp4"), b"video").unwrap();
    entry(&dir, "![Demo](assets/e/demo.mp4)", &[]);
    assert_eq!(fetch(&attachment("assets/e/demo.mp4"), &no_docs).unwrap(), big);
    assert_eq!(fetch(&attachment("assets/e/hidden.mp4"), &no_docs), Err(FileRefusal::NotReferred));
}

#[test]
fn a_path_out_of_the_changelog_is_refused_however_its_written() {
    let (home, dir) = far("ff-out");
    let up = "../".repeat(dir.strip_prefix(&home.root).unwrap().components().count()) + "secret.png";
    let absolute = home.root.join("secret.png").to_string_lossy().replace('\\', "/");
    let escaped = up.replace("..", "%2e%2e");
    let file_url = format!("file://{absolute}");
    let gone = up.replace("secret", "nothing-here");
    let urls = [up.as_str(), &absolute, &escaped, &file_url, &gone];
    let body: String = urls.iter().map(|url| format!("![x](<{url}>)\n\n")).collect();
    entry(&dir, &body, &[&up, &absolute, &gone]);
    assert!(dir.join(&up).is_file(), "the path does lead to the file");
    for url in urls {
        assert_eq!(fetch(&image(url), &no_docs), Err(FileRefusal::Outside), "{url}");
    }
    for path in [&up, &absolute] {
        assert_eq!(fetch(&attachment(path), &no_docs), Err(FileRefusal::Outside), "{path}");
    }
    assert!(fetch(&attachment(&gone), &no_docs).is_err());
}

#[cfg(unix)]
#[test]
fn a_symlink_out_of_the_changelog_is_refused_and_one_within_it_is_followed() {
    let (home, dir) = far("ff-link");
    std::os::unix::fs::symlink(home.root.join("secret.png"), dir.join("assets/e/link.png")).unwrap();
    std::os::unix::fs::symlink(&home.root, dir.join("assets/root")).unwrap();
    std::os::unix::fs::symlink("a b.png", dir.join("assets/e/near.png")).unwrap();
    entry(
        &dir,
        "![x](assets/e/link.png) ![x](assets/root/secret.png) ![x](assets/e/near.png)",
        &["assets/e/link.png"],
    );
    assert_eq!(fetch(&image("assets/e/link.png"), &no_docs), Err(FileRefusal::Outside));
    assert_eq!(fetch(&image("assets/root/secret.png"), &no_docs), Err(FileRefusal::Outside));
    assert_eq!(fetch(&attachment("assets/e/link.png"), &no_docs), Err(FileRefusal::Outside));
    assert_eq!(fetch(&image("assets/e/near.png"), &no_docs).unwrap(), b"picture");
}

#[test]
fn only_what_the_entry_refers_to_is_sent() {
    let (_home, dir) = far("ff-ref");
    entry(&dir, "Not shown: `![x](assets/e/unused.png)` [link](assets/e/unused.png) ![w](https://x.dev/a.png)", &[]);
    assert_eq!(fetch(&image("assets/e/unused.png"), &no_docs), Err(FileRefusal::NotReferred));
    assert_eq!(fetch(&attachment("assets/e/unused.png"), &no_docs), Err(FileRefusal::NotReferred));
    // A web image is the window's own to load.
    assert_eq!(fetch(&image("https://x.dev/a.png"), &no_docs), Err(FileRefusal::NotReferred));
    // An entry is named, not found by a path.
    for id in ["nope", "../e", "x/../e", "", ".."] {
        let file = FileRef::ChangelogImage { entry: id.into(), url: "assets/e/unused.png".into() };
        assert_eq!(fetch(&file, &no_docs), Err(FileRefusal::NotReferred), "{id}");
    }
}

#[test]
fn a_missing_and_a_too_large_file_say_so() {
    let (_home, dir) = far("ff-large");
    entry(&dir, "![x](assets/e/gone.png) ![x](assets/e/big.png) ![x](assets/e)", &["assets/e/big.png"]);
    let big = fs::File::create(dir.join("assets/e/big.png")).unwrap();
    big.set_len(MAX_IMAGE_BYTES as u64 + 1).unwrap();
    assert_eq!(fetch(&image("assets/e/gone.png"), &no_docs), Err(FileRefusal::Missing));
    assert_eq!(fetch(&image("assets/e"), &no_docs), Err(FileRefusal::Missing), "a folder isn't an image");
    let refused = fetch(&image("assets/e/big.png"), &no_docs).unwrap_err();
    assert_eq!(refused, FileRefusal::TooLarge { size: MAX_IMAGE_BYTES as u64 + 1, max: MAX_IMAGE_BYTES as u64 });
    assert_eq!(
        FetchError::Refused(refused).message("jlong@devbox"),
        "Too large to show here (10.0 MB, over 10 MB)"
    );
    // As an attachment it may be larger, up to what can be attached.
    assert!(matches!(answer(P, &first(attachment("assets/e/big.png")), &no_docs), FileReply::Piece { .. }));
    big.set_len(MAX_ATTACHMENT_BYTES + 1).unwrap();
    assert!(matches!(
        answer(P, &first(attachment("assets/e/big.png")), &no_docs),
        FileReply::Refused(FileRefusal::TooLarge { .. })
    ));
}

#[test]
fn a_documents_images_are_found_as_a_window_there_finds_them() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("docs");
    for file in ["Plans/assets/near.png", "assets/top.png"] {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, file).unwrap();
    }
    fs::write(home.path().join("secret.png"), "secret").unwrap();
    let doc = |path: &str| {
        assert_eq!(path, "Plans/foo.md");
        let text = "# Foo\n\n![n](assets/near.png)\n\nText ![t](assets/top.png) more\n\n![s](../../secret.png)\n\n![g](gone.png)\n";
        Ok((root.clone(), text.to_string()))
    };
    let ask = |url: &str| fetch(&FileRef::DocsImage { doc: "Plans/foo.md".into(), url: url.into() }, &doc);
    assert_eq!(ask("assets/near.png").unwrap(), b"Plans/assets/near.png");
    assert_eq!(ask("assets/top.png").unwrap(), b"assets/top.png");
    assert_eq!(ask("../../secret.png"), Err(FileRefusal::Outside));
    assert_eq!(ask("gone.png"), Err(FileRefusal::Missing));
    assert_eq!(ask("assets/other.png"), Err(FileRefusal::NotReferred));
}

/// A far file of `bytes`, answering as [`read_piece`] does.
fn served(bytes: &[u8], stamp: FileStamp, request: &FileRequest) -> FileReply {
    match (request.at, request.have) {
        (0, have) if have == Some(stamp) => return FileReply::Same,
        (0, _) => {}
        (_, have) if have != Some(stamp) => return FileReply::Changed,
        _ => {}
    }
    let at = request.at as usize;
    let end = bytes.len().min(at + PIECE);
    FileReply::Piece { name: "a.png".into(), stamp, bytes: ImageBytes(bytes[at..end].to_vec()) }
}

fn stamp(size: usize, second: u64) -> FileStamp {
    serde_json::from_value(stamp_json(size, second)).unwrap()
}

/// A file's version as a hub on Linux or a Mac sends it: its time is to the
/// nanosecond, where Windows keeps steps of 100.
fn stamp_json(size: usize, second: u64) -> serde_json::Value {
    serde_json::json!({
        "size": size,
        "modified": { "secs_since_epoch": second, "nanos_since_epoch": 162_658_395 },
    })
}

#[test]
fn a_file_comes_in_pieces_and_starts_over_when_it_changes_partway() {
    let old = vec![1u8; PIECE * 2 + 5];
    let new = vec![2u8; PIECE * 2 + 5];
    let mut asked = Vec::new();
    let copied = copy_with(&image("a.png"), None, &mut |request| {
        asked.push(request.at);
        let (bytes, stamp) = if asked.len() <= 2 { (&old, stamp(old.len(), 1)) } else { (&new, stamp(new.len(), 2)) };
        Ok(served(bytes, stamp, &request))
    });
    let copied = copied.ok().flatten().expect("copied");
    assert_eq!(copied.bytes, new, "never half of each");
    let piece = PIECE as u64;
    assert_eq!(asked, [0, piece, piece * 2, 0, piece, piece * 2]);

    // One that's still the version here isn't sent.
    let have = Some(copied.stamp);
    let again = copy_with(&image("a.png"), have, &mut |r| Ok(served(&new, stamp(new.len(), 2), &r)));
    assert!(matches!(again, Ok(None)));
    // An empty file is a file.
    let empty = copy_with(&image("a.png"), None, &mut |r| Ok(served(&[], stamp(0, 1), &r)));
    assert_eq!(empty.ok().flatten().unwrap().bytes, b"");
    // A far side past the limit isn't believed.
    let huge = copy_with(&image("a.png"), None, &mut |r| Ok(served(&[0], stamp(MAX_IMAGE_BYTES + 1, 1), &r)));
    assert!(matches!(huge, Err(CopyError::Fetch(FetchError::Refused(FileRefusal::TooLarge { .. })))));
}

/// The hub compares the version the window says it has with the file's, to the
/// nanosecond. A window that gave back another time would be told `Changed` at
/// every second piece, and never get a file longer than one.
#[test]
fn the_version_a_window_sends_back_is_the_one_the_hub_gave_it() {
    let bytes = vec![1u8; PIECE * 2 + 5];
    let sent = stamp_json(bytes.len(), 1_798_832_025);
    let mut had = Vec::new();
    let mut hub = |request: FileRequest| {
        had.push(serde_json::to_value(request.have).unwrap());
        Ok(over_the_wire(served(&bytes, stamp(bytes.len(), 1_798_832_025), &request)))
    };
    let copied = copy_with(&image("a.png"), None, &mut hub).ok().flatten().expect("copied");
    assert_eq!(copied.bytes, bytes);
    assert!(matches!(copy_with(&image("a.png"), Some(copied.stamp), &mut hub), Ok(None)), "still the same");
    assert_eq!(had, [serde_json::Value::Null, sent.clone(), sent.clone(), sent]);
}

#[test]
fn a_copy_keeps_its_name_and_nothing_else_of_its_path() {
    for (name, local) in [
        ("shot.png", "shot.png"),
        ("../../x.png", "x.png"),
        ("a:b?.png", "a-b-.png"),
        ("..", "file"),
        ("", "file"),
        ("trailing. ", "trailing"),
        ("a\u{202e}fdp.sh", "a\u{fffd}fdp.sh"),
    ] {
        let got = local_name(name);
        assert!(got == local || (local == "file" && !got.is_empty() && !got.contains("..")), "{name:?}: {got:?}");
        assert_eq!(Path::new(&got).components().count(), 1, "{got:?}");
    }
}

fn wanted(n: usize) -> FarFile {
    FarFile { project: ProjectKey::remote("devbox", P), file: image(&format!("{n}.png")) }
}

fn lands(job: Job, result: Result<Option<(PathBuf, FileStamp)>, FetchError>) -> Landed {
    Landed { file: job.file, round: job.round, placed: job.placed, result }
}

#[test]
fn a_few_are_copied_at_a_time_and_only_the_ones_still_wanted() {
    let mut files = FarFiles::default();
    let mut jobs: Vec<Job> = (0..6).filter_map(|n| files.want(&wanted(n), true).1).collect();
    assert_eq!(jobs.len(), AT_ONCE);
    assert!(files.want(&wanted(0), true).1.is_none(), "it's on its way already");
    // One lands, and the reader has scrolled past 3 and 4: 5 is next.
    let path = PathBuf::from("/tmp/0.png");
    files.landed(lands(jobs.remove(0), Ok(Some((path.clone(), stamp(1, 1))))));
    let (shown, job) = files.want(&wanted(0), true);
    assert_eq!(shown, Shown::File(path));
    assert!(job.is_none(), "it isn't asked for again");
    assert_eq!(files.want(&wanted(5), true).1.unwrap().file, wanted(5));
    assert!(files.want(&wanted(3), true).1.is_none());
    // An attachment the user clicked doesn't wait for a place.
    let clicked = FarFile { file: attachment("x"), ..wanted(0) };
    let job = files.open(&clicked).unwrap();
    assert!(files.open(&clicked).is_none() && files.is_copying(&clicked));
    files.landed(lands(job, Err(FetchError::TooOld)));
    assert!(files.want(&wanted(3), true).1.is_none(), "it held no place");
    assert_eq!(files.problem(&clicked).unwrap(), "Update Shelbi on devbox to see this here");
}

#[test]
fn a_copy_shows_while_its_asked_about_again() {
    let mut files = FarFiles::default();
    let here = tempfile::NamedTempFile::new().unwrap();
    let (old, new) = (here.path().to_path_buf(), PathBuf::from("/tmp/new.png"));
    let job = files.want(&wanted(0), true).1.unwrap();
    assert_eq!(job.have, None);
    files.landed(lands(job, Ok(Some((old.clone(), stamp(1, 1))))));

    files.recheck(&ProjectKey::remote("devbox", "another"));
    assert!(files.want(&wanted(0), true).1.is_none());
    files.recheck(&wanted(0).project);
    let (shown, job) = files.want(&wanted(0), true);
    assert_eq!(shown, Shown::File(old.clone()));
    let job = job.unwrap();
    assert_eq!(job.have, Some(stamp(1, 1)));
    // Changed again while it was asked about: that round's still to come.
    files.recheck(&wanted(0).project);
    files.landed(lands(job, Ok(None)));
    let job = files.want(&wanted(0), true).1.unwrap();
    files.landed(lands(job, Ok(Some((new.clone(), stamp(2, 2))))));
    assert_eq!(files.want(&wanted(0), true).0, Shown::File(new));
    // The machine's own word that it's gone drops the copy.
    files.recheck(&wanted(0).project);
    let job = files.want(&wanted(0), true).1.unwrap();
    files.landed(lands(job, Err(FetchError::Refused(FileRefusal::Missing))));
    assert_eq!(files.want(&wanted(0), true).0, Shown::Failed("The file is missing on devbox".into()));
}

#[test]
fn a_dropped_connection_says_so_and_what_didnt_arrive_is_asked_for_again() {
    let mut files = FarFiles::default();
    let project = wanted(0).project;
    let dropped = Shown::Failed("The connection to devbox dropped".into());
    // One partway when it went, one never asked for, one already refused.
    let partway = files.want(&wanted(0), true).1.unwrap();
    let refused = files.want(&wanted(2), true).1.unwrap();
    files.landed(lands(refused, Err(FetchError::Refused(FileRefusal::Missing))));
    files.landed(lands(partway, Err(FetchError::Dropped)));
    for n in [0, 1] {
        let (shown, job) = files.want(&wanted(n), false);
        assert_eq!(shown, dropped);
        assert!(job.is_none());
    }
    assert!(files.has_dropped(&project) && !files.has_dropped(&ProjectKey::remote("other", P)));

    files.retry_dropped(&project);
    assert!(!files.has_dropped(&project));
    for n in [0, 1] {
        let (shown, job) = files.want(&wanted(n), true);
        assert_eq!(shown, Shown::Loading);
        assert!(job.is_some(), "{n}");
    }
    assert!(files.want(&wanted(2), true).1.is_none(), "it isn't there: nothing to retry");
}

#[test]
fn an_error_says_which_it_was() {
    use shelbi_proto::control::MutationError;
    let backend = |message: &str| ClientError::Mutation(MutationError::Backend { message: message.into() });
    let of = |e| FetchError::of(e);
    assert_eq!(of(backend("a request this daemon can't read: unknown variant `file`")), FetchError::TooOld);
    assert_eq!(of(ClientError::RelayServicesUnsupported { version: 1 }), FetchError::TooOld);
    assert_eq!(of(ClientError::UnexpectedEof), FetchError::Dropped);
    assert_eq!(of(ClientError::RelayUnreachable), FetchError::Dropped);
    assert!(matches!(of(backend("no such project")), FetchError::Failed(_)));
}

#[test]
fn a_new_version_is_a_new_path_and_only_the_images_go_on_quit() {
    let files = FarFiles::default();
    let copied = |bytes: &[u8]| Copied { name: "a.png".into(), stamp: stamp(bytes.len(), 1), bytes: bytes.to_vec() };
    let one = files.store.save(&image("a.png"), &copied(b"1")).unwrap();
    let two = files.store.save(&image("a.png"), &copied(b"2")).unwrap();
    let kept = files.store.save(&attachment("a.png"), &copied(b"3")).unwrap();
    assert_ne!(one, two);
    assert_eq!((fs::read(&one).unwrap(), fs::read(&two).unwrap()), (b"1".to_vec(), b"2".to_vec()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(one.parent().unwrap().parent().unwrap()), 0o700);
        assert_eq!(mode(&one) & 0o111, 0, "never runnable");
    }
    files.clean_up();
    assert!(!one.exists() && !two.exists() && kept.exists());
    fs::remove_dir_all(kept.parent().unwrap().parent().unwrap()).unwrap();
}

#[test]
fn a_copy_named_other_than_the_file_asked_for_is_refused() {
    let answered = |name: &str| {
        copy_with(&attachment("assets/e/report.pdf"), None, &mut |_| {
            Ok(FileReply::Piece { name: name.into(), stamp: stamp(1, 1), bytes: ImageBytes(vec![1]) })
        })
    };
    assert_eq!(answered("report.pdf").ok().flatten().unwrap().name, "report.pdf");
    for name in ["report.terminal", "report.pdf.command", "report", ""] {
        let Err(CopyError::Fetch(e)) = answered(name) else { panic!("{name:?} came") };
        assert_eq!(e, FetchError::Misnamed(name.into()));
    }
    assert_eq!(
        FetchError::Misnamed("report.terminal".into()).message("devbox"),
        "The file on devbox has another name: report.terminal"
    );
    // The copy from before goes too: it isn't the file there now.
    let mut files = FarFiles::default();
    let file = FarFile { file: attachment("assets/e/report.pdf"), ..wanted(0) };
    let job = files.open(&file).unwrap();
    files.landed(lands(job, Ok(Some(("/tmp/report.pdf".into(), stamp(1, 1))))));
    let job = files.open(&file).unwrap();
    files.landed(lands(job, Err(FetchError::Misnamed("x".into()))));
    assert_eq!(files.copy_of(&file), None);
}

#[cfg(target_os = "macos")]
#[test]
fn a_copy_is_marked_as_downloaded() {
    let files = FarFiles::default();
    for file in [attachment("assets/e/report.pdf"), image("a.png")] {
        let copied = Copied { name: file.name(), stamp: stamp(1, 1), bytes: vec![1] };
        let path = files.store.save(&file, &copied).unwrap();
        assert_eq!(path.file_name().unwrap().to_str().unwrap(), file.name());
        let mark = std::process::Command::new("/usr/bin/xattr").args(["-p", "com.apple.quarantine"]).arg(&path).output();
        let mark = String::from_utf8(mark.unwrap().stdout).unwrap();
        assert!(mark.starts_with("0081;") && mark.contains(";Shelbi;"), "{mark:?}");
        fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }
}

/// Set `icon:` in the project's settings, and its folder to `folder`.
fn set_icon(folder: &Path, yaml: &str) {
    let path = shelbi_state::projects_dir().unwrap().join(format!("{P}.yaml"));
    let text = fs::read_to_string(&path).unwrap();
    let kept = text.split("icon:").next().unwrap().replace("work_dir: /tmp\n", &format!("work_dir: '{}'\n", folder.display()));
    fs::write(&path, format!("{kept}icon:{yaml}\n")).unwrap();
}

#[test]
fn a_projects_icon_is_what_its_own_settings_name() {
    let (home, _) = far("ff-icon");
    let icon = |dark| fetch(&FileRef::ProjectIcon { dark }, &no_docs);
    let folder = home.root.join("checkout");
    let set_icon = |yaml| set_icon(&folder, yaml);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("a.png"), b"light").unwrap();
    fs::write(folder.join("b.png"), b"dark").unwrap();

    assert_eq!(icon(false), Err(FileRefusal::NotReferred), "none is set");
    set_icon(" a.png");
    assert_eq!(icon(false).unwrap(), b"light");
    assert_eq!(icon(true), Err(FileRefusal::NotReferred), "no dark one: the window shows the light one");
    set_icon("\n  light: a.png\n  dark: b.png");
    assert_eq!((icon(false).unwrap(), icon(true).unwrap()), (b"light".to_vec(), b"dark".to_vec()));
    set_icon(" none");
    assert_eq!(icon(false), Err(FileRefusal::NotReferred), "it was removed");

    // Its settings can't name a file elsewhere either.
    fs::write(folder.join("../out.png"), b"secret").unwrap();
    set_icon(" ../out.png");
    assert_eq!(icon(false), Err(FileRefusal::Outside));
    set_icon(" gone.png");
    assert_eq!(icon(false), Err(FileRefusal::Missing));
}
