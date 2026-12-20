//! The session component: tabs and workspaces, the child cycle and the
//! layout they save and restore.

use std::time::Duration;

/// What a tab's `pump` asks the app to do: window urgency and audible beeps
/// (a toast is the caller's decision — a parked tab keeps its news to itself).
/// Executed by the caller so the tab logic stays borrow-free.
#[derive(Default)]
pub(crate) struct PumpOut {
    /// The window does not have the focus: the only case where the app asks the
    /// window manager for attention.
    pub(crate) urgency: bool,
    pub(crate) beeps: u32,
}

/// Where the user is, from the point of view of one tab. The notification's
/// mark is decided by this, never by who sent it.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Presence {
    /// This tab is the one on screen.
    pub(crate) tab_visible: bool,
    pub(crate) window_focused: bool,
}

impl Presence {
    /// The user is looking at this tab: the mark is an echo (800 ms), not a badge.
    pub(crate) fn watched(self) -> bool {
        self.tab_visible && self.window_focused
    }
}

/// The tab's alert mark: one drawing (the bell on the label), two lifetimes.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum Mark {
    /// Nothing to say.
    None,
    /// The user was watching: shown for `FLASH_DUR` from this instant.
    Fading(std::time::Instant),
    /// The user was elsewhere: stays until the tab is visited.
    UntilVisit,
}

/// How long the mark echoes on a tab the user is already watching: long enough
/// to be seen, short enough not to become a badge. A tab the user is *not*
/// watching keeps its mark until they visit it (`Mark`).
pub(crate) const FLASH_DUR: Duration = Duration::from_millis(800);
