//! The scrollback search (`M-D`): the open bar, its matches and the last
//! search confirmed with `Enter`, plus the copy-mode walk that picks which
//! search `n`/`N` use.

use tortty_core::search::{Hit, Search};
use tortty_core::{Anchor, Term};
use winit::keyboard::NamedKey;

use crate::app::KeyIn;

/// The one last search of the app, owned by the tab that confirmed it and
/// discarded when that tab's `abs_gen` changes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct LastSearch {
    pub(crate) tab: u64,
    pub(crate) gen: u64,
    pub(crate) search: Search,
}

impl LastSearch {
    /// The bar's search, stamped with the tab and generation that confirmed it.
    pub(crate) fn of(tab: u64, gen: u64, search: Search) -> LastSearch {
        LastSearch { tab, gen, search }
    }
}

/// What `Enter` in the bar produced: the view offset for the bar's current
/// match, and the search it confirmed with the hit it landed on (`Some`
/// whenever the bar was open; an empty query still yields `Some((s, None))`,
/// and the App is the one that checks `!s.query.is_empty()`).
pub(crate) struct EnterOut {
    pub(crate) view_off: Option<usize>,
    pub(crate) confirmed: Option<(Search, Option<Hit>)>,
}

/// What a key in the bar asks the App to do. The component never redraws and
/// never writes `Tab::view_off`.
pub(crate) struct KeyOut {
    pub(crate) consumed: bool,
    pub(crate) redraw: bool,
    pub(crate) view_off: Option<usize>,
    pub(crate) confirmed: Option<(Search, Option<Hit>)>,
}

/// The scrollback search state (`M-D`): the bar while it is open, and the last
/// search confirmed with `Enter`, owned by the tab where it was confirmed and
/// valid only at the same `abs_gen`. `n`/`N` walk the last one there after the
/// bar is dismissed; other tabs do not use it.
pub(crate) struct SearchSession {
    search: Option<Search>,
    last_search: Option<LastSearch>,
}

impl SearchSession {
    pub(crate) fn new() -> SearchSession {
        SearchSession {
            search: None,
            last_search: None,
        }
    }

    /// The bar's search while it is open (for the debug socket's `state`).
    pub(crate) fn search(&self) -> Option<&Search> {
        self.search.as_ref()
    }

    fn key_out(consumed: bool, redraw: bool) -> KeyOut {
        KeyOut {
            consumed,
            redraw,
            view_off: None,
            confirmed: None,
        }
    }

    fn remember(&mut self, tab: u64, gen: u64, s: &Search) {
        self.last_search = Some(LastSearch::of(tab, gen, s.clone()));
    }

    /// Opens the search bar over the scrollback (`M-D`). It starts from the
    /// last query, which is what makes `Ctrl+Shift+F` useful the second time.
    /// Returns the view offset of the current match, if any.
    pub(crate) fn open_search(&mut self, term: &Term) -> Option<usize> {
        let mut s = self.search.take().unwrap_or_default();
        s.run(term);
        let off = Self::show_current(&s, term);
        self.search = Some(s);
        off
    }

    /// Closes the bar. `true` = there was one open.
    pub(crate) fn close_search(&mut self) -> bool {
        self.search.take().is_some()
    }

