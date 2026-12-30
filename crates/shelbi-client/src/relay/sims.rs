//! The far end of the relay's `simulator` service
//! ([`shelbi_proto::RelayService::Simulator`], relay protocol v4): the
//! simulators Shelbi runs on this machine, for a window on another.
//!
//! A stream is one of three things:
//!
//! - **Requests** (no `attach`): list, start and stop them, framed as
//!   `query`'s are and answered by the [`SimHandler`] the far CLI injects
//!   (`shelbi_orchestrator::sim_far`). The relay doesn't look inside.
//! - **A simulator** (`attach`): the simulator protocol
//!   ([`shelbi_proto::sim`]) to and from that simulator's host, whose socket
//!   [`SimHost`] connects. Touches and keys go up as they come. Pictures come
//!   down **paced** ([`Pacer`]), and everything else the host says (its
//!   status, its answers) comes down at once, never behind a picture.
//! - **Another machine's** (`machine`): the stream is passed on to that
//!   machine's own relay ([`SimRouter`]) unchanged, both ways. The pacing is
//!   done there, against what the client says it got, so it paces the whole
//!   way.
//!
//! **Why pace.** The stream shares the machine's one SSH channel with every
//! terminal on it. A picture sent faster than the link takes waits in the
//! pipe, and so does every keystroke's echo behind it. So the relay keeps
//! what is on its way small, measured against what the client says it got
//! ([`ClientMessage::Seen`]):
//!
//! - It never has more than its window of picture bytes unanswered. A picture
//!   that doesn't fit is **skipped**, with the ones after it, up to the next
//!   one that needs no earlier one (a keyframe), which it asks the host for
//!   once the link has room. Skipping costs smoothness, never delay.
//! - When answers come back later than the link's own round trip by more than
//!   [`QUEUE_TARGET`], a queue is building: the window shrinks, and the
//!   picture first gets **coarser**: half size, which is under half the data
//!   (`Research/simulator-panes-spike.md`), and a quarter if that is still too
//!   much. It goes back up a step after a calm spell, a longer one each time
//!   that was too soon.
//!
//! The host captures at the largest size anyone watching wants, so a pane on
//! the simulator's own machine at full size keeps it full size here too.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use shelbi_proto::sim::{decode, ClientMessage, SimFrame};
use shelbi_proto::RelayFrame;

use super::services::{bridge, serve_requests, Link, QueryHandler};
use super::{send_out, Links, Peel, SharedOut, DATA_CHUNK};
use crate::transport::{Transport, TransportHalves};

/// Answers one request payload of `project`'s, as a [`QueryHandler`]
/// answers a `query`. Runs on the stream's worker thread on the far machine.
pub type SimHandler = Arc<dyn Fn(&str, &[u8], &mut dyn FnMut(Vec<u8>)) + Send + Sync>;

/// Connects to the host of `project`'s simulator `id` on this machine.
/// `Err` is a sentence for the user. Blocking; on the stream's worker thread.
pub type SimHost = Arc<dyn Fn(&str, &str) -> Result<Box<dyn Transport>, String> + Send + Sync>;

/// Opens the `simulator` stream of `project` on another of its machines
/// (`machine`, by its name in the project) through that machine's relay,
/// attached to simulator `attach` there or not. `Err` is a sentence for the
/// user. Blocking; on the stream's worker thread.
pub type SimRouter = Arc<dyn Fn(&str, &str, Option<&str>) -> Result<Box<dyn Transport>, String> + Send + Sync>;

/// What a relay needs to serve its `simulator` service.
#[derive(Clone)]
pub struct SimServices {
    pub answer: SimHandler,
    pub host: SimHost,
    /// `None`: no other machine's.
    pub route: Option<SimRouter>,
}

