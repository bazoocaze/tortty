//! The chrome component state: interaction state of the interface around the
//! grid (toast, menu, pointer, drags and wheel).

use std::time::{Duration, Instant};

use crate::view::{Severity, ToastText};

/// A context menu open at the pointer (`M-V`): which rows it lists, what it
/// hangs from, and what it was opened **on**. The rows are [`chrome::Item`]s, so
/// the grid's, a card's and a tab's menu are the same struct with a different
/// list — nothing here knows which menu it is.
pub(crate) struct MenuState {
    /// Where it was opened, in window px: the box hangs from here.
    pub(crate) at: (f64, f64),
    /// The rows, in the order they are drawn and hit. Built per click: the two
    /// picture rows exist only where there is a picture (`B100`).
    pub(crate) items: Vec<crate::chrome::Item>,
    /// Whether the box hangs from a cell or from the pointer itself.
    pub(crate) anchor: crate::chrome::Anchor,
    /// The card or tab it acts on (the grid's menu, the sidebar's empty area and
    /// the bar's strip have no subject).
    pub(crate) subject: Option<usize>,
    /// The `OSC 8` target under the pointer when it opened, if any.
    pub(crate) link: Option<String>,
    /// The picture under the pointer when it opened, if any.
    pub(crate) image: Option<crate::app::ImageTarget>,
    /// `B102`: the query the selection gave, when it fits a search.
    pub(crate) search: Option<String>,
    /// Which rows were usable, decided once: they belong to the click.
    pub(crate) enabled: Vec<bool>,
    /// The row the pointer is on, for the highlight.
    pub(crate) hover: Option<usize>,
}

/// What the pointer says about the lit row of the open menu (`B82`).
#[derive(Debug, PartialEq, Eq)]
enum MenuLit {
    /// Leave the field alone: outside the box the answer belongs to the arrow
    /// keys, and a stray motion must not undo the row `Enter` is about to run.
    Keep,
    /// Nothing is lit: the box's own gutter, or a row that cannot be used — the
    /// screen draws that one dim, so `Enter` falls back to the first usable row.
    Nothing,
    /// The row under the pointer.
    Row(usize),
}

/// What the pointer's answer does to the lit row of the open menu (`B82`).
fn menu_hover(now: crate::chrome::Hit, in_box: bool, enabled: &[bool]) -> MenuLit {
    use crate::chrome::Hit;
    match now {
        Hit::MenuRow(i) => {
            if enabled.get(i).copied().unwrap_or(false) {
                MenuLit::Row(i)
            } else {
                MenuLit::Nothing
            }
        },
        Hit::Menu if in_box => MenuLit::Nothing,
        _ => MenuLit::Keep,
    }
}

struct Toast {
    title: String,
    /// Second level: the line and the key, the path, the text the program sent.
    detail: String,
    severity: Severity,
    /// How long it stays. Comes from the severity — a receipt is read faster
    /// than an error — except for a notification, which keeps the time the badge
    /// floor assumes.
    life: Duration,
    since: Instant,
    /// How many equal messages arrived in a row (the toast adds up, it does not
    /// stack).
    times: u32,
}

impl Toast {
    fn new(title: &str, detail: &str, severity: Severity) -> Toast {
        Toast {
            title: title.to_string(),
            detail: detail.to_string(),
            severity,
            life: match severity {
                Severity::Ok | Severity::Info => TOAST_OK,
                Severity::Warn | Severity::Err => TOAST_LONG,
            },
            since: Instant::now(),
            times: 1,
        }
    }

    /// Same words twice in a row: it is the same notice, and the count is what
    /// grew. The clock is **not** restarted — a program repeating itself must not
    /// pin the box to the screen (`B8`).
    fn same(&self, title: &str, detail: &str) -> bool {
        self.title == title && self.detail == detail
    }

    fn expired(&self) -> bool {
        self.since.elapsed() > self.life
    }
}

/// A receipt is read in a glance: 3 s. A warning or an error carries something to
/// read and act on: 10 s. No key takes the toast out — a notice that vanishes
/// before it can be read is a notice that was never delivered — but a click does,
/// because that is the owner saying they have read it.
const TOAST_OK: Duration = Duration::from_secs(3);
const TOAST_LONG: Duration = Duration::from_secs(10);

/// One card per this long while a drag holds the pointer in the band below the
/// last card (`B55`). Long enough to read the list walking, short enough not to
/// feel stuck; a per-frame step would cross eight workspaces in 130 ms.
const CARD_WALK: Duration = Duration::from_millis(500);

/// Does the pointer's answer to "what are you standing on" ask for a frame?
/// Only a change does, and only a change *onto* the chrome: motion over the
/// grid is the child's business (it may repaint by itself), and moving within
/// the same button is the same tint. Pure, so the transition rule is testable
/// without a window.
fn hover_draws(was: crate::chrome::Hit, now: crate::chrome::Hit) -> bool {
    use crate::chrome::Hit;
    // a menu row is a button too (`B82`): the fill is on the row, so entering,
    // leaving and stepping between rows all ask for the frame
    let on_button = |h: Hit| {
        matches!(
            h,
            Hit::Tab(_) | Hit::Card(_) | Hit::MenuRow(_) | Hit::Divider
        )
    };
    was != now && (on_button(now) || on_button(was))
}

/// Who owns a mouse press: reported to the child, or consumed by the app/chrome.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PressOwner {
    /// Press and release are reported to the child.
    Child,
    /// The press was consumed by the app/chrome; its release does not go to the
    /// child.
    Ours,
}

