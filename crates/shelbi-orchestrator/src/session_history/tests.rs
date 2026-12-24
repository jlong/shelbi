//! Every conversation here is made up. The rows have the shape the harnesses
//! write, with only the fields the reader looks at and a few it must ignore.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use serde_json::json;

use super::*;

const T0: &str = "2026-03-02T10:00:00Z";

pub(crate) fn at(minutes: i64) -> DateTime<Utc> {
    T0.parse::<DateTime<Utc>>().unwrap() + Duration::minutes(minutes)
}

pub(crate) fn stamp(minutes: i64) -> String {
    at(minutes).to_rfc3339()
}

pub(crate) fn prompt(task: &str) -> String {
    format!(
        "You are the `developer` agent for this Shelbi workspace. Follow these.\n\n\
         ===== BEGIN AGENT INSTRUCTIONS =====\nBe kind.\n===== END AGENT INSTRUCTIONS =====\n\n\
         Paint the shed.\n\n---\nYou are working on task `{task}` on branch `me/{task}`."
    )
}

pub(crate) fn jsonl(rows: &[Value]) -> String {
    rows.iter().map(|r| format!("{r}\n")).collect()
}

/// A workspace `alpha` on this machine, with the harnesses' homes in a temp dir.
pub(crate) struct Rig {
    pub(crate) dir: tempfile::TempDir,
    launches: Vec<Launch>,
    known: Vec<KnownId>,
    shared_folder: bool,
}

impl Rig {
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("work")).unwrap();
        Rig { dir, launches: Vec::new(), known: Vec::new(), shared_folder: false }
    }

    fn path(&self, rel: &str) -> String {
        self.dir.path().join(rel).to_string_lossy().into_owned()
    }

    fn work(&self) -> String {
        self.path("work")
    }

    pub(crate) fn launched(mut self, minutes: i64, runner: RunnerKind, task: &str) -> Self {
        self.launches.push(Launch { at: at(minutes), runner: Some(runner), task: Some(task.into()) });
        self
    }

    pub(crate) fn history(&self) -> SessionHistory {
        self.history_of(Agent::Workspace("alpha".into()))
    }

    fn history_of(&self, agent: Agent) -> SessionHistory {
        SessionHistory {
            agent,
            place: Place {
                files: Box::new(LocalFiles),
                homes: Homes { claude: self.path("claude"), codex: self.path("codex") },
                folder: self.work(),
                real_folder: self.work(),
                remote: false,
            },
            opencode: Box::new(FakeApi::default()),
            launches: self.launches.clone(),
            known: self.known.clone(),
            shared_folder: self.shared_folder,
        }
    }

    /// Save a Claude Code session, last written at `modified`.
    pub(crate) fn claude(&self, id: &str, modified: i64, text: &str) {
        let folder: String =
            self.work().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        write(&self.dir.path().join("claude/projects").join(folder).join(format!("{id}.jsonl")), modified, text.as_bytes());
    }

    pub(crate) fn codex(&self, id: &str, modified: i64, text: &str) {
        let file = format!("codex/sessions/2026/03/02/rollout-2026-03-02T10-00-00-{id}.jsonl");
        write(&self.dir.path().join(file), modified, text.as_bytes());
    }

    pub(crate) fn user(&self, minutes: i64, text: &str) -> Value {
        json!({"type": "user", "timestamp": stamp(minutes), "cwd": self.work(), "sessionId": "s",
               "message": {"role": "user", "content": text}})
    }
}

fn write(path: &Path, modified: i64, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(at(modified).into()).unwrap();
}

/// Every file below `dir`, with its bytes and its time.
fn tree(dir: &Path) -> Vec<(std::path::PathBuf, Vec<u8>, std::time::SystemTime)> {
    let mut out = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            if entry.path().is_dir() {
                dirs.push(entry.path());
            } else {
                let modified = entry.metadata().unwrap().modified().unwrap();
                out.push((entry.path(), std::fs::read(entry.path()).unwrap(), modified));
            }
        }
    }
    out.sort();
    out
}

pub(crate) fn said(minutes: i64, block: Value) -> Value {
    json!({"type": "assistant", "timestamp": stamp(minutes), "message": {"role": "assistant", "content": [block]}})
}

pub(crate) fn text(t: &str) -> Value {
    json!({"type": "text", "text": t})
}

const ALL: Range = Range { limit: 100, skip: 0, tool_output: false };

/// `role[:tool]: text` for each message.
fn lines(history: &History) -> Vec<String> {
    history
        .messages
        .iter()
        .map(|m| {
            let role = match m.role {
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            };
            match &m.tool {
                Some(tool) => format!("{role}:{tool}: {}", m.text),
                None => format!("{role}: {}", m.text),
            }
        })
        .collect()
}