/// Open a `simulator` stream: on a worker thread, as the second hop or the
/// host's socket may take a moment. The client sends nothing before `Opened`.
pub(super) fn open(
    stream: u32,
    project: String,
    machine: Option<String>,
    attach: Option<String>,
    sims: Option<SimServices>,
    out: &SharedOut,
    links: &Links,
) {
    let refuse = move |out: &SharedOut, error: String| {
        let _ = send_out(out, &RelayFrame::OpenError { stream, error });
    };
    let Some(sims) = sims else {
        return refuse(out, "This machine's Shelbi doesn't run simulators.".into());
    };
    if machine.is_none() && attach.is_none() {
        let answer = sims.answer.clone();
        let handler: QueryHandler = Arc::new(move |payload, reply| answer(&project, payload, reply));
        serve_requests(stream, handler, out, links);
        let _ = send_out(out, &RelayFrame::Opened { stream });
        return;
    }
    let (out, links) = (out.clone(), links.clone());
    std::thread::spawn(move || {
        let opened = match &machine {
            Some(machine) => match &sims.route {
                Some(route) => route(&project, machine, attach.as_deref()).map(|t| (t, false)),
                None => Err(format!("This Shelbi can't reach {machine}'s simulators.")),
            },
            None => (sims.host)(&project, attach.as_deref().unwrap_or_default()).map(|t| (t, true)),
        };
        let halves = opened.and_then(|(transport, paced)| {
            transport.split().map(|halves| (halves, paced)).map_err(|e| format!("Couldn't reach the simulator: {e}."))
        });
        match halves {
            Ok((halves, true)) => pace(stream, halves, out, links),
            Ok((halves, false)) => bridge(stream, halves, Peel::Raw, out, links),
            Err(error) => refuse(&out, error),
        }
    });
}

type HostWrite = Arc<Mutex<Box<dyn Write + Send>>>;

/// Carry simulator protocol between the client on `stream` and the host
/// whose socket is `halves`, pacing the pictures. Runs on the stream's worker
/// thread until either side closes.
fn pace(stream: u32, halves: TransportHalves, out: SharedOut, links: Links) {
    let (read, write, shutdown) = halves;
    let write: HostWrite = Arc::new(Mutex::new(write));
    let pacer = Arc::new(Mutex::new(Pacer::new(Instant::now())));
    let (inbox, chunks) = channel();
    links.lock().unwrap().insert(stream, Link::Sim { inbox, shutdown });
    if send_out(&out, &RelayFrame::Opened { stream }).is_err() {
        if let Some(link) = links.lock().unwrap().remove(&stream) {
            link.shutdown();
        }
        return;
    }
    {
        let (write, pacer, out, links) = (write.clone(), pacer.clone(), out.clone(), links.clone());
        std::thread::spawn(move || {
            up(chunks, &write, &pacer);
            // The client went, or the host stopped taking: either way it ends.
            close(stream, &out, &links);
        });
    }
    down(stream, read, &write, &pacer, &out);
    close(stream, &out, &links);
}

/// Forget `stream` and tell the client, unless it is gone already.
fn close(stream: u32, out: &SharedOut, links: &Links) {
    let known = links.lock().unwrap().remove(&stream);
    if let Some(link) = known {
        link.shutdown();
        let _ = send_out(out, &RelayFrame::Close { stream });
    }
}

fn say_to_host(write: &HostWrite, message: ClientMessage) -> bool {
    match SimFrame::Client(message).encode() {
        Ok(bytes) => write.lock().unwrap().write_all(&bytes).is_ok(),
        Err(_) => false,
    }
}

