//! Renderer: builds instances and draws in a single GPU pass.
//!
//! The **alternation** of background and glyph per run is what used to cost
//! (13.0 ms/frame; 7.9 ms just from grouping runs). Here background and glyph are
//! the same quad instance — there is
//! no alternation to pay for, and a frame costs what building vertices costs
//! (tens of µs), not the drawing.

use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use tortty_core::cell::{Cell, INV};
use tortty_core::config::{Config, Theme};
use tortty_core::select::Rect;
use tortty_core::{Color, Term};
use winit::window::Window;

use crate::atlas::{globals_buffer, globals_layout};
use crate::glyph::Fonts;
use crate::prof;
use crate::view::{Blink, Frame, FrameOutcome, SearchView};

mod chrome_paint;
mod glyphs;
mod images;
use chrome_paint::{ChromeCtx, ChromeInk, ChromePainter};
use glyphs::Glyphs;
use images::{ImageLayer, ImgCtx};

/// Background and foreground used when the configuration says nothing.
pub const BG: (u8, u8, u8) = (0, 0, 0);
pub const FG: (u8, u8, u8) = (214, 214, 214);

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct Instance {
    rect: [f32; 4],
    color: [f32; 4],
    /// u0, v0, u1, v1 — all four equal = solid quad (white pixel).
    uv: [f32; 4],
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

/// Instances of one row: the mask (text, background, decoration) and the colour
/// emoji, which goes in its own draw call because it has an RGBA atlas.
#[derive(Default, Clone)]
struct RowQuads {
    mask: Vec<Instance>,
    emoji: Vec<Instance>,
}

pub struct Renderer {
    pub surface: wgpu::Surface<'static>,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    globals: wgpu::Buffer,
    globals_bind: wgpu::BindGroup,
    inst_buf: wgpu::Buffer,
    inst_cap: usize,
    pub fonts: Fonts,
    /// Shaping per row run (ligatures and whatever else the font does).
    shaper: crate::shape::Shaper,
    /// Ligature mode coming from the configuration.
    ligatures: tortty_core::config::Ligatures,
    /// `bold_as_bright`: bold text on the low half of the palette draws the
    /// bright half (`color::bright`).
    bold_as_bright: bool,
    /// `progress_show`: where the program's progress is drawn (`B47`).
    ///
    /// A field here that comes from the config has **two** readers: this
    /// constructor and `apply_layout`, which is what a reload runs. Missing the
    /// second is invisible — the app's copy of the config already changed, so the
    /// `state` verb reports the new value while the screen keeps the old one.
    progress_show: tortty_core::config::ProgressShow,
    instances: Vec<Instance>,
    pub palette: Vec<(u8, u8, u8)>,
    /// Effective theme (config + defaults); `build` resolves cell by cell.
    pub fg: (u8, u8, u8),
    pub bg: (u8, u8, u8),
    pub cursor: (u8, u8, u8),
    /// Margin in px around the grid (`window_padding_width`).
    pub pad: f32,
    /// Height of the tab bar in px (0 = a single tab, no bar). It pushes the grid
    /// down: the shader's `origin` is `pad + bar`.
    bar: f32,
    /// Width of the workspace sidebar in px (0 = a single workspace). Pushes the
    /// grid right: `origin` becomes `pad + side`.
    side: f32,
    /// Where text ends and images come in (images sit above text and below the
    /// cursor/chrome, as in kitty).
    img_split: usize,
    /// Where the **grid's** colour emoji end and the chrome's begin (`B8`): the
    /// chrome is drawn after the grid, so its colour glyphs need their own span,
    /// drawn last.
    emoji_split: usize,
    img_pipeline: wgpu::RenderPipeline,
    images: ImageLayer,
    glyphs: Glyphs,
    emoji_instances: Vec<Instance>,
    emoji_buf: wgpu::Buffer,
    emoji_cap: usize,
    /// Emoji quads of the row being built (relative y, like the mask).
    emoji_row: Vec<Instance>,
    /// `M-D`: 0 = ordinary cell, 1 = a match, 2 = the current match. Rebuilt with
    /// the frame, indexed `row * cols + col`.
    marks: Vec<u8>,
    /// `B69`: the plain-text links of the visible window, as `(col, end)` per view
    /// row. Rebuilt with the frame and only while Ctrl is held — the modifier that
    /// both underlines and opens them.
    row_links: Vec<Vec<(u32, u32)>>,
    /// The runs of the row `draw_cell` is painting (taken from `row_links`), so the
    /// per-cell test does not carry a sixth parameter like `cur_mark`.
    link_mask: Vec<(u32, u32)>,
    /// The `cols` the mask was built with (not the signature's: the rows are
    /// painted before the signature is stored).
    marks_cols: usize,
    /// Mark of the cell `draw_cell` is painting (the caller knows the row).
    cur_mark: u8,
    /// Combining marks of the cell `draw_cell` is painting (`M-U`), and how many.
    cur_marks: [char; tortty_core::grid::MAX_MARKS],
    n_marks: usize,
    /// The whole grapheme cluster of the cell being painted (`B66`): the base and
    /// everything the row keeps beside it. Empty for a cell with no tail, which
    /// is almost every cell.
    cur_cluster: String,
    /// How many codepoints the cell has beside its base, so the cluster path is
    /// not even looked for when there are none.
    n_tail: usize,
    /// Grid instances, kept **per row**: only the dirty row is rebuilt
    /// (A17/G17). The final list (`instances`) is their concatenation plus the
    /// images, the chrome and the cursor, in blend order.
    per_line: Vec<RowQuads>,
    /// Signature of the last frame: what changed on the whole screen (see
    /// `damage`).
    signature: crate::damage::Signature,
    /// Theme generation: bumps on every `apply_theme` and forces a full rebuild.
    theme_gen: u64,
    /// `state` counters (prof): proof of the damage without looking at the screen.
    pub draw: u64,
    /// Result of the last frame ("drawn"/"skipped"/"occluded"...): the first
    /// question when the window does not update is whether the frame went out.
    pub last: &'static str,
    /// How many frames the surface refused (`Timeout`/`Occluded`) and how many
    /// went out: separates "the app did not draw" from "the app drew and the
    /// surface did not present" — the symptom of a confined environment
    /// (`docs/DEBUG.md`).
    pub skips: u64,
    pub drawn: u64,
    /// Already warned on stderr that the surface is not presenting.
    avisou_skip: bool,
    /// Damage decision of the last frame (`all`/`rows: N`): answers on the spot
    /// why `rows_built` grows too much.
    pub last_damage: String,
    /// How many frames were "everything" and the largest span ever rebuilt:
    /// separates "the damage did not decide" from "it decided and the core
    /// dirtied everything".
    pub frames_all: u64,
    pub rows_max: usize,
    /// Why the last frame was "everything": `global` (core damage) or
    /// `signature` (something full-screen changed). Without it the counter only
    /// says it happened, not who asked for it.
    pub all_reason: &'static str,
    /// Rows and cells the last frames actually rebuilt (`A17`/`G17`): the
    /// proof that partial drawing works, and the numbers the socket publishes.
    pub rows_built: u64,
    pub cells_built: u64,
}

/// Picks the adapter with an explicit rule instead of letting `wgpu` take the
/// first one that shows up.
///
/// Rule: hardware adapter (discrete/integrated/virtual) beats CPU adapter
/// (llvmpipe/lavapipe: VM, remote X, container without `/dev/dri`); on a tie the
/// `wgpu` order wins. The list exists so CPU does not get chosen by accident —
/// and to record what was learned about each backend in DEBUG.md.
///
/// `WGPU_BACKEND` still rules: whoever asked for an explicit backend gets that
/// backend, or the usual error.
fn choose_adapter(
    instance: &wgpu::Instance,
    surface: &wgpu::Surface<'_>,
) -> Result<wgpu::Adapter, String> {
    let request = std::env::var("WGPU_BACKEND").unwrap_or_default();
    let all = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
    let candidates: Vec<wgpu::Adapter> = all
        .into_iter()
        .filter(|a| a.is_surface_supported(surface))
        .collect();
    let de_cpu = |a: &wgpu::Adapter| a.get_info().device_type == wgpu::DeviceType::Cpu;
    let chosen = if request.is_empty() {
        // hardware first; with no hardware, the natural `wgpu` order (Vulkan
        // before GL). GL is not preferred for CPU: in a VM without `/dev/dri`
        // GL/llvmpipe depends on MIT-SHM to reach the window and, when SHM does
        // not work, the window stays empty, while Vulkan/llvmpipe draws through
        // Present.
        candidates
            .iter()
            .find(|a| !de_cpu(a))
            .or_else(|| candidates.first())
    } else {
        candidates.first()
    };
    let chosen = chosen.ok_or_else(|| {
        if candidates.is_empty() {
            "adapter: no adapter supports the surface".to_string()
        } else {
            "adapter: no usable adapter".to_string()
        }
    })?;
    Ok(chosen.clone())
}

impl Renderer {
    #[allow(clippy::too_many_lines)] // GPU setup is one single sequence; splitting does not help
    pub fn new(
        window: &Arc<Window>,
        fonts: Fonts,
        vsync: bool,
        cfg: &Config,
    ) -> Result<Renderer, String> {
        let size = window.inner_size();
        let (w, h) = (size.width.max(1), size.height.max(1));

        // the display handle is not optional for every backend: EGL (GL backend)
        // needs it to match the surface with the display, and without this
        // `WGPU_BACKEND=gl` dies with "gl not compatible with provided
        // surface". Vulkan does not complain, so the defect only shows up on the
        // machine that has no Vulkan — exactly the one that needed GL.
        let instance = wgpu::Instance::new(
            wgpu::InstanceDescriptor::new_with_display_handle_from_env(Box::new(window.clone())),
        );
        let surface = instance
            .create_surface(window.clone())
            .map_err(|e| format!("surface: {e}"))?;
        let adapter = choose_adapter(&instance, &surface)?;
        // which backend/board was chosen: it is the first question when the
        // window does not draw on another machine (see DEBUG.md)
        let info = adapter.get_info();
        eprintln!(
            "tortty: GPU: {:?} {} (driver {})",
            info.backend, info.name, info.driver
        );
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("tortty"),
            required_features: wgpu::Features::empty(),
            // downlevel defaults keep the device portable, but their 2048 px texture
            // limit is smaller than a 4K window: a surface configure above it is a
            // validation error, and wgpu answers a validation error with a panic. The
            // resolution of the adapter is the honest ceiling — the atlas stays at
            // ATLAS_SIZE.
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::default(),
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| format!("device: {e}"))?;

        let caps = surface.get_capabilities(&adapter);
        // non-srgb format: the cell colours are already sRGB and must not be
        // linearized again by the target
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .unwrap_or(caps.formats[0]);
        let present_mode = if vsync {
            wgpu::PresentMode::AutoVsync
        } else {
            wgpu::PresentMode::AutoNoVsync
        };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: w,
            height: h,
            present_mode,
            // explicit `Opaque`: taking the first of the list gave a translucent
            // window on the GL backend (ARGB visual with the background leaking
            // what is behind it). A terminal is opaque; transparency is not
            // parity.
            alpha_mode: if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
                wgpu::CompositeAlphaMode::Opaque
            } else {
                caps.alpha_modes[0]
            },
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("tortty"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });

        let images = ImageLayer::new(&device);
        let glyphs = Glyphs::new(&device, images.layout(), images.sampler());
        let emoji_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("emoji-instances"),
            size: (1 << 16) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let gl = globals_layout(&device);
        let pad = cfg.padding as f32;
        let globals = globals_buffer(&device, w as f32, h as f32, pad);
        let globals_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("globals-bind"),
            layout: &gl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: globals.as_entire_binding(),
            }],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("tortty-layout"),
            bind_group_layouts: &[Some(&gl), Some(glyphs.mask_layout())],
            immediate_size: 0,
        });

        let attrs = [
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 0u64,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 16u64,
                shader_location: 1,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 32u64,
                shader_location: 2,
            },
        ];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("tortty-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Instance>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &attrs,
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        // image pipeline: same globals/atlas layout and the same instance
        // format, only the shader changes (samples RGB instead of the coverage
        // mask)
        let img_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("tortty-image"),
            source: wgpu::ShaderSource::Wgsl(include_str!("image.wgsl").into()),
        });
        let img_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("tortty-image-layout"),
            bind_group_layouts: &[Some(&gl), Some(images.layout())],
            immediate_size: 0,
        });
        let img_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("tortty-image-pipeline"),
            layout: Some(&img_pl),
            vertex: wgpu::VertexState {
                module: &img_shader,
                entry_point: Some("vs_img"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Instance>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &attrs,
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &img_shader,
                entry_point: Some("fs_img"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let inst_cap = 1 << 20;
        let inst_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("instances"),
            size: inst_cap as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Ok(Renderer {
            surface,
            device,
            queue,
            config,
            pipeline,
            globals,
            globals_bind,
            emoji_instances: Vec::new(),
            emoji_buf,
            emoji_cap: 1 << 16,
            emoji_row: Vec::new(),
            marks: Vec::new(),
            marks_cols: 0,
            cur_mark: 0,
            row_links: Vec::new(),
            link_mask: Vec::new(),
            inst_buf,
            inst_cap,
            fonts,
            shaper: crate::shape::Shaper::new(),
            ligatures: tortty_core::config::Ligatures::default(),
            bold_as_bright: cfg.bold_as_bright,
            progress_show: cfg.progress_show,
            instances: Vec::with_capacity(4096),
            palette: cfg.palette256(),
            fg: theme(cfg, cfg.fg, FG),
            bg: theme(cfg, cfg.bg, BG),
            cursor: theme(cfg, cfg.cursor, FG),
            pad: cfg.padding as f32,
            bar: 0.0,
            side: 0.0,
            img_split: 0,
            emoji_split: 0,
            img_pipeline,
            images,
            glyphs,
            cur_marks: ['\0'; tortty_core::grid::MAX_MARKS],
            n_marks: 0,
            cur_cluster: String::new(),
            n_tail: 0,
            per_line: Vec::new(),
            signature: crate::damage::Signature::default(),
            theme_gen: 0,
            draw: 0,
            last: "none",
            skips: 0,
            drawn: 0,
            avisou_skip: false,
            last_damage: String::new(),
            frames_all: 0,
            rows_max: 0,
            all_reason: "",
            rows_built: 0,
            cells_built: 0,
        })
    }

    /// New theme without recreating the GPU (auto-reload and `OSC 4/10/11/12`).
    pub fn apply_theme(&mut self, t: &Theme) {
        // anything that changes cell colour invalidates the damage: the clean
        // rows would keep the old palette
        self.theme_gen = self.theme_gen.wrapping_add(1);
        self.palette = t.palette256();
        self.fg = t.rgb(t.fg, FG);
        self.bg = t.rgb(t.bg, BG);
        self.cursor = t.rgb(t.cursor, FG);
        self.write_globals();
    }

    /// What is not colour: cursor shape, margin and ligatures (only changes per
    /// file).
    pub fn apply_layout(&mut self, cfg: &Config) {
        self.pad = cfg.padding as f32;
        // `progress_show` is drawn with the chrome, which every frame rebuilds, so
        // it takes effect on the next frame; `bold_as_bright` changes the ink of
        // the cells already cached, and those have to be painted again
        self.progress_show = cfg.progress_show;
        if self.bold_as_bright != cfg.bold_as_bright {
            self.bold_as_bright = cfg.bold_as_bright;
            self.theme_gen = self.theme_gen.wrapping_add(1);
        }
        if self.ligatures != cfg.ligatures {
            // a shaped run is per mode: changing the mode invalidates the cache
            self.ligatures = cfg.ligatures;
            self.shaper = crate::shape::Shaper::new();
            // the damage compares `theme_gen`: touching it forces the grid rebuild
            self.theme_gen = self.theme_gen.wrapping_add(1);
        }
        self.write_globals();
    }

    fn write_globals(&self) {
        self.queue.write_buffer(
            &self.globals,
            0,
            bytemuck::cast_slice(&[
                self.config.width as f32,
                self.config.height as f32,
                self.pad + self.side,
                self.pad + self.bar,
            ]),
        );
    }

    /// Reserves the tab bar strip (0 = no bar). Call whenever the number of tabs
    /// changes; the grid already arrives with the height discounted.
    pub fn set_bar(&mut self, h: f32) {
        if (h - self.bar).abs() < 0.01 {
            return;
        }
        self.bar = h;
        self.write_globals();
    }

    /// Reserves the workspace sidebar column (0 = a single workspace).
    pub fn set_side(&mut self, w: f32) {
        if (w - self.side).abs() < 0.01 {
            return;
        }
        self.side = w;
        self.write_globals();
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 || (w == self.config.width && h == self.config.height) {
            return;
        }
        self.config.width = w;
        self.config.height = h;
        self.surface.configure(&self.device, &self.config);
        self.queue.write_buffer(
            &self.globals,
            0,
            bytemuck::cast_slice(&[
                w as f32,
                h as f32,
                self.pad + self.side,
                self.pad + self.bar,
            ]),
        );
    }

    #[inline]
    fn color(&self, c: Color, default: (u8, u8, u8)) -> [f32; 3] {
        let (r, g, b) = tortty_core::color::resolve(c, &self.palette, default);
        [
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
        ]
    }

    fn push_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: [f32; 4]) {
        let uv = self.glyphs.white_uv();
        self.instances.push(Instance {
            rect: [x, y, w, h],
            color,
            uv,
        });
    }

    /// The glyph colour of a cell. `M-D`: on the bright amber of the current match
    /// the theme's text colour vanishes, so that glyph goes dark.
    fn ink(&self, fg: Color, swap: bool) -> [f32; 3] {
        if self.cur_mark == 2 {
            return [0.1, 0.08, 0.0];
        }
        self.color(fg, if swap { self.bg } else { self.fg })
    }

    /// The mark of one cell: 0 none, 1 a match, 2 the current match (`M-D`).
    fn mark_at(&self, row: usize, col: usize) -> u8 {
        self.marks
            .get(row * self.marks_cols + col)
            .copied()
            .unwrap_or(0)
    }

    /// `B69`: the plain-text links of the visible window, into `row_links`.
    ///
    /// One scan per frame, over the rows in sight, and only while Ctrl is held.
    /// Nothing is kept across frames because the text underneath changes without
    /// telling the renderer — a stale underline over the wrong cells is worse than
    /// a scan of fifty rows.
    fn scan_links(&mut self, rows: &[&tortty_core::grid::Row]) {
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

    /// `true` when column `x` of the row being painted is inside a plain-text
    /// link (`B69`). The runs of a row are few, so the walk beats a search.
    fn in_link(&self, x: usize) -> bool {
        let Ok(x) = u32::try_from(x) else {
            return false;
        };
        self.link_mask
            .iter()
            .any(|&(start, end)| start <= x && x < end)
    }

    /// Glyph + decoration of one cell. The order here is the blend order:
    /// everything of the text comes before the cursor.
    /// `glyph` = glyph already resolved by shaping (`face`, `gid`, offset in px).
    /// `None` means resolve the character through the chain — the single-cell run
    /// path; a shaping glyph that does not draw also falls back to the chain.
    fn draw_cell(
        &mut self,
        cell: &Cell,
        x: usize,
        py: f32,
        swap: bool,
        glyph: Option<(usize, u16, f32)>,
        links: bool,
    ) {
        use tortty_core::cell::{
            BOLD, FAINT, ITALIC, OVERLINE, STRIKE, UL_CURLY, UL_DASHED, UL_DOTTED, UL_DOUBLE,
        };
        let cw = self.fonts.cw;
        let chh = self.fonts.ch;
        let ascent = self.fonts.ascent;
        // `bold_as_bright` (opt-in): the glyph of a bold cell in the low half of
        // the palette takes the bright half — the swapped (reverse video) cell
        // keeps the palette as it is, because there the glyph colour is the
        // background
        let mut fg = cell.fg;
        if self.bold_as_bright && cell.flags & BOLD != 0 {
            fg = tortty_core::color::bright(fg);
        }
        let fg = if swap { cell.bg } else { fg };
        let mut c = self.ink(fg, swap);
        // faint: the same tone with less opacity (Pango used alpha 0.55)
        let alpha = if cell.flags & FAINT != 0 { 0.55 } else { 1.0 };

        self.paint_glyph(cell, x, py, glyph, [c[0], c[1], c[2], alpha]);

        // `M-U`: a combining mark has no cell of its own — it is drawn over the
        // one it follows, at the same origin, which is where the font put it
        if self.n_marks > 0 {
            let bold = cell.flags & BOLD != 0;
            let italic = cell.flags & ITALIC != 0;
            self.paint_marks(x, py, [c[0], c[1], c[2], alpha], bold, italic);
        }

        // decoration colour: the text one, except SGR 58 (which does not invert)
        if cell.ul_color != Color::Default {
            c = self.color(cell.ul_color, self.fg);
        }
        if cell.ul != tortty_core::cell::UL_NONE {
            let base = py + ascent + 1.0;
            let line = |r: &mut Self, x0: f32, w: f32, y: f32, h: f32| {
                r.push_rect(x0, y, w, h, [c[0], c[1], c[2], 1.0]);
            };
            match cell.ul {
                UL_DOUBLE => {
                    line(self, x as f32 * cw, cw, base, 1.0);
                    line(self, x as f32 * cw, cw, base + 2.0, 1.0);
                },
                UL_CURLY => {
                    // sinusoidal approximation in 4 pieces; there is no curved
                    // geometry in the rectangle pipeline
                    for k in 0..4 {
                        let dy = if k % 2 == 0 { 0.0 } else { 1.5 };
                        line(
                            self,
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
                        line(self, x as f32 * cw + dx, 1.0, base, 1.5);
                        dx += 3.0;
                    }
                },
                UL_DASHED => {
                    let mut dx = 0.0;
                    while dx + 2.0 <= cw {
                        line(self, x as f32 * cw + dx, 2.0, base, 1.5);
                        dx += 4.0;
                    }
                },
                _ => line(self, x as f32 * cw, cw, base, 1.0), // UL_SINGLE
            }
        }

        // strike at the middle of the x height (not the middle of the cell: the
        // empty descender would leave the line too high)
        if cell.flags & STRIKE != 0 {
            let y = py + ascent - chh * 0.18;
            self.push_rect(x as f32 * cw, y, cw, 1.0, [c[0], c[1], c[2], 1.0]);
        }
        if cell.flags & OVERLINE != 0 {
            self.push_rect(x as f32 * cw, py + 1.0, cw, 1.0, [c[0], c[1], c[2], 1.0]);
        }
        // `OSC 8` link, or the URL the text spells (`B69`): the underline is the
        // only thing that says "this text is a link", and it is drawn while Ctrl
        // is held — the modifier that opens it. A cell with an underline of its
        // own keeps its style.
        if links && cell.ul == tortty_core::cell::UL_NONE && (cell.link != 0 || self.in_link(x)) {
            self.push_rect(
                x as f32 * cw,
                py + ascent + 1.0,
                cw,
                1.0,
                [c[0], c[1], c[2], 1.0],
            );
        }
    }

    /// What the GPU side refused to draw since the last call. The app turns each
    /// into a toast: with no notice a picture that does not decode is a hole in
    /// the screen that reads as a broken terminal.
    pub fn take_refused(&mut self) -> Vec<String> {
        self.images.take_refused()
    }

    /// The glyph of one cell, with the two special cases it has: the half-pixel
    /// overlap that makes box-drawing neighbours meet, and the placeholder cell,
    /// whose private-use glyph is not drawn at all because an image goes there.
    fn paint_glyph(
        &mut self,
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
        let quad = if self.n_tail > 0 {
            self.glyphs
                .cluster_quad(&self.fonts, &self.cur_cluster, bold, italic)
        } else {
            None
        }
        .or_else(|| glyph.and_then(|(face, gid, _)| self.glyphs.quad_gid(&self.fonts, face, gid)))
        .or_else(|| self.glyphs.quad(&self.fonts, cell.ch, bold, italic));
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
            ([1.0, 1.0, 1.0, alpha], &mut self.emoji_row)
        } else {
            (colour, &mut self.instances)
        };
        target.push(Instance {
            rect: [gx, gy, gw, q.h as f32],
            color: cor,
            uv: q.uv,
        });
    }

    /// Fills what drawing needs from a cell's tail (`B66`): the cluster as text,
    /// and how many of its codepoints are plain combining marks. A joiner, a
    /// selector, a keycap, a skin tone or a joined member is **not** a mark —
    /// painting those over the base is what drew a square beside the hand.
    fn set_tail(&mut self, cell: Cell, tail: &[char]) {
        self.n_tail = tail.len();
        self.cur_cluster.clear();
        if tail.is_empty() {
            self.n_marks = 0;
            return;
        }
        self.cur_cluster.push(cell.ch);
        self.cur_cluster.extend(tail.iter());
        let mut n = 0;
        for ch in tail.iter().filter(|c| tortty_core::grid::is_mark(**c)) {
            if n == tortty_core::grid::MAX_MARKS {
                break;
            }
            self.cur_marks[n] = *ch;
            n += 1;
        }
        self.n_marks = n;
    }

    /// The combining marks of the cell being drawn (`M-U`), in `cur_marks`.
    fn paint_marks(&mut self, x: usize, py: f32, colour: [f32; 4], bold: bool, italic: bool) {
        let cw = self.fonts.cw;
        let ascent = self.fonts.ascent;
        for i in 0..self.n_marks {
            let Some(q) = self
                .glyphs
                .quad(&self.fonts, self.cur_marks[i], bold, italic)
            else {
                continue;
            };
            self.instances.push(Instance {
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

    /// Builds the instances of one frame into `instances` and `emoji_instances`,
    /// in blend order: grid rows, images, chrome, scrollbar, cursor, search bar,
    /// badge, toast, menu. Called by `render`.
    #[allow(clippy::too_many_lines)] // the frame walks grid then chrome in paint order; one flag more does not split it
    fn build(&mut self, f: &Frame<'_>) {
        let Frame {
            tab,
            term,
            view_off,
            sel,
            // read whole in `build_cursor`, which needs nothing else
            cursor: _,
            blink,
            toast,
            tabs,
            sidebar,
            cards_off,
            links,
            copy: _,
            search,
            menu,
            metrics,
            ..
        } = *f;
        let cols = term.cols;
        // selection rectangle in the view (stuck to the screen); outside it
        // nothing changes
        let sel = sel.and_then(|s| s.visible(term, view_off));
        let rows = term.visible_rows(view_off);
        let ctx = RowCtx {
            cols,
            sel,
            blink,
            cursor: break_no_cursor(term, view_off, rows.len()),
            links,
        };

        // A17/G17: which rows to rebuild. `blink` only enters the signature if
        // there is a cell with SGR 5 in sight — the cursor blink does not live
        // here.
        let signature = crate::damage::Signature {
            tab,
            cols,
            rows: rows.len(),
            view_off,
            sel,
            links,
            blink: blink.phase && Self::has_blink(&rows),
            theme: self.theme_gen,
            fg: self.fg,
            bg: self.bg,
        };
        let changed = self.signature != signature;
        let damage = crate::damage::decide(
            &signature,
            &mut self.signature,
            // the scroll conflict (went up and down in the same frame) cannot
            // rotate the cache: the row that left does not come back, so only the
            // whole screen solves it (B6)
            term.dirty_all || term.scroll_conflict,
            &term.dirty,
            rows.len(),
        );
        if matches!(damage, crate::damage::Damage::All) {
            self.frames_all = self.frames_all.saturating_add(1);
            self.all_reason = if term.dirty_all {
                "global"
            } else if changed {
                "signature"
            } else {
                "?"
            };
        }
        self.last_damage = match &damage {
            crate::damage::Damage::All => "all".to_string(),
            crate::damage::Damage::Rows(ls) if ls.is_empty() => "rows: 0".to_string(),
            #[allow(clippy::cast_precision_loss)]
            crate::damage::Damage::Rows(ls) if ls.len() > self.rows_max => {
                self.rows_max = ls.len();
                format!("rows: {}", ls.len())
            },
            crate::damage::Damage::Rows(ls) => format!("rows: {}", ls.len()),
        };
        if self.per_line.len().ne(&rows.len()) {
            // grid changed size: no reusing the old span
            self.signature = signature;
            self.per_line = vec![RowQuads::default(); rows.len()];
            for (y, row) in rows.iter().enumerate() {
                self.per_line[y] = self.line(row, y, ctx);
            }
        } else {
            let shift = if term.scroll_conflict {
                0
            } else {
                term.scroll_shift
            };
            self.rebuild_rows(&damage, &rows, ctx, shift);
        }

        self.concat_lines();
        // `M-D`: the matches are a background override on the grid cells, so the
        // mask has to exist before the rows are painted (see `paint_line`)
        self.build_marks(search, &rows, cols, ctx);
        // everything after this point belongs to the chrome, which is drawn on
        // top: the colour glyphs of the chrome are the second half of the list
        self.emoji_split = self.emoji_instances.len();

        // here the grid text ends: the images (H1–H13) come on top of it and
        // below the chrome/cursor, which is kitty's order
        self.img_split = self.instances.len();
        self.images.build(
            f,
            ImgCtx {
                device: &self.device,
                queue: &self.queue,
                bg: [self.bg.0, self.bg.1, self.bg.2],
            },
            (self.fonts.cw, self.fonts.ch),
        );

        // 2b) the chrome of this frame, laid out once (`M-Q`): the ink is
        // resolved once and the painter draws every chrome element in blend order
        {
            let ink = ChromeInk::new(&self.palette, self.fg, self.bg, self.cursor);
            let ctx = ChromeCtx {
                bar: self.bar,
                side: self.side,
                pad: self.pad,
                progress_show: self.progress_show,
            };
            let mut p = ChromePainter::new(
                ctx,
                ink,
                &mut self.instances,
                &mut self.emoji_instances,
                &mut self.glyphs,
                &self.fonts,
            );
            p.build_chrome(tabs, sidebar, cards_off, metrics, f.divider_hover);
            // 2d) scrollbar: over the grid's right edge, under the cursor/toast
            p.scrollbar(f);
            // 3) cursor (on top; instance order is blend order)
            p.build_cursor(f);
            // 3b) the grid's bottom row, shared by two overlays (`M-D`, `B47`)
            p.search(search, metrics);
            // 4) history indicator (D8): "↑N" — without it, scrolling back is
            // indistinguishable from the app having stopped writing
            if view_off > 0 {
                let txt = format!("↑{view_off}");
                p.badge(&txt, cols);
            }
            // 5) toast (I12/K13): notice from the terminal itself, over the chrome and
            // the grid and under the menu. It goes away on its own, or with a click;
            // the app controls the timing and derives the same box from the same
            // notice, so a click never lands on a notice that is gone.
            if let Some(t) = toast {
                p.toast(t, metrics);
            }
            // 6) the grid's context menu (`M-V`): it is opened *by* a click on what
            // it covers, so it is drawn last
            if let Some(mv) = menu {
                p.menu(mv);
            }
        }
    }

    /// The search mask plus, when there is one, the rows rebuilt with it: the
    /// per-row cache was painted without the highlight (`M-D`).
    fn build_marks(
        &mut self,
        search: Option<&SearchView>,
        rows: &[&tortty_core::grid::Row],
        cols: usize,
        ctx: RowCtx,
    ) {
        self.marks = marks(search, cols, rows.len());
        self.marks_cols = cols;
        if self.marks.iter().any(|m| *m != 0) {
            self.per_line = vec![RowQuads::default(); rows.len()];
            for (y, row) in rows.iter().enumerate() {
                self.per_line[y] = self.line(row, y, ctx);
            }
            self.concat_lines();
        }
    }

    /// Final list in blend order: grid (per row) → images → chrome → cursor →
    /// badge → toast. The finished rows are at y = 0; the vertical position comes
    /// in here, and that is what lets scrolling only shift rows.
    fn concat_lines(&mut self) {
        self.instances.clear();
        self.emoji_instances.clear();
        let chh = self.fonts.ch;
        for (y, line) in self.per_line.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let dy = y as f32 * chh;
            for inst in &line.mask {
                let mut copies = *inst;
                copies.rect[1] += dy;
                self.instances.push(copies);
            }
            for inst in &line.emoji {
                let mut copies = *inst;
                copies.rect[1] += dy;
                self.emoji_instances.push(copies);
            }
        }
    }

    /// `true` if any visible cell has SGR 5 (only then does the blink phase force
    /// the grid to be rebuilt).
    fn has_blink(rows: &[&tortty_core::grid::Row]) -> bool {
        rows.iter().any(|r| {
            r.cells
                .iter()
                .any(|c| c.flags & tortty_core::cell::BLINK != 0)
        })
    }

    /// Rebuilds what the damage asked for. A full-screen scroll shifts the
    /// finished rows: only the ones coming in (top or bottom) need a new glyph.
    fn rebuild_rows(
        &mut self,
        damage: &crate::damage::Damage,
        rows: &[&tortty_core::grid::Row],
        ctx: RowCtx,
        shift: isize,
    ) {
        // `B69`: the plain-text links are a property of the window, not of a row
        if ctx.links {
            self.scan_links(rows);
        }
        let crate::damage::Damage::Rows(lines) = damage else {
            for (y, row) in rows.iter().enumerate() {
                self.per_line[y] = self.line(row, y, ctx);
            }
            return;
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
        for y in rebuild {
            if let Some(row) = rows.get(y) {
                self.per_line[y] = self.line(row, y, ctx);
            }
        }
    }

    /// Builds one row **relative to the top of the grid** (y = 0). The vertical
    /// position comes in the concatenation, and that is what allows scrolling the
    /// screen by shifting the finished row instead of rebuilding the glyphs.
    fn line(&mut self, row: &tortty_core::grid::Row, y: usize, ctx: RowCtx) -> RowQuads {
        let stored = std::mem::take(&mut self.instances);
        let stored_color = std::mem::take(&mut self.emoji_row);
        self.instances.clear();
        self.emoji_row.clear();
        self.link_mask.clear();
        if let Some(spans) = self.row_links.get(y) {
            self.link_mask.extend_from_slice(spans);
        }
        self.paint_line(row, y, ctx);
        RowQuads {
            mask: std::mem::replace(&mut self.instances, stored),
            emoji: std::mem::replace(&mut self.emoji_row, stored_color),
        }
    }

    /// Glyphs and decoration of one row, grouped into **runs** of the same face
    /// and style: it is the run context that makes the font swap each cell's
    /// glyph for the ligature piece (`calt`). A single-cell run has no context
    /// and goes straight through the font chain — that is the case of whoever
    /// paints cell by cell (doom-fire: 2400 runs of 1).
    fn paint_glyphs(&mut self, row: &tortty_core::grid::Row, y: usize, ctx: RowCtx) {
        let RowCtx {
            cols,
            sel,
            blink,
            cursor,
            links,
        } = ctx;
        // `y` here is the grid index (selection and cursor), **not** pixels: the
        // vertical position comes in `concat_linhas`. Adding `y * ch` in both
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
                self.cur_mark = self.mark_at(y, cx);
                let swap = self.cur_mark == 0 && is_swap(&c, sel, y, cx);
                // the tail of this cell, for `draw_cell` (fields instead of a
                // seventh parameter, the way `cur_mark` already works): the whole
                // cluster for shaping (`B66`), and — of it — only the plain
                // combining marks to paint one over the other (`M-U`)
                self.set_tail(c, row.tail_at(cx));
                self.draw_cell(&c, cx, py, swap, glyph, links);
            }
            x = end;
        }
    }

    /// Draws **one** grid row (A17/G17: only runs for dirty rows).
    fn paint_line(&mut self, row: &tortty_core::grid::Row, y: usize, ctx: RowCtx) {
        let RowCtx { cols, sel, .. } = ctx;
        let cw = self.fonts.cw;
        let chh = self.fonts.ch;
        // relative to the top of the grid: whoever adds `y * ch` is `concat_linhas`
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
            let mark = self.mark_at(y, x);
            let swap = mark == 0 && is_swap(&cell, sel, y, x);
            let bg = if swap { cell.fg } else { cell.bg };
            let mut end = x + 1;
            while end < cols {
                let Some(c2) = row.cells.get(end) else { break };
                if self.mark_at(y, end) != mark {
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
                // 0..=255 to 0.0..=1.0: the same conversion `Renderer::color` does
                let s = |v: u8| f32::from(v) / 255.0;
                self.push_rect(
                    x as f32 * cw,
                    py,
                    (end - x) as f32 * cw,
                    chh,
                    [s(h.0), s(h.1), s(h.2), 1.0],
                );
            } else if swap || bg != Color::Default {
                let c = self.color(bg, if swap { self.fg } else { self.bg });
                self.push_rect(
                    x as f32 * cw,
                    py,
                    (end - x) as f32 * cw,
                    chh,
                    [c[0], c[1], c[2], 1.0],
                );
            }
            x = end;
        }

        self.paint_glyphs(row, y, ctx);
        self.rows_built = self.rows_built.saturating_add(1);
        self.cells_built = self.cells_built.saturating_add(cols as u64);
    }

    /// Face and attributes that define a shaping run, plus the inversion
    /// (selection/SGR 7), which swaps the colour and therefore splits runs.
    #[allow(clippy::type_complexity)]
    fn style(
        &self,
        cell: &tortty_core::cell::Cell,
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

    /// Uploads both instance buffers (mask and emoji). They grow by doubling:
    /// resizing in the middle of drawing cannot reallocate every frame.
    fn upload_instances(&mut self) {
        let masks = bytemuck::cast_slice::<Instance, u8>(&self.instances);
        if let Some(b) = grow_buffer(
            &self.device,
            &mut self.inst_cap,
            masks.len(),
            1 << 20,
            "instances",
        ) {
            self.inst_buf = b;
        }
        if !masks.is_empty() {
            self.queue.write_buffer(&self.inst_buf, 0, masks);
        }
        let colors = bytemuck::cast_slice::<Instance, u8>(&self.emoji_instances);
        if let Some(b) = grow_buffer(
            &self.device,
            &mut self.emoji_cap,
            colors.len(),
            1 << 16,
            "emoji-instances",
        ) {
            self.emoji_buf = b;
        }
        if !colors.is_empty() {
            self.queue.write_buffer(&self.emoji_buf, 0, colors);
        }
    }

    /// The surface did not hand out a texture: counts it in `skips` and warns
    /// **once** on stderr. It is the only signal the app can give that the
    /// problem is not the drawing (the grid stays alive in the pty and the
    /// socket) but the presentation — the symptom of a confined environment /
    /// no compositor (`docs/DEBUG.md`).
    fn refuse(&mut self) -> FrameOutcome {
        self.last = "skipped (timeout/occluded)";
        self.skips = self.skips.saturating_add(1);
        if !self.avisou_skip {
            self.avisou_skip = true;
            eprintln!(
                "tortty: the surface is not presenting (timeout/occluded) — the app draws, but \
                 the frame does not reach the screen. A confined environment takes two things \
                 away: the GPU device (check /dev/dri, bind it into the container) and shared \
                 memory with the X server (a private IPC namespace refuses MIT-SHM); see \
                 docs/DEBUG.md"
            );
        }
        FrameOutcome::Skipped
    }

    /// Restores the mask pipeline after an image span: `ImageLayer::draw` leaves
    /// the image pipeline and vertex buffer bound.
    fn bind_mask(&self, rp: &mut wgpu::RenderPass<'_>) {
        rp.set_pipeline(&self.pipeline);
        rp.set_bind_group(1, self.glyphs.mask_bind(), &[]);
        rp.set_vertex_buffer(0, self.inst_buf.slice(..));
    }

    /// Paints one frame, in blend order: grid → images → chrome and cursor → the
    /// colour glyphs of the chrome (`B8`).
    ///
    /// The mask and the colour glyphs travel in two buffers with two pipelines,
    /// and the cut in each list is what keeps the order (grid emoji under the
    /// images, the chrome's bell over the chrome).
    fn paint(&self, rp: &mut wgpu::RenderPass<'_>) {
        rp.set_pipeline(&self.pipeline);
        rp.set_bind_group(0, &self.globals_bind, &[]);
        rp.set_bind_group(1, self.glyphs.mask_bind(), &[]);
        rp.set_vertex_buffer(0, self.inst_buf.slice(..));
        // grid text → images → chrome and cursor. Two spans of the same buffer
        // because the image has its own pipeline (samples RGB).
        let split = self.img_split.min(self.instances.len()) as u32;
        // `M-L`: the placements with `z < 0` go **under** the text, so their span
        // of the image buffer is drawn before the grid's first span
        let below = self.images.below().min(self.images.len());
        if below > 0 {
            self.images.draw(rp, &self.img_pipeline, 0..below);
            self.bind_mask(rp);
        }
        if split > 0 {
            rp.draw(0..6, 0..split);
        }
        // colour emoji: same image pipeline, the texture is the RGBA atlas.
        // The grid's span comes here; the chrome's (the bell, `B8`) is drawn
        // after the chrome, at the end — the list is one buffer, cut in two
        let emoji_split = self.emoji_split.min(self.emoji_instances.len()) as u32;
        if emoji_split > 0 {
            rp.set_pipeline(&self.img_pipeline);
            rp.set_bind_group(1, self.glyphs.color_bind(), &[]);
            rp.set_vertex_buffer(0, self.emoji_buf.slice(..));
            rp.draw(0..6, 0..emoji_split);
            rp.set_pipeline(&self.pipeline);
            rp.set_bind_group(1, self.glyphs.mask_bind(), &[]);
            rp.set_vertex_buffer(0, self.inst_buf.slice(..));
        }
        if self.images.len() > below {
            self.images
                .draw(rp, &self.img_pipeline, below..self.images.len());
            self.bind_mask(rp);
        }
        let total = self.instances.len() as u32;
        if total > split {
            rp.draw(0..6, split..total);
        }
        // the colour glyphs of the chrome (the tab's bell, `B8`): they belong
        // above it, so they come last
        let emoji_all = self.emoji_instances.len() as u32;
        if emoji_all > emoji_split {
            rp.set_pipeline(&self.img_pipeline);
            rp.set_bind_group(1, self.glyphs.color_bind(), &[]);
            rp.set_vertex_buffer(0, self.emoji_buf.slice(..));
            rp.draw(0..6, emoji_split..emoji_all);
            rp.set_pipeline(&self.pipeline);
            rp.set_bind_group(1, self.glyphs.mask_bind(), &[]);
            rp.set_vertex_buffer(0, self.inst_buf.slice(..));
        }
    }

    pub fn render(&mut self, f: &Frame<'_>) -> FrameOutcome {
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t)
            | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return self.refuse();
            },
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.last = "reconfigure";
                return FrameOutcome::Reconfigure;
            },
            wgpu::CurrentSurfaceTexture::Validation => {
                self.last = "fatal";
                return FrameOutcome::Fatal;
            },
        };

        let t0 = std::time::Instant::now();
        self.draw = self.draw.saturating_add(1);
        self.drawn = self.drawn.saturating_add(1);
        self.last = "drawn";
        self.build(f);
        self.glyphs.flush(&self.queue);

        self.upload_instances();

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let (r, g, b) = self.bg;
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("tortty-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: f64::from(r) / 255.0,
                            g: f64::from(g) / 255.0,
                            b: f64::from(b) / 255.0,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.paint(&mut rp);
        }
        self.queue.submit(Some(enc.finish()));
        self.queue.present(frame);

        if prof::enabled() {
            prof::add_draw(t0.elapsed().as_nanos() as u64);
        }
        FrameOutcome::Drawn
    }
}

