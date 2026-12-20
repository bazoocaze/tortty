//! The scrollback search state: the last confirmed search and the
//! copy-mode walk that picks which search `n`/`N` use.

use tortty_core::search::{Hit, Search};
use tortty_core::{Anchor, Term};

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

/// The scrollback search state: the last search confirmed with `Enter`, owned
/// by the tab where it was confirmed and valid only at the same `abs_gen`.
/// `n`/`N` walk it there after the bar is dismissed; other tabs do not use it.
pub(crate) struct SearchSession {
    last_search: Option<LastSearch>,
}

impl SearchSession {
    pub(crate) fn new() -> SearchSession {
        SearchSession { last_search: None }
    }

    pub(crate) fn remember(&mut self, tab: u64, gen: u64, s: &Search) {
        self.last_search = Some(LastSearch::of(tab, gen, s.clone()));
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
    pub(crate) fn confirm_walk(
        s: &mut Search,
        in_copy: bool,
        back: bool,
        term: &Term,
    ) -> Option<Hit> {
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

    pub(crate) fn walk(
        &mut self,
        bar: Option<Search>,
        own: Option<&LastSearch>,
        tab: u64,
        term: &Term,
        back: bool,
    ) -> Option<(LastSearch, Option<Hit>)> {
        let gen = term.abs_gen;
        let last = Self::last_for_state(&mut self.last_search, tab, gen).map(|l| l.search);
        let mut s = Self::search_for_mode(bar, own, tab, gen, last)?;
        let hit = Self::step_to_alive(&mut s, back, gen, term);
        let stamped = LastSearch::of(tab, gen, s);
        self.last_search = Some(stamped.clone());
        Some((stamped, hit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let (stamped, hit) = session
            .walk(Some(bar), None, 7, &term, false)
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
            .walk(None, Some(&own), 7, &term, false)
            .expect("a search to walk");
        assert_eq!(stamped.search.query, "warn");

        // another generation: the stale own search falls back to the
        // confirmed one recorded for this tab
        let stale = LastSearch::of(7, gen + 1, Search::new("warn"));
        let mut session = SearchSession::new();
        session.remember(7, gen, &confirmed);
        let (stamped, _) = session
            .walk(None, Some(&stale), 7, &term, false)
            .expect("a search to walk");
        assert_eq!(stamped.search.query, "alpha");
    }
}
