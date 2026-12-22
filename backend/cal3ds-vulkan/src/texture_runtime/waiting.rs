// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-texture-runtime`: blits and copies that wait until something needs their result.
//!
//! A game copies each finished picture out of its render target, and draws the next one into the same target. The blit
//! that fills a whole surface waits: whoever shows the copy is given the rectangle of the image that the picture was
//! rendered into instead ([`TextureRuntime::shown_source`]), and when the next picture is copied over it, it is given up.
//! Depth put back after an effect waits as well, for games that clear it before they use it.
//!
//! Surfaces are told apart by a number of their own, as the cache moves them about. The images are those that the
//! surfaces were in when the blit was asked for, which is why every change of them carries it out first.

use super::geometry::{Area, copied_to, is_one_to_one, pixels_of, source_of};
use super::hand_over::HeldImage;
use super::record::{self, Side};
use super::{ShownSource, Surface, TextureRuntime};
use ash::vk;
use cal3ds_common::hitch_tracker::{PixelMove, note_pixels_moved};
use cal3ds_common::logging::Experiment;
use cal3ds_common::math::Rect;
use cal3ds_pica::frame_state;
use cal3ds_video::surface::{TextureBlit, TextureCopy};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct WaitingBlit {
    pub into: u64,
    pub of: u64,
    pub aspect: vk::ImageAspectFlags,
    pub from: Side,
    pub to: Side,
    pub blit: TextureBlit,
    /// The source as whoever shows the destination samples it, with `rect` for all of the image.
    pub shown: ShownSource,
    /// Set once the source has left its image to this blit: what the surface does from then on no longer concerns it.
    pub held: Option<Arc<HeldImage>>,
}
struct WaitingCopy {
    into: u64,
    of: u64,
    aspect: vk::ImageAspectFlags,
    from: Side,
    to: Side,
    copy: TextureCopy,
}

#[derive(Default)]
pub(super) struct Waiting {
    blits: Vec<WaitingBlit>,
    copies: Vec<WaitingCopy>,
    /// Surfaces that a blit read late, and the tick it was recorded in.
    late_uses: Vec<(u64, u64)>,
}
impl Waiting {
    pub fn is_empty(&self) -> bool {
        self.blits.is_empty() && self.copies.is_empty()
    }
    pub fn add(&mut self, blit: WaitingBlit) {
        self.blits.push(blit);
    }
    pub fn blit_into(&self, serial: u64) -> Option<&WaitingBlit> {
        self.blits.iter().find(|blit| blit.into == serial && serial != 0)
    }
    pub fn reads(&self, serial: u64) -> bool {
        serial != 0
            && (self.blits.iter().any(|blit| blit.of == serial) || self.copies.iter().any(|copy| copy.of == serial))
    }
    /// The pixels that the largest blit moves that waits to read the image the surface is in. 0 if none waits.
    pub fn pixels_read_of(&self, serial: u64) -> u64 {
        let reads = |blit: &&WaitingBlit| blit.of == serial && blit.held.is_none();
        self.blits.iter().filter(reads).map(|blit| pixels_of(&blit.blit)).max().unwrap_or(0)
    }
    /// The surface has left that image: the blits that wait to read it keep it. Gives how many.
    pub fn hold(&mut self, serial: u64, image: &Arc<HeldImage>) -> usize {
        let reading = self.blits.iter_mut().filter(|blit| blit.of == serial && blit.held.is_none());
        reading.map(|blit| blit.held = Some(image.clone())).count()
    }
    fn take_blit(&mut self, which: impl Fn(&WaitingBlit) -> bool) -> Option<WaitingBlit> {
        self.blits.iter().position(which).map(|index| self.blits.remove(index))
    }
    fn take_copy(&mut self, which: impl Fn(&WaitingCopy) -> bool) -> Option<WaitingCopy> {
        self.copies.iter().position(which).map(|index| self.copies.remove(index))
    }
}

fn note_spared(pixels: u64) {
    note_pixels_moved(PixelMove::Spared, pixels);
}
fn pixels_of_copy(copy: &TextureCopy) -> u64 {
    u64::from(copy.extent.0) * u64::from(copy.extent.1)
}

impl TextureRuntime {
    /// A blit into the surface that waits is not needed to show it: this is what the blit would have read of the
    /// rectangle.
    pub fn shown_source(&self, surface: &Surface, rect: &Rect<u32>) -> Option<ShownSource> {
        let into = self.waiting.blit_into(surface.base.serial)?;
        let is_shown = into.shown.view != vk::ImageView::null() && is_one_to_one(&into.blit);
        is_shown.then(|| ShownSource { rect: source_of(&into.blit, rect), ..into.shown })
    }

    fn carry_out_copies(&mut self, why: &str, which: impl Fn(&WaitingCopy) -> bool) {
        while let Some(waiting) = self.waiting.take_copy(&which) {
            frame_state::line(|| format!("  vk the copy that waited is carried out: {why}"));
            self.gfx.end_pass();
            let WaitingCopy { aspect, from, to, copy, .. } = waiting;
            let region = record::copy_region(aspect, (0, 0), (0, 0), copy.src_offset, copy.dst_offset, copy.extent);
            record::copies(&mut self.gfx.scheduler, aspect, from, to, vec![region]);
            note_pixels_moved(PixelMove::Copy, pixels_of_copy(&copy));
        }
    }
    fn carry_out_blits(&mut self, why: &str, which: impl Fn(&WaitingBlit) -> bool) {
        while let Some(waiting) = self.waiting.take_blit(&which) {
            frame_state::line(|| format!("  vk the blit that waited is carried out: {why}"));
            self.gfx.end_pass();
            self.record_waiting(&waiting);
            if let Some(held) = waiting.held {
                self.let_go(held);
            }
        }
    }
    pub(super) fn record_waiting(&mut self, waiting: &WaitingBlit) {
        let WaitingBlit { aspect, from, to, blit, .. } = waiting;
        record::blit(&mut self.gfx.scheduler, *aspect, *from, *to, vk::Filter::NEAREST, blit);
        note_pixels_moved(PixelMove::Blit, pixels_of(blit));
        self.note_late_use(waiting.of);
    }
    fn note_late_use(&mut self, serial: u64) {
        const MOST: usize = 256;
        let ticks = self.gfx.scheduler.ticks();
        let tick = ticks.current();
        let late_uses = &mut self.waiting.late_uses;
        if let Some((_, last)) = late_uses.iter_mut().find(|(surface, _)| *surface == serial) {
            *last = tick;
            return;
        }
        if late_uses.len() >= MOST {
            let free_tick = ticks.refresh();
            late_uses.retain(|(_, last)| free_tick <= *last);
        }
        late_uses.push((serial, tick));
    }

