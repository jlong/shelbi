//! The client of the emulator's own interface, which is gRPC on a local port,
//! with a password. The definition is Google's (Apache 2.0).

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use hyper_util::rt::TokioIo;
use shelbi_proto::sim::{SimButton, TouchPhase};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::service::interceptor::InterceptedService;
use tonic::transport::{Channel, Endpoint, Uri};

use super::run::Run;
use super::sdk::Shape;
use crate::backend::{Event, InputStream};

#[allow(clippy::all, non_camel_case_types, dead_code, deprecated)]
pub mod pb {
    tonic::include_proto!("android.emulation.control");
}

use pb::emulator_controller_client::EmulatorControllerClient;
use pb::image_format::ImgFormat;
use pb::image_transport::TransportChannel;
use pb::input_event::Type as Input;
use pb::keyboard_event::{KeyCodeType, KeyEventType};
use pb::physical_model_value::{Interpolation, PhysicalType};
use pb::{ImageFormat, ImageTransport, InputEvent, KeyboardEvent, ParameterValue, PhysicalModelValue, Touch, TouchEvent};

/// How long a call that should be quick may take, on a machine that is busy.
const CALL: Duration = Duration::from_secs(30);
/// How far apart the touches of a swipe are: one for each picture of the screen.
const STEP: Duration = Duration::from_millis(16);
/// How hard a finger presses. The most there is.
const PRESSURE: i32 = 1024;
/// The longest text that is typed. A longer one is quicker to paste.
const TYPED: usize = 100;
/// How long after a letter the next one is typed. The device takes 64 key events
/// at once, about 16 letters, and drops what comes on top of them.
const LETTER: Duration = Duration::from_millis(8);
/// How long after Enter and after a paste. Android hands these to the app by a
/// longer way than letters, and letters right behind them would get there first.
const ENTER: Duration = Duration::from_millis(30);
const PASTE: Duration = Duration::from_millis(100);
/// The keyboard page of USB's list of keys, which is what a key's code counts in.
const KEYBOARD: u32 = 0x07_0000;

/// Says the password with every call.
#[derive(Clone)]
struct Password(MetadataValue<Ascii>);

impl tonic::service::Interceptor for Password {
    fn call(&mut self, mut request: tonic::Request<()>) -> std::result::Result<tonic::Request<()>, tonic::Status> {
        request.metadata_mut().insert("authorization", self.0.clone());
        Ok(request)
    }
}

/// The interface of one emulator. Cheap to clone.
#[derive(Clone)]
pub struct Emulator {
    client: EmulatorControllerClient<InterceptedService<Channel, Password>>,
}

impl Emulator {
    pub async fn connect(run: &Run) -> Result<Emulator> {
        let port = run.grpc;
        let channel = Endpoint::from_shared(format!("http://127.0.0.1:{port}"))?
            .connect_with_connector(tower::service_fn(move |_: Uri| async move {
                let stream = TcpStream::connect(("127.0.0.1", port)).await?;
                stream.set_nodelay(true)?;
                Ok::<_, std::io::Error>(TokioIo::new(stream))
            }))
            .await
            .context("the emulator's interface")?;
        let mut password: MetadataValue<Ascii> = format!("Bearer {}", run.token).parse()?;
        password.set_sensitive(true);
        let client = EmulatorControllerClient::with_interceptor(channel, Password(password));
        Ok(Emulator { client: client.max_decoding_message_size(64 << 20) })
    }

    /// Whether Android has started. Any call keeps the emulator from ending for
    /// having no one to call it, and this is the one made for that.
    pub async fn booted(&self) -> Result<bool> {
        Ok(quick(self.client.clone().get_status(())).await?.booted)
    }

    /// How far the device is turned, in degrees: 0, 90, 180 or 270.
    pub async fn turned(&self) -> Result<u16> {
        let ask = PhysicalModelValue { target: PhysicalType::Rotation as i32, ..Default::default() };
        let said = quick(self.client.clone().get_physical_model(ask)).await?;
        let angle = said.value.and_then(|v| v.data.get(2).copied()).unwrap_or(0.0);
        Ok((angle / 90.0).round().rem_euclid(4.0) as u16 * 90)
    }

    /// Turn the device `degrees`, at once.
    pub async fn turn(&self, degrees: u16) -> Result<()> {
        let angle = if degrees > 180 { f32::from(degrees) - 360.0 } else { f32::from(degrees) };
        let to = PhysicalModelValue {
            target: PhysicalType::Rotation as i32,
            value: Some(ParameterValue { data: vec![0.0, 0.0, angle] }),
            interpolation: Interpolation::Step as i32,
            ..Default::default()
        };
        quick(self.client.clone().set_physical_model(to)).await?;
        Ok(())
    }

