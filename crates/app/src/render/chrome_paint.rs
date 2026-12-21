//! Chrome drawing: the tab bar, sidebar cards, divider, toast, menu, search
//! bar, badge, scrollbar and cursor, over a `ChromeInk` resolved once per frame.

use tortty_core::term::{sanitize_title, Progress};
use tortty_core::Color;

use super::glyphs::{Glyphs, CORNER};
use super::Instance;
use crate::view::{Frame, MenuView, SearchView, TabInfo, ToastText, WsCard};

/// The scalars the chrome methods read from `Renderer` once per frame.
#[derive(Clone, Copy)]
pub(super) struct ChromeCtx {
    pub(super) bar: f32,
    pub(super) side: f32,
    pub(super) pad: f32,
    pub(super) progress_show: tortty_core::config::ProgressShow,
}

/// The colours the chrome resolves once per frame. All inputs (`palette`, `fg`,
/// `bg`, `cursor`) are fixed for the whole frame, so hoisting is pixel-identical.
pub(super) struct ChromeInk<'a> {
    palette: &'a [(u8, u8, u8)],
    fg: (u8, u8, u8),
    base: [f32; 3],
    ink: [f32; 3],
    dim: [f32; 3],
    /// The menu's disabled row: `toward(base, ink, 0.45)`.
    disabled: [f32; 3],
    /// The menu's and chip's body: `toward(base, ink, 0.14)`.
    surface: [f32; 3],
    /// The menu's row under the pointer: `toward(surface, ink, 0.14)`.
    hover: [f32; 3],
    /// `resolve(Color::Idx(0), palette, bg)`: what the tabs and cards step from.
    bar_face: (u8, u8, u8),
    sel_bg: [f32; 3],
    sel_fg: [f32; 3],
    inactive: (u8, u8, u8),
    cursor_tone: [f32; 3],
    alert: [f32; 3],
    grey: [f32; 3],
    red: [f32; 3],
    amber: [f32; 3],
}

impl<'a> ChromeInk<'a> {
    pub(super) fn new(
        palette: &'a [(u8, u8, u8)],
        fg: (u8, u8, u8),
        bg: (u8, u8, u8),
        cursor: (u8, u8, u8),
    ) -> ChromeInk<'a> {
        let base = tone(palette, Color::Default, bg);
        let ink = tone(palette, Color::Default, fg);
        let dim = [
            ink[0] * 0.78 + base[0] * 0.22,
            ink[1] * 0.78 + base[1] * 0.22,
            ink[2] * 0.78 + base[2] * 0.22,
        ];
        let disabled = toward(base, ink, 0.45);
        let surface = toward(base, ink, 0.14);
        let hover = toward(surface, ink, 0.14);
        let bar_face = tortty_core::color::resolve(Color::Idx(0), palette, bg);
        ChromeInk {
            palette,
            fg,
            base,
            ink,
            dim,
            disabled,
            surface,
            hover,
            bar_face,
            sel_bg: chrome_rgb(SEL_BG),
            sel_fg: chrome_rgb(SEL_FG),
            inactive: INK_INACTIVE,
            cursor_tone: tone(palette, Color::Default, cursor),
            alert: tone(palette, Color::Idx(3), fg),
            grey: tone(palette, Color::Idx(8), fg),
            red: tone(palette, Color::Idx(1), fg),
            amber: tone(palette, Color::Rgb(0xd7, 0xa5, 0x00), fg),
        }
    }

    fn resolve(&self, c: Color, default: (u8, u8, u8)) -> [f32; 3] {
        tone(self.palette, c, default)
    }

    /// The tab or card background and label ink: selected wears `SEL_BG`/`SEL_FG`,
    /// otherwise the body is `bar_face` pulled 14% towards the inactive ink — and
    /// one step more under the pointer.
    fn card_face(&self, active: bool, hover: bool) -> ([f32; 3], [f32; 3]) {
        if active {
            (self.sel_bg, self.sel_fg)
        } else {
            let body = mix(self.bar_face, self.inactive, 0.14);
            let body = if hover {
                mix(body, self.inactive, 0.14)
            } else {
                body
            };
            (chrome_rgb(body), chrome_rgb(self.inactive))
        }
    }
}

fn tone(palette: &[(u8, u8, u8)], c: Color, default: (u8, u8, u8)) -> [f32; 3] {
    let (r, g, b) = tortty_core::color::resolve(c, palette, default);
    [
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
    ]
}

pub(super) struct ChromePainter<'a> {
    ctx: ChromeCtx,
    ink: ChromeInk<'a>,
    mask: &'a mut Vec<Instance>,
    color: &'a mut Vec<Instance>,
    glyphs: &'a mut Glyphs,
    fonts: &'a crate::glyph::Fonts,
}

