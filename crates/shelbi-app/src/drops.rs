//! Files and folders dropped on a terminal.
//!
//! A terminal whose session runs on this machine pastes their paths. One whose
//! session runs on another can't: nothing is at those paths there. [`send`]
//! copies what was dropped to that machine first, over its relay's `drop`
//! service ([`shelbi_client::relay::drops`]), and answers the paths to paste.
//!
//! Which it is comes from the pane's connector
//! ([`crate::session::Connector::drop_route`]), which knows where it attached.
//!
//! The drop is the user's word for sending those items, and nothing else. A
//! folder goes with everything in it, but a link in it goes only as a link, and
//! only when it leads somewhere in the same folder. The rest are left out, and
//! the user is told.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use shelbi_client::relay::drops::{
    send_drop, DropEntry, DropError, DropItem, DropKind, MAX_DROP_BYTES, MAX_DROP_ENTRIES,
};
use shelbi_client::{ClientError, RelayStream};
use shelbi_proto::{RelayService, SessionTarget};

use crate::source::remote::RelayLink;

/// What a terminal does with what is dropped on it.
#[derive(Clone, Default)]
pub enum DropRoute {
    /// Its session is on this machine: paste the paths.
    #[default]
    Here,
    /// Its session is on another: [`send`] them there, paste what that answers.
    Far(Arc<dyn FarMachine>),
    /// Its session is on another machine that nothing can be sent to, and why.
    Refused(String),
}

/// A machine that takes drops for a session on it.
pub trait FarMachine: Send + Sync {
    /// What the user calls it.
    fn name(&self) -> String;
    /// A `drop` stream to it. `Err` is a sentence for the user. Blocking.
    fn open(&self) -> Result<RelayStream, String>;
}

/// The machine behind a host's link: the host, or, for a session the host's
/// project runs on another of its machines, that one, which the host passes the
/// drop on to.
pub struct ThroughLink {
    pub link: Arc<dyn RelayLink>,
    pub project: String,
    /// The session. `None`: the host itself.
    pub target: Option<SessionTarget>,
}

impl FarMachine for ThroughLink {
    fn name(&self) -> String {
        crate::remote_window::bare_host(self.link.host()).to_string()
    }

    fn open(&self) -> Result<RelayStream, String> {
        let service = RelayService::Drop { project: self.project.clone(), target: self.target.clone() };
        self.link.open_service(service).map_err(|e| open_failure(&self.name(), &e))
    }
}

/// Why `machine` didn't open a `drop` stream, for the user.
pub fn open_failure(machine: &str, e: &ClientError) -> String {
    match e {
        ClientError::RelayServicesUnsupported { .. } => too_old(machine),
        ClientError::Relay(why) if why == shelbi_proto::UNKNOWN_SERVICE => too_old(machine),
        // It says why in a sentence, naming the machine it's about, which may be
        // one further on.
        ClientError::Relay(why) | ClientError::NotAgreed(why) => why.clone(),
        _ => format!("Couldn't send files to {machine}: it can't be reached."),
    }
}

fn too_old(machine: &str) -> String {
    format!("Shelbi on {machine} is too old to take dropped files. Update it there.")
}

/// What [`send`] sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    /// The items' paths on the machine, in the order they were dropped.
    pub paths: Vec<PathBuf>,
    /// What the user should know was left out.
    pub note: Option<String>,
}

/// Copy `paths` to `machine` and answer where they are there. All or nothing:
/// `Err` is a sentence saying why, and nothing is left there. Blocking.
pub fn send(machine: &dyn FarMachine, paths: &[PathBuf]) -> Result<Sent, String> {
    let to = machine.name();
    // Looked over first, so a drop that can't go sends nothing.
    let drop = look_over(paths, &to, MAX_DROP_BYTES, MAX_DROP_ENTRIES)?;
    let stream = machine.open()?;
    let saved = send_drop(stream, &drop.items).map_err(|e| match e {
        DropError::Read { source, error } => unread(&source, &error),
        DropError::Far(why) => format!("Couldn't save the dropped files on {to}: {why}."),
        DropError::Lost(_) => format!("The connection to {to} was lost before the dropped files were all sent."),
    })?;
    Ok(Sent { paths: saved.into_iter().map(PathBuf::from).collect(), note: drop.note(&to) })
}

