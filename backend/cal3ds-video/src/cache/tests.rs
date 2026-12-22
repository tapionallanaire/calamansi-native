// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-core`: the cache over a runtime whose images are in host memory.
//!
//! The C++ has no tests for it. The first test does random work twice, through the cache and with the software renderer
//! on a second memory, and compares what the game reads and what a draw samples. The others are for what that cannot see:
//! which surfaces are used, at which scale, and what is spared.

use super::*;
use crate::codec;
use crate::custom_textures::{CustomFormat, Material};
use crate::runtime::Staging;
use crate::surface::{BufferTextureCopy, TextureBlit, TextureCopy, TextureRelayout, flag};
use cal3ds_common::files::UserDirs;
use cal3ds_common::math::{city_hash64, color};
use cal3ds_pica::regs::{ColorFormat, DepthFormat, FragmentOperationMode, PixelFormat as GuestFormat, ScalingMode};
use cal3ds_pica::software::Blitter;
use cal3ds_pica::{DrawHints, OutputVertex, PicaState, Rasterizer};
use std::collections::BTreeMap;

/// Somewhere in VRAM.
const BASE: PAddr = PAddr(0x1801_0000);

/// One pixel in the layout of staging memory.
type Texel = [u8; 4];

struct Surface {
    base: SurfaceBase,
    /// Per level, row after row from the bottom, layer after layer.
    levels: Vec<Vec<Texel>>,
}
impl CachedSurface for Surface {
    fn base(&self) -> &SurfaceBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut SurfaceBase {
        &mut self.base
    }
    fn internal_bytes_per_pixel(&self) -> u32 {
        self.base.params.format.bytes_per_pixel()
    }
}
impl Surface {
    fn size(&self, level: u32) -> (u32, u32) {
        let params = &self.base.params;
        (params.scaled_width() >> level, params.scaled_height() >> level)
    }
    fn at(&self, level: u32, layer: u32, x: u32, y: u32) -> usize {
        let (width, height) = self.size(level);
        assert!(x < width && y < height, "({x}, {y}) is not in {width}x{height}");
        ((layer * height + y) * width + x) as usize
    }
    fn texel(&mut self, level: u32, layer: u32, x: u32, y: u32) -> &mut Texel {
        let at = self.at(level, layer, x, y);
        &mut self.levels[level as usize][at]
    }
    /// With what no picture has in it.
    fn make_images(&mut self) {
        if self.base.params.kind == SurfaceType::Fill {
            return;
        }
        let layers = if self.base.params.is_cube { 6 } else { 1 };
        self.levels = (0..self.base.params.levels)
            .map(|level| {
                let (width, height) = self.size(level);
                vec![[0xA5; 4]; (width * height * layers) as usize]
            })
            .collect();
    }
}

#[derive(Default)]
struct Mock {
    staging: Vec<u8>,
    tick: u64,
    /// How many ticks the GPU is behind.
    lag: u64,
    halves: bool,
    /// Calls by name.
    calls: BTreeMap<&'static str, u32>,
    blits: Vec<TextureBlit>,
    clears: Vec<(PAddr, TextureClear)>,
}
impl Mock {
    fn count(&mut self, name: &'static str) {
        *self.calls.entry(name).or_default() += 1;
    }
    fn take(&mut self, name: &str) -> u32 {
        self.calls.remove(name).unwrap_or(0)
    }
}

fn tiled(format: PixelFormat, width: u32, height: u32) -> SurfaceParams {
    let mut params = SurfaceParams {
        addr: PAddr(0x1000),
        width: width.next_multiple_of(8),
        height: height.next_multiple_of(8),
        is_tiled: true,
        format,
        ..Default::default()
    };
    params.update();
    params
}
/// The texels with their bytes read as another format.
fn reinterpreted(from: PixelFormat, to: PixelFormat, texels: &[Texel]) -> Vec<Texel> {
    let (from, to) = (tiled(from, texels.len() as u32, 8), tiled(to, texels.len() as u32, 8));
    let from_bytes = from.format.bytes_per_pixel() as usize;
    let mut host = vec![0; from.width as usize * 8 * from_bytes];
    for (pixel, texel) in host.chunks_exact_mut(from_bytes).zip(texels) {
        pixel.copy_from_slice(&texel[..from_bytes]);
    }
    let mut guest = vec![0; from.size as usize];
    codec::encode(&from, from.interval(), &host, &mut guest, false);
    decoded(&to, &guest)[..texels.len()].to_vec()
}
fn decoded(params: &SurfaceParams, guest: &[u8]) -> Vec<Texel> {
    let bytes = params.format.bytes_per_pixel() as usize;
    let mut host = vec![0; (params.width * params.height) as usize * bytes];
    codec::decode(params, params.interval(), guest, &mut host, false);
    host.chunks_exact(bytes).map(|pixel| std::array::from_fn(|at| pixel.get(at).copied().unwrap_or(0))).collect()
}
/// What a clear leaves of a value in a pixel of the format.
fn guest_pixel(format: PixelFormat, value: ClearValue) -> Vec<u8> {
    let byte = |value: f32| (value * 255.0).round() as u8;
    match value {
        ClearValue::Colour(rgba) => {
            let rgba = rgba.map(byte);
            match format {
                PixelFormat::Rgba8 => color::encode_rgba8(rgba).to_vec(),
                PixelFormat::Rgb8 => color::encode_rgb8(rgba).to_vec(),
                PixelFormat::Rgb565 => color::encode_rgb565(rgba).to_le_bytes().to_vec(),
                PixelFormat::Rgb5A1 => color::encode_rgb5a1(rgba).to_le_bytes().to_vec(),
                PixelFormat::Rgba4 => color::encode_rgba4(rgba).to_le_bytes().to_vec(),
                _ => panic!("{format:?}"),
            }
        }
        ClearValue::Depth(depth, stencil) => {
            let depth = |max: u32| (f64::from(depth) * f64::from(max)).round() as u32;
            match format {
                PixelFormat::D16 => color::encode_d16(depth(0xFFFF)).to_vec(),
                PixelFormat::D24 => color::encode_d24(depth(0xFF_FFFF)).to_vec(),
                PixelFormat::D24S8 => color::encode_d24s8(depth(0xFF_FFFF), stencil).to_vec(),
                _ => panic!("{format:?}"),
            }
        }
    }
}
fn host_texel(format: PixelFormat, value: ClearValue) -> Texel {
    if let ClearValue::Colour(rgba) = value
        && format.surface_type() == SurfaceType::Texture
    {
        // These come out of the decoder as RGBA8.
        return rgba.map(|channel| (channel * 255.0).round() as u8);
    }
    decoded(&tiled(format, 8, 8), &guest_pixel(format, value).repeat(64))[0]
}

impl Runtime for Mock {
    type Surface = Surface;
    type Sampler = SamplerParams;
    type Framebuffer = FramebufferParams;

