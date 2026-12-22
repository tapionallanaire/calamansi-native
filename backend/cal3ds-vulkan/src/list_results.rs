// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer-policies`: Clear substitution, depth-first draws, reused command list results.
//!
//! Keeps what a command list drew, for `cal3ds_pica::list_repeat`.

#[cfg(test)]
mod tests;

use crate::rasterizer::VulkanRasterizer;
use crate::texture_runtime::{Slot, Surface, TextureRuntime};
use ash::vk;
use cal3ds_common::host::SlotId;
use cal3ds_common::math::Rect;
use cal3ds_pica::PicaState;
use cal3ds_pica::frame_state;
use cal3ds_pica::rasterizer::ListResults;
use cal3ds_video::RasterizerCache;
use cal3ds_video::cache::DrawTarget;
use cal3ds_video::runtime::{CachedSurface, Runtime};
use cal3ds_video::surface::{
    BufferTextureCopy, DrawAreas, FramebufferParams, PixelFormat, SurfaceParams, TextureCopy, flag,
};

/// Bytes of all pictures that are kept, at four a pixel.
const BUDGET: u64 = 96 << 20;
/// As many as `cal3ds_pica::list_repeat` has numbers for.
const SLOTS: usize = 64;
/// Bytes that are read back at a time to compare.
const STRIPE: u32 = 4 << 20;

/// Colour and depth copies per slot.
#[derive(Default)]
pub struct KeptResults {
    slots: Vec<[Option<Surface>; 2]>,
    /// What the draws left, to compare with.
    drawn: Option<Surface>,
    /// Reasons that were told, a bit each.
    told: u32,
}
impl KeptResults {
    fn slot(&mut self, slot: u32) -> Option<&mut [Option<Surface>; 2]> {
        self.slots.get_mut(slot as usize)
    }
    /// What would be held with a picture of this size in the slot.
    fn bytes_with(&self, slot: u32, rect: &Rect<u32>, depth: bool) -> u64 {
        let bytes = |width: u32, height: u32| u64::from(width) * u64::from(height) * 4;
        let others = self.slots.iter().enumerate().filter(|(other, _)| *other != slot as usize);
        let held = others.flat_map(|(_, images)| images.iter().flatten()).map(|image| {
            let params = &image.base().params;
            bytes(params.width, params.height)
        });
        bytes(rect.width(), rect.height()) * if depth { 2 } else { 1 } + held.sum::<u64>()
    }
    /// Why a picture could not be kept, told once for each reason.
    fn cannot(&mut self, why: Refusal) {
        let bit = 1 << why.number();
        if self.told & bit == 0 {
            self.told |= bit;
            log::info!(target: "Render.Vulkan", "A list's result could not be kept: {why}");
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    NoColour,
    NoDepth,
    Multisampled,
    Empty,
    OverBudget(u64),
    ColourNotCopied,
    DepthNotCopied,
    DepthNotStored,
}
impl Refusal {
    fn number(self) -> u32 {
        match self {
            Self::NoColour => 0,
            Self::NoDepth => 1,
            Self::Multisampled => 2,
            Self::Empty => 3,
            Self::OverBudget(_) => 4,
            Self::ColourNotCopied => 5,
            Self::DepthNotCopied => 6,
            Self::DepthNotStored => 7,
        }
    }
}
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoColour => "no colour target",
            Self::NoDepth => "no depth target where depth is kept",
            Self::Multisampled => "multisampled",
            Self::Empty => "an empty area",
            Self::OverBudget(bytes) => return write!(f, "over the budget ({} MiB with this one)", bytes >> 20),
            Self::ColourNotCopied => "the colour could not be copied",
            Self::DepthNotCopied => "the depth could not be copied",
            Self::DepthNotStored => "its depth was not stored by the pass that drew it",
        })
    }
}

