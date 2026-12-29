//! The window's half of renaming a tab (`rename-shell-tabs`): double-click a
//! shell tab's or a project's name, or pick Rename in its context menu, and
//! type over it where it stands ([`crate::views::name_field`]). A project's
//! name is edited on its tab or in the sidebar's header, wherever it was
//! clicked.
//!
//! Return, and the keyboard leaving the field (a click elsewhere, the window
//! losing it), save. Esc, an empty name and the old name change nothing.
//!
//! A rename moves no focus. While its field has the keyboard, the region that
//! had it keeps the dark background (`app_surface.rs`), and when the field
//! closes it has the keyboard again, unless a click has put it somewhere else.
//!
//! - **A shell's name** is the tab's own label, saved with the window
//!   (`WindowState::shell_tabs`), so it is there after a relaunch.
//! - **A project's** is its display name (`name:` in its config), saved as
//!   Settings ▸ Project saves it, through the daemon that owns the project,
//!   here or on its own machine. Its ID, folder and branches don't change.
//!   The new name shows at once; a save that fails puts the old one back and
//!   says why. A project renamed again while its save is in flight is saved
//!   again when that lands.

use gpui::{Context, Entity, FocusHandle, Focusable, Subscription, Window};
use gpui_kit::component::input::{InputEvent, InputState};
use shelbi_app::settings::properties;

use super::*;
use crate::views::name_field::NamePlace;

/// The name being edited.
pub(crate) struct NameEdit {
    /// The tab it's the name of.
    id: String,
    place: NamePlace,
    input: Entity<InputState>,
    /// The name it opened with. The tab's own can change under it (a program
    /// starts in its shell), which isn't the user's doing.
    was: String,
    /// What had the keyboard before it.
    before: Option<FocusHandle>,
    _sub: Subscription,
}

/// A project's new name on its way to its config.
pub(crate) struct NameSave {
    /// The name it shows: the last one typed.
    name: String,
    /// The name its config has, as far as this window knows.
    saved: String,
}

impl ShelbiWindow {
    /// The name being edited, while its tab is open here.
    fn name_edit(&self) -> Option<&NameEdit> {
        self.rename.as_ref().filter(|r| self.tabs.contains(&r.id))
    }

    /// A name is being edited: its field keeps the keyboard.
    pub(crate) fn renaming(&self) -> bool {
        self.name_edit().is_some()
    }

    /// Tab `id`'s own name is being edited.
    pub(crate) fn renames(&self, id: &str) -> bool {
        self.name_edit().is_some_and(|r| r.id == id)
    }

    /// A name's field has the keyboard.
    pub(crate) fn rename_has_keys(&self, window: &Window, cx: &App) -> bool {
        self.name_edit().is_some_and(|r| r.input.focus_handle(cx).is_focused(window))
    }

    /// The tab whose name is being edited at `place`, and its field.
    pub(crate) fn rename_at(&self, place: NamePlace) -> Option<(&str, &Entity<InputState>)> {
        self.name_edit().filter(|r| r.place == place).map(|r| (r.id.as_str(), &r.input))
    }

    /// Whether tab `id`'s name can be edited: a shell's always, a project's
    /// unless it's closing or its machine isn't open here.
    pub(crate) fn can_rename(&self, id: &str) -> bool {
        if is_shell_tab(id) {
            return self.shells.contains_key(id);
        }
        let key = tab_key(id);
        crate::project_tabs::is_project_tab(id)
            && !self.closing_tabs.contains(id)
            && key.host().is_none_or(|host| self.host_remote(host).is_some())
    }

