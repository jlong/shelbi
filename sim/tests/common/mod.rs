//! A machine of its own for each test: a Shelbi home, a folder of pretend
//! devices, and the real `shelbi-sim` over them.
//!
//! The home is named in the environment, which the whole test process shares, so
//! a test holds [`Machine`]'s lock for as long as it runs.

#![allow(dead_code)]

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use shelbi_orchestrator::simulators::{self as sims, StartSim};
use shelbi_proto::sim::{decode, ClientMessage, HostMessage, Picture, SimFrame, SimInput, SimOrientation, SimScreen, SimStatus};
use shelbi_sim::backend::fake::{Fake, FakeDevice, DIR_ENV};
use shelbi_state::awareness::JobStarter;
use shelbi_state::simulators::{read_simulators, SimDevice, SimState, Simulator};

/// How long anything may take on a machine that is busy with other things.
pub const LONG: Duration = Duration::from_secs(60);

pub struct Machine {
    pub fake: Fake,
    pub home: PathBuf,
    root: tempfile::TempDir,
    _lock: MutexGuard<'static, ()>,
}

impl Machine {
    /// With room for `limit` simulators, and one device, `A`, an iPhone 17 that
    /// is off.
    pub fn new(limit: u32) -> Machine {
        static LOCK: Mutex<()> = Mutex::new(());
        let lock = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // Short, for the sockets in it.
        let root = tempfile::Builder::new().prefix("shsim").tempdir_in("/tmp").unwrap();
        let (home, devices) = (root.path().join("home"), root.path().join("devices"));
        for dir in [&home, &devices] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::env::remove_var("SHELBI_ROOT");
        std::env::remove_var("SHELBI_HUB_SOCK");
        std::env::set_var("SHELBI_HOME", &home);
        std::env::set_var(DIR_ENV, &devices);
        std::env::set_var(sims::PROGRAM_ENV, env!("CARGO_BIN_EXE_shelbi-sim-fake"));
        let machine = Machine { fake: Fake::at(devices), home, root, _lock: lock };
        machine.set_limit(Some(limit));
        machine.add("A", "iPhone 17");
        machine
    }

    pub fn set_limit(&self, limit: Option<u32>) {
        let text = limit.map_or(String::new(), |n| format!("simulators:\n  limit: {n}\n"));
        std::fs::write(shelbi_state::user_config_path().unwrap(), text).unwrap();
    }

    pub fn add(&self, udid: &str, name: &str) {
        let device = SimDevice {
            udid: udid.into(),
            name: name.into(),
            model: "model.iPhone 17".into(),
            runtime: "runtime.27".into(),
            os: "iOS 27.2".into(),
        };
        let device = FakeDevice { device, run: None };
        self.fake
            .edit(|s| {
                s.devices.push(device);
                Ok(())
            })
            .unwrap();
    }

    pub fn knob(&self, name: &str, value: &str) {
        std::fs::write(self.root.path().join("devices").join(name), value).unwrap();
    }

    pub fn unknob(&self, name: &str) {
        std::fs::remove_file(self.root.path().join("devices").join(name)).unwrap();
    }

