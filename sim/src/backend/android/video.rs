//! The live screen.
//!
//! The emulator writes each picture into a file it shares with this process, over
//! the last one, and sends a message that it has. A message that comes while the
//! one before is being encoded is worth nothing by then: what is encoded next is
//! always what the file has now. So a viewer sees the newest picture and never
//! works through old ones.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use shelbi_proto::sim::{Codec, Picture};
use tokio::task::JoinHandle;

use super::emulator::{pb, plain, Emulator};
use super::encode::{Encoder, Pixels};
use super::sdk::Shape;
use crate::backend::Pictures;

/// The encoder, kept from one capture to the next: a new one takes most of a
/// second to give its first picture.
#[derive(Clone, Default)]
pub struct Kept(Arc<Mutex<Option<Encoder>>>);

impl Kept {
    /// Have one ready before anyone watches. In the background, and for nothing
    /// if it can't: watching says why.
    pub fn warm(&self, shape: Shape) {
        let kept = self.clone();
        let (width, height) = (shape.width as usize, shape.height as usize);
        tokio::task::spawn_blocking(move || {
            let black = vec![0; width * height * 4];
            let _ = kept.encode(Pixels { bytes: &black, width, height }, true);
        });
    }

    fn encode(&self, pixels: Pixels, keyframe: bool) -> Result<Vec<u8>> {
        let mut kept = self.0.lock().unwrap();
        // A new one starts with a picture that needs no other, as a new size must.
        let encoder = match &mut *kept {
            Some(encoder) if encoder.fits(pixels) => encoder,
            other => other.insert(Encoder::new(pixels.width, pixels.height)?),
        };
        let encoded = encoder.encode(pixels, keyframe);
        if encoded.is_err() {
            *kept = None;
        }
        encoded
    }
}

/// One capture of the screen.
pub struct Video {
    messages: tonic::Streaming<pb::Image>,
    memory: Arc<Memory>,
    encoder: Kept,
    /// The picture being encoded. Kept here, because a caller may stop waiting,
    /// and the ones after a picture that was dropped are no use.
    encoding: Option<JoinHandle<Result<Vec<u8>>>>,
    started: bool,
}

impl Video {
    pub async fn start(emulator: &Emulator, encoder: Kept, shape: Shape, scale: f64, dir: &Path) -> Result<Video> {
        // The emulator keeps to both, whichever way the screen is turned.
        let most = ((f64::from(shape.height) * scale / 2.0).round() * 2.0).max(2.0) as u32;
        let memory = Memory::new(dir, most as usize * most as usize * 4)?;
        let path = memory.path.to_str().context("the folder for the picture isn't text")?;
        let messages = emulator.pictures(path, most).await?;
        Ok(Video { messages, memory: Arc::new(memory), encoder, encoding: None, started: false })
    }

    /// The size of the picture that is there now. `None` for no more of them.
    async fn message(&mut self) -> Result<Option<(usize, usize)>> {
        loop {
            let Some(mut newest) = self.messages.message().await.map_err(plain)? else { return Ok(None) };
            // Both have it now. Without a name nothing is left behind, even by a
            // process that is killed.
            self.memory.forget_name();
            // Whatever has come since says the same about the same file.
            while let Some(next) = futures_now(self.messages.message()) {
                match next.map_err(plain)? {
                    Some(next) => newest = next,
                    None => break,
                }
            }
            let format = newest.format.unwrap_or_default();
            // It has no size while the screen is off.
            if format.width > 1 && format.height > 1 {
                return Ok(Some((format.width as usize, format.height as usize)));
            }
        }
    }
}

/// What `future` gives, if it has it already.
fn futures_now<T>(future: impl std::future::Future<Output = T>) -> Option<T> {
    let mut future = std::pin::pin!(future);
    match future.as_mut().poll(&mut std::task::Context::from_waker(std::task::Waker::noop())) {
        std::task::Poll::Ready(done) => Some(done),
        std::task::Poll::Pending => None,
    }
}

#[async_trait]
impl Pictures for Video {
    async fn next(&mut self) -> Option<Result<Picture>> {
        loop {
            if self.encoding.is_none() {
                let (width, height) = match self.message().await {
                    Ok(size) => size?,
                    Err(e) => return Some(Err(e)),
                };
                let (memory, encoder, keyframe) = (self.memory.clone(), self.encoder.clone(), !self.started);
                self.encoding = Some(tokio::task::spawn_blocking(move || {
                    let bytes = memory.bytes();
                    if bytes.len() < width * height * 4 {
                        bail!("the emulator said its picture is {width} by {height}, which is more than was asked for");
                    }
                    encoder.encode(Pixels { bytes, width, height }, keyframe)
                }));
            }
            let encoded = self.encoding.as_mut().expect("just put there").await;
            self.encoding = None;
            let bytes = match encoded.context("encoding the picture").and_then(|encoded| encoded) {
                Ok(bytes) => bytes,
                Err(e) => return Some(Err(e)),
            };
            if bytes.is_empty() {
                continue; // The encoder left it out.
            }
            self.started = true;
            let keyframe = crate::h264::is_keyframe(&bytes);
            return Some(Ok(Picture { codec: Codec::H264, keyframe, millis: 0, bytes }));
        }
    }

    /// The emulator notices by itself that nobody listens.
    async fn stop(mut self: Box<Self>) {
        if let Some(encoding) = self.encoding.take() {
            // The next capture's encoder is this one.
            let _ = encoding.await;
        }
    }
}

/// A file shared with the emulator, for one picture. It has what is on the
/// screen, so only the user can read it, and it goes with the capture.
struct Memory {
    path: PathBuf,
    at: *mut u8,
    len: usize,
}

// SAFETY: it is read as bytes, any of which are fine, from wherever.
unsafe impl Send for Memory {}
unsafe impl Sync for Memory {}

impl Memory {
    fn new(dir: &Path, len: usize) -> Result<Memory> {
        let mut random = [0u8; 8];
        shelbi_core::platform::random_bytes(&mut random)?;
        let path = dir.join(format!("screen-{:016x}", u64::from_ne_bytes(random)));
        let file = File::options().read(true).write(true).create_new(true).mode(0o600).open(&path);
        let file = file.with_context(|| path.display().to_string())?;
        // Made before anything can fail, so that the file goes whatever happens.
        let mut memory = Memory { path, at: std::ptr::null_mut(), len: 0 };
        file.set_len(len as u64)?;
        // SAFETY: a new mapping of a file that is this long.
        let at = unsafe {
            libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, file.as_raw_fd(), 0)
        };
        if at == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error()).context("sharing memory with the emulator");
        }
        (memory.at, memory.len) = (at.cast(), len);
        Ok(memory)
    }

    fn forget_name(&self) {
        let _ = std::fs::remove_file(&self.path);
    }

    /// What the emulator wrote last. It may be writing: then a message is on its
    /// way, and the picture after this one is whole.
    fn bytes(&self) -> &[u8] {
        // SAFETY: mapped for as long as `self` is.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        if !self.at.is_null() {
            // SAFETY: mapped once, and nothing borrows it any more.
            unsafe { libc::munmap(self.at.cast(), self.len) };
        }
        self.forget_name();
    }
}
