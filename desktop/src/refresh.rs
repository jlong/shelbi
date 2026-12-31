//! The background refresh pipeline: everything that reads Shelbi state runs
//! here, off gpui's UI thread, and crosses to the foreground as [`FeedEvent`]s
//! over an async channel a window's foreground task awaits.
//!
//! Per project, one [`ProjectFeed`], shared by every window that shows the
//! project (`crate::feeds`):
//!
//! - a [`shelbi_app::spawn_refresher`] worker that runs the injected reader
//!   (the window's project source's `sidebar`, the shared sidebar model) and
//!   publishes immutable [`Snapshot`]s;
//! - the project link's change subscription ([`shelbi_app::changes`] over
//!   this machine's hub socket), which wakes a refresh whenever the daemon's
//!   poller sees a board or workspace change;
//! - the link's layout subscription ([`shelbi_app::layout_sub`]), whose
//!   events (a review slot opening or closing) cross to the window as
//!   [`FeedEvent::Layout`];
//! - a polling fallback: while that subscription is down (no daemon), the feed
//!   refreshes on the TUI's cadence and reports [`DaemonLink::Polling`] (once
//!   it has been down for a second, so a daemon restart doesn't flicker) so
//!   the sidebar can show it and stop claiming its workspaces' live state;
//!   when the daemon comes back the subscription reconnects on its own and
//!   the link flips back to [`DaemonLink::Live`] once a read made after the
//!   reconnect is in (the snapshot first, then the link: the rows never show
//!   the outage's stale state as live).
//!   A project on another machine polls (and safety-refreshes) more slowly
//!   ([`FeedTiming::remote`]): each of its reads is a round trip over the
//!   host's relay plus the far read.
//!
//! App-wide, one [`ControlWatcher`] holds a subscription on the daemon's
//! control socket for [`Notice::Changed`], the only source that sees a
//! mutation on a GitHub-backed board, and wakes the matching project's feed.
//!
//! Session events (title, exit) arrive from the terminal views'
//! `shelbi-client` connections through a feed's [`SessionSink`]. The
//! orchestrator's title is also probed after every refresh
//! (`ProjectLink::orchestrator_title`, over the host's relay for a remote
//! project), since its chat is only attached while shown and
//! its `shelbi:<state>` marker drives the "orchestrator is waiting" notice.
//!
//! Nothing here ever blocks the caller: spawning returns at once, a refresh
//! request is a channel send, and dropping a feed only raises a stop flag (its
//! threads wind down on their own, so a slow read or a 500ms socket slice never
//! stalls a window close or a project switch).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use shelbi_app::daemon_link::{LinkStep, LinkWatch};
use shelbi_app::source::{ProjectHandle, ProjectSource};
use shelbi_app::{spawn_refresher, Snapshot};
use shelbi_client::{ControlClient, Notice, SessionEvent};

/// Reads one project's snapshot. Blocking (disk, the daemon socket, and an
/// SSH probe for a remote review slot); always called on the refresh worker.
pub type Reader = Arc<dyn Fn(&str, u64) -> Snapshot + Send + Sync>;

/// The production reader: the sidebar model both clients share, read
/// through the window's project `source`, less the warm board's age
/// (`crate::views::sidebar::board_warning`), which would otherwise differ on
/// every read and repaint the window for nothing.
pub fn sidebar_reader(source: Arc<dyn ProjectSource>) -> Reader {
    Arc::new(move |_project, generation| Snapshot {
        generation,
        taken_at: Some(std::time::SystemTime::now()),
        sidebar: source.sidebar().map(|mut m| {
            m.board_banner = crate::views::sidebar::board_warning(m.board_banner.take());
            m
        }),
        ..Default::default()
    })
}

/// Reads a project's orchestrator session title without attaching to it.
pub type TitleProbe = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The orchestrator chat's view name: what [`SessionNotice::session`] carries
/// for its titles, from the chat view and the probe alike.
pub const ORCHESTRATOR_SESSION: &str = "orch";

/// Whether the daemon is pushing changes or the feed is polling for them
/// (shared with the TUI; the feed decides it through a
/// [`shelbi_app::daemon_link::LinkWatch`]).
pub use shelbi_app::daemon_link::DaemonLink;

/// What a session reported.
// Produced through `SessionSink`, which the terminal views (dt-chat-view,
// dt-workspace-view) feed; nothing attaches a session yet.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionNoticeKind {
    /// The program set its window title (empty = reset).
    Title(String),
    /// The program exited.
    Exited,
}

