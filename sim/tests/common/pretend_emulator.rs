//! An emulator with no Android in it: it has the real one's interface and its
//! password, writes down what is done to it, and shows a picture of one color.
//!
//! Whoever includes this has the emulator's definition as `pb` beside it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::TcpListener;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tokio_stream::Stream;
use tonic::{Request, Response, Status, Streaming};

use super::pb;
use pb::emulator_controller_server::{EmulatorController, EmulatorControllerServer};
use pb::input_event::Type as Input;

pub const TOKEN: &str = "sesame";
/// How wide and high its screen is.
const SCREEN: (u32, u32) = (1080, 2400);

/// Where what is done to it goes.
pub type Tell = Arc<dyn Fn(String) + Send + Sync>;

pub struct Pretend {
    tell: Tell,
    turned: Arc<Mutex<f32>>,
}

impl Pretend {
    pub fn new(tell: Tell) -> Pretend {
        Pretend { tell, turned: Arc::default() }
    }

    /// Answer on `listener`, for as long as this is waited for.
    pub async fn serve(self, listener: TcpListener) {
        let guard = |request: Request<()>| {
            let said = request.metadata().get("authorization").and_then(|v| v.to_str().ok());
            if said == Some(&format!("Bearer {TOKEN}")) { Ok(request) } else { Err(Status::unauthenticated("no token")) }
        };
        let service = EmulatorControllerServer::with_interceptor(self, guard);
        tonic::transport::Server::builder()
            .add_service(service)
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await
            .unwrap();
    }
}

fn said(event: Input) -> String {
    match event {
        Input::TouchEvent(touch) => {
            let one = |t: &pb::Touch| format!("{}@{},{}{}", t.identifier, t.x, t.y, if t.pressure > 0 { "" } else { " up" });
            format!("touch {}", touch.touches.iter().map(one).collect::<Vec<_>>().join(" "))
        }
        Input::KeyEvent(key) if !key.text.is_empty() => format!("text {:?}", key.text),
        Input::KeyEvent(key) => {
            let how = key.event_type().as_str_name();
            if key.key.is_empty() { format!("{how} {:#x}", key.key_code) } else { format!("{how} {}", key.key) }
        }
        other => format!("{other:?}"),
    }
}

/// How big a picture of a screen turned `turned` is, no larger than was asked.
fn size(turned: f32, ask: &pb::ImageFormat) -> (u32, u32) {
    let (w, h) = if turned.abs() == 90.0 { (SCREEN.1, SCREEN.0) } else { SCREEN };
    let scale = (f64::from(ask.width) / f64::from(w)).min(f64::from(ask.height) / f64::from(h)).min(1.0);
    ((f64::from(w) * scale) as u32, (f64::from(h) * scale) as u32)
}

type Images = std::pin::Pin<Box<dyn Stream<Item = Result<pb::Image, Status>> + Send>>;

#[tonic::async_trait]
impl EmulatorController for Pretend {
    async fn get_status(&self, _: Request<()>) -> Result<Response<pb::EmulatorStatus>, Status> {
        Ok(Response::new(pb::EmulatorStatus { booted: true, ..Default::default() }))
    }

    async fn get_physical_model(
        &self,
        ask: Request<pb::PhysicalModelValue>,
    ) -> Result<Response<pb::PhysicalModelValue>, Status> {
        let value = Some(pb::ParameterValue { data: vec![0.0, 0.0, *self.turned.lock().unwrap()] });
        Ok(Response::new(pb::PhysicalModelValue { value, ..ask.into_inner() }))
    }

    async fn set_physical_model(&self, to: Request<pb::PhysicalModelValue>) -> Result<Response<()>, Status> {
        let angle = to.into_inner().value.unwrap().data[2];
        *self.turned.lock().unwrap() = angle;
        (self.tell)(format!("turned {angle}"));
        Ok(Response::new(()))
    }

    async fn set_clipboard(&self, clip: Request<pb::ClipData>) -> Result<Response<()>, Status> {
        (self.tell)(format!("clipboard {:?}", clip.into_inner().text));
        Ok(Response::new(()))
    }

    async fn stream_input_event(&self, events: Request<Streaming<pb::InputEvent>>) -> Result<Response<()>, Status> {
        let mut events = events.into_inner();
        while let Some(event) = events.message().await? {
            (self.tell)(said(event.r#type.unwrap()));
        }
        (self.tell)("closed".into());
        Ok(Response::new(()))
    }

    async fn get_screenshot(&self, _: Request<pb::ImageFormat>) -> Result<Response<pb::Image>, Status> {
        Ok(Response::new(pb::Image { image: b"\x89PNG\r\n\x1a\n pretend".to_vec(), ..Default::default() }))
    }

    /// First the picture with no size the real one can start with, then one each
    /// time the screen has turned or a while has passed.
    async fn stream_screenshot(&self, ask: Request<pb::ImageFormat>) -> Result<Response<Images>, Status> {
        let ask = ask.into_inner();
        let path = ask.transport.clone().unwrap().handle.strip_prefix("file://").unwrap().to_string();
        let file = std::fs::File::options().write(true).open(path)?;
        let (images, sent) = tokio::sync::mpsc::channel(4);
        let turned = self.turned.clone();
        tokio::spawn(async move {
            let off = Some(pb::ImageFormat { width: 0, height: 0, ..ask.clone() });
            let _ = images.send(Ok(pb::Image { format: off, ..Default::default() })).await;
            for n in 0u8.. {
                let (width, height) = size(*turned.lock().unwrap(), &ask);
                let row = [n.wrapping_mul(40), 90, 200, 255];
                std::os::unix::fs::FileExt::write_all_at(&file, &row.repeat((width * height) as usize), 0).unwrap();
                let format = Some(pb::ImageFormat { width, height, ..ask.clone() });
                if images.send(Ok(pb::Image { format, seq: n.into(), ..Default::default() })).await.is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(sent))))
    }
}
