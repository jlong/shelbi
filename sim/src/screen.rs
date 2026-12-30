//! How the screen is now: its size and its turn.
//!
//! An app can turn the screen by itself, and nothing says so while nobody
//! watches the video. So it is read when it matters, before each gesture, and
//! again for a while after something has changed it: a busy machine can take
//! seconds to turn a screen.

use std::sync::Arc;
use std::time::Duration;

use shelbi_proto::sim::{SimOrientation, SimScreen, SimStatus};
use tokio::sync::{watch, Notify};
use tokio::time::Instant;

use crate::backend::Link;
use crate::LinkNow;

/// How long to wait between looks at a screen that may be changing.
const LOOKS: [Duration; 4] =
    [Duration::from_millis(300), Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(4)];
/// How long a screen gets to turn before the turn counts as done without it. An
/// app that doesn't turn never does. One that does takes about a second, and
/// longer on a device that has only just started.
const TURN: Duration = Duration::from_secs(5);
/// How long the turn is still being drawn once the size has changed. A touch
/// before that lands on what is moving.
const SETTLE: Duration = Duration::from_millis(500);

/// The screen, as told to every client in the status. Cheap to clone.
#[derive(Clone)]
pub struct Screen {
    link: LinkNow,
    status: watch::Sender<SimStatus>,
    changed: Arc<Notify>,
}

impl Screen {
    /// Keep it current. `changed` is told when it may have changed.
    pub fn start(link: LinkNow, status: watch::Sender<SimStatus>, changed: Arc<Notify>) -> Screen {
        let screen = Screen { link, status, changed };
        tokio::spawn(screen.clone().follow());
        screen
    }

    async fn follow(self) {
        loop {
            self.changed.notified().await;
            let mut looks = LOOKS.into_iter();
            loop {
                let link = self.link.borrow().clone();
                if let Some(link) = link {
                    self.read(&*link).await;
                }
                let Some(wait) = looks.next() else { break };
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    // Again, so from the start.
                    _ = self.changed.notified() => looks = LOOKS.into_iter(),
                }
            }
        }
    }

    /// Read it from the device. As last seen when the device doesn't say.
    pub async fn read(&self, link: &dyn Link) -> Option<SimScreen> {
        match link.screen().await {
            Ok(screen) => {
                self.status.send_if_modified(|s| s.screen.replace(screen) != Some(screen));
            }
            Err(e) => crate::log!("the size of the screen: {e:#}"),
        }
        self.status.borrow().screen
    }

    /// Turn the device, and return when the screen has turned with it, or isn't
    /// going to.
    pub async fn turn(&self, link: &dyn Link, to: SimOrientation) -> anyhow::Result<()> {
        link.rotate(to).await?;
        let until = Instant::now() + TURN;
        let turned = |s: SimScreen| (s.width > s.height) == to.is_landscape();
        while !self.read(link).await.is_some_and(turned) {
            if Instant::now() >= until {
                // It may yet.
                self.changed.notify_one();
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tokio::time::sleep(SETTLE).await;
        Ok(())
    }
}
