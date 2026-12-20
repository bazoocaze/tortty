use super::{glyph_of, KeyIn};
use tortty_core::keymap::{Id, CTRL, SHIFT};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};

/// On ABNT2 the key printed `[` is at the US position of `]`: the press
/// arrives as `{` (Shift) and as `BracketRight`. The chord the user wrote is
/// `[` — the keycap of the layout wins over both (I16).
#[test]
fn the_keycap_of_the_layout_wins_over_the_us_index() {
    let us_index = glyph_of(PhysicalKey::Code(KeyCode::BracketRight));
    assert_eq!(us_index, Some(']'));
    let k = KeyIn {
        named: None,
        character: Some("{"),
        text: Some("{"),
        digit: None,
        keycap: Some('['),
        physical: us_index,
        mods: ModifiersState::CONTROL | ModifiersState::SHIFT,
    };
    let chord = k.chord().unwrap();
    assert_eq!(chord.mods, CTRL | SHIFT);
    assert!(matches!(chord.id, Id::Char('[')));
}

/// With no keycap (Windows, a dead key) the US index is still a name: it is
/// wrong for the layout, but it is the only one left.
#[test]
fn without_a_keycap_the_us_index_is_the_name() {
    let k = KeyIn {
        named: None,
        character: Some("}"),
        text: None,
        digit: None,
        keycap: None,
        physical: Some(']'),
        mods: ModifiersState::CONTROL | ModifiersState::SHIFT,
    };
    assert!(matches!(k.chord().unwrap().id, Id::Char(']')));
}

/// Nothing to name: no keycap, no US index, no character — no chord, and the
/// key goes to the child.
#[test]
fn a_key_without_any_name_is_no_chord() {
    let k = KeyIn {
        named: None,
        character: None,
        text: None,
        digit: None,
        keycap: None,
        physical: None,
        mods: ModifiersState::CONTROL,
    };
    assert!(k.chord().is_none());
}

/// Without a shortcut modifier the shifted character is the truth: the
/// user typing `{` (no chord matches it) is typing `{`. The keycap is not
/// consulted, which is what keeps a `shift+{` binding working.
#[test]
fn without_a_shortcut_the_character_wins() {
    let k = KeyIn {
        named: None,
        character: Some("{"),
        text: Some("{"),
        digit: None,
        keycap: Some('['),
        physical: Some('['),
        mods: ModifiersState::SHIFT,
    };
    let chord = k.chord().unwrap();
    assert!(matches!(chord.id, Id::Char('{')));
}
