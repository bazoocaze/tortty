//! The copy-mode (`B76`): the state of the modal keyboard selection — the
//! cursor, the anchor, the whole-line shape and the search `n`/`N` walk.

use tortty_core::search::{Hit, Search};
use tortty_core::{Anchor, Span, Term};
use winit::keyboard::NamedKey;

use crate::app::KeyIn;
use crate::search_session::{LastSearch, SearchSession};

/// `B76`: the copy-mode state — a cursor over the grid and the scrollback that
/// the child never sees, an optional anchor (space sets, space again releases)
/// and the shape (`v`: whole lines instead of the flow a drag takes). The
/// keyboard of the tab belongs to the mode while it lasts; the chords stay
/// with the app, so `ctrl+shift+f` still opens the search from inside it.
pub(crate) struct CopyMode {
    /// Whether the mode is on; `enter` resets the four fields below and `exit`
    /// only clears this flag.
    active: bool,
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

/// What a key in the mode asks the App for. The component never redraws, never
/// writes `Tab::view_off`/`Tab::sel`, does not touch the clipboard and does not
/// open the bar.
#[derive(Default)]
pub(crate) struct KeyOut {
    /// New `view_off` of the tab, when the view moved.
    pub(crate) view_off: Option<usize>,
    /// Recompute `Tab::sel` (`copy_show`) — the mode changed shape.
    pub(crate) show: bool,
    /// The mode exited (`q`, `Esc`, `y`): the App clears `Tab::sel` and asks
    /// for a frame.
    pub(crate) exit: bool,
    /// The text `y` copied, for the App to call `copy_asked`.
    pub(crate) yank: Option<String>,
    /// `/`: open the bar (`open_search` is the App's); the mode stays on.
    pub(crate) open_search: bool,
}

/// What `n`/`N` did: `walked: false` = there is no search to walk (nothing
/// changed, nothing to redraw); `walked: true` = the walk ran and the mode is
/// drawn again, with `view_off` when the cursor landed on a live hit.
struct WalkOut {
    walked: bool,
    view_off: Option<usize>,
}

impl CopyMode {
    pub(crate) fn new() -> CopyMode {
        CopyMode {
            active: false,
            cursor: Anchor {
                line: 0,
                col: 0,
                gen: 0,
            },
            anchor: None,
            lines: false,
            search: None,
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.active
    }

    pub(crate) fn cursor(&self) -> Option<&Anchor> {
        if self.active {
            Some(&self.cursor)
        } else {
            None
        }
    }

    /// Turns the mode on resetting its four fields: the cursor at the view top
    /// left, no anchor, flow shape and the search the bar handed over. It does
    /// not clear `Tab::sel`, ask for a frame or show a toast: that is the App's
    /// wrapper.
    pub(crate) fn enter(&mut self, term: &Term, view_off: usize, search: Option<LastSearch>) {
        self.active = true;
        self.cursor = term.anchor_at(view_off, 0, 0);
        self.anchor = None;
        self.lines = false;
        self.search = search;
    }

    /// Turns the mode off and returns whether it was on; the four fields keep
    /// their value until the next `enter` resets them.
    pub(crate) fn exit(&mut self) -> bool {
        let was = self.active;
        self.active = false;
        was
    }

    /// The span the mode draws as the selection (`Tab::sel`). Inactive, or
    /// without an anchor, there is nothing to draw.
    pub(crate) fn draw(&self, cols: usize, gen: u64) -> Option<Span> {
        if !self.active {
            return None;
        }
        let mut cur = self.cursor;
        cur.gen = gen;
        self.selection(&cur, cols)
    }

    /// The tail of the bar's `Enter`: the confirmed search becomes the mode's
    /// own and the cursor joins the hit.
    pub(crate) fn landed(&mut self, tab: u64, gen: u64, search: Search, hit: Option<Hit>) {
        if !self.active {
            return;
        }
        // A query with no match replaces the mode's old search: `n` must not
        // walk hits of a query that was confirmed and then abandoned. An empty
        // query was never confirmed, so the mode keeps its own.
        if !search.query.is_empty() {
            self.search = Some(LastSearch::of(tab, gen, search));
        }
        if let Some(hit) = hit {
            self.cursor = Anchor {
                line: hit.line,
                col: hit.col,
                gen,
            };
        }
    }

    /// The keys of the mode. Inactive it asks for nothing; active it eats the
    /// key and reports what the App has to apply (`view_off`, `yank`, `exit`,
    /// `show`, `open_search`).
    #[allow(clippy::too_many_lines)] // one arm per key, on purpose
    pub(crate) fn key(
        &mut self,
        k: &KeyIn<'_>,
        term: &Term,
        view_off: usize,
        tab: u64,
        session: &mut SearchSession,
    ) -> KeyOut {
        if !self.active {
            return KeyOut::default();
        }
        let mut off = view_off;
        let mut out = KeyOut::default();
        let cols = term.cols as i64;
        let rows = term.rows as i64;
        match k.named {
            Some(NamedKey::ArrowLeft) => {
                if let Some(o) = self.move_by(0, -1, term, off) {
                    off = o;
                    out.view_off = Some(off);
                }
                out.show = true;
            },
            Some(NamedKey::ArrowRight) => {
                if let Some(o) = self.move_by(0, 1, term, off) {
                    off = o;
                    out.view_off = Some(off);
                }
                out.show = true;
            },
            Some(NamedKey::ArrowUp) => {
                if let Some(o) = self.move_by(-1, 0, term, off) {
                    off = o;
                    out.view_off = Some(off);
                }
                out.show = true;
            },
            Some(NamedKey::ArrowDown) => {
                if let Some(o) = self.move_by(1, 0, term, off) {
                    off = o;
                    out.view_off = Some(off);
                }
                out.show = true;
            },
            Some(NamedKey::Home) => {
                if let Some(o) = self.move_by(0, -cols, term, off) {
                    off = o;
                    out.view_off = Some(off);
                }
                out.show = true;
            },
            Some(NamedKey::End) => {
                if let Some(o) = self.move_by(0, cols, term, off) {
                    off = o;
                    out.view_off = Some(off);
                }
                out.show = true;
            },
            Some(NamedKey::PageUp) => {
                if let Some(o) = self.move_by(-(rows - 1), 0, term, off) {
                    off = o;
                    out.view_off = Some(off);
                }
                out.show = true;
            },
            Some(NamedKey::PageDown) => {
                if let Some(o) = self.move_by(rows - 1, 0, term, off) {
                    off = o;
                    out.view_off = Some(off);
                }
                out.show = true;
            },
            Some(NamedKey::Escape) => {
                self.exit();
                out.exit = true;
            },
            Some(NamedKey::Space) => {
                self.toggle_anchor(term.abs_gen);
                out.show = true;
            },
            _ => {
                let Some(text) = k.text.or(k.character) else {
                    return out;
                };
                for c in text.chars() {
                    match c {
                        'h' => {
                            if let Some(o) = self.move_by(0, -1, term, off) {
                                off = o;
                                out.view_off = Some(off);
                            }
                            out.show = true;
                        },
                        'l' => {
                            if let Some(o) = self.move_by(0, 1, term, off) {
                                off = o;
                                out.view_off = Some(off);
                            }
                            out.show = true;
                        },
                        'k' => {
                            if let Some(o) = self.move_by(-1, 0, term, off) {
                                off = o;
                                out.view_off = Some(off);
                            }
                            out.show = true;
                        },
                        'j' => {
                            if let Some(o) = self.move_by(1, 0, term, off) {
                                off = o;
                                out.view_off = Some(off);
                            }
                            out.show = true;
                        },
                        'v' => {
                            self.lines = !self.lines;
                            out.show = true;
                        },
                        'y' => {
                            out.yank = self.yank(term);
                            self.exit();
                            out.exit = true;
                            return out;
                        },
                        'q' => {
                            self.exit();
                            out.exit = true;
                            return out;
                        },
                        '/' => {
                            out.open_search = true;
                            return out;
                        },
                        'n' => {
                            let w = self.search(session, tab, term, false);
                            if w.walked {
                                if let Some(o) = w.view_off {
                                    off = o;
                                    out.view_off = Some(off);
                                }
                                out.show = true;
                            }
                        },
                        'N' => {
                            let w = self.search(session, tab, term, true);
                            if w.walked {
                                if let Some(o) = w.view_off {
                                    off = o;
                                    out.view_off = Some(off);
                                }
                                out.show = true;
                            }
                        },
                        _ => {},
                    }
                }
            },
        }
        out
    }

    /// Moves the cursor; the view follows at the edges (the pager's habit).
    /// Inactive it moves nothing. Returns the new `view_off`.
    fn move_by(&mut self, dl: i64, dc: i64, term: &Term, view_off: usize) -> Option<usize> {
        if !self.active {
            return None;
        }
        #[allow(clippy::cast_sign_loss)] // rows/cols are small
        let rows = term.rows as i64;
        let last = term.scrolled as i64 + rows - 1;
        self.cursor.line = (self.cursor.line + dl).clamp(term.abs_first(), last);
        self.cursor.col = (self.cursor.col as i64 + dc)
            .clamp(0, term.cols as i64 - 1)
            .max(0) as usize;
        self.cursor.gen = term.abs_gen;
        let mut off = view_off as i64;
        let row = self.cursor.line - term.scrolled as i64 + off;
        if row < 0 {
            off += -row;
        } else if row >= rows {
            off -= row - (rows - 1);
        }
        let off = off.clamp(0, term.scrollback.len() as i64) as usize;
        Some(off)
    }

    /// Space: the anchor sits where the cursor is; again and it is gone.
    fn toggle_anchor(&mut self, gen: u64) {
        if !self.active {
            return;
        }
        self.anchor = match self.anchor {
            Some(_) => None,
            None => Some(Anchor {
                line: self.cursor.line,
                col: self.cursor.col,
                gen,
            }),
        };
    }

    /// `y`: the mode's span (`span`, not `selection`: the cursor's cell alone
    /// without an anchor, the full block with `v`) as text.
    fn yank(&self, term: &Term) -> Option<String> {
        if !self.active {
            return None;
        }
        let mut cur = self.cursor;
        cur.gen = term.abs_gen;
        let span = self.span(&cur, term.cols)?;
        term.span_text(&span)
    }

    /// `n`/`N`: the next/previous match of the mode's search becomes the cursor
    /// (and the view, like the bar's `Enter`). The session picks which search
    /// and only lands on a live hit.
    fn search(
        &mut self,
        session: &mut SearchSession,
        tab: u64,
        term: &Term,
        back: bool,
    ) -> WalkOut {
        if !self.active {
            return WalkOut {
                walked: false,
                view_off: None,
            };
        }
        let Some((stamped, hit)) = session.walk(self.search.as_ref(), tab, term, back) else {
            return WalkOut {
                walked: false,
                view_off: None,
            };
        };
        self.search = Some(stamped);
        let mut view_off = None;
        if let Some(h) = hit {
            self.cursor = Anchor {
                line: h.line,
                col: h.col,
                gen: term.abs_gen,
            };
            let off = (term.scrolled as i64 - h.line).clamp(0, term.scrollback.len() as i64);
            #[allow(clippy::cast_sign_loss)]
            let off = off as usize;
            view_off = Some(off);
        }
        WalkOut {
            walked: true,
            view_off,
        }
    }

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

#[cfg(test)]
mod tests {
    use super::CopyMode;
    use crate::app::KeyIn;
    use crate::search_session::{LastSearch, SearchSession};
    use tortty_core::search::{Hit, Search};
    use tortty_core::{Anchor, Term};
    use winit::keyboard::{ModifiersState, NamedKey};

    fn at(line: i64, col: usize) -> Anchor {
        Anchor { line, col, gen: 7 }
    }

    fn plain(text: &str) -> KeyIn<'_> {
        KeyIn {
            named: None,
            character: None,
            text: Some(text),
            digit: None,
            keycap: None,
            physical: None,
            mods: ModifiersState::empty(),
        }
    }

    fn named(n: NamedKey, mods: ModifiersState) -> KeyIn<'static> {
        KeyIn {
            named: Some(n),
            character: None,
            text: None,
            digit: None,
            keycap: None,
            physical: None,
            mods,
        }
    }

