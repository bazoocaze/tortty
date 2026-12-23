//! Pointer: mouse motion, buttons, wheel and selection reporting.
//!
//! The event loop hands window events here; what the child asked for
//! (`?1000/1002/1003`), the chrome and the local selection decide who owns the
//! gesture.

use tortty_core::Span;
use winit::event::{ElementState, MouseScrollDelta};
use winit::keyboard::{ModifiersState, NamedKey};

use crate::chrome_state::PressOwner;
use crate::session::Tab;

use super::{escapes_child, App};

/// Index of `App::child_wheel_pair`: vertical is 0, horizontal is 1.
fn wheel_axis(vertical: bool) -> usize {
    usize::from(!vertical)
}

/// What a mouse release does once its press is classified.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ReleaseAction {
    /// Report the release to the child.
    Child,
    /// The child held this press but turned reporting off: clean up only.
    DiscardChild,
    /// The press belonged to the app/chrome: end drags, never report.
    Ours,
    /// Local selection/chrome drag, or the mode-0 local path.
    Local,
    /// No press and no local gesture while the child reports: orphan release.
    Ignore,
}

fn release_action(owner: Option<PressOwner>, mode: u8, local: bool) -> ReleaseAction {
    match owner {
        Some(PressOwner::Child) if mode != 0 => ReleaseAction::Child,
        Some(PressOwner::Child) => ReleaseAction::DiscardChild,
        Some(PressOwner::Ours) => ReleaseAction::Ours,
        None if local || mode == 0 => ReleaseAction::Local,
        None => ReleaseAction::Ignore,
    }
}

impl App {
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
            let t = &self.session.active_tab().term;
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

    /// Motion: only matters to the app when it asked for `?1002`/`?1003`.
    pub(super) fn on_cursor_moved(&mut self, x: f64, y: f64) {
        self.cursor_px = (x, y);
        // the chrome reacts to motion alone now (an inactive tab or card tints
        // under the pointer): re-answer what the pointer stands on, and a
        // *changed* answer asks for the frame — motion itself never redraws
        let now = self.chrome_hit();
        if self.chrome.set_hover(now) {
            self.ask_frame();
        }
        self.update_divider_cursor();
        // the open menu's lit row follows the pointer (`B82`): the row under it,
        // nothing while it stands on the box's gutter or on a row that cannot be
        // used, and whatever the arrows picked when it is outside the box
        let in_box = matches!(now, crate::chrome::Hit::Menu) && self.menu_holds_pointer();
        if self.chrome.hover_menu(now, in_box) {
            self.ask_frame();
        }
        // the divider owns the motion while it is being dragged (`B101`)
        if self.chrome.divider_dragging() {
            self.divider_drag_to(x);
            return;
        }
        // the scrollbar owns the motion while it is being dragged
        if self.chrome.scroll_dragging() {
            self.scroll_to_y(y);
            return;
        }
        // a drag on the sidebar reorders the workspaces (`B49`), on the bar the
        // tabs (I10), and on the grid it is selection
        if self.chrome.card_pressing() {
            self.card_drag(x, y);
            return;
        }
        if self.chrome.bar_pressing() {
            self.bar_drag();
            return;
        }
        // Alt+drag is a local selection (a block) even when the child asked
        // for the mouse: the press decided the gesture (`select_input` set
        // `press` and `dragging`, which only it does), the motion only
        // extends it.
        if self.session.active_tab().term.mouse_mode == 0 || self.session.active_tab().dragging {
            self.drag_select(x, y);
            return;
        }
        let mode = self.session.active_tab().term.mouse_mode;
        let held = self.chrome.held_child();
        if let Some(b) = crate::mouse::motion_button(mode, held) {
            self.report_mouse(b, true, true);
        }
    }

