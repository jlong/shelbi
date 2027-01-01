//! Print in the window (`print-documents`): what prints follows the focus,
//! File ▸ Print… greys out while nothing printable has it, ⌘P prints only
//! then, and the page that reaches the printer is the view's content
//! (unsaved edits too). The printer here is the test build's
//! ([`crate::print::tests`]) or a [`PrintPort`](crate::print::PrintPort):
//! no dialog opens and nothing reaches a printer.

use std::rc::Rc;

use gpui::TestAppContext;
use shelbi_app::print::{PrintKind, PrintTarget};

use super::*;
use crate::menus::tree::WindowFacts;
use crate::print::{ended, tests::take_printed, PrintPort};

/// `keys.yaml`'s print key on this platform.
fn print_key() -> &'static str {
    if crate::keys::MAC {
        "cmd-p"
    } else {
        "ctrl-shift-p"
    }
}

fn target(w: &mut W) -> Option<PrintTarget> {
    w.h.draw();
    w.read(|w, _| w.command_model().print)
}

/// File ▸ Print…: whether it's enabled, and its shortcut.
fn file_menu_print(w: &W) -> (bool, Option<String>) {
    let tree = w.read(|w, _| menus::tree::build(&w.command_model(), &w.keymaps, WindowFacts::default()));
    let item = tree
        .items()
        .into_iter()
        .find(|i| i.title == "Print\u{2026}")
        .expect("File has Print…");
    (item.enabled, item.shortcut.clone().map(|s| s.keystroke))
}

/// The issue board, with `t-1` in the task pane.
fn show_issue(w: &mut W) {
    let issues = w.update(|w, window, cx| w.ensure_issues(window, cx));
    w.update(|_, _, cx| {
        issues.update(cx, |v, cx| {
            v.stop_workers();
            let issue = crate::views::board_state::tests::issue("t-1", "todo");
            v.fold_read_for_test(crate::views::board_state::tests::read(vec![issue]), cx);
            v.open_task("t-1", cx);
        })
    });
    w.settle();
}

#[gpui::test]
fn what_prints_follows_the_focus(cx: &mut TestAppContext) {
    let mut w = W::open(cx);
    w.settle();
    // The board, nothing open: nothing prints, and File ▸ Print… is gray.
    assert_eq!(target(&mut w), None);
    assert_eq!(file_menu_print(&w), (false, None));

    // The Documentation with no document open.
    w.show_docs();
    assert_eq!(target(&mut w), None, "no document open");

    // A document open: Print Document… for it, with ⌘P on the item.
    w.write_in_the_readme();
    assert_eq!(target(&mut w), Some(PrintTarget { kind: PrintKind::Document, name: "Read me".into() }));
    let (enabled, shortcut) = file_menu_print(&w);
    assert!(enabled);
    assert_eq!(shortcut.as_deref(), Some(print_key()));
    let palette = w.read(|w, cx| w.palette_entries(cx)).into_iter().find(|e| e.id == shelbi_app::command::PRINT);
    assert_eq!(palette.map(|e| e.label), Some("Print Document\u{2026}".to_string()));

    // Settings prints nothing.
    w.update(|w, window, cx| w.open_settings(None, window, cx));
    w.settle();
    assert_eq!(target(&mut w), None, "Settings");
    w.update(|w, window, cx| w.leave_settings(window, cx));
    w.settle();
    assert!(target(&mut w).is_some(), "back on the document");

    // A split: the focused pane is a shell, which prints nothing.
    w.h.split_tab();
    assert_eq!(target(&mut w), None, "a shell pane has the focus");
}

#[gpui::test]
fn the_task_panes_issue_prints_with_its_details(cx: &mut TestAppContext) {
    let mut w = W::open(cx);
    w.update(|w, _, _| w.tap = None);
    show_issue(&mut w);
    assert_eq!(target(&mut w), Some(PrintTarget { kind: PrintKind::Issue, name: "Issue t-1".into() }));
    take_printed();
    w.update(|w, window, cx| w.print(app_print::PrintFrom::Issue("t-1".into()), window, cx));
    let printed = take_printed();
    assert_eq!(printed.len(), 1);
    assert_eq!(printed[0].title, "Issue t-1");
    let html = &printed[0].html;
    let (title, details, body) = (
        html.find("<h1 class=\"doc-title\">Issue t-1</h1>").expect("the title"),
        html.find("<p class=\"details\">t-1").expect("the details"),
        html.find("Body of t-1").expect("the body"),
    );
    assert!(title < details && details < body, "title, details, body");
    // ⌘P with the keys in the pane prints it too.
    w.h.key(print_key());
    assert_eq!(take_printed().len(), 1, "the print key prints the issue");
}

