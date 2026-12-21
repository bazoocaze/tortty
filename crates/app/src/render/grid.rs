//! Grid state and painting: `Target` (the frame instance lists and their split
//! points), `RowCache` (the per-row cache, its signature, search marks and link
//! runs) and the `GridPainter` that fills a row through a reused `CellCtx`.

use tortty_core::cell::{Cell, INV};
use tortty_core::config::Ligatures;
use tortty_core::select::Rect;
use tortty_core::{Color, Term};

use crate::damage::{Damage, Signature};
use crate::glyph::Fonts;
use crate::shape::Shaper;
use crate::view::{Blink, SearchView};

use super::glyphs::Glyphs;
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
    fn clear(&mut self) {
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
struct RowQuads {
    mask: Vec<Instance>,
    emoji: Vec<Instance>,
}

/// Is the cell inverted on this row/column? `SGR 7` always inverts; the
/// selection inverts whatever is inside it.
#[inline]
fn is_swap(cell: &Cell, sel: Option<Rect>, y: usize, x: usize) -> bool {
    let inv = cell.flags & INV != 0;
    let inside = sel.is_some_and(|s| {
        // a rectangle cuts the same columns on every row; a flow selection only
        // cuts the first and the last one (`B5`)
        let in_cols = if s.block {
            x >= s.c1 && x <= s.c2
        } else {
            x >= (if y == s.r1 { s.c1 } else { 0 })
                && x <= (if y == s.r2 { s.c2 } else { usize::MAX })
        };
        y >= s.r1 && y <= s.r2 && in_cols
    });
    inv ^ inside
}

/// Does this glyph exist to touch the one in the neighbour cell?
///
/// Box drawing (`─ ┼ │`, what `mc`, `vim` and DEC graphics draw) and block
/// elements (`▀ ▄ █`, the quote bar of `git` and of `vim`) are meant to tile; the
/// rest of the text has no such intention and stays where the advance puts it.
fn tiles(ch: char) -> bool {
    matches!(ch, '\u{2500}'..='\u{257f}' | '\u{2580}'..='\u{259f}')
}

/// The per-cell state the painter reuses from cell to cell (and across rows and
/// frames, since it lives in the cache): the search mark of the cell, its
/// inversion, and the cluster text plus combining marks of its tail.
struct CellCtx {
    /// 0 = ordinary cell, 1 = a match, 2 = the current match (`M-D`).
    mark: u8,
    /// The cell is inverted (SGR 7 or the selection, never on a match).
    swap: bool,
    /// The whole grapheme cluster of the cell being painted (`B66`): the base and
    /// everything the row keeps beside it. Empty for a cell with no tail, which
    /// is almost every cell.
    cluster: String,
    /// How many codepoints the cell has beside its base, so the cluster path is
    /// not even looked for when there are none.
    n_tail: usize,
    /// Combining marks of the cell being painted (`M-U`), and how many.
    marks: [char; tortty_core::grid::MAX_MARKS],
    n_marks: usize,
}

impl CellCtx {
    fn new() -> CellCtx {
        CellCtx {
            mark: 0,
            swap: false,
            cluster: String::new(),
            n_tail: 0,
            marks: ['\0'; tortty_core::grid::MAX_MARKS],
            n_marks: 0,
        }
    }

    /// Fills what drawing needs from a cell and its tail (`B66`): the cluster as
    /// text, and how many of its codepoints are plain combining marks. A joiner,
    /// a selector, a keycap, a skin tone or a joined member is **not** a mark —
    /// painting those over the base is what drew a square beside the hand.
    fn set_cell(&mut self, cell: Cell, tail: &[char], mark: u8, swap: bool) {
        self.mark = mark;
        self.swap = swap;
        self.n_tail = tail.len();
        self.cluster.clear();
        if tail.is_empty() {
            self.n_marks = 0;
            return;
        }
        self.cluster.push(cell.ch);
        self.cluster.extend(tail.iter());
        let mut n = 0;
        for ch in tail.iter().filter(|c| tortty_core::grid::is_mark(**c)) {
            if n == tortty_core::grid::MAX_MARKS {
                break;
            }
            self.marks[n] = *ch;
            n += 1;
        }
        self.n_marks = n;
    }
}

/// Per-row cache of the grid: the painted quads of each row, the signature of the
/// last frame, the search marks (`M-D`), the plain-text links (`B69`) and the
/// reused per-cell scratch.
pub(super) struct RowCache {
    /// Grid instances, kept **per row**: only the dirty row is rebuilt
    /// (A17/G17). The final list is their concatenation plus the images, the
    /// chrome and the cursor, in blend order.
    per_line: Vec<RowQuads>,
    /// Signature of the last frame: what changed on the whole screen (see
    /// `damage`).
    signature: Signature,
    /// `M-D`: 0 = ordinary cell, 1 = a match, 2 = the current match. Rebuilt with
    /// the frame, indexed `row * cols + col`.
    marks: Vec<u8>,
    /// The `cols` the mask was built with (not the signature's: the rows are
    /// painted before the signature is stored).
    marks_cols: usize,
    /// `B69`: the plain-text links of the visible window, as `(col, end)` per view
    /// row. Rebuilt with the frame and only while Ctrl is held — the modifier that
    /// both underlines and opens them.
    row_links: Vec<Vec<(u32, u32)>>,
    /// The per-cell scratch, kept here so the cluster capacity survives cells,
    /// rows and frames.
    cell: CellCtx,
}

impl RowCache {
    pub(super) fn new() -> RowCache {
        RowCache {
            per_line: Vec::new(),
            signature: Signature::default(),
            marks: Vec::new(),
            marks_cols: 0,
            row_links: Vec::new(),
            cell: CellCtx::new(),
        }
    }

    /// Damage decision for this frame against the stored signature, plus whether
    /// the signature changed (for `all_reason`).
    pub(super) fn decide(
        &mut self,
        signature: &Signature,
        global: bool,
        dirty: &[bool],
        rows: usize,
    ) -> (Damage, bool) {
        let changed = self.signature != *signature;
        let damage = crate::damage::decide(signature, &mut self.signature, global, dirty, rows);
        (damage, changed)
    }

    /// Resets the cache when the grid changed size (no reusing the old span);
    /// returns whether the caller has to rebuild every row.
    pub(super) fn prepare(&mut self, rows: usize) -> bool {
        if self.per_line.len() == rows {
            return false;
        }
        self.per_line = vec![RowQuads::default(); rows];
        true
    }

    /// `B69`: the plain-text links of the visible window, into `row_links`.
    ///
    /// One scan per frame, over the rows in sight, and only while Ctrl is held.
    /// Nothing is kept across frames because the text underneath changes without
    /// telling the renderer — a stale underline over the wrong cells is worse than
    /// a scan of fifty rows.
    pub(super) fn scan_links(&mut self, rows: &[&tortty_core::grid::Row]) {
        if self.row_links.len() == rows.len() {
            for slot in &mut self.row_links {
                slot.clear();
            }
        } else {
            self.row_links.clear();
            self.row_links.resize(rows.len(), Vec::new());
        }
        for link in tortty_core::links::scan(rows) {
            for run in link.runs {
                if let Some(slot) = self.row_links.get_mut(run.row) {
                    let start = u32::try_from(run.col).unwrap_or(u32::MAX);
                    let end = u32::try_from(run.col.saturating_add(run.len)).unwrap_or(u32::MAX);
                    slot.push((start, end));
                }
            }
        }
    }

    /// Rows the damage asked for, after rotating the finished rows with the
    /// screen scroll: a full-screen scroll shifts the cache, and only the ones
    /// coming in (top or bottom) need a new glyph. `None` means every row — the
    /// caller walks the rows itself instead of allocating an index vec.
    pub(super) fn rebuild_list(&mut self, damage: &Damage, shift: isize) -> Option<Vec<usize>> {
        let Damage::Rows(lines) = damage else {
            return None;
        };
        let mut rebuild = lines.clone();
        if shift != 0 {
            let n = shift.unsigned_abs().min(self.per_line.len());
            for _ in 0..n {
                if shift > 0 {
                    self.per_line.remove(0);
                    self.per_line.push(RowQuads::default());
                } else {
                    self.per_line.pop();
                    self.per_line.insert(0, RowQuads::default());
                }
            }
            // after rotating by `n` rows, the `n` that came in need a new glyph.
            // Before, it was `rebuild.push(len - 1)` **inside** the loop: the
            // index was always the same and only the last row was rebuilt — the
            // others stayed empty (blank spans in the middle of the screen)
            let end = self.per_line.len();
            if shift > 0 {
                rebuild.extend(end - n..end);
            } else {
                rebuild.extend(0..n);
            }
        }
        rebuild.sort_unstable();
        rebuild.dedup();
        Some(rebuild)
    }

    /// The search highlight (`M-D`): builds `marks`/`marks_cols` and returns
    /// whether any cell is marked, so the caller repaints every row with it.
    pub(super) fn set_marks(
        &mut self,
        search: Option<&SearchView>,
        cols: usize,
        rows: usize,
    ) -> bool {
        self.marks = marks(search, cols, rows);
        self.marks_cols = cols;
        self.marks.iter().any(|m| *m != 0)
    }

    /// Paints the rows in `only` (or every row when `None`) into their slots.
    pub(super) fn repaint(
        &mut self,
        painter: &mut GridPainter<'_>,
        rows: &[&tortty_core::grid::Row],
        ctx: RowCtx,
        only: Option<&[usize]>,
    ) {
        let RowCache {
            per_line,
            marks,
            marks_cols,
            row_links,
            cell,
            ..
        } = self;
        let marks_cols = *marks_cols;
        let marks: &[u8] = marks.as_slice();
        let row_links: &[Vec<(u32, u32)>] = row_links.as_slice();
        match only {
            Some(only) => {
                for &y in only {
                    if let Some(row) = rows.get(y) {
                        let mut pen = RowPen {
                            quads: &mut per_line[y],
                            marks,
                            marks_cols,
                            row_links,
                            link_rows: &[],
                            links_on: ctx.links,
                            cell: &mut *cell,
                        };
                        painter.paint_line(&mut pen, row, y, ctx);
                    }
                }
            },
            None => {
                for (y, row) in rows.iter().enumerate() {
                    let mut pen = RowPen {
                        quads: &mut per_line[y],
                        marks,
                        marks_cols,
                        row_links,
                        link_rows: &[],
                        links_on: ctx.links,
                        cell: &mut *cell,
                    };
                    painter.paint_line(&mut pen, row, y, ctx);
                }
            },
        }
    }

    /// Final list in blend order: grid (per row) → images → chrome → cursor →
    /// badge → toast. The finished rows are at y = 0; the vertical position comes
    /// in here, and that is what lets scrolling only shift rows.
    pub(super) fn concat_into(&self, target: &mut Target, chh: f32) {
        target.clear();
        for (y, line) in self.per_line.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)] // rows, far below 2^23
            let dy = y as f32 * chh;
            for inst in &line.mask {
                let mut copies = *inst;
                copies.rect[1] += dy;
                target.mask.push(copies);
            }
            for inst in &line.emoji {
                let mut copies = *inst;
                copies.rect[1] += dy;
                target.emoji.push(copies);
            }
        }
    }
}

