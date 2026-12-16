//! `wgpu` GPU SDF renderer backend.

use std::cell::RefCell;
use std::rc::Rc;

use aura_layout::{Color, LINE_HEIGHT_NORMAL};
use aura_pal::PlatformWindow;
use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, Weight};
use wgpu::util::DeviceExt;

use crate::wgpu_atlas::{GlobalsUniform, GlyphAtlas, QuadInstance};
use crate::wgpu_commands::{build_draw_batches, DrawBatch};
use crate::{DisplayCommand, TextMeasurer};

pub struct Renderer {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    globals_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    atlas: GlyphAtlas,
    /// Shared with `measurer`, so a synchronous layout measures with the same fonts.
    font_system: Rc<RefCell<FontSystem>>,
    swash_cache: SwashCache,
    scale_factor: f32,
}

impl Renderer {
    pub fn new<W: PlatformWindow>(window: &W) -> Result<Self, String> {
        let (width, height) = window.inner_size();
        let scale_factor = window.scale_factor();

        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: if cfg!(windows) {
                wgpu::Backends::DX12
            } else {
                wgpu::Backends::all()
            },
            ..Default::default()
        });
        let target = unsafe {
            wgpu::SurfaceTargetUnsafe::from_window(window)
                .map_err(|e| format!("SurfaceTargetUnsafe error: {e}"))?
        };
        let surface = unsafe {
            instance
                .create_surface_unsafe(target)
                .map_err(|e| format!("create_surface_unsafe error: {e}"))?
        };
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .ok_or_else(|| "No compatible GPU adapter found".to_string())?;

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("Aura Device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::downlevel_webgl2_defaults()
                    .using_resolution(adapter.limits()),
                memory_hints: wgpu::MemoryHints::MemoryUsage,
            },
            None,
        ))
        .map_err(|e| format!("request_device failed: {e}"))?;

        let caps = surface.get_capabilities(&adapter);
        let format = caps.formats.iter().copied().find(|f| !f.is_srgb()).unwrap_or(caps.formats[0]);
        let alpha_mode = if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else {
            caps.alpha_modes[0]
        };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: width.max(1),
            height: height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 1,
        };
        surface.configure(&device, &config);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Aura SDF Shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("sdf.wgsl").into()),
        });
        let globals = GlobalsUniform {
            viewport: [width as f32 / scale_factor, height as f32 / scale_factor],
            scale: scale_factor,
            _pad: 0.0,
        };
        let globals_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Globals Buffer"),
            contents: bytemuck::bytes_of(&globals),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let atlas = GlyphAtlas::new(&device, 1024);
        let atlas_view = atlas.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Aura BindGroupLayout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Aura BindGroup"),
            layout: &bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: globals_buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&atlas_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Aura Pipeline Layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Aura SDF Pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[QuadInstance::LAYOUT],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let font_system = new_font_system();

        Ok(Self {
            surface,
            device,
            queue,
            config,
            pipeline,
            globals_buffer,
            bind_group,
            atlas,
            font_system: Rc::new(RefCell::new(font_system)),
            swash_cache: SwashCache::new(),
            scale_factor,
        })
    }

    pub fn register_font_bytes(&mut self, data: Vec<u8>) {
        load_font(&self.font_system, data);
    }

    pub fn set_sans_serif_family(&mut self, family: &str) {
        set_sans(&self.font_system, family);
    }

    pub fn resize(&mut self, width: u32, height: u32, scale_factor: f32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.scale_factor = scale_factor;
        self.surface.configure(&self.device, &self.config);
    }

    pub fn measure_text(
        &mut self,
        text: &str,
        font_size: f32,
        font_weight: u16,
        line_height_ratio: f32,
        letter_spacing: f32,
        max_width: Option<f32>,
    ) -> (f32, f32) {
        measure_with(&mut self.font_system.borrow_mut(), text, font_size, font_weight, line_height_ratio, letter_spacing, max_width)
    }

    /// A text measure for the engine's synchronous layouts. It shares this renderer's font system.
    pub fn measurer(&self) -> TextMeasurer {
        let fonts = Rc::clone(&self.font_system);
        Box::new(move |text, size, weight, line_height_ratio, letter_spacing, max_width| {
            measure_with(&mut fonts.borrow_mut(), text, size, weight, line_height_ratio, letter_spacing, max_width)
        })
    }

    pub fn render(&mut self, commands: &[DisplayCommand], clear_color: Color) {
        self.render_internal(commands, clear_color, None);
    }

    /// Paints the frame for the window. The GPU repaints it whole, so `invalid`, the area the system asks to repaint, is
    /// not used; the GDI backend uses it to copy only the changed area.
    pub fn present(&mut self, commands: &[DisplayCommand], clear_color: Color, _invalid: Option<crate::damage::Rect>) {
        self.render(commands, clear_color);
    }

    pub fn render_and_save_png(&mut self, commands: &[DisplayCommand], clear_color: Color, path: &str) {
        self.render_internal(commands, clear_color, Some(path));
    }

    fn encode_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        clear_color: Color,
        instances: &[QuadInstance],
        batches: &[DrawBatch],
    ) {
        let instance_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Quad Instances"),
            contents: bytemuck::cast_slice(instances),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Aura Render Pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: clear_color.r as f64,
                        g: clear_color.g as f64,
                        b: clear_color.b as f64,
                        a: clear_color.a as f64,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        if !instances.is_empty() {
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.set_vertex_buffer(0, instance_buf.slice(..));
            for batch in batches {
                pass.set_scissor_rect(batch.scissor[0], batch.scissor[1], batch.scissor[2], batch.scissor[3]);
                pass.draw(0..6, batch.start..batch.end);
            }
        }
    }

    fn render_internal(&mut self, commands: &[DisplayCommand], clear_color: Color, screenshot_path: Option<&str>) {
        let globals = GlobalsUniform {
            viewport: [
                self.config.width as f32 / self.scale_factor,
                self.config.height as f32 / self.scale_factor,
            ],
            scale: self.scale_factor,
            _pad: 0.0,
        };
        self.queue.write_buffer(&self.globals_buffer, 0, bytemuck::bytes_of(&globals));

        let (instances, batches) = build_draw_batches(
            commands,
            self.config.width,
            self.config.height,
            self.scale_factor,
            &self.queue,
            &mut self.atlas,
            &mut self.font_system.borrow_mut(),
            &mut self.swash_cache,
        );

        if let Some(out_path) = screenshot_path {
            let w = self.config.width.max(1);
            let h = self.config.height.max(1);
            let offscreen = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Screenshot Texture"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.config.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = offscreen.create_view(&wgpu::TextureViewDescriptor::default());
            let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Screenshot Encoder"),
            });
            self.encode_pass(&mut encoder, &view, clear_color, &instances, &batches);

            let padded_bytes_per_row = ((w * 4 + 255) / 256) * 256;
            let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Screenshot Readback"),
                size: (padded_bytes_per_row * h) as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                wgpu::ImageCopyTexture {
                    texture: &offscreen,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::ImageCopyBuffer {
                    buffer: &readback,
                    layout: wgpu::ImageDataLayout {
                        offset: 0,
                        bytes_per_row: Some(padded_bytes_per_row),
                        rows_per_image: Some(h),
                    },
                },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            self.queue.submit(std::iter::once(encoder.finish()));
            let slice = readback.slice(..);
            slice.map_async(wgpu::MapMode::Read, |_| {});
            self.device.poll(wgpu::Maintain::Wait);
            let data = slice.get_mapped_range();
            let mut rgba = Vec::with_capacity((w * h * 4) as usize);
            let is_bgra = matches!(
                self.config.format,
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
            );
            for row in 0..h as usize {
                let start = row * padded_bytes_per_row as usize;
                let row_slice = &data[start..start + (w as usize * 4)];
                if is_bgra {
                    for px in row_slice.chunks_exact(4) {
                        rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
                    }
                } else {
                    rgba.extend_from_slice(row_slice);
                }
            }
            let _ = image::save_buffer(out_path, &rgba, w, h, image::ColorType::Rgba8);
            return;
        }

        let frame = match self.surface.get_current_texture() {
            Ok(f) => f,
            Err(_) => {
                self.surface.configure(&self.device, &self.config);
                return;
            }
        };
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Aura Render Encoder"),
        });
        self.encode_pass(&mut encoder, &view, clear_color, &instances, &batches);
        self.queue.submit(std::iter::once(encoder.finish()));
        frame.present();
    }
}

