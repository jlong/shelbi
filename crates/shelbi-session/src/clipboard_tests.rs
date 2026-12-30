use super::*;
use shelbi_proto::{capability, AnyFrame};

// ---- OSC 52 ----

fn copied(text: &str) -> Osc52 {
    Osc52::Copy(ClipboardText::new(text))
}

/// `chunks` through one filter: what is left, and what was found.
fn filtered(chunks: &[&[u8]]) -> (Vec<u8>, Vec<Osc52>) {
    let (mut filter, mut out, mut found) = (Osc52Filter::default(), Vec::new(), Vec::new());
    for chunk in chunks {
        out.extend_from_slice(&filter.push(chunk, &mut found));
    }
    out.extend_from_slice(filter.flush());
    (out, found)
}

#[test]
fn a_copy_is_taken_out_however_the_reads_split_it() {
    // "héllo\n🦀", ended by a BEL and by an ST.
    for end in ["\x07", "\x1b\\"] {
        let stream = format!("a\x1b[31mb\x1b]52;c;aMOpbGxvCvCfpoA={end}c\x1b]0;title\x07d");
        for size in 1..=stream.len() {
            let chunks: Vec<&[u8]> = stream.as_bytes().chunks(size).collect();
            let (out, found) = filtered(&chunks);
            assert_eq!(String::from_utf8(out).unwrap(), "a\x1b[31mb\x1b\\c\x1b]0;title\x07d", "{size}");
            assert_eq!(found, [copied("héllo\n🦀")], "{size}");
        }
    }
}

#[test]
fn other_output_passes_through_untouched() {
    for stream in [
        &b"plain text"[..],
        b"\x1b]5;0\x07\x1b]522;x\x07\x1b]52\x07",
        b"\x1b\x1b[0m\x1b",
        b"ends in one \x1b]52",
    ] {
        for size in 1..=stream.len() {
            let chunks: Vec<&[u8]> = stream.chunks(size).collect();
            assert_eq!(filtered(&chunks), (stream.to_vec(), vec![]), "{size}");
        }
    }
}

#[test]
fn one_cut_short_by_another_sequence_or_cancelled_doesnt_eat_it() {
    let (out, found) = filtered(&[b"\x1b]52;c;Zm9v\x1b[1mbold"]);
    assert_eq!((out.as_slice(), found), (&b"\x1b\\\x1b[1mbold"[..], vec![copied("foo")]));
    let (out, found) = filtered(&[b"\x1b]52;c;Zm9v\x1b\x1b]52;c;YmFy\x07x"]);
    assert_eq!((out.as_slice(), found), (&b"\x1b\\\x1b\x1b\\x"[..], vec![copied("foo"), copied("bar")]));
    assert_eq!(filtered(&[b"\x1b]52;c;Zm9v\x18x"]), (b"\x1b\\x".to_vec(), vec![]));
}

#[test]
fn only_the_clipboard_is_written_and_only_with_text() {
    let found = |body: &str| filtered(&[format!("\x1b]52;{body}\x07").as_bytes()]).1;
    assert_eq!(found(";Zm9v"), [copied("foo")], "none named");
    assert_eq!(found("pc;Zm8"), [copied("fo")], "unpadded");
    for body in ["p;Zm9v", "c;", "c;!", "c;Zm9vY", "c;/w==", "Zm9v"] {
        assert_eq!(found(body), [], "{body}");
    }
}

#[test]
fn a_query_is_answered_with_nothing_the_program_chose() {
    let (_, found) = filtered(&[b"\x1b]52;c\nrm;?\x07"]);
    assert_eq!(found, [Osc52::Query("c".into())]);
    assert_eq!(empty_answer("c"), b"\x1b]52;c;\x1b\\");
}

