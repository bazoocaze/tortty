//! The app: window, pty, keyboard, drawing and the introspection socket.

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

use tortty_core::config::{Bell, RestoreState};
use tortty_core::keymap::Action;
use tortty_core::{Anchor, Span, Term};
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{CursorIcon, UserAttentionType, Window, WindowId};

use crate::cli::Options;
use crate::clip::{Clip, Wrote};
use crate::debugsock::{self, DebugServer};
use crate::glyph::Fonts;
use crate::keys;
use crate::log;
use crate::platform;
use crate::prof;
use crate::pty::Pty;
use crate::render::{Renderer, Severity, ToastText};

/// Digit of the **physical** key (0..=9), ignoring layout and Shift.
///
/// `Ctrl+Shift+1` arrives as `!` and on ABNT2 each digit shifts to something
/// else (`2` → `@`, `6` → `¨`); translating the physical code gives the digit
/// in any layout (I16).
fn digit_of(event: &winit::event::KeyEvent) -> Option<usize> {
    let PhysicalKey::Code(code) = event.physical_key else {
        return None;
    };
    Some(match code {
        KeyCode::Digit0 => 0,
        KeyCode::Digit1 => 1,
        KeyCode::Digit2 => 2,
        KeyCode::Digit3 => 3,
        KeyCode::Digit4 => 4,
        KeyCode::Digit5 => 5,
        KeyCode::Digit6 => 6,
        KeyCode::Digit7 => 7,
        KeyCode::Digit8 => 8,
        KeyCode::Digit9 => 9,
        _ => return None,
    })
}

pub enum UserEvent {
    /// Wakes the loop (new data on the pty channel).
    Wake,
    /// Request from the debug socket: `(JSON line, reply channel)`.
    Debug(String, Sender<String>),
}

/// What a tab's `pump` asks the app to do: window urgency and audible beeps
/// (a toast is the caller's decision — a parked tab keeps its news to itself).
/// Executed by the caller so the tab logic stays borrow-free.
#[derive(Default)]
struct PumpOut {
    /// The window does not have the focus: the only case where the app asks the
    /// window manager for attention.
    urgency: bool,
    beeps: u32,
}

/// Where the user is, from the point of view of one tab. The notification's
/// mark is decided by this, never by who sent it.
#[derive(Copy, Clone, Debug)]
struct Presence {
    /// This tab is the one on screen.
    tab_visible: bool,
    window_focused: bool,
}

impl Presence {
    /// The user is looking at this tab: the mark is an echo (800 ms), not a badge.
    fn watched(self) -> bool {
        self.tab_visible && self.window_focused
    }
}

/// The tab's alert mark: one drawing (the bell on the label), two lifetimes.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Mark {
    /// Nothing to say.
    None,
    /// The user was watching: shown for `FLASH_DUR` from this instant.
    Fading(std::time::Instant),
    /// The user was elsewhere: stays until the tab is visited.
    UntilVisit,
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
    since: std::time::Instant,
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
            since: std::time::Instant::now(),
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

/// Why a copy can fail at all: `arboard` speaks X11, so a session with no
/// `DISPLAY` — no `XWayland` to bridge it — has no clipboard, and no code here
/// can invent one. The owner hears it from the box when a key asked for the
/// copy, and from the log when nobody did.
const CLIP_GONE: &str = "no clipboard in this session: it speaks X11, and there is no `DISPLAY`";
/// The picture under the pointer went away between the click and the row: a
/// program is free to `d=` or scroll it out while the menu is open.
const IMAGE_GONE: &str = "the picture is no longer on the screen";
/// The pixels the clipboard would carry are not there: a broken PNG, a sixel
/// that never finished, bytes shorter than the size they announce.
const IMAGE_UNDECODED: &str = "the picture did not decode";
/// The X `maximum request size` on every server this was measured against
/// (16 777 212 bytes). `clipboard-rs` serves a picture in one property transfer,
/// so past this the bytes do not arrive and the paste finds nothing — refused
/// here, where the owner can read why, instead of lost after a paste that did
/// nothing (`B100`).
const IMAGE_MAX: usize = 16_777_212;

/// Text of the configuration notice (K13): what went wrong, and — on a reload —
/// the fact the owner asks first: the running configuration did **not** change.
/// `kept` is false at startup, where there is no previous configuration to keep
/// (the good lines apply, the bad ones fall back to the default).
fn notice_config(errs: &[tortty_core::config::Error], kept: bool) -> String {
    let Some(first) = errs.first() else {
        return String::new();
    };
    let rest = match errs.len() {
        1 => String::new(),
        n => format!(" (+{} more)", n - 1),
    };
    if kept {
        format!("kept the previous one — {first}{rest}")
    } else {
        format!("{first}{rest}")
    }
}

/// Blink period (cursor and SGR 5). Half "on", half "off".
const BLINK_MS: u64 = 500;

/// How long the mark echoes on a tab the user is already watching: long enough
/// to be seen, short enough not to become a badge. A tab the user is *not*
/// watching keeps its mark until they visit it (`Mark`).
const FLASH_DUR: Duration = Duration::from_millis(800);

/// One card per this long while a drag holds the pointer in the band below the
/// last card (`B55`). Long enough to read the list walking, short enough not to
/// feel stuck; a per-frame step would cross eight workspaces in 130 ms.
const CARD_WALK: Duration = Duration::from_millis(500);

/// Slot, in `parked`, of the workspace that takes the place of the one in front
/// when it closes (`B62`).
///
/// The logical order is `parked[0..ws_idx]`, the front, `parked[ws_idx..]`, so
/// the successor is `parked[ws_idx]` — and the predecessor, `parked[ws_idx - 1]`,
/// when the front was the last. `None` = nothing left: the app closes.
pub(crate) fn successor_slot(ws_idx: usize, parked: usize) -> Option<usize> {
    if parked == 0 {
        return None;
    }
    if ws_idx < parked {
        return Some(ws_idx);
    }
    Some(ws_idx.saturating_sub(1))
}

/// What a run reads from the state file (`B61`): the window's geometry, and the
/// session layout.
///
/// The two are different questions. The layout belongs to the session, and only
/// the window that owns it (`B46`) may restore and rewrite it — two windows
/// reopening and saving one tab list would erase each other's work. The size and
/// the place belong to the window: a second window is the same terminal, and
/// opening it at the first-run default was the bug.
///
/// Two opt-outs stay, and both are the command line saying what it wants: a grid
/// (`--cols`/`--rows`, a measurement) and `restore_state = none` ("this terminal
/// has no state", documented as no geometry either).
#[must_use]
pub(crate) fn state_use(
    grid_explicito: bool,
    restore: tortty_core::config::RestoreState,
    owner: bool,
) -> (bool, bool) {
    use tortty_core::config::RestoreState;
    let geometry = !grid_explicito && restore != RestoreState::None;
    (geometry, geometry && owner)
}

/// Bytes in hex (the socket's `keys` verb returns this to check the encoder).
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// One `?2026` transaction in the debug log: when it opened, how long it held
/// the screen, and what it cleared/reset while holding it (`SyncTrace`).
///
/// The duration is the app's alone — the core has no clock — and it measures
/// what the window cost *us*: the time between the read that opened it and the
/// one that closed it. A window that opens and closes in a single read is
/// therefore `0.0 ms` with `feeds 1`, which is the honest answer: the parser
/// never held anything.
/// The emulation's voice: what arrived and what the parser decided since the
/// last drain, one line per event. The core only accumulates (bounded ring — a
/// tab nobody watches forgets its oldest events and never stops).
fn log_trace(term: &mut tortty_core::Term, who: &str) {
    for ev in term.take_trace() {
        log::line(log::Level::Info, "osc", &format!("{who} {}", ev.line()));
    }
}

/// B80: a line the program wrote under the selection drops the selection
/// whole — copying text the screen no longer shows is the failure this closes.
/// One copy for both feeds: the front tab and the parked one share the rule.
fn drop_sel_under_writes(tab: &mut Tab) {
    if let Some(span) = tab.sel {
        if tab.term.lines_written_under(&span) {
            tab.sel = None;
        }
    }
}

fn log_sync(tab: &mut Tab, who: &str, view_before: usize, now: std::time::Instant) {
    let view_now = tab.view_off;
    if let Some(t) = tab.term.sync_open() {
        if tab.sync_at.is_none() {
            tab.sync_at = Some(now);
            log::line(
                log::Level::Info,
                "sync",
                &format!(
                    "{who} CSI ?2026 begin — reads {}, {} B, view {view_before}, hist {}{}",
                    t.feeds,
                    t.bytes,
                    tab.term.scrollback.len(),
                    tally(t),
                ),
            );
        }
    }
    for t in tab.term.take_sync_closed() {
        // a window that opened and closed inside one read and did nothing the
        // screen could feel (no byte written, no line pushed, no erase/reset —
        // the read that opens it is not charged, so `bytes` alone proves
        // nothing) is a frame wrapper, not an event: repeating it per frame is
        // noise, not history
        let structural = t.ed.iter().any(|c| *c > 0)
            || t.home > 0
            || t.stbm > 0
            || t.alt > 0
            || t.ris > 0
            || t.decstr > 0;
        if t.feeds <= 1 && t.bytes == 0 && t.hist == 0 && !structural {
            continue;
        }
        let held = tab
            .sync_at
            .take()
            .map_or(0.0, |at| now.duration_since(at).as_secs_f64() * 1000.0);
        log::line(
            log::Level::Info,
            "sync",
            &format!(
                "{who} CSI ?2026 end — {held:.1} ms, reads {}, {} B, view {view_before}→{view_now}, \
                 hist {}{}",
                t.feeds,
                t.bytes,
                tab.term.scrollback.len(),
                tally(&t),
            ),
        );
    }
}

/// The counters of one window, in a fixed order so two lines can be diffed.
///
/// Only what the window actually carried is printed: eleven `×0` in every line
/// is longer than the datum and hides the one counter that is not zero. An empty
/// tally appends nothing at all, so a line that says `hist 12` and stops is a
/// window that carried no clears.
fn tally(t: &tortty_core::term::SyncTrace) -> String {
    let mut out = String::new();
    for (name, n) in [
        ("ed0", t.ed[0]),
        ("ed1", t.ed[1]),
        ("ed2", t.ed[2]),
        ("ed3", t.ed[3]),
        ("el", t.el),
        ("home", t.home),
        ("stbm", t.stbm),
        ("alt", t.alt),
        ("ris", t.ris),
        ("decstr", t.decstr),
    ] {
        if n > 0 {
            if !out.is_empty() {
                out.push(' ');
            }
            let _ = write!(out, "{name}×{n}");
        }
    }
    if t.hist > 0 {
        if !out.is_empty() {
            out.push(',');
        }
        let _ = write!(out, " pushed {}", t.hist);
    }
    if out.is_empty() {
        return out;
    }
    format!(" — {out}")
}

/// What a right click found on the grid: the picture the painter put on top and
/// the part of it the view is showing, both decided when the menu opens — the
/// pointer moves afterwards, the picture and the rows do not.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
struct ImageTarget {
    image_id: u32,
    /// The source rectangle on screen, in image pixels.
    visible: (u32, u32, u32, u32),
    /// Whether that rectangle is the whole picture, which is what decides if
    /// "Copy visible part" has anything of its own to offer.
    whole: bool,
}

/// The picture a click sees under the cell `(col, view_row)`, with the part of
/// it the view shows.
///
/// The click speaks viewport rows and `placement.line` speaks buffer lines
/// (negative once the picture scrolls into the history); the painter bridges
/// the two with `view_off` (`line + view_off`), so the click subtracts it —
/// the row the pointer sits on is `view_off` rows below the line the picture
/// lives on.
fn image_target(term: &Term, view_off: usize, col: usize, view_row: usize) -> Option<ImageTarget> {
    let col = u16::try_from(col).ok()?;
    let off = i32::try_from(view_off).unwrap_or(i32::MAX);
    let line = i32::try_from(view_row).ok()?.saturating_sub(off);
    let placed = term.graphics.placement_at(col, line)?;
    let img = term.graphics.images().get(&placed.image_id)?;
    let cols = u16::try_from(term.cols).ok()?;
    let rows = u16::try_from(term.rows).ok()?;
    let visible = placed.visible(cols, rows, view_off);
    Some(ImageTarget {
        image_id: placed.image_id,
        visible,
        whole: visible == (0, 0, img.width, img.height),
    })
}

/// `B102`: the most characters a selection may have to become a web search; a
/// longer selection is not a query and the row is left out.
const SEARCH_MAX_CHARS: usize = 80;

/// `B102`: the query a selection becomes: its runs of whitespace — the newline
/// between selected lines included — collapsed to one space. `None` when it has
/// no word, or passes [`SEARCH_MAX_CHARS`] characters.
fn search_query(sel: &str) -> Option<String> {
    let q = sel.split_whitespace().collect::<Vec<_>>().join(" ");
    if q.is_empty() || q.chars().count() > SEARCH_MAX_CHARS {
        return None;
    }
    Some(q)
}

/// `B102`: the URL the browser opens — the term percent-encoded in Google's
/// query, the engine fixed in the code.
fn search_url(query: &str) -> String {
    let enc = percent_encoding::utf8_percent_encode(query, percent_encoding::NON_ALPHANUMERIC);
    format!("https://google.com/search?q={enc}")
}

/// The PNG the clipboard will carry: the bytes that arrived, when they already
/// are one and nothing has to be cut; a re-encoding otherwise. `at` is the
/// rectangle of the source to keep, `None` for all of it.
fn picture_png(
    img: &tortty_core::graphics::Image,
    at: Option<(u32, u32, u32, u32)>,
    background: [u8; 3],
) -> Result<(u32, u32, Vec<u8>), &'static str> {
    use tortty_core::graphics::Format;
    if at.is_none() && img.format == Format::Png {
        return Ok((img.width, img.height, img.data.clone()));
    }
    let (w, h, px) = crate::img::rgba(img, background).ok_or(IMAGE_UNDECODED)?;
    let (w, h, px) = match at {
        Some(rect) => crate::img::crop(w, h, &px, rect).ok_or(IMAGE_GONE)?,
        None => (w, h, px),
    };
    let png = crate::img::encode_png(w, h, &px).ok_or(IMAGE_UNDECODED)?;
    Ok((w, h, png))
}

/// A context menu open at the pointer (`M-V`): which rows it lists, what it
/// hangs from, and what it was opened **on**. The rows are [`chrome::Item`]s, so
/// the grid's, a card's and a tab's menu are the same struct with a different
/// list — nothing here knows which menu it is.
struct MenuState {
    /// Where it was opened, in window px: the box hangs from here.
    at: (f64, f64),
    /// The rows, in the order they are drawn and hit. Built per click: the two
    /// picture rows exist only where there is a picture (`B100`).
    items: Vec<crate::chrome::Item>,
    /// Whether the box hangs from a cell or from the pointer itself.
    anchor: crate::chrome::Anchor,
    /// The card or tab it acts on (the grid's menu, and the bar's strip, have no
    /// subject).
    subject: Option<usize>,
    /// The `OSC 8` target under the pointer when it opened, if any.
    link: Option<String>,
    /// The picture under the pointer when it opened, if any.
    image: Option<ImageTarget>,
    /// `B102`: the query the selection gave, when it fits a search.
    search: Option<String>,
    /// Which rows were usable, decided once: they belong to the click.
    enabled: Vec<bool>,
    /// The row the pointer is on, for the highlight.
    hover: Option<usize>,
}

/// What a new tab is opened with. The defaults are the tab the user asked for:
/// the shell from the config, at the end of the bar. `return_to` is the config
/// editor's shape — it says **where the view goes back to**, and the place in the
/// bar follows from it: right after the tab it belongs to.
#[derive(Default)]
struct NewTab<'a> {
    /// Run this instead of the shell, through `sh -c`.
    cmd: Option<&'a str>,
    /// Born right after this tab, and it gives the view back to it when it ends
    /// (`Tab::return_to`). One field for both effects: a tab that returns to an
    /// origin also belongs next to it, so there is no pair to spell wrong.
    return_to: Option<u64>,
}

/// One tab: a terminal and the pty feeding it, plus the state that only makes
/// sense while it is in front (view, selection, mouse drag).
///
/// The split matters because of F4: with N live tabs at once, each pty keeps
/// reading; only what is "looking" (scrolling, selection) stays frozen in the
/// tab that is not active.
pub struct Tab {
    /// Tab identity, monotonic and unique per run. The per-line damage
    /// (A17/G17) stores per-line instances of the `Renderer`, so switching tabs
    /// with the same geometry must not reuse any line — and an index will not
    /// do: closing and opening a tab brings the index back, the identity not.
    pub id: u64,
    pub term: Term,
    pub pty: Option<Pty>,
    pub rx: Option<Receiver<Vec<u8>>>,
    /// The tab that opened this one, when this one is a visit (the config editor):
    /// closing it hands the view back to that tab instead of to the right
    /// neighbour.
    ///
    /// The origin is its `id`, not its index: the removal that ends a visit moves
    /// every index to the right of it, and a tab closed meanwhile moves the rest.
    return_to: Option<u64>,
    /// Lines scrolled into the history (0 = following the output).
    pub view_off: usize,
    /// Text selection, in absolute anchors.
    pub sel: Option<Span>,
    /// The selection being dragged is a **block** (`B5`): decided by Alt at the
    /// press and kept for the whole drag, because the shape cannot change under
    /// the hand that is drawing it.
    pub sel_block: bool,
    /// Anchor and pixel of the press: the drag only starts after 3 px.
    pub press: Option<(Anchor, (f64, f64))>,
    pub dragging: bool,
    /// Last press on the grid and how many clicks it made: 2 selects the word,
    /// 3 the line, 4 starts over.
    pub click: Option<(Anchor, u8, std::time::Instant)>,
    /// Accumulated row fraction from the wheel (a trackpad sends fractions).
    pub scroll_frac: f32,
    /// Travel still owed to a mouse-reporting child, in detents, per axis
    /// (vertical, horizontal): the fraction that did not complete a notch yet
    /// (`B40`). Separate from `scroll_frac` because that one is worth 3 lines a
    /// notch and belongs to our own history.
    pub child_frac: (f32, f32),
    /// When the `?2026` window currently open was first seen. This is the only
    /// clock the transaction gets: the core counts, the app times.
    sync_at: Option<std::time::Instant>,
    /// BELLs already handled (the `Term` counts them; the app decides what to play).
    pub bells_seen: u32,
    /// `OSC 9`/`777` already delivered (`M-K`): the toast fired and urgency
    /// went out at drain time. Delivery is not acknowledgement — the badge
    /// lives on `notifs_acked`.
    pub notifs_seen: u32,
    /// When each animated image of this tab is due (`B2`). Per tab because the
    /// clock only runs for the tab on screen: a parked animation waits, it does
    /// not jump six frames when you come back.
    pub anim_due: std::collections::HashMap<u32, std::time::Instant>,
    /// The alert mark of this tab (`M-K`): what the label's bell draws.
    pub mark: Mark,
    /// Title requested by OSC 0/2 (empty = derive from the cwd).
    pub osc_title: String,
    /// Temp file this tab reads (a viewer tab, `B81`): it dies with the tab —
    /// the pager may keep reading while the tab lives, and nothing owes a file
    /// to `/tmp` after that.
    pub temp: Option<std::path::PathBuf>,
}

impl Tab {
    fn new(cols: usize, rows: usize) -> Tab {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Tab {
            id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            term: Term::new(cols, rows),
            pty: None,
            rx: None,
            return_to: None,
            view_off: 0,
            sel: None,
            sel_block: false,
            press: None,
            dragging: false,
            click: None,
            scroll_frac: 0.0,
            child_frac: (0.0, 0.0),
            sync_at: None,
            bells_seen: 0,
            notifs_seen: 0,
            anim_due: std::collections::HashMap::new(),
            osc_title: String::new(),
            temp: None,
            mark: Mark::None,
        }
    }

    /// The label draws the bell while the mark lives.
    fn alert(&self) -> bool {
        self.mark != Mark::None
    }

    /// The user is looking at this tab now: the mark echoes for `FLASH_DUR` and
    /// goes. This is the whole acknowledgement — there is no key that dismisses,
    /// and no floor protecting it from typing.
    fn visited(&mut self, now: std::time::Instant) {
        self.notifs_seen = self.term.notifs;
        if self.mark == Mark::UntilVisit {
            self.mark = Mark::Fading(now + FLASH_DUR);
        }
    }

    /// B85: the view follows the screen. Entering the alternate screen stashes
    /// the main grid, and the history behind it stops being what the user is
    /// looking at; leaving takes the main screen back. Either flip puts the view
    /// on the live screen — a `view_off` pointed at the other buffer's history
    /// shows lines that are not there (measured 2026-11-27: `less` opened with
    /// `view_off` 26 inherited from the history and the view sat on the shell
    /// prompt behind the pager).
    fn alt_flip(&mut self, alt_before: bool) {
        if alt_before != self.term.in_alt_screen() {
            self.view_off = 0;
        }
    }

    /// Advances the seen counters and reports what the app owes the user.
    /// One logic for the front tab and the parked ones: the **presence** decides
    /// the mark, and the sender never does.
    fn pump(&mut self, bell: Bell, presence: Presence, out: &mut PumpOut) {
        let bells = self.term.bells;
        while self.bells_seen != bells {
            self.bells_seen = self.bells_seen.wrapping_add(1);
            match bell {
                // the owner's rule: `audible` is a sound, `none` throws the BEL
                // away, and only `visual` makes it a notification
                Bell::None => {},
                Bell::Audible => {
                    out.beeps += 1;
                    log::line(log::Level::Info, "notif", "BEL audible — beep");
                },
                Bell::Visual => {
                    self.term
                        .push_notification(tortty_core::notif::Source::Bell);
                    log::line(log::Level::Info, "notif", "BEL visual — notification");
                    self.raise(presence, out);
                },
            }
        }
        let notifs = self.term.notifs;
        while self.notifs_seen != notifs {
            self.notifs_seen = self.notifs_seen.wrapping_add(1);
            // every notification the wire delivered, with who sent it and what
            // it said — this is the arrival, `raise` is only what we made of it
            let news = self.term.notifications.entries().next().map(|n| {
                format!(
                    "{} id={} {:?} {:?}",
                    n.source.name(),
                    n.id.as_deref().unwrap_or("-"),
                    n.shade,
                    n.label()
                )
            });
            log::line(
                log::Level::Info,
                "notif",
                news.as_deref().unwrap_or("count moved, empty list"),
            );
            self.raise(presence, out);
        }
    }

    /// One notification arrived. Where the user is decides what it becomes, and
    /// the same two lifetimes serve every source.
    fn raise(&mut self, presence: Presence, out: &mut PumpOut) {
        if presence.watched() {
            // already looking: an echo, not a demand
            self.mark = Mark::Fading(std::time::Instant::now() + FLASH_DUR);
            return;
        }
        self.mark = Mark::UntilVisit;
        if !presence.window_focused {
            out.urgency = true;
        }
    }

    /// Tab name: OSC 0/2 wins, else the shell cwd, else the default.
    fn title(&self) -> String {
        if !self.osc_title.is_empty() {
            return self.osc_title.clone();
        }
        match self.cwd_name() {
            Some(cwd) => cwd,
            None => "tortty".to_string(),
        }
    }

    /// `basename` of the child process cwd (`/proc/<pid>/cwd`) — `~` at home and
    /// `/` at the root; nothing without a directory.
    fn cwd_name(&self) -> Option<String> {
        let cwd = self.cwd()?;
        dir_title(&cwd, platform::home().as_deref())
    }

    /// cwd of what is running **in front** of the pty: the shell may have
    /// launched `vim`/`mc`, and their cwd is what the next tab should inherit
    /// (the last descendant of the shell is the one in front).
    fn cwd(&self) -> Option<std::path::PathBuf> {
        tab_cwd(self.pty.as_ref(), self.term.cwd.as_deref())
    }
}

/// Name being edited on the card (I8).
struct Rename {
    /// Logical index of the workspace.
    ws: usize,
    text: String,
    /// The old name is whole in the field and untouched so far: the first key
    /// replaces it, as if the text were selected.
    replace: bool,
}

/// A set of tabs with a name of its own (I5).
///
/// The workspace in front lives in [`App::tabs`]/[`App::active`]; the others
/// stay whole here (live pty, grid of their own), and switching workspace is a
/// `mem::swap` of the contents — no copying a term and no killing a process.
struct Workspace {
    tabs: Vec<Tab>,
    active: usize,
    name: String,
}

impl Workspace {
    /// Wraps the current session to park it.
    fn take(app: &mut App) -> Workspace {
        Workspace {
            tabs: std::mem::take(&mut app.tabs),
            active: app.active,
            name: std::mem::take(&mut app.ws_name),
        }
    }

    /// Hands the contents back into the slot of the current session.
    fn into_current(self, app: &mut App) {
        app.tabs = self.tabs;
        app.active = self.active.min(app.tabs.len().saturating_sub(1));
        app.ws_name = self.name;
    }
}

/// Does this set of tabs hold a notification nobody looked at? The workspace
/// card says exactly that (`B8`), read from the marks instead of remembered: a
/// tab that notified while it was watched echoes for `FLASH_DUR` and never
/// reaches `UntilVisit`, so "I was looking" does not light the card.
fn card_alert<'a>(tabs: impl IntoIterator<Item = &'a Tab>) -> bool {
    tabs.into_iter().any(|t| t.mark == Mark::UntilVisit)
}

/// Parks the workspace being left at the logical position it occupied and
/// answers the logical index of the new front (the last one, since the new
/// workspace is appended to the order).
///
/// `parked` holds the workspaces that are **not** in front, in logical order,
/// so the slot of the front is exactly `at`. Inserting anywhere else renumbers
/// every workspace after it (`B54`).
/// Where the workspace in front ends up when the one at `from` is moved to
/// `to` (`B49`): it is only a place in the list, so it follows the removal and
/// the insertion like any other — unless it is the one being moved.
fn moved_front(front: usize, from: usize, to: usize) -> usize {
    if from == front {
        to
    } else if from < front && to >= front {
        front - 1
    } else if from > front && to <= front {
        front + 1
    } else {
        front
    }
}

/// The neighbour above, clamped at the first workspace. The pure half of
/// `Super+Up` and of `Super+Shift+Up` (`B49`): the App half is
/// `select_workspace`/`move_workspace`, which already ignore a move to
/// themselves, so the walk and the carry both stop at the first one.
fn ws_above(i: usize) -> usize {
    i.saturating_sub(1)
}

/// The neighbour below, clamped at the last one. The pure half of `Super+Down`
/// and of `Super+Shift+Down` (`B49`).
fn ws_below(i: usize, total: usize) -> usize {
    (i + 1).min(total.saturating_sub(1))
}

/// Removes the workspace at `from` and inserts it at `to`, carrying the one in
/// front with it (`B49`). The pure half of the move: it is the whole of it that
/// can be checked without a window.
fn reorder(all: &mut Vec<Workspace>, front: &mut usize, from: usize, to: usize) {
    *front = moved_front(*front, from, to);
    let moved = all.remove(from);
    all.insert(to, moved);
}

fn park_front(parked: &mut Vec<Workspace>, front: Workspace, at: usize) -> usize {
    parked.insert(at.min(parked.len()), front);
    parked.len()
}

#[allow(clippy::struct_excessive_bools)] // app state is boolean by nature
pub struct App {
    opts: Options,
    proxy: EventLoopProxy<UserEvent>,
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
    /// Live tabs (each with its pty running), and which one is in front.
    tabs: Vec<Tab>,
    active: usize,
    /// Name of the workspace in front — empty until the owner renames it
    /// (`I8`); an empty name is a valid state, not a missing one (`B43`).
    ws_name: String,
    /// The workspaces that are not in front. The one in front does not live
    /// here: it **is** `tabs`/`active`. Invariant: `parked.len() + 1 ==
    /// ws_count()`, with the logical indices in order (the one in front falls
    /// in the middle).
    /// The tab's mark is the whole state of a notification: the workspace's card
    /// is not stored anywhere, it is read from the marks of its tabs (`wscards`)
    /// — a flag would have to be born and die in the right moments, and the card
    /// was wrong in both directions for it.
    parked: Vec<Workspace>,
    /// Does the window have the focus? A notification is only allowed to ask the
    /// window manager for attention when the answer is no, and a tab on screen is
    /// only "watched" when the window is focused.
    focused: bool,
    /// Is a demand for attention still standing in the window manager? The X11
    /// hint is a bit (`B90`), and saying "nothing needed" costs a property round
    /// trip that winit answers by re-reading and re-writing `WM_HINTS` — so it is
    /// only said when there is something to take down.
    attention_asked: bool,
    /// Logical index of the workspace in front, in `0..ws_count()`.
    ws_idx: usize,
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
    /// `B101`: the width the pointer asks for, in cells, not yet applied. The
    /// motion event only marks it; the frame applies it once, with the latest
    /// mark — one reflow per frame, not one per motion event queued.
    divider_want: Option<usize>,
    /// Sidebar width in cells (`B101`): `SIDE_DEFAULT` until the owner drags
    /// the divider, remembered in `window.json` and fitted to the window.
    side_cols: usize,
    /// Last key eaten by a local shortcut: its release does not go to the
    /// child (the kitty protocol reports releases, and an eaten shortcut must
    /// not become `CSI ...:3u`).
    consumed: Option<winit::keyboard::PhysicalKey>,
    /// Renaming a workspace on the card (I8). While it is `Some`, the keyboard
    /// belongs to the name — the child does not see the keys.
    rename: Option<Rename>,
    /// The scrollback search (`M-D`). While it is `Some`, the keyboard belongs to
    /// the query and the screen shows the matches; `Esc` closes it.
    search: Option<tortty_core::search::Search>,
    /// The last search confirmed with `Enter`, owned by the tab where it was
    /// confirmed and valid only at the same `abs_gen`. `n`/`N` walk it there
    /// after the bar is dismissed; other tabs do not use it.
    last_search: Option<LastSearch>,
    /// The copy-mode state (`B76`), while it lasts. `None` = normal.
    copy: Option<CopyMode>,
    /// Instant of the last card click, for the double click (I8).
    card_click: Option<(usize, std::time::Instant)>,
    /// Last wheel turn handled on the bar (instant and direction). X11 sends
    /// **two** events per notch (press and release), and without this one notch
    /// switches tab and the second undoes it.
    bar_wheel: Option<(std::time::Instant, i8)>,
    /// Travel still owed to the bar, in detents: the fraction of a notch a
    /// touchpad sent that has not become a tab change yet (2026-11-07).
    bar_frac: f32,
    /// First card shown in the sidebar (`B42`): the list is drawn from here, and
    /// the wheel over the column walks it. Without it a workspace past the bottom
    /// of the window exists and cannot be reached by the mouse.
    card_off: usize,
    /// Travel still owed to the card list, in detents (a touchpad fraction), for
    /// the same reason as `bar_frac`.
    card_frac: f32,
    /// When the drag last walked the card list by itself (`B55`): `Some` while
    /// the pointer rests in a band at one end of the column, and the instant is
    /// the last automatic step — so `CARD_WALK` later it steps again.
    card_walk: Option<std::time::Instant>,
    /// Which way the band walks: `1` down from the bottom row, `-1` up from the
    /// top one.
    card_walk_dir: i64,
    /// Workspaces and tabs to reopen, read from the state file before the first
    /// tab is born (`M-I`). `None` = open one tab, as always.
    restore: Option<crate::state::Layout>,
    /// The `flock` that makes this window the owner of the state (`B46`): it
    /// restores, applies the remembered geometry and is the only one that
    /// writes. `None` = a scratch window, which forgets nothing because it owns
    /// nothing. It lives as long as the app: dropping it releases the lock.
    owner: Option<crate::state::Owner>,
    /// Last detent handed to a mouse-reporting child (instant and direction), for
    /// the same reason as `bar_wheel`: the press and the release of one notch
    /// arrive as two `MouseWheel` events, and both would be reported (`B40`).
    wheel_pair: Option<(std::time::Instant, i8)>,
    mods: ModifiersState,
    /// Last mouse position in physical pixels (the base of `cell_at`).
    cursor_px: (f64, f64),
    /// What the pointer last stood on (`chrome::Hit`), kept so the chrome can
    /// react to motion alone: an inactive tab or card tints under the pointer.
    /// Updated on every move, and the *change* is what asks for the frame —
    /// motion itself never redraws.
    chrome_hover: crate::chrome::Hit,
    /// Button currently held, to report release/motion with it.
    held: Option<u8>,
    /// The press was consumed by chrome drawn over the grid — the toast or the
    /// status chip (`B47`) — so the release that ends that same gesture is not
    /// reported to the child. Without it a child holding the mouse (`?1000`)
    /// receives a release it never saw a press for, which lands in its input as
    /// a stray `CSI < … m`.
    press_ours: bool,
    clip: Clip,
    /// The grid's context menu (`M-V`), when it is open.
    menu_open: Option<MenuState>,
    /// Wakes the loop when pty data arrives (the child is born after the
    /// window, when the grid is already the final one).
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    spawned: bool,
    /// What came from the command line: the reload rebuilds the Options with it
    /// so the CLI keeps beating the file.
    over: crate::cli::Overrides,
    /// `mtime` of the last read of the config file (auto-reload).
    cfg_mtime: Option<std::time::SystemTime>,
    cfg_checked: std::time::Instant,
    /// Instant the blink was reset (last key/paste). The phase comes out of it
    /// by arithmetic: no accumulated state, no `sleep`.
    blink_epoch: std::time::Instant,
    /// When the app started: the base of `Term::now_ms`, which is what the
    /// `133;D` duration counts against (`B74`). Never reset — a command that
    /// started before a keypress must not lose its start.
    boot: std::time::Instant,
    /// Current blink phase, so we only redraw when it flips.
    blink_phase: bool,
    /// There is a cell with SGR 5 on screen. Recomputed on every `feed`: asking
    /// the grid that on every tick would cost a scan per event.
    blink_text: bool,
    /// Draw gate (G16/B28/G15): ~16 ms pacing and `?2026` held back.
    gate: crate::frame::Gate,
    /// Notice on screen (config error, notification). One at a time: it goes away
    /// alone, with a click, or gives its turn to the next one.
    toast: Option<Toast>,
    /// Notices that arrived while another one was on screen (the python's
    /// revealer had the same queue: an aviso does not overwrite the one being
    /// read).
    toast_queue: Vec<Toast>,
    /// File errors at startup, which can only become a toast once the window
    /// exists (in the terminal `stderr` is gone; in a graphical session, same).
    startup_errs: Vec<tortty_core::config::Error>,
    /// Config errors in force right now (the `state` `errors` field): a refused
    /// file keeps the previous config, but the error is a fact.
    cfg_errors: Vec<String>,
    debug: Option<DebugServer>,
    /// Grid requested by the `resize` verb; the WM may round to pixels, so
    /// `apply_size` corrects in steps until it matches (like a real terminal).
    want: Option<(usize, usize)>,
    adjust_left: u8,
    eof: bool,
    /// Last title put on the window (avoids a `set_title` per frame).
    last_title: String,
    exiting: bool,
    /// `--quit-after`: instant it closes by itself (automation).
    deadline: Option<std::time::Instant>,
    /// A dump was already written in this run (SIGUSR1 may come several times).
    dumped: bool,
    /// Normal window size (J5: maximized does **not** overwrite this).
    geom_normal: (u32, u32),
    /// Last outer position seen (the frame, not the client area).
    geom_pos: Option<(i32, i32)>,
    /// The remembered state only counts if nobody asked for a grid on the
    /// command line.
    remember_geom: bool,
}

