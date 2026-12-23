//! The scrollback search (`M-D`): the open bar, its matches and the last
//! search of the tab, which copy-mode `n`/`N` walk.

use tortty_core::search::{Hit, Search};
use tortty_core::{Anchor, Term};
use winit::keyboard::NamedKey;

use crate::app::KeyIn;
use crate::session::Tab;

/// The last search of a tab: confirmed with `Enter` on a non-empty query and
/// valid only while the tab's `abs_gen` does not change.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct LastSearch {
    pub(crate) gen: u64,
    pub(crate) search: Search,
}

/// What a key in the bar asks the App to do. The component never redraws and
/// never writes `Tab::view_off`.
pub(crate) struct KeyOut {
    pub(crate) redraw: bool,
    pub(crate) view_off: Option<usize>,
    /// `Enter` confirmed a non-empty query and landed on a hit: that hit is
    /// where the copy-mode cursor goes.
    pub(crate) landed: Option<Hit>,
}

/// The open search bar while it lasts; the last confirmed query lives in the
/// tab (`Tab::last_search`).
pub(crate) struct SearchMode {
    bar: Option<Search>,
}

impl SearchMode {
    pub(crate) fn new() -> SearchMode {
        SearchMode { bar: None }
    }

    /// The bar's search while it is open (for the debug socket's `state`).
    pub(crate) fn bar(&self) -> Option<&Search> {
        self.bar.as_ref()
    }

    pub(crate) fn active(&self) -> bool {
        self.bar.is_some()
    }

    fn key_out(redraw: bool) -> KeyOut {
        KeyOut {
            redraw,
            view_off: None,
            landed: None,
        }
    }

    /// Opens the search bar over the scrollback (`M-D`). While the bar is
    /// already open it keeps the query and re-runs it; otherwise it starts
    /// empty. Returns the view offset of the current match, if any.
    pub(crate) fn enter(&mut self, term: &Term) -> Option<usize> {
        let mut s = self.bar.take().unwrap_or_default();
        s.run(term);
        let off = Self::show_current(&s, term);
        self.bar = Some(s);
        off
    }

    /// Closes the bar and hands it back; `None` = there was none.
    pub(crate) fn exit(&mut self) -> Option<Search> {
        self.bar.take()
    }

    /// The keys of the search bar: text goes into the query, `Enter` walks the
    /// matches, `Esc` closes. The bar is modal: the App consumes every key it
    /// sends here.
    pub(crate) fn key(&mut self, k: &KeyIn<'_>, tab: &mut Tab, in_copy: bool) -> KeyOut {
        if self.bar.is_none() {
            return Self::key_out(false);
        }
        match k.named {
            Some(NamedKey::Escape) => {
                self.exit();
                return KeyOut {
                    redraw: true,
                    view_off: None,
                    landed: None,
                };
            },
            Some(NamedKey::Enter) => {
                return self.enter_key(tab, in_copy, k.mods.shift_key());
            },
            Some(NamedKey::Backspace) => {
                let alive = match self.bar.as_mut() {
                    Some(s) => s.pop(&tab.term),
                    None => false,
                };
                if alive {
                    return KeyOut {
                        redraw: true,
                        view_off: self.after_query(&tab.term),
                        landed: None,
                    };
                }
                self.exit();
                return KeyOut {
                    redraw: true,
                    view_off: None,
                    landed: None,
                };
            },
            // The space bar arrives as a named key, never as text, so the
            // catch-all below would swallow it and nobody could search for
            // `error: ` or `foo bar`. Inside the bar it is a character.
            Some(NamedKey::Space)
                if !(k.mods.control_key() || k.mods.alt_key() || k.mods.super_key()) => {},
            Some(_) => {
                // Tab, arrows and the like: the bar is modal, an arrow would
                // move the cursor in the program behind it.
                let _ = k;
                return Self::key_out(false);
            },
            None => {},
        }
        // a chord does not enter the query; it is the mode's to consume
        if k.mods.control_key() || k.mods.alt_key() || k.mods.super_key() {
            return Self::key_out(false);
        }
        // a named key that got this far is the space bar, which carries no text
        let space = if k.named == Some(NamedKey::Space) {
            Some(" ")
        } else {
            None
        };
        let Some(text) = k.text.or(k.character).or(space) else {
            return Self::key_out(false);
        };
        let clean: String = text.chars().filter(|c| !c.is_control()).collect();
        if clean.is_empty() {
            return Self::key_out(false);
        }
        if let Some(s) = self.bar.as_mut() {
            for c in clean.chars() {
                s.push(c, &tab.term);
            }
        }
        let view_off = self.after_query(&tab.term);
        KeyOut {
            redraw: true,
            view_off,
            landed: None,
        }
    }

