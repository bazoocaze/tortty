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