fn latest_id(history: &SessionHistory) -> String {
    match history.latest() {
        Latest::One(session) => session.id,
        other => panic!("expected one session, got {other:?}"),
    }
}

fn ambiguous_ids(history: &SessionHistory) -> Vec<String> {
    match history.latest() {
        Latest::Ambiguous(sessions) => {
            let mut ids: Vec<String> = sessions.into_iter().map(|s| s.id).collect();
            ids.sort();
            ids
        }
        other => panic!("expected an ambiguous answer, got {other:?}"),
    }
}

// --- Claude Code -------------------------------------------------------------

#[test]
fn a_claude_session_reads_back_through_a_compaction_an_unknown_row_and_a_cut_line() {
    let rig = Rig::new().launched(0, RunnerKind::Claude, "shed");
    let rows = jsonl(&[
        json!({"type": "mode", "mode": "x"}),
        rig.user(0, &prompt("shed")),
        said(1, json!({"type": "thinking", "thinking": "hm"})),
        said(1, text("Which color?")),
        rig.user(2, "Red."),
        said(3, json!({"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "paint"}})),
        json!({"type": "user", "timestamp": stamp(3), "cwd": rig.work(), "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": [{"type": "text", "text": "painted"}]}]}}),
        // Typed while the turn ran.
        json!({"type": "attachment", "timestamp": stamp(4), "attachment":
            {"type": "queued_command", "commandMode": "prompt", "prompt": "And the door."}}),
        json!({"type": "attachment", "timestamp": stamp(4), "attachment":
            {"type": "queued_command", "commandMode": "task-notification", "prompt": "a job ended"}}),
        json!({"type": "system", "subtype": "compact_boundary", "timestamp": stamp(5)}),
        json!({"type": "user", "timestamp": stamp(5), "isCompactSummary": true, "message": {"content": "Summary: red."}}),
        json!({"type": "user", "timestamp": stamp(5), "isMeta": true, "message": {"content": "skill text"}}),
        json!({"type": "user", "timestamp": stamp(5), "isSidechain": true, "message": {"content": "sub-agent"}}),
        json!({"type": "user", "timestamp": stamp(5), "origin": {"kind": "peer"}, "message": {"content": "another agent"}}),
        json!({"type": "assistant", "timestamp": stamp(5), "isApiErrorMessage": true, "message": {"content": [text("limit reached")]}}),
        json!({"type": "from-the-future", "timestamp": stamp(6)}),
        said(7, text("Both are red.")),
    ]);
    rig.claude("aaaa", 7, &format!("{rows}{{\"type\":\"assistant\",\"mess"));

    let before = tree(rig.dir.path());
    let history = rig.history();
    let session = history.find("aa").unwrap();
    assert_eq!(session.task.as_deref(), Some("shed"));
    assert_eq!((session.started, session.last_active), (at(0), Some(at(7))));
    let read = history.read(&session, ALL).unwrap();
    assert_eq!(
        lines(&read)[1..],
        [
            "assistant: Which color?",
            "user: Red.",
            "tool:Bash: ",
            "user: And the door.",
            "assistant: Both are red.",
        ]
    );
    assert!(read.messages[0].text.starts_with("You are the `developer` agent"));
    assert_eq!(read.messages[2].time, Some(at(2)));
    assert_eq!((read.skipped, read.cut_short, read.earlier), (1, true, false));

    let read = history.read(&session, Range { limit: 2, skip: 1, tool_output: true }).unwrap();
    assert_eq!(lines(&read), ["tool:Bash: painted", "user: And the door."]);
    assert!(read.earlier);
    assert_eq!(tree(rig.dir.path()), before, "reading changed a file");
}

#[test]
fn the_users_own_session_in_the_folder_is_not_shelbis() {
    let rig = Rig::new().launched(0, RunnerKind::Claude, "shed");
    rig.claude("ours", 5, &jsonl(&[rig.user(0, &prompt("shed"))]));
    // Newer in every way.
    rig.claude("theirs", 9, &jsonl(&[rig.user(2, "What is Shelbi doing on task `shed`?")]));
    let history = rig.history();
    assert_eq!(latest_id(&history), "ours");
    let listing = history.list();
    assert_eq!((listing.sessions.len(), listing.others), (1, 1));
    assert!(history.find("theirs").is_err());
}

