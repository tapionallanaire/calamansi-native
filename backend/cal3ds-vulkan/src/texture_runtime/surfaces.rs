// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-texture-runtime`: the images of surfaces: how they are made, made anew with more uses or at another
//! scale, and the second image of a render target.
//!
//! What an image may be used for decides on whether a GPU compresses it, and compression is worth a third of the frame
//! where memory traffic is the limit. So surfaces are made with no more than they are known to need, and get other images
//! once it turns out that they need more. Views and framebuffers obtained before are then for the old images.

use super::geometry::{Area, Differs};
use super::image::{Handle, Kind};
use super::record::{self, SecondImage};
use super::{Framebuffer, LOG, Slot, Surface, TextureRuntime, View};
use crate::render_pass::PassKey;
use crate::scheduler::fatal;
use ash::vk;
use cal3ds_common::hitch_tracker::{PixelMove, note_pixels_moved};
use cal3ds_common::math::{Rect, ResolutionScale};
use cal3ds_pica::frame_state;
use cal3ds_video::custom_textures::Material;
use cal3ds_video::surface::{FramebufferParams, PixelFormat, SurfaceBase, SurfaceParams, TextureBlit, flag};
use std::sync::Arc;
use vk::ImageCreateFlags as Flags;
use vk::ImageUsageFlags as Usage;

/// How many of the last eight times that a surface changed places with its second image must have cost for
/// [`TextureRuntime::swaps_cost`].
const COSTLY_SWAPS: u32 = 3;

