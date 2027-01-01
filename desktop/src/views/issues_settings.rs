//! Settings ▸ Issues (`settings-issues-page`): where the project's issues
//! live. The page reads the project and hands it to the tracker section
//! ([`TrackerSection`], over the shared `TrackerForm` the TUI's Issues page
//! draws too), which draws the page on the Settings scaffold: the header,
//! the Tracker, Connection and Agent rules sections and the form bar.
//!
//! The project's config is read off the UI thread through the window's
//! source (`workflow_config`, which carries the `issue_tracker:` block), and
//! read again each time the page is shown, after a connection lands and on
//! the read-failure callout's Retry. Nothing is written until the form
//! bar's action (see [`TrackerSection`]). The page answers the section's
//! header actions: Guided setup… opens the Connect to Issue Tracker window,
//! and the ⋯ menu's Open {file} the project's YAML in an editor (an editor
//! session on the far machine for a remote project).

use gpui::{div, prelude::*, App, Context, Entity, ScrollHandle, Subscription, Window};
use shelbi_app::source::ProjectHandle;
use shelbi_state::workflow_config::WorkflowConfig;

use super::settings_ui as ui;
use super::tracker_section::{tracker_service, PageInfo, TrackerEvent, TrackerSection};

/// The Issues page.
pub struct IssuesSettingsPage {
    handle: ProjectHandle,
    tracker: Entity<TrackerSection>,
    /// Re-read the config on the next draw (the page was shown again).
    reload: bool,
    _subscriptions: Vec<Subscription>,
}

impl IssuesSettingsPage {
    pub fn new(handle: &ProjectHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tracker = cx.new(|cx| TrackerSection::new(tracker_service(handle), window, cx));
        let eyebrow = ui::eyebrow(handle.name(), handle.key().host());
        let host = handle.key().host().map(str::to_string);
        tracker.update(cx, |t, cx| {
            t.set_host(host);
            t.set_page(PageInfo { eyebrow, ..PageInfo::default() }, cx)
        });
        let subscriptions =
            vec![cx.subscribe_in(&tracker, window, |this, _, event: &TrackerEvent, window, cx| match event {
                // The project changed under the page: show it as written.
                TrackerEvent::Connected | TrackerEvent::Retry => {
                    if !cfg!(test) {
                        this.load(window, cx);
                    }
                }
                TrackerEvent::GuidedSetup => this.guided_setup(window, cx),
                TrackerEvent::OpenFile => this.open_file(window, cx),
            })];
        let mut page = IssuesSettingsPage {
            handle: handle.clone(),
            tracker,
            reload: false,
            _subscriptions: subscriptions,
        };
        // A test's page never reads the real `~/.shelbi`.
        if !cfg!(test) {
            page.load(window, cx);
        }
        page
    }

    /// Read the project's config off the UI thread and show it.
    pub fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.handle.source.clone();
        let read = cx.background_executor().spawn(async move {
            let label = source.config_skeleton().map(|m| m.project_label);
            (source.workflow_config(), label)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (config, label) = read.await;
            this.update_in(cx, |this, window, cx| {
                // The eyebrow names the project as the settings sidebar does.
                if let Some(label) = label {
                    let eyebrow = ui::eyebrow(&label, this.handle.key().host());
                    this.tracker.update(cx, |t, cx| {
                        let page = PageInfo { eyebrow, ..t.page().clone() };
                        t.set_page(page, cx)
                    });
                }
                this.loaded(config, window, cx)
            })
            .ok();
        })
        .detach();
    }

    /// The config was read (a test hands it in).
    pub fn loaded(&mut self, config: Result<WorkflowConfig, String>, window: &mut Window, cx: &mut Context<Self>) {
        self.tracker.update(cx, |t, cx| {
            let mut page = t.page().clone();
            if let Ok(config) = &config {
                page.file = Some(config.project_path().to_path_buf());
            }
            match config.and_then(|c| c.issue_tracker().editable().cloned()) {
                Ok(cfg) => {
                    page.unreadable = None;
                    t.set_page(page, cx);
                    t.load(&cfg, window, cx);
                }
                Err(e) => {
                    page.unreadable = Some(e);
                    t.set_page(page, cx);
                }
            }
        });
        cx.notify();
    }

    /// The page's scroll, which the window's scrolling keys move.
    pub fn scroll(&self, cx: &App) -> ScrollHandle {
        self.tracker.read(cx).scroll().clone()
    }

    /// Re-read the config when next drawn (the page was shown again). A
    /// test's page reads no disk.
    pub fn reload_when_drawn(&mut self) {
        self.reload = !cfg!(test);
    }

    /// The tracker section.
    #[cfg(any(test, feature = "visual-check"))]
    pub fn tracker(&self) -> Entity<TrackerSection> {
        self.tracker.clone()
    }

    /// Guided setup…: the Connect to Issue Tracker window for this project
    /// (or its open one to the front), as the board's ⋮ opens it.
    fn guided_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let from = window.window_handle().downcast::<crate::app::ShelbiWindow>();
        let handle = self.handle.clone();
        // After this update, so the flow's first frame isn't nested in ours.
        cx.defer(move |cx| super::tracker_connect::show(handle, from, cx));
    }

    /// Open {file}: the project's YAML in the user's editor, or in an
    /// editor session on the far machine for a remote project.
    fn open_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page = self.tracker.read(cx).page().clone();
        let Some(path) = page.file.clone() else { return };
        let name = page.file_name().unwrap_or_default();
        self.tracker.update(cx, |t, cx| t.set_open_error(None, cx));
        let tracker = self.tracker.clone();
        if self.handle.link.is_remote() {
            let file = shelbi_app::far::FarFile::path(path.to_string_lossy().into_owned());
            super::far_editor::open_from(&self.handle.link, file, name, cx, move |_: &mut Self, e, cx| {
                tracker.update(cx, |t, cx| t.set_open_error(Some(e), cx));
            });
            return;
        }
        let open = cx.background_executor().spawn(async move { super::external_edit::open_file(&path) });
        cx.spawn_in(window, async move |_, cx| {
            if let Err(e) = open.await {
                cx.update(|_, cx| tracker.update(cx, |t, cx| t.set_open_error(Some(e), cx))).ok();
            }
        })
        .detach();
    }
}

impl Render for IssuesSettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.reload) {
            self.load(window, cx);
        }
        div().size_full().child(self.tracker.clone())
    }
}
