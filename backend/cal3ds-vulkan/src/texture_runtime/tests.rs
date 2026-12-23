// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-texture-runtime`: rectangles against pixels one by one, and surfaces on the GPU of this computer against
//! a copy of their pixels that the CPU keeps.

use super::geometry::{Cut, halvings, is_one_to_one, row_from_top, source_of, unpack_depth_stencil};
use super::image::compression;
use super::*;
use crate::scheduler::tests::{ONE_BLIT_HELPER, assert_no_misuse, kept_device};
use cal3ds_common::host::SlotId;
use cal3ds_video::custom_textures::CustomImage;
use cal3ds_video::surface::{ClearValue, SurfaceScale, flag};

struct Random(u64);
impl Random {
    fn below(&mut self, end: u32) -> u32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) % u64::from(end)) as u32
    }
    fn one_in(&mut self, times: u32) -> bool {
        self.below(times) == 0
    }
    /// Not empty.
    fn area(&mut self, (width, height): (u32, u32)) -> Area {
        let mut pair = |end| {
            let (a, b) = (self.below(end + 1), self.below(end));
            let b = if b >= a { b + 1 } else { b };
            (a.min(b), a.max(b))
        };
        let ((x0, x1), (y0, y1)) = (pair(width), pair(height));
        Area { x0, y0, x1, y1 }
    }
}
fn pixels(area: &Area) -> Vec<(u32, u32)> {
    (area.y0..area.y1).flat_map(|y| (area.x0..area.x1).map(move |x| (x, y))).collect()
}
fn sorted(mut pixels: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    pixels.sort_unstable();
    pixels
}

#[test]
fn what_is_cut_off_is_gone_and_nothing_else() {
    let mut random = Random(1);
    let mut seen = [0; 4];
    for _ in 0..20_000 {
        let (area, cut) = (random.area((6, 5)), random.area((6, 5)));
        let (all, off) = (pixels(&area), pixels(&cut));
        let left: Vec<_> = all.iter().copied().filter(|pixel| !off.contains(pixel)).collect();
        let is_rectangle = |left: &[(u32, u32)]| {
            let bound = |of: fn(&(u32, u32)) -> u32| (left.iter().map(of).min(), left.iter().map(of).max());
            let ((x0, x1), (y0, y1)) = (bound(|p| p.0), bound(|p| p.1));
            ((x1.unwrap() - x0.unwrap() + 1) * (y1.unwrap() - y0.unwrap() + 1)) as usize == left.len()
        };
        let kind = match area.without(&cut) {
            Cut::Untouched => {
                assert_eq!(left, all);
                0
            }
            Cut::Gone => {
                assert!(left.is_empty());
                1
            }
            Cut::Shrunk(rest) => {
                assert_eq!(pixels(&rest), left);
                2
            }
            Cut::Ragged => {
                assert!(left.len() < all.len() && !left.is_empty() && !is_rectangle(&left));
                3
            }
        };
        seen[kind] += 1;
        assert_eq!(area.touches(&cut), left.len() < all.len());
        assert_eq!(area.holds(&cut), off.iter().all(|pixel| all.contains(pixel)));

        // The two ways to go around a rectangle, each pixel once.
        let around: Vec<_> = area.around(&cut).flat_map(|piece| pixels(&piece)).collect();
        assert_eq!(sorted(around), sorted(left));
        let size = (6, 5);
        let beside: Vec<_> = cut.strips_beside(size).flat_map(|piece| pixels(&piece)).collect();
        let outside = pixels(&Area::whole(size)).into_iter().filter(|pixel| !off.contains(pixel)).collect();
        assert_eq!(sorted(beside), sorted(outside));
    }
    assert!(seen.iter().all(|count| *count > 100), "{seen:?}");
    // An area outside of what differs leaves that whole.
    let (area, far) = (Area { x0: 1, y0: 1, x1: 3, y1: 3 }, Area { x0: 4, y0: 4, x1: 5, y1: 5 });
    assert_eq!(area.around(&far).map(|piece| piece.pixels()).sum::<u64>(), 4);
}

/// Where a pixel of the destination comes from, as the GPU works it out.
fn source_pixel(blit: &TextureBlit, (x, y): (u32, u32)) -> (u32, u32) {
    let map = |at: u32, dst: (u32, u32), src: (u32, u32)| {
        let [d0, d1, s0, s1] = [dst.0, dst.1, src.0, src.1].map(f64::from);
        ((f64::from(at) + 0.5 - d0) / (d1 - d0) * (s1 - s0) + s0) as u32
    };
    let (src, dst) = (&blit.src_rect, &blit.dst_rect);
    (map(x, (dst.left, dst.right), (src.left, src.right)), map(y, (dst.bottom, dst.top), (src.bottom, src.top)))
}
fn turned(area: Area, random: &mut Random) -> Rect<u32> {
    let mut rect = area.rect();
    if random.one_in(3) {
        std::mem::swap(&mut rect.left, &mut rect.right);
    }
    if random.one_in(3) {
        std::mem::swap(&mut rect.top, &mut rect.bottom);
    }
    rect
}
/// To a random place, turned at random.
fn random_blit(random: &mut Random, size: (u32, u32)) -> TextureBlit {
    let src = random.area(size);
    let (width, height) = src.size();
    let (x0, y0) = (random.below(size.0 - width + 1), random.below(size.1 - height + 1));
    let dst = Area { x0, y0, x1: x0 + width, y1: y0 + height };
    TextureBlit { src_rect: turned(src, random), dst_rect: turned(dst, random), ..Default::default() }
}

#[test]
fn a_waiting_blit_is_read_through() {
    let mut random = Random(2);
    for _ in 0..5000 {
        let blit = random_blit(&mut random, (9, 7));
        assert!(is_one_to_one(&blit));
        let dst = Area::of(&blit.dst_rect);
        let part = random.area(dst.size());
        let part = Area { x0: part.x0 + dst.x0, x1: part.x1 + dst.x0, y0: part.y0 + dst.y0, y1: part.y1 + dst.y0 };
        let read = source_of(&blit, &part.rect());
        // The same pixels, by a blit of the part alone.
        let direct = TextureBlit { src_rect: read, dst_rect: part.rect(), ..Default::default() };
        assert!(pixels(&part).iter().all(|pixel| source_pixel(&direct, *pixel) == source_pixel(&blit, *pixel)));
    }
    let whole = Area::whole((8, 8)).rect();
    let half = Area::whole((4, 8)).rect();
    let blit = TextureBlit { src_rect: whole, dst_rect: whole, ..Default::default() };
    assert!(!is_one_to_one(&TextureBlit { dst_rect: half, ..blit }));
    assert!(!is_one_to_one(&TextureBlit { dst_level: 1, ..blit }));
    assert!(!is_one_to_one(&TextureBlit { src_layer: 1, ..blit }));
}