impl<'a> ChromePainter<'a> {
    pub(super) fn new(
        ctx: ChromeCtx,
        ink: ChromeInk<'a>,
        mask: &'a mut Vec<Instance>,
        color: &'a mut Vec<Instance>,
        glyphs: &'a mut Glyphs,
        fonts: &'a crate::glyph::Fonts,
    ) -> ChromePainter<'a> {
        ChromePainter {
            ctx,
            ink,
            mask,
            color,
            glyphs,
            fonts,
        }
    }

    /// Lays out and draws the chrome of this frame (`M-Q`): the bar and the cards
    /// draw from the scene, and `app.rs` hit-tests the same rects — the drawing
    /// formula and the click formula are one.
    pub(super) fn build_chrome(
        &mut self,
        tabs: Option<&[TabInfo]>,
        sidebar: Option<&[WsCard]>,
        cards_off: usize,
        m: crate::chrome::Metrics,
        divider_hover: bool,
    ) {
        let specs: Vec<crate::chrome::Tab<'_>> = tabs.map_or_default(|list| {
            list.iter()
                .map(|t| crate::chrome::Tab {
                    title: &t.title,
                    alert: t.alert,
                })
                .collect()
        });
        let ws = sidebar.map_or(0, <[WsCard]>::len);
        let layout = crate::chrome::Layout::build(m, &specs, ws, cards_off);
        if let Some(tabs) = tabs {
            self.tabbar(tabs, &specs, &layout);
        }
        if let Some(cards) = sidebar {
            self.sidebar(cards, &layout);
        }
        self.divider(m, divider_hover);
    }

    /// `B101`: the one-cell divider between the sidebar and the grid — a
    /// vertical line in the grid's ink pulled towards its background (30% idle,
    /// 55% while the pointer stands on it or drags it), from the bar's line to
    /// the last grid row. The background is the surface clear; only the line
    /// is an instance.
    fn divider(&mut self, m: crate::chrome::Metrics, hovered: bool) {
        if m.side <= 0.0 || m.cw <= 0.0 {
            return;
        }
        let line = toward(
            self.ink.base,
            self.ink.ink,
            if hovered { 0.55 } else { 0.30 },
        );
        let width = (m.cw / 8.0).round().max(1.0);
        let x = -m.cw / 2.0 - width / 2.0;
        #[allow(clippy::cast_precision_loss)] // rows, far below 2^23
        let height = m.bar + m.rows as f32 * m.ch;
        self.push_rect(x, -m.bar, width, height, [line[0], line[1], line[2], 1.0]);
    }

    /// The bar: one slot per tab, taken from the scene (`M-Q`) — the same rect
    /// the app hit-tests, so a click and a label cannot disagree.
    fn tabbar(
        &mut self,
        tabs: &[TabInfo],
        specs: &[crate::chrome::Tab<'_>],
        layout: &crate::chrome::Layout,
    ) {
        let cw = self.fonts.cw;
        let chh = self.fonts.ch;
        #[allow(clippy::cast_precision_loss)] // columns, far below 2^23
        let total_w = layout.m.cols as f32 * cw;
        let bg = chrome_rgb(self.ink.bar_face);
        // the selected tab wears its own background with a white label now
        // (`SEL_BG`/`SEL_FG` above), not the theme inversion
        // `origin.y` is `pad + bar`: so the bar lands in the reserved strip
        // (and not over the first grid row) it is drawn at y = -bar
        let y0 = -self.ctx.bar;
        self.push_rect(0.0, y0, total_w, chh, [bg[0], bg[1], bg[2], 1.0]);
        for slot in &layout.tabs {
            let Some(t) = tabs.get(slot.i) else {
                continue;
            };
            let Some(spec) = specs.get(slot.i) else {
                continue;
            };
            let [x, y, width, _] = slot.rect;
            // a tab with a notification keeps its colours and carries the bell
            // (`B8`): painting the whole label was louder than the news
            let bell = if t.alert { 2.0 * cw } else { 0.0 };
            let label = crate::chrome::tab_label(slot.i, spec);
            let (bg, fg) = self.ink.card_face(t.ativa, t.hover);
            // one rectangle per tab (not one per letter): the label background is
            // a single piece, and the text is drawn on top of it
            self.push_rect(x, y, width, chh, [bg[0], bg[1], bg[2], 1.0]);
            let text_x = x + bell;
            if t.alert {
                self.chrome_bell(x, y, fg);
            }
            self.chrome_text(&label, text_x, y, fg, width - bell);
            // the bar is one of the two faces of `progress_show`: `title` puts
            // the number on the label instead, and `none` draws nothing
            if let Some(p) = t
                .progress
                .filter(|_| self.ctx.progress_show == tortty_core::config::ProgressShow::Bar)
            {
                let (c, alpha, frac) = progress_ink(p);
                let rgb = self.ink.resolve(c, self.ink.fg);
                self.push_rect(
                    x,
                    y + chh - PROGRESS_H,
                    width * frac,
                    PROGRESS_H,
                    [rgb[0], rgb[1], rgb[2], alpha],
                );
            }
        }
    }

    /// Workspace sidebar (I6): a column on the left with one card per workspace.
    /// It occupies the strip the `origin` reserved (x = -side) and starts on row
    /// 1, together with the tab bar (y = -bar).
    ///
    /// It is drawn from card `off` (`B42`): the list scrolls, so the first card
    /// can start above the column and the last one is cut at the bottom of the
    /// grid — the strip ends there, not at the window's edge.
    fn sidebar(&mut self, cards: &[WsCard], layout: &crate::chrome::Layout) {
        if self.ctx.side <= 0.0 {
            return;
        }
        let chh = self.fonts.ch;
        // the column's bottom, in this coordinate space (y = 0 is the first grid
        // row): the cards and their text are cut here
        let bottom = layout.m.card_bottom();
        for slot in &layout.cards {
            let Some(c) = cards.get(slot.i) else {
                continue;
            };
            let (i, [x0, y0, width, height]) = (slot.i, slot.rect);
            let y1 = y0 + height;
            let (bg, fg) = self.ink.card_face(c.ativa, c.hover);
            self.push_rect(x0, y0, width, y1 - y0, [bg[0], bg[1], bg[2], 1.0]);
            // a text row is drawn only when the whole cell fits: half a glyph
            // at the cut is worse than no glyph
            let fits = |y: f32| y + chh <= bottom;
            // the card is tinted by the alert colour while a notification
            // waits (`M-K`), like a tab label does
            let fg = if c.alert { self.ink.alert } else { fg };
            let (first, second) = card_lines(i + 1, &c.name, &c.title);
            if fits(y0 + 3.0) {
                self.text_line(x0, y0 + 3.0, &first, fg, width);
            }
            // the second row only exists when the first took the name (`B43`):
            // an empty row is not drawn, the card keeps its 2.4-row height
            if !second.is_empty() && fits(y0 + chh + 3.0) {
                self.text_line(x0, y0 + chh + 3.0, &second, fg, width);
            }
            if let Some(p) = c
                .progress
                .filter(|_| self.ctx.progress_show == tortty_core::config::ProgressShow::Bar)
            {
                let (color, alpha, frac) = progress_ink(p);
                // the bar keeps the state's colour even while the card alerts
                // (it used to turn `over` here, which on a dark card was
                // invisible): the yellow text carries the alert, the bar the
                // measure — and the alert tint wins over the white, as agreed
                let rgb = self.ink.resolve(color, self.ink.fg);
                let h = PROGRESS_H.min(y1 - y0);
                self.push_rect(x0, y1 - h, width * frac, h, [rgb[0], rgb[1], rgb[2], alpha]);
            }
        }
    }

    /// One sidebar text row, clipped to the card width.
    fn text_line(&mut self, x0: f32, y: f32, text: &str, fg: [f32; 3], width: f32) {
        let fit = (width / self.fonts.cw).floor().max(1.0) as usize;
        // ellipsis instead of a hard cut: a narrow card does not eat the end of
        // the title without warning
        let text: String = if text.chars().count() > fit {
            let mut t: String = text.chars().take(fit.saturating_sub(1)).collect();
            t.push('…');
            t
        } else {
            text.to_string()
        };
        self.chrome_text(&text, x0 + self.ctx.pad, y, fg, 0.0);
    }

    /// Toast (I12/K13): a box floating over the bottom of the grid, in the
    /// middle, with a title, an optional detail that wraps and an accent bar
    /// telling the three shades apart (receipt, warning, error).
    ///
    /// It sits at the bottom because the top holds the tab bar (the header is
    /// its own); the notice belongs to the terminal, not the program. It
    /// used to be a strip across the last row with the colours inverted — that
    /// erased the line and did not read as an aviso. The box erases only what
    /// it occupies.
    ///
    /// The surface is the theme background pulled 14% towards the foreground,
    /// so it works in a light theme too (it darkens instead of lightening) and
    /// needs no key. Two rects, not one: the opaque background goes first, or
    /// the text underneath would show through the veil.
    pub(super) fn toast(&mut self, t: &ToastText, m: crate::chrome::Metrics) {
        // how far the surface is pulled away from the grid's own colour
        const VEIL: f32 = 0.14;
        // the box's wrap, its width and its place are `chrome::Toast`'s: what is
        // drawn here is what a press tests (`M-Q`)
        let Some(box_) = crate::chrome::Toast::build(m, &t.title, &t.detail) else {
            return;
        };
        let [x1, y1, bw, bh] = box_.rect;
        let base = self.ink.base;
        let ink = self.ink.ink;
        let accent = self.ink.resolve(t.severity.color(), self.ink.fg);
        // the detail is the same ink pulled 22% towards the surface: it recedes
        // in a dark theme and in a light one alike
        let dim = self.ink.dim;
        let edge = [accent[0], accent[1], accent[2], 1.0];
        // `B57`: the box has a rounded corner and a shadow made of two veils, the
        // lighter one a step further out — nested rects cannot be soft, so the
        // softness is the sum of two edges
        let r = CORNER as f32;
        self.rounded_rect(
            x1 - 2.0,
            y1 + 3.0,
            bw + 4.0,
            bh + 4.0,
            r + 2.0,
            [0.0, 0.0, 0.0, 0.10],
        );
        self.rounded_rect(
            x1 - 1.0,
            y1 + 1.0,
            bw + 2.0,
            bh + 2.0,
            r + 1.0,
            [0.0, 0.0, 0.0, 0.12],
        );
        // the border is the ring between two rounded rects, not four 1 px lines
        self.rounded_rect(x1, y1, bw, bh, r, edge);
        self.rounded_rect(
            x1 + 1.0,
            y1 + 1.0,
            bw - 2.0,
            bh - 2.0,
            r - 1.0,
            [base[0], base[1], base[2], 1.0],
        );
        self.rounded_rect(
            x1 + 1.0,
            y1 + 1.0,
            bw - 2.0,
            bh - 2.0,
            r - 1.0,
            [ink[0], ink[1], ink[2], VEIL],
        );
        self.push_rect(x1 + 1.0, y1 + 2.0, crate::chrome::TOAST_BAR, bh - 4.0, edge);
        let (tx, ty) = box_.title_at(m);
        self.chrome_text(&box_.title, tx, ty, ink, 0.0);
        for (i, line) in box_.detail.iter().enumerate() {
            let (lx, ly) = box_.line_at(m, i);
            self.chrome_text(line, lx, ly, dim, 0.0);
        }
    }

    /// The grid's context menu (`M-V`): a chip like the search bar's — the same
    /// opaque surface, so the grid behind it does not read through — with one row
    /// per item and the row under the pointer filled in.
    pub(super) fn menu(&mut self, mv: &MenuView) {
        let cw = self.fonts.cw;
        // the gutter is the box's promise and the label's offset: one number, or
        // a wider box that still draws the text one cell in (which is what it did)
        #[allow(clippy::cast_precision_loss)] // cells, far below 2^23
        let gutter = crate::chrome::MENU_GUTTER_X * cw;
        let [x0, y0, w, _] = mv.layout.rect;
        let ink = self.ink.ink;
        let dim = self.ink.disabled;
        let surface = self.ink.surface;
        let hovered = self.ink.hover;
        let height = mv.layout.rect[3];
        // shadow, body and edge: the same three layers as `chip`, drawn at once
        // because a menu is one box and not a row of boxes
        self.box_layers(x0, y0, w, height, [0.6, 0.6, 0.6], surface);
        for slot in &mv.layout.rows {
            let [x, y, width, h] = slot.rect;
            let Some(label) = mv.layout.items.get(slot.i).map(|i| i.label()) else {
                continue;
            };
            let enabled = mv.enabled.get(slot.i).copied().unwrap_or(false);
            if mv.hover == Some(slot.i) && enabled {
                // the row spans the box's whole width and the 1 px edge is drawn
                // under it: inset by that pixel so the edge survives the fill
                self.push_rect(
                    x + 1.0,
                    y,
                    width - 2.0,
                    h,
                    [hovered[0], hovered[1], hovered[2], 1.0],
                );
            }
            let fg = if enabled { ink } else { dim };
            // `+1.0`: a cell is a fractional number of pixels, and `ceil` is what
            // keeps the last letter of a label from falling off a rounded-down
            // limit — the gutter has the pixel to spare
            self.chrome_text(label, x + gutter, y, fg, width - 2.0 * gutter + 1.0);
        }
    }

    /// The search bar (`M-D`) when there is one, on the grid's bottom row.
    pub(super) fn search(&mut self, search: Option<&SearchView>, m: crate::chrome::Metrics) {
        if let Some(sv) = search {
            self.search_bar(sv, m);
        }
    }

    /// The search bar (`M-D`): two chips on the grid's bottom row, `[find:
    /// query_ ]` and `[ 1/3 ]`. The brackets are text, so the shape reads the same
    /// at any cell width; the surface is opaque and one step off the grid's, which
    /// is what keeps it from blending into the background behind it.
    fn search_bar(&mut self, sv: &SearchView, m: crate::chrome::Metrics) {
        let (cols, rows) = (m.cols, m.rows);
        let cw = self.fonts.cw;
        let chh = self.fonts.ch;
        let ink = self.ink.ink;
        // the label recedes, the query is the ink, and the cursor is the amber of
        // the current match: the two ends of the search read as one thing
        let dim = self.ink.dim;
        let amber = self.ink.amber;
        let grey = self.ink.grey;
        let red = self.ink.red;
        // `[find: ` + query + `_ ]` is `q + 10` cells; `[ 1/3 ]` is `n + 4`. The
        // chip is exactly as wide as its text: the brackets are the shape, so any
        // padding would double the edge
        let count = sv.count.clone();
        let count_cells = count.as_ref().map_or(0, |c| c.chars().count() + 4);
        let room = cols.saturating_sub(count_cells);
        // a long query keeps its tail, where the cursor is: the head is what a
        // reader can spare
        let mut query: String = sv.query.clone();
        let fits = room.saturating_sub(10);
        if query.chars().count() > fits {
            query = query.chars().skip(query.chars().count() - fits).collect();
        }
        let q = query.chars().count();
        let find_cells = (q + 10).min(room).max(1);
        #[allow(clippy::cast_precision_loss)] // rows, far below 2^23
        let y = rows.saturating_sub(1) as f32 * chh;
        #[allow(clippy::cast_precision_loss)] // columns, far below 2^23
        let (find_w, count_w) = (find_cells as f32 * cw, count_cells as f32 * cw);
        self.chip((0.0, y), (find_w, chh), grey);
        #[allow(clippy::cast_precision_loss)] // columns, far below 2^23
        let x = find_cells as f32 * cw;
        if count.is_some() {
            // a search that found nothing says so in red, not in grey
            let edge = if sv.count.as_deref() == Some("no match") {
                red
            } else {
                grey
            };
            self.chip((x, y), (count_w, chh), edge);
        }
        #[allow(clippy::cast_precision_loss)] // columns, far below 2^23
        let cell = |n: usize| n as f32 * cw;
        self.chrome_text("[", cell(0), y, dim, 0.0);
        self.chrome_text("find: ", cell(1), y, dim, 0.0);
        self.chrome_text(&query, cell(7), y, ink, 0.0);
        self.chrome_text("_", cell(7 + q), y, amber, 0.0);
        self.chrome_text(" ]", cell(8 + q), y, dim, 0.0);
        if let Some(c) = count.as_ref() {
            let edge = if c == "no match" { red } else { ink };
            self.chrome_text("[ ", x, y, grey, 0.0);
            self.chrome_text(c, x + cell(2), y, edge, 0.0);
            self.chrome_text(" ]", x + cell(2) + cell(c.chars().count()), y, grey, 0.0);
        }
    }

    /// A chip: the search bar's surface — a hair of ink over the grid's
    /// background, so it is opaque (nothing behind shows through) and still reads
    /// as chrome, with a 1 px edge to keep the corner crisp.
    fn chip(&mut self, at: (f32, f32), size: (f32, f32), edge: [f32; 3]) {
        let (left, top) = at;
        let (width, height) = size;
        let surface = self.ink.surface;
        self.box_layers(left, top, width, height, edge, surface);
    }

    /// Shadow, edge ring and inner surface of the menu and the chips: one box of
    /// three rounded rects (`B57`), with the same constants in both callers.
    fn box_layers(&mut self, x: f32, y: f32, w: f32, h: f32, edge: [f32; 3], surface: [f32; 3]) {
        let corner = CORNER as f32;
        self.rounded_rect(
            x - 1.0,
            y + 2.0,
            w + 2.0,
            h + 1.0,
            corner + 1.0,
            [0.0, 0.0, 0.0, 0.12],
        );
        self.rounded_rect(x, y, w, h, corner, [edge[0], edge[1], edge[2], 1.0]);
        self.rounded_rect(
            x + 1.0,
            y + 1.0,
            w - 2.0,
            h - 2.0,
            corner - 1.0,
            [surface[0], surface[1], surface[2], 1.0],
        );
    }

    /// Badge in the top-right corner of row 0: the `↑N` history indicator (`D8`).
    pub(super) fn badge(&mut self, text: &str, cols: usize) {
        let cw = self.fonts.cw;
        let chh = self.fonts.ch;
        let n = text.chars().count();
        let x0 = cols.saturating_sub(n + 1);
        let bg = self.ink.ink;
        let fg = self.ink.base;
        self.push_rect(
            x0 as f32 * cw,
            0.0,
            n as f32 * cw,
            chh,
            [bg[0], bg[1], bg[2], 1.0],
        );
        self.chrome_text(text, x0 as f32 * cw, 0.0, fg, 0.0);
    }

    /// Cursor (block, underline or beam) — on top of the text and the images.
    ///
    /// One cursor, two owners: whoever owns it (the program, or copy-mode
    /// while the mode lasts) resolved the cell into `chrome::Cursor`, and this
    /// only turns it into ink. Which owner it is does not reach here.
    pub(super) fn build_cursor(&mut self, frame: &Frame<'_>) {
        let Some(cursor) = frame.cursor else { return };
        if !frame.blink.cursor {
            return;
        }
        let ink = self.ink.cursor_tone;
        // a line or a beam is thinner ink and reads better a shade stronger
        let alpha = match cursor.shape {
            crate::chrome::CursorShape::Block => 0.85,
            crate::chrome::CursorShape::Underline | crate::chrome::CursorShape::Beam => 0.9,
        };
        let rect = cursor.rect;
        self.push_rect(
            rect[0],
            rect[1],
            rect[2],
            rect[3],
            [ink[0], ink[1], ink[2], alpha],
        );
    }

    /// The scrollbar: an 8 px strip on the grid's right edge, drawn only when
    /// there is history to scroll. The thumb is the share of the buffer the view
    /// shows and it sits at the bottom while the view follows the output
    /// (`view_off == 0`). No track frame and a translucent thumb: the strip is
    /// **over** the last column, and a solid one would eat the text under it.
    /// Width lives in `SCROLLBAR_W` because the app hit-tests the same strip.
    pub(super) fn scrollbar(&mut self, f: &Frame<'_>) {
        // the strip and the thumb are `chrome::Scrollbar`'s numbers, the same ones
        // the press that drags it reads (`M-Q`)
        let Some(sb) =
            crate::chrome::Scrollbar::new(f.term.scrollback.len(), f.term.rows, f.view_off)
        else {
            return;
        };
        // B85: on the alt screen the history behind is not the view — the bar
        // would stand over a scroll that goes nowhere (the alt screen's lines
        // never enter it either). Copy-mode is excepted: its wheel walks the
        // history on purpose.
        if f.term.in_alt_screen() && !f.copy {
            return;
        }
        let (track, thumb) = sb.parts(f.metrics);
        let ink = self.ink.ink;
        self.push_rect(
            track[0],
            track[1],
            track[2],
            track[3],
            [ink[0], ink[1], ink[2], 0.10],
        );
        self.push_rect(
            thumb[0],
            thumb[1],
            thumb[2],
            thumb[3],
            [ink[0], ink[1], ink[2], 0.55],
        );
    }

    /// A rounded rectangle: a cross of three rects plus the four corner tiles,
    /// sampled with `u`/`v` mirrored (`B57`).
    // x/y/w/h/r are the four edges and the radius of a rectangle: renaming them
    // only moves the code further from the drawing
    #[allow(clippy::many_single_char_names)]
    fn rounded_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: [f32; 4]) {
        let r = r.min(w / 2.0).min(h / 2.0);
        let Some([u0, v0, u1, v1]) = self.glyphs.corner().filter(|_| r > 0.5) else {
            self.push_rect(x, y, w, h, color);
            return;
        };
        self.push_rect(x + r, y, w - 2.0 * r, h, color);
        self.push_rect(x, y + r, r, h - 2.0 * r, color);
        self.push_rect(x + w - r, y + r, r, h - 2.0 * r, color);
        let tiles = [
            (x, y, [u0, v0, u1, v1]),
            (x + w - r, y, [u1, v0, u0, v1]),
            (x, y + h - r, [u0, v1, u1, v0]),
            (x + w - r, y + h - r, [u1, v1, u0, v0]),
        ];
        for (tx, ty, uv) in tiles {
            self.mask.push(Instance {
                rect: [tx, ty, r, r],
                color,
                uv,
            });
        }
    }

    fn push_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: [f32; 4]) {
        let uv = self.glyphs.white_uv();
        self.mask.push(Instance {
            rect: [x, y, w, h],
            color,
            uv,
        });
    }

    /// Chrome text: **the only place** that draws text outside the grid
    /// (tab bar, sidebar card, history badge, toast).
    ///
    /// Sanitization lives here, not in the caller: that way a new chrome element
    /// inherits the guarantee of not drawing control, zero-width or bidi marks
    /// in the label — that is how the tab title used to show garbage before the
    /// text (B4, 2026-11-04). Advance is always one cell per character;
    /// `width` = 0 means no cap.
    fn chrome_text(&mut self, text: &str, x0: f32, y: f32, fg: [f32; 3], width: f32) {
        let cw = self.fonts.cw;
        let ascent = self.fonts.ascent;
        let limit = if width > 0.0 {
            width.floor()
        } else {
            f32::INFINITY
        };
        for (i, ch) in sanitize_title(text).chars().enumerate() {
            let px = x0 + i as f32 * cw;
            if px + cw > x0 + limit {
                break;
            }
            if ch == ' ' {
                continue;
            }
            if let Some(q) = self.glyphs.quad(self.fonts, ch, false, false) {
                self.mask.push(Instance {
                    rect: [
                        px + q.left as f32,
                        y + ascent - q.top as f32,
                        q.w as f32,
                        q.h as f32,
                    ],
                    color: [fg[0], fg[1], fg[2], 1.0],
                    uv: q.uv,
                });
            }
        }
    }

    /// The bell of a tab with a notification (`B8`), in a two-cell box.
    ///
    /// It comes from the emoji atlas when the font has a colour one, and from the
    /// mask atlas (tinted with `fg`) when it does not — the two targets are what
    /// the frame splits, and nothing here needs to know which font answered.
    fn chrome_bell(&mut self, x: f32, y: f32, fg: [f32; 3]) {
        let cw = self.fonts.cw;
        let ascent = self.fonts.ascent;
        let Some(q) = self.glyphs.quad(self.fonts, '\u{1F514}', false, false) else {
            return;
        };
        // centred in the two cells the label reserved
        let slack = (2.0 * cw - q.w as f32) / 2.0;
        let rect = [
            x + slack.max(0.0) + q.left as f32,
            y + ascent - q.top as f32,
            q.w as f32,
            q.h as f32,
        ];
        if q.color {
            self.color.push(Instance {
                rect,
                color: [1.0, 1.0, 1.0, 1.0],
                uv: q.uv,
            });
        } else {
            self.mask.push(Instance {
                rect,
                color: [fg[0], fg[1], fg[2], 1.0],
                uv: q.uv,
            });
        }
    }
}

