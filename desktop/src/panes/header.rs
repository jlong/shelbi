//! The header every pane has (Figma's Header, `2251:26070`; an agent's
//! `2992:27854`, a shell's `2993:28288`), and its ⋮ menu.
//!
//! ```text
//! ╭──────────────────────────────────────────────────────────────╮
//! │ ▤ Issues  Filter: [All ▾]      12 of 40  [⌕ Search] [+ New] ⋮ │ 52px
//! ├──────────────────────────────────────────────────────────────┤ the focused pane's only
//! ```
//!
//! [`PaneHeader`] is the one element: a view says what its header holds (an
//! icon and a name, or a button in their place; what follows them; a control
//! on the center line; what stands at the right; its own items for the ⋮
//! menu) and draws it at its top. What a header needs to know about the pane
//! it is in comes from the window, not the view: the window builds and draws
//! each pane inside a [`PaneFrame`]
//! ([`crate::theme::surface::on_pane`]), which says which pane it is,
//! whether the focus highlight is on it and whether its menu is open.
//!
//! - It has no fill of its own: the pane's background shows, so the highlight
//!   slides under it. The bottom line is on the highlight and nowhere else: as
//!   it slides, the line is only where it is.
//! - A press on it focuses the pane, and one on its empty area, its name or a
//!   note in it may go on to drag the pane elsewhere ([`super::drag`]). A
//!   control's never does: a view adds what can be pressed with
//!   [`PaneHeader::left`] and [`PaneHeader::right`], and what only says
//!   something with [`PaneHeader::left_note`] and [`PaneHeader::right_note`].
//! - A narrow pane shortens the name and the notes ([`gives_way_first`]),
//!   then the controls ([`gives_way`]). The ⋮ is never cut off.
//!
//! The ⋮ menu is the window's, one at a time ([`PaneMenu`]): the page's own
//! items, a rule, then the pane commands by the rules the palette lists them
//! by ([`PaneCommand::listed`]). Each runs on the pane whose menu it is. The
//! keyboard's focus stays where it was while it is open: the window takes the
//! menu's keys ahead of what has it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    deferred, div, prelude::*, px, AnyElement, App, Bounds, Context, Div, Element, ElementId, GlobalElementId, Hsla,
    InspectorElementId, LayoutId, MouseButton, MouseDownEvent, Pixels, Role, SharedString, Stateful, WeakEntity, Window,
};
use shelbi_app::nav::View;
use shelbi_app::panes::{PaneCommand, PaneId, PaneModel};
use shelbi_state::keymap::KeyChord;

use super::drag::Grip;
use super::PaneHome;
use crate::app::ShelbiWindow;
use crate::assets::{heroicon, icons, Icon, PaneIcon};
use crate::elements::placed::placed;
use crate::theme::card;
use crate::theme::style::{self, Anchor, Type, Typography};
use crate::theme::surface;
use crate::theme::Theme;
use crate::views::sidebar;

/// A header's height, its bottom line included.
pub const HEADER_H: f32 = 52.0;
/// Its room at the left, before an icon or a name.
const PAD_LEFT: f32 = 16.0;
/// Its room at the left, before a button.
const PAD_LEFT_BUTTON: f32 = 8.0;
/// Its room at the right, after the ⋮'s slot.
const PAD_RIGHT: f32 = 12.0;
/// How far the 32px ⋮ hangs past its slot (Figma's Ellipsis Button is 30px
/// wide around the 32px button).
const MORE_HANG: f32 = 2.0;
/// The space between any two of its pieces.
const GAP: f32 = 8.0;
/// The space between the ⋮ and its menu.
const MENU_GAP: f32 = 4.0;

/// Which pane a header is in: one of a page's or a shell tab's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneSpot {
    pub at: PaneHome,
    /// `None` for the main pane, which a page that never split has too.
    pub id: Option<PaneId>,
}

impl PaneSpot {
    /// The name of its region ([`super::PaneSet::region`]), for its ids.
    fn region(&self) -> SharedString {
        match &self.id {
            Some(id) => format!("pane-{id}").into(),
            None => card::MAIN.into(),
        }
    }
}

/// What the window tells a header about the pane it draws it in.
#[derive(Clone)]
pub struct PaneFrame(Rc<Frame>);