/// A session event, tagged with the session it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionNotice {
    pub session: String,
    pub kind: SessionNoticeKind,
}

/// One message from a project's feed to its window.
#[derive(Debug, Clone)]
pub enum FeedEvent {
    /// A fresh read of the project.
    Snapshot(Box<Snapshot>),
    /// The daemon link changed.
    Link(DaemonLink),
    /// A session's title changed or it exited.
    #[allow(dead_code)] // see `SessionNoticeKind`
    Session(SessionNotice),
    /// The daemon published a layout event for the project (a review slot
    /// came up or was freed).
    Layout(shelbi_state::LayoutEvent),
}

/// Timing for a [`ProjectFeed`].
#[derive(Debug, Clone, Copy)]
pub struct FeedTiming {
    /// The safety refresh while the daemon pushes changes.
    pub live_interval: Duration,
    /// The refresh while polling (the TUI's 750ms cadence).
    pub poll_interval: Duration,
    /// How long the feed thread waits, at most, before it looks at its read
    /// in flight and its daemon link again. A wake ends the wait at once.
    pub slice: Duration,
    /// The same wait with no read in flight and the daemon pushing changes:
    /// only a lost link is found by it, so a quiet feed can sleep longer (but
    /// less than the half second a subscriber takes to connect again, or a
    /// short outage would pass unseen).
    pub idle_slice: Duration,
    /// How long the subscription must stay down before the link shows
    /// [`DaemonLink::Polling`] ([`shelbi_app::daemon_link::UNREACHABLE_GRACE`]).
    pub grace: Duration,
}

impl Default for FeedTiming {
    fn default() -> Self {
        FeedTiming {
            live_interval: Duration::from_secs(5),
            poll_interval: Duration::from_millis(750),
            slice: Duration::from_millis(25),
            idle_slice: Duration::from_millis(250),
            grace: shelbi_app::daemon_link::UNREACHABLE_GRACE,
        }
    }
}

impl FeedTiming {
    /// The timing for a project on another machine: every read is a round
    /// trip over the host's relay, so the fallback poll and the safety
    /// refresh run several times less often than a local feed's. Changes
    /// still wake it at once over the link.
    pub fn remote() -> Self {
        FeedTiming {
            live_interval: Duration::from_secs(20),
            poll_interval: Duration::from_secs(4),
            ..FeedTiming::default()
        }
    }

    /// The timing for `key`'s feed.
    pub fn for_key(key: &shelbi_app::source::ProjectKey) -> Self {
        if key.is_local() {
            FeedTiming::default()
        } else {
            FeedTiming::remote()
        }
    }
}

/// What ends the feed thread's wait.
#[derive(Debug)]
pub(crate) enum Wake {
    /// Read the project again.
    Read,
    /// A layout event, for the window; a slot opening or closing changes the
    /// review rows too.
    Layout(shelbi_state::LayoutEvent),
    /// Nothing to do but look at the stop flag.
    Stop,
}

/// Pass what `from` receives on as wakes, for as long as both ends are there:
/// the feed thread sleeps on one channel, and nothing polls the others.
fn forward<T: Send + 'static>(from: Receiver<T>, to: Sender<Wake>, wake: impl Fn(T) -> Option<Wake> + Send + 'static) {
    let spawned = thread::Builder::new().name("shelbi-desktop-wakes".into()).spawn(move || {
        for received in from {
            if wake(received).is_some_and(|wake| to.send(wake).is_err()) {
                return;
            }
        }
    });
    if let Err(e) = spawned {
        tracing::error!(error = %e, "could not follow the project's changes");
    }
}

/// A project's running feed. Dropping it stops the feed without waiting.
pub struct ProjectFeed {
    wake: Sender<Wake>,
    stop: Arc<AtomicBool>,
    #[allow(dead_code)] // for `session_sink`
    events: UnboundedSender<FeedEvent>,
}

impl ProjectFeed {
    /// The production feed for `project`: the sidebar read through its
    /// source, the change and layout subscriptions on its link, and the
    /// timing for where it lives ([`FeedTiming::for_key`]).
    pub fn spawn(project: &ProjectHandle) -> (ProjectFeed, UnboundedReceiver<FeedEvent>) {
        let connected = Arc::new(AtomicBool::new(false));
        let (subscription, changes) = project.link.subscribe_changes(connected.clone());
        let (layout_subscription, layout) = project.link.subscribe_layout();
        // The orchestrator's title, asked of its session without attaching:
        // this machine's socket, or over the host's relay link for a remote
        // project.
        let link = project.link.clone();
        let orchestrator: Option<TitleProbe> = Some(Arc::new(move |_: &str| link.orchestrator_title()));
        Self::spawn_with(
            project.name(),
            sidebar_reader(project.source.clone()),
            FeedSources {
                connected,
                changes: Some(changes),
                layout: Some(layout),
                keep_alive: Some(Box::new((subscription, layout_subscription))),
                orchestrator,
            },
            FeedTiming::for_key(project.key()),
        )
    }