    /// The surface is used.
    pub(super) fn carry_out_into(&mut self, serial: u64) {
        if serial != 0 && !self.waiting.is_empty() {
            self.carry_out_copies("its destination is used", |copy| copy.into == serial);
            self.carry_out_blits("its destination is used", |blit| blit.into == serial);
        }
    }
    /// The surface changes. A blit that was left the image it reads has nothing to do with it any more.
    pub(super) fn carry_out_from(&mut self, serial: u64) {
        if serial != 0 && !self.waiting.is_empty() {
            self.carry_out_copies("its source changes", |copy| copy.of == serial);
            self.carry_out_blits("its source changes", |blit| blit.of == serial && blit.held.is_none());
        }
    }
    pub(super) fn carry_out_both(&mut self, serial: u64) {
        self.carry_out_from(serial);
        self.carry_out_into(serial);
    }
    /// Before a surface changes images to hand one over: everything but the blits that it is left to.
    pub(super) fn carry_out_for_hand_over(&mut self, serial: u64) {
        self.carry_out_copies("the surface changes images", |copy| copy.of == serial || copy.into == serial);
        self.carry_out_blits("its destination changes images", |blit| blit.into == serial);
    }
    pub(super) fn carry_out_held(&mut self, serial: u64) {
        self.carry_out_blits("the image it was left is let go of", |blit| blit.of == serial && blit.held.is_some());
    }

    /// All of the surface is about to be overwritten, or it is gone.
    pub(super) fn drop_blit_into(&mut self, serial: u64) {
        if serial == 0 {
            return;
        }
        self.drop_copies(|copy| copy.into == serial);
        while let Some(waiting) = self.waiting.take_blit(|blit| blit.into == serial) {
            frame_state::line(|| {
                "  vk the blit that waited is given up: nothing read what it would have made".to_string()
            });
            note_spared(pixels_of(&waiting.blit));
            if let Some(held) = waiting.held {
                self.let_go(held);
            }
        }
    }
    /// Gives up the copies that wait to be put into the surface within the rectangle.
    pub(super) fn drop_copies_within(&mut self, serial: u64, rect: &Rect<u32>) {
        let area = Area::of(rect);
        if serial != 0 {
            self.drop_copies(|copy| copy.into == serial && area.holds(&Area::of(&copied_to(&copy.copy))));
        }
    }
    fn drop_copies(&mut self, which: impl Fn(&WaitingCopy) -> bool) {
        while let Some(waiting) = self.waiting.take_copy(&which) {
            frame_state::line(|| {
                "  vk the copy that waited is given up: nothing read what it would have made".to_string()
            });
            note_spared(pixels_of_copy(&waiting.copy));
        }
    }

    /// Whether the images of a surface that the cache is done with are still read: by a blit that waits, or by one that
    /// the GPU may not have finished.
    pub(super) fn is_still_read(&mut self, serial: u64) -> bool {
        if self.waiting.reads(serial) {
            return true;
        }
        let Some(index) = self.waiting.late_uses.iter().position(|(surface, _)| *surface == serial) else {
            return false;
        };
        if self.gfx.scheduler.ticks().refresh() <= self.waiting.late_uses[index].1 {
            return true;
        }
        self.waiting.late_uses.remove(index);
        false
    }

    pub(super) fn copy_later(&mut self, from: &mut Surface, to: &mut Surface, copy: &TextureCopy) {
        self.note_read_by(from, None, Some("a copy that waits to be used"));
        let waits = !from.base.keeps_etc_blocks
            && !to.base.keeps_etc_blocks
            && (from.base.params.samples, to.base.params.samples) == (1, 1)
            && (copy.src_level, copy.dst_level, copy.src_layer, copy.dst_layer) == (0, 0, 0, 0)
            && from.aspect() == to.aspect()
            && !to.is_colour()
            && !Experiment::EagerDepthPutBack.on();
        if !waits {
            self.copy_textures(from, to, &[*copy]);
            return;
        }
        let (into, of) = (self.serial_of(to), self.serial_of(from));
        // What waited to be put where this one goes will not be seen. Anything else that waits to be put into the surface
        // or read from it goes first, as for a copy made at once, which is also what marks the surface's second image as
        // out of date.
        self.drop_copies_within(into, &copied_to(copy));
        self.note_all_written(to);
        frame_state::line(|| {
            format!("  vk copy of {}x{} waits until what it makes is used", copy.extent.0, copy.extent.1)
        });
        self.settle(from);
        let (aspect, from, to) = (from.aspect(), from.side(super::Slot::Current), to.side(super::Slot::Current));
        self.waiting.copies.push(WaitingCopy { into, of, aspect, from, to, copy: *copy });
    }
}
