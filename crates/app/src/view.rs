//! The view contract: the types the app and the chrome state build for the
//! renderer, with their own text, so the consumers do not depend on the
//! renderer module.

use tortty_core::term::Progress;
use tortty_core::{Color, Span, Term};

/// `phase` toggles every 500 ms and applies to text with SGR 5; `cursor` already
/// comes resolved by the app (config `cursor_blink` + the program's `CSI 6 q`).
#[derive(Clone, Copy, Default)]
pub struct Blink {
    pub phase: bool,
    pub cursor: bool,
}

/// What the bar needs to know about each tab (the renderer does not know `Tab`).
pub struct TabInfo {
    pub title: String,
    pub ativa: bool,
    /// A BELL nobody acknowledged (`I13`): the badge on the label until the tab
    /// is visited, or the 800 ms highlight when it was watched.
    pub alert: bool,
    /// Progress the program reports about itself (`OSC 9;4`): a bar on the
    /// bottom edge of the tab, under `progress_show = bar`.
    pub progress: Option<Progress>,
    /// The pointer is standing on this tab: the one shade the chrome reacts to
    /// without a press.
    pub hover: bool,
}

/// What a notice is telling the owner: the accent (bar and border) and, on the
/// app's side, how long it stays. Four shades, not a spectrum.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Severity {
    /// A receipt: something worked.
    Ok,
    /// Neither good nor bad: the app saying what it just did (a mode entered, a
    /// view opened). It is not a receipt — nothing was accomplished — and it is
    /// not a warning either.
    Info,
    /// Not the owner's fault, but it costs attention.
    Warn,
    /// Something did not work and the owner may have to act.
    Err,
}

impl Severity {
    /// Palette slot the accent comes from, so a theme with its own palette moves
    /// the toast with it and no key is added for that.
    pub(crate) fn color(self) -> Color {
        match self {
            Severity::Ok => Color::Idx(2),
            // blue carries no judgement: 2, 3 and 1 already mean good,
            // attention and bad, and this shade must not read as any of them
            Severity::Info => Color::Idx(4),
            Severity::Warn => Color::Idx(3),
            Severity::Err => Color::Idx(1),
        }
    }

    /// The same shade in the event log: a warning on screen is a warning in the
    /// file, and a receipt is not one.
    pub fn level(self) -> crate::log::Level {
        match self {
            Severity::Ok | Severity::Info => crate::log::Level::Info,
            Severity::Warn => crate::log::Level::Warn,
            Severity::Err => crate::log::Level::Err,
        }
    }
}

/// The notice as the renderer needs it: own text, like `TabInfo`/`WsCard`, so the
/// app can build it and drop it while the renderer is `&mut`.
pub struct ToastText {
    pub title: String,
    /// Second level, wrapped: what happened, where, which key. Empty is fine.
    pub detail: String,
    pub severity: Severity,
}

/// Everything a frame needs, in one package: the signature of `build`/`render`
/// grew one parameter per slice (tabs, sidebar, toast...).
pub struct Frame<'a> {
    /// Identity of the drawn tab (see `damage`).
    pub tab: u64,
    pub term: &'a Term,
    /// Where the chrome lands, built by the app — the only place that knows the
    /// bar and the sidebar height of this frame (`M-Q`).
    pub metrics: crate::chrome::Metrics,
    pub view_off: usize,
    pub sel: Option<Span>,
    /// The cursor, already resolved to a cell and a shape by whoever owns it:
    /// the program, or copy-mode while the mode lasts (`B76`). `None` = not
    /// shown, and the painter draws nothing.
    pub cursor: Option<crate::chrome::Cursor>,
    pub blink: Blink,
    pub toast: Option<&'a ToastText>,
    pub tabs: Option<&'a [TabInfo]>,
    pub sidebar: Option<&'a [WsCard]>,
    /// First card of the sidebar list to draw (`B42`).
    pub cards_off: usize,
    /// The pointer stands on the divider, or drags it (`B101`): the line
    /// brightens and the cursor becomes the horizontal-resize arrow.
    pub divider_hover: bool,
    /// Ctrl is held: the `OSC 8` links underline themselves.
    pub links: bool,
    /// Copy-mode owns the view: its wheel walks the history on purpose, so the
    /// scrollbar stays even on the alt screen (`B85`).
    pub copy: bool,
    /// The scrollback search (`M-D`): the matches in **view rows**, plus the bar.
    pub search: Option<&'a SearchView>,
    /// The grid's context menu (`M-V`), when it is open.
    pub menu: Option<&'a MenuView>,
}

/// The context menu as the renderer needs it: its geometry, which rows are
/// usable and the one under the pointer.
pub struct MenuView {
    pub layout: crate::chrome::Menu,
    pub enabled: Vec<bool>,
    pub hover: Option<usize>,
}

/// What the renderer needs from the search: the visible matches and the query.
/// `current` is the one `Enter` last landed on.
pub struct SearchView {
    /// `(row in the view, column, length, current)`.
    pub hits: Vec<(usize, usize, usize, bool)>,
    /// What is typed, without the label or the cursor.
    pub query: String,
    /// `1/17` or `no match`; `None` while the query is empty, and then the count
    /// chip is not drawn at all.
    pub count: Option<String>,
}

/// What the sidebar needs from each workspace (I6).
pub struct WsCard {
    /// The name the owner typed (`I8`); empty means never renamed (`B43`).
    pub name: String,
    /// Title of the selected tab — the automatic half of the card.
    pub title: String,
    pub ativa: bool,
    /// A tab of this workspace has an unacknowledged notification (`M-K`).
    pub alert: bool,
    /// Progress of the selected tab (`OSC 9;4`), on the bottom edge of the card:
    /// the same report the tab label shows, so a parked workspace is not blind.
    pub progress: Option<Progress>,
    /// The pointer is standing on this card: the one shade the chrome reacts to
    /// without a press.
    pub hover: bool,
}

/// What to do after a frame (wgpu 30's `get_current_texture` returns an enum
/// instead of a `Result`).
pub enum FrameOutcome {
    Drawn,
    Skipped,
    Reconfigure,
    Fatal,
}

#[cfg(test)]
mod tests {
    use super::Severity;
    use tortty_core::Color;

    /// The info shade is blue, and it is blue *because* it judges nothing: 2, 3
    /// and 1 already mean good, attention and bad, so a mode announcing itself
    /// must not borrow any of them. In the log it is an info line, like a receipt.
    #[test]
    fn the_info_shade_is_blue() {
        assert_eq!(Severity::Info.color(), Color::Idx(4));
        assert_eq!(Severity::Info.level(), crate::log::Level::Info);
        for (shade, slot) in [(Severity::Ok, 2), (Severity::Warn, 3), (Severity::Err, 1)] {
            assert_ne!(
                Severity::Info.color(),
                shade.color(),
                "slot {slot} is taken"
            );
        }
    }
}