    fn create_surface(&mut self, params: &SurfaceParams, flags: u32) -> Surface {
        self.count("create");
        let mut surface = Surface { base: SurfaceBase::new(params.clone(), flags), levels: Vec::new() };
        surface.make_images();
        surface
    }
    fn create_custom_surface(&mut self, like: &SurfaceBase, material: &Arc<Material>) -> Surface {
        self.count("create custom");
        let picture = &material.images.get().unwrap().as_ref().unwrap().0;
        let mut base = like.clone();
        base.params.custom_format = Some(picture.format);
        base.material = Some(material.clone());
        Surface { base, levels: Vec::new() }
    }
    fn retire(&mut self, _: Surface) {
        self.count("retire");
    }
    fn retire_framebuffer(&mut self, _: FramebufferParams) {
        self.count("retire framebuffer");
    }
    fn free_retired(&mut self) {}
    fn create_sampler(&mut self, params: &SamplerParams) -> SamplerParams {
        self.count("sampler");
        *params
    }
    fn create_framebuffer(
        &mut self,
        params: &FramebufferParams,
        colour: Option<&mut Surface>,
        depth: Option<&mut Surface>,
    ) -> FramebufferParams {
        assert_eq!((colour.is_some(), depth.is_some()), (params.colour.is_some(), params.depth.is_some()));
        if let (Some(colour), Some(depth)) = (colour, depth) {
            assert_eq!(colour.base.params.scale, depth.base.params.scale);
        }
        *params
    }
    fn framebuffer_params<'a>(&self, framebuffer: &'a FramebufferParams) -> &'a FramebufferParams {
        framebuffer
    }

    fn resource_tick(&self) -> u64 {
        self.tick + 1000
    }
    fn resource_free_tick(&self) -> u64 {
        self.tick + 1000 - self.lag
    }
    fn submit(&mut self) {
        self.count("submit");
        self.tick += 1;
    }

    fn find_staging(&mut self, size: u32, _: bool) -> Staging {
        let offset = self.staging.len() as u64;
        self.staging.resize(self.staging.len() + size as usize, 0);
        Staging { offset, size }
    }
    fn staging(&mut self, staging: Staging) -> &mut [u8] {
        &mut self.staging[staging.offset as usize..][..staging.size as usize]
    }
    fn invalidate_staging(&mut self, _: Staging) {}

    fn upload(&mut self, surface: &mut Surface, copy: &BufferTextureCopy, from: Staging) {
        self.count("upload");
        let bytes = surface.internal_bytes_per_pixel() as usize;
        let rect = surface.base.params.scale.rect(&copy.rect);
        for y in 0..rect.height() {
            for x in 0..rect.width() {
                let from_x = x * copy.rect.width() / rect.width();
                let from_y = y * copy.rect.height() / rect.height();
                let at = (from_y * copy.rect.width() + from_x) as usize * bytes;
                let texel = surface.texel(copy.level, 0, rect.left + x, rect.bottom + y);
                *texel = [0; 4];
                texel[..bytes].copy_from_slice(&self.staging[from.offset as usize + at..][..bytes]);
            }
        }
    }
    fn upload_custom(&mut self, surface: &mut Surface, _: &Material, _: u32) {
        assert!(surface.base.is_custom());
        self.count("upload custom");
    }
    fn download(&mut self, surface: &mut Surface, copy: &BufferTextureCopy, to: Staging, wait: bool) {
        self.count(if wait { "download" } else { "late download" });
        let bytes = surface.internal_bytes_per_pixel() as usize;
        let rect = surface.base.params.scale.rect(&copy.rect);
        for y in 0..copy.rect.height() {
            for x in 0..copy.rect.width() {
                let at = (y * copy.rect.width() + x) as usize * bytes;
                let host_x = rect.left + x * rect.width() / copy.rect.width();
                let host_y = rect.bottom + y * rect.height() / copy.rect.height();
                let texel = *surface.texel(copy.level, 0, host_x, host_y);
                self.staging[to.offset as usize + at..][..bytes].copy_from_slice(&texel[..bytes]);
            }
        }
    }
    fn scale_up(&mut self, surface: &mut Surface, scale: ResolutionScale, samples: u8) {
        self.count("scale up");
        let old = Surface { base: surface.base.clone(), levels: std::mem::take(&mut surface.levels) };
        surface.base.params.scale.scale = scale;
        surface.base.params.samples = samples;
        surface.make_images();
        for level in 0..surface.base.params.levels {
            let ((width, height), (old_width, old_height)) = (surface.size(level), old.size(level));
            for y in 0..height {
                for x in 0..width {
                    let at = old.at(level, 0, x * old_width / width, y * old_height / height);
                    *surface.texel(level, 0, x, y) = old.levels[level as usize][at];
                }
            }
        }
    }

    fn clear(&mut self, surface: &mut Surface, clear: &TextureClear) -> bool {
        self.count("clear");
        self.clears.push((surface.base.params.addr, *clear));
        let texel = host_texel(surface.base.params.format, clear.value);
        for y in clear.rect.bottom..clear.rect.top {
            for x in clear.rect.left..clear.rect.right {
                *surface.texel(clear.level, clear.layer, x, y) = texel;
            }
        }
        true
    }
    fn copy(&mut self, from: &mut Surface, to: &mut Surface, copies: &[TextureCopy]) -> bool {
        self.count("copy");
        assert_eq!(from.base.params.format.bytes_per_pixel(), to.base.params.format.bytes_per_pixel());
        for copy in copies {
            for y in 0..copy.extent.1 {
                for x in 0..copy.extent.0 {
                    *to.texel(copy.dst_level, copy.dst_layer, copy.dst_offset.0 + x, copy.dst_offset.1 + y) =
                        *from.texel(copy.src_level, copy.src_layer, copy.src_offset.0 + x, copy.src_offset.1 + y);
                }
            }
        }
        true
    }
    fn copy_within(&mut self, surface: &mut Surface, copies: &[TextureCopy]) -> bool {
        self.count("copy within");
        let mut from = Surface { base: surface.base.clone(), levels: surface.levels.clone() };
        self.copy(&mut from, surface, copies)
    }
    /// Takes the nearest pixel. The average of two or four at the console's scale, of pixels with a byte for a channel.
    fn blit(&mut self, from: &mut Surface, to: &mut Surface, blit: &TextureBlit) -> bool {
        self.count("blit");
        self.blits.push(*blit);
        assert_eq!(from.base.params.format, to.base.params.format);
        let (src, dst) = (blit.src_rect, blit.dst_rect);
        assert!(dst.top > dst.bottom && dst.right > dst.left && src.right > src.left);
        for y in 0..dst.height() {
            for x in 0..dst.width() {
                let src_x = src.left + x * src.width() / dst.width();
                let src_y = y * src.height() / dst.height();
                let src_y = if src.top > src.bottom { src.bottom + src_y } else { src.bottom - 1 - src_y };
                let (columns, rows) = (src.width() / dst.width(), src.height() / dst.height());
                let texel = if blit.averages && columns <= 2 && from.base.params.scale == to.base.params.scale {
                    let first_y = if src.top > src.bottom { src_y } else { src_y + 1 - rows };
                    let boxed: Vec<Texel> = (0..rows * columns)
                        .map(|at| *from.texel(blit.src_level, 0, src_x + at % columns, first_y + at / columns))
                        .collect();
                    let sum = |channel: usize| boxed.iter().map(|texel| u32::from(texel[channel])).sum::<u32>();
                    std::array::from_fn(|channel| (sum(channel) / boxed.len() as u32) as u8)
                } else {
                    *from.texel(blit.src_level, 0, src_x, src_y)
                };
                *to.texel(blit.dst_level, 0, dst.left + x, dst.bottom + y) = texel;
            }
        }
        true
    }
    fn blit_within(&mut self, surface: &mut Surface, blit: &TextureBlit) -> bool {
        let mut from = Surface { base: surface.base.clone(), levels: surface.levels.clone() };
        self.blit(&mut from, surface, blit)
    }
    fn reinterpret(&mut self, from: &mut Surface, to: &mut Surface, copy: &TextureCopy) -> bool {
        // These have blocks and not pixels.
        let has_blocks =
            |surface: &Surface| matches!(surface.base.params.format, PixelFormat::Etc1 | PixelFormat::Etc1A4);
        if has_blocks(from) || has_blocks(to) {
            return false;
        }
        self.count("reinterpret");
        for y in 0..copy.extent.1 {
            let row: Vec<_> = (0..copy.extent.0)
                .map(|x| *from.texel(copy.src_level, 0, copy.src_offset.0 + x, copy.src_offset.1 + y))
                .collect();
            for (x, texel) in reinterpreted(from.base.params.format, to.base.params.format, &row).iter().enumerate() {
                *to.texel(copy.dst_level, 0, copy.dst_offset.0 + x as u32, copy.dst_offset.1 + y) = *texel;
            }
        }
        true
    }
    /// By way of what both hold in guest memory.
    fn relayout(&mut self, from: &mut Surface, to: &mut Surface, relayout: &TextureRelayout) -> bool {
        self.count("relayout");
        let guest_bytes = |surface: &Surface| {
            let params = &surface.base.params;
            let bytes = params.format.bytes_per_pixel() as usize;
            let host: Vec<u8> = surface.levels[0].iter().flat_map(|texel| texel[..bytes].to_vec()).collect();
            let mut guest = vec![0; params.size as usize];
            codec::encode(params, params.interval(), &host, &mut guest, false);
            guest
        };
        let source = guest_bytes(from);
        let mut dest = guest_bytes(to);
        let pixel_size = to.base.params.bytes_in_pixels(1);
        let same_pixel_size = from.base.params.bytes_in_pixels(1) == pixel_size;
        let delta = relayout.pixel_delta * if same_pixel_size { pixel_size as i32 } else { 1 };
        for at in relayout.first_pixel * pixel_size..relayout.end_pixel * pixel_size {
            dest[at as usize] = source[(at as i32 + delta) as usize];
        }
        let all = decoded(&to.base.params, &dest);
        let rect = relayout.dst_rect;
        for y in rect.bottom..rect.top {
            for x in rect.left..rect.right {
                let at = to.at(0, 0, x, y);
                to.levels[0][at] = all[at];
            }
        }
        true
    }
    fn can_relayout(&self, from: &Surface, to: &Surface) -> bool {
        let is_plain = |surface: &Surface| {
            surface.base.params.scale.scale.is_native() && surface.base.params.kind != SurfaceType::Texture
        };
        is_plain(from) && is_plain(to)
    }
    fn copy_when_used(&mut self, _: &mut Surface, _: &mut Surface, _: &TextureCopy) {
        unreachable!()
    }
    fn generate_mipmaps(&mut self, _: &mut Surface) {
        self.count("mipmaps");
    }

    fn needs_conversion(&self, _: &Surface) -> bool {
        false
    }
    fn supports_half_scale_targets(&self) -> bool {
        self.halves
    }
    fn supports_custom_format(&self, format: CustomFormat) -> bool {
        format == CustomFormat::Rgba8
    }
    fn has_pending_blits(&self) -> bool {
        false
    }
    fn carry_out_blits_into(&mut self, _: &mut Surface) {}
    fn carry_out_blits_from(&mut self, _: &mut Surface) {}
    fn note_overwritten(&mut self, _: &mut Surface, _: &Rect<u32>) {}
    fn note_removed(&mut self, _: &mut Surface) {}
    fn still_needed(&mut self, _: &mut Surface) -> bool {
        false
    }
    fn may_take_over_now(&self, _: &Surface) -> bool {
        true
    }
    fn note_read(&mut self, _: &Surface, _: Option<&Rect<u32>>) {}
}