impl TextureRuntime {
    pub(super) fn make_surface(&mut self, params: &SurfaceParams, flags: u32) -> Surface {
        let mut base = SurfaceBase::new(params.clone(), flags);
        let device = self.gfx.device.clone();
        let mut format =
            if params.format == PixelFormat::Invalid { Default::default() } else { *device.format(params.format) };
        if !format.transfer {
            return Surface::new(base, format, Kind::plain(params.levels), false);
        }
        let is_shadow_source = flags & flag::SHADOW_SOURCE != 0;
        let is_rgba8 = |format: vk::Format| format == vk::Format::R8G8B8A8_UNORM;
        if is_shadow_source && !is_rgba8(format.native) {
            // It always has to be RGBA8, so it is always converted.
            format = *device.format(PixelFormat::Rgba8);
            format.needs_conversion = true;
        }
        // An ETC1 texture at the console's size keeps its blocks for the GPU to decode. Not a cube (its faces are copied
        // in as they are, the other way up to the cube's own) and not one that is enlarged or filtered (a filter writes
        // pixels).
        if let Some(blocks) = device.etc_blocks()
            && params.format == PixelFormat::Etc1
            && !params.is_cube
            && !params.is_scaled()
            && params.samples == 1
            && !is_shadow_source
        {
            format = *blocks;
            base.keeps_etc_blocks = true;
        }

        // A shadow map is read through an R32 view and written as a storage image. An image created for that gets no
        // framebuffer compression on some GPUs (an Adreno 6xx leaves it off for an image with storage usage, an Adreno
        // 6xx or 7xx for one with a view format of another kind). So only a surface known to be a shadow source starts
        // out that way, and one of guest pixels that needed it before. One of guest pixels that a conversion wrote as a
        // storage image starts out with storage usage alone. Any other gets such images when it turns out to need them,
        // see `make_storage_capable`.
        let pixels = (params.addr, params.width, params.height);
        let had_storage = is_rgba8(format.native) && self.uses.storage.has(pixels);
        let had_r32_view = had_storage && self.uses.r32_view.contains(&pixels);
        let is_mutable = is_rgba8(format.native) && (is_shadow_source || had_r32_view);
        let mut kind = Kind {
            format: format.native,
            aspect: format.aspect,
            usage: format.usage,
            flags: Flags::empty(),
            levels: params.levels,
            format_list: is_mutable && device.features.image_format_list,
            // Only for guest pixels whose stencil was sampled before, see `make_stencil_sampleable`.
            stencil_sampled: !format.aspect.contains(vk::ImageAspectFlags::STENCIL)
                || !device.features.separate_stencil_usage
                || self.uses.stencil.has(pixels),
        };
        if params.is_cube {
            kind.flags |= Flags::CUBE_COMPATIBLE;
        }
        if is_mutable {
            kind.flags |= Flags::MUTABLE_FORMAT;
        }
        // Colour formats always have it, for framebuffers.
        if kind.is_colour() && !base.keeps_etc_blocks {
            kind.usage |= Usage::COLOR_ATTACHMENT;
        }
        if (is_mutable || had_storage) && format.storage {
            kind.usage |= Usage::STORAGE;
        }

        let mut surface = Surface::new(base, format, kind, true);
        let mut slots = vec![Slot::Base];
        // The image at the surface's scale: smaller than the guest's along an axis where a target has half of the
        // console's own resolution there.
        if params.is_scaled() {
            slots.push(Slot::Scaled);
            surface.current = Slot::Scaled;
        }
        if params.samples > 1 {
            slots.push(Slot::MultiSampled);
        }
        self.add_images(&mut surface, &slots);
        surface
    }
    /// The same surface with the picture of a texture pack, which is pixels, the right way up, whatever the guest's was.
    pub(super) fn make_custom_surface(&mut self, like: &SurfaceBase, material: &Arc<Material>) -> Surface {
        let mut base = like.clone();
        // The number belongs to the other one.
        base.serial = 0;
        base.keeps_etc_blocks = false;
        let params = base.params.clone();
        let Some(Some((colour, normal))) = material.images.get() else {
            log::error!(target: LOG, "A surface was asked for with a texture that is not decoded");
            return Surface::new(base, Default::default(), Kind::plain(params.levels), false);
        };
        let format = *self.gfx.device.custom_format(colour.format);
        let kind = Kind {
            format: format.native,
            aspect: format.aspect,
            usage: format.usage,
            flags: if params.is_cube { Flags::CUBE_COMPATIBLE } else { Flags::empty() },
            ..Kind::plain(params.levels)
        };
        if !format.transfer {
            return Surface::new(base, format, kind, false);
        }
        // The pack's picture is the one that is shown, at the pack's size: it has no second image at the surface's scale.
        // (A texture filter gives every texture the resolution scale, for the image it enlarges the game's own pixels
        // into. An upload of the pack's picture writes the first image only, and such a second one was shown, never
        // written: black textures with a filter on.)
        base.params.custom_format = Some(colour.format);
        base.material = Some(material.clone());
        let mut surface = Surface::new(base, format, kind, false);
        let mut slots = vec![Slot::Base];
        if params.samples > 1 {
            slots.push(Slot::MultiSampled);
        }
        if normal.is_some() {
            slots.push(Slot::Custom);
        }
        self.add_images(&mut surface, &slots);
        surface
    }
    fn new_image(&self, surface: &Surface, slot: Slot) -> Handle {
        let params = &surface.base.params;
        let picture = surface.base.material.as_ref().and_then(|material| material.images.get()?.as_ref());
        let picture = picture.map(|(colour, _)| (colour.width, colour.height));
        let is_custom = picture.is_some();
        let (samples, size) = match slot {
            Slot::Base | Slot::Custom => (1, picture.unwrap_or((params.width, params.height))),
            Slot::MultiSampled => (params.samples, surface.scaled_size()),
            _ => (1, surface.scaled_size()),
        };
        let kind = match slot {
            // It is drawn to and resolved, or a conversion writes it in a compute shader.
            Slot::MultiSampled => Kind {
                usage: surface.format.usage | surface.kind.usage & Usage::STORAGE,
                stencil_sampled: true,
                ..surface.kind
            },
            _ => surface.kind,
        };
        let is_scaled = match slot {
            Slot::Scaled => true,
            Slot::MultiSampled => params.is_scaled(),
            _ => false,
        };
        Handle::new(&self.gfx.device, &kind, size, samples, || match slot {
            Slot::Copy => String::new(),
            _ => params.debug_name_of(is_scaled, is_custom, samples),
        })
    }
    fn add_images(&mut self, surface: &mut Surface, slots: &[Slot]) {
        let mut images = Vec::with_capacity(slots.len());
        for &slot in slots {
            let handle = self.new_image(surface, slot);
            images.push(handle.image());
            *surface.handle_mut(slot) = Some(handle);
        }
        self.gfx.end_pass();
        record::init(&mut self.gfx.scheduler, &surface.kind, images);
    }