/// An area of a target.
struct Place {
    target: DrawTarget,
    params: FramebufferParams,
    samples: u8,
    rect: Rect<u32>,
}
impl Place {
    /// From the target to a picture of the area's size.
    fn copy_out(&self, level: u32) -> TextureCopy {
        TextureCopy {
            src_level: level,
            src_offset: (self.rect.left, self.rect.bottom),
            extent: (self.rect.width(), self.rect.height()),
            ..Default::default()
        }
    }
    fn copy_back(&self, level: u32) -> TextureCopy {
        TextureCopy {
            dst_level: level,
            dst_offset: (self.rect.left, self.rect.bottom),
            extent: (self.rect.width(), self.rect.height()),
            ..Default::default()
        }
    }
    fn is_like(&self, image: &Surface, target: &Surface) -> bool {
        has_shape(image, target.base().params.format, &self.rect)
    }
}
fn has_shape(image: &Surface, format: PixelFormat, rect: &Rect<u32>) -> bool {
    let params = &image.base().params;
    (params.format, params.width, params.height) == (format, rect.width(), rect.height())
}
/// Makes `image` one of the area's size in the host's pixels, of no guest memory.
fn shape<'a>(
    runtime: &mut TextureRuntime,
    image: &'a mut Option<Surface>,
    format: PixelFormat,
    rect: &Rect<u32>,
) -> &'a mut Surface {
    if image.as_ref().is_some_and(|image| !has_shape(image, format, rect)) {
        retire(runtime, image);
    }
    image.get_or_insert_with(|| {
        let mut params = SurfaceParams {
            width: rect.width(),
            height: rect.height(),
            stride: rect.width(),
            levels: 1,
            format,
            ..Default::default()
        };
        params.update();
        runtime.create_surface(&params, 0)
    })
}
/// The runtime drops it once the GPU is done with it. What waits to be read from it is read first.
fn retire(runtime: &mut TextureRuntime, image: &mut Option<Surface>) {
    if let Some(image) = image.take() {
        runtime.retire(image);
    }
}

/// The colour buffer that the registers name and the area as it lies in the cache's surface of it, without making
/// anything ready. `None` if there is no such surface.
///
/// [`ListResults::fits`] gets the rasterizer to look at only. The surface that holds what was drawn is the one that is
/// valid there; of several (one for each screen's scale) the largest is taken, so that what is said to fit does.
fn area_of_colour(cache: &RasterizerCache<TextureRuntime>, pica: &PicaState, area: &Rect<i32>) -> Option<Rect<u32>> {
    let regs = &pica.regs.internal;
    let config = regs.framebuffer.framebuffer();
    let format = PixelFormat::of_colour_buffer(config.color_format().0);
    if format == PixelFormat::Invalid {
        return None;
    }
    let mut asked = SurfaceParams {
        addr: config.color_buffer_physical_address(),
        format,
        width: config.width(),
        height: config.height(),
        is_tiled: true,
        ..Default::default()
    };
    asked.update();
    let rects = cache.surfaces.iter().filter_map(|(_, surface)| {
        let base = surface.base();
        if base.flags & flag::RENDER_TARGET == 0 || !base.params.can_sub_rect(&asked) {
            return None;
        }
        let scale = &base.params.scale;
        let surfaces = base.params.scaled_sub_rect(&asked);
        let rect = DrawAreas::new(&regs.rasterizer, scale, surfaces, config.is_flipped()).rect_of(scale, *area);
        let drawn = base.params.interval_of_rect(&scale.guest_rect(&rect), base.params.level_of(asked.addr));
        base.is_valid(&drawn).then_some(rect)
    });
    rects.max_by_key(|rect| rect.area())
}

