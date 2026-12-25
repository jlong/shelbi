//! A far Shelbi that can't open panes (`Plans/split-panes.md`, catalog row
//! 31): the split is refused with the reason, and the far side is asked
//! nothing it doesn't know.
//!
//! Two far sides: a relay that announces protocol v2 (older than the `pane`
//! service), and a current relay serving no `pane` service. Neither spawns
//! anything, so no session or Shelbi home is touched.

// Relays reach a far Shelbi over SSH, which a Windows hub refuses; and
// `uds_windows` has no `UnixStream::pair`.
#![cfg(unix)]

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use shelbi_app::panes::{LaunchKind, PaneId, PaneLaunch};
use shelbi_app::session::remote::{
    attach_pane_over, ensure_pane_over, pane_menu_over, probe_pane_over, RemotePaneError,
};
use shelbi_app::session::{ConnectFailure, GridSize};
use shelbi_app::source::remote::{ChannelLink, RelayLink};
use shelbi_client::{RelayChannel, RelayServices};
use shelbi_proto::{ProtoError, RelayFrame, RelayType};

fn id() -> PaneId {
    PaneId::parse("k3v7q2xa").unwrap()
}

fn shell_in_tmp() -> PaneLaunch {
    PaneLaunch { kind: LaunchKind::Shell, dir: PathBuf::from("/tmp") }
}

/// A relay that says it speaks protocol v2 and records the type of every
/// frame the client sends it. It answers `ListSessions` (empty), so a test
/// can use one as a barrier; it would answer anything about panes with an
/// `OpenError`, as a real v2 relay does, but it should never be asked.
fn v2_relay() -> (ChannelLink, Arc<Mutex<Vec<RelayType>>>) {
    let (near, mut far) = UnixStream::pair().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    std::thread::spawn(move || {
        far.write_all(&RelayFrame::Hello { version: 2 }.encode().unwrap()).unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            loop {
                match RelayFrame::decode(&buf) {
                    Ok((frame, used)) => {
                        buf.drain(..used);
                        recorded.lock().unwrap().push(frame.relay_type());
                        let answer = match frame {
                            RelayFrame::ListSessions => Some(RelayFrame::SessionList { sessions: vec![] }),
                            RelayFrame::OpenService { stream, .. } => Some(RelayFrame::OpenError {
                                stream,
                                error: "unknown relay service".into(),
                            }),
                            _ => None,
                        };
                        if let Some(answer) = answer {
                            let _ = far.write_all(&answer.encode().unwrap());
                        }
                    }
                    Err(ProtoError::Incomplete { .. }) => break,
                    Err(_) => return,
                }
            }
            match far.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
    });
    let near_read = near.try_clone().unwrap();
    let channel = RelayChannel::new(Box::new(near_read), Box::new(near)).unwrap();
    (ChannelLink::new("devbox", channel), seen)
}

/// A current relay with every service but `pane`.
fn relay_without_panes() -> ChannelLink {
    let (near, far) = UnixStream::pair().unwrap();
    let far_read = far.try_clone().unwrap();
    let root = std::env::temp_dir().join(format!("shb-rp-none-{}", std::process::id()));
    std::thread::spawn(move || {
        let _ = shelbi_client::serve_relay_with(Box::new(far_read), Box::new(far), &root, RelayServices::default());
    });
    let near_read = near.try_clone().unwrap();
    ChannelLink::new("devbox", RelayChannel::new(Box::new(near_read), Box::new(near)).unwrap())
}

fn assert_unsupported(error: RemotePaneError) {
    assert_eq!(error, RemotePaneError::Unsupported { host: "devbox".into() });
    assert_eq!(error.to_string(), "Shelbi on devbox is older and can't open panes");
    // A pane connecting says it and stops: it isn't something a retry
    // or a reconnect fixes.
    assert!(matches!(
        error.into_connect_failure(),
        ConnectFailure::Message(m) if m == "Shelbi on devbox is older and can't open panes"
    ));
}

#[test]
fn a_far_shelbi_without_panes_refuses_the_split() {
    // An older relay: refused from its hello alone.
    let (link, seen) = v2_relay();
    let size = GridSize::new(80, 24);
    assert_unsupported(ensure_pane_over(&link, "demo", &id(), &shell_in_tmp(), size).unwrap_err());
    assert_unsupported(pane_menu_over(&link, "demo").unwrap_err());
    assert_unsupported(probe_pane_over(&link, "demo", &id(), None).unwrap_err());
    match attach_pane_over(&link, "demo", &id(), None, false) {
        Err(ConnectFailure::Message(m)) => assert_eq!(m, "Shelbi on devbox is older and can't open panes"),
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("attached through a relay that has no panes"),
    }
    // The channel is still up, and the relay was never sent an
    // `OpenService` it would have to refuse.
    link.list_sessions().expect("the channel stays up");
    let seen = seen.lock().unwrap().clone();
    assert!(seen.contains(&RelayType::ListSessions), "{seen:?}");
    assert!(!seen.contains(&RelayType::OpenService), "the v2 relay was asked about panes: {seen:?}");

    // A current relay that doesn't serve panes refuses the same way.
    let link = relay_without_panes();
    assert_unsupported(ensure_pane_over(&link, "demo", &id(), &shell_in_tmp(), size).unwrap_err());
    assert_unsupported(pane_menu_over(&link, "demo").unwrap_err());
    assert!(link.is_reachable(), "a refused service leaves the channel up");
}