struct Bench {
    runtime: Mock,
    cache: RasterizerCache<Mock>,
    memory: Arc<GuestMemory>,
}
impl Bench {
    fn new() -> Self {
        Self::with(&Settings::default())
    }
    fn with(settings: &Settings) -> Self {
        let memory = GuestMemory::new(false).unwrap();
        let mut runtime = Mock::default();
        let cache = RasterizerCache::new(memory.clone(), &mut runtime, &Arc::new(settings.clone()));
        runtime.calls.clear();
        runtime.clears.clear();
        Self { runtime, cache, memory }
    }
    fn scaled(top: u32, bottom: u32) -> Self {
        let mut bench = Self::new();
        bench.cache.set_scales(ResolutionScale::whole(top), ResolutionScale::whole(bottom));
        bench.tick();
        bench.runtime.calls.clear();
        bench
    }
    fn tick(&mut self) {
        self.runtime.tick += 1;
        self.cache.tick_frame(&mut self.runtime, &Default::default());
    }
    fn bytes(&self, addr: PAddr, len: u32) -> Vec<u8> {
        dump(&self.memory, addr, len)
    }
    /// The game reads.
    fn read(&mut self, addr: PAddr, len: u32) -> Vec<u8> {
        self.cache.note_cpu_read(&mut self.runtime, None, addr, len);
        self.cache.flush(&mut self.runtime, addr, len);
        self.bytes(addr, len)
    }
    /// The game writes.
    fn write(&mut self, addr: PAddr, bytes: &[u8]) {
        self.cache.invalidate(&mut self.runtime, addr, bytes.len() as u32, SlotId::NONE);
        assert!(self.memory.write_phys(addr, bytes));
    }
    fn target(&mut self, regs: &RegsInternal, uses: (bool, bool), overwrites: (bool, bool)) -> DrawTarget {
        self.cache.draw_target(&mut self.runtime, regs, uses, overwrites).unwrap()
    }
    /// A draw that fills its viewport.
    fn draw(&mut self, regs: &RegsInternal, colour: Option<[f32; 4]>, depth: Option<(f32, u8)>) -> FramebufferParams {
        let uses = (colour.is_some(), depth.is_some());
        let target = self.target(regs, uses, (false, false));
        let params = self.cache.framebuffers[target.framebuffer];
        let clears = [
            (params.colour, params.colour_level, colour.map(ClearValue::Colour)),
            (params.depth, params.depth_level, depth.map(|(depth, stencil)| ClearValue::Depth(depth, stencil))),
        ];
        for (surface, level, value) in clears {
            if let Some(value) = value {
                let clear = TextureClear { level, layer: 0, rect: target.areas.draw, value };
                self.runtime.clear(&mut self.cache.surfaces[surface], &clear);
            }
        }
        self.cache.finish_draw(&mut self.runtime, &target, uses.0, uses.1);
        params
    }
    fn texture(&mut self, format: PixelFormat, addr: PAddr, (width, height): (u32, u32), max_level: u32) -> SlotId {
        let info = TextureInfo { addr, width, height, format: format as u32, ..Default::default() };
        self.cache.texture(&mut self.runtime, &info, max_level)
    }
    fn scale(&self, id: SlotId) -> ResolutionScale {
        self.cache.params(id).scale.scale
    }
    /// What has to hold at any time.
    fn check(&self) {
        for (range, owner) in self.cache.dirty.iter() {
            let base = self.cache.base(owner);
            assert!(base.flags & flag::REGISTERED != 0, "a surface that is gone has the newest of {range:x?}");
            assert!(base.is_valid(&range) && base.params.addr <= range.start && range.end <= base.params.end);
        }
        let mut pages = BTreeMap::new();
        for range in self.cache.cached() {
            for page in range.start.0 >> 12..=(range.end.0 - 1) >> 12 {
                *pages.entry(page).or_insert(0) += 1;
            }
        }
        for page in 0x18000..0x18600 {
            let count = pages.get(&page).copied().unwrap_or(0);
            let held = self.cache.cached_pages.overlapping(&(page..page + 1)).next().map_or(0, |(_, count)| count);
            assert_eq!(held, count, "page {page:x}");
        }
    }
}
fn dump(memory: &GuestMemory, addr: PAddr, len: u32) -> Vec<u8> {
    let mut bytes = vec![0; len as usize];
    assert!(memory.phys(addr, len).unwrap().copy_to(0, &mut bytes));
    bytes
}

/// For the software renderer, which has no caches.
struct Uncached;
impl Rasterizer for Uncached {
    fn draw_accelerated(&mut self, _: &mut PicaState, _: bool, _: &DrawHints) -> bool {
        false
    }
    fn draw_triangles(&mut self, _: &mut PicaState, _: &[OutputVertex], _: &DrawHints) {}
    fn fill(&mut self, _: &MemoryFillConfig) -> bool {
        false
    }
    fn display_transfer(&mut self, _: &DisplayTransferConfig) -> bool {
        false
    }
    fn texture_copy(&mut self, _: &DisplayTransferConfig) -> bool {
        false
    }
    fn flush(&mut self, _: PAddr, _: u32) {}
    fn invalidate(&mut self, _: PAddr, _: u32) {}
    fn flush_all(&mut self) {}
    fn clear_all(&mut self, _: bool) {}
}

/// The float24 of a whole number that is not 0.
fn float24(value: u32) -> u32 {
    let bits = (value as f32).to_bits();
    ((bits >> 23) - 127 + 63) << 16 | (bits & 0x7F_FFFF) >> 7
}
/// Registers for draws into buffers of this size, through all of them.
fn target_regs(colour: PAddr, depth: PAddr, (width, height): (u32, u32)) -> RegsInternal {
    let mut regs = RegsInternal::default();
    let target = regs.framebuffer.framebuffer_mut();
    target.set_color_buffer_address(colour.0 / 8);
    target.set_depth_buffer_address(depth.0 / 8);
    target.set_width(width);
    target.set_height_minus_1(height - 1);
    target.set_color_format(ColorFormat::RGBA8);
    target.set_depth_format(DepthFormat::D24S8);
    target.set_flip(true);
    set_viewport(&mut regs, 0, 0, width, height);
    regs
}
fn set_viewport(regs: &mut RegsInternal, x: i32, y: i32, width: u32, height: u32) {
    regs.rasterizer.viewport_corner_mut().set_x(x);
    regs.rasterizer.viewport_corner_mut().set_y(y);
    regs.rasterizer.set_viewport_size_x(float24(width / 2));
    regs.rasterizer.set_viewport_size_y(float24(height / 2));
}
fn fill_config(start: PAddr, end: PAddr, bytes: u32, value: u32) -> MemoryFillConfig {
    let mut config = MemoryFillConfig::default();
    config.set_address_start(start.0 / 8);
    config.set_address_end(end.0 / 8);
    config.set_value_32bit(value);
    config.set_fill_24bit(bytes == 3);
    config.set_fill_32bit(bytes == 4);
    config
}
fn transfer_config(from: PAddr, to: PAddr, (width, height): (u32, u32)) -> DisplayTransferConfig {
    let mut config = DisplayTransferConfig::default();
    config.set_input_address(from.0 / 8);
    config.set_output_address(to.0 / 8);
    config.set_input_width(width);
    config.set_input_height(height);
    config.set_output_width(width);
    config.set_output_height(height);
    config
}
/// All in bytes.
fn copy_config(from: PAddr, to: PAddr, size: u32, input: (u32, u32), output: (u32, u32)) -> DisplayTransferConfig {
    let mut config = DisplayTransferConfig::default();
    config.set_input_address(from.0 / 8);
    config.set_output_address(to.0 / 8);
    config.set_is_texture_copy(true);
    let copy = config.texture_copy_mut();
    copy.set_size(size);
    copy.set_input_width(input.0 / 16);
    copy.set_input_gap(input.1 / 16);
    copy.set_output_width(output.0 / 16);
    copy.set_output_gap(output.1 / 16);
    config
}

struct Random(u64);
impl Random {
    fn below(&mut self, end: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 20) % u64::from(end)) as u32
    }
    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len() as u32) as usize]
    }
}

const ARENA: u32 = 0x1_8000;

/// Puts a rectangle of one pixel into a tiled buffer.
fn draw_in_memory(
    memory: &GuestMemory,
    buffer: PAddr,
    (width, height): (u32, u32),
    area: Rect<u32>,
    flipped: bool,
    pixel: &[u8],
) {
    for y in area.bottom..area.top {
        for x in area.left..area.right {
            // The rows of a picture begin at its top in memory.
            let row = if flipped { y } else { height - 1 - y };
            let morton = (0..3).map(|bit| (x >> bit & 1) << (2 * bit) | (row >> bit & 1) << (2 * bit + 1)).sum::<u32>();
            let index = (row / 8 * width + x / 8 * 8) * 8 + morton;
            assert!(memory.write_phys(buffer.offset(index * pixel.len() as u32), pixel));
        }
    }
}