/// What the drawing of **one row** needs to know from the frame. It exists so as
/// not to drag five parameters through `build` → `rebuild_list` → `paint_line`.
#[derive(Clone, Copy)]
pub(super) struct RowCtx {
    pub(super) cols: usize,
    pub(super) sel: Option<Rect>,
    pub(super) blink: Blink,
    /// Cursor cell, when it is in this view (breaks the ligature).
    pub(super) cursor: Option<(usize, usize)>,
    /// Ctrl is held: every `OSC 8` link underlines itself, so the reader sees
    /// what a click would open before clicking it.
    pub(super) links: bool,
}

/// The search highlight (`M-D`): the match background and the current one's. The
/// bright amber is the current hit, so `Enter` is visible without reading the bar.
const HIT_BG: (u8, u8, u8) = (0x4a, 0x3d, 0x00);
const CUR_BG: (u8, u8, u8) = (0xd7, 0xa5, 0x00);

/// `row * cols + col` → 0 (none), 1 (a match) or 2 (the current match).
fn marks(search: Option<&SearchView>, cols: usize, rows: usize) -> Vec<u8> {
    let mut m = vec![0u8; cols * rows];
    let Some(sv) = search else {
        return m;
    };
    for &(row, col, len, current) in &sv.hits {
        if row >= rows {
            continue;
        }
        let kind = if current { 2 } else { 1 };
        for c in col..(col + len).min(cols) {
            m[row * cols + c] = kind;
        }
    }
    m
}