#[test]
fn small_rules() {
    // Rows of an image of blocks.
    assert_eq!(row_from_top(64, 0, 0, 8), 56);
    assert_eq!(row_from_top(64, 1, 24, 8), 0);
    assert_eq!(row_from_top(4, 3, 0, 1), 0);

    let steps = |size, detail, levels| halvings(size, detail, levels).collect::<Vec<_>>();
    assert_eq!(steps((400, 240), (100, 60), 9), [(400, 240), (200, 120), (100, 60)]);
    assert_eq!(steps((400, 240), (120, 60), 9), [(400, 240), (200, 120)]);
    assert_eq!(steps((400, 240), (1, 1), 2), [(400, 240), (200, 120)]);

    // Both forms of depth, the stencil behind it.
    let packed: [u32; 3] = [0xFFFF_FF12, 0x8000_0034, 0x0000_0156];
    for as_float in [false, true] {
        let mut data = [packed.map(u32::to_le_bytes).concat(), vec![0; 3]].concat();
        assert_eq!(unpack_depth_stencil(&mut data, as_float), 12);
        assert_eq!(data[12..], [0x12, 0x34, 0x56]);
        let depth = data[..12].as_chunks::<4>().0;
        if as_float {
            let expected = [1.0, 8388608.0 / 16777215.0, 1.0 / 16777215.0f32];
            assert_eq!(depth.iter().map(|bytes| f32::from_le_bytes(*bytes)).collect::<Vec<_>>(), expected);
        } else {
            assert_eq!(
                depth.iter().map(|bytes| u32::from_le_bytes(*bytes)).collect::<Vec<_>>(),
                [0xFFFFFF, 0x800000, 1]
            );
        }
    }

    let kib = |count: u64| count * 1024;
    assert_eq!(compression(false, kib(4100), kib(4096), 0), "compressed");
    assert_eq!(compression(false, kib(4096), kib(4096), 0), "not compressed");
    assert_eq!(compression(true, kib(4096 + 32 + 16), kib(4096), kib(32)), "compressed");
    assert_eq!(compression(true, kib(4096 + 32 + 4), kib(4096), kib(32)), "not compressed");
    assert_eq!(compression(true, 0, kib(4096), kib(32)), "not known");

    let mut differs = Differs::NOWHERE;
    differs.note(Area { x0: 2, y0: 3, x1: 4, y1: 5 });
    differs.note(Area { x0: 1, y0: 4, x1: 3, y1: 9 });
    assert_eq!(differs.area((8, 8)), Area { x0: 1, y0: 3, x1: 4, y1: 8 });
    let mut everywhere = Differs::Everywhere;
    everywhere.note(Area { x0: 2, y0: 3, x1: 4, y1: 5 });
    assert_eq!(everywhere, Differs::Everywhere);
}

#[test]
fn uses_are_remembered_for_a_while() {
    let pixels = |index: u32| (PAddr(index), 8, 8);
    let mut uses = Uses::default();
    uses.note_storage(pixels(0), true);
    uses.note_storage(pixels(0), true);
    uses.note_storage(pixels(1), false);
    for index in 2..64 {
        uses.note_storage(pixels(index), false);
    }
    assert!(uses.storage.has(pixels(0)) && uses.r32_view == [pixels(0)]);
    assert!(!uses.storage.has((PAddr(0), 8, 16)));
    uses.note_storage(pixels(64), false);
    assert!(!uses.storage.has(pixels(0)) && uses.r32_view.is_empty());
    assert!(uses.storage.has(pixels(1)));
}

/// See [`ONE_BLIT_HELPER`]. The fields go in this order.
struct Alone {
    runtime: TextureRuntime,
    _alone: parking_lot::MutexGuard<'static, ()>,
}
impl std::ops::Deref for Alone {
    type Target = TextureRuntime;
    fn deref(&self) -> &TextureRuntime {
        &self.runtime
    }
}
impl std::ops::DerefMut for Alone {
    fn deref_mut(&mut self) -> &mut TextureRuntime {
        &mut self.runtime
    }
}
fn runtime() -> Option<Alone> {
    let alone = ONE_BLIT_HELPER.lock();
    let mut gfx = Gfx::new(kept_device()?);
    let blits = BlitHelper::new(&mut gfx);
    Some(Alone { runtime: TextureRuntime::with(gfx, blits, &Arc::default()), _alone: alone })
}
fn params(index: u32, format: PixelFormat, (width, height): (u32, u32), scale: u32) -> SurfaceParams {
    let addr = PAddr(0x1800_0000 + index * 0x10_0000);
    let kind = match format {
        PixelFormat::D24S8 => SurfaceType::DepthStencil,
        PixelFormat::D16 | PixelFormat::D24 => SurfaceType::Depth,
        _ => SurfaceType::Colour,
    };
    let scale = SurfaceScale { scale: ResolutionScale::whole(scale), ..Default::default() };
    SurfaceParams {
        addr,
        end: PAddr(addr.0 + 0x8000),
        width,
        height,
        stride: width,
        scale,
        format,
        kind,
        ..Default::default()
    }
}
fn upload(runtime: &mut TextureRuntime, surface: &mut Surface, rect: Rect<u32>, level: u32, data: &[u8]) {
    let staging = runtime.find_staging(data.len() as u32, true);
    runtime.staging(staging).copy_from_slice(data);
    let copy = BufferTextureCopy { buffer_offset: staging.offset as u32, buffer_size: staging.size, rect, level };
    runtime.upload(surface, &copy, staging);
}
/// What an image holds.
fn read(
    runtime: &mut TextureRuntime,
    image: vk::Image,
    (aspects, aspect): (vk::ImageAspectFlags, vk::ImageAspectFlags),
    level: u32,
    (width, height): (u32, u32),
    bytes: u32,
) -> Vec<u8> {
    runtime.gfx.end_pass();
    let staging = runtime.find_staging(width * height * bytes, false);
    let copy = vk::BufferImageCopy {
        buffer_offset: staging.offset as u32 as u64,
        image_subresource: record::layer(aspect, level, 0),
        image_extent: vk::Extent3D { width, height, depth: 1 },
        ..Default::default()
    };
    let from = Side { image, access: vk::AccessFlags::MEMORY_WRITE, stages: vk::PipelineStageFlags::ALL_COMMANDS };
    record::download(&mut runtime.gfx.scheduler, aspects, from, runtime.downloads.handle(), copy);
    runtime.gfx.finish();
    runtime.downloads.commit(&runtime.gfx.scheduler, staging.size);
    runtime.invalidate_staging(staging);
    runtime.staging(staging).to_vec()
}
const COLOUR: (vk::ImageAspectFlags, vk::ImageAspectFlags) = (vk::ImageAspectFlags::COLOR, vk::ImageAspectFlags::COLOR);

/// A surface, and what it should hold.
struct Twin {
    surface: Surface,
    model: Vec<u32>,
}
struct Rig {
    runtime: Alone,
    twins: Vec<Twin>,
    /// Out of use, but perhaps still read.
    gone: Vec<Surface>,
    random: Random,
    format: PixelFormat,
    size: (u32, u32),
    scale: u32,
    next: u32,
}
impl Rig {
    const SIZE: (u32, u32) = (24, 16);

