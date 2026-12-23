// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-texture-runtime`: what the cache asks to be done with surfaces: uploads, downloads, clears, copies, blits.

use super::geometry::{Area, as_copy, copied_from, copied_to, halvings, is_one_to_one, row_from_top, source_of};
use super::geometry::{pixels_of, unpack_depth_stencil};
use super::image::{Handle, Kind};
use super::record::{self, Side};
use super::waiting::WaitingBlit;
use super::{LOG, ShownSource, Slot, Surface, TextureRuntime, View};
use crate::render_pass::DeferredClear;
use ash::vk;
use cal3ds_api::settings::TextureFilter;
pub(super) use cal3ds_common::hitch_tracker::PixelMove;
use cal3ds_common::hitch_tracker::note_pixels_moved;
use cal3ds_common::logging::Experiment;
use cal3ds_common::math::{Rect, ResolutionScale};
use cal3ds_pica::frame_state;
use cal3ds_video::custom_textures::Material;
use cal3ds_video::runtime::Staging;
use cal3ds_video::surface::{BufferTextureCopy, PixelFormat, SurfaceType, TextureBlit, TextureClear, TextureCopy};
use vk::AccessFlags as Access;
use vk::PipelineStageFlags as Stages;

pub(super) fn note_moved(what: PixelMove, (width, height): (u32, u32)) {
    note_pixels_moved(what, u64::from(width) * u64::from(height));
}
fn upright((width, height): (u32, u32)) -> Rect<u32> {
    Area::whole((width, height)).rect()
}
fn is_flat(copy: &TextureCopy) -> bool {
    (copy.src_level, copy.dst_level, copy.src_layer, copy.dst_layer) == (0, 0, 0, 0)
}

/// Images of the runtime's own that pictures are averaged in.
#[derive(Default)]
pub(super) struct Averages {
    /// With all its levels: a picture is halved down in it, level by level. It only grows.
    pyramid: Option<Handle>,
    /// A picture gets its final size in one of these, a few sizes.
    details: Vec<Handle>,
    samples: Vec<AveragedSample>,
}
struct AveragedSample {
    serial: u64,
    /// `modification_tick` of the surface when it was made.
    tick: u64,
    handle: Handle,
}

