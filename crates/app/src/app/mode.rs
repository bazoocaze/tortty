//! Keyboard modes: the stack of persistent local keyboard owners and the App
//! transitions that push and pop its layers. The components own their state
//! (`CopyMode`, `SearchMode`, `Session::rename`); this module owns the order
//! and the actions that open, close or toggle a mode.

use tortty_core::search::Hit;

use crate::search_mode::LastSearch;
use crate::view::Severity;

use super::{App, KeyIn};

/// A mode layer on the stack; `Terminal` is the absence of a layer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Layer {
    Copy,
    Search,
    Edit,
}

/// Who receives the key now (the top of the stack, or `Terminal` when empty).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Terminal,
    Copy,
    Search,
    Edit,
}

impl Mode {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Mode::Terminal => "terminal",
            Mode::Copy => "copy",
            Mode::Search => "search",
            Mode::Edit => "edit",
        }
    }
}

/// The mode stack (`Terminal` is empty). `push` never duplicates a layer;
/// `remove` takes it from anywhere, which is what closing a layer below
/// another or changing tab/workspace needs.
pub(crate) struct Modes {
    stack: Vec<Layer>,
}

impl Modes {
    pub(crate) fn new() -> Modes {
        Modes { stack: Vec::new() }
    }

    pub(crate) fn current(&self) -> Mode {
        match self.stack.last() {
            None => Mode::Terminal,
            Some(Layer::Copy) => Mode::Copy,
            Some(Layer::Search) => Mode::Search,
            Some(Layer::Edit) => Mode::Edit,
        }
    }

    pub(crate) fn push(&mut self, layer: Layer) {
        if !self.contains(layer) {
            self.stack.push(layer);
        }
    }

    pub(crate) fn remove(&mut self, layer: Layer) -> bool {
        let Some(i) = self.stack.iter().position(|l| *l == layer) else {
            return false;
        };
        self.stack.remove(i);
        true
    }

    pub(crate) fn contains(&self, layer: Layer) -> bool {
        self.stack.contains(&layer)
    }
}

impl App {
    /// Starts renaming workspace `i`. A rename already open owns the mode
    /// layer: mode-entry actions are ignored over `Edit`.
    pub(super) fn start_rename(&mut self, i: usize) {
        if self.modes.current() == Mode::Edit {
            return;
        }
        if self.session.start_rename(i) {
            self.modes.push(Layer::Edit);
            self.redraw();
        }
    }

    /// Keyboard during the rename: the mode owns every key; `Enter`/`Esc`
    /// close the field and pop `Edit`. A stale `Edit` layer (no field) pops
    /// itself here too.
    pub(super) fn rename_key(&mut self, k: &KeyIn<'_>) {
        let out = self.session.rename_key(k);
        if out.closed || !out.consumed {
            self.modes.remove(Layer::Edit);
        }
        if out.redraw {
            self.redraw();
        }
    }

    /// Opens the search bar over the current mode (`M-D`): `push(Search)` and
    /// `SearchMode::enter` together. Ignored over `Edit`.
    pub(super) fn open_search(&mut self) {
        if self.modes.current() == Mode::Edit {
            return;
        }
        self.modes.push(Layer::Search);
        let t = self.session.active_tab();
        if let Some(off) = self.search_mode.enter(&t.term) {
            self.session.active_tab_mut().view_off = off;
        }
        self.redraw();
    }

    /// Closes the bar and its layer without saving the query (`Esc` uses the
    /// `SearchMode::key` path; this is tab/workspace change and teardown).
    pub(super) fn close_search(&mut self) {
        self.search_mode.exit();
        self.modes.remove(Layer::Search);
        self.redraw();
    }

    /// Keyboard of the `Search` top: every key is consumed; `Esc`/empty
    /// backspace close the bar and pop `Search`, leaving the layer below
    /// (`Copy`) receiving keys again.
    pub(super) fn search_key(&mut self, k: &KeyIn<'_>) {
        let in_copy = self.modes.contains(Layer::Copy);
        let out = {
            let t = self.session.active_tab_mut();
            self.search_mode.key(k, t, in_copy)
        };
        if !self.search_mode.active() {
            self.modes.remove(Layer::Search);
        }
        if let Some(off) = out.view_off {
            self.session.active_tab_mut().view_off = off;
        }
        if let Some(hit) = out.landed {
            self.search_landed(hit);
        }
        if out.redraw {
            self.redraw();
        }
    }

    /// The tail of `Enter`: in copy-mode the cursor joins the hit.
    fn search_landed(&mut self, hit: Hit) {
        if !self.modes.contains(Layer::Copy) {
            return;
        }
        let gen = self.session.active_tab().term.abs_gen;
        self.copy_mode.landed(gen, Some(hit));
        self.copy_show();
    }