    fn new(format: PixelFormat, scale: u32, seed: u64) -> Option<Self> {
        let size = (Self::SIZE.0 * scale, Self::SIZE.1 * scale);
        let mut rig = Self {
            runtime: runtime()?,
            twins: Vec::new(),
            gone: Vec::new(),
            random: Random(seed),
            format,
            size,
            scale,
            next: 0,
        };
        for _ in 0..4 {
            let twin = rig.twin();
            rig.twins.push(twin);
        }
        Some(rig)
    }
    fn bytes(&self) -> u32 {
        if self.format == PixelFormat::D16 { 2 } else { 4 }
    }
    fn twin(&mut self) -> Twin {
        self.next += 1;
        let params = params(self.next % 6, self.format, Self::SIZE, self.scale);
        let mut surface = self.runtime.create_surface(&params, 0);
        let model = vec![0; (self.size.0 * self.size.1) as usize];
        let clear = self.clear_of(Area::whole(self.size).rect(), 0);
        assert!(self.runtime.clear(&mut surface, &clear));
        Twin { surface, model }
    }
    fn value(&mut self) -> u32 {
        self.random.below(if self.bytes() == 2 { 1 << 16 } else { u32::MAX })
    }
    fn clear_of(&self, rect: Rect<u32>, value: u32) -> TextureClear {
        let value = match self.bytes() {
            2 => ClearValue::Depth(value as f32 / 65535.0, 0),
            _ => ClearValue::Colour(value.to_le_bytes().map(|byte| f32::from(byte) / 255.0)),
        };
        TextureClear { level: 0, layer: 0, rect, value }
    }
    fn at(&self, (x, y): (u32, u32)) -> usize {
        (y * self.size.0 + x) as usize
    }
    fn fill(&mut self, index: usize, area: &Area, value: u32) {
        for pixel in pixels(area) {
            let at = self.at(pixel);
            self.twins[index].model[at] = value;
        }
    }
    fn blit_model(&mut self, from: &[u32], to: usize, blit: &TextureBlit) {
        for pixel in pixels(&Area::of(&blit.dst_rect)) {
            let (src, dst) = (self.at(source_pixel(blit, pixel)), self.at(pixel));
            self.twins[to].model[dst] = from[src];
        }
    }
    fn read(&mut self, image: vk::Image) -> Vec<u32> {
        let aspect = self.twins[0].surface.aspect();
        let bytes = self.bytes();
        let data = read(&mut self.runtime, image, (aspect, aspect), 0, self.size, bytes);
        let value = |bytes: &[u8]| bytes.iter().rev().fold(0, |value, byte| value << 8 | u32::from(*byte));
        data.chunks(bytes as usize).map(value).collect()
    }
    fn check(&mut self, index: usize, step: u32) {
        let image = self.runtime.image_of(&mut self.twins[index].surface, Slot::Current);
        assert!(self.read(image) == self.twins[index].model, "surface {index} differs after step {step}");
    }
    fn pair(&mut self) -> (usize, usize) {
        let from = self.random.below(4);
        (from as usize, ((from + 1 + self.random.below(3)) % 4) as usize)
    }

    /// Something that the cache or a draw may do to a surface.
    fn step(&mut self, step: u32) {
        let (a, b) = self.pair();
        let area = match self.random.below(3) {
            0 => Area::whole(self.size),
            // All but a margin.
            1 => {
                let mut margin = || self.random.below(4);
                let (x0, y0) = (margin(), margin());
                Area { x0, y0, x1: self.size.0 - margin(), y1: self.size.1 - margin() }
            }
            _ => self.random.area(self.size),
        };
        let value = self.value();
        match self.random.below(16) {
            // A picture is copied out of a render target, most often.
            0..=3 => {
                let mut blit = random_blit(&mut self.random, self.size);
                if !self.random.one_in(4) {
                    let whole = Area::whole(self.size);
                    blit.src_rect = turned(whole, &mut self.random);
                    blit.dst_rect = turned(whole, &mut self.random);
                    if self.random.one_in(5) {
                        // Not pixel by pixel.
                        blit.src_rect = Area::whole((self.size.0 / 2, self.size.1 / 2)).rect();
                    }
                }
                let model = self.twins[a].model.clone();
                self.blit_model(&model, b, &blit);
                let [from, to] = self.twins.get_disjoint_mut([a, b]).unwrap();
                assert!(self.runtime.blit(&mut from.surface, &mut to.surface, &blit));
            }
            4..=6 => {
                let clear = self.clear_of(area.rect(), value);
                // As a draw gets its target ready: held back for its pass.
                let is_deferred = self.random.one_in(2);
                self.runtime.gfx.set_clear_deferral(is_deferred);
                assert!(self.runtime.clear(&mut self.twins[a].surface, &clear));
                self.runtime.gfx.set_clear_deferral(false);
                self.fill(a, &area, value);
            }
            7 | 8 => {
                let blit = random_blit(&mut self.random, self.size);
                let upright = |rect: &Rect<u32>| Area::of(rect).rect();
                let (src_rect, dst_rect) = (upright(&blit.src_rect), upright(&blit.dst_rect));
                let blit = TextureBlit { src_rect, dst_rect, ..blit };
                let model = self.twins[a].model.clone();
                let copy = geometry::as_copy(&blit);
                let is_apart = !Area::of(&src_rect).touches(&Area::of(&dst_rect));
                if is_apart && self.random.one_in(2) {
                    self.blit_model(&model, a, &blit);
                    assert!(self.runtime.copy_within(&mut self.twins[a].surface, &[copy]));
                    return;
                }
                self.blit_model(&model, b, &blit);
                let [from, to] = self.twins.get_disjoint_mut([a, b]).unwrap();
                if self.random.one_in(2) {
                    self.runtime.copy_when_used(&mut from.surface, &mut to.surface, &copy);
                } else {
                    assert!(self.runtime.copy(&mut from.surface, &mut to.surface, &[copy]));
                }
            }
            9 => {
                let area = self.random.area(Self::SIZE);
                let (width, height) = area.size();
                let values: Vec<_> = (0..width * height).map(|_| self.value()).collect();
                let bytes = self.bytes() as usize;
                let data: Vec<_> = values.iter().flat_map(|value| value.to_le_bytes()[..bytes].to_vec()).collect();
                upload(&mut self.runtime, &mut self.twins[a].surface, area.rect(), 0, &data);
                let scale = self.scale;
                let Area { x0, y0, x1, y1 } = area;
                let scaled = Area { x0: x0 * scale, y0: y0 * scale, x1: x1 * scale, y1: y1 * scale };
                for (x, y) in pixels(&scaled) {
                    let at = self.at((x, y));
                    let from = (y / scale - y0) * width + x / scale - x0;
                    self.twins[a].model[at] = values[from as usize];
                }
            }
            10 | 11 if self.twins[a].surface.can_swap_for_overwrite() => {
                // A draw that samples what it draws over.
                let view = self.runtime.swap_for_overwrite(&mut self.twins[a].surface, &area.rect());
                assert_ne!(view, vk::ImageView::null());
                if self.random.one_in(4) {
                    let sampled = self.twins[a].surface.image(Slot::Copy);
                    assert!(self.read(sampled) == self.twins[a].model, "sampled after step {step}");
                }
                let clear = self.clear_of(area.rect(), value);
                assert!(self.runtime.clear(&mut self.twins[a].surface, &clear));
                self.fill(a, &area, value);
            }
            12 => {
                assert_ne!(self.runtime.copy_view(&mut self.twins[a].surface), vk::ImageView::null());
                if self.random.one_in(4) {
                    let copy = self.twins[a].surface.image(Slot::Copy);
                    assert!(self.read(copy) == self.twins[a].model, "the copy after step {step}");
                }
            }
            13 => {
                // The cache gives it up.
                let new = self.twin();
                let mut old = std::mem::replace(&mut self.twins[a], new).surface;
                self.runtime.note_removed(&mut old);
                self.gone.push(old);
            }
            14 if self.random.one_in(6) => {
                let surface = &mut self.twins[a].surface;
                match self.random.below(3) {
                    0 => {
                        self.runtime.make_storage_capable(surface, value & 1 != 0);
                    }
                    1 => {
                        self.runtime.make_read_in_place(surface);
                    }
                    _ => self.runtime.carry_out_blits_from(surface),
                }
            }
            _ => {
                // What the screen is shown.
                let surface = &self.twins[a].surface;
                if let Some(shown) = self.runtime.shown_source(surface, &area.rect()) {
                    let held = self.read(shown.image);
                    let blit = TextureBlit { src_rect: shown.rect, dst_rect: area.rect(), ..Default::default() };
                    for pixel in pixels(&area) {
                        let (src, dst) = (self.at(source_pixel(&blit, pixel)), self.at(pixel));
                        assert_eq!(held[src], self.twins[a].model[dst], "shown after step {step}");
                    }
                }
            }
        }
        let mut gone = std::mem::take(&mut self.gone);
        for mut surface in gone.drain(..) {
            if self.runtime.still_needed(&mut surface) {
                self.gone.push(surface);
            } else {
                self.runtime.retire(surface);
            }
        }
        self.runtime.free_retired();
    }
    fn run(&mut self, steps: u32) -> bool {
        let mut handed_over = false;
        for step in 0..steps {
            self.step(step);
            handed_over |= self.twins.iter().any(|twin| twin.surface.has_parts_left_behind());
            if self.random.one_in(6) {
                let index = self.random.below(4) as usize;
                self.check(index, step);
            }
            if self.random.one_in(20) {
                self.runtime.submit();
            }
        }
        (0..4).for_each(|index| self.check(index, steps));
        handed_over
    }
}