    /// Nothing is drawn as a selection before the first `Space`: the cursor is
    /// the only indicator, and a selection over its own cell would swallow it
    /// (and the blink with it).
    #[test]
    fn the_selection_is_empty_until_something_is_anchored() {
        let mut m = CopyMode {
            active: true,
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
            active: true,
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
            active: true,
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
            active: true,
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
            active: true,
            cursor: at(2, 5),
            anchor: None,
            lines: true,
            search: None,
        };
        let s = m.span(&at(2, 5), 20).unwrap();
        assert_eq!((s.a.col, s.b.col), (0, 19));
        assert_eq!(s.a.line, 2);
    }

    #[test]
    fn the_enter_puts_the_cursor_at_the_view_top_left_and_exit_clears_it() {
        let mut t = Term::new(20, 3);
        t.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix\r\n");
        assert!(!t.scrollback.is_empty());
        let mut m = CopyMode::new();
        assert!(!m.active());
        assert_eq!(m.cursor(), None);
        assert!(!m.exit());

        m.enter(&t, 1, None);
        assert!(m.active());
        assert_eq!(m.cursor(), Some(&t.anchor_at(1, 0, 0)));
        assert_eq!(m.anchor, None);
        assert!(!m.lines);
        assert_eq!(m.search, None);
        assert!(m.exit());
        assert!(!m.exit());
        assert_eq!(m.cursor(), None);

        m.enter(&t, 1, None);
        m.anchor = Some(at(1, 2));
        m.lines = true;
        let stamped = LastSearch::of(7, t.abs_gen, Search::new("alpha"));
        m.enter(&t, 0, Some(stamped.clone()));
        assert_eq!(m.anchor, None);
        assert!(!m.lines);
        assert_eq!(m.search, Some(stamped));
        assert_eq!(m.cursor(), Some(&t.anchor_at(0, 0, 0)));
    }