#[test]
fn another_folder_that_claude_names_the_same_is_left_out() {
    let rig = Rig::new().launched(0, RunnerKind::Claude, "shed");
    let mut row = rig.user(0, &prompt("shed"));
    row["cwd"] = json!("/somewhere/else");
    rig.claude("elsewhere", 5, &jsonl(&[row]));
    let listing = rig.history().list();
    assert_eq!((listing.sessions.len(), listing.others), (0, 0));
}

#[test]
fn two_sessions_that_fit_one_launch_are_ambiguous() {
    let rig = Rig::new().launched(0, RunnerKind::Claude, "shed");
    rig.claude("one", 5, &jsonl(&[rig.user(0, &prompt("shed"))]));
    rig.claude("two", 6, &jsonl(&[rig.user(1, &prompt("shed"))]));
    assert_eq!(ambiguous_ids(&rig.history()), ["one", "two"]);
}

#[test]
fn a_conversation_begun_by_clear_could_be_anyones() {
    let rig = Rig::new().launched(0, RunnerKind::Claude, "shed");
    rig.claude("before", 5, &jsonl(&[rig.user(0, &prompt("shed"))]));
    rig.claude(
        "after",
        9,
        &jsonl(&[
            json!({"type": "user", "timestamp": stamp(6), "cwd": rig.work(), "isMeta": true,
                   "message": {"content": "<local-command-caveat>x</local-command-caveat>"}}),
            rig.user(6, "<command-name>/clear</command-name>\n<command-message>clear</command-message>\n<command-args></command-args>"),
            rig.user(7, "Start over with the fence."),
        ]),
    );
    let history = rig.history();
    assert_eq!(ambiguous_ids(&history), ["after", "before"]);
    // Named, it can be read.
    let session = history.find("after").unwrap();
    assert!(session.after_clear);
    assert_eq!(lines(&history.read(&session, ALL).unwrap()), ["user: /clear", "user: Start over with the fence."]);
}

fn recorded(runner: RunnerKind, id: &str, task: &str) -> KnownId {
    KnownId { runner, id: id.into(), task: Some(task.into()), current: true }
}

#[test]
fn a_recorded_id_says_which_session_is_the_tasks() {
    let mut rig = Rig::new().launched(0, RunnerKind::Claude, "shed");
    // The user pasted Shelbi's prompt into a session of their own.
    rig.claude("one", 5, &jsonl(&[rig.user(0, &prompt("shed"))]));
    rig.claude("two", 6, &jsonl(&[rig.user(1, &prompt("shed"))]));
    // Recorded for the task, and nothing in it says so.
    rig.claude("three", 6, &jsonl(&[rig.user(1, "Hello.")]));
    assert_eq!(ambiguous_ids(&rig.history()), ["one", "two"]);
    rig.known.push(recorded(RunnerKind::Claude, "one", "shed"));
    assert_eq!(latest_id(&rig.history()), "one");
    rig.known[0].id = "three".into();
    let history = rig.history();
    assert_eq!(latest_id(&history), "three");
    assert_eq!(history.find("three").unwrap().task.as_deref(), Some("shed"));
    // Gone: another one that would fit isn't it.
    rig.known[0].id = "four".into();
    let Latest::None(why) = rig.history().latest() else { panic!("four isn't saved") };
    assert_eq!(why, "Shelbi found no saved conversation for session four.");
    // Recorded for another task, or on another machine: found as before.
    rig.known[0] = recorded(RunnerKind::Claude, "three", "fence");
    assert_eq!(ambiguous_ids(&rig.history()), ["one", "two"]);
    rig.known[0] = KnownId { current: false, ..recorded(RunnerKind::Claude, "one", "shed") };
    assert_eq!(ambiguous_ids(&rig.history()), ["one", "two"]);
}

#[test]
fn a_clear_since_the_id_was_recorded_leaves_it_ambiguous() {
    let mut rig = Rig::new().launched(0, RunnerKind::Claude, "shed");
    let clear = "<command-name>/clear</command-name>";
    rig.claude("before", 5, &jsonl(&[rig.user(0, &prompt("shed"))]));
    rig.claude("after", 9, &jsonl(&[rig.user(6, clear)]));
    rig.known.push(recorded(RunnerKind::Claude, "before", "shed"));
    assert_eq!(ambiguous_ids(&rig.history()), ["after", "before"]);
    // The next launch puts it down.
    rig.known[0].id = "after".into();
    let Latest::One(session) = rig.history().latest() else { panic!("its id is recorded") };
    assert_eq!((session.id.as_str(), session.task.as_deref(), session.after_clear), ("after", Some("shed"), false));
    // One cleared before the newest launch isn't what that launch ran.
    rig.known[0].id = "before".into();
    rig.claude("before", 40, &jsonl(&[rig.user(0, &prompt("shed"))]));
    assert_eq!(latest_id(&rig.launched(30, RunnerKind::Claude, "shed").history()), "before");
}