/// A drop, looked over.
#[derive(Debug)]
struct Drop {
    items: Vec<DropItem>,
    /// What isn't sent: links out of their folder, and things that aren't
    /// files (a socket, a pipe).
    left_out: Vec<String>,
}

impl Drop {
    fn note(&self, to: &str) -> Option<String> {
        match self.left_out.as_slice() {
            [] => None,
            [one] => Some(format!("{one} wasn't sent to {to}: it isn't a file, or it links outside its folder.")),
            [first, rest @ ..] => Some(format!(
                "{first} and {} more weren't sent to {to}: they aren't files, or they link outside their folder.",
                rest.len()
            )),
        }
    }
}

fn unread(path: &Path, e: &std::io::Error) -> String {
    format!("Couldn't read {}: {e}.", path.display())
}

/// Everything `paths` hold, without following a link found in a folder.
/// Refuses a drop past `max_bytes` or `max_entries` as soon as it's known to be.
fn look_over(paths: &[PathBuf], to: &str, max_bytes: u64, max_entries: usize) -> Result<Drop, String> {
    let mut drop = Drop { items: Vec::new(), left_out: Vec::new() };
    let (mut bytes, mut entries) = (0u64, 0usize);
    for dropped in paths {
        // The user picked this one, so a link here is followed.
        let top = std::fs::canonicalize(dropped).map_err(|e| unread(dropped, &e))?;
        let name = dropped.file_name().map_or_else(|| "drop".into(), |n| n.to_string_lossy().into_owned());
        let mut item = DropItem { name: name.clone(), entries: Vec::new() };
        // Folders are gone through from the top, so each comes before what is
        // in it.
        let mut ahead: Vec<(PathBuf, Vec<String>)> = vec![(top.clone(), Vec::new())];
        while let Some((at, path)) = ahead.pop() {
            let meta = std::fs::symlink_metadata(&at).map_err(|e| unread(&at, &e))?;
            let kind = if meta.is_symlink() {
                inside(&top, &at).map(|to| DropKind::Link { to })
            } else if meta.is_dir() {
                for entry in std::fs::read_dir(&at).map_err(|e| unread(&at, &e))? {
                    let entry = entry.map_err(|e| unread(&at, &e))?;
                    let Ok(name) = entry.file_name().into_string() else {
                        return Err(format!(
                            "Couldn't send {name} to {to}: the name of {} isn't UTF-8.",
                            entry.path().display()
                        ));
                    };
                    // What is ahead counts too, or a huge folder is read whole
                    // before it's refused.
                    if entries + ahead.len() >= max_entries {
                        return Err(too_many(to, max_entries));
                    }
                    ahead.push((entry.path(), path.iter().cloned().chain([name]).collect()));
                }
                Some(DropKind::Dir)
            } else if meta.is_file() {
                bytes = bytes.saturating_add(meta.len());
                if bytes > max_bytes {
                    return Err(format!(
                        "That's too big to send to {to}: the most is {} MB at once.",
                        max_bytes / (1024 * 1024)
                    ));
                }
                Some(DropKind::File { source: at, len: meta.len() })
            } else {
                None
            };
            match kind {
                Some(kind) => {
                    entries += 1;
                    if entries > max_entries {
                        return Err(too_many(to, max_entries));
                    }
                    item.entries.push(DropEntry { path, kind });
                }
                None if path.is_empty() => {
                    return Err(format!("Couldn't send {name} to {to}: it isn't a file or a folder."));
                }
                None => drop.left_out.push(format!("{name}/{}", path.join("/"))),
            }
        }
        drop.items.push(item);
    }
    Ok(drop)
}

fn too_many(to: &str, max: usize) -> String {
    format!("That's too much to send to {to}: the most is {max} files and folders at once.")
}