impl App {
    pub fn new(
        opts: Options,
        over: crate::cli::Overrides,
        proxy: EventLoopProxy<UserEvent>,
    ) -> App {
        let mut tab = Tab::new(opts.cols, opts.rows);
        tab.term.scrollback_limit = opts.scrollback;
        tab.term.theme = opts.cfg.theme();
        // the startup `mtime` already counts: without it the first tick
        // reparses the same file and a config error would show twice on screen
        let cfg_mtime = opts
            .cfg_path
            .as_deref()
            .and_then(|p| std::fs::metadata(p).ok())
            .and_then(|m| m.modified().ok());
        let deadline = opts
            .quit_after
            .map(|seg| std::time::Instant::now() + std::time::Duration::from_secs(seg));
        App {
            search: None,
            last_search: None,
            copy: None,
            opts,
            focused: true,
            attention_asked: false,
            over,
            proxy,
            window: None,
            renderer: None,
            tabs: vec![tab],
            active: 0,
            ws_name: String::new(),
            parked: Vec::new(),
            ws_idx: 0,
            bar_press: None,
            card_press: None,
            scroll_drag: false,
            divider_drag: false,
            divider_want: None,
            side_cols: crate::chrome::SIDE_DEFAULT,
            consumed: None,
            rename: None,
            card_click: None,
            bar_wheel: None,
            bar_frac: 0.0,
            card_off: 0,
            card_frac: 0.0,
            card_walk: None,
            card_walk_dir: 1,
            restore: None,
            owner: None,
            wheel_pair: None,
            mods: ModifiersState::empty(),
            cursor_px: (0.0, 0.0),
            chrome_hover: crate::chrome::Hit::Grid,
            held: None,
            press_ours: false,
            clip: Clip::new(),
            menu_open: None,
            wake: None,
            spawned: false,
            cfg_mtime,
            cfg_checked: std::time::Instant::now(),
            blink_epoch: std::time::Instant::now(),
            boot: std::time::Instant::now(),
            blink_phase: true,
            blink_text: false,
            gate: crate::frame::Gate::default(),
            toast: None,
            toast_queue: Vec::new(),
            startup_errs: Vec::new(),
            cfg_errors: Vec::new(),
            debug: None,
            want: None,
            adjust_left: 0,
            eof: false,
            last_title: String::new(),
            exiting: false,
            deadline,
            dumped: false,
            geom_normal: crate::state::DEFAULT,
            geom_pos: None,
            remember_geom: true,
        }
    }

    /// Text of every tab of every workspace: scrollback (the last 40) and the
    /// viewport of each session, with a header when there is more than one.
    fn dump_text(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        let mut multi_ws = self.ws_count() > 1;
        multi_ws = multi_ws || self.parked.len() > 1;
        // the logical order: the parked ones in their positions and the current
        // one in its own slot (`parked` keeps the others whole, in order)
        let mut i_ws = 0usize;
        let mut empurra = |tabs: &[Tab], active: usize, name: &str, parts: &mut Vec<String>| {
            if multi_ws {
                parts.push(if name.is_empty() {
                    format!("=== workspace {} ===", i_ws + 1)
                } else {
                    format!("=== workspace {}: {name} ===", i_ws + 1)
                });
            }
            let multi_tab = tabs.len() > 1;
            for (i, t) in tabs.iter().enumerate() {
                if multi_tab {
                    parts.push(format!("=== tab {}: {} ===", i + 1, t.title()));
                }
                parts.extend(dump_tab(t, i == active));
            }
            i_ws += 1;
        };
        // the current one goes in its position: before it come the parked ones
        // with a lower index
        let mut feitos = 0usize;
        for slot in 0..self.parked.len() {
            if feitos == self.ws_idx {
                empurra(&self.tabs, self.active, &self.ws_name, &mut parts);
                feitos += 1;
            }
            let w = &self.parked[slot];
            empurra(&w.tabs, w.active, &w.name, &mut parts);
            feitos += 1;
        }
        if feitos == self.ws_idx {
            empurra(&self.tabs, self.active, &self.ws_name, &mut parts);
        }
        let mut s = parts.join("\n");
        s.push('\n');
        s
    }

    /// Writes the dump where `--dump-to` said (else the system's default).
    fn dump(&mut self) {
        let path = self
            .opts
            .dump_to
            .clone()
            .unwrap_or_else(platform::dump_path);
        match std::fs::write(&path, self.dump_text()) {
            Ok(()) => {
                self.dumped = true;
                log::line(log::Level::Info, "dump", &path.display().to_string());
            },
            Err(e) => eprintln!("dump failed: {}: {e}", path.display()),
        }
    }

    /// Window XID on X11 (0 on Wayland): whoever is going to capture pixels asks
    /// the app, not X, so the capture cannot pick another window.
    fn xid(&self) -> u64 {
        self.window.as_ref().map_or(0, |w| platform::window_id(w))
    }

