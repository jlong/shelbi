//! Whose size the PTY takes.
//!
//! A client takes the size by typing: the PTY follows the last one to send
//! input. That suits windows of about the same size, and not a phone, where
//! one typed line would squeeze the agent on everyone else's screen. So a
//! client can say when it wants the size instead (the
//! [`size-claim`](shelbi_proto::capability::SIZE_CLAIM) capability). From its
//! first [`SizeClaim`](shelbi_proto::SizeClaim) on it is *explicit*:
//!
//! - what it types doesn't take the size, only a claim does;
//! - its claim ends when it releases it, stops showing the session, or another
//!   client takes the size (someone typing at a desktop, say). In the first two
//!   cases the size goes back to the last client that had it and is still
//!   attached;
//! - while no other kind of client is attached, its size is used unclaimed.
//!
//! With no explicit client around, everything is as it was before there were
//! any: in particular, the PTY keeps its size when the client it follows goes.
//!
//! This only decides. Each method returns the size to give the PTY, if it
//! should change, and [`Shared`](crate::session::Shared) debounces and applies
//! it.

use std::collections::HashMap;

/// Columns and rows.
pub(crate) type Size = (u16, u16);

/// What is known of one connected client.
#[derive(Default)]
struct Client {
    /// The viewport it last reported. A connection that only types (a prompt
    /// handed to an agent) never reports one.
    size: Option<Size>,
    /// Whether it is showing the session (`attach`).
    attached: bool,
    /// Whether it says when it wants the size, rather than taking it by typing.
    explicit: bool,
    /// When it last had the size, as a count of the times it changed hands. 0
    /// is never.
    had_it: u64,
}

/// Which client's size the PTY should take, and the debounce bookkeeping.
#[derive(Default)]
pub(crate) struct Sizing {
    /// The client that holds the size: the last to type, or to claim it.
    active: Option<u64>,
    /// The client whose size was last asked for. Not always the active one:
    /// with none active, the PTY follows whoever reports a size.
    followed: Option<u64>,
    clients: HashMap<u64, Client>,
    /// How often the size has changed hands ([`Client::had_it`]).
    turns: u64,
    /// The size the debouncer should settle on, if different from `applied`.
    pub(crate) target: Option<Size>,
    /// Bumped on every resize request so the debouncer can tell a burst from a
    /// settled value.
    pub(crate) generation: u64,
    /// The size currently applied to the PTY.
    pub(crate) applied: Size,
    /// Set on teardown so the debounce thread exits.
    pub(crate) closed: bool,
}

impl Sizing {
    pub(crate) fn new(applied: Size) -> Self {
        Self { applied, ..Self::default() }
    }

    /// Client `id` sent input, which takes the size unless it is explicit.
    pub(crate) fn typed(&mut self, id: u64) -> Option<Size> {
        let sizeless = {
            let client = self.clients.entry(id).or_default();
            if client.explicit {
                return None;
            }
            client.size.is_none()
        };
        // A prompt handed to the agent has no size to give, so it must not end
        // a claim.
        let explicit_has_it = self.is_explicit(self.active) || self.is_explicit(self.followed);
        if self.active == Some(id) || (sizeless && explicit_has_it) {
            return None;
        }
        self.active = Some(id);
        self.follow(id)
    }

    /// Client `id` reported its viewport.
    pub(crate) fn resized(&mut self, id: u64, size: Size) -> Option<Size> {
        self.clients.entry(id).or_default().size = Some(size);
        let follows = match self.active {
            Some(active) => active == id,
            None => !self.is_explicit(Some(id)) || !self.implicit_attached(),
        };
        if follows { self.follow(id) } else { None }
    }

    /// Client `id` claimed the size.
    pub(crate) fn claimed(&mut self, id: u64) -> Option<Size> {
        self.clients.entry(id).or_default().explicit = true;
        self.active = Some(id);
        self.follow(id)
    }