/// Where in the folder `top` the link `at` leads. `None` when that's outside it,
/// or nowhere.
fn inside(top: &Path, at: &Path) -> Option<Vec<String>> {
    let target = std::fs::canonicalize(at).ok()?;
    let rest = target.strip_prefix(top).ok()?;
    rest.components().map(|c| c.as_os_str().to_str().map(str::to_string)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(paths: &[PathBuf]) -> Result<Drop, String> {
        look_over(paths, "devbox", MAX_DROP_BYTES, MAX_DROP_ENTRIES)
    }

    /// `item`'s entries as `path kind`, sorted.
    fn listing(item: &DropItem) -> Vec<String> {
        let mut all: Vec<String> = item
            .entries
            .iter()
            .map(|e| {
                let kind = match &e.kind {
                    DropKind::Dir => "dir".into(),
                    DropKind::File { len, .. } => format!("{len}"),
                    DropKind::Link { to } => format!("-> {}", to.join("/")),
                };
                format!("{} {kind}", e.path.join("/"))
            })
            .collect();
        all.sort();
        all
    }

    #[test]
    fn a_folder_is_looked_over_from_the_top() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("my src");
        std::fs::create_dir_all(src.join("a/b")).unwrap();
        std::fs::create_dir(src.join("empty")).unwrap();
        std::fs::write(src.join("a/b/deep.txt"), "deep").unwrap();
        std::fs::write(src.join(".hidden"), "").unwrap();
        let one = dir.path().join("one.txt");
        std::fs::write(&one, "1").unwrap();

        let drop = look(&[src, one]).unwrap();
        assert_eq!(drop.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["my src", "one.txt"]);
        assert_eq!(listing(&drop.items[0]), [" dir", ".hidden 0", "a dir", "a/b dir", "a/b/deep.txt 4", "empty dir"]);
        assert_eq!(listing(&drop.items[1]), [" 1"]);
        let place = |path: &str| drop.items[0].entries.iter().position(|e| e.path.join("/") == path).unwrap();
        assert!(place("") < place("a") && place("a") < place("a/b") && place("a/b") < place("a/b/deep.txt"));
        assert_eq!(drop.note("devbox"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_its_folder_is_left_out_and_said() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("real.txt"), "real").unwrap();
        std::fs::write(dir.path().join("secret"), "secret").unwrap();
        std::fs::create_dir(dir.path().join("src-other")).unwrap();
        symlink(src.join("real.txt"), src.join("sub/absolute")).unwrap();
        symlink("..", src.join("sub/loop")).unwrap();
        symlink("../secret", src.join("out")).unwrap();

        let drop = look(std::slice::from_ref(&src)).unwrap();
        assert_eq!(
            listing(&drop.items[0]),
            [" dir", "real.txt 4", "sub dir", "sub/absolute -> real.txt", "sub/loop -> "]
        );
        assert_eq!(
            drop.note("devbox").unwrap(),
            "src/out wasn't sent to devbox: it isn't a file, or it links outside its folder."
        );

        // A folder beside it whose name starts the same is outside it too, and
        // so is nowhere.
        symlink("../src-other", src.join("beside")).unwrap();
        symlink("nowhere", src.join("broken")).unwrap();
        let note = look(std::slice::from_ref(&src)).unwrap().note("devbox").unwrap();
        assert!(note.contains("and 2 more weren't sent"), "{note}");

        // The dropped item itself is what the user picked, link or not.
        let picked = dir.path().join("picked");
        symlink(&src, &picked).unwrap();
        let drop = look(&[picked]).unwrap();
        assert_eq!(drop.items[0].name, "picked");
        assert!(listing(&drop.items[0]).contains(&"real.txt 4".to_string()));
    }

    #[test]
    fn a_drop_past_the_limits_says_which() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..4 {
            std::fs::write(dir.path().join(i.to_string()), [0; 100]).unwrap();
        }
        let paths = [dir.path().to_path_buf()];
        assert!(look_over(&paths, "devbox", 400, 5).is_ok());
        let big = look_over(&paths, "devbox", 399, 5).unwrap_err();
        assert!(big.starts_with("That's too big to send to devbox"), "{big}");
        let many = look_over(&paths, "devbox", 400, 4).unwrap_err();
        assert_eq!(many, "That's too much to send to devbox: the most is 4 files and folders at once.");
        let gone = look(&[dir.path().join("gone")]).unwrap_err();
        assert!(gone.starts_with("Couldn't read ") && gone.contains("gone"), "{gone}");
    }

    #[test]
    fn a_machine_that_wont_take_it_is_named_with_why() {
        let relay = |why: &str| open_failure("devbox", &ClientError::Relay(why.into()));
        assert_eq!(relay("unknown relay service"), too_old("devbox"));
        assert_eq!(relay(&too_old("gpu-box")), too_old("gpu-box"), "the machine past it");
        assert_eq!(
            open_failure("devbox", &ClientError::RelayUnreachable),
            "Couldn't send files to devbox: it can't be reached."
        );
    }
}
