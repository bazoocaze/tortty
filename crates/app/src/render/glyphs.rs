//! Glyph atlas, the colour emoji atlas and the glyph caches: the state and the
//! lookups the grid and the chrome share.

use std::collections::HashMap;

use swash::scale::ScaleContext;

use crate::atlas::{bind_atlas, Atlas};
use crate::glyph::{self, Fonts};

#[derive(Copy, Clone)]
pub(super) struct GlyphQuad {
    pub(super) left: i32,
    pub(super) top: i32,
    pub(super) w: u32,
    pub(super) h: u32,
    pub(super) uv: [f32; 4],
    /// Came from the RGBA atlas (colour emoji) instead of the mask.
    pub(super) color: bool,
}

/// Side of the toast's corner tile, in px (`B57`): the radius and the sample
/// size are the same, so the tile is drawn 1:1 and its antialiasing is not
/// rescaled.
pub(super) const CORNER: u32 = 8;

/// Alpha of a quarter disc filling the top-left of a `CORNER` square, sampled
/// 4×4 per pixel — the corner of every toast box, mirrored to the other three.
fn corner_mask(side: u32) -> Vec<u8> {
    #[allow(clippy::cast_precision_loss)] // 8 px, far below 2^23
    let radius = side as f32;
    let mut out = Vec::with_capacity((side * side) as usize);
    for py in 0..side {
        for px in 0..side {
            let mut inside = 0.0_f32;
            for sy in 0..4 {
                for sx in 0..4 {
                    #[allow(clippy::cast_precision_loss)] // 8 px, far below 2^23
                    let x = px as f32 + (sx as f32 + 0.5) / 4.0;
                    #[allow(clippy::cast_precision_loss)] // 8 px, far below 2^23
                    let y = py as f32 + (sy as f32 + 0.5) / 4.0;
                    let inside_corner = if x <= radius && y <= radius {
                        let (dx, dy) = (x - radius, y - radius);
                        dx * dx + dy * dy <= radius * radius
                    } else {
                        true
                    };
                    if inside_corner {
                        inside += 1.0;
                    }
                }
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // alpha is 0..=255
            out.push((inside / 16.0 * 255.0).round() as u8);
        }
    }
    out
}

/// Upper bound on cached cluster quads: one screen of distinct clusters fits
/// (4K-wide grids keep ~2000 cells), and beyond that the map restarts instead
/// of growing for the life of the session.
const CLUSTER_CACHE_MAX: usize = 4096;

pub(super) struct Glyphs {
    atlas: Atlas,
    /// RGBA atlas of the colour glyphs (emoji). Same shelf as the mask, but
    /// coloured: emoji does not accept tinting.
    emoji: Atlas,
    mask_layout: wgpu::BindGroupLayout,
    mask_bind: wgpu::BindGroup,
    color_bind: wgpu::BindGroup,
    scale_ctx: ScaleContext,
    cache: HashMap<(u8, char), Option<GlyphQuad>>,
    /// Cache of the same glyph resolved by (face, gid) — this is what shaping uses.
    cache_gid: HashMap<(u8, u16), Option<GlyphQuad>>,
    /// Composed cluster glyphs already rasterized, by style and cluster. A family
    /// or a flag repeats on screen (a listing of emoji, a redraw) and shaping is
    /// not free.
    cluster_cache: HashMap<(u8, String), Option<GlyphQuad>>,
    /// `uv` of the corner tile in the mask atlas (`B57`); `None` = the atlas
    /// refused it, and the boxes fall back to square corners.
    toast_corner: Option<[f32; 4]>,
}

impl Glyphs {
    pub(super) fn new(
        device: &wgpu::Device,
        image_layout: &wgpu::BindGroupLayout,
        image_sampler: &wgpu::Sampler,
    ) -> Glyphs {
        let mut atlas = Atlas::new(device);
        // the toast's rounded corner (`B57`): one anti-aliased quarter disc in the
        // mask atlas, sampled mirrored by the four corners of every box drawn
        let toast_corner = atlas.add(CORNER, CORNER, &corner_mask(CORNER));
        let (mask_layout, mask_bind) = bind_atlas(device, &atlas);
        let emoji = Atlas::new_rgba(device);
        // emoji uses the image pipeline (filterable texture), so its bind group
        // has to follow the same layout, not the mask atlas one
        let color_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("emoji-bind"),
            layout: image_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&emoji.view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(image_sampler),
                },
            ],
        });
        Glyphs {
            atlas,
            emoji,
            mask_layout,
            mask_bind,
            color_bind,
            scale_ctx: ScaleContext::new(),
            cache: HashMap::new(),
            cache_gid: HashMap::new(),
            cluster_cache: HashMap::new(),
            toast_corner,
        }
    }

    pub(super) fn mask_layout(&self) -> &wgpu::BindGroupLayout {
        &self.mask_layout
    }

    pub(super) fn mask_bind(&self) -> &wgpu::BindGroup {
        &self.mask_bind
    }

    pub(super) fn color_bind(&self) -> &wgpu::BindGroup {
        &self.color_bind
    }

    pub(super) fn corner(&self) -> Option<[f32; 4]> {
        self.toast_corner
    }

    pub(super) fn white_uv(&self) -> [f32; 4] {
        self.atlas.uv_white
    }

    pub(super) fn flush(&mut self, queue: &wgpu::Queue) {
        self.atlas.flush(queue);
        self.emoji.flush(queue);
    }

    /// Quad from the bitmap, in the right atlas (RGBA for emoji, mask for the
    /// rest). It is the only place that writes to both atlases.
    fn add(&mut self, b: &glyph::GlyphBitmap, color: bool) -> Option<GlyphQuad> {
        let uv = if color {
            self.emoji.add(b.w, b.h, &b.data)
        } else {
            self.atlas.add(b.w, b.h, &b.data)
        }?;
        Some(GlyphQuad {
            left: b.left,
            top: b.top,
            w: b.w,
            h: b.h,
            uv,
            color,
        })
    }

    /// Quad of a glyph **already resolved** by shaping. Cache by (face, gid): the
    /// same glyph can come from different characters and different runs.
    pub(super) fn quad_gid(&mut self, fonts: &Fonts, face: usize, gid: u16) -> Option<GlyphQuad> {
        let key = (face as u8, gid);
        if let Some(v) = self.cache_gid.get(&key) {
            return *v;
        }
        let bitmap = fonts.bitmap_for(&mut self.scale_ctx, face, gid);
        let quad = bitmap.and_then(|(b, color)| self.add(&b, color));
        self.cache_gid.insert(key, quad);
        quad
    }

    /// Quad resolving the character through the font chain (path without
    /// shaping: single-cell run, or a glyph that shaping did not draw).
    pub(super) fn quad(
        &mut self,
        fonts: &Fonts,
        ch: char,
        bold: bool,
        italic: bool,
    ) -> Option<GlyphQuad> {
        // the key is the requested style, not the chosen face: the font chain
        // decides the face, and the result already comes resolved
        let key = (u8::from(bold) | (u8::from(italic) << 1), ch);
        if let Some(v) = self.cache.get(&key) {
            return *v;
        }
        let bitmap = fonts.glyph_bitmap(&mut self.scale_ctx, ch, bold, italic);
        let quad = match bitmap {
            Some((b, color, _, _)) => self.add(&b, color),
            None => None,
        };
        self.cache.insert(key, quad);
        quad
    }

    /// The glyph of a cell's **whole cluster** (`B66`), when a face composes it
    /// into one: a family of four is one picture, not four. `None` when no face
    /// has the ligature, and then the cell is drawn as it was — the base and its
    /// combining marks.
    pub(super) fn cluster_quad(
        &mut self,
        fonts: &Fonts,
        cluster: &str,
        bold: bool,
        italic: bool,
    ) -> Option<GlyphQuad> {
        let key = (
            u8::from(bold) | (u8::from(italic) << 1),
            cluster.to_string(),
        );
        if let Some(hit) = self.cluster_cache.get(&key) {
            return *hit;
        }
        let bitmap = fonts.cluster_bitmap(&mut self.scale_ctx, cluster, bold, italic);
        let quad = bitmap.and_then(|(b, color)| self.add(&b, color));
        // bounded: clearing drops the keys (the bucket array stays) and costs
        // only a re-raster on the next use, never a different pixel
        if self.cluster_cache.len() >= CLUSTER_CACHE_MAX {
            self.cluster_cache.clear();
        }
        self.cluster_cache.insert(key, quad);
        quad
    }
}