#[test]
fn surfaces_hold_what_was_put_into_them() {
    for (format, scale, seed) in [
        (PixelFormat::Rgba8, 1, 3),
        (PixelFormat::Rgba8, 1, 4),
        (PixelFormat::Rgba8, 2, 5),
        (PixelFormat::D16, 1, 6),
        (PixelFormat::D16, 2, 7),
    ] {
        let Some(mut rig) = Rig::new(format, scale, seed) else { return };
        let handed_over = rig.run(1500);
        assert_eq!(handed_over, format == PixelFormat::Rgba8, "what waits and is left behind is tested as well");
    }
    assert_no_misuse();
}

#[test]
fn a_picture_that_is_shown_is_not_copied() {
    let Some(mut rig) = Rig::new(PixelFormat::Rgba8, 1, 8) else { return };
    let whole = Area::whole(rig.size).rect();
    let blit = TextureBlit { src_rect: whole, dst_rect: whole, ..Default::default() };
    let mut images = Vec::new();
    for picture in 1..6 {
        let clear = rig.clear_of(whole, picture);
        rig.runtime.clear(&mut rig.twins[0].surface, &clear);
        images.push(rig.twins[0].surface.image(Slot::Current));
        // Two buffers in turn.
        let shown = 1 + (picture % 2) as usize;
        let [target, buffer] = rig.twins.get_disjoint_mut([0, shown]).unwrap();
        rig.runtime.blit(&mut target.surface, &mut buffer.surface, &blit);
        assert!(rig.runtime.has_pending_blits());
        assert!(rig.runtime.still_needed(&mut rig.twins[0].surface));
        assert!(!rig.runtime.may_take_over_now(&rig.twins[0].surface));
        for back in 0..2.min(picture) {
            let shown = 1 + ((picture - back) % 2) as usize;
            let source = rig.runtime.shown_source(&rig.twins[shown].surface, &whole).expect("it waits");
            assert_eq!(rig.read(source.image)[0], picture - back);
            assert_eq!(rig.runtime.shown_through_blit(&rig.twins[shown].surface, &whole), Some((source.view, whole)));
        }
    }
    // It goes round in the images it left, and the numbers go with them.
    assert_eq!(images[3..], images[..2]);
    assert_ne!(images[0], images[1]);
    // One that is used is carried out.
    rig.runtime.carry_out_blits_into(&mut rig.twins[2].surface);
    assert!(rig.runtime.shown_source(&rig.twins[2].surface, &whole).is_none());
    assert!(rig.runtime.shown_source(&rig.twins[1].surface, &whole).is_some());
    let image = rig.twins[2].surface.image(Slot::Current);
    assert_eq!(rig.read(image)[7], 5);
    assert_no_misuse();
}

#[test]
fn what_a_surface_is_asked_for_is_remembered() {
    let Some(mut runtime) = runtime() else { return };
    let params = params(0, PixelFormat::Rgba8, (32, 32), 2);
    let mut surface = runtime.create_surface(&params, 0);
    let old = (surface.image(Slot::Current), surface.base.image_generation);
    assert!(!surface.has_storage_usage());
    assert!(runtime.make_storage_capable(&mut surface, false));
    assert!(!runtime.make_storage_capable(&mut surface, false));
    assert!(surface.has_storage_usage() && !surface.has_r32_view());
    assert_ne!((surface.image(Slot::Current), surface.base.image_generation), old);
    assert_ne!(runtime.storage_view(&mut surface), vk::ImageView::null());
    assert!(surface.has_r32_view());
    runtime.retire(surface);
    // Made anew of the same guest pixels, and a shadow map from the start.
    let again = runtime.create_surface(&params, 0);
    assert!(again.has_r32_view());
    let mut other = params.clone();
    other.width = 16;
    let smaller = runtime.create_surface(&other, 0);
    assert!(!smaller.has_storage_usage());
    other.format = PixelFormat::Rgba4;
    let shadow = runtime.create_surface(&other, flag::SHADOW_SOURCE);
    assert!(shadow.has_r32_view() && runtime.needs_conversion(&shadow));
    assert_eq!(shadow.format().native, vk::Format::R8G8B8A8_UNORM);

    // Changing places costs when all of it was written in between.
    let mut target = runtime.create_surface(&params, 0);
    let small = Area { x0: 0, y0: 0, x1: 8, y1: 8 }.rect();
    for _ in 0..4 {
        assert!(!runtime.swaps_cost(&target));
        runtime.swap_for_overwrite(&mut target, &small);
        runtime.note_written(&mut target, &small);
    }
    let slots = target.base.image_slot;
    // The first time, all of it went into the new image.
    for _ in 0..2 {
        assert!(!runtime.swaps_cost(&target));
        runtime.note_all_written(&mut target);
        runtime.swap_for_overwrite(&mut target, &small);
    }
    assert!(runtime.swaps_cost(&target));
    // Back in the image it was in, and then in the other.
    assert!(target.base.image_slot == slots && !target.base.swapped);
    runtime.swap_for_overwrite(&mut target, &small);
    assert!(target.base.image_slot != slots && target.base.swapped);
    let anew = runtime.create_surface(&params, 0);
    assert!(runtime.swaps_cost(&anew));
    runtime.gfx.finish();
    assert_no_misuse();
}