    /// Button press/release. With `?1000/1002/1003` the event goes to the
    /// child; without them the mouse is ours (selection/copy).
    pub(super) fn on_mouse_input(
        &mut self,
        state: ElementState,
        button: winit::event::MouseButton,
    ) {
        let Some(btn) = crate::mouse::from_winit(button) else {
            return;
        };
        if state == ElementState::Released {
            self.mouse_released(button, btn);
            return;
        }

        self.blink_reset();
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
            match hit {
                crate::chrome::Hit::MenuRow(i) => self.menu_action(i),
                _ => self.close_menu(),
            }
            self.chrome.record_press(btn, PressOwner::Ours);
            return;
        }
        // the notice is over the chrome and the grid and under the menu: any
        // button dismisses it and nothing behind it hears the press
        if hit == crate::chrome::Hit::Toast {
            if self.chrome.drop_toast() {
                self.ask_frame();
            }
            self.chrome.record_press(btn, PressOwner::Ours);
            return;
        }
        // a context menu: right button. Which one, and whether the press is even
        // ours, is the pointer's business (`open_menu`): over the grid the child
        // may have asked for the mouse, over the sidebar and the bar it never did
        if btn == crate::mouse::RIGHT && self.open_menu(hit) {
            self.chrome.record_press(btn, PressOwner::Ours);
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
        if btn == crate::mouse::LEFT && escape && !self.chrome.has_held_child() {
            self.select_input(state, button, hit);
            return;
        }
        if btn == crate::mouse::MIDDLE && escape && !self.chrome.has_held_child() {
            self.select_input(state, button, hit);
            self.chrome.record_press(btn, PressOwner::Ours);
            return;
        }
        if self.session.active_tab().term.mouse_mode == 0 {
            self.select_input(state, button, hit);
            return;
        }
        // a click on a workspace card or on a tab does not go to the child
        // either: it is chrome, and it behaves exactly as it does without the
        // mouse reported (`mc` is where the missing rename showed up). The
        // scrollbar is the one exception: with the child reporting the mouse the
        // last column is its own, so the strip is not claimed here.
        match hit {
            crate::chrome::Hit::Card(i) => {
                self.press_card(i, btn);
                self.chrome.record_press(btn, PressOwner::Ours);
                return;
            },
            crate::chrome::Hit::Tab(i) => {
                self.press_tab(i, btn);
                self.chrome.record_press(btn, PressOwner::Ours);
                return;
            },
            crate::chrome::Hit::Divider => {
                if btn == crate::mouse::LEFT {
                    self.chrome.start_divider_drag(btn);
                } else {
                    self.chrome.clear_divider_drag_for(btn);
                }
                self.chrome.record_press(btn, PressOwner::Ours);
                self.update_divider_cursor();
                return;
            },
            _ => {},
        }
        // F19: the app draws live; a click on the history only makes sense
        // after going back to it
        self.session.active_tab_mut().view_off = 0;
        self.chrome.record_press(btn, PressOwner::Child);
        self.report_mouse(btn, true, false);
        if let Some(w) = self.window.as_ref() {
            w.request_redraw();
        }
    }

    /// A press on a sidebar card: switches workspace (`I9`), and the second
    /// press on the same card inside 400 ms opens the rename (`I8`). One copy,
    /// used by both mouse paths — the card is chrome and does not go silent
    /// because the child asked for the mouse (`?1000/1002/1003`).
    fn press_card(&mut self, i: usize, button: u8) {
        if self
            .chrome
            .press_card(i, self.cursor_px, std::time::Instant::now(), button)
        {
            self.start_rename(i);
        } else {
            self.select_workspace(i);
        }
    }

    /// A press on the tab bar: switches tab (it does not select text) and keeps
    /// the press for the reorder drag (`I10`). Same rule as `press_card`.
    fn press_tab(&mut self, i: usize, button: u8) {
        self.chrome.press_tab(i, self.cursor_px.0, button);
        self.select_tab(i);
        self.session.active_tab_mut().dragging = false;
        self.session.active_tab_mut().press = None;
        self.redraw();
    }

    /// Ends only the chrome drags owned by `button`.
    fn release_chrome_drags_for(&mut self, button: u8) {
        self.chrome.release_drags_for(button);
        self.update_divider_cursor();
    }

    /// Classifies a button release by the press registered for it, falling
    /// back to a local gesture or the mode-0 path.
    fn mouse_released(&mut self, button: winit::event::MouseButton, btn: u8) {
        let owner = self.chrome.release_press(btn);
        let mode = self.session.active_tab().term.mouse_mode;
        let local = self.local_gesture_active();
        let action = release_action(owner, mode, local);
        if owner.is_none()
            && matches!(
                self.chrome_hit(),
                crate::chrome::Hit::Menu | crate::chrome::Hit::MenuRow(_)
            )
        {
            return;
        }
        match action {
            ReleaseAction::Child => self.report_mouse(btn, false, false),
            ReleaseAction::DiscardChild | ReleaseAction::Ignore => return,
            ReleaseAction::Ours => {
                self.release_chrome_drags_for(btn);
                if let Some(w) = self.window.as_ref() {
                    w.request_redraw();
                }
                return;
            },
            ReleaseAction::Local => {
                if btn == crate::mouse::LEFT {
                    let hit = self.chrome_hit();
                    self.select_input(ElementState::Released, button, hit);
                } else {
                    self.release_chrome_drags_for(btn);
                    if let Some(w) = self.window.as_ref() {
                        w.request_redraw();
                    }
                }
                return;
            },
        }
        if let Some(w) = self.window.as_ref() {
            w.request_redraw();
        }
    }

