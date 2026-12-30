//! The client of `idb_companion`, Meta's helper for iOS simulators (MIT):
//! live H.264 video, touch and typing with no window, over gRPC on a local
//! socket.
//!
//! What the spike found it needs (`docs:Research/simulator-panes-spike.md`):
//!
//! - A video stream must be told to stop. A client that just goes away leaves it
//!   encoding for good.
//! - One input stream at a time: a second waits for the first to close.
//! - On Xcode 27 an input stream open across a rotation fails.
//!
//! So an input stream here is opened for one gesture and closed after it. That
//! also gives an answer: idb says how it went only when the stream closes.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use hyper_util::rt::TokioIo;
use shelbi_proto::sim::{Codec, Picture, SimButton, SimOrientation, TouchPhase};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::{Channel, Endpoint, Uri};

use crate::backend::{Event, InputStream, Pictures, Untypeable};

#[allow(clippy::all, non_camel_case_types, dead_code)]
pub mod pb {
    tonic::include_proto!("idb");
}

use pb::companion_service_client::CompanionServiceClient;
use pb::hid_event::{self as hid, HidDirection, HidOrientationType};
use pb::{video_stream_request as video, HidEvent, Point, VideoStreamRequest};

/// How long a call that should be quick may take, on a machine that is busy.
const CALL: Duration = Duration::from_secs(30);
/// How long to wait for a stream that was told to stop to end.
const STOP: Duration = Duration::from_secs(3);
/// How far apart, in points, the touches of a swipe are.
const SWIPE_STEP: f64 = 10.0;

#[derive(Clone)]
pub struct Idb {
    client: CompanionServiceClient<Channel>,
}

/// The screen as idb describes it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Described {
    /// Points, held upright.
    pub upright: (f64, f64),
    /// Points, the way the app on it is turned now.
    pub now: (f64, f64),
    pub scale: f64,
}

impl Idb {
    /// Connect to the companion listening on `socket`.
    pub async fn connect(socket: &Path) -> Result<Idb> {
        let socket: PathBuf = socket.to_path_buf();
        let channel = Endpoint::from_static("http://idb")
            .connect_with_connector(tower::service_fn(move |_: Uri| {
                let socket = socket.clone();
                async move { UnixStream::connect(socket).await.map(TokioIo::new) }
            }))
            .await?;
        Ok(Idb { client: CompanionServiceClient::new(channel).max_decoding_message_size(64 << 20) })
    }

    pub async fn describe(&self) -> Result<Described> {
        let mut client = self.client.clone();
        let call = client.describe(pb::TargetDescriptionRequest::default());
        let target = quick(call).await?.target_description.ok_or_else(|| anyhow!("idb described nothing"))?;
        let screen = target.screen_dimensions.ok_or_else(|| anyhow!("idb didn't say how big the screen is"))?;
        let upright = (screen.width_points as f64, screen.height_points as f64);
        if upright.0 < 1.0 || upright.1 < 1.0 {
            bail!("idb said the screen is {} by {} points", upright.0, upright.1);
        }
        let scale = if screen.density > 0.0 { screen.density } else { screen.width as f64 / upright.0 };
        let now = target
            .displays
            .iter()
            .find(|d| d.active && d.integrated && d.density > 0.0)
            .map_or(upright, |d| (d.width as f64 / d.density, d.height as f64 / d.density));
        Ok(Described { upright, now, scale })
    }

    pub async fn orientation(&self) -> Result<SimOrientation> {
        use pb::get_orientation_response::Orientation as O;
        let mut client = self.client.clone();
        let held = quick(client.get_orientation(pb::GetOrientationRequest {})).await?.orientation();
        Ok(match held {
            O::PortraitUpsideDown => SimOrientation::PortraitUpsideDown,
            O::LandscapeLeft => SimOrientation::LandscapeLeft,
            O::LandscapeRight => SimOrientation::LandscapeRight,
            O::Unknown | O::Portrait | O::FaceUp | O::FaceDown => SimOrientation::Portrait,
        })
    }

