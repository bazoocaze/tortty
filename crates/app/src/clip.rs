//! Clipboard (text only).
//!
//! `arboard` speaks X11 (and Wayland, with the feature) by speaking the protocol
//! directly: it does not link `libX11`. Text only, no image — hence
//! `default-features = false` in `Cargo.toml` (an image would pull
//! tiff/png/jpeg into the binary).
//!
//! The `Clipboard` is created the first time someone uses it, not at start: in a
//! session without a display (or with the server down) the app still opens, and
//! copy/paste only fails when it is actually called.

use crate::platform;

/// What a write to the clipboard did, from the point of view of the caller that
/// has to say something about it. `FailedFirst` and `FailedAgain` are the same
/// failure and different news: a session with no board stays without one, so a
/// drag repeated fifty times is one fact and not fifty lines.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wrote {
    Yes,
    FailedFirst,
    FailedAgain,
}

pub struct Clip {
    board: Option<arboard::Clipboard>,
    /// The other connection, made the first time a picture is copied: it serves
    /// the CLIPBOARD from its own thread while the app runs.
    picture: Option<clipboard_rs::ClipboardContext>,
    gone: bool,
}

impl Clip {
    pub fn new() -> Clip {
        Clip {
            board: None,
            picture: None,
            gone: false,
        }
    }

    fn board(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.board.is_none() {
            self.board = arboard::Clipboard::new().ok();
        }
        self.board.as_mut()
    }

    /// The decision, kept apart from the board so it can be tested: a failure is
    /// news only when the answer before it was a success.
    fn note(&mut self, ok: bool) -> Wrote {
        let was_gone = self.gone;
        self.gone = !ok;
        match (ok, was_gone) {
            (true, _) => Wrote::Yes,
            (false, false) => Wrote::FailedFirst,
            (false, true) => Wrote::FailedAgain,
        }
    }

    /// Whether the board opened at all. An empty clipboard and an absent one are
    /// the same `None` from [`Self::text`], and not the same thing to the owner.
    pub fn available(&mut self) -> bool {
        self.board().is_some()
    }

    /// CLIPBOARD text.
    pub fn text(&mut self) -> Option<String> {
        self.board()?.get_text().ok()
    }

    /// PRIMARY text (the X11 selection). Where the system has no second
    /// selection, this is CLIPBOARD: the seam answers, not a `#[cfg]` here.
    pub fn primary_text(&mut self) -> Option<String> {
        if !platform::has_primary() {
            return self.text();
        }
        platform::primary_get(self.board()?)
    }

    /// CLIPBOARD, as `image/png`. The bytes are not touched: whoever encodes
    /// them decides the pixels, and a program that already sent a PNG gets back
    /// exactly the file it sent.
    pub fn set_image(&mut self, png: &[u8]) -> Wrote {
        use clipboard_rs::Clipboard as _;
        if self.picture.is_none() {
            self.picture = clipboard_rs::ClipboardContext::new().ok();
        }
        let ok = self
            .picture
            .as_ref()
            .is_some_and(|board| board.set_buffer("image/png", png.to_vec()).is_ok());
        self.note(ok)
    }

    pub fn set(&mut self, text: &str) -> Wrote {
        let ok = self
            .board()
            .is_some_and(|b| b.set_text(text.to_string()).is_ok());
        self.note(ok)
    }

    /// Puts it in PRIMARY (X11) — the "paste with the middle button" — or in
    /// CLIPBOARD where there is no second selection.
    pub fn set_primary(&mut self, text: &str) -> Wrote {
        if !platform::has_primary() {
            return self.set(text);
        }
        let ok = self.board().is_some_and(|b| platform::primary_set(b, text));
        self.note(ok)
    }
}

#[cfg(test)]
mod tests {
    use super::{Clip, Wrote};

    #[test]
    fn a_failure_is_news_only_once() {
        let mut clip = Clip::new();
        assert_eq!(clip.note(false), Wrote::FailedFirst);
        assert_eq!(clip.note(false), Wrote::FailedAgain);
        assert_eq!(clip.note(false), Wrote::FailedAgain);
    }

    #[test]
    fn a_success_makes_the_next_failure_news_again() {
        let mut clip = Clip::new();
        assert_eq!(clip.note(false), Wrote::FailedFirst);
        assert_eq!(clip.note(true), Wrote::Yes);
        assert_eq!(clip.note(false), Wrote::FailedFirst);
    }

    #[test]
    fn a_working_board_never_repeats_itself() {
        let mut clip = Clip::new();
        assert_eq!(clip.note(true), Wrote::Yes);
        assert_eq!(clip.note(true), Wrote::Yes);
    }
}