    /// The screen now, as a PNG.
    pub async fn screenshot(&self) -> Result<Vec<u8>> {
        let ask = ImageFormat { format: ImgFormat::Png as i32, ..Default::default() };
        let png = quick(self.client.clone().get_screenshot(ask)).await?.image;
        if png.is_empty() {
            bail!("the emulator sent an empty screenshot: its screen is off");
        }
        Ok(png)
    }

    /// Have the screen written to the file at `path` as it changes, no wider and
    /// no higher than `most`. Each message says a picture is there.
    pub async fn pictures(&self, path: &str, most: u32) -> Result<tonic::Streaming<pb::Image>> {
        let transport = ImageTransport { channel: TransportChannel::Mmap as i32, handle: format!("file://{path}") };
        let ask = ImageFormat {
            format: ImgFormat::Rgba8888 as i32,
            width: most,
            height: most,
            transport: Some(transport),
            ..Default::default()
        };
        quick(self.client.clone().stream_screenshot(ask)).await
    }

    /// Open the way in, for a device with this screen turned `turned` degrees.
    pub fn open_input(&self, shape: Shape, turned: u16) -> Fingers {
        let (events, sent) = mpsc::channel(64);
        let mut client = self.client.clone();
        let call = tokio::spawn(async move { client.stream_input_event(ReceiverStream::new(sent)).await.map(|_| ()) });
        Fingers { emulator: self.clone(), events, call, shape, turned }
    }
}

/// The answer to a call, or an error if it takes too long.
async fn quick<T>(
    call: impl std::future::Future<Output = std::result::Result<tonic::Response<T>, tonic::Status>>,
) -> Result<T> {
    match tokio::time::timeout(CALL, call).await {
        Ok(answer) => Ok(answer.map_err(plain)?.into_inner()),
        Err(_) => bail!("the emulator didn't answer within {} s", CALL.as_secs()),
    }
}

/// What the emulator said went wrong, without gRPC's wrapping.
pub fn plain(status: tonic::Status) -> anyhow::Error {
    let said = status.message().trim();
    if said.is_empty() {
        anyhow!("the emulator: {}", status.code())
    } else {
        anyhow!("the emulator: {said}")
    }
}

/// The point (`x`, `y`) of the screen as shown, as the pixel the emulator takes a
/// touch at: on the screen held upright, however it is turned. Pictures come
/// turned, and touches don't.
fn pixel(shape: Shape, turned: u16, (x, y): (f64, f64)) -> (i32, i32) {
    let (width, height) = (f64::from(shape.width), f64::from(shape.height));
    let (x, y) = (x * shape.scale(), y * shape.scale());
    let (x, y) = match turned {
        90 => (width - y, x),
        180 => (width - x, height - y),
        270 => (y, height - x),
        _ => (x, y),
    };
    let on = |at: f64, size: f64| at.round().clamp(0.0, size - 1.0) as i32;
    (on(x, width), on(y, height))
}

/// Touches and typing.
pub struct Fingers {
    emulator: Emulator,
    events: mpsc::Sender<InputEvent>,
    call: JoinHandle<std::result::Result<(), tonic::Status>>,
    shape: Shape,
    turned: u16,
}

impl Fingers {
    async fn send_raw(&mut self, input: Input) -> Result<()> {
        if self.events.send(InputEvent { r#type: Some(input) }).await.is_ok() {
            return Ok(());
        }
        // The emulator ended the stream. Its answer says why.
        match (&mut self.call).await.context("the emulator's input")? {
            Ok(()) => bail!("the emulator closed the input"),
            Err(status) => Err(plain(status)),
        }
    }

    /// Put fingers at these points of the screen as shown, or lift them there.
    async fn fingers(&mut self, at: &[(f64, f64)], down: bool) -> Result<()> {
        let touch = |(n, at): (usize, &(f64, f64))| {
            let (x, y) = pixel(self.shape, self.turned, *at);
            Touch { x, y, identifier: n as i32, pressure: if down { PRESSURE } else { 0 }, ..Default::default() }
        };
        let touches = at.iter().enumerate().map(touch).collect();
        self.send_raw(Input::TouchEvent(TouchEvent { touches, display: 0 })).await
    }

    /// Move fingers along `path`, which says where they are at each part of the
    /// way from 0 to 1.
    async fn drag(&mut self, millis: u32, path: impl Fn(f64) -> Vec<(f64, f64)>) -> Result<()> {
        self.fingers(&path(0.0), true).await?;
        let lasts = Duration::from_millis(millis.into()).max(STEP);
        let began = tokio::time::Instant::now();
        let mut ticks = tokio::time::interval_at(began + STEP, STEP);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let now = ticks.tick().await.duration_since(began);
            let part = (now.as_secs_f64() / lasts.as_secs_f64()).min(1.0);
            self.fingers(&path(part), true).await?;
            if part >= 1.0 {
                return self.fingers(&path(1.0), false).await;
            }
        }
    }