impl VulkanRasterizer {
    fn place(&mut self, pica: &PicaState, area: &Rect<i32>, depth: bool) -> Option<Place> {
        let target = self.cache.draw_target(&mut self.runtime, &pica.regs.internal, (true, depth), (false, false))?;
        let framebuffer = &self.cache.framebuffers[target.framebuffer];
        let scale = match framebuffer.params.colour {
            colour if colour.is_some() => &self.cache.surfaces[colour].base().params.scale,
            _ => &self.cache.surfaces[framebuffer.params.depth].base().params.scale,
        };
        Some(Place {
            rect: target.areas.rect_of(scale, *area),
            target,
            params: framebuffer.params,
            samples: framebuffer.pass.samples,
        })
    }
    /// Copies an attachment into the slot.
    fn keep(&mut self, slot: u32, which: usize, place: &Place, surface: SlotId, level: u32) -> bool {
        let Some(images) = self.results.slot(slot) else { return false };
        let surface = &mut self.cache.surfaces[surface];
        let image = shape(&mut self.runtime, &mut images[which], surface.base().params.format, &place.rect);
        self.runtime.copy(surface, image, &[place.copy_out(level)])
    }
    fn try_capture(&mut self, pica: &PicaState, slot: u32, area: &Rect<i32>, depth: bool) -> Result<(), Refusal> {
        // Nothing is drawn here: the target stays as the draws left it.
        let place = self.place(pica, area, depth).ok_or(Refusal::NoColour)?;
        let Place { params, rect, .. } = place;
        if !params.colour.is_some() {
            return Err(Refusal::NoColour);
        }
        if depth && !params.depth.is_some() {
            return Err(Refusal::NoDepth);
        }
        if place.samples > 1 {
            return Err(Refusal::Multisampled);
        }
        if rect.width() == 0 || rect.height() == 0 {
            return Err(Refusal::Empty);
        }
        let held = self.results.bytes_with(slot, &rect, depth);
        if held > BUDGET {
            return Err(Refusal::OverBudget(held));
        }
        if self.results.slots.len() <= slot as usize {
            self.results.slots.resize_with(slot as usize + 1, Default::default);
        }

        if depth {
            // The depth is copied below, after the copy of the colour has ended the pass that drew it: said now, while that
            // pass is open, so that it stores what is copied.
            //
            // What a pass that has ended did not store of it is not there to keep: the list is drawn again this time, and
            // its depth is stored from here on (the read is noted).
            //
            // Said of depth without a stencil too. The C++ (`NoteRead`) says it only of depth with one, and may keep what was not
            // stored.
            let surface = &self.cache.surfaces[params.depth];
            let image = surface.image(Slot::Current);
            let within = (params.depth_level == 0).then_some(&rect);
            let kept = within.map(|rect| vk::Rect2D {
                offset: vk::Offset2D { x: rect.left as i32, y: rect.bottom as i32 },
                extent: vk::Extent2D { width: rect.width(), height: rect.height() },
            });
            let passes = &mut self.runtime.gfx.passes;
            if passes.depth_left_unstored(image, kept) {
                passes.always_store_depth(image);
                self.release(slot);
                return Err(Refusal::DepthNotStored);
            }
            passes.note_depth_read_by(image, kept, Some("a list's result that is kept"));
        }
        if !self.keep(slot, 0, &place, params.colour, params.colour_level) {
            self.release(slot);
            return Err(Refusal::ColourNotCopied);
        }
        if !depth {
            if let Some([_, kept_depth]) = self.results.slot(slot) {
                retire(&mut self.runtime, kept_depth);
            }
        } else if !self.keep(slot, 1, &place, params.depth, params.depth_level) {
            self.release(slot);
            return Err(Refusal::DepthNotCopied);
        }
        frame_state::line(|| {
            format!("  vk list result kept: {}x{} at {},{}", rect.width(), rect.height(), rect.left, rect.bottom)
        });
        Ok(())
    }
}

impl ListResults for VulkanRasterizer {
    fn capture(&mut self, pica: &PicaState, slot: u32, area: &Rect<i32>, depth: bool) -> bool {
        if slot as usize >= SLOTS {
            return false;
        }
        self.try_capture(pica, slot, area, depth).map_err(|why| self.results.cannot(why)).is_ok()
    }

