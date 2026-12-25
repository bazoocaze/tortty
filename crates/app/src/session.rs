//! The session component: tabs and workspaces, the child cycle and the
//! layout they save and restore.

use std::fmt::Write as _;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use tortty_core::config::Bell;
use tortty_core::{Anchor, Span, Term};

use crate::app::KeyIn;
use crate::log;
use crate::platform;
use crate::prof;
use crate::pty::Pty;
use crate::search_mode::LastSearch;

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
pub(crate) fn log_trace(term: &mut tortty_core::Term, who: &str) {
    for ev in term.take_trace() {
        log::line(log::Level::Info, "osc", &format!("{who} {}", ev.line()));
    }
}

/// B80: a line the program wrote under the selection drops the selection
/// whole — copying text the screen no longer shows is the failure this closes.
/// One copy for both feeds: the front tab and the parked one share the rule.
pub(crate) fn drop_sel_under_writes(tab: &mut Tab) {
    if let Some(span) = tab.sel {
        if tab.term.lines_written_under(&span) {
            tab.sel = None;
        }
    }
}

pub(crate) fn log_sync(tab: &mut Tab, who: &str, view_before: usize, now: std::time::Instant) {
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
pub(crate) fn tally(t: &tortty_core::term::SyncTrace) -> String {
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

/// One tab: a terminal and the pty feeding it, plus the state that only makes
/// sense while it is in front (view, selection, mouse drag).
///
/// The split matters because of F4: with N live tabs at once, each pty keeps
/// reading; only what is "looking" (scrolling, selection) stays frozen in the
/// tab that is not active.
pub(crate) struct Tab {
    /// Tab identity, monotonic and unique per run. The per-line damage
    /// (A17/G17) stores per-line instances of the `Renderer`, so switching tabs
    /// with the same geometry must not reuse any line — and an index will not
    /// do: closing and opening a tab brings the index back, the identity not.
    pub(crate) id: u64,
    pub(crate) term: Term,
    pub(crate) pty: Option<Pty>,
    pub(crate) rx: Option<Receiver<Vec<u8>>>,
    /// The tab that opened this one, when this one is a visit (the config editor):
    /// closing it hands the view back to that tab instead of to the right
    /// neighbour.
    ///
    /// The origin is its `id`, not its index: the removal that ends a visit moves
    /// every index to the right of it, and a tab closed meanwhile moves the rest.
    return_to: Option<u64>,
    /// Lines scrolled into the history (0 = following the output).
    pub(crate) view_off: usize,
    /// The last search confirmed with `Enter` in this tab; valid while the
    /// `Term`'s `abs_gen` matches (`LastSearch`).
    pub(crate) last_search: Option<LastSearch>,
    /// Text selection, in absolute anchors.
    pub(crate) sel: Option<Span>,
    /// The selection being dragged is a **block** (`B5`): decided by Alt at the
    /// press and kept for the whole drag, because the shape cannot change under
    /// the hand that is drawing it.
    pub(crate) sel_block: bool,
    /// Anchor and pixel of the press: the drag only starts after 3 px.
    pub(crate) press: Option<(Anchor, (f64, f64))>,
    pub(crate) dragging: bool,
    /// Last press on the grid and how many clicks it made: 2 selects the word,
    /// 3 the line, 4 starts over.
    pub(crate) click: Option<(Anchor, u8, std::time::Instant)>,
    /// Accumulated row fraction from the wheel (a trackpad sends fractions).
    pub(crate) scroll_frac: f32,
    /// Travel still owed to a mouse-reporting child, in detents, per axis
    /// (vertical, horizontal): the fraction that did not complete a notch yet
    /// (`B40`). Separate from `scroll_frac` because that one is worth 3 lines a
    /// notch and belongs to our own history.
    pub(crate) child_frac: (f32, f32),
    /// When the `?2026` window currently open was first seen. This is the only
    /// clock the transaction gets: the core counts, the app times.
    sync_at: Option<std::time::Instant>,
    /// BELLs already handled (the `Term` counts them; the app decides what to play).
    pub(crate) bells_seen: u32,
    /// `OSC 9`/`777` already delivered (`M-K`): the toast fired and urgency
    /// went out at drain time. Delivery is not acknowledgement — the badge
    /// lives on `notifs_acked`.
    pub(crate) notifs_seen: u32,
    /// When each animated image of this tab is due (`B2`). Per tab because the
    /// clock only runs for the tab on screen: a parked animation waits, it does
    /// not jump six frames when you come back.
    pub(crate) anim_due: std::collections::HashMap<u32, std::time::Instant>,
    /// The alert mark of this tab (`M-K`): what the label's bell draws.
    pub(crate) mark: Mark,
    /// Title requested by OSC 0/2 (empty = derive from the cwd).
    pub(crate) osc_title: String,
    /// Last directory known for this tab: filled by the sampling tick (and by
    /// the spawn dir), never read from `/proc` on the frame path.
    cwd_known: Option<std::path::PathBuf>,
    /// When `/proc` was last asked (success or failure): the interval counts
    /// from here so a dead child is not retried on every tick.
    cwd_sampled: Option<std::time::Instant>,
    /// Temp file this tab reads (a viewer tab, `B81`): it dies with the tab —
    /// the pager may keep reading while the tab lives, and nothing owes a file
    /// to `/tmp` after that.
    pub(crate) temp: Option<std::path::PathBuf>,
}

impl Tab {
    pub(crate) fn new(cols: usize, rows: usize) -> Tab {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Tab {
            id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            term: Term::new(cols, rows),
            pty: None,
            rx: None,
            return_to: None,
            view_off: 0,
            last_search: None,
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
            cwd_known: None,
            cwd_sampled: None,
            temp: None,
            mark: Mark::None,
        }
    }

    /// The label draws the bell while the mark lives.
    pub(crate) fn alert(&self) -> bool {
        self.mark != Mark::None
    }

    /// The user is looking at this tab now: the mark echoes for `FLASH_DUR` and
    /// goes. This is the whole acknowledgement — there is no key that dismisses,
    /// and no floor protecting it from typing.
    pub(crate) fn visited(&mut self, now: std::time::Instant) {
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
    pub(crate) fn alt_flip(&mut self, alt_before: bool) {
        if alt_before != self.term.in_alt_screen() {
            self.view_off = 0;
        }
    }

    /// Advances the seen counters and reports what the app owes the user.
    /// One logic for the front tab and the parked ones: the **presence** decides
    /// the mark, and the sender never does.
    pub(crate) fn pump(&mut self, bell: Bell, presence: Presence, out: &mut PumpOut) {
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
    pub(crate) fn title(&self) -> String {
        if !self.osc_title.is_empty() {
            return self.osc_title.clone();
        }
        match self.cwd_name() {
            Some(cwd) => cwd,
            None => "tortty".to_string(),
        }
    }

    /// `basename` of the cached cwd — `~` at home and `/` at the root;
    /// nothing without a directory.
    fn cwd_name(&self) -> Option<String> {
        let cwd = self.cwd()?;
        dir_title(cwd, platform::home().as_deref())
    }

    /// cwd of what is running **in front** of the pty: the shell may have
    /// launched `vim`/`mc`, and their cwd is what the next tab should inherit
    /// (the last descendant of the shell is the one in front).
    ///
    /// Reads the cache only: the frame, the hit-test and the window title never
    /// touch `/proc`; `Session::layout` samples each tab before reading it.
    pub(crate) fn cwd(&self) -> Option<&std::path::Path> {
        self.cwd_known.as_deref()
    }

    /// Asks `/proc` once (with the `OSC 7` fallback) and stores a hit in the
    /// cache; a miss returns the last known path and never clears it. The
    /// attempt is stamped on both outcomes so a dead child is retried at the
    /// sampling interval, not on every tick.
    pub(crate) fn sample_cwd(&mut self) -> Option<std::path::PathBuf> {
        self.cwd_sampled = Some(std::time::Instant::now());
        match tab_cwd(self.pty.as_ref(), self.term.cwd.as_deref()) {
            Some(p) => {
                self.cwd_known = Some(p.clone());
                Some(p)
            },
            None => self.cwd_known.clone(),
        }
    }

    /// Samples only when the last attempt is older than `interval`: the
    /// inheritance paths (`new_tab`/`new_workspace`) use this instead of an
    /// unconditional `/proc` read.
    pub(crate) fn sample_if_stale(
        &mut self,
        now: std::time::Instant,
        interval: Duration,
    ) -> Option<std::path::PathBuf> {
        let stale = match self.cwd_sampled {
            Some(at) => now.saturating_duration_since(at) >= interval,
            None => true,
        };
        if stale {
            self.sample_cwd()
        } else {
            self.cwd_known.clone()
        }
    }

    /// Seeds the cache with the directory the child was spawned in, so the
    /// first frame already has a title before the first sample.
    pub(crate) fn seed_cwd(&mut self, dir: &std::path::Path) {
        self.cwd_known = Some(dir.to_path_buf());
        self.cwd_sampled = Some(std::time::Instant::now());
    }

    /// One forced sample; answers whether the title the bar draws changed.
    fn resample_cwd(&mut self) -> bool {
        let before = self.title();
        self.sample_cwd();
        self.title() != before
    }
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

/// A directory saved in the layout that still exists: a path that is gone is
/// not a cwd, so the tab opens on the default directory like a new one.
pub(crate) fn restore_cwd(cwd: Option<&str>) -> Option<std::path::PathBuf> {
    cwd.map(std::path::PathBuf::from).filter(|p| p.is_dir())
}

/// How often the visible tabs ask `/proc` for their cwd. The frame path never
/// does; the label and the hit-test read the cache.
pub(crate) const CWD_SAMPLE: Duration = Duration::from_millis(500);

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

/// Does this set of tabs hold a notification nobody looked at? The workspace
/// card says exactly that (`B8`), read from the marks instead of remembered: a
/// tab that notified while it was watched echoes for `FLASH_DUR` and never
/// reaches `UntilVisit`, so "I was looking" does not light the card.
fn card_alert<'a>(tabs: impl IntoIterator<Item = &'a Tab>) -> bool {
    tabs.into_iter().any(|t| t.mark == Mark::UntilVisit)
}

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
pub(crate) fn ws_above(i: usize) -> usize {
    i.saturating_sub(1)
}

/// The neighbour below, clamped at the last one. The pure half of `Super+Down`
/// and of `Super+Shift+Down` (`B49`).
pub(crate) fn ws_below(i: usize, total: usize) -> usize {
    (i + 1).min(total.saturating_sub(1))
}

/// The order in which a saved layout is rebuilt: the workspaces that are not in
/// front, in the file's order, and the one in front **last** (it is the one that
/// lives in `tabs`/`active`; the others go to `parked`). The second value is the
/// logical index the front keeps afterwards — being built last is a matter of
/// where it is stored, and it must not renumber the session (`B44`).
pub(crate) fn restore_order(total: usize, ws: usize) -> (Vec<usize>, usize) {
    let front = ws.min(total.saturating_sub(1));
    let order = (0..total).filter(|j| *j != front).chain([front]).collect();
    (order, front)
}

/// A name remembered by a run before `B43` was not a name: the card was born
/// saying `workspace {n}`. Reading that back would paint the word on the card
/// again, and there is no way to tell it from an owner who typed it — so the
/// one string the program itself used to write is dropped, and only for the
/// workspace whose number it names.
pub(crate) fn drop_legacy_default(name: &str, idx: usize) -> String {
    if name == format!("workspace {}", idx + 1) {
        String::new()
    } else {
        name.to_string()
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
/// The workspace in front lives in [`Session`]'s `tabs`/`active`; the others
/// stay whole here (live pty, grid of their own), and switching workspace is a
/// `mem::swap` of the contents — no copying a term and no killing a process.
struct Workspace {
    tabs: Vec<Tab>,
    active: usize,
    name: String,
}

/// Parks the workspace being left at the logical position it occupied and
/// answers the logical index of the new front (the last one, since the new
/// workspace is appended to the order).
///
/// `parked` holds the workspaces that are **not** in front, in logical order,
/// so the slot of the front is exactly `at`. Inserting anywhere else renumbers
/// every workspace after it (`B54`).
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

/// The session state: live tabs, the parked workspaces and what the last run
/// left to restore.
pub(crate) struct Session {
    tabs: Vec<Tab>,
    active: usize,
    ws_name: String,
    /// Workspaces not in front, in logical order.
    parked: Vec<Workspace>,
    ws_idx: usize,
    rename: Option<Rename>,
    restore: Option<crate::state::Layout>,
    spawned: bool,
    boot: std::time::Instant,
    eof: bool,
}

/// What one drain owes the App: the component has no renderer, window, toast
/// or clipboard. `None`/false = nothing to do.
#[derive(Default)]
pub(crate) struct DrainOut {
    /// `theme_dirty` was cleared in this feed: the App applies it to the renderer.
    pub(crate) theme: Option<tortty_core::config::Theme>,
    /// The active tab's OSC title changed: `sync_title` before the pump (as today).
    pub(crate) title: bool,
    pub(crate) beeps: u32,
    pub(crate) urgency: bool,
    /// The active tab was fed again: `sync_title` after the pump (as today).
    pub(crate) refresh_title: bool,
    /// `take_refused()` from the feed: becomes the "Image refused" toast.
    pub(crate) refused: Option<&'static str>,
    /// `take_clipboard()` from the feed: the App applies it to the `Clip`.
    pub(crate) clipboard: Option<tortty_core::term::ClipboardOp>,
    /// `Some(new)` only when the active tab's feed asks to recompute SGR 5.
    pub(crate) blink_text: Option<bool>,
}

/// What a key in the rename field asked for.
pub(crate) struct RenameKeyOut {
    /// The key belongs to the field (the child does not see it).
    pub(crate) consumed: bool,
    /// The text/state changed and the App must call `redraw()`.
    pub(crate) redraw: bool,
    /// `Enter`/`Esc` closed the field: the App pops `Edit`.
    pub(crate) closed: bool,
}

pub(crate) enum CloseOut {
    /// There is still a tab in front: the App applies size/title/redraw.
    Landed,
    /// The tab was the last of its workspace and `drop_empty_workspace` decided.
    Workspace(WorkspaceOut),
}

impl Session {
    pub(crate) fn new(initial: Tab) -> Session {
        Session {
            tabs: vec![initial],
            active: 0,
            ws_name: String::new(),
            parked: Vec::new(),
            ws_idx: 0,
            rename: None,
            restore: None,
            spawned: false,
            boot: std::time::Instant::now(),
            eof: false,
        }
    }

    /// Wraps the current session to park it.
    fn take_workspace(&mut self) -> Workspace {
        Workspace {
            tabs: std::mem::take(&mut self.tabs),
            active: self.active,
            name: std::mem::take(&mut self.ws_name),
        }
    }

    /// Hands the contents back into the slot of the current session.
    fn put_workspace(&mut self, w: Workspace) {
        self.tabs = w.tabs;
        self.active = w.active.min(self.tabs.len().saturating_sub(1));
        self.ws_name = w.name;
    }
}

/// A view of one logical workspace, in the order the cards show them.
pub(crate) struct WorkspaceRef<'a> {
    pub(crate) name: &'a str,
    pub(crate) tabs: &'a [Tab],
    pub(crate) active: usize,
}

impl WorkspaceRef<'_> {
    pub(crate) fn alert(&self) -> bool {
        card_alert(self.tabs)
    }
}

/// What closing a tab/workspace asks the App for after the structural work.
pub(crate) enum WorkspaceOut {
    /// It was the last workspace: `App::exiting = true` (no draw).
    Exited,
    /// Another workspace took the slot: the App must run `after_ws_change()`.
    Changed,
}

impl Session {
    pub(crate) fn ws_count(&self) -> usize {
        self.parked.len() + 1
    }

    pub(crate) fn ws_idx(&self) -> usize {
        self.ws_idx
    }

    pub(crate) fn workspace(&self, i: usize) -> Option<WorkspaceRef<'_>> {
        if i >= self.ws_count() {
            return None;
        }
        if i == self.ws_idx {
            return Some(WorkspaceRef {
                name: &self.ws_name,
                tabs: &self.tabs,
                active: self.active,
            });
        }
        let slot = if i < self.ws_idx { i } else { i - 1 };
        let w = self.parked.get(slot)?;
        Some(WorkspaceRef {
            name: &w.name,
            tabs: &w.tabs,
            active: w.active,
        })
    }

    pub(crate) fn workspaces(&self) -> impl Iterator<Item = WorkspaceRef<'_>> + '_ {
        let front = WorkspaceRef {
            name: &self.ws_name,
            tabs: &self.tabs,
            active: self.active,
        };
        let at = self.ws_idx.min(self.parked.len());
        let (before, after) = self.parked.split_at(at);
        before
            .iter()
            .map(|w| WorkspaceRef {
                name: &w.name,
                tabs: &w.tabs,
                active: w.active,
            })
            .chain(std::iter::once(front))
            .chain(after.iter().map(|w| WorkspaceRef {
                name: &w.name,
                tabs: &w.tabs,
                active: w.active,
            }))
    }

    pub(crate) fn iter_all(&self) -> impl Iterator<Item = &Tab> + '_ {
        self.workspaces().flat_map(|w| w.tabs.iter())
    }

    /// Tabs the user can see: every tab of the front workspace plus the active
    /// tab of each parked workspace (the bar, the cards and the window title
    /// draw exactly these).
    fn visible_tabs(&self) -> impl Iterator<Item = &Tab> + '_ {
        self.tabs
            .iter()
            .chain(self.parked.iter().filter_map(|w| w.tabs.get(w.active)))
    }

    fn visible_tabs_mut(&mut self) -> impl Iterator<Item = &mut Tab> + '_ {
        self.tabs
            .iter_mut()
            .chain(self.parked.iter_mut().filter_map(|w| {
                let active = w.active;
                w.tabs.get_mut(active)
            }))
    }

    /// Samples the visible set (forced or when stale) and answers whether any
    /// title changed, so the caller draws only when it did.
    pub(crate) fn sample_visible_cwd(&mut self, force: bool) -> bool {
        let now = std::time::Instant::now();
        let mut changed = false;
        for t in self.visible_tabs_mut() {
            let stale = match t.cwd_sampled {
                Some(at) => now.saturating_duration_since(at) >= CWD_SAMPLE,
                None => true,
            };
            if force || stale {
                changed |= t.resample_cwd();
            }
        }
        changed
    }

    /// One forced sample of the tab in front: switching tab asks `/proc` now
    /// instead of waiting for the tick.
    pub(crate) fn sample_active_cwd(&mut self) {
        if let Some(t) = self.try_active_tab_mut() {
            t.resample_cwd();
        }
    }

    /// The cwd a new tab/workspace inherits: the active tab's cache, sampled
    /// once when stale instead of an unconditional `/proc` read.
    pub(crate) fn inherit_cwd(&mut self) -> Option<std::path::PathBuf> {
        self.active_tab_mut()
            .sample_if_stale(std::time::Instant::now(), CWD_SAMPLE)
    }

    /// Next instant a visible tab is due for a sample, for the event loop's
    /// `WaitUntil`.
    pub(crate) fn next_cwd_due(&self, now: std::time::Instant) -> Option<std::time::Instant> {
        self.visible_tabs()
            .map(|t| match t.cwd_sampled {
                Some(at) => at + CWD_SAMPLE,
                None => now,
            })
            .min()
    }

    fn visit_active(&mut self) {
        let now = std::time::Instant::now();
        self.tabs[self.active].visited(now);
    }

    pub(crate) fn open_workspace(&mut self, tab: Tab) {
        let cur = self.take_workspace();
        self.ws_idx = park_front(&mut self.parked, cur, self.ws_idx);
        self.tabs = vec![tab];
        self.active = 0;
        self.ws_name.clear();
    }

    pub(crate) fn can_select_workspace(&self, i: usize) -> bool {
        i < self.ws_count() && i != self.ws_idx
    }

    /// Switches the workspace in front without killing anything: only who fills
    /// the slot changes. The logical order is rebuilt on purpose — swapping
    /// `parked[slot]` in place shuffled the cards when the current one went to a
    /// higher position (its hole ended up where it should not).
    pub(crate) fn select_workspace(&mut self, i: usize) {
        let total = self.ws_count();
        if i >= total || i == self.ws_idx {
            return;
        }
        let old = self.ws_idx;
        let cur = self.take_workspace();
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
        self.put_workspace(new);
        // entering acknowledges nothing but the tab that comes to the front:
        // every other tab keeps its own mark, and the card is read from them, so
        // a notification in a tab of this very workspace survives the entry
        self.visit_active();
    }

    /// Closes a workspace with all of its tabs.
    pub(crate) fn close_workspace(&mut self, i: usize) -> Option<WorkspaceOut> {
        if i >= self.ws_count() {
            return None;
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
            return Some(self.drop_empty_workspace());
        }
        let slot = if i < self.ws_idx { i } else { i - 1 };
        self.rename_after_remove(i);
        let mut w = self.parked.remove(slot);
        for t in &mut w.tabs {
            if let Some(p) = t.pty.as_mut() {
                p.kill();
            }
        }
        if i < self.ws_idx {
            self.ws_idx -= 1;
        }
        Some(WorkspaceOut::Changed)
    }

    /// The workspace in front lost its tabs: the one that takes the place is the
    /// **next** in the logical order, or the previous when it was the last (or
    /// closes the app, if none is left) — I20, `B62`.
    pub(crate) fn drop_empty_workspace(&mut self) -> WorkspaceOut {
        let at = self.ws_idx;
        self.rename_after_remove(at);
        if self.parked.is_empty() {
            // last workspace: the app closes on the next tick (`about_to_wait`
            // exits as soon as `exiting` is set). Drawing here would index
            // `tabs[active]` with no tab and panic on the way out, and nothing
            // is saved when the process dies mid-frame — that is why the window
            // state was lost when the shell ended the session with `exit`/Ctrl+D
            // instead of the WM close button (B38)
            return WorkspaceOut::Exited;
        }
        // `B62`: the list closes around the hole instead of collapsing to the
        // top — the workspace that was at `ws_idx + 1` takes the slot and keeps
        // the number, which is the rule the tabs already follow
        let Some(slot) = successor_slot(self.ws_idx, self.parked.len()) else {
            return WorkspaceOut::Exited;
        };
        let new = self.parked.remove(slot);
        self.put_workspace(new);
        self.ws_idx = slot;
        // the workspace that takes the slot is in front, so its tab is being
        // looked at — the same rule `select_workspace` follows
        self.visit_active();
        WorkspaceOut::Changed
    }

    /// Reorders the workspaces (`B49`): removes the one at `from` and inserts it
    /// at `to`; the number renumbers itself, because it is positional.
    ///
    /// The front is a storage detail (`tabs`/`active`), not a place in the
    /// order. So the whole list is gathered in logical order, moved as one
    /// vector by `reorder` and scattered back with the front in whatever slot
    /// the move gave it. Nothing is spawned and nothing is killed: a move is a
    /// move.
    pub(crate) fn move_workspace(&mut self, from: usize, to: usize) -> bool {
        let total = self.ws_count();
        if total == 0 || from >= total {
            return false;
        }
        let to = to.min(total - 1);
        if from == to {
            return false;
        }
        let cur = self.take_workspace();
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
        self.put_workspace(front_ws);
        if let Some(r) = self.rename.as_mut() {
            r.ws = moved_front(r.ws, from, to);
        }
        true
    }

    /// The workspace at logical index `at` is gone: the rename of that one is
    /// cancelled, and the ones after it shift down with the list.
    fn rename_after_remove(&mut self, at: usize) {
        let mut cancel = false;
        if let Some(r) = self.rename.as_mut() {
            if r.ws == at {
                cancel = true;
            } else if r.ws > at {
                r.ws -= 1;
            }
        }
        if cancel {
            self.rename = None;
        }
    }
}