#[test]
fn a_relaunch_that_resumed_finds_the_earlier_session() {
    let rig = Rig::new()
        .launched(0, RunnerKind::Claude, "shed")
        .launched(30, RunnerKind::Claude, "fence")
        .launched(60, RunnerKind::Claude, "shed");
    rig.claude("shed-1", 70, &jsonl(&[rig.user(0, &prompt("shed"))]));
    rig.claude("fence-1", 59, &jsonl(&[rig.user(30, &prompt("fence"))]));
    assert_eq!(latest_id(&rig.history()), "shed-1");
}

#[test]
fn a_launch_with_no_session_yet_finds_none_rather_than_an_older_one() {
    let rig = Rig::new().launched(0, RunnerKind::Claude, "shed").launched(30, RunnerKind::Claude, "shed");
    rig.claude("shed-1", 20, &jsonl(&[rig.user(0, &prompt("shed"))]));
    assert!(matches!(rig.history().latest(), Latest::None(_)));
}

#[test]
fn in_a_shared_folder_the_launch_has_to_match_too() {
    let mut rig = Rig::new().launched(0, RunnerKind::Claude, "shed");
    rig.shared_folder = true;
    rig.claude("ours", 5, &jsonl(&[rig.user(0, &prompt("shed"))]));
    rig.claude("another-workspaces", 6, &jsonl(&[rig.user(1, &prompt("fence"))]));
    let history = rig.history();
    assert_eq!(history.list().sessions.len(), 1);
    assert_eq!(latest_id(&history), "ours");
}

#[test]
fn a_runner_without_an_adapter_is_named() {
    let rig = Rig::new().launched(0, RunnerKind::Claude, "shed").launched(30, RunnerKind::Grok, "shed");
    rig.claude("ours", 5, &jsonl(&[rig.user(0, &prompt("shed"))]));
    let history = rig.history();
    let listing = history.list();
    assert_eq!((listing.sessions.len(), listing.unsupported), (1, vec![RunnerKind::Grok]));
    let Latest::None(why) = history.latest() else { panic!("Grok has no adapter") };
    assert_eq!(why, "Shelbi can't read the sessions of Grok yet. It reads Claude Code, Codex and OpenCode.");
}

/// Counts what is read of a file.
struct Counting(Rc<RefCell<u64>>);

impl Files for Counting {
    fn list(&self, dir: &str, deep: bool, suffixes: &[&str]) -> Result<Vec<FileInfo>> {
        LocalFiles.list(dir, deep, suffixes)
    }
    fn folders(&self, dir: &str) -> Result<Vec<String>> {
        LocalFiles.folders(dir)
    }
    fn heads(&self, files: &[&FileInfo], len: u64) -> Result<Vec<Vec<u8>>> {
        let heads = LocalFiles.heads(files, len)?;
        *self.0.borrow_mut() += heads.iter().map(|h| h.len() as u64).sum::<u64>();
        Ok(heads)
    }
    fn read(&self, path: &str, offset: u64, len: u64) -> Result<Vec<u8>> {
        let bytes = LocalFiles.read(path, offset, len)?;
        *self.0.borrow_mut() += bytes.len() as u64;
        Ok(bytes)
    }
}

#[test]
fn the_end_of_a_very_large_session_is_read_without_the_rest() {
    let rig = Rig::new().launched(0, RunnerKind::Claude, "shed");
    let mut rows = jsonl(&[rig.user(0, &prompt("shed"))]);
    let filler = "x".repeat(8 * 1024);
    for i in 0..5_000 {
        rows.push_str(&format!("{}\n", said(1, text(&format!("{i} {filler}")))));
    }
    // One line bigger than the first piece read.
    rows.push_str(&format!("{}\n", said(2, text(&"y".repeat(400 * 1024)))));
    rows.push_str(&format!("{}\n", said(3, text("The end."))));
    let size = rows.len() as u64;
    rig.claude("big", 5, &rows);

    let read_bytes = Rc::new(RefCell::new(0));
    let mut history = rig.history();
    history.place.files = Box::new(Counting(read_bytes.clone()));
    let session = history.find("big").unwrap();
    let read = history.read(&session, Range { limit: 3, ..ALL }).unwrap();
    assert_eq!(read.messages[2].text, "The end.");
    assert_eq!(read.messages[1].text.len(), 400 * 1024);
    assert!(read.messages[0].text.starts_with("4999 "));
    assert!(read.earlier && read.skipped == 0 && !read.cut_short);
    let cost = *read_bytes.borrow();
    assert!(size > 40_000_000 && cost < 3_000_000, "read {cost} of {size} bytes");
}