#[test]
fn uploads_and_downloads() {
    let Some(mut runtime) = runtime() else { return };
    let mut random = Random(9);
    let mut noise = |count: u32| (0..count).map(|_| random.below(256) as u8).collect::<Vec<_>>();
    let size = (16, 24);
    let rect = Area::whole(size).rect();
    // Through the surface's own way to the CPU, at both scales. (Each pixel is four of the same at the higher one.)
    for (format, scale) in
        [(PixelFormat::Rgba8, 1), (PixelFormat::Rgba8, 2), (PixelFormat::Rgb565, 1), (PixelFormat::D16, 2)]
    {
        let mut surface = runtime.create_surface(&params(1, format, size, scale), 0);
        let bytes = surface.internal_bytes_per_pixel();
        let data = noise(size.0 * size.1 * bytes);
        upload(&mut runtime, &mut surface, rect, 0, &data);
        let staging = runtime.find_staging(data.len() as u32, false);
        let copy =
            BufferTextureCopy { buffer_offset: staging.offset as u32, buffer_size: staging.size, rect, level: 0 };
        runtime.download(&mut surface, &copy, staging, true);
        runtime.invalidate_staging(staging);
        assert!(runtime.staging(staging) == data, "{format:?} at {scale}");
        runtime.retire(surface);
    }
    // Depth and stencil go apart.
    let mut surface = runtime.create_surface(&params(2, PixelFormat::D24S8, size, 1), 0);
    assert_eq!(surface.internal_bytes_per_pixel(), 5);
    let pixels = (size.0 * size.1) as usize;
    let data = noise(4 * pixels as u32);
    upload(&mut runtime, &mut surface, rect, 0, &[data.clone(), vec![0; pixels]].concat());
    let (image, all) = (runtime.image_of(&mut surface, Slot::Current), surface.aspect());
    let stencil = read(&mut runtime, image, (all, vk::ImageAspectFlags::STENCIL), 0, size, 1);
    assert!(stencil.iter().copied().eq(data.iter().step_by(4).copied()));
    if surface.format().native == vk::Format::D24_UNORM_S8_UINT {
        let depth = read(&mut runtime, image, (all, vk::ImageAspectFlags::DEPTH), 0, size, 4);
        let is_same = |(held, given): (&[u8; 4], &[u8; 4])| held[..3] == given[1..];
        assert!(depth.as_chunks().0.iter().zip(data.as_chunks().0).all(is_same));
    }

    // The picture of a texture pack, with a normal map.
    let picture =
        |data: &[u8]| CustomImage { width: 32, height: 8, format: CustomFormat::Rgba8, levels: vec![data.into()] };
    let (colour, normal) = (noise(32 * 8 * 4), noise(32 * 8 * 4));
    let images = Some((picture(&colour), Some(picture(&normal)))).into();
    let material = Arc::new(Material { hash: 1, colour_file: "a".into(), normal_file: None, images });
    let mut like = runtime.create_surface(&params(3, PixelFormat::Rgba4, size, 2), 0);
    like.base.flags |= flag::CUSTOM;
    let mut custom = runtime.create_custom_surface(&like.base, &material);
    assert!(custom.base.is_custom() && custom.image(Slot::Scaled) == vk::Image::null());
    runtime.upload_custom(&mut custom, &material, 0);
    let image = runtime.image_of(&mut custom, Slot::Current);
    assert!(read(&mut runtime, image, COLOUR, 0, (32, 8), 4) == colour);
    assert!(read(&mut runtime, custom.image(Slot::Custom), COLOUR, 0, (32, 8), 4) == normal);
    assert!(!custom.can_swap_for_overwrite() && !runtime.make_storage_capable(&mut custom, true));
    assert_no_misuse();
}

/// What the shaders of the blit helper do for surfaces of depth with stencil, once that unit is there.
#[test]
fn depth_with_stencil_goes_through_shaders() {
    let Some(mut runtime) = runtime() else { return };
    if size_of::<BlitHelper>() == 0 {
        eprintln!("not tested, there is no blit helper yet");
        return;
    }
    let mut random = Random(11);
    let size = (16, 24);
    let rect = Area::whole(size).rect();
    let words: Vec<u32> = (0..size.0 * size.1).map(|_| random.below(u32::MAX)).collect();
    let data: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).chain(words.iter().map(|_| 0)).collect();
    // Depth passes through a float.
    let is_close = |held: Vec<u32>| {
        let is_pixel = |(a, b): (&u32, &u32)| *a as u8 == *b as u8 && (a >> 8).abs_diff(b >> 8) <= 1;
        held.len() == words.len() && held.iter().zip(&words).all(is_pixel)
    };
    for scale in [1, 2] {
        let mut from = runtime.create_surface(&params(0, PixelFormat::D24S8, size, scale), 0);
        upload(&mut runtime, &mut from, rect, 0, &data);
        // Read through a copy that waits.
        let mut copied = runtime.create_surface(&params(1, PixelFormat::D24S8, size, scale), 0);
        let large = (size.0 * scale, size.1 * scale);
        let copy = TextureCopy { extent: large, ..Default::default() };
        runtime.copy_when_used(&mut from, &mut copied, &copy);

        let staging = runtime.find_staging(4 * size.0 * size.1, false);
        let to = BufferTextureCopy { buffer_offset: staging.offset as u32, buffer_size: staging.size, rect, level: 0 };
        runtime.download(&mut copied, &to, staging, true);
        runtime.invalidate_staging(staging);
        let held = runtime.staging(staging).as_chunks().0.iter().map(|word| u32::from_le_bytes(*word)).collect();
        assert!(is_close(held), "at {scale}");

        // As colour: the stencil first and then the depth from its highest byte down.
        let mut colour = runtime.create_surface(&params(2, PixelFormat::Rgba8, size, scale), 0);
        assert!(runtime.reinterpret(&mut copied, &mut colour, &copy));
        let image = runtime.image_of(&mut colour, Slot::Current);
        let held = read(&mut runtime, image, COLOUR, 0, large, 4);
        let one_of_each = (0..size.1).flat_map(|y| (0..size.0).map(move |x| (x, y)));
        let word = |(x, y)| {
            let at = ((y * large.0 + x) * scale * 4) as usize;
            u32::from_le_bytes([held[at], held[at + 3], held[at + 2], held[at + 1]])
        };
        assert!(is_close(one_of_each.map(word).collect()), "as colour at {scale}");
        [from, copied, colour].into_iter().for_each(|surface| runtime.retire(surface));
    }
    runtime.gfx.finish();
    assert_no_misuse();
}

