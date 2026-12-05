//! GPU uniform/instance types and glyph/image texture atlas for `wgpu`.

use std::collections::HashMap;

use cosmic_text::{CacheKey, FontSystem, SwashCache};

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct GlobalsUniform {
    pub viewport: [f32; 2],
    pub scale: f32,
    pub _pad: f32,
}

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct QuadInstance {
    pub rect: [f32; 4],
    pub bg_color: [f32; 4],
    pub border_color: [f32; 4],
    pub params: [f32; 4],
    pub uv_rect: [f32; 4],
}

impl QuadInstance {
    pub(crate) const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<QuadInstance>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &[
            wgpu::VertexAttribute { offset: 0, shader_location: 0, format: wgpu::VertexFormat::Float32x4 },
            wgpu::VertexAttribute { offset: 16, shader_location: 1, format: wgpu::VertexFormat::Float32x4 },
            wgpu::VertexAttribute { offset: 32, shader_location: 2, format: wgpu::VertexFormat::Float32x4 },
            wgpu::VertexAttribute { offset: 48, shader_location: 3, format: wgpu::VertexFormat::Float32x4 },
            wgpu::VertexAttribute { offset: 64, shader_location: 4, format: wgpu::VertexFormat::Float32x4 },
        ],
    };
}

#[derive(Clone, Copy)]
pub(crate) struct CachedGlyph {
    pub uv_rect: [f32; 4],
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

pub(crate) struct GlyphAtlas {
    pub texture: wgpu::Texture,
    size: u32,
    cursor_x: u32,
    cursor_y: u32,
    row_height: u32,
    entries: HashMap<CacheKey, CachedGlyph>,
    image_entries: HashMap<u64, [f32; 4]>,
}

impl GlyphAtlas {
    pub(crate) fn new(device: &wgpu::Device, size: u32) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Aura Glyph Atlas"),
            size: wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });

        Self {
            texture,
            size,
            cursor_x: 1,
            cursor_y: 1,
            row_height: 0,
            entries: HashMap::new(),
            image_entries: HashMap::new(),
        }
    }

    fn alloc_rect(&mut self, w: u32, h: u32) -> (u32, u32) {
        if self.cursor_x + w + 1 >= self.size {
            self.cursor_x = 1;
            self.cursor_y += self.row_height + 1;
            self.row_height = 0;
        }
        if self.cursor_y + h + 1 >= self.size {
            self.cursor_x = 1;
            self.cursor_y = 1;
            self.row_height = 0;
            self.entries.clear();
            self.image_entries.clear();
        }
        let pos = (self.cursor_x, self.cursor_y);
        self.cursor_x += w + 1;
        self.row_height = self.row_height.max(h);
        pos
    }

    fn upload_rgba(&self, queue: &wgpu::Queue, x: u32, y: u32, w: u32, h: u32, rgba: &[u8]) -> [f32; 4] {
        queue.write_texture(
            wgpu::ImageCopyTexture {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::ImageDataLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        let inv = 1.0 / self.size as f32;
        [x as f32 * inv, y as f32 * inv, (x + w) as f32 * inv, (y + h) as f32 * inv]
    }

    pub(crate) fn get_or_insert_image(
        &mut self,
        queue: &wgpu::Queue,
        key: u64,
        w: u32,
        h: u32,
        rgba: &[u8],
    ) -> Option<[f32; 4]> {
        if let Some(&uv) = self.image_entries.get(&key) {
            return Some(uv);
        }
        if w == 0 || h == 0 || w + 2 >= self.size || h + 2 >= self.size {
            return None;
        }
        let (x, y) = self.alloc_rect(w, h);
        let uv = self.upload_rgba(queue, x, y, w, h, rgba);
        self.image_entries.insert(key, uv);
        Some(uv)
    }

    pub(crate) fn get_or_insert(
        &mut self,
        queue: &wgpu::Queue,
        font_system: &mut FontSystem,
        swash_cache: &mut SwashCache,
        cache_key: CacheKey,
    ) -> Option<CachedGlyph> {
        if let Some(entry) = self.entries.get(&cache_key) {
            return Some(*entry);
        }

        let image = swash_cache.get_image_uncached(font_system, cache_key)?;
        let w = image.placement.width;
        let h = image.placement.height;
        if w == 0 || h == 0 {
            return None;
        }

        let mut rgba = vec![255u8; (w * h * 4) as usize];
        match image.content {
            cosmic_text::SwashContent::Mask => {
                for (i, &alpha) in image.data.iter().enumerate() {
                    rgba[i * 4 + 3] = alpha;
                }
            }
            cosmic_text::SwashContent::Color => {
                rgba.copy_from_slice(&image.data);
            }
            cosmic_text::SwashContent::SubpixelMask => {
                for (i, chunk) in image.data.chunks_exact(3).enumerate() {
                    let a = ((chunk[0] as u16 + chunk[1] as u16 + chunk[2] as u16) / 3) as u8;
                    rgba[i * 4 + 3] = a;
                }
            }
        }

        let (x, y) = self.alloc_rect(w, h);
        let uv_rect = self.upload_rgba(queue, x, y, w, h, &rgba);
        let glyph = CachedGlyph {
            uv_rect,
            left: image.placement.left,
            top: image.placement.top,
            width: w,
            height: h,
        };
        self.entries.insert(cache_key, glyph);
        Some(glyph)
    }
}