/// The font system a renderer and its measurer share: the Windows UI faces when present, else the system fonts, with the
/// first fallback sans family found. It needs no surface, so a headless `TextFonts` builds the same one.
fn new_font_system() -> FontSystem {
    let mut font_db = cosmic_text::fontdb::Database::new();
    #[cfg(target_os = "windows")]
    {
        let win_fonts = std::path::Path::new("C:\\Windows\\Fonts");
        for file in [
            "segoeui.ttf", "segoeuib.ttf", "consola.ttf", "seguisym.ttf",
        ] {
            let p = win_fonts.join(file);
            if p.exists() {
                let _ = font_db.load_font_file(p);
            }
        }
    }
    if font_db.is_empty() {
        font_db.load_system_fonts();
    }
    for fallback in ["Segoe UI", "Arial", "Helvetica Neue", "Liberation Sans", "DejaVu Sans"] {
        if font_db.faces().any(|f| f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(fallback))) {
            font_db.set_sans_serif_family(fallback);
            break;
        }
    }
    if font_db.is_empty() {
        FontSystem::new()
    } else {
        FontSystem::new_with_locale_and_db("en-US".to_string(), font_db)
    }
}

/// Loads one font file into the font system a renderer and its measurer share.
fn load_font(font_system: &RefCell<FontSystem>, data: Vec<u8>) {
    if let Some(ttf) = crate::decode_font_bytes(data) {
        let mut fonts = font_system.borrow_mut();
        let before = fonts.db().len();
        fonts.db_mut().load_font_data(ttf);
        if std::env::var_os("RACT_DEBUG").is_some() {
            let after = fonts.db().len();
            let fams: Vec<String> = fonts
                .db()
                .faces()
                .skip(before)
                .filter_map(|f| f.families.first().map(|(n, _)| n.clone()))
                .collect();
            eprintln!("[RACT_DEBUG][FONT] wgpu loaded {} faces: {:?}", after - before, fams);
        }
    } else if std::env::var_os("RACT_DEBUG").is_some() {
        eprintln!("[RACT_DEBUG][FONT] decode_font_bytes failed");
    }
}

