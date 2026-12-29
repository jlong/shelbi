//! The live screen, captured once however many watch it, and not at all while
//! nobody does.
//!
//! A video picture is worth nothing without the ones before it, so everyone who
//! starts watching has to start at a picture that needs none. Only a new capture
//! promises one, and at once: an idle screen sends nothing for minutes. So the
//! capture is started over when somebody joins, wants it bigger, or fell behind
//! and was skipped.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use shelbi_proto::sim::{Codec, Picture, SimFrame};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::time::Instant;

use crate::backend::Pictures;
use crate::{h264, LinkNow};

/// Pictures waiting for one watcher. A watcher further behind is skipped to a
/// new start: old pictures are no use to anyone.
pub const BACKLOG: usize = 30;
/// How long at least between two new starts for watchers who fell behind, so
/// one that never keeps up doesn't cost everybody else.
const CATCH_UP: Duration = Duration::from_secs(1);
/// How long to wait after a capture that failed: longer each time in a row, up
/// to four times this.
const RETRY: Duration = Duration::from_millis(500);

/// A picture as it goes down a socket, shared by everyone it goes to.
pub type Wire = Arc<Vec<u8>>;

enum Ask {
    Watch { client: u64, scale: f64, to: mpsc::Sender<Wire> },
    Unwatch { client: u64 },
    Close(oneshot::Sender<()>),
}

/// The way in. Cheap to clone.
#[derive(Clone)]
pub struct Live(mpsc::UnboundedSender<Ask>);

impl Live {
    /// `reshaped` is told when the picture's size has changed.
    pub fn start(link: LinkNow, reshaped: Arc<Notify>) -> Live {
        let (ask, asks) = mpsc::unbounded_channel();
        let capture = Capture { link, reshaped, watchers: HashMap::new(), started: Instant::now(), shape: None };
        tokio::spawn(capture.run(asks));
        Live(ask)
    }

    /// Send the screen to `to`, at `scale` or more. Again changes the scale.
    pub fn watch(&self, client: u64, scale: f64, to: mpsc::Sender<Wire>) {
        let scale = if scale.is_finite() { scale.clamp(0.1, 1.0) } else { 1.0 };
        let _ = self.0.send(Ask::Watch { client, scale, to });
    }

    pub fn unwatch(&self, client: u64) {
        let _ = self.0.send(Ask::Unwatch { client });
    }

    /// End the capture for good, and return once it has ended.
    pub async fn close(&self) {
        let (done, wait) = oneshot::channel();
        if self.0.send(Ask::Close(done)).is_ok() {
            let _ = wait.await;
        }
    }
}

struct Watcher {
    scale: f64,
    to: mpsc::Sender<Wire>,
    /// Fell behind: gets nothing until the next start.
    behind: bool,
}

struct Capture {
    link: LinkNow,
    reshaped: Arc<Notify>,
    watchers: HashMap<u64, Watcher>,
    started: Instant,
    /// What says how big the last whole picture was.
    shape: Option<Vec<u8>>,
}

/// What became of one capture.
enum Next {
    /// Start again, if there is still someone to start for.
    Again,
    /// It failed. Wait a little first.
    Failed(String),
    Closed(oneshot::Sender<()>),
}