    #[test]
    fn a_move_clamps_to_the_term_and_follows_the_view_edges() {
        let mut t = Term::new(20, 3);
        t.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix\r\nseven\r\neight\r\n");
        assert!(!t.scrollback.is_empty());
        let mut m = CopyMode::new();
        m.enter(&t, 0, None);
        let off = m.move_by(-100, -100, &t, 0).expect("active mode moves");
        assert_eq!(m.cursor().unwrap().line, t.abs_first());
        assert_eq!(m.cursor().unwrap().col, 0);
        assert_eq!(m.cursor().unwrap().gen, t.abs_gen);
        assert_eq!(off, t.scrollback.len());

        let off = m.move_by(100, 100, &t, off).expect("active mode moves");
        assert_eq!(
            m.cursor().unwrap().line,
            t.scrolled as i64 + t.rows as i64 - 1
        );
        assert_eq!(m.cursor().unwrap().col, t.cols - 1);
        assert_eq!(off, 0);

        assert_eq!(m.move_by(1, 0, &t, 0), Some(0));
        m.exit();
        assert_eq!(m.move_by(1, 0, &t, 0), None);
    }

    #[test]
    fn the_mode_search_walks_through_the_session_and_reports_the_view_off() {
        let mut t = Term::new(20, 3);
        t.feed(b"alpha one\r\nbeta\r\nalpha two\r\n");
        let mut expected = Search::new("alpha");
        expected.run(&t);
        assert_eq!(expected.hits.len(), 2);
        let first = expected.current().expect("first hit");
        let mut m = CopyMode::new();
        m.enter(&t, 0, Some(LastSearch::of(7, t.abs_gen, expected.clone())));
        let mut session = SearchSession::new();

        let out = m.key(&plain("n"), &t, 0, 7, &mut session);
        expected.step(false);
        let hit = expected.current().expect("next hit");
        assert_ne!(hit.line, first.line);
        assert!(out.show);
        let want_off = (t.scrolled as i64 - hit.line).clamp(0, t.scrollback.len() as i64) as usize;
        assert_eq!(out.view_off, Some(want_off));
        assert!(!out.exit);
        assert_eq!(
            m.search,
            Some(LastSearch::of(7, t.abs_gen, expected.clone()))
        );
        assert_eq!(
            m.cursor,
            Anchor {
                line: hit.line,
                col: hit.col,
                gen: t.abs_gen,
            }
        );
        assert!(m.active());

        let out = m.key(&plain("N"), &t, 0, 7, &mut session);
        expected.step(true);
        let back = expected.current().expect("previous hit");
        assert_eq!(back.line, first.line);
        assert!(out.show);
        let want_off = (t.scrolled as i64 - back.line).clamp(0, t.scrollback.len() as i64) as usize;
        assert_eq!(out.view_off, Some(want_off));
        assert_eq!(
            m.search,
            Some(LastSearch::of(7, t.abs_gen, expected.clone()))
        );
        assert_eq!(m.cursor.line, back.line);

        // no search to walk: `n` asks for nothing and changes nothing
        let mut fresh = CopyMode::new();
        fresh.enter(&t, 0, None);
        let before_cursor = fresh.cursor;
        let before_anchor = fresh.anchor;
        let mut empty = SearchSession::new();
        let out = fresh.key(&plain("n"), &t, 0, 7, &mut empty);
        assert!(!out.show);
        assert_eq!(out.view_off, None);
        assert!(!out.exit);
        assert_eq!(out.yank, None);
        assert!(!out.open_search);
        assert_eq!(fresh.cursor, before_cursor);
        assert_eq!(fresh.anchor, before_anchor);
        assert!(fresh.active());
    }

