use super::*;
use tortty_core::config::Bell;

/// The clipboard carries the file the program sent, not a re-encoding of it:
/// for `f=100` the bytes are already a PNG, and the copy is a passthrough. A
/// crop is new pixels, so it is encoded — and the size is the crop's.
#[test]
fn a_copy_hands_over_the_bytes_that_arrived_and_cuts_only_when_asked() {
    use tortty_core::graphics::{Animation, Format, Image};
    let px: Vec<u8> = (0..4 * 3 * 4).map(|i| (i * 5) as u8).collect();
    let png = crate::img::encode_png(4, 3, &px).expect("encodes");
    let img = Image {
        id: 1,
        version: 1,
        width: 4,
        height: 3,
        format: Format::Png,
        data: png.clone(),
        frames: Vec::new(),
        anim: Animation::default(),
    };
    let (w, h, whole) = picture_png(&img, None, [0, 0, 0]).expect("whole");
    assert_eq!((w, h), (4, 3));
    assert_eq!(whole, png, "the very bytes the child sent");
    // half of it, by columns: two pixels wide, all three rows
    let (w, h, cut) = picture_png(&img, Some((2, 0, 2, 3)), [0, 0, 0]).expect("cut");
    assert_eq!((w, h), (2, 3));
    let (dw, dh, back) = crate::img::decode_png(&cut).expect("decodes");
    assert_eq!((dw, dh), (2, 3));
    assert_ne!(back, px, "a crop is not the whole picture");
    // a rectangle outside the picture is refused, not clamped
    assert!(picture_png(&img, Some((3, 0, 4, 3)), [0, 0, 0]).is_err());
}

/// The click speaks viewport rows and `placement.line` speaks buffer lines
/// (negative once the picture scrolls into the history). A picture the view
/// pulled up by `view_off` is found where the painter drew it (`line +
/// view_off`), not where its buffer line sits.
#[test]
fn a_click_finds_the_picture_where_the_view_shows_it() {
    fn b64(data: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for c in data.chunks(3) {
            let n = u32::from(c[0]) << 16
                | u32::from(*c.get(1).unwrap_or(&0)) << 8
                | u32::from(*c.get(2).unwrap_or(&0));
            s.push(char::from(T[(n >> 18) as usize & 63]));
            s.push(char::from(T[(n >> 12) as usize & 63]));
            s.push(char::from(if c.len() > 1 {
                T[(n >> 6) as usize & 63]
            } else {
                b'='
            }));
            s.push(char::from(if c.len() > 2 {
                T[n as usize & 63]
            } else {
                b'='
            }));
        }
        s
    }
    let mut t = Term::new(20, 6);
    t.feed(b"\x1b[2;3H");
    let px = vec![9u8; 4 * 6 * 4];
    t.feed(format!("\x1b_Ga=T,f=32,s=4,v=6,i=1,c=2,r=2;{}\x1b\\", b64(&px)).as_bytes());
    t.feed(b"\n\n\n\n\n\n\n\n");
    // `C=0` (the default) walks the cursor past the picture, so 8 lines fed
    // from the bottom scroll 6: the picture lives on lines −5..−3, and the
    // view pulls it back to rows 1..2
    let target = image_target(&t, 6, 2, 1).expect("the pointer finds the picture");
    assert_eq!(target.visible, (0, 0, 4, 6), "the whole source is in view");
    assert!(target.whole);
    assert!(
        image_target(&t, 6, 2, 2).is_some(),
        "the second drawn row too"
    );
    assert!(
        image_target(&t, 6, 2, 5).is_none(),
        "below the drawn rows there is text, not the picture"
    );
    assert!(
        image_target(&t, 0, 2, 1).is_none(),
        "without the view the pointer's row is text, not the picture's line"
    );
}

/// `B102`: the search query collapses whitespace — selected lines join with
/// one space — and only a term past 80 characters is refused; there is no
/// word cap.
#[test]
fn a_selection_becomes_a_search_query_up_to_eighty_characters() {
    assert_eq!(
        search_query("  foo   bar \n baz "),
        Some("foo bar baz".into())
    );
    assert_eq!(search_query(" \n\t "), None, "no word, no query");
    let many = "a ".repeat(40);
    let q = search_query(&many).expect("words are not capped");
    assert_eq!(q.chars().count(), 79);
    let eighty = "x".repeat(80);
    assert_eq!(search_query(&eighty).as_deref(), Some(eighty.as_str()));
    let over = "x".repeat(81);
    assert_eq!(
        search_query(&over),
        None,
        "past 80 chars the row is left out"
    );
    // the URL is Google's query with the term percent-encoded
    assert_eq!(
        search_url("foo bar"),
        "https://google.com/search?q=foo%20bar"
    );
    assert_eq!(search_url("café"), "https://google.com/search?q=caf%C3%A9");
}

