//! A client of one simulator's host (`shelbi_proto::sim`), for `shelbi sim`:
//! one request at a time, blocking. The host is the device's only way in, so
//! everything that touches the screen goes through here.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use shelbi_proto::sim::{decode, ClientMessage, HostMessage, SimFrame, SimInput, SimPhase, SimStatus, SIM_PROTOCOL_VERSION};
use shelbi_state::simulators::Simulator;

use crate::simulators::{Result, SimError};

/// How long a host may take to answer what should be quick.
const ANSWER: Duration = Duration::from_secs(60);

pub struct SimClient {
    id: String,
    stream: UnixStream,
    buf: Vec<u8>,
    status: SimStatus,
    seq: u64,
}

impl SimClient {
    /// Connect to the host of `sim`, as `who` (`cli`), and hear how it is.
    pub fn connect(sim: &Simulator, who: &str) -> Result<SimClient> {
        let sock = sim.paths()?.sock();
        let stream = UnixStream::connect(&sock).map_err(|e| {
            SimError::Failed(format!(
                "{}'s host isn't answering ({e}). If it was just started or its host restarted, try again in a few \
                 seconds; `shelbi sim list` says how it is",
                sim.id
            ))
        })?;
        let mut client =
            SimClient { id: sim.id.clone(), stream, buf: Vec::new(), status: SimStatus::default(), seq: 0 };
        client.say(ClientMessage::Hello { version: SIM_PROTOCOL_VERSION, client: who.to_string() })?;
        client.status = client.until(ANSWER, |frame| match frame {
            SimFrame::Host(HostMessage::Hello { status, .. }) => Some(status),
            _ => None,
        })?;
        Ok(client)
    }

    /// How the simulator was when this connected, or as it last said.
    pub fn status(&self) -> &SimStatus {
        &self.status
    }

    /// Fails unless the device can be used now.
    pub fn ready(&self) -> Result<&SimStatus> {
        match self.status.phase {
            SimPhase::Running if self.status.screen.is_some() => Ok(&self.status),
            SimPhase::Running | SimPhase::Starting => Err(self.not("is still starting")),
            SimPhase::Stopping => Err(self.not("is stopping")),
            SimPhase::Failed => Err(self.not(&format!("failed: {}", self.status.reason.clone().unwrap_or_default()))),
        }
    }

    fn not(&self, state: &str) -> SimError {
        SimError::NotRunning { id: self.id.clone(), state: state.to_string() }
    }

    /// Do `input` and wait for the device to have taken it. Returns the
    /// characters a text left out, which the device's keyboard hasn't got.
    pub fn input(&mut self, input: SimInput) -> Result<String> {
        let allow = ANSWER + allowance(&input);
        self.seq += 1;
        let want = self.seq;
        self.say(ClientMessage::Input { seq: want, input })?;
        self.until(allow, |frame| match frame {
            SimFrame::Host(HostMessage::Done { seq, skipped }) if seq == want => Some(Ok(skipped)),
            SimFrame::Host(HostMessage::Refused { seq, error }) if seq == want => Some(Err(SimError::Failed(error))),
            _ => None,
        })?
    }

    /// A picture of the screen now, as a PNG.
    pub fn screenshot(&mut self) -> Result<Vec<u8>> {
        self.seq += 1;
        let want = self.seq;
        self.say(ClientMessage::Screenshot { seq: want })?;
        self.until(ANSWER, |frame| match frame {
            SimFrame::Image(image) if image.seq == want => Some(Ok(image.png)),
            SimFrame::Host(HostMessage::Refused { seq, error }) if seq == want => Some(Err(SimError::Failed(error))),
            _ => None,
        })?
    }

    fn say(&mut self, message: ClientMessage) -> Result<()> {
        let frame = SimFrame::Client(message).encode().map_err(|e| SimError::Failed(e.to_string()))?;
        self.stream.write_all(&frame).map_err(|e| self.lost(e))
    }

    fn lost(&self, e: impl std::fmt::Display) -> SimError {
        SimError::Failed(format!("lost {}'s host: {e}", self.id))
    }

    /// Read until `want` makes something of a frame, keeping the status up to
    /// date on the way.
    fn until<T>(&mut self, limit: Duration, mut want: impl FnMut(SimFrame) -> Option<T>) -> Result<T> {
        let until = Instant::now() + limit;
        loop {
            while let Some((frame, taken)) = decode(&self.buf).map_err(|e| self.lost(e))? {
                self.buf.drain(..taken);
                let Some(frame) = frame else { continue };
                if let SimFrame::Host(HostMessage::Status { status }) = &frame {
                    self.status = status.clone();
                    if status.phase == SimPhase::Failed || status.phase == SimPhase::Stopping {
                        // It ends here: nothing more is coming.
                        if let Some(found) = want(frame) {
                            return Ok(found);
                        }
                        self.ready()?;
                    }
                    continue;
                }
                if let Some(found) = want(frame) {
                    return Ok(found);
                }
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(SimError::Failed(format!("{} didn't answer within {} s", self.id, limit.as_secs())));
            }
            self.stream.set_read_timeout(Some(left)).map_err(|e| self.lost(e))?;
            let mut more = [0u8; 64 * 1024];
            match self.stream.read(&mut more) {
                Ok(0) => return Err(self.lost("it closed the connection")),
                Ok(n) => self.buf.extend(&more[..n]),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(self.lost(e)),
            }
        }
    }
}

/// How much longer than a quick answer `input` may take the device.
fn allowance(input: &SimInput) -> Duration {
    match input {
        SimInput::Text { text } => Duration::from_millis(250) * text.chars().count().min(100_000) as u32,
        SimInput::Swipe { millis, .. } | SimInput::Pinch { millis, .. } => Duration::from_millis((*millis).into()),
        _ => Duration::ZERO,
    }
}