/// Makes the first face of `family`'s list that the font system has the sans-serif family.
fn set_sans(font_system: &RefCell<FontSystem>, family: &str) {
    let chosen = family.split(',').find_map(|part| {
        let fam = part.trim().trim_matches(|c| c == '"' || c == '\'');
        if fam.is_empty() {
            return None;
        }
        let candidates = [
            fam.to_string(),
            fam.trim_end_matches("Variable").trim().to_string(),
        ];
        for cand in &candidates {
            if cand.is_empty() {
                continue;
            }
            let exists = font_system.borrow().db().faces().any(|face| {
                face.families
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case(cand))
            });
            if exists {
                return Some(cand.clone());
            }
        }
        None
    });
    if let Some(fam) = chosen {
        font_system.borrow_mut().db_mut().set_sans_serif_family(fam);
    }
}

/// The fonts and text measure of a `Renderer`, with no surface. A headless session lays text out with it, and it builds
/// its font system the way the renderer does, so the measure is the window's.
pub struct TextFonts {
    font_system: Rc<RefCell<FontSystem>>,
}

impl TextFonts {
    pub fn new() -> Self {
        Self { font_system: Rc::new(RefCell::new(new_font_system())) }
    }

    /// Font sizes are logical and this measure does not depend on the scale, so nothing is kept. The GDI backend picks
    /// its pixel font size from the scale and keeps it; the two APIs match.
    pub fn set_scale(&mut self, _scale: f32) {}

    pub fn register_font_bytes(&mut self, data: Vec<u8>) {
        load_font(&self.font_system, data);
    }

    pub fn set_sans_serif_family(&mut self, family: &str) {
        set_sans(&self.font_system, family);
    }

    pub fn measure_text(
        &mut self,
        text: &str,
        font_size: f32,
        font_weight: u16,
        line_height_ratio: f32,
        letter_spacing: f32,
        max_width: Option<f32>,
    ) -> (f32, f32) {
        measure_with(&mut self.font_system.borrow_mut(), text, font_size, font_weight, line_height_ratio, letter_spacing, max_width)
    }

    /// A text measure that shares this font system, as `Renderer::measurer` does.
    pub fn measurer(&self) -> TextMeasurer {
        let fonts = Rc::clone(&self.font_system);
        Box::new(move |text, size, weight, line_height_ratio, letter_spacing, max_width| {
            measure_with(&mut fonts.borrow_mut(), text, size, weight, line_height_ratio, letter_spacing, max_width)
        })
    }
}

/// Measures `text` in `fonts`, the font system that a renderer and its measurer share.
fn measure_with(
    fonts: &mut FontSystem,
    text: &str,
    font_size: f32,
    font_weight: u16,
    line_height_ratio: f32,
    // shortcut: cosmic-text takes no letter spacing here, so this backend lays out without it; upgrade with the GDI path's spacing.
    _letter_spacing: f32,
    max_width: Option<f32>,
) -> (f32, f32) {
    // shortcut: cosmic-text gives no face metrics here, so `normal` takes 1.3, the ratio the default was; upgrade with the GDI face metrics.
    let ratio = if line_height_ratio == LINE_HEIGHT_NORMAL { 1.3 } else { line_height_ratio };
    let line_height = font_size * ratio.max(0.85);
    let resolved_weight = if (401..=599).contains(&font_weight) {
        let ss = fonts.db().family_name(&Family::SansSerif).to_string();
        let has_exact = fonts.db().faces().any(|f| {
            f.weight.0 == font_weight && f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(&ss))
        });
        if has_exact { font_weight } else { 400 }
    } else {
        font_weight
    };
    let mut buffer = Buffer::new(fonts, Metrics::new(font_size, line_height));
    buffer.set_size(fonts, max_width, None);
    buffer.set_text(
        fonts,
        text,
        Attrs::new().family(Family::SansSerif).weight(Weight(resolved_weight)),
        Shaping::Advanced,
    );
    buffer.shape_until_scroll(fonts, false);

    let mut w = 0.0f32;
    let mut h = 0.0f32;
    for run in buffer.layout_runs() {
        w = w.max(run.line_w);
        h += line_height;
    }
    (w.ceil(), h.max(line_height).ceil())
}