pub(crate) struct Chrome {
    /// Notice on screen (config error, notification). One at a time: it goes away
    /// alone, with a click, or gives its turn to the next one.
    toast: Option<Toast>,
    /// Notices that arrived while another one was on screen (the python's
    /// revealer had the same queue: an aviso does not overwrite the one being
    /// read).
    toast_queue: Vec<Toast>,
    /// The grid's context menu (`M-V`), when it is open.
    menu: Option<MenuState>,
    /// Tab pressed on the bar, to drag and reorder (I10): index and the x of
    /// the press, so the drag only starts after actually moving.
    bar_press: Option<(usize, f64)>,
    /// Card being dragged on the sidebar: the logical index it sits at now and
    /// the pixel of the press (`B49`). The press point travels with it, like
    /// `bar_press` does, so the 3 px threshold is not spent again by every
    /// motion event.
    card_press: Option<(usize, (f64, f64))>,
    /// Dragging the scrollbar (`M-M`): the press started on the strip, so the
    /// motion belongs to the view and not to the selection.
    scroll_drag: bool,
    /// Dragging the divider between the sidebar and the grid (`B101`): the
    /// sidebar takes the pointer's cell width while this is on.
    divider_drag: bool,
    /// Button that owns each chrome drag (`mouse` protocol code), so releasing
    /// one button does not cancel a drag another button still holds.
    bar_button: Option<u8>,
    card_button: Option<u8>,
    scroll_button: Option<u8>,
    divider_button: Option<u8>,
    /// `B101`: the width the pointer asks for, in cells, not yet applied. The
    /// motion event only marks it; the frame applies it once, with the latest
    /// mark — one reflow per frame, not one per motion event queued.
    divider_want: Option<usize>,
    /// Sidebar width in cells (`B101`): `SIDE_DEFAULT` until the owner drags
    /// the divider, remembered in `window.json` and fitted to the window.
    side_cols: usize,
    /// Instant of the last card click, for the double click (I8).
    card_click: Option<(usize, Instant)>,
    /// First card shown in the sidebar (`B42`): the list is drawn from here, and
    /// the wheel over the column walks it. Without it a workspace past the bottom
    /// of the window exists and cannot be reached by the mouse.
    card_off: usize,
    /// When the drag last walked the card list by itself (`B55`): `Some` while
    /// the pointer rests in a band at one end of the column, and the instant is
    /// the last automatic step — so `CARD_WALK` later it steps again.
    card_walk: Option<Instant>,
    /// Which way the band walks: `1` down from the bottom row, `-1` up from the
    /// top one.
    card_walk_dir: i64,
    /// What the pointer last stood on (`chrome::Hit`), kept so the chrome can
    /// react to motion alone: an inactive tab or card tints under the pointer.
    /// Updated on every move, and the *change* is what asks for the frame —
    /// motion itself never redraws.
    hover: crate::chrome::Hit,
    /// Buttons pressed and their owners, in press order. The key is the
    /// protocol code (`mouse::LEFT`..`mouse::FORWARD`), not a bitmask: back and
    /// forward are 128/129 and do not fit an 8-bit mask.
    holds: Vec<(u8, PressOwner)>,
    /// Last wheel turn handled on the bar (instant and direction). X11 sends
    /// **two** events per notch (press and release), and without this one notch
    /// switches tab and the second undoes it.
    bar_wheel: Option<(Instant, i8)>,
    /// Same dedup for the card list, independent of the bar: a wheel turn on
    /// the sidebar and one on the bar are two notches, not twins.
    card_wheel: Option<(Instant, i8)>,
    /// Travel still owed to the bar, in detents: the fraction of a notch a
    /// touchpad sent that has not become a tab change yet (2026-11-07).
    bar_frac: f32,
    /// Travel still owed to the card list, in detents (a touchpad fraction), for
    /// the same reason as `bar_frac`.
    card_frac: f32,
}

impl Chrome {
    pub(crate) fn new() -> Chrome {
        Chrome {
            toast: None,
            toast_queue: Vec::new(),
            menu: None,
            bar_press: None,
            card_press: None,
            scroll_drag: false,
            divider_drag: false,
            bar_button: None,
            card_button: None,
            scroll_button: None,
            divider_button: None,
            divider_want: None,
            side_cols: crate::chrome::SIDE_DEFAULT,
            card_click: None,
            card_off: 0,
            card_walk: None,
            card_walk_dir: 1,
            hover: crate::chrome::Hit::Grid,
            holds: Vec::new(),
            bar_wheel: None,
            card_wheel: None,
            bar_frac: 0.0,
            card_frac: 0.0,
        }
    }

    /// Shows a notice on screen: a title, an optional detail and a shade. An
    /// equal message in a row becomes a count ("×3"), not a second box — whoever
    /// saves the file ten times does not want ten notices.
    ///
    /// A **different** notice does not overwrite the one being read: it waits in
    /// the queue and takes the screen when its turn comes.
    pub(crate) fn toast(&mut self, title: &str, detail: &str, severity: Severity) {
        self.toast_for(title, detail, severity, None);
    }

    /// Same, with the time on screen chosen by the caller. A notification keeps
    /// the 8 s the badge floor assumes, which is neither the receipt's 3 s nor
    /// the error's 10 s.
    pub(crate) fn toast_for(
        &mut self,
        title: &str,
        detail: &str,
        severity: Severity,
        life: Option<Duration>,
    ) {
        let mut t = Toast::new(title, detail, severity);
        if let Some(life) = life {
            t.life = life;
        }
        // the level of the line is the severity of the box: a warning on screen is
        // a warning in the file, and the area says it was a toast
        crate::log::line(
            severity.level(),
            "toast",
            &format!(
                "{title}{}{detail}",
                if detail.is_empty() { "" } else { " — " }
            ),
        );
        // The same words again — on screen or already waiting — only raise the
        // count; anything else waits behind whatever is being read. A repeat must
        // not restart the clock, or a program that repeats itself pins the box to
        // the screen (`B8`).
        let seen = self
            .toast
            .iter_mut()
            .chain(self.toast_queue.iter_mut())
            .find(|t| t.same(title, detail));
        if let Some(seen) = seen {
            seen.times += 1;
            return;
        }
        self.toast_queue.push(t);
        self.next_toast();
    }

    /// Gives the screen to the next notice when it is free. Called on arrival and
    /// when the visible one leaves.
    fn next_toast(&mut self) {
        if self.toast.is_some() {
            return;
        }
        if let Some(t) = (!self.toast_queue.is_empty()).then(|| self.toast_queue.remove(0)) {
            self.toast = Some(t);
        }
    }

    /// Takes the notice out of the screen (the clock ran out or the owner
    /// clicked) and gives the turn to whatever was waiting.
    pub(crate) fn drop_toast(&mut self) -> bool {
        if self.toast.take().is_none() {
            return false;
        }
        self.next_toast();
        true
    }

    /// Drops the notice when its time on screen is over. The same turn handover
    /// as `drop_toast`, without treating a fresh notice as due.
    pub(crate) fn expire_toast(&mut self) -> bool {
        if !self.toast.as_ref().is_some_and(Toast::expired) {
            return false;
        }
        self.drop_toast()
    }