/// `Shift` is the escape a child cannot take: every button comes back to us,
/// while `Alt` only takes the left one (`B88`, `B5`).
#[test]
fn shift_takes_every_button_back_from_a_child_that_holds_the_mouse() {
    use crate::mouse::{LEFT, MIDDLE, RIGHT};
    assert!(
        !escapes_child(LEFT, false, false),
        "no modifier, the child's"
    );
    assert!(!escapes_child(RIGHT, false, false));
    assert!(!escapes_child(MIDDLE, false, false));
    for btn in [LEFT, MIDDLE, RIGHT] {
        assert!(escapes_child(btn, true, false), "shift on {btn}");
    }
    assert!(escapes_child(LEFT, false, true), "alt draws a block");
    assert!(!escapes_child(RIGHT, false, true), "alt is not the menu's");
    assert!(!escapes_child(MIDDLE, false, true));
}

#[test]
fn a_legacy_workspace_name_is_dropped_on_restore() {
    // what the old default wrote, for the workspace it numbered
    assert_eq!(drop_legacy_default("workspace 3", 2), String::new());
    // the number is the workspace's, so another one's default is a name
    assert_eq!(drop_legacy_default("workspace 3", 1), "workspace 3");
    // and a real name survives untouched
    assert_eq!(drop_legacy_default("build", 2), "build");
    assert_eq!(drop_legacy_default("", 0), "");
}

#[test]
fn a_restored_session_keeps_the_order_of_the_file() {
    // the front is built last, and the parked prefix is every other
    // workspace in the file's order
    assert_eq!(restore_order(3, 0), (vec![1, 2, 0], 0));
    assert_eq!(restore_order(3, 1), (vec![0, 2, 1], 1));
    assert_eq!(restore_order(3, 2), (vec![0, 1, 2], 2));
    assert_eq!(restore_order(1, 0), (vec![0], 0));
    // an index out of range in a hand-edited file climbs back into the list
    assert_eq!(restore_order(3, 9), (vec![0, 1, 2], 2));
    // read through the mapping the cards use (`slot` in `wscards`), the
    // session opens with the logical order of the file — 0, 1, 2, and not
    // the 1, 2, 0 that leaving the front last produced
    for front in 0..3 {
        let (order, front) = restore_order(3, front);
        let logical = |i: usize| {
            if i == front {
                order[order.len() - 1]
            } else {
                order[if i < front { i } else { i - 1 }]
            }
        };
        assert_eq!((0..3).map(logical).collect::<Vec<_>>(), vec![0, 1, 2]);
    }
}

/// A workspace with one empty tab — no pty, no window: enough for the
/// bookkeeping of the order.
fn workspace(name: &str) -> Workspace {
    Workspace {
        tabs: vec![Tab::new(10, 4)],
        active: 0,
        name: name.to_string(),
    }
}

/// The workspace card is not a remembered event: it is read from the marks
/// of the tabs, so it says the truth wherever the notification arrived and
/// whatever the order of the visits (`B8`).
#[test]
fn the_card_is_read_from_the_marks_of_the_tabs() {
    let elsewhere = Presence {
        tab_visible: false,
        window_focused: true,
    };
    let mut quiet = Tab::new(20, 5);
    let mut loud = Tab::new(20, 5);
    loud.term.feed(b"\x1b]9;done\x07");
    let mut out = PumpOut::default();
    loud.pump(Bell::None, elsewhere, &mut out);

    // a tab that notified with the workspace in front, out of sight: the
    // case that used to leave the card silent for good
    let other = Tab::new(20, 5);
    assert!(!card_alert([&quiet, &other]));
    assert!(
        card_alert([&loud]),
        "a mark that waits is what the card says"
    );

    // entering the workspace on another tab acknowledges only that tab
    quiet.visited(std::time::Instant::now());
    assert!(
        card_alert([&quiet, &loud]),
        "the card outlives the visit of a tab that was not the one"
    );

    // the notified tab itself: the mark echoes and the card goes with it
    let mut after = Tab::new(20, 5);
    after.term.feed(b"\x1b]9;done\x07");
    let mut out = PumpOut::default();
    after.pump(Bell::None, elsewhere, &mut out);
    after.visited(std::time::Instant::now());
    assert!(!card_alert([&after]));
}

#[test]
fn a_moved_workspace_carries_the_order_around_it() {
    // `B49`: the front is a place in the list, so a move on either side of
    // it shifts it by one — and nothing else does
    assert_eq!(
        moved_front(1, 1, 3),
        3,
        "the moved one is the front: it lands where it was dropped"
    );
    assert_eq!(moved_front(2, 0, 3), 1, "a move from the left past it");
    assert_eq!(
        moved_front(1, 3, 0),
        2,
        "a move from the right to before it"
    );
    assert_eq!(moved_front(1, 3, 4), 1, "a move entirely on its right");
    assert_eq!(moved_front(3, 0, 1), 3, "a move entirely on its left");
}