#[test]
fn smaller_levels_and_larger_scales() {
    let Some(mut runtime) = runtime() else { return };
    // Blocks of 4x4 pixels of one colour, so that it does not matter which one is taken.
    let block = |x: u32, y: u32| [x as u8 * 40, y as u8 * 40, 7, 255];
    let picture = |(width, height): (u32, u32), side: u32| {
        (0..height).flat_map(|y| (0..width).flat_map(move |x| block(x / side, y / side))).collect::<Vec<u8>>()
    };
    let mut params = params(0, PixelFormat::Rgba8, (16, 16), 1);
    params.levels = 3;
    let mut surface = runtime.create_surface(&params, 0);
    upload(&mut runtime, &mut surface, params.rect(0), 0, &picture((16, 16), 4));
    runtime.generate_mipmaps(&mut surface);
    let image = surface.image(Slot::Current);
    assert!(read(&mut runtime, image, COLOUR, 1, (8, 8), 4) == picture((8, 8), 2));
    assert!(read(&mut runtime, image, COLOUR, 2, (4, 4), 4) == picture((4, 4), 1));
    // A copy of all levels.
    runtime.copy_view(&mut surface);
    assert!(read(&mut runtime, surface.image(Slot::Copy), COLOUR, 2, (4, 4), 4) == picture((4, 4), 1));

    let generation = surface.base.image_generation;
    runtime.scale_up(&mut surface, ResolutionScale::whole(3), 1);
    assert_eq!((surface.base.params.scaled_width(), surface.base.image_generation), (48, generation + 1));
    let image = surface.image(Slot::Current);
    assert_eq!(image, surface.image(Slot::Scaled));
    assert!(read(&mut runtime, image, COLOUR, 0, (48, 48), 4) == picture((48, 48), 12));
    assert!(read(&mut runtime, image, COLOUR, 2, (12, 12), 4) == picture((12, 12), 3));
    assert_no_misuse();
}

#[test]
fn several_samples_and_framebuffers() {
    let Some(mut runtime) = runtime() else { return };
    let size = (32, 16);
    let whole = Area::whole((64, 32)).rect();
    let colour_clear = |rect, value| TextureClear { level: 0, layer: 0, rect, value: ClearValue::Colour([value; 4]) };
    let mut colour = runtime.create_surface(&params(0, PixelFormat::Rgba8, size, 2), 0);
    let mut depth = runtime.create_surface(&params(1, PixelFormat::D24S8, (32, 24), 2), 0);
    let framebuffer =
        |runtime: &mut TextureRuntime, colour: Option<&mut Surface>, depth: Option<&mut Surface>, shadow| {
            let params = FramebufferParams {
                colour: SlotId(1),
                depth: SlotId(2),
                colour_level: 0,
                depth_level: 0,
                shadow_rendering: shadow,
                colour_swapped: false,
                colour_input: false,
                colour_slot: 0,
                colour_generation: 0,
                depth_generation: 0,
            };
            runtime.create_framebuffer(&params, colour, depth)
        };
    let made = framebuffer(&mut runtime, Some(&mut colour), Some(&mut depth), false);
    assert_ne!(made.handle, vk::Framebuffer::null());
    // The smaller of the two each way.
    assert_eq!((made.width, made.height, made.scale), (64, 32, ResolutionScale::whole(2)));
    assert_eq!(made.images, [colour.image(Slot::Scaled), depth.image(Slot::Scaled)]);
    assert!(colour.access().contains(vk::AccessFlags::COLOR_ATTACHMENT_WRITE));
    runtime.retire_framebuffer(made);
    let made = framebuffer(&mut runtime, None, None, true);
    assert_eq!(made.handle, vk::Framebuffer::null());

    if runtime.gfx.device.features.multisample {
        for surface in [&mut colour, &mut depth] {
            // Of the image alone, and then with the one of several samples.
            let one_sample = surface.framebuffer(&mut runtime.gfx);
            assert_eq!(surface.framebuffer(&mut runtime.gfx), one_sample);
            runtime.scale_up(surface, ResolutionScale::whole(2), 4);
            assert_ne!(surface.image(Slot::MultiSampled), vk::Image::null());
            assert_ne!(surface.framebuffer(&mut runtime.gfx), one_sample);
        }
        assert!(runtime.clear(&mut colour, &colour_clear(whole, 0.0)));
        let part = Area { x0: 8, y0: 4, x1: 40, y1: 20 };
        assert!(runtime.clear(&mut colour, &colour_clear(part.rect(), 1.0)));
        let image = runtime.image_of(&mut colour, Slot::Current);
        let held = read(&mut runtime, image, COLOUR, 0, (64, 32), 4);
        for (index, pixel) in held.chunks(4).enumerate() {
            let at = (index as u32 % 64, index as u32 / 64);
            let is_in = (part.x0..part.x1).contains(&at.0) && (part.y0..part.y1).contains(&at.1);
            assert_eq!(pixel, [if is_in { 255 } else { 0 }; 4], "{at:?}");
        }
        let made = framebuffer(&mut runtime, Some(&mut colour), Some(&mut depth), false);
        assert_eq!(made.pass.samples, 4);
        colour.mark_msaa_dirty();
        assert!(colour.needs_msaa_resolve());
    }
    let mut shadow = runtime.create_surface(&params(2, PixelFormat::Rgba8, size, 1), 0);
    let made = framebuffer(&mut runtime, Some(&mut shadow), None, true);
    assert!(shadow.has_r32_view() && made.images == [shadow.image(Slot::Current), vk::Image::null()]);
    assert!(shadow.access().contains(vk::AccessFlags::SHADER_WRITE));
    let border =
        SamplerParams { wrap_s: 1, border_color: 0x8040_2010, mag_filter: 1, min_filter: 1, ..Default::default() };
    assert_ne!(runtime.create_sampler(&border).handle, vk::Sampler::null());
    runtime.begin_scope(|| "a scope".into());
    runtime.end_scope();
    runtime.gfx.finish();
    assert_no_misuse();
}

