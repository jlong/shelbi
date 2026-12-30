//! The connection from a pane to one simulator's host (`shelbi_proto::sim`):
//! the host's local socket, or a stream through a machine's relay to a host on
//! that machine (the relay's `simulator` service). Unlike the CLI's
//! (`shelbi_orchestrator::sim_client`), it is held open for as long as the
//! pane shows the simulator, and everything the host says arrives on a thread
//! of its own: the live screen, the status, the answers.
//!
//! What the pane sends goes through a writer thread, so a host slow to read
//! never holds up the window. Dropping the link closes it: the host then stops
//! capturing for it, and lifts a finger it left down.
//!
//! Over a relay the link says how many pictures it has had as each arrives
//! ([`ClientMessage::Seen`]), once it has been drawn into the inbox: the relay
//! paces what it sends by it (`shelbi_client::relay::sims`).

use std::io::{Read, Write};
#[cfg(unix)]
use std::path::Path;
use std::sync::mpsc;

use shelbi_client::transport::ShutdownHandle;
use shelbi_client::Transport;
use shelbi_proto::sim::{decode, HostMessage, SimFrame, SIM_PROTOCOL_VERSION};
use shelbi_proto::sim::{ClientMessage, Image, Picture, SimStatus};

/// What the host said.
#[derive(Debug, Clone, PartialEq)]
pub enum LinkEvent {
    /// Its hello, and every change after it.
    Status(SimStatus),
    Picture(Picture),
    Image(Image),
    Done { seq: u64, skipped: String },
    Refused { seq: u64, error: String },
    /// The connection ended, and why. Nothing comes after it.
    Lost(String),
}

/// An open connection. Cheap to send on; dropping it closes it.
pub struct SimLink {
    out: mpsc::Sender<ClientMessage>,
    shutdown: Option<ShutdownHandle>,
}

impl SimLink {
    /// Connect to the host listening at `sock`, as `who` (`desktop`), and hand
    /// what it says to `on`, on a thread of the link's own, until it is lost.
    #[cfg(unix)]
    pub fn connect(sock: &Path, who: &str, on: Box<dyn Fn(LinkEvent) + Send>) -> Result<SimLink, String> {
        let stream = std::os::unix::net::UnixStream::connect(sock).map_err(|e| format!("its host isn't answering ({e})"))?;
        SimLink::over(Box::new(shelbi_client::LocalTransport(stream)), who, on, false)
    }

    /// Simulators run on macOS: there is no host to reach here.
    #[cfg(not(unix))]
    pub fn connect(_sock: &std::path::Path, _who: &str, _on: Box<dyn Fn(LinkEvent) + Send>) -> Result<SimLink, String> {
        Err("simulators can't be shown on this system yet".into())
    }