    /// Toast for the renderer, with the count when there was a repeat.
    pub(crate) fn toast_text(&self) -> Option<ToastText> {
        let t = self.toast.as_ref()?;
        if t.expired() {
            return None;
        }
        let detail = if t.detail.is_empty() {
            String::new()
        } else {
            t.detail.clone()
        };
        let title = if t.times > 1 {
            format!("{} (×{})", t.title, t.times)
        } else {
            t.title.clone()
        };
        Some(ToastText {
            title,
            detail,
            severity: t.severity,
        })
    }

    pub(crate) fn toast_queue_len(&self) -> usize {
        self.toast_queue.len()
    }

    pub(crate) fn toast_debug(&self) -> serde_json::Value {
        self.toast
            .as_ref()
            .filter(|t| !t.expired())
            .map_or(serde_json::Value::Null, |t| {
                serde_json::json!({
                    "title": t.title,
                    "detail": t.detail,
                    "severity": format!("{:?}", t.severity),
                    "times": t.times,
                })
            })
    }

    pub(crate) fn set_menu(&mut self, state: MenuState) {
        self.menu = Some(state);
    }

    pub(crate) fn take_menu(&mut self) -> Option<MenuState> {
        self.menu.take()
    }

    pub(crate) fn close_menu(&mut self) -> bool {
        self.menu.take().is_some()
    }

    pub(crate) fn hover_menu(&mut self, now: crate::chrome::Hit, in_box: bool) -> bool {
        let Some(state) = self.menu.as_mut() else {
            return false;
        };
        let lit = match menu_hover(now, in_box, &state.enabled) {
            MenuLit::Keep => return false,
            MenuLit::Nothing => None,
            MenuLit::Row(i) => Some(i),
        };
        if state.hover == lit {
            return false;
        }
        state.hover = lit;
        true
    }

    pub(crate) fn menu_layout(&self, m: crate::chrome::Metrics) -> Option<crate::chrome::Menu> {
        self.menu
            .as_ref()
            .map(|state| crate::chrome::Menu::build(m, &state.items, state.anchor, state.at))
    }

    pub(crate) fn menu_view(&self, m: crate::chrome::Metrics) -> Option<crate::view::MenuView> {
        let state = self.menu.as_ref()?;
        Some(crate::view::MenuView {
            layout: self.menu_layout(m)?,
            enabled: state.enabled.clone(),
            hover: state.hover,
        })
    }

    pub(crate) fn menu_holds_pointer(&self, m: crate::chrome::Metrics, at: (f64, f64)) -> bool {
        let Some(menu) = self.menu_layout(m) else {
            return false;
        };
        menu.holds(m, at.0, at.1)
    }

    pub(crate) fn menu(&self) -> Option<&MenuState> {
        self.menu.as_ref()
    }

    pub(crate) fn menu_mut(&mut self) -> Option<&mut MenuState> {
        self.menu.as_mut()
    }

    pub(crate) fn side_cols(&self) -> usize {
        self.side_cols
    }

    pub(crate) fn card_off(&self) -> usize {
        self.card_off
    }

    pub(crate) fn hover(&self) -> crate::chrome::Hit {
        self.hover
    }

    pub(crate) fn divider_lit(&self) -> bool {
        self.divider_drag || self.hover == crate::chrome::Hit::Divider
    }

    pub(crate) fn divider_dragging(&self) -> bool {
        self.divider_drag
    }

    pub(crate) fn scroll_dragging(&self) -> bool {
        self.scroll_drag
    }

    pub(crate) fn card_pressing(&self) -> bool {
        self.card_press.is_some()
    }

    pub(crate) fn bar_pressing(&self) -> bool {
        self.bar_press.is_some()
    }

    pub(crate) fn set_hover(&mut self, hit: crate::chrome::Hit) -> bool {
        let frame = hover_draws(self.hover, hit);
        self.hover = hit;
        frame
    }

    pub(crate) fn pointer_left(&mut self) -> bool {
        self.set_hover(crate::chrome::Hit::Grid)
    }

    pub(crate) fn release_drags(&mut self) -> bool {
        let mut changed = self.bar_press.take().is_some();
        changed |= self.card_press.take().is_some();
        changed |= self.card_walk.take().is_some();
        changed |= std::mem::take(&mut self.scroll_drag);
        changed |= std::mem::take(&mut self.divider_drag);
        self.bar_button = None;
        self.card_button = None;
        self.scroll_button = None;
        self.divider_button = None;
        changed
    }

    /// Releases only the chrome drags owned by `button`: another button's drag
    /// is not its business.
    pub(crate) fn release_drags_for(&mut self, button: u8) -> bool {
        let mut changed = false;
        if self.bar_button == Some(button) {
            changed |= self.bar_press.take().is_some();
            self.bar_button = None;
        }
        if self.card_button == Some(button) {
            changed |= self.card_press.take().is_some();
            changed |= self.card_walk.take().is_some();
            self.card_button = None;
        }
        if self.scroll_button == Some(button) {
            changed |= std::mem::take(&mut self.scroll_drag);
            self.scroll_button = None;
        }
        if self.divider_button == Some(button) {
            changed |= std::mem::take(&mut self.divider_drag);
            self.divider_button = None;
        }
        changed
    }

    /// A press on a sidebar card: switches workspace (`I9`), and the second
    /// press on the same card inside 400 ms opens the rename (`I8`). One copy,
    /// used by both mouse paths — the card is chrome and does not go silent
    /// because the child asked for the mouse (`?1000/1002/1003`).
    pub(crate) fn press_card(
        &mut self,
        i: usize,
        at: (f64, f64),
        now: Instant,
        button: u8,
    ) -> bool {
        self.bar_press = None;
        self.bar_button = None;
        self.card_walk = None;
        // the drag and the double click belong to the left button; another
        // button only chooses the workspace
        if button != crate::mouse::LEFT {
            self.card_press = None;
            self.card_button = None;
            self.card_click = None;
            return false;
        }
        // the drag starts from here (`B49`); it only moves after 3 px, so the
        // double click that renames is never a drag by accident
        self.card_press = Some((i, at));
        self.card_button = Some(button);
        let double = self.card_click.is_some_and(|(j, when)| {
            j == i && now.saturating_duration_since(when).as_millis() < 400
        });
        self.card_click = Some((i, now));
        if double {
            self.card_click = None;
            true
        } else {
            false
        }
    }