/// What was done, shown when a comparison fails or something panics.
#[derive(Default)]
struct History(Vec<String>);
impl History {
    fn add(&mut self, what: String) {
        self.0.push(what);
    }
}
impl Drop for History {
    fn drop(&mut self) {
        if std::thread::panicking() {
            println!("{:#?}", self.0);
        }
    }
}
fn assert_same(addr: PAddr, got: &[u8], expected: &[u8]) {
    let differs: Vec<_> = (0..got.len()).filter(|&at| got[at] != expected[at]).collect();
    if let [first, .., last] | [first @ last] = differs[..] {
        panic!(
            "{} bytes from {:x} to {:x} differ, first {:x} for {:x}",
            differs.len(),
            addr.0 + first as u32,
            addr.0 + last as u32,
            got[first],
            expected[first]
        );
    }
}

/// Random work, with every result compared to that of the software renderer.
fn compare_with_software(seed: u64, scale: u32, steps: u32) -> BTreeMap<&'static str, u32> {
    let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut bench = Bench::scaled(scale, scale);
    let model = GuestMemory::new(false).unwrap();
    let software = Blitter::new(model.clone());
    let start: Vec<u8> = (0..ARENA).map(|_| random.below(256) as u8).collect();
    assert!(model.write_phys(BASE, &start) && bench.memory.write_phys(BASE, &start));

    let place = |random: &mut Random| BASE.offset(random.below(0x20) * 0x400);
    let sizes = [(64, 32), (64, 64), (64, 128), (32, 32), (32, 64), (128, 64)];
    // Rows of one width only, or the run is over before long, see below.
    let sizes = if seed % 4 < 2 { &sizes[..3] } else { &sizes };
    let mut history = History::default();
    let mut drawn = None;
    for _ in 0..steps {
        // From there on a picture is not what memory would have, as in the C++.
        if bench.cache.figures.inexact != 0 {
            *bench.runtime.calls.entry("inexact").or_default() += 1;
            return bench.runtime.calls;
        }
        let mut accelerated = None;
        match random.below(16) {
            0..=1 => {
                let start = place(&mut random);
                // Whole patterns: the software renderer writes the last one out, past the end.
                let end = start.offset(0x300 * (1 + random.below(0x18)));
                let value = if random.below(2) == 0 { 0 } else { random.below(u32::MAX) };
                let config = fill_config(start, end, 2 + random.below(3), value);
                history.add(format!("fill {}", config.debug_name()));
                software.fill(&config, &mut Uncached);
                accelerated = Some(bench.cache.fill(&mut bench.runtime, &config));
                if accelerated == Some(false) {
                    bench.cache.clear_all(&mut bench.runtime, true);
                    Blitter::new(bench.memory.clone()).fill(&config, &mut Uncached);
                }
            }
            2..=5 => {
                let (width, height) = random.of(sizes);
                let (colour, depth) = (place(&mut random), place(&mut random));
                let mut regs = target_regs(colour, depth, (width, height));
                let target = regs.framebuffer.framebuffer_mut();
                target.set_color_format(random.of(&[ColorFormat::RGBA8, ColorFormat::RGB8, ColorFormat::RGB565]));
                target.set_depth_format(random.of(&[DepthFormat::D16, DepthFormat::D24, DepthFormat::D24S8]));
                target.set_flip(random.below(3) != 0);
                let flipped = target.is_flipped();
                let formats = [
                    PixelFormat::of_colour_buffer(target.color_format().0),
                    PixelFormat::of_depth_buffer(target.depth_format().0),
                ];
                if random.below(3) == 0 {
                    set_viewport(&mut regs, 8, 16, width / 2, height / 4);
                }
                let area = regs.rasterizer.viewport_rect().map(|edge| edge as u32);
                let apart = colour.0.abs_diff(depth.0) >= width * height * 4;
                let (uses_colour, uses_depth) = random.of(&[(true, false), (false, true), (true, true)]);
                let uses_depth = uses_depth && (apart || !uses_colour);
                let values = [
                    ClearValue::Colour([0; 4].map(|_: i32| random.below(256) as f32 / 255.0)),
                    ClearValue::Depth(random.below(0x10000) as f32 / 65535.0, random.below(256) as u8),
                ];
                history.add(format!(
                    "draw {width}x{height} {area:?} {:?} {:?} flipped {flipped}",
                    uses_colour.then_some((colour, formats[0])),
                    uses_depth.then_some((depth, formats[1]))
                ));
                for ((buffer, used), (format, value)) in
                    [(colour, uses_colour), (depth, uses_depth)].into_iter().zip(formats.into_iter().zip(values))
                {
                    if used {
                        let pixel = guest_pixel(format, value);
                        draw_in_memory(&model, buffer, (width, height), area, flipped, &pixel);
                    }
                }
                if uses_colour {
                    drawn = Some((colour, width * 8 * formats[0].bytes_per_pixel(), height));
                }
                let [ClearValue::Colour(rgba), ClearValue::Depth(depth, stencil)] = values else { unreachable!() };
                bench.draw(&regs, uses_colour.then_some(rgba), uses_depth.then_some((depth, stencil)));
            }
            6..=7 => {
                let mut config = transfer_config(place(&mut random), place(&mut random), random.of(sizes));
                let format = random.of(&[GuestFormat::RGBA8, GuestFormat::RGB8, GuestFormat::RGB565]);
                config.set_input_format(format);
                config.set_output_format(format);
                config.set_flip_vertically(random.below(2) == 0);
                config.set_input_linear(random.below(3) == 0);
                config.set_dont_swizzle(random.below(3) == 0);
                match random.below(4) {
                    // The left part of each row.
                    0 => {
                        config.set_output_width(config.input_width() / 2);
                        config.set_crop_input_lines(random.below(2) == 0);
                    }
                    // The mock takes averages at this scale only, and the software renderer of tiles.
                    1 if scale == 1 && format != GuestFormat::RGB565 && !config.input_linear() => {
                        config.set_scaling(random.of(&[ScalingMode::SCALE_X, ScalingMode::SCALE_XY]));
                    }
                    _ => {}
                }
                let size = config.input_width() * config.input_height() * format.bytes_per_pixel();
                if config.physical_input_address().0.abs_diff(config.physical_output_address().0) < size {
                    continue;
                }
                history.add(format!("transfer {} flags {:x}", config.debug_name(), config.flags()));
                software.display_transfer(&config, &mut Uncached);
                accelerated = Some(bench.cache.display_transfer(&mut bench.runtime, &config));
                if accelerated == Some(false) {
                    bench.cache.clear_all(&mut bench.runtime, true);
                    Blitter::new(bench.memory.clone()).display_transfer(&config, &mut Uncached);
                }
            }
            8..=11 => {
                // Mostly rows of tiles of what was drawn last.
                let mut row = random.of(&[0x80, 0x100, 0x200, 0x400, 0x800]);
                let (mut from, to) = (place(&mut random), place(&mut random));
                let mut rows = random.of(&[1, 2, 4, 8]);
                if let Some((addr, row_bytes, height)) = drawn
                    && random.below(8) != 0
                {
                    row = row_bytes;
                    rows = rows.min(height / 8);
                    from = addr.offset(row * random.below(height / 8 - rows + 1));
                }
                let size = row * rows;
                let mut side = || {
                    random.of(&[
                        (0, 0),
                        (row, 0),
                        (row, row),
                        (row / 2, row / 2),
                        (row / 4, row - row / 4),
                        (row, 3 * row),
                    ])
                };
                let (input, output) = (side(), side());
                let end = |start: PAddr, (width, gap): (u32, u32)| {
                    if gap == 0 { start.0 + size } else { start.0 + size / width * (width + gap) }
                };
                if from.0 < end(to, output) && to.0 < end(from, input) {
                    continue;
                }
                let config = copy_config(from, to, size, input, output);
                *bench.runtime.calls.entry("texture copy").or_default() += 1;
                history.add(format!("copy {} {:x?}", config.debug_name(), config.texture_copy()));
                software.texture_copy(&config, &mut Uncached);
                accelerated = Some(bench.cache.texture_copy(&mut bench.runtime, &config));
                *bench.runtime.calls.entry("copies taken over").or_default() += u32::from(accelerated == Some(true));
                if accelerated == Some(false) {
                    bench.cache.clear_all(&mut bench.runtime, true);
                    Blitter::new(bench.memory.clone()).texture_copy(&config, &mut Uncached);
                }
            }
            12 => {
                let len = random.of(&[1, 4, 8, 0x80, 0x1000]);
                let addr = place(&mut random).offset(random.below(0x100) * 8);
                let bytes: Vec<u8> = (0..len).map(|_| random.below(256) as u8).collect();
                history.add(format!("write {:x} {len:x}", addr.0));
                assert!(model.write_phys(addr, &bytes));
                bench.write(addr, &bytes);
            }
            13 => {
                let len = random.of(&[1, 4, 8, 0x123, 0x1000]);
                let addr = place(&mut random).offset(random.below(0x400));
                history.add(format!("read {:x} {len:x}", addr.0));
                assert_same(addr, &bench.read(addr, len), &dump(&model, addr, len));
            }
            14 => {
                let format = random.of(&[
                    PixelFormat::Rgba8,
                    PixelFormat::Rgb565,
                    PixelFormat::Ia8,
                    PixelFormat::I8,
                    PixelFormat::I4,
                    PixelFormat::Etc1,
                    PixelFormat::Etc1A4,
                ]);
                let (size, addr, max_level) = (random.of(sizes), place(&mut random), random.below(3));
                history.add(format!("texture {:x} {format:?} {size:?} levels {max_level}", addr.0));
                let id = bench.texture(format, addr, size, max_level);
                if bench.cache.figures.inexact != 0 {
                    continue;
                }
                let surface = &bench.cache.surfaces[id];
                let params = &surface.base.params;
                assert_eq!((params.addr, params.width, params.height), (addr, size.0, size.1));
                // One with more levels does too, but the others need not be up to date.
                for level in 0..params.levels.min(max_level + 1) {
                    let part = params.from_interval(params.level_interval(level));
                    let expected = decoded(&part, &dump(&model, part.addr, part.size));
                    for (at, texel) in expected.iter().enumerate() {
                        let (x, y) = (at as u32 % part.width, at as u32 / part.width);
                        let scale = surface.size(level).0 / part.width;
                        let host = surface.levels[level as usize][surface.at(level, 0, x * scale, y * scale)];
                        let bytes = format.bytes_per_pixel() as usize;
                        assert_eq!(host[..bytes], texel[..bytes], "({x}, {y})");
                    }
                }
            }
            _ => {
                history.add("tick".into());
                bench.tick();
            }
        }
        *bench.runtime.calls.entry(if accelerated == Some(false) { "refused" } else { "done" }).or_default() += 1;
        bench.check();
        if bench.runtime.staging.len() > 1 << 24 {
            bench.runtime.staging.clear();
        }
    }
    if bench.cache.figures.inexact != 0 {
        return bench.runtime.calls;
    }
    bench.cache.flush_all(&mut bench.runtime);
    assert_same(BASE, &bench.bytes(BASE, ARENA), &dump(&model, BASE, ARENA));
    bench.cache.clear_all(&mut bench.runtime, false);
    // All but the two that stand for nothing.
    assert_eq!(bench.cache.surfaces.iter().count(), 2);
    assert!(bench.cache.framebuffers.iter().next().is_none());
    bench.check();
    bench.runtime.calls
}

