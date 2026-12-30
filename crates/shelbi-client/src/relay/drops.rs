//! Both ends of the relay's `drop` service ([`shelbi_proto::RelayService::Drop`]):
//! the files and folders a user dropped on a terminal whose session runs on
//! another machine.
//!
//! [`send_drop`] writes them, [`receive`] saves them. Every message either way
//! is framed `[len: u32 BE][payload]`, as `query`'s are. A payload to the relay
//! is one tag byte, then a [`Step`] in JSON or a piece of the file the last
//! step opened. The relay's payloads are [`Reply`]s in JSON.
//!
//! **What is saved.** Each drop gets a fresh private directory, and each item
//! in it one of its own (`<drop>/<number>/<name>`), so two items of one name
//! never meet. A folder's contents keep their names and places in it. A path is
//! a list of names, each checked to be one plain name, so nothing lands outside
//! the item's directory. A link's target is named from the item's own top, so it
//! can't lead out of it, and links are made last, so nothing is ever written
//! through one. A drop that fails, or whose sender goes away, is removed whole.
//! One that was saved goes once nobody has used it for a while
//! ([`super::drop_cleanup`]).
//!
//! **Pace.** The channel also carries every terminal on that machine, and its
//! keepalive counts what comes back. So a sender has at most [`WINDOW`] bytes
//! on their way, and the relay's [`Reply::Took`] lets the next ones go.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use shelbi_proto::RelayFrame;

use super::drop_cleanup::CopyLock;
use super::services::{fresh_private_dir, frame_message, private_dir_builder, read_message, take_message};
use super::{send_out, RelayStream, SharedOut};
use crate::error::ClientError;
use crate::transport::{ReadTimeout, Transport};

/// The most one drop may hold, over all its files.
pub const MAX_DROP_BYTES: u64 = 256 * 1024 * 1024;

/// The most files, folders and links one drop may hold.
pub const MAX_DROP_ENTRIES: usize = 10_000;

/// The most a sender has on its way before it waits to hear that the relay
/// took some of it.
const WINDOW: usize = 1024 * 1024;

/// How much the relay takes before it says so: well under [`WINDOW`], so a
/// sender that waits always hears.
const TOOK_EVERY: usize = WINDOW / 4;

/// How much of a file one message carries.
const PIECE: usize = 64 * 1024;

/// How long a sender waits on a machine that takes nothing. The keepalive
/// notices one that went away; this is for one that is stuck.
const STUCK: Duration = Duration::from_secs(60);

const STEP: u8 = 0;
const BYTES: u8 = 1;

/// One file or folder the user dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropItem {
    /// Its name.
    pub name: String,
    /// What it holds, a folder before what is in it. The first is the item
    /// itself, whose `path` is empty.
    pub entries: Vec<DropEntry>,
}

/// One file, folder or link of a [`DropItem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropEntry {
    /// The names leading to it from the item.
    pub path: Vec<String>,
    pub kind: DropKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropKind {
    Dir,
    /// `len` bytes read from `source` on this machine.
    File { source: PathBuf, len: u64 },
    /// A link to what is at `to` in the same item.
    Link { to: Vec<String> },
}

/// Why a drop wasn't saved.
#[derive(Debug)]
pub enum DropError {
    /// A file on this machine couldn't be read.
    Read { source: PathBuf, error: io::Error },
    /// The far side's reason.
    Far(String),
    /// The connection went, or the machine stopped answering.
    Lost(ClientError),
}

impl From<ClientError> for DropError {
    fn from(e: ClientError) -> Self {
        DropError::Lost(e)
    }
}