    /// The keys of the search bar: text goes into the query, `Enter` walks the
    /// matches, `Esc` closes. The App consumes the key when `consumed` is true.
    pub(crate) fn search_key(
        &mut self,
        k: &KeyIn<'_>,
        term: &Term,
        tab: u64,
        in_copy: bool,
    ) -> KeyOut {
        if self.search.is_none() {
            return Self::key_out(false, false);
        }
        match k.named {
            Some(NamedKey::Escape) => {
                self.close_search();
                return KeyOut {
                    consumed: true,
                    redraw: true,
                    view_off: None,
                    confirmed: None,
                };
            },
            Some(NamedKey::Enter) => {
                let e = self.search_enter(term, tab, in_copy, k.mods.shift_key());
                return KeyOut {
                    consumed: true,
                    redraw: true,
                    view_off: e.view_off,
                    confirmed: e.confirmed,
                };
            },
            Some(NamedKey::Backspace) => {
                let alive = match self.search.as_mut() {
                    Some(s) => s.pop(term),
                    None => false,
                };
                if alive {
                    return KeyOut {
                        consumed: true,
                        redraw: true,
                        view_off: self.after_query(term),
                        confirmed: None,
                    };
                }
                self.close_search();
                return KeyOut {
                    consumed: true,
                    redraw: true,
                    view_off: None,
                    confirmed: None,
                };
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
                return Self::key_out(true, false);
            },
            None => {},
        }
        // a printable character goes into the query; a chord does not (Ctrl+C
        // must still interrupt the program)
        if k.mods.control_key() || k.mods.alt_key() || k.mods.super_key() {
            return Self::key_out(false, false);
        }
        // a named key that got this far is the space bar, which carries no text
        let space = if k.named == Some(NamedKey::Space) {
            Some(" ")
        } else {
            None
        };
        let Some(text) = k.text.or(k.character).or(space) else {
            return Self::key_out(true, false);
        };
        let clean: String = text.chars().filter(|c| !c.is_control()).collect();
        if clean.is_empty() {
            return Self::key_out(true, false);
        }
        if let Some(s) = self.search.as_mut() {
            for c in clean.chars() {
                s.push(c, term);
            }
        }
        let view_off = self.after_query(term);
        KeyOut {
            consumed: true,
            redraw: true,
            view_off,
            confirmed: None,
        }
    }

    /// `Enter` in the bar. Inside copy-mode it confirms: the cursor joins the
    /// hit the view is already on, and `n` walks from there. Outside it keeps
    /// stepping through the matches. An empty query is not a search: `Enter`
    /// does not wipe the last one the copy-mode may still be walking.
    pub(crate) fn search_enter(
        &mut self,
        term: &Term,
        tab: u64,
        in_copy: bool,
        back: bool,
    ) -> EnterOut {
        let Some(s) = self.search.as_mut() else {
            return EnterOut {
                view_off: None,
                confirmed: None,
            };
        };
        let confirm = !s.query.is_empty();
        let hit = if confirm {
            Self::confirm_walk(s, in_copy, back, term)
        } else {
            None
        };
        let s = s.clone();
        if confirm {
            self.remember(tab, term.abs_gen, &s);
        }
        let view_off = Self::show_current(&s, term);
        EnterOut {
            view_off,
            confirmed: Some((s, hit)),
        }
    }

