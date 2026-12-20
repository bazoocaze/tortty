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

/// A workspace with one empty tab — no pty, no window: enough for the
/// bookkeeping of the order.
fn workspace(name: &str) -> Workspace {
    Workspace {
        tabs: vec![Tab::new(10, 4)],
        active: 0,
        name: name.to_string(),
    }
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