#[test]
fn a_copy_over_the_limit_is_dropped_and_said() {
    let body = "QUFB".repeat(MAX_CLIPBOARD_BYTES / 3 + 10);
    let (out, found) = filtered(&[b"\x1b]52;c;", body.as_bytes(), b"\x07after"]);
    assert_eq!((out.as_slice(), found), (&b"\x1b\\after"[..], vec![Osc52::TooLarge]));
}

// ---- the desk ----

struct Room {
    desk: Desk,
    clients: ClientRegistry,
}

impl Room {
    fn new() -> Self {
        Self { desk: Desk::default(), clients: ClientRegistry::default() }
    }

    fn join(&self, id: u64, caps: &[&str], attached: bool) -> Arc<ClientChannel> {
        let ch = Arc::new(ClientChannel::new(id, None));
        ch.set_caps(&caps.iter().map(|c| c.to_string()).collect::<Vec<_>>());
        ch.mark_attached(attached);
        self.clients.register(ch.clone());
        ch
    }

    fn viewer(&self, id: u64) -> Arc<ClientChannel> {
        self.join(id, capability::VIEWER, true)
    }

    fn program(&self, id: u64) -> Arc<ClientChannel> {
        self.join(id, capability::ALL, false)
    }

    fn ask(&self, from: &Arc<ClientChannel>, op: ClipboardOp) {
        self.desk.ask(&self.clients, Some((from.clone(), 70)), op);
    }
}

fn copy(text: &str) -> ClipboardOp {
    ClipboardOp::Copy { text: ClipboardText::new(text) }
}

/// The one request `client` was handed.
fn handed(client: &ClientChannel) -> ClipboardRequest {
    match client.take_queued().as_slice() {
        [AnyFrame::Ext(ExtFrame::ClipboardRequest(r))] => r.clone(),
        other => panic!("{other:?}"),
    }
}

