//! Collecting a child's output without waiting on whoever else holds its
//! pipes.
//!
//! A read of a child's stdout or stderr ends when the *last* process holding
//! the pipe's write end closes it, not when the child exits. That can be long
//! after, or never:
//!
//! - an `ssh` that rides a shared connection hands its own stdin, stdout and
//!   stderr to the connection's master, which keeps its copies until the far
//!   side closes the channel. A machine that drops off the network never does,
//!   so killing the `ssh` doesn't end the read;
//! - a command that leaves something running in the background shares its pipes
//!   with it.
//!
//! So [`Command::output`], [`Child::wait_with_output`] and a joined reader
//! thread can all block for the holder's whole life. These don't: they wait for
//! the command itself, then at most [`GRACE`] for its pipes to end, and return
//! what was written.

use std::io::{self, Read, Write};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// How long to wait, once a command has ended, for the end of its output.
/// Normally it's there already. When it isn't, something else holds the pipe,
/// and everything the command wrote is in it and taken before giving up.
pub const GRACE: Duration = Duration::from_secs(2);

/// How often a thread here looks up from a quiet pipe to see if it was told to
/// stop.
#[cfg(unix)]
const LOOK_UP: Duration = Duration::from_millis(100);

/// How long a [`Drain`] goes on reading once told to stop, for a pipe someone
/// else keeps writing to.
#[cfg(unix)]
const LAST_READ: Duration = Duration::from_millis(200);

/// How long to wait for a thread here to notice it was told to stop.
const STOP_WAIT: Duration = Duration::from_millis(500);

/// A child's stdout or stderr.
#[cfg(unix)]
pub trait Pipe: Read + std::os::fd::AsRawFd + Send + 'static {}
#[cfg(unix)]
impl<T: Read + std::os::fd::AsRawFd + Send + 'static> Pipe for T {}
/// A child's stdout or stderr.
#[cfg(not(unix))]
pub trait Pipe: Read + Send + 'static {}
#[cfg(not(unix))]
impl<T: Read + Send + 'static> Pipe for T {}

/// A pipe read on its own thread, so a chatty child never blocks on a full one
/// and what was read can be taken without waiting for its end.
pub struct Drain {
    read: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<()>,
    stop: Arc<AtomicBool>,
}