    /// pty write with counters (`prof`): bytes and repeats per `EAGAIN`.
    /// Loads an image file for the kitty protocol (`B1`): `t=f` reads, `t=t`
    /// reads and deletes, `t=s` reads shared memory like a file. `~` expands
    /// to the home directory — the only expansion, done here so the core
    /// never resolves paths. Reads at most one byte over the cap: anything
    /// bigger answers `EINVAL:too big` from the core instead of growing here.
    /// The `t=t` delete follows the protocol: only a path inside a known
    /// temporary directory carrying `tty-graphics-protocol` — anything else
    /// is read but kept, since the path comes from the child (over `ssh`,
    /// from a remote).
    fn read_image_file(path: &str, delete: bool) -> Option<Vec<u8>> {
        let path = match path.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                platform::home()?.join(rest.trim_start_matches('/'))
            },
            _ => std::path::PathBuf::from(path),
        };
        let file = std::fs::File::open(&path).ok()?;
        if file.metadata().ok()?.is_dir() {
            return None;
        }
        let mut data = Vec::new();
        std::io::Read::take(file, u64::from(tortty_core::graphics::MAX_APC as u32) + 1)
            .read_to_end(&mut data)
            .ok()?;
        if delete && platform::temp_delete_allowed(&path) {
            let _ = std::fs::remove_file(&path);
        }
        Some(data)
    }

    fn pty_write(&mut self, bytes: &[u8]) {
        let Some(pty) = self.tabs[self.active].pty.as_mut() else {
            return;
        };
        prof::add_write(bytes.len());
        if !pty.write(bytes) {
            prof::add_eagain();
        }
    }

    fn font_px(&self, scale: f64) -> f32 {
        self.opts.font_size_pt * self.opts.dpi / 72.0 * scale as f32
    }

    /// Tab bar height in px (0 with a single tab). The bar only shows up when
    /// there is a choice to make; with one tab it wastes space.
    fn bar_h(&self, ch: f32) -> f32 {
        if self.tabs.len() > 1 {
            ch
        } else {
            0.0
        }
    }

    /// The sidebar cards (I6), in logical order: the parked ones before the one
    /// in front and the ones after, in the right position.
    fn wscards(&self) -> Vec<crate::render::WsCard> {
        let total = self.ws_count();
        let mut cards = Vec::with_capacity(total);
        for i in 0..total {
            let editing = self
                .rename
                .as_ref()
                .filter(|r| r.ws == i)
                .map(|r| format!("{}|", r.text));
            if i == self.ws_idx {
                cards.push(crate::render::WsCard {
                    name: editing.unwrap_or_else(|| self.ws_name.clone()),
                    title: self.shown_title(&self.tabs[self.active]),
                    ativa: true,
                    alert: card_alert(&self.tabs),
                    progress: self.tabs[self.active].term.progress,
                    hover: self.chrome_hover == crate::chrome::Hit::Card(i),
                });
            } else {
                let slot = if i < self.ws_idx { i } else { i - 1 };
                let w = &self.parked[slot];
                cards.push(crate::render::WsCard {
                    name: editing.unwrap_or_else(|| w.name.clone()),
                    title: self.shown_title(&w.tabs[w.active]),
                    ativa: false,
                    alert: card_alert(&w.tabs),
                    progress: w.tabs[w.active].term.progress,
                    hover: self.chrome_hover == crate::chrome::Hit::Card(i),
                });
            }
        }
        cards
    }

    /// Sidebar width in px (0 with a single workspace — I7): the cards are
    /// `side_cols` cells and the divider one more (`B101`).
    fn side_w(&self, cw: f32) -> f32 {
        if self.ws_count() > 1 {
            cw * (self.side_cols as f32 + 1.0)
        } else {
            0.0
        }
    }

    /// The title as the bar and the card show it. Under `progress_show = title`
    /// the percentage rides on it — that is the whole surface for progress then —
    /// and a program that gave no measure gets its state word instead of a
    /// number it never said.
    fn shown_title(&self, t: &Tab) -> String {
        let title = t.title();
        if self.opts.cfg.progress_show != tortty_core::config::ProgressShow::Title {
            return title;
        }
        let Some(p) = t.term.progress else {
            return title;
        };
        match p.pct {
            Some(pct) => format!("{title} {pct}%"),
            None => match t.term.status.bar() {
                Some(r) => format!("{title} {}", r.state.name()),
                None => title,
            },
        }
    }

    /// Retires the marks whose echo is over. `Some(when)` = when the next one
    /// dies, for the event loop to wake up for; `None` = nothing pending.
    fn tick_marks(&mut self) -> Option<std::time::Instant> {
        let now = std::time::Instant::now();
        let mut apagou = false;
        for t in &mut self.tabs {
            if let Mark::Fading(when) = t.mark {
                if now >= when {
                    t.mark = Mark::None;
                    apagou = true;
                }
            }
        }
        if apagou {
            if let Some(w) = self.window.as_ref() {
                w.request_redraw();
            }
        }
        self.tabs
            .iter()
            .filter_map(|t| match t.mark {
                Mark::Fading(when) => Some(when),
                _ => None,
            })
            .min()
    }

    /// What the bar shows: number, title and BEL alert of each tab.
    fn tabinfo(&self) -> Vec<crate::render::TabInfo> {
        self.tabs
            .iter()
            .enumerate()
            .map(|(i, t)| crate::render::TabInfo {
                title: self.shown_title(t),
                ativa: i == self.active,
                progress: t.term.progress,
                alert: t.alert(),
                hover: self.chrome_hover == crate::chrome::Hit::Tab(i),
            })
            .collect()
    }

    fn grid_from_px(&self, w: u32, h: u32) -> (usize, usize) {
        match &self.renderer {
            Some(r) => {
                // padding, tab bar and sidebar are not grid
                let bar = self.bar_h(r.fonts.ch);
                let side = self.side_w(r.fonts.cw);
                let (iw, ih) = (
                    (w as f32 - 2.0 * r.pad - side).max(r.fonts.cw),
                    (h as f32 - 2.0 * r.pad - bar).max(r.fonts.ch),
                );
                (
                    ((iw / r.fonts.cw + 1e-3).floor() as usize).max(1),
                    ((ih / r.fonts.ch + 1e-3).floor() as usize).max(1),
                )
            },
            None => (self.opts.cols, self.opts.rows),
        }
    }

    /// Cell size and padding, with the startup values when there is no
    /// renderer yet (an event can arrive before the first frame).
    fn cell_metrics(&self) -> (f32, f32, f32) {
        self.renderer
            .as_ref()
            .map_or((10.0, 19.0, 0.0), |r| (r.fonts.cw, r.fonts.ch, r.pad))
    }

    /// Pixel -> (col, row) 0-based, clamped to the grid (no padding: G9 still
    /// missing).
    fn cell_at(&self, px: f64, py: f64) -> (usize, usize) {
        let (cw, ch, pad) = self.cell_metrics();
        // subtract the origin: with padding, tab bar and sidebar, the grid's
        // (0,0) is not the window's (0,0)
        let bar = f64::from(self.bar_h(ch));
        let side = f64::from(self.side_w(cw));
        let col = ((px - f64::from(pad) - side) / f64::from(cw)).max(0.0) as usize;
        let row = ((py - f64::from(pad) - bar) / f64::from(ch)).max(0.0) as usize;
        (
            col.min(self.tabs[self.active].term.cols.saturating_sub(1)),
            row.min(self.tabs[self.active].term.rows.saturating_sub(1)),
        )
    }

    /// Pixel offset from cell (0,0) — the coordinate a child that asked for
    /// `?1016` expects. Same origin rule as `cell_at`, without the division.
    fn grid_px(&self, px: f64, py: f64) -> (usize, usize) {
        let (cw, ch, pad) = self.cell_metrics();
        let bar = f64::from(self.bar_h(ch));
        let side = f64::from(self.side_w(cw));
        let x = (px - f64::from(pad) - side).max(0.0);
        let y = (py - f64::from(pad) - bar).max(0.0);
        (x as usize, y as usize)
    }

    /// Index of the tab under the cursor, if it is in the bar strip (`M-Q`: the
    /// rects come from the same layout the bar is drawn from).
    fn tab_at(&self, px: f64, py: f64) -> Option<usize> {
        self.chrome_layout().tab_at(px, py)
    }

    /// Workspace under the cursor, if it is on the sidebar (`I9`).
    ///
    /// The walk strip below the last card names no card: it is the place a drag
    /// scrolls from (`B55`), and the layout simply has no slot there.
    fn card_at(&self, px: f64, py: f64) -> Option<usize> {
        self.chrome_layout().card_at(px, py)
    }

    /// The pointer is on the open menu's box but not on one of its rows (`B82`):
    /// the gutter above, between and below them.
    fn menu_holds_pointer(&self) -> bool {
        let Some(menu) = self.menu_layout() else {
            return false;
        };
        menu.holds(self.chrome_metrics(), self.cursor_px.0, self.cursor_px.1)
    }

    /// The chrome of this frame as the pointer sees it (`M-Q`).
    ///
    /// Built on demand from the same functions that draw, so it cannot go stale,
    /// and `chrome::Scene::hit` writes the order **once** — the order the drawing
    /// stacks things in. The price is one `Toast::build` per press, which is a
    /// wrap of two short strings.
    fn chrome_hit(&self) -> crate::chrome::Hit {
        let metrics = self.chrome_metrics();
        let layout = self.chrome_layout();
        let menu = self.menu_layout();
        let toast = self
            .toast_text()
            .and_then(|t| crate::chrome::Toast::build(metrics, &t.title, &t.detail));
        let scrollbar = self.scrollbar();
        let scene = crate::chrome::Scene {
            metrics,
            window_w: self.window_w(),
            at: self.cursor_px,
            layout: &layout,
            menu: menu.as_ref(),
            toast: toast.as_ref(),
            scrollbar: scrollbar.as_ref(),
        };
        scene.hit()
    }

    /// Opens the context menu the pointer is standing on (`M-V`, `B64`): a card's
    /// on the sidebar, a tab's on the bar, the bar's own strip right of the last
    /// tab, and the grid's over the screen — which is the child's, when the child
    /// asked for the mouse (then `Shift` asks for ours, and nothing opens without
    /// it).
    ///
    /// The geometry is built on demand from the pointer, so it can never go
    /// stale; what is kept is what the menu was opened **on** (the link under the
    /// pointer, which card or tab) and the rows that were usable at that moment —
    /// they belong to the click, not to the frame. Answers whether it opened, so
    /// the caller knows whether the press is ours.
    fn open_menu(&mut self, hit: crate::chrome::Hit) -> bool {
        use crate::chrome::Hit;
        let (px, py) = self.cursor_px;
        let (items, anchor, subject, image, search) = match hit {
            Hit::Card(i) => (
                crate::chrome::CARD_MENU.to_vec(),
                crate::chrome::Anchor::Pointer,
                Some(i),
                None,
                None,
            ),
            Hit::Tab(i) => (
                crate::chrome::TAB_MENU.to_vec(),
                crate::chrome::Anchor::Pointer,
                Some(i),
                None,
                None,
            ),
            Hit::Bar => (
                crate::chrome::BAR_MENU.to_vec(),
                crate::chrome::Anchor::Pointer,
                None,
                None,
                None,
            ),
            // the strip is drawn on the grid: the menu it gets is the grid's, and
            // it needs the same `Shift` the rest of the grid does
            Hit::Grid | Hit::Scrollbar => {
                if !self.in_grid(px, py)
                    || !(self.mods.shift_key() || self.tabs[self.active].term.mouse_mode == 0)
                {
                    return false;
                }
                let image = self.image_at(px, py);
                let search = self.search_term();
                (
                    crate::chrome::grid_rows(image.map(|t| t.whole), search.is_some()),
                    crate::chrome::Anchor::Cell,
                    None,
                    image,
                    search,
                )
            },
            // the notice dismisses itself, the divider is a drag handle, and an
            // open menu is not a context
            Hit::Toast | Hit::Divider | Hit::Menu | Hit::MenuRow(_) => return false,
        };
        // a link can only be under the pointer where there are cells to hold it
        let link = match anchor {
            crate::chrome::Anchor::Cell => {
                let (col, row) = self.cell_at(px, py);
                self.link_at(row, col)
            },
            crate::chrome::Anchor::Pointer => None,
        };
        let enabled = items
            .iter()
            .map(|i| self.item_usable(*i, subject, link.is_some()))
            .collect();
        self.menu_open = Some(MenuState {
            at: self.cursor_px,
            items,
            anchor,
            subject,
            link,
            image,
            search,
            enabled,
            hover: None,
        });
        self.redraw();
        true
    }

    /// The picture under the pointer, with the part of it the view shows. The
    /// answer belongs to the click: the pointer moves, and what was under it does
    /// not follow.
    fn image_at(&self, px: f64, py: f64) -> Option<ImageTarget> {
        let tab = self.tabs.get(self.active)?;
        let (col, row) = self.cell_at(px, py);
        image_target(&tab.term, tab.view_off, col, row)
    }

    /// Whether the pointer is over the grid's own area (not the sidebar, not the
    /// bar, not the margin).
    fn in_grid(&self, px: f64, py: f64) -> bool {
        let metrics = self.chrome_metrics();
        let (x, y) = metrics.in_origin(px, py);
        #[allow(clippy::cast_precision_loss)]
        let (width, height) = (
            metrics.cols as f32 * metrics.cw,
            metrics.rows as f32 * metrics.ch,
        );
        x >= 0.0 && y >= 0.0 && x < width && y < height
    }

    /// Whether one row of a menu can do anything right now. `subject` is the card
    /// or tab it would act on; `link` says whether the pointer is on a link.
    fn item_usable(&self, item: crate::chrome::Item, subject: Option<usize>, link: bool) -> bool {
        use crate::chrome::Item;
        match item {
            Item::Copy => self.selection_text().is_some_and(|t| !t.trim().is_empty()),
            Item::OpenLink => link,
            // the picture rows are in the list only where a picture was under the
            // pointer, so being listed is the answer
            Item::CopyImage
            | Item::CopyVisible
            | Item::SearchWeb
            | Item::Paste
            | Item::NewTab
            | Item::NewWorkspace
            | Item::Rename => true,
            // closing the last one closes the window (`I20`): that is a keyboard
            // decision, not one a menu row should make by accident
            Item::CloseTab => self.tabs.len() > 1,
            Item::CloseWorkspace => self.ws_count() > 1,
            Item::MoveUp => subject.is_some_and(|i| i > 0),
            Item::MoveDown => subject.is_some_and(|i| i + 1 < self.ws_count()),
        }
    }

    fn close_menu(&mut self) {
        if self.menu_open.take().is_some() {
            self.redraw();
        }
    }

    /// Runs row `i` of the open menu. The row names itself (`chrome::Item`), so a
    /// menu is a list and not an index table; `subject` is the card or the tab it
    /// acts on, which the item knows nothing about.
    fn menu_action(&mut self, i: usize) {
        use crate::chrome::Item;
        let Some(state) = self.menu_open.take() else {
            return;
        };
        let Some(item) = state.items.get(i).copied() else {
            self.redraw();
            return;
        };
        if !state.enabled.get(i).copied().unwrap_or(false) {
            self.redraw();
            return;
        }
        let subject = state.subject;
        match item {
            Item::Copy => self.copy(),
            Item::CopyImage => {
                if let Some(target) = state.image {
                    self.copy_image(&target, false);
                }
            },
            Item::CopyVisible => {
                if let Some(target) = state.image {
                    self.copy_image(&target, true);
                }
            },
            Item::SearchWeb => {
                if let Some(query) = state.search.as_deref() {
                    self.search_web(query);
                }
            },
            Item::Paste => self.paste(),
            Item::OpenLink => {
                if let Some(uri) = state.link {
                    self.open_link(&uri);
                }
            },
            Item::NewTab => self.new_tab(&NewTab::default()),
            Item::CloseTab => {
                if let Some(i) = subject {
                    self.close_tab_at(i);
                }
            },
            Item::NewWorkspace => self.new_workspace(),
            Item::Rename => {
                if let Some(i) = subject {
                    self.start_rename(i);
                }
            },
            Item::CloseWorkspace => {
                if let Some(i) = subject {
                    self.close_workspace(i);
                }
            },
            Item::MoveUp => {
                if let Some(i) = subject {
                    self.move_workspace(i, ws_above(i));
                }
            },
            Item::MoveDown => {
                if let Some(i) = subject {
                    self.move_workspace(i, ws_below(i, self.ws_count()));
                }
            },
        }
        self.redraw();
    }

    /// Keys of the open menu: arrows walk the rows, `Enter` runs the one under
    /// the hand, `Escape` closes. Anything else closes it and goes on its way
    /// (the child keeps its keyboard).
    fn menu_key(&mut self, k: &KeyIn<'_>) -> bool {
        let Some(state) = self.menu_open.as_mut() else {
            return false;
        };
        let usable: Vec<usize> = (0..state.enabled.len())
            .filter(|i| state.enabled[*i])
            .collect();
        match k.named {
            Some(NamedKey::Escape) => {
                self.close_menu();
                true
            },
            Some(NamedKey::Enter | NamedKey::Space) => {
                if let Some(i) = state.hover.or_else(|| usable.first().copied()) {
                    self.menu_action(i);
                } else {
                    self.close_menu();
                }
                true
            },
            Some(NamedKey::ArrowDown | NamedKey::ArrowUp) => {
                let down = k.named == Some(NamedKey::ArrowDown);
                let at = state
                    .hover
                    .and_then(|h| usable.iter().position(|i| *i == h));
                let next = match (at, down) {
                    (Some(i), true) => usable
                        .get(i + 1)
                        .copied()
                        .or_else(|| usable.first().copied()),
                    (Some(i), false) => i
                        .checked_sub(1)
                        .and_then(|p| usable.get(p).copied())
                        .or_else(|| usable.last().copied()),
                    (None, _) => usable.first().copied(),
                };
                state.hover = next;
                self.redraw();
                true
            },
            _ => {
                self.close_menu();
                false
            },
        }
    }

    /// What the renderer needs to draw the open menu (`M-V`).
    fn menu_view(&self) -> Option<crate::render::MenuView> {
        let state = self.menu_open.as_ref()?;
        Some(crate::render::MenuView {
            layout: self.menu_layout()?,
            enabled: state.enabled.clone(),
            hover: state.hover,
        })
    }

    /// The chrome layout of the open menu (built from the pointer each time).
    fn menu_layout(&self) -> Option<crate::chrome::Menu> {
        self.menu_open
            .as_ref()
            .map(|m| crate::chrome::Menu::build(self.chrome_metrics(), &m.items, m.anchor, m.at))
    }

    /// The pointer is on the sidebar column (`B42`).
    ///
    /// Broader than `card_at` on purpose: the wheel over the column belongs to
    /// the card list even where a card is missing (a short list) or cut (the end
    /// of the window), and there it would fall through to the grid.
    fn in_sidebar(&self, px: f64, py: f64) -> bool {
        let (cw, _ch, pad) = self.cell_metrics();
        let side = f64::from(self.side_w(cw));
        // the column starts on the tab bar's line, beside the grid
        side > 0.0 && px >= f64::from(pad) && px < f64::from(pad) + side && py >= f64::from(pad)
    }

    /// How many **whole** cards fit in the sidebar column, at least one, leaving
    /// the last text row free.
    ///
    /// The column runs from the bar's line to the bottom of the grid: it is
    /// taller than the grid by one bar, and the bottom padding is not part of it
    /// (a card there would hang past the last row of text). The free row is what
    /// a drag aims at to walk the list (`B55`): a card cut by the bottom edge
    /// would be a place and a scroll trigger at the same time, and pushing past
    /// it turned the walk on with the hand still over a card.
    fn cards_visible(&self) -> usize {
        self.chrome_metrics().cards_visible()
    }

    /// The cursor of this frame: **one** cursor, two owners (`B76`). Copy-mode
    /// owns it while the mode lasts and it sits on the mode's anchor; otherwise
    /// the program owns it and it sits on the grid cell it writes to. Either
    /// way the geometry and the shape come from `chrome::Cursor`, so the
    /// painter has a single path and the owners cannot disagree.
    fn cursor(&self) -> Option<crate::chrome::Cursor> {
        use crate::chrome::Cursor;
        let t = &self.tabs[self.active];
        let m = self.chrome_metrics();
        let shape = self.cursor_shape();
        match self.copy.as_ref() {
            Some(mode) => Cursor::at(m, &mode.cursor, t.term.scrolled as usize, t.view_off, shape),
            // scrolled back into the history the program's cell is not where
            // it writes: the cursor has no place on screen
            None if t.view_off > 0 => None,
            None => Cursor::program(m, &t.term, shape),
        }
    }

    /// The shape of the cursor: what the program asked for with `CSI 6 q`
    /// while it wants it, and the config's `cursor_shape` otherwise.
    fn cursor_shape(&self) -> crate::chrome::CursorShape {
        use crate::chrome::CursorShape;
        let asked = self.tabs[self.active]
            .term
            .app_cursor_style
            .map(|(shape, _)| shape);
        match asked {
            Some(1) => CursorShape::Underline,
            Some(2) => CursorShape::Beam,
            Some(_) => CursorShape::Block,
            None => match self.opts.cfg.cursor_shape {
                tortty_core::config::CursorShape::Block => CursorShape::Block,
                tortty_core::config::CursorShape::Underline => CursorShape::Underline,
                tortty_core::config::CursorShape::Beam => CursorShape::Beam,
            },
        }
    }

    /// The metrics the chrome is laid out with (`M-Q`): the renderer builds the
    /// same ones, and both ask `chrome::Layout` — one formula, two readers.
    fn chrome_metrics(&self) -> crate::chrome::Metrics {
        let (cw, ch, pad) = self.cell_metrics();
        let (cols, rows) = self
            .tabs
            .get(self.active)
            .map_or((self.opts.cols, self.opts.rows), |t| {
                (t.term.cols, t.term.rows)
            });
        crate::chrome::Metrics {
            cw,
            ch,
            pad,
            bar: self.bar_h(ch),
            side: self.side_w(cw),
            cols,
            rows,
        }
    }

    /// The chrome of the current state: what the renderer will draw next and what
    /// a click is tested against (`M-Q`).
    fn chrome_layout(&self) -> crate::chrome::Layout {
        let info = self.tabinfo();
        let specs: Vec<crate::chrome::Tab<'_>> = info
            .iter()
            .map(|t| crate::chrome::Tab {
                title: &t.title,
                alert: t.alert,
            })
            .collect();
        crate::chrome::Layout::build(
            self.chrome_metrics(),
            &specs,
            self.ws_count(),
            self.card_off,
        )
    }

    /// Walks the sidebar card list by `delta` cards, clamped to it (`B42`).
    fn scroll_cards(&mut self, delta: i64) {
        let max = self.ws_count().saturating_sub(self.cards_visible());
        let at = (self.card_off as i64 + delta).clamp(0, max as i64);
        #[allow(clippy::cast_sign_loss)] // clamped to `0..=max` above
        let at = at as usize;
        if at != self.card_off {
            self.card_off = at;
            self.redraw();
        }
    }

    /// Steps the list once when the drag has rested in the band long enough
    /// (`B55`), and answers when the next step is due — `None` when no drag is
    /// walking, so the loop has nothing to wake up for.
    fn card_walk_tick(&mut self, now: std::time::Instant) -> Option<std::time::Instant> {
        let at = self.card_walk?;
        if now.duration_since(at) >= CARD_WALK {
            self.card_walk = Some(now);
            self.scroll_cards(self.card_walk_dir);
            self.ask_frame();
        }
        self.card_walk.map(|at| at + CARD_WALK)
    }

    /// `B2`: the animation clock. The core holds the frames and the gaps; this
    /// decides *when* — one wake-up per frame, and only for the tab on screen
    /// (a parked animation is paused, not fast-forwarded).
    fn anim_tick(&mut self, now: std::time::Instant) -> Option<std::time::Instant> {
        let mut changed = false;
        let wake = {
            let t = &mut self.tabs[self.active];
            let due = &mut t.anim_due;
            let g = &mut t.term.graphics;
            let live: Vec<u32> = g
                .images()
                .values()
                .filter(|i| i.anim.mode >= 2 && i.gap_ms(i.current()).is_some())
                .map(|i| i.id)
                .collect();
            let mut wake: Option<std::time::Instant> = None;
            for id in live {
                let gap = g
                    .images()
                    .get(&id)
                    .and_then(|i| i.gap_ms(i.current()))
                    .map_or(40, u64::from);
                let at = *due
                    .entry(id)
                    .or_insert(now + std::time::Duration::from_millis(gap));
                if now >= at {
                    if g.advance(id) {
                        changed = true;
                    }
                    let step = g
                        .images()
                        .get(&id)
                        .and_then(|i| i.gap_ms(i.current()))
                        .map_or(40, u64::from);
                    due.insert(id, now + std::time::Duration::from_millis(step));
                }
                let at = due[&id];
                wake = Some(wake.map_or(at, |w| w.min(at)));
            }
            due.retain(|id, _| {
                g.images()
                    .get(id)
                    .is_some_and(|i| i.anim.mode >= 2 && i.gap_ms(i.current()).is_some())
            });
            wake
        };
        if changed {
            self.ask_frame();
        }
        wake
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
    fn card_band(&self, x: f64, y: f64) -> Option<i64> {
        let (cw, ch, pad) = self.cell_metrics();
        let side = f64::from(self.side_w(cw));
        if side <= 0.0
            || self.card_press.is_none()
            || x < f64::from(pad)
            || x >= f64::from(pad) + side
        {
            return None;
        }
        let top = f64::from(pad) + f64::from(self.bar_h(ch));
        let cards_end = top + self.cards_visible() as f64 * f64::from(ch) * 2.4;
        if y >= cards_end {
            return (self.card_off + self.cards_visible() < self.ws_count()).then_some(1);
        }
        if y < top + f64::from(ch) {
            return (self.card_off > 0).then_some(-1);
        }
        None
    }

    /// Keeps the offset inside the list: closing a workspace or growing the
    /// window can leave it past the end (`B42`).
    fn clamp_cards(&mut self) {
        if self.tabs.is_empty() {
            self.card_off = 0;
            return;
        }
        let max = self.ws_count().saturating_sub(self.cards_visible());
        self.card_off = self.card_off.min(max);
    }

    /// Scrolls the list the least it takes to put card `i` in it (`B42`):
    /// switching workspace by keyboard must not leave the card out of sight.
    fn reveal_card(&mut self, i: usize) {
        let n = self.cards_visible();
        if i < self.card_off {
            self.card_off = i;
        } else if i >= self.card_off + n {
            self.card_off = i + 1 - n;
        }
    }

    /// URI of the cell under the pointer, in the visible grid: what the child
    /// declared with `OSC 8`, else the URL the text there spells (`B69`). The
    /// declared one wins — it is the only one who knows, and a detector reading
    /// over it would be guessing at its expense.
    fn link_at(&self, row: usize, col: usize) -> Option<String> {
        let tab = &self.tabs[self.active];
        let lines = tab.term.visible_rows(tab.view_off);
        let id = lines.get(row)?.cells.get(col)?.link;
        if let Some(uri) = tab.term.link_uri(id) {
            return Some(uri.to_string());
        }
        tortty_core::links::scan(&lines)
            .into_iter()
            .find(|l| l.covers(row, col))
            .map(|l| l.uri)
    }

    /// `B102`: the query the current selection gives, when it fits a search.
    fn search_term(&self) -> Option<String> {
        self.selection_text().as_deref().and_then(search_query)
    }

    /// `B102`: the selection's words in the browser's search (`B102` fixes the
    /// engine in the code: Google's `search?q=`).
    fn search_web(&mut self, query: &str) {
        let url = search_url(query);
        self.open_link(&url);
    }

    /// Hands the URI to the desktop (`xdg-open`): we do not speak portal or
    /// D-Bus, and a browser that is already running does not need another.
    fn open_link(&mut self, uri: &str) {
        // only the schemes a terminal link plausibly carries: the URI comes from
        // the child, and `xdg-open` would happily execute a `.desktop` handler
        // for anything else. The list is the scanner's, so an underline never
        // offers a click that ends here.
        if !tortty_core::links::opens(uri) {
            self.toast("Link refused", uri, Severity::Err);
            return;
        }
        match platform::open_uri(uri) {
            Ok(()) => self.toast("Opening", uri, Severity::Ok),
            Err(e) => self.toast("Link failed", &e.to_string(), Severity::Err),
        }
    }

    fn mouse_mods(&self) -> u8 {
        let mut m = 0;
        if self.mods.shift_key() {
            m |= crate::mouse::MOD_SHIFT;
        }
        if self.mods.alt_key() {
            m |= crate::mouse::MOD_ALT;
        }
        if self.mods.control_key() {
            m |= crate::mouse::MOD_CTRL;
        }
        m
    }

    /// Sends a mouse event to the child. Only called when the app asked for it
    /// (`?1000/1002/1003`); the rest of the mouse is ours (selection).
    fn report_mouse(&mut self, button: u8, pressed: bool, motion: bool) {
        let (pixels, sgr, utf8) = {
            let t = &self.tabs[self.active].term;
            (t.mouse_px, t.mouse_sgr, t.mouse_utf8)
        };
        let (px, py) = self.cursor_px;
        // `?1016` wants pixels from the same origin the cells are measured from
        let (col, row) = if pixels {
            self.grid_px(px, py)
        } else {
            self.cell_at(px, py)
        };
        let bytes = crate::mouse::encode(
            crate::mouse::Ev {
                button,
                col,
                row,
                pressed,
                motion,
                mods: self.mouse_mods(),
            },
            crate::mouse::Proto { sgr, utf8, pixels },
        );
        self.pty_write(&bytes);
    }

    /// Ctrl+Shift and Super shortcuts for workspace/editor: pulled out of
    /// Jumps the view to the previous/next prompt (`M-R`). The prompt lands on
    /// the first grid row; at the ends nothing moves (a key that does something
    /// invisible reads as a key that did nothing).
    fn prompt_jump(&mut self, back: bool) {
        let t = &self.tabs[self.active];
        let top = t.term.scrolled as i64 - t.view_off as i64;
        // walking up looks strictly above the first row in sight; walking down
        // looks from that row on, so the prompt already at the top is not "next"
        let from = if back { top - 1 } else { top };
        let Some(line) = t.term.prompt_line(from, back) else {
            return;
        };
        let max = t.term.scrollback.len();
        let off = (t.term.scrolled as i64 - line).clamp(0, max as i64);
        #[allow(clippy::cast_sign_loss)] // clamped to `0..=max` above
        let off = off as usize;
        if off == self.tabs[self.active].view_off {
            return;
        }
        self.tabs[self.active].view_off = off;
        self.ask_frame();
    }

    /// Key: window shortcuts first (the child never sees Ctrl+Shift+C/V), then
    /// the encoder. Any real key returns to live.
    fn on_key(&mut self, event: &winit::event::KeyEvent) {
        let press = event.state == ElementState::Pressed;
        if press {
            let mut k = KeyIn::from_event(event);
            k.mods = self.mods;
            if self.press_local_keys(&k) {
                // the key belonged to the app: so does its release (otherwise
                // the release of Ctrl+Shift+1 became `CSI 49;1:3u` in the child)
                self.consumed = Some(event.physical_key);
                return;
            }
            self.consumed = None;
        } else if self.consumed == Some(event.physical_key) {
            // X11 releases Shift/Ctrl **before** the key: the marker must not be
            // consumed by them (that was the `CSI 49;1:3u` leak)
            self.consumed = None;
            return;
        } else if self.tabs[self.active].term.kbd_flags & keys::F_EVENT_TYPES == 0 {
            return;
        }
        let Some(bytes) = keys::encode(
            event,
            self.mods,
            self.tabs[self.active].term.app_cursor,
            self.tabs[self.active].term.kbd_flags,
        ) else {
            return;
        };
        self.pty_write(&bytes);
        if let Some(w) = self.window.as_ref() {
            w.request_redraw();
        }
    }

    /// Shortcuts that eat the key before the encoder. `true` = the child sees
    /// neither the press nor the release.
    fn press_local_keys(&mut self, k: &KeyIn<'_>) -> bool {
        self.blink_reset();
        // renaming on the card: the keyboard belongs to the name, not to the
        // terminal (I8)
        if self.rename_key(k) {
            return true;
        }
        // the search bar owns the keyboard while it is open (`M-D`)
        if self.search_key(k) {
            return true;
        }
        // the context menu takes Escape, the arrows, Enter and Space, and any
        // other key closes it (`M-V`) — a menu that swallows the keyboard is a
        // dialog, and this is not one
        if self.menu_open.is_some() && self.menu_key(k) {
            return true;
        }
        // The shortcut table (`M-H`): one lookup, no `match` on the key here. A
        // chord nobody bound reaches the encoder (and the child).
        if let Some(chord) = k.chord() {
            if let Some(action) = self.opts.cfg.bindings.get(chord) {
                self.run_action(action);
                return true;
            }
        }
        // `B76`: in copy-mode what is left of the keyboard belongs to the mode
        // — the chords are gone, and even a key the mode ignores must not
        // reach the child (the mode is modal, that is its point)
        if self.copy.is_some() {
            return self.copy_mode_key(k);
        }
        // a real key returns to live; a bare modifier does not (otherwise the
        // Shift of Shift+PgUp already reset the view before scrolling)
        if self.tabs[self.active].view_off > 0
            && !matches!(
                k.named,
                Some(NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Super)
            )
        {
            self.tabs[self.active].view_off = 0;
        }
        false
    }

    /// What a bound chord does. One arm per action of the table; the args carry
    /// the number for the two families that take one.
    fn run_action(&mut self, action: Action) {
        let rows = self.tabs[self.active].term.rows as i64;
        match action {
            Action::Copy => self.copy(),
            Action::Paste => self.paste(),
            Action::NewTab => self.new_tab(&NewTab::default()),
            Action::CloseTab => self.close_tab(),
            Action::NewWorkspace => self.new_workspace(),
            Action::CloseWorkspace => {
                let i = self.ws_idx;
                self.close_workspace(i);
            },
            Action::WsRename => self.start_rename(self.ws_idx),
            Action::PrevPrompt => self.prompt_jump(true),
            Action::NextPrompt => self.prompt_jump(false),
            Action::OpenConfig => self.open_config(),
            Action::ViewScrollback => self.view_scrollback(),
            Action::CopyOutput => self.copy_output(),
            Action::ViewOutput => self.view_output(),
            Action::CopyMode => self.enter_copy_mode(),
            Action::ScrollPageUp => self.scroll_view(rows - 1),
            Action::ScrollPageDown => self.scroll_view(-(rows - 1)),
            // `Shift+Home` with nothing above does nothing: a key that moves
            // nothing is not a key that jumps
            Action::ScrollTop if self.tabs[self.active].term.scrollback.is_empty() => {},
            Action::ScrollTop => {
                self.scroll_view(self.tabs[self.active].term.scrollback.len() as i64);
            },
            Action::ScrollBottom => {
                self.scroll_view(-(self.tabs[self.active].term.scrollback.len() as i64));
            },
            Action::Search => self.open_search(),
            Action::SelectTab(n) => self.select_tab(n as usize - 1),
            Action::SelectWorkspace(n) => self.select_workspace(n as usize - 1),
            Action::WsPrev => self.select_workspace(ws_above(self.ws_idx)),
            Action::WsNext => self.select_workspace(ws_below(self.ws_idx, self.ws_count())),
            Action::WsMoveUp => {
                let i = self.ws_idx;
                self.move_workspace(i, ws_above(i));
            },
            Action::WsMoveDown => {
                let i = self.ws_idx;
                self.move_workspace(i, ws_below(i, self.ws_count()));
            },
        }
    }

    /// Motion: only matters to the app when it asked for `?1002`/`?1003`.
    fn on_cursor_moved(&mut self, x: f64, y: f64) {
        self.cursor_px = (x, y);
        // the chrome reacts to motion alone now (an inactive tab or card tints
        // under the pointer): re-answer what the pointer stands on, and a
        // *changed* answer asks for the frame — motion itself never redraws
        let now = self.chrome_hit();
        if hover_draws(self.chrome_hover, now) {
            self.ask_frame();
        }
        self.chrome_hover = now;
        self.update_divider_cursor();
        // the open menu's lit row follows the pointer (`B82`): the row under it,
        // nothing while it stands on the box's gutter or on a row that cannot be
        // used, and whatever the arrows picked when it is outside the box
        let in_box = matches!(now, crate::chrome::Hit::Menu) && self.menu_holds_pointer();
        let lit = match self
            .menu_open
            .as_ref()
            .map(|state| menu_hover(now, in_box, &state.enabled))
        {
            None | Some(MenuLit::Keep) => None,
            Some(MenuLit::Nothing) => Some(None),
            Some(MenuLit::Row(i)) => Some(Some(i)),
        };
        if let Some(lit) = lit {
            if self.menu_open.as_ref().and_then(|s| s.hover) != lit {
                if let Some(state) = self.menu_open.as_mut() {
                    state.hover = lit;
                }
                self.ask_frame();
            }
        }
        // the divider owns the motion while it is being dragged (`B101`)
        if self.divider_drag {
            self.divider_drag_to(x);
            return;
        }
        // the scrollbar owns the motion while it is being dragged
        if self.scroll_drag {
            self.scroll_to_y(y);
            return;
        }
        // a drag on the sidebar reorders the workspaces (`B49`), on the bar the
        // tabs (I10), and on the grid it is selection
        if self.card_press.is_some() {
            self.card_drag(x, y);
            return;
        }
        if self.bar_press.is_some() {
            self.bar_drag();
            return;
        }
        // Alt+drag is a local selection (a block) even when the child asked
        // for the mouse: the press decided the gesture (`select_input` set
        // `press` and `dragging`, which only it does), the motion only
        // extends it.
        if self.tabs[self.active].term.mouse_mode == 0 || self.tabs[self.active].dragging {
            self.drag_select(x, y);
            return;
        }
        match self.tabs[self.active].term.mouse_mode {
            // 1002: motion only with a button held
            2 if self.held.is_some() => {
                if let Some(b) = self.held {
                    self.report_mouse(b, true, true);
                }
            },
            // 1003: motion without a button too (code 35 = 3 + 32)
            3 => self.report_mouse(crate::mouse::RELEASE, true, true),
            _ => {},
        }
    }

    /// Button press/release. With `?1000/1002/1003` the event goes to the
    /// child; without them the mouse is ours (selection/copy).
    fn on_mouse_input(&mut self, state: ElementState, button: winit::event::MouseButton) {
        let Some(btn) = crate::mouse::from_winit(button) else {
            return;
        };
        // a press we consumed takes its own release with it: the child must not
        // see the end of a gesture it never saw the start of
        if state == ElementState::Released && std::mem::take(&mut self.press_ours) {
            return;
        }
        if state == ElementState::Pressed {
            self.blink_reset();
            self.press_ours = false;
        }
        // what the pointer is standing on, in the order the drawing stacks it
        // (`chrome::Scene::hit`, the one place that order is written)
        let hit = self.chrome_hit();
        // `M-V`: an open menu is modal — it is the last thing drawn, so it takes
        // the press wherever it lands, and the release that ends that press goes
        // with it. A press off its rows closes it.
        if matches!(
            hit,
            crate::chrome::Hit::Menu | crate::chrome::Hit::MenuRow(_)
        ) {
            if state == ElementState::Pressed {
                match hit {
                    crate::chrome::Hit::MenuRow(i) => self.menu_action(i),
                    _ => self.close_menu(),
                }
            }
            return;
        }
        // the notice is over the chrome and the grid and under the menu: any
        // button dismisses it and nothing behind it hears the press
        if hit == crate::chrome::Hit::Toast && state == ElementState::Pressed {
            self.drop_toast();
            self.press_ours = true;
            return;
        }
        // a context menu: right button. Which one, and whether the press is even
        // ours, is the pointer's business (`open_menu`): over the grid the child
        // may have asked for the mouse, over the sidebar and the bar it never did
        if btn == crate::mouse::RIGHT && state == ElementState::Pressed && self.open_menu(hit) {
            // a press we consumed takes its own release with it
            self.press_ours = true;
            return;
        }
        // `Shift` is the escape from a child that holds the mouse (`B88`): it
        // takes every press back — the selection on `Left`, the menu on `Right`,
        // the paste on `Middle` — which is the gesture every other terminal
        // gives. `Alt` is the same escape on `Left` alone, where it draws a
        // block (`B5` already gives Alt that meaning without the mouse). The
        // press decides the gesture: it starts one only when the child holds no
        // button, and its release ends it even with the modifier already up.
        let escape = escapes_child(btn, self.mods.shift_key(), self.mods.alt_key());
        if btn == crate::mouse::LEFT
            && ((state == ElementState::Pressed && escape && self.held.is_none())
                || (state == ElementState::Released && self.tabs[self.active].dragging))
        {
            self.select_input(state, button, hit);
            return;
        }
        if btn == crate::mouse::MIDDLE
            && state == ElementState::Pressed
            && escape
            && self.held.is_none()
        {
            self.select_input(state, button, hit);
            self.press_ours = true;
            return;
        }
        if self.tabs[self.active].term.mouse_mode == 0 {
            self.select_input(state, button, hit);
            return;
        }
        match state {
            ElementState::Pressed => {
                // a click on a workspace card or on a tab does not go to the
                // child either: it is chrome, and it behaves exactly as it does
                // without the mouse reported (`mc` is where the missing rename
                // showed up). The scrollbar is the one exception: with the child
                // reporting the mouse the last column is its own, so the strip is
                // not claimed here.
                match hit {
                    crate::chrome::Hit::Card(i) => {
                        self.press_card(i);
                        self.held = None;
                        return;
                    },
                    crate::chrome::Hit::Tab(i) => {
                        self.press_tab(i);
                        self.held = None;
                        return;
                    },
                    crate::chrome::Hit::Divider => {
                        self.divider_drag = btn == crate::mouse::LEFT;
                        self.held = None;
                        self.update_divider_cursor();
                        return;
                    },
                    _ => {},
                }
                // F19: the app draws live; a click on the history only makes
                // sense after going back to it
                self.tabs[self.active].view_off = 0;
                self.held = Some(btn);
                self.report_mouse(btn, true, false);
            },
            ElementState::Released => {
                // this is the release path the child's own mouse mode reaches,
                // and the only one it reaches: the chrome drags end here as
                // well (`B92`)
                self.release_chrome_drags();
                let b = self.held.take().unwrap_or(btn);
                self.report_mouse(b, false, false);
            },
        }
        if let Some(w) = self.window.as_ref() {
            w.request_redraw();
        }
    }

    /// Wheel: the child's when it asked for mouse and we are live; otherwise it
    /// is history rolling (the wheel reading history is still ours).
    fn on_wheel(&mut self, delta: MouseScrollDelta) {
        // the wheel on the sidebar walks the card list (`B42`): a workspace past
        // the bottom of the window has no other way in with the mouse
        if self.in_sidebar(self.cursor_px.0, self.cursor_px.1) {
            let ch = self.renderer.as_ref().map_or(19.0, |r| r.fonts.ch);
            let lines = match delta {
                MouseScrollDelta::LineDelta(_, y) => y,
                MouseScrollDelta::PixelDelta(p) => p.y as f32 / ch,
            };
            let n = Self::wheel_notches(&mut self.card_frac, &mut self.bar_wheel, lines);
            if n == 0 {
                return;
            }
            // up (positive) goes back one card, like the history above
            self.scroll_cards(-i64::from(n));
            return;
        }
        // the wheel on the tab bar cycles through them (I11); on the grid it
        // scrolls
        if self.tab_at(self.cursor_px.0, self.cursor_px.1).is_some() {
            let ch = self.renderer.as_ref().map_or(19.0, |r| r.fonts.ch);
            // the units are the raw ones, as in the child's branch below: a
            // detent is one notch, a pixel delta is cell heights of finger. One
            // event per notch — with `signum` even a fraction of a detent — made
            // a whisper of the touchpad a storm of tabs (2026-11-07).
            let lines = match delta {
                MouseScrollDelta::LineDelta(_, y) => y,
                MouseScrollDelta::PixelDelta(p) => p.y as f32 / ch,
            };
            let n = Self::wheel_notches(&mut self.bar_frac, &mut self.bar_wheel, lines);
            if n == 0 {
                return;
            }
            // up (positive) goes to the previous tab, one notch at a time
            let len = self.tabs.len() as i64;
            let at = (self.active as i64 - i64::from(n)).rem_euclid(len);
            self.select_tab(at as usize);
            return;
        }
        if self.tabs[self.active].term.mouse_mode != 0 && self.tabs[self.active].view_off == 0 {
            // The child decides how far one notch goes; what it needs is the
            // *count*, and one event is not one notch: a touchpad delivers
            // fractions of a detent at up to ~37 events/s (measured on
            // 2026-11-04). Reporting one notch per event made `opencode 2` fly
            // through dozens of screens on a whisper of the finger (B40).
            //
            // Here the units are the raw ones — detents, or cell heights for a
            // pixel delta — never `wheel_lines`: the 3-line factor is ours, and
            // it belongs to the history below.
            let ch = self.renderer.as_ref().map_or(19.0, |r| r.fonts.ch);
            let (vy, hx) = match delta {
                MouseScrollDelta::LineDelta(x, y) => (y, x),
                MouseScrollDelta::PixelDelta(p) => (p.y as f32 / ch, p.x as f32 / ch),
            };
            for (v, up, down, vertical) in [
                (vy, crate::mouse::WHEEL_UP, crate::mouse::WHEEL_DOWN, true),
                (
                    hx,
                    crate::mouse::WHEEL_RIGHT,
                    crate::mouse::WHEEL_LEFT,
                    false,
                ),
            ] {
                if v == 0.0 {
                    continue;
                }
                let btn = if v > 0.0 { up } else { down };
                for _ in 0..self.child_wheel(v, vertical) {
                    // a wheel has no release: `mouse::encode` drops it, so this
                    // is the whole event (one press per notch)
                    self.report_mouse(btn, true, false);
                }
            }
            return;
        }
        // B85: a child on the alternate screen without mouse mode (`less` never
        // asks for `?1000` without `--mouse`) gets the wheel as arrow keys — the
        // xterm `alternateScroll` rule, and arrows are what the pager reads
        // natively. One arrow per notch: the same count a mouse-reporting child
        // would receive. The history behind the alt screen is not what the user
        // is looking at (measured 2026-11-27), so scrolling it would move a view
        // that shows nothing; the horizontal wheel has no pager meaning and
        // drops. Copy-mode is excepted: its wheel walks the history on purpose.
        if self.copy.is_none() && self.tabs[self.active].term.in_alt_screen() {
            let ch = self.renderer.as_ref().map_or(19.0, |r| r.fonts.ch);
            let vy = match delta {
                MouseScrollDelta::LineDelta(_, y) => y,
                MouseScrollDelta::PixelDelta(p) => p.y as f32 / ch,
            };
            // B86: a travel unit pays the same 3 lines the scrollback pays —
            // one arrow per line, accumulated the same smooth way, so a small
            // movement still reaches one line of the pager. The
            // mouse-reporting child above keeps 1 press per notch: that is a
            // protocol count (`B40`), not a speed.
            let t = &mut self.tabs[self.active];
            t.scroll_frac += crate::mouse::scroll_lines(&mut self.wheel_pair, vy);
            let n = t.scroll_frac.trunc();
            t.scroll_frac -= n;
            if n != 0.0 {
                let (app_cursor, kbd_flags) = (t.term.app_cursor, t.term.kbd_flags);
                let bytes = crate::keys::encode_parts(
                    Some(if vy > 0.0 {
                        NamedKey::ArrowUp
                    } else {
                        NamedKey::ArrowDown
                    }),
                    None,
                    None,
                    ModifiersState::empty(),
                    app_cursor,
                    kbd_flags,
                )
                .unwrap_or_default();
                for _ in 0..n.abs() as i32 {
                    self.pty_write(&bytes);
                }
            }
            return;
        }
        // one unit of finger travel is worth 3 lines (`B86`) — detent or
        // fraction alike — and the detent's press/release pair is one notch,
        // not two: the same dedup every other wheel path runs (X11 delivers it
        // twice, ~1 ms apart; without it a real wheel click paid 6 lines here
        // and 3 everywhere else). The accumulation is in whole lines, not in
        // notches: a small movement still reaches one line.
        let ch = self.renderer.as_ref().map_or(19.0, |r| r.fonts.ch);
        let travel = match delta {
            MouseScrollDelta::LineDelta(_, y) => y,
            MouseScrollDelta::PixelDelta(p) => p.y as f32 / ch,
        };
        self.tabs[self.active].scroll_frac +=
            crate::mouse::scroll_lines(&mut self.wheel_pair, travel);
        let n = self.tabs[self.active].scroll_frac.trunc();
        self.tabs[self.active].scroll_frac -= n;
        if n != 0.0 {
            // wheel up (positive delta) goes into the history
            self.scroll_view(n as i64);
        }
    }

    /// How many wheel notches this event is worth, in the event's own direction.
    ///
    /// A detent — exactly ±1.0, which is what the X11 wheel buttons become — is
    /// one notch, and X11 delivers it twice (press and release, same direction,
    /// ~1 ms apart), so the second half is dropped. A touchpad fraction is
    /// carried in `frac` until it completes a unit of travel: one event is not
    /// one notch (`B40` for the child, `B86` for the scrollback — the last
    /// path without this dedup paid the pair twice).
    fn wheel_notches(
        frac: &mut f32,
        pair: &mut Option<(std::time::Instant, i8)>,
        lines: f32,
    ) -> i32 {
        // an exact compare on purpose: winit turns the wheel buttons into
        // exactly ±1.0 and a touchpad never lands there
        #[allow(clippy::float_cmp)]
        let detent = lines.abs() == 1.0;
        if !detent {
            return crate::mouse::notches(frac, lines);
        }
        let dir: i8 = if lines > 0.0 { 1 } else { -1 };
        let now = std::time::Instant::now();
        let repeated = pair.is_some_and(|(when, previous)| {
            previous == dir && now.duration_since(when).as_millis() < 10
        });
        *pair = Some((now, dir));
        if repeated {
            0
        } else {
            i32::from(dir)
        }
    }

    /// How many wheel notches this event is worth for a mouse-reporting child,
    /// in the event's own direction.
    ///
    /// A detent is one notch (the press/release pair deduplicated); a touchpad
    /// fraction is carried in `Tab::child_frac` until it completes a detent of
    /// travel (`B40`).
    fn child_wheel(&mut self, lines: f32, vertical: bool) -> i32 {
        let Tab { child_frac, .. } = &mut self.tabs[self.active];
        let frac = if vertical {
            &mut child_frac.0
        } else {
            &mut child_frac.1
        };
        Self::wheel_notches(frac, &mut self.wheel_pair, lines).abs()
    }

    /// A press on a sidebar card: switches workspace (`I9`), and the second
    /// press on the same card inside 400 ms opens the rename (`I8`). One copy,
    /// used by both mouse paths — the card is chrome and does not go silent
    /// because the child asked for the mouse (`?1000/1002/1003`).
    fn press_card(&mut self, i: usize) {
        self.bar_press = None;
        // the drag starts from here (`B49`); it only moves after 3 px, so the
        // double click that renames is never a drag by accident
        self.card_press = Some((i, self.cursor_px));
        self.card_walk = None;
        let double = self
            .card_click
            .is_some_and(|(j, when)| j == i && when.elapsed().as_millis() < 400);
        self.card_click = Some((i, std::time::Instant::now()));
        if double {
            self.card_click = None;
            self.start_rename(i);
        } else {
            self.select_workspace(i);
        }
    }

    /// A press on the tab bar: switches tab (it does not select text) and keeps
    /// the press for the reorder drag (`I10`). Same rule as `press_card`.
    fn press_tab(&mut self, i: usize) {
        self.card_press = None;
        self.card_walk = None;
        self.bar_press = Some((i, self.cursor_px.0));
        self.select_tab(i);
        self.tabs[self.active].dragging = false;
        self.tabs[self.active].press = None;
        self.redraw();
    }

    /// The release ends every chrome drag: the tab reorder (`I10`), the
    /// workspace one (`B49`) and the scrollbar (`M-M`). Both release paths call
    /// it — two arms of two functions, which had already drifted apart and
    /// left a tab being reordered by motion with the button up (`B92`).
    fn release_chrome_drags(&mut self) {
        self.bar_press = None;
        self.card_press = None;
        self.card_walk = None;
        self.scroll_drag = false;
        self.divider_drag = false;
        self.update_divider_cursor();
    }

    /// Terminal mouse: press sets the anchor, drag becomes selection, release
    /// copies. A single click paints no cell and does not touch PRIMARY.
    fn select_input(
        &mut self,
        state: ElementState,
        button: winit::event::MouseButton,
        hit: crate::chrome::Hit,
    ) {
        use crate::chrome::Hit;
        use winit::event::MouseButton::{Left, Middle};
        match (state, button) {
            (ElementState::Pressed, Left) => {
                // the sidebar, the bar and the scrollbar are chrome: they answer
                // first, with or without the child asking for the mouse, and in
                // the order `chrome::Scene::hit` answers
                match hit {
                    Hit::Card(i) => {
                        self.press_card(i);
                        return;
                    },
                    Hit::Tab(i) => {
                        self.press_tab(i);
                        return;
                    },
                    // a press on the scrollbar drags the view, not the text
                    Hit::Scrollbar => {
                        self.scroll_drag = true;
                        self.scroll_to_y(self.cursor_px.1);
                        return;
                    },
                    // `B101`: a press on the divider resizes the sidebar
                    Hit::Divider => {
                        self.divider_drag = true;
                        self.update_divider_cursor();
                        return;
                    },
                    _ => {},
                }
                self.bar_press = None;
                // clicking the history does NOT go back to live: the drag is
                // exactly to copy from there
                let px = self.cursor_px;
                let (col, row) = self.cell_at(px.0, px.1);
                // Ctrl+click opens the `OSC 8` link under the pointer (and does
                // not select): it is the same modifier that underlines them
                if self.mods.control_key() {
                    if let Some(uri) = self.link_at(row, col) {
                        self.open_link(&uri);
                        return;
                    }
                }
                let t = &mut self.tabs[self.active];
                let at = t.term.anchor_at(t.view_off, row, col);
                // Alt draws a rectangle from the press (`B5`); a block has no
                // word and no line, so the click count is not consulted
                t.sel_block = self.mods.alt_key();
                let count = if t.sel_block {
                    1
                } else {
                    match t.click {
                        Some((prev, n, when)) if prev == at && when.elapsed().as_millis() < 400 => {
                            n % 3 + 1
                        },
                        _ => 1,
                    }
                };
                t.click = Some((at, count, std::time::Instant::now()));
                let span = match count {
                    2 => t.term.word_span(at),
                    3 => t.term.line_span(at),
                    _ => None,
                };
                t.sel = span;
                // the drag extends from the start of the word/line
                t.press = Some((span.map_or(at, |s| s.a), px));
                t.dragging = true;
                self.redraw();
            },
            (ElementState::Released, Left) => {
                // releasing on the bar ends the reorder drag (I10), and on the
                // sidebar the workspace one (`B49`)
                self.release_chrome_drags();
                self.tabs[self.active].dragging = false;
                self.tabs[self.active].press = None;
                if self.tabs[self.active].sel.is_some_and(|s| s.a != s.b) {
                    // PRIMARY is the X11 convention (the middle button pastes
                    // from there). The CLIPBOARD only enters if
                    // `copy_on_select` says so: for an app that only looks at
                    // the CLIPBOARD it is convenience, but stepping on it on
                    // every drag gets in the way more than it helps.
                    if let Some(txt) = self.selection_text() {
                        let mut wrote = self.clip.set_primary(&txt);
                        if self.opts.cfg.copy_on_select {
                            wrote = self.clip.set(&txt);
                        }
                        Self::clip_unasked(wrote);
                    }
                } else {
                    self.tabs[self.active].sel = None;
                }
                self.redraw();
            },
            (ElementState::Pressed, Middle) => {
                // middle button on the CARD closes the workspace (I9); on the TAB
                // it closes the tab; on the grid it pastes PRIMARY
                match hit {
                    Hit::Card(i) => {
                        self.close_workspace(i);
                        return;
                    },
                    Hit::Tab(i) => {
                        self.bar_press = None;
                        self.close_tab_at(i);
                        return;
                    },
                    // `B101`: the divider has no middle-click action
                    Hit::Divider => return,
                    _ => {},
                }
                // pasting talks to the app, so the view goes back to live
                self.tabs[self.active].view_off = 0;
                if let Some(txt) = self.clip.primary_text() {
                    self.write_paste(&txt);
                }
            },
            _ => {},
        }
    }

    /// Reorder drag on the bar (I10): moved one tab width with the button held
    /// on the bar, the tab changes place. It only really moves after passing
    /// half of its own label (otherwise it wobbles).
    fn bar_drag(&mut self) {
        let Some((i, x0)) = self.bar_press else {
            return;
        };
        let (cw, ..) = self.cell_metrics();
        // where the press started and where we are: x pixel of tab i in the drag
        // (`M-Q`: the width is the bar's, bell included)
        let Some([_, width]) = self.chrome_layout().tab_slot(i) else {
            return;
        };
        let width = f64::from(width);
        let dx = self.cursor_px.0 - x0;
        let step = width.max(f64::from(cw));
        // the destination and the press point that goes with it: with the press
        // point fixed, every following motion event would spend the same travel
        // again and a hand that barely moved would walk the tab to the end of
        // the bar (2026-11-07)
        let (dest, consumed) = crate::mouse::drag_crossed(i, self.tabs.len(), step, dx);
        if dest == i {
            return;
        }
        self.move_tab(i, dest);
        self.bar_press = Some((dest, x0 + consumed));
        // motion path: a frame is asked for, not drawn (B4, the wheel's trap)
        self.ask_frame();
    }

    /// Drag of the divider (`B101`): the sidebar takes the width the pointer's
    /// cell names, in whole cells — at least `SIDE_MIN` and leaving the grid
    /// `CONTENT_MIN` columns while the window has them.
    fn divider_drag_to(&mut self, x: f64) {
        let (cw, _ch, pad) = self.cell_metrics();
        self.divider_want = Some(crate::chrome::side_at(x, pad, cw));
        // the frame applies it (`apply_divider`): the queued motion events then
        // cost a mark each, and the divider jumps to the newest one
        self.ask_frame();
    }

    /// `B101`: applies the width the drag marked, once per frame. Called from
    /// `redraw`, so a burst of motion events between two frames folds into one
    /// reflow at the newest target instead of one reflow per event.
    fn apply_divider(&mut self) {
        let Some(want) = self.divider_want.take() else {
            return;
        };
        let Some(r) = self.renderer.as_ref() else {
            return;
        };
        let next = crate::chrome::side_fit(want, r.config.width as f32, r.pad, r.fonts.cw);
        if next == self.side_cols {
            return;
        }
        self.side_cols = next;
        let (w, h) = (r.config.width, r.config.height);
        self.apply_size(w, h);
    }

    /// Reorder drag on the sidebar (`B49`): while the button is held on a card,
    /// the card under the pointer is the place the dragged one takes — the list
    /// moves as the hand passes, which is the one feedback that says where it
    /// will land.
    ///
    /// Nothing is auto-scrolled except at the two ends of the column, where a
    /// row is the way to walk it (`B55`): the order only changes over a card,
    /// because a place has to be named by one.
    fn card_drag(&mut self, x: f64, y: f64) {
        let Some((i, (px, py))) = self.card_press else {
            return;
        };
        if (x - px).abs() <= 3.0 && (y - py).abs() <= 3.0 {
            return;
        }
        // `B55`: in the row at either end the list walks by itself, one card per
        // `CARD_WALK`, so a workspace can be moved to a place that is off the
        // column. The order does not change while it walks: a place is a card
        // under the pointer, and the row is on the card the walk covers — the
        // drop happens on the way back, over the card that came into sight.
        if let Some(dir) = self.card_band(x, y) {
            // crossing from one row to the other keeps the cadence going
            self.card_walk_dir = dir;
            self.card_walk.get_or_insert_with(std::time::Instant::now);
            return;
        }
        self.card_walk = None;
        // off the column (or past the last card) the drag does not move: the
        // pointer has to be over a card to mean a place
        let Some(dest) = self.card_at(x, y) else {
            return;
        };
        if dest == i {
            return;
        }
        self.move_workspace(i, dest);
        self.card_press = Some((dest, (px, py)));
        self.ask_frame();
    }

    /// Reorders the workspaces (`B49`): removes the one at `from` and inserts it
    /// at `to`; the number renumbers itself, because it is positional.
    ///
    /// The front is a storage detail (`tabs`/`active`), not a place in the
    /// order. So the whole list is gathered in logical order, moved as one
    /// vector by `reorder` and scattered back with the front in whatever slot
    /// the move gave it. Nothing is spawned and nothing is killed: a move is a
    /// move.
    fn move_workspace(&mut self, from: usize, to: usize) {
        let total = self.ws_count();
        if total == 0 || from >= total {
            return;
        }
        let to = to.min(total - 1);
        if from == to {
            return;
        }
        let cur = Workspace::take(self);
        let mut parked = std::mem::take(&mut self.parked).into_iter();
        let mut all: Vec<Option<Workspace>> = (0..total)
            .map(|j| {
                if j == self.ws_idx {
                    None
                } else {
                    parked.next()
                }
            })
            .collect();
        all[self.ws_idx] = Some(cur);
        let mut all: Vec<Workspace> = all
            .into_iter()
            .map(|w| w.expect("one workspace per logical index"))
            .collect();
        let mut front = self.ws_idx;
        reorder(&mut all, &mut front, from, to);
        let front_ws = all.remove(front);
        self.parked = all;
        self.ws_idx = front;
        front_ws.into_current(self);
        self.reveal_card(self.ws_idx);
        self.sync_title();
        self.redraw();
    }

    /// Reorders (I10): removes from `i` and inserts at `d`; the active one
    /// follows the tab.
    fn move_tab(&mut self, i: usize, d: usize) {
        let d = d.min(self.tabs.len() - 1);
        if i == d || i >= self.tabs.len() {
            return;
        }
        let t = self.tabs.remove(i);
        self.tabs.insert(d, t);
        if self.active == i {
            self.active = d;
        } else if i < self.active && d >= self.active {
            self.active -= 1;
        } else if i > self.active && d <= self.active {
            self.active += 1;
        }
    }

    /// Drag: the selection only starts after 3 px (shaking the mouse with the
    /// button held must not paint a cell in reverse).
    fn drag_select(&mut self, x: f64, y: f64) {
        let Some((anchor, (px, py))) = self.tabs[self.active].press else {
            return;
        };
        if !self.tabs[self.active].dragging || ((x - px).abs() <= 3.0 && (y - py).abs() <= 3.0) {
            return;
        }
        let (col, row) = self.cell_at(x, y);
        let other =
            self.tabs[self.active]
                .term
                .anchor_at(self.tabs[self.active].view_off, row, col);
        let new = if self.tabs[self.active].sel_block {
            Span::block(anchor, other)
        } else {
            Span::new(anchor, other)
        };
        if self.tabs[self.active].sel != Some(new) {
            self.tabs[self.active].sel = Some(new);
            // motion path: a frame is asked for, not drawn (B4, the wheel's trap)
            self.ask_frame();
        }
    }

    fn selection_text(&self) -> Option<String> {
        self.tabs[self.active]
            .sel
            .and_then(|s| self.tabs[self.active].term.span_text(&s))
    }

    /// Ctrl+Shift+C: the selection or, without one, the whole viewport.
    fn copy(&mut self) {
        let txt = self.selection_text().unwrap_or_else(|| {
            self.tabs[self.active]
                .term
                .view_text(self.tabs[self.active].view_off)
        });
        if txt.is_empty() {
            return;
        }
        self.copy_asked(&txt, "Copy");
    }

    /// `B100`: the picture under the pointer, on the clipboard as a PNG.
    ///
    /// The whole picture is the bytes that arrived, untouched — for `f=100` they
    /// already are a PNG, and handing them over is the one path where what leaves
    /// the terminal is what the program sent. The visible part is a crop, and a
    /// crop is new pixels, so it is encoded here.
    fn copy_image(&mut self, target: &ImageTarget, visible_only: bool) {
        let bg = self
            .renderer
            .as_ref()
            .map_or([0, 0, 0], |r| [r.bg.0, r.bg.1, r.bg.2]);
        let out = match self
            .tabs
            .get(self.active)
            .and_then(|t| t.term.graphics.images().get(&target.image_id))
        {
            Some(img) => picture_png(img, visible_only.then_some(target.visible), bg),
            None => Err(IMAGE_GONE),
        };
        let (width, height, png) = match out {
            Ok(png) => png,
            Err(why) => {
                self.toast("Copy image", why, Severity::Warn);
                return;
            },
        };
        if png.len() > IMAGE_MAX {
            #[allow(clippy::cast_precision_loss)]
            let mb = png.len() as f64 / (1024.0 * 1024.0);
            self.toast(
                "Copy image",
                &format!("{mb:.1} MB is past the clipboard's limit of 16 MB"),
                Severity::Err,
            );
            return;
        }
        let wrote = self.clip.set_image(&png);
        if wrote == Wrote::Yes {
            #[allow(clippy::cast_precision_loss)]
            let mb = png.len() as f64 / (1024.0 * 1024.0);
            self.toast(
                "Image copied",
                &format!("PNG {width}×{height}, {mb:.1} MB"),
                Severity::Ok,
            );
        } else {
            self.toast("Copy image", CLIP_GONE, Severity::Warn);
        }
    }

    /// Ctrl+Shift+V: pastes from the CLIPBOARD.
    fn paste(&mut self) {
        match self.clip.text() {
            Some(txt) => {
                self.blink_reset();
                self.tabs[self.active].view_off = 0;
                self.write_paste(&txt);
            },
            // an empty clipboard is not an error; a missing one is, and it is
            // the case where the chord looks like it worked
            None if !self.clip.available() => self.toast("Paste", CLIP_GONE, Severity::Warn),
            None => {},
        }
    }

    /// A remote clipboard write (`OSC 52`, `M-R`): the core decoded and
    /// validated, here it lands on the system clipboard. `c` is CLIPBOARD,
    /// `p` is PRIMARY — the same targets `Ctrl+Shift+C` and the release copy
    /// use, so a remote `ssh` copy behaves like a local one. Never the
    /// reverse: the query form is refused in the parser, so a remote can
    /// write but never read.
    fn set_clipboard(&mut self, op: tortty_core::term::ClipboardOp) {
        use tortty_core::term::ClipboardOp::{Clipboard, Primary};
        match op {
            Clipboard(text) => {
                let wrote = self.clip.set(&text);
                Self::clip_unasked(wrote);
            },
            Primary(text) => {
                let wrote = self.clip.set_primary(&text);
                Self::clip_unasked(wrote);
            },
        }
    }

    /// A file dropped on the window: the path goes into the child as a paste,
    /// quoted for the shell. Nothing else happens — no new tab, no `cd`: the
    /// terminal does not know what is running, and a program that is not a shell
    /// still gets a path it can read.
    fn drop_path(&mut self, path: &std::path::Path) {
        // the seam answers with the reason it has no word for the path (`B91`):
        // pasting something else would run a command the owner did not name
        let txt = match platform::shell_quote(&path.to_string_lossy()) {
            Ok(q) => q,
            Err(why) => {
                self.toast("Drop refused", why, Severity::Err);
                return;
            },
        };
        self.blink_reset();
        self.tabs[self.active].view_off = 0;
        self.write_paste(&txt);
    }

    /// Writes the text to the child honoring bracketed paste (`?2004`).
    fn write_paste(&mut self, txt: &str) {
        let payload = self.tabs[self.active].term.paste_payload(txt);
        self.pty_write(&payload);
        self.redraw();
    }

    /// The scrollbar of the active tab, when there is history behind the view.
    /// `None` is the same `None` the renderer leaves the strip undrawn with, so a
    /// click cannot land on a bar that is not on screen.
    fn scrollbar(&self) -> Option<crate::chrome::Scrollbar> {
        let t = self.tabs.get(self.active)?;
        // B85: on the alt screen the history behind is not the view — the bar
        // would stand over a scroll that goes nowhere (the alt screen's lines
        // never enter it either). Copy-mode is excepted: its wheel walks the
        // history on purpose.
        if t.term.in_alt_screen() && self.copy.is_none() {
            return None;
        }
        crate::chrome::Scrollbar::new(t.term.scrollback.len(), t.term.rows, t.view_off)
    }

    /// Width of the window in px. Before the first frame there is no window, and
    /// then the grid's own right edge is the target — a press must not invent a
    /// wider strip than the one that will be drawn.
    fn window_w(&self) -> f64 {
        if let Some(w) = self.window.as_ref() {
            return f64::from(w.inner_size().width);
        }
        let (cw, _, pad) = self.cell_metrics();
        let cols = self.tabs.get(self.active).map_or(0, |t| t.term.cols);
        f64::from(pad + self.side_w(cw) + cols as f32 * cw)
    }

    /// Puts the view where the pointer is on the bar: the thumb sits at the
    /// bottom when the view follows the output and at the top when it is at the
    /// oldest line.
    fn scroll_to_y(&mut self, py: f64) {
        let Some(sb) = self.scrollbar() else {
            return;
        };
        let Some(off) = sb.offset_at(self.chrome_metrics(), py) else {
            return;
        };
        let cur = self.tabs[self.active].view_off as i64;
        self.scroll_view(off - cur);
    }

    fn scroll_view(&mut self, n: i64) {
        let sb = self.tabs[self.active].term.scrollback.len() as i64;
        self.tabs[self.active].view_off =
            (self.tabs[self.active].view_off as i64 + n).clamp(0, sb) as usize;
        // A touchpad delivers up to ~125 wheel events per second, and drawing a
        // frame per event made the app consume slower than X delivers: the
        // queue kept draining after the finger left the pad, which reads as
        // inertia. The frame is requested, not drawn (one draw per frame).
        if let Some(w) = self.window.as_ref() {
            w.request_redraw();
        }
    }

    /// Reads what the pty of **every** tab produced.
    ///
    /// A background tab has to be drained too: the channel is not unbounded,
    /// and a `yes` in a hidden tab would fill memory. What is reserved to the
    /// active tab is only what is "looking" (blink and view).
    fn drain(&mut self) {
        for i in 0..self.tabs.len() {
            self.drain_tab(i);
        }
        self.drain_parked();
    }

    /// What the core needs before a `feed` and only the app knows: what time
    /// it is (the core has no clock) and the `133;D` floor (`B74`), straight
    /// from the config in force. Takes the values, not the
    /// app: the caller already holds the tab mutably.
    fn sync_cmd_clock(term: &mut tortty_core::Term, now_ms: u64, shell_notify_secs: u64) {
        term.now_ms = now_ms;
        term.shell_notify_secs = shell_notify_secs;
    }

    /// The two values `sync_cmd_clock` needs, read once per drain.
    fn cmd_clock(&self) -> (u64, u64) {
        (
            self.boot.elapsed().as_millis() as u64,
            self.opts.cfg.shell_notify_secs,
        )
    }

    /// Feeds the parked workspaces (`M-K`): a notification in workspace 3 has
    /// to fire while workspace 1 is in front, and the pty produces whether
    /// anybody looks. Feed only — no title, blink or draw belongs to a parked
    /// tab. The view still follows the output so the switch back lands where
    /// it would have; toasts stay with the foreground tab, badges with whoever
    /// owns them. Mirrors the signal half of `drain_tab` through the same
    /// `pump` (hence no second formula for who owes what).
    fn drain_parked(&mut self) {
        for s in 0..self.parked.len() {
            for j in 0..self.parked[s].tabs.len() {
                let (bytes, eof) = Self::read_pty(self.parked[s].tabs[j].rx.as_ref());
                if eof {
                    self.eof = true;
                }
                if bytes.is_empty() {
                    continue;
                }
                let mark = self.parked[s].tabs[j].term.mark();
                let t0 = std::time::Instant::now();
                let view_before = self.parked[s].tabs[j].view_off;
                let alt_before = self.parked[s].tabs[j].term.in_alt_screen();
                let (now_ms, floor) = self.cmd_clock();
                Self::sync_cmd_clock(&mut self.parked[s].tabs[j].term, now_ms, floor);
                self.parked[s].tabs[j].term.clear_written();
                self.parked[s].tabs[j].term.feed(&bytes);
                self.parked[s].tabs[j].alt_flip(alt_before);
                drop_sel_under_writes(&mut self.parked[s].tabs[j]);
                if prof::enabled() {
                    prof::add_parse(t0.elapsed().as_nanos() as u64, bytes.len());
                }
                let who = format!("ws {s} tab {}", self.parked[s].tabs[j].id);
                log_sync(&mut self.parked[s].tabs[j], &who, view_before, t0);
                log_trace(&mut self.parked[s].tabs[j].term, &who);
                if self.parked[s].tabs[j].term.theme_dirty {
                    self.parked[s].tabs[j].term.theme_dirty = false;
                    let theme = self.parked[s].tabs[j].term.theme.clone();
                    if let Some(r) = self.renderer.as_mut() {
                        r.apply_theme(&theme);
                    }
                }
                if self.parked[s].tabs[j].view_off > 0 {
                    let off = self.parked[s].tabs[j].view_off;
                    // only real output moves the reader: a `?2026` repaint and an
                    // erased history are handled inside (D10)
                    self.parked[s].tabs[j].view_off =
                        self.parked[s].tabs[j].term.view_after_output(off, mark);
                }
                let mut pumped = PumpOut::default();
                let bell = self.opts.cfg.bell;
                // a parked tab is in a workspace nobody is looking at
                let presence = Presence {
                    tab_visible: false,
                    window_focused: self.focused,
                };
                self.parked[s].tabs[j].pump(bell, presence, &mut pumped);
                for _ in 0..pumped.beeps {
                    Self::beep();
                }
                if pumped.urgency {
                    self.urgency();
                }
                // no toast: a parked tab must not write over the foreground
                // `OSC 52` still lands: a remote copy in a parked tab copies
                if let Some(msg) = self.parked[s].tabs[j].term.take_refused() {
                    self.toast("Image refused", msg, Severity::Err);
                }
                if let Some(op) = self.parked[s].tabs[j].term.take_clipboard() {
                    self.set_clipboard(op);
                }
                self.parked[s].tabs[j]
                    .term
                    .serve_images(Self::read_image_file);
                let out = self.parked[s].tabs[j].term.take_child_out();
                if !out.is_empty() {
                    prof::add_write(out.len());
                    if let Some(pty) = self.parked[s].tabs[j].pty.as_mut() {
                        if !pty.write(&out) {
                            prof::add_eagain();
                        }
                    }
                }
            }
        }
    }

    /// Non-blocking read of a tab's pty channel. Shared by the front drain
    /// and the parked one (`M-K` feeds tabs nobody looks at).
    fn read_pty(rx: Option<&Receiver<Vec<u8>>>) -> (Vec<u8>, bool) {
        let mut bytes: Vec<u8> = Vec::new();
        let mut eof = false;
        if let Some(rx) = rx {
            loop {
                match rx.try_recv() {
                    Ok(v) if v.is_empty() => {
                        eof = true;
                        break;
                    },
                    Ok(v) => bytes.extend_from_slice(&v),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        eof = true;
                        break;
                    },
                }
            }
        }
        (bytes, eof)
    }

    fn drain_tab(&mut self, i: usize) {
        let (bytes, eof) = Self::read_pty(self.tabs[i].rx.as_ref());
        if eof {
            self.eof = true;
        }
        if !bytes.is_empty() {
            // D10: whoever is reading the history cannot be dragged by the
            // output that arrives — the view moves along with the lines that left.
            let mark = self.tabs[i].term.mark();
            let t0 = std::time::Instant::now();
            let view_before = self.tabs[i].view_off;
            let alt_before = self.tabs[i].term.in_alt_screen();
            let (now_ms, floor) = self.cmd_clock();
            Self::sync_cmd_clock(&mut self.tabs[i].term, now_ms, floor);
            self.tabs[i].term.clear_written();
            self.tabs[i].term.feed(&bytes);
            self.tabs[i].alt_flip(alt_before);
            drop_sel_under_writes(&mut self.tabs[i]);
            if prof::enabled() {
                prof::add_parse(t0.elapsed().as_nanos() as u64, bytes.len());
            }
            let who = format!("tab {}", self.tabs[i].id);
            log_sync(&mut self.tabs[i], &who, view_before, t0);
            log_trace(&mut self.tabs[i].term, &who);
            // `OSC 4/10/11/12` touched the colors: the renderer has to know. It
            // holds for any tab: the theme belongs to the emulator, not the tab.
            if self.tabs[i].term.theme_dirty {
                self.tabs[i].term.theme_dirty = false;
                let theme = self.tabs[i].term.theme.clone();
                if let Some(r) = self.renderer.as_mut() {
                    r.apply_theme(&theme);
                }
            }
            // I4: the title the child asked for via OSC 0/2
            self.take_osc_title(i);
            let mut pumped = PumpOut::default();
            let bell = self.opts.cfg.bell;
            let presence = Presence {
                tab_visible: i == self.active,
                window_focused: self.focused,
            };
            self.tabs[i].pump(bell, presence, &mut pumped);
            for _ in 0..pumped.beeps {
                Self::beep();
            }
            if pumped.urgency {
                self.urgency();
            }
            if i == self.active {
                // the progress may have moved, and under `progress_show = title`
                // it is part of the label (`sync_title` returns at once when the
                // text did not change)
                self.sync_title();
            }
            if let Some(msg) = self.tabs[i].term.take_refused() {
                // `B3`: the protocol that asks has no error channel, so the
                // owner is told instead of a silence that reads as a broken image
                self.toast("Image refused", msg, Severity::Err);
            }
            // `OSC 52`: the child set the clipboard (a remote `ssh` copies),
            // parked or front — the drain is per tab
            if let Some(op) = self.tabs[i].term.take_clipboard() {
                self.set_clipboard(op);
            }
            self.tabs[i].term.serve_images(Self::read_image_file);
            if i == self.active {
                self.blink_text = self.tabs[i].term.grid.iter().any(|r| {
                    r.cells
                        .iter()
                        .any(|c| c.flags & tortty_core::cell::BLINK != 0)
                });
            }
            if self.tabs[i].view_off > 0 {
                let off = self.tabs[i].view_off;
                // only real output moves the reader: a `?2026` repaint is one
                // frame of what is already on screen, and a `3J` takes the anchor
                // with it instead of throwing the view at the top (B41)
                let after = self.tabs[i].term.view_after_output(off, mark);
                if after != off {
                    // `B53`: who moved the reader. The window lines cannot say —
                    // a program that scrolls *between* frames leaves no trace
                    // there, and that is exactly the case under investigation.
                    let t = &self.tabs[i].term;
                    log::line(
                        log::Level::Info,
                        "view",
                        &format!(
                            "{who} {off}→{after} — scrolled {}→{} (sync {}→{}), gen {}→{}, \
                             hist {}→{}, open {}",
                            mark.scrolled(),
                            t.scrolled,
                            mark.redraw(),
                            t.scrolled_sync,
                            mark.generation(),
                            t.hist_gen,
                            mark.history(),
                            t.scrollback.len(),
                            t.sync_open().is_some(),
                        ),
                    );
                }
                self.tabs[i].view_off = after;
            }
        }
        let out = self.tabs[i].term.take_child_out();
        if !out.is_empty() {
            prof::add_write(out.len());
            if let Some(pty) = self.tabs[i].pty.as_mut() {
                if !pty.write(&out) {
                    prof::add_eagain();
                }
            }
        }
    }

    /// File errors read at startup: they become a toast on the first tick.
    pub fn startup_errors(&mut self, errs: Vec<tortty_core::config::Error>) {
        self.cfg_errors = errs.iter().map(std::string::ToString::to_string).collect();
        self.startup_errs = errs;
    }

    /// Resets the blink: right after a key the cursor must be lit. Without this
    /// the cursor may "vanish" at the exact instant the person looks at it.
    fn blink_reset(&mut self) {
        self.blink_epoch = std::time::Instant::now();
        if !self.blink_phase {
            self.blink_phase = true;
            if let Some(w) = self.window.as_ref() {
                w.request_redraw();
            }
        }
    }

    /// Blink state of this frame (G12).
    ///
    /// The cursor blinks if the config allows it **and** the program did not ask
    /// for a steady cursor via `CSI 6 q` (4/6 = steady). Text with SGR 5 always
    /// blinks — the program asked for it, not the config. In copy-mode the
    /// mode's cursor blinks always: it is a mode indicator, not the terminal's
    /// cursor, and the config that mutes the terminal's does not mute the mode
    /// (the same rule tmux follows).
    fn blink(&self) -> crate::render::Blink {
        let phase = self.blink_phase;
        if self.copy.is_some() {
            return crate::render::Blink {
                phase,
                cursor: phase,
            };
        }
        crate::render::Blink {
            phase,
            cursor: !self.cursor_blinks() || phase,
        }
    }

    /// Should the cursor blink? The config rules, but `CSI 6 q` with an even
    /// shape (4/6) asks for a steady cursor and wins for as long as the program
    /// wants it.
    fn cursor_blinks(&self) -> bool {
        self.opts.cfg.cursor_blink
            && self.tabs[self.active]
                .term
                .app_cursor_style
                .is_none_or(|(_, pisca)| pisca)
    }

    /// Is anything blinking on screen (cursor or text with SGR 5)? Only in that
    /// case does the loop need to wake up in the middle of the period.
    fn blink_active(&self) -> bool {
        self.copy.is_some()
            || (self.cursor_blinks() && self.tabs[self.active].term.cursor_visible)
            || self.has_text_piscando()
    }

    /// Is there a cell with SGR 5 on screen? Without this the loop would have no
    /// reason to wake up mid blink period when the cursor is steady.
    fn has_text_piscando(&self) -> bool {
        self.blink_text
    }

    /// Both selections at once — CLIPBOARD for the app that reads it, PRIMARY for
    /// the middle button — answering with the CLIPBOARD's verdict, which is the
    /// one the owner pastes from.
    fn copy_both(&mut self, txt: &str) -> Wrote {
        let wrote = self.clip.set(txt);
        self.clip.set_primary(txt);
        wrote
    }

    /// The copy a key press asked for. When it does not land, the box says it: a
    /// chord that silently does nothing is the worse failure, because the owner
    /// finds out at the paste, somewhere else, with the text gone.
    fn copy_asked(&mut self, txt: &str, what: &str) {
        if self.copy_both(txt) != Wrote::Yes {
            self.toast(what, CLIP_GONE, Severity::Warn);
        }
    }

    /// The copy nobody asked for — the PRIMARY on a selection release, a
    /// program's `OSC 52`. A line in the log, and only the first one: the fact it
    /// reports does not change between two drags, and a box on screen for a
    /// gesture the owner did not aim at the clipboard would be worse than the
    /// silence it replaces.
    fn clip_unasked(wrote: Wrote) {
        if wrote == Wrote::FailedFirst {
            log::line(log::Level::Warn, "clip", CLIP_GONE);
        }
    }

    /// Shows a notice on screen: a title, an optional detail and a shade. An
    /// equal message in a row becomes a count ("×3"), not a second box — whoever
    /// saves the file ten times does not want ten notices.
    ///
    /// A **different** notice does not overwrite the one being read: it waits in
    /// the queue and takes the screen when its turn comes.
    fn toast(&mut self, title: &str, detail: &str, severity: Severity) {
        self.toast_for(title, detail, severity, None);
    }

    /// Same, with the time on screen chosen by the caller. A notification keeps
    /// the 8 s the badge floor assumes, which is neither the receipt's 3 s nor
    /// the error's 10 s.
    fn toast_for(&mut self, title: &str, detail: &str, severity: Severity, life: Option<Duration>) {
        let mut t = Toast::new(title, detail, severity);
        if let Some(life) = life {
            t.life = life;
        }
        // the level of the line is the severity of the box: a warning on screen is
        // a warning in the file, and the area says it was a toast
        log::line(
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
            self.ask_frame();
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
        self.ask_frame();
    }

    /// Takes the notice out of the screen (the clock ran out or the owner
    /// clicked) and gives the turn to whatever was waiting.
    fn drop_toast(&mut self) {
        if self.toast.take().is_none() {
            return;
        }
        self.next_toast();
    }

    /// Toast for the renderer, with the count when there was a repeat.
    fn toast_text(&self) -> Option<ToastText> {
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

    /// One audible BEL to our stdout (a real terminal beeps; in a graphical
    /// session that is what is left without an audio library).
    fn beep() {
        let mut out = std::io::stdout();
        let _ = out.write_all(b"\x07");
        let _ = out.flush();
    }

    /// Window urgency outside the bell config: a notification is an explicit
    /// "look here", while `bell` governs only BEL.
    fn urgency(&mut self) {
        if let Some(w) = self.window.as_ref() {
            w.request_user_attention(Some(UserAttentionType::Informational));
            self.attention_asked = true;
        }
    }

    /// `B90`: the X11 urgency hint is a **bit**, and nobody clears it for us —
    /// `winit` writes `WM_HINTS.urgent` on the request above and never on
    /// `FocusIn`, so one notification left the window demanding attention for
    /// the rest of the session (the taskbar in bold). Saying "nothing needed"
    /// when the focus comes back is what puts it out.
    ///
    /// Where it does nothing, it does no harm: on Wayland `winit` returns before
    /// touching anything (the compositor owns the removal), and on Windows the
    /// call returns early because this window is the active one by now — the
    /// `FLASHW_TIMERNOFG` flash was already stopping by itself when the window
    /// came to the front.
    fn attention_off(&mut self) {
        if !std::mem::take(&mut self.attention_asked) {
            return;
        }
        if let Some(w) = self.window.as_ref() {
            w.request_user_attention(None);
        }
    }

    /// Config file auto-reload (K12): every 250 ms it checks the `mtime`;
    /// changed, it reparses. **Any** error keeps the configuration already in
    /// force — half a configuration is worse than none.
    fn check_config(&mut self) {
        const INTERVAL: Duration = Duration::from_millis(250);
        if self.cfg_checked.elapsed() < INTERVAL {
            return;
        }
        self.cfg_checked = std::time::Instant::now();
        let Some(path) = self.opts.cfg_path.clone() else {
            return;
        };
        let Ok(mtime) = std::fs::metadata(&path).and_then(|m| m.modified()) else {
            return;
        };
        if self.cfg_mtime == Some(mtime) {
            return;
        }
        self.cfg_mtime = Some(mtime);
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let (new, errs) = crate::cli::Options::build(self.over.clone());
        self.cfg_errors = errs.iter().map(std::string::ToString::to_string).collect();
        if !errs.is_empty() {
            log::line(
                log::Level::Warn,
                "config",
                &format!(
                    "{} kept; {} error(s), the first at {}",
                    path.display(),
                    errs.len(),
                    errs[0]
                ),
            );
            // K13: the file is edited in an editor, which does not show our log
            // — the notice has to appear on screen with the first line, the
            // count, and the fact that what is running did not change.
            self.toast(
                "Configuration error",
                &notice_config(&errs, true),
                Severity::Err,
            );
            return;
        }
        log::line(
            log::Level::Info,
            "config",
            &format!("{} reloaded", path.display()),
        );
        // The file is saved while the terminal runs, and the owner needs to know
        // it took effect — not only when the previous save was refused. The
        // family and the size are the proof that this is the file in force (the
        // python says "Configuration applied" with the same two facts).
        let applied = format!("{} {} pt", new.font_family, new.font_size_pt);
        self.toast("Configuration applied", &applied, Severity::Ok);
        self.apply_options(new, &text);
    }

    /// Applies the new configuration to what is already running.
    fn apply_options(&mut self, new: Options, text: &str) {
        let font_changed = new.font_family != self.opts.font_family
            || (new.font_size_pt - self.opts.font_size_pt).abs() > f32::EPSILON
            || (new.dpi - self.opts.dpi).abs() > f32::EPSILON;
        let log_changed = new.debug_log != self.opts.debug_log;
        self.tabs[self.active].term.scrollback_limit = new.scrollback;
        while self.tabs[self.active].term.scrollback.len()
            > self.tabs[self.active].term.scrollback_limit
        {
            self.tabs[self.active].term.scrollback.pop_front();
        }
        self.opts.cfg = new.cfg.clone();
        self.opts.scrollback = new.scrollback;
        self.tabs[self.active].term.theme = new.cfg.theme();
        if let Some(r) = self.renderer.as_mut() {
            r.apply_theme(&self.tabs[self.active].term.theme);
            r.apply_layout(&new.cfg);
        }
        let _ = text;
        if font_changed {
            self.opts.font_family = new.font_family;
            self.opts.font_size_pt = new.font_size_pt;
            self.opts.dpi = new.dpi;
            self.rebuild_renderer();
        }
        if log_changed {
            match new.debug_log.as_deref() {
                Some(path) => log::set(path),
                None => log::set(""),
            }
            // the reload is the moment the file changes, so the old path must go:
            // without it every later reload would reopen the same file and print
            // the prologue again
            self.opts.debug_log = new.debug_log;
            if log::on() {
                self.log_prologue();
            }
        }
        // the padding changed: the grid is another one, so ask for the size again
        if let (Some(win), Some(r)) = (self.window.as_ref(), self.renderer.as_ref()) {
            let (cols, rows) = self.grid_from_px(r.config.width, r.config.height);
            if cols != self.tabs[self.active].term.cols || rows != self.tabs[self.active].term.rows
            {
                let size = win.inner_size();
                self.apply_size(size.width, size.height);
            }
        }
        self.redraw();
    }

    /// Font changed: the atlas is another one, so rebuild font + renderer (the
    /// window and the pty stay the same).
    fn rebuild_renderer(&mut self) {
        let (Some(window), Some(old)) = (self.window.clone(), self.renderer.take()) else {
            return;
        };
        let scale = window.scale_factor();
        let fonts = match Fonts::new(&self.opts.font_family, self.font_px(scale)) {
            Ok(f) => f,
            Err(e) => {
                log::line(log::Level::Err, "font", &e);
                self.renderer = Some(old);
                return;
            },
        };
        drop(old);
        match Renderer::new(&window, fonts, self.opts.vsync, &self.opts.cfg) {
            Ok(r) => self.renderer = Some(r),
            Err(e) => log::line(
                log::Level::Err,
                "gpu",
                &format!("while switching the font: {e}"),
            ),
        }
        let size = window.inner_size();
        self.apply_size(size.width, size.height);
    }

    /// Asks for a frame instead of drawing one.
    ///
    /// `redraw` presents synchronously, and a handler that calls it pays one
    /// present per event: on a motion path (`drag_select`, `bar_drag`) the
    /// events arrive faster than the present, the X queue grows and the drag
    /// keeps moving after the hand stops — the same trap the wheel had (B4).
    /// `request_redraw` is coalesced by `winit` into one `RedrawRequested` per
    /// event loop iteration, and the frame gate keeps the pacing.
    fn ask_frame(&self) {
        if let Some(w) = self.window.as_ref() {
            w.request_redraw();
        }
    }

    fn redraw(&mut self) {
        self.drain();
        self.apply_divider();
        self.clamp_cards();
        let blink = self.blink();
        let toast = self.toast_text();
        let tabs = if self.tabs.len() > 1 {
            Some(self.tabinfo())
        } else {
            None
        };
        let cards = self.wscards();
        let sidebar = if self.ws_count() > 1 {
            Some(cards)
        } else {
            None
        };
        let search = self.search_view();
        let menu = self.menu_view();
        let frame = crate::render::Frame {
            tab: self.tabs[self.active].id,
            metrics: self.chrome_metrics(),
            term: &self.tabs[self.active].term,
            view_off: self.tabs[self.active].view_off,
            sel: self.tabs[self.active].sel,
            cursor: self.cursor(),
            blink,
            toast: toast.as_ref(),
            tabs: tabs.as_deref(),
            sidebar: sidebar.as_deref(),
            cards_off: self.card_off,
            divider_hover: self.divider_drag || self.chrome_hover == crate::chrome::Hit::Divider,
            links: self.mods.control_key(),
            copy: self.copy.is_some(),
            search: search.as_ref(),
            menu: menu.as_ref(),
        };
        let drew = {
            let Some(renderer) = self.renderer.as_mut() else {
                return;
            };
            match renderer.render(&frame) {
                crate::render::FrameOutcome::Drawn => true,
                crate::render::FrameOutcome::Reconfigure => {
                    let (w, h) = (renderer.config.width, renderer.config.height);
                    renderer.resize(w, h);
                    false
                },
                crate::render::FrameOutcome::Fatal => {
                    self.exiting = true;
                    false
                },
                crate::render::FrameOutcome::Skipped => false,
            }
        };
        // a picture the GPU side could not draw is said here, the same way the
        // core says what it refuses on the wire: the alternative is a hole in the
        // screen with no explanation
        let refused = self
            .renderer
            .as_mut()
            .map_or_else(Vec::new, crate::render::Renderer::take_refused);
        for msg in refused {
            self.toast("Image refused", &msg, Severity::Err);
        }
        // damage consumed **only** when the frame was actually presented: a
        // skipped frame (occlusion/timeout) must not clear the mark, otherwise
        // the dirty line stays stale on screen forever (A17/G17)
        if drew {
            self.tabs[self.active].term.clear_damage();
        }
    }

    fn apply_size(&mut self, w: u32, h: u32) {
        // `B101`: a window too narrow for the remembered sidebar gives the grid
        // its `CONTENT_MIN` back before the grid is counted
        if let Some(r) = self.renderer.as_ref() {
            let fit = crate::chrome::side_fit(self.side_cols, w as f32, r.pad, r.fonts.cw);
            if fit != self.side_cols {
                self.side_cols = fit;
            }
        }
        // the bar enters the count before the grid: with N tabs the grid is one
        // row shorter, and every tab follows (each pty is resized)
        let (ch, _cw, side) = self.renderer.as_ref().map_or((0.0, 0.0, 0.0), |r| {
            (r.fonts.ch, r.fonts.cw, self.side_w(r.fonts.cw))
        });
        let bar = ch * f32::from(u8::from(self.tabs.len() > 1));
        if let Some(r) = self.renderer.as_mut() {
            r.set_bar(bar);
            r.set_side(side);
            r.resize(w, h);
        }
        let (cols, rows) = self.grid_from_px(w, h);
        let cell = self.cell_px();
        // the parser needs the same cell size to answer `CSI 14/16 t` and for
        // the default `c=`/`r=` of images (H9). It was the core's 10x19 default:
        // the image came out 5x3 cells instead of 4x2 in a 15x29 cell.
        let cell_u = (cell.0.max(1.0) as u32, cell.1.max(1.0) as u32);
        for t in &mut self.tabs {
            t.term.cell_size = cell_u;
            if cols != t.term.cols || rows != t.term.rows {
                t.sel = t.term.resize_keep(cols, rows, t.sel);
                if let Some(pty) = t.pty.as_mut() {
                    pty.resize(cols as u16, rows as u16, cell);
                }
                t.view_off = 0;
            }
        }
        if !self.spawned {
            if let Some(wake) = self.wake.clone() {
                self.spawned = true;
                if let Some(layout) = self.restore.take() {
                    self.restore_layout(&layout, &wake, cols, rows);
                } else {
                    self.spawn_shell(cols, rows, wake);
                }
            }
        }
        // the socket target rules: if the WM delivered fewer cells, ask for the
        // difference back (`request_inner_size` is only a suggestion)
        if let Some((wc, wr)) = self.want {
            if (cols, rows) == (wc, wr) {
                self.want = None;
            } else if self.adjust_left > 0 {
                self.adjust_left -= 1;
                if let (Some(win), Some(r)) = (self.window.as_ref(), self.renderer.as_ref()) {
                    let dw = (wc as f32 - cols as f32) * r.fonts.cw;
                    let dh = (wr as f32 - rows as f32) * r.fonts.ch;
                    let nw = (w as f32 + dw).round().max(1.0) as u32;
                    let nh = (h as f32 + dh).round().max(1.0) as u32;
                    let _ = win.request_inner_size(PhysicalSize::new(nw, nh));
                }
            }
        }
    }

    #[allow(clippy::too_many_lines)] // one arm per protocol verb
    fn debug_dispatch(&mut self, line: &str) -> String {
        let req: serde_json::Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => return debugsock::err("invalid json"),
        };
        let cmd = req.get("cmd").and_then(|c| c.as_str()).unwrap_or("");
        match cmd {
            "state" => {
                let (cw, ch) = match &self.renderer {
                    Some(r) => (r.fonts.cw, r.fonts.ch),
                    None => (0.0, 0.0),
                };
                let at = self.cell_at(self.cursor_px.0, self.cursor_px.1);
                let sel_json = match self.tabs[self.active].sel {
                    Some(s) => serde_json::json!({
                        "a": [s.a.line, s.a.col],
                        "b": [s.b.line, s.b.col],
                        "scrolled": self.tabs[self.active].term.scrolled,
                    }),
                    None => serde_json::Value::Null,
                };
                debugsock::ok(serde_json::json!({
                    "pid": std::process::id(),
                    "cols": self.tabs[self.active].term.cols,
                    "rows": self.tabs[self.active].term.rows,
                    "cursor": [self.tabs[self.active].term.cy, self.tabs[self.active].term.cx],
                    "title": self.tabs[self.active].term.title,
                    "view_off": self.tabs[self.active].view_off,
                    "scrolled": self.tabs[self.active].term.scrolled,
                    "scrollback": self.tabs[self.active].term.scrollback.len(),
                    "alt": self.tabs[self.active].term.in_alt_screen(),
                    "sync": self.tabs[self.active].term.sync_output,
                    "mouse_mode": self.tabs[self.active].term.mouse_mode,
                    "mouse_sgr": self.tabs[self.active].term.mouse_sgr,
                    "mouse_utf8": self.tabs[self.active].term.mouse_utf8,
                    "mouse_px": self.tabs[self.active].term.mouse_px,
                    "cwd": self.tabs[self.active].term.cwd,
                    "cursor_px": [self.cursor_px.0, self.cursor_px.1],
                    "cell_at": [at.0, at.1],
                    "sel": sel_json,
                    "cell": [cw, ch],
                    "side": self.side_cols,
                    "font": match &self.renderer { Some(r) => r.fonts.family.clone(), None => String::new() },
                    "font_px": match &self.renderer { Some(r) => r.fonts.px, None => 0.0 },
                    "tabs": self.tabs.len(),
                    // damage (A17/G17): how many lines/cells were rebuilt since
                    // the start. It is the proof that partial drawing works —
                    // without depending on looking at the screen.
                    "draws": self.renderer.as_ref().map_or(0, |r| r.draw),
                    "last_frame": self.renderer.as_ref().map_or("", |r| r.last),
                    "drawn": self.renderer.as_ref().map_or(0, |r| r.drawn),
                    "skips": self.renderer.as_ref().map_or(0, |r| r.skips),
                    "last_damage": self.renderer.as_ref().map_or("", |r| r.last_damage.as_str()),
                    "frames_all": self.renderer.as_ref().map_or(0, |r| r.frames_all),
                    "rows_max": self.renderer.as_ref().map_or(0, |r| r.rows_max),
                    "all_reason": self.renderer.as_ref().map_or("", |r| r.all_reason),
                    "dirty_all": self.tabs[self.active].term.dirty_all,
                    "global_marks": self.tabs[self.active].term.global_marks,
                    "global_why": self.tabs[self.active].term.global_why,
                    "dirty_rows": self.tabs[self.active].term.dirty.iter().filter(|d| **d).count(),
                    "rows_built": self.renderer.as_ref().map_or(0, |r| r.rows_built),
                    "cells_built": self.renderer.as_ref().map_or(0, |r| r.cells_built),
                    // kitty images: without this there is no way to check the
                    // placement without looking at the screen
                    "images": self.tabs[self.active].term.graphics.images().len(),
                    // `B2`: an animation is a clock, so a probe has to be able to
                    // read which frame is on screen without watching pixels
                    "anims": self.tabs[self.active]
                        .term
                        .graphics
                        .images()
                        .values()
                        .filter(|i| i.frame_count() > 1)
                        .map(|i| serde_json::json!({
                            "id": i.id,
                            "frames": i.frame_count(),
                            "current": i.current(),
                            "mode": i.anim.mode,
                            "gap": i.gap_ms(i.current()),
                        }))
                        .collect::<Vec<_>>(),
                    // notifications (M-K): what is still unacknowledged, for
                    // probes that cannot watch the toast
                    "notifs": self.tabs.iter().filter(|t| t.alert()).count()
                        + self
                            .parked
                            .iter()
                            .flat_map(|w| w.tabs.iter())
                            .filter(|t| t.alert())
                            .count(),
                    "notif": if self.tabs[self.active].alert() {
                        self.tabs[self.active].term.last_notification()
                    } else {
                        String::new()
                    },
                    // the notice on screen and how many are waiting behind it:
                    // a probe checking the box does not have to read pixels
                    "toast": self.toast.as_ref().filter(|t| !t.expired()).map(|t| {
                        serde_json::json!({
                            "title": t.title,
                            "detail": t.detail,
                            "severity": format!("{:?}", t.severity),
                            "times": t.times,
                        })
                    }),
                    "toast_queue": self.toast_queue.len(),
                    "placements": self.tabs[self.active]
                        .term
                        .graphics
                        .placements()
                        .iter()
                        .map(|p| {
                            serde_json::json!({
                                "id": p.image_id,
                                "pid": p.id,
                                "z": p.z,
                                "col": p.col,
                                "row": p.line,
                                "cols": p.cols,
                                "rows": p.rows,
                                "dx": p.dx,
                                "dy": p.dy,
                            })
                        })
                        .collect::<Vec<_>>(),
                    "active": self.active,
                    "tab_titles": self.tabs.iter().map(|t| self.shown_title(t)).collect::<Vec<_>>(),
                    "workspaces": self.ws_count(),
                    "ws": self.ws_idx,
                    "ws_names": self.wscards().into_iter().map(|c| c.name).collect::<Vec<_>>(),
                    // sidebar scroll (B42): a probe can drive the wheel and check
                    // the list without looking at the screen
                    "cards_off": self.card_off,
                    "cards_visible": self.cards_visible(),
                    // badges and card alerts (`B8`): a tab keeps its own, and a
                    // card is any tab of its workspace waiting — both are read
                    // here so a probe can tell the two apart
                    "tabs_alert": self.tabs.iter().map(Tab::alert).collect::<Vec<_>>(),
                    "cards_alert": self.wscards().iter().map(|c| c.alert).collect::<Vec<_>>(),
                    "tabs_progress": self.tabs.iter()
                        .map(|t| t.term.progress.map(|p| serde_json::json!([p.state, p.pct])))
                        .collect::<Vec<_>>(),
                    "search": self.search.as_ref().map(|s| {
                        serde_json::json!([s.query, s.at, s.hits.len()])
                    }),
                    // the open context menu (`B64`): which rows, which card or
                    // tab it acts on, and where the box landed in window px —
                    // a probe can check the anchor without reading pixels
                    "menu": self.menu_open.as_ref().and_then(|state| {
                        let m = self.menu_layout()?;
                        let metrics = self.chrome_metrics();
                        let (pad, side, bar) = (
                            f64::from(metrics.pad),
                            f64::from(metrics.side),
                            f64::from(metrics.bar),
                        );
                        Some(serde_json::json!({
                            "items": m.items.iter().map(|i| i.label()).collect::<Vec<_>>(),
                            "enabled": state.enabled,
                            // the row the pointer or the arrows lit (`B82`): a
                            // probe drives the mouse and reads the answer, which
                            // is the half a capture cannot say
                            "hover": state.hover,
                            "subject": state.subject,
                            "at": [state.at.0, state.at.1],
                            "rect": [
                                f64::from(m.rect[0]) + pad + side,
                                f64::from(m.rect[1]) + pad + bar,
                                m.rect[2],
                                m.rect[3],
                            ],
                        }))
                    }),
                    "status": self.tabs[self.active]
                        .term
                        .status
                        .records()
                        .map(|(id, r)| serde_json::json!([
                            id,
                            r.state.name(),
                            r.progress,
                            r.app,
                            r.msg,
                        ]))
                        .collect::<Vec<_>>(),
                    "marks": self.tabs[self.active]
                        .term
                        .marks
                        .all()
                        .iter()
                        .rev()
                        .take(8)
                        .rev()
                        .map(|m| serde_json::json!([m.line, m.kind as u8, m.status]))
                        .collect::<Vec<_>>(),
                    "errors": self.cfg_errors,
                    "xid": self.xid(),
                    "config": self.opts.cfg_path.as_ref().map_or_else(String::new, |p| p.display().to_string()),
                    // which template of the defaults applied: the state verb is how
                    // a probe answers "why is this chord bound here"
                    "config_os": tortty_core::config::Os::current().name(),
                    // where the progress is drawn: a probe reads this instead of
                    // guessing which of the three shapes to look for
                    "progress_show": match self.opts.cfg.progress_show {
                        tortty_core::config::ProgressShow::None => "none",
                        tortty_core::config::ProgressShow::Title => "title",
                        tortty_core::config::ProgressShow::Bar => "bar",
                    },
                    "dpi": self.opts.dpi,
                    "padding": self.opts.cfg.padding,
                    "advance": cw,
                    "pin": self.tabs[self.active].view_off,
                }))
            },
            "text" => {
                let where_ = req.get("where").and_then(|v| v.as_str()).unwrap_or("view");
                let start = req
                    .get("start")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0) as usize;
                let count = req
                    .get("count")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(40)
                    .clamp(1, 2000) as usize;
                let lines: Vec<String> = match where_ {
                    "history" => self.tabs[self.active].term.history_text(start, count),
                    "screen" => (start..(start + count).min(self.tabs[self.active].term.rows))
                        .map(|y| self.tabs[self.active].term.row_text(y))
                        .collect(),
                    _ => self.tabs[self.active]
                        .term
                        .visible_rows(self.tabs[self.active].view_off)
                        .iter()
                        .skip(start)
                        .take(count)
                        .map(|r| r.text())
                        .collect(),
                };
                debugsock::ok(serde_json::json!({ "lines": lines }))
            },
            // the notification list (`M-K`): every tab's, newest first, with
            // where it came from. It is the textual form of the note list the
            // owner wants as a menu, so the flow can be probed today.
            "notifications" => {
                let mut all = Vec::new();
                let mut push = |ws: usize, tab: usize, alert: bool, t: &Tab| {
                    for n in t.term.notifications.entries() {
                        all.push(serde_json::json!({
                            "ws": ws,
                            "tab": tab,
                            "alert": alert,
                            "source": n.source.name(),
                            "id": n.id,
                            "title": n.title,
                            "body": n.body,
                            "shade": format!("{:?}", n.shade),
                            "text": n.label(),
                        }));
                    }
                };
                for (i, t) in self.tabs.iter().enumerate() {
                    push(self.ws_idx, i, t.alert(), t);
                }
                for (slot, w) in self.parked.iter().enumerate() {
                    let ws = if slot < self.ws_idx { slot } else { slot + 1 };
                    for (i, t) in w.tabs.iter().enumerate() {
                        push(ws, i, t.alert(), t);
                    }
                }
                debugsock::ok(serde_json::json!({ "notifications": all }))
            },
            "write" => match req.get("data").and_then(|v| v.as_str()) {
                Some(data) => {
                    self.pty_write(data.as_bytes());
                    debugsock::ok(serde_json::json!({}))
                },
                None => debugsock::err("write needs data (string)"),
            },
            // what a file dropped on the window does, without needing a drag
            // source: the same path the XDND event takes (`drop_path`)
            "drop" => match req.get("path").and_then(|v| v.as_str()) {
                Some(path) => {
                    self.drop_path(std::path::Path::new(path));
                    debugsock::ok(serde_json::json!({}))
                },
                None => debugsock::err("drop needs path (string)"),
            },
            // the text Ctrl+Shift+C would put in the clipboard, without the
            // clipboard: the shape of a selection (a block, `B5`) is only visible
            // in what it copies
            "sel" => debugsock::ok(serde_json::json!({
                "text": self.selection_text(),
                "block": self.tabs[self.active].sel.is_some_and(|s| s.is_block()),
            })),
            "resize" => {
                let cols = req
                    .get("cols")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0) as usize;
                let rows = req
                    .get("rows")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0) as usize;
                if cols == 0 || rows == 0 {
                    return debugsock::err("resize needs cols and rows > 0");
                }
                self.want = Some((cols, rows));
                self.adjust_left = 4;
                if let (Some(w), Some(r)) = (self.window.as_ref(), self.renderer.as_ref()) {
                    let pw = (cols as f32 * r.fonts.cw).round() as u32;
                    let ph = (rows as f32 * r.fonts.ch).round() as u32;
                    let _ = w.request_inner_size(PhysicalSize::new(pw.max(1), ph.max(1)));
                }
                debugsock::ok(serde_json::json!({ "requested": [cols, rows] }))
            },
            // tabs via socket: what the keyboard does, testable without XTest
            "tab" => {
                let op = req.get("op").and_then(|v| v.as_str()).unwrap_or("state");
                match op {
                    "new" => self.new_tab(&NewTab::default()),
                    "close" => self.close_tab(),
                    "select" => {
                        let n = req
                            .get("n")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0) as usize;
                        self.select_tab(n);
                    },
                    "state" => {},
                    other => return debugsock::err(format!("tab op: {other:?}")),
                }
                debugsock::ok(serde_json::json!({
                    "tabs": self.tabs.len(),
                    "active": self.active,
                    "titles": self.tabs.iter().map(Tab::title).collect::<Vec<_>>(),
                }))
            },
            "keys" => match req.get("data").and_then(|v| v.as_str()) {
                Some(spec) => {
                    // same path as the real keyboard: local shortcut first (which
                    // may eat the key), then the encoder
                    let Some(k) = key_from_spec(spec) else {
                        return debugsock::err(format!("unknown key: {spec}"));
                    };
                    if self.press_local_keys(&k) {
                        return debugsock::ok(serde_json::json!({
                            "keys": [0],
                            "hex": String::new(),
                            "handled": true,
                        }));
                    }
                    let bytes = crate::keys::encode_parts(
                        k.named,
                        k.character,
                        k.text,
                        k.mods,
                        self.tabs[self.active].term.app_cursor,
                        self.tabs[self.active].term.kbd_flags,
                    )
                    .unwrap_or_default();
                    self.pty_write(&bytes);
                    let hex = hex(&bytes);
                    debugsock::ok(serde_json::json!({
                        "keys": [bytes.len()],
                        "hex": hex,
                        "handled": false,
                    }))
                },
                None => debugsock::err("keys needs data"),
            },
            "prof" => {
                if let Some(on) = req.get("on").and_then(serde_json::Value::as_bool) {
                    if on {
                        prof::reset();
                    }
                    prof::set_on(on);
                }
                debugsock::ok(prof::fields())
            },
            // OSC probe: the last raw payloads the parser saw, from the active
            // tab, newest to oldest. It is what answers "why does the tab bar
            // show garbage" without recompiling anything.
            "osc" => {
                let tab = req
                    .get("tab")
                    .and_then(serde_json::Value::as_u64)
                    .map_or(self.active, |n| n as usize);
                let Some(t) = self.tabs.get(tab) else {
                    return debugsock::err(format!("tab {tab} does not exist"));
                };
                let events: Vec<_> = t
                    .term
                    .osc_seen
                    .iter()
                    .rev()
                    .map(|o| {
                        serde_json::json!({
                            "hex": hex(&o.raw),
                            "text": String::from_utf8_lossy(&o.raw),
                            "truncated": o.truncated,
                            "title": o.title,
                        })
                    })
                    .collect();
                debugsock::ok(serde_json::json!({
                    "tab": tab,
                    "title": self.tabs[tab].term.title,
                    "events": events,
                }))
            },
            "log" => {
                // turns on/off/changes the path at runtime; `off` turns it off
                let value = req.get("value").and_then(|v| v.as_str()).unwrap_or("off");
                log::set(value);
                self.opts.debug_log = if value.is_empty() || value == "off" {
                    None
                } else {
                    Some(value.to_string())
                };
                if log::on() {
                    self.log_prologue();
                }
                debugsock::ok(serde_json::json!({ "path": value }))
            },
            "quit" => {
                self.exiting = true;
                debugsock::ok(serde_json::json!({}))
            },
            _ => debugsock::err(format!("unknown cmd: {cmd:?}")),
        }
    }

    /// The first tab: `--cmd` when given, else the shell from the config.
    fn spawn_shell(&mut self, cols: usize, rows: usize, wake: Arc<dyn Fn() + Send + Sync>) {
        let cmd = self.opts.cmd.clone();
        self.spawn_tab(self.active, cols, rows, wake, None, cmd.as_deref());
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_tab(
        &mut self,
        i: usize,
        cols: usize,
        rows: usize,
        wake: Arc<dyn Fn() + Send + Sync>,
        cwd: Option<&std::path::Path>,
        cmd: Option<&str>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        match Pty::spawn(
            cmd,
            self.opts.cfg.shell.as_deref(),
            cwd,
            cols as u16,
            rows as u16,
            self.cell_px(),
            tx,
            wake,
        ) {
            Ok(p) => {
                self.tabs[i].pty = Some(p);
                self.tabs[i].rx = Some(rx);
            },
            Err(e) => {
                eprintln!("tortty: {e}");
                self.exiting = true;
            },
        }
    }

    /// New tab (I1): inherits the cwd of the current tab (I2) and becomes the
    /// active one. `NewTab` says whether it runs a command and where it belongs.
    fn new_tab(&mut self, what: &NewTab<'_>) {
        // the bar's hits and the mode are the tab in front's: the one being
        // born is out of their world
        self.close_search();
        self.copy_exit();
        let Some(wake) = self.wake.clone() else {
            return;
        };
        let (cols, rows) = (
            self.tabs[self.active].term.cols,
            self.tabs[self.active].term.rows,
        );
        let cwd = self.tabs[self.active].cwd();
        // the place in the bar follows from the origin: next to it, or the end
        let at = what
            .return_to
            .and_then(|id| self.tabs.iter().position(|t| t.id == id))
            .map_or(self.tabs.len(), |i| i + 1);
        let mut tab = Tab::new(cols, rows);
        tab.term.scrollback_limit = self.opts.scrollback;
        tab.term.theme = self.tabs[self.active].term.theme.clone();
        tab.return_to = what.return_to;
        self.tabs.insert(at, tab);
        self.active = at;
        // the bar may have appeared now: the grid of every tab shrinks one row
        if let Some(w) = self.window.as_ref() {
            let s = w.inner_size();
            self.apply_size(s.width, s.height);
        }
        let (cols, rows) = (
            self.tabs[self.active].term.cols,
            self.tabs[self.active].term.rows,
        );
        self.spawn_tab(self.active, cols, rows, wake, cwd.as_deref(), what.cmd);
        self.sync_title();
        self.redraw();
    }

    /// Closes the active tab (I3).
    fn close_tab(&mut self) {
        self.close_tab_at(self.active);
    }

    /// Closes a tab (I3): kills the pty and picks the next one. Closing the last
    /// one closes the app (I20) — what `Ctrl+Shift+W` in the last terminal does.
    fn close_tab_at(&mut self, i: usize) {
        // the bar's hits and the mode are the tab in front's; this one is
        // going away
        if i == self.active {
            self.close_search();
            self.copy_exit();
        }
        if let Some(pty) = self.tabs[i].pty.as_mut() {
            pty.kill();
        }
        let return_to = self.tabs[i].return_to;
        let was_active = i == self.active;
        // the identity of the tab in front **before** the removal: the view may
        // land on another one, and landing is a visit (`select_tab`'s rule)
        let before = self.tabs[self.active].id;
        // the viewer's temp dies with the tab (`B81`): the file exists exactly
        // while a tab may still read it
        if let Some(path) = self.tabs[i].temp.take() {
            let _ = std::fs::remove_file(path);
        }
        self.tabs.remove(i);
        if self.tabs.is_empty() {
            // last tab of the workspace: the workspace goes with it (I20), and
            // only the last workspace closes the app
            self.drop_empty_workspace();
            return;
        }
        // Where the eye lands: closing a tab to the left of the active one only
        // shifts its index, and closing the active one shows its right neighbour
        // (the index stays) — except for a tab that came from another one, which
        // hands the view back to its origin. That origin is an `id`, so it still
        // means the same tab after every index the removal moved. A tab the user
        // has already looked away from pulls nobody: the view is where they left it.
        if i < self.active {
            self.active -= 1;
        }
        if was_active {
            if let Some(j) = return_to.and_then(|id| self.tabs.iter().position(|t| t.id == id)) {
                self.active = j;
            }
        }
        self.active = self.active.min(self.tabs.len() - 1);
        // only a tab the eye actually landed on is visited: closing a neighbour
        // of the tab in front must not acknowledge a badge the user never saw
        if self.tabs[self.active].id != before {
            self.visit_active();
        }
        if let Some(w) = self.window.as_ref() {
            let s = w.inner_size();
            self.apply_size(s.width, s.height);
        }
        self.sync_title();
        self.redraw();
    }

    /// Cell size in px (width, height): it goes into the pty `ws_xpixel` and
    /// into `CSI 14 t`, it is where the apps get the resolution from.
    fn cell_px(&self) -> (f32, f32) {
        self.renderer
            .as_ref()
            .map_or((0.0, 0.0), |r| (r.fonts.cw, r.fonts.ch))
    }

    /// Size, position and maximized state the window is born with (J2–J6).
    ///
    /// Order: a grid requested on the command line (it is a measurement) turns
    /// the remembering off; without it the remembered state decides, if it
    /// passes `state::fit`; and the last resort is the size relative to the
    /// requested grid.
    fn geometry_initial(
        &mut self,
        event_loop: &ActiveEventLoop,
        fonts: &Fonts,
    ) -> (u32, u32, Option<(i32, i32)>, bool) {
        let pad = 2.0 * self.opts.cfg.padding as f32;
        let default = (
            ((self.opts.cols as f32 * fonts.cw + pad).ceil() as u32).max(1),
            ((self.opts.rows as f32 * fonts.ch + pad).ceil() as u32).max(1),
        );
        self.geom_normal = default;
        // `B46`: only the window that opened the session owns the state, and only
        // the owner restores the session and writes the file. The kernel says who
        // that is (a `flock` held for the life of the process), so a second
        // window is a scratch window instead of a second owner — this is what
        // stops two runs from overwriting each other's `window.json`.
        //
        // Three runs never even try the lock, because they are not the session:
        // a grid on the command line (`--cols`/`--rows`, a measurement), a
        // command of its own (`--cmd`, a probe), and `restore_state = none`,
        // which is the owner saying "this terminal has no state".
        let asks_for_state = !self.opts.grid_explicito
            && self.opts.cmd.is_none()
            && self.opts.cfg.restore_state != RestoreState::None;
        self.owner = asks_for_state.then(crate::state::lock).flatten();
        // `B61`: the lock is one decision (who restores and writes the session),
        // the window's size and place are another — a second window opens where
        // the last one was, not at the first-run default.
        let (read_geometry, read_layout) = state_use(
            self.opts.grid_explicito,
            self.opts.cfg.restore_state,
            self.owner.is_some(),
        );
        self.remember_geom = read_geometry;
        if !read_geometry {
            // a measurement wants the grid it asked for; `restore_state = none`
            // wants the first-run default
            let size = if self.opts.grid_explicito {
                default
            } else {
                crate::state::DEFAULT
            };
            self.geom_normal = size;
            return (size.0, size.1, None, false);
        }
        let monitors: Vec<crate::state::Monitor> = event_loop
            .available_monitors()
            .map(|m| {
                let p = m.position();
                let s = m.size();
                (p.x, p.y, s.width, s.height)
            })
            .collect();
        let remembered = crate::state::load();
        let maximized = remembered.as_ref().is_some_and(|s| s.geometry.maximized);
        // `B101`: the sidebar width rides with the window state; the window
        // that comes back may not fit the width it left with
        let remembered_side = remembered
            .as_ref()
            .map_or(crate::chrome::SIDE_DEFAULT, |s| s.side);
        // the layout of the last session (`M-I`): only the owner has one, and a
        // probe (`--cmd`) opens a single tab of its own
        self.restore = remembered
            .as_ref()
            .filter(|_| read_layout)
            .and_then(|s| s.layout.clone());
        // J2/J4: with no state (or invalid state: monitor unplugged, garbage in
        // the file) it opens at the 980x640 default, not at the grid size —
        // whoever wants an exact grid asks for `--cols/--rows`, which turns the
        // remembering off. Invalid remembered geometry falls back to this same
        // default.
        let geom = remembered
            .and_then(|s| {
                let g = s.geometry;
                crate::state::fit(g.x, g.y, g.w, g.h, &monitors)
            })
            .unwrap_or_default();
        self.geom_normal = (geom.w.max(1), geom.h.max(1));
        self.side_cols = crate::chrome::side_fit(
            remembered_side,
            geom.w.max(1) as f32,
            self.opts.cfg.padding as f32,
            fonts.cw,
        );
        // J6: a position exists where the window manager accepts one; Wayland refuses
        let pos = geom
            .x
            .zip(geom.y)
            .filter(|_| platform::window_accepts_position());
        (geom.w.max(1), geom.h.max(1), pos, maximized)
    }

    /// Saves position, normal size, maximized state (`J2`–`J6`) and the layout of
    /// the session (`M-I`). Failing here cannot get in the way of closing —
    /// `state::save` already swallows I/O errors.
    ///
    /// The layout arrives as an argument, not from `session_layout()`, because it
    /// is not the same thing read at two moments of the closing: the cwd of a tab
    /// comes from `/proc/<pid>/cwd`, and `last_words` is what ends those children
    /// — taken afterwards, every tab is saved without a directory (`B51`). Making
    /// it a parameter is what leaves the order to the compiler: there is no way to
    /// call this before the layout exists, and `exiting` reads it first.
    fn save_geometry(&mut self, layout: crate::state::Layout) {
        if self.owner.is_none() {
            // not the owner: a measurement, a probe, `restore_state = none`, or a
            // second window (`B46`). Writing here is what used to erase the layout
            // of a session that was still open.
            return;
        }
        let maximized = self.window.as_ref().is_some_and(|w| w.is_maximized());
        let (x, y) = match self
            .geom_pos
            .filter(|_| platform::window_accepts_position())
        {
            Some((x, y)) => (Some(x), Some(y)),
            None => (None, None), // Wayland: no position to remember (J6)
        };
        // the owner writes what it opened: `--cmd` and `none` never get here, and a
        // second window does not either, so this tab list is the session's own
        let layout = Some(layout);
        crate::state::save(&crate::state::State {
            geometry: crate::state::Geometry {
                x,
                y,
                w: self.geom_normal.0,
                h: self.geom_normal.1,
                maximized,
            },
            side: self.side_cols,
            layout,
        });
        if self.opts.cfg.restore_state == RestoreState::Content {
            crate::state::save_snapshots(&self.session_snapshots());
        } else {
            crate::state::save_snapshots(&[]); // the key turned the content off
        }
    }

    /// The content of every tab, ready for `state::save_snapshots` (`B45`).
    fn session_snapshots(&self) -> Vec<(usize, usize, Vec<u8>)> {
        let mut out = Vec::new();
        let mut parked = self.parked.iter();
        for j in 0..self.ws_count() {
            let tabs: &[Tab] = if j == self.ws_idx {
                &self.tabs
            } else if let Some(w) = parked.next() {
                &w.tabs
            } else {
                continue;
            };
            for (k, t) in tabs.iter().enumerate() {
                out.push((j, k, t.term.snapshot()));
            }
        }
        out
    }

    /// The workspaces and tabs as they are now, for the next run (`M-I`).
    fn session_layout(&self) -> crate::state::Layout {
        use crate::state::{Layout, WorkspaceMemory};
        let memory = |name: &str, tabs: &[Tab]| WorkspaceMemory {
            name: name.to_string(),
            cwds: tabs
                .iter()
                .map(|t| t.cwd().map(|p| p.display().to_string()))
                .collect(),
        };
        let mut workspaces = Vec::with_capacity(self.ws_count());
        let mut parked = self.parked.iter();
        for j in 0..self.ws_count() {
            if j == self.ws_idx {
                workspaces.push(memory(&self.ws_name, &self.tabs));
            } else if let Some(w) = parked.next() {
                workspaces.push(memory(&w.name, &w.tabs));
            }
        }
        Layout {
            workspaces,
            ws: self.ws_idx,
            tab: self.active,
        }
    }

    /// Reopens the workspaces and tabs of the last session (`M-I`).
    ///
    /// The one in front is the last one **built** — it is the one that lives in
    /// `tabs`/`active`, and building it anywhere else would mean parking it again
    /// — but it keeps the number the file gave it. A directory that no longer
    /// exists is not fatal: that tab opens on the shell's default, like a new one.
    fn restore_layout(
        &mut self,
        l: &crate::state::Layout,
        wake: &std::sync::Arc<dyn Fn() + Send + Sync>,
        cols: usize,
        rows: usize,
    ) {
        let (order, front) = restore_order(l.workspaces.len(), l.ws);
        for (i, j) in order.iter().copied().enumerate() {
            if i > 0 {
                let cur = Workspace::take(self);
                self.parked.push(cur);
                self.ws_idx = self.parked.len();
                let mut tab = Tab::new(cols, rows);
                tab.term.scrollback_limit = self.opts.scrollback;
                self.tabs = vec![tab];
                self.active = 0;
            }
            let w = &l.workspaces[j];
            // the default name of the runs before `B43` was `workspace {n}`:
            // reading it back would put the word on the card again, so it is
            // dropped as if the workspace had never been renamed
            self.ws_name = drop_legacy_default(&w.name, j);
            for (k, cwd) in w.cwds.iter().enumerate() {
                if k > 0 {
                    let mut tab = Tab::new(cols, rows);
                    tab.term.scrollback_limit = self.opts.scrollback;
                    self.tabs.push(tab);
                }
                // a path that is gone falls back to the default directory
                let dir = cwd
                    .as_ref()
                    .map(std::path::PathBuf::from)
                    .filter(|p| p.is_dir());
                self.replay_snapshot(j, k);
                self.spawn_tab(k, cols, rows, wake.clone(), dir.as_deref(), None);
            }
            self.active = if j == front {
                l.tab.min(w.cwds.len().saturating_sub(1))
            } else {
                0
            };
        }
        // the rebuild leaves `ws_idx` at the last position, which turned the
        // workspace in front into the last one and shifted every other left on
        // the next run (`B44`)
        self.ws_idx = front;
    }

    /// Puts the content of the previous run back into tab `tab` of workspace
    /// `ws` (`restore_state = content`, `B45`).
    ///
    /// It runs **before** the shell exists, so what the shell writes lands below
    /// the marker: above it is a photograph, below it is this run. The marker is
    /// the whole contract — a restored screen that looks live would be a lie.
    fn replay_snapshot(&mut self, ws: usize, tab: usize) {
        if self.opts.cfg.restore_state != RestoreState::Content {
            return;
        }
        let Some(bytes) = crate::state::load_snapshot(ws, tab) else {
            return;
        };
        let t = &mut self.tabs[tab];
        t.term.feed(&bytes);
        let rows = t.term.rows;
        // bottom left, one scroll for the marker to have a line of its own, and
        // the prompt of the new shell takes the line after it
        // decoration, not content (`B48`): the marker is drawn on the screen and
        // stays out of the next snapshot, or every restart would save the marker of
        // the previous one instead of what the tab held
        t.term.feed_chrome(
            format!(
                "\x1b[0m\x1b[{rows};1H\r\n\x1b[2m── content restored from the previous run ──\x1b[0m\r\n"
            )
            .as_bytes(),
        );
    }

    /// How many workspaces exist (the one in front + the parked ones).
    fn ws_count(&self) -> usize {
        self.parked.len() + 1
    }

    /// New workspace, inheriting the cwd of the current tab (I5). The new one is
    /// born with a tab already.
    fn new_workspace(&mut self) {
        // the mode rides the tab in front; a workspace is another world, and
        // so is its bar: the hits name the tab the query was typed in
        self.close_search();
        self.copy_exit();
        let Some(wake) = self.wake.clone() else {
            return;
        };
        let (cols, rows) = (
            self.tabs[self.active].term.cols,
            self.tabs[self.active].term.rows,
        );
        let cwd = self.tabs[self.active].cwd();
        let cur = Workspace::take(self);
        // the one being left keeps its **place**: appended at the end of the
        // list, it would drag every workspace after it one position to the left
        // — which is what made the order of a `Super+N` look random (`B54`)
        self.ws_idx = park_front(&mut self.parked, cur, self.ws_idx);
        let mut tab = Tab::new(cols, rows);
        tab.term.scrollback_limit = self.opts.scrollback;
        self.tabs = vec![tab];
        self.active = 0;
        self.ws_name.clear();
        self.after_ws_change();
        let (cols, rows) = (
            self.tabs[self.active].term.cols,
            self.tabs[self.active].term.rows,
        );
        self.spawn_tab(self.active, cols, rows, wake, cwd.as_deref(), None);
        self.sync_title();
        self.redraw();
    }

    /// Starts renaming workspace `i` on the card (I8).
    fn start_rename(&mut self, i: usize) {
        if i >= self.ws_count() {
            return;
        }
        let current = if i == self.ws_idx {
            self.ws_name.clone()
        } else {
            let slot = if i < self.ws_idx { i } else { i - 1 };
            self.parked[slot].name.clone()
        };
        self.rename = Some(Rename {
            ws: i,
            text: current,
            replace: true,
        });
        self.redraw();
    }

    /// Applies (or discards) the name being edited. `keep=false` is Esc.
    fn finish_rename(&mut self, keep: bool) {
        let Some(Rename { ws: i, text, .. }) = self.rename.take() else {
            return;
        };
        if !keep {
            self.redraw();
            return;
        }
        // the name goes to the card and to the `dump` header: same rule as the
        // tab title (control, zero-width, direction) — the field is free typing,
        // not terminal payload. An empty result is the "never renamed" state,
        // and it is what clearing the field means (`B43`): the card goes back to
        // the automatic title instead of refusing the key
        let new = tortty_core::term::sanitize_title(&text).trim().to_string();
        if i == self.ws_idx {
            self.ws_name = new;
        } else {
            let slot = if i < self.ws_idx { i } else { i - 1 };
            self.parked[slot].name = new;
        }
        self.redraw();
    }

    /// Keyboard during the rename: typing edits, Enter confirms, Esc cancels.
    /// Returns `true` when the key was consumed (the child does not see it).
    /// Opens the search bar over the scrollback (`M-D`). It starts from the
    /// last query, which is what makes `Ctrl+Shift+F` useful the second time.
    fn open_search(&mut self) {
        let mut s = self.search.take().unwrap_or_default();
        s.run(&self.tabs[self.active].term);
        self.show_current(&s);
        self.search = Some(s);
        self.redraw();
    }

    fn close_search(&mut self) {
        self.search = None;
        self.redraw();
    }

    /// The keys of the search bar: text goes into the query, `Enter` walks the
    /// matches, `Esc` closes. `true` = the child does not see the key.
    fn search_key(&mut self, k: &KeyIn<'_>) -> bool {
        if self.search.is_none() {
            return false;
        }
        match k.named {
            Some(NamedKey::Escape) => {
                self.close_search();
                return true;
            },
            Some(NamedKey::Enter) => {
                self.search_enter(k.mods.shift_key());
                return true;
            },
            Some(NamedKey::Backspace) => {
                let term = &self.tabs[self.active].term;
                let alive = match self.search.as_mut() {
                    Some(s) => s.pop(term),
                    None => false,
                };
                if alive {
                    self.after_query();
                } else {
                    self.close_search();
                }
                return true;
            },
            // The space bar arrives as a named key, never as text, so the
            // catch-all below would swallow it and nobody could search for
            // `error: ` or `foo bar`. Inside the bar it is a character.
            Some(NamedKey::Space)
                if !(k.mods.control_key() || k.mods.alt_key() || k.mods.super_key()) => {},
            Some(_) => {
                // Tab, arrows and the like stay with the child? No: the bar is
                // modal, an arrow would move the cursor in the program behind it.
                let _ = k;
                return true;
            },
            None => {},
        }
        // a printable character goes into the query; a chord does not (Ctrl+C
        // must still interrupt the program)
        if k.mods.control_key() || k.mods.alt_key() || k.mods.super_key() {
            return false;
        }
        // a named key that got this far is the space bar, which carries no text
        let space = if k.named == Some(NamedKey::Space) {
            Some(" ")
        } else {
            None
        };
        let Some(text) = k.text.or(k.character).or(space) else {
            return true;
        };
        let clean: String = text.chars().filter(|c| !c.is_control()).collect();
        if clean.is_empty() {
            return true;
        }
        let term = &self.tabs[self.active].term;
        if let Some(s) = self.search.as_mut() {
            for c in clean.chars() {
                s.push(c, term);
            }
        }
        self.after_query();
        true
    }

    /// `Enter` in the bar. Inside copy-mode it confirms: the cursor joins the
    /// hit the view is already on, and `n` walks from there. Outside it keeps
    /// stepping through the matches. An empty query is not a search: `Enter`
    /// does not wipe the last one the copy-mode may still be walking.
    fn search_enter(&mut self, back: bool) {
        let in_copy = self.copy.is_some();
        let confirmed = if let Some(s) = self.search.as_mut() {
            let confirm = !s.query.is_empty();
            let hit = if confirm {
                let t = &self.tabs[self.active];
                Self::confirm_walk(s, in_copy, back, &t.term)
            } else {
                None
            };
            let s = s.clone();
            let t = &self.tabs[self.active];
            if confirm {
                self.last_search = Some(LastSearch {
                    tab: t.id,
                    gen: t.term.abs_gen,
                    search: s.clone(),
                });
            }
            self.show_current(&s);
            Some((s, hit))
        } else {
            None
        };
        if let Some((s, hit)) = confirmed {
            let t = &self.tabs[self.active];
            if let Some(mode) = self.copy.as_mut() {
                // A query with no match replaces the mode's old search: `n`
                // must not walk hits of a query that was confirmed and then
                // abandoned. An empty query was never confirmed, so the mode
                // keeps its own.
                if !s.query.is_empty() {
                    mode.search = Some(LastSearch::of(t.id, t.term.abs_gen, s));
                }
                if let Some(hit) = hit {
                    mode.cursor = Anchor {
                        line: hit.line,
                        col: hit.col,
                        gen: t.term.abs_gen,
                    };
                }
            }
            if hit.is_some() {
                self.copy_show();
            }
        }
        self.redraw();
    }

    /// After the query changed: the view goes to the first match, and the rows
    /// are rebuilt.
    fn after_query(&mut self) {
        let s = self.search.clone();
        if let Some(s) = s.as_ref() {
            self.show_current(s);
        }
        self.redraw();
    }

    /// Sends the view to the current match: the line lands on the first row, so
    /// the match is never half-hidden at the top.
    fn show_current(&mut self, s: &tortty_core::search::Search) {
        let Some(hit) = s.current() else {
            return;
        };
        let t = &self.tabs[self.active];
        let off = (t.term.scrolled as i64 - hit.line).clamp(0, t.term.scrollback.len() as i64);
        // clamped to `0..=len` above
        #[allow(clippy::cast_sign_loss)]
        let off = off as usize;
        self.tabs[self.active].view_off = off;
    }

    /// What the renderer draws for the search (`M-D`): the matches that are in
    /// sight, in **view rows**, and the bar's text.
    fn search_view(&self) -> Option<crate::render::SearchView> {
        let s = self.search.as_ref()?;
        let t = &self.tabs[self.active];
        let rows = t.term.rows;
        let cols = t.term.cols;
        let top = t.term.scrolled as i64 - t.view_off as i64;
        let mut hits = Vec::new();
        for (i, h) in s.hits.iter().enumerate() {
            let row = h.line - top;
            if row < 0 || row >= rows as i64 || h.col >= cols {
                continue;
            }
            #[allow(clippy::cast_sign_loss)]
            let row = row as usize;
            hits.push((row, h.col, h.len, i == s.at));
        }
        // the count chip only exists once there is a query: `[ ]` next to an
        // empty field would say nothing
        let count = (!s.query.is_empty()).then(|| s.count());
        Some(crate::render::SearchView {
            hits,
            query: s.query.clone(),
            count,
        })
    }

    fn rename_key(&mut self, k: &KeyIn<'_>) -> bool {
        if self.rename.is_none() {
            return false;
        }
        match k.named {
            Some(NamedKey::Enter) => self.finish_rename(true),
            Some(NamedKey::Escape) => self.finish_rename(false),
            Some(NamedKey::Backspace) => {
                if let Some(r) = self.rename.as_mut() {
                    if r.replace {
                        r.text.clear();
                        r.replace = false;
                    } else {
                        r.text.pop();
                    }
                }
                self.redraw();
            },
            None => {
                let Some(s) = k.character else {
                    return true;
                };
                // a key that only produces something invisible (or control)
                // does not enter the field: the name being edited is drawn on the
                // card as it is
                let clean = tortty_core::term::sanitize_title(s);
                if clean.is_empty() {
                    return true;
                }
                if let Some(r) = self.rename.as_mut() {
                    if r.replace {
                        r.text.clear();
                        r.replace = false;
                    }
                    // only what fits on the card; the rest would be invisible
                    if r.text.chars().count() + clean.chars().count() <= 40 {
                        r.text.push_str(&clean);
                    }
                }
                self.redraw();
            },
            _ => {},
        }
        true
    }

    /// Switches the workspace in front without killing anything: only who fills
    /// the slot changes. The logical order is rebuilt on purpose — swapping
    /// `parked[slot]` in place shuffled the cards when the current one went to a
    /// higher position (its hole ended up where it should not).
    fn select_workspace(&mut self, i: usize) {
        let total = self.ws_count();
        if i >= total || i == self.ws_idx {
            return;
        }
        // the bar's hits and the mode are the workspace in front's; another
        // one is out of their world
        self.close_search();
        self.copy_exit();
        let old = self.ws_idx;
        let cur = Workspace::take(self);
        // `all[j]` = logical workspace j; the one in the middle is the one in front
        let mut parked = std::mem::take(&mut self.parked).into_iter();
        let mut all: Vec<Option<Workspace>> = (0..total)
            .map(|j| if j == old { None } else { parked.next() })
            .collect();
        all[old] = Some(cur);
        let new = all[i].take().expect("workspace for the logical index");
        self.ws_idx = i;
        self.parked = all
            .into_iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, w)| w.expect("only the target slot stays empty"))
            .collect();
        new.into_current(self);
        // entering acknowledges nothing but the tab that comes to the front:
        // every other tab keeps its own mark, and the card is read from them, so
        // a notification in a tab of this very workspace survives the entry
        self.visit_active();
        self.after_ws_change();
    }

    /// Closes a workspace with all of its tabs.
    fn close_workspace(&mut self, i: usize) {
        if i >= self.ws_count() {
            return;
        }
        // the bar's hits and the mode are the workspace in front's; this one
        // is going away
        if i == self.ws_idx {
            self.close_search();
            self.copy_exit();
        }
        if i == self.ws_idx {
            for t in &mut self.tabs {
                if let Some(p) = t.pty.as_mut() {
                    p.kill();
                }
                // the viewers' temps die with their tabs (`B81`)
                if let Some(path) = t.temp.take() {
                    let _ = std::fs::remove_file(path);
                }
            }
            self.tabs.clear();
            self.drop_empty_workspace();
            return;
        }
        let slot = if i < self.ws_idx { i } else { i - 1 };
        let mut w = self.parked.remove(slot);
        for t in &mut w.tabs {
            if let Some(p) = t.pty.as_mut() {
                p.kill();
            }
        }
        if i < self.ws_idx {
            self.ws_idx -= 1;
        }
        self.after_ws_change();
    }

    /// The workspace in front lost its tabs: the one that takes the place is the
    /// **next** in the logical order, or the previous when it was the last (or
    /// closes the app, if none is left) — I20, `B62`.
    fn drop_empty_workspace(&mut self) {
        if self.parked.is_empty() {
            // last workspace: the app closes on the next tick (`about_to_wait`
            // exits as soon as `exiting` is set). Drawing here would index
            // `tabs[active]` with no tab and panic on the way out, and nothing
            // is saved when the process dies mid-frame — that is why the window
            // state was lost when the shell ended the session with `exit`/Ctrl+D
            // instead of the WM close button (B38)
            self.exiting = true;
            return;
        }
        // `B62`: the list closes around the hole instead of collapsing to the
        // top — the workspace that was at `ws_idx + 1` takes the slot and keeps
        // the number, which is the rule the tabs already follow
        let Some(slot) = successor_slot(self.ws_idx, self.parked.len()) else {
            self.exiting = true;
            return;
        };
        let new = self.parked.remove(slot);
        new.into_current(self);
        self.ws_idx = slot;
        // the workspace that takes the slot is in front, so its tab is being
        // looked at — the same rule `select_workspace` follows
        self.visit_active();
        self.after_ws_change();
    }

    /// After touching workspaces: the bar may appear/disappear (its height
    /// depends on the number of tabs *of this* workspace), so the grid is redone.
    fn after_ws_change(&mut self) {
        if let Some(w) = self.window.as_ref() {
            let s = w.inner_size();
            self.apply_size(s.width, s.height);
        }
        // `B101`: the chrome moved under a still pointer — the sidebar may be
        // gone from under it — so the drags end here, the hover is re-answered,
        // and the arrow goes with it
        self.release_chrome_drags();
        self.chrome_hover = self.chrome_hit();
        self.update_divider_cursor();
        // the card of the workspace now in front has to be in sight (`B42`): the
        // keyboard can enter one the column is not showing
        self.reveal_card(self.ws_idx);
        self.sync_title();
        self.redraw();
    }

    /// Ctrl+Shift+F2: opens the config file in the editor, in a new tab (P33).
    /// `VISUAL`/`EDITOR` beat `vim`; the directory is created because the editor
    /// only creates the file on save.
    fn open_config(&mut self) {
        let Some(path) = self.opts.cfg_path.clone() else {
            self.toast("Configuration", "no path (no HOME)", Severity::Err);
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let editor = platform::editor();
        let quoted = match platform::shell_quote(&path.to_string_lossy()) {
            Ok(q) => q,
            Err(why) => {
                self.toast("Editor", why, Severity::Err);
                return;
            },
        };
        let cmd = format!("{editor} {quoted}");
        // the origin is read before the call: `new_tab` makes the new one active
        let origin = self.tabs[self.active].id;
        self.new_tab(&NewTab {
            cmd: Some(&cmd),
            return_to: Some(origin),
        });
    }

    /// `B81`: the viewer-tab primitive — bytes to a temp file, a tab of the
    /// pager on it, the origin back when it ends, the temp dying with the tab.
    /// The dump contract lives in `platform::pager` (colour only when we picked
    /// the pager); the name only labels the file for a human reading `/tmp`.
    fn open_in_pager(&mut self, bytes: &[u8], name: &str) {
        static VIEW_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let pager = platform::pager();
        let path = std::env::temp_dir().join(format!(
            "tortty-view-{}-{name}",
            VIEW_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        // the word is decided before the file exists: a path the shell has no
        // answer for must not leave a temp file behind (`B91`)
        let quoted = match platform::shell_quote(&path.to_string_lossy()) {
            Ok(q) => q,
            Err(why) => {
                self.toast("Viewer", why, Severity::Err);
                return;
            },
        };
        if std::fs::write(&path, bytes).is_err() {
            self.toast("Viewer", "could not write the temp file", Severity::Err);
            return;
        }
        let cmd = format!("{} {quoted}", pager.cmd);
        // the origin is read before the call: `new_tab` makes the new one active
        let origin = self.tabs[self.active].id;
        let before = self.tabs.len();
        self.new_tab(&NewTab {
            cmd: Some(&cmd),
            return_to: Some(origin),
        });
        if self.tabs.len() > before {
            self.tabs[self.active].temp = Some(path);
        } else {
            // no tab was born (no window yet): the file must not leak either
            let _ = std::fs::remove_file(path);
        }
    }

    /// `B77`: the scrollback of the tab in front — the whole history the cap
    /// holds, the visible screen included — frozen in a pager tab. The snapshot
    /// is the strong version of `view_off`: nothing the child writes from now
    /// on moves or erases what the user is reading.
    fn view_scrollback(&mut self) {
        let pager = platform::pager();
        let bytes = self.tabs[self.active].term.dump(pager.colours);
        self.open_in_pager(&bytes, "scrollback");
        // the new tab covers the screen the keys now belong to a pager: the toast
        // is the only thing that says which view this is
        self.toast("Scrollback viewer", "", Severity::Info);
    }

    /// `B78`: the last command's output on the clipboard — the range the
    /// `OSC 133` marks already name (`C`…`D`), extracted by the same road the
    /// selection takes. No marks, nothing to name: the toast says so instead
    /// of copying the screen and calling it output.
    fn copy_output(&mut self) {
        let span = self.tabs[self.active].term.output_span();
        let Some(txt) = span.and_then(|s| self.tabs[self.active].term.span_text(&s)) else {
            self.toast(
                "Copy output",
                "no command output to take (the shell sends no `OSC 133` marks, or the output fell out of the history)",
                Severity::Warn,
            );
            return;
        };
        if txt.is_empty() {
            return;
        }
        self.copy_asked(&txt, "Copy output");
    }

    /// `B79`: the last command's output alone, frozen in a viewer tab — the
    /// same range `copy_output` takes, handed to the same primitive as the
    /// scrollback viewer (`B81`). What is new is only the seed and the chord.
    fn view_output(&mut self) {
        let pager = platform::pager();
        let bytes = self.tabs[self.active]
            .term
            .output_span()
            .map(|s| self.tabs[self.active].term.dump_span(&s, pager.colours));
        let Some(bytes) = bytes else {
            self.toast(
                "Output viewer",
                "no command output to show (the shell sends no `OSC 133` marks, or the output fell out of the history)",
                Severity::Warn,
            );
            return;
        };
        self.open_in_pager(&bytes, "output");
    }

    // ------------------------------------------------------------ copy-mode

    /// Which search the mode keeps when `n` moves it: the open bar first, then
    /// the mode's own one — if it is still this tab at this `abs_gen` — then
    /// the last one confirmed with `Enter` here. The bar is the caller's
    /// `search` while it is open: it holds the freshest query and hits.
    fn search_for_mode(
        bar: Option<tortty_core::search::Search>,
        own: Option<&LastSearch>,
        tab: u64,
        gen: u64,
        last: Option<tortty_core::search::Search>,
    ) -> Option<tortty_core::search::Search> {
        if bar.is_some() {
            return bar;
        }
        if let Some(l) = own {
            if l.tab == tab && l.gen == gen {
                return Some(l.search.clone());
            }
        }
        last
    }

    /// Where `Enter` lands the cursor. In copy-mode the walk is real: the hits
    /// are recomputed first — a resize may have bumped `abs_gen` with the bar
    /// open, and cached lines name a former world — and `at` is restored to
    /// the exact hit it stood on (a line can hold two hits, and `run` only
    /// preserves it by line). Nothing was current: the fresh scan decides,
    /// and its first hit is current — stepping would skip it. Only a hit that
    /// still points at content is taken; the fallback is the current hit, and
    /// only when it is itself alive (`find` names live rows alone today, so
    /// the guard is what keeps a future cache honest). Outside the mode the
    /// bar just steps.
    fn confirm_walk(
        s: &mut tortty_core::search::Search,
        in_copy: bool,
        back: bool,
        term: &tortty_core::Term,
    ) -> Option<tortty_core::search::Hit> {
        if !in_copy {
            return s.step(back);
        }
        let cur = s.current();
        s.run(term);
        match cur {
            None => return s.current(),
            Some(c) => {
                if let Some(i) = s
                    .hits
                    .iter()
                    .position(|h| h.line == c.line && h.col == c.col)
                {
                    s.at = i;
                }
            },
        }
        match Self::step_to_alive(s, false, term.abs_gen, term) {
            Some(h) => Some(h),
            None => s.current().filter(|h| {
                term.anchor_alive(&Anchor {
                    line: h.line,
                    col: h.col,
                    gen: term.abs_gen,
                })
            }),
        }
    }

    /// Steps to the next hit that still points at content. Eviction or an
    /// alt-screen scroll can retire a cached line without touching `abs_gen`,
    /// and `step` wraps, so the walk is bounded at one turn of the hits — past
    /// that, every line the cache names is gone and the answer is `None`.
    fn step_to_alive(
        s: &mut tortty_core::search::Search,
        back: bool,
        gen: u64,
        term: &tortty_core::Term,
    ) -> Option<tortty_core::search::Hit> {
        for _ in 0..s.hits.len() {
            s.step(back);
            let h = s.current()?;
            let a = Anchor {
                line: h.line,
                col: h.col,
                gen,
            };
            if term.anchor_alive(&a) {
                return Some(h);
            }
        }
        None
    }

    /// The last search usable at `(tab, gen)`: another tab does not inherit it,
    /// and a new `abs_gen` discards it.
    fn last_for_state(last: &mut Option<LastSearch>, tab: u64, gen: u64) -> Option<LastSearch> {
        let l = last.as_ref()?;
        if l.tab != tab {
            return None;
        }
        if l.gen != gen {
            *last = None;
            return None;
        }
        Some(l.clone())
    }

    /// `B76`: the chord toggles — a second press leaves, like `q` does.
    fn enter_copy_mode(&mut self) {
        if self.copy.take().is_some() {
            // the take left `copy_exit`'s guard false: the mode's own
            // selection and the frame request are ended by hand
            self.tabs[self.active].sel = None;
            self.ask_frame();
            return;
        }
        let t = &self.tabs[self.active];
        let cursor = t.term.anchor_at(t.view_off, 0, 0);
        let search = self
            .search
            .take()
            .map(|s| LastSearch::of(t.id, t.term.abs_gen, s));
        self.copy = Some(CopyMode {
            cursor,
            anchor: None,
            lines: false,
            search,
        });
        // the mouse selection and the mode's do not mix: the mode owns `sel`
        self.tabs[self.active].sel = None;
        self.copy_show();
        // the mode takes the keyboard away from the child, and the toast is how
        // the owner knows the keys are no longer going where they were
        self.toast("Copy mode", "", Severity::Info);
    }

    fn copy_exit(&mut self) {
        if self.copy.is_some() {
            self.copy = None;
            self.tabs[self.active].sel = None;
            self.ask_frame();
        }
    }

    /// The mode draws with the selection's ink: the span from the anchor to
    /// the cursor **is** `Tab::sel` — one rendering, one truth. Nothing is
    /// drawn before the first `Space`: the cursor is the indicator then, and
    /// it blinks.
    fn copy_show(&mut self) {
        let t = &self.tabs[self.active];
        let (cols, gen) = (t.term.cols, t.term.abs_gen);
        if let Some(mode) = &self.copy {
            let mut cur = mode.cursor;
            cur.gen = gen;
            self.tabs[self.active].sel = mode.selection(&cur, cols);
        }
        self.ask_frame();
    }

    /// Moves the cursor; the view follows at the edges (the pager's habit).
    fn copy_move(&mut self, dl: i64, dc: i64) {
        {
            let Some(mode) = &mut self.copy else {
                return;
            };
            let t = &mut self.tabs[self.active];
            #[allow(clippy::cast_sign_loss)] // rows/cols are small
            let rows = t.term.rows as i64;
            let last = t.term.scrolled as i64 + rows - 1;
            mode.cursor.line = (mode.cursor.line + dl).clamp(t.term.abs_first(), last);
            mode.cursor.col = (mode.cursor.col as i64 + dc)
                .clamp(0, t.term.cols as i64 - 1)
                .max(0) as usize;
            mode.cursor.gen = t.term.abs_gen;
            let mut off = t.view_off as i64;
            let row = mode.cursor.line - t.term.scrolled as i64 + off;
            if row < 0 {
                off += -row;
            } else if row >= rows {
                off -= row - (rows - 1);
            }
            t.view_off = off.clamp(0, t.term.scrollback.len() as i64) as usize;
        }
        self.copy_show();
    }

    /// Space: the anchor sits where the cursor is; again and it is gone.
    fn copy_anchor(&mut self) {
        let Some(mode) = &mut self.copy else {
            return;
        };
        let gen = self.tabs[self.active].term.abs_gen;
        mode.anchor = match mode.anchor {
            Some(_) => None,
            None => Some(Anchor {
                line: mode.cursor.line,
                col: mode.cursor.col,
                gen,
            }),
        };
        self.copy_show();
    }

    /// `y`: the mode's span on the clipboard (`CLIPBOARD` and `PRIMARY`, as the
    /// mouse copy does); copying leaves the mode.
    fn copy_yank(&mut self) {
        let t = &self.tabs[self.active];
        let (cols, gen) = (t.term.cols, t.term.abs_gen);
        let span = self
            .copy
            .as_ref()
            .and_then(|mode| {
                let mut cur = mode.cursor;
                cur.gen = gen;
                mode.span(&cur, cols)
            })
            .and_then(|span| t.term.span_text(&span));
        if let Some(txt) = span {
            if !txt.is_empty() {
                self.copy_asked(&txt, "Copy");
            }
        }
        self.copy_exit();
    }

    /// `n`/`N`: the next/previous match of the last search becomes the cursor
    /// (and the view, like the bar's `Enter`). The chosen search belongs to
    /// this tab at this `abs_gen`: the mode's own one is dropped when the tab
    /// or the generation changed, and the fallback is the last one confirmed
    /// with `Enter` in here.
    fn copy_search(&mut self, back: bool) {
        let tab = self.tabs[self.active].id;
        let gen = self.tabs[self.active].term.abs_gen;
        let last = Self::last_for_state(&mut self.last_search, tab, gen).map(|l| l.search);
        let Some(mode) = &mut self.copy else {
            return;
        };
        let Some(mut s) =
            Self::search_for_mode(self.search.clone(), mode.search.as_ref(), tab, gen, last)
        else {
            return;
        };
        let hit = Self::step_to_alive(&mut s, back, gen, &self.tabs[self.active].term);
        self.last_search = Some(LastSearch::of(tab, gen, s.clone()));
        mode.search = Some(LastSearch::of(tab, gen, s));
        if let Some(h) = hit {
            let t = &mut self.tabs[self.active];
            if let Some(mode) = &mut self.copy {
                mode.cursor = Anchor {
                    line: h.line,
                    col: h.col,
                    gen,
                };
            }
            let off = (t.term.scrolled as i64 - h.line).clamp(0, t.term.scrollback.len() as i64);
            // clamped above
            #[allow(clippy::cast_sign_loss)]
            let off = off as usize;
            t.view_off = off;
        }
        self.copy_show();
    }

    /// The mode owns the keyboard: every real key is eaten (the child never
    /// sees one while the mode lasts). The chords were already served above;
    /// `/` is the mode's own key to open the search, beside `ctrl+shift+f`.
    fn copy_mode_key(&mut self, k: &KeyIn<'_>) -> bool {
        use winit::keyboard::NamedKey;
        let cols = self.tabs[self.active].term.cols as i64;
        let rows = self.tabs[self.active].term.rows as i64;
        match k.named {
            Some(NamedKey::ArrowLeft) => self.copy_move(0, -1),
            Some(NamedKey::ArrowRight) => self.copy_move(0, 1),
            Some(NamedKey::ArrowUp) => self.copy_move(-1, 0),
            Some(NamedKey::ArrowDown) => self.copy_move(1, 0),
            Some(NamedKey::Home) => self.copy_move(0, -cols),
            Some(NamedKey::End) => self.copy_move(0, cols),
            Some(NamedKey::PageUp) => self.copy_move(-(rows - 1), 0),
            Some(NamedKey::PageDown) => self.copy_move(rows - 1, 0),
            Some(NamedKey::Escape) => {
                self.copy_exit();
            },
            Some(NamedKey::Space) => {
                self.copy_anchor();
            },
            _ => {
                let Some(text) = k.text.or(k.character) else {
                    return true;
                };
                for c in text.chars() {
                    match c {
                        'h' => self.copy_move(0, -1),
                        'l' => self.copy_move(0, 1),
                        'k' => self.copy_move(-1, 0),
                        'j' => self.copy_move(1, 0),
                        'v' => {
                            if let Some(mode) = &mut self.copy {
                                mode.lines = !mode.lines;
                            }
                            self.copy_show();
                        },
                        'y' => {
                            self.copy_yank();
                            return true;
                        },
                        'q' => {
                            self.copy_exit();
                            return true;
                        },
                        '/' => {
                            self.open_search();
                            return true;
                        },
                        'n' => self.copy_search(false),
                        'N' => self.copy_search(true),
                        _ => {},
                    }
                }
            },
        }
        true
    }

    /// Switches tab (Alt+N). Out of range, does nothing.
    /// The tab in front was visited: the mark echoes once and goes. The content
    /// is not pushed at the user — a notification is a call to come back, and the
    /// list (`state`/`notifications` on the socket) is where the text waits.
    fn visit_active(&mut self) {
        let now = std::time::Instant::now();
        self.tabs[self.active].visited(now);
    }

    fn select_tab(&mut self, i: usize) {
        if i >= self.tabs.len() || i == self.active {
            return;
        }
        // the bar's hits and the mode are the tab in front's; another tab is
        // out of their world
        self.close_search();
        self.copy_exit();
        self.active = i;
        self.visit_active();
        self.sync_title();
        if let Some(w) = self.window.as_ref() {
            w.request_redraw();
        }
    }

    /// The title the child asked for via OSC 0/2 (the shell puts "~/project" and
    /// `vim` the file name) becoming the tab's title. `tortty` is the default and
    /// does not count as a request. A program's title is taken as it arrives — the
    /// `~`/`/` rule below belongs to the cwd fallback, which tortty makes up.
    fn take_osc_title(&mut self, i: usize) {
        let title = self.tabs[i].term.title.clone();
        if title != self.tabs[i].osc_title {
            let was = i == self.active;
            self.tabs[i].osc_title = if title == "tortty" {
                String::new()
            } else {
                title
            };
            if was {
                self.sync_title();
            }
        }
    }

    /// Window title = title of the active tab (I17), for the WM and the taskbar.
    fn sync_title(&mut self) {
        // the title the bar shows, not the bare one: under
        // `progress_show = title` the percentage rides here, and with a single
        // tab this is the only label there is
        let title = self
            .tabs
            .get(self.active)
            .map_or_else(String::new, |t| self.shown_title(t));
        if title == self.last_title {
            return;
        }
        self.last_title.clone_from(&title);
        // `TORTTY_NO_TITLE=1`: debug probe, not configuration. It exists because
        // of a winit stumble on X11: any pending X error on the connection
        // becomes a `panic` on the next property call, and the Mesa WSI may
        // leave one there (see DEBUG.md). Without touching the title, one can
        // still use the terminal and investigate.
        if std::env::var_os("TORTTY_NO_TITLE").is_some() {
            return;
        }
        if let Some(w) = self.window.as_ref() {
            w.set_title(&format!("{title} - tortty"));
        }
    }
}

/// The one last search of the app, owned by the tab that confirmed it and
/// discarded when that tab's `abs_gen` changes.
#[derive(Clone, PartialEq, Eq, Debug)]
struct LastSearch {
    tab: u64,
    gen: u64,
    search: tortty_core::search::Search,
}

impl LastSearch {
    /// The bar's search, stamped with the tab and generation that confirmed it.
    fn of(tab: u64, gen: u64, search: tortty_core::search::Search) -> LastSearch {
        LastSearch { tab, gen, search }
    }
}

/// `B76`: the copy-mode state — a cursor over the grid and the scrollback that
/// the child never sees, an optional anchor (space sets, space again releases)
/// and the shape (`v`: whole lines instead of the flow a drag takes). The
/// keyboard of the tab belongs to the mode while it lasts; the chords stay
/// with the app, so `ctrl+shift+f` still opens the search from inside it.
struct CopyMode {
    /// Where the cursor is — the selection's own absolute coordinate, so it
    /// rides the scroll and the history the way a drawn selection does.
    cursor: Anchor,
    /// Where the selection was anchored (`None` = nothing selected yet: the
    /// span is the cursor alone, which is how the mode shows itself).
    anchor: Option<Anchor>,
    /// `v` toggles: whole lines (a full-width block) instead of the flow.
    lines: bool,
    /// The last search, for `n`/`N`: the bar's `Search` walks matches on
    /// absolute lines, which is the coordinate the cursor speaks. The tab and
    /// the `abs_gen` it was confirmed at ride with it, so a stale one is
    /// dropped instead of walked.
    search: Option<LastSearch>,
}

impl CopyMode {
    /// What the mode **draws** as a selection: nothing until something is
    /// anchored. Without an anchor the only indicator is the cursor itself
    /// (`B76`), which blinks — a selection painted on the cursor's own cell
    /// would swallow it, and the mode would look frozen.
    fn selection(&self, cur: &Anchor, cols: usize) -> Option<Span> {
        self.anchor?;
        self.span(cur, cols)
    }

    /// The span the mode draws and `y` copies: the anchor and the cursor, or
    /// the cursor alone when nothing is anchored. Whole-lines is a full-width
    /// block — every covered row from column 0 to the last column.
    fn span(&self, cur: &Anchor, cols: usize) -> Option<Span> {
        let gen = cur.gen;
        match self.anchor {
            None if !self.lines => Some(Span::new(*cur, *cur)),
            anchor => {
                let a = anchor.map(|mut a| {
                    a.gen = gen;
                    a
                });
                if self.lines {
                    let (lo, hi) = match a {
                        Some(a) if a.line <= cur.line => (a, *cur),
                        Some(a) => (*cur, a),
                        None => (*cur, *cur),
                    };
                    Some(Span::block(
                        Anchor {
                            line: lo.line,
                            col: 0,
                            gen,
                        },
                        Anchor {
                            line: hi.line,
                            col: cols.saturating_sub(1),
                            gen,
                        },
                    ))
                } else {
                    Some(Span::new(a?, *cur))
                }
            },
        }
    }
}

/// A key in pieces, without depending on `KeyEvent`: the real keyboard and the
/// socket's `keys` verb go through the **same** shortcut and encoder path.
struct KeyIn<'a> {
    named: Option<NamedKey>,
    character: Option<&'a str>,
    text: Option<&'a str>,
    /// Digit of the physical key (0..=9); on the socket it comes from `spec`
    /// itself.
    digit: Option<usize>,
    /// Keycap of **this** layout, modifiers ignored: what the config names when a
    /// shortcut modifier is held. On ABNT2 the key printed `[` arrives with the
    /// character `{` and with the US index `BracketRight`, and neither is the
    /// name the user wrote — `[` is.
    keycap: Option<char>,
    /// US index of the physical key: the fallback when the layout cannot name the
    /// key (Windows, a dead key, a multi-character result).
    physical: Option<char>,
    mods: ModifiersState,
}

impl KeyIn<'_> {
    /// The chord this event is, when the key is one the config can name: what
    /// the shortcut table (`M-H`) is looked up with.
    fn chord(&self) -> Option<tortty_core::keymap::Chord> {
        use tortty_core::keymap::{Chord, Id, ALT, CTRL, SHIFT, SUPER};
        // a digit under Ctrl/Alt/Super is read from the **physical** key: on
        // ABNT2 `Ctrl+Shift+2` arrives as `@` and `Ctrl+Shift+6` as `¨`, and the
        // shortcut that is meant is still 2 and 6 (I16)
        let shortcut = self.mods.control_key() || self.mods.alt_key() || self.mods.super_key();
        let id = match (
            self.digit.filter(|_| shortcut),
            self.named,
            self.keycap.filter(|_| shortcut),
            self.character,
            self.physical.filter(|_| shortcut),
        ) {
            (Some(d), _, _, _, _) => Id::Char(char::from(b'0' + d as u8)),
            (_, Some(n), _, _, _) => Id::Named(named_name(n)?),
            // the keycap of **this** layout under a shortcut modifier: the key
            // printed `[` on ABNT2 produces `{` with Shift and carries the US
            // index `BracketRight`, and the chord the user wrote is `[`
            (_, _, Some(c), _, _) => Id::Char(c.to_ascii_lowercase()),
            // no keycap (Windows, a dead key): the US index is the only name
            // left, and it is still better than nothing
            (_, _, _, _, Some(g)) => Id::Char(g),
            // a character key: `Character("T")` with shift becomes `t`, so a
            // `shift+t` chord matches it
            (_, _, _, Some(s), _) => Id::Char(s.chars().next()?.to_ascii_lowercase()),
            _ => return None,
        };
        let mut mods = tortty_core::keymap::NONE;
        for (bit, on) in [
            (CTRL, self.mods.control_key()),
            (ALT, self.mods.alt_key()),
            (SHIFT, self.mods.shift_key()),
            (SUPER, self.mods.super_key()),
        ] {
            if on {
                mods |= bit;
            }
        }
        Some(Chord { id, mods })
    }
}