    /// Client `id` gave the size back, or said before typing anything that it
    /// won't take it that way.
    pub(crate) fn released(&mut self, id: u64) -> Option<Size> {
        self.clients.entry(id).or_default().explicit = true;
        if self.has_it(id) { self.hand_back(id) } else { None }
    }

    /// Client `id` is showing the session from now on.
    pub(crate) fn attached(&mut self, id: u64) -> Option<Size> {
        let client = self.clients.entry(id).or_default();
        client.attached = true;
        // An explicit client's size was in use only for want of another's.
        let another = !client.explicit && client.size.is_some();
        if another && self.active.is_none() && self.is_explicit(self.followed) {
            self.active = Some(id);
            return self.follow(id);
        }
        None
    }

    /// Client `id` stopped showing the session, but is still connected.
    pub(crate) fn detached(&mut self, id: u64) -> Option<Size> {
        let client = self.clients.get_mut(&id)?;
        let was_attached = std::mem::take(&mut client.attached);
        let explicit = client.explicit;
        if self.has_it(id) && (explicit || (was_attached && self.explicit_attached())) {
            return self.hand_back(id);
        }
        None
    }

    /// Client `id` disconnected.
    pub(crate) fn left(&mut self, id: u64) -> Option<Size> {
        let size = self.detached(id);
        self.clients.remove(&id);
        if self.active == Some(id) {
            self.active = None;
        }
        size
    }

    fn has_it(&self, id: u64) -> bool {
        self.active == Some(id) || self.followed == Some(id)
    }

    fn is_explicit(&self, id: Option<u64>) -> bool {
        id.and_then(|id| self.clients.get(&id)).is_some_and(|c| c.explicit)
    }

    fn explicit_attached(&self) -> bool {
        self.clients.values().any(|c| c.attached && c.explicit)
    }

    /// Whether a client that isn't explicit is showing the session at a size.
    fn implicit_attached(&self) -> bool {
        self.clients.values().any(|c| c.attached && !c.explicit && c.size.is_some())
    }

    /// Follow client `id`'s size, once it has reported one.
    fn follow(&mut self, id: u64) -> Option<Size> {
        let client = self.clients.get_mut(&id)?;
        let size = client.size?;
        self.turns += 1;
        client.had_it = self.turns;
        self.followed = Some(id);
        Some(size)
    }

    /// `from` no longer has the size: give it to the attached client that had
    /// it last. An explicit one only gets it when there is no other kind, and
    /// `from` itself only when it is alone. If nobody is attached, the PTY
    /// keeps the size it has.
    fn hand_back(&mut self, from: u64) -> Option<Size> {
        self.active = None;
        self.followed = None;
        let (id, explicit) = self
            .clients
            .iter()
            .filter(|(_, c)| c.attached && c.size.is_some())
            .max_by_key(|(id, c)| (!c.explicit, **id != from, c.had_it, **id))
            .map(|(id, c)| (*id, c.explicit))?;
        // An explicit client doesn't hold what it never claimed, so the next
        // client to come gets the size.
        self.active = (!explicit).then_some(id);
        self.follow(id)
    }

    #[cfg(all(test, unix))]
    pub(crate) fn active(&self) -> Option<u64> {
        self.active
    }