impl TextureRuntime {
    pub(super) fn upload_pixels(&mut self, surface: &mut Surface, copy: &BufferTextureCopy, from: Staging) {
        self.note_all_written(surface);
        self.gfx.end_pass();
        let (rect, level) = (copy.rect, copy.level);
        let (width, height) = (rect.width(), rect.height());
        let row = match surface.base.keeps_etc_blocks {
            true => row_from_top(surface.base.params.height, level, rect.bottom, height),
            false => rect.bottom,
        };
        let aspect = surface.aspect();
        let region = |aspect, offset: u32| vk::BufferImageCopy {
            buffer_offset: offset.into(),
            buffer_row_length: width,
            buffer_image_height: height,
            image_subresource: record::layer(aspect, level, 0),
            image_offset: vk::Offset3D { x: rect.left as i32, y: row as i32, z: 0 },
            image_extent: vk::Extent3D { width, height, depth: 1 },
        };
        let regions = if aspect.contains(vk::ImageAspectFlags::STENCIL) {
            // Before the data goes to the GPU, not when the commands are recorded: that may be after it was flushed.
            let data = self.uploads.data(from.offset as u32, from.size);
            let stencil = unpack_depth_stencil(data, surface.format.native == vk::Format::D32_SFLOAT_S8_UINT);
            vec![
                region(vk::ImageAspectFlags::DEPTH, copy.buffer_offset),
                region(vk::ImageAspectFlags::STENCIL, copy.buffer_offset + stencil),
            ]
        } else {
            vec![region(aspect, copy.buffer_offset)]
        };
        let (buffer, to) = (self.uploads.handle(), surface.side(Slot::Base));
        record::upload(&mut self.gfx.scheduler, aspect, buffer, to, level, regions);
        self.uploads.commit(&self.gfx.scheduler, from.size);

        let scale = surface.base.params.scale;
        if surface.base.params.is_scaled() {
            let dst_rect = scale.rect(&rect);
            let blit =
                TextureBlit { src_level: level, dst_level: level, src_rect: rect, dst_rect, ..Default::default() };
            let is_filtered = self.filter != TextureFilter::NoFilter
                && matches!(surface.base.params.kind, SurfaceType::Colour | SurfaceType::Texture)
                // The texture filters assume the same scale in both directions.
                && !scale.half_x
                && !scale.half_y;
            if !is_filtered || !self.blits.filter(&mut self.gfx, surface, self.filter, &blit) {
                self.blit_scale(surface, &blit, true);
            }
        }
    }
    pub(super) fn upload_picture(&mut self, surface: &mut Surface, material: &Material, level: u32) {
        self.note_all_written(surface);
        let Some(Some((colour, normal))) = material.images.get() else {
            log::error!(target: LOG, "A texture that is not decoded was not uploaded");
            return;
        };
        self.gfx.end_pass();
        let extent = vk::Extent3D { width: colour.width, height: colour.height, depth: 1 };
        for (slot, picture) in [(Slot::Base, Some(colour)), (Slot::Custom, normal.as_ref())] {
            // A material may have a normal map where the one that the surface was made for has none.
            let (Some(picture), Some(_)) = (picture, surface.handle(slot)) else { continue };
            let Some(data) = picture.levels.first() else { continue };
            let size = data.len() as u32;
            // 16 bytes are a block of the largest formats.
            let (offset, _) = self.uploads.map(&mut self.gfx, size, 16);
            self.uploads.data(offset, size).copy_from_slice(data);
            self.uploads.commit(&self.gfx.scheduler, size);
            let region = vk::BufferImageCopy {
                buffer_offset: offset.into(),
                buffer_row_length: 0,
                buffer_image_height: 0,
                image_subresource: record::layer(vk::ImageAspectFlags::COLOR, level, 0),
                image_offset: vk::Offset3D::default(),
                image_extent: extent,
            };
            let (buffer, to) = (self.uploads.handle(), surface.side(slot));
            record::upload(&mut self.gfx.scheduler, vk::ImageAspectFlags::COLOR, buffer, to, level, vec![region]);
        }
    }
    pub(super) fn download_pixels(&mut self, surface: &mut Surface, copy: &BufferTextureCopy) {
        self.note_read_by(surface, None, Some("a download to the game's memory"));
        self.gfx.end_pass();
        let buffer = self.downloads.handle();
        if surface.base.params.format == PixelFormat::D24S8 {
            self.settle_for_shader(surface);
            self.blits.depth_to_buffer(&mut self.gfx, surface, buffer, copy);
            return;
        }
        let (rect, level) = (copy.rect, copy.level);
        // A texture pack's picture has no image at a scale.
        if surface.base.params.is_scaled() && surface.handle(Slot::Scaled).is_some() {
            let src_rect = surface.base.params.scale.rect(&rect);
            let blit =
                TextureBlit { src_level: level, dst_level: level, src_rect, dst_rect: rect, ..Default::default() };
            self.blit_scale(surface, &blit, false);
        }
        self.settle(surface);
        let (width, height) = (rect.width(), rect.height());
        let region = vk::BufferImageCopy {
            buffer_offset: copy.buffer_offset.into(),
            buffer_row_length: width,
            buffer_image_height: height,
            image_subresource: record::layer(surface.aspect(), level, 0),
            image_offset: vk::Offset3D { x: rect.left as i32, y: rect.bottom as i32, z: 0 },
            image_extent: vk::Extent3D { width, height, depth: 1 },
        };
        let from = surface.side(Slot::Base);
        record::download(&mut self.gfx.scheduler, surface.aspect(), from, buffer, region);
    }
    /// From the base image to the scaled one, or the other way. No pass is open.
    pub(super) fn blit_scale(&mut self, surface: &mut Surface, blit: &TextureBlit, up: bool) {
        self.note_read_by(surface, None, Some("a blit between its scales"));
        if surface.base.params.format == PixelFormat::D24S8 && !surface.format.blit {
            log::warn!(target: LOG, "Depth scale unsupported by hardware");
            return;
        }
        let (from, to) = if up { (Slot::Base, Slot::Scaled) } else { (Slot::Scaled, Slot::Base) };
        if to == surface.current {
            self.note_all_written(surface);
        }
        self.settle(surface);
        let (aspect, scheduler) = (surface.aspect(), &mut self.gfx.scheduler);
        record::blit_scale(scheduler, aspect, surface.image(from), surface.image(to), blit);
    }

