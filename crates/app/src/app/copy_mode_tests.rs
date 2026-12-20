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
