//! Image textures, the refusal records, the placeholder cells and the image
//! instance buffer: the GPU side of `M-L` / `U=1`, built by the renderer each
//! frame.

use std::collections::HashMap;

use tortty_core::color::Color;
use tortty_core::graphics::{Format, Image};

use super::{grow_buffer, Instance};
use crate::view::Frame;

/// The GPU pieces a texture needs, carried together so the image methods do
/// not take three parameters each.
#[derive(Clone, Copy)]
pub(super) struct ImgCtx<'a> {
    pub(super) device: &'a wgpu::Device,
    pub(super) queue: &'a wgpu::Queue,
    pub(super) bg: [u8; 3],
}

struct ImgTex {
    version: u64,
    /// The frame the texture was built from (`B2`): an animation changes the
    /// picture without changing the image's `version`.
    frame: u32,
    bind: wgpu::BindGroup,
}

pub(super) struct ImageLayer {
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    buf: wgpu::Buffer,
    cap: usize,
    instances: Vec<Instance>,
    /// Image id of each instance (the texture is bound by id).
    ids: Vec<u32>,
    /// How many of `instances` are drawn **below** the text (`z < 0`).
    below: usize,
    /// Texture per image (id → bind group). The bind group keeps the texture alive.
    cache: HashMap<u32, ImgTex>,
    /// Images that could not be turned into a texture, with the `(version,
    /// frame)` that failed: without it the app would decode the same broken
    /// picture on every frame. `cache` has the same key and holds nothing.
    bad: HashMap<u32, (u64, u32)>,
    /// What the app tells the owner, in a toast, about the pictures it could not
    /// draw: the core speaks for what it refuses on the wire, this speaks for
    /// what the GPU side refuses after that.
    refused: Vec<String>,
}

/// Initial capacity of the image instance buffer, in bytes: one batch of
/// instances without a reallocation.
const INITIAL: usize = 1 << 16;