    /// A feed over an injected reader and change sources (tests use canned
    /// ones and drive `connected` by hand).
    pub fn spawn_with(
        project: &str,
        reader: Reader,
        sources: FeedSources,
        timing: FeedTiming,
    ) -> (ProjectFeed, UnboundedReceiver<FeedEvent>) {
        let (events_tx, events_rx) = unbounded();
        let (wake_tx, wake_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let feed = ProjectFeed {
            wake: wake_tx,
            stop: stop.clone(),
            events: events_tx.clone(),
        };
        let project = project.to_string();
        let mut sources = sources;
        if let Some(changes) = sources.changes.take() {
            // Docs change refreshes the Documentation, not the board.
            forward(changes, feed.wake.clone(), |change| (!change.is_docs()).then_some(Wake::Read));
        }
        if let Some(layout) = sources.layout.take() {
            forward(layout, feed.wake.clone(), |event| Some(Wake::Layout(event)));
        }
        let spawned = thread::Builder::new()
            .name(format!("shelbi-desktop-feed-{project}"))
            .spawn(move || {
                feed_loop(&project, reader, sources, timing, &wake_rx, &events_tx, &stop)
            });
        if let Err(e) = spawned {
            tracing::error!(error = %e, "could not start the refresh feed");
        }
        (feed, events_rx)
    }

    /// A feed with no thread behind it (gpui tests, whose scheduler rejects
    /// wakes from other threads): it never reads, and its stop flag says
    /// whether it has been dropped.
    #[cfg(test)]
    pub fn inert() -> (ProjectFeed, UnboundedReceiver<FeedEvent>, Arc<AtomicBool>) {
        let (events_tx, events_rx) = unbounded();
        let (wake_tx, _) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let feed = ProjectFeed {
            wake: wake_tx,
            stop: stop.clone(),
            events: events_tx,
        };
        (feed, events_rx, stop)
    }

    /// Ask for a refresh now. Never blocks; coalesces with any pending one.
    pub fn request(&self) {
        let _ = self.wake.send(Wake::Read);
    }

    /// A handle the terminal views use to report their sessions' events.
    #[allow(dead_code)] // wired by dt-chat-view / dt-workspace-view
    pub fn session_sink(&self) -> SessionSink {
        SessionSink {
            events: self.events.clone(),
            wake: self.wake.clone(),
        }
    }
}

impl Drop for ProjectFeed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.wake.send(Wake::Stop);
    }
}

/// Where a feed's change wakes and daemon-link state come from.
pub struct FeedSources {
    /// `true` while the daemon change subscription is open.
    pub connected: Arc<AtomicBool>,
    /// Change wakes from the daemon; `None` for a feed with no subscription.
    pub changes: Option<Receiver<shelbi_app::changes::ChangeWake>>,
    /// Layout events from the daemon, forwarded to the window.
    pub layout: Option<Receiver<shelbi_state::LayoutEvent>>,
    /// Kept alive by the feed thread and dropped there, so a subscription's
    /// joining `Drop` never runs on the UI thread.
    pub keep_alive: Option<Box<dyn Send>>,
    /// Probes the orchestrator's title after each snapshot; a change goes
    /// out as a [`SessionNoticeKind::Title`] for [`ORCHESTRATOR_SESSION`].
    pub orchestrator: Option<TitleProbe>,
}