    async fn key(&mut self, key: &str, event: KeyEventType) -> Result<()> {
        let key = KeyboardEvent { key: key.into(), event_type: event as i32, ..Default::default() };
        self.send_raw(Input::KeyEvent(key)).await
    }

    /// Type `text`, or paste it when it is long or has letters no keyboard has.
    async fn text(&mut self, text: String) -> Result<()> {
        let typeable = |c: char| matches!(c, ' '..='~' | '\n' | '\t');
        if text.len() <= TYPED && text.chars().all(typeable) {
            for c in text.chars() {
                self.send_raw(Input::KeyEvent(KeyboardEvent { text: c.into(), ..Default::default() })).await?;
                tokio::time::sleep(if matches!(c, '\n' | '\t') { ENTER } else { LETTER }).await;
            }
            return Ok(());
        }
        quick(self.emulator.client.clone().set_clipboard(pb::ClipData { text })).await?;
        self.key("Paste", KeyEventType::Keypress).await?;
        tokio::time::sleep(PASTE).await;
        Ok(())
    }
}

/// How far from its middle two fingers of a pinch start and end: as far apart as
/// the screen has room for at the wider end. Also whether they are side by side.
fn spread(shape: Shape, turned: u16, (x, y): (f64, f64), scale: f64) -> (f64, f64, bool) {
    let (mut width, mut height) = (f64::from(shape.width) / shape.scale(), f64::from(shape.height) / shape.scale());
    if turned % 180 == 90 {
        std::mem::swap(&mut width, &mut height);
    }
    let (across, down) = (x.min(width - x), y.min(height - y));
    let most = across.max(down).max(1.0);
    let (from, to) = if scale > 1.0 { (most / scale, most) } else { (most, most * scale) };
    (from, to, across >= down)
}

#[async_trait]
impl InputStream for Fingers {
    async fn send(&mut self, event: Event) -> Result<()> {
        match event {
            Event::Touch { phase, x, y } => self.fingers(&[(x, y)], phase != TouchPhase::Up).await,
            Event::TwoTouch { phase, at } => self.fingers(&at, phase != TouchPhase::Up).await,
            Event::Swipe { from, to, millis } => {
                let along = |a: f64, b: f64, part: f64| a + (b - a) * part;
                self.drag(millis, |part| vec![(along(from.0, to.0, part), along(from.1, to.1, part))]).await
            }
            Event::Pinch { x, y, scale, millis } => {
                let (from, to, across) = spread(self.shape, self.turned, (x, y), scale);
                self.drag(millis, |part| {
                    let r = from + (to - from) * part;
                    if across { vec![(x - r, y), (x + r, y)] } else { vec![(x, y - r), (x, y + r)] }
                })
                .await
            }
            Event::Text(text) => self.text(text).await,
            Event::Key { code, down } => {
                let key = KeyboardEvent {
                    code_type: KeyCodeType::Usb as i32,
                    event_type: way(down) as i32,
                    key_code: (KEYBOARD | code) as i32,
                    ..Default::default()
                };
                self.send_raw(Input::KeyEvent(key)).await
            }
            Event::Button { button, down } => {
                let key = match button {
                    SimButton::Back => "GoBack",
                    SimButton::Home => "GoHome",
                    SimButton::Recents => "AppSwitch",
                    SimButton::Lock => "Power",
                    SimButton::VolumeUp => "AudioVolumeUp",
                    SimButton::VolumeDown => "AudioVolumeDown",
                    SimButton::Siri => bail!("Android has no Siri button"),
                };
                self.key(key, way(down)).await
            }
        }
    }

    async fn finish(self: Box<Self>) -> Result<()> {
        let Fingers { events, call, .. } = *self;
        drop(events);
        let abort = call.abort_handle();
        match tokio::time::timeout(CALL, call).await {
            Ok(done) => done.context("the emulator's input")?.map_err(plain),
            Err(_) => {
                abort.abort();
                bail!("the device didn't take the input within {} s", CALL.as_secs())
            }
        }
    }
}

fn way(down: bool) -> KeyEventType {
    if down { KeyEventType::Keydown } else { KeyEventType::Keyup }
}

#[cfg(test)]
#[path = "emulator_tests.rs"]
mod tests;