    /// Leaves one of the surface's images and the framebuffers made for it to be destroyed once the GPU is done with what
    /// was recorded for them, so that another can take its place.
    fn retire_for_new(&mut self, surface: &mut Surface, slot: Slot) {
        // The framebuffer of the multisampled image is for the one it resolves into as well.
        if let Some(several) = surface.handle_mut(Slot::MultiSampled) {
            let framebuffer = std::mem::take(&mut several.framebuffer);
            self.retire_framebuffer_handle(framebuffer, vk::ImageView::null());
        }
        let images = surface.handle_mut(slot).take();
        self.retire_images(images);
    }
    /// Makes the images of the surface anew, of the kind that it is now, with what they held.
    fn remake(&mut self, surface: &mut Surface) {
        self.note_read_by(surface, None, Some("new images made of it"));
        // The images it left are of the old kind too.
        self.drop_held(surface);
        // The second image holds nothing that lasts: it is made again when it is needed.
        self.retire_for_new(surface, Slot::Copy);
        for slot in [Slot::Base, Slot::Scaled, Slot::MultiSampled] {
            let from = surface.side(slot);
            let Some(old) = surface.handle(slot) else { continue };
            let (size, levels, layers) = ((old.width, old.height), old.levels, old.layers);
            let fresh = self.new_image(surface, slot);
            let (aspect, scheduler) = (surface.aspect(), &mut self.gfx.scheduler);
            record::copy_to_new(scheduler, aspect, from, fresh.image(), size, levels, layers);
            // Commands recorded so far use the old image, and so may views handed out for it.
            self.retire_for_new(surface, slot);
            *surface.handle_mut(slot) = Some(fresh);
        }
        surface.wants_stencil = false;
        surface.base.image_generation += 1;
    }
    fn log_new_images(surface: &Surface, what: &str) {
        let ((width, height), addr) = (surface.scaled_size(), surface.base.params.addr.0);
        log::info!(target: LOG, "Surface {width}x{height} @{addr:08X} was given images {what}");
    }

    /// Gives the surface images that can be bound as storage images, if it has none such yet: what the output of a
    /// conversion done in a compute shader needs. With `r32_view` they can be viewed as R32 as well, which is what a
    /// shadow map needs. The second costs compression on more GPUs than the first (an Adreno 7xx keeps an image with
    /// storage usage compressed, but not one that has a view format of another kind), so a surface is given no more than
    /// it is asked for. Ends the render pass. Gives whether images changed. A surface made from a texture pack stays as it
    /// is, see [`Surface::has_storage_usage`].
    pub fn make_storage_capable(&mut self, surface: &mut Surface, r32_view: bool) -> bool {
        if !surface.can_remake
            || !surface.format.storage
            || surface.format.native != vk::Format::R8G8B8A8_UNORM
            || surface.has_storage_usage() && (surface.has_r32_view() || !r32_view)
        {
            return false;
        }
        self.gfx.end_pass();
        self.note_all_written(surface);
        surface.kind.usage |= Usage::STORAGE;
        if r32_view {
            surface.kind.flags |= Flags::MUTABLE_FORMAT;
            surface.kind.format_list = self.gfx.device.features.image_format_list;
        }
        self.remake(surface);
        self.uses.note_storage(surface.guest(), r32_view);
        Self::log_new_images(surface, if r32_view { "a shadow map can use" } else { "a compute shader can write" });
        true
    }
    /// Gives a depth and stencil surface images whose stencil can be sampled, if it has none such yet. Surfaces are not
    /// created that way where the device can declare the use of the stencil apart from that of the depth: an Adreno
    /// without the format for reading stencil as a number (the 610 among them) keeps a depth and stencil image whose
    /// stencil may be sampled uncompressed, and few surfaces ever have theirs sampled (by a conversion or a copy done in a
    /// shader). Ends the render pass. Gives whether images changed.
    pub fn make_stencil_sampleable(&mut self, surface: &mut Surface) -> bool {
        if surface.kind.stencil_sampled || !surface.can_remake {
            return false;
        }
        self.gfx.end_pass();
        self.note_all_written(surface);
        surface.kind.stencil_sampled = true;
        self.remake(surface);
        self.uses.stencil.note(surface.guest());
        Self::log_new_images(surface, "whose stencil can be sampled");
        true
    }
    /// For a render target that draws into it read at their own pixel (`SurfaceBase::read_in_place`): gives the surface
    /// images that can be an input of a render pass, if it has none such yet. Surfaces are not created that way, as what a
    /// driver makes of the usage is not known for all of them and few targets are ever read like this. Ends the render
    /// pass if images change. `false` for a surface that cannot be read so (more than one level or sample, no colour, not
    /// in its own image).
    pub fn make_read_in_place(&mut self, surface: &mut Surface) -> bool {
        if !surface.can_swap_for_overwrite() {
            return false;
        }
        if surface.kind.usage.contains(Usage::INPUT_ATTACHMENT) {
            return true;
        }
        self.gfx.end_pass();
        self.note_all_written(surface);
        surface.kind.usage |= Usage::INPUT_ATTACHMENT;
        self.remake(surface);
        Self::log_new_images(surface, "a render pass can read as it draws to them");
        true
    }