struct Frame {
    spot: PaneSpot,
    /// The bottom line's color while some of the focus highlight is on the
    /// pane.
    line: Option<Hsla>,
    /// How many panes the tab has, on the one that is zoomed over them.
    zoomed: Option<usize>,
    /// What the pane commands are listed by, for this pane. `None` where
    /// nothing can split.
    model: Option<PaneModel>,
    /// The keyboard's row in the ⋮ menu while it is open here.
    menu: Option<Option<usize>>,
    anchor: Anchor,
    rows: Rc<RefCell<Vec<MenuEntry>>>,
    drawn: Rc<Cell<bool>>,
    switch_chord: Option<KeyChord>,
    window: WeakEntity<ShelbiWindow>,
}

impl PaneFrame {
    /// The frame of the pane at `spot`, its header's line in `line`
    /// ([`surface::Surfaces::header_line`]), its commands listed by `model`.
    pub fn new(spot: PaneSpot, line: Option<Hsla>, model: Option<PaneModel>, menu: &PaneMenu, window: WeakEntity<ShelbiWindow>) -> Self {
        let zoomed = model.filter(|m| m.zoomed).map(|m| m.count);
        PaneFrame(Rc::new(Frame {
            line,
            zoomed,
            model,
            menu: (menu.open.as_ref() == Some(&spot)).then_some(menu.lit),
            anchor: menu.anchor.clone(),
            rows: menu.rows.clone(),
            drawn: menu.drawn.clone(),
            switch_chord: menu.switch_chord,
            window,
            spot,
        }))
    }

    /// The pane being built or drawn now.
    fn of(cx: &App) -> Option<PaneFrame> {
        surface::pane_frame(cx)
    }

    /// Run `f` on the window the pane is in.
    fn window(&self, cx: &mut App, f: impl FnOnce(&mut ShelbiWindow, &mut Context<ShelbiWindow>)) {
        let _ = self.0.window.update(cx, f);
    }
}

/// What a ⋮ menu's row does.
type Run = Rc<dyn Fn(&mut Window, &mut App)>;

/// A row of the ⋮ menu.
#[derive(Clone)]
pub struct MenuEntry {
    id: SharedString,
    label: SharedString,
    icon: Option<Icon>,
    chord: Option<KeyChord>,
    /// Why it can't be chosen now, its tooltip.
    refused: Option<SharedString>,
    /// A rule stands over it.
    ruled: bool,
    run: Run,
}

impl MenuEntry {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        MenuEntry { id: id.into(), label: label.into(), icon: None, chord: None, refused: None, ruled: false, run: Rc::new(run) }
    }

    /// A row that `run`s on the view `cx` is of.
    pub fn on_view<V: 'static>(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        cx: &Context<V>,
        run: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    ) -> Self {
        let view = cx.weak_entity();
        Self::new(id, label, move |window, cx| {
            let _ = view.update(cx, |view, cx| run(view, window, cx));
        })
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn chord(mut self, chord: Option<KeyChord>) -> Self {
        self.chord = chord;
        self
    }

    /// Gray it out, saying `why`, if there is a reason to.
    pub fn refused(mut self, why: Option<impl Into<SharedString>>) -> Self {
        self.refused = why.map(Into::into);
        self
    }

    #[cfg(test)]
    pub fn id(&self) -> &str {
        &self.id
    }

    #[cfg(test)]
    pub fn is_refused(&self) -> bool {
        self.refused.is_some()
    }

    /// Choose it, as a click does.
    #[cfg(test)]
    pub fn choose(&self, window: &mut Window, cx: &mut App) {
        (self.run)(window, cx);
    }

    /// Set it off from the row above with a rule.
    pub fn ruled(mut self) -> Self {
        self.ruled = true;
        self
    }
}

/// What a key did to an open ⋮ menu.
pub enum MenuKey {
    /// It moved, or there was nothing to do.
    Taken,
    /// It closed.
    Close,
    /// Its row was chosen: it closed, and this is to run.
    Choose(Run),
}

/// The ⋮ menu, of which a window has one at a time.
#[derive(Default)]
pub struct PaneMenu {
    open: Option<PaneSpot>,
    /// The keyboard's row: none until an arrow key.
    lit: Option<usize>,
    /// Where the ⋮ it hangs from is.
    anchor: Anchor,
    /// Its rows as last drawn.
    rows: Rc<RefCell<Vec<MenuEntry>>>,
    /// Whether it was drawn since the last look ([`Self::follow`]).
    drawn: Rc<Cell<bool>>,
    /// The Switch Provider key.
    pub switch_chord: Option<KeyChord>,
}

