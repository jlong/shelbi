//! A worker's simulator ends with its issue, on a real board with real hosts.

mod common;

use common::{ask_as, started, Client, Machine};
use shelbi_core::Column;
use shelbi_orchestrator::simulators::{self as sims, SimTickState};
use shelbi_proto::sim::{SimInput, SimPhase};

const PROJECT: &str = "repo: /tmp/demo\ndefault_branch: main\n\
    machines:\n  - { name: local, kind: local, work_dir: /tmp/demo }\n\
    orchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\n\
    workspaces:\n  - { name: alpha, machine: local, runner: claude }\n";

/// A project with `task` under way in `alpha`.
struct Board(SimTickState);

impl Board {
    fn new(m: &Machine, task: &str) -> Board {
        let project = m.home.join("projects/demo");
        std::fs::create_dir_all(project.join("tasks")).unwrap();
        std::fs::write(m.home.join("projects/demo.yaml"), format!("name: demo\n{PROJECT}")).unwrap();
        let issue = format!(
            "---\nid: {task}\ntitle: {task}\ncolumn: in_progress\npriority: 0\nassigned_to: alpha\n\
             created_at: 2026-12-01T00:00:00Z\nupdated_at: 2026-12-01T00:00:00Z\n---\n"
        );
        std::fs::write(project.join(format!("tasks/{task}.md")), issue).unwrap();
        Board(SimTickState::default())
    }

    fn move_to(&self, task: &str, column: Column) {
        shelbi_state::move_task("demo", task, column).unwrap().unwrap();
    }

    /// What the hub does every few seconds, a few times over.
    fn ticks(&mut self) {
        let project = shelbi_state::load_project("demo").unwrap();
        for _ in 0..3 {
            sims::tick(&project, &mut self.0);
        }
    }
}

#[test]
fn a_simulator_stays_through_review_and_ends_when_the_issue_is_accepted_or_sent_back() {
    for next in [Column::done(), Column::in_progress()] {
        let m = Machine::new(1);
        let mut board = Board::new(&m, "fix-login");
        let sim = started(&ask_as("iPhone 17", "alpha", "fix-login"));
        board.ticks();
        assert!(!sims::find(&sim.id).unwrap().stopping, "its issue is under way");

        board.move_to("fix-login", Column::review());
        board.ticks();
        let kept = sims::find(&sim.id).unwrap();
        assert!(kept.in_review && !kept.stopping);
        let mut client = Client::connect(&sim);
        client.status(|s| s.phase == SimPhase::Running);
        client.input(SimInput::Tap { x: 1.0, y: 1.0 }).unwrap();

        board.move_to("fix-login", next);
        board.ticks();
        m.wait_gone(&sim.id);
        assert_eq!(m.devices(), [("iPhone 17".into(), false)]);
    }
}

#[test]
fn a_simulator_ends_when_its_issue_leaves_the_workspace_some_other_way() {
    for leave in ["back to the board", "to another workspace", "deleted"] {
        let m = Machine::new(1);
        let mut board = Board::new(&m, "fix-login");
        let sim = started(&ask_as("iPhone 17", "alpha", "fix-login"));
        let file = m.home.join("projects/demo/tasks/fix-login.md");
        match leave {
            "back to the board" => board.move_to("fix-login", Column::todo()),
            "to another workspace" => {
                let text = std::fs::read_to_string(&file).unwrap();
                std::fs::write(&file, text.replace("assigned_to: alpha", "assigned_to: bravo")).unwrap();
            }
            _ => std::fs::remove_file(&file).unwrap(),
        }
        board.ticks();
        assert!(sims::find(&sim.id).is_err() || sims::find(&sim.id).unwrap().stopping, "{leave}");
        m.wait_gone(&sim.id);
    }
}

/// Nothing is ended on the word of a board that can't be read, nor one a person
/// or the orchestrator started because of some issue.
#[test]
fn a_simulator_that_is_nobodys_issue_stays() {
    let m = Machine::new(2);
    let mut board = Board::new(&m, "fix-login");
    let by_hand = started(&common::ask("iPhone 17"));
    let other = started(&sims::StartSim { project: "other".into(), ..ask_as("iPhone 17", "alpha", "gone") });
    board.move_to("fix-login", Column::done());
    board.ticks();
    for sim in [by_hand, other] {
        assert!(!sims::find(&sim.id).unwrap().stopping, "{sim:?}");
    }
}