/// The name of a named key in the config's vocabulary (`up`, `pgup`, `f5`).
fn named_name(n: NamedKey) -> Option<&'static str> {
    Some(match n {
        NamedKey::Enter => "enter",
        NamedKey::Escape => "esc",
        NamedKey::Tab => "tab",
        NamedKey::Backspace => "backspace",
        NamedKey::Space => "space",
        NamedKey::Insert => "insert",
        NamedKey::Delete => "delete",
        NamedKey::Home => "home",
        NamedKey::End => "end",
        NamedKey::PageUp => "pgup",
        NamedKey::PageDown => "pgdn",
        NamedKey::ArrowUp => "up",
        NamedKey::ArrowDown => "down",
        NamedKey::ArrowLeft => "left",
        NamedKey::ArrowRight => "right",
        other => return f_name(other),
    })
}

/// F1..F24, the ones the config names.
fn f_name(n: NamedKey) -> Option<&'static str> {
    use NamedKey::{
        F1, F10, F11, F12, F13, F14, F15, F16, F17, F18, F19, F2, F20, F21, F22, F23, F24, F3, F4,
        F5, F6, F7, F8, F9,
    };
    Some(match n {
        F1 => "f1",
        F2 => "f2",
        F3 => "f3",
        F4 => "f4",
        F5 => "f5",
        F6 => "f6",
        F7 => "f7",
        F8 => "f8",
        F9 => "f9",
        F10 => "f10",
        F11 => "f11",
        F12 => "f12",
        F13 => "f13",
        F14 => "f14",
        F15 => "f15",
        F16 => "f16",
        F17 => "f17",
        F18 => "f18",
        F19 => "f19",
        F20 => "f20",
        F21 => "f21",
        F22 => "f22",
        F23 => "f23",
        F24 => "f24",
        _ => return None,
    })
}