// --- Codex -------------------------------------------------------------------

/// A thread id that began at `minutes`.
pub(crate) fn thread_id(minutes: i64, tail: &str) -> String {
    let hex = format!("{:012x}", at(minutes).timestamp_millis());
    format!("{}-{}-7000-8000-{tail:0>12}", &hex[..8], &hex[8..])
}

fn meta(minutes: i64, id: &str, cwd: &str, source: Value) -> Value {
    json!({"timestamp": stamp(minutes), "type": "session_meta", "payload": {
        "id": id, "timestamp": stamp(minutes), "cwd": cwd, "source": source,
        "base_instructions": {"text": "z".repeat(20_000)}}})
}

#[test]
fn most_rollouts_are_ruled_out_by_their_first_few_kilobytes() {
    let rig = Rig::new();
    // As Codex orders the keys. `json!` sorts them, which puts the folder past
    // the part that is read.
    let row = |cwd: &str| {
        let filler = "z".repeat(20_000);
        format!(r#"{{"type":"session_meta","payload":{{"id":"x","cwd":{},"base_instructions":"{filler}"}}}}"#, json!(cwd))
    };
    rig.codex(&thread_id(0, "1"), 0, &row("/here"));
    rig.codex(&thread_id(1, "2"), 0, &row("/there"));
    rig.codex(&thread_id(2, "3"), 0, &jsonl(&[meta(2, "x", "/there", json!("cli"))]));
    let packed = ruzstd::encoding::compress_to_vec(row("/there").as_bytes(), ruzstd::encoding::CompressionLevel::Fastest);
    let file = format!("codex/archived_sessions/rollout-2026-03-02T10-00-00-{}.jsonl.zst", thread_id(3, "4"));
    write(&rig.dir.path().join(file), 0, &packed);
    let found = codex::rollouts(&LocalFiles, &rig.path("codex")).unwrap();
    let infos: Vec<&FileInfo> = found.iter().map(|(_, _, info)| info).collect();
    // Newest first.
    assert_eq!(codex::maybe_in_folder(&LocalFiles, &infos, |cwd| cwd == "/here").unwrap(), [false, true, false, true]);
}

fn event(minutes: i64, payload: Value) -> Value {
    json!({"timestamp": stamp(minutes), "type": "event_msg", "payload": payload})
}

fn item(minutes: i64, payload: Value) -> Value {
    json!({"timestamp": stamp(minutes), "type": "response_item", "payload": payload})
}

pub(crate) fn codex_rows(rig: &Rig, id: &str, first: &str) -> Vec<Value> {
    vec![
        meta(0, id, &rig.work(), json!("cli")),
        item(0, json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "<environment_context>"}]})),
        event(0, json!({"type": "user_message", "message": first})),
        item(1, json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Which color?"}]})),
        event(1, json!({"type": "agent_message", "message": "Which color?"})),
        // The newer form of a user message.
        event(2, json!({"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": "Red."}]}})),
        item(3, json!({"type": "function_call", "name": "exec", "call_id": "c1", "arguments": "{}"})),
        item(3, json!({"type": "function_call_output", "call_id": "c1", "output": "painted"})),
        item(3, json!({"type": "custom_tool_call", "namespace": "shop", "name": "buy", "call_id": "c2", "input": ""})),
        item(3, json!({"type": "custom_tool_call_output", "call_id": "c2", "output": [{"type": "input_text", "text": "bought"}]})),
        json!({"timestamp": stamp(4), "type": "compacted", "payload": {"message": "Summary: red."}}),
        event(4, json!({"type": "context_compacted"})),
        event(5, json!({"type": "from_the_future"})),
        item(6, json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Done."}]})),
    ]
}

const CODEX_LINES: [&str; 5] =
    ["assistant: Which color?", "user: Red.", "tool:exec: painted", "tool:shop.buy: bought", "assistant: Done."];