/// What the drawing of **one row** needs to know from the frame. It exists so as
/// not to drag five parameters through `build` → `rebuild_rows` → `line`.
#[derive(Clone, Copy)]
struct RowCtx {
    cols: usize,
    sel: Option<Rect>,
    blink: Blink,
    /// Cursor cell, when it is in this view (breaks the ligature).
    cursor: Option<(usize, usize)>,
    /// Ctrl is held: every `OSC 8` link underlines itself, so the reader sees
    /// what a click would open before clicking it.
    links: bool,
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
fn break_no_cursor(term: &Term, view_off: usize, rows: usize) -> Option<(usize, usize)> {
    (view_off == 0 && term.cursor_visible && term.cy < rows).then_some((term.cx, term.cy))
}

/// Theme colour: `Default` falls back to the program default, the rest resolves
/// through the palette (the first 16 can come from the configuration file).
fn theme(cfg: &Config, c: Color, default: (u8, u8, u8)) -> (u8, u8, u8) {
    match c {
        Color::Default => default,
        other => tortty_core::color::resolve(other, &cfg.palette256(), default),
    }
}

/// Returns a new buffer only when the capacity does not fit; `None` keeps the
/// current one (avoids reallocating every frame).
fn grow_buffer(
    device: &wgpu::Device,
    cap: &mut usize,
    needed: usize,
    min: usize,
    label: &str,
) -> Option<wgpu::Buffer> {
    if needed <= *cap {
        return None;
    }
    *cap = (needed * 2).max(min);
    Some(device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: *cap as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    }))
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