    /// A press on the tab bar: switches tab (it does not select text) and keeps
    /// the press for the reorder drag (`I10`). Same rule as `press_card`.
    pub(crate) fn press_tab(&mut self, i: usize, x: f64, button: u8) {
        self.card_press = None;
        self.card_button = None;
        self.card_walk = None;
        self.bar_press = None;
        self.bar_button = None;
        // only the left button starts the reorder drag
        if button == crate::mouse::LEFT {
            self.bar_press = Some((i, x));
            self.bar_button = Some(button);
        }
    }

    pub(crate) fn start_divider_drag(&mut self, button: u8) {
        self.divider_drag = true;
        self.divider_button = Some(button);
    }

    /// A non-left press on the divider does not start the resize, and only
    /// touches the divider: a drag of another button still held is not its
    /// business.
    pub(crate) fn clear_divider_drag(&mut self) {
        self.divider_drag = false;
        self.divider_button = None;
    }

    /// Cancels the divider drag only when `button` is the one holding it.
    pub(crate) fn clear_divider_drag_for(&mut self, button: u8) {
        if self.divider_button == Some(button) {
            self.clear_divider_drag();
        }
    }

    pub(crate) fn start_scroll_drag(&mut self, button: u8) {
        self.scroll_drag = true;
        self.scroll_button = Some(button);
    }

    pub(crate) fn clear_bar_press(&mut self) {
        self.bar_press = None;
        self.bar_button = None;
    }

    /// Records a press's owner; a repeated press of the same button replaces
    /// its owner and keeps the order of the others.
    pub(crate) fn record_press(&mut self, button: u8, owner: PressOwner) {
        if let Some(slot) = self.holds.iter_mut().find(|(b, _)| *b == button) {
            slot.1 = owner;
        } else {
            self.holds.push((button, owner));
        }
    }

    /// Removes the press of `button` and returns its owner, if any.
    pub(crate) fn release_press(&mut self, button: u8) -> Option<PressOwner> {
        let i = self.holds.iter().position(|(b, _)| *b == button)?;
        Some(self.holds.remove(i).1)
    }

    /// First button held by the child, in press order: the one motion reports.
    pub(crate) fn held_child(&self) -> Option<u8> {
        self.holds
            .iter()
            .find(|(_, owner)| *owner == PressOwner::Child)
            .map(|(b, _)| *b)
    }

    /// Whether any button is recorded as held, the child's or ours.
    pub(crate) fn has_held(&self) -> bool {
        !self.holds.is_empty()
    }

    /// Whether the child holds any button; an `Ours` press does not block the
    /// local escapes.
    pub(crate) fn has_held_child(&self) -> bool {
        self.holds
            .iter()
            .any(|(_, owner)| *owner == PressOwner::Child)
    }

    /// Drains the child-held buttons in press order for a focus-loss release;
    /// clears the whole registry, `Ours` included.
    pub(crate) fn drain_holds(&mut self) -> Vec<u8> {
        let lost: Vec<u8> = self
            .holds
            .iter()
            .filter(|(_, owner)| *owner == PressOwner::Child)
            .map(|(b, _)| *b)
            .collect();
        self.holds.clear();
        lost
    }

    /// Reorder drag on the bar (I10): moved one tab width with the button held
    /// on the bar, the tab changes place. It only really moves after passing
    /// half of its own label (otherwise it wobbles).
    pub(crate) fn bar_drag(
        &mut self,
        cursor_x: f64,
        tabs: usize,
        layout: &crate::chrome::Layout,
    ) -> Option<(usize, usize)> {
        let (i, x0) = self.bar_press?;
        // where the press started and where we are: x pixel of tab i in the drag
        // (`M-Q`: the width is the bar's, bell included)
        let [_, width] = layout.tab_slot(i)?;
        let width = f64::from(width);
        let dx = cursor_x - x0;
        let step = width.max(f64::from(layout.m.cw));
        // the destination and the press point that goes with it: with the press
        // point fixed, every following motion event would spend the same travel
        // again and a hand that barely moved would walk the tab to the end of
        // the bar (2026-11-07)
        let (dest, consumed) = crate::mouse::drag_crossed(i, tabs, step, dx);
        if dest == i {
            return None;
        }
        self.bar_press = Some((dest, x0 + consumed));
        Some((i, dest))
    }

    /// The strip at each end of the column where a drag walks the list (`B55`):
    /// the free row below the cards walks down, the bar's row and the first card
    /// row walk up.
    ///
    /// The bottom one is a place of its own — no card is drawn there — so pushing
    /// the pointer past the last card scrolls, and being **on** a card still
    /// means "drop it here". Above the first card there is no such room (the
    /// cards start at the top of the column), so the walk up takes the first
    /// card's top row too, and everything above it, up to the window's edge:
    /// a hand that drags to the top of the window finds it.
    fn card_band(&self, x: f64, y: f64, layout: &crate::chrome::Layout, ws: usize) -> Option<i64> {
        let m = layout.m;
        let (ch, pad) = (m.ch, m.pad);
        let side = f64::from(m.side);
        if side <= 0.0
            || self.card_press.is_none()
            || x < f64::from(pad)
            || x >= f64::from(pad) + side
        {
            return None;
        }
        let top = f64::from(pad) + f64::from(m.bar);
        let visible = m.cards_visible();
        let cards_end = top + visible as f64 * f64::from(ch) * 2.4;
        if y >= cards_end {
            return (self.card_off + visible < ws).then_some(1);
        }
        if y < top + f64::from(ch) {
            return (self.card_off > 0).then_some(-1);
        }
        None
    }

