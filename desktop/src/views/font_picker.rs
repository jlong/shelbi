//! Settings' terminal font picker: the Select ([`crate::elements::select`])
//! with a search row, each family drawn in its own face (the trigger
//! too).
//!
//! Open, it lists the bundled faces (Source Code Pro, the default, then
//! Geist Mono), a rule, then the installed monospaced families
//! ([`fonts::installed`], read off the UI thread once per process).
//! Typing filters the list; ↑ / ↓ move through it, Return picks and Escape
//! closes. A pick is announced as [`FontPickerEvent::Picked`]; the
//! settings view saves it and applies it to every terminal.
//!
//! A saved family that isn't installed stays the value (terminals fall back
//! to Source Code Pro when they measure it): the trigger takes its error
//! edge, and its tooltip says so (the row's error line says it too, once
//! the Terminal page is on the Settings rows).

use gpui::{prelude::*, Context, Entity, EventEmitter, Subscription, Window};

use crate::elements::select::{Search, Select, SelectEvent, SelectGroup, SelectOption};
use crate::elements::terminal::fonts::{self, Choice, InstalledFonts};

/// What the list says while the installed families are read.
const FINDING: &str = "Finding installed fonts…";

/// What the picker tells its view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontPickerEvent {
    /// A family was chosen from the list.
    Picked(String),
}