    #[test]
    fn y_copies_the_span_and_leaves_the_mode() {
        let mut t = Term::new(20, 3);
        t.feed(b"hello\r\n");
        let mut m = CopyMode::new();
        let mut session = SearchSession::new();
        m.enter(&t, 0, None);
        let out = m.key(
            &named(NamedKey::Space, ModifiersState::empty()),
            &t,
            0,
            7,
            &mut session,
        );
        assert!(out.show);
        assert!(m.anchor.is_some());
        m.key(&plain("l"), &t, 0, 7, &mut session);
        m.key(&plain("l"), &t, 0, 7, &mut session);
        let out = m.key(&plain("y"), &t, 0, 7, &mut session);
        assert_eq!(out.yank, Some("hel".to_string()));
        assert!(out.exit);
        assert!(!m.active());

        // without an anchor `y` copies the cursor's own cell
        m.enter(&t, 0, None);
        let out = m.key(&plain("y"), &t, 0, 7, &mut session);
        assert_eq!(out.yank, Some("h".to_string()));
        assert!(out.exit);
        assert!(!m.active());

        m.enter(&t, 0, None);
        let out = m.key(&plain("q"), &t, 0, 7, &mut session);
        assert_eq!(out.yank, None);
        assert!(out.exit);
        assert!(!m.active());

        m.enter(&t, 0, None);
        let out = m.key(
            &named(NamedKey::Escape, ModifiersState::empty()),
            &t,
            0,
            7,
            &mut session,
        );
        assert_eq!(out.yank, None);
        assert!(out.exit);
        assert!(!m.active());
    }

