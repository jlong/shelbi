//! Everyone's touches and typing, one at a time.
//!
//! The device has one way in, and it is open for one gesture at once: a pane's
//! and an agent's can't mix. A finger held down keeps it, so everything else
//! waits until it is lifted. A client that goes away with its finger down has it
//! lifted for them.
//!
//! The way in is closed after each gesture. That is when the device says whether
//! it took it, so `Done` means done.

use std::collections::VecDeque;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use shelbi_proto::sim::{SimInput, SimScreen, TouchPhase};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::backend::{Event, InputStream, Link, Ui, Untypeable};
use crate::screen::Screen;
use crate::{turn, LinkNow};

/// How long a tap's finger is down.
const TAP: Duration = Duration::from_millis(50);
/// A finger that hasn't moved for this long is lifted: its client is stuck, and
/// everyone else is waiting.
const STILL: Duration = Duration::from_secs(30);
const LONGEST: u32 = 60_000;
const LONGEST_TEXT: usize = 10_000;

/// What to tell a client about its input: `Ok` with the characters of a text
/// that couldn't be typed, or why it wasn't done.
pub type Answer = Box<dyn FnOnce(Result<String, String>) + Send>;

enum Ask {
    Do { client: u64, input: SimInput, answer: Answer },
    Gone { client: u64 },
    Close(oneshot::Sender<()>),
}

/// The way in. Cheap to clone.
#[derive(Clone)]
pub struct Input(mpsc::UnboundedSender<Ask>);

impl Input {
    pub fn start(link: LinkNow, screen: Screen) -> Input {
        let (ask, asks) = mpsc::unbounded_channel();
        let queue = Queue { link, screen, waiting: VecDeque::new(), finger: None };
        tokio::spawn(queue.run(asks));
        Input(ask)
    }

    pub fn send(&self, client: u64, input: SimInput, answer: Answer) {
        let _ = self.0.send(Ask::Do { client, input, answer });
    }

    /// `client` has gone.
    pub fn gone(&self, client: u64) {
        let _ = self.0.send(Ask::Gone { client });
    }

    /// Lift any finger and take no more.
    pub async fn close(&self) {
        let (done, wait) = oneshot::channel();
        if self.0.send(Ask::Close(done)).is_ok() {
            let _ = wait.await;
        }
    }
}

/// A finger that is down, or two that move together.
struct Finger {
    client: u64,
    stream: Box<dyn InputStream>,
    /// The screen it came down on. One drag is measured on one screen.
    screen: SimScreen,
    /// Where it is, as sent to the device.
    at: At,
    moved: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum At {
    One((f64, f64)),
    Two([(f64, f64); 2]),
}

impl At {
    fn event(self, phase: TouchPhase) -> Event {
        match self {
            At::One((x, y)) => Event::Touch { phase, x, y },
            At::Two(at) => Event::TwoTouch { phase, at },
        }
    }

    fn map(self, f: impl Fn((f64, f64)) -> (f64, f64)) -> At {
        match self {
            At::One(at) => At::One(f(at)),
            At::Two(at) => At::Two(at.map(f)),
        }
    }

    fn same_hand(self, other: At) -> bool {
        matches!((self, other), (At::One(_), At::One(_)) | (At::Two(_), At::Two(_)))
    }
}

struct Queue {
    link: LinkNow,
    screen: Screen,
    waiting: VecDeque<(u64, SimInput, Answer)>,
    finger: Option<Finger>,
}

impl Queue {
    async fn run(mut self, mut asks: mpsc::UnboundedReceiver<Ask>) {
        loop {
            // In the order it came, except that a finger's own client goes first.
            let next = match &self.finger {
                Some(finger) => self.waiting.iter().position(|(client, ..)| *client == finger.client),
                None => (!self.waiting.is_empty()).then_some(0),
            };
            if let Some((client, input, answer)) = next.and_then(|at| self.waiting.remove(at)) {
                let done = self.act(client, input).await;
                answer(done.map_err(|e| format!("{e:#}")));
                // Anyone who left meanwhile is dealt with before the next.
                while let Ok(ask) = asks.try_recv() {
                    if self.take(ask).await {
                        return;
                    }
                }
                continue;
            }
            let still = self.finger.as_ref().map(|f| f.moved + STILL);
            tokio::select! {
                ask = asks.recv() => {
                    let Some(ask) = ask else { return };
                    if self.take(ask).await {
                        return;
                    }
                }
                _ = tokio::time::sleep_until(still.unwrap_or_else(Instant::now)), if still.is_some() => {
                    crate::log!("a finger held still for {} s was lifted", STILL.as_secs());
                    self.lift().await;
                }
            }
        }
    }