/// The terminal font picker.
pub struct FontPicker {
    /// The family shown (the saved one).
    family: String,
    /// The installed families, once read.
    fonts: Option<&'static InstalledFonts>,
    select: Entity<Select>,
    /// Whether the list is open, as the Select last said.
    open: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FontPickerEvent> for FontPicker {}

impl FontPicker {
    pub fn new(family: String, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let select = cx.new(|cx| {
            let mut s = Select::new("settings-font", cx);
            s.set_search(Search::Always, "Search fonts", cx);
            s.set_empty("No monospaced fonts match.", cx);
            // Room for a long family's name (the trigger is an inline row's
            // 220): the widest a Select grows.
            s.set_menu_width(crate::views::settings_ui::control_w::SELECT_MAX, cx);
            s
        });
        let events = cx.subscribe(&select, |this: &mut Self, _, event: &SelectEvent, cx| match *event {
            SelectEvent::Picked(ix) => {
                if let Some(family) = this.family_at(ix) {
                    this.pick(family, cx);
                }
            }
            SelectEvent::OpenChanged(open) => this.open = open,
        });
        let read = cx.background_executor().spawn(async { fonts::installed() });
        cx.spawn(async move |this, cx| {
            let installed = read.await;
            this.update(cx, |this, cx| {
                this.fonts = Some(installed);
                this.sync(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        let mut this = FontPicker {
            family,
            fonts: None,
            select,
            open: false,
            _subscriptions: vec![events],
        };
        this.sync(cx);
        this
    }

    /// The family shown.
    pub fn family(&self) -> &str {
        &self.family
    }

    /// Show `family` (read from the config, or changed elsewhere).
    pub fn set_family(&mut self, family: String, cx: &mut Context<Self>) {
        if self.family != family {
            self.family = family;
            self.sync(cx);
            cx.notify();
        }
    }

    #[cfg(any(test, feature = "visual-check"))]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Whether the installed families have been read.
    #[cfg(feature = "visual-check")]
    pub fn fonts_loaded(&self) -> bool {
        self.fonts.is_some()
    }

    /// Whether the shown family is known to be missing (false until the
    /// installed families are read).
    pub fn not_installed(&self) -> bool {
        self.fonts.is_some_and(|f| !f.has(&self.family))
    }

    /// Every listed row, unfiltered (the Select filters them as typed).
    fn choices(&self) -> Vec<Choice> {
        let empty = Default::default();
        let monospace = self.fonts.map_or(&empty, |f| &f.monospace);
        fonts::choices(monospace, "")
    }

    /// The family at `ix` among the listed ones.
    fn family_at(&self, ix: usize) -> Option<String> {
        fonts::families(&self.choices()).get(ix).map(|f| f.to_string())
    }

    /// Open the list with the search cleared and the shown family as the
    /// keyboard's row, the search field focused.
    #[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.select.update(cx, |s, cx| s.open(window, cx));
    }

    /// Choose `family`: shown at once and announced (the Select has
    /// closed the list).
    fn pick(&mut self, family: String, cx: &mut Context<Self>) {
        self.family = family.clone();
        self.sync(cx);
        cx.emit(FontPickerEvent::Picked(family));
    }

    /// Hand the Select the families (the bundled ones, then after a rule
    /// the installed ones, each in its own face), the current one, and the
    /// trigger's family in its own face.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let choices = self.choices();
        let mut groups = vec![SelectGroup::new(Vec::new())];
        for choice in &choices {
            match choice {
                Choice::Divider => groups.push(SelectGroup::new(Vec::new()).rule_before()),
                Choice::Family(f) => {
                    if let Some(group) = groups.last_mut() {
                        group.options.push(SelectOption::new(f.clone()).family(f.clone()));
                    }
                }
            }
        }
        let selected = fonts::families(&choices).iter().position(|f| *f == self.family);
        let value = SelectOption::new(self.family.clone()).family(self.family.clone());
        let missing = self.not_installed();
        let tooltip = missing.then(|| format!("{} isn't installed. Shelbi uses Source Code Pro.", self.family).into());
        let note = self.fonts.is_none().then_some(FINDING.into());
        self.select.update(cx, |s, cx| {
            s.set_groups(groups, cx);
            s.set_selected(selected, cx);
            s.set_value(Some(value), cx);
            s.set_invalid(missing, cx);
            s.set_tooltip(tooltip, cx);
            s.set_note(note, cx);
        });
    }
}

impl Render for FontPicker {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.select.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;
    use gpui::{TestAppContext, VisualTestContext, WindowAppearance};
    use shelbi_state::ThemePreference;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn picker(cx: &mut TestAppContext) -> (Entity<FontPicker>, VisualTestContext, Rc<RefCell<Vec<String>>>) {
        cx.update(|cx| {
            cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let window = cx.add_window(|window, cx| FontPicker::new(fonts::BUNDLED[0].into(), window, cx));
        let picker = window.root(cx).unwrap();
        let picked = Rc::new(RefCell::new(Vec::new()));
        let sink = picked.clone();
        cx.update(|cx| {
            cx.subscribe(&picker, move |_, event: &FontPickerEvent, _| match event {
                FontPickerEvent::Picked(f) => sink.borrow_mut().push(f.clone()),
            })
            .detach()
        });
        let vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();
        (picker, vcx, picked)
    }

    /// The families the open list shows.
    fn shown(picker: &Entity<FontPicker>, cx: &mut VisualTestContext) -> Vec<String> {
        picker.read_with(cx, |p, cx| {
            let families = fonts::families(&p.choices()).iter().map(|f| f.to_string()).collect::<Vec<_>>();
            p.select.read(cx).shown(cx).into_iter().map(|ix| families[ix].clone()).collect()
        })
    }

    #[gpui::test]
    fn the_keyboard_opens_moves_and_picks(cx: &mut TestAppContext) {
        let (picker, mut cx, picked) = picker(cx);
        picker.update_in(&mut cx, |p, window, cx| p.open(window, cx));
        cx.run_until_parked();
        assert!(picker.read_with(&cx, |p, _| p.is_open()));
        assert!(cx.debug_bounds("settings-font-search").is_some(), "the list always has its search");
        // The current family is the keyboard's row; ↓ moves to Geist Mono.
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert_eq!(*picked.borrow(), ["Geist Mono"]);
        picker.read_with(&cx, |p, _| {
            assert_eq!(p.family(), "Geist Mono");
            assert!(!p.is_open(), "a pick closes the list");
        });
    }

    #[gpui::test]
    fn escape_closes_without_picking_and_typing_filters(cx: &mut TestAppContext) {
        let (picker, mut cx, picked) = picker(cx);
        picker.update_in(&mut cx, |p, window, cx| p.open(window, cx));
        cx.simulate_input("geist");
        cx.run_until_parked();
        assert_eq!(shown(&picker, &mut cx), ["Geist Mono"]);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(picked.borrow().is_empty());
        picker.read_with(&cx, |p, _| {
            assert!(!p.is_open());
            assert_eq!(p.family(), "Source Code Pro");
        });
    }

    #[gpui::test]
    fn a_family_that_isnt_installed_stays_the_value_with_an_error_edge(cx: &mut TestAppContext) {
        let (picker, mut cx, _) = picker(cx);
        picker.update(&mut cx, |p, cx| p.set_family("No Such Mono 7".into(), cx));
        cx.run_until_parked();
        picker.read_with(&cx, |p, cx| {
            assert!(p.not_installed());
            assert_eq!(p.select.read(cx).shown(cx).len(), fonts::families(&p.choices()).len());
        });
        assert!(cx.debug_bounds("settings-font-invalid").is_some(), "the trigger takes its error edge");
    }
}