impl PaneMenu {
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// The pane whose menu is open.
    #[cfg(test)]
    pub fn spot(&self) -> Option<&PaneSpot> {
        self.open.as_ref()
    }

    /// Open it at `spot`; `first` lights its first row (the keyboard's way in).
    pub fn open(&mut self, spot: PaneSpot, first: bool) {
        self.open = Some(spot);
        self.lit = first.then_some(0);
        self.rows.borrow_mut().clear();
        self.drawn.set(true);
    }

    pub fn close(&mut self) {
        self.open = None;
        self.lit = None;
        self.rows.borrow_mut().clear();
    }

    /// Close a menu the last frame didn't draw: its pane is gone, or another
    /// page shows. Called once a frame.
    pub fn follow(&mut self) {
        if self.is_open() && !self.drawn.replace(false) {
            self.close();
        }
    }

    /// The rows as last drawn, for tests: each one's label, `None` for a rule.
    #[cfg(test)]
    pub fn labels(&self) -> Vec<Option<String>> {
        let rows = self.rows.borrow();
        rows.iter().flat_map(|r| r.ruled.then_some(None).into_iter().chain([Some(r.label.to_string())])).collect()
    }

    /// `key` (gpui's name for it), pressed while it is open.
    pub fn key(&mut self, key: &str, shift: bool) -> MenuKey {
        let enabled: Vec<usize> = {
            let rows = self.rows.borrow();
            rows.iter().enumerate().filter(|(_, r)| r.refused.is_none()).map(|(ix, _)| ix).collect()
        };
        let here = self.lit.and_then(|lit| enabled.iter().position(|ix| *ix == lit));
        let n = enabled.len();
        let to = match key {
            "escape" => return MenuKey::Close,
            _ if n == 0 => return MenuKey::Taken,
            "tab" if shift => here.map_or(n - 1, |ix| (ix + n - 1) % n),
            "up" => here.map_or(n - 1, |ix| (ix + n - 1) % n),
            "down" | "tab" => here.map_or(0, |ix| (ix + 1) % n),
            "home" => 0,
            "end" => n - 1,
            "enter" | "space" => {
                return match here {
                    Some(ix) => MenuKey::Choose(self.rows.borrow()[enabled[ix]].run.clone()),
                    None => MenuKey::Taken,
                };
            }
            _ => return MenuKey::Taken,
        };
        self.lit = Some(enabled[to]);
        MenuKey::Taken
    }
}

/// The pane commands a ⋮ menu has, in its order.
const COMMANDS: [PaneCommand; 5] = [
    PaneCommand::SplitRight,
    PaneCommand::SplitDown,
    PaneCommand::Zoom,
    PaneCommand::Equalize,
    PaneCommand::Close,
];

/// Whatever [`PaneCommand`]s `frame`'s pane can take now.
fn command_entries(frame: &PaneFrame) -> Vec<MenuEntry> {
    let Some(model) = &frame.0.model else {
        return Vec::new();
    };
    COMMANDS
        .into_iter()
        .filter(|cmd| cmd.listed(model))
        .map(|cmd| {
            let frame = frame.clone();
            MenuEntry::new(format!("pane-menu-{}", cmd.id().trim_start_matches("pane:")), cmd.title(model.zoomed), move |window, cx| {
                let spot = frame.0.spot.clone();
                frame.window(cx, |w, cx| w.run_pane_command_at(&spot, cmd, window, cx));
            })
            .chord(Some(crate::keys::pane_chord_for(cmd)))
        })
        .collect()
}

/// `el`, a name or a note, shortened before anything else in a header.
pub fn gives_way_first<E: Styled>(el: E) -> E {
    el.min_w_0().overflow_hidden().flex_shrink(1e8)
}

/// `el`, a search field beside filters: shortened once the names and notes
/// are gone and before the filters ([`gives_way`]), to no less than `min`.
pub fn gives_way_next<E: Styled>(el: E, min: f32) -> E {
    el.min_w(px(min)).flex_shrink(1e4)
}

/// `el`, a control in a header, shortened once the names and notes are gone,
/// to no less than `min`. Not clipped: a focus ring stands outside it.
pub fn gives_way<E: Styled>(el: E, min: f32) -> E {
    el.min_w(px(min)).flex_shrink(1.0)
}

/// A muted note in a header (a count, a month, who changed it last).
pub fn note(selector: &'static str, text: impl Into<SharedString>, theme: &Theme) -> Div {
    gives_way_first(div())
        .debug_selector(move || selector.into())
        .truncate()
        .type_style(Type::XSmall)
        .text_color(theme.muted)
        .child(text.into())
}