    /// Reorder drag on the sidebar (`B49`): while the button is held on a card,
    /// the card under the pointer is the place the dragged one takes — the list
    /// moves as the hand passes, which is the one feedback that says where it
    /// will land.
    ///
    /// Nothing is auto-scrolled except at the two ends of the column, where a
    /// row is the way to walk it (`B55`): the order only changes over a card,
    /// because a place has to be named by one.
    pub(crate) fn card_drag(
        &mut self,
        x: f64,
        y: f64,
        layout: &crate::chrome::Layout,
        ws: usize,
        now: Instant,
    ) -> Option<(usize, usize)> {
        let (i, (px, py)) = self.card_press?;
        if (x - px).abs() <= 3.0 && (y - py).abs() <= 3.0 {
            return None;
        }
        // `B55`: in the row at either end the list walks by itself, one card per
        // `CARD_WALK`, so a workspace can be moved to a place that is off the
        // column. The order does not change while it walks: a place is a card
        // under the pointer, and the row is on the card the walk covers — the
        // drop happens on the way back, over the card that came into sight.
        if let Some(dir) = self.card_band(x, y, layout, ws) {
            // crossing from one row to the other keeps the cadence going
            self.card_walk_dir = dir;
            self.card_walk.get_or_insert(now);
            return None;
        }
        self.card_walk = None;
        // off the column (or past the last card) the drag does not move: the
        // pointer has to be over a card to mean a place
        let dest = layout.card_at(x, y)?;
        if dest == i {
            return None;
        }
        self.card_press = Some((dest, (px, py)));
        Some((i, dest))
    }

    /// Drag of the divider (`B101`): the sidebar takes the width the pointer's
    /// cell names, in whole cells — at least `SIDE_MIN` and leaving the grid
    /// `CONTENT_MIN` columns while the window has them.
    pub(crate) fn divider_drag_to(&mut self, x: f64, cw: f32, pad: f32) {
        self.divider_want = Some(crate::chrome::side_at(x, pad, cw));
    }

    /// `B101`: applies the width the drag marked, once per frame. Called from
    /// `redraw`, so a burst of motion events between two frames folds into one
    /// reflow at the newest target instead of one reflow per event.
    pub(crate) fn apply_divider(
        &mut self,
        fit: Option<(u32, u32, f32, f32)>,
    ) -> Option<(u32, u32)> {
        let want = self.divider_want.take()?;
        let (w, h, pad, cw) = fit?;
        let next = crate::chrome::side_fit(want, w as f32, pad, cw);
        if next == self.side_cols {
            return None;
        }
        self.side_cols = next;
        Some((w, h))
    }

    /// Walks the sidebar card list by `delta` cards, clamped to it (`B42`).
    pub(crate) fn scroll_cards(&mut self, delta: i64, ws: usize, visible: usize) -> bool {
        let max = ws.saturating_sub(visible);
        let at = (self.card_off as i64 + delta).clamp(0, max as i64);
        #[allow(clippy::cast_sign_loss)] // clamped to `0..=max` above
        let at = at as usize;
        if at == self.card_off {
            false
        } else {
            self.card_off = at;
            true
        }
    }

    /// Steps the list once when the drag has rested in the band long enough
    /// (`B55`), and answers when the next step is due — `None` when no drag is
    /// walking, so the loop has nothing to wake up for.
    pub(crate) fn card_walk_tick(
        &mut self,
        now: Instant,
        ws: usize,
        visible: usize,
    ) -> (Option<Instant>, bool) {
        let Some(at) = self.card_walk else {
            return (None, false);
        };
        if now.saturating_duration_since(at) >= CARD_WALK {
            self.card_walk = Some(now);
            self.scroll_cards(self.card_walk_dir, ws, visible);
            (self.card_walk.map(|at| at + CARD_WALK), true)
        } else {
            (self.card_walk.map(|at| at + CARD_WALK), false)
        }
    }

    /// Keeps the offset inside the list: closing a workspace or growing the
    /// window can leave it past the end (`B42`).
    pub(crate) fn clamp_cards(&mut self, ws: usize, visible: usize) {
        if ws == 0 {
            self.card_off = 0;
            return;
        }
        let max = ws.saturating_sub(visible);
        self.card_off = self.card_off.min(max);
    }

    /// Scrolls the list the least it takes to put card `i` in it (`B42`):
    /// switching workspace by keyboard must not leave the card out of sight.
    pub(crate) fn reveal_card(&mut self, i: usize, visible: usize) {
        let n = visible;
        if i < self.card_off {
            self.card_off = i;
        } else if i >= self.card_off + n {
            self.card_off = i + 1 - n;
        }
    }

    pub(crate) fn set_side_cols(&mut self, cols: usize) {
        self.side_cols = cols;
    }

    pub(crate) fn card_notches(&mut self, lines: f32) -> i32 {
        crate::mouse::wheel_notches(&mut self.card_frac, &mut self.card_wheel, lines)
    }