    /// Talk to a host over `transport`: its socket, or a relay's stream to it.
    /// With `paced`, the relay's, the link says what it has had.
    pub fn over(
        transport: Box<dyn Transport>,
        who: &str,
        on: Box<dyn Fn(LinkEvent) + Send>,
        paced: bool,
    ) -> Result<SimLink, String> {
        let (reader, mut writer, shutdown) = transport.split().map_err(|e| e.to_string())?;
        let (out, queue) = mpsc::channel::<ClientMessage>();
        out.send(ClientMessage::Hello { version: SIM_PROTOCOL_VERSION, client: who.to_string() }).ok();
        std::thread::Builder::new()
            .name("sim-link-write".into())
            .spawn(move || {
                for message in queue {
                    let Ok(frame) = SimFrame::Client(message).encode() else { continue };
                    if writer.write_all(&frame).is_err() || writer.flush().is_err() {
                        return;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let seen = paced.then(|| out.clone());
        std::thread::Builder::new()
            .name("sim-link-read".into())
            .spawn(move || on(LinkEvent::Lost(read_all(reader, &*on, seen))))
            .map_err(|e| e.to_string())?;
        Ok(SimLink { out, shutdown: Some(shutdown) })
    }

    pub fn send(&self, message: ClientMessage) {
        let _ = self.out.send(message);
    }
}

impl Drop for SimLink {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            shutdown();
        }
    }
}

/// Read frames until the host goes, saying on `seen` how many pictures came.
/// Returns why it went.
fn read_all(mut stream: impl Read, on: &dyn Fn(LinkEvent), seen: Option<mpsc::Sender<ClientMessage>>) -> String {
    let mut buf: Vec<u8> = Vec::with_capacity(256 * 1024);
    let mut more = vec![0u8; 256 * 1024];
    let mut pictures = 0u64;
    loop {
        loop {
            match decode(&buf) {
                Ok(Some((frame, taken))) => {
                    buf.drain(..taken);
                    let counted = matches!(frame, Some(SimFrame::Picture(_) | SimFrame::Image(_)));
                    if let Some(event) = frame.and_then(event_of) {
                        on(event);
                    }
                    if let (true, Some(seen)) = (counted, &seen) {
                        pictures += 1;
                        let _ = seen.send(ClientMessage::Seen { pictures });
                    }
                }
                Ok(None) => break,
                Err(e) => return format!("its host said something unreadable: {e}"),
            }
        }
        match stream.read(&mut more) {
            Ok(0) => return "its host closed the connection".into(),
            Ok(n) => buf.extend_from_slice(&more[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return format!("lost its host: {e}"),
        }
    }
}

fn event_of(frame: SimFrame) -> Option<LinkEvent> {
    Some(match frame {
        SimFrame::Host(HostMessage::Hello { status, .. } | HostMessage::Status { status }) => LinkEvent::Status(status),
        SimFrame::Host(HostMessage::Done { seq, skipped }) => LinkEvent::Done { seq, skipped },
        SimFrame::Host(HostMessage::Refused { seq, error }) => LinkEvent::Refused { seq, error },
        SimFrame::Picture(picture) => LinkEvent::Picture(picture),
        SimFrame::Image(image) => LinkEvent::Image(image),
        SimFrame::Host(HostMessage::Unknown) | SimFrame::Client(_) => return None,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use shelbi_proto::sim::{Codec, SimInput, SimPhase};
    use std::os::unix::net::UnixListener;
    use std::time::Duration;

    #[test]
    fn a_link_says_hello_and_hears_everything_until_the_host_goes() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("host.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let host = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut heard = Vec::new();
            let mut more = [0u8; 4096];
            while heard.len() < 2 {
                let n = conn.read(&mut more).unwrap();
                buf.extend_from_slice(&more[..n]);
                while let Some((frame, taken)) = decode(&buf).unwrap() {
                    buf.drain(..taken);
                    heard.push(frame.unwrap());
                }
            }
            let status = SimStatus { id: "s3".into(), phase: SimPhase::Running, ..Default::default() };
            for frame in [
                SimFrame::Host(HostMessage::Hello { version: 1, status }),
                SimFrame::Picture(Picture { codec: Codec::Png, keyframe: true, millis: 3, bytes: vec![1, 2] }),
                SimFrame::Host(HostMessage::Done { seq: 1, skipped: "😀".into() }),
            ] {
                conn.write_all(&frame.encode().unwrap()).unwrap();
            }
            heard
        });
        let (tx, rx) = mpsc::channel();
        let link = SimLink::connect(&sock, "desktop", Box::new(move |e| tx.send(e).unwrap())).unwrap();
        link.send(ClientMessage::Input { seq: 1, input: SimInput::Text { text: "a😀".into() } });
        let heard = host.join().unwrap();
        assert_eq!(heard[0], SimFrame::Client(ClientMessage::Hello { version: 1, client: "desktop".into() }));
        assert!(matches!(heard[1], SimFrame::Client(ClientMessage::Input { seq: 1, .. })));
        let next = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(next(), LinkEvent::Status(s) if s.id == "s3"));
        assert!(matches!(next(), LinkEvent::Picture(p) if p.bytes == [1, 2]));
        assert_eq!(next(), LinkEvent::Done { seq: 1, skipped: "😀".into() });
        assert!(matches!(next(), LinkEvent::Lost(_)), "the host went");
    }
}