/// Where a header's controls are, as last laid out.
type Controls = Rc<RefCell<Vec<Bounds<Pixels>>>>;

/// A control in a header, which says where it is: a press on it is its own.
/// It takes no room of its own: the child lays out as if it stood here.
struct Control {
    child: AnyElement,
    all: Controls,
}

impl IntoElement for Control {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Control {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        // What of it shows: a narrow pane cuts it off.
        self.all.borrow_mut().push(bounds.intersect(&window.content_mask().bounds));
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

/// A pane's header. See the module docs.
pub struct PaneHeader {
    /// What a drag of the pane carries.
    grip: Grip,
    title: Title,
    left: Vec<AnyElement>,
    middle: Option<AnyElement>,
    right: Vec<AnyElement>,
    controls: Controls,
    items: Vec<MenuEntry>,
    anchors: Vec<Anchor>,
}

enum Title {
    Name,
    /// Drawn by the page (a breadcrumb), in the name's place.
    Drawn(AnyElement),
    /// A button in the icon's and the name's place.
    Button(AnyElement),
}

impl PaneHeader {
    fn titled(icon: Option<PaneIcon>, name: impl Into<SharedString>, title: Title) -> Self {
        PaneHeader {
            grip: Grip { icon, name: name.into() },
            title,
            left: Vec::new(),
            middle: None,
            right: Vec::new(),
            controls: Controls::default(),
            items: Vec::new(),
            anchors: Vec::new(),
        }
    }

    /// `icon`, then `name`.
    pub fn new(icon: impl Into<PaneIcon>, name: impl Into<SharedString>) -> Self {
        Self::titled(Some(icon.into()), name, Title::Name)
    }

    /// `view`'s icon and name, as the sidebar has them.
    pub fn page(view: &View) -> Self {
        Self::new(sidebar::nav_icon(view), sidebar::nav_name(view))
    }

    /// `name` alone (a workspace no agent is working in).
    pub fn plain(name: impl Into<SharedString>) -> Self {
        Self::titled(None, name, Title::Name)
    }

    /// `icon`, then `title` as the page draws it, `name` in short. It should
    /// [`gives_way_first`].
    pub fn drawn(icon: Icon, name: impl Into<SharedString>, title: impl IntoElement) -> Self {
        Self::titled(Some(icon.into()), name, Title::Drawn(title.into_any_element()))
    }

    /// `button` where the icon and the name go, showing `icon` and saying
    /// `name`.
    pub fn button(icon: PaneIcon, name: impl Into<SharedString>, button: impl IntoElement) -> Self {
        Self::titled(Some(icon), name, Title::Button(button.into_any_element()))
    }

    fn control(&self, el: impl IntoElement) -> AnyElement {
        Control { child: el.into_any_element(), all: self.controls.clone() }.into_any_element()
    }

    /// Add `el`, a control, after the name.
    pub fn left(mut self, el: impl IntoElement) -> Self {
        self.left.push(self.control(el));
        self
    }

    /// Add `el`, which takes no press, after the name.
    pub fn left_note(mut self, el: impl IntoElement) -> Self {
        self.left.push(el.into_any_element());
        self
    }

    /// Put `el`, a control, on the pane's center line, whatever stands beside
    /// it.
    pub fn middle(mut self, el: impl IntoElement) -> Self {
        self.middle = Some(self.control(el));
        self
    }

    /// Add `el`, a control, at the right, before the ⋮.
    pub fn right(mut self, el: impl IntoElement) -> Self {
        self.right.push(self.control(el));
        self
    }

    /// Add `el`, which takes no press, at the right, before the ⋮.
    pub fn right_note(mut self, el: impl IntoElement) -> Self {
        self.right.push(el.into_any_element());
        self
    }

    /// Add rows to the ⋮ menu, over the pane commands.
    pub fn items(mut self, entries: impl IntoIterator<Item = MenuEntry>) -> Self {
        self.items.extend(entries);
        self
    }

    /// Add Switch Provider… to the ⋮ menu, doing `run`.
    pub fn switches_provider(self, run: impl Fn(&mut Window, &mut App) + 'static, cx: &App) -> Self {
        let chord = PaneFrame::of(cx).and_then(|f| f.0.switch_chord);
        self.items([MenuEntry::new("pane-menu-switch-provider", "Switch Provider…", run).chord(chord)])
    }