    pub(super) fn enlarge(&mut self, surface: &mut Surface, scale: ResolutionScale, samples: u8) {
        self.note_read_by(surface, None, Some("a change of its scale"));
        if surface.base.keeps_etc_blocks {
            // Only a texture at the console's size keeps its blocks, and nothing larger is made of the same guest pixels
            // while it does (a texture filter enlarges them all).
            log::error!(target: LOG, "An image of ETC1 blocks was not enlarged");
            return;
        }
        self.note_all_written(surface);
        // The images it left are of the old size.
        self.drop_held(surface);
        let changes_scale = surface.base.params.scale.scale != scale;
        if changes_scale && scale != ResolutionScale::ONE {
            surface.base.params.scale.scale = scale;
            // The surface moves to another image. What was recorded so far can be for the one it was in, and for the
            // second one that goes with it.
            self.retire_for_new(surface, Slot::Scaled);
            self.retire_for_new(surface, Slot::Copy);
            surface.current = Slot::Scaled;
            surface.base.image_generation += 1;
            self.add_images(surface, &[Slot::Scaled]);
            for level in 0..surface.base.params.levels {
                let (src_rect, dst_rect) = (surface.base.params.rect(level), surface.base.params.scaled_rect(level));
                let blit = TextureBlit { src_level: level, dst_level: level, src_rect, dst_rect, ..Default::default() };
                self.blit_scale(surface, &blit, true);
            }
        }
        if (changes_scale || surface.base.params.samples != samples) && samples > 1 {
            surface.base.params.samples = samples;
            surface.msaa_dirty = false;
            self.retire_for_new(surface, Slot::MultiSampled);
            // One made before this is of other images: of the current one alone, or with the multisampled one that went.
            if let Some(current) = surface.handle_mut(Slot::Current) {
                let framebuffer = std::mem::take(&mut current.framebuffer);
                self.retire_framebuffer_handle(framebuffer, vk::ImageView::null());
            }
            surface.base.image_generation += 1;
            // It is almost always resolved into the current image at once, and does not stand for the surface: that stays
            // in the image it is in.
            self.add_images(surface, &[Slot::MultiSampled]);
        }
    }