#[test]
fn a_codex_session_reads_back_through_a_compaction_an_unknown_row_and_a_cut_line() {
    let rig = Rig::new().launched(0, RunnerKind::Codex, "shed");
    let id = thread_id(0, "1");
    let rows = jsonl(&codex_rows(&rig, &id, &prompt("shed")));
    rig.codex(&id, 6, &format!("{rows}{{\"timestamp\":\"2026-03-0"));
    // The user's own, and a sub-agent's thread.
    let own = thread_id(2, "2");
    rig.codex(&own, 9, &jsonl(&[meta(2, &own, &rig.work(), json!("cli")), event(2, json!({"type": "user_message", "message": "hi"}))]));
    let sub = thread_id(3, "3");
    rig.codex(&sub, 9, &jsonl(&[
        meta(3, &sub, &rig.work(), json!({"subagent": "review"})),
        event(3, json!({"type": "user_message", "message": prompt("shed")})),
    ]));

    let before = tree(rig.dir.path());
    let history = rig.history();
    let listing = history.list();
    assert_eq!((listing.sessions.len(), listing.others), (1, 1), "{listing:?}");
    assert_eq!(latest_id(&history), id);
    let read = history.read(&listing.sessions[0], Range { tool_output: true, ..ALL }).unwrap();
    assert_eq!(lines(&read)[1..], CODEX_LINES);
    assert_eq!((read.skipped, read.cut_short), (1, true));
    assert_eq!(tree(rig.dir.path()), before, "reading changed a file");
}

#[test]
fn a_compressed_codex_session_reads_the_same() {
    let rig = Rig::new().launched(0, RunnerKind::Codex, "shed");
    let id = thread_id(0, "1");
    let rows = jsonl(&codex_rows(&rig, &id, &prompt("shed")));
    let packed = ruzstd::encoding::compress_to_vec(rows.as_bytes(), ruzstd::encoding::CompressionLevel::Fastest);
    let file = format!("codex/sessions/2026/03/02/rollout-2026-03-02T10-00-00-{id}.jsonl.zst");
    write(&rig.dir.path().join(file), 6, &packed);
    let history = rig.history();
    let session = history.find(&id).unwrap();
    let read = history.read(&session, Range { tool_output: true, ..ALL }).unwrap();
    assert_eq!(lines(&read)[1..], CODEX_LINES);
    assert_eq!((read.skipped, read.cut_short, read.earlier), (1, false, false));
    let read = history.read(&session, Range { limit: 2, skip: 1, tool_output: false }).unwrap();
    assert_eq!(lines(&read), ["tool:exec: ", "tool:shop.buy: "]);
    assert!(read.earlier);
}

#[test]
fn the_orchestrators_thread_is_found_by_the_id_shelbi_saved() {
    let mut rig = Rig::new();
    rig.launches.push(Launch { at: at(0), runner: Some(RunnerKind::Codex), task: None });
    let boot = "Run the \"Bootstrap on session start\" sequence from your instructions now, then wait.";
    let ids = [thread_id(1, "1"), thread_id(2, "2")];
    for id in &ids {
        rig.codex(id, 6, &jsonl(&codex_rows(&rig, id, boot)));
    }
    // By the prompt and the time alone, either could be it.
    assert_eq!(ambiguous_ids(&rig.history_of(Agent::Orchestrator)), ids);
    rig.known.push(KnownId { runner: RunnerKind::Codex, id: ids[0].clone(), task: None, current: true });
    assert_eq!(latest_id(&rig.history_of(Agent::Orchestrator)), ids[0]);
}

// --- OpenCode ----------------------------------------------------------------

/// Answers like `opencode api`: the newest messages first, two to a page.
#[derive(Default)]
struct FakeApi {
    sessions: Vec<Value>,
    /// Newest first.
    messages: Vec<Value>,
}

impl opencode::Api for FakeApi {
    fn call(&self, args: &[String]) -> Result<Option<Value>> {
        let param = |key: &str| args.iter().find_map(|a| a.strip_prefix(key)?.strip_prefix('='));
        match args[0].as_str() {
            "session.list" => Ok(Some(json!({"data": self.sessions}))),
            "session.message.list" => {
                assert!(param("cursor").is_none() || param("order").is_none(), "OpenCode refuses both");
                let from: usize = param("cursor").map_or(0, |c| c.parse().unwrap());
                let page: Vec<&Value> = self.messages.iter().skip(from).take(2).collect();
                let next = (from + 2 < self.messages.len()).then(|| (from + 2).to_string());
                Ok(Some(json!({"data": page, "cursor": {"next": next}})))
            }
            other => panic!("unexpected call {other}"),
        }
    }
}