    pub(super) fn clear_texture(&mut self, surface: &mut Surface, clear: &TextureClear) -> bool {
        if surface.base.keeps_etc_blocks {
            // A fill of an ETC1 texture goes through guest memory.
            log::error!(target: LOG, "A clear of an image of ETC1 blocks was left out");
            return false;
        }
        let serial = surface.base.serial;
        let is_flat = clear.level == 0 && clear.layer == 0;
        let is_whole = clear.rect == surface.base.params.scaled_rect(0);
        let samples = surface.base.params.samples;
        if is_flat {
            if is_whole {
                self.drop_blit_into(serial);
            } else {
                // A copy that waits to be put where the clear goes will not be seen either.
                self.drop_copies_within(serial, &clear.rect);
            }
            // All of the rectangle is overwritten: a surface that blits wait to read goes on in another image.
            self.overwrite(surface, &clear.rect);
            self.note_written(surface, &clear.rect);
        } else {
            self.note_all_written(surface);
        }
        note_moved(PixelMove::Clear, (clear.rect.width(), clear.rect.height()));
        // A clear that comes up while a draw gets its target ready is held back: the render pass of the draw can do it
        // as it begins.
        let is_deferred = self.gfx.passes.defers_clears() && samples == 1 && is_flat;
        if !is_deferred {
            self.gfx.end_pass();
        }

        // As it is: what waited to be put there has been seen to above, and what of the surface is still in an image it
        // left is fetched only where the clear does not cover it.
        let (of, aspect, what) = (surface.side(Slot::Current), surface.aspect(), *clear);
        let carry_out: Box<dyn FnOnce(&mut crate::Gfx) + Send> = if is_whole && samples == 1 {
            Box::new(move |gfx| record::clear_level(&mut gfx.scheduler, aspect, of, &what))
        } else {
            // With several samples always by a pass, which clears both images.
            let mut key = surface.pass_key();
            (key.colour_load, key.depth_load) = (vk::AttachmentLoadOp::CLEAR, vk::AttachmentLoadOp::CLEAR);
            let pass = self.gfx.passes.get(&key);
            let slot = if samples > 1 { Slot::MultiSampled } else { Slot::Current };
            let framebuffer = surface.framebuffer_in(&mut self.gfx, slot);
            Box::new(move |gfx| record::clear_by_pass(&mut gfx.scheduler, aspect, of, &what, pass, framebuffer))
        };
        if is_deferred {
            let (area, value) = (record::area_of(&clear.rect), record::clear_value(clear.value));
            self.gfx.defer_clear(DeferredClear { image: of.image, area, value, carry_out });
        } else {
            if Experiment::PassLog.on() {
                let addr = surface.base.params.addr.0;
                log::info!(target: LOG, "PassLog: a clear of image {:?} (surface @{addr:08X}) at once", of.image);
            }
            carry_out(&mut self.gfx);
        }
        true
    }

    /// Each copy says what it reads: depth that was left unstored elsewhere is not read.
    fn note_copies_read(&mut self, from: &Surface, copies: &[TextureCopy]) {
        if from.base.params.kind == SurfaceType::DepthStencil {
            for copy in copies {
                let read = copied_from(copy);
                self.note_read_by(from, (copy.src_level == 0).then_some(&read), Some("a copy"));
            }
        }
    }
    /// The same copies for images of blocks, which have their rows from the top (`SurfaceBase::keeps_etc_blocks`).
    fn of_blocks(copies: &[TextureCopy], src_height: u32, dst_height: u32) -> Vec<TextureCopy> {
        let turned = |copy: &TextureCopy| {
            let (src, dst, rows) = (copy.src_offset, copy.dst_offset, copy.extent.1);
            TextureCopy {
                src_offset: (src.0, row_from_top(src_height, copy.src_level, src.1, rows)),
                dst_offset: (dst.0, row_from_top(dst_height, copy.dst_level, dst.1, rows)),
                ..*copy
            }
        };
        copies.iter().map(turned).collect()
    }
    fn record_copies(&mut self, aspect: vk::ImageAspectFlags, from: Side, to: Side, copies: &[TextureCopy]) {
        copies.iter().for_each(|copy| note_moved(PixelMove::Copy, copy.extent));
        self.gfx.end_pass();
        let regions = copies.iter().map(|copy| {
            let (src, dst) = ((copy.src_level, copy.src_layer), (copy.dst_level, copy.dst_layer));
            record::copy_region(aspect, src, dst, copy.src_offset, copy.dst_offset, copy.extent)
        });
        record::copies(&mut self.gfx.scheduler, aspect, from, to, regions.collect());
    }