fn feed_loop(
    project: &str,
    reader: Reader,
    sources: FeedSources,
    timing: FeedTiming,
    wake_rx: &Receiver<Wake>,
    events: &UnboundedSender<FeedEvent>,
    stop: &AtomicBool,
) {
    let FeedSources {
        connected,
        // Forwarded into `wake_rx` (`spawn_with`).
        changes: _,
        layout: _,
        keep_alive,
        orchestrator,
    } = sources;
    let mut orchestrator_title: Option<String> = None;
    let reader_project = project.to_string();
    let refresher = spawn_refresher(move |generation| reader(&reader_project, generation));
    // A request made now is answered by the next read to begin, so there is
    // one to wait for until that many have been taken.
    let request = || {
        let owed = refresher.reads().started() + 1;
        refresher.request();
        (owed, Instant::now())
    };
    let (mut owed, mut last_request) = request();
    let mut watch = LinkWatch::new(timing.grace);
    let mut was_connected: Option<bool> = None;

    // The wake that ended the last wait.
    let mut woken: Option<Wake> = None;

    while !stop.load(Ordering::Acquire) {
        let mut wake = false;
        for received in woken.take().into_iter().chain(wake_rx.try_iter()) {
            match received {
                Wake::Read => wake = true,
                Wake::Layout(event) => {
                    wake = true;
                    if events.unbounded_send(FeedEvent::Layout(event)).is_err() {
                        return finish(refresher, keep_alive);
                    }
                }
                Wake::Stop => {}
            }
        }

        let is_connected = connected.load(Ordering::Acquire);
        // Reconnecting, even after a blip too short to show, may have missed
        // changes: refresh.
        wake |= is_connected && was_connected == Some(false);
        was_connected = Some(is_connected);
        match watch.observe(is_connected, Instant::now(), refresher.reads()) {
            LinkStep::Same => {}
            // The read this asks for brings the link back (below).
            LinkStep::Reconnected => wake = true,
            LinkStep::Show(link) => {
                if events.unbounded_send(FeedEvent::Link(link)).is_err() {
                    break;
                }
            }
        }

        // Poll while the subscription is down, shown yet or not.
        let interval = if is_connected {
            timing.live_interval
        } else {
            timing.poll_interval
        };
        if wake || last_request.elapsed() >= interval {
            (owed, last_request) = request();
        }

        // A read can begin between counting and asking, and the one asked for
        // after it: then more have begun than were owed.
        let taken = refresher.reads().taken();
        let landed = if taken < owed || taken < refresher.reads().started() {
            refresher.recv_timeout(timing.slice)
        } else {
            // Nothing to wait for but a wake or the next safety refresh.
            let quiet = is_connected && watch.shown() == Some(DaemonLink::Live);
            let slice = if quiet { timing.idle_slice } else { timing.slice };
            woken = wake_rx.recv_timeout(slice.min(interval.saturating_sub(last_request.elapsed()))).ok();
            None
        };
        if let Some(first) = landed {
            let newest = refresher.latest().unwrap_or(first);
            if events
                .unbounded_send(FeedEvent::Snapshot(Box::new(newest)))
                .is_err()
            {
                break;
            }
            // After the snapshot it vouches for, so the window never draws the
            // outage's stale state as live.
            if let LinkStep::Show(link) = watch.read_landed(refresher.reads()) {
                if events.unbounded_send(FeedEvent::Link(link)).is_err() {
                    break;
                }
            }
            if let Some(title) = orchestrator.as_ref().and_then(|probe| probe(project)) {
                if orchestrator_title.as_ref() != Some(&title) {
                    orchestrator_title = Some(title.clone());
                    let notice = FeedEvent::Session(SessionNotice {
                        session: ORCHESTRATOR_SESSION.to_string(),
                        kind: SessionNoticeKind::Title(title),
                    });
                    if events.unbounded_send(notice).is_err() {
                        break;
                    }
                }
            }
        }
    }
    finish(refresher, keep_alive);
}

/// Wind the refresher and subscription down on this (background) thread.
fn finish(refresher: shelbi_app::RefreshHandle, keep_alive: Option<Box<dyn Send>>) {
    drop(refresher);
    drop(keep_alive);
}

/// Reports a session's title and exit into its project's feed.
#[allow(dead_code)] // wired by dt-chat-view / dt-workspace-view
#[derive(Clone)]
pub struct SessionSink {
    events: UnboundedSender<FeedEvent>,
    wake: Sender<Wake>,
}

#[allow(dead_code)]
impl SessionSink {
    /// Forward the parts of a `shelbi-client` session event the shell cares
    /// about. An exit also refreshes: a session ending changes workspace state.
    pub fn forward(&self, session: &str, event: &SessionEvent) {
        let kind = match event {
            SessionEvent::Title(title) => SessionNoticeKind::Title(title.clone()),
            SessionEvent::Exited(_) => {
                let _ = self.wake.send(Wake::Read);
                SessionNoticeKind::Exited
            }
            _ => return,
        };
        let _ = self.events.unbounded_send(FeedEvent::Session(SessionNotice {
            session: session.to_string(),
            kind,
        }));
    }
}