#[test]
fn a_smaller_picture_is_the_average_of_the_larger() {
    let Some(mut runtime) = runtime() else { return };
    let mut random = Random(10);
    let size = (64, 32);
    let mut surface = runtime.create_surface(&params(0, PixelFormat::Rgba8, (16, 8), 4), 0);
    // Rectangles of one colour each, put there by clears: the only way to pixels finer than the console's here.
    let mut model = vec![[0u8; 4]; (size.0 * size.1) as usize];
    let mut draw = |runtime: &mut TextureRuntime, surface: &mut Surface, model: &mut Vec<[u8; 4]>| {
        let (area, colour) = (random.area(size), [0; 4].map(|_: u8| random.below(256) as u8));
        let value = ClearValue::Colour(colour.map(|part| f32::from(part) / 255.0));
        runtime.clear(surface, &TextureClear { level: 0, layer: 0, rect: area.rect(), value });
        pixels(&area).into_iter().for_each(|(x, y)| model[(y * size.0 + x) as usize] = colour);
        surface.base.modification_tick += 1;
    };
    for _ in 0..200 {
        draw(&mut runtime, &mut surface, &mut model);
    }
    let averaged = |model: &[[u8; 4]], side: u32| -> Vec<u8> {
        let place = |x: u32, y: u32| {
            let block = Area { x0: x * side, y0: y * side, x1: (x + 1) * side, y1: (y + 1) * side };
            let of = |part: usize| {
                let sum: u32 =
                    pixels(&block).iter().map(|(x, y)| u32::from(model[(y * size.0 + x) as usize][part])).sum();
                (sum / (side * side)) as u8
            };
            [of(0), of(1), of(2), of(3)]
        };
        (0..size.1 / side).flat_map(|y| (0..size.0 / side).flat_map(move |x| place(x, y))).collect()
    };
    let is_close = |held: &[u8], expected: &[u8]| {
        held.len() == expected.len() && held.iter().zip(expected).all(|(a, b)| a.abs_diff(*b) <= 2)
    };

    let (view, image) = runtime.averaged_sample(&mut surface).expect("it is scaled");
    assert!(is_close(&read(&mut runtime, image, COLOUR, 0, (16, 8), 4), &averaged(&model, 4)));
    // Kept until the surface changes.
    assert_eq!(runtime.averaged_view(&mut surface), Some(view));
    draw(&mut runtime, &mut surface, &mut model);
    let (_, image) = runtime.averaged_sample(&mut surface).expect("it is scaled");
    assert!(is_close(&read(&mut runtime, image, COLOUR, 0, (16, 8), 4), &averaged(&model, 4)));

    // A display transfer that halves: in the picture's own pixels, and with no more detail than asked for.
    let mut half = runtime.create_surface(&params(1, PixelFormat::Rgba8, (8, 4), 4), 0);
    let (src_rect, dst_rect) = (Area::whole(size).rect(), Area::whole((32, 16)).rect());
    let blit = TextureBlit { src_rect, dst_rect, averages: true, ..Default::default() };
    assert!(runtime.blit(&mut surface, &mut half, &blit));
    let image = runtime.image_of(&mut half, Slot::Current);
    assert!(is_close(&read(&mut runtime, image, COLOUR, 0, (32, 16), 4), &averaged(&model, 2)));
    let mut native = runtime.create_surface(&params(2, PixelFormat::Rgba8, (8, 4), 1), 0);
    let blit = TextureBlit { dst_rect: Area::whole((8, 4)).rect(), detail: (8, 4), ..blit };
    assert!(runtime.blit(&mut surface, &mut native, &blit));
    let image = runtime.image_of(&mut native, Slot::Current);
    assert!(is_close(&read(&mut runtime, image, COLOUR, 0, (8, 4), 4), &averaged(&model, 8)));
    // A detail that is no power of two away.
    let blit = TextureBlit { detail: (6, 3), ..blit };
    assert!(runtime.blit(&mut surface, &mut native, &blit));
    assert!(runtime.averaged_view(&mut native).is_none());
    // A texture that a filter enlarged is sampled as it is.
    let texture = SurfaceParams { kind: SurfaceType::Texture, ..params(3, PixelFormat::Rgba8, (8, 4), 4) };
    let mut texture = runtime.create_surface(&texture, 0);
    assert!(runtime.averaged_view(&mut texture).is_none());
    runtime.gfx.finish();
    assert_no_misuse();
}

/// Only on a device that has them, which no GPU of a desktop computer does.
#[test]
fn blocks_have_their_rows_from_the_top() {
    let Some(mut runtime) = runtime() else { return };
    if runtime.gfx.device.etc_blocks().is_none() {
        eprintln!("not tested, this device has no blocks of ETC2");
        return;
    }
    let texture = SurfaceParams { kind: SurfaceType::Texture, ..params(0, PixelFormat::Etc1, (8, 8), 1) };
    let mut from = runtime.create_surface(&texture, 0);
    assert!(from.base.keeps_etc_blocks);
    // The upper four blocks' rows are bright, the lower ones dark: single colours of 5 bits, without a difference.
    let block = |level: u8| [level << 3, level << 3, level << 3, 2, 0, 0, 0, 0];
    let data = [block(28), block(28), block(3), block(3)].concat();
    upload(&mut runtime, &mut from, texture.rect(0), 0, &data);
    let mut to = runtime.create_surface(&params(1, PixelFormat::Rgba8, (8, 8), 1), 0);
    let copy = TextureCopy { extent: (8, 4), ..Default::default() };
    assert!(runtime.copy(&mut from, &mut to, &[copy]));
    let image = runtime.image_of(&mut to, Slot::Current);
    let held = read(&mut runtime, image, COLOUR, 0, (8, 4), 4);
    assert!(held.chunks(4).all(|pixel| pixel[0] < 64), "the lower rows of the console are the last of the image");
    assert_no_misuse();
}