    /// Whether the app has a local selection or chrome drag in progress.
    fn local_gesture_active(&self) -> bool {
        self.session
            .try_active_tab()
            .is_some_and(|t| t.dragging || t.press.is_some())
            || self.chrome.card_pressing()
            || self.chrome.bar_pressing()
            || self.chrome.scroll_dragging()
            || self.chrome.divider_dragging()
    }

    /// Ends every pointer gesture after focus or pointer loss: reports one
    /// release for each button the child holds (when reporting is on), then
    /// clears the press registry, chrome drags and the local selection drag.
    pub(super) fn drop_pointer_state(&mut self) {
        let lost = self.chrome.drain_holds();
        let reporting = self
            .session
            .try_active_tab()
            .is_some_and(|t| t.term.mouse_mode != 0);
        if reporting {
            for b in lost {
                self.report_mouse(b, false, false);
            }
        }
        self.release_chrome_drags();
        if let Some(t) = self.session.try_active_tab_mut() {
            t.dragging = false;
            t.press = None;
        }
    }

    /// Wheel: the child's when it asked for mouse and we are live; otherwise it
    /// is history rolling (the wheel reading history is still ours).
    #[allow(clippy::too_many_lines)] // the wheel regions stay together
    pub(super) fn on_wheel(&mut self, delta: MouseScrollDelta) {
        // the wheel on the sidebar walks the card list (`B42`): a workspace past
        // the bottom of the window has no other way in with the mouse
        if self.in_sidebar(self.cursor_px.0, self.cursor_px.1) {
            let ch = self.renderer.as_ref().map_or(19.0, |r| r.fonts.ch);
            let lines = match delta {
                MouseScrollDelta::LineDelta(_, y) => y,
                MouseScrollDelta::PixelDelta(p) => p.y as f32 / ch,
            };
            let n = self.chrome.card_notches(lines);
            if n == 0 {
                return;
            }
            // up (positive) goes back one card, like the history above
            let (ws, vis) = (self.session.ws_count(), self.cards_visible());
            if self.chrome.scroll_cards(-i64::from(n), ws, vis) {
                self.redraw();
            }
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
            let n = self.chrome.bar_notches(lines);
            if n == 0 {
                return;
            }
            // up (positive) goes to the previous tab, one notch at a time
            let len = self.session.tabs().len() as i64;
            let at = (self.session.active() as i64 - i64::from(n)).rem_euclid(len);
            self.select_tab(at as usize);
            return;
        }
        if self.session.active_tab().term.mouse_mode != 0
            && self.session.active_tab_mut().view_off == 0
        {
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
        if !self.copy_mode.active() && self.session.active_tab().term.in_alt_screen() {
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
            let t = self.session.active_tab_mut();
            t.scroll_frac += crate::mouse::scroll_lines(&mut self.scroll_pair, vy);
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
        self.session.active_tab_mut().scroll_frac +=
            crate::mouse::scroll_lines(&mut self.scroll_pair, travel);
        let n = self.session.active_tab().scroll_frac.trunc();
        self.session.active_tab_mut().scroll_frac -= n;
        if n != 0.0 {
            // wheel up (positive delta) goes into the history
            self.scroll_view(n as i64);
        }
    }

    /// How many wheel notches this event is worth for a mouse-reporting child,
    /// in the event's own direction.
    ///
    /// A detent is one notch (the press/release pair deduplicated); a touchpad
    /// fraction is carried in `Tab::child_frac` until it completes a detent of
    /// travel (`B40`).
    fn child_wheel(&mut self, lines: f32, vertical: bool) -> i32 {
        let Tab { child_frac, .. } = self.session.active_tab_mut();
        let frac = if vertical {
            &mut child_frac.0
        } else {
            &mut child_frac.1
        };
        let axis = wheel_axis(vertical);
        crate::mouse::wheel_notches(frac, &mut self.child_wheel_pair[axis], lines).abs()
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
                        self.press_card(i, crate::mouse::LEFT);
                        return;
                    },
                    Hit::Tab(i) => {
                        self.press_tab(i, crate::mouse::LEFT);
                        return;
                    },
                    // a press on the scrollbar drags the view, not the text
                    Hit::Scrollbar => {
                        self.chrome.start_scroll_drag(crate::mouse::LEFT);
                        self.scroll_to_y(self.cursor_px.1);
                        return;
                    },
                    // `B101`: a press on the divider resizes the sidebar
                    Hit::Divider => {
                        self.chrome.start_divider_drag(crate::mouse::LEFT);
                        self.update_divider_cursor();
                        return;
                    },
                    _ => {},
                }
                self.chrome.clear_bar_press();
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
                let t = self.session.active_tab_mut();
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
            (ElementState::Released, Left) => self.select_released(),
            (ElementState::Pressed, Middle) => {
                // middle button on the CARD closes the workspace (I9); on the TAB
                // it closes the tab; on the grid it pastes PRIMARY
                match hit {
                    Hit::Card(i) => {
                        self.close_workspace(i);
                        return;
                    },
                    Hit::Tab(i) => {
                        self.chrome.clear_bar_press();
                        self.close_tab_at(i);
                        return;
                    },
                    // `B101`: the divider has no middle-click action
                    Hit::Divider => return,
                    _ => {},
                }
                // pasting talks to the app, so the view goes back to live
                self.session.active_tab_mut().view_off = 0;
                if let Some(txt) = self.clip.primary_text() {
                    self.write_paste(&txt);
                }
            },
            _ => {},
        }
    }

    /// Release of a local selection: ends the drag and copies the span, unless
    /// the drag was already ended by a focus/pointer loss.
    fn select_released(&mut self) {
        // releasing on the bar ends the reorder drag (I10), and on the sidebar
        // the workspace one (`B49`)
        self.release_chrome_drags_for(crate::mouse::LEFT);
        let dragged = self.session.active_tab().dragging;
        self.session.active_tab_mut().dragging = false;
        self.session.active_tab_mut().press = None;
        if !dragged {
            self.redraw();
            return;
        }
        if self.session.active_tab().sel.is_some_and(|s| s.a != s.b) {
            // PRIMARY is the X11 convention (the middle button pastes from
            // there). The CLIPBOARD only enters if `copy_on_select` says so:
            // for an app that only looks at the CLIPBOARD it is convenience,
            // but stepping on it on every drag gets in the way more than it
            // helps.
            if let Some(txt) = self.selection_text() {
                let mut wrote = self.clip.set_primary(&txt);
                if self.opts.cfg.copy_on_select {
                    wrote = self.clip.set(&txt);
                }
                Self::clip_unasked(wrote);
            }
        } else {
            self.session.active_tab_mut().sel = None;
        }
        self.redraw();
    }

    /// Drag: the selection only starts after 3 px (shaking the mouse with the
    /// button held must not paint a cell in reverse).
    fn drag_select(&mut self, x: f64, y: f64) {
        let Some((anchor, (px, py))) = self.session.active_tab().press else {
            return;
        };
        if !self.session.active_tab().dragging || ((x - px).abs() <= 3.0 && (y - py).abs() <= 3.0) {
            return;
        }
        let (col, row) = self.cell_at(x, y);
        let other =
            self.session
                .active_tab()
                .term
                .anchor_at(self.session.active_tab().view_off, row, col);
        let new = if self.session.active_tab().sel_block {
            Span::block(anchor, other)
        } else {
            Span::new(anchor, other)
        };
        if self.session.active_tab().sel != Some(new) {
            self.session.active_tab_mut().sel = Some(new);
            // motion path: a frame is asked for, not drawn (B4, the wheel's trap)
            self.ask_frame();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_pair_axis_is_vertical_zero_horizontal_one() {
        assert_eq!(wheel_axis(true), 0);
        assert_eq!(wheel_axis(false), 1);
        assert_ne!(wheel_axis(true), wheel_axis(false));
    }

    #[test]
    fn release_dispatch_pairs_each_press_with_its_owner_and_current_mode() {
        use PressOwner::{Child, Ours};
        // a Child press reports its release while the child reports
        assert_eq!(release_action(Some(Child), 2, false), ReleaseAction::Child);
        assert_eq!(release_action(Some(Child), 3, false), ReleaseAction::Child);
        // D5: the child turned reporting off before release: clean up, no report
        assert_eq!(
            release_action(Some(Child), 0, false),
            ReleaseAction::DiscardChild
        );
        // an Ours press never reports and does not depend on mode
        assert_eq!(release_action(Some(Ours), 2, true), ReleaseAction::Ours);
        assert_eq!(release_action(Some(Ours), 0, true), ReleaseAction::Ours);
        // a release without a record is an orphan while the child reports...
        assert_eq!(release_action(None, 2, false), ReleaseAction::Ignore);
        // ...but a local gesture (escape drag, or a mode-0 press whose mode
        // changed before the release) still ends locally
        assert_eq!(release_action(None, 2, true), ReleaseAction::Local);
        assert_eq!(release_action(None, 0, false), ReleaseAction::Local);
    }
}