/// The keycap glyph of the physical key (US layout): letters and the
/// punctuation the config names. What a shortcut chord means when the layout
/// or a held Shift changes what the character key produces (I16).
fn glyph_of(key: PhysicalKey) -> Option<char> {
    let PhysicalKey::Code(code) = key else {
        return None;
    };
    Some(match code {
        KeyCode::KeyA => 'a',
        KeyCode::KeyB => 'b',
        KeyCode::KeyC => 'c',
        KeyCode::KeyD => 'd',
        KeyCode::KeyE => 'e',
        KeyCode::KeyF => 'f',
        KeyCode::KeyG => 'g',
        KeyCode::KeyH => 'h',
        KeyCode::KeyI => 'i',
        KeyCode::KeyJ => 'j',
        KeyCode::KeyK => 'k',
        KeyCode::KeyL => 'l',
        KeyCode::KeyM => 'm',
        KeyCode::KeyN => 'n',
        KeyCode::KeyO => 'o',
        KeyCode::KeyP => 'p',
        KeyCode::KeyQ => 'q',
        KeyCode::KeyR => 'r',
        KeyCode::KeyS => 's',
        KeyCode::KeyT => 't',
        KeyCode::KeyU => 'u',
        KeyCode::KeyV => 'v',
        KeyCode::KeyW => 'w',
        KeyCode::KeyX => 'x',
        KeyCode::KeyY => 'y',
        KeyCode::KeyZ => 'z',
        KeyCode::BracketLeft => '[',
        KeyCode::BracketRight => ']',
        KeyCode::Semicolon => ';',
        KeyCode::Quote => '\'',
        KeyCode::Backslash => '\\',
        KeyCode::Comma => ',',
        KeyCode::Period => '.',
        KeyCode::Slash => '/',
        KeyCode::Minus => '-',
        KeyCode::Equal => '=',
        KeyCode::Backquote => '`',
        _ => return None,
    })
}

