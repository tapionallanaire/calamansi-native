// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-texture-runtime`: a surface leaves its image to the blits that wait to read it.
//!
//! A game that copies each finished picture out of its render target draws the next one into the same target, which is
//! when such a copy had to be carried out at the latest. Instead the surface goes on in another image of its own. The one
//! it leaves stays as it is for whoever shows the picture, for as long as the copy would have been what is shown, and
//! comes back to the surface for another turn when the copy is given up (the next picture is copied over it).
//!
//! What the surface holds outside of the rectangle that is overwritten stays behind in the image it left. It is fetched
//! when it is first needed: read, drawn to in part, or asked for by whoever takes the surface's image. Where it is
//! overwritten first, it never is.

use super::geometry::{Area, Cut, Differs};
use super::image::Handle;
use super::record::{self, Side};
use super::{Slot, Surface, TextureRuntime};
use ash::vk::Handle as _;
use cal3ds_api::PAddr;
use cal3ds_common::hitch_tracker::{PixelMove, note_pixels_moved};
use cal3ds_common::logging::Experiment;
use cal3ds_common::math::Rect;
use cal3ds_pica::frame_state;
use std::sync::Arc;

/// Images that a surface has at most besides the one it is in and its second one.
const MOST_HELD: usize = 6;
const MOST_PARTS: usize = 8;

/// An image that a surface left. Whoever needs what is in it has a share of it, and so has the surface while it lives:
/// once nobody else has one, it is free for the surface to go on in.
pub(super) struct HeldImage {
    pub handle: Handle,
    /// The number that goes with it, see `SurfaceBase::image_slot`.
    pub slot: u8,
}
/// A part of a surface that is not in the image it is in yet, but in one it left.
pub(super) struct LazyPart {
    pub area: Area,
    pub from: Arc<HeldImage>,
}

impl TextureRuntime {
    /// First and last address of the surface that last had parts left behind in an image it left, while it still has
    /// some: a draw that samples it fetches them unless it says where its texels lie (`TextureRuntime::view_of`).
    pub fn parts_left_behind(&self) -> Option<(PAddr, PAddr)> {
        self.parts_left
    }
    pub(super) fn parts_changed(&mut self, surface: &Surface) {
        let params = &surface.base.params;
        if !surface.parts.is_empty() {
            self.parts_left = Some((params.addr, params.end));
        } else if self.parts_left.is_some_and(|(first, _)| first == params.addr) {
            self.parts_left = None;
        }
    }
    /// Someone is done with an image. If its surface is gone too, nobody takes it back.
    pub(super) fn let_go(&mut self, held: Arc<HeldImage>) {
        if let Some(held) = Arc::into_inner(held) {
            self.retire_images(Some(held.handle));
        }
    }

    /// Fetches the parts of the surface that are still in an image it left: those that touch the rectangle, or all.
    pub(super) fn take_parts(&mut self, surface: &mut Surface, within: Option<&Rect<u32>>) {
        if surface.parts.is_empty() {
            return;
        }
        let size = surface.scaled_size();
        let wanted = within.map_or(Area::whole(size), |rect| Area::of(rect).within(size));
        let taken: Vec<_> = surface.parts.extract_if(.., |part| wanted.touches(&part.area)).collect();
        if taken.is_empty() {
            return;
        }
        self.parts_changed(surface);
        self.gfx.end_pass();
        let to = surface.side(Slot::Current);
        for LazyPart { area, from } in taken {
            let ((width, height), aspect) = (area.size(), surface.aspect());
            frame_state::line(|| {
                let Area { x0, y0, .. } = area;
                format!("  vk a part of {width}x{height} at {x0},{y0} is fetched from the image the surface left")
            });
            let region = record::copy_in_place(aspect, area.x0, area.y0, width, height);
            let side = Side { image: from.handle.image(), ..to };
            record::copies(&mut self.gfx.scheduler, aspect, side, to, vec![region]);
            note_pixels_moved(PixelMove::Copy, area.pixels());
            self.let_go(from);
        }
    }
    /// Leaves out of the parts that wait what the area covers of them.
    pub(super) fn cut_parts(&mut self, surface: &mut Surface, cut: &Area) {
        for mut part in std::mem::take(&mut surface.parts) {
            match part.area.without(cut) {
                Cut::Gone => {
                    let (width, height) = part.area.size();
                    frame_state::line(|| {
                        format!(
                            "  vk a part of {width}x{height} that was still in the image the surface left is \
                             overwritten: not fetched"
                        )
                    });
                    self.let_go(part.from);
                    continue;
                }
                Cut::Shrunk(area) => part.area = area,
                // What is left is no rectangle: it stays whole and is fetched before the write.
                Cut::Ragged | Cut::Untouched => {}
            }
            surface.parts.push(part);
        }
        self.parts_changed(surface);
    }

