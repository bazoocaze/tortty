use super::*;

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

/// The hover tint lives on the chrome's reaction to motion: a frame is
/// asked for exactly when the pointer moves *onto* or *off* a button —
/// never for motion inside one button, and never for the grid alone.
#[test]
fn the_hover_frame_follows_the_pointer_crossing_a_button() {
    use crate::chrome::Hit;
    let grid = Hit::Grid;
    let (tab0, tab1, card0) = (Hit::Tab(0), Hit::Tab(1), Hit::Card(0));
    // crossing onto a button, and from one button to another
    assert!(hover_draws(grid, tab0));
    assert!(hover_draws(grid, card0));
    assert!(hover_draws(grid, Hit::Divider), "the divider brightens");
    assert!(hover_draws(Hit::Divider, grid), "and dims back");
    assert!(hover_draws(tab0, tab1), "a different button is a change");
    assert!(hover_draws(tab0, card0));
    // leaving: the tint must come back off
    assert!(hover_draws(tab0, grid));
    // motion the chrome does not paint
    assert!(!hover_draws(grid, Hit::Bar));
    assert!(!hover_draws(Hit::Scrollbar, grid));
    // inside the same button: same answer, same tint, no frame
    assert!(!hover_draws(tab0, tab0));
}

/// `B82`: what the pointer does to the open menu's lit row. A row hands its
/// index, a row that cannot be used lights nothing (the screen draws it dim
/// and `Enter` must not run it), the box's gutter lights nothing, and outside
/// the box the answer is left to the arrow keys.
#[test]
fn the_menu_lights_a_row_the_pointer_stands_on() {
    use crate::chrome::Hit;
    let enabled = [false, true, false, true];
    assert_eq!(
        menu_hover(Hit::MenuRow(1), false, &enabled),
        MenuLit::Row(1)
    );
    assert_eq!(
        menu_hover(Hit::MenuRow(3), false, &enabled),
        MenuLit::Row(3)
    );
    // the row that cannot be used: nothing lit, so `Enter` falls back to the
    // first usable one instead of running an invisible index
    assert_eq!(
        menu_hover(Hit::MenuRow(0), true, &enabled),
        MenuLit::Nothing
    );
    assert_eq!(
        menu_hover(Hit::MenuRow(2), true, &enabled),
        MenuLit::Nothing
    );
    // the box's own gutter, and the world outside it
    assert_eq!(menu_hover(Hit::Menu, true, &enabled), MenuLit::Nothing);
    assert_eq!(menu_hover(Hit::Menu, false, &enabled), MenuLit::Keep);
    assert_eq!(menu_hover(Hit::Grid, false, &enabled), MenuLit::Keep);
    // an index the list does not have is not a usable row either
    assert_eq!(
        menu_hover(Hit::MenuRow(9), true, &enabled),
        MenuLit::Nothing
    );
}

/// `B82`: a row of the open menu is a button — the pointer entering it,
/// leaving it and stepping to the next row all repaint, and the box's own
/// padding is not a row.
#[test]
fn the_menu_row_repaints_like_a_button() {
    use crate::chrome::Hit;
    let (row0, row1) = (Hit::MenuRow(0), Hit::MenuRow(1));
    assert!(hover_draws(Hit::Menu, row0));
    assert!(hover_draws(row0, Hit::Menu));
    assert!(hover_draws(row0, row1), "the next row is another tint");
    // and the menu takes the pointer from the chrome under it
    assert!(hover_draws(Hit::Tab(0), row0));
    assert!(!hover_draws(row0, row0));
}

/// A receipt, a warning and an error do not share the time on screen: the
/// first is read in a glance, the others carry something to act on.
#[test]
fn an_error_stays_longer_than_a_receipt() {
    let ok = Toast::new("Opening", "https://x", Severity::Ok);
    let err = Toast::new("Link failed", "xdg-open: no method", Severity::Err);
    let warn = Toast::new("Security warning", "debug socket enabled", Severity::Warn);
    // a mode announcing itself has nothing to act on, so it is read like a
    // receipt: it stays as long as a glance takes
    let info = Toast::new("Copy mode", "", Severity::Info);
    assert_eq!(ok.life, TOAST_OK);
    assert_eq!(err.life, TOAST_LONG);
    assert_eq!(warn.life, TOAST_LONG);
    assert_eq!(info.life, TOAST_OK);
    assert!(ok.life < warn.life);
}