    /// Say in `anchor` where the ⋮ is, for something the page opens from its
    /// menu.
    pub fn anchor(mut self, anchor: &Anchor) -> Self {
        self.anchors.push(anchor.clone());
        self
    }

    /// The header over `body`, which takes the rest of the pane.
    pub fn over(self, body: impl IntoElement, theme: &Theme, cx: &mut App) -> Div {
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .min_h_0()
            .min_w_0()
            .bg(theme.nested(theme.canvas))
            .child(self.render(theme, cx))
            .child(div().relative().flex().flex_col().flex_1().min_h_0().min_w_0().child(body))
    }

    /// The header, in the pane being drawn.
    pub fn render(self, theme: &Theme, cx: &mut App) -> AnyElement {
        let frame = PaneFrame::of(cx);
        let region = frame.as_ref().map_or_else(|| card::MAIN.into(), |f| f.0.spot.region());
        let more = render_more(frame.as_ref(), &region, self.items, self.anchors, theme);
        let more = Control { child: more.into_any_element(), all: self.controls.clone() };
        let is_button = matches!(self.title, Title::Button(_));
        let pad = if is_button { PAD_LEFT_BUTTON } else { PAD_LEFT };
        let icon = self.grip.icon.filter(|_| !is_button).map(|icon| {
            icon.draw(theme).debug_selector({
                let region = region.clone();
                move || format!("pane-icon-{region}-{}", icon.name())
            })
        });
        let title = match self.title {
            Title::Name => gives_way_first(div())
                .debug_selector({
                    let region = region.clone();
                    move || format!("pane-name-{region}")
                })
                .truncate()
                .type_style(Type::BaseSemibold)
                .text_color(theme.text_loud)
                .child(self.grip.name.clone())
                .into_any_element(),
            Title::Drawn(el) | Title::Button(el) => el,
        };
        let zoomed = frame.as_ref().and_then(|f| Some(zoom_chip(f, f.0.zoomed?, theme)));
        let row = || div().flex().flex_row().items_center().min_w_0().h_full().gap(px(GAP));
        let header = row()
            .id(SharedString::from(format!("pane-header-{region}")))
            .debug_selector({
                let region = region.clone();
                move || format!("pane-header-{region}")
            })
            .relative()
            .flex_none()
            .w_full()
            .h(px(HEADER_H))
            .pl(px(pad))
            .pr(px(PAD_RIGHT));
        let header = match self.middle {
            // Three columns: the sides share what the middle leaves, equally,
            // and the margin makes up for the pads they stand between being
            // unequal, so it is on the pane's center line.
            Some(middle) => header
                .child(row().flex_1().overflow_hidden().children(icon).child(title).children(self.left))
                .child(gives_way(div(), 0.0).flex().ml(px(PAD_RIGHT - pad)).child(middle))
                .child(
                    row()
                        .flex_1()
                        .gap_0()
                        .child(row().flex_1().justify_end().overflow_hidden().pr(px(GAP)).children(self.right).children(zoomed))
                        .child(more),
                ),
            // One row, so that what gives way first does whichever side it is
            // on. It ends at the ⋮, not a gap before it: a search field's
            // focus ring stands in the gap.
            None => header
                .gap_0()
                .child(
                    row()
                        .flex_1()
                        .overflow_hidden()
                        .pr(px(GAP))
                        .children(icon)
                        .child(title)
                        .children(self.left)
                        // No piece of its own: it takes no gap.
                        .child(div().flex_1().ml(px(-GAP)))
                        .children(self.right)
                        .children(zoomed),
                )
                .child(more),
        };
        let Some(frame) = frame else {
            return header.into_any_element();
        };
        let (grip, controls) = (self.grip, self.controls);
        let line = frame.0.line.map(|color| {
            div()
                .debug_selector(move || format!("pane-line-{region}"))
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(px(1.0))
                .child(card::line(color))
        });
        header
            .children(line)
            .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
                let on_control = controls.borrow().iter().any(|b| b.contains(&ev.position));
                frame.window(cx, |w, cx| {
                    w.pane_header_pressed(&frame.0.spot, window, cx);
                    if !on_control {
                        w.hold_pane(&frame.0.spot, &grip, ev.position);
                    }
                });
            })
            .into_any_element()
    }
}