    pub(super) fn copy_textures(&mut self, from: &mut Surface, to: &mut Surface, copies: &[TextureCopy]) -> bool {
        self.note_copies_read(from, copies);
        let turned;
        let mut copies = copies;
        match (from.base.keeps_etc_blocks, to.base.keeps_etc_blocks) {
            (false, false) => {}
            (true, true) => {
                turned = Self::of_blocks(copies, from.base.params.height, to.base.params.height);
                copies = &turned;
            }
            _ => return self.copy_from_blocks(from, to, copies),
        }
        if let Some(into) = self.waiting.blit_into(from.base.serial)
            && copies.iter().all(is_flat)
            && is_one_to_one(&into.blit)
            && into.of != to.base.serial
            && to.base.params.samples == 1
            && to.is_colour()
            && to.format.blit
        {
            // The source waits for a blit itself: this reads where that one reads.
            let waiting = into.clone();
            self.note_all_written(to);
            self.gfx.end_pass();
            for copy in copies {
                frame_state::line(|| {
                    format!("  vk copy of {}x{} reads through a blit that waits", copy.extent.0, copy.extent.1)
                });
                let blit = TextureBlit {
                    src_rect: source_of(&waiting.blit, &copied_from(copy)),
                    dst_rect: copied_to(copy),
                    ..Default::default()
                };
                self.record_waiting(&WaitingBlit { into: 0, to: to.side(Slot::Current), blit, ..waiting.clone() });
            }
            return true;
        }
        // What a copy overwrites of a surface that is in part still in an image it left need not be fetched: each
        // rectangle is told of by itself then.
        if to.has_parts_left_behind() && copies.iter().all(|copy| copy.dst_level == 0 && copy.dst_layer == 0) {
            copies.iter().for_each(|copy| self.note_copied_over(to, copy));
        } else {
            self.note_all_written(to);
        }
        self.settle(from);
        self.record_copies(from.aspect(), from.side(Slot::Current), to.side(Slot::Current), copies);
        true
    }
    fn note_copied_over(&mut self, to: &mut Surface, copy: &TextureCopy) {
        let written = copied_to(copy);
        self.cut_parts(to, &Area::of(&written));
        self.note_written(to, &written);
    }
    /// From one part of a surface to another, which games do in their render targets, or from level to level.
    pub(super) fn copy_inside(&mut self, surface: &mut Surface, copies: &[TextureCopy]) -> bool {
        self.note_copies_read(surface, copies);
        let turned;
        let mut copies = copies;
        if surface.base.keeps_etc_blocks {
            let height = surface.base.params.height;
            turned = Self::of_blocks(copies, height, height);
            copies = &turned;
        }
        if surface.has_parts_left_behind() && copies.iter().all(is_flat) {
            // What it reads of the surface is fetched, and no more.
            for copy in copies {
                self.take_parts(surface, Some(&copied_from(copy)));
                self.note_copied_over(surface, copy);
            }
        } else {
            self.note_all_written(surface);
        }
        let side = surface.side(Slot::Current);
        self.record_copies(surface.aspect(), side, side, copies);
        true
    }
    /// From a surface that keeps its ETC1 blocks into one that does not (a cube's face): a blit that decodes them and
    /// turns the rows the right way up.
    fn copy_from_blocks(&mut self, from: &mut Surface, to: &mut Surface, copies: &[TextureCopy]) -> bool {
        if !from.base.keeps_etc_blocks || to.base.keeps_etc_blocks || !to.format.blit || to.base.params.samples > 1 {
            let format = from.base.params.format.name();
            log::error!(target: LOG, "A copy from {format} pixels into ETC1 blocks was left out");
            return false;
        }
        self.note_all_written(to);
        self.settle(from);
        self.gfx.end_pass();
        let (src, dst) = (from.side(Slot::Current), to.side(Slot::Current));
        for copy in copies {
            note_moved(PixelMove::Copy, copy.extent);
            // The source's rows go from the top: the blit reads them from the other edge.
            let read = copied_from(copy);
            let height = (from.base.params.height >> copy.src_level).max(1);
            let blit = TextureBlit {
                src_level: copy.src_level,
                dst_level: copy.dst_level,
                src_layer: copy.src_layer,
                dst_layer: copy.dst_layer,
                src_rect: Rect { top: height - read.top, bottom: height - read.bottom, ..read },
                dst_rect: copied_to(copy),
                ..Default::default()
            };
            let aspect = vk::ImageAspectFlags::COLOR;
            record::blit(&mut self.gfx.scheduler, aspect, src, dst, vk::Filter::NEAREST, &blit);
        }
        true
    }