    pub async fn screenshot(&self) -> Result<Vec<u8>> {
        let mut client = self.client.clone();
        let png = quick(client.screenshot(pb::ScreenshotRequest::default())).await?.image_data;
        if png.is_empty() {
            bail!("idb sent an empty screenshot");
        }
        Ok(png)
    }

    pub async fn rotate(&self, to: SimOrientation) -> Result<()> {
        let orientation = match to {
            SimOrientation::Portrait => HidOrientationType::Portrait,
            SimOrientation::PortraitUpsideDown => HidOrientationType::PortraitUpsideDown,
            SimOrientation::LandscapeLeft => HidOrientationType::LandscapeLeft,
            SimOrientation::LandscapeRight => HidOrientationType::LandscapeRight,
        };
        let mut input = self.open_input();
        input.send_raw(hid::Event::Orientation(hid::HidOrientation { orientation: orientation as i32 })).await?;
        Box::new(input).finish().await
    }

    /// Start the video, with frames only when the screen changes.
    pub async fn video(&self, scale: f64) -> Result<Video> {
        let (control, requests) = mpsc::channel(2);
        let start = video::Start { format: video::Format::H264 as i32, scale_factor: scale, ..Default::default() };
        control.send(VideoStreamRequest { control: Some(video::Control::Start(start)) }).await?;
        let mut client = self.client.clone();
        let frames = quick(client.video_stream(ReceiverStream::new(requests))).await?;
        Ok(Video { control, frames })
    }

    pub fn open_input(&self) -> Hid {
        let (events, sent) = mpsc::channel(64);
        let mut client = self.client.clone();
        let call = tokio::spawn(async move { client.hid(ReceiverStream::new(sent)).await.map(|_| ()) });
        Hid { events, call, allow: CALL }
    }
}

/// The answer to a call, or an error if it takes too long.
async fn quick<T>(
    call: impl std::future::Future<Output = std::result::Result<tonic::Response<T>, tonic::Status>>,
) -> Result<T> {
    match tokio::time::timeout(CALL, call).await {
        Ok(answer) => Ok(answer.map_err(plain)?.into_inner()),
        Err(_) => bail!("idb_companion didn't answer within {} s", CALL.as_secs()),
    }
}

/// What idb said went wrong, without gRPC's wrapping.
fn plain(status: tonic::Status) -> anyhow::Error {
    let said = status.message().trim();
    if said.is_empty() {
        anyhow!("idb_companion: {}", status.code())
    } else {
        anyhow!("idb_companion: {said}")
    }
}

// ---------------------------------------------------------------------------
// Video

pub struct Video {
    control: mpsc::Sender<VideoStreamRequest>,
    frames: tonic::Streaming<pb::VideoStreamResponse>,
}

#[async_trait]
impl Pictures for Video {
    async fn next(&mut self) -> Option<Result<Picture>> {
        loop {
            let message = match self.frames.message().await {
                Ok(message) => message?,
                Err(status) => return Some(Err(plain(status))),
            };
            // Anything else is a line of idb's log.
            let Some(pb::video_stream_response::Output::Payload(payload)) = message.output else { continue };
            let Some(pb::payload::Source::Data(bytes)) = payload.source else { continue };
            let keyframe = crate::h264::is_keyframe(&bytes);
            return Some(Ok(Picture { codec: Codec::H264, keyframe, millis: 0, bytes }));
        }
    }

    async fn stop(mut self: Box<Self>) {
        let stop = VideoStreamRequest { control: Some(video::Control::Stop(video::Stop {})) };
        if self.control.send(stop).await.is_err() {
            return; // It ended by itself.
        }
        // Hearing it out is what says the stop arrived: closing the stream under
        // it is the death without a word that leaves idb encoding.
        let ended = async { while matches!(self.frames.message().await, Ok(Some(_))) {} };
        if tokio::time::timeout(STOP, ended).await.is_err() {
            crate::log!("the video stream was told to stop and hasn't ended");
        }
    }
}

// ---------------------------------------------------------------------------
// Input

pub struct Hid {
    events: mpsc::Sender<HidEvent>,
    call: JoinHandle<std::result::Result<(), tonic::Status>>,
    /// How long everything sent may take the device.
    allow: Duration,
}