/// Through the real surfaces of the texture runtime, as the cache calls them.
#[test]
fn surfaces_go_through_the_blit_helper() {
    let Some(mut runtime) = runtime() else { return };
    let size = (16_u32, 24_u32);
    let rect = Area::whole(size).rect();
    let mut random = Random(77);
    let mut words: Vec<u32> = (0..size.0 * size.1).map(|_| random.below(0xFFFF_F000)).collect();
    words[0] = 0x0000_00FF;
    let bytes: Vec<u8> = bytemuck::cast_slice(&words).to_vec();
    let as_colour = |value: u32| value.rotate_right(8).swap_bytes();
    let near = |found: &[u8], wanted: &[u32], what: &str| {
        let found: Vec<u32> = bytemuck::pod_collect_to_vec(found);
        assert_eq!(found.len(), wanted.len());
        for (at, (f, w)) in found.iter().zip(wanted).enumerate() {
            assert!((f >> 8).abs_diff(w >> 8) <= 2 && f & 0xFF == w & 0xFF, "{what} {f:08X} {w:08X} at {at}");
        }
    };
    fn down(runtime: &mut TextureRuntime, surface: &mut Surface, rect: Rect<u32>, size: u32) -> Vec<u8> {
        let staging = runtime.find_staging(size, false);
        let copy = BufferTextureCopy { buffer_offset: staging.offset as u32, buffer_size: size, rect, level: 0 };
        runtime.download(surface, &copy, staging, true);
        runtime.invalidate_staging(staging);
        runtime.staging(staging).to_vec()
    }
    for scale in [1, 2, 3] {
        let whole = TextureCopy { extent: (size.0 * scale, size.1 * scale), ..Default::default() };
        let mut depth = runtime.create_surface(&params(1, PixelFormat::D24S8, size, scale), 0);
        upload(&mut runtime, &mut depth, rect, 0, &[bytes.clone(), vec![0; words.len()]].concat());
        let found = down(&mut runtime, &mut depth, rect, bytes.len() as u32);
        near(&found, &words, "depth to buffer");

        let mut colour = runtime.create_surface(&params(2, PixelFormat::Rgba8, size, scale), 0);
        assert!(runtime.reinterpret(&mut depth, &mut colour, &whole));
        let found = down(&mut runtime, &mut colour, rect, bytes.len() as u32);
        let back: Vec<u32> = bytemuck::pod_collect_to_vec::<u8, u32>(&found)
            .into_iter()
            .map(|c| c.swap_bytes().rotate_left(8))
            .collect();
        near(bytemuck::cast_slice(&back), &words, "d24s8 to rgba8");

        if runtime.gfx.device.features.shader_stencil_export {
            let mut again = runtime.create_surface(&params(3, PixelFormat::D24S8, size, scale), 0);
            let colours: Vec<u32> = words.iter().map(|w| as_colour(*w)).collect();
            let mut exact = runtime.create_surface(&params(4, PixelFormat::Rgba8, size, scale), 0);
            upload(&mut runtime, &mut exact, rect, 0, bytemuck::cast_slice(&colours));
            assert!(runtime.reinterpret(&mut exact, &mut again, &whole));
            near(&down(&mut runtime, &mut again, rect, bytes.len() as u32), &words, "rgba8 to d24s8");

            let mut blitted = runtime.create_surface(&params(5, PixelFormat::D24S8, size, scale), 0);
            let area = Area::whole(whole.extent).rect();
            let blit = TextureBlit { src_rect: area, dst_rect: area, ..Default::default() };
            let TextureRuntime { gfx, blits, .. } = &mut *runtime;
            assert!(blits.blit_depth_stencil(gfx, &mut depth, &mut blitted, &blit));
            near(&down(&mut runtime, &mut blitted, rect, bytes.len() as u32), &words, "depth blit");
            runtime.retire(again);
            runtime.retire(exact);
            runtime.retire(blitted);
        } else {
            eprintln!("not tested, no stencil export");
        }

        // The same layout one row of tiles on, from depth and from colour.
        for source in [PixelFormat::D24S8, PixelFormat::Rgba8] {
            let from = if source == PixelFormat::D24S8 { &mut depth } else { &mut colour };
            let mut to = runtime.create_surface(&params(5, PixelFormat::Rgba8, size, scale), 0);
            assert!(runtime.can_relayout(from, &to));
            let relayout = TextureRelayout {
                dst_rect: Area::whole(whole.extent).rect(),
                pixel_delta: 0,
                first_pixel: 0,
                end_pixel: size.0 * size.1,
            };
            assert!(runtime.relayout(from, &mut to, &relayout));
            let found = down(&mut runtime, &mut to, rect, bytes.len() as u32);
            let back: Vec<u32> = bytemuck::pod_collect_to_vec::<u8, u32>(&found)
                .into_iter()
                .map(|c| c.swap_bytes().rotate_left(8))
                .collect();
            near(bytemuck::cast_slice(&back), &words, "relayout");
            runtime.retire(to);
        }
        runtime.retire(depth);
        runtime.retire(colour);

        // 16-bit depth.
        let halves: Vec<u8> = bytes[..bytes.len() / 2].to_vec();
        let mut d16 = runtime.create_surface(&params(1, PixelFormat::D16, size, scale), 0);
        upload(&mut runtime, &mut d16, rect, 0, &halves);
        let mut rg8 = runtime.create_surface(&params(2, PixelFormat::Rg8, size, scale), 0);
        assert!(runtime.reinterpret(&mut d16, &mut rg8, &whole));
        let mut d16_again = runtime.create_surface(&params(3, PixelFormat::D16, size, scale), 0);
        assert!(runtime.reinterpret(&mut rg8, &mut d16_again, &whole));
        assert!(down(&mut runtime, &mut d16_again, rect, halves.len() as u32) == halves, "d16");
        runtime.retire(d16);
        runtime.retire(rg8);
        runtime.retire(d16_again);
    }
    // Uploads through each filter: one colour stays that colour.
    for filter in [
        TextureFilter::Anime4K,
        TextureFilter::Bicubic,
        TextureFilter::ScaleForce,
        TextureFilter::Xbrz,
        TextureFilter::Mmpx,
    ] {
        runtime.filter = filter;
        for format in [PixelFormat::Rgba8, PixelFormat::Rgb565] {
            let mut surface = runtime.create_surface(&params(4, format, size, 3), 0);
            let pixels = vec![0x5A_u8; (size.0 * size.1 * surface.internal_bytes_per_pixel()) as usize];
            upload(&mut runtime, &mut surface, rect, 0, &pixels);
            let found = down(&mut runtime, &mut surface, rect, pixels.len() as u32);
            assert!(found.iter().all(|byte| byte.abs_diff(0x5A) <= 1), "{filter:?} {format:?}");
            runtime.retire(surface);
        }
    }
    // Several samples: converted, resolved, and nothing left to resolve.
    if runtime.gfx.device.features.multisample {
        let of = |index, format| SurfaceParams { samples: 4, ..params(index, format, size, 2) };
        let mut depth = runtime.create_surface(&of(1, PixelFormat::D24S8), 0);
        let mut colour = runtime.create_surface(&of(2, PixelFormat::Rgba8), 0);
        // One made after this has storage from the start.
        runtime.make_storage_capable(&mut colour, false);
        runtime.retire(colour);
        let mut colour = runtime.create_surface(&of(2, PixelFormat::Rgba8), 0);
        let area = Area::whole((32, 48)).rect();
        let clear = TextureClear { level: 0, layer: 0, rect: area, value: ClearValue::Depth(0.5, 0x5A) };
        assert!(runtime.clear(&mut depth, &clear));
        let whole = TextureCopy { extent: (32, 48), ..Default::default() };
        colour.mark_msaa_dirty();
        assert!(runtime.reinterpret(&mut depth, &mut colour, &whole));
        assert!(!colour.needs_msaa_resolve());
        let found = down(&mut runtime, &mut colour, rect, bytes.len() as u32);
        assert!(found.chunks(4).all(|c| c[0] == 0x5A && (c[1] == 0x80 || c[1] == 0x7F)), "{:?}", &found[..8]);
    }
    runtime.gfx.finish();
    assert_no_misuse();
}