    /// `Enter` in the bar. Inside copy-mode the walk is real and confirms the
    /// query into the tab; outside it keeps stepping through the matches. An
    /// empty query is not a search: `Enter` does not wipe the last one the
    /// copy-mode may still be walking.
    fn enter_key(&mut self, tab: &mut Tab, in_copy: bool, back: bool) -> KeyOut {
        let gen = tab.term.abs_gen;
        let Some(s) = self.bar.as_mut() else {
            return Self::key_out(false);
        };
        let confirm = !s.query.is_empty();
        let hit = if confirm {
            Self::confirm_walk(s, in_copy, back, &tab.term)
        } else {
            None
        };
        let view_off = Self::show_current(s, &tab.term);
        if confirm {
            tab.last_search = Some(LastSearch {
                gen,
                search: s.clone(),
            });
        }
        KeyOut {
            redraw: true,
            view_off,
            landed: if confirm { hit } else { None },
        }
    }

    /// After the query changed: the view goes to the first match, and the rows
    /// are rebuilt.
    fn after_query(&self, term: &Term) -> Option<usize> {
        Self::show_current(self.bar.as_ref()?, term)
    }

    /// Sends the view to the current match: the line lands on the first row, so
    /// the match is never half-hidden at the top.
    fn show_current(s: &Search, term: &Term) -> Option<usize> {
        let hit = s.current()?;
        let off = (term.scrolled as i64 - hit.line).clamp(0, term.scrollback.len() as i64);
        // clamped to `0..=len` above
        #[allow(clippy::cast_sign_loss)]
        let off = off as usize;
        Some(off)
    }