    #[test]
    fn landed_takes_the_search_and_the_hit_only_when_active() {
        let t = Term::new(20, 3);
        let old = LastSearch::of(7, t.abs_gen, Search::new("old"));
        let hit = Hit {
            line: 5,
            col: 2,
            len: 3,
        };
        let mut m = CopyMode::new();
        m.enter(&t, 0, Some(old.clone()));
        m.landed(7, t.abs_gen, Search::new(""), Some(hit));
        assert_eq!(m.search, Some(old.clone()));
        assert_eq!(
            m.cursor,
            Anchor {
                line: hit.line,
                col: hit.col,
                gen: t.abs_gen,
            }
        );

        m.landed(7, t.abs_gen, Search::new("alpha"), None);
        assert_eq!(
            m.search,
            Some(LastSearch::of(7, t.abs_gen, Search::new("alpha")))
        );
        assert_eq!(
            m.cursor,
            Anchor {
                line: hit.line,
                col: hit.col,
                gen: t.abs_gen,
            }
        );

        let mut inactive = CopyMode::new();
        inactive.enter(&t, 0, Some(old.clone()));
        inactive.cursor = at(2, 4);
        inactive.exit();
        let (cursor, search) = (inactive.cursor, inactive.search.clone());
        inactive.landed(7, t.abs_gen, Search::new("alpha"), Some(hit));
        assert!(!inactive.active());
        assert_eq!(inactive.cursor, cursor);
        assert_eq!(inactive.search, search);
    }