/// A walk stops at both ends of the sidebar (`B49`): above the first one
/// is the first one, below the last one is the last one — and the carry
/// uses the same clamp, so moving the front past either end is a no-op.
#[test]
fn a_workspace_walk_clamps_at_both_ends() {
    assert_eq!(ws_above(0), 0, "already first");
    assert_eq!(ws_above(2), 1);
    assert_eq!(ws_below(0, 3), 1);
    assert_eq!(ws_below(2, 3), 2, "already last");
    assert_eq!(ws_below(0, 1), 0, "a single workspace");
}

#[test]
fn a_dragged_workspace_lands_where_it_was_dropped() {
    // `B49`: three in the list, the middle one in front
    let mut all = vec![workspace("0"), workspace("1"), workspace("2")];
    let mut front = 1;
    reorder(&mut all, &mut front, 0, 2);
    let order: Vec<&str> = all.iter().map(|w| w.name.as_str()).collect();
    assert_eq!(order, vec!["1", "2", "0"], "the dragged one comes out");
    assert_eq!(front, 0, "the front keeps the text it was showing");

    // — and when the front is the one dragged, it lands where it was dropped
    let mut all = vec![workspace("0"), workspace("1"), workspace("2")];
    let mut front = 1;
    reorder(&mut all, &mut front, 1, 2);
    let order: Vec<&str> = all.iter().map(|w| w.name.as_str()).collect();
    assert_eq!(order, vec!["0", "2", "1"]);
    assert_eq!(front, 2, "the front followed itself");
}

#[test]
fn a_new_workspace_leaves_the_others_where_they_were() {
    // `B54`: three workspaces, the middle one in front, so `parked` holds
    // the other two in logical order
    let mut parked = vec![workspace("0"), workspace("2")];
    let new_front = park_front(&mut parked, workspace("1"), 1);
    let order: Vec<&str> = parked.iter().map(|w| w.name.as_str()).collect();
    assert_eq!(
        order,
        vec!["0", "1", "2"],
        "the one left behind keeps its place in the order"
    );
    assert_eq!(new_front, 3, "and the new workspace is the last one");
}

/// `t=t` deletes what the protocol allows: a temp dir plus the marker.
/// Anything else is read but kept — the path comes from the child.
/// Each test owns its dir: they run in parallel threads.
fn image_tmp(tag: &str, name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("tortty-img-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(name);
    std::fs::write(&p, b"pixels").unwrap();
    (dir, p)
}

#[test]
fn temp_file_with_marker_is_deleted() {
    let (dir, p) = image_tmp("del", "kitty-tty-graphics-protocol-1");
    let ps = p.to_str().expect("temp dir is UTF-8");
    assert_eq!(App::read_image_file(ps, true).unwrap(), b"pixels");
    assert!(!p.exists(), "the temp file is gone");
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn temp_file_without_marker_is_kept() {
    let (dir, p) = image_tmp("keep", "plain-pixels");
    let ps = p.to_str().expect("temp dir is UTF-8");
    assert_eq!(App::read_image_file(ps, true).unwrap(), b"pixels");
    assert!(p.exists(), "no marker, no delete");
    std::fs::remove_file(&p).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn marker_outside_temp_is_kept() {
    // `/var/tmp` is real but not a known temp dir for the protocol
    let name = format!("tortty-keep-{}-tty-graphics-protocol", std::process::id());
    let p = std::path::PathBuf::from("/var/tmp").join(&name);
    std::fs::write(&p, b"pixels").unwrap();
    assert_eq!(
        App::read_image_file(p.to_str().unwrap(), true).unwrap(),
        b"pixels"
    );
    assert!(p.exists(), "outside temp, no delete");
    std::fs::remove_file(&p).unwrap();
}

#[test]
fn dotdot_escape_is_kept() {
    // the bytes sit outside temp; the `..` path must not launder that
    let pid = std::process::id();
    let name = format!("tortty-esc-{pid}-tty-graphics-protocol");
    let real = std::path::PathBuf::from("/var/tmp").join(&name);
    std::fs::write(&real, b"pixels").unwrap();
    let dir = std::env::temp_dir().join(format!("tortty-esc-{pid}"));
    std::fs::create_dir_all(&dir).unwrap();
    let via = dir.join(format!("../../var/tmp/{name}"));
    assert_eq!(
        App::read_image_file(via.to_str().unwrap(), true).unwrap(),
        b"pixels"
    );
    assert!(real.exists(), "canonicalized out of temp, no delete");
    std::fs::remove_file(&real).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}