#[test]
fn random_work_comes_to_what_the_software_renderer_makes_of_it() {
    let mut calls = BTreeMap::<_, u32>::new();
    // Short runs first: what goes wrong in one of them is easier to find.
    for (steps, seeds) in [(5, 1..=400), (20, 1000..=1200), (100, 2000..=2100)] {
        for seed in seeds {
            for (name, count) in compare_with_software(seed, 1 + (seed % 2) as u32, steps) {
                *calls.entry(name).or_default() += count;
            }
        }
    }
    for name in ["copy", "blit", "reinterpret", "relayout", "upload", "download", "clear", "scale up"] {
        assert!(calls.contains_key(name), "{name} did not happen: {calls:?}");
    }
    assert!(calls["copies taken over"] > 200, "{calls:?}");
}

const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const NOWHERE: PAddr = PAddr(0x1840_0000);

#[test]
fn a_texture_and_a_target_are_looked_up_once() {
    let mut bench = Bench::new();
    let regs = target_regs(BASE, BASE.offset(0x8000), (64, 64));
    let first = bench.draw(&regs, Some(RED), Some((1.0, 0)));
    let asked = bench.cache.last_target.clone().unwrap();
    let texture = bench.texture(PixelFormat::Rgb565, BASE.offset(0x10000), (64, 64), 0);
    // The texture is a new surface.
    assert!(bench.cache.last_target.is_none());

    // The second draw finds it as the third will.
    assert_eq!(bench.draw(&regs, Some(BLUE), Some((0.0, 0))), first);
    let epochs = (bench.cache.set_epoch, bench.cache.validity_epoch);
    let tick = bench.cache.base(first.colour).modification_tick;
    assert_eq!(bench.draw(&regs, Some(RED), Some((1.0, 0))), first);
    assert_eq!(bench.texture(PixelFormat::Rgb565, BASE.offset(0x10000), (64, 64), 0), texture);
    assert_eq!((bench.cache.set_epoch, bench.cache.validity_epoch), epochs);
    // The draw is noted all the same.
    assert_eq!(bench.cache.base(first.colour).modification_tick, tick + 1);
    assert_eq!(bench.cache.last_target.clone().unwrap().scale_of_colour_at(BASE), asked.scale_of_colour_at(BASE));
    assert_eq!(bench.runtime.take("create"), 3);

    // What the game writes is seen.
    bench.write(BASE.offset(0x10000), &[1; 16]);
    assert_eq!(bench.texture(PixelFormat::Rgb565, BASE.offset(0x10000), (64, 64), 0), texture);
    assert_eq!(bench.runtime.take("upload"), 4);
}

#[test]
fn what_is_no_texture_is_transparent() {
    let mut bench = Bench::new();
    assert_eq!(bench.texture(PixelFormat::Rgba8, PAddr(0), (64, 64), 0), NULL_SURFACE);
    let of_format = |format| TextureInfo { addr: BASE, width: 8, height: 8, format, ..Default::default() };
    assert_eq!(bench.cache.texture(&mut bench.runtime, &of_format(15), 0), NULL_SURFACE);
    let cube = TextureCubeConfig { faces: [PAddr(0); 6], width: 0, levels: 1, format: 0 };
    assert_eq!(bench.cache.texture_cube(&mut bench.runtime, &cube), NULL_SURFACE_CUBE);
    assert!(bench.runtime.calls.is_empty());
    for (id, layers) in [(NULL_SURFACE, 1), (NULL_SURFACE_CUBE, 6)] {
        assert_eq!(bench.cache.surfaces[id].levels, [vec![[0; 4]; layers]]);
    }
    assert!(!bench.cache.surface(&mut bench.runtime, &SurfaceParams::default(), ScaleMatch::Exact, true).is_some());
    // Behind the end of memory there is nothing to read, and nothing goes wrong.
    bench.texture(PixelFormat::Rgba8, PAddr(0x185F_F000), (64, 64), 0);
    bench.texture(PixelFormat::Rgba8, PAddr(0x1000_0000), (64, 64), 0);
}

/// Half a tile: a surface for this one use.
#[test]
fn a_texture_of_four_pixels_is_cut_out() {
    let mut bench = Bench::new();
    let texels: Vec<u8> = (0..=255).collect();
    assert!(bench.memory.write_phys(BASE, &texels));
    let id = bench.texture(PixelFormat::Rgba8, BASE, (4, 4), 0);
    assert_eq!(bench.cache.surfaces[id].size(0), (4, 4));
    let whole = decoded(&tiled(PixelFormat::Rgba8, 8, 8), &texels);
    // The top left corner; rows go up from the bottom.
    assert_eq!(bench.cache.surfaces[id].levels[0][0], whole[4 * 8]);
    assert_eq!(bench.cache.surfaces[id].levels[0][15], whole[7 * 8 + 3]);
    assert_eq!(bench.cache.sentenced_surfaces(), [id]);
}

#[test]
fn a_target_that_is_filled_every_frame_keeps_its_image() {
    let mut bench = Bench::new();
    let regs = target_regs(BASE, NOWHERE, (64, 64));
    let first = bench.draw(&regs, Some(RED), None);
    bench.runtime.lag = 3;
    for _ in 0..5 {
        let fill = fill_config(BASE, BASE.offset(0x4000), 4, 0);
        assert!(bench.cache.fill(&mut bench.runtime, &fill));
        assert!(!bench.cache.surfaces[first.colour].base.flags & flag::REGISTERED != 0);
        bench.tick();
        // The GPU is not through with it, but it is just what is needed.
        assert_eq!(bench.draw(&regs, Some(BLUE), None), first);
    }
    assert_eq!(bench.cache.framebuffers.iter().count(), 1);
    // One for each fill besides.
    assert_eq!(bench.runtime.take("create"), 1 + 5);

    // Given up for good, it goes some frames later.
    bench.write(BASE, &[0; 0x4000]);
    for _ in 0..7 {
        bench.tick();
    }
    assert_eq!(bench.cache.sentenced_surfaces(), [first.colour]);
    bench.tick();
    assert!(bench.cache.sentenced_surfaces().is_empty() && !bench.cache.surfaces.contains(first.colour));
    assert!(bench.cache.framebuffers.iter().next().is_none());
}

/// Depth that the draw replaces is not brought, but an image with nothing in it is cleared.
#[test]
fn what_is_overwritten_is_not_brought() {
    let mut bench = Bench::new();
    let (colour, depth) = (BASE, BASE.offset(0x8000));
    // Colour pixels in the memory of the depth buffer, which would have to be read back.
    bench.draw(&target_regs(depth, NOWHERE, (32, 32)), Some(RED), None);
    let regs = target_regs(colour, depth, (64, 64));
    bench.runtime.calls.clear();
    bench.runtime.clears.clear();
    let target = bench.target(&regs, (true, true), (false, true));
    assert_eq!((bench.runtime.take("upload"), bench.runtime.take("download")), (1, 0));
    let whole = Rect { left: 0, top: 64, right: 64, bottom: 0 };
    let clear = TextureClear { level: 0, layer: 0, rect: whole, value: ClearValue::Depth(1.0, 0) };
    assert_eq!(bench.runtime.clears, [(depth, clear)]);
    bench.cache.finish_draw(&mut bench.runtime, &target, true, true);

    // From then on it has old values and no clear is needed.
    bench.draw(&target_regs(depth, NOWHERE, (32, 32)), Some(RED), None);
    bench.runtime.clears.clear();
    bench.target(&regs, (true, true), (false, true));
    assert!(bench.runtime.clears.is_empty());
    assert_eq!(bench.runtime.take("download"), 0);
    // Without the promise it is read back.
    bench.draw(&target_regs(depth, NOWHERE, (32, 32)), Some(RED), None);
    bench.target(&regs, (true, true), (false, false));
    assert!(bench.runtime.take("download") + bench.runtime.take("relayout") + bench.cache.figures.inexact != 0);
}

