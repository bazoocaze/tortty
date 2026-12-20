//! The copy-mode (`B76`): the state of the modal keyboard selection — the
//! cursor, the anchor, the whole-line shape and the search `n`/`N` walk.

use tortty_core::{Anchor, Span};

use crate::search_session::LastSearch;

/// `B76`: the copy-mode state — a cursor over the grid and the scrollback that
/// the child never sees, an optional anchor (space sets, space again releases)
/// and the shape (`v`: whole lines instead of the flow a drag takes). The
/// keyboard of the tab belongs to the mode while it lasts; the chords stay
/// with the app, so `ctrl+shift+f` still opens the search from inside it.
pub(crate) struct CopyMode {
    /// Where the cursor is — the selection's own absolute coordinate, so it
    /// rides the scroll and the history the way a drawn selection does.
    pub(crate) cursor: Anchor,
    /// Where the selection was anchored (`None` = nothing selected yet: the
    /// span is the cursor alone, which is how the mode shows itself).
    pub(crate) anchor: Option<Anchor>,
    /// `v` toggles: whole lines (a full-width block) instead of the flow.
    pub(crate) lines: bool,
    /// The last search, for `n`/`N`: the bar's `Search` walks matches on
    /// absolute lines, which is the coordinate the cursor speaks. The tab and
    /// the `abs_gen` it was confirmed at ride with it, so a stale one is
    /// dropped instead of walked.
    pub(crate) search: Option<LastSearch>,
}

impl CopyMode {
    /// What the mode **draws** as a selection: nothing until something is
    /// anchored. Without an anchor the only indicator is the cursor itself
    /// (`B76`), which blinks — a selection painted on the cursor's own cell
    /// would swallow it, and the mode would look frozen.
    pub(crate) fn selection(&self, cur: &Anchor, cols: usize) -> Option<Span> {
        self.anchor?;
        self.span(cur, cols)
    }

    /// The span the mode draws and `y` copies: the anchor and the cursor, or
    /// the cursor alone when nothing is anchored. Whole-lines is a full-width
    /// block — every covered row from column 0 to the last column.
    pub(crate) fn span(&self, cur: &Anchor, cols: usize) -> Option<Span> {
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
    use tortty_core::Anchor;

    fn at(line: i64, col: usize) -> Anchor {
        Anchor { line, col, gen: 7 }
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