    /// Whether a blit writes all of the first level.
    fn fills(blit: &TextureBlit, to: &Surface) -> bool {
        blit.dst_level == 0 && blit.dst_layer == 0 && Area::of(&blit.dst_rect) == Area::whole(to.scaled_size())
    }
    fn is_averaged(blit: &TextureBlit, from: &Surface, to: &Surface) -> bool {
        let (src, dst) = (&blit.src_rect, &blit.dst_rect);
        let fits = |surface: &Surface| surface.base.params.samples == 1 && surface.is_colour() && surface.format.blit;
        blit.averages
            && fits(from)
            && fits(to)
            && (blit.detail.0 != 0 || (src.width(), src.height()) != (dst.width(), dst.height()))
    }
    fn note_blit_reads(&mut self, from: &Surface, blit: &TextureBlit) {
        self.note_read_by(from, (blit.src_level == 0).then_some(&blit.src_rect), Some("a blit"));
    }

    pub(super) fn blit_textures(&mut self, from: &mut Surface, to: &mut Surface, blit: &TextureBlit) -> bool {
        self.note_blit_reads(from, blit);
        let (width, height) = (blit.src_rect.width(), blit.src_rect.height());
        let is_same_size = (width, height) == (blit.dst_rect.width(), blit.dst_rect.height());
        match (from.base.keeps_etc_blocks, to.base.keeps_etc_blocks) {
            (false, false) => {}
            // Blocks are only copied, from blocks, at the same size (a texture whose smallest level is not whole tiles is
            // taken out of a larger one so).
            (true, _) if is_same_size => return self.copy_textures(from, to, &[as_copy(blit)]),
            (_, is_into) => {
                let way = if is_into { "into" } else { "out of" };
                log::error!(target: LOG, "A blit of {width}x{height} {way} ETC1 blocks was left out");
                return false;
            }
        }
        let fills = Self::fills(blit, to);
        if fills {
            // What waited to be put there will not be seen.
            self.drop_blit_into(to.base.serial);
        }
        self.note_all_written(to);

        // A transfer that halves: with its pixels averaged, and at once (what waits to be read where it is shown is read
        // pixel by pixel).
        if Self::is_averaged(blit, from, to) {
            self.settle(from);
            self.blit_averaged(from.side(Slot::Current), to.side(Slot::Current), blit);
            return true;
        }

        let is_plain = (from.base.params.samples, to.base.params.samples) == (1, 1)
            && (blit.src_level, blit.dst_level, blit.src_layer, blit.dst_layer) == (0, 0, 0, 0)
            && from.is_colour()
            && to.is_colour();
        if is_plain && (fills || !self.waiting.is_empty()) {
            // One that the source itself waits for: this one reads where that one reads.
            let through = self.waiting.blit_into(from.base.serial);
            let through = through.filter(|into| is_one_to_one(&into.blit) && into.of != to.base.serial).cloned();
            if through.is_none() {
                self.carry_out_into(from.base.serial);
            }
            let is_through = through.is_some();
            if fills || is_through {
                let into = self.serial_of(to);
                let target = to.side(Slot::Current);
                let entry = match through {
                    Some(waiting) => {
                        let src_rect = source_of(&waiting.blit, &blit.src_rect);
                        WaitingBlit { into, to: target, blit: TextureBlit { src_rect, ..*blit }, ..waiting }
                    }
                    None => self.waiting_blit(from, to, into, blit),
                };
                if !fills {
                    frame_state::line(|| "  vk blit reads through one that waits".to_string());
                    self.gfx.end_pass();
                    self.record_waiting(&entry);
                    // Its share of an image that the source left: the blit that waits still has its own.
                    return true;
                }
                frame_state::line(|| {
                    format!(
                        "  vk blit of {}x{} waits until what it makes is used{}",
                        blit.dst_rect.width(),
                        blit.dst_rect.height(),
                        if is_through { " (it reads through another that waits)" } else { "" }
                    )
                });
                self.waiting.add(entry);
                return true;
            }
        }
        note_pixels_moved(PixelMove::Blit, pixels_of(blit));
        if self.needs_shader_for_blit(from) {
            self.settle_for_shader(from);
            return self.blits.blit_depth_stencil(&mut self.gfx, from, to, blit);
        }
        self.gfx.end_pass();
        self.resolve(from);
        self.resolve_unless_overwritten(to, blit);
        self.settle(from);
        let (aspect, src, dst) = (from.aspect(), from.side(Slot::Current), to.side(Slot::Current));
        record::blit(&mut self.gfx.scheduler, aspect, src, dst, vk::Filter::NEAREST, blit);
        true
    }
    /// Between levels of one surface.
    pub(super) fn blit_inside(&mut self, surface: &mut Surface, blit: &TextureBlit) -> bool {
        self.note_blit_reads(surface, blit);
        let (width, height) = (blit.src_rect.width(), blit.src_rect.height());
        if surface.base.keeps_etc_blocks {
            if (width, height) == (blit.dst_rect.width(), blit.dst_rect.height()) {
                return self.copy_inside(surface, &[as_copy(blit)]);
            }
            log::error!(target: LOG, "A blit of {width}x{height} into ETC1 blocks was left out");
            return false;
        }
        self.note_all_written(surface);
        let side = surface.side(Slot::Current);
        if Self::is_averaged(blit, surface, surface) {
            self.blit_averaged(side, side, blit);
            return true;
        }
        note_pixels_moved(PixelMove::Blit, pixels_of(blit));
        if self.needs_shader_for_blit(surface) {
            // A shader cannot read the image that it draws to. Depth has no smaller levels that this would be for.
            log::error!(target: LOG, "A blit within a depth and stencil surface was left out");
            return false;
        }
        self.gfx.end_pass();
        self.resolve(surface);
        let (aspect, side) = (surface.aspect(), surface.side(Slot::Current));
        record::blit(&mut self.gfx.scheduler, aspect, side, side, vk::Filter::NEAREST, blit);
        true
    }
    fn waiting_blit(&mut self, from: &mut Surface, to: &Surface, into: u64, blit: &TextureBlit) -> WaitingBlit {
        // What of the rectangle is still in an image the source left is fetched first.
        self.take_parts(from, Some(&blit.src_rect));
        let of = self.serial_of(from);
        // A destination without alpha has alpha 1 throughout: so has what is shown for it.
        let is_opaque = matches!(to.base.params.format, PixelFormat::Rgb8 | PixelFormat::Rgb565);
        let view = from.view_in(if is_opaque { View::Opaque } else { View::Sample }, Slot::Current);
        let extent = from.image_extent(Slot::Current);
        let shown = ShownSource {
            view,
            image: from.image(Slot::Current),
            width: extent.width,
            height: extent.height,
            format: from.format.native,
            rect: upright((extent.width, extent.height)),
        };
        let (from, to, aspect) = (from.side(Slot::Current), to.side(Slot::Current), from.aspect());
        WaitingBlit { into, of, aspect, from, to, blit: *blit, shown, held: None }
    }
    fn needs_shader_for_blit(&self, from: &Surface) -> bool {
        let SurfaceType::DepthStencil = from.base.params.kind else { return false };
        !self.gfx.device.format(from.base.params.format).blit
    }
    // Only colour, and only what a pass has not resolved: passes with several samples do so as they end, those that clear
    // included, and depth and stencil images cannot be resolved by a command.
    fn resolve(&mut self, surface: &mut Surface) {
        if surface.needs_msaa_resolve() && surface.is_colour() {
            self.settle_for_shader(surface);
            self.blits.resolve(&mut self.gfx, surface);
        }
    }
    fn resolve_unless_overwritten(&mut self, to: &mut Surface, blit: &TextureBlit) {
        if blit.dst_level == 0 && blit.dst_rect == to.base.params.scaled_rect(0) && to.is_colour() {
            to.clear_msaa_dirty();
        }
        self.resolve(to);
    }