    /// Whether that was the last.
    async fn take(&mut self, ask: Ask) -> bool {
        match ask {
            Ask::Do { client, input, answer } => self.waiting.push_back((client, input, answer)),
            Ask::Gone { client } => {
                self.waiting.retain(|(c, ..)| *c != client);
                if self.finger.as_ref().is_some_and(|f| f.client == client) {
                    self.lift().await;
                }
            }
            Ask::Close(done) => {
                self.lift().await;
                let _ = done.send(());
                return true;
            }
        }
        false
    }

    /// Lift the finger where it is.
    async fn lift(&mut self) {
        let Some(Finger { mut stream, at, .. }) = self.finger.take() else { return };
        let up = stream.send(at.event(TouchPhase::Up)).await;
        if let Err(e) = up.and(stream.finish().await) {
            crate::log!("a finger wasn't lifted cleanly: {e:#}");
        }
    }

    /// Do `input`. Returns the characters of a text that couldn't be typed.
    async fn act(&mut self, client: u64, input: SimInput) -> Result<String> {
        if let SimInput::Text { text } = input {
            let link = self.link.borrow().clone();
            let Some(link) = link else { bail!("the simulator isn't ready yet") };
            check_text(&text)?;
            if self.finger.is_some() {
                bail!("a finger is down. Lift it first");
            }
            return type_text(&*link, text).await;
        }
        let ui = match input {
            SimInput::Appearance { dark } => Some(Ui::Appearance { dark }),
            SimInput::TextSize { size } => Some(Ui::TextSize(size)),
            _ => None,
        };
        if let Some(ui) = ui {
            // A setting, not a gesture: no touch needed, and no finger in the way.
            let link = self.link.borrow().clone();
            let Some(link) = link else { bail!("the simulator isn't ready yet") };
            return link.set_ui(ui).await.map(|()| String::new());
        }
        self.act_on_screen(client, input).await.map(|()| String::new())
    }

    async fn act_on_screen(&mut self, client: u64, input: SimInput) -> Result<()> {
        let link = self.link.borrow().clone();
        let Some(link) = link else { bail!("the simulator isn't ready yet") };
        let view = link.view();
        if !view.input {
            bail!(view.why.unwrap_or_else(|| "this simulator takes no touches".into()));
        }
        let screen = match (&self.finger, &input) {
            (
                Some(finger),
                SimInput::Touch { phase: TouchPhase::Move | TouchPhase::Up, .. }
                | SimInput::TwoTouch { phase: TouchPhase::Move | TouchPhase::Up, .. },
            ) => finger.screen,
            _ => self.screen.read(&*link).await.ok_or_else(|| anyhow!("the simulator isn't ready yet"))?,
        };
        check(&screen, &input)?;
        if self.finger.is_some() && !matches!(input, SimInput::Touch { .. } | SimInput::TwoTouch { .. }) {
            bail!("a finger is down. Lift it first");
        }
        let send = |event| turn::event_back(&screen, event);
        match input {
            SimInput::Touch { phase, x, y } => self.touch(client, &*link, screen, phase, At::One((x, y))).await,
            SimInput::TwoTouch { phase, at } => self.touch(client, &*link, screen, phase, At::Two(at)).await,
            SimInput::Tap { x, y } => {
                let touch = |phase| send(Event::Touch { phase, x, y });
                held(&*link, vec![touch(TouchPhase::Down)], vec![touch(TouchPhase::Up)]).await
            }
            SimInput::Swipe { from, to, millis } => once(&*link, vec![send(Event::Swipe { from, to, millis })]).await,
            SimInput::Pinch { x, y, scale, millis } => {
                once(&*link, vec![send(Event::Pinch { x, y, scale, millis })]).await
            }
            SimInput::Text { .. } => unreachable!("typed before"),
            SimInput::Keys { codes } => {
                let down = codes.iter().map(|&code| Event::Key { code, down: true }).collect();
                let up = codes.iter().rev().map(|&code| Event::Key { code, down: false }).collect();
                held(&*link, down, up).await
            }
            SimInput::Button { button } => {
                held(&*link, vec![Event::Button { button, down: true }], vec![Event::Button { button, down: false }]).await
            }
            SimInput::Rotate { to } => self.screen.turn(&*link, to).await,
            SimInput::Appearance { .. } | SimInput::TextSize { .. } => unreachable!("set before"),
            SimInput::Unknown => bail!("this simulator's host is older than its client and can't do that"),
        }
    }