    /// Everything done to the devices.
    pub fn ops(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.root.path().join("devices/ops.log")).unwrap_or_default();
        log.lines().map(str::to_string).collect()
    }

    /// What was done that starts with `op`.
    pub fn done(&self, op: &str) -> Vec<String> {
        self.ops().into_iter().filter(|line| line.split(' ').next() == Some(op)).collect()
    }

    /// The names of the devices there are, and whether each is on.
    pub fn devices(&self) -> Vec<(String, bool)> {
        self.fake.all().unwrap().into_iter().map(|d| (d.device.name, d.run.is_some())).collect()
    }

    pub fn is_on(&self, udid: &str) -> bool {
        self.fake.all().unwrap().iter().any(|d| d.device.udid == udid && d.run.is_some())
    }

    /// Wait for simulator `id` to be out of the store.
    pub fn wait_gone(&self, id: &str) {
        self.wait(&format!("{id} to end"), || read_simulators().unwrap().get(id).is_none());
    }

    pub fn wait_failed(&self, id: &str) -> String {
        let mut why = String::new();
        self.wait(&format!("{id} to fail"), || match sims::find(id).unwrap().state {
            SimState::Failed { reason } => {
                why = reason;
                true
            }
            _ => false,
        });
        why
    }

    pub fn wait(&self, what: &str, mut done: impl FnMut() -> bool) {
        let until = Instant::now() + LONG;
        while !done() {
            assert!(Instant::now() < until, "waited too long for {what}\n{}", self.tell());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// What there is to know when a test fails.
    pub fn tell(&self) -> String {
        let mut out = format!("ops: {:#?}\nstore: {:#?}\n", self.ops(), read_simulators());
        for sim in sims::list().unwrap_or_default() {
            let log = sim.paths().and_then(|p| Ok(std::fs::read_to_string(p.log())?));
            out.push_str(&format!("{}: {}\n", sim.id, log.unwrap_or_default()));
        }
        // Folders, whether or not they still have an entry.
        for dir in std::fs::read_dir(self.home.join("simulators")).into_iter().flatten().flatten() {
            if let Ok(files) = std::fs::read_dir(dir.path()) {
                let files: Vec<_> = files.flatten().map(|f| f.file_name()).collect();
                out.push_str(&format!("{}: {files:?}\n", dir.path().display()));
            }
        }
        out
    }

    /// The host of simulator `id`, killed as a crash would.
    pub fn kill_host(&self, id: &str) {
        let paths = sims::find(id).unwrap().paths().unwrap();
        let pid = host_pid(id, &self.home);
        shelbi_core::platform::send_signal(pid, libc::SIGKILL).unwrap();
        self.wait("the host to be gone", || !paths.host_alive());
    }
}

impl Drop for Machine {
    /// Every host ends by itself once its entry is gone.
    fn drop(&mut self) {
        let hosts: Vec<Simulator> = sims::list().unwrap_or_default();
        let _ = shelbi_state::simulators::update_simulators(|s| {
            s.simulators.clear();
            Ok(())
        });
        let until = Instant::now() + Duration::from_secs(10);
        while hosts.iter().any(|s| s.paths().is_ok_and(|p| p.host_alive())) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

pub fn host_pid_of(machine: &Machine, id: &str) -> u32 {
    host_pid(id, &machine.home)
}

/// The process hosting simulator `id` of the home `home`: whoever answers its
/// socket there, so never another test's or a real one.
fn host_pid(id: &str, home: &std::path::Path) -> u32 {
    let socket = home.join("simulators").join(id).join("sock");
    let stream = UnixStream::connect(socket).unwrap();
    peer_pid(&stream)
}

#[cfg(target_os = "macos")]
fn peer_pid(stream: &UnixStream) -> u32 {
    use std::os::fd::AsRawFd;
    let (mut pid, mut len) = (0i32, 4u32);
    // SAFETY: `pid` and `len` outlive the call and are as long as it is told.
    let done = unsafe {
        libc::getsockopt(stream.as_raw_fd(), 0, libc::LOCAL_PEERPID, (&raw mut pid).cast(), &mut len)
    };
    assert_eq!(done, 0);
    pid as u32
}

#[cfg(target_os = "linux")]
fn peer_pid(stream: &UnixStream) -> u32 {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as u32;
    // SAFETY: `cred` and `len` outlive the call and are as long as it is told.
    let done = unsafe {
        let cred = (&raw mut cred).cast();
        libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, cred, &mut len)
    };
    assert_eq!(done, 0);
    cred.pid as u32
}

/// The project `demo`, with no board to read.
pub fn project() -> shelbi_core::Project {
    let mut project = shelbi_core::Project::from_yaml_str(
        "repo: /tmp/demo\nmachines:\n  - { name: local, kind: local, work_dir: /tmp/demo }\n\
         orchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\n",
    )
    .unwrap();
    project.name = "demo".into();
    project
}

/// A start in the project `demo`.
pub fn ask(device: &str) -> StartSim {
    StartSim { project: "demo".into(), machine: "local".into(), device: device.into(), ..Default::default() }
}

/// The same, by the worker in `workspace` on `task`.
pub fn ask_as(device: &str, workspace: &str, task: &str) -> StartSim {
    let by = JobStarter { workspace: workspace.into(), agent: Some("developer".into()), task: Some(task.into()) };
    StartSim { started_by: Some(by), ..ask(device) }
}

/// Start one and wait for it.
pub fn started(req: &StartSim) -> Simulator {
    let sim = sims::start(req).unwrap();
    sims::wait_until_ready(&sim.id, LONG).unwrap()
}

/// A client of one simulator.
pub struct Client {
    stream: UnixStream,
    buf: Vec<u8>,
}

impl Client {
    pub fn connect(sim: &Simulator) -> Client {
        let stream = UnixStream::connect(sim.paths().unwrap().sock()).unwrap();
        stream.set_read_timeout(Some(LONG)).unwrap();
        let mut client = Client { stream, buf: Vec::new() };
        client.say(ClientMessage::Hello { version: 1, client: "test".into() });
        client
    }

    pub fn say(&mut self, message: ClientMessage) {
        self.stream.write_all(&SimFrame::Client(message).encode().unwrap()).unwrap();
    }

    /// The next frame. `None` once the host has closed.
    pub fn next(&mut self) -> Option<SimFrame> {
        loop {
            if let Some((frame, taken)) = decode(&self.buf).unwrap() {
                self.buf.drain(..taken);
                return frame;
            }
            let mut more = [0; 64 * 1024];
            match self.stream.read(&mut more).expect("the host to say something") {
                0 => return None,
                n => self.buf.extend(&more[..n]),
            }
        }
    }

    /// The first frame `want` makes something of.
    pub fn until<T>(&mut self, mut want: impl FnMut(SimFrame) -> Option<T>) -> T {
        let until = Instant::now() + LONG;
        loop {
            assert!(Instant::now() < until, "waited too long for a frame");
            let frame = self.next().expect("the host to stay");
            if let Some(found) = want(frame) {
                return found;
            }
        }
    }

    pub fn status(&mut self, want: impl Fn(&SimStatus) -> bool) -> SimStatus {
        self.until(|frame| match frame {
            SimFrame::Host(HostMessage::Hello { status, .. } | HostMessage::Status { status }) if want(&status) => {
                Some(status)
            }
            _ => None,
        })
    }

    pub fn picture(&mut self) -> Picture {
        self.until(|frame| match frame {
            SimFrame::Picture(picture) => Some(picture),
            _ => None,
        })
    }

    /// Turn the device, and return the screen once it has turned: by the time
    /// that is done, or after it on a device too slow to be waited for.
    pub fn rotate(&mut self, to: SimOrientation) -> SimScreen {
        self.send(1, SimInput::Rotate { to });
        let mut screen = None;
        let mut done = false;
        self.until(|frame| {
            match frame {
                SimFrame::Host(HostMessage::Status { status }) => {
                    screen = status.screen.filter(|s| (s.width > s.height) == to.is_landscape());
                }
                SimFrame::Host(HostMessage::Done { seq: 1, .. }) => done = true,
                SimFrame::Host(HostMessage::Refused { error, .. }) => panic!("{error}"),
                _ => {}
            }
            screen.filter(|_| done)
        })
    }

    /// Send input without waiting for the answer.
    pub fn send(&mut self, seq: u64, input: SimInput) {
        self.say(ClientMessage::Input { seq, input });
    }

    pub fn answer(&mut self, want: u64) -> Result<(), String> {
        self.answer_skipped(want).map(|_| ())
    }

    /// The answer, with what a text left out.
    pub fn answer_skipped(&mut self, want: u64) -> Result<String, String> {
        self.until(|frame| match frame {
            SimFrame::Host(HostMessage::Done { seq, skipped }) if seq == want => Some(Ok(skipped)),
            SimFrame::Host(HostMessage::Refused { seq, error }) if seq == want => Some(Err(error)),
            _ => None,
        })
    }

    pub fn input(&mut self, input: SimInput) -> Result<(), String> {
        self.send(1, input);
        self.answer(1)
    }
}