/// An app-wide subscription on the daemon's control socket that wakes the
/// feed of whichever project a [`Notice::Changed`] names. It subscribes
/// without registering as an attached client: the app's one registration is
/// bootstrap's control watch (`platform::control`), which also handles the
/// detach and relaunch pushes. Reconnects on its own while the daemon is down.
#[derive(Clone)]
pub struct ControlWatcher {
    wakes: Arc<Mutex<HashMap<String, Vec<Sender<Wake>>>>>,
}

impl ControlWatcher {
    /// Start the watcher thread.
    pub fn spawn() -> ControlWatcher {
        let watcher = ControlWatcher {
            wakes: Arc::new(Mutex::new(HashMap::new())),
        };
        let thread_watcher = watcher.clone();
        let spawned = thread::Builder::new()
            .name("shelbi-desktop-control".into())
            .spawn(move || thread_watcher.run());
        if let Err(e) = spawned {
            tracing::error!(error = %e, "could not start the control-socket watcher");
        }
        watcher
    }

    /// Route `project`'s change notes to `feed`.
    pub fn watch(&self, project: &str, feed: &ProjectFeed) {
        self.wakes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(project.to_string())
            .or_default()
            .push(feed.wake.clone());
    }

    /// Wake every live feed of `project`, pruning closed ones.
    fn wake(&self, project: &str) {
        let mut wakes = self.wakes.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(senders) = wakes.get_mut(project) {
            senders.retain(|tx| tx.send(Wake::Read).is_ok());
        }
    }