/// Only the rows of the copy change hands, and what is between them is not read back for it.
#[test]
fn columns_leave_the_gaps_to_who_has_them() {
    let mut bench = Bench::new();
    let (strip, picture) = (BASE, BASE.offset(0x8000));
    bench.draw(&target_regs(strip, NOWHERE, (32, 64)), Some(RED), None);
    // The picture's memory has pixels of another format, as many in a row.
    let mut old = target_regs(picture, NOWHERE, (64, 128));
    old.framebuffer.framebuffer_mut().set_color_format(ColorFormat::RGB565);
    let old_id = bench.draw(&old, Some(BLUE), None).colour;
    bench.runtime.calls.clear();

    // 32 pixels of RGBA8 in rows of tiles, into every other 0x400 bytes.
    let config = copy_config(strip, picture, 0x2000, (0, 0), (0x400, 0x400));
    assert!(bench.cache.texture_copy(&mut bench.runtime, &config));
    bench.check();
    assert_eq!(bench.runtime.take("download"), 0);
    let owners: Vec<_> = bench.cache.dirty.overlapping(&(picture..picture.offset(0x4000))).map(|(_, id)| id).collect();
    assert_eq!(owners.len(), 16);
    assert!(owners.iter().enumerate().all(|(row, &id)| (id == old_id) == (row % 2 == 1)));
    let red = color::encode_rgba8([255, 0, 0, 255]).repeat(0x100);
    assert_eq!(bench.read(picture, 0x400), red);
    assert_eq!(bench.read(picture.offset(0x3800), 0x400), red);
    // Blue in the old format.
    assert_eq!(bench.read(picture.offset(0x3C00), 0x400), [0x1F, 0].repeat(0x200));
}

/// What is brought into the gaps can raise the scale of the destination. The columns, at the console's, do not fit then.
#[test]
fn columns_do_not_go_into_an_image_that_was_enlarged_for_the_gaps() {
    let mut bench = Bench::scaled(2, 2);
    let (strip, picture) = (BASE, BASE.offset(0x8000));
    bench.texture(PixelFormat::Rgba8, strip, (32, 128), 0);
    // The upper half of the picture.
    bench.draw(&target_regs(picture, NOWHERE, (64, 64)), Some(BLUE), None);
    let config = copy_config(strip, picture, 0x4000, (0, 0), (0x400, 0x400));
    assert!(!bench.cache.texture_copy(&mut bench.runtime, &config));
    assert!(bench.runtime.take("scale up") != 0);
    assert!(bench.read(picture, 0x4000) == color::encode_rgba8([0, 0, 255, 255]).repeat(0x1000));
}

/// The rows of a level are counted from its own height.
#[test]
fn a_draw_into_a_level_owns_that_level() {
    let mut bench = Bench::new();
    let texture = bench.texture(PixelFormat::Rgba8, BASE, (64, 64), 1);
    let level = BASE.offset(0x4000);
    let found = bench.draw(&target_regs(level, NOWHERE, (32, 32)), Some(RED), None);
    assert_eq!((found.colour, found.colour_level), (texture, 1));
    assert!(bench.cache.dirty.iter().eq([(level..level.offset(0x1000), texture)]));
    assert!(bench.read(level, 0x1000) == color::encode_rgba8([255, 0, 0, 255]).repeat(0x400));
}

#[test]
fn a_fill_is_no_colour_of_blocks() {
    let mut bench = Bench::new();
    assert!(bench.cache.fill(&mut bench.runtime, &fill_config(BASE, BASE.offset(0x1000), 2, 0xA0A0)));
    bench.texture(PixelFormat::Etc1A4, BASE, (64, 64), 0);
    assert_eq!((bench.runtime.take("clear"), bench.runtime.take("upload")), (0, 1));
    // Pixels of two bytes are.
    bench.texture(PixelFormat::Rgb565, BASE, (32, 64), 0);
    assert_eq!(bench.runtime.take("upload"), 0);
}

#[test]
fn a_transfer_of_more_than_its_rows_is_refused() {
    let mut bench = Bench::new();
    let mut config = transfer_config(BASE, BASE.offset(0x8000), (64, 64));
    config.set_input_width(32);
    assert!(!bench.cache.display_transfer(&mut bench.runtime, &config));
}

/// The same bookkeeping as with a search for each row.
#[test]
fn rows_are_noted_at_once_as_one_by_one() {
    let mut random = Random(77);
    for _ in 0..200 {
        let (mut at_once, mut one_by_one) = (Bench::new(), Bench::new());
        let count = 1 + random.below(3);
        let others: Vec<_> = (0..count).map(|_| BASE.offset(random.below(16) * 0x400)).collect();
        let (row_size, gap, rows) = (0x100 * (1 + random.below(4)), 0x100 * random.below(4), 1 + random.below(12));
        let owners = [&mut at_once, &mut one_by_one].map(|bench| {
            for &other in &others {
                bench.draw(&target_regs(other, NOWHERE, (32, 32)), Some(RED), None);
            }
            let params = SurfaceParams { addr: BASE, ..tiled(PixelFormat::Rgba8, 64, 128) };
            let mut params = SurfaceParams { stride: 0, ..params };
            params.update();
            bench.cache.surface(&mut bench.runtime, &params, ScaleMatch::Exact, false)
        });
        assert_eq!(owners[0], owners[1]);
        let owner = owners[0];
        at_once.cache.invalidate_rows(&mut at_once.runtime, BASE, (row_size, row_size + gap, rows), owner);
        for row in 0..rows {
            let addr = BASE.offset(row * (row_size + gap));
            one_by_one.cache.invalidate(&mut one_by_one.runtime, addr, row_size, owner);
        }
        // Piece by piece the ranges can be cut in more places, so byte by byte (a tile at a time).
        for at in (0..0x8000).step_by(0x100) {
            let piece = BASE.offset(at)..BASE.offset(at + 0x100);
            let state = |bench: &Bench| {
                let owner = bench.cache.dirty.overlapping(&piece).next().map(|(_, owner)| owner);
                let valid: Vec<_> = bench
                    .cache
                    .surfaces
                    .iter()
                    .filter(|(_, surface)| surface.base.flags & flag::REGISTERED != 0)
                    .map(|(id, surface)| (id, surface.base.is_valid(&piece), surface.base.given.covers(&piece)))
                    .collect();
                (owner, valid)
            };
            assert_eq!(state(&at_once), state(&one_by_one));
        }
        at_once.check();
    }
}

#[test]
fn a_small_target_that_is_read_every_frame_comes_late() {
    let mut bench = Bench::new();
    let regs = target_regs(BASE, NOWHERE, (8, 8));
    for frame in 0..9 {
        let level = frame as f32 / 255.0;
        bench.draw(&regs, Some([level; 4]), None);
        assert_eq!(bench.read(BASE, 0x100), [frame; 0x100]);
        bench.tick();
    }
    assert_eq!(bench.runtime.take("download"), 9);
    assert_eq!(bench.runtime.take("late download"), 0);

    // From here on the game reads memory without a call here.
    for frame in 10..14u8 {
        bench.draw(&regs, Some([f32::from(frame) / 255.0; 4]), None);
        // Handed out here, and what was on its way from the frame before arrives.
        bench.tick();
        bench.memory.guard.apply_late_writes(&bench.memory);
        let expected = if frame == 10 { 8 } else { frame - 1 };
        assert_eq!(bench.bytes(BASE, 0x100), [expected; 0x100], "frame {frame}");
    }
    assert_eq!((bench.runtime.take("download"), bench.runtime.take("late download")), (0, 4));
    // Nothing new, nothing copied.
    bench.tick();
    bench.tick();
    assert_eq!(bench.runtime.take("late download"), 0);
}

#[test]
fn pages_are_readable_until_something_newer_is_there() {
    let mut bench = Bench::new();
    let texture = BASE.offset(0x100);
    bench.texture(PixelFormat::Rgba8, texture, (32, 32), 0);
    let page = BASE.0 >> 12;
    bench.read(BASE, 4);
    // The next page too has a part of the texture, but nobody read there.
    assert!(bench.cache.readable.has(page) && !bench.cache.readable.has(page + 1));
    // No surface there.
    bench.read(BASE.offset(0x5000), 4);
    assert!(!bench.cache.readable.has(page + 5));

    bench.draw(&target_regs(BASE.offset(0x800), NOWHERE, (8, 8)), Some(RED), None);
    assert!(!bench.cache.readable.has(page));
    // Still something newer when the read comes, nothing after it.
    bench.read(BASE.offset(0x800), 0x100);
    assert!(!bench.cache.readable.has(page));
    bench.read(BASE, 4);
    assert!(bench.cache.readable.has(page));
    bench.check();
    bench.cache.clear_all(&mut bench.runtime, true);
    assert!(!bench.cache.readable.has(page) && bench.cache.cached().is_empty());
}