impl Session {
    pub(crate) fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub(crate) fn tabs_mut(&mut self) -> &mut [Tab] {
        &mut self.tabs
    }

    pub(crate) fn active(&self) -> usize {
        self.active
    }

    pub(crate) fn active_tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    pub(crate) fn try_active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    pub(crate) fn active_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    pub(crate) fn try_active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    pub(crate) fn tab(&self, i: usize) -> Option<&Tab> {
        self.tabs.get(i)
    }

    pub(crate) fn tab_mut(&mut self, i: usize) -> Option<&mut Tab> {
        self.tabs.get_mut(i)
    }

    pub(crate) fn add_tab(&mut self, mut tab: Tab, return_to: Option<u64>) -> usize {
        let at = return_to
            .and_then(|id| self.tabs.iter().position(|t| t.id == id))
            .map_or(self.tabs.len(), |i| i + 1);
        tab.return_to = return_to;
        self.tabs.insert(at, tab);
        self.active = at;
        at
    }

    pub(crate) fn can_select_tab(&self, i: usize) -> bool {
        i < self.tabs.len() && i != self.active
    }

    pub(crate) fn select_tab(&mut self, i: usize) {
        self.active = i;
        self.visit_active();
    }

    pub(crate) fn move_tab(&mut self, i: usize, d: usize) {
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

    pub(crate) fn close_tab_at(&mut self, i: usize) -> CloseOut {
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
            return CloseOut::Workspace(self.drop_empty_workspace());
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
        CloseOut::Landed
    }
}

impl Session {
    pub(crate) fn start_rename(&mut self, i: usize) -> bool {
        if i >= self.ws_count() {
            return false;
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
        true
    }

    /// Is a workspace name being edited right now?
    pub(crate) fn renaming(&self) -> bool {
        self.rename.is_some()
    }

    /// Applies (or discards) the name being edited. `keep=false` is Esc.
    pub(crate) fn finish_rename(&mut self, keep: bool) -> bool {
        let Some(Rename { ws: i, text, .. }) = self.rename.take() else {
            return false;
        };
        if !keep {
            return true;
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
        true
    }

    /// Keyboard during the rename: typing edits, Enter confirms, Esc cancels.
    /// A modified key is consumed without entering the field.
    pub(crate) fn rename_key(&mut self, k: &KeyIn<'_>) -> RenameKeyOut {
        let mut out = RenameKeyOut {
            consumed: true,
            redraw: false,
            closed: false,
        };
        if self.rename.is_none() {
            out.consumed = false;
            return out;
        }
        match k.named {
            Some(winit::keyboard::NamedKey::Enter) => {
                out.redraw = self.finish_rename(true);
                out.closed = true;
            },
            Some(winit::keyboard::NamedKey::Escape) => {
                out.redraw = self.finish_rename(false);
                out.closed = true;
            },
            Some(winit::keyboard::NamedKey::Backspace) => {
                if let Some(r) = self.rename.as_mut() {
                    if r.replace {
                        r.text.clear();
                        r.replace = false;
                    } else {
                        r.text.pop();
                    }
                }
                out.redraw = true;
            },
            None => {
                if k.mods.control_key() || k.mods.alt_key() || k.mods.super_key() {
                    return out;
                }
                let Some(s) = k.character else {
                    return out;
                };
                // a key that only produces something invisible (or control)
                // does not enter the field: the name being edited is drawn on the
                // card as it is
                let clean = tortty_core::term::sanitize_title(s);
                if clean.is_empty() {
                    return out;
                }
                out.redraw = self.rename_insert(&clean);
            },
            _ => {},
        }
        out
    }

    /// Pastes into the name being edited: same sanitize and 40-char limit as
    /// `rename_key`, replacing the whole name on the first edit (`replace`).
    pub(crate) fn rename_paste(&mut self, text: &str) -> bool {
        if self.rename.is_none() {
            return false;
        }
        let clean = tortty_core::term::sanitize_title(text);
        if clean.is_empty() {
            return false;
        }
        self.rename_insert(&clean)
    }

    fn rename_insert(&mut self, clean: &str) -> bool {
        let Some(r) = self.rename.as_mut() else {
            return false;
        };
        // only what fits on the card; the rest would be invisible
        let base = if r.replace { 0 } else { r.text.chars().count() };
        if base + clean.chars().count() <= 40 {
            if r.replace {
                r.text.clear();
                r.replace = false;
            }
            r.text.push_str(clean);
        }
        true
    }

    pub(crate) fn rename_text(&self, i: usize) -> Option<&str> {
        self.rename
            .as_ref()
            .filter(|r| r.ws == i)
            .map(|r| r.text.as_str())
    }
}

impl Session {
    pub(crate) fn snapshots(&self) -> Vec<(usize, usize, Vec<u8>)> {
        let mut out = Vec::new();
        for (j, w) in self.workspaces().enumerate() {
            for (k, t) in w.tabs.iter().enumerate() {
                out.push((j, k, t.term.snapshot()));
            }
        }
        out
    }

    pub(crate) fn layout(&mut self) -> crate::state::Layout {
        use crate::state::{Layout, WorkspaceMemory};
        // Every tab is asked once before the children go away (`B51`): a dead
        // shell falls back to the last cwd the cache knew instead of null.
        for t in &mut self.tabs {
            t.sample_cwd();
        }
        for w in &mut self.parked {
            for t in &mut w.tabs {
                t.sample_cwd();
            }
        }
        let memory = |name: &str, tabs: &[Tab]| WorkspaceMemory {
            name: name.to_string(),
            cwds: tabs
                .iter()
                .map(|t| t.cwd().map(|p| p.display().to_string()))
                .collect(),
        };
        let workspaces = self.workspaces().map(|w| memory(w.name, w.tabs)).collect();
        Layout {
            workspaces,
            ws: self.ws_idx,
            tab: self.active,
        }
    }
}

impl Session {
    /// What the core needs before a `feed` and only the app knows: what time
    /// it is (the core has no clock) and the `133;D` floor (`B74`), straight
    /// from the config in force. Takes the values, not the
    /// app: the caller already holds the tab mutably.
    fn sync_cmd_clock(term: &mut tortty_core::Term, now_ms: u64, shell_notify_secs: u64) {
        term.now_ms = now_ms;
        term.shell_notify_secs = shell_notify_secs;
    }

    /// The two values `sync_cmd_clock` needs, read once per drain.
    fn cmd_clock(&self, shell_notify_secs: u64) -> (u64, u64) {
        (self.boot.elapsed().as_millis() as u64, shell_notify_secs)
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

    fn take_osc_title(&mut self, i: usize) -> bool {
        let title = self.tabs[i].term.title.clone();
        if title != self.tabs[i].osc_title {
            let was = i == self.active;
            self.tabs[i].osc_title = if title == "tortty" {
                String::new()
            } else {
                title
            };
            return was;
        }
        false
    }

    fn serve_read_image(tab: &mut Tab, read_image_file: fn(&str, bool) -> Option<Vec<u8>>) {
        tab.term.serve_images(read_image_file);
    }

    fn child_out(tab: &mut Tab) {
        let out = tab.term.take_child_out();
        if !out.is_empty() {
            prof::add_write(out.len());
            if let Some(pty) = tab.pty.as_mut() {
                if !pty.write(&out) {
                    prof::add_eagain();
                }
            }
        }
    }

    pub(crate) fn drain_tab(
        &mut self,
        i: usize,
        bell: Bell,
        shell_notify_secs: u64,
        focused: bool,
        read_image_file: fn(&str, bool) -> Option<Vec<u8>>,
    ) -> DrainOut {
        let (bytes, eof) = Self::read_pty(self.tabs[i].rx.as_ref());
        if eof {
            self.eof = true;
        }
        let mut out = DrainOut::default();
        if !bytes.is_empty() {
            // D10: whoever is reading the history cannot be dragged by the
            // output that arrives — the view moves along with the lines that left.
            let mark = self.tabs[i].term.mark();
            let t0 = std::time::Instant::now();
            let view_before = self.tabs[i].view_off;
            let alt_before = self.tabs[i].term.in_alt_screen();
            let (now_ms, floor) = self.cmd_clock(shell_notify_secs);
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
                out.theme = Some(self.tabs[i].term.theme.clone());
            }
            // I4: the title the child asked for via OSC 0/2
            out.title = self.take_osc_title(i);
            let mut pumped = PumpOut::default();
            let presence = Presence {
                tab_visible: i == self.active,
                window_focused: focused,
            };
            self.tabs[i].pump(bell, presence, &mut pumped);
            out.beeps = pumped.beeps;
            out.urgency = pumped.urgency;
            if i == self.active {
                // the progress may have moved, and under `progress_show = title`
                // it is part of the label (`sync_title` returns at once when the
                // text did not change)
                out.refresh_title = true;
            }
            if let Some(msg) = self.tabs[i].term.take_refused() {
                // `B3`: the protocol that asks has no error channel, so the
                // owner is told instead of a silence that reads as a broken image
                out.refused = Some(msg);
            }
            // `OSC 52`: the child set the clipboard (a remote `ssh` copies),
            // parked or front — the drain is per tab
            out.clipboard = self.tabs[i].term.take_clipboard();
            Self::serve_read_image(&mut self.tabs[i], read_image_file);
            if i == self.active {
                out.blink_text = Some(self.tabs[i].term.grid.iter().any(|r| {
                    r.cells
                        .iter()
                        .any(|c| c.flags & tortty_core::cell::BLINK != 0)
                }));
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
        Self::child_out(&mut self.tabs[i]);
        out
    }

    /// Feeds the parked workspaces (`M-K`): a notification in workspace 3 has
    /// to fire while workspace 1 is in front, and the pty produces whether
    /// anybody looks. Feed only — no title, blink or draw belongs to a parked
    /// tab. The view still follows the output so the switch back lands where
    /// it would have; toasts stay with the foreground tab, badges with whoever
    /// owns them. Mirrors the signal half of `drain_tab` through the same
    /// `pump` (hence no second formula for who owes what).
    pub(crate) fn drain_parked(
        &mut self,
        bell: Bell,
        shell_notify_secs: u64,
        focused: bool,
        read_image_file: fn(&str, bool) -> Option<Vec<u8>>,
    ) -> Vec<DrainOut> {
        let mut outs = Vec::new();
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
                let (now_ms, floor) = self.cmd_clock(shell_notify_secs);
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
                let mut out = DrainOut::default();
                if self.parked[s].tabs[j].term.theme_dirty {
                    self.parked[s].tabs[j].term.theme_dirty = false;
                    out.theme = Some(self.parked[s].tabs[j].term.theme.clone());
                }
                if self.parked[s].tabs[j].view_off > 0 {
                    let off = self.parked[s].tabs[j].view_off;
                    // only real output moves the reader: a `?2026` repaint and an
                    // erased history are handled inside (D10)
                    self.parked[s].tabs[j].view_off =
                        self.parked[s].tabs[j].term.view_after_output(off, mark);
                }
                let mut pumped = PumpOut::default();
                // a parked tab is in a workspace nobody is looking at
                let presence = Presence {
                    tab_visible: false,
                    window_focused: focused,
                };
                self.parked[s].tabs[j].pump(bell, presence, &mut pumped);
                out.beeps = pumped.beeps;
                out.urgency = pumped.urgency;
                // no toast: a parked tab must not write over the foreground
                // `OSC 52` still lands: a remote copy in a parked tab copies
                out.refused = self.parked[s].tabs[j].term.take_refused();
                out.clipboard = self.parked[s].tabs[j].term.take_clipboard();
                Self::serve_read_image(&mut self.parked[s].tabs[j], read_image_file);
                Self::child_out(&mut self.parked[s].tabs[j]);
                outs.push(out);
            }
        }
        outs
    }
}

impl Session {
    pub(crate) fn children_gone(&mut self) -> bool {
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

    pub(crate) fn hangup_all(&mut self) {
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
    }

    pub(crate) fn exited_tab(&mut self) -> Option<usize> {
        (0..self.tabs.len()).find(|&i| self.tabs[i].pty.as_mut().is_some_and(Pty::child_exited))
    }

    pub(crate) fn resize_tabs(&mut self, cols: usize, rows: usize, cell: (f32, f32)) {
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
    }
}

impl Session {
    pub(crate) fn set_restore(&mut self, layout: Option<crate::state::Layout>) {
        self.restore = layout;
    }

    pub(crate) fn take_restore(&mut self) -> Option<crate::state::Layout> {
        self.restore.take()
    }

    pub(crate) fn restore_name(&mut self, name: String) {
        self.ws_name = name;
    }

    pub(crate) fn restore_park_and_open(&mut self, cols: usize, rows: usize, scrollback: usize) {
        let cur = self.take_workspace();
        self.parked.push(cur);
        self.ws_idx = self.parked.len();
        let mut tab = Tab::new(cols, rows);
        tab.term.scrollback_limit = scrollback;
        self.tabs = vec![tab];
        self.active = 0;
    }

    pub(crate) fn restore_push_tab(&mut self, cols: usize, rows: usize, scrollback: usize) {
        let mut tab = Tab::new(cols, rows);
        tab.term.scrollback_limit = scrollback;
        self.tabs.push(tab);
    }

    pub(crate) fn restore_set_active(&mut self, active: usize) {
        self.active = active;
    }

    pub(crate) fn restore_set_ws_idx(&mut self, ws_idx: usize) {
        self.ws_idx = ws_idx;
    }

    pub(crate) fn spawned(&self) -> bool {
        self.spawned
    }

    pub(crate) fn mark_spawned(&mut self) {
        self.spawned = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// A workspace with one empty tab — no pty, no window: enough for the
    /// bookkeeping of the order.
    fn workspace(name: &str) -> Workspace {
        Workspace {
            tabs: vec![Tab::new(10, 4)],
            active: 0,
            name: name.to_string(),
        }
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
    fn a_new_workspace_parks_the_front_at_its_logical_place() {
        let mut s = Session::new(Tab::new(10, 4));
        s.ws_name = "front".into();
        s.parked = vec![workspace("0"), workspace("2")];
        s.ws_idx = 1;
        s.open_workspace(Tab::new(10, 4));
        let parked: Vec<&str> = s.parked.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(parked, vec!["0", "front", "2"]);
        assert_eq!(s.ws_idx(), 3);
        let names: Vec<&str> = s.workspaces().map(|w| w.name).collect();
        assert_eq!(names, vec!["0", "front", "2", ""]);
    }

    #[test]
    fn selecting_a_workspace_swaps_the_front_and_keeps_the_logical_order() {
        let mut s = Session::new(Tab::new(10, 4));
        s.ws_name = "c".into();
        s.tabs.push(Tab::new(10, 4));
        s.parked = vec![workspace("b"), workspace("d")];
        s.ws_idx = 1;
        assert!(s.can_select_workspace(0));
        s.select_workspace(0);
        let names: Vec<&str> = s.workspaces().map(|w| w.name).collect();
        assert_eq!(names, vec!["b", "c", "d"]);
        let lens: Vec<usize> = s.workspaces().map(|w| w.tabs.len()).collect();
        assert_eq!(lens, vec![1, 2, 1]);
        assert_eq!(s.ws_idx(), 0);
        assert_eq!(s.ws_name, "b");
    }

    #[test]
    fn closing_a_parked_workspace_shifts_the_front_only_when_it_is_before_it() {
        let mut s = Session::new(Tab::new(10, 4));
        s.ws_name = "c".into();
        s.parked = vec![workspace("a"), workspace("b"), workspace("d")];
        s.ws_idx = 2;
        assert!(matches!(s.close_workspace(1), Some(WorkspaceOut::Changed)));
        let names: Vec<&str> = s.workspaces().map(|w| w.name).collect();
        assert_eq!(names, vec!["a", "c", "d"]);
        assert_eq!(s.ws_idx(), 1);
        assert!(matches!(s.close_workspace(2), Some(WorkspaceOut::Changed)));
        assert!(s.close_workspace(2).is_none());
        let names: Vec<&str> = s.workspaces().map(|w| w.name).collect();
        assert_eq!(names, vec!["a", "c"]);
        assert_eq!(s.ws_idx(), 1);
    }

    #[test]
    fn moving_a_workspace_carries_the_names_and_the_front() {
        let mut s = Session::new(Tab::new(10, 4));
        s.ws_name = "b".into();
        s.parked = vec![workspace("a"), workspace("c")];
        s.ws_idx = 1;
        assert!(s.move_workspace(0, 2));
        let names: Vec<&str> = s.workspaces().map(|w| w.name).collect();
        assert_eq!(names, vec!["b", "c", "a"]);
        assert_eq!(s.ws_idx(), 0);
        assert_eq!(s.ws_name, "b");
        assert!(!s.move_workspace(0, 0));
    }

    #[test]
    fn a_new_tab_goes_next_to_its_origin_and_takes_the_front() {
        let mut s = Session::new(Tab::new(10, 4));
        let origin = s.tabs[s.active].id;
        let a = s.add_tab(Tab::new(10, 4), None);
        assert_eq!(a, 1);
        let first = s.tabs()[1].id;
        let b = s.add_tab(Tab::new(10, 4), Some(origin));
        assert_eq!(b, 1, "born right after its origin, ahead of the first tab");
        let second = s.tabs()[1].id;
        assert_ne!(second, first);
        let ids: Vec<u64> = s.tabs().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![origin, second, first]);
        assert_eq!(s.active(), 1);
        assert_eq!(s.tabs()[1].return_to, Some(origin));
        assert_eq!(s.tabs()[2].return_to, None);
    }

    #[test]
    fn closing_the_front_tab_lands_on_the_neighbour_or_the_origin() {
        let mut s = Session::new(Tab::new(10, 4));
        let a = s.tabs[s.active].id;
        s.add_tab(Tab::new(10, 4), None);
        let b = s.tabs[s.active].id;
        s.add_tab(Tab::new(10, 4), None);
        let c = s.tabs[s.active].id;
        s.select_tab(1);
        assert!(matches!(s.close_tab_at(1), CloseOut::Landed));
        let ids: Vec<u64> = s.tabs().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![a, c]);
        assert_eq!(s.active(), 1, "the right neighbour takes the place");

        // a visit tab hands the view back to its origin
        let before = s.tabs().len();
        s.add_tab(Tab::new(10, 4), Some(a));
        assert_eq!(s.tabs().len(), before + 1);
        let visited = s.tabs()[s.active()].id;
        assert_ne!(visited, b);
        assert_eq!(s.active(), 1, "the visit opens right after its origin");
        assert!(matches!(s.close_tab_at(s.active()), CloseOut::Landed));
        assert_eq!(s.tabs()[s.active()].id, a);
    }

    #[test]
    fn closing_the_last_tab_promotes_the_next_workspace_or_ends_the_session() {
        let mut s = Session::new(Tab::new(10, 4));
        s.parked = vec![workspace("next")];
        let next_id = s.parked[0].tabs[0].id;
        match s.close_tab_at(0) {
            CloseOut::Workspace(WorkspaceOut::Changed) => {},
            _ => panic!("a parked workspace takes the slot"),
        }
        assert_eq!(s.tabs().len(), 1);
        assert_eq!(s.tabs()[0].id, next_id);
        assert!(s.parked.is_empty());
        match s.close_tab_at(0) {
            CloseOut::Workspace(WorkspaceOut::Exited) => {},
            _ => panic!("the last workspace ends the session"),
        }
        assert!(s.tabs().is_empty());
    }

    #[test]
    fn the_rename_editor_targets_the_logical_workspace_and_sanitizes_the_name() {
        use winit::keyboard::{ModifiersState, NamedKey};
        let key = |named| crate::app::KeyIn {
            named,
            character: None,
            text: None,
            digit: None,
            keycap: None,
            physical: None,
            mods: ModifiersState::empty(),
        };
        let ch = |c: &'static str| crate::app::KeyIn {
            named: None,
            character: Some(c),
            text: Some(c),
            digit: None,
            keycap: None,
            physical: None,
            mods: ModifiersState::empty(),
        };
        let mut s = Session::new(Tab::new(10, 4));
        s.ws_name = "front".into();
        s.parked = vec![workspace("a"), workspace("b")];
        s.ws_idx = 1;
        // logical 2 is parked slot 1 (the one after the front)
        assert!(s.start_rename(2));
        assert_eq!(s.rename_text(2), Some("b"));
        assert_eq!(s.rename_text(1), None);
        let out = s.rename_key(&ch("x"));
        assert!(out.consumed && out.redraw);
        let out = s.rename_key(&ch("y"));
        assert!(out.consumed && out.redraw);
        assert_eq!(s.rename_text(2), Some("xy"));
        let out = s.rename_key(&key(Some(NamedKey::Enter)));
        assert!(out.consumed && out.redraw);
        assert_eq!(s.parked[1].name, "xy");
        assert_eq!(s.rename_text(2), None);

        // logical 0 is parked slot 0 (before the front)
        assert!(s.start_rename(0));
        assert_eq!(s.rename_text(0), Some("a"));
        let out = s.rename_key(&ch("\u{7}"));
        assert!(
            out.consumed && !out.redraw,
            "control is consumed, not redrawn"
        );
        assert_eq!(s.rename_text(0), Some("a"));
        let out = s.rename_key(&key(Some(NamedKey::Escape)));
        assert!(out.consumed && out.redraw);
        assert_eq!(s.parked[0].name, "a");

        // clearing the field drops the name (`B43`)
        assert!(s.start_rename(2));
        assert!(s.rename_key(&ch(" ")).consumed);
        assert!(s.rename_key(&key(Some(NamedKey::Enter))).redraw);
        assert_eq!(s.parked[1].name, "");
        assert!(!s.start_rename(3));
        assert!(!s.finish_rename(true));
    }

    #[test]
    fn a_modified_key_is_consumed_without_entering_the_rename_field() {
        use winit::keyboard::ModifiersState;
        let mut s = Session::new(Tab::new(10, 4));
        s.ws_name = "front".into();
        assert!(s.start_rename(0));
        let mut ctrl_c = crate::app::KeyIn {
            named: None,
            character: Some("c"),
            text: Some("c"),
            digit: None,
            keycap: None,
            physical: None,
            mods: ModifiersState::CONTROL,
        };
        let out = s.rename_key(&ctrl_c);
        assert!(out.consumed && !out.redraw && !out.closed);
        assert_eq!(s.rename_text(0), Some("front"));
        ctrl_c.mods = ModifiersState::SUPER;
        assert!(s.rename_key(&ctrl_c).consumed);
        assert_eq!(s.rename_text(0), Some("front"));
    }

    #[test]
    fn a_paste_enters_sanitized_and_obeys_the_card_limit() {
        use winit::keyboard::NamedKey;
        let mut s = Session::new(Tab::new(10, 4));
        s.ws_name = "front".into();
        assert!(s.start_rename(0));
        // a first paste that does not fit is refused whole, keeping the name
        assert!(s.rename_paste(&"x".repeat(50)));
        assert_eq!(s.rename_text(0), Some("front"));
        assert!(!s.rename_paste("\u{7}"));
        assert!(s.rename_paste("\u{7}ab\u{7}"));
        assert_eq!(s.rename_text(0), Some("ab"));
        // a paste that does not fit is refused whole, like one typed char
        assert!(s.rename_paste(&"x".repeat(50)));
        assert_eq!(s.rename_text(0), Some("ab"));
        assert!(s.rename_paste(&"x".repeat(38)));
        assert_eq!(s.rename_text(0).map(|t| t.chars().count()), Some(40));
        assert!(s.rename_paste("y"));
        assert_eq!(s.rename_text(0).map(|t| t.chars().count()), Some(40));
        let out = s.rename_key(&crate::app::KeyIn {
            named: Some(NamedKey::Enter),
            character: None,
            text: None,
            digit: None,
            keycap: None,
            physical: None,
            mods: winit::keyboard::ModifiersState::empty(),
        });
        assert!(out.consumed && out.redraw && out.closed);
        assert_eq!(s.ws_name.chars().count(), 40);
    }

    #[test]
    fn the_rename_follows_its_workspace_and_cancels_with_it() {
        let mut s = Session::new(Tab::new(10, 4));
        s.ws_name = "front".into();
        s.parked = vec![workspace("a"), workspace("b")];
        s.ws_idx = 1;
        // logical order: a, front, b; renaming b
        assert!(s.start_rename(2));
        assert_eq!(s.rename_text(2), Some("b"));
        // switching workspace keeps the logical indices and the rename
        s.select_workspace(0);
        assert_eq!(s.rename_text(2), Some("b"));
        // moving b to the first slot carries the rename with it
        assert!(s.move_workspace(2, 0));
        assert_eq!(s.rename_text(0), Some("b"));
        assert_eq!(s.rename_text(1), None);
        // closing the renamed workspace cancels the rename
        assert!(s.close_workspace(0).is_some());
        assert!(s.rename.is_none());
        assert_eq!(s.rename_text(0), None);

        // closing a workspace before the renamed one shifts its index down
        let mut s = Session::new(Tab::new(10, 4));
        s.ws_name = "front".into();
        s.parked = vec![workspace("a"), workspace("b")];
        s.ws_idx = 2;
        assert!(s.start_rename(2));
        assert_eq!(s.rename_text(2), Some("front"));
        assert!(s.close_workspace(0).is_some());
        assert_eq!(s.rename_text(1), Some("front"));
        assert_eq!(s.rename_text(2), None);
        assert!(s.finish_rename(true));
        assert_eq!(s.ws_name, "front");
    }

    #[test]
    fn the_layout_and_the_snapshots_follow_the_logical_order() {
        let mut s = Session::new(Tab::new(10, 4));
        s.ws_name = "front".into();
        s.tabs[0].term.feed(b"front-0");
        s.tabs.push(Tab::new(10, 4));
        s.tabs[1].term.feed(b"front-1");
        s.active = 1;
        let mut a = workspace("a");
        a.tabs[0].term.feed(b"a-0");
        let mut b = workspace("b");
        b.tabs[0].term.feed(b"b-0");
        b.tabs.push(Tab::new(10, 4));
        b.tabs[1].term.feed(b"b-1");
        s.parked = vec![a, b];
        s.ws_idx = 1;

        let layout = s.layout();
        let names: Vec<&str> = layout.workspaces.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, vec!["a", "front", "b"]);
        assert_eq!(layout.workspaces[1].cwds.len(), 2);
        assert_eq!(layout.ws, 1);
        assert_eq!(layout.tab, 1);

        let snaps = s.snapshots();
        let at: Vec<(usize, usize)> = snaps.iter().map(|(ws, tab, _)| (*ws, *tab)).collect();
        assert_eq!(at, vec![(0, 0), (1, 0), (1, 1), (2, 0), (2, 1)]);
        let bytes: Vec<Vec<u8>> = snaps.into_iter().map(|(_, _, b)| b).collect();
        assert_eq!(bytes[0], s.parked[0].tabs[0].term.snapshot());
        assert_eq!(bytes[1], s.tabs[0].term.snapshot());
        assert_eq!(bytes[2], s.tabs[1].term.snapshot());
        assert_eq!(bytes[3], s.parked[1].tabs[0].term.snapshot());
        assert_eq!(bytes[4], s.parked[1].tabs[1].term.snapshot());
    }

    #[test]
    fn a_feed_sets_the_clock_and_reports_the_effects_it_owes() {
        use tortty_core::term::ClipboardOp;
        let mut s = Session::new(Tab::new(20, 5));
        let (tx, rx) = std::sync::mpsc::channel();
        s.tabs[0].rx = Some(rx);
        tx.send(b"\x1b]52;c;Zm9v\x07\x1b[5mX".to_vec()).unwrap();
        s.boot = std::time::Instant::now()
            .checked_sub(Duration::from_millis(50))
            .unwrap();
        let out = s.drain_tab(0, Bell::None, 45, true, |_, _| None);
        assert!(s.tabs[0].term.now_ms >= 50);
        assert_eq!(s.tabs[0].term.shell_notify_secs, 45);
        assert_eq!(out.clipboard, Some(ClipboardOp::Clipboard("foo".into())));
        assert_eq!(out.blink_text, Some(true));
        assert!(out.refresh_title);
        assert!(out.theme.is_none());
        assert!(out.refused.is_none());
    }

    #[test]
    fn draining_parked_tabs_reports_the_same_signals_without_a_title() {
        use tortty_core::term::ClipboardOp;
        let mut s = Session::new(Tab::new(20, 5));
        s.parked = vec![workspace("parked")];
        let (tx, rx) = std::sync::mpsc::channel();
        s.parked[0].tabs[0].rx = Some(rx);
        tx.send(b"\x1b]2;parked\x07\x1b]52;c;Zm9v\x07\x1b[5mX".to_vec())
            .unwrap();
        s.boot = std::time::Instant::now()
            .checked_sub(Duration::from_millis(50))
            .unwrap();
        let outs = s.drain_parked(Bell::None, 12, true, |_, _| None);
        assert_eq!(outs.len(), 1);
        let out = &outs[0];
        assert_eq!(out.clipboard, Some(ClipboardOp::Clipboard("foo".into())));
        assert!(out.blink_text.is_none());
        assert!(!out.title);
        assert!(!out.refresh_title);
        assert!(s.parked[0].tabs[0].term.now_ms >= 50);
        assert_eq!(s.parked[0].tabs[0].osc_title, "");
    }

    #[test]
    fn a_closed_channel_is_eof() {
        let mut s = Session::new(Tab::new(20, 5));
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        s.tabs[0].rx = Some(rx);
        drop(tx);
        let out = s.drain_tab(0, Bell::None, 0, true, |_, _| None);
        assert!(s.eof);
        assert!(out.blink_text.is_none());
        assert!(out.clipboard.is_none());
    }

    #[test]
    fn a_session_without_live_children_has_children_gone() {
        let mut s = Session::new(Tab::new(10, 4));
        s.parked = vec![workspace("parked")];
        assert!(s.children_gone(), "no pty anywhere");
        let (tx, _rx) = std::sync::mpsc::channel();
        let wake: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(|| {});
        let dir = std::env::temp_dir();
        let pty = Pty::spawn(
            Some("exec sleep 30"),
            None,
            Some(dir.as_path()),
            80,
            24,
            (8.0, 16.0),
            tx,
            wake,
        )
        .expect("a pty with a child in it");
        s.tabs[0].pty = Some(pty);
        assert!(!s.children_gone(), "the live child is still there");
        s.hangup_all();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline && !s.children_gone() {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(s.children_gone(), "the hangup ends the child");
    }

    #[test]
    fn the_resize_reflows_every_front_tab_and_clears_the_view() {
        let mut s = Session::new(Tab::new(10, 4));
        s.tabs.push(Tab::new(10, 4));
        s.tabs[0].view_off = 3;
        s.tabs[1].view_off = 2;
        s.parked = vec![workspace("parked")];
        s.parked[0].tabs[0].view_off = 5;
        s.resize_tabs(20, 6, (10.0, 20.0));
        for t in s.tabs() {
            assert_eq!((t.term.cols, t.term.rows), (20, 6));
            assert_eq!(t.view_off, 0);
            assert_eq!(t.term.cell_size, (10, 20));
        }
        let parked = &s.parked[0].tabs[0];
        assert_eq!((parked.term.cols, parked.term.rows), (10, 4));
        assert_eq!(parked.view_off, 5);
        // same grid: only the cell size is refreshed, the view stays
        s.tabs[0].view_off = 4;
        s.resize_tabs(20, 6, (12.0, 24.0));
        assert_eq!(s.tabs[0].view_off, 4);
        assert_eq!(s.tabs[0].term.cell_size, (12, 24));
    }

    #[test]
    fn the_spawn_turn_is_consumed_once_and_the_restore_layout_waits() {
        use crate::state::Layout;
        let mut s = Session::new(Tab::new(10, 4));
        s.set_restore(Some(Layout {
            workspaces: Vec::new(),
            ws: 0,
            tab: 0,
        }));
        assert!(!s.spawned());
        assert!(s.restore.is_some(), "the layout waits for the spawn turn");
        s.mark_spawned();
        assert!(s.spawned());
        assert!(s.take_restore().is_some());
        assert!(s.take_restore().is_none());
        s.mark_spawned();
        assert!(s.spawned());

        s.restore_name("first".into());
        assert_eq!(s.ws_name, "first");
        s.restore_park_and_open(10, 4, 99);
        assert_eq!(s.parked.len(), 1);
        assert_eq!(s.tabs.len(), 1);
        assert_eq!(s.active, 0);
        assert_eq!(s.tabs[0].term.scrollback_limit, 99);
        assert_eq!(s.ws_idx, 1);
        s.restore_push_tab(10, 4, 77);
        assert_eq!(s.tabs.len(), 2);
        assert_eq!(s.tabs[1].term.scrollback_limit, 77);
        s.restore_set_active(1);
        assert_eq!(s.active, 1);
        s.restore_set_ws_idx(2);
        assert_eq!(s.ws_idx, 2);
    }

    #[test]
    fn the_layout_and_the_snapshots_are_read_through_the_workspace_views() {
        let mut s = Session::new(Tab::new(10, 4));
        s.ws_name = "front".into();
        s.tabs.push(Tab::new(10, 4));
        s.active = 1;
        s.parked = vec![workspace("a"), workspace("b")];
        s.parked[1].tabs.push(Tab::new(10, 4));
        s.ws_idx = 1;
        let views: Vec<(String, usize, usize)> = s
            .workspaces()
            .map(|w| (w.name.to_string(), w.active, w.tabs.len()))
            .collect();
        assert_eq!(
            views,
            vec![
                ("a".to_string(), 0, 1),
                ("front".to_string(), 1, 2),
                ("b".to_string(), 0, 2),
            ]
        );
        for (i, (name, active, len)) in views.into_iter().enumerate() {
            let w = s.workspace(i).expect("workspace in the logical range");
            assert_eq!(
                (w.name, w.active, w.tabs.len()),
                (name.as_str(), active, len)
            );
        }
        assert!(s.workspace(3).is_none());
        assert_eq!(s.iter_all().count(), 5);
        let layout = s.layout();
        assert_eq!(layout.workspaces.len(), 3);
        assert_eq!(layout.ws, 1);
        assert_eq!(layout.tab, 1);
        assert_eq!(s.snapshots().len(), 5);
    }

    #[test]
    fn a_failed_sample_keeps_the_last_known_cwd() {
        let mut t = Tab::new(10, 4);
        let dir = std::env::temp_dir();
        t.cwd_known = Some(dir.clone());
        // no pty and no OSC 7: the sample fails, the cache survives
        assert_eq!(t.sample_cwd(), Some(dir.clone()));
        assert_eq!(t.cwd(), Some(dir.as_path()));
        assert!(t.cwd_sampled.is_some(), "a failed attempt is stamped");
    }

    #[test]
    fn a_successful_sample_replaces_the_cached_cwd() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let wake: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(|| {});
        let dir = std::env::temp_dir();
        let pty = Pty::spawn(
            Some("exec sleep 30"),
            None,
            Some(dir.as_path()),
            80,
            24,
            (8.0, 16.0),
            tx,
            wake,
        )
        .expect("a pty with a child in it");
        let mut t = Tab::new(80, 24);
        t.pty = Some(pty);
        t.cwd_known = Some(std::path::PathBuf::from("/nonexistent-old"));
        let sampled = t.sample_cwd();
        // the child leaves with the test, even if an assertion below fails
        if let Some(mut p) = t.pty.take() {
            p.hangup();
        }
        assert_eq!(sampled, Some(dir.clone()));
        assert_eq!(t.cwd(), Some(dir.as_path()));
    }

    #[test]
    fn the_layout_keeps_the_cached_cwd_when_the_sample_fails() {
        let mut s = Session::new(Tab::new(10, 4));
        let dir = std::env::temp_dir();
        let as_string = Some(dir.display().to_string());
        // both tabs are dead (no pty): the sample fails and the layout falls
        // back to the last cwd the cache knew, instead of null
        s.tabs[0].cwd_known = Some(dir.clone());
        s.parked = vec![workspace("parked")];
        s.parked[0].tabs[0].cwd_known = Some(dir.clone());
        let layout = s.layout();
        assert_eq!(layout.workspaces[0].cwds, vec![as_string.clone()]);
        assert_eq!(layout.workspaces[1].cwds, vec![as_string]);
    }

    #[test]
    fn a_saved_cwd_that_is_no_longer_a_directory_is_dropped_at_restore() {
        let dir = std::env::temp_dir();
        assert_eq!(
            restore_cwd(Some(dir.to_str().expect("temp dir is UTF-8"))),
            Some(dir)
        );
        assert_eq!(restore_cwd(Some("/nope/nope/nope")), None);
        assert_eq!(restore_cwd(None), None);
    }

    #[test]
    fn only_the_visible_tabs_are_sampled() {
        let mut s = Session::new(Tab::new(10, 4));
        s.tabs.push(Tab::new(10, 4));
        s.parked = vec![workspace("parked")];
        s.parked[0].tabs.push(Tab::new(10, 4));
        assert!(
            !s.sample_visible_cwd(true),
            "no title changed without a cwd"
        );
        assert!(
            s.tabs.iter().all(|t| t.cwd_sampled.is_some()),
            "every tab of the front workspace is sampled"
        );
        assert!(
            s.parked[0].tabs[0].cwd_sampled.is_some(),
            "the active tab of the parked workspace is sampled"
        );
        assert!(
            s.parked[0].tabs[1].cwd_sampled.is_none(),
            "the parked workspace's inactive tab is not sampled"
        );
    }
}