/// The cursor breaks the ligature: its cell is shaped on its own, otherwise it
/// paints in the middle of a glyph that covers more than one cell — it is kitty's
/// `disable_ligatures=cursor`. Outside the view (scrolled) there is no cursor.
pub(super) fn break_no_cursor(term: &Term, view_off: usize, rows: usize) -> Option<(usize, usize)> {
    (view_off == 0 && term.cursor_visible && term.cy < rows).then_some((term.cx, term.cy))
}

/// `true` if any visible cell has SGR 5 (only then does the blink phase force
/// the grid to be rebuilt).
pub(super) fn has_blink(rows: &[&tortty_core::grid::Row]) -> bool {
    rows.iter().any(|r| {
        r.cells
            .iter()
            .any(|c| c.flags & tortty_core::cell::BLINK != 0)
    })
}

/// The disjoint `Renderer` borrows the grid painter needs while it fills a row.
/// It never calls a `Renderer` method: that is what lets the cache and the
/// `GridPainter` borrow their fields at the same time.
pub(super) struct GridPainter<'a> {
    pub(super) fonts: &'a Fonts,
    pub(super) shaper: &'a mut Shaper,
    pub(super) glyphs: &'a mut Glyphs,
    pub(super) palette: &'a [(u8, u8, u8)],
    pub(super) fg: (u8, u8, u8),
    pub(super) bg: (u8, u8, u8),
    pub(super) bold_as_bright: bool,
    pub(super) ligatures: Ligatures,
    pub(super) rows_built: &'a mut u64,
    pub(super) cells_built: &'a mut u64,
}