    fn run(&self) {
        loop {
            let connected = shelbi_state::control_socket_path()
                .ok()
                .and_then(|sock| ControlClient::connect(&sock, shelbi_state::CLIENT_VERSION).ok())
                .and_then(|client| client.subscribe().ok());
            if let Some(mut subscription) = connected {
                loop {
                    match subscription.recv() {
                        Ok(Some(Notice::Changed(note))) => self.wake(&note.project),
                        Ok(Some(_)) => {}
                        Ok(None) | Err(_) => break,
                    }
                }
            }
            thread::sleep(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_feed_polls_more_slowly_than_a_local_one() {
        use shelbi_app::source::ProjectKey;
        let local = FeedTiming::for_key(&ProjectKey::local("p"));
        let remote = FeedTiming::for_key(&ProjectKey::remote("devbox", "p"));
        assert_eq!(local.poll_interval, FeedTiming::default().poll_interval);
        assert!(remote.poll_interval > local.poll_interval);
        assert!(remote.live_interval > local.live_interval);
    }

    /// A remote window's feed, over the far host's relay link: the far
    /// daemon's `Changed` (another client there moved a card) wakes it at
    /// once, long before its 20s safety refresh, and its snapshot is the far
    /// project's.
    #[test]
    fn a_far_changed_note_wakes_a_remote_feed() {
        let far = crate::remote_fixture::FarHost::new("feed");
        let mut remote = crate::app::RemoteWindow::new(far.session(), far.listing(), far.link.clone(), far.remote.clone());
        let handle = remote.handle_for_test(crate::remote_fixture::PROJECT);
        let (feed, mut events) = ProjectFeed::spawn(&handle);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            while let Some(event) = futures::executor::block_on(events.next()) {
                if tx.send(event).is_err() {
                    return;
                }
            }
        });
        let wait = Duration::from_secs(10);
        let mut snapshots = 0;
        let mut live = false;
        let deadline = Instant::now() + wait;
        while !(live && snapshots > 0) {
            assert!(Instant::now() < deadline, "the feed never went live over the link");
            match rx.recv_timeout(wait).expect("the feed's first events") {
                FeedEvent::Link(DaemonLink::Live) => live = true,
                FeedEvent::Snapshot(snapshot) => {
                    let sidebar = snapshot.sidebar.expect("the far project's sidebar");
                    // The far fixture project's display name, read far side.
                    assert_eq!(sidebar.project_label, "My project");
                    snapshots += 1;
                }
                _ => {}
            }
        }
        // Let the far daemon's subscription land, then drain what came.
        thread::sleep(Duration::from_millis(300));
        while rx.try_recv().is_ok() {}

        far.far_move("t-2", "todo");
        let woke = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_secs(5)).expect("a far Changed wakes the feed") {
                FeedEvent::Snapshot(_) => break,
                _ => continue,
            }
        }
        assert!(woke.elapsed() < FeedTiming::remote().live_interval / 4, "{:?}", woke.elapsed());
        drop(feed);
    }

    use futures::StreamExt;
    use shelbi_app::view::SidebarModel;

    fn canned(label: &'static str) -> Reader {
        Arc::new(move |project, generation| Snapshot {
            generation,
            sidebar: Some(SidebarModel::skeleton(&format!("{project}:{label}"))),
            ..Default::default()
        })
    }

    fn fast() -> FeedTiming {
        FeedTiming {
            live_interval: Duration::from_secs(60),
            poll_interval: Duration::from_millis(40),
            slice: Duration::from_millis(5),
            idle_slice: Duration::from_millis(5),
            grace: Duration::from_millis(60),
        }
    }

    fn sources(connected: &Arc<AtomicBool>) -> FeedSources {
        FeedSources {
            connected: connected.clone(),
            changes: None,
            layout: None,
            keep_alive: None,
            orchestrator: None,
        }
    }

    /// Block (with a deadline) for the next event matching `want`.
    fn next_matching(
        rx: &mut UnboundedReceiver<FeedEvent>,
        want: impl Fn(&FeedEvent) -> bool,
    ) -> FeedEvent {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline, "timed out waiting for a feed event");
            match rx.try_recv() {
                Ok(ev) if want(&ev) => return ev,
                Ok(_) => {}
                Err(futures::channel::mpsc::TryRecvError::Closed) => panic!("feed closed"),
                Err(_) => thread::sleep(Duration::from_millis(2)),
            }
        }
    }

    fn is_snapshot(ev: &FeedEvent) -> bool {
        matches!(ev, FeedEvent::Snapshot(_))
    }

    #[test]
    fn spawning_and_requesting_never_block_on_a_slow_read() {
        // An unreachable SSH host makes a read take seconds; the window's
        // thread must not feel it.
        let slow: Reader = Arc::new(|project, generation| {
            thread::sleep(Duration::from_millis(400));
            Snapshot {
                generation,
                sidebar: Some(SidebarModel::skeleton(project)),
                ..Default::default()
            }
        });
        let connected = Arc::new(AtomicBool::new(true));
        let t0 = Instant::now();
        let (feed, rx) = ProjectFeed::spawn_with("demo", slow, sources(&connected), fast());
        feed.request();
        feed.request();
        assert!(
            t0.elapsed() < Duration::from_millis(50),
            "spawn + request took {:?}",
            t0.elapsed()
        );
        let t1 = Instant::now();
        drop(feed);
        assert!(t1.elapsed() < Duration::from_millis(50), "drop must not join");
        drop(rx);
    }

    #[test]
    fn publishes_the_projects_snapshot() {
        let connected = Arc::new(AtomicBool::new(true));
        let (_feed, mut rx) =
            ProjectFeed::spawn_with("demo", canned("a"), sources(&connected), fast());
        let FeedEvent::Snapshot(snap) = next_matching(&mut rx, is_snapshot) else {
            unreachable!()
        };
        assert_eq!(snap.sidebar.unwrap().project_label, "demo:a");
    }

    #[test]
    fn a_lost_daemon_degrades_to_polling_and_recovers_on_its_own() {
        let connected = Arc::new(AtomicBool::new(true));
        let (_feed, mut rx) =
            ProjectFeed::spawn_with("demo", canned("a"), sources(&connected), fast());
        assert!(matches!(
            next_matching(&mut rx, |e| matches!(e, FeedEvent::Link(_))),
            FeedEvent::Link(DaemonLink::Live)
        ));
        next_matching(&mut rx, is_snapshot);

        // The daemon goes away: the indicator flips to polling, and
        // snapshots keep arriving with no wake at all.
        connected.store(false, Ordering::Release);
        assert!(matches!(
            next_matching(&mut rx, |e| matches!(e, FeedEvent::Link(_))),
            FeedEvent::Link(DaemonLink::Polling)
        ));
        for _ in 0..3 {
            next_matching(&mut rx, is_snapshot);
        }

        // It comes back: live again, without anyone asking.
        connected.store(true, Ordering::Release);
        assert!(matches!(
            next_matching(&mut rx, |e| matches!(e, FeedEvent::Link(_))),
            FeedEvent::Link(DaemonLink::Live)
        ));
    }

    /// A daemon restart drops the subscription for about half a second:
    /// shorter than the grace, it never shows as polling.
    #[test]
    fn a_blip_under_the_grace_never_shows_polling() {
        let connected = Arc::new(AtomicBool::new(true));
        let timing = FeedTiming {
            grace: Duration::from_millis(400),
            ..fast()
        };
        let (_feed, mut rx) = ProjectFeed::spawn_with("demo", canned("a"), sources(&connected), timing);
        assert!(matches!(
            next_matching(&mut rx, |e| matches!(e, FeedEvent::Link(_))),
            FeedEvent::Link(DaemonLink::Live)
        ));
        connected.store(false, Ordering::Release);
        // It polls meanwhile, without saying so.
        next_matching(&mut rx, is_snapshot);
        next_matching(&mut rx, is_snapshot);
        connected.store(true, Ordering::Release);
        thread::sleep(Duration::from_millis(500));
        while let Ok(ev) = rx.try_recv() {
            assert!(!matches!(ev, FeedEvent::Link(_)), "the link never changed: {ev:?}");
        }
    }

    /// Back from an outage, the link turns Live only after a snapshot read
    /// with the daemon back, and after it: the window never draws the
    /// outage's state as live.
    #[test]
    fn a_reconnect_shows_live_after_a_read_made_once_back() {
        let connected = Arc::new(AtomicBool::new(true));
        let seen = connected.clone();
        // Each read says whether the daemon was up when it began, and takes a
        // while, so one is in flight when the daemon comes back.
        let reader: Reader = Arc::new(move |_project, generation| {
            let up = seen.load(Ordering::Acquire);
            thread::sleep(Duration::from_millis(30));
            Snapshot {
                generation,
                sidebar: Some(SidebarModel::skeleton(if up { "up" } else { "down" })),
                ..Default::default()
            }
        });
        let (_feed, mut rx) = ProjectFeed::spawn_with("demo", reader, sources(&connected), fast());
        next_matching(&mut rx, |e| matches!(e, FeedEvent::Link(DaemonLink::Live)));
        connected.store(false, Ordering::Release);
        next_matching(&mut rx, |e| matches!(e, FeedEvent::Link(DaemonLink::Polling)));
        // Mid-read of the outage.
        next_matching(&mut rx, is_snapshot);
        connected.store(true, Ordering::Release);
        let mut last_label = None;
        loop {
            match next_matching(&mut rx, |_| true) {
                FeedEvent::Snapshot(snap) => last_label = Some(snap.sidebar.unwrap().project_label),
                FeedEvent::Link(DaemonLink::Live) => break,
                FeedEvent::Link(DaemonLink::Polling) => panic!("polling again"),
                _ => {}
            }
        }
        assert_eq!(last_label.as_deref(), Some("up"), "the snapshot before Live was read with the daemon back");
    }

    #[test]
    fn a_daemon_change_wakes_a_refresh() {
        let connected = Arc::new(AtomicBool::new(true));
        let (change_tx, change_rx) = mpsc::channel();
        let (_feed, mut rx) = ProjectFeed::spawn_with(
            "demo",
            canned("a"),
            FeedSources {
                connected,
                changes: Some(change_rx),
                layout: None,
                keep_alive: None,
                orchestrator: None,
            },
            fast(),
        );
        next_matching(&mut rx, is_snapshot);
        // Live with a 60s safety interval: only the wake can cause this one.
        change_tx.send(shelbi_app::changes::ChangeWake::Board).unwrap();
        next_matching(&mut rx, is_snapshot);
    }

    #[test]
    fn the_orchestrator_title_is_probed_after_refreshes_and_sent_on_change() {
        let connected = Arc::new(AtomicBool::new(false));
        let titles = Arc::new(Mutex::new(vec![
            "shelbi:working".to_string(),
            "shelbi:working".to_string(),
            "shelbi:idle".to_string(),
        ]));
        let probe_titles = titles.clone();
        let probe: TitleProbe = Arc::new(move |project| {
            assert_eq!(project, "demo");
            let mut t = probe_titles.lock().unwrap();
            (t.len() > 1).then(|| t.remove(0)).or_else(|| t.first().cloned())
        });
        let (_feed, mut rx) = ProjectFeed::spawn_with(
            "demo",
            canned("a"),
            FeedSources {
                orchestrator: Some(probe),
                ..sources(&connected)
            },
            fast(),
        );
        let title = |ev: FeedEvent| match ev {
            FeedEvent::Session(SessionNotice {
                session,
                kind: SessionNoticeKind::Title(t),
            }) => (session, t),
            other => panic!("{other:?}"),
        };
        let is_title = |e: &FeedEvent| matches!(e, FeedEvent::Session(_));
        // The repeat of `working` is not re-sent.
        assert_eq!(
            title(next_matching(&mut rx, is_title)),
            ("orch".to_string(), "shelbi:working".to_string())
        );
        assert_eq!(
            title(next_matching(&mut rx, is_title)),
            ("orch".to_string(), "shelbi:idle".to_string())
        );
    }

    #[test]
    fn a_layout_event_reaches_the_window_and_refreshes() {
        let connected = Arc::new(AtomicBool::new(true));
        let (layout_tx, layout_rx) = mpsc::channel();
        let (_feed, mut rx) = ProjectFeed::spawn_with(
            "demo",
            canned("a"),
            FeedSources {
                connected,
                changes: None,
                layout: Some(layout_rx),
                keep_alive: None,
                orchestrator: None,
            },
            fast(),
        );
        next_matching(&mut rx, is_snapshot);
        let opened = shelbi_state::LayoutEvent::ReviewOpened {
            workspace: "review-1".into(),
            task: "t-1".into(),
        };
        layout_tx.send(opened.clone()).unwrap();
        let ev = next_matching(&mut rx, |e| matches!(e, FeedEvent::Layout(_)));
        let FeedEvent::Layout(event) = ev else { unreachable!() };
        assert_eq!(event, opened);
        // The slot's row changed too: the event also wakes a refresh.
        next_matching(&mut rx, is_snapshot);
    }

    #[test]
    fn session_title_and_exit_reach_the_window() {
        let connected = Arc::new(AtomicBool::new(true));
        let (feed, mut rx) =
            ProjectFeed::spawn_with("demo", canned("a"), sources(&connected), fast());
        let sink = feed.session_sink();
        sink.forward("orch", &SessionEvent::Title("claude".into()));
        sink.forward("orch", &SessionEvent::Bell);
        let ev = next_matching(&mut rx, |e| matches!(e, FeedEvent::Session(_)));
        let FeedEvent::Session(notice) = ev else { unreachable!() };
        assert_eq!(
            notice,
            SessionNotice {
                session: "orch".into(),
                kind: SessionNoticeKind::Title("claude".into()),
            }
        );
    }

    /// Nothing polls for a wake: a feed asleep for a minute reads as soon as
    /// it is asked, a change comes in, or a slot opens, and ends at once.
    #[test]
    fn a_sleeping_feed_wakes_at_once() {
        let connected = Arc::new(AtomicBool::new(true));
        let (change_tx, change_rx) = mpsc::channel();
        let (layout_tx, layout_rx) = mpsc::channel();
        let timing = FeedTiming { idle_slice: Duration::from_secs(60), ..fast() };
        let sources = FeedSources { changes: Some(change_rx), layout: Some(layout_rx), ..sources(&connected) };
        let (feed, mut rx) = ProjectFeed::spawn_with("demo", canned("sleepy"), sources, timing);
        let mut read = || {
            next_matching(&mut rx, is_snapshot);
            // Asleep again.
            thread::sleep(Duration::from_millis(50));
        };
        read();
        let first = Instant::now();
        feed.request();
        read();
        change_tx.send(shelbi_app::changes::ChangeWake::Board).unwrap();
        read();
        let opened = shelbi_state::LayoutEvent::ReviewOpened { workspace: "review-1".into(), task: "t-1".into() };
        layout_tx.send(opened).unwrap();
        read();
        assert!(first.elapsed() < Duration::from_secs(30), "{:?}", first.elapsed());
        // Its end of the change channel goes with the feed's.
        drop(feed);
        let deadline = Instant::now() + Duration::from_secs(30);
        while change_tx.send(shelbi_app::changes::ChangeWake::Board).is_ok() {
            assert!(Instant::now() < deadline, "the feed is over");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_feed_ends_when_the_window_drops_it() {
        let connected = Arc::new(AtomicBool::new(true));
        let (feed, rx) = ProjectFeed::spawn_with("demo", canned("a"), sources(&connected), fast());
        drop(feed);
        // The channel closes once the thread has wound down.
        let rest: Vec<FeedEvent> = futures::executor::block_on(rx.collect());
        assert!(rest.len() < 10);
    }

    #[test]
    fn control_watcher_wakes_only_the_named_project() {
        let watcher = ControlWatcher {
            wakes: Arc::new(Mutex::new(HashMap::new())),
        };
        let connected = Arc::new(AtomicBool::new(true));
        let (demo, mut demo_rx) =
            ProjectFeed::spawn_with("demo", canned("a"), sources(&connected), fast());
        watcher.watch("demo", &demo);
        next_matching(&mut demo_rx, is_snapshot);
        watcher.wake("other");
        watcher.wake("demo");
        next_matching(&mut demo_rx, is_snapshot);
        // A closed feed is pruned on the next wake.
        drop(demo);
        drop(demo_rx);
        thread::sleep(Duration::from_millis(50));
        watcher.wake("demo");
        assert!(watcher.wakes.lock().unwrap()["demo"].is_empty());
    }
}
