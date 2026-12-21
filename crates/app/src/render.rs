//! Renderer: builds instances and draws in a single GPU pass.
//!
//! The **alternation** of background and glyph per run is what used to cost
//! (13.0 ms/frame; 7.9 ms just from grouping runs). Here background and glyph are
//! the same quad instance — there is
//! no alternation to pay for, and a frame costs what building vertices costs
//! (tens of µs), not the drawing.

use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use tortty_core::config::{Config, Theme};
use tortty_core::Color;
use winit::window::Window;

use crate::atlas::{globals_buffer, globals_layout};
use crate::glyph::Fonts;
use crate::prof;
use crate::view::{Frame, FrameOutcome};

mod chrome_paint;
mod glyphs;
mod grid;
mod images;
use chrome_paint::{ChromeCtx, ChromeInk, ChromePainter};
use glyphs::Glyphs;
use grid::{break_no_cursor, has_blink, GridPainter, RowCache, RowCtx, Target};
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
    target: Target,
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
    img_pipeline: wgpu::RenderPipeline,
    images: ImageLayer,
    glyphs: Glyphs,
    emoji_buf: wgpu::Buffer,
    emoji_cap: usize,
    /// Per-row cache of the grid, its signature, search marks and link runs.
    cache: RowCache,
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
            emoji_buf,
            emoji_cap: 1 << 16,
            cache: RowCache::new(),
            inst_buf,
            inst_cap,
            fonts,
            shaper: crate::shape::Shaper::new(),
            ligatures: tortty_core::config::Ligatures::default(),
            bold_as_bright: cfg.bold_as_bright,
            progress_show: cfg.progress_show,
            target: Target::new(),
            palette: cfg.palette256(),
            fg: theme(cfg, cfg.fg, FG),
            bg: theme(cfg, cfg.bg, BG),
            cursor: theme(cfg, cfg.cursor, FG),
            pad: cfg.padding as f32,
            bar: 0.0,
            side: 0.0,
            img_pipeline,
            images,
            glyphs,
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

    /// What the GPU side refused to draw since the last call. The app turns each
    /// into a toast: with no notice a picture that does not decode is a hole in
    /// the screen that reads as a broken terminal.
    pub fn take_refused(&mut self) -> Vec<String> {
        self.images.take_refused()
    }

    /// Builds the instances of one frame into the target, in blend order: grid
    /// rows, images, chrome, scrollbar, cursor, search bar, badge, toast, menu.
    /// Called by `render`.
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
            blink: blink.phase && has_blink(&rows),
            theme: self.theme_gen,
            fg: self.fg,
            bg: self.bg,
        };
        let (damage, changed) = self.cache.decide(
            &signature,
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
        let chh = self.fonts.ch;
        {
            let mut painter = GridPainter {
                fonts: &self.fonts,
                shaper: &mut self.shaper,
                glyphs: &mut self.glyphs,
                palette: &self.palette,
                fg: self.fg,
                bg: self.bg,
                bold_as_bright: self.bold_as_bright,
                ligatures: self.ligatures,
                rows_built: &mut self.rows_built,
                cells_built: &mut self.cells_built,
            };
            if self.cache.prepare(rows.len()) {
                self.cache.repaint(&mut painter, &rows, ctx, None);
            } else {
                let shift = if term.scroll_conflict {
                    0
                } else {
                    term.scroll_shift
                };
                // `B69`: the plain-text links are a property of the window, not
                // of a row
                if ctx.links {
                    self.cache.scan_links(&rows);
                }
                let rebuild = self.cache.rebuild_list(&damage, shift);
                self.cache
                    .repaint(&mut painter, &rows, ctx, rebuild.as_deref());
            }
            self.cache.concat_into(&mut self.target, chh);
            // `M-D`: the matches are a background override on the grid cells,
            // so the mask has to exist before the rows are painted (see
            // `paint_line`)
            if self.cache.set_marks(search, cols, rows.len()) {
                self.cache.repaint(&mut painter, &rows, ctx, None);
                self.cache.concat_into(&mut self.target, chh);
            }
        }
        // everything after this point belongs to the chrome, which is drawn on
        // top: the colour glyphs of the chrome are the second half of the list
        self.target.mark_emoji_split();

        // here the grid text ends: the images (H1–H13) come on top of it and
        // below the chrome/cursor, which is kitty's order
        self.target.mark_image_split();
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
                &mut self.target.mask,
                &mut self.target.emoji,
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

    /// Uploads both instance buffers (mask and emoji). They grow by doubling:
    /// resizing in the middle of drawing cannot reallocate every frame.
    fn upload_instances(&mut self) {
        let masks = bytemuck::cast_slice::<Instance, u8>(&self.target.mask);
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
        let colors = bytemuck::cast_slice::<Instance, u8>(&self.target.emoji);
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
        let split = self.target.img_split().min(self.target.mask_len()) as u32;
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
        let emoji_split = self.target.emoji_split().min(self.target.emoji_len()) as u32;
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
        let total = self.target.mask_len() as u32;
        if total > split {
            rp.draw(0..6, split..total);
        }
        // the colour glyphs of the chrome (the tab's bell, `B8`): they belong
        // above it, so they come last
        let emoji_all = self.target.emoji_len() as u32;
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