/// The one reply `program` got.
fn heard(program: &ClientChannel) -> ClipboardReply {
    match program.take_queued().as_slice() {
        [AnyFrame::Ext(ExtFrame::ClipboardReply(r))] => r.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_read_goes_to_the_controlling_client_and_its_answer_to_who_asked() {
    let room = Room::new();
    let (here, other, program) = (room.viewer(1), room.viewer(2), room.program(3));
    room.desk.took_control(&room.clients, 1);
    room.ask(&program, ClipboardOp::Read);
    let request = handed(&here);
    assert_eq!(request.op, ClipboardOp::Read);
    assert!(other.take_queued().is_empty(), "nobody else hears of it");

    // Another client can't answer it, and neither can a reply to another id.
    room.desk.answer(2, ClipboardReply::read(request.id, "theirs".into()));
    room.desk.answer(1, ClipboardReply::read(request.id + 1, "misrouted".into()));
    assert!(program.take_queued().is_empty());

    room.desk.answer(1, ClipboardReply::read(request.id, "mine".into()));
    let reply = heard(&program);
    assert_eq!((reply.id, reply.outcome), (70, ClipboardOutcome::Done));
    assert_eq!(reply.text.unwrap().as_str(), "mine");
    // Once.
    room.desk.answer(1, ClipboardReply::read(request.id, "again".into()));
    assert!(program.take_queued().is_empty());
}

#[test]
fn text_only_leaves_with_a_read_that_was_allowed_and_within_the_limit() {
    let room = Room::new();
    let (here, program) = (room.viewer(1), room.program(3));
    room.desk.took_control(&room.clients, 1);
    let answer = |op: ClipboardOp, reply: ClipboardReply| {
        room.ask(&program, op);
        let id = handed(&here).id;
        room.desk.answer(1, ClipboardReply { id, ..reply });
        let reply = heard(&program);
        (reply.outcome, reply.text.is_some())
    };
    let with = |outcome| ClipboardReply { outcome, ..ClipboardReply::read(0, "secret".into()) };
    assert_eq!(answer(ClipboardOp::Read, with(ClipboardOutcome::Denied)), (ClipboardOutcome::Denied, false));
    assert_eq!(answer(copy("x"), with(ClipboardOutcome::Done)), (ClipboardOutcome::Done, false));
    let mut big = with(ClipboardOutcome::Done);
    big.text = Some(ClipboardText::new("x".repeat(MAX_CLIPBOARD_BYTES + 1)));
    assert_eq!(answer(ClipboardOp::Read, big), (ClipboardOutcome::TooLarge, false));
}

#[test]
fn a_request_nobody_can_take_says_why() {
    let room = Room::new();
    let program = room.program(3);
    room.ask(&program, copy("x"));
    assert_eq!(heard(&program).outcome, ClipboardOutcome::NoClient);
    // One client, which hasn't typed yet: it is the only one it can be.
    let old = room.join(4, capability::ALL, true);
    room.ask(&program, copy("x"));
    assert_eq!(heard(&program).outcome, ClipboardOutcome::Unsupported);
    assert!(old.take_queued().is_empty());
    // Two, and neither has: no telling which.
    let new = room.viewer(5);
    room.ask(&program, copy("x"));
    assert_eq!(heard(&program).outcome, ClipboardOutcome::NoClient);
    assert!(new.take_queued().is_empty());

    room.desk.took_control(&room.clients, 5);
    room.ask(&program, copy(&"x".repeat(MAX_CLIPBOARD_BYTES + 1)));
    assert_eq!(heard(&program).outcome, ClipboardOutcome::TooLarge);
    room.ask(&program, ClipboardOp::Read);
    room.ask(&program, ClipboardOp::Read);
    assert_eq!(heard(&program).outcome, ClipboardOutcome::Busy, "one question at a time");
}

#[test]
fn whoever_leaves_ends_what_was_waiting_on_them() {
    let room = Room::new();
    let (here, other, program) = (room.viewer(1), room.viewer(2), room.program(3));
    room.desk.took_control(&room.clients, 1);

    // The program gave up: the question goes away, and a late answer nowhere.
    room.ask(&program, ClipboardOp::Read);
    let request = handed(&here);
    room.desk.left(&room.clients, 3);
    let [AnyFrame::Ext(ExtFrame::ClipboardCancel(taken_back))] = here.take_queued()[..] else { panic!() };
    assert_eq!(taken_back.id, request.id);
    room.desk.answer(1, ClipboardReply::read(request.id, "late".into()));
    assert!(program.take_queued().is_empty());

    // The user moved to another client.
    room.ask(&program, ClipboardOp::Read);
    let request = handed(&here);
    room.desk.took_control(&room.clients, 2);
    assert!(matches!(here.take_queued()[..], [AnyFrame::Ext(ExtFrame::ClipboardCancel(_))]));
    assert_eq!(heard(&program).outcome, ClipboardOutcome::NotInFront);
    room.desk.answer(1, ClipboardReply::read(request.id, "late".into()));
    assert!(program.take_queued().is_empty());

    // The controlling client disconnected.
    room.ask(&program, ClipboardOp::Read);
    handed(&other);
    room.desk.left(&room.clients, 2);
    assert_eq!(heard(&program).outcome, ClipboardOutcome::NoClient);
}

#[test]
fn osc_52_copies_are_bounded_while_the_client_is_behind() {
    let room = Room::new();
    let here = room.viewer(1);
    for _ in 0..50 {
        room.desk.ask(&room.clients, None, osc52_op(copied("x")));
    }
    let queued = here.take_queued();
    assert_eq!(queued.len(), MAX_PENDING);
    for frame in queued {
        let AnyFrame::Ext(ExtFrame::ClipboardRequest(r)) = frame else { panic!() };
        room.desk.answer(1, ClipboardReply::new(r.id, ClipboardOutcome::Done));
    }
    room.desk.ask(&room.clients, None, osc52_op(copied("y")));
    assert_eq!(handed(&here).op, copy("y"));
}