impl<'a> KeyIn<'a> {
    fn from_event(ev: &'a winit::event::KeyEvent) -> KeyIn<'a> {
        let (named, character) = match &ev.logical_key {
            Key::Named(n) => (Some(*n), None),
            Key::Character(s) => (None, Some(s.as_str())),
            _ => (None, None),
        };
        KeyIn {
            named,
            character,
            text: ev.text.as_deref(),
            digit: digit_of(ev),
            keycap: platform::keycap(ev),
            physical: glyph_of(ev.physical_key),
            mods: ModifiersState::empty(), // the caller sets `self.mods`
        }
    }
}

/// Does this socket verb only read? A read must not cost a frame: `benchrun.py`
/// polls `state` in a loop, and every poll used to buy a full present (B4).
fn debug_read_only(line: &str) -> bool {
    let cmd: Option<String> = serde_json::from_str::<serde_json::Value>(line)
        .ok()
        .and_then(|v| v.get("cmd").and_then(|c| c.as_str()).map(str::to_owned));
    matches!(
        cmd.as_deref(),
        Some("state" | "text" | "prof" | "log" | "osc")
    )
}

/// `ctrl+shift+n` -> bytes (minimal parser: the full keyboard path is winit's,
/// this verb is for test/automation).
/// `spec` of the `keys` verb: `ctrl+shift+t`, `alt+left`, `f5`, `a`.
///
/// Resolves modifiers and key name and hands over to the real encoder
/// (`keys::encode_parts`) — there is no parallel table here. A key the encoder
/// does not know returns empty, and the socket answers `keys: [0]`.
/// `spec` of the `keys` verb -> `KeyIn`: modifiers, key name and digit.
fn key_from_spec(spec: &str) -> Option<KeyIn<'_>> {
    let parts: Vec<&str> = spec.split('+').filter(|p| !p.is_empty()).collect();
    let (key, mods_spec) = parts.split_last()?;
    let key: &str = key;
    let mut mods = ModifiersState::empty();
    for m in mods_spec {
        match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= ModifiersState::CONTROL,
            "alt" | "meta" => mods |= ModifiersState::ALT,
            "shift" => mods |= ModifiersState::SHIFT,
            "super" | "logo" => mods |= ModifiersState::SUPER,
            _ => {},
        }
    }
    let named = match key.to_ascii_lowercase().as_str() {
        "enter" | "return" => Some(NamedKey::Enter),
        "esc" | "escape" => Some(NamedKey::Escape),
        "tab" => Some(NamedKey::Tab),
        "bs" | "backspace" => Some(NamedKey::Backspace),
        "space" => Some(NamedKey::Space),
        "up" => Some(NamedKey::ArrowUp),
        "down" => Some(NamedKey::ArrowDown),
        "left" => Some(NamedKey::ArrowLeft),
        "right" => Some(NamedKey::ArrowRight),
        "home" => Some(NamedKey::Home),
        "end" => Some(NamedKey::End),
        "pgup" | "pageup" => Some(NamedKey::PageUp),
        "pgdn" | "pagedown" => Some(NamedKey::PageDown),
        "del" | "delete" => Some(NamedKey::Delete),
        "ins" | "insert" => Some(NamedKey::Insert),
        "f1" => Some(NamedKey::F1),
        "f2" => Some(NamedKey::F2),
        "f3" => Some(NamedKey::F3),
        "f4" => Some(NamedKey::F4),
        "f5" => Some(NamedKey::F5),
        "f6" => Some(NamedKey::F6),
        "f7" => Some(NamedKey::F7),
        "f8" => Some(NamedKey::F8),
        "f9" => Some(NamedKey::F9),
        "f10" => Some(NamedKey::F10),
        "f11" => Some(NamedKey::F11),
        "f12" => Some(NamedKey::F12),
        "f13" => Some(NamedKey::F13),
        "f14" => Some(NamedKey::F14),
        "f15" => Some(NamedKey::F15),
        "f16" => Some(NamedKey::F16),
        "f17" => Some(NamedKey::F17),
        "f18" => Some(NamedKey::F18),
        "f19" => Some(NamedKey::F19),
        "f20" => Some(NamedKey::F20),
        "f21" => Some(NamedKey::F21),
        "f22" => Some(NamedKey::F22),
        "f23" => Some(NamedKey::F23),
        "f24" => Some(NamedKey::F24),
        _ => None,
    };
    let digit =
        if key.chars().count() == 1 && key.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            key.chars()
                .next()
                .and_then(|c| c.to_digit(10))
                .map(|d| d as usize)
        } else {
            None
        };
    let character = if named.is_none() && key.chars().count() == 1 {
        Some(key)
    } else {
        None
    };
    Some(KeyIn {
        named,
        character,
        text: character,
        digit,
        // the socket speaks the config's own language: the character it names
        // **is** the keycap, and the US index it would be is the same
        keycap: character.and_then(|c| c.chars().next()),
        physical: character.and_then(|c| c.chars().next()),
        mods,
    })
}

