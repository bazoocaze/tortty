//! The winit event handler for [`App`]: window creation, input, timers and exit.

use std::sync::Arc;
use std::time::Duration;

use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::window::{Window, WindowId};

use crate::debugsock::DebugServer;
use crate::glyph::Fonts;
use crate::log;
use crate::platform;
use crate::prof;
use crate::render::Renderer;
use crate::session::{Mark, FLASH_DUR};
use crate::view::Severity;

use super::{debug_read_only, notice_config, App, UserEvent, BLINK_MS};

impl App {
    /// `TASK-12`: samples the cwd cache of the visible tabs (front workspace's
    /// tabs plus the active tab of every parked workspace). Only a changed
    /// title asks for a frame; answers the next wake deadline.
    fn cwd_tick(&mut self, now: std::time::Instant) -> Option<std::time::Instant> {
        if self.session.sample_visible_cwd(false) {
            self.sync_title();
            self.ask_frame();
        }
        self.session.next_cwd_due(now)
    }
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
                    .session
                    .try_active_tab()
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
                // hover has no meaning with the pointer gone, but a held button
                // keeps its drag: the window system still delivers motion and
                // release outside; only a leave with no gesture drops state
                let frame = self.chrome.pointer_left();
                if self.pointer_held() {
                    self.update_divider_cursor();
                } else {
                    self.drop_pointer_state();
                }
                if frame {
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
                    self.drop_pointer_state();
                }
                // the window came back with a tab on screen: the mark that was
                // waiting for the user starts its 800 ms now, not when the
                // notification arrived — otherwise it would be gone before they
                // looked
                if focused {
                    // the window came back: the visible tabs ask `/proc` now so
                    // a `cd` done while we were away is on the label
                    self.session.sample_visible_cwd(true);
                    self.sync_title();
                    let now = std::time::Instant::now();
                    let active = self.session.active_tab_mut();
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
                if self.session.active_tab().term.focus_report {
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
        if self.chrome.expire_toast() {
            self.ask_frame();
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
        // `TASK-12`: the visible tabs ask `/proc` for their cwd at a low rate;
        // a changed title asks for one frame, an unchanged tick draws nothing
        if let Some(t) = self.cwd_tick(now) {
            when = when.min(t);
        }

        // the mark's echo dying (I13): wake up when the first label goes dark,
        // redraw once to remove it, and re-arm for the next one
        if let Some(q) = self.tick_marks() {
            when = when.min(q);
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(when));

        // a tab whose shell died closes by itself; the last one closes the
        // workspace, and only the last workspace closes the app (I20). Here was
        // the `M-W`: the shortcut `tabs.len() == 1 → exit` skipped
        // `drop_empty_workspace`, so a `Ctrl+D`/`exit` in the visible tab killed
        // the whole app even with another workspace parked. The death of the
        // child has to enter the **same** path as
        // `close_tab_at`.
        if let Some(morta) = self.session.exited_tab() {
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
        let layout = self.session.layout();
        self.last_words();
        self.save_geometry(layout);
        if prof::enabled() || self.opts.prof {
            let summary = prof::summary();
            eprintln!("prof: {summary}");
            log::line(log::Level::Info, "prof", &summary);
        }
        // the tab may be gone already: closing the app by the shell exiting is
        // exactly that case (B38)
        if let Some(pty) = self
            .session
            .try_active_tab_mut()
            .and_then(|t| t.pty.as_mut())
        {
            pty.kill();
        }
        // the viewers' temps die with their tabs — on exit, with the app
        // (B81): the pty children were killed above, nobody reads them now
        for t in self.session.tabs_mut() {
            if let Some(path) = t.temp.take() {
                let _ = std::fs::remove_file(path);
            }
        }
        self.debug = None;
    }
}