    async fn touch(
        &mut self,
        client: u64,
        link: &dyn Link,
        screen: SimScreen,
        phase: TouchPhase,
        at: At,
    ) -> Result<()> {
        let at = at.map(|at| turn::back(&screen, on_screen(&screen, at)));
        if phase == TouchPhase::Down {
            // The up of an earlier one was lost.
            self.lift().await;
            let stream = link.open_input().await?;
            self.finger = Some(Finger { client, stream, screen, at, moved: Instant::now() });
        }
        let finger = self.finger.as_mut().ok_or_else(|| anyhow!("no finger is down"))?;
        if !finger.at.same_hand(at) {
            bail!("another finger is down. Lift it first");
        }
        (finger.at, finger.moved) = (at, Instant::now());
        let sent = finger.stream.send(at.event(phase)).await;
        if sent.is_err() || phase == TouchPhase::Up {
            let finger = self.finger.take().expect("just used");
            return sent.and(finger.stream.finish().await);
        }
        Ok(())
    }
}

fn check_text(text: &str) -> Result<()> {
    if text.chars().count() > LONGEST_TEXT {
        bail!("that is too much text to type");
    }
    Ok(())
}

/// Type `text`, leaving out what the keyboard hasn't got. The device refuses a
/// text with such a character before typing any of it, and says which, so it is
/// taken out and the rest sent again. Returns what was left out.
async fn type_text(link: &dyn Link, text: String) -> Result<String> {
    let view = link.view();
    if !view.input {
        bail!(view.why.unwrap_or_else(|| "this simulator takes no typing".into()));
    }
    let mut left: Vec<char> = text.chars().collect();
    let mut skipped = String::new();
    while !left.is_empty() {
        let refused = match once(link, vec![Event::Text(left.iter().collect())]).await {
            Ok(()) => return Ok(skipped),
            Err(e) => e,
        };
        match refused.downcast_ref::<Untypeable>() {
            Some(&Untypeable { at }) if at < left.len() => skipped.push(left.remove(at)),
            _ => return Err(refused),
        }
    }
    Ok(skipped)
}

/// Send `events` as one gesture.
async fn once(link: &dyn Link, events: Vec<Event>) -> Result<()> {
    held(link, events, Vec::new()).await
}

/// Send `down`, and shortly after it `up`, as one gesture.
async fn held(link: &dyn Link, down: Vec<Event>, up: Vec<Event>) -> Result<()> {
    let mut stream = link.open_input().await?;
    for event in down {
        stream.send(event).await?;
    }
    if !up.is_empty() {
        tokio::time::sleep(TAP).await;
    }
    for event in up {
        stream.send(event).await?;
    }
    stream.finish().await
}

/// Refuse what can't be meant, rather than have a device do something else.
fn check(screen: &SimScreen, input: &SimInput) -> Result<()> {
    let on = |(x, y): (f64, f64)| {
        // Written so that a NaN isn't on the screen.
        if (0.0..=screen.width).contains(&x) && (0.0..=screen.height).contains(&y) {
            return Ok(());
        }
        Err(anyhow!("({x}, {y}) isn't on the screen, which is {} by {} points", screen.width, screen.height))
    };
    let lasts = |millis: u32| if millis <= LONGEST { Ok(()) } else { Err(anyhow!("{millis} ms is too long")) };
    match input {
        // A drag may leave the screen, as a finger does.
        SimInput::Touch { phase: TouchPhase::Move | TouchPhase::Up, x, y } if x.is_finite() && y.is_finite() => Ok(()),
        SimInput::TwoTouch { phase: TouchPhase::Move | TouchPhase::Up, at }
            if at.iter().all(|(x, y)| x.is_finite() && y.is_finite()) => Ok(()),
        SimInput::TwoTouch { at, .. } => on(at[0]).and(on(at[1])),
        SimInput::Touch { x, y, .. } | SimInput::Tap { x, y } => on((*x, *y)),
        SimInput::Swipe { from, to, millis } => on(*from).and(on(*to)).and(lasts(*millis)),
        SimInput::Pinch { x, y, scale, millis } => {
            if !(0.01..=100.0).contains(scale) {
                bail!("can't pinch to {scale} times the size");
            }
            on((*x, *y)).and(lasts(*millis))
        }
        SimInput::Keys { codes } if codes.is_empty() || codes.len() > 10 => bail!("press between 1 and 10 keys"),
        _ => Ok(()),
    }
}

fn on_screen(screen: &SimScreen, (x, y): (f64, f64)) -> (f64, f64) {
    (x.clamp(0.0, screen.width), y.clamp(0.0, screen.height))
}
