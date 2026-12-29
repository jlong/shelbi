//! What the workspace poll loops do about a machine Tailscale says is offline:
//! leave it alone, and pick it up again once, as soon as it's back.
//!
//! Without Tailscale, and for a machine that isn't on the tailnet, [`look`]
//! always says [`Reach::AsUsual`].

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use chrono::Utc;
use shelbi_core::Host;
use shelbi_state::tailnet::{self, MachineState, PeerState, TailnetReader};

use crate::remote_session;

/// What a poll loop does with a workspace's machine this time round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach {
    /// Poll it, and check its forward when that's due.
    AsUsual,
    /// Offline, with nothing connected to it: there is nothing to ask, and
    /// each question would wait out an SSH timeout. What was known about its
    /// workspaces stays.
    Offline,
    /// Tailscale says it's offline, over a connection that is still up. The
    /// connection says which is right, so keep asking. Leave the forward
    /// alone: it could only be broken by a check that times out.
    Doubtful,
    /// It was offline and is back. Check its forward now, then poll it.
    Back,
}

#[derive(Default)]
struct Watch {
    tailnet: TailnetReader,
    /// The machines found offline, and since when. One whose state has since
    /// become unknown (Tailscale stopped, or this computer went offline) is
    /// still here: it hasn't come back yet.
    offline: HashMap<String, Instant>,
}

/// Look at `host` before polling a workspace on it. [`Reach::Back`] is said
/// once for each return, whichever workspace's loop asks first, and by then the
/// relay that went down with the machine is gone, and the wait before the next
/// forward check with it.
pub(crate) fn look(host: &Host) -> Reach {
    // One for the process: its poll loops share the relays and the forward
    // checks. Held throughout, so no loop acts on an older reading than
    // another's.
    static WATCH: LazyLock<Mutex<Watch>> = LazyLock::new(Mutex::default);
    let Host::Ssh { host: name } = host else {
        return Reach::AsUsual;
    };
    let mut watch = WATCH.lock().unwrap_or_else(|p| p.into_inner());
    let file = watch.tailnet.read();
    let state = tailnet::machine_state(file.as_deref(), name, None, Utc::now());
    if matches!(state, MachineState::Offline(_)) {
        watch.offline.entry(name.clone()).or_insert_with(Instant::now);
        return if remote_session::relay_cached(host) { Reach::Doubtful } else { Reach::Offline };
    }
    let says_online = file.and_then(|f| Some(f.hosts.get(name)?.tailscale == PeerState::Online));
    if state != MachineState::Reachable && says_online != Some(true) {
        return Reach::AsUsual;
    }
    let Some(since) = watch.offline.remove(name) else {
        return Reach::AsUsual;
    };
    remote_session::drop_relay_silent_for(host, since.elapsed());
    remote_session::retry_relay_now(host);
    shelbi_ssh::forget_forward_check(host);
    Reach::Back
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_session::{set_test_seam, RelayHandle, RemoteSsh};
    use shelbi_ssh::failure::ConnectionFailure;
    use shelbi_core::platform::ipc::UnixStream;
    use std::sync::Arc;

    /// A machine whose relays stay open and never say a word, as one does whose
    /// connection went down without either end noticing.
    struct SilentSeam(Mutex<Vec<UnixStream>>);

    impl RemoteSsh for SilentSeam {
        fn launch(&self, _: &Host, _: &str, _: &shelbi_session::SpawnSpec) -> shelbi_core::Result<()> {
            unreachable!("nothing is launched here")
        }
        fn open_relay(&self, _: &Host, _: &str) -> Result<RelayHandle, ConnectionFailure> {
            let (hub, far) = UnixStream::pair().unwrap();
            self.0.lock().unwrap().push(far);
            let channel = shelbi_client::RelayChannel::new(Box::new(hub.try_clone().unwrap()), Box::new(hub)).unwrap();
            Ok(RelayHandle::new(channel, Box::new(())))
        }
    }

    fn tailscale_says(host: &str, state: &str) {
        let known = serde_json::json!({ "tailscale": state });
        shelbi_state::test_support::write_tailnet_file(&shelbi_state::shelbi_home().unwrap(), 1, host, known);
    }

    #[test]
    fn a_machine_comes_back_once() {
        let _home = crate::test_lock::isolated_home();
        let host = Host::Ssh { host: "watched-once".into() };
        let reach = |state: &str| {
            tailscale_says("watched-once", state);
            look(&host)
        };
        assert_eq!(look(&host), Reach::AsUsual, "no Tailscale here");
        assert_eq!(reach("online"), Reach::AsUsual, "it was never gone");
        for _ in 0..2 {
            assert_eq!(reach("offline"), Reach::Offline);
            // Tailscale stopped for a while: not back, so nothing is spent yet.
            assert_eq!(reach("unknown"), Reach::AsUsual);
            assert_eq!(reach("online"), Reach::Back);
            // Every other workspace on it, and every later poll.
            assert_eq!(reach("online"), Reach::AsUsual);
        }
        assert_eq!(look(&Host::Local), Reach::AsUsual);
    }

    #[test]
    fn a_relay_that_went_down_with_its_machine_is_dropped_on_its_return() {
        let _home = crate::test_lock::isolated_home();
        set_test_seam(Some(Arc::new(SilentSeam(Mutex::default()))));
        let host = Host::Ssh { host: "watched-relay".into() };
        remote_session::open_for_test(&host);

        tailscale_says("watched-relay", "offline");
        assert_eq!(look(&host), Reach::Doubtful, "it hasn't been given up on yet");
        tailscale_says("watched-relay", "online");
        assert_eq!(look(&host), Reach::Back);
        assert!(!remote_session::relay_cached(&host));

        // One that has been heard from since is a working connection.
        tailscale_says("watched-relay", "offline");
        assert_eq!(look(&host), Reach::Offline);
        std::thread::sleep(std::time::Duration::from_millis(20));
        remote_session::open_for_test(&host);
        tailscale_says("watched-relay", "online");
        assert_eq!(look(&host), Reach::Back);
        assert!(remote_session::relay_cached(&host));
        set_test_seam(None);
    }
}