impl From<io::Error> for DropError {
    fn from(e: io::Error) -> Self {
        DropError::Lost(e.into())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Step {
    /// The next item starts. Later paths are in it.
    Item { name: String },
    Dir { path: Vec<String> },
    /// Its bytes follow.
    File { path: Vec<String>, len: u64 },
    Link { path: Vec<String>, to: Vec<String> },
    /// That was all.
    Done,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    /// This many more payload bytes were dealt with.
    Took(usize),
    /// The items' paths, in the order they came.
    Saved(Vec<String>),
    Failed(String),
}

// ---------------------------------------------------------------------------
// Sending
// ---------------------------------------------------------------------------

/// Send `items` on an open `drop` stream and answer their far paths, in order.
/// Blocking.
pub fn send_drop(stream: RelayStream, items: &[DropItem]) -> Result<Vec<String>, DropError> {
    let (reader, writer, shutdown) = Box::new(stream).split()?;
    reader.set_read_timeout(Some(STUCK))?;
    let saved = Sender { reader, writer, on_their_way: 0 }.send(items);
    shutdown();
    saved
}

struct Sender {
    reader: Box<dyn ReadTimeout + Send>,
    writer: Box<dyn Write + Send>,
    on_their_way: usize,
}

impl Sender {
    fn send(mut self, items: &[DropItem]) -> Result<Vec<String>, DropError> {
        for item in items {
            self.step(&Step::Item { name: item.name.clone() })?;
            for entry in &item.entries {
                let path = entry.path.clone();
                match &entry.kind {
                    DropKind::Dir => self.step(&Step::Dir { path })?,
                    DropKind::Link { to } => self.step(&Step::Link { path, to: to.clone() })?,
                    DropKind::File { source, len } => {
                        self.step(&Step::File { path, len: *len })?;
                        self.file(source, *len)?;
                    }
                }
            }
        }
        self.step(&Step::Done)?;
        loop {
            if let Some(paths) = self.hear()? {
                return Ok(paths);
            }
        }
    }

    /// The first `len` bytes of `source`, which must still be the file it was
    /// when the drop was looked over: a link put in its place could lead
    /// anywhere.
    fn file(&mut self, source: &Path, len: u64) -> Result<(), DropError> {
        let unread = |error| DropError::Read { source: source.to_path_buf(), error };
        let changed = || unread(io::Error::other("it changed while it was being sent"));
        if !std::fs::symlink_metadata(source).map_err(unread)?.is_file() {
            return Err(changed());
        }
        let mut file = File::open(source).map_err(unread)?;
        let mut left = len;
        let mut piece = vec![0u8; PIECE];
        while left > 0 {
            let want = left.min(PIECE as u64) as usize;
            let n = match file.read(&mut piece[..want]) {
                Ok(0) => return Err(changed()),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(unread(e)),
            };
            self.message(BYTES, &piece[..n])?;
            left -= n as u64;
        }
        Ok(())
    }

    fn step(&mut self, step: &Step) -> Result<(), DropError> {
        let json = serde_json::to_vec(step).map_err(io::Error::other)?;
        self.message(STEP, &json)
    }

    fn message(&mut self, tag: u8, body: &[u8]) -> Result<(), DropError> {
        let mut payload = Vec::with_capacity(1 + body.len());
        payload.push(tag);
        payload.extend_from_slice(body);
        while self.on_their_way > 0 && self.on_their_way + payload.len() > WINDOW {
            if self.hear()?.is_some() {
                return Err(DropError::Far("it answered before everything was sent".into()));
            }
        }
        self.writer.write_all(&frame_message(&payload)?)?;
        self.writer.flush()?;
        self.on_their_way += payload.len();
        Ok(())
    }

    /// Wait for the relay's next reply: the paths once all is saved.
    fn hear(&mut self) -> Result<Option<Vec<String>>, DropError> {
        let reply = read_message(&mut self.reader)?.ok_or(ClientError::UnexpectedEof)?;
        match serde_json::from_slice(&reply).map_err(io::Error::other)? {
            Reply::Took(bytes) => {
                self.on_their_way = self.on_their_way.saturating_sub(bytes);
                Ok(None)
            }
            Reply::Saved(paths) => Ok(Some(paths)),
            Reply::Failed(why) => Err(DropError::Far(why)),
        }
    }
}

// ---------------------------------------------------------------------------
// Receiving
// ---------------------------------------------------------------------------

/// Save the drop arriving on `chunks` (`stream`'s bytes) under `root` and
/// answer its paths, until it's done, fails, or its sender goes away.
pub(super) fn receive(stream: u32, root: &Path, chunks: Receiver<Vec<u8>>, out: &SharedOut) {
    let reply = |reply: &Reply| -> bool {
        let framed = serde_json::to_vec(reply).ok().and_then(|json| frame_message(&json).ok());
        framed.is_some_and(|bytes| send_out(out, &RelayFrame::Data { stream, bytes }).is_ok())
    };
    let mut incoming = Incoming::new(root);
    let mut buf = Vec::new();
    let mut taken = 0;
    while let Ok(bytes) = chunks.recv() {
        buf.extend_from_slice(&bytes);
        loop {
            let payload = match take_message(&mut buf) {
                Ok(Some(payload)) => payload,
                Ok(None) => break,
                Err(()) => return,
            };
            taken += payload.len();
            match incoming.take(&payload) {
                Ok(None) if taken >= TOOK_EVERY => {
                    if !reply(&Reply::Took(taken)) {
                        return;
                    }
                    taken = 0;
                }
                Ok(None) => {}
                Ok(Some(paths)) => {
                    incoming.kept = reply(&Reply::Saved(paths));
                    return;
                }
                Err(why) => {
                    // What did arrive is gone by the time the sender hears.
                    drop(incoming);
                    reply(&Reply::Failed(why));
                    return;
                }
            }
        }
    }
}

/// A drop being saved. Removed again when dropped, unless `kept`.
struct Incoming {
    root: PathBuf,
    /// The drop's own directory, once its first item came, and what keeps it
    /// from being cleaned up until all is saved.
    dir: Option<(PathBuf, Option<CopyLock>)>,
    /// Where each item is, in a directory of its own in `dir`.
    items: Vec<PathBuf>,
    /// The links still to be made, and what each holds.
    links: Vec<(PathBuf, PathBuf)>,
    /// The file whose bytes are arriving, and how many are still to come.
    file: Option<(File, PathBuf, u64)>,
    bytes: u64,
    entries: usize,
    kept: bool,
}

impl Drop for Incoming {
    fn drop(&mut self) {
        if self.kept {
            return;
        }
        // Closed first: Windows doesn't remove an open file.
        self.file = None;
        if let Some((dir, lock)) = self.dir.take() {
            drop(lock);
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl Incoming {
    fn new(root: &Path) -> Self {
        Incoming {
            root: root.to_path_buf(),
            dir: None,
            items: Vec::new(),
            links: Vec::new(),
            file: None,
            bytes: 0,
            entries: 0,
            kept: false,
        }
    }

    /// Deal with one payload. The items' paths once all is saved.
    fn take(&mut self, payload: &[u8]) -> Result<Option<Vec<String>>, String> {
        match payload.split_first() {
            Some((&BYTES, bytes)) => self.write(bytes).map(|()| None),
            Some((&STEP, json)) => {
                let step = serde_json::from_slice(json).map_err(|e| format!("a step it can't read: {e}"))?;
                self.step(step)
            }
            _ => Err("a message it can't read".into()),
        }
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        let Some((file, path, left)) = self.file.as_mut() else {
            return Err("bytes that belong to no file".into());
        };
        *left = left
            .checked_sub(bytes.len() as u64)
            .ok_or_else(|| format!("more bytes than {} has", path.display()))?;
        file.write_all(bytes).map_err(|e| unsaved(path, e))?;
        if *left == 0 {
            self.file = None;
        }
        Ok(())
    }

    fn step(&mut self, step: Step) -> Result<Option<Vec<String>>, String> {
        if let Some((_, path, _)) = &self.file {
            return Err(format!("{} didn't arrive whole", path.display()));
        }
        match step {
            Step::Item { name } => {
                self.count()?;
                let dir = self.item_dir().map_err(|e| unsaved(&self.root, e))?;
                self.items.push(dir.join(item_name(&name)));
            }
            Step::Dir { path } => {
                self.count()?;
                let path = self.place(&path)?;
                std::fs::create_dir(&path).map_err(|e| unsaved(&path, e))?;
            }
            Step::File { path, len } => {
                self.count()?;
                self.bytes = self.bytes.saturating_add(len);
                if self.bytes > MAX_DROP_BYTES {
                    return Err(format!("more than {} MB", MAX_DROP_BYTES / (1024 * 1024)));
                }
                let path = self.place(&path)?;
                // Never over another file: two names here can be one there,
                // where case doesn't count.
                let file = File::options()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .map_err(|e| unsaved(&path, e))?;
                self.file = (len > 0).then_some((file, path, len));
            }
            Step::Link { path, to } => {
                self.count()?;
                let place = self.place(&path)?;
                let Some((_, folders)) = path.split_last() else {
                    return Err("an item that is itself a link".into());
                };
                check(&to)?;
                let up = folders.iter().map(|_| "..");
                let target: PathBuf = ["."].into_iter().chain(up).chain(to.iter().map(String::as_str)).collect();
                self.links.push((place, target));
            }
            Step::Done => {
                for (path, target) in std::mem::take(&mut self.links) {
                    make_link(&target, &path).map_err(|e| unsaved(&path, e))?;
                }
                if let Some((_, lock)) = &mut self.dir {
                    *lock = None;
                }
                let paths = self.items.iter().map(|p| p.to_str().map(str::to_string));
                return match paths.collect::<Option<Vec<_>>>() {
                    Some(paths) => Ok(Some(paths)),
                    None => Err(format!("{} isn't UTF-8", self.root.display())),
                };
            }
        }
        Ok(None)
    }

    /// A new private directory for the next item, in the drop's own.
    fn item_dir(&mut self) -> io::Result<PathBuf> {
        let drop = match &self.dir {
            Some((dir, _)) => dir,
            None => {
                let dir = fresh_private_dir(&self.root, "")?;
                let lock = CopyLock::take(&dir);
                &self.dir.insert((dir, Some(lock))).0
            }
        };
        let dir = drop.join(self.items.len().to_string());
        private_dir_builder().create(&dir)?;
        Ok(dir)
    }

    fn count(&mut self) -> Result<(), String> {
        self.entries += 1;
        // Each item is counted twice, as itself and as its first entry.
        if self.entries > MAX_DROP_ENTRIES + self.items.len() + 1 {
            return Err(format!("more than {MAX_DROP_ENTRIES} files and folders"));
        }
        Ok(())
    }

    /// Where `path` in the current item is on this machine.
    fn place(&self, path: &[String]) -> Result<PathBuf, String> {
        check(path)?;
        let item = self.items.last().ok_or("something outside any item")?;
        Ok(path.iter().fold(item.clone(), |at, name| at.join(name)))
    }
}

fn unsaved(path: &Path, e: io::Error) -> String {
    format!("couldn't save {}: {e}", path.display())
}

/// Whether `name` is one plain name here: nothing that leads anywhere else.
fn is_plain(name: &str) -> bool {
    let separators: &[char] = if cfg!(windows) { &['/', '\\', ':', '\0'] } else { &['/', '\0'] };
    !matches!(name, "" | "." | "..") && !name.contains(separators)
}

fn check(path: &[String]) -> Result<(), String> {
    match path.iter().find(|name| !is_plain(name)) {
        Some(name) => Err(format!("{name:?} isn't a name it can use")),
        None => Ok(()),
    }
}

/// The name a dropped item is saved under: its own, without the control
/// characters that would do something when its path is pasted.
fn item_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    if is_plain(&name) {
        name
    } else {
        "drop".into()
    }
}

#[cfg(unix)]
fn make_link(target: &Path, at: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, at)
}

#[cfg(windows)]
fn make_link(target: &Path, at: &Path) -> io::Result<()> {
    if at.parent().is_some_and(|dir| dir.join(target).is_dir()) {
        std::os::windows::fs::symlink_dir(target, at)
    } else {
        std::os::windows::fs::symlink_file(target, at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(incoming: &mut Incoming, step: Step) -> Result<Option<Vec<String>>, String> {
        let mut payload = vec![STEP];
        payload.extend(serde_json::to_vec(&step).unwrap());
        incoming.take(&payload)
    }

    fn names(path: &[&str]) -> Vec<String> {
        path.iter().map(|s| s.to_string()).collect()
    }

    /// A folder item under `root`, ready for what is in it.
    fn folder(root: &Path) -> Incoming {
        let mut incoming = Incoming::new(root);
        step(&mut incoming, Step::Item { name: "src".into() }).unwrap();
        step(&mut incoming, Step::Dir { path: vec![] }).unwrap();
        incoming
    }

    #[test]
    fn a_path_that_leads_out_of_its_item_is_refused() {
        let root = tempfile::tempdir().unwrap();
        for path in [&[".."][..], &["..", "x"], &["a/../../x"], &["/etc/x"], &[""], &["."], &["a\0"]] {
            let mut incoming = folder(root.path());
            assert!(step(&mut incoming, Step::File { path: names(path), len: 0 }).is_err(), "{path:?}");
            assert!(step(&mut incoming, Step::Dir { path: names(path) }).is_err(), "{path:?}");
            let link = Step::Link { path: names(&["l"]), to: names(path) };
            assert!(step(&mut incoming, link).is_err(), "{path:?}");
        }
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0, "a drop that isn't kept is removed");
    }

    #[test]
    fn an_items_name_is_kept_unless_it_cant_be() {
        assert_eq!(item_name("Screen Shot.png"), "Screen Shot.png");
        assert_eq!(item_name(".env"), ".env");
        assert_eq!(item_name("a\nb\u{1b}"), "ab");
        for name in ["", "..", "a/b", "\n"] {
            assert_eq!(item_name(name), "drop", "{name:?}");
        }
    }

    #[test]
    fn a_file_must_arrive_whole_and_never_replaces_another() {
        let root = tempfile::tempdir().unwrap();
        let mut incoming = folder(root.path());
        let file = |len| Step::File { path: names(&["a"]), len };
        step(&mut incoming, file(2)).unwrap();
        assert!(step(&mut incoming, Step::Done).unwrap_err().contains("whole"));
        incoming.take(&[BYTES, 1, 2]).unwrap();
        assert!(incoming.take(&[BYTES, 3]).is_err(), "bytes past its end");
        assert!(step(&mut incoming, file(0)).is_err(), "the name is taken");
    }

    #[test]
    fn a_drop_is_safe_from_the_cleanup_until_all_of_it_arrived() {
        use super::super::drop_cleanup::{remove_old_drops, KEEP_DROPS};
        let root = tempfile::tempdir().unwrap();
        let much_later = std::time::SystemTime::now() + 10 * KEEP_DROPS;
        let clean = || remove_old_drops(root.path(), much_later, &|why| panic!("{why}"));
        let mut incoming = folder(root.path());
        step(&mut incoming, Step::File { path: names(&["a"]), len: 2 }).unwrap();
        incoming.take(&[BYTES, 1]).unwrap();
        clean();
        incoming.take(&[BYTES, 2]).unwrap();
        let paths = step(&mut incoming, Step::Done).unwrap().unwrap();
        incoming.kept = true;
        assert_eq!(std::fs::read(Path::new(&paths[0]).join("a")).unwrap(), [1, 2]);
        clean();
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_drop_past_the_limits_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let mut incoming = folder(root.path());
        let big = Step::File { path: names(&["big"]), len: MAX_DROP_BYTES + 1 };
        assert!(step(&mut incoming, big).unwrap_err().contains("256 MB"));

        let mut incoming = folder(root.path());
        let refused = (0..=MAX_DROP_ENTRIES).find_map(|i| {
            step(&mut incoming, Step::Link { path: names(&[&i.to_string()]), to: vec![] }).err()
        });
        assert!(refused.unwrap().contains("10000"));
    }
}