    #[cfg(all(test, unix))]
    pub(crate) fn has_clients(&self) -> bool {
        !self.clients.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESKTOP: u64 = 1;
    const TUI: u64 = 2;
    const PHONE: u64 = 3;
    const TABLET: u64 = 4;
    /// A connection that types without showing the session.
    const PROMPT: u64 = 5;

    const WIDE: Size = (200, 60);
    const MEDIUM: Size = (120, 40);
    const NARROW: Size = (45, 39);
    const NARROW_TURNED: Size = (90, 18);

    /// A session's sizing, and the size its PTY ends up with.
    struct Room {
        sizing: Sizing,
        pty: Size,
    }

    impl Room {
        fn new() -> Self {
            Self { sizing: Sizing::new((80, 24)), pty: (80, 24) }
        }

        fn run(&mut self, step: impl FnOnce(&mut Sizing) -> Option<Size>) -> Size {
            if let Some(size) = step(&mut self.sizing) {
                self.pty = size;
            }
            self.pty
        }

        fn open(&mut self, id: u64, size: Size) -> Size {
            self.run(|s| s.resized(id, size));
            self.run(|s| s.attached(id))
        }

        /// As a phone opens a session: it says first that its typing won't
        /// take the size.
        fn open_explicit(&mut self, id: u64, size: Size) -> Size {
            self.run(|s| s.released(id));
            self.open(id, size)
        }

        fn types(&mut self, id: u64) -> Size {
            self.run(|s| s.typed(id))
        }

        fn claims(&mut self, id: u64) -> Size {
            self.run(|s| s.claimed(id))
        }

        fn releases(&mut self, id: u64) -> Size {
            self.run(|s| s.released(id))
        }

        fn leaves(&mut self, id: u64) -> Size {
            self.run(|s| s.left(id))
        }
    }

    /// A desktop that typed, and a phone beside it.
    fn desktop_and_phone() -> Room {
        let mut room = Room::new();
        room.open(DESKTOP, WIDE);
        room.types(DESKTOP);
        assert_eq!(room.open_explicit(PHONE, NARROW), WIDE);
        room
    }

    #[test]
    fn an_explicit_client_types_without_taking_the_size() {
        let mut room = desktop_and_phone();
        assert_eq!(room.types(PHONE), WIDE);
        assert_eq!(room.run(|s| s.resized(PHONE, NARROW_TURNED)), WIDE, "nor by turning");
    }

    #[test]
    fn a_desktop_that_never_typed_keeps_its_size_too() {
        let mut room = Room::new();
        room.open(DESKTOP, WIDE);
        assert_eq!(room.open_explicit(PHONE, NARROW), WIDE);
        assert_eq!(room.types(PHONE), WIDE);
        assert_eq!(room.claims(PHONE), NARROW);
        assert_eq!(room.releases(PHONE), WIDE);
    }

    #[test]
    fn a_client_that_says_so_late_gives_back_what_it_took() {
        let mut room = Room::new();
        room.open(DESKTOP, WIDE);
        assert_eq!(room.open(PHONE, NARROW), NARROW);
        assert_eq!(room.types(PHONE), NARROW);
        assert_eq!(room.releases(PHONE), WIDE);
    }

    #[test]
    fn a_claim_takes_the_size_and_every_way_out_gives_it_back() {
        type Out = fn(&mut Sizing) -> Option<Size>;
        let ways: [(&str, Out); 3] = [
            ("release", |s| s.released(PHONE)),
            ("detach", |s| s.detached(PHONE)),
            ("disconnect", |s| s.left(PHONE)),
        ];
        for (name, out) in ways {
            let mut room = desktop_and_phone();
            assert_eq!(room.claims(PHONE), NARROW);
            assert_eq!(room.run(|s| s.resized(PHONE, NARROW_TURNED)), NARROW_TURNED, "{name}");
            assert_eq!(room.run(|s| s.resized(DESKTOP, MEDIUM)), NARROW_TURNED, "{name}");
            assert_eq!(room.run(out), MEDIUM, "{name}: at the size the desktop has by now");
            assert_eq!(room.run(|s| s.resized(DESKTOP, WIDE)), WIDE, "{name}: which holds it again");
        }
    }

    #[test]
    fn the_size_goes_back_to_the_last_client_still_attached() {
        let mut room = Room::new();
        room.open(DESKTOP, WIDE);
        room.open(TUI, MEDIUM);
        room.types(TUI);
        room.types(DESKTOP);
        room.open_explicit(PHONE, NARROW);
        assert_eq!(room.claims(PHONE), NARROW);
        assert_eq!(room.releases(PHONE), WIDE, "the desktop typed last");

        room.claims(PHONE);
        assert_eq!(room.leaves(DESKTOP), NARROW, "a claim outlives the others");
        assert_eq!(room.releases(PHONE), MEDIUM, "the desktop is gone");
    }

    #[test]
    fn typing_at_another_client_ends_a_claim() {
        let mut room = desktop_and_phone();
        room.claims(PHONE);
        assert_eq!(room.types(DESKTOP), WIDE);
        assert_eq!(room.types(PHONE), WIDE);
        assert_eq!(room.leaves(PHONE), WIDE);
    }

    #[test]
    fn a_prompt_handed_to_the_agent_ends_no_claim() {
        let mut room = desktop_and_phone();
        room.claims(PHONE);
        assert_eq!(room.types(PROMPT), NARROW);
        assert_eq!(room.leaves(PROMPT), NARROW);
        assert_eq!(room.run(|s| s.resized(PHONE, NARROW_TURNED)), NARROW_TURNED);
        assert_eq!(room.releases(PHONE), WIDE);
    }

    #[test]
    fn alone_an_explicit_client_needs_no_claim() {
        let mut room = Room::new();
        assert_eq!(room.open_explicit(PHONE, NARROW), NARROW);
        assert_eq!(room.types(PHONE), NARROW);
        assert_eq!(room.run(|s| s.resized(PHONE, NARROW_TURNED)), NARROW_TURNED);
        room.claims(PHONE);
        assert_eq!(room.releases(PHONE), NARROW_TURNED, "nobody to give it back to");
        assert_eq!(room.open(DESKTOP, WIDE), WIDE, "until someone else comes");
        assert_eq!(room.leaves(DESKTOP), NARROW_TURNED, "and once they have gone");
    }

    #[test]
    fn a_desktop_gets_its_size_whichever_it_sends_first() {
        let mut room = Room::new();
        room.open_explicit(PHONE, NARROW);
        assert_eq!(room.run(|s| s.attached(DESKTOP)), NARROW);
        assert_eq!(room.run(|s| s.resized(DESKTOP, WIDE)), WIDE);
        assert_eq!(room.run(|s| s.resized(PHONE, NARROW_TURNED)), WIDE);

        // One that was connected all along and shows the session again.
        assert_eq!(room.run(|s| s.detached(DESKTOP)), NARROW_TURNED);
        assert_eq!(room.run(|s| s.attached(DESKTOP)), WIDE);
    }

    #[test]
    fn of_two_explicit_clients_a_release_goes_to_the_other() {
        let mut room = Room::new();
        room.open_explicit(PHONE, NARROW);
        room.open_explicit(TABLET, MEDIUM);
        assert_eq!(room.claims(PHONE), NARROW);
        assert_eq!(room.releases(PHONE), MEDIUM);
        assert_eq!(room.leaves(TABLET), NARROW);
    }

    /// Without an explicit client, exactly what every session did before.
    #[test]
    fn other_clients_take_the_size_by_typing_and_leave_it_as_it_is() {
        let mut room = Room::new();
        assert_eq!(room.open(DESKTOP, WIDE), WIDE);
        assert_eq!(room.open(TUI, MEDIUM), MEDIUM, "nobody has typed yet");
        assert_eq!(room.types(DESKTOP), WIDE);
        assert_eq!(room.run(|s| s.resized(TUI, NARROW)), WIDE);
        assert_eq!(room.types(TUI), NARROW);
        assert_eq!(room.run(|s| s.detached(TUI)), NARROW);
        assert_eq!(room.run(|s| s.resized(DESKTOP, MEDIUM)), NARROW, "a detach keeps its hold");
        assert_eq!(room.leaves(TUI), NARROW, "leaving gives nothing back");
        assert_eq!(room.run(|s| s.resized(DESKTOP, WIDE)), WIDE, "but the hold is gone");
    }

    #[test]
    fn a_size_set_from_outside_stays_when_its_connection_closes() {
        let mut room = desktop_and_phone();
        room.leaves(DESKTOP);
        assert_eq!(room.run(|s| s.resized(PROMPT, MEDIUM)), MEDIUM);
        assert_eq!(room.leaves(PROMPT), MEDIUM);
    }
}