    /// Every pixel of the rectangle (in pixels of the surface's image) is about to be overwritten, at once or in pieces
    /// that are each told of with `note_written`: what of it is still in an image the surface left need not be fetched,
    /// and if blits wait to read the image the surface is in, it leaves that to them. Views and framebuffers obtained
    /// before are then for the image it left. Gives whether it changed images.
    pub(super) fn overwrite(&mut self, surface: &mut Surface, rect: &Rect<u32>) -> bool {
        let area = Area::of(rect).within(surface.scaled_size());
        if area.is_empty() {
            return false;
        }
        if !surface.parts.is_empty() {
            self.cut_parts(surface, &area);
        }
        self.hand_over(surface, area)
    }
    /// It cannot if it has more than one level or sample, no blit waits, or all images it may have are in use.
    fn hand_over(&mut self, surface: &mut Surface, area: Area) -> bool {
        let serial = surface.base.serial;
        if serial == 0 || !surface.can_swap_for_overwrite() {
            return false;
        }
        let waiting = self.waiting.pixels_read_of(serial);
        // Only where a picture's worth is overwritten: what stays behind of the surface has to be fetched sooner or
        // later, and for a small write that is more than the blit would move.
        if waiting == 0 || area.pixels() * 2 < waiting {
            return false;
        }
        let size = surface.scaled_size();
        // An image to go on in: one the surface left that nobody needs any more, or a new one.
        let free = surface.held.iter().position(|held| Arc::strong_count(held) == 1);
        let kept = free.and_then(|index| Arc::into_inner(surface.held.remove(index)));
        let is_new = kept.is_none();
        let mut other = match kept {
            Some(kept) => kept,
            None if surface.held.len() >= MOST_HELD => return false,
            None => {
                let handle = Handle::new(&self.gfx.device, &surface.kind, size, 1, String::new);
                let slot = surface.next_slot;
                surface.next_slot = slot.wrapping_add(1);
                if surface.next_slot == surface.second_slot {
                    // The numbers come round: nothing made for an earlier image must be taken for one of these.
                    surface.next_slot = 1;
                    surface.base.image_generation += 1;
                }
                HeldImage { handle, slot }
            }
        };
        self.gfx.end_pass();
        self.carry_out_for_hand_over(serial);
        if is_new {
            record::init(&mut self.gfx.scheduler, &surface.kind, vec![other.handle.image()]);
        }

        // What the surface holds outside of the area stays in the image it leaves. The pieces are the same each time a
        // game overwrites the same area, so that those of the time before, where they still wait, stand for these.
        self.cut_parts(surface, &area);
        self.take_parts(surface, Some(&area.rect()));
        if surface.parts.len() + 4 > MOST_PARTS {
            self.take_parts(surface, None);
        }
        let mut pieces = Vec::with_capacity(4);
        for piece in area.strips_beside(size) {
            if surface.parts.iter().any(|part| part.area.holds(&piece)) {
                // It is still where the part that waits has it.
                continue;
            }
            // What is elsewhere of it is fetched into the image that is left, which then has all of the piece.
            self.take_parts(surface, Some(&piece.rect()));
            pieces.push(piece);
        }

        if let Some(handle) = surface.handle_mut(Slot::Current) {
            std::mem::swap(handle, &mut other.handle);
        }
        std::mem::swap(&mut surface.base.image_slot, &mut other.slot);
        let left = Arc::new(other);
        let blits = self.waiting.hold(serial, &left);
        if Experiment::PassLog.on() {
            log::info!(
                target: super::LOG,
                "PassLog: surface @{:08X} leaves image {:X} to {blits} blits and goes on in {} image {:X} ({} images held)",
                surface.base.params.addr.0,
                left.handle.image().as_raw(),
                if is_new { "a new" } else { "the kept" },
                surface.image(Slot::Current).as_raw(),
                surface.held.len() + 1
            );
        }
        frame_state::line(|| {
            let (width, height) = area.size();
            format!(
                "  vk the surface @{:08X} leaves its image to {blits} blits that wait and goes on in {} one: \
                 {width}x{height} at {},{} is overwritten, {} parts stay behind",
                surface.base.params.addr.0,
                if is_new { "a new" } else { "another" },
                area.x0,
                area.y0,
                pieces.len()
            )
        });
        surface.parts.extend(pieces.into_iter().map(|area| LazyPart { area, from: left.clone() }));
        surface.held.push(left);
        self.parts_changed(surface);
        // The second image is as far from this one as can be told.
        surface.differs = Differs::Everywhere;
        true
    }
    /// Lets go of every image the surface left or took back: before its images are made anew.
    pub(super) fn drop_held(&mut self, surface: &mut Surface) {
        self.take_parts(surface, None);
        if surface.held.is_empty() {
            return;
        }
        self.carry_out_held(surface.base.serial);
        for held in std::mem::take(&mut surface.held) {
            self.let_go(held);
        }
    }
}
