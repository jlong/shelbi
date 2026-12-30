//! The client against a pretend `idb_companion`, on a real socket.

use std::sync::{Arc, Mutex};

use pb::companion_service_server::{CompanionService, CompanionServiceServer};
use tokio_stream::wrappers::UnixListenerStream;
use tonic::{Request, Response, Status, Streaming};

use super::*;

#[derive(Default, Clone)]
struct Companion {
    heard: Arc<Mutex<Vec<String>>>,
}

impl Companion {
    fn hear(&self, what: impl Into<String>) {
        self.heard.lock().unwrap().push(what.into());
    }
}

type Answer<T> = Result<Response<T>, Status>;

#[tonic::async_trait]
impl CompanionService for Companion {
    async fn describe(&self, _: Request<pb::TargetDescriptionRequest>) -> Answer<pb::TargetDescriptionResponse> {
        let display = pb::Display {
            width: 2622,
            height: 1206,
            density: 3.0,
            active: true,
            integrated: true,
            ..Default::default()
        };
        Ok(Response::new(pb::TargetDescriptionResponse {
            target_description: Some(pb::TargetDescription {
                screen_dimensions: Some(pb::ScreenDimensions {
                    width: 1206,
                    height: 2622,
                    density: 3.0,
                    width_points: 402,
                    height_points: 874,
                }),
                displays: vec![display],
                ..Default::default()
            }),
        }))
    }

    async fn get_orientation(&self, _: Request<pb::GetOrientationRequest>) -> Answer<pb::GetOrientationResponse> {
        Ok(Response::new(pb::GetOrientationResponse {
            orientation: pb::get_orientation_response::Orientation::LandscapeLeft as i32,
        }))
    }

    async fn hid(&self, events: Request<Streaming<HidEvent>>) -> Answer<pb::HidResponse> {
        let mut events = events.into_inner();
        while let Some(event) = events.message().await? {
            let event = event.event.unwrap();
            if matches!(&event, hid::Event::Text(t) if t.text == "é") {
                return Err(Status::invalid_argument("no key types é"));
            }
            if let hid::Event::Text(t) = &event {
                if let Some(at) = t.text.chars().position(|c| c == '😀') {
                    let said = format!("Cannot type the character at offset {at} on the US hardware keyboard layout");
                    return Err(Status::invalid_argument(said));
                }
            }
            self.hear(format!("{event:?}"));
        }
        self.hear("closed");
        Ok(Response::new(pb::HidResponse {}))
    }

    async fn screenshot(&self, _: Request<pb::ScreenshotRequest>) -> Answer<pb::ScreenshotResponse> {
        Ok(Response::new(pb::ScreenshotResponse { image_data: Vec::new() }))
    }

    type video_streamStream = ReceiverStream<Result<pb::VideoStreamResponse, Status>>;

    async fn video_stream(&self, asks: Request<Streaming<VideoStreamRequest>>) -> Answer<Self::video_streamStream> {
        let mut asks = asks.into_inner();
        let (send, frames) = mpsc::channel(8);
        let this = self.clone();
        tokio::spawn(async move {
            while let Ok(Some(ask)) = asks.message().await {
                match ask.control {
                    Some(video::Control::Start(start)) => {
                        this.hear(format!("start {} at {}", start.format().as_str_name(), start.scale_factor));
                        let log = pb::video_stream_response::Output::LogOutput(b"starting".to_vec());
                        let frame = pb::Payload { source: Some(pb::payload::Source::Data(vec![0, 0, 1, 0x65, 9])) };
                        for output in [log, pb::video_stream_response::Output::Payload(frame)] {
                            let _ = send.send(Ok(pb::VideoStreamResponse { output: Some(output) })).await;
                        }
                    }
                    Some(video::Control::Stop(_)) => {
                        this.hear("stop");
                        return;
                    }
                    None => {}
                }
            }
            this.hear("gone without a word");
        });
        Ok(Response::new(ReceiverStream::new(frames)))
    }
}

async fn connected() -> (Idb, Companion, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let companion = Companion::default();
    let service = CompanionServiceServer::new(companion.clone());
    tokio::spawn(
        tonic::transport::Server::builder().add_service(service).serve_with_incoming(UnixListenerStream::new(listener)),
    );
    (Idb::connect(&path).await.unwrap(), companion, dir)
}

#[tokio::test]
async fn the_screen_is_read_both_upright_and_as_it_is_turned() {
    let (idb, ..) = connected().await;
    let screen = idb.describe().await.unwrap();
    assert_eq!(screen, Described { upright: (402.0, 874.0), now: (874.0, 402.0), scale: 3.0 });
    assert_eq!(idb.orientation().await.unwrap(), SimOrientation::LandscapeLeft);
    assert!(idb.screenshot().await.is_err(), "an empty picture isn't one");
}

#[tokio::test]
async fn a_video_is_told_to_stop_and_not_just_dropped() {
    let (idb, companion, _dir) = connected().await;
    let mut video = idb.video(0.5).await.unwrap();
    let picture = video.next().await.unwrap().unwrap();
    assert!(picture.keyframe, "and the log line before it was passed over");
    assert_eq!(picture.bytes, [0, 0, 1, 0x65, 9]);
    Box::new(video).stop().await;
    assert_eq!(*companion.heard.lock().unwrap(), ["start H264 at 0.5", "stop"]);
}

#[tokio::test]
async fn finishing_a_gesture_waits_for_the_answer_to_it() {
    let (idb, companion, _dir) = connected().await;
    let mut input = Box::new(idb.open_input());
    for phase in [TouchPhase::Down, TouchPhase::Up] {
        input.send(Event::Touch { phase, x: 10.0, y: 20.0 }).await.unwrap();
    }
    input.finish().await.unwrap();
    let heard = companion.heard.lock().unwrap().clone();
    assert_eq!(heard.len(), 3, "{heard:?}");
    assert!(heard[0].contains("direction: Down") && heard[1].contains("direction: Up"), "{heard:?}");
    assert_eq!(heard[2], "closed");

    let mut input = Box::new(idb.open_input());
    input.send(Event::Text("é".into())).await.unwrap();
    let refused = input.finish().await.unwrap_err().to_string();
    assert_eq!(refused, "idb_companion: no key types é");

    let mut input = Box::new(idb.open_input());
    input.send(Event::Text("ab😀".into())).await.unwrap();
    let refused = input.finish().await.unwrap_err();
    assert_eq!(refused.downcast_ref::<Untypeable>(), Some(&Untypeable { at: 2 }), "{refused:#}");
    assert!(refused.to_string().contains("offset 2 on the US"), "{refused}");
}

#[test]
fn where_idb_cant_type_is_read_from_what_it_says() {
    assert_eq!(untypeable("Cannot type the character at offset 12 on the US hardware keyboard layout"), Some(12));
    assert_eq!(untypeable("idb_companion: Cannot type the character at offset 0"), Some(0));
    assert_eq!(untypeable("text: unsupported character"), None);
}