    pub(super) fn make_smaller_levels(&mut self, surface: &mut Surface) {
        self.note_all_written(surface);
        if surface.base.params.custom_format.is_some_and(|format| format.is_compressed()) {
            log::error!(target: LOG, "Generating mipmaps for compressed formats unsupported!");
            return;
        }
        self.gfx.end_pass();
        let mut size = surface.base.extent(true);
        for level in 1..surface.base.params.levels {
            let src_rect = upright(size);
            size = ((size.0 >> 1).max(1), (size.1 >> 1).max(1));
            let (src_level, dst_level, dst_rect) = (level - 1, level, upright(size));
            let blit = TextureBlit { src_level, dst_level, src_rect, dst_rect, ..Default::default() };
            self.blit_inside(surface, &blit);
        }
    }

    /// One blit with the pixels it merges averaged. Halving exactly, a linear blit samples between two pixels each way:
    /// their average.
    fn average(&mut self, from: Side, to: Side, (src_level, dst_level): (u32, u32), src: Rect<u32>, dst: Rect<u32>) {
        let part = TextureBlit { src_level, dst_level, src_rect: src, dst_rect: dst, ..Default::default() };
        note_pixels_moved(PixelMove::Blit, pixels_of(&part));
        record::blit(&mut self.gfx.scheduler, vk::ImageAspectFlags::COLOR, from, to, vk::Filter::LINEAR, &part);
    }
    fn own_image(&mut self, size: (u32, u32), levels: u32, name: &str) -> Handle {
        let kind = Kind::plain(levels);
        let handle = Handle::new(&self.gfx.device, &kind, size, 1, || name.to_string());
        record::init(&mut self.gfx.scheduler, &kind, vec![handle.image()]);
        handle
    }
    fn own_side(image: vk::Image) -> Side {
        Side { image, access: Access::TRANSFER_READ | Access::TRANSFER_WRITE, stages: Stages::TRANSFER }
    }
    /// Halves a picture again and again in an image of its own, first into `size` and then each time by exactly two, as
    /// long as that leaves at least the detail asked for. Gives the image, the level and its size.
    fn halve(
        &mut self,
        from: Side,
        (level, rect): (u32, Rect<u32>),
        size: (u32, u32),
        detail: (u32, u32),
    ) -> (Side, u32, (u32, u32)) {
        let old = self.averages.pyramid.as_ref().map_or((0, 0), |pyramid| (pyramid.width, pyramid.height));
        if old.0 < size.0 || old.1 < size.1 {
            let size = (old.0.max(size.0), old.1.max(size.1));
            let old = self.averages.pyramid.take();
            self.retire_images(old);
            let levels = u32::BITS - size.0.max(size.1).leading_zeros();
            self.averages.pyramid = Some(self.own_image(size, levels, "Average pyramid"));
        }
        let (image, levels) = match &self.averages.pyramid {
            Some(pyramid) => (pyramid.image(), pyramid.levels),
            None => unreachable!("sizes are not 0"),
        };
        let pyramid = Self::own_side(image);
        self.average(from, pyramid, (level, 0), rect, upright(size));
        let mut last = (0, size);
        for (level, half) in halvings(size, detail, levels).enumerate().skip(1) {
            let level = level as u32;
            self.average(pyramid, pyramid, (level - 1, level), upright(last.1), upright(half));
            last = (level, half);
        }
        (pyramid, last.0, last.1)
    }
    fn blit_averaged(&mut self, from: Side, to: Side, blit: &TextureBlit) {
        self.gfx.end_pass();
        // What the transfer makes of its source: half of it each way, in the source's own pixels.
        let size = ((blit.src_rect.width() / 2).max(1), (blit.src_rect.height() / 2).max(1));
        let or = |asked: u32, all: u32| if asked != 0 { asked } else { all };
        let detail = (or(blit.detail.0, size.0), or(blit.detail.1, size.1));
        if size.0 <= detail.0 && size.1 <= detail.1 {
            // That is no more than the detail asked for (the console's own scale, or no detail named): the one halving is
            // all there is to do.
            self.average(from, to, (blit.src_level, blit.dst_level), blit.src_rect, blit.dst_rect);
            return;
        }
        let (mut last, mut level, mut left) = self.halve(from, (blit.src_level, blit.src_rect), size, detail);
        let halved = level + 1;
        // What is left over the detail asked for (a scale that is no power of two) goes in a last step, into an image of
        // exactly that size: enlarging from part of a larger image would take in what lies beside the part at its edges.
        if left != detail {
            let known = self.averages.details.iter().find(|image| (image.width, image.height) == detail);
            let image = match known {
                Some(known) => known.image(),
                None => {
                    if self.averages.details.len() == 8 {
                        let oldest = self.averages.details.remove(0);
                        self.retire_images(Some(oldest));
                    }
                    let made = self.own_image(detail, 1, "Average detail");
                    let image = made.image();
                    self.averages.details.push(made);
                    image
                }
            };
            let target = Self::own_side(image);
            self.average(last, target, (level, 0), upright(left), upright(detail));
            (last, level, left) = (target, 0, detail);
        }
        frame_state::line(|| {
            let ((width, height), dst) = (left, &blit.dst_rect);
            let (dst_width, dst_height) = (dst.width(), dst.height());
            format!(
                "  vk transfer averaged: halved {halved} times to {width}x{height}, then into {dst_width}x{dst_height}"
            )
        });
        self.average(last, to, (level, blit.dst_level), upright(left), blit.dst_rect);
    }