impl Capture {
    async fn run(mut self, mut asks: mpsc::UnboundedReceiver<Ask>) {
        let mut failed = 0;
        loop {
            // Whatever has been asked meanwhile, so ten who join at once make one start.
            while let Ok(ask) = asks.try_recv() {
                if let Some(done) = self.take(ask) {
                    let _ = done.send(());
                    return;
                }
            }
            let link = self.link.borrow_and_update().clone();
            let (Some(link), Some(scale)) = (link, self.scale()) else {
                tokio::select! {
                    ask = asks.recv() => {
                        let Some(ask) = ask else { return };
                        if let Some(done) = self.take(ask) {
                            let _ = done.send(());
                            return;
                        }
                    }
                    changed = self.link.changed() => if changed.is_err() { return },
                }
                continue;
            };
            let next = match link.watch(scale).await {
                Ok(mut pictures) => {
                    let began = Instant::now();
                    let next = self.follow(&mut *pictures, scale, &mut asks).await;
                    if began.elapsed() > CATCH_UP {
                        failed = 0;
                    }
                    pictures.stop().await;
                    next
                }
                Err(e) => Next::Failed(format!("{e:#}")),
            };
            match next {
                Next::Again => {}
                Next::Failed(why) => {
                    if failed == 0 {
                        crate::log!("the live screen stopped: {why}");
                    }
                    failed = (failed + 1).min(4);
                    tokio::time::sleep(RETRY * failed).await;
                }
                Next::Closed(done) => {
                    let _ = done.send(());
                    return;
                }
            }
        }
    }

    /// Hand out `pictures` until the capture has to start over or end.
    async fn follow(&mut self, pictures: &mut dyn Pictures, scale: f64, asks: &mut mpsc::UnboundedReceiver<Ask>) -> Next {
        let started = Instant::now();
        for watcher in self.watchers.values_mut() {
            watcher.behind = false;
        }
        loop {
            // Someone who fell behind has caught up on what they had.
            let caught_up = |w: &Watcher| w.behind && w.to.capacity() == w.to.max_capacity();
            if started.elapsed() >= CATCH_UP && self.watchers.values().any(caught_up) {
                return Next::Again;
            }
            let anyone_behind = self.watchers.values().any(|w| w.behind);
            tokio::select! {
                biased;
                ask = asks.recv() => {
                    let Some(ask) = ask else { return Next::Again };
                    let joined = matches!(ask, Ask::Watch { .. });
                    if let Some(done) = self.take(ask) {
                        return Next::Closed(done);
                    }
                    if joined || self.scale() != Some(scale) {
                        return Next::Again;
                    }
                }
                _ = self.link.changed() => return Next::Again,
                picture = pictures.next() => match picture {
                    Some(Ok(picture)) => self.hand_out(picture),
                    Some(Err(e)) => return Next::Failed(format!("{e:#}")),
                    None => return Next::Failed("it ended".into()),
                },
                _ = tokio::time::sleep(Duration::from_millis(100)), if anyone_behind => {}
            }
        }
    }

    fn hand_out(&mut self, mut picture: Picture) {
        picture.millis = self.started.elapsed().as_millis() as u64;
        let shape = match picture.codec {
            Codec::H264 => h264::sequence(&picture.bytes),
            // Where a PNG's header has the width and height.
            Codec::Png => picture.bytes.get(16..24),
        };
        if shape.is_some() && shape != self.shape.as_deref() {
            self.shape = shape.map(<[u8]>::to_vec);
            self.reshaped.notify_one();
        }
        let wire = match SimFrame::Picture(picture).encode() {
            Ok(wire) => Arc::new(wire),
            Err(e) => return crate::log!("a picture couldn't be sent: {e}"),
        };
        for watcher in self.watchers.values_mut().filter(|w| !w.behind) {
            // Full, or gone, in which case an unwatch is on its way.
            watcher.behind = watcher.to.try_send(wire.clone()).is_err();
        }
    }

    /// What the largest watcher wants. `None` with nobody watching.
    fn scale(&self) -> Option<f64> {
        self.watchers.values().map(|w| w.scale).reduce(f64::max)
    }

    /// Do as asked. Returns who to tell when asked to close.
    fn take(&mut self, ask: Ask) -> Option<oneshot::Sender<()>> {
        match ask {
            Ask::Watch { client, scale, to } => {
                self.watchers.insert(client, Watcher { scale, to, behind: false });
            }
            Ask::Unwatch { client } => {
                self.watchers.remove(&client);
            }
            Ask::Close(done) => return Some(done),
        }
        None
    }
}
