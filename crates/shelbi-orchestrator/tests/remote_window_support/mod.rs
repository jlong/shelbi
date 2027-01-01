//! The fixture project the remote-window tests read, as the far machine has it.

use std::sync::Mutex;

use shelbi_app::settings::agents::fixture::Home;

pub const PROJECT: &str = "far-project";

/// This test binary's lock over `SHELBI_HOME` (one test, but the fixture
/// asks for a guard).
static ENV: Mutex<()> = Mutex::new(());

/// The project as both sources read it: the shared agents/workflows fixture
/// plus an error, a changelog entry, a keys.yaml with a section for the
/// project, and a few event-log lines.
pub fn fixture() -> Home {
    // The real hub's sockets must stay out of it: a read that probes the
    // daemon goes to the fixture home's own (absent) sockets instead.
    for var in ["SHELBI_HUB_SOCK", "SHELBI_CONTROL_SOCK", "SHELBI_HUB_ADDR"] {
        std::env::remove_var(var);
    }
    let lock = ENV.lock().unwrap_or_else(|p| p.into_inner());
    let home = Home::new("remote-source", PROJECT, lock);
    shelbi_state::append_error(PROJECT, "the board didn't refresh", Some("poller")).unwrap();
    shelbi_state::changelog::add_entry(
        PROJECT,
        shelbi_state::changelog::NewEntry {
            title: "Remote windows read over the relay".into(),
            date: "2026-11-02T10:00:00+00:00".parse().unwrap(),
            author: "orchestrator".into(),
            issues: vec!["t-1".into()],
            prs: Vec::new(),
            urls: Vec::new(),
            description: "Shipped.".into(),
        },
    )
    .unwrap();
    std::fs::write(
        home.root.join("keys.yaml"),
        format!("defaults:\n  global:\n    zen_toggle: alt-z\nprojects:\n  {PROJECT}:\n    kanban:\n      nav_up: [alt-y]\n"),
    )
    .unwrap();
    std::fs::write(
        home.root.join("events.log"),
        format!(
            "2026-11-02T10:00:00Z project={PROJECT} workspace=alpha task=t-1 -> working\n\
             2026-11-02T10:05:00Z project={PROJECT} workspace=alpha task=t-1 -> awaiting_input\n\
             2026-11-02T10:06:00Z project=other workspace=beta note=elsewhere\n"
        ),
    )
    .unwrap();
    // A tailnet, as a stand-in for `tailscale` prints it.
    let status = concat!(env!("CARGO_MANIFEST_DIR"), "/../shelbi-state/tests/fixtures/tailnet/running.json");
    let cli = home.root.join("tailscale");
    shelbi_state::test_support::write_executable(&cli, format!("#!/bin/sh\ncat '{status}'\n"));
    std::fs::write(home.root.join("config.yaml"), format!("tools:\n  tailscale: {}\n", cli.display())).unwrap();
    home
}