/// Does this press belong to us while a child holds the mouse? `Shift` takes
/// any button back; `Alt` takes the left one, where it also makes the selection
/// a block. The wheel is not here: it stays the child's, shift or not. Pure, so
/// the escape is testable without a window.
fn escapes_child(btn: u8, shift: bool, alt: bool) -> bool {
    shift || (alt && btn == crate::mouse::LEFT)
}

/// Does the pointer's answer to "what are you standing on" ask for a frame?
/// Only a change does, and only a change *onto* the chrome: motion over the
/// grid is the child's business (it may repaint by itself), and moving within
/// the same button is the same tint. Pure, so the transition rule is testable
/// without a window.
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

impl App {
    /// `B101`: the divider shows the horizontal-resize arrow while the pointer
    /// stands on it and while the resize drag lasts; anywhere else the cursor
    /// is the window's default. The window owns no other cursor.
    fn update_divider_cursor(&self) {
        let Some(w) = self.window.as_ref() else {
            return;
        };
        let on = self.divider_drag || self.chrome_hover == crate::chrome::Hit::Divider;
        w.set_cursor(if on {
            CursorIcon::EwResize
        } else {
            CursorIcon::Default
        });
    }
}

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

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        // the log opens before the GPU does: a window that does not come up is
        // exactly the case the file has to explain, and a line written before the
        // file exists is lost
        if let Some(path) = self.opts.debug_log.clone() {
            log::set(&path);
        }
        let scale = event_loop
            .primary_monitor()
            .map_or(1.0, |m| m.scale_factor());
        let fonts = match Fonts::new(&self.opts.font_family, self.font_px(scale)) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("tortty: {e}");
                self.log_prologue();
                log::line(log::Level::Err, "font", &e);
                event_loop.exit();
                return;
            },
        };
        // `ceil`: asking for `round` gives fewer pixels than the grid needs and
        // the window is born one column/row short (the WM does not give it back)
        // the padding enters the request: the grid is `cols*cw` and the rest is
        // padding
        // `SIGUSR1` (dump) and `SIGTERM` (clean exit). Which trigger the system
        // has instead is `platform`'s business.
        platform::install_triggers();
        let (w, h, pos, maximized) = self.geometry_initial(event_loop, &fonts);
        let mut attrs = Window::default_attributes()
            .with_title("tortty")
            .with_inner_size(PhysicalSize::new(w, h))
            .with_maximized(maximized);
        if let Some((x, y)) = pos {
            attrs = attrs.with_position(PhysicalPosition::new(x, y));
        }
        // K19: the window class `StartupWMClass` looks for is set by the
        // platform, not inherited from the executable name.
        let attrs = platform::name_window(attrs);
        // The X11 window list draws `_NET_WM_ICON`, never the `.desktop`: without
        // this the taskbar shows the generic window glyph even when the icon and
        // the entry are installed (measured 2026-11-29 on MATE).
        let attrs = platform::window_icon(attrs);
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                eprintln!("tortty: window: {e}");
                event_loop.exit();
                return;
            },
        };
        self.window = Some(window.clone());
        // the title goes out **before** touching the GPU: creating the swapchain
        // leaves a pending X error on the connection (the Mesa WSI creates and
        // destroys pixmaps) and winit treats any X error as fatal on the next
        // property call — the following `set_title` died with a `BadDrawable`
        // that was not its own. See DEBUG.md, "pending X error".
        self.sync_title();
        let renderer = match Renderer::new(&window, fonts, self.opts.vsync, &self.opts.cfg) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("tortty: GPU: {e}");
                self.log_prologue();
                log::line(log::Level::Err, "gpu", &e);
                event_loop.exit();
                return;
            },
        };
        // the real grid comes from the size the window got, not from the request
        let size = window.inner_size();
        self.renderer = Some(renderer);
        let proxy = self.proxy.clone();
        self.wake = Some(Arc::new(move || {
            let _ = proxy.send_event(UserEvent::Wake);
        }));
        // apply the size now and **only then** the child is born: with the child
        // born earlier, the first KB come out at the requested width and the
        // first WM resize shuffles what was already on screen
        self.apply_size(size.width, size.height);

        if log::on() {
            self.log_prologue();
        }
        if let Some(path) = self.opts.debug_socket.clone() {
            match DebugServer::start(&path, self.proxy.clone()) {
                Ok(s) => {
                    log::line(log::Level::Info, "socket", s.path());
                    // whoever opened the surface has to know it is standing, and
                    // standing is a warning: anything on the machine can drive
                    // this window through it
                    self.toast(
                        "Security warning",
                        &format!("debug socket enabled: {}", s.path()),
                        Severity::Warn,
                    );
                    self.debug = Some(s);
                },
                Err(e) => {
                    // whoever opened the debug surface has to know it is not up,
                    // on stderr, in the log and in the toast
                    eprintln!("tortty: debug socket: {e}");
                    log::line(log::Level::Err, "socket", &e);
                    self.toast("Debug socket", &e, Severity::Err);
                },
            }
        }
        window.request_redraw();
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Wake => {
                // feed **before** asking about `?2026`: the state that matters is
                // that of the bytes that just arrived, not that of the previous
                // read (one draw per read was G16)
                self.drain();
                let sync = self
                    .tabs
                    .get(self.active)
                    .is_some_and(|t| t.term.sync_output);
                self.gate.request(std::time::Instant::now(), sync);
            },
            UserEvent::Debug(line, reply) => {
                let draws = !debug_read_only(&line);
                let out = self.debug_dispatch(&line);
                let _ = reply.send(out);
                // `resize`/`quit` need an event cycle to take effect. A verb that
                // only reads must not buy one: `benchrun.py` polls `state` in a
                // loop and every poll was paying a full present (B4).
                if draws {
                    self.ask_frame();
                }
            },
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        // on the way out the last tab may already be gone, and every handler
        // below indexes `tabs[active]`: the panic killed the exit before
        // `exiting()` saved the window state (B38)
        if self.exiting {
            if matches!(
                event,
                WindowEvent::CloseRequested | WindowEvent::RedrawRequested
            ) {
                event_loop.exit();
            }
            return;
        }
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Moved(pos) => {
                // outer position (frame): it is the one `with_position`
                // consumes — saving the client position walked the window down a
                // title bar on every run
                self.geom_pos = Some((pos.x, pos.y));
            },
            WindowEvent::Resized(size) => {
                // J5: maximized is WM state, not size; saving it here would lose
                // the size from before maximizing
                if !self.window.as_ref().is_some_and(|w| w.is_maximized()) {
                    self.geom_normal = (size.width, size.height);
                }
                self.apply_size(size.width, size.height);
                if let Some(w) = self.window.as_ref() {
                    w.request_redraw();
                }
            },
            WindowEvent::RedrawRequested => {
                self.redraw();
            },
            WindowEvent::ModifiersChanged(m) => {
                let ctrl = self.mods.control_key();
                self.mods = m.state();
                // Ctrl is what shows and opens the `OSC 8` links: the underline
                // has to appear and vanish with the modifier, and no other event
                // arrives to ask for that frame
                if ctrl != self.mods.control_key() {
                    self.redraw();
                }
            },
            WindowEvent::KeyboardInput { event, .. } => {
                // the release only has value under the kitty protocol (flag 2);
                // the legacy path does not report releases, and `encode` returns
                // nothing
                self.on_key(&event);
            },
            WindowEvent::CursorMoved { position, .. } => {
                self.on_cursor_moved(position.x, position.y);
            },
            WindowEvent::CursorLeft { .. } => {
                // nothing is hovered with the pointer gone, and a drag whose
                // release lands outside would run on under a still pointer
                let was = self.chrome_hover;
                self.chrome_hover = crate::chrome::Hit::Grid;
                self.release_chrome_drags();
                if hover_draws(was, crate::chrome::Hit::Grid) {
                    self.ask_frame();
                }
            },
            WindowEvent::MouseInput { state, button, .. } => {
                self.on_mouse_input(state, button);
            },
            WindowEvent::MouseWheel { delta, .. } => {
                self.on_wheel(delta);
            },
            // a file dropped on the window becomes its path, written into the
            // child like a paste: it is what the owner means when dragging a file
            // onto a terminal, and the quoting is ours because the path is not
            WindowEvent::DroppedFile(path) => {
                self.drop_path(&path);
            },
            WindowEvent::Focused(focused) => {
                self.focused = focused;
                if !focused {
                    // the button may come up outside the window, or never: a
                    // drag left running would keep resizing and scrolling
                    // under a still pointer
                    self.release_chrome_drags();
                }
                // the window came back with a tab on screen: the mark that was
                // waiting for the user starts its 800 ms now, not when the
                // notification arrived — otherwise it would be gone before they
                // looked
                if focused {
                    let now = std::time::Instant::now();
                    let active = &mut self.tabs[self.active];
                    if active.mark == Mark::UntilVisit {
                        active.mark = Mark::Fading(now + FLASH_DUR);
                    }
                    if let Some(w) = self.window.as_ref() {
                        w.request_redraw();
                    }
                    // `B90`: the window is being looked at, so it stops asking
                    // for attention — on X11 this is the only thing that clears
                    // the hint
                    self.attention_off();
                }
                if self.tabs[self.active].term.focus_report {
                    let seq = if focused { "\x1b[I" } else { "\x1b[O" };
                    self.pty_write(seq.as_bytes());
                }
            },
            _ => {},
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.exiting {
            event_loop.exit();
            return;
        }
        self.check_config();
        if !self.startup_errs.is_empty() {
            let errs = std::mem::take(&mut self.startup_errs);
            self.toast(
                "Configuration error",
                &notice_config(&errs, false),
                Severity::Err,
            );
        }

        let now = std::time::Instant::now();
        // the reload needs a tick even with no event at all
        let mut when = now + Duration::from_millis(250);
        // coalesced frame: expired → one draw request; else wake up on it
        if self.gate.won(now) {
            if let Some(w) = self.window.as_ref() {
                w.request_redraw();
            }
        }
        if let Some(t) = self.gate.when() {
            when = when.min(t);
        }

        // the handler only raises the flag, whoever acts is here
        let (dump, finish, finish_quiet) = platform::take_triggers();
        if dump {
            self.dump();
        }
        if finish {
            self.dump();
            self.exiting = true;
            event_loop.exit();
            return;
        }
        // `SIGHUP`/`SIGINT`: the same clean exit through `exiting` (layout,
        // `last_words`, session saved), without the post-mortem — nobody can
        // read it when the terminal is gone, and the save comes first
        if finish_quiet {
            self.exiting = true;
            event_loop.exit();
            return;
        }
        // `--quit-after`: closes by itself (automation) and leaves the dump
        if self.deadline.is_some_and(|p| now >= p) {
            self.deadline = None;
            self.dump();
            self.exiting = true;
            event_loop.exit();
            return;
        }

        // an expired toast leaves the screen (nobody else would take it out),
        // and the turn goes to whatever was waiting in the queue
        if self.toast.as_ref().is_some_and(Toast::expired) {
            self.drop_toast();
        }

        // blink: wake up on the next phase flip; redraw only when it really
        // flips (one redraw every 500 ms, not one per tick)
        if self.blink_active() {
            let e = self.blink_epoch.elapsed().as_millis() as u64;
            let next = (e / BLINK_MS + 1) * BLINK_MS;
            when = when.min(self.blink_epoch + Duration::from_millis(next));
            let phase = (e / BLINK_MS).is_multiple_of(2);
            if phase != self.blink_phase {
                self.blink_phase = phase;
                if let Some(w) = self.window.as_ref() {
                    w.request_redraw();
                }
            }
        }

        // `B55`: a drag resting in the band below the cards walks the list
        if let Some(t) = self.card_walk_tick(now) {
            when = when.min(t);
        }
        // `B2`: an animation frame is due
        if let Some(t) = self.anim_tick(now) {
            when = when.min(t);
        }

        event_loop.set_control_flow(ControlFlow::WaitUntil(when));
        // the mark's echo dying (I13): wake up when the first label goes dark,
        // redraw once to remove it, and re-arm for the next one
        if let Some(q) = self.tick_marks() {
            event_loop.set_control_flow(ControlFlow::WaitUntil(
                q.min(std::time::Instant::now() + Duration::from_millis(250)),
            ));
        }

        // a tab whose shell died closes by itself; the last one closes the
        // workspace, and only the last workspace closes the app (I20). Here was
        // the `M-W`: the shortcut `tabs.len() == 1 → exit` skipped
        // `drop_empty_workspace`, so a `Ctrl+D`/`exit` in the visible tab killed
        // the whole app even with another workspace parked. The death of the
        // child has to enter the **same** path as
        // `close_tab_at`.
        if let Some(morta) = (0..self.tabs.len()).find(|&i| {
            self.tabs[i]
                .pty
                .as_mut()
                .is_some_and(super::pty::Pty::child_exited)
        }) {
            self.drain();
            self.close_tab_at(morta);
            if self.exiting {
                event_loop.exit();
            }
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        // the layout goes first: it is read out of `/proc/<pid>/cwd`, and
        // `last_words` is what takes the children away (`B51`)
        let layout = self.session_layout();
        self.last_words();
        self.save_geometry(layout);
        if prof::enabled() || self.opts.prof {
            let summary = prof::summary();
            eprintln!("prof: {summary}");
            log::line(log::Level::Info, "prof", &summary);
        }
        // the tab may be gone already: closing the app by the shell exiting is
        // exactly that case (B38)
        if let Some(pty) = self.tabs.get_mut(self.active).and_then(|t| t.pty.as_mut()) {
            pty.kill();
        }
        // the viewers' temps die with their tabs — on exit, with the app
        // (B81): the pty children were killed above, nobody reads them now
        for t in &mut self.tabs {
            if let Some(path) = t.temp.take() {
                let _ = std::fs::remove_file(path);
            }
        }
        self.debug = None;
    }
}

/// How long the children get to say goodbye before the window is gone.
const FAREWELL_MS: u64 = 250;