#[test]
fn an_opencode_session_reads_back_through_a_compaction_and_an_unknown_part() {
    let mut rig = Rig::new().launched(0, RunnerKind::OpenCode, "shed");
    for (id, task) in [("ses_shelbi1", "shed"), ("ses_shelbi0", "fence")] {
        rig.known.push(KnownId { runner: RunnerKind::OpenCode, id: id.into(), task: Some(task.into()), current: true });
    }
    let millis = |minutes: i64| at(minutes).timestamp_millis();
    let session = |id: &str| json!({"id": id, "location": {"directory": rig.work()},
                                    "time": {"created": millis(0), "updated": millis(7)}});
    let mut messages = vec![
        json!({"type": "user", "time": {"created": millis(0)}, "text": prompt("shed")}),
        json!({"type": "assistant", "time": {"created": millis(1)}, "content": [
            {"type": "reasoning", "text": "hm"}, {"type": "text", "text": "Which color?"}]}),
        json!({"type": "user", "time": {"created": millis(2)}, "text": "Red."}),
        json!({"type": "assistant", "time": {"created": millis(3)}, "content": [
            {"type": "tool", "id": "c1", "name": "bash", "state": {"status": "completed", "content": [{"type": "text", "text": "painted"}]}},
            {"type": "from-the-future"}]}),
        json!({"type": "compaction", "time": {"created": millis(4)}, "summary": "red"}),
        json!({"type": "synthetic", "time": {"created": millis(5)}, "text": "harness text"}),
        json!({"type": "assistant", "time": {"created": millis(6)}, "content": [{"type": "text", "text": "Done."}]}),
    ];
    messages.reverse();
    let mut history = rig.history();
    history.opencode = Box::new(FakeApi { sessions: vec![session("ses_shelbi1"), session("ses_theirs")], messages });

    assert_eq!(history.list().sessions.len(), 1);
    let Latest::One(found) = history.latest() else { panic!("Shelbi named it") };
    assert_eq!((found.id.as_str(), found.task.as_deref()), ("ses_shelbi1", Some("shed")));
    assert_eq!((found.started, found.last_active), (at(0), Some(at(7))));
    let read = history.read(&found, Range { tool_output: true, ..ALL }).unwrap();
    assert_eq!(
        lines(&read)[1..],
        ["assistant: Which color?", "user: Red.", "tool:bash: painted", "assistant: Done."]
    );
    assert_eq!((read.skipped, read.earlier), (1, false));
    let read = history.read(&found, Range { limit: 1, ..ALL }).unwrap();
    assert_eq!(lines(&read), ["assistant: Done."]);
    assert!(read.earlier);
}

// --- what Shelbi knows -------------------------------------------------------

fn project(yaml_tail: &str) -> Project {
    let yaml = format!(
        "name: demo\nrepo: /w\ndefault_branch: main\norchestrator:\n  runner: claude\n\
         agent_runners:\n  claude:\n    command: claude\n    flags: []\n{yaml_tail}\
         machines:\n  - {{ name: here, kind: local, work_dir: /w }}\n\
         workspaces:\n  - {{ name: alpha, machine: here, runner: claude }}\n"
    );
    let mut project: Project = yaml_serde::from_str(&yaml).unwrap();
    project.name = "demo".into();
    project
}

#[test]
fn launches_come_from_the_event_log() {
    let project = project("  wrapped:\n    command: /opt/my codex\n    integration: codex\n    flags: []\n");
    let log = format!(
        "{t} dispatch project=demo task=shed workspace=alpha status=accepted detail=x\n\
         {t} dispatch project=demo task=shed workspace=alpha status=message-channel detail=mode=hook_runner=claude\n\
         {t} dispatch project=other task=shed workspace=alpha status=message-channel detail=mode=hook_runner=claude\n\
         {t} dispatch project=demo task=fence workspace=beta status=message-channel detail=mode=hook_runner=claude\n\
         {t} dispatch project=demo task=fence workspace=alpha status=message-channel detail=mode=poll_runner=my_codex\n\
         not a line\n",
        t = stamp(0)
    );
    let launches = worker_launches(&project, "alpha", &log);
    let launch = |runner, task: &str| Launch { at: at(0), runner: Some(runner), task: Some(task.into()) };
    assert_eq!(launches, [launch(RunnerKind::Claude, "shed"), launch(RunnerKind::Codex, "fence")]);
}

#[test]
fn a_startup_prompt_is_told_from_what_a_user_types() {
    assert_eq!(worker_prompt(&prompt("shed")), Some(Some("shed".into())));
    assert_eq!(
        worker_prompt("**Resumed.** You are being resumed on task `shed` after a restart."),
        Some(Some("shed".into()))
    );
    // The issue's text quotes another prompt: Shelbi's own line is the last.
    let quoting = prompt("shed").replace("Paint the shed.", "\nYou are working on task `other` on branch `x`.");
    assert_eq!(worker_prompt(&quoting), Some(Some("shed".into())));
    assert_eq!(worker_prompt("Are you working on task `shed`?"), None);
    assert!(!orchestrator_prompt("Run the tests now"));
}