/// The ⋮ and, while it is open, its menu.
fn render_more(frame: Option<&PaneFrame>, region: &SharedString, own: Vec<MenuEntry>, anchors: Vec<Anchor>, theme: &Theme) -> Div {
    let open = frame.and_then(|f| f.0.menu);
    let button = style::toolbar_icon_button(
        SharedString::from(format!("pane-more-{region}")),
        heroicon(icons::ELLIPSIS_VERTICAL),
        open.is_some(),
        theme,
    )
    .role(Role::Button)
    .aria_label("More")
    .aria_expanded(open.is_some())
    .tooltip(style::tooltip(format!("More ({})", crate::keys::chord_label(&crate::keys::pane_menu_chord()))))
    .children(anchors.iter().map(style::anchor_probe));
    // In a slot narrower than it, as the design has it: the button hangs past
    // the slot's right edge, and its icon stands nearer the pane's.
    let more = div().relative().flex().flex_none().mr(px(-MORE_HANG));
    let Some(frame) = frame else {
        return more.child(button);
    };
    let opens = frame.clone();
    let button = button
        .when(open.is_some(), |d| d.child(style::anchor_probe(&frame.0.anchor)))
        .on_click(move |_, window, cx| {
            let spot = opens.0.spot.clone();
            opens.window(cx, |w, cx| w.open_pane_menu(spot, false, window, cx));
        });
    let menu = open.map(|lit| {
        let mut rows = own;
        let mut commands = command_entries(frame);
        if let Some(first) = commands.first_mut().filter(|_| !rows.is_empty()) {
            first.ruled = true;
        }
        rows.extend(commands);
        let icons = rows.iter().any(|r| r.icon.is_some());
        let children: Vec<AnyElement> = rows
            .iter()
            .enumerate()
            .flat_map(|(ix, entry)| {
                let rule = entry.ruled.then(|| style::menu_divider(theme).into_any_element());
                rule.into_iter().chain([render_entry(entry, lit == Some(ix), icons, frame, theme).into_any_element()])
            })
            .collect();
        *frame.0.rows.borrow_mut() = rows;
        frame.0.drawn.set(true);
        let panel = style::menu_panel("pane-menu", style::MENU_WIDTH, theme)
            .role(Role::Menu)
            .aria_label("Pane menu")
            .children(children);
        let close = frame.clone();
        deferred(
            placed(&frame.0.anchor, panel)
                .gap(MENU_GAP)
                .align_right()
                .on_dismiss(move |_, _, cx| close.window(cx, |w, cx| w.close_pane_menu(cx))),
        )
        .with_priority(1)
    });
    more.child(button).children(menu)
}

/// A row of the menu. `icons`: some row has one, so every label keeps its
/// place.
fn render_entry(entry: &MenuEntry, lit: bool, icons: bool, frame: &PaneFrame, theme: &Theme) -> Stateful<Div> {
    let opaque = theme.opaque();
    let row = match &entry.refused {
        Some(why) => style::disabled_menu_item(entry.id.clone(), theme).tooltip(style::tooltip(why.clone())),
        None => {
            let (run, frame) = (entry.run.clone(), frame.clone());
            style::menu_item(entry.id.clone(), lit, theme).on_click(move |_, window, cx| {
                frame.window(cx, |w, cx| w.close_pane_menu(cx));
                let run = run.clone();
                window.defer(cx, move |window, cx| run(window, cx));
            })
        }
    };
    row.role(Role::MenuItem)
        .aria_label(entry.label.clone())
        .when(icons, |d| {
            d.child(div().flex().flex_none().size(px(20.0)).children(entry.icon.map(|icon| heroicon(icon).text_color(opaque.icon))))
        })
        .child(div().flex_1().min_w_0().truncate().child(entry.label.clone()))
        .children(entry.chord.as_ref().map(|chord| {
            style::hotkey(&crate::keys::chord_text(chord, crate::keys::display_style()), &opaque).text_color(opaque.muted)
        }))
}

/// The zoomed pane's chip: "Zoomed · 3 panes". A click un-zooms.
fn zoom_chip(frame: &PaneFrame, count: usize, theme: &Theme) -> impl IntoElement {
    let frame = frame.clone();
    style::xsmall_button("pane-zoom-chip", format!("Zoomed · {count} panes"), theme)
        .tooltip(style::tooltip("Unzoom Pane"))
        .on_click(move |_, window, cx| {
            let at = frame.0.spot.at.clone();
            frame.window(cx, |w, cx| w.pane_unzoom(&at, window, cx));
        })
}