    /// `B76`: the chord toggles. Over `Edit` it is ignored; with `Copy` in the
    /// stack it exits (a `Search` above it stays); with `Search` in the stack
    /// the bar closes, its non-empty query goes to `Tab.last_search`, and the
    /// `Copy` layer is entered on top.
    pub(super) fn enter_copy_mode(&mut self) {
        if self.modes.current() == Mode::Edit {
            return;
        }
        if self.modes.contains(Layer::Copy) {
            self.copy_exit();
            return;
        }
        if self.modes.contains(Layer::Search) {
            if let Some(s) = self.search_mode.exit() {
                if !s.query.is_empty() {
                    let gen = self.session.active_tab().term.abs_gen;
                    self.session.active_tab_mut().last_search = Some(LastSearch { gen, search: s });
                }
            }
            self.modes.remove(Layer::Search);
        }
        self.modes.push(Layer::Copy);
        let t = &self.session.active_tab();
        self.copy_mode.enter(&t.term, t.view_off);
        // the mouse selection and the mode's do not mix: the mode owns `sel`
        self.session.active_tab_mut().sel = None;
        self.copy_show();
        // the mode takes the keyboard away from the child, and the toast is how
        // the owner knows the keys are no longer going where they were
        self.toast("Copy mode", "", Severity::Info);
    }

    /// Leaves the copy-mode layer (tab/workspace change, or the mode's own
    /// exit); `copy_left` clears what it drew when it was active.
    pub(super) fn copy_exit(&mut self) {
        self.modes.remove(Layer::Copy);
        if self.copy_mode.exit() {
            self.copy_left();
        }
    }

    /// Keyboard of the `Copy` top: every key is consumed; `q`/`Esc`/`y` pop
    /// the layer, `/` opens the search over it.
    pub(super) fn copy_mode_key(&mut self, k: &KeyIn<'_>) {
        let out = {
            let t = self.session.active_tab_mut();
            self.copy_mode.key(k, t)
        };
        if let Some(off) = out.view_off {
            self.session.active_tab_mut().view_off = off;
        }
        if let Some(txt) = out.yank {
            if !txt.is_empty() {
                self.copy_asked(&txt, "Copy");
            }
        }
        if out.exit {
            self.modes.remove(Layer::Copy);
            self.copy_left();
        } else if out.show {
            self.copy_show();
        }
        if out.open_search {
            self.open_search();
        }
    }

    /// A workspace gone can cancel the rename (`Session` drops it when its
    /// target closes); the layer must not stay on top of an empty field.
    pub(super) fn sync_edit_layer(&mut self) {
        if !self.session.renaming() {
            self.modes.remove(Layer::Edit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Layer, Mode, Modes};

    #[test]
    fn an_empty_stack_is_terminal() {
        let m = Modes::new();
        assert_eq!(m.current(), Mode::Terminal);
        assert_eq!(m.current().name(), "terminal");
        assert!(!m.contains(Layer::Copy));
    }

    #[test]
    fn push_does_not_duplicate_and_current_is_the_top() {
        let mut m = Modes::new();
        m.push(Layer::Copy);
        m.push(Layer::Search);
        assert_eq!(m.current(), Mode::Search);
        assert_eq!(m.current().name(), "search");
        assert!(m.contains(Layer::Copy));
        m.push(Layer::Search);
        assert_eq!(m.current(), Mode::Search);
        assert!(m.remove(Layer::Search));
        assert_eq!(m.current(), Mode::Copy);
        assert!(!m.contains(Layer::Search));
        assert_eq!(m.current().name(), "copy");
        assert!(m.remove(Layer::Copy));
        assert_eq!(m.current(), Mode::Terminal);
        assert!(!m.remove(Layer::Copy));
    }

    #[test]
    fn remove_takes_a_middle_layer_leaving_the_top() {
        let mut m = Modes::new();
        m.push(Layer::Copy);
        m.push(Layer::Search);
        m.push(Layer::Edit);
        assert_eq!(m.current(), Mode::Edit);
        assert!(m.remove(Layer::Search));
        assert_eq!(m.current(), Mode::Edit);
        assert!(!m.contains(Layer::Search));
        assert!(m.contains(Layer::Copy));
        assert!(m.remove(Layer::Copy));
        assert_eq!(m.current(), Mode::Edit);
        assert!(m.remove(Layer::Edit));
        assert_eq!(m.current(), Mode::Terminal);
    }

    #[test]
    fn every_layer_has_a_debug_name() {
        let mut m = Modes::new();
        for (layer, name) in [
            (Layer::Edit, "edit"),
            (Layer::Search, "search"),
            (Layer::Copy, "copy"),
        ] {
            m.push(layer);
            assert_eq!(m.current().name(), name);
        }
    }
}