    #[test]
    fn a_key_without_text_or_an_unknown_named_key_is_eaten_without_changing_the_mode() {
        let t = Term::new(20, 3);
        let mut m = CopyMode::new();
        m.enter(&t, 0, None);
        m.anchor = Some(at(0, 3));
        let (cursor, anchor) = (m.cursor, m.anchor);
        let mut session = SearchSession::new();
        let empty = KeyIn {
            named: None,
            character: None,
            text: None,
            digit: None,
            keycap: None,
            physical: None,
            mods: ModifiersState::empty(),
        };
        for k in [
            empty,
            named(NamedKey::Tab, ModifiersState::empty()),
            named(NamedKey::F5, ModifiersState::empty()),
        ] {
            let out = m.key(&k, &t, 0, 7, &mut session);
            assert!(!out.show);
            assert_eq!(out.view_off, None);
            assert!(!out.exit);
            assert_eq!(out.yank, None);
            assert!(!out.open_search);
            assert_eq!(m.cursor, cursor);
            assert_eq!(m.anchor, anchor);
            assert!(m.active());
        }

        // a named key with a modifier still matches: the mode ignores `mods`
        let out = m.key(
            &named(NamedKey::Space, ModifiersState::SHIFT),
            &t,
            0,
            7,
            &mut session,
        );
        assert!(out.show);
        assert_eq!(m.anchor, None);

        let out = m.key(&plain("/"), &t, 0, 7, &mut session);
        assert!(out.open_search);
        assert!(!out.exit);
        assert!(!out.show);
        assert!(m.active());
    }

    #[test]
    fn the_draw_keeps_the_current_generation_and_draws_nothing_before_the_anchor() {
        let t = Term::new(20, 3);
        let mut m = CopyMode::new();
        m.enter(&t, 0, None);
        assert!(m.draw(20, 42).is_none());
        m.cursor = at(2, 5);
        m.anchor = Some(at(1, 3));
        let s = m.draw(20, 42).expect("anchored span");
        assert_eq!((s.a.gen, s.b.gen), (42, 42));
        assert_eq!(m.cursor.gen, 7, "draw does not rewrite the cursor's gen");
    }
}