    /// Edit tab `id`'s name at `place`, all of it selected.
    pub(crate) fn begin_rename(&mut self, id: &str, place: NamePlace, window: &mut Window, cx: &mut Context<Self>) {
        // Its menu took the keyboard as it opened, and knows from what.
        let from_menu = self.tab_menu.is_open().then(|| self.tab_menu.focus_before.take()).flatten();
        self.tab_menu.close((self.clock)());
        self.commit_rename(window, cx);
        if !self.tabs.contains(id) || !self.can_rename(id) {
            return;
        }
        let before = from_menu.or_else(|| window.focused(cx));
        let name = self.tab_label(id, cx);
        let input = cx.new(|cx| InputState::new(window, cx));
        input.update(cx, |s, cx| {
            s.set_value(name.clone(), window, cx);
            s.select_all(window, cx);
        });
        let sub = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } | InputEvent::Blur => this.commit_rename(window, cx),
            _ => {}
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        self.rename = Some(NameEdit {
            id: id.to_string(),
            place,
            input,
            was: name,
            before,
            _sub: sub,
        });
        cx.notify();
    }

    /// Save the name as typed and close the field.
    pub(crate) fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.rename.take() else {
            return;
        };
        if self.tabs.contains(&edit.id) {
            let typed = edit.input.read(cx).value().to_string();
            if let Some(name) = properties::renamed(&typed, &edit.was) {
                self.rename_tab(&edit.id, name, window, cx);
            }
        }
        self.refocus_after_rename(edit, window, cx);
        cx.notify();
    }

    /// Close the field and keep the old name (Esc).
    pub(crate) fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit) = self.rename.take() {
            self.refocus_after_rename(edit, window, cx);
            cx.notify();
        }
    }

    /// The tab being renamed closed under its field (its shell exited): the
    /// field goes, and the keyboard goes back.
    pub(crate) fn drop_orphan_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename.is_some() && !self.renaming() {
            self.cancel_rename(window, cx);
        }
    }

    /// The field closed: the keyboard goes back to what had it, if that is
    /// still on screen, else to its region. A click elsewhere has put it
    /// where the user wants it, and it stays there.
    fn refocus_after_rename(&mut self, edit: NameEdit, window: &mut Window, cx: &mut Context<Self>) {
        if !edit.input.focus_handle(cx).is_focused(window) {
            return;
        }
        // The window's own handle says nothing about whose the keys were (a
        // press on the header takes it from a pane): the region does.
        let before = edit.before.filter(|before| *before != self.focus_handle);
        self.give_keys_back(before, window, cx);
    }

    /// Give tab `id` the name `name`.
    fn rename_tab(&mut self, id: &str, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(shell) = self.shells.get_mut(id) {
            shell.rename(name.clone());
            if self.shows(id) {
                window.set_window_title(&name);
            }
            self.save_shell_tabs(cx);
            return;
        }
        let saved = self.project_label(id, cx);
        match self.name_saves.get_mut(id) {
            // The save in flight sees it when it lands.
            Some(save) => save.name = name.clone(),
            None => {
                self.name_saves.insert(id.to_string(), NameSave { name: name.clone(), saved });
                self.save_project_name(id.to_string(), name.clone(), window, cx);
            }
        }
        self.relabel_shown(id, &name, window);
    }

    /// The name tab `id`'s project has on its way to its config.
    pub(crate) fn unsaved_name(&self, id: &str) -> Option<&str> {
        self.name_saves.get(id).map(|s| s.name.as_str())
    }

    /// Write `name` as `id`'s display name, off the UI thread.
    fn save_project_name(&mut self, id: String, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.handle_of(&id);
        let work = cx.background_executor().spawn({
            let name = name.clone();
            async move { properties::rename(&handle.ok_or("Its machine isn't connected.")?, &name) }
        });
        // Back in this window by its handle: `update_in` takes the window that
        // last drew this one's entity, which can be another (its tab menu
        // reads every window).
        let me = window.window_handle().downcast::<ShelbiWindow>();
        cx.spawn(async move |_, cx| {
            let result = work.await;
            if let Some(me) = me {
                me.update(cx, |this, window, cx| this.name_saved(id, name, result, window, cx)).ok();
            }
        })
        .detach();
    }

    /// `name`'s save as `id`'s came back.
    fn name_saved(&mut self, id: String, name: String, result: Result<(), String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(save) = self.name_saves.get_mut(&id) else {
            return;
        };
        if result.is_ok() {
            save.saved = name.clone();
        }
        // Renamed again meanwhile.
        if save.name != name && save.name != save.saved {
            let next = save.name.clone();
            self.save_project_name(id, next, window, cx);
            return;
        }
        let saved = save.saved.clone();
        self.name_saves.remove(&id);
        if let Err(why) = result {
            tracing::warn!(project = %id, error = %why, "couldn't rename the project");
            let toast = shelbi_app::toast::Toast::error(format!("Couldn't rename {saved}: {why}"));
            self.show_toast(Some(toast), cx);
        }
        // Every window's tabs read the label from the catalog, or from the
        // host's listing; the shown project's is its own window's model's.
        let key = tab_key(&id);
        match key.host() {
            None => {
                if let Some(catalog) = cx.try_global::<Catalog>() {
                    catalog.set_label(&key.name, &saved);
                }
            }
            Some(host) => {
                let remote = self.hosts.get_mut(host).and_then(|h| h.remote.as_mut());
                if let Some(p) = remote.and_then(|r| r.listing.projects.iter_mut().find(|p| p.name == key.name)) {
                    p.label = Some(saved.clone());
                }
                self.registry.update(cx, |r, cx| r.relabel_project(host, &key.name, &saved, cx));
            }
        }
        self.relabel_shown(&id, &saved, window);
        // Settings ▸ Project, if it has read the config, reads it again.
        if let Route::Settings(view) = &self.route {
            if self.shown_id() == id {
                view.clone().update(cx, |v, cx| v.project_renamed(window, cx));
            }
        }
        if let Some(feed) = &self._feed {
            feed.request();
        }
        cx.notify();
        let me = window.window_handle().window_id();
        cx.defer(move |cx| {
            for handle in shelbi_windows(cx).into_iter().filter(|h| h.window_id() != me) {
                let _ = handle.update(cx, |w, window, cx| {
                    w.relabel_shown(&id, &saved, window);
                    cx.notify();
                });
            }
        });
    }

    /// The shown project, if it is tab `id`'s, is called `name` now: its
    /// tab, the sidebar's header and the window's title say so ahead of the
    /// feed's next read.
    fn relabel_shown(&mut self, id: &str, name: &str, window: &mut Window) {
        if !self.chooser && self.shown_id() == id {
            self.model.project_label = name.to_string();
            window.set_window_title(&self.window_title());
        }
    }

    /// Tab `id`'s project's handle, shown or not: `None` for one on a machine
    /// that isn't open here.
    fn handle_of(&self, id: &str) -> Option<ProjectHandle> {
        let key = tab_key(id);
        if self.shows_key(&key) {
            return Some(self.project_handle.clone());
        }
        match key.host() {
            None => Some(shelbi_orchestrator::source::local_handle(&key.name)),
            Some(host) => self.host_remote(host).map(|r| r.other_handle(&key.name)),
        }
    }
}