impl Drain {
    pub fn spawn(pipe: impl Pipe) -> Self {
        let read = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, done) = mpsc::channel();
        let (sink, told) = (Arc::clone(&read), Arc::clone(&stop));
        std::thread::spawn(move || {
            drain(pipe, &sink, &told);
            let _ = tx.send(());
        });
        Drain { read, done, stop }
    }

    /// What was written, once the pipe ends or at `until`, whichever is first.
    /// At `until` the reader takes what is already in the pipe, then stops and
    /// closes it, so a pipe that never ends costs neither a thread nor a file
    /// descriptor. (Windows can't interrupt the read: there the thread stays
    /// until the pipe ends.)
    pub fn finish(self, until: Instant) -> Vec<u8> {
        if self.done.recv_timeout(until.saturating_duration_since(Instant::now())).is_err() {
            self.stop.store(true, Ordering::Release);
            if cfg!(unix) {
                let _ = self.done.recv_timeout(STOP_WAIT);
            }
        }
        std::mem::take(&mut *self.read.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl Drop for Drain {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[cfg_attr(not(unix), allow(unused_variables))]
fn drain(mut pipe: impl Pipe, sink: &Mutex<Vec<u8>>, stop: &AtomicBool) {
    let mut chunk = [0u8; 8192];
    #[cfg(unix)]
    let mut last: Option<Instant> = None;
    loop {
        #[cfg(unix)]
        {
            if last.is_none() && stop.load(Ordering::Acquire) {
                last = Some(Instant::now() + LAST_READ);
            }
            if last.is_some_and(|last| Instant::now() >= last) {
                return;
            }
            let wait = if last.is_some() { Duration::ZERO } else { LOOK_UP };
            match ready(&pipe, libc::POLLIN, wait) {
                Ok(true) => {}
                // Nothing left in it.
                Ok(false) if last.is_some() => return,
                Ok(false) => continue,
                Err(_) => return,
            }
        }
        match pipe.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => sink.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// Bytes written to a child's stdin on their own thread. The pipe's other end
/// can be held by someone who will never read it, just like stdout's, so a
/// plain `write_all` of more than a pipe holds can block after the child is
/// gone.
pub struct Feed {
    done: mpsc::Receiver<io::Result<()>>,
    stop: Arc<AtomicBool>,
}

impl Feed {
    pub fn spawn(stdin: ChildStdin, bytes: Vec<u8>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, done) = mpsc::channel();
        let told = Arc::clone(&stop);
        std::thread::spawn(move || {
            let _ = tx.send(feed(stdin, &bytes, &told));
        });
        Feed { done, stop }
    }

    /// Whether everything was written, asked once the child has ended.
    /// `BrokenPipe` when it ended first.
    pub fn finish(self) -> io::Result<()> {
        self.stop.store(true, Ordering::Release);
        self.done
            .recv_timeout(STOP_WAIT)
            .unwrap_or_else(|_| Err(io::ErrorKind::BrokenPipe.into()))
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[cfg(unix)]
fn feed(mut stdin: ChildStdin, mut bytes: &[u8], stop: &AtomicBool) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let fd = stdin.as_raw_fd();
    // SAFETY: `fd` is the open pipe `stdin` owns. The flag is this end's alone:
    // the child's end is another open file.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    while !bytes.is_empty() {
        if !ready(&stdin, libc::POLLOUT, LOOK_UP)? {
            if stop.load(Ordering::Acquire) {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            continue;
        }
        match stdin.write(bytes) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => bytes = &bytes[n..],
            Err(e) if matches!(e.kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn feed(mut stdin: ChildStdin, bytes: &[u8], _stop: &AtomicBool) -> io::Result<()> {
    stdin.write_all(bytes)
}

/// Whether `pipe` has something for `events`, or has ended, within `wait`.
#[cfg(unix)]
fn ready(pipe: &impl std::os::fd::AsRawFd, events: libc::c_short, wait: Duration) -> io::Result<bool> {
    let mut poll = libc::pollfd { fd: pipe.as_raw_fd(), events, revents: 0 };
    // SAFETY: one valid `pollfd`, and `pipe` keeps its descriptor open.
    match unsafe { libc::poll(&mut poll, 1, wait.as_millis() as libc::c_int) } {
        0 => Ok(false),
        n if n > 0 => Ok(true),
        _ => match io::Error::last_os_error() {
            e if e.kind() == io::ErrorKind::Interrupted => Ok(false),
            e => Err(e),
        },
    }
}

/// [`Child::wait_with_output`], returning once `child` itself has ended
/// (within [`GRACE`]). There is no limit on how long the child may run.
pub fn collect(mut child: Child) -> io::Result<Output> {
    let stdout = child.stdout.take().map(Drain::spawn);
    let stderr = child.stderr.take().map(Drain::spawn);
    // As `wait_with_output` does: a child waiting for the end of its stdin.
    drop(child.stdin.take());
    let status = child.wait()?;
    let until = Instant::now() + GRACE;
    let finish = |pipe: Option<Drain>| pipe.map(|pipe| pipe.finish(until)).unwrap_or_default();
    Ok(Output { status, stdout: finish(stdout), stderr: finish(stderr) })
}

/// [`Command::output`], returning once the command itself has ended (within
/// [`GRACE`]).
pub fn output(cmd: &mut Command) -> io::Result<Output> {
    collect(cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        cmd
    }

    /// `script`'s shell, whose stdout and stderr a `sleep` in a session of its
    /// own goes on holding.
    fn held(script: &str) -> Command {
        let mut cmd = sh(&format!("perl -MPOSIX -e 'POSIX::setsid(); sleep 20' & {script}"));
        cmd.process_group(0);
        cmd
    }

    #[test]
    fn a_held_pipe_does_not_hold_the_output_up() {
        let start = Instant::now();
        let out = output(&mut held("echo out; echo err >&2; exit 3")).unwrap();
        assert!(start.elapsed() < Duration::from_secs(8), "{:?}", start.elapsed());
        assert_eq!(out.status.code(), Some(3));
        assert_eq!((out.stdout.as_slice(), out.stderr.as_slice()), (b"out\n".as_slice(), b"err\n".as_slice()));
    }

    #[test]
    fn output_is_whole_when_nothing_holds_it() {
        let start = Instant::now();
        let out = output(&mut sh("head -c 3000000 /dev/zero; head -c 200000 /dev/zero >&2")).unwrap();
        assert_eq!((out.stdout.len(), out.stderr.len()), (3_000_000, 200_000));
        assert!(start.elapsed() < GRACE, "it ends with the pipe, not the grace");
    }

    #[test]
    fn a_drain_that_gives_up_closes_its_pipe() {
        let (read, mut write) = std::io::pipe().unwrap();
        write.write_all(b"said").unwrap();
        assert_eq!(Drain::spawn(read).finish(Instant::now()), b"said");
        // The reader's end is gone, so a write now fails (soon: a child another
        // test is just starting can have a copy until it runs its command).
        let until = Instant::now() + Duration::from_secs(5);
        let error = loop {
            match write.write_all(b"more") {
                Err(e) => break e,
                Ok(()) => assert!(Instant::now() < until, "still open"),
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn a_pipe_someone_keeps_writing_to_is_left_too() {
        let (read, mut write) = std::io::pipe().unwrap();
        let writer = std::thread::spawn(move || while write.write_all(b"noise").is_ok() {});
        let start = Instant::now();
        assert!(!Drain::spawn(read).finish(Instant::now() + Duration::from_millis(100)).is_empty());
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
        writer.join().unwrap();
    }

    #[test]
    fn stdin_nobody_reads_is_given_up_on_once_the_child_ends() {
        // Bigger than a pipe holds, and the read end outlives the child.
        let bytes = vec![b'x'; 1_000_000];
        let mut child = sh("perl -MPOSIX -e 'POSIX::setsid(); sleep 20' <&0 & exit 0")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let feed = Feed::spawn(child.stdin.take().unwrap(), bytes);
        child.wait().unwrap();
        let start = Instant::now();
        assert_eq!(feed.finish().unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    }

    #[test]
    fn stdin_a_child_reads_is_written_whole() {
        let mut child = sh("wc -c").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let feed = Feed::spawn(child.stdin.take().unwrap(), vec![b'x'; 1_000_000]);
        let out = collect(child).unwrap();
        feed.finish().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "1000000");
    }
}