impl Hid {
    async fn send_raw(&mut self, event: hid::Event) -> Result<()> {
        if self.events.send(HidEvent { event: Some(event) }).await.is_ok() {
            return Ok(());
        }
        // idb ended the stream. Its answer says why.
        match (&mut self.call).await.context("idb input")? {
            Ok(()) => bail!("idb_companion closed the input"),
            Err(status) => Err(plain(status)),
        }
    }
}

#[async_trait]
impl InputStream for Hid {
    async fn send(&mut self, event: Event) -> Result<()> {
        let event = match event {
            Event::Touch { phase, x, y } => {
                let direction = if phase == TouchPhase::Up { HidDirection::Up } else { HidDirection::Down };
                press(hid::hid_press_action::Action::Touch(hid::HidTouch { point: Some(Point { x, y }) }), direction)
            }
            Event::TwoTouch { .. } => bail!("an iOS simulator takes one finger at a time. Pinch it instead"),
            Event::Swipe { from, to, millis } => {
                self.allow += Duration::from_millis(millis.into());
                hid::Event::Swipe(hid::HidSwipe {
                    start: Some(Point { x: from.0, y: from.1 }),
                    end: Some(Point { x: to.0, y: to.1 }),
                    delta: SWIPE_STEP,
                    duration: f64::from(millis) / 1000.0,
                })
            }
            Event::Pinch { x, y, scale, millis } => {
                self.allow += Duration::from_millis(millis.into());
                hid::Event::Pinch(hid::HidPinch {
                    center: Some(Point { x, y }),
                    scale,
                    duration: f64::from(millis) / 1000.0,
                    radius: 0.0,
                })
            }
            Event::Text(text) => {
                self.allow += Duration::from_millis(200) * text.chars().count() as u32;
                hid::Event::Text(hid::HidText { text, layout: String::new() })
            }
            Event::Key { code, down } => {
                press(hid::hid_press_action::Action::Key(hid::HidKey { keycode: code.into() }), direction(down))
            }
            Event::Button { button, down } => {
                let button = match button {
                    SimButton::Home => hid::HidButtonType::Home,
                    SimButton::Lock => hid::HidButtonType::Lock,
                    SimButton::Siri => hid::HidButtonType::Siri,
                    SimButton::VolumeUp => hid::HidButtonType::VolumeUp,
                    SimButton::VolumeDown => hid::HidButtonType::VolumeDown,
                    SimButton::Back | SimButton::Recents => bail!("an iPhone has no {} button", button.label()),
                } as i32;
                press(hid::hid_press_action::Action::Button(hid::HidButton { button }), direction(down))
            }
        };
        self.send_raw(event).await
    }

    async fn finish(self: Box<Self>) -> Result<()> {
        let Hid { events, call, allow } = *self;
        drop(events);
        let abort = call.abort_handle();
        match tokio::time::timeout(allow, call).await {
            Ok(done) => done.context("idb input")?.map_err(|status| match untypeable(status.message()) {
                Some(at) => anyhow::Error::new(Untypeable { at }).context(plain(status)),
                None => plain(status),
            }),
            Err(_) => {
                abort.abort();
                bail!("the device didn't take the input within {} s", allow.as_secs())
            }
        }
    }
}

/// Where in its text idb found a character it can't type, from what it said:
/// "Cannot type the character at offset 2 on the US hardware keyboard layout".
/// It says so before typing any of it. The offset counts Swift's characters,
/// which are this side's for everything before the first that can't be typed.
fn untypeable(said: &str) -> Option<usize> {
    let rest = said.split_once("Cannot type the character at offset ")?.1;
    rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

fn direction(down: bool) -> HidDirection {
    if down { HidDirection::Down } else { HidDirection::Up }
}

fn press(action: hid::hid_press_action::Action, direction: HidDirection) -> hid::Event {
    hid::Event::Press(hid::HidPress {
        action: Some(hid::HidPressAction { action: Some(action) }),
        direction: direction as i32,
    })
}

#[cfg(test)]
#[path = "idb_tests.rs"]
mod tests;