#[test]
fn readable_pages_come_out_in_ranges() {
    let mut pages = memory::ReadablePages::default();
    for page in [3, 63, 64, 127, 500, 1000] {
        pages.insert(page);
    }
    let mut take = |range| {
        let mut taken = Vec::new();
        pages.remove(range, |page| taken.push(page));
        taken
    };
    assert_eq!(take(4..=62), [0u32; 0]);
    assert_eq!(take(63..=126), [63, 64]);
    assert_eq!(take(501..=999), [0u32; 0]);
    assert_eq!(take(0..=0xF_FFFF), [3, 127, 500, 1000]);
    assert_eq!(take(0..=0xF_FFFF), [0u32; 0]);
}

#[test]
fn a_cube_follows_its_faces() {
    let mut bench = Bench::new();
    let faces = std::array::from_fn(|face| BASE.offset(face as u32 * 0x1000));
    for (face, &addr) in faces.iter().enumerate() {
        assert!(bench.memory.write_phys(addr, &[face as u8 + 1; 0x1000]));
    }
    let config = TextureCubeConfig { faces, width: 16, levels: 2, format: PixelFormat::Rgba8 as u32 };
    let cube = bench.cache.texture_cube(&mut bench.runtime, &config);
    let image = &bench.cache.surfaces[cube];
    for level in 0..2 {
        let (width, height) = image.size(level);
        for (at, texel) in image.levels[level as usize].iter().enumerate() {
            assert_eq!(*texel, [(at as u32 / (width * height)) as u8 + 1; 4]);
        }
    }
    assert_eq!(bench.runtime.take("copy"), 6);
    assert_eq!(bench.cache.texture_cube(&mut bench.runtime, &config), cube);
    assert_eq!(bench.runtime.take("copy"), 0);

    // A draw into one face.
    bench.draw(&target_regs(faces[2], NOWHERE, (16, 16)), Some([0.0; 4]), None);
    assert_eq!(bench.cache.texture_cube(&mut bench.runtime, &config), cube);
    // Without its faces it goes.
    bench.write(BASE, &[0; 0x6000]);
    assert!(bench.cache.cubes.is_empty());
    assert!(bench.cache.sentenced_surfaces().contains(&cube));
}

/// A target with a depth buffer of the same rows, whose picture is sampled with more of them.
#[test]
fn a_target_is_the_texture_it_is_sampled_as() {
    let mut bench = Bench::new();
    let (colour, depth) = (BASE, BASE.offset(0x10000));
    let regs = target_regs(colour, depth, (64, 80));
    bench.draw(&regs, Some(RED), Some((1.0, 0)));
    let texture = bench.texture(PixelFormat::Rgba8, colour, (64, 128), 0);
    let found = bench.draw(&regs, Some(BLUE), Some((1.0, 0)));
    assert_eq!(found.colour, texture);
    assert_eq!(bench.cache.params(found.depth).height, 128);
    bench.runtime.calls.clear();
    for _ in 0..3 {
        assert_eq!(bench.texture(PixelFormat::Rgba8, colour, (64, 128), 0), texture);
        assert_eq!(bench.draw(&regs, Some(RED), Some((1.0, 0))), found);
        bench.tick();
    }
    assert!(!bench.runtime.calls.contains_key("copy") && !bench.runtime.calls.contains_key("create"));
}

/// Castlevania: a finished picture of 240x400 is copied into a texture of 256x512.
#[test]
fn a_copy_goes_into_the_texture_it_is_sampled_as() {
    let mut bench = Bench::scaled(3, 3);
    let (from, to) = (BASE, BASE.offset(0x10000));
    for _ in 0..2 {
        bench.draw(&target_regs(from, NOWHERE, (64, 80)), Some(RED), None);
        let config = copy_config(from, to, 64 * 80 * 4, (0, 0), (0, 0));
        assert!(bench.cache.texture_copy(&mut bench.runtime, &config));
        bench.texture(PixelFormat::Rgba8, to, (64, 128), 0);
        bench.tick();
    }
    let texture = bench.texture(PixelFormat::Rgba8, to, (64, 128), 0);
    assert_eq!((bench.cache.params(texture).height, bench.scale(texture)), (128, ResolutionScale::whole(3)));
    assert!(bench.cache.dirty.overlapping(&(to..to.offset(0x100))).all(|(_, owner)| owner == texture));
}

#[test]
fn a_target_that_is_shrunk_is_drawn_at_half_the_scale() {
    let mut bench = Bench::new();
    bench.runtime.halves = true;
    let (from, depth, to) = (BASE, BASE.offset(0x8000), BASE.offset(0x10000));
    let regs = target_regs(from, depth, (64, 64));
    let mut config = transfer_config(from, to, (64, 64));
    config.set_scaling(ScalingMode::SCALE_X);
    let mut last = None;
    for _ in 0..3 {
        last = Some(bench.draw(&regs, Some(RED), Some((1.0, 0))));
        assert!(bench.cache.display_transfer(&mut bench.runtime, &config));
        bench.tick();
    }
    let last = last.unwrap();
    for id in [last.colour, last.depth] {
        let scale = bench.cache.params(id).scale;
        assert!(scale.half_x && !scale.half_y && scale.scale.is_native());
        assert_eq!(bench.cache.surfaces[id].size(0), (32, 64));
    }
    let blit = bench.runtime.blits.last().unwrap();
    assert!(blit.averages && blit.detail == (0, 0));
    assert_eq!((blit.src_rect.width(), blit.dst_rect.width()), (32, 32));

    // Another target that is tested against that depth goes along.
    let glow = target_regs(BASE.offset(0x18000), depth, (64, 64));
    let glow_id = bench.draw(&glow, Some(BLUE), Some((1.0, 0))).colour;
    assert!(bench.cache.params(glow_id).scale.half_x);

    // The game reads its target: whole from the next frame on.
    bench.read(from, 0x4000);
    bench.tick();
    // It clears its depth first, or the target would go by the half that is there.
    assert!(bench.cache.fill(&mut bench.runtime, &fill_config(depth, depth.offset(0x4000), 4, 0)));
    let whole = bench.draw(&regs, Some(RED), Some((1.0, 0)));
    assert!(!bench.cache.params(whole.colour).scale.half_x);
}

/// The next level of a texture is made from the one above, in one surface.
#[test]
fn a_transfer_makes_the_next_level() {
    let mut bench = Bench::scaled(2, 2);
    let regs = target_regs(BASE, NOWHERE, (64, 64));
    bench.draw(&regs, Some(RED), None);
    let texture = bench.texture(PixelFormat::Rgba8, BASE, (64, 64), 1);
    bench.draw(&regs, Some(BLUE), None);
    let mut config = transfer_config(BASE, BASE.offset(0x4000), (64, 64));
    config.set_scaling(ScalingMode::SCALE_XY);
    config.set_dont_swizzle(true);
    assert!(bench.cache.display_transfer(&mut bench.runtime, &config));
    let blit = *bench.runtime.blits.last().unwrap();
    assert!(blit.averages && blit.detail == (32, 32));
    let level = SurfaceParams { addr: BASE.offset(0x4000), ..tiled(PixelFormat::Rgba8, 32, 32) };
    let blue = color::encode_rgba8([0, 0, 255, 255]).repeat(0x400);
    assert!(bench.read(level.addr, level.size) == blue);
    assert!(bench.cache.surfaces.contains(texture));
}

/// Two screens through one buffer, each at its own scale.
#[test]
fn the_screens_do_not_take_each_others_picture() {
    let mut bench = Bench::scaled(3, 1);
    let screens = {
        let mut screens = <[FramebufferConfig; 2]>::default();
        for (screen, (addr, size)) in screens.iter_mut().zip([(0x1802_0000, (240, 400)), (0x1808_0000, (240, 320))]) {
            screen.set_width(size.0);
            screen.set_height(size.1);
            screen.set_stride(size.0 * 3);
            screen.set_address_left1(PAddr(addr));
            screen.set_address_left2(PAddr(addr));
            screen.set_color_format(GuestFormat::RGB8);
        }
        screens
    };
    let buffer = PAddr(0x1810_0000);
    let mut scales = Vec::new();
    for _ in 0..6 {
        for (screen, height) in [(0, 400), (1, 320)] {
            let mut regs = target_regs(buffer, NOWHERE, (240, 400));
            set_viewport(&mut regs, 0, 0, 240, height);
            let id = bench.draw(&regs, Some([RED, BLUE][screen]), None).colour;
            scales.push(bench.scale(id));
            let first_row = (400 - height) / 8 * 240 * 8 * 4;
            let mut config = transfer_config(buffer.offset(first_row), screens[screen].address_left1(), (240, height));
            config.set_output_format(GuestFormat::RGB8);
            config.set_input_format(GuestFormat::RGBA8);
            bench.cache.set_screens(&screens);
            // The formats of the mock's blit have to be the same, so only the search is of interest.
            let source = config.physical_input_address()..config.physical_input_address().offset(240 * height * 4);
            let dest = config.physical_output_address()..config.physical_output_address().offset(240 * height * 3);
            let found = bench.cache.screen_of(&dest);
            let expected = [crate::policies::Screen::Top, crate::policies::Screen::Bottom][screen];
            assert_eq!(found, Some(expected));
            let scale_match = bench.cache.match_for_copy(&source, found);
            assert_eq!(scale_match, [ScaleMatch::Upscale, ScaleMatch::Exact][screen]);
        }
        bench.runtime.tick += 1;
        bench.cache.tick_frame(&mut bench.runtime, &screens);
        bench.runtime.calls.remove("clear");
        if scales.len() == 10 {
            bench.runtime.calls.clear();
        }
    }
    assert_eq!(scales[10..], [ResolutionScale::whole(3), ResolutionScale::ONE]);
    // Nothing goes from one image to the other.
    for name in ["blit", "copy", "download", "upload", "scale up"] {
        assert_eq!(bench.runtime.take(name), 0, "{name}");
    }

    // A draw that samples the buffer it draws into has its own image of it, any other the newest.
    let mut regs = target_regs(buffer, NOWHERE, (240, 400));
    set_viewport(&mut regs, 0, 0, 240, 320);
    let own = bench.draw(&regs, Some(BLUE), None).colour;
    assert_eq!(bench.texture(PixelFormat::Rgba8, buffer, (240, 400), 0), own);
}

