//! Grid state: the frame target (instance lists and their split points) and the
//! per-row cache the grid painter fills.

use super::Instance;

/// The frame instance lists and their split points: grid (per row) → images →
/// chrome → cursor → badge → toast, in blend order.
pub(super) struct Target {
    /// Text, backgrounds, decorations and the mask glyphs.
    pub(super) mask: Vec<Instance>,
    /// The colour glyphs (emoji); they go in their own draw call because the
    /// atlas is RGBA.
    pub(super) emoji: Vec<Instance>,
    /// Where text ends and images come in (images sit above text and below the
    /// cursor/chrome, as in kitty).
    img_split: usize,
    /// Where the **grid's** colour emoji end and the chrome's begin (`B8`): the
    /// chrome is drawn after the grid, so its colour glyphs need their own span,
    /// drawn last.
    emoji_split: usize,
}

impl Target {
    pub(super) fn new() -> Target {
        Target {
            mask: Vec::with_capacity(4096),
            emoji: Vec::new(),
            img_split: 0,
            emoji_split: 0,
        }
    }

    /// Clears both lists. The splits go back to zero because the list lengths
    /// they were cut from are zero too; the caller marks them again after the
    /// grid is concatenated and before the chrome is built.
    pub(super) fn clear(&mut self) {
        self.mask.clear();
        self.emoji.clear();
        self.img_split = 0;
        self.emoji_split = 0;
    }

    pub(super) fn mark_image_split(&mut self) {
        self.img_split = self.mask.len();
    }

    pub(super) fn mark_emoji_split(&mut self) {
        self.emoji_split = self.emoji.len();
    }

    pub(super) fn img_split(&self) -> usize {
        self.img_split
    }

    pub(super) fn emoji_split(&self) -> usize {
        self.emoji_split
    }

    pub(super) fn mask_len(&self) -> usize {
        self.mask.len()
    }

    pub(super) fn emoji_len(&self) -> usize {
        self.emoji.len()
    }
}

/// Instances of one row: the mask (text, background, decoration) and the colour
/// emoji, which goes in its own draw call because it has an RGBA atlas.
#[derive(Default, Clone)]
pub(super) struct RowQuads {
    pub(super) mask: Vec<Instance>,
    pub(super) emoji: Vec<Instance>,
}