/// What the client sends, to the host: the relay keeps what is for it. Also
/// asks for a keyframe that came due after the client's last answer, as
/// nothing else would.
fn up(chunks: Receiver<Vec<u8>>, write: &HostWrite, pacer: &Mutex<Pacer>) {
    let mut buf = Vec::new();
    loop {
        let owed = pacer.lock().unwrap().keyframe_owed_in(Instant::now());
        let got = match owed {
            Some(wait) => chunks.recv_timeout(wait),
            None => chunks.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match got {
            Ok(bytes) => buf.extend_from_slice(&bytes),
            Err(RecvTimeoutError::Timeout) => {
                let ask = pacer.lock().unwrap().ask_keyframe(Instant::now());
                if ask.is_some_and(|scale| !say_to_host(write, ClientMessage::Watch { scale })) {
                    return;
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
        loop {
            let (frame, taken) = match decode(&buf) {
                Ok(Some(found)) => found,
                Ok(None) => break,
                Err(_) => return,
            };
            let raw: Vec<u8> = buf.drain(..taken).collect();
            let now = Instant::now();
            let sent = match frame {
                Some(SimFrame::Client(ClientMessage::Seen { pictures })) => {
                    let ask = pacer.lock().unwrap().seen(now, pictures);
                    ask.is_none_or(|scale| say_to_host(write, ClientMessage::Watch { scale }))
                }
                Some(SimFrame::Client(ClientMessage::Watch { scale })) => {
                    let scale = pacer.lock().unwrap().watch(scale);
                    say_to_host(write, ClientMessage::Watch { scale })
                }
                Some(SimFrame::Client(ClientMessage::Unwatch)) => {
                    pacer.lock().unwrap().unwatch();
                    write.lock().unwrap().write_all(&raw).is_ok()
                }
                _ => write.lock().unwrap().write_all(&raw).is_ok(),
            };
            if !sent {
                return;
            }
        }
    }
}

/// What the host says, to the client: pictures as the pacer lets them,
/// everything else at once.
fn down(stream: u32, mut read: impl Read, write: &HostWrite, pacer: &Mutex<Pacer>, out: &SharedOut) {
    let mut buf: Vec<u8> = Vec::with_capacity(256 * 1024);
    let mut more = vec![0u8; 256 * 1024];
    loop {
        loop {
            let (frame, taken) = match decode(&buf) {
                Ok(Some(found)) => found,
                Ok(None) => break,
                Err(_) => return,
            };
            let now = Instant::now();
            let (send, ask) = match &frame {
                Some(SimFrame::Picture(p)) => pacer.lock().unwrap().picture(now, p.keyframe, taken),
                Some(SimFrame::Image(_)) => {
                    pacer.lock().unwrap().image(now, taken);
                    (true, None)
                }
                _ => (true, None),
            };
            if let Some(scale) = ask {
                if !say_to_host(write, ClientMessage::Watch { scale }) {
                    return;
                }
            }
            if send {
                for piece in buf[..taken].chunks(DATA_CHUNK) {
                    if send_out(out, &RelayFrame::Data { stream, bytes: piece.to_vec() }).is_err() {
                        return;
                    }
                }
            }
            buf.drain(..taken);
        }
        match read.read(&mut more) {
            Ok(0) => return,
            Ok(n) => buf.extend_from_slice(&more[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

// ---------------------------------------------------------------------------
// The pacer

/// The window a stream starts with: a few pictures at full size.
const START_WINDOW: usize = 128 * 1024;
/// The least it shrinks to: small, as what is on its way is what input
/// answers wait behind on a slow link (at 1 Mbit/s 8 KiB is 65 ms). A picture
/// bigger than the window still goes once nothing else is on its way.
const MIN_WINDOW: usize = 8 * 1024;
/// The most: more than a fast link needs at 60 pictures a second.
const MAX_WINDOW: usize = 4 * 1024 * 1024;
/// How much later than the link's own round trip an answer may come before
/// the link counts as queueing.
pub const QUEUE_TARGET: Duration = Duration::from_millis(60);
/// The size a congested link gets, of the device's own pixels: the first
/// step down.
pub const COARSE: f64 = 0.5;
/// The sizes it steps down through, from what the client wants.
const STEPS: [f64; 2] = [COARSE, 0.25];
/// The least time between two steps down: each needs a new capture to show.
const STEP_EVERY: Duration = Duration::from_secs(2);
/// The least time between two asks for a keyframe.
const KEYFRAME_EVERY: Duration = Duration::from_millis(300);
/// How long a calm spell before going back to full size, at first.
const HOLD_FIRST: Duration = Duration::from_secs(15);
/// The longest it waits.
const HOLD_MAX: Duration = Duration::from_secs(300);
/// Congestion this soon after going back up means it was too soon.
const RELAPSE: Duration = Duration::from_secs(5);
/// How long a late answer must last to count: the shortest round trip over
/// this span is what is judged. A keyframe takes a while to cross a slow link
/// and the pictures behind it wait for it, but that queue drains; one that
/// lasts is the link not keeping up. Measured over SSH, judging each answer
/// alone took a 4 Mbit/s link that fits the full size down to a quarter.
const LATE_FOR: Duration = Duration::from_millis(400);
/// How long a measure of the link's own round trip holds before a newer one
/// replaces it: a route can get slower for good.
const BASE_FOR: Duration = Duration::from_secs(10);

/// One picture (or screenshot) on its way.
#[derive(Debug, Clone, Copy)]
struct Sent {
    bytes: usize,
    at: Instant,
}

/// Decides which pictures go, and at what size. Pure: every call is given the
/// time. See the module docs.
#[derive(Debug)]
pub struct Pacer {
    window: usize,
    in_flight: usize,
    sent: VecDeque<Sent>,
    /// Pictures and images the client has had, by its count.
    seen: u64,
    sent_count: u64,
    /// The link's own round trip: the shortest seen lately.
    base: Option<Duration>,
    period_min: Option<Duration>,
    period_from: Instant,
    /// The round trips of the last [`LATE_FOR`], with when each was had.
    recent: VecDeque<(Instant, Duration)>,
    /// The window came near to holding a picture back since it last grew.
    limited: bool,
    /// Pictures are being skipped up to the next keyframe.
    skipping: bool,
    /// A picture was skipped since a keyframe was last asked for.
    owed: bool,
    asked_keyframe: Option<Instant>,
    /// The size the client watches at; `None` while it doesn't.
    wanted: Option<f64>,
    /// How many [`STEPS`] down it is.
    level: usize,
    stepped_down_at: Option<Instant>,
    last_congested: Option<Instant>,
    cut_at: Option<Instant>,
    hold: Duration,
    stepped_up_at: Option<Instant>,
}

impl Pacer {
    pub fn new(now: Instant) -> Self {
        Pacer {
            window: START_WINDOW,
            in_flight: 0,
            sent: VecDeque::new(),
            seen: 0,
            sent_count: 0,
            base: None,
            period_min: None,
            period_from: now,
            recent: VecDeque::new(),
            limited: false,
            skipping: false,
            owed: false,
            asked_keyframe: None,
            wanted: None,
            level: 0,
            stepped_down_at: None,
            last_congested: None,
            cut_at: None,
            hold: HOLD_FIRST,
            stepped_up_at: None,
        }
    }

    /// The size the host is asked for.
    pub fn scale(&self) -> f64 {
        let wanted = self.wanted.unwrap_or(1.0);
        match self.level {
            0 => wanted,
            n => wanted.min(STEPS[n - 1]),
        }
    }

    pub fn window(&self) -> usize {
        self.window
    }

    pub fn is_coarse(&self) -> bool {
        self.level > 0
    }

    /// The client watches at `scale`: the size to ask the host for.
    pub fn watch(&mut self, scale: f64) -> f64 {
        self.wanted = Some(scale);
        self.scale()
    }

    pub fn unwatch(&mut self) {
        self.wanted = None;
    }

    /// A screenshot the client asked for: it goes whatever the window, and
    /// counts as on its way.
    pub fn image(&mut self, now: Instant, bytes: usize) {
        self.record(now, bytes);
    }

    /// A picture of `bytes` from the host: whether it goes, and a size to ask
    /// the host for, when that changes.
    pub fn picture(&mut self, now: Instant, keyframe: bool, bytes: usize) -> (bool, Option<f64>) {
        if self.skipping && !keyframe {
            return (false, None);
        }
        if self.in_flight + bytes > self.window / 2 {
            self.limited = true;
        }
        // A full window is the link not keeping up too: a coarser picture
        // beats one skipped picture after another.
        if self.in_flight > 0 && self.in_flight + bytes > self.window {
            self.skipping = true;
            self.owed = true;
            return (false, self.congested(now));
        }
        if keyframe {
            self.skipping = false;
            self.owed = false;
        }
        self.record(now, bytes);
        (true, self.maybe_step_up(now))
    }

    /// The client has had `pictures` all told: a size to ask the host for,
    /// when a keyframe is wanted now or the size changes.
    pub fn seen(&mut self, now: Instant, pictures: u64) -> Option<f64> {
        let mut rtt = None;
        let mut acked = 0;
        while self.seen < pictures.min(self.sent_count) {
            let Some(sent) = self.sent.pop_front() else { break };
            self.seen += 1;
            self.in_flight = self.in_flight.saturating_sub(sent.bytes);
            acked += sent.bytes;
            rtt = Some(now.saturating_duration_since(sent.at));
        }
        let mut ask = None;
        if let Some(rtt) = rtt {
            let base = self.base(now, rtt);
            if self.late(now, rtt) > base + QUEUE_TARGET {
                ask = self.congested(now);
            } else if std::mem::take(&mut self.limited) {
                // Only a window that held pictures back grows: one the video
                // doesn't fill would let a burst flood the link later.
                self.window = (self.window + acked / 4).min(MAX_WINDOW);
            }
        }
        self.ask_keyframe(now).or(ask)
    }

    /// A size to ask the host for, when a keyframe is wanted and may be asked
    /// for now.
    fn ask_keyframe(&mut self, now: Instant) -> Option<f64> {
        if !self.wants_keyframe() || !self.keyframe_wait(now).is_zero() {
            return None;
        }
        self.asked_keyframe = Some(now);
        self.owed = false;
        Some(self.scale())
    }

    /// How long until a keyframe that is still to be asked for may be. The
    /// answers that made room for it can all come too soon after the last ask,
    /// and then no other answer comes to ask on. `None` once it was asked for:
    /// each ask starts the host's capture over, so asking again while the host
    /// is still starting would keep it from ever sending one.
    fn keyframe_owed_in(&self, now: Instant) -> Option<Duration> {
        (self.owed && self.wants_keyframe()).then(|| self.keyframe_wait(now))
    }

    /// Pictures are being skipped, and the link has room again.
    fn wants_keyframe(&self) -> bool {
        self.skipping && self.wanted.is_some() && self.in_flight <= self.window / 2
    }

    fn keyframe_wait(&self, now: Instant) -> Duration {
        self.asked_keyframe.map_or(Duration::ZERO, |at| KEYFRAME_EVERY.saturating_sub(now.saturating_duration_since(at)))
    }

    fn record(&mut self, now: Instant, bytes: usize) {
        self.sent.push_back(Sent { bytes, at: now });
        self.sent_count += 1;
        self.in_flight += bytes;
    }

    /// The shortest round trip of the last [`LATE_FOR`], with `rtt` just
    /// measured.
    fn late(&mut self, now: Instant, rtt: Duration) -> Duration {
        self.recent.push_back((now, rtt));
        while self.recent.front().is_some_and(|(at, _)| now.saturating_duration_since(*at) > LATE_FOR) {
            self.recent.pop_front();
        }
        // Too few to judge a lasting queue by: not yet late.
        let spanned = self.recent.front().is_some_and(|(at, _)| now.saturating_duration_since(*at) >= LATE_FOR / 2);
        if !spanned {
            return Duration::ZERO;
        }
        self.recent.iter().map(|(_, rtt)| *rtt).min().unwrap_or(rtt)
    }

    /// The link's own round trip, with `rtt` just measured.
    fn base(&mut self, now: Instant, rtt: Duration) -> Duration {
        self.period_min = Some(self.period_min.map_or(rtt, |m| m.min(rtt)));
        self.base = Some(self.base.map_or(rtt, |b| b.min(rtt)));
        if now.saturating_duration_since(self.period_from) >= BASE_FOR {
            self.base = self.period_min.take();
            self.period_from = now;
        }
        self.base.unwrap_or(rtt)
    }

    /// The link can't keep up: a smaller window, at most once a round trip,
    /// and a coarser picture. A size to ask the host for, when it changes.
    fn congested(&mut self, now: Instant) -> Option<f64> {
        let once_per = self.base.unwrap_or_default() + QUEUE_TARGET;
        if self.cut_at.is_none_or(|at| now.saturating_duration_since(at) >= once_per) {
            self.window = (self.window / 2).max(MIN_WINDOW);
            self.cut_at = Some(now);
        }
        if let Some(up) = self.stepped_up_at.take() {
            if now.saturating_duration_since(up) < RELAPSE {
                self.hold = (self.hold * 2).min(HOLD_MAX);
            }
        }
        self.last_congested = Some(now);
        let next = STEPS.get(self.level).copied();
        let finer = next.is_some_and(|step| self.wanted.is_some_and(|w| w > step));
        let due = self.stepped_down_at.is_none_or(|at| now.saturating_duration_since(at) >= STEP_EVERY);
        if finer && due {
            self.level += 1;
            self.stepped_down_at = Some(now);
            return Some(self.scale());
        }
        None
    }

    /// Back to the size the client wants after a calm spell.
    fn maybe_step_up(&mut self, now: Instant) -> Option<f64> {
        let calm = self.last_congested.is_none_or(|at| now.saturating_duration_since(at) >= self.hold);
        if self.level == 0 || !calm || self.skipping || self.wanted.is_none() {
            return None;
        }
        self.level -= 1;
        self.stepped_up_at = Some(now);
        // The next step up waits for a calm spell of its own.
        self.last_congested = Some(now);
        Some(self.scale())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KB: usize = 1024;

    /// A link that takes `per_ms` bytes a millisecond after a fixed `rtt`:
    /// when each picture would arrive.
    struct Link {
        rtt: Duration,
        per_ms: usize,
        free_at: Instant,
    }

    impl Link {
        fn arrives(&mut self, now: Instant, bytes: usize) -> Instant {
            let start = self.free_at.max(now);
            self.free_at = start + Duration::from_micros((bytes * 1000 / self.per_ms) as u64);
            self.free_at + self.rtt
        }
    }

    /// Play `frames` pictures of `bytes` at 60 a second through `link`;
    /// returns the pacer and the worst delay a sent picture had.
    fn play(link: &mut Link, frames: usize, bytes: impl Fn(f64) -> usize, start: Instant) -> (Pacer, Duration, usize) {
        let mut pacer = Pacer::new(start);
        pacer.watch(1.0);
        let mut arrivals: VecDeque<Instant> = VecDeque::new();
        let mut seen = 0u64;
        let mut worst = Duration::ZERO;
        let mut skipped = 0;
        // An ask restarts the host's capture, which starts with a keyframe.
        let mut asked = true;
        for i in 0..frames {
            let now = start + Duration::from_micros(i as u64 * 16_667);
            while arrivals.front().is_some_and(|at| *at <= now) {
                arrivals.pop_front();
                seen += 1;
                asked |= pacer.seen(now, seen).is_some();
            }
            let keyframe = std::mem::take(&mut asked) || i % 120 == 0;
            let size = bytes(pacer.scale()) * if keyframe { 6 } else { 1 };
            let (send, ask) = pacer.picture(now, keyframe, size);
            asked |= ask.is_some();
            if send {
                let at = link.arrives(now, size);
                // After the first seconds, which it spends finding the link.
                if i >= 180 {
                    worst = worst.max(at - now);
                }
                arrivals.push_back(at);
            } else {
                skipped += 1;
            }
        }
        (pacer, worst, skipped)
    }

    #[test]
    fn a_fast_link_gets_every_picture_at_full_size() {
        let start = Instant::now();
        // 100 Mbit/s.
        let mut link = Link { rtt: Duration::from_millis(5), per_ms: 12_500, free_at: start };
        let (pacer, worst, skipped) = play(&mut link, 600, |_| 14 * KB, start);
        assert_eq!(skipped, 0);
        assert!(!pacer.is_coarse());
        assert!(worst < Duration::from_millis(20), "{worst:?}");
    }

    #[test]
    fn a_slow_link_gets_a_coarser_picture_and_no_growing_delay() {
        let start = Instant::now();
        // 2 Mbit/s with 40 ms of its own: neither full size (850 KB/s) nor
        // half size (410 KB/s) fits.
        let mut link = Link { rtt: Duration::from_millis(40), per_ms: 250, free_at: start };
        let (pacer, worst, skipped) = play(&mut link, 1200, |scale| (14.0 * KB as f64 * scale * scale.sqrt()) as usize, start);
        assert!(pacer.is_coarse(), "it stepped down");
        assert!(skipped > 0, "it skipped rather than queue");
        assert!(skipped < 300, "but most pictures went: {skipped} of 1200 didn't");
        // What waits in the pipe stays a fraction of a second, where sending
        // everything would have had it grow by seconds.
        assert!(worst < Duration::from_millis(400), "{worst:?}");
    }

    #[test]
    fn a_skip_waits_for_a_keyframe_and_asks_for_one_when_there_is_room() {
        let now = Instant::now();
        let mut pacer = Pacer::new(now);
        assert_eq!(pacer.watch(1.0), 1.0);
        assert_eq!(pacer.picture(now, true, 200 * KB), (true, None));
        // The next doesn't fit: skipped, and the picture gets coarser.
        assert_eq!(pacer.picture(now, false, 100 * KB), (false, Some(COARSE)));
        assert!(!pacer.picture(now, false, KB).0, "nothing until a keyframe");
        // The first went through: room, so a keyframe is asked for.
        let later = now + Duration::from_millis(30);
        assert_eq!(pacer.seen(later, 1), Some(COARSE));
        assert_eq!(pacer.seen(later, 1), None, "asked once");
        assert!(!pacer.picture(later, false, KB).0);
        assert_eq!(pacer.picture(later, true, 50 * KB), (true, None));
        assert_eq!(pacer.picture(later, false, KB), (true, None), "and on from it");
    }

    #[test]
    fn a_keyframe_wanted_too_soon_after_the_last_is_asked_for_later_and_once() {
        let ms = Duration::from_millis;
        let now = Instant::now();
        let mut pacer = Pacer::new(now);
        pacer.watch(1.0);
        pacer.picture(now, true, 100 * KB);
        assert!(!pacer.picture(now, false, 100 * KB).0);
        assert_eq!(pacer.keyframe_owed_in(now), None, "no room yet: an answer is still to come");
        assert!(pacer.seen(now + ms(10), 1).is_some());
        assert_eq!(pacer.keyframe_owed_in(now + ms(10)), None, "asked for");
        // The keyframe goes, the next doesn't fit, and the last answer there
        // will be comes before another may be asked for.
        assert!(pacer.picture(now + ms(20), true, 100 * KB).0);
        assert!(!pacer.picture(now + ms(20), false, 100 * KB).0);
        assert_eq!(pacer.seen(now + ms(30), 2), None);
        assert_eq!(pacer.keyframe_owed_in(now + ms(30)), Some(ms(280)));
        assert_eq!(pacer.ask_keyframe(now + ms(309)), None);
        assert!(pacer.ask_keyframe(now + ms(310)).is_some());
        // A host slow to start isn't asked over and over.
        assert_eq!(pacer.keyframe_owed_in(now + ms(310)), None);
        assert_eq!(pacer.keyframe_owed_in(now + ms(2000)), None);
    }

    #[test]
    fn it_goes_back_up_after_a_calm_spell_and_waits_longer_after_a_relapse() {
        let now = Instant::now();
        let mut pacer = Pacer::new(now);
        pacer.watch(1.0);
        pacer.picture(now, true, MAX_WINDOW);
        assert_eq!(pacer.picture(now, true, KB), (false, Some(COARSE)));
        pacer.seen(now + Duration::from_millis(10), 1);
        let calm = now + HOLD_FIRST + Duration::from_millis(10);
        assert_eq!(pacer.picture(calm, true, KB), (true, Some(1.0)), "back to full size");
        // Too soon: down again, and the next calm spell is longer.
        assert_eq!(pacer.picture(calm + Duration::from_secs(1), true, MAX_WINDOW), (false, Some(COARSE)));
        assert_eq!(pacer.hold, HOLD_FIRST * 2);
    }

    #[test]
    fn a_client_watching_small_already_is_never_made_coarser() {
        let now = Instant::now();
        let mut pacer = Pacer::new(now);
        assert_eq!(pacer.watch(0.25), 0.25);
        pacer.picture(now, true, MAX_WINDOW);
        assert_eq!(pacer.picture(now, false, KB), (false, None));
        assert_eq!(pacer.scale(), 0.25);
    }

    #[test]
    fn answers_later_than_the_links_own_round_trip_shrink_the_window_once_it_lasts() {
        let ms = Duration::from_millis;
        let now = Instant::now();
        let mut pacer = Pacer::new(now);
        pacer.watch(1.0);
        pacer.picture(now, true, KB);
        pacer.seen(now + ms(20), 1);
        let before = pacer.window();
        // A keyframe slow to cross, and the pictures behind it: the queue
        // drains, and nothing changes.
        let mut t = now + ms(100);
        let mut n = 1;
        for late in [200, 150, 100, 50, 20, 20, 20, 20, 20, 20] {
            n += 1;
            pacer.picture(t, n == 2, KB);
            assert_eq!(pacer.seen(t + ms(late), n), None);
            t += ms(50);
        }
        assert!(pacer.window() >= before, "a drained queue isn't congestion");
        // Late, and staying late: it is.
        let mut asked = None;
        for _ in 0..12 {
            n += 1;
            pacer.picture(t, false, KB);
            asked = asked.or(pacer.seen(t + ms(200), n));
            t += ms(50);
        }
        assert_eq!(asked, Some(COARSE));
        assert!(pacer.window() < before);
    }

}