    /// A view of the picture of a render target averaged down to the console's own resolution, and its image, for a draw
    /// that blurs it. `None` for a surface that is no picture drawn at a higher scale, or that cannot be averaged.
    pub fn averaged_sample(&mut self, surface: &mut Surface) -> Option<(vk::ImageView, vk::Image)> {
        const MOST: usize = 4;
        let params = &surface.base.params;
        if params.scale.scale == ResolutionScale::ONE
            || (params.levels, params.samples) != (1, 1)
            || params.is_cube
            || surface.base.is_custom()
            || surface.base.keeps_etc_blocks
            || params.kind != SurfaceType::Colour
            || !surface.format.blit
        {
            return None;
        }
        let detail = (params.width.max(1), params.height.max(1));
        let size = surface.scaled_size();
        let (serial, tick) = (self.serial_of(surface), surface.base.modification_tick);
        self.settle(surface);
        let is_of =
            |sample: &AveragedSample| sample.serial == serial && (sample.handle.width, sample.handle.height) == detail;
        let known = self.averages.samples.iter().position(is_of);
        let index = match known {
            Some(index) if self.averages.samples[index].tick == tick => {
                let handle = &mut self.averages.samples[index].handle;
                return Some((handle.view(View::Sample), handle.image()));
            }
            Some(index) => index,
            None => {
                if self.averages.samples.len() == MOST {
                    let oldest = self.averages.samples.remove(0);
                    self.retire_images(Some(oldest.handle));
                }
                self.gfx.end_pass();
                let handle = self.own_image(detail, 1, "Averaged sample");
                self.averages.samples.push(AveragedSample { serial, tick, handle });
                self.averages.samples.len() - 1
            }
        };
        self.note_read_by(surface, None, Some("averaged downsample"));
        self.gfx.end_pass();
        let sample = &mut self.averages.samples[index];
        sample.tick = tick;
        let (view, image) = (sample.handle.view(View::Sample), sample.handle.image());
        let to = Side {
            image,
            access: Access::TRANSFER_READ | Access::TRANSFER_WRITE | Access::SHADER_READ,
            stages: Stages::TRANSFER | Stages::FRAGMENT_SHADER,
        };
        let from = surface.side(Slot::Current);
        let half = ((size.0 / 2).max(1), (size.1 / 2).max(1));
        if half.0 <= detail.0 && half.1 <= detail.1 {
            self.average(from, to, (0, 0), upright(size), upright(detail));
        } else {
            let (last, level, left) = self.halve(from, (0, upright(size)), half, detail);
            self.average(last, to, (level, 0), upright(left), upright(detail));
        }
        frame_state::line(|| format!("  vk blur input averaged: {}x{} -> {}x{}", size.0, size.1, detail.0, detail.1));
        Some((view, image))
    }
}