    pub(crate) fn bar_notches(&mut self, lines: f32) -> i32 {
        crate::mouse::wheel_notches(&mut self.bar_frac, &mut self.bar_wheel, lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A receipt, a warning and an error do not share the time on screen: the
    /// first is read in a glance, the others carry something to act on.
    #[test]
    fn an_error_stays_longer_than_a_receipt() {
        let ok = Toast::new("Opening", "https://x", Severity::Ok);
        let err = Toast::new("Link failed", "xdg-open: no method", Severity::Err);
        let warn = Toast::new("Security warning", "debug socket enabled", Severity::Warn);
        // a mode announcing itself has nothing to act on, so it is read like a
        // receipt: it stays as long as a glance takes
        let info = Toast::new("Copy mode", "", Severity::Info);
        assert_eq!(ok.life, TOAST_OK);
        assert_eq!(err.life, TOAST_LONG);
        assert_eq!(warn.life, TOAST_LONG);
        assert_eq!(info.life, TOAST_OK);
        assert!(ok.life < warn.life);
    }

    /// Two notices are the same only when both lines are: the title alone would
    /// merge "link refused" of two different links into one count.
    #[test]
    fn the_same_notice_needs_both_lines() {
        let t = Toast::new("Link refused", "http://a", Severity::Err);
        assert!(t.same("Link refused", "http://a"));
        assert!(!t.same("Link refused", "http://b"), "another link");
        assert!(!t.same("Link failed", "http://a"), "another title");
    }

    #[test]
    fn equal_notices_add_up_and_keep_the_clock() {
        let mut c = Chrome::new();
        c.toast("Saved", "a.conf", Severity::Ok);
        let since = c.toast.as_ref().expect("on screen").since;
        c.toast("Saved", "a.conf", Severity::Ok);
        let t = c.toast.as_ref().expect("still on screen");
        assert_eq!(t.times, 2, "the count is what grew");
        assert_eq!(t.since, since, "the clock is not restarted");
        assert_eq!(c.toast_queue_len(), 0);
    }

    #[test]
    fn the_queue_gives_the_screen_one_notice_at_a_time() {
        let mut c = Chrome::new();
        c.toast("A", "", Severity::Ok);
        c.toast("B", "", Severity::Ok);
        assert_eq!(
            c.toast.as_ref().map(|t| t.title.as_str()),
            Some("A"),
            "the first stays on screen"
        );
        assert_eq!(c.toast_queue_len(), 1, "the second waits");
        assert!(c.drop_toast());
        assert_eq!(
            c.toast.as_ref().map(|t| t.title.as_str()),
            Some("B"),
            "the next takes the screen"
        );
        assert_eq!(c.toast_queue_len(), 0);
    }

    /// `B82`: what the pointer does to the open menu's lit row. A row hands its
    /// index, a row that cannot be used lights nothing (the screen draws it dim
    /// and `Enter` must not run it), the box's gutter lights nothing, and outside
    /// the box the answer is left to the arrow keys.
    #[test]
    fn the_menu_lights_a_row_the_pointer_stands_on() {
        use crate::chrome::Hit;
        let enabled = [false, true, false, true];
        assert_eq!(
            menu_hover(Hit::MenuRow(1), false, &enabled),
            MenuLit::Row(1)
        );
        assert_eq!(
            menu_hover(Hit::MenuRow(3), false, &enabled),
            MenuLit::Row(3)
        );
        // the row that cannot be used: nothing lit, so `Enter` falls back to the
        // first usable one instead of running an invisible index
        assert_eq!(
            menu_hover(Hit::MenuRow(0), true, &enabled),
            MenuLit::Nothing
        );
        assert_eq!(
            menu_hover(Hit::MenuRow(2), true, &enabled),
            MenuLit::Nothing
        );
        // the box's own gutter, and the world outside it
        assert_eq!(menu_hover(Hit::Menu, true, &enabled), MenuLit::Nothing);
        assert_eq!(menu_hover(Hit::Menu, false, &enabled), MenuLit::Keep);
        assert_eq!(menu_hover(Hit::Grid, false, &enabled), MenuLit::Keep);
        // an index the list does not have is not a usable row either
        assert_eq!(
            menu_hover(Hit::MenuRow(9), true, &enabled),
            MenuLit::Nothing
        );
    }

    #[test]
    fn the_menu_take_hands_the_press_state_once() {
        let mut c = Chrome::new();
        c.set_menu(MenuState {
            at: (1.0, 2.0),
            items: Vec::new(),
            anchor: crate::chrome::Anchor::Pointer,
            subject: None,
            link: None,
            image: None,
            search: None,
            enabled: Vec::new(),
            hover: None,
        });
        assert!(c.menu().is_some());
        assert!(c.take_menu().is_some(), "the press takes it once");
        assert!(c.take_menu().is_none(), "and nothing is left behind");
    }

    #[test]
    fn the_menu_hover_reports_only_a_changed_row() {
        use crate::chrome::Hit;
        let mut c = Chrome::new();
        c.set_menu(MenuState {
            at: (0.0, 0.0),
            items: Vec::new(),
            anchor: crate::chrome::Anchor::Pointer,
            subject: None,
            link: None,
            image: None,
            search: None,
            enabled: vec![false, true, false, true],
            hover: None,
        });
        assert!(!c.hover_menu(Hit::Grid, false), "outside the box keeps it");
        assert!(c.hover_menu(Hit::MenuRow(1), false));
        assert_eq!(c.menu().and_then(|s| s.hover), Some(1));
        assert!(!c.hover_menu(Hit::MenuRow(1), false), "same row, same tint");
        assert!(c.hover_menu(Hit::MenuRow(0), false));
        assert_eq!(c.menu().and_then(|s| s.hover), None);
        assert!(!c.hover_menu(Hit::Menu, true), "nothing was already lit");
        assert!(c.hover_menu(Hit::MenuRow(3), false));
        assert_eq!(c.menu().and_then(|s| s.hover), Some(3));
    }

    #[test]
    fn an_expired_notice_leaves_on_expire_toast() {
        let mut c = Chrome::new();
        c.toast("A", "", Severity::Ok);
        c.toast("B", "", Severity::Ok);
        let t = c.toast.as_mut().expect("on screen");
        t.since = Instant::now()
            .checked_sub(t.life + Duration::from_secs(1))
            .expect("the clock goes back");
        assert!(c.expire_toast(), "the old notice leaves");
        assert_eq!(
            c.toast.as_ref().map(|t| t.title.as_str()),
            Some("B"),
            "the next takes the turn"
        );
        assert!(!c.expire_toast(), "a fresh notice is not expired");
    }

    /// The hover tint lives on the chrome's reaction to motion: a frame is
    /// asked for exactly when the pointer moves *onto* or *off* a button —
    /// never for motion inside one button, and never for the grid alone.
    #[test]
    fn the_hover_frame_follows_the_pointer_crossing_a_button() {
        use crate::chrome::Hit;
        let grid = Hit::Grid;
        let (tab0, tab1, card0) = (Hit::Tab(0), Hit::Tab(1), Hit::Card(0));
        // crossing onto a button, and from one button to another
        assert!(hover_draws(grid, tab0));
        assert!(hover_draws(grid, card0));
        assert!(hover_draws(grid, Hit::Divider), "the divider brightens");
        assert!(hover_draws(Hit::Divider, grid), "and dims back");
        assert!(hover_draws(tab0, tab1), "a different button is a change");
        assert!(hover_draws(tab0, card0));
        // leaving: the tint must come back off
        assert!(hover_draws(tab0, grid));
        // motion the chrome does not paint
        assert!(!hover_draws(grid, Hit::Bar));
        assert!(!hover_draws(Hit::Scrollbar, grid));
        // inside the same button: same answer, same tint, no frame
        assert!(!hover_draws(tab0, tab0));
    }

    /// `B82`: a row of the open menu is a button — the pointer entering it,
    /// leaving it and stepping to the next row all repaint, and the box's own
    /// padding is not a row.
    #[test]
    fn the_menu_row_repaints_like_a_button() {
        use crate::chrome::Hit;
        let (row0, row1) = (Hit::MenuRow(0), Hit::MenuRow(1));
        assert!(hover_draws(Hit::Menu, row0));
        assert!(hover_draws(row0, Hit::Menu));
        assert!(hover_draws(row0, row1), "the next row is another tint");
        // and the menu takes the pointer from the chrome under it
        assert!(hover_draws(Hit::Tab(0), row0));
        assert!(!hover_draws(row0, row0));
    }

    #[test]
    fn pointer_leave_only_clears_hover_and_a_release_ends_every_drag() {
        let mut c = Chrome::new();
        let now = Instant::now();
        c.bar_press = Some((1, 20.0));
        c.card_press = Some((2, (30.0, 40.0)));
        c.card_walk = Some(now);
        c.scroll_drag = true;
        c.divider_drag = true;
        c.record_press(crate::mouse::LEFT, PressOwner::Ours);
        c.hover = crate::chrome::Hit::Tab(1);
        assert!(c.pointer_left(), "leaving a button asks for the frame");
        assert_eq!(c.hover(), crate::chrome::Hit::Grid, "nothing hovered");
        // the pointer leave is not the release: a held button keeps its drag
        assert!(c.has_held(), "the held button survives the leave");
        assert!(c.bar_press.is_some());
        assert!(c.card_press.is_some());
        assert!(c.release_drags(), "the release ends every drag");
        assert!(c.bar_press.is_none());
        assert!(c.card_press.is_none());
        assert!(c.card_walk.is_none());
        assert!(!c.scroll_drag);
        assert!(!c.divider_drag);
        assert!(!c.release_drags(), "repeating the release is a no-op");
    }

    #[test]
    fn clearing_the_divider_drag_leaves_the_other_drags_alone() {
        let mut c = Chrome::new();
        c.bar_press = Some((1, 20.0));
        c.card_press = Some((2, (30.0, 40.0)));
        c.card_walk = Some(Instant::now());
        c.scroll_drag = true;
        c.divider_drag = true;
        c.clear_divider_drag();
        assert!(!c.divider_drag);
        assert_eq!(c.bar_press, Some((1, 20.0)));
        assert_eq!(c.card_press, Some((2, (30.0, 40.0))));
        assert!(c.card_walk.is_some());
        assert!(c.scroll_drag);
    }

    #[test]
    fn the_second_press_on_a_card_inside_400_ms_is_the_rename() {
        let mut c = Chrome::new();
        let t0 = Instant::now();
        assert!(
            !c.press_card(1, (10.0, 20.0), t0, crate::mouse::LEFT),
            "the first press selects"
        );
        assert!(c.press_card(
            1,
            (11.0, 21.0),
            t0 + Duration::from_millis(100),
            crate::mouse::LEFT
        ));
        assert!(
            !c.press_card(
                1,
                (12.0, 22.0),
                t0 + Duration::from_millis(600),
                crate::mouse::LEFT
            ),
            "past 400 ms it selects again"
        );
    }

    fn layout(ws: usize, card_off: usize) -> crate::chrome::Layout {
        crate::chrome::Layout::build(
            crate::chrome::Metrics {
                cw: 10.0,
                ch: 20.0,
                pad: 4.0,
                bar: 0.0,
                side: 40.0,
                cols: 20,
                rows: 10,
            },
            &[],
            ws,
            card_off,
        )
    }

    #[test]
    fn the_card_drag_waits_for_more_than_3_pixels() {
        let mut c = Chrome::new();
        let now = Instant::now();
        assert!(!c.press_card(0, (20.0, 20.0), now, crate::mouse::LEFT));
        let l = layout(3, 0);
        assert!(
            c.card_drag(23.0, 23.0, &l, 3, now).is_none(),
            "3 px is not a drag yet"
        );
        assert_eq!(c.card_press, Some((0, (20.0, 20.0))));
        let moved = c.card_drag(20.0, 60.0, &l, 3, now);
        assert_eq!(moved, Some((0, 1)), "past the threshold it drops on card 1");
        assert_eq!(c.card_press, Some((1, (20.0, 20.0))));
    }

    #[test]
    fn only_the_left_button_arms_the_card_drag_or_the_double_click() {
        let mut c = Chrome::new();
        let t0 = Instant::now();
        assert!(!c.press_card(1, (10.0, 20.0), t0, crate::mouse::MIDDLE));
        assert!(!c.card_pressing());
        assert!(
            !c.press_card(
                1,
                (10.0, 20.0),
                t0 + Duration::from_millis(100),
                crate::mouse::MIDDLE
            ),
            "two middle presses are not a rename"
        );
        assert!(!c.card_pressing());
        c.press_tab(0, 10.0, crate::mouse::MIDDLE);
        assert!(!c.bar_pressing());
        assert!(!c.press_card(1, (10.0, 20.0), t0, crate::mouse::LEFT));
        assert!(c.card_pressing(), "the left button still starts the drag");
        c.press_tab(0, 10.0, crate::mouse::LEFT);
        assert!(c.bar_pressing(), "and the tab drag");
        let mut c = Chrome::new();
        assert!(!c.press_card(0, (10.0, 20.0), t0, crate::mouse::LEFT));
        assert!(!c.press_card(
            0,
            (10.0, 20.0),
            t0 + Duration::from_millis(100),
            crate::mouse::MIDDLE
        ));
        assert!(
            !c.press_card(
                0,
                (10.0, 20.0),
                t0 + Duration::from_millis(200),
                crate::mouse::LEFT
            ),
            "a non-left press clears the double-click timer"
        );
    }

    #[test]
    fn the_divider_want_is_applied_once_and_fitted() {
        let mut c = Chrome::new();
        c.divider_drag_to(200.0, 10.0, 4.0);
        let want = crate::chrome::side_at(200.0, 4.0, 10.0);
        assert_eq!(c.divider_want, Some(want));
        assert_eq!(c.apply_divider(None), None);
        assert_eq!(c.divider_want, None, "no renderer still discards the want");
        c.divider_drag_to(250.0, 10.0, 4.0);
        let want = crate::chrome::side_at(250.0, 4.0, 10.0);
        let fit = Some((1000, 600, 4.0, 10.0));
        assert_eq!(c.apply_divider(fit), Some((1000, 600)));
        assert_eq!(
            c.side_cols(),
            crate::chrome::side_fit(want, 1000.0, 4.0, 10.0)
        );
        assert_eq!(c.divider_want, None);
        assert_eq!(c.apply_divider(fit), None, "applied once");
    }

    #[test]
    fn the_card_list_clamps_and_reveals() {
        let mut c = Chrome::new();
        assert!(!c.scroll_cards(-1, 10, 3), "already at the top");
        assert!(c.scroll_cards(1, 10, 3));
        assert_eq!(c.card_off(), 1);
        assert!(c.scroll_cards(100, 10, 3), "clamped to the last page");
        assert_eq!(c.card_off(), 7);
        assert!(!c.scroll_cards(1, 10, 3), "already at the bottom");
        c.reveal_card(0, 3);
        assert_eq!(c.card_off(), 0);
        c.reveal_card(5, 3);
        assert_eq!(c.card_off(), 3);
        c.reveal_card(4, 3);
        assert_eq!(c.card_off(), 3);
        c.card_off = 10;
        c.clamp_cards(5, 3);
        assert_eq!(c.card_off(), 2);
        c.clamp_cards(0, 3);
        assert_eq!(c.card_off(), 0, "no tabs leaves no offset");
    }

    #[test]
    fn a_press_owner_belongs_to_one_button_and_survives_the_other_release() {
        use PressOwner::{Child, Ours};
        let mut c = Chrome::new();
        c.record_press(crate::mouse::LEFT, Child);
        c.record_press(crate::mouse::RIGHT, Child);
        assert_eq!(c.release_press(crate::mouse::LEFT), Some(Child));
        assert_eq!(c.held_child(), Some(crate::mouse::RIGHT));
        assert!(c.has_held_child());
        c.record_press(crate::mouse::LEFT, Ours);
        assert_eq!(c.held_child(), Some(crate::mouse::RIGHT));
        assert_eq!(c.release_press(crate::mouse::RIGHT), Some(Child));
        assert!(!c.has_held_child(), "only the Ours press remains");
        assert_eq!(c.release_press(crate::mouse::LEFT), Some(Ours));
        assert_eq!(c.release_press(crate::mouse::LEFT), None);
    }

    #[test]
    fn a_held_button_is_tracked_for_any_owner_until_its_release() {
        use PressOwner::{Child, Ours};
        let mut c = Chrome::new();
        assert!(!c.has_held(), "no press yet");
        c.record_press(crate::mouse::LEFT, Child);
        assert!(c.has_held());
        c.record_press(crate::mouse::RIGHT, Ours);
        assert!(c.has_held());
        assert_eq!(c.release_press(crate::mouse::LEFT), Some(Child));
        assert!(c.has_held(), "the Ours press still holds");
        assert_eq!(c.release_press(crate::mouse::RIGHT), Some(Ours));
        assert!(!c.has_held());
        c.record_press(crate::mouse::MIDDLE, Child);
        assert_eq!(c.drain_holds(), vec![crate::mouse::MIDDLE]);
        assert!(!c.has_held(), "drain clears the registry");
    }

    #[test]
    fn an_ours_press_does_not_erase_a_child_button() {
        use PressOwner::{Child, Ours};
        let mut c = Chrome::new();
        c.record_press(crate::mouse::LEFT, Child);
        c.record_press(crate::mouse::RIGHT, Ours);
        assert_eq!(c.held_child(), Some(crate::mouse::LEFT));
        assert_eq!(c.release_press(crate::mouse::RIGHT), Some(Ours));
        assert_eq!(c.held_child(), Some(crate::mouse::LEFT));
    }

    #[test]
    fn a_repeat_press_replaces_the_owner_and_keeps_the_order() {
        use PressOwner::{Child, Ours};
        let mut c = Chrome::new();
        c.record_press(crate::mouse::LEFT, Child);
        c.record_press(crate::mouse::RIGHT, Child);
        c.record_press(crate::mouse::LEFT, Ours);
        assert_eq!(c.held_child(), Some(crate::mouse::RIGHT));
        assert_eq!(c.release_press(crate::mouse::LEFT), Some(Ours));
        assert_eq!(c.release_press(crate::mouse::RIGHT), Some(Child));
    }

    #[test]
    fn drain_holds_returns_only_child_buttons_in_press_order_and_clears_all() {
        use PressOwner::{Child, Ours};
        let mut c = Chrome::new();
        c.record_press(crate::mouse::RIGHT, Ours);
        c.record_press(crate::mouse::MIDDLE, Child);
        c.record_press(crate::mouse::LEFT, Child);
        assert_eq!(
            c.drain_holds(),
            vec![crate::mouse::MIDDLE, crate::mouse::LEFT]
        );
        assert_eq!(c.held_child(), None);
        assert!(!c.has_held_child());
        assert_eq!(c.release_press(crate::mouse::RIGHT), None, "Ours cleared");
    }

    #[test]
    fn releasing_one_button_keeps_a_drag_owned_by_another() {
        use crate::mouse::{LEFT, RIGHT};
        let mut c = Chrome::new();
        let now = Instant::now();
        c.press_card(0, (20.0, 20.0), now, LEFT);
        // a Right press on a toast starts no drag and must not end Left's card
        assert!(!c.release_drags_for(RIGHT));
        assert!(c.card_press.is_some(), "Left still holds the card");
        c.start_scroll_drag(RIGHT);
        assert!(c.release_drags_for(RIGHT));
        assert!(!c.scroll_drag);
        assert!(c.card_press.is_some(), "Left's card drag survived");
        assert!(c.release_drags_for(LEFT));
        assert!(c.card_press.is_none());
        c.start_divider_drag(LEFT);
        c.clear_divider_drag_for(RIGHT);
        assert!(c.divider_dragging(), "Right does not cancel Left's divider");
        assert!(!c.release_drags_for(RIGHT));
        c.clear_divider_drag_for(LEFT);
        assert!(!c.divider_dragging());
    }

    #[test]
    fn wheel_notches_are_independent_between_cards_and_bar() {
        let mut c = Chrome::new();
        // sidebar and bar in the same instant: two detents, two notches
        assert_eq!(c.card_notches(1.0), 1);
        assert_eq!(c.bar_notches(1.0), 1);
        // the X11 twin on the same surface is still dropped
        assert_eq!(c.card_notches(1.0), 0);
        assert_eq!(c.bar_notches(1.0), 0);
    }
}