/// The phrases above are the ones the launcher writes.
#[test]
fn the_launchers_prompts_are_recognized() {
    let src = include_str!("../workspace.rs");
    for phrase in [
        "You are working on task `{task_id}`",
        "You are running as a review gate for task `{task_id}`",
        "**Resumed.** You are being resumed on task `{task_id}`",
        "===== BEGIN AGENT INSTRUCTIONS =====",
        "` agent for this Shelbi workspace. ",
    ] {
        assert!(src.contains(phrase), "the launcher no longer writes {phrase:?}");
    }
    assert!(include_str!("../lib.rs").contains(r#"Run the \"Bootstrap on session start\" sequence from your instructions now"#));
}

#[test]
fn opening_a_history_reads_shelbis_records() {
    let _home = crate::test_lock::isolated_home();
    let dir = shelbi_state::project_dir("demo").unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let thread = |id: &str| {
        json!({"version": 1, "project": "demo", "thread_id": id, "bootstrap_generation": 1}).to_string()
    };
    std::fs::write(dir.join("codex-thread.json"), thread("t3")).unwrap();
    std::fs::write(dir.join("codex-thread.json.archived-100"), thread("t1")).unwrap();
    std::fs::write(dir.join("codex-thread.json.archived-200"), thread("t2")).unwrap();
    assert_eq!(crate::wake::codex_thread_ids("demo").unwrap(), ["t3", "t2", "t1"]);

    // As an earlier release wrote it.
    let ledger = "current: shed\ntasks:\n  shed:\n    generation: 1\n    id: ses_recorded\n    command: /opt/opencode\n";
    let path = shelbi_state::agent_sessions_path("demo", "alpha").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path.with_file_name("opencode-sessions.yaml"), ledger).unwrap();
    let place = || Place {
        files: Box::new(LocalFiles),
        homes: Homes::new("/nowhere", "", ""),
        folder: "/w".into(),
        real_folder: "/w".into(),
        remote: false,
    };
    let open = |agent| SessionHistory::at(&project(""), agent, place()).unwrap();
    let alpha = || open(Agent::Workspace("alpha".into()));
    let first = shelbi_core::opencode_session_id("demo", "alpha", "shed", 0);
    let earlier = KnownId { current: false, ..recorded(RunnerKind::OpenCode, &first, "shed") };
    let opencode = [earlier, recorded(RunnerKind::OpenCode, "ses_recorded", "shed")];
    assert_eq!(alpha().known, opencode);
    assert_eq!(alpha().launches, []);

    // Its next launches are on other runners.
    let launch = |task, runner, machine| {
        let cwd = Path::new("/w");
        let launch = shelbi_state::SessionLaunch { runner, command: "x", machine, cwd, resume: None, mint: runner == RunnerKind::Claude };
        shelbi_state::begin_agent_session("demo", "alpha", task, &launch).unwrap().id().map(str::to_string)
    };
    let minted = launch("shed", RunnerKind::Claude, "here").unwrap();
    let far = launch("fence", RunnerKind::Claude, "elsewhere").unwrap();
    launch("gate", RunnerKind::Codex, "here");
    let history = alpha();
    let mut known = vec![
        KnownId { current: false, ..recorded(RunnerKind::Claude, &far, "fence") },
        recorded(RunnerKind::Claude, &minted, "shed"),
    ];
    known.extend(opencode);
    // Codex hasn't said what it calls the last one.
    assert_eq!(history.known, known);
    // The event log has nothing, so the launch is the ledger's.
    let [last] = &history.launches[..] else { panic!("{:?}", history.launches) };
    assert_eq!((last.runner, last.task.as_deref()), (Some(RunnerKind::Codex), Some("gate")));

    let id = shelbi_state::begin_orchestrator_session("demo", RunnerKind::Claude, None).unwrap();
    let history = open(Agent::Orchestrator);
    assert!(history.known.contains(&KnownId { runner: RunnerKind::Claude, id, task: None, current: true }));
    let [last] = &history.launches[..] else { panic!("{:?}", history.launches) };
    assert_eq!((last.runner, last.task.as_deref()), (Some(RunnerKind::Claude), None));

    // A test that forgets to say where the harnesses' files are must not read
    // the developer's own.
    assert!(Homes::local().is_err());
}

#[test]
fn a_harness_home_can_be_moved() {
    assert_eq!(Homes::new("/h", "", "/data/codex/"), Homes { claude: "/h/.claude".into(), codex: "/data/codex".into() });
}