    /// After the query changed: the view goes to the first match, and the rows
    /// are rebuilt.
    fn after_query(&self, term: &Term) -> Option<usize> {
        Self::show_current(self.search.as_ref()?, term)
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
    pub(crate) fn search_view(
        &self,
        term: &Term,
        view_off: usize,
    ) -> Option<crate::render::SearchView> {
        let s = self.search.as_ref()?;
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
        Some(crate::render::SearchView {
            hits,
            query: s.query.clone(),
            count,
        })
    }

    /// Which search the mode keeps when `n` moves it: the open bar first, then
    /// the mode's own one — if it is still this tab at this `abs_gen` — then
    /// the last one confirmed with `Enter` here. The bar is the caller's
    /// `search` while it is open: it holds the freshest query and hits.
    fn search_for_mode(
        bar: Option<Search>,
        own: Option<&LastSearch>,
        tab: u64,
        gen: u64,
        last: Option<Search>,
    ) -> Option<Search> {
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
    fn step_to_alive(s: &mut Search, back: bool, gen: u64, term: &Term) -> Option<Hit> {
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

    fn for_mode(&mut self, own: Option<&LastSearch>, tab: u64, term: &Term) -> Option<Search> {
        let last = Self::last_for_state(&mut self.last_search, tab, term.abs_gen).map(|l| l.search);
        Self::search_for_mode(self.search.clone(), own, tab, term.abs_gen, last)
    }

    pub(crate) fn walk(
        &mut self,
        own: Option<&LastSearch>,
        tab: u64,
        term: &Term,
        back: bool,
    ) -> Option<(LastSearch, Option<Hit>)> {
        let gen = term.abs_gen;
        let mut s = self.for_mode(own, tab, term)?;
        let hit = Self::step_to_alive(&mut s, back, gen, term);
        let stamped = LastSearch::of(tab, gen, s);
        self.last_search = Some(stamped.clone());
        Some((stamped, hit))
    }

    /// Hands the open bar to the copy-mode, stamped with the tab and generation
    /// of the entry; the bar does not stay open after it.
    pub(crate) fn take_for_mode(&mut self, tab: u64, gen: u64) -> Option<LastSearch> {
        self.search.take().map(|s| LastSearch::of(tab, gen, s))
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

    #[test]
    fn the_bar_wins_then_the_mode_then_the_last_query() {
        use tortty_core::search::Search;
        let own = LastSearch::of(7, 3, Search::new("warn"));
        let last = Some(Search::new("error"));
        // the open bar holds the freshest query: it wins over everything
        assert_eq!(
            SearchSession::search_for_mode(
                Some(Search::new("fail")),
                Some(&own),
                7,
                3,
                last.clone()
            ),
            Some(Search::new("fail"))
        );
        // same tab, same generation: the mode's own one wins
        assert_eq!(
            SearchSession::search_for_mode(None, Some(&own), 7, 3, last.clone()),
            Some(Search::new("warn"))
        );
        // a new generation: the stale one is dropped for the confirmed query
        assert_eq!(
            SearchSession::search_for_mode(None, Some(&own), 7, 4, last.clone()),
            Some(Search::new("error"))
        );
        // another tab: the same
        assert_eq!(
            SearchSession::search_for_mode(None, Some(&own), 8, 3, last.clone()),
            Some(Search::new("error"))
        );
        // nothing of its own and nothing confirmed: nothing to walk
        assert_eq!(SearchSession::search_for_mode(None, None, 7, 3, None), None);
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
        assert_eq!(SearchSession::last_for_state(&mut last, 8, 3), None);
        assert_eq!(
            last,
            Some(stored.clone()),
            "another tab does not discard it"
        );
        assert_eq!(SearchSession::last_for_state(&mut last, 7, 4), None);
        assert_eq!(last, None, "a new generation discards it");
        let mut last = Some(stored.clone());
        assert_eq!(SearchSession::last_for_state(&mut last, 7, 3), Some(stored));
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
        let stepped = SearchSession::confirm_walk(&mut s, false, false, &t);
        assert_eq!(stepped.map(|h| h.line), s.hits.get(1).map(|h| h.line));

        // inside the mode: steps to the next hit, and wraps at the end
        let mut s = Search::new("alpha");
        s.run(&t);
        let hit = SearchSession::confirm_walk(&mut s, true, false, &t);
        assert_eq!(hit.map(|h| h.line), s.hits.get(1).map(|h| h.line));
        s.at = s.hits.len() - 1;
        let wrapped = SearchSession::confirm_walk(&mut s, true, false, &t);
        assert_eq!(wrapped.map(|h| h.line), s.hits.first().map(|h| h.line));

        // two hits on one line: the exact position survives the re-run
        let mut t2 = Term::new(30, 3);
        t2.feed(b"alpha alpha\r\n");
        let mut s = Search::new("alpha");
        s.run(&t2);
        assert_eq!(s.hits.len(), 2);
        s.at = 1;
        let hit = SearchSession::confirm_walk(&mut s, true, false, &t2);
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
        let hit = SearchSession::confirm_walk(&mut s, true, false, &t3);
        assert!(hit.is_some());
        assert_ne!(s.hits[0].line, 0, "the hits were recomputed");

        // a query that matched nothing when typed, and content has grown:
        // the first fresh hit is current (stepping would skip it)
        let mut t4 = Term::new(20, 3);
        let mut s = Search::new("alpha");
        s.run(&t4);
        assert_eq!(s.hits, [] as [tortty_core::search::Hit; 0]);
        t4.feed(b"alpha now\r\n");
        let hit = SearchSession::confirm_walk(&mut s, true, false, &t4);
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
        let dead = SearchSession::step_to_alive(&mut s, false, 9_999, &t);
        assert_eq!(dead, None, "a dead hit is not walked forever");
        // the gen the term names: the hit is alive and comes back
        let mut s = Search::new("alpha");
        s.run(&t);
        let live = SearchSession::step_to_alive(&mut s, false, t.abs_gen, &t);
        assert!(live.is_some(), "a live hit is walked");
        let mut s = Search::new("nothing");
        s.run(&t);
        assert_eq!(
            SearchSession::step_to_alive(&mut s, false, t.abs_gen, &t),
            None
        );
    }

    #[test]
    fn a_walk_steps_and_records_the_search_at_this_tab_and_generation() {
        use tortty_core::{search::Search, Term};
        let mut term = Term::new(20, 3);
        term.feed(b"alpha one\r\nbeta\r\nalpha two\r\n");
        let mut bar = Search::new("alpha");
        bar.run(&term);
        assert_eq!(bar.hits.len(), 2);
        let expected = bar.hits[1];
        let mut session = SearchSession::new();
        session.search = Some(bar);
        let (stamped, hit) = session
            .walk(None, 7, &term, false)
            .expect("a search to walk");
        assert_eq!(hit, Some(expected));
        assert_eq!(stamped.tab, 7);
        assert_eq!(stamped.gen, term.abs_gen);
        assert_eq!(stamped.search.query, "alpha");
        assert_eq!(session.last_search, Some(stamped));
    }

    #[test]
    fn the_walk_prefers_the_mode_search_over_the_confirmed_one() {
        use tortty_core::{search::Search, Term};
        let mut term = Term::new(20, 3);
        term.feed(b"alpha one\r\nalpha two\r\n");
        let mut confirmed = Search::new("alpha");
        confirmed.run(&term);
        let gen = term.abs_gen;

        // same tab, same generation: the mode's own search wins over the
        // last confirmed one
        let own = LastSearch::of(7, gen, Search::new("warn"));
        let mut session = SearchSession::new();
        session.remember(7, gen, &confirmed);
        let (stamped, _) = session
            .walk(Some(&own), 7, &term, false)
            .expect("a search to walk");
        assert_eq!(stamped.search.query, "warn");

        // another generation: the stale own search falls back to the
        // confirmed one recorded for this tab
        let stale = LastSearch::of(7, gen + 1, Search::new("warn"));
        let mut session = SearchSession::new();
        session.remember(7, gen, &confirmed);
        let (stamped, _) = session
            .walk(Some(&stale), 7, &term, false)
            .expect("a search to walk");
        assert_eq!(stamped.search.query, "alpha");
    }

    #[test]
    fn an_empty_enter_keeps_the_last_search_and_the_mode() {
        use tortty_core::{search::Search, Term};
        let mut term = Term::new(20, 3);
        term.feed(b"alpha\r\n");
        let mut session = SearchSession::new();
        let mut last = Search::new("alpha");
        last.run(&term);
        session.remember(7, term.abs_gen, &last);
        let remembered = session.last_search.clone();
        let off = session.open_search(&term);
        assert_eq!(off, None);
        let out = session.search_enter(&term, 7, true, false);
        assert_eq!(out.view_off, None);
        assert_eq!(out.confirmed, Some((Search::new(""), None)));
        assert_eq!(session.last_search, remembered);
    }

    #[test]
    fn the_enter_records_the_last_search_and_reports_the_view_off() {
        use tortty_core::Term;
        let mut term = Term::new(20, 3);
        term.feed(b"alpha one\r\nbeta\r\nalpha two\r\n");
        let mut session = SearchSession::new();
        session.open_search(&term);
        let typed = session.search_key(&plain("alpha"), &term, 7, false);
        assert!(typed.consumed);
        assert!(typed.redraw);
        let out = session.search_enter(&term, 7, false, false);
        let saved = session.last_search.clone().expect("confirmed search");
        assert_eq!((saved.tab, saved.gen), (7, term.abs_gen));
        assert_eq!(saved.search.query, "alpha");
        let (s, hit) = out.confirmed.expect("bar was open");
        assert_eq!(s.query, "alpha");
        assert!(hit.is_some());
        let expected = SearchSession::show_current(&s, &term);
        assert_eq!(out.view_off, expected);
        assert!(expected.is_some());
    }

    #[test]
    fn a_space_arrives_as_a_named_key_and_is_typed() {
        use tortty_core::Term;
        let mut term = Term::new(20, 3);
        term.feed(b"foo bar\r\n");
        let mut session = SearchSession::new();
        session.open_search(&term);
        let out = session.search_key(
            &named(NamedKey::Space, ModifiersState::empty()),
            &term,
            7,
            false,
        );
        assert!(out.consumed);
        assert!(out.redraw);
        assert_eq!(session.search().map(|s| s.query.as_str()), Some(" "));
    }

    #[test]
    fn a_chord_passes_to_the_child_and_a_named_key_is_swallowed() {
        use tortty_core::Term;
        let mut term = Term::new(20, 3);
        term.feed(b"alpha\r\n");
        let mut session = SearchSession::new();
        session.open_search(&term);
        let mut ctrl_c = plain("c");
        ctrl_c.mods = ModifiersState::CONTROL;
        let chord = session.search_key(&ctrl_c, &term, 7, false);
        assert!(!chord.consumed);
        assert!(!chord.redraw);
        assert_eq!(session.search().map(|s| s.query.as_str()), Some(""));
        let swallowed = session.search_key(
            &named(NamedKey::Tab, ModifiersState::empty()),
            &term,
            7,
            false,
        );
        assert!(swallowed.consumed);
        assert!(!swallowed.redraw);
        assert_eq!(session.search().map(|s| s.query.as_str()), Some(""));
    }

    #[test]
    fn an_empty_backspace_closes_the_bar() {
        use tortty_core::Term;
        let term = Term::new(20, 3);
        let mut session = SearchSession::new();
        session.open_search(&term);
        assert!(session.search().is_some());
        let out = session.search_key(
            &named(NamedKey::Backspace, ModifiersState::empty()),
            &term,
            7,
            false,
        );
        assert!(out.consumed);
        assert!(out.redraw);
        assert_eq!(out.view_off, None);
        assert!(session.search().is_none());
    }

    #[test]
    fn the_open_keeps_the_last_query_and_the_take_gives_it_to_the_mode() {
        use tortty_core::Term;
        let mut term = Term::new(20, 3);
        term.feed(b"alpha one\r\nalpha two\r\n");
        let mut session = SearchSession::new();
        session.open_search(&term);
        session.search_key(&plain("alpha"), &term, 7, false);
        let off = session.open_search(&term);
        assert!(off.is_some());
        assert_eq!(session.search().map(|s| s.query.as_str()), Some("alpha"));
        assert_eq!(session.search().map(|s| s.hits.len()), Some(2));
        let taken = session
            .take_for_mode(7, term.abs_gen)
            .expect("bar handed to the mode");
        assert_eq!((taken.tab, taken.gen), (7, term.abs_gen));
        assert_eq!(taken.search.query, "alpha");
        assert!(session.search().is_none());
    }

    #[test]
    fn the_bar_view_lists_only_the_hits_inside_the_view_rows() {
        use tortty_core::Term;
        let term = Term::new(4, 3);
        let mut session = SearchSession::new();
        session.search = Some(Search {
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
        });
        let view = session.search_view(&term, 0).expect("open bar view");
        assert_eq!(view.query, "alpha");
        assert_eq!(view.count.as_deref(), Some("2/4"));
        assert_eq!(view.hits, vec![(0, 1, 2, true), (2, 0, 2, false)]);

        // `view_off` subtracts from `scrolled`: with the view scrolled to line 2
        // and a one-line offset the top is 1, so only the hit on line 2 shows.
        let mut shifted = Term::new(4, 3);
        shifted.scrolled = 2;
        let view = session.search_view(&shifted, 1).expect("open bar view");
        assert_eq!(view.hits, vec![(1, 0, 2, false)]);

        let mut empty = SearchSession::new();
        empty.open_search(&term);
        let view = empty.search_view(&term, 0).expect("empty bar view");
        assert_eq!(view.count, None);
        assert_eq!(view.hits, [] as [(usize, usize, usize, bool); 0]);
    }
}