#[gpui::test]
fn the_print_key_prints_the_document_as_typed(cx: &mut TestAppContext) {
    let mut w = W::open(cx);
    w.update(|w, _, _| w.tap = None);
    w.settle();
    take_printed();
    // Nothing printable: the key goes on, nothing prints.
    w.h.key(print_key());
    assert!(take_printed().is_empty(), "the board prints nothing");

    w.show_docs();
    w.write_in_the_readme();
    w.h.cx.simulate_input(" zebra crossing");
    w.settle();
    w.h.key(print_key());
    let printed = take_printed();
    assert_eq!(printed.len(), 1, "one page, once");
    assert_eq!(printed[0].title, "Read me");
    let html = &printed[0].html;
    assert!(html.contains("zebra crossing"), "the unsaved edit prints");
    assert!(html.contains("Body of README.md"));
    if crate::keys::MAC {
        assert!(!html.contains("<script"), "the native page runs nothing");
    }
    // The keyboard is back in the document.
    assert!(w.has_keys(DocsKeys::Document));
    assert!(!w.read(|w, _| w.printing));
}

#[gpui::test]
fn print_runs_from_the_palette_and_its_menu_item(cx: &mut TestAppContext) {
    let mut w = W::open(cx);
    w.show_docs();
    w.write_in_the_readme();
    w.h.take_calls();
    // The palette (the tap records what reaches the executor).
    w.h.key("ctrl-space");
    let label = w.h.palette_label(shelbi_app::command::PRINT);
    w.h.cx.simulate_input(&label);
    w.h.draw();
    let (selected, at) = w.h.palette_position(shelbi_app::command::PRINT);
    for _ in selected..at {
        w.h.key("down");
    }
    w.h.key("enter");
    assert_eq!(w.h.take_calls(), vec![HostCall::Print]);
    // File ▸ Print….
    w.write_in_the_readme();
    w.h.cx.dispatch_action(menus::MenuInvoke {
        target: menus::tree::MenuAction::Command(shelbi_app::command::PRINT.into()),
        generation: 0,
    });
    w.h.cx.run_until_parked();
    assert_eq!(w.h.take_calls(), vec![HostCall::Print]);
    // The document's ⋮ menu prints it too.
    w.update(|w, _, _| w.tap = None);
    take_printed();
    w.update(|w, window, cx| {
        w.docs.clone().unwrap().update(cx, |v, cx| v.doc_action(crate::views::docs::doc::DocAction::Print, window, cx))
    });
    assert_eq!(take_printed().len(), 1);
}

#[gpui::test]
fn a_cancel_keeps_the_focus_and_a_failure_says_why(cx: &mut TestAppContext) {
    let mut w = W::open(cx);
    w.update(|w, _, _| w.tap = None);
    w.show_docs();
    w.write_in_the_readme();
    // Cancel: nothing said, the keyboard where it was.
    w.update(|_, _, cx| cx.set_global(PrintPort(Rc::new(|_, _, _| Ok(ended(Ok(false)))))));
    w.h.key(print_key());
    assert!(w.has_keys(DocsKeys::Document));
    assert_eq!(w.read(|w, cx| w.toast_showing(cx)), None);
    // A failure is a toast that says why.
    w.update(|_, _, cx| cx.set_global(PrintPort(Rc::new(|_, _, _| Err("no printer is set up".into())))));
    w.h.key(print_key());
    let toast = w.read(|w, cx| w.toast_showing(cx)).expect("a toast");
    assert!(toast.text.contains("no printer is set up"), "{}", toast.text);
    assert!(!w.read(|w, _| w.printing), "a failed print can be tried again");
}

#[gpui::test]
fn an_html_file_prints_rendered_with_nothing_run_or_fetched(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("shelbi-print-html-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("report.html");
    std::fs::write(
        &file,
        "<html><head><title>Nightly report</title><script>fetch('https://evil.example/')</script></head>\
         <body onload=\"alert(1)\"><h1>Report</h1><p>All <b>green</b>.</p>\
         <img src=\"https://evil.example/pixel.gif\" alt=\"pixel\"><iframe src=\"https://evil.example/\"></iframe></body></html>",
    )
    .unwrap();
    let mut w = W::open(cx);
    w.update(|w, _, _| w.tap = None);
    take_printed();
    let from = app_print::PrintFrom::File {
        name: "report.html".into(),
        source: shelbi_app::changelog::ImageSource::File(file.clone()),
    };
    w.update(|w, window, cx| w.print(from, window, cx));
    let printed = take_printed();
    assert_eq!(printed.len(), 1);
    assert_eq!(printed[0].title, "Nightly report", "its own title");
    let html = &printed[0].html;
    assert!(html.contains("<h1>Report</h1>") && html.contains("<b>green</b>"), "rendered");
    assert!(!html.contains("evil.example") && !html.contains("onload") && !html.contains("<iframe"));
    assert!(html.contains("pixel"), "the web picture's alt text");
    // One that's gone says so.
    std::fs::remove_dir_all(&dir).unwrap();
    let from = app_print::PrintFrom::File { name: "report.html".into(), source: shelbi_app::changelog::ImageSource::File(file) };
    w.update(|w, window, cx| w.print(from, window, cx));
    assert!(take_printed().is_empty());
    let toast = w.read(|w, cx| w.toast_showing(cx)).expect("a toast");
    assert!(toast.text.starts_with("Couldn\u{2019}t print"), "{}", toast.text);
}