/// Two notices are the same only when both lines are: the title alone would
/// merge "link refused" of two different links into one count.
#[test]
fn the_same_notice_needs_both_lines() {
    let t = Toast::new("Link refused", "http://a", Severity::Err);
    assert!(t.same("Link refused", "http://a"));
    assert!(!t.same("Link refused", "http://b"), "another link");
    assert!(!t.same("Link failed", "http://a"), "another title");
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

/// Presence decides the mark, and it decides it the same way for every
/// sender: watching gives an echo, being elsewhere gives a mark that waits.
#[test]
fn presence_decides_the_lifetime_of_the_mark() {
    let watching = Presence {
        tab_visible: true,
        window_focused: true,
    };
    let mut front = Tab::new(20, 5);
    front.term.feed(b"\x1b]9;done\x07");
    let mut out = PumpOut::default();
    front.pump(Bell::None, watching, &mut out);
    assert!(
        matches!(front.mark, Mark::Fading(_)),
        "an echo, not a badge"
    );
    assert!(!card_alert([&front]), "what was watched does not light it");
    assert!(!out.urgency, "the window is focused");

    let elsewhere = Presence {
        tab_visible: false,
        window_focused: false,
    };
    let mut back = Tab::new(20, 5);
    back.term.feed(b"\x1b]9;done\x07");
    let mut out = PumpOut::default();
    back.pump(Bell::None, elsewhere, &mut out);
    assert_eq!(back.mark, Mark::UntilVisit, "waits for the visit");
    assert!(out.urgency, "and the window is not focused");

    // visited: the mark echoes once and goes
    back.visited(std::time::Instant::now());
    assert!(matches!(back.mark, Mark::Fading(_)));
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

/// `bell audible` is a sound and nothing else; `bell none` throws the BEL
/// away. Only `bell visual` makes it a notification.
#[test]
fn the_bell_is_a_notification_only_under_visual() {
    let watching = Presence {
        tab_visible: true,
        window_focused: true,
    };
    let mut t = Tab::new(20, 5);
    t.term.feed(b"\x07");
    let mut out = PumpOut::default();
    t.pump(Bell::Audible, watching, &mut out);
    assert_eq!(out.beeps, 1);
    assert_eq!(t.mark, Mark::None, "a sound is not a notification");
    assert!(t.term.notifications.is_empty());

    let mut v = Tab::new(20, 5);
    v.term.feed(b"\x07");
    let mut out = PumpOut::default();
    v.pump(Bell::Visual, watching, &mut out);
    assert_eq!(out.beeps, 0);
    assert_eq!(v.term.notifications.len(), 1, "the BEL is in the list");
    assert!(matches!(v.mark, Mark::Fading(_)));

    let mut n = Tab::new(20, 5);
    n.term.feed(b"\x07");
    let mut out = PumpOut::default();
    n.pump(Bell::None, watching, &mut out);
    assert_eq!(out.beeps, 0);
    assert_eq!(n.mark, Mark::None);
    assert!(n.term.notifications.is_empty(), "discarded");
}

/// `B85`: the alt-screen flip brings the view back to the live screen —
/// before the fix, `less` opened with `view_off` inherited from the
/// history and the view sat on the shell prompt behind the pager.
#[test]
fn the_alt_screen_flip_puts_the_view_back_on_the_live_screen() {
    let mut t = Tab::new(20, 5);
    t.view_off = 7;
    t.term.feed(b"\x1b[?1049h");
    t.alt_flip(false);
    assert_eq!(t.view_off, 0, "entering the alt screen drops the offset");
    t.term.feed(b"\x1b[?1049l");
    t.alt_flip(true);
    assert_eq!(t.view_off, 0, "leaving it does the same on the way back");
}

/// `B85`: a flip that did not happen touches nothing — the wheel and the
/// keys own the offset while the screen does not change hands.
#[test]
fn no_alt_flip_leaves_the_view_alone() {
    let mut t = Tab::new(20, 5);
    t.view_off = 4;
    t.term.feed(b"\x1b[?1049h");
    t.alt_flip(true); // was already on
    assert_eq!(t.view_off, 4, "no flip, no reset");
}

/// `RIS` after a notification must still pump: the counters only move
/// forward, and a reset that rewinds them turns the `while seen != count`
/// below into ~2^32 laps — the tab hangs. (Pre-fix this test never
/// returns; run it under `timeout`.)
#[test]
fn a_reset_after_a_notification_still_pumps() {
    let watching = Presence {
        tab_visible: true,
        window_focused: true,
    };
    let mut t = Tab::new(20, 5);
    t.term.feed(b"\x1b]9;done\x07");
    let mut out = PumpOut::default();
    t.pump(Bell::None, watching, &mut out);
    t.term.feed(b"\x1bc"); // RIS
    let mut out = PumpOut::default();
    t.pump(Bell::None, watching, &mut out);
    assert_eq!(t.term.notifs, 1, "the count never rewinds");
    assert_eq!(t.term.last_notification(), "done", "nor does the list");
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

#[test]
fn the_directory_of_a_tab_dies_with_its_child() {
    // `B51`: `save_geometry` used to read the layout **after** `last_words`,
    // and a tab's directory is `/proc/<pid>/cwd`. This is the window that was
    // being lost — every tab came back with `cwds: [null]`.
    let (tx, _rx) = std::sync::mpsc::channel();
    let wake: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(|| {});
    let dir = std::env::temp_dir();
    let mut pty = Pty::spawn(
        Some("exec sleep 30"),
        None,
        Some(dir.as_path()),
        80,
        24,
        (8.0, 16.0),
        tx,
        wake,
    )
    .expect("a pty with a shell in it");
    assert_eq!(tab_cwd(Some(&pty), None), Some(dir.clone()));
    pty.hangup();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline && tab_cwd(Some(&pty), None).is_some() {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        tab_cwd(Some(&pty), None),
        None,
        "a tab read after the hangup has no directory — the layout goes first"
    );
}

#[test]
fn the_next_tab_prefers_proc_and_takes_osc7_as_the_last_resort() {
    let here = std::env::temp_dir();
    let here_s = here.to_str().expect("temp dir is UTF-8");
    // `/proc` answered: the shell's word does not override it
    assert_eq!(
        prefer_cwd(Some(here.clone()), Some("/nope")),
        Some(here.clone())
    );
    // `/proc` did not: the shell is what is left
    assert_eq!(prefer_cwd(None, Some(here_s)), Some(here.clone()));
    // and a path that no longer exists does not become a cwd
    assert_eq!(prefer_cwd(None, Some("/nope/nope/nope")), None);
    assert_eq!(prefer_cwd(None, None), None);
}

/// The title tortty invents for a directory: `~` at home, `/` at the root, the
/// last component anywhere else. The comparison is by `Path`, so a sibling whose
/// name merely starts with the same letters (`/home/user2`) is a different
/// directory — and the username, which says nothing about where you are, never
/// becomes the title of your own home.
#[test]
fn a_directory_in_the_title_says_where_it_is() {
    let home = std::path::Path::new("/home/user");
    let t = |p: &str| dir_title(std::path::Path::new(p), Some(home));
    assert_eq!(t("/home/user"), Some("~".to_string()));
    // a trailing slash is the same directory, not a different one
    assert_eq!(
        dir_title(
            std::path::Path::new("/home/user/"),
            Some(std::path::Path::new("/home/user"))
        ),
        Some("~".to_string())
    );
    // everything else keeps the basename it always had
    assert_eq!(t("/home/user/project"), Some("project".to_string()));
    assert_eq!(
        t("/home/user/dados/desenv/gh/tortty"),
        Some("tortty".to_string())
    );
    assert_eq!(t("/home/user2/project"), Some("project".to_string()));
    assert_eq!(t("/tmp/x"), Some("x".to_string()));
    // the root has no last component, and it says so
    assert_eq!(t("/"), Some("/".to_string()));
    // without a home there is nothing to call `~`
    assert_eq!(
        dir_title(std::path::Path::new("/home/user"), None),
        Some("user".to_string())
    );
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