/// Height of that bar. Two pixels on the bottom edge: thin enough not to eat the
/// label, and the width is in pixels (37% of a 20-cell tab is 7.4 cells of ink).
const PROGRESS_H: f32 = 2.0;

/// The inactive tab and card wear their own ink now, not the palette's slot 8:
/// the chrome does not follow the terminal palette, so a theme or
/// `bold_as_bright` changing `color8` must not move the labels with it.
const INK_INACTIVE: (u8, u8, u8) = (0x7f, 0x7f, 0x7f);

/// The selected tab and card wear their own background now (`#0f3d22`, picked
/// by the owner in the colour round), not the theme inversion: the label is
/// pure white on it, whatever the palette says.
const SEL_BG: (u8, u8, u8) = (0x0f, 0x3d, 0x22);
const SEL_FG: (u8, u8, u8) = (0xff, 0xff, 0xff);

/// A fixed chrome tone for the shader (the chrome does not follow the
/// terminal palette, and `Color::Default` would resolve to the theme).
fn chrome_rgb(c: (u8, u8, u8)) -> [f32; 3] {
    [
        f32::from(c.0) / 255.0,
        f32::from(c.1) / 255.0,
        f32::from(c.2) / 255.0,
    ]
}

/// The chrome's one step: `base` pulled `t` of the way towards `ink`. The
/// toast's surface and the menu's use the same formula inline; the buttons
/// build on it twice (a step up from the bar, another for the hover), so the
/// arithmetic has one home. `t` in `0.0..=1.0`.
fn mix(base: (u8, u8, u8), ink: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    // a channel, rounded; the result is between both inputs
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn step(b: u8, i: u8, t: f32) -> u8 {
        (f32::from(b) + (f32::from(i) - f32::from(b)) * t).round() as u8
    }
    (
        step(base.0, ink.0, t),
        step(base.1, ink.1, t),
        step(base.2, ink.2, t),
    )
}