/// The row being painted: the quads being filled plus what the cache lends the
/// cell painter (marks, link runs, `CellCtx`). The row's own link runs are set by
/// `paint_glyphs` once the row index is known.
struct RowPen<'a> {
    quads: &'a mut RowQuads,
    marks: &'a [u8],
    marks_cols: usize,
    row_links: &'a [Vec<(u32, u32)>],
    link_rows: &'a [(u32, u32)],
    links_on: bool,
    cell: &'a mut CellCtx,
}

impl RowPen<'_> {
    /// The mark of one cell: 0 none, 1 a match, 2 the current match (`M-D`).
    fn mark_at(&self, row: usize, col: usize) -> u8 {
        self.marks
            .get(row * self.marks_cols + col)
            .copied()
            .unwrap_or(0)
    }
}

/// `true` when column `x` of the row being painted is inside a plain-text link
/// (`B69`). The runs of a row are few, so the walk beats a search.
fn in_link(links: &[(u32, u32)], x: usize) -> bool {
    let Ok(x) = u32::try_from(x) else {
        return false;
    };
    links.iter().any(|&(start, end)| start <= x && x < end)
}

impl GridPainter<'_> {
    #[inline]
    fn color(&self, c: Color, default: (u8, u8, u8)) -> [f32; 3] {
        let (r, g, b) = tortty_core::color::resolve(c, self.palette, default);
        [
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
        ]
    }

    fn push_rect(&self, pen: &mut RowPen<'_>, x: f32, y: f32, w: f32, h: f32, color: [f32; 4]) {
        let uv = self.glyphs.white_uv();
        pen.quads.mask.push(Instance {
            rect: [x, y, w, h],
            color,
            uv,
        });
    }

    /// The glyph colour of a cell. `M-D`: on the bright amber of the current match
    /// the theme's text colour vanishes, so that glyph goes dark.
    fn ink(&self, mark: u8, fg: Color, swap: bool) -> [f32; 3] {
        if mark == 2 {
            return [0.1, 0.08, 0.0];
        }
        self.color(fg, if swap { self.bg } else { self.fg })
    }

    /// Face and attributes that define a shaping run, plus the inversion
    /// (selection/SGR 7), which swaps the colour and therefore splits runs.
    #[allow(clippy::type_complexity)] // the run key: (face, bold, italic, swap)
    fn style(
        &self,
        cell: &Cell,
        sel: Option<Rect>,
        y: usize,
        x: usize,
    ) -> (Option<usize>, bool, bool, bool) {
        let bold = cell.flags & tortty_core::cell::BOLD != 0;
        let italic = cell.flags & tortty_core::cell::ITALIC != 0;
        (
            self.fonts.face_of(cell.ch, bold, italic),
            bold,
            italic,
            is_swap(cell, sel, y, x),
        )
    }

    /// Glyphs and decoration of one row, grouped into **runs** of the same face
    /// and style: it is the run context that makes the font swap each cell's
    /// glyph for the ligature piece (`calt`). A single-cell run has no context
    /// and goes straight through the font chain — that is the case of whoever
    /// paints cell by cell (doom-fire: 2400 runs of 1).
    fn paint_glyphs(
        &mut self,
        pen: &mut RowPen<'_>,
        row: &tortty_core::grid::Row,
        y: usize,
        ctx: RowCtx,
    ) {
        let RowCtx {
            cols,
            sel,
            blink,
            cursor,
            ..
        } = ctx;
        let row_links = pen.row_links;
        pen.link_rows = row_links.get(y).map_or(&[][..], Vec::as_slice);
        // `y` here is the grid index (selection and cursor), **not** pixels: the
        // vertical position comes in `concat_into`. Adding `y * ch` in both
        // places painted row `r` at `2r` (A17 after per-row cache)
        let py = 0.0;
        let limit = cols.min(row.cells.len());
        let mut x = 0usize;
        while x < limit {
            let cell = row.cells[x];
            if cell.is_cont() || (cell.flags & tortty_core::cell::BLINK != 0 && !blink.phase) {
                x += 1;
                continue;
            }
            let (face, bold, italic, swap) = self.style(&cell, sel, y, x);
            let mut cells = vec![x];
            let mut text = String::new();
            text.push(cell.ch);
            let mut end = x + 1;
            while end < limit {
                let c2 = row.cells[end];
                if c2.is_cont() {
                    // half of a wide character belongs to the character
                    end += 1;
                    continue;
                }
                if c2.flags & tortty_core::cell::BLINK != 0 && !blink.phase {
                    break;
                }
                // the cursor breaks the run (see `cursor` in build)
                if cursor == Some((end, y)) || cursor == Some((end.wrapping_sub(1), y)) {
                    break;
                }
                if self.style(&c2, sel, y, end) != (face, bold, italic, swap) {
                    break;
                }
                cells.push(end);
                text.push(c2.ch);
                end += 1;
            }
            let glyphs = match face {
                Some(face) if cells.len() > 1 => {
                    let cw = self.fonts.cw;
                    let px = self.fonts.px;
                    let plan = self.shaper.plan(
                        self.fonts.face(face),
                        &text,
                        &cells,
                        self.ligatures,
                        cw,
                        px,
                    );
                    plan.map(|p| (face, p))
                },
                _ => None,
            };
            for (i, &cx) in cells.iter().enumerate() {
                let c = row.cells[cx];
                let glyph = match &glyphs {
                    Some((face, plan)) => plan.piece_at(i).map(|p| (*face, p.gid, p.x)),
                    None => None,
                };
                let mark = pen.mark_at(y, cx);
                let swap = mark == 0 && is_swap(&c, sel, y, cx);
                // the whole cluster for shaping (`B66`), and — of it — only the
                // plain combining marks to paint one over the other (`M-U`)
                pen.cell.set_cell(c, row.tail_at(cx), mark, swap);
                self.draw_cell(pen, &c, cx, py, glyph);
            }
            x = end;
        }
    }

    /// Glyph + decoration of one cell. The order here is the blend order:
    /// everything of the text comes before the cursor.
    /// `glyph` = glyph already resolved by shaping (`face`, `gid`, offset in px).
    /// `None` means resolve the character through the chain — the single-cell run
    /// path; a shaping glyph that does not draw also falls back to the chain.
    fn draw_cell(
        &mut self,
        pen: &mut RowPen<'_>,
        cell: &Cell,
        x: usize,
        py: f32,
        glyph: Option<(usize, u16, f32)>,
    ) {
        use tortty_core::cell::{
            BOLD, FAINT, ITALIC, OVERLINE, STRIKE, UL_CURLY, UL_DASHED, UL_DOTTED, UL_DOUBLE,
        };
        let cw = self.fonts.cw;
        let chh = self.fonts.ch;
        let ascent = self.fonts.ascent;
        let swap = pen.cell.swap;
        // `bold_as_bright` (opt-in): the glyph of a bold cell in the low half of
        // the palette takes the bright half — the swapped (reverse video) cell
        // keeps the palette as it is, because there the glyph colour is the
        // background
        let mut fg = cell.fg;
        if self.bold_as_bright && cell.flags & BOLD != 0 {
            fg = tortty_core::color::bright(fg);
        }
        let fg = if swap { cell.bg } else { fg };
        let mut c = self.ink(pen.cell.mark, fg, swap);
        // faint: the same tone with less opacity (Pango used alpha 0.55)
        let alpha = if cell.flags & FAINT != 0 { 0.55 } else { 1.0 };

        self.paint_glyph(pen, cell, x, py, glyph, [c[0], c[1], c[2], alpha]);

        // `M-U`: a combining mark has no cell of its own — it is drawn over the
        // one it follows, at the same origin, which is where the font put it
        if pen.cell.n_marks > 0 {
            let bold = cell.flags & BOLD != 0;
            let italic = cell.flags & ITALIC != 0;
            self.paint_marks(pen, x, py, [c[0], c[1], c[2], alpha], bold, italic);
        }

        // decoration colour: the text one, except SGR 58 (which does not invert)
        if cell.ul_color != Color::Default {
            c = self.color(cell.ul_color, self.fg);
        }
        if cell.ul != tortty_core::cell::UL_NONE {
            let base = py + ascent + 1.0;
            let line = |r: &mut Self, p: &mut RowPen<'_>, x0: f32, w: f32, y: f32, h: f32| {
                r.push_rect(p, x0, y, w, h, [c[0], c[1], c[2], 1.0]);
            };
            match cell.ul {
                UL_DOUBLE => {
                    line(self, pen, x as f32 * cw, cw, base, 1.0);
                    line(self, pen, x as f32 * cw, cw, base + 2.0, 1.0);
                },
                UL_CURLY => {
                    // sinusoidal approximation in 4 pieces; there is no curved
                    // geometry in the rectangle pipeline
                    for k in 0..4 {
                        let dy = if k % 2 == 0 { 0.0 } else { 1.5 };
                        line(
                            self,
                            pen,
                            x as f32 * cw + k as f32 * cw / 4.0,
                            cw / 4.0,
                            base + dy,
                            1.5,
                        );
                    }
                },
                UL_DOTTED => {
                    let mut dx = 0.0;
                    while dx + 1.0 <= cw {
                        line(self, pen, x as f32 * cw + dx, 1.0, base, 1.5);
                        dx += 3.0;
                    }
                },
                UL_DASHED => {
                    let mut dx = 0.0;
                    while dx + 2.0 <= cw {
                        line(self, pen, x as f32 * cw + dx, 2.0, base, 1.5);
                        dx += 4.0;
                    }
                },
                _ => line(self, pen, x as f32 * cw, cw, base, 1.0), // UL_SINGLE
            }
        }

        // strike at the middle of the x height (not the middle of the cell: the
        // empty descender would leave the line too high)
        if cell.flags & STRIKE != 0 {
            let y = py + ascent - chh * 0.18;
            self.push_rect(pen, x as f32 * cw, y, cw, 1.0, [c[0], c[1], c[2], 1.0]);
        }
        if cell.flags & OVERLINE != 0 {
            self.push_rect(
                pen,
                x as f32 * cw,
                py + 1.0,
                cw,
                1.0,
                [c[0], c[1], c[2], 1.0],
            );
        }
        // `OSC 8` link, or the URL the text spells (`B69`): the underline is the
        // only thing that says "this text is a link", and it is drawn while Ctrl
        // is held — the modifier that opens it. A cell with an underline of its
        // own keeps its style.
        if pen.links_on
            && cell.ul == tortty_core::cell::UL_NONE
            && (cell.link != 0 || in_link(pen.link_rows, x))
        {
            self.push_rect(
                pen,
                x as f32 * cw,
                py + ascent + 1.0,
                cw,
                1.0,
                [c[0], c[1], c[2], 1.0],
            );
        }
    }

    /// The glyph of one cell, with the two special cases it has: the half-pixel
    /// overlap that makes box-drawing neighbours meet, and the placeholder cell,
    /// whose private-use glyph is not drawn at all because an image goes there.
    fn paint_glyph(
        &mut self,
        pen: &mut RowPen<'_>,
        cell: &Cell,
        x: usize,
        py: f32,
        glyph: Option<(usize, u16, f32)>,
        colour: [f32; 4],
    ) {
        let cw = self.fonts.cw;
        let ascent = self.fonts.ascent;
        let alpha = colour[3];
        let bold = cell.flags & tortty_core::cell::BOLD != 0;
        let italic = cell.flags & tortty_core::cell::ITALIC != 0;
        // the placeholder cell is a pixel of an image (`M-L`), which the image
        // pass draws over it: the glyph itself would be a box
        if cell.ch == ' ' || cell.ch == tortty_core::placeholder::PLACEHOLDER {
            return;
        }
        let quad = if pen.cell.n_tail > 0 {
            self.glyphs
                .cluster_quad(self.fonts, &pen.cell.cluster, bold, italic)
        } else {
            None
        }
        .or_else(|| glyph.and_then(|(face, gid, _)| self.glyphs.quad_gid(self.fonts, face, gid)))
        .or_else(|| self.glyphs.quad(self.fonts, cell.ch, bold, italic));
        let desloc = glyph.map_or(0.0, |(_, _, dx)| dx);
        let Some(q) = quad else {
            return;
        };
        let mut gx = x as f32 * cw + desloc + q.left as f32;
        let mut gw = q.w as f32;
        // Box drawing and block elements are the glyphs that touch the
        // neighbour's ink on purpose: at a fractional cell width the antialias of
        // two neighbours meets with less than full ink, and a dim column shows at
        // the seam. The quad goes half a pixel wider on each side, so the two
        // coverages add up instead. A stroke (`│`) does not span the cell and
        // stays where the advance puts it.
        if tiles(cell.ch) && gw >= cw - 1.0 {
            gx -= 0.5;
            gw += 1.0;
        }
        let gy = py + ascent - q.top as f32;
        // colour emoji gets no tinting: only the cell alpha
        let (cor, target) = if q.color {
            ([1.0, 1.0, 1.0, alpha], &mut pen.quads.emoji)
        } else {
            (colour, &mut pen.quads.mask)
        };
        target.push(Instance {
            rect: [gx, gy, gw, q.h as f32],
            color: cor,
            uv: q.uv,
        });
    }

    /// The combining marks of the cell being drawn (`M-U`), in `CellCtx`.
    fn paint_marks(
        &mut self,
        pen: &mut RowPen<'_>,
        x: usize,
        py: f32,
        colour: [f32; 4],
        bold: bool,
        italic: bool,
    ) {
        let cw = self.fonts.cw;
        let ascent = self.fonts.ascent;
        for i in 0..pen.cell.n_marks {
            let ch = pen.cell.marks[i];
            let Some(q) = self.glyphs.quad(self.fonts, ch, bold, italic) else {
                continue;
            };
            pen.quads.mask.push(Instance {
                rect: [
                    x as f32 * cw + q.left as f32,
                    py + ascent - q.top as f32,
                    q.w as f32,
                    q.h as f32,
                ],
                color: colour,
                uv: q.uv,
            });
        }
    }

    /// Draws **one** grid row (A17/G17: only runs for dirty rows).
    fn paint_line(
        &mut self,
        pen: &mut RowPen<'_>,
        row: &tortty_core::grid::Row,
        y: usize,
        ctx: RowCtx,
    ) {
        pen.quads.mask.clear();
        pen.quads.emoji.clear();
        let RowCtx { cols, sel, .. } = ctx;
        let cw = self.fonts.cw;
        let chh = self.fonts.ch;
        // relative to the top of the grid: whoever adds `y * ch` is `concat_into`
        let py = 0.0;

        // 1) backgrounds, grouped by colour (one instance per run). Inversion
        // (SGR 7) and the selection use the same rule: swap fg/bg and resolve the
        // default through the *other* extreme (otherwise a selection over a cell
        // without colour would not show up).
        let mut x = 0usize;
        while x < cols {
            let cell = match row.cells.get(x) {
                Some(c) => *c,
                None => break,
            };
            // `M-D`: a match overrides the cell's own background, and the current
            // one overrides it with the bright shade
            let mark = pen.mark_at(y, x);
            let swap = mark == 0 && is_swap(&cell, sel, y, x);
            let bg = if swap { cell.fg } else { cell.bg };
            let mut end = x + 1;
            while end < cols {
                let Some(c2) = row.cells.get(end) else { break };
                if pen.mark_at(y, end) != mark {
                    break;
                }
                if mark == 0 && is_swap(c2, sel, y, end) != swap {
                    break;
                }
                let bg2 = if swap { c2.fg } else { c2.bg };
                if mark == 0 && bg2 != bg {
                    break;
                }
                end += 1;
            }
            let hit = match mark {
                2 => Some(CUR_BG),
                1 => Some(HIT_BG),
                _ => None,
            };
            if let Some(h) = hit {
                // 0..=255 to 0.0..=1.0: the same conversion `GridPainter::color` does
                let s = |v: u8| f32::from(v) / 255.0;
                self.push_rect(
                    pen,
                    x as f32 * cw,
                    py,
                    (end - x) as f32 * cw,
                    chh,
                    [s(h.0), s(h.1), s(h.2), 1.0],
                );
            } else if swap || bg != Color::Default {
                let c = self.color(bg, if swap { self.fg } else { self.bg });
                self.push_rect(
                    pen,
                    x as f32 * cw,
                    py,
                    (end - x) as f32 * cw,
                    chh,
                    [c[0], c[1], c[2], 1.0],
                );
            }
            x = end;
        }

        self.paint_glyphs(pen, row, y, ctx);
        *self.rows_built = (*self.rows_built).saturating_add(1);
        *self.cells_built = (*self.cells_built).saturating_add(cols as u64);
    }
}