impl App {
    /// The line that says who wrote the file and where in time: version, grid,
    /// cell, font, and the two numbers that turn the local stamps back into an
    /// instant. Written whenever a log is opened, so they are never far from the
    /// stamps they explain.
    fn log_prologue(&self) {
        let (cols, rows) = self
            .tabs
            .get(self.active)
            .map_or((0, 0), |t| (t.term.cols, t.term.rows));
        let (cw, ch) = self
            .renderer
            .as_ref()
            .map_or((0.0, 0.0), |r| (r.fonts.cw, r.fonts.ch));
        let family = self
            .renderer
            .as_ref()
            .map_or_default(|r| r.fonts.family.clone());
        let px = self.renderer.as_ref().map_or(0.0, |r| r.fonts.px);
        log::line(
            log::Level::Info,
            "app",
            &format!(
                "tortty {} — {cols}x{rows} cells, cell {cw:.4}x{ch:.4}, font {family} {px:.2}px, \
                 epoch {} ms, tz {}",
                env!("CARGO_PKG_VERSION"),
                log::epoch_ms(),
                log::tz(),
            ),
        );
    }
    /// Closing the window is a hangup, and the last words of the child belong to
    /// the picture (`B48`): `pi` leaves the alt screen and prints
    /// `To resume this session: pi --session …`, `cargo` prints its last line.
    ///
    /// The snapshot used to be written **before** the child had been told
    /// anything, so a farewell could never be in it — not "sometimes", always.
    /// Now the hangup goes out first and the ptys are drained for a quarter of a
    /// second (or until every child is gone), which is what puts those bytes in
    /// the grid before `save_geometry` reads it.
    fn last_words(&mut self) {
        let writes_content =
            self.opts.cfg.restore_state == RestoreState::Content && self.opts.cmd.is_none();
        if !writes_content {
            return; // nothing is written, nothing to wait for
        }
        for t in &mut self.tabs {
            if let Some(p) = t.pty.as_mut() {
                p.hangup();
            }
        }
        for w in &mut self.parked {
            for t in &mut w.tabs {
                if let Some(p) = t.pty.as_mut() {
                    p.hangup();
                }
            }
        }
        let deadline = std::time::Instant::now() + Duration::from_millis(FAREWELL_MS);
        loop {
            self.drain();
            if std::time::Instant::now() >= deadline || self.children_gone() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// True when every pty of the session has no child left.
    fn children_gone(&mut self) -> bool {
        let front = self
            .tabs
            .iter_mut()
            .all(|t| t.pty.as_mut().is_none_or(Pty::child_exited));
        let parked = self.parked.iter_mut().all(|w| {
            w.tabs
                .iter_mut()
                .all(|t| t.pty.as_mut().is_none_or(Pty::child_exited))
        });
        front && parked
    }
}

/// Lines of one tab for the dump: recent scrollback and the live viewport.
fn dump_tab(t: &Tab, ativa: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let hist = t.term.scrollback.len();
    if hist > 0 {
        let ini = hist.saturating_sub(40);
        out.push(format!("=== scrollback ({hist}) ==="));
        for row in t.term.scrollback.iter().skip(ini) {
            out.push(row.text().trim_end().to_string());
        }
    }
    // the offset goes in the header: the lines below are the live grid, not the
    // scrolled view — without it the dump does not tell whether the view was in
    // the history
    let off = if t.view_off > 0 {
        format!(" (history +{})", t.view_off)
    } else {
        String::new()
    };
    let mark = if ativa { "" } else { " [background]" };
    out.push(format!(
        "=== viewport {}x{}{off}{mark} ===",
        t.term.cols, t.term.rows
    ));
    for y in 0..t.term.rows {
        out.push(t.term.row_text(y).trim_end().to_string());
    }
    out
}

/// cwd for the next tab: `/proc` answers where the program in front really is,
/// `OSC 7` only where the shell thinks it is — so `/proc` wins and the shell's
/// word is the last resort (a container, a stricter mount, a process tree the
/// walk missed). A path that is no longer a directory is not a cwd: spawning a
/// tab there would fail after the decision.
/// The directory the tab is in: the cwd of what runs in front of its pty, with
/// the `OSC 7` the program announced as the fallback (`B39` will make that the
/// first candidate).
///
/// The `/proc` half only answers **while the child lives**, which is why
/// `App::exiting` reads the layout before the hangup (`B51`): a tab read after
/// the farewell has no directory left to give.
fn tab_cwd(pty: Option<&Pty>, from_osc: Option<&str>) -> Option<std::path::PathBuf> {
    let from_proc = pty.and_then(Pty::child_pid).and_then(platform::child_cwd);
    prefer_cwd(from_proc, from_osc)
}

fn prefer_cwd(
    from_proc: Option<std::path::PathBuf>,
    from_osc: Option<&str>,
) -> Option<std::path::PathBuf> {
    if from_proc.is_some() {
        return from_proc;
    }
    let path = std::path::PathBuf::from(from_osc?);
    path.is_dir().then_some(path)
}

/// The title a directory earns: `~` at home — the username says nothing about
/// where you are — `/` at the root, and the last component anywhere else. The home
/// is compared as a `Path`, so a trailing slash does not hide it, and a sibling
/// whose name starts with the same letters (`/home/user2`) is a different directory.
fn dir_title(cwd: &std::path::Path, home: Option<&std::path::Path>) -> Option<String> {
    if home.is_some_and(|h| cwd == h) {
        return Some("~".to_string());
    }
    if cwd.parent().is_none() {
        return Some("/".to_string());
    }
    let name = tortty_core::term::sanitize_title(&cwd.file_name()?.to_string_lossy());
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

/// The order in which a saved layout is rebuilt: the workspaces that are not in
/// front, in the file's order, and the one in front **last** (it is the one that
/// lives in `tabs`/`active`; the others go to `parked`). The second value is the
/// logical index the front keeps afterwards — being built last is a matter of
/// where it is stored, and it must not renumber the session (`B44`).
fn restore_order(total: usize, ws: usize) -> (Vec<usize>, usize) {
    let front = ws.min(total.saturating_sub(1));
    let order = (0..total).filter(|j| *j != front).chain([front]).collect();
    (order, front)
}

/// A name remembered by a run before `B43` was not a name: the card was born
/// saying `workspace {n}`. Reading that back would paint the word on the card
/// again, and there is no way to tell it from an owner who typed it — so the
/// one string the program itself used to write is dropped, and only for the
/// workspace whose number it names.
fn drop_legacy_default(name: &str, idx: usize) -> String {
    if name == format!("workspace {}", idx + 1) {
        String::new()
    } else {
        name.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The clipboard carries the file the program sent, not a re-encoding of it:
    /// for `f=100` the bytes are already a PNG, and the copy is a passthrough. A
    /// crop is new pixels, so it is encoded — and the size is the crop's.
    #[test]
    fn a_copy_hands_over_the_bytes_that_arrived_and_cuts_only_when_asked() {
        use tortty_core::graphics::{Animation, Format, Image};
        let px: Vec<u8> = (0..4 * 3 * 4).map(|i| (i * 5) as u8).collect();
        let png = crate::img::encode_png(4, 3, &px).expect("encodes");
        let img = Image {
            id: 1,
            version: 1,
            width: 4,
            height: 3,
            format: Format::Png,
            data: png.clone(),
            frames: Vec::new(),
            anim: Animation::default(),
        };
        let (w, h, whole) = picture_png(&img, None, [0, 0, 0]).expect("whole");
        assert_eq!((w, h), (4, 3));
        assert_eq!(whole, png, "the very bytes the child sent");
        // half of it, by columns: two pixels wide, all three rows
        let (w, h, cut) = picture_png(&img, Some((2, 0, 2, 3)), [0, 0, 0]).expect("cut");
        assert_eq!((w, h), (2, 3));
        let (dw, dh, back) = crate::img::decode_png(&cut).expect("decodes");
        assert_eq!((dw, dh), (2, 3));
        assert_ne!(back, px, "a crop is not the whole picture");
        // a rectangle outside the picture is refused, not clamped
        assert!(picture_png(&img, Some((3, 0, 4, 3)), [0, 0, 0]).is_err());
    }

    /// The click speaks viewport rows and `placement.line` speaks buffer lines
    /// (negative once the picture scrolls into the history). A picture the view
    /// pulled up by `view_off` is found where the painter drew it (`line +
    /// view_off`), not where its buffer line sits.
    #[test]
    fn a_click_finds_the_picture_where_the_view_shows_it() {
        fn b64(data: &[u8]) -> String {
            const T: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut s = String::new();
            for c in data.chunks(3) {
                let n = u32::from(c[0]) << 16
                    | u32::from(*c.get(1).unwrap_or(&0)) << 8
                    | u32::from(*c.get(2).unwrap_or(&0));
                s.push(char::from(T[(n >> 18) as usize & 63]));
                s.push(char::from(T[(n >> 12) as usize & 63]));
                s.push(char::from(if c.len() > 1 {
                    T[(n >> 6) as usize & 63]
                } else {
                    b'='
                }));
                s.push(char::from(if c.len() > 2 {
                    T[n as usize & 63]
                } else {
                    b'='
                }));
            }
            s
        }
        let mut t = Term::new(20, 6);
        t.feed(b"\x1b[2;3H");
        let px = vec![9u8; 4 * 6 * 4];
        t.feed(format!("\x1b_Ga=T,f=32,s=4,v=6,i=1,c=2,r=2;{}\x1b\\", b64(&px)).as_bytes());
        t.feed(b"\n\n\n\n\n\n\n\n");
        // `C=0` (the default) walks the cursor past the picture, so 8 lines fed
        // from the bottom scroll 6: the picture lives on lines −5..−3, and the
        // view pulls it back to rows 1..2
        let target = image_target(&t, 6, 2, 1).expect("the pointer finds the picture");
        assert_eq!(target.visible, (0, 0, 4, 6), "the whole source is in view");
        assert!(target.whole);
        assert!(
            image_target(&t, 6, 2, 2).is_some(),
            "the second drawn row too"
        );
        assert!(
            image_target(&t, 6, 2, 5).is_none(),
            "below the drawn rows there is text, not the picture"
        );
        assert!(
            image_target(&t, 0, 2, 1).is_none(),
            "without the view the pointer's row is text, not the picture's line"
        );
    }

    /// `B102`: the search query collapses whitespace — selected lines join with
    /// one space — and only a term past 80 characters is refused; there is no
    /// word cap.
    #[test]
    fn a_selection_becomes_a_search_query_up_to_eighty_characters() {
        assert_eq!(
            search_query("  foo   bar \n baz "),
            Some("foo bar baz".into())
        );
        assert_eq!(search_query(" \n\t "), None, "no word, no query");
        let many = "a ".repeat(40);
        let q = search_query(&many).expect("words are not capped");
        assert_eq!(q.chars().count(), 79);
        let eighty = "x".repeat(80);
        assert_eq!(search_query(&eighty).as_deref(), Some(eighty.as_str()));
        let over = "x".repeat(81);
        assert_eq!(
            search_query(&over),
            None,
            "past 80 chars the row is left out"
        );
        // the URL is Google's query with the term percent-encoded
        assert_eq!(
            search_url("foo bar"),
            "https://google.com/search?q=foo%20bar"
        );
        assert_eq!(search_url("café"), "https://google.com/search?q=caf%C3%A9");
    }

    /// `Shift` is the escape a child cannot take: every button comes back to us,
    /// while `Alt` only takes the left one (`B88`, `B5`).
    #[test]
    fn shift_takes_every_button_back_from_a_child_that_holds_the_mouse() {
        use crate::mouse::{LEFT, MIDDLE, RIGHT};
        assert!(
            !escapes_child(LEFT, false, false),
            "no modifier, the child's"
        );
        assert!(!escapes_child(RIGHT, false, false));
        assert!(!escapes_child(MIDDLE, false, false));
        for btn in [LEFT, MIDDLE, RIGHT] {
            assert!(escapes_child(btn, true, false), "shift on {btn}");
        }
        assert!(escapes_child(LEFT, false, true), "alt draws a block");
        assert!(!escapes_child(RIGHT, false, true), "alt is not the menu's");
        assert!(!escapes_child(MIDDLE, false, true));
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
    fn a_legacy_workspace_name_is_dropped_on_restore() {
        // what the old default wrote, for the workspace it numbered
        assert_eq!(drop_legacy_default("workspace 3", 2), String::new());
        // the number is the workspace's, so another one's default is a name
        assert_eq!(drop_legacy_default("workspace 3", 1), "workspace 3");
        // and a real name survives untouched
        assert_eq!(drop_legacy_default("build", 2), "build");
        assert_eq!(drop_legacy_default("", 0), "");
    }

    #[test]
    fn a_restored_session_keeps_the_order_of_the_file() {
        // the front is built last, and the parked prefix is every other
        // workspace in the file's order
        assert_eq!(restore_order(3, 0), (vec![1, 2, 0], 0));
        assert_eq!(restore_order(3, 1), (vec![0, 2, 1], 1));
        assert_eq!(restore_order(3, 2), (vec![0, 1, 2], 2));
        assert_eq!(restore_order(1, 0), (vec![0], 0));
        // an index out of range in a hand-edited file climbs back into the list
        assert_eq!(restore_order(3, 9), (vec![0, 1, 2], 2));
        // read through the mapping the cards use (`slot` in `wscards`), the
        // session opens with the logical order of the file — 0, 1, 2, and not
        // the 1, 2, 0 that leaving the front last produced
        for front in 0..3 {
            let (order, front) = restore_order(3, front);
            let logical = |i: usize| {
                if i == front {
                    order[order.len() - 1]
                } else {
                    order[if i < front { i } else { i - 1 }]
                }
            };
            assert_eq!((0..3).map(logical).collect::<Vec<_>>(), vec![0, 1, 2]);
        }
    }

    /// A workspace with one empty tab — no pty, no window: enough for the
    /// bookkeeping of the order.
    fn workspace(name: &str) -> Workspace {
        Workspace {
            tabs: vec![Tab::new(10, 4)],
            active: 0,
            name: name.to_string(),
        }
    }

    /// Presence decides the mark, and it decides it the same way for every
    /// sender: watching gives an echo, being elsewhere gives a mark that waits.
    #[test]
    fn presence_decides_the_lifetime_of_the_mark() {
        let watching = Presence {
            tab_visible: true,
            window_focused: true,
        };
        let mut front = Tab::new(20, 5);
        front.term.feed(b"\x1b]9;done\x07");
        let mut out = PumpOut::default();
        front.pump(Bell::None, watching, &mut out);
        assert!(
            matches!(front.mark, Mark::Fading(_)),
            "an echo, not a badge"
        );
        assert!(!card_alert([&front]), "what was watched does not light it");
        assert!(!out.urgency, "the window is focused");

        let elsewhere = Presence {
            tab_visible: false,
            window_focused: false,
        };
        let mut back = Tab::new(20, 5);
        back.term.feed(b"\x1b]9;done\x07");
        let mut out = PumpOut::default();
        back.pump(Bell::None, elsewhere, &mut out);
        assert_eq!(back.mark, Mark::UntilVisit, "waits for the visit");
        assert!(out.urgency, "and the window is not focused");

        // visited: the mark echoes once and goes
        back.visited(std::time::Instant::now());
        assert!(matches!(back.mark, Mark::Fading(_)));
    }

    /// The workspace card is not a remembered event: it is read from the marks
    /// of the tabs, so it says the truth wherever the notification arrived and
    /// whatever the order of the visits (`B8`).
    #[test]
    fn the_card_is_read_from_the_marks_of_the_tabs() {
        let elsewhere = Presence {
            tab_visible: false,
            window_focused: true,
        };
        let mut quiet = Tab::new(20, 5);
        let mut loud = Tab::new(20, 5);
        loud.term.feed(b"\x1b]9;done\x07");
        let mut out = PumpOut::default();
        loud.pump(Bell::None, elsewhere, &mut out);

        // a tab that notified with the workspace in front, out of sight: the
        // case that used to leave the card silent for good
        let other = Tab::new(20, 5);
        assert!(!card_alert([&quiet, &other]));
        assert!(
            card_alert([&loud]),
            "a mark that waits is what the card says"
        );

        // entering the workspace on another tab acknowledges only that tab
        quiet.visited(std::time::Instant::now());
        assert!(
            card_alert([&quiet, &loud]),
            "the card outlives the visit of a tab that was not the one"
        );

        // the notified tab itself: the mark echoes and the card goes with it
        let mut after = Tab::new(20, 5);
        after.term.feed(b"\x1b]9;done\x07");
        let mut out = PumpOut::default();
        after.pump(Bell::None, elsewhere, &mut out);
        after.visited(std::time::Instant::now());
        assert!(!card_alert([&after]));
    }

    /// `bell audible` is a sound and nothing else; `bell none` throws the BEL
    /// away. Only `bell visual` makes it a notification.
    #[test]
    fn the_bell_is_a_notification_only_under_visual() {
        let watching = Presence {
            tab_visible: true,
            window_focused: true,
        };
        let mut t = Tab::new(20, 5);
        t.term.feed(b"\x07");
        let mut out = PumpOut::default();
        t.pump(Bell::Audible, watching, &mut out);
        assert_eq!(out.beeps, 1);
        assert_eq!(t.mark, Mark::None, "a sound is not a notification");
        assert!(t.term.notifications.is_empty());

        let mut v = Tab::new(20, 5);
        v.term.feed(b"\x07");
        let mut out = PumpOut::default();
        v.pump(Bell::Visual, watching, &mut out);
        assert_eq!(out.beeps, 0);
        assert_eq!(v.term.notifications.len(), 1, "the BEL is in the list");
        assert!(matches!(v.mark, Mark::Fading(_)));

        let mut n = Tab::new(20, 5);
        n.term.feed(b"\x07");
        let mut out = PumpOut::default();
        n.pump(Bell::None, watching, &mut out);
        assert_eq!(out.beeps, 0);
        assert_eq!(n.mark, Mark::None);
        assert!(n.term.notifications.is_empty(), "discarded");
    }

    /// `B85`: the alt-screen flip brings the view back to the live screen —
    /// before the fix, `less` opened with `view_off` inherited from the
    /// history and the view sat on the shell prompt behind the pager.
    #[test]
    fn the_alt_screen_flip_puts_the_view_back_on_the_live_screen() {
        let mut t = Tab::new(20, 5);
        t.view_off = 7;
        t.term.feed(b"\x1b[?1049h");
        t.alt_flip(false);
        assert_eq!(t.view_off, 0, "entering the alt screen drops the offset");
        t.term.feed(b"\x1b[?1049l");
        t.alt_flip(true);
        assert_eq!(t.view_off, 0, "leaving it does the same on the way back");
    }

    /// `B85`: a flip that did not happen touches nothing — the wheel and the
    /// keys own the offset while the screen does not change hands.
    #[test]
    fn no_alt_flip_leaves_the_view_alone() {
        let mut t = Tab::new(20, 5);
        t.view_off = 4;
        t.term.feed(b"\x1b[?1049h");
        t.alt_flip(true); // was already on
        assert_eq!(t.view_off, 4, "no flip, no reset");
    }

    /// `RIS` after a notification must still pump: the counters only move
    /// forward, and a reset that rewinds them turns the `while seen != count`
    /// below into ~2^32 laps — the tab hangs. (Pre-fix this test never
    /// returns; run it under `timeout`.)
    #[test]
    fn a_reset_after_a_notification_still_pumps() {
        let watching = Presence {
            tab_visible: true,
            window_focused: true,
        };
        let mut t = Tab::new(20, 5);
        t.term.feed(b"\x1b]9;done\x07");
        let mut out = PumpOut::default();
        t.pump(Bell::None, watching, &mut out);
        t.term.feed(b"\x1bc"); // RIS
        let mut out = PumpOut::default();
        t.pump(Bell::None, watching, &mut out);
        assert_eq!(t.term.notifs, 1, "the count never rewinds");
        assert_eq!(t.term.last_notification(), "done", "nor does the list");
    }

    #[test]
    fn a_moved_workspace_carries_the_order_around_it() {
        // `B49`: the front is a place in the list, so a move on either side of
        // it shifts it by one — and nothing else does
        assert_eq!(
            moved_front(1, 1, 3),
            3,
            "the moved one is the front: it lands where it was dropped"
        );
        assert_eq!(moved_front(2, 0, 3), 1, "a move from the left past it");
        assert_eq!(
            moved_front(1, 3, 0),
            2,
            "a move from the right to before it"
        );
        assert_eq!(moved_front(1, 3, 4), 1, "a move entirely on its right");
        assert_eq!(moved_front(3, 0, 1), 3, "a move entirely on its left");
    }

    /// A walk stops at both ends of the sidebar (`B49`): above the first one
    /// is the first one, below the last one is the last one — and the carry
    /// uses the same clamp, so moving the front past either end is a no-op.
    #[test]
    fn a_workspace_walk_clamps_at_both_ends() {
        assert_eq!(ws_above(0), 0, "already first");
        assert_eq!(ws_above(2), 1);
        assert_eq!(ws_below(0, 3), 1);
        assert_eq!(ws_below(2, 3), 2, "already last");
        assert_eq!(ws_below(0, 1), 0, "a single workspace");
    }

    #[test]
    fn a_dragged_workspace_lands_where_it_was_dropped() {
        // `B49`: three in the list, the middle one in front
        let mut all = vec![workspace("0"), workspace("1"), workspace("2")];
        let mut front = 1;
        reorder(&mut all, &mut front, 0, 2);
        let order: Vec<&str> = all.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(order, vec!["1", "2", "0"], "the dragged one comes out");
        assert_eq!(front, 0, "the front keeps the text it was showing");

        // — and when the front is the one dragged, it lands where it was dropped
        let mut all = vec![workspace("0"), workspace("1"), workspace("2")];
        let mut front = 1;
        reorder(&mut all, &mut front, 1, 2);
        let order: Vec<&str> = all.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(order, vec!["0", "2", "1"]);
        assert_eq!(front, 2, "the front followed itself");
    }

    #[test]
    fn a_new_workspace_leaves_the_others_where_they_were() {
        // `B54`: three workspaces, the middle one in front, so `parked` holds
        // the other two in logical order
        let mut parked = vec![workspace("0"), workspace("2")];
        let new_front = park_front(&mut parked, workspace("1"), 1);
        let order: Vec<&str> = parked.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(
            order,
            vec!["0", "1", "2"],
            "the one left behind keeps its place in the order"
        );
        assert_eq!(new_front, 3, "and the new workspace is the last one");
    }

    #[test]
    fn the_directory_of_a_tab_dies_with_its_child() {
        // `B51`: `save_geometry` used to read the layout **after** `last_words`,
        // and a tab's directory is `/proc/<pid>/cwd`. This is the window that was
        // being lost — every tab came back with `cwds: [null]`.
        let (tx, _rx) = std::sync::mpsc::channel();
        let wake: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(|| {});
        let dir = std::env::temp_dir();
        let mut pty = Pty::spawn(
            Some("exec sleep 30"),
            None,
            Some(dir.as_path()),
            80,
            24,
            (8.0, 16.0),
            tx,
            wake,
        )
        .expect("a pty with a shell in it");
        assert_eq!(tab_cwd(Some(&pty), None), Some(dir.clone()));
        pty.hangup();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline && tab_cwd(Some(&pty), None).is_some() {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            tab_cwd(Some(&pty), None),
            None,
            "a tab read after the hangup has no directory — the layout goes first"
        );
    }

    #[test]
    fn the_next_tab_prefers_proc_and_takes_osc7_as_the_last_resort() {
        let here = std::env::temp_dir();
        let here_s = here.to_str().expect("temp dir is UTF-8");
        // `/proc` answered: the shell's word does not override it
        assert_eq!(
            prefer_cwd(Some(here.clone()), Some("/nope")),
            Some(here.clone())
        );
        // `/proc` did not: the shell is what is left
        assert_eq!(prefer_cwd(None, Some(here_s)), Some(here.clone()));
        // and a path that no longer exists does not become a cwd
        assert_eq!(prefer_cwd(None, Some("/nope/nope/nope")), None);
        assert_eq!(prefer_cwd(None, None), None);
    }

    /// The title tortty invents for a directory: `~` at home, `/` at the root, the
    /// last component anywhere else. The comparison is by `Path`, so a sibling whose
    /// name merely starts with the same letters (`/home/user2`) is a different
    /// directory — and the username, which says nothing about where you are, never
    /// becomes the title of your own home.
    #[test]
    fn a_directory_in_the_title_says_where_it_is() {
        let home = std::path::Path::new("/home/user");
        let t = |p: &str| dir_title(std::path::Path::new(p), Some(home));
        assert_eq!(t("/home/user"), Some("~".to_string()));
        // a trailing slash is the same directory, not a different one
        assert_eq!(
            dir_title(
                std::path::Path::new("/home/user/"),
                Some(std::path::Path::new("/home/user"))
            ),
            Some("~".to_string())
        );
        // everything else keeps the basename it always had
        assert_eq!(t("/home/user/project"), Some("project".to_string()));
        assert_eq!(
            t("/home/user/dados/desenv/gh/tortty"),
            Some("tortty".to_string())
        );
        assert_eq!(t("/home/user2/project"), Some("project".to_string()));
        assert_eq!(t("/tmp/x"), Some("x".to_string()));
        // the root has no last component, and it says so
        assert_eq!(t("/"), Some("/".to_string()));
        // without a home there is nothing to call `~`
        assert_eq!(
            dir_title(std::path::Path::new("/home/user"), None),
            Some("user".to_string())
        );
    }

    /// `t=t` deletes what the protocol allows: a temp dir plus the marker.
    /// Anything else is read but kept — the path comes from the child.
    /// Each test owns its dir: they run in parallel threads.
    fn image_tmp(tag: &str, name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("tortty-img-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, b"pixels").unwrap();
        (dir, p)
    }

    #[test]
    fn temp_file_with_marker_is_deleted() {
        let (dir, p) = image_tmp("del", "kitty-tty-graphics-protocol-1");
        let ps = p.to_str().expect("temp dir is UTF-8");
        assert_eq!(App::read_image_file(ps, true).unwrap(), b"pixels");
        assert!(!p.exists(), "the temp file is gone");
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn temp_file_without_marker_is_kept() {
        let (dir, p) = image_tmp("keep", "plain-pixels");
        let ps = p.to_str().expect("temp dir is UTF-8");
        assert_eq!(App::read_image_file(ps, true).unwrap(), b"pixels");
        assert!(p.exists(), "no marker, no delete");
        std::fs::remove_file(&p).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn marker_outside_temp_is_kept() {
        // `/var/tmp` is real but not a known temp dir for the protocol
        let name = format!("tortty-keep-{}-tty-graphics-protocol", std::process::id());
        let p = std::path::PathBuf::from("/var/tmp").join(&name);
        std::fs::write(&p, b"pixels").unwrap();
        assert_eq!(
            App::read_image_file(p.to_str().unwrap(), true).unwrap(),
            b"pixels"
        );
        assert!(p.exists(), "outside temp, no delete");
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn dotdot_escape_is_kept() {
        // the bytes sit outside temp; the `..` path must not launder that
        let pid = std::process::id();
        let name = format!("tortty-esc-{pid}-tty-graphics-protocol");
        let real = std::path::PathBuf::from("/var/tmp").join(&name);
        std::fs::write(&real, b"pixels").unwrap();
        let dir = std::env::temp_dir().join(format!("tortty-esc-{pid}"));
        std::fs::create_dir_all(&dir).unwrap();
        let via = dir.join(format!("../../var/tmp/{name}"));
        assert_eq!(
            App::read_image_file(via.to_str().unwrap(), true).unwrap(),
            b"pixels"
        );
        assert!(real.exists(), "canonicalized out of temp, no delete");
        std::fs::remove_file(&real).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }
}

#[cfg(test)]
mod copy_mode_tests {
    use super::{App, CopyMode, LastSearch};
    use tortty_core::Anchor;

    fn at(line: i64, col: usize) -> Anchor {
        Anchor { line, col, gen: 7 }
    }

    #[test]
    fn the_bar_wins_then_the_mode_then_the_last_query() {
        use tortty_core::search::Search;
        let own = LastSearch::of(7, 3, Search::new("warn"));
        let last = Some(Search::new("error"));
        // the open bar holds the freshest query: it wins over everything
        assert_eq!(
            App::search_for_mode(Some(Search::new("fail")), Some(&own), 7, 3, last.clone()),
            Some(Search::new("fail"))
        );
        // same tab, same generation: the mode's own one wins
        assert_eq!(
            App::search_for_mode(None, Some(&own), 7, 3, last.clone()),
            Some(Search::new("warn"))
        );
        // a new generation: the stale one is dropped for the confirmed query
        assert_eq!(
            App::search_for_mode(None, Some(&own), 7, 4, last.clone()),
            Some(Search::new("error"))
        );
        // another tab: the same
        assert_eq!(
            App::search_for_mode(None, Some(&own), 8, 3, last.clone()),
            Some(Search::new("error"))
        );
        // nothing of its own and nothing confirmed: nothing to walk
        assert_eq!(App::search_for_mode(None, None, 7, 3, None), None);
    }

    #[test]
    fn the_last_search_belongs_to_its_tab_and_generation() {
        use tortty_core::search::Search;
        let stored = LastSearch {
            tab: 7,
            gen: 3,
            search: Search::new("error"),
        };
        let mut last = Some(stored.clone());
        assert_eq!(App::last_for_state(&mut last, 8, 3), None);
        assert_eq!(
            last,
            Some(stored.clone()),
            "another tab does not discard it"
        );
        assert_eq!(App::last_for_state(&mut last, 7, 4), None);
        assert_eq!(last, None, "a new generation discards it");
        let mut last = Some(stored.clone());
        assert_eq!(App::last_for_state(&mut last, 7, 3), Some(stored));
    }

    /// `Enter` recomputes the hits before walking, restores the exact hit it
    /// stood on, and never lands the cursor on a dead line.
    #[test]
    fn confirm_walk_recomputes_restores_and_lands_on_a_live_hit() {
        use tortty_core::{search::Search, Term};

        // outside the mode: the bar just steps, no re-run
        let mut t = Term::new(20, 3);
        t.feed(b"alpha one\r\nbeta\r\nalpha two\r\n");
        let mut s = Search::new("alpha");
        s.run(&t);
        assert_eq!(s.hits.len(), 2);
        let stepped = App::confirm_walk(&mut s, false, false, &t);
        assert_eq!(stepped.map(|h| h.line), s.hits.get(1).map(|h| h.line));

        // inside the mode: steps to the next hit, and wraps at the end
        let mut s = Search::new("alpha");
        s.run(&t);
        let hit = App::confirm_walk(&mut s, true, false, &t);
        assert_eq!(hit.map(|h| h.line), s.hits.get(1).map(|h| h.line));
        s.at = s.hits.len() - 1;
        let wrapped = App::confirm_walk(&mut s, true, false, &t);
        assert_eq!(wrapped.map(|h| h.line), s.hits.first().map(|h| h.line));

        // two hits on one line: the exact position survives the re-run
        let mut t2 = Term::new(30, 3);
        t2.feed(b"alpha alpha\r\n");
        let mut s = Search::new("alpha");
        s.run(&t2);
        assert_eq!(s.hits.len(), 2);
        s.at = 1;
        let hit = App::confirm_walk(&mut s, true, false, &t2);
        assert_eq!(
            hit,
            Some(s.hits[0]),
            "at was the second hit: the step
            goes to the first, not to the second again"
        );

        // a resize rewrapped the content: the match deep in a long line
        // moves to another absolute line, and the re-run finds it there
        let mut t3 = Term::new(40, 3);
        t3.feed(b"padding padding padding alpha end\r\n");
        let mut s = Search::new("alpha");
        s.run(&t3);
        assert_eq!(s.hits[0].line, 0);
        t3.resize_keep(10, 3, None); // abs_gen bump: the rewrap moves the hit
        let hit = App::confirm_walk(&mut s, true, false, &t3);
        assert!(hit.is_some());
        assert_ne!(s.hits[0].line, 0, "the hits were recomputed");

        // a query that matched nothing when typed, and content has grown:
        // the first fresh hit is current (stepping would skip it)
        let mut t4 = Term::new(20, 3);
        let mut s = Search::new("alpha");
        s.run(&t4);
        assert_eq!(s.hits, [] as [tortty_core::search::Hit; 0]);
        t4.feed(b"alpha now\r\n");
        let hit = App::confirm_walk(&mut s, true, false, &t4);
        assert_eq!(hit.map(|h| h.line), s.hits.first().map(|h| h.line));
    }

    #[test]
    fn the_walk_over_dead_hits_ends_after_one_turn() {
        use tortty_core::{search::Search, Term};
        let mut t = Term::new(20, 2);
        t.feed(b"alpha\r\n");
        let mut s = Search::new("alpha");
        s.run(&t);
        assert_eq!(s.hits.len(), 1);
        // a retired line (a gen the term does not name): the walk is bounded —
        // one step that is dead, no wrap, `None`
        let dead = App::step_to_alive(&mut s, false, 9_999, &t);
        assert_eq!(dead, None, "a dead hit is not walked forever");
        // the gen the term names: the hit is alive and comes back
        let mut s = Search::new("alpha");
        s.run(&t);
        let live = App::step_to_alive(&mut s, false, t.abs_gen, &t);
        assert!(live.is_some(), "a live hit is walked");
        let mut s = Search::new("nothing");
        s.run(&t);
        assert_eq!(App::step_to_alive(&mut s, false, t.abs_gen, &t), None);
    }

    /// Nothing is drawn as a selection before the first `Space`: the cursor is
    /// the only indicator, and a selection over its own cell would swallow it
    /// (and the blink with it).
    #[test]
    fn the_selection_is_empty_until_something_is_anchored() {
        let mut m = CopyMode {
            cursor: at(2, 5),
            anchor: None,
            lines: false,
            search: None,
        };
        assert!(m.selection(&at(2, 5), 20).is_none());
        m.anchor = Some(at(2, 1));
        let s = m.selection(&at(2, 5), 20).unwrap();
        assert_eq!((s.a.col, s.b.col), (1, 5));
    }

    #[test]
    fn without_an_anchor_the_span_is_the_cursor_alone() {
        let m = CopyMode {
            cursor: at(3, 5),
            anchor: None,
            lines: false,
            search: None,
        };
        let s = m.span(&at(3, 5), 20).unwrap();
        assert_eq!((s.a.line, s.a.col, s.b.line, s.b.col), (3, 5, 3, 5));
    }

    #[test]
    fn the_flow_span_sorts_itself() {
        let m = CopyMode {
            cursor: at(1, 0),
            anchor: Some(at(4, 9)),
            lines: false,
            search: None,
        };
        let s = m.span(&at(1, 0), 20).unwrap();
        assert_eq!((s.a.line, s.a.col), (1, 0));
        assert_eq!((s.b.line, s.b.col), (4, 9));
        assert!(!s.is_block());
    }

    #[test]
    fn whole_lines_is_a_full_width_block() {
        let m = CopyMode {
            cursor: at(4, 7),
            anchor: Some(at(1, 3)),
            lines: true,
            search: None,
        };
        let s = m.span(&at(4, 7), 20).unwrap();
        assert!(s.is_block());
        assert_eq!((s.a.line, s.a.col, s.b.line, s.b.col), (1, 0, 4, 19));
    }

    #[test]
    fn whole_lines_without_an_anchor_is_the_cursor_line() {
        let m = CopyMode {
            cursor: at(2, 5),
            anchor: None,
            lines: true,
            search: None,
        };
        let s = m.span(&at(2, 5), 20).unwrap();
        assert_eq!((s.a.col, s.b.col), (0, 19));
        assert_eq!(s.a.line, 2);
    }
}

#[cfg(test)]
mod chord_tests {
    use super::{glyph_of, KeyIn};
    use tortty_core::keymap::{Id, CTRL, SHIFT};
    use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};

    /// On ABNT2 the key printed `[` is at the US position of `]`: the press
    /// arrives as `{` (Shift) and as `BracketRight`. The chord the user wrote is
    /// `[` — the keycap of the layout wins over both (I16).
    #[test]
    fn the_keycap_of_the_layout_wins_over_the_us_index() {
        let us_index = glyph_of(PhysicalKey::Code(KeyCode::BracketRight));
        assert_eq!(us_index, Some(']'));
        let k = KeyIn {
            named: None,
            character: Some("{"),
            text: Some("{"),
            digit: None,
            keycap: Some('['),
            physical: us_index,
            mods: ModifiersState::CONTROL | ModifiersState::SHIFT,
        };
        let chord = k.chord().unwrap();
        assert_eq!(chord.mods, CTRL | SHIFT);
        assert!(matches!(chord.id, Id::Char('[')));
    }

    /// With no keycap (Windows, a dead key) the US index is still a name: it is
    /// wrong for the layout, but it is the only one left.
    #[test]
    fn without_a_keycap_the_us_index_is_the_name() {
        let k = KeyIn {
            named: None,
            character: Some("}"),
            text: None,
            digit: None,
            keycap: None,
            physical: Some(']'),
            mods: ModifiersState::CONTROL | ModifiersState::SHIFT,
        };
        assert!(matches!(k.chord().unwrap().id, Id::Char(']')));
    }

    /// Nothing to name: no keycap, no US index, no character — no chord, and the
    /// key goes to the child.
    #[test]
    fn a_key_without_any_name_is_no_chord() {
        let k = KeyIn {
            named: None,
            character: None,
            text: None,
            digit: None,
            keycap: None,
            physical: None,
            mods: ModifiersState::CONTROL,
        };
        assert!(k.chord().is_none());
    }

    /// Without a shortcut modifier the shifted character is the truth: the
    /// user typing `{` (no chord matches it) is typing `{`. The keycap is not
    /// consulted, which is what keeps a `shift+{` binding working.
    #[test]
    fn without_a_shortcut_the_character_wins() {
        let k = KeyIn {
            named: None,
            character: Some("{"),
            text: Some("{"),
            digit: None,
            keycap: Some('['),
            physical: Some('['),
            mods: ModifiersState::SHIFT,
        };
        let chord = k.chord().unwrap();
        assert!(matches!(chord.id, Id::Char('{')));
    }
}