/// `mix` for colours that are already resolved, which is what the overlays work
/// in: the same step, on the floats the shader gets. `B82`: the menu's body and
/// the row under the pointer are the two steps the tabs take.
fn toward(base: [f32; 3], ink: [f32; 3], t: f32) -> [f32; 3] {
    [
        base[0] + (ink[0] - base[0]) * t,
        base[1] + (ink[1] - base[1]) * t,
        base[2] + (ink[2] - base[2]) * t,
    ]
}

/// Colour and fill of a progress report: one light tone per state, all opaque
/// (picks of the colour round) — the bar says how far, the bell and the card
/// tint say whether it wants you. A state with no measure fills the tab.
fn progress_ink(p: Progress) -> (Color, f32, f32) {
    let frac = p.pct.map_or(1.0, |pct| f32::from(pct) / 100.0);
    match p.state {
        2 => (Color::Rgb(0xf8, 0x71, 0x71), 1.0, frac),
        4 => (Color::Rgb(0xfc, 0xd3, 0x4d), 1.0, frac),
        3 => (Color::Rgb(0x22, 0xd3, 0xee), 1.0, frac),
        _ => (Color::Rgb(0x4a, 0xde, 0x80), 1.0, frac),
    }
}

/// The two rows of one card (`B43`): the number never stands alone, and the
/// tab title drops to the second row only when an explicit name took the
/// first one. Without a name, the second row is empty — the card keeps its
/// 2.4 rows and the title does not move down for nothing.
fn card_lines(n: usize, name: &str, title: &str) -> (String, String) {
    // a name of spaces is no name: `finish_rename` trims, but the state file
    // is hand-editable
    let name = name.trim();
    if name.is_empty() {
        (format!("{n} {title}"), String::new())
    } else {
        (format!("{n} {name}"), title.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::{card_lines, progress_ink};
    use tortty_core::term::Progress;
    use tortty_core::Color;

    /// The chrome's one step, twice: the inactive button's body is the bar's
    /// black pulled 14% towards the label ink, and the hover is that body
    /// pulled 14% more. Computed, not written: a change in either input moves
    /// both steps with it.
    #[test]
    fn the_button_body_is_two_steps_of_the_same_mix() {
        use super::{mix, INK_INACTIVE};
        let bar = (0, 0, 0); // `color0` as the defaults have it
        let body = mix(bar, INK_INACTIVE, 0.14);
        // one step: 14% of the way on every channel (ink is 0x7f over black)
        assert_eq!(body, (18, 18, 18));
        // two steps: the body pulled 14% again — up, and never past the ink
        let hovered = mix(body, INK_INACTIVE, 0.14);
        assert_eq!(hovered, (33, 33, 33));
        assert!(hovered.0 > body.0 && hovered.0 < INK_INACTIVE.0);
        // the ends hold: no pull is the base, the whole pull is the ink
        assert_eq!(mix(bar, INK_INACTIVE, 0.0), bar);
        assert_eq!(mix(bar, INK_INACTIVE, 1.0), INK_INACTIVE);
    }

    /// `B82`: the menu's row under the pointer is the same two steps the button
    /// takes, on the resolved colours the overlays work in — the surface one step
    /// off the grid, the row one step further, and the row strictly between the
    /// surface and the ink whatever the theme says.
    #[test]
    fn the_menu_row_is_one_step_above_its_surface() {
        use super::toward;
        // a dark base and a light ink, then the reverse: the step follows the
        // two inputs, it is not a constant tint
        for (base, ink) in [
            ([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]),
            ([0.9, 0.9, 0.9], [0.05, 0.05, 0.05]),
        ] {
            let surface = toward(base, ink, 0.14);
            let hovered = toward(surface, ink, 0.14);
            for c in 0..3 {
                assert!((surface[c] - base[c]).abs() > 0.0, "the surface moved");
                assert!(
                    (hovered[c] - surface[c]).abs() > 0.0,
                    "the row moved off the surface"
                );
                // and the second step is smaller, because it starts closer: the
                // row is between the surface and the ink, never past it
                assert!(
                    (hovered[c] - surface[c]).abs() < (surface[c] - base[c]).abs(),
                    "the row is one step, not two"
                );
                assert!(
                    (hovered[c] - ink[c]).abs() < (surface[c] - ink[c]).abs(),
                    "the row is towards the ink"
                );
            }
        }
        // the ends hold like `mix`'s
        assert_eq!(
            toward([1.0, 0.0, 0.5], [0.0, 1.0, 0.5], 0.0),
            [1.0, 0.0, 0.5]
        );
        assert_eq!(
            toward([1.0, 0.0, 0.5], [0.0, 1.0, 0.5], 1.0),
            [0.0, 1.0, 0.5]
        );
    }

    /// `OSC 9;4`: one light tone per state, all opaque, filled by the fraction.
    #[test]
    fn progress_ink_follows_the_state() {
        // the colour round's picks: light green, light red, light yellow
        assert_eq!(
            progress_ink(Progress {
                state: 1,
                pct: Some(37)
            }),
            (Color::Rgb(0x4a, 0xde, 0x80), 1.0, 37.0 / 100.0)
        );
        assert_eq!(
            progress_ink(Progress {
                state: 2,
                pct: Some(50)
            })
            .0,
            Color::Rgb(0xf8, 0x71, 0x71)
        );
        assert_eq!(
            progress_ink(Progress {
                state: 4,
                pct: None
            }),
            (Color::Rgb(0xfc, 0xd3, 0x4d), 1.0, 1.0)
        );
        // indeterminate is opaque too and fills the tab: it does not move,
        // because moving costs a clock and a frame per step
        assert_eq!(
            progress_ink(Progress {
                state: 3,
                pct: None
            }),
            (Color::Rgb(0x22, 0xd3, 0xee), 1.0, 1.0)
        );
        // a state with no fraction still gets a band
        assert_eq!(
            progress_ink(Progress {
                state: 1,
                pct: None
            }),
            (Color::Rgb(0x4a, 0xde, 0x80), 1.0, 1.0)
        );
    }

    #[test]
    fn the_card_never_stands_on_the_number_alone() {
        // renamed: the name takes the first row and the title the second
        assert_eq!(
            card_lines(2, "build", "make"),
            ("2 build".to_string(), "make".to_string())
        );
        // never renamed: the title climbs to the first row and nothing is drawn
        // underneath — no `(3 tabs)`, no placeholder
        assert_eq!(
            card_lines(1, "", "vim ~/.zshrc"),
            ("1 vim ~/.zshrc".to_string(), String::new())
        );
        // the title is whatever `Tab::title` answers, fallback included
        assert_eq!(
            card_lines(3, "", "tortty"),
            ("3 tortty".to_string(), String::new())
        );
        // a name cleared in the rename field is the same as never renamed
        assert_eq!(
            card_lines(4, "   ", "htop"),
            ("4 htop".to_string(), String::new())
        );
        // and the word the column already is does not come back
        for (line, _) in [card_lines(1, "", "tortty"), card_lines(2, "build", "make")] {
            assert!(!line.contains("workspace"), "{line}");
        }
    }
}