/// Shadow maps stay as large as the game made them.
#[test]
fn a_shadow_map_is_not_enlarged() {
    let mut bench = Bench::scaled(4, 4);
    let mut regs = target_regs(BASE, NOWHERE, (64, 64));
    let mode = |regs: &mut RegsInternal, mode| {
        regs.framebuffer.output_merger_mut().set_fragment_operation_mode(mode);
    };
    assert_eq!(bench.draw_scale(&regs), ResolutionScale::whole(4));
    mode(&mut regs, FragmentOperationMode::SHADOW);
    assert_eq!(bench.draw_scale(&regs), ResolutionScale::ONE);
    // The clear before the next one.
    mode(&mut regs, FragmentOperationMode::DEFAULT);
    assert_eq!(bench.draw_scale(&regs), ResolutionScale::ONE);
    // With a depth buffer it is something else.
    regs.framebuffer.framebuffer_mut().set_depth_buffer_address(BASE.offset(0x8000).0 / 8);
    let params = bench.draw(&regs, Some(RED), Some((1.0, 0)));
    assert_eq!(bench.scale(params.colour), ResolutionScale::whole(4));
}
impl Bench {
    fn draw_scale(&mut self, regs: &RegsInternal) -> ResolutionScale {
        let id = self.draw(regs, Some(RED), None).colour;
        self.scale(id)
    }
}

#[test]
fn small_blur_targets_stay_small() {
    let mut bench = Bench::scaled(4, 4);
    let (first, second) = (BASE, BASE.offset(0x8000));
    let regs = target_regs(first, NOWHERE, (64, 64));
    let picture = |addr| (addr, 64, 64);
    // An atlas that the game loaded is none.
    bench.texture(PixelFormat::Rgba8, first, (64, 64), 0);
    bench.cache.note_native_blur_target(picture(first), picture(second));
    assert_eq!(bench.draw_scale(&regs), ResolutionScale::whole(4));
    bench.cache.note_native_blur_target(picture(first), picture(second));
    assert_eq!(bench.draw_scale(&regs), ResolutionScale::ONE);
    assert_eq!(bench.draw_scale(&target_regs(second, NOWHERE, (64, 64))), ResolutionScale::ONE);
    let params = bench.cache.params(bench.cache.surfaces_in(second, 4)[0]).clone();
    assert!(bench.cache.is_native_blur_target(&params));
}

#[test]
fn changed_scales_drop_the_surfaces_and_keep_the_picture() {
    let mut bench = Bench::new();
    bench.draw(&target_regs(BASE, NOWHERE, (64, 64)), Some(RED), None);
    bench.cache.set_scales(ResolutionScale::whole(2), ResolutionScale::whole(2));
    assert_eq!(bench.cache.cached().len(), 1);
    bench.tick();
    assert!(bench.cache.cached().is_empty() && bench.cache.is_upscaled());
    assert_eq!(bench.bytes(BASE, 0x4000), color::encode_rgba8([255, 0, 0, 255]).repeat(0x1000));

    let settings = Settings { resolution_factor: 3.0, bottom_resolution_factor: 1.0, ..Default::default() };
    let bench = Bench::with(&settings);
    assert_eq!(bench.cache.scales.top, ResolutionScale::whole(3));
    assert!(bench.cache.screens_differ());
}

#[test]
fn the_owner_of_what_is_written_is_told() {
    let mut bench = Bench::new();
    let told = Arc::new(std::sync::Mutex::new(Vec::new()));
    let list = told.clone();
    bench.cache.set_guest_write_callback(Some(Box::new(move |addr, len| list.lock().unwrap().push((addr, len)))));
    bench.draw(&target_regs(BASE, NOWHERE, (64, 64)), Some(RED), None);
    // Only what is asked for, but all of it for the CPU.
    bench.read(BASE.offset(0x100), 0x100);
    bench.read(BASE.offset(0x200), 4);
    assert_eq!(*told.lock().unwrap(), [(BASE.offset(0x100), 0x100), (BASE.offset(0x200), 0x3E00)]);
    // One surface is asked for, and it has nothing there.
    let id = bench.cache.surfaces_in(BASE, 4)[0];
    bench.draw(&target_regs(BASE, NOWHERE, (64, 64)), Some(RED), None);
    bench.cache.write_back_of(&mut bench.runtime, BASE, 0x100, NULL_SURFACE);
    assert_eq!(told.lock().unwrap().len(), 2);
    bench.cache.write_back_of(&mut bench.runtime, BASE, 0x100, id);
    assert_eq!(told.lock().unwrap().len(), 3);
}

#[test]
fn samplers_are_made_once() {
    let mut bench = Bench::new();
    let config = |filter| {
        let mut config = TextureConfig::default();
        config.set_mag_filter(filter);
        config
    };
    let (linear, nearest) = (config(GuestFilter::LINEAR), config(GuestFilter::NEAREST));
    let mut sampler = |config, unfiltered| bench.cache.sampler_of(&mut bench.runtime, config, unfiltered);
    let first = sampler(&linear, false);
    let second = sampler(&nearest, false);
    assert_ne!(first, second);
    assert_eq!((sampler(&linear, false), sampler(&linear, true)), (first, second));
    assert_eq!(bench.runtime.take("sampler"), 2);
}

/// Removes itself.
struct Folder(std::path::PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_pack_replaces_a_texture() {
    let folder = Folder(std::env::temp_dir().join(format!("cal3ds-cache-{}", std::process::id())));
    let title = 0x0004_0000_0012_3400;
    let pictures = folder.0.join("load/textures").join(format!("{title:016X}"));
    std::fs::create_dir_all(&pictures).unwrap();
    std::fs::write(pictures.join("pack.json"), r#"{"options": {"use_new_hash": true, "skip_mipmap": false}}"#).unwrap();
    let guest = vec![0x5A; 32 * 32 * 4];
    let mut picture = Vec::new();
    let mut encoder = png::Encoder::new(&mut picture, 64, 64);
    encoder.set_color(png::ColorType::Rgba);
    encoder.write_header().unwrap().write_image_data(&[1; 64 * 64 * 4]).unwrap();
    std::fs::write(pictures.join(format!("tex1_32x32_{:016X}_0.png", city_hash64(&guest))), picture).unwrap();

    for async_custom_loading in [false, true] {
        let settings = Settings { custom_textures: true, async_custom_loading, ..Default::default() };
        let mut bench = Bench::with(&settings);
        let pack = Arc::new(TexturePack::load(&UserDirs::new(folder.0.clone()), title, &settings));
        assert!(pack.material(city_hash64(&guest)).is_some());
        bench.cache.set_texture_pack(Some(pack));
        bench.tick();
        assert!(bench.memory.write_phys(BASE, &guest));
        let id = bench.texture(PixelFormat::Rgba8, BASE, (32, 32), 0);
        if async_custom_loading {
            // The game's own until it is decoded.
            assert!(!bench.cache.base(id).is_custom());
            assert_eq!(bench.runtime.take("upload"), 1);
            for _ in 0..500 {
                bench.tick();
                if bench.cache.base(id).is_custom() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        let base = bench.cache.base(id);
        assert!(base.is_custom() && base.image_generation == 1 && base.flags & flag::REGISTERED != 0);
        assert_eq!((bench.runtime.take("upload custom"), bench.runtime.take("upload")), (1, 0));
        // The old image waits for the GPU.
        let old = bench.cache.sentenced_surfaces()[0];
        assert!(!bench.cache.base(old).is_custom());
        assert_eq!(bench.cache.base(old).flags & (flag::REGISTERED | flag::CUSTOM), 0);
        // Another texture there has no picture, and this one keeps the one it has (as the C++).
        bench.write(BASE, &[0; 0x100]);
        assert_eq!(bench.texture(PixelFormat::Rgba8, BASE, (32, 32), 0), id);
        assert_eq!(bench.runtime.take("upload"), 0);
        bench.cache.clear_all(&mut bench.runtime, false);
    }
}