impl ImageLayer {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let (layout, sampler) = crate::atlas::bind_image(device);
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("img-instances"),
            size: INITIAL as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            layout,
            sampler,
            buf,
            cap: INITIAL,
            instances: Vec::new(),
            ids: Vec::new(),
            below: 0,
            cache: HashMap::new(),
            bad: HashMap::new(),
            refused: Vec::new(),
        }
    }

    pub(super) const fn layout(&self) -> &wgpu::BindGroupLayout {
        &self.layout
    }

    pub(super) const fn sampler(&self) -> &wgpu::Sampler {
        &self.sampler
    }

    pub(super) const fn below(&self) -> usize {
        self.below
    }

    pub(super) const fn len(&self) -> usize {
        self.instances.len()
    }

    /// Builds the instances of the visible images and guarantees each texture.
    ///
    /// H12: placement lives in **grid** coordinates, so the row on screen is
    /// `row + view_off` — without that the image stood still while the text
    /// scrolled underneath it.
    pub(super) fn build(&mut self, f: &Frame<'_>, gpu: ImgCtx<'_>, cell: (f32, f32)) {
        let term = f.term;
        let (cw, chh) = cell;
        let view = i32::try_from(f.view_off).unwrap_or(0);
        let lines = i32::try_from(term.rows).unwrap_or(0);
        let cols = term.cols;
        // `M-L`: `z` orders the placements, and the negative ones belong **behind**
        // the text — `below` counts them, and `paint` draws that span first
        let mut placed: Vec<&tortty_core::graphics::Placement> =
            term.graphics.placements().iter().collect();
        placed.sort_by_key(|p| p.z);
        self.below = placed.iter().take_while(|p| p.z < 0).count();
        let mut quads: Vec<(u32, Instance)> = Vec::new();
        for pl in placed {
            // `U=1` placements are prototypes: the grid's `U+10EEEE` cells below
            // decide where the picture goes
            if pl.placeholder {
                continue;
            }
            let y = pl.line + view;
            // off screen (above or below) does not become an instance
            if y >= lines || y + i32::from(pl.rows) <= 0 || usize::from(pl.col) >= cols {
                continue;
            }
            let Some(img) = term.graphics.images().get(&pl.image_id).cloned() else {
                continue;
            };
            if !self.ensure_texture(&img, gpu) {
                continue; // unreadable image (bad PNG) does not bring the frame down
            }
            quads.push((
                pl.image_id,
                Instance {
                    rect: [
                        f32::from(pl.col) * cw + pl.dx as f32,
                        y as f32 * chh + pl.dy as f32,
                        f32::from(pl.cols.max(1)) * cw,
                        f32::from(pl.rows.max(1)) * chh,
                    ],
                    color: [1.0, 1.0, 1.0, 1.0],
                    // `x`/`y`/`w`/`h` of the placement crop the source: the uv
                    // is that rectangle as a fraction of the picture
                    uv: pl.uv((img.width, img.height)),
                },
            ));
        }
        self.placeholder_cells(f, cell, &mut quads, gpu);
        // images the app deleted do not need a live texture, nor a record of why
        // they were not drawn
        self.cache
            .retain(|id, _| term.graphics.images().contains_key(id));
        self.bad
            .retain(|id, _| term.graphics.images().contains_key(id));
        self.ids = quads.iter().map(|(id, _)| *id).collect();
        self.instances = quads.into_iter().map(|(_, i)| i).collect();
        let need = self.instances.len() * std::mem::size_of::<Instance>();
        if let Some(buf) = grow_buffer(gpu.device, &mut self.cap, need, INITIAL, "img-instances") {
            self.buf = buf;
        }
        if need > 0 {
            gpu.queue
                .write_buffer(&self.buf, 0, bytemuck::cast_slice(&self.instances));
        }
    }

    /// `U=1` (`M-L`): a cell holding `U+10EEEE` is one pixel of an image whose
    /// prototype placement says how many cells it spans. The cell's foreground
    /// colour carries the image id, its underline colour the placement id, and the
    /// diacritics the row and column — with the spec's inheritance from the cell
    /// to the left, which is why this walks each row in order.
    fn placeholder_cells(
        &mut self,
        f: &Frame<'_>,
        cell: (f32, f32),
        quads: &mut Vec<(u32, Instance)>,
        gpu: ImgCtx<'_>,
    ) {
        use tortty_core::placeholder::{decode, uv, Cell as Where, PLACEHOLDER};
        let (cw, chh) = cell;
        let view = f.view_off;
        for (row_index, row) in f.term.visible_rows(view).iter().enumerate() {
            // the inheritance is only allowed from a neighbour with the same
            // colours, so the colours are part of what is carried
            let mut prev: Option<(Where, u32, u32)> = None;
            for (col, c) in row.cells.iter().enumerate() {
                if c.ch != PLACEHOLDER {
                    prev = None;
                    continue;
                }
                let id = ink_id(c.fg);
                let pid = ink_id(c.ul_color);
                let inherited = prev
                    .filter(|(_, fg, ul)| *fg == id && *ul == pid)
                    .map(|(cell, _, _)| cell);
                let where_ = decode(row.marks_at(col), inherited);
                prev = Some((where_, id, pid));
                let Some(vpl) = f.term.graphics.placeholder(where_.image(id), pid) else {
                    continue;
                };
                let Some(img) = f.term.graphics.images().get(&vpl.image_id) else {
                    continue;
                };
                if !self.ensure_texture(img, gpu) {
                    continue;
                }
                #[allow(clippy::cast_precision_loss)]
                let rect = [col as f32 * cw, row_index as f32 * chh, cw, chh];
                quads.push((
                    vpl.image_id,
                    Instance {
                        rect,
                        color: [1.0, 1.0, 1.0, 1.0],
                        uv: uv(where_, vpl.cols, vpl.rows),
                    },
                ));
            }
        }
    }

    /// Uploads the image texture if it is not in the cache yet (or if the app
    /// resent it with the same id and the version changed).
    ///
    /// A picture that cannot become a texture is remembered by `(version,
    /// frame)` and said once in `refused`: retrying it every frame costs the
    /// decode again, and saying nothing leaves a hole in the screen with no
    /// explanation.
    fn ensure_texture(&mut self, img: &Image, gpu: ImgCtx<'_>) -> bool {
        if self
            .bad
            .get(&img.id)
            .is_some_and(|bad| *bad == (img.version, img.current()))
        {
            return false;
        }
        if self
            .cache
            .get(&img.id)
            .is_some_and(|t| t.version == img.version && t.frame == img.current())
        {
            return true;
        }
        let Some((w, h, rgba)) = crate::img::compose(img, gpu.bg) else {
            return self.refuse_image(img, &undecoded(img.format));
        };
        // `create_texture` above the adapter's limit is a validation error, and
        // `wgpu`'s default handler panics on one: the picture is refused instead
        let max = gpu.device.limits().max_texture_dimension_2d;
        if w > max || h > max {
            return self.refuse_image(img, &format!("{w}x{h} is above what this GPU takes"));
        }
        let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("img"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * w),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("img-bind"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        self.cache.insert(
            img.id,
            ImgTex {
                version: img.version,
                frame: img.current(),
                bind,
            },
        );
        true
    }

    /// Remembers a picture that cannot be drawn and says why once, in
    /// `refused`. The `(version, frame)` is what makes it once: the same bytes
    /// are not decoded again on the next frame.
    fn refuse_image(&mut self, img: &Image, why: &str) -> bool {
        self.bad.insert(img.id, (img.version, img.current()));
        // the id names the picture for the program, not for the owner: 50 broken
        // pictures with distinct ids would be 50 toasts, and "image 7" answers
        // nothing they can act on. The reason is the whole message, so the box
        // collapses into `(xN)` (`B8`), and the id goes where a program's author
        // looks for it
        crate::log::line(
            crate::log::Level::Info,
            "image",
            &format!("id={} refused: {why}", img.id),
        );
        self.refused.push(why.to_string());
        false
    }

    /// What the GPU side refused to draw since the last call. The app turns each
    /// into a toast: with no notice a picture that does not decode is a hole in
    /// the screen that reads as a broken terminal.
    pub(super) fn take_refused(&mut self) -> Vec<String> {
        std::mem::take(&mut self.refused)
    }

    /// One image span of `buf`: one draw call per image, since each has its own
    /// texture. Does not restore the mask pipeline; `Renderer::paint` calls
    /// `bind_mask` after it.
    pub(super) fn draw(
        &self,
        rp: &mut wgpu::RenderPass<'_>,
        pipeline: &wgpu::RenderPipeline,
        span: std::ops::Range<usize>,
    ) {
        rp.set_pipeline(pipeline);
        rp.set_vertex_buffer(0, self.buf.slice(..));
        for i in span {
            let Some(id) = self.ids.get(i).copied() else {
                break;
            };
            if let Some(t) = self.cache.get(&id) {
                rp.set_bind_group(1, &t.bind, &[]);
                rp.draw(0..6, i as u32..(i as u32 + 1));
            }
        }
    }
}

/// A cell colour read as a number, which is how a placeholder cell names its
/// image (the foreground) and its placement (the underline): true colour carries
/// 24 bits, the palette one byte, and the default colour names nothing.
fn ink_id(colour: Color) -> u32 {
    match colour {
        Color::Rgb(r, g, b) => (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b),
        Color::Idx(i) => u32::from(i),
        Color::Default => 0,
    }
}

/// Why a picture did not become pixels, in the terms the owner can act on: the
/// format is that term, and the id is not (see `refuse_image`). One text per
/// class also means one box per class — the `(xN)` collapse counts the rest.
fn undecoded(format: Format) -> String {
    let what = match format {
        Format::Png => "broken PNG",
        Format::Sixel | Format::SixelAlpha => "a sixel whose walk does not finish",
        Format::Rgb | Format::Rgba => "raw data shorter than its size",
    };
    format!("the picture did not decode ({what})")
}