    fn restore(&mut self, pica: &PicaState, slot: u32, area: &Rect<i32>, depth: bool) -> bool {
        match self.results.slot(slot) {
            Some([Some(_), kept_depth]) if !depth || kept_depth.is_some() => {}
            _ => return false,
        }
        let Some(mut place) = self.place(pica, area, depth) else { return false };
        let Place { params, rect, .. } = place;
        if !params.colour.is_some() || depth && !params.depth.is_some() || place.samples > 1 {
            return false;
        }
        let (runtime, surfaces) = (&mut self.runtime, &mut self.cache.surfaces);
        let Some([Some(colour), kept_depth]) = self.results.slot(slot) else { return false };
        let kept_depth = kept_depth.as_mut().filter(|_| depth);
        if !place.is_like(colour, &surfaces[params.colour])
            || kept_depth.as_ref().is_some_and(|kept| !place.is_like(kept, &surfaces[params.depth]))
        {
            return false;
        }
        if params.colour_level == 0 {
            // All of the colour there is replaced: a target whose picture waits to be copied out leaves its image to that
            // copy. Only the surfaces' numbers are used of the framebuffer from here on.
            runtime.note_overwritten(&mut surfaces[params.colour], &rect);
        }
        if !runtime.copy(colour, &mut surfaces[params.colour], &[place.copy_back(params.colour_level)]) {
            return false;
        }
        if let Some(kept) = kept_depth {
            let (surface, copy) = (&mut surfaces[params.depth], place.copy_back(params.depth_level));
            // The depth and stencil wait until something reads them: where the next list begins by clearing them, nothing
            // does.
            if params.depth_level == 0 {
                runtime.copy_when_used(kept, surface, &copy);
            } else if !runtime.copy(kept, surface, &[copy]) {
                return false;
            }
        }
        // The area counts as drawn to, as it would after the draws.
        place.target.areas.draw = rect;
        self.cache.finish_draw(&mut self.runtime, &place.target, true, depth);
        frame_state::line(|| {
            format!("  vk list result put back: {}x{} at {},{}", rect.width(), rect.height(), rect.left, rect.bottom)
        });
        true
    }

    fn release(&mut self, slot: u32) {
        for image in self.results.slot(slot).into_iter().flatten() {
            retire(&mut self.runtime, image);
        }
    }

    fn fits(&self, pica: &PicaState, slot: u32, area: &Rect<i32>, depth: bool) -> bool {
        // `capture` looks at the budget again, with the target made ready.
        area_of_colour(&self.cache, pica, area).is_none_or(|rect| self.results.bytes_with(slot, &rect, depth) <= BUDGET)
    }

    fn verify(&mut self, pica: &PicaState, slot: u32, area: &Rect<i32>) -> Option<u32> {
        let [Some(_), _] = self.results.slot(slot)? else { return None };
        let place = self.place(pica, area, false)?;
        if !place.params.colour.is_some() || place.samples > 1 {
            return None;
        }
        let (runtime, results) = (&mut self.runtime, &mut self.results);
        let [Some(kept), _] = results.slots.get_mut(slot as usize)? else { return None };
        let target = &mut self.cache.surfaces[place.params.colour];
        if !place.is_like(kept, target) {
            return None;
        }
        // What the draws left, as an image of the kept one's size.
        let drawn = shape(runtime, &mut results.drawn, kept.base().params.format, &place.rect);
        if !runtime.copy(target, drawn, &[place.copy_out(place.params.colour_level)]) {
            return None;
        }

        // Both are read back in stripes of rows that the download buffer holds.
        let pixel = kept.internal_bytes_per_pixel();
        let (width, height) = (place.rect.width(), place.rect.height());
        let rows_at_once = (STRIPE / (width * pixel)).max(1);
        let mut differing = 0;
        for row in (0..height).step_by(rows_at_once as usize) {
            let rows = rows_at_once.min(height - row);
            let rect = Rect { left: 0, top: row + rows, right: width, bottom: row };
            let size = rows * width * pixel;
            let mut read = |image: &mut Surface| {
                let staging = runtime.find_staging(size, false);
                let copy =
                    BufferTextureCopy { buffer_offset: staging.offset as u32, buffer_size: size, rect, level: 0 };
                runtime.download(image, &copy, staging, true);
                runtime.invalidate_staging(staging);
                runtime.staging(staging)[..size as usize].to_vec()
            };
            let (kept, drawn) = (read(kept), read(drawn));
            let pixels = kept.chunks_exact(pixel as usize).zip(drawn.chunks_exact(pixel as usize));
            differing += pixels.filter(|(kept, drawn)| kept != drawn).count() as u32;
        }
        Some(differing)
    }
}