    /// What the renderer draws for the search (`M-D`): the matches that are in
    /// sight, in **view rows**, and the bar's text.
    pub(crate) fn view(&self, term: &Term, view_off: usize) -> Option<crate::view::SearchView> {
        let s = self.bar.as_ref()?;
        let rows = term.rows;
        let cols = term.cols;
        let top = term.scrolled as i64 - view_off as i64;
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
        Some(crate::view::SearchView {
            hits,
            query: s.query.clone(),
            count,
        })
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
    fn confirm_walk(s: &mut Search, in_copy: bool, back: bool, term: &Term) -> Option<Hit> {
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
    pub(crate) fn step_to_alive(s: &mut Search, back: bool, gen: u64, term: &Term) -> Option<Hit> {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::{ModifiersState, NamedKey};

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

    /// `Enter` recomputes the hits before walking, restores the exact hit it
    /// stood on, and never lands the cursor on a dead line.
    #[test]
    fn confirm_walk_recomputes_restores_and_lands_on_a_live_hit() {
        // outside the mode: the bar just steps, no re-run
        let mut t = Term::new(20, 3);
        t.feed(b"alpha one\r\nbeta\r\nalpha two\r\n");
        let mut s = Search::new("alpha");
        s.run(&t);
        assert_eq!(s.hits.len(), 2);
        let stepped = SearchMode::confirm_walk(&mut s, false, false, &t);
        assert_eq!(stepped.map(|h| h.line), s.hits.get(1).map(|h| h.line));

        // inside the mode: steps to the next hit, and wraps at the end
        let mut s = Search::new("alpha");
        s.run(&t);
        let hit = SearchMode::confirm_walk(&mut s, true, false, &t);
        assert_eq!(hit.map(|h| h.line), s.hits.get(1).map(|h| h.line));
        s.at = s.hits.len() - 1;
        let wrapped = SearchMode::confirm_walk(&mut s, true, false, &t);
        assert_eq!(wrapped.map(|h| h.line), s.hits.first().map(|h| h.line));

        // two hits on one line: the exact position survives the re-run
        let mut t2 = Term::new(30, 3);
        t2.feed(b"alpha alpha\r\n");
        let mut s = Search::new("alpha");
        s.run(&t2);
        assert_eq!(s.hits.len(), 2);
        s.at = 1;
        let hit = SearchMode::confirm_walk(&mut s, true, false, &t2);
        assert_eq!(
            hit,
            Some(s.hits[0]),
            "at was the second hit: the step goes to the first, not to the second again"
        );

        // a resize rewrapped the content: the match deep in a long line
        // moves to another absolute line, and the re-run finds it there
        let mut t3 = Term::new(40, 3);
        t3.feed(b"padding padding padding alpha end\r\n");
        let mut s = Search::new("alpha");
        s.run(&t3);
        assert_eq!(s.hits[0].line, 0);
        t3.resize_keep(10, 3, None); // abs_gen bump: the rewrap moves the hit
        let hit = SearchMode::confirm_walk(&mut s, true, false, &t3);
        assert!(hit.is_some());
        assert_ne!(s.hits[0].line, 0, "the hits were recomputed");

        // a query that matched nothing when typed, and content has grown:
        // the first fresh hit is current (stepping would skip it)
        let mut t4 = Term::new(20, 3);
        let mut s = Search::new("alpha");
        s.run(&t4);
        assert_eq!(s.hits, [] as [Hit; 0]);
        t4.feed(b"alpha now\r\n");
        let hit = SearchMode::confirm_walk(&mut s, true, false, &t4);
        assert_eq!(hit.map(|h| h.line), s.hits.first().map(|h| h.line));
    }

    #[test]
    fn the_walk_over_dead_hits_ends_after_one_turn() {
        let mut t = Term::new(20, 2);
        t.feed(b"alpha\r\n");
        let mut s = Search::new("alpha");
        s.run(&t);
        assert_eq!(s.hits.len(), 1);
        // a retired line (a gen the term does not name): the walk is bounded —
        // one step that is dead, no wrap, `None`
        let dead = SearchMode::step_to_alive(&mut s, false, 9_999, &t);
        assert_eq!(dead, None, "a dead hit is not walked forever");
        // the gen the term names: the hit is alive and comes back
        let mut s = Search::new("alpha");
        s.run(&t);
        let live = SearchMode::step_to_alive(&mut s, false, t.abs_gen, &t);
        assert!(live.is_some(), "a live hit is walked");
        let mut s = Search::new("nothing");
        s.run(&t);
        assert_eq!(
            SearchMode::step_to_alive(&mut s, false, t.abs_gen, &t),
            None
        );
    }

    #[test]
    fn an_empty_enter_keeps_the_last_search_and_the_mode() {
        let mut tab = Tab::new(20, 3);
        tab.term.feed(b"alpha\r\n");
        let mut last = Search::new("alpha");
        last.run(&tab.term);
        tab.last_search = Some(LastSearch {
            gen: tab.term.abs_gen,
            search: last,
        });
        let remembered = tab.last_search.clone();
        let mut mode = SearchMode::new();
        let off = mode.enter(&tab.term);
        assert_eq!(off, None);
        let out = mode.key(
            &named(NamedKey::Enter, ModifiersState::empty()),
            &mut tab,
            true,
        );
        assert_eq!(out.view_off, None);
        assert_eq!(out.landed, None);
        assert_eq!(tab.last_search, remembered);
        assert!(mode.active());
    }

    #[test]
    fn the_enter_records_the_last_search_and_reports_the_view_off() {
        let mut tab = Tab::new(20, 3);
        tab.term.feed(b"alpha one\r\nbeta\r\nalpha two\r\n");
        let mut mode = SearchMode::new();
        mode.enter(&tab.term);
        let typed = mode.key(&plain("alpha"), &mut tab, false);
        assert!(typed.redraw);
        let out = mode.key(
            &named(NamedKey::Enter, ModifiersState::empty()),
            &mut tab,
            false,
        );
        let saved = tab.last_search.clone().expect("confirmed search");
        assert_eq!(saved.gen, tab.term.abs_gen);
        assert_eq!(saved.search.query, "alpha");
        let expected = SearchMode::show_current(&saved.search, &tab.term);
        assert_eq!(out.view_off, expected);
        assert!(expected.is_some());
        assert!(out.landed.is_some());
    }

    #[test]
    fn a_space_arrives_as_a_named_key_and_is_typed() {
        let mut tab = Tab::new(20, 3);
        tab.term.feed(b"foo bar\r\n");
        let mut mode = SearchMode::new();
        mode.enter(&tab.term);
        let out = mode.key(
            &named(NamedKey::Space, ModifiersState::empty()),
            &mut tab,
            false,
        );
        assert!(out.redraw);
        assert_eq!(mode.bar().map(|s| s.query.as_str()), Some(" "));
    }

    #[test]
    fn a_chord_is_consumed_without_typing_and_a_named_key_is_swallowed() {
        let mut tab = Tab::new(20, 3);
        tab.term.feed(b"alpha\r\n");
        let mut mode = SearchMode::new();
        mode.enter(&tab.term);
        let mut ctrl_c = plain("c");
        ctrl_c.mods = ModifiersState::CONTROL;
        let chord = mode.key(&ctrl_c, &mut tab, false);
        assert!(!chord.redraw);
        assert_eq!(mode.bar().map(|s| s.query.as_str()), Some(""));
        let swallowed = mode.key(
            &named(NamedKey::Tab, ModifiersState::empty()),
            &mut tab,
            false,
        );
        assert!(!swallowed.redraw);
        assert_eq!(mode.bar().map(|s| s.query.as_str()), Some(""));
    }

    #[test]
    fn an_empty_backspace_closes_the_bar() {
        let mut tab = Tab::new(20, 3);
        let mut mode = SearchMode::new();
        mode.enter(&tab.term);
        assert!(mode.active());
        let out = mode.key(
            &named(NamedKey::Backspace, ModifiersState::empty()),
            &mut tab,
            false,
        );
        assert!(out.redraw);
        assert_eq!(out.view_off, None);
        assert!(!mode.active());
    }

    #[test]
    fn the_open_keeps_the_last_query_and_exit_returns_the_bar() {
        let mut tab = Tab::new(20, 3);
        tab.term.feed(b"alpha one\r\nalpha two\r\n");
        let mut mode = SearchMode::new();
        mode.enter(&tab.term);
        mode.key(&plain("alpha"), &mut tab, false);
        let off = mode.enter(&tab.term);
        assert!(off.is_some());
        assert_eq!(mode.bar().map(|s| s.query.as_str()), Some("alpha"));
        assert_eq!(mode.bar().map(|s| s.hits.len()), Some(2));
        let bar = mode.exit().expect("bar handed back");
        assert_eq!(bar.query, "alpha");
        assert!(!mode.active());
    }

    #[test]
    fn the_bar_view_lists_only_the_hits_inside_the_view_rows() {
        let term = Term::new(4, 3);
        let mode = SearchMode {
            bar: Some(Search {
                query: "alpha".to_string(),
                hits: vec![
                    Hit {
                        line: -1,
                        col: 0,
                        len: 1,
                    },
                    Hit {
                        line: 0,
                        col: 1,
                        len: 2,
                    },
                    Hit {
                        line: 1,
                        col: 4,
                        len: 1,
                    },
                    Hit {
                        line: 2,
                        col: 0,
                        len: 2,
                    },
                ],
                at: 1,
            }),
        };
        let view = mode.view(&term, 0).expect("open bar view");
        assert_eq!(view.query, "alpha");
        assert_eq!(view.count.as_deref(), Some("2/4"));
        assert_eq!(view.hits, vec![(0, 1, 2, true), (2, 0, 2, false)]);

        // `view_off` subtracts from `scrolled`: with the view scrolled to line 2
        // and a one-line offset the top is 1, so only the hit on line 2 shows.
        let mut shifted = Term::new(4, 3);
        shifted.scrolled = 2;
        let view = mode.view(&shifted, 1).expect("open bar view");
        assert_eq!(view.hits, vec![(1, 0, 2, false)]);

        let mut empty = SearchMode::new();
        empty.enter(&term);
        let view = empty.view(&term, 0).expect("empty bar view");
        assert_eq!(view.count, None);
        assert_eq!(view.hits, [] as [(usize, usize, usize, bool); 0]);
    }
}