    /// Makes sure that there is a second image, like the one the surface is in. Gives the layout it is in and whether it
    /// was made just now. A new one is written once in full before anything else is done with it (unless new images are
    /// not, see `record::init`): a full-screen effect that is drawn in place makes it the colour target of a render pass
    /// that neither loads nor clears.
    fn ensure_second(&mut self, surface: &mut Surface) -> vk::ImageLayout {
        if surface.handle(Slot::Copy).is_some() {
            return vk::ImageLayout::GENERAL;
        }
        // Nothing is in it yet.
        surface.differs = Differs::Everywhere;
        if surface.kind.is_written_when_new() {
            self.add_images(surface, &[Slot::Copy]);
            return vk::ImageLayout::GENERAL;
        }
        *surface.handle_mut(Slot::Copy) = Some(self.new_image(surface, Slot::Copy));
        vk::ImageLayout::UNDEFINED
    }
    /// Whether changing places costs: at three of the last eight times a sixteenth of the surface or more had to be
    /// copied across (what was written outside of the rectangle since the time before). A draw that reads the surface at
    /// its own pixel is then better off reading it from the framebuffer. Remembered for the guest pixels: a surface made
    /// anew of them does not find out again.
    pub fn swaps_cost(&self, surface: &Surface) -> bool {
        surface.swap_history.count_ones() >= COSTLY_SWAPS || self.uses.costly_swaps.has(surface.guest())
    }
    /// For a draw that samples the surface it draws to and overwrites every pixel of the rectangle it is confined to:
    /// instead of copying the surface for the draw to sample, the surface moves to its second image. What is outside of
    /// the rectangle is copied there, the rectangle is left for the draw to fill. Gives the view to sample, of the image
    /// the surface was in. Only for a surface that [`Surface::can_swap_for_overwrite`].
    pub fn swap_for_overwrite(&mut self, surface: &mut Surface, rect: &Rect<u32>) -> vk::ImageView {
        // The surface's images change places: the blits that wait hold them by name.
        self.carry_out_both(surface.base.serial);
        let to_layout = self.ensure_second(surface);
        self.gfx.end_pass();

        let size = surface.scaled_size();
        let kept = Area::of(rect).within(size);
        // Only where the two images may differ: what was written to the first since the two last changed places, or the
        // second was brought up to date. The rest is the same in both.
        let pieces: Vec<_> = surface.differs.area(size).around(&kept).collect();
        let moved: u64 = pieces.iter().map(Area::pixels).sum();
        let whole = Area::whole(size).pixels();
        frame_state::line(|| {
            format!("  vk of the {} pixels outside the rectangle {moved} are copied", whole - kept.pixels())
        });
        note_pixels_moved(PixelMove::SecondImage, moved);
        // One that was made just now and has no layout says nothing. (A new one that was written counts, as in the C++.)
        if to_layout == vk::ImageLayout::GENERAL {
            surface.swap_history = surface.swap_history << 1 | u8::from(moved * 16 >= whole);
            if surface.swap_history.count_ones() >= COSTLY_SWAPS {
                // This surface is given up and made anew as the game goes from scene to scene: the next one of these
                // guest pixels need not find out again.
                self.uses.costly_swaps.note(surface.guest());
            }
        }
        // From here on the two differ within the rectangle at the most: the draw fills it in the one, the other keeps
        // what was there.
        surface.differs = Differs::Within(kept);

        self.settle(surface);
        let aspect = surface.aspect();
        let copies = pieces.iter().map(|piece| {
            let (width, height) = piece.size();
            record::copy_in_place(aspect, piece.x0, piece.y0, width, height)
        });
        let what = SecondImage {
            from: surface.side(Slot::Current),
            to: surface.image(Slot::Copy),
            to_layout,
            aspect,
            levels: 1,
            copies: copies.collect(),
            swaps: true,
        };
        record::second_image(&mut self.gfx.scheduler, what);
        self.gfx.time_gpu_work(|| "copy of what is outside the rectangle".into());

        let (current, second) = (surface.index(Slot::Current), surface.index(Slot::Copy));
        surface.handles.swap(current, second);
        std::mem::swap(&mut surface.base.image_slot, &mut surface.second_slot);
        surface.base.swapped = !surface.base.swapped;
        surface.view_in(View::Sample, Slot::Copy)
    }
    /// A view of a copy of the surface, for a draw that samples what it draws to.
    pub fn copy_view(&mut self, surface: &mut Surface) -> vk::ImageView {
        self.carry_out_both(surface.base.serial);
        let to_layout = self.ensure_second(surface);
        let (size, levels, aspect) = (surface.scaled_size(), surface.base.params.levels, surface.aspect());
        // Only where the second image may differ from the first: mostly what one draw wrote since the last time.
        let part = (surface.differs != Differs::Everywhere && levels == 1).then(|| surface.differs.area(size));
        if part.is_some_and(|part| part.is_empty()) {
            // Nothing was written since: the copy is as the surface is.
            return surface.view_in(View::Sample, Slot::Copy);
        }
        surface.differs = Differs::NOWHERE;
        note_pixels_moved(PixelMove::SecondImage, part.unwrap_or(Area::whole(size)).pixels());
        frame_state::line(|| {
            let (width, height) = size;
            let of_it = part.map_or_else(String::new, |part| {
                format!(", of it only {}x{} at {},{}", part.size().0, part.size().1, part.x0, part.y0)
            });
            let addr = surface.base.params.addr.0;
            format!("  vk full-surface copy {width}x{height} levels {levels} @{addr:08X} (ends the render pass){of_it}")
        });
        self.gfx.end_pass();
        self.settle(surface);
        let copies = match part {
            Some(part) => vec![record::copy_in_place(aspect, part.x0, part.y0, part.size().0, part.size().1)],
            None => (0..levels)
                .map(|level| {
                    let size = ((size.0 >> level).max(1), (size.1 >> level).max(1));
                    record::copy_region(aspect, (level, 0), (level, 0), (0, 0), (0, 0), size)
                })
                .collect(),
        };
        let what = SecondImage {
            from: surface.side(Slot::Current),
            to: surface.image(Slot::Copy),
            to_layout,
            aspect,
            levels,
            copies,
            swaps: false,
        };
        record::second_image(&mut self.gfx.scheduler, what);
        self.gfx.time_gpu_work(|| "full-surface copy".into());
        surface.view_in(View::Sample, Slot::Copy)
    }

