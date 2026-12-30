//! The simulator's socket: `shelbi_proto::sim`, to any number of clients.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use shelbi_proto::sim::{decode, ClientMessage, HostMessage, Image, SimFrame, SimStatus, SIM_PROTOCOL_VERSION};
use shelbi_state::simulators::SimPaths;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, watch, Semaphore};

use crate::input::Input;
use crate::live::{self, Live, Wire};
use crate::LinkNow;

/// The longest path a Unix socket can have on macOS, its closing zero included.
const LONGEST_PATH: usize = 104;

/// What a client can get at.
#[derive(Clone)]
pub struct Server {
    pub status: watch::Receiver<SimStatus>,
    pub live: Live,
    pub input: Input,
    pub link: LinkNow,
    /// Screenshots are taken one at a time.
    pub shots: Arc<Semaphore>,
}

/// Listen on the simulator's socket, taking over the one a dead host left. Only
/// for the holder of its lock.
pub fn listen(paths: &SimPaths) -> Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let path = paths.sock();
    if path.as_os_str().len() >= LONGEST_PATH {
        bail!("{} is too long a path for a socket. Shelbi's home has to be somewhere shorter", path.display());
    }
    // Whoever can connect can type into the device.
    std::fs::set_permissions(&paths.dir, std::fs::Permissions::from_mode(0o700))?;
    let _ = std::fs::remove_file(&path);
    UnixListener::bind(&path).with_context(|| path.display().to_string())
}

impl Server {
    pub async fn run(self, listener: UnixListener) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let client = NEXT.fetch_add(1, Ordering::Relaxed);
                    let server = self.clone();
                    tokio::spawn(async move { server.serve(client, stream).await });
                }
                Err(e) => {
                    crate::log!("can't take a client: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    }

    async fn serve(self, client: u64, stream: UnixStream) {
        let (from, to) = stream.into_split();
        let (say, said) = mpsc::unbounded_channel();
        let (pictures, shown) = mpsc::channel(live::BACKLOG);
        let writer = tokio::spawn(write(to, said, shown, self.status.clone()));
        if let Err(e) = self.read(client, from, &say, &pictures).await {
            crate::log!("client {client}: {e:#}");
        }
        self.live.unwatch(client);
        self.input.gone(client);
        writer.abort();
    }

    async fn read(
        &self,
        client: u64,
        mut from: OwnedReadHalf,
        say: &mpsc::UnboundedSender<SimFrame>,
        pictures: &mpsc::Sender<Wire>,
    ) -> Result<()> {
        let mut buf = Vec::new();
        loop {
            while let Some((frame, taken)) = decode(&buf)? {
                buf.drain(..taken);
                if let Some(SimFrame::Client(message)) = frame {
                    self.answer(client, message, say, pictures);
                }
            }
            if from.read_buf(&mut buf).await? == 0 {
                return Ok(());
            }
        }
    }

    fn answer(
        &self,
        client: u64,
        message: ClientMessage,
        say: &mpsc::UnboundedSender<SimFrame>,
        pictures: &mpsc::Sender<Wire>,
    ) {
        let say = say.clone();
        match message {
            ClientMessage::Hello { version, client: name } => {
                crate::log!("client {client}: {name} (protocol {version})");
                let status = self.status.borrow().clone();
                let _ = say.send(SimFrame::Host(HostMessage::Hello { version: SIM_PROTOCOL_VERSION, status }));
            }
            ClientMessage::Watch { scale } => self.live.watch(client, scale, pictures.clone()),
            ClientMessage::Unwatch => self.live.unwatch(client),
            ClientMessage::Input { seq, input } => {
                let answer = move |done: Result<String, String>| {
                    let _ = say.send(SimFrame::Host(match done {
                        Ok(skipped) => HostMessage::Done { seq, skipped },
                        Err(error) => HostMessage::Refused { seq, error },
                    }));
                };
                self.input.send(client, input, Box::new(answer));
            }
            ClientMessage::Screenshot { seq } => {
                let (link, shots) = (self.link.borrow().clone(), self.shots.clone());
                tokio::spawn(async move {
                    let _one = shots.acquire().await;
                    let shot = match link {
                        Some(link) => link.screenshot().await,
                        None => Err(anyhow::anyhow!("the simulator isn't ready yet")),
                    };
                    let _ = say.send(match shot {
                        Ok(png) => SimFrame::Image(Image { seq, png }),
                        Err(e) => SimFrame::Host(HostMessage::Refused { seq, error: format!("{e:#}") }),
                    });
                });
            }
            // Only a relay reads it.
            ClientMessage::Seen { .. } | ClientMessage::Unknown => {}
        }
    }
}

/// Send a client its answers, then its status, then its pictures.
async fn write(
    mut to: OwnedWriteHalf,
    mut said: mpsc::UnboundedReceiver<SimFrame>,
    mut pictures: mpsc::Receiver<Wire>,
    mut status: watch::Receiver<SimStatus>,
) {
    loop {
        let wire = tokio::select! {
            biased;
            frame = said.recv() => match frame {
                Some(frame) => encode(&frame),
                None => return,
            },
            changed = status.changed() => {
                if changed.is_err() {
                    return;
                }
                let status = status.borrow_and_update().clone();
                encode(&SimFrame::Host(HostMessage::Status { status }))
            }
            Some(picture) = pictures.recv() => picture,
        };
        if to.write_all(&wire).await.is_err() {
            return;
        }
    }
}

fn encode(frame: &SimFrame) -> Wire {
    Arc::new(frame.encode().unwrap_or_else(|e| {
        crate::log!("an answer couldn't be sent: {e}");
        Vec::new()
    }))
}