#[cfg(test)]
mod tests {
    use super::is_swap;
    use tortty_core::cell::Cell;
    use tortty_core::select::Rect;

    /// `B5`: the rectangle inverts the same columns on every one of its rows,
    /// while a flow selection only cuts the first and the last.
    #[test]
    fn a_block_inverts_a_column_and_a_flow_inverts_lines() {
        let cell = Cell::default();
        let block = Rect {
            r1: 1,
            c1: 3,
            r2: 3,
            c2: 5,
            block: true,
        };
        assert!(is_swap(&cell, Some(block), 1, 3));
        assert!(is_swap(&cell, Some(block), 2, 4), "the middle row too");
        assert!(!is_swap(&cell, Some(block), 2, 6), "outside the column");
        assert!(!is_swap(&cell, Some(block), 2, 2), "left of the column");
        assert!(!is_swap(&cell, Some(block), 4, 4), "below the rectangle");
        let flow = Rect {
            block: false,
            ..block
        };
        assert!(
            is_swap(&cell, Some(flow), 2, 4),
            "a flow selection covers the whole middle row"
        );
        assert!(
            is_swap(&cell, Some(flow), 2, 0),
            "even where the block does not reach"
        );
        assert!(
            is_swap(&cell, Some(flow), 2, 6),
            "the middle row of a flow selection is whole"
        );
        assert!(
            !is_swap(&cell, Some(flow), 3, 6),
            "and its last row stops at the end column"
        );
    }
}