    pub(super) fn make_framebuffer(
        &mut self,
        params: &FramebufferParams,
        colour: Option<&mut Surface>,
        depth: Option<&mut Surface>,
    ) -> Framebuffer {
        let first = colour.as_deref().or(depth.as_deref()).map(|surface| &surface.base.params);
        let samples = first.map_or(1, |params| params.samples);
        let mut made = Framebuffer {
            params: *params,
            handle: vk::Framebuffer::null(),
            pass: PassKey::new(PixelFormat::Invalid, PixelFormat::Invalid, samples),
            images: Default::default(),
            views: Default::default(),
            width: 0,
            height: 0,
            scale: first.map_or(ResolutionScale::ONE, |params| params.scale.scale),
        };
        let mut attachments = Vec::with_capacity(4);
        if params.shadow_rendering {
            let Some(colour) = colour else { return made };
            (made.width, made.height) = colour.base.extent(true);
            // The pass has no attachments: shaders write the shadow map.
            self.make_storage_capable(colour, true);
            made.images[0] = self.image_of(colour, Slot::Current);
            made.views[0] = self.storage_view(colour);
        } else {
            if first.is_none() {
                return made;
            }
            (made.width, made.height) = (u32::MAX, u32::MAX);
            let mut formats = [PixelFormat::Invalid; 2];
            let mut targets = [colour, depth];
            for (index, target) in targets.iter_mut().enumerate() {
                let Some(surface) = target else { continue };
                let (width, height) = surface.base.extent(true);
                (made.width, made.height) = (made.width.min(width), made.height.min(height));
                formats[index] = surface.base.params.format;
                made.views[index] = self.framebuffer_view(surface);
                // As it is: a draw says what it writes and reads of its targets, and making a framebuffer reads nothing.
                made.images[index] = surface.image(Slot::Current);
                attachments.push(made.views[index]);
            }
            if samples > 1 {
                for surface in targets.into_iter().flatten() {
                    attachments.push(self.view_of(surface, View::Mip0, Slot::MultiSampled, None));
                }
            }
            made.pass = PassKey::new(formats[0], formats[1], samples);
            // For a colour surface that is read in place, the passes that have it as an input.
            made.pass.colour_input = params.colour_input;
        }
        let info = vk::FramebufferCreateInfo::default()
            .render_pass(self.gfx.passes.get(&made.pass))
            .attachments(&attachments)
            .width(made.width)
            .height(made.height)
            .layers(1);
        // SAFETY: views of surfaces, whose images the cache retires after the framebuffers made of them.
        made.handle = unsafe { self.gfx.device.raw.create_framebuffer(&info, None) }
            .unwrap_or_else(|error| fatal("A framebuffer cannot be created", error));
        self.framebuffers.made.insert(made.handle);
        made
    }
}
