// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-render-pass`: Render pass manager and tile load/store policies.
//!
//! Render passes: kept open over draws to the same target, clears that become load operations, and depth
//! that is not stored if nobody reads it.
//!
//! All of it is for GPUs that render in tiles, where a pass that begins loads its area from memory and one that ends
//! writes it back.
//!
//! # Passes that are put aside
//!
//! Games draw a picture, turn to small targets for an effect that is laid over it (a glow worked out in a chain of them)
//! and then go on drawing into the picture. Each time a pass ends the GPU stores all it rendered, and the pass that goes
//! on reads all of it back (Monster Hunter 4 Ultimate at seven times the resolution: 4.7 million pixels stored and loaded
//! again for ten passes of a few thousand pixels in between). So a pass is not ended for a draw into another target that
//! has nothing to do with it: it is put aside, the passes that follow are recorded ahead of it, and it goes on when a
//! draw comes for its framebuffer again, as one pass.
//!
//! That changes the order things are done in. It shows nowhere as long as, while the pass is put aside, nothing reads or
//! writes what it draws to and nothing writes what it has read. So every draw says what it samples
//! ([`RenderPasses::note_draw_reads`]), and the pass is ended at once, before whatever comes, for a draw that does not
//! say, for one that samples its attachments, for a pass on its attachments or on what it sampled, and for everything
//! that is not a draw (a copy, a blit, an upload, a clear of something of its own, a submission: [`Gfx::end_pass`]).
//!
//! Its commands are kept apart from when it begins ([`Scheduler::begin_holding`](crate::scheduler::Scheduler)), which is
//! why every pass of draws is held. Only one is put aside at a time, and those recorded meanwhile are not held, so it has
//! to be the right one: one the game was seen to come back to ([`PassSuspendPolicy`]), or else one whose depth may be
//! left unstored, for as long as no other has more to gain.

mod create;
pub mod policy;
#[cfg(test)]
mod tests;

use crate::scheduler::{GpuPassMeter, PassSum, PassTarget, fatal};
use crate::texture_runtime::Framebuffer;
use crate::{Device, Gfx};
use ash::vk;
use cal3ds_api::PAddr;
use cal3ds_common::logging::Experiment;
use cal3ds_common::math::Rect;
use cal3ds_pica::frame_state;
use cal3ds_video::surface::PixelFormat;
use parking_lot::Mutex;
use policy::{DepthStorePolicy, PassSuspendPolicy, contains, union};
use std::collections::HashMap;
use std::mem::take;
use std::sync::Arc;

/// More draws than this make a pass worth sending to the GPU at once, on those that gain from it.
const MIN_DRAWS_TO_FLUSH: u32 = 20;
const NO_ADDRESS: PAddr = PAddr(0);

#[derive(Clone, Copy)]
pub struct PassBegin {
    pub framebuffer: vk::Framebuffer,
    pub pass: vk::RenderPass,
    pub area: vk::Rect2D,
    pub clears: [vk::ClearValue; 2],
    pub clear_count: u32,
}
/// What a pass was made with.
///
/// Passes that differ only in what they load and store go with the same framebuffers and pipelines. Those with
/// `colour_input` or another number of samples do not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PassKey {
    pub colour: PixelFormat,
    pub depth: PixelFormat,
    pub colour_load: vk::AttachmentLoadOp,
    pub depth_load: vk::AttachmentLoadOp,
    pub store_depth: bool,
    pub samples: u8,
    /// The draw reads the pixel it is drawn to. One sample only.
    pub colour_input: bool,
}
impl PassKey {
    /// Loads and stores everything.
    pub fn new(colour: PixelFormat, depth: PixelFormat, samples: u8) -> Self {
        Self {
            colour,
            depth,
            colour_load: vk::AttachmentLoadOp::LOAD,
            depth_load: vk::AttachmentLoadOp::LOAD,
            store_depth: true,
            samples,
            colour_input: false,
        }
    }
    /// The same for all keys that ask for the same pass.
    fn normal(mut self) -> Self {
        assert!(self.samples.is_power_of_two() && self.samples <= 16, "invalid sample count {}", self.samples);
        let several = self.samples > 1;
        if self.colour == PixelFormat::Invalid {
            self.colour_load = vk::AttachmentLoadOp::LOAD;
        }
        if self.depth == PixelFormat::Invalid {
            self.depth_load = vk::AttachmentLoadOp::LOAD;
        }
        self.store_depth |= several || self.depth == PixelFormat::Invalid;
        self.colour_input &= !several && self.colour != PixelFormat::Invalid;
        self
    }
}

/// A clear of a whole area that waits to become the load operation of the next pass.
pub struct DeferredClear {
    pub image: vk::Image,
    pub area: vk::Rect2D,
    pub value: vk::ClearValue,
    /// Does it as its own pass, if no pass takes it. It only records: no pass is open then.
    pub carry_out: Box<dyn FnOnce(&mut Gfx) + Send>,
}

/// Images that draws sample, without nulls or doubles.
#[derive(Clone, Copy, Default)]
struct ImageList {
    images: [vk::Image; Self::MOST],
    count: usize,
}
impl ImageList {
    const MOST: usize = 12;

    /// `None` if it is too much to follow.
    fn with(mut self, images: &[vk::Image]) -> Option<Self> {
        for image in images {
            if *image != vk::Image::null() && !self.contains(image) {
                *self.images.get_mut(self.count)? = *image;
                self.count += 1;
            }
        }
        Some(self)
    }
}
impl std::ops::Deref for ImageList {
    type Target = [vk::Image];
    fn deref(&self) -> &[vk::Image] {
        &self.images[..self.count]
    }
}
fn shares(first: &[vk::Image], second: &[vk::Image]) -> bool {
    first.iter().any(|image| *image != vk::Image::null() && second.contains(image))
}

/// The depth of a pass that [`DepthStorePolicy`] follows.
#[derive(Clone, Copy)]
struct FollowedDepth {
    image: vk::Image,
    area: Option<usize>,
    /// What the pass begins with if its depth turns out not to be needed.
    without_store: Option<vk::RenderPass>,
}
/// A pass that was begun and not ended. One begun by its render pass alone has only `begin`: blits see to their own
/// barriers.
struct OpenPass {
    begin: PassBegin,
    /// The surfaces it draws to. 0 for one that is not of draws.
    key: u64,
    /// What it makes visible as it ends: colour and depth.
    images: [vk::Image; 2],
    aspects: [vk::ImageAspectFlags; 2],
    shadow_rendering: bool,
    several_samples: bool,
    target: PassTarget,
    draws: u32,
    depth: Option<FollowedDepth>,
    /// Something read its depth while it was open.
    depth_read: bool,
    /// The depth buffer its draws name.
    depth_addr: PAddr,
    /// It loaded depth that was not stored, and no draw has tested against that yet.
    loaded_dropped: bool,
    /// What its draws sample, if all of them said.
    reads: Option<ImageList>,
    /// Its commands are held back, and its beginning is recorded when it ends.
    held: bool,
    /// Can be put aside.
    suspendable: bool,
    /// It ends to begin anew, or what it leaves is loaded.
    goes_on: bool,
    /// For the log, where whoever ends it says.
    ends_because: Option<&'static str>,
}
impl OpenPass {
    fn new(begin: PassBegin) -> Self {
        let vk::Extent2D { width, height } = begin.area.extent;
        Self {
            begin,
            key: 0,
            images: Default::default(),
            aspects: Default::default(),
            shadow_rendering: false,
            several_samples: false,
            target: PassTarget { framebuffer: begin.framebuffer, width, height, ..Default::default() },
            draws: 1,
            depth: None,
            depth_read: false,
            depth_addr: NO_ADDRESS,
            loaded_dropped: false,
            reads: None,
            held: false,
            suspendable: false,
            goes_on: false,
            ends_because: None,
        }
    }
    fn may_leave_depth(&self) -> bool {
        self.held && self.depth.is_some_and(|depth| depth.without_store.is_some())
    }
}
struct Suspended {
    pass: OpenPass,
    /// Only because its depth may be left unstored, not because the game comes back to it: it gives way to a pass that
    /// has more to gain from being held.
    for_depth: bool,
}

/// Passes are made once and live as long as this.
pub struct PassCache {
    device: Arc<Device>,
    made: Mutex<HashMap<PassKey, vk::RenderPass>>,
}
impl PassCache {
    pub fn get(&self, key: &PassKey) -> vk::RenderPass {
        let key = key.normal();
        *self.made.lock().entry(key).or_insert_with(|| {
            create::render_pass(&self.device, &key)
                .unwrap_or_else(|error| fatal("A render pass cannot be created", error))
        })
    }
}
impl Drop for PassCache {
    fn drop(&mut self) {
        for pass in self.made.get_mut().values() {
            // SAFETY: `Gfx` has waited for the GPU before it lets go of this.
            unsafe { self.device.raw.destroy_render_pass(*pass, None) };
        }
    }
}

pub struct RenderPasses {
    cache: Arc<PassCache>,
    meter: Arc<GpuPassMeter>,
    open: Option<OpenPass>,
    suspended: Option<Suspended>,
    /// At most one an image, and no more than a pass has attachments.
    deferred: Vec<DeferredClear>,
    defers_clears: bool,
    draws_since_flush: u32,
    passes_begun: u64,
    depth_store: DepthStorePolicy,
    suspend: PassSuspendPolicy,

    // Of the draw that comes next. See `note_draw_coming`.
    draw_goes_on: bool,
    coming_depth: PAddr,
    coming_overwrites_depth: bool,
    next_tests_depth: bool,
    next_reads: Option<ImageList>,
    /// What ends a pass right now is something that draw needs first.
    ends_for_coming_draw: bool,

    /// What the worker recorded, for the tests.
    #[cfg(test)]
    recorded: Arc<Mutex<Vec<tests::Recorded>>>,
}
impl RenderPasses {
    pub fn new(device: &Arc<Device>) -> Self {
        Self {
            cache: Arc::new(PassCache { device: device.clone(), made: Default::default() }),
            meter: Arc::new(GpuPassMeter::new(device)),
            open: None,
            suspended: None,
            deferred: Vec::new(),
            defers_clears: false,
            draws_since_flush: 0,
            passes_begun: 0,
            depth_store: Default::default(),
            suspend: Default::default(),
            draw_goes_on: false,
            coming_depth: NO_ADDRESS,
            coming_overwrites_depth: false,
            next_tests_depth: false,
            next_reads: None,
            ends_for_coming_draw: false,
            #[cfg(test)]
            recorded: Default::default(),
        }
    }
    pub fn get(&self, key: &PassKey) -> vk::RenderPass {
        self.cache.get(key)
    }
    /// For the threads that build pipelines.
    pub fn cache(&self) -> Arc<PassCache> {
        self.cache.clone()
    }
    pub fn open_framebuffer(&self) -> Option<vk::Framebuffer> {
        self.open.as_ref().map(|open| open.begin.framebuffer)
    }

    /// A draw is getting ready, into the target of the draw before it or another. Over when it has begun or given up
    /// (`Gfx::set_clear_deferral(false)`).
    ///
    /// Should what it needs first (a texture to bring up, a copy to make) end the pass that is open, a draw into the
    /// same target follows, and the pass that takes it loads what this one leaves. The same goes for a pass that was put
    /// aside, which may be the one the draw comes back to or have the same depth buffer. `depth` is the guest's address
    /// of the depth buffer, 0 for none. `overwrites_depth`: all of it where the draw goes. `tests_depth`: what the draw
    /// does depends on the depth or stencil there. A pass that loads depth has read it only when a draw does.
    pub fn note_draw_coming(&mut self, same_target: bool, depth: PAddr, overwrites_depth: bool, tests_depth: bool) {
        self.draw_goes_on = same_target;
        self.coming_depth = depth;
        self.coming_overwrites_depth = overwrites_depth;
        self.next_tests_depth = tests_depth;
    }
    /// The last word on `tests_depth`, where it is only known right before `begin_pass`.
    pub fn note_draw_tests_depth(&mut self, tests: bool) {
        self.next_tests_depth = tests;
    }
    /// All the images that the draw of the next `begin_pass` samples. One that does not say is taken to read anything.
    pub fn note_draw_reads(&mut self, images: &[vk::Image]) {
        self.next_reads = if images.len() <= ImageList::MOST { ImageList::default().with(images) } else { None };
    }
    /// Something reads a depth image: checks that its pass stored it.
    ///
    /// For what is not a pass that loads it as it begins: a copy, a blit, a conversion, a read back.
    pub fn note_depth_read(&mut self, image: vk::Image, within: Option<vk::Rect2D>) {
        self.note_depth_read_by(image, within, None);
    }
    /// The same, and says in the log what it was.
    pub fn note_depth_read_by(&mut self, image: vk::Image, within: Option<vk::Rect2D>, by: Option<&str>) {
        for pass in self.unfinished_on(image) {
            pass.depth_read |= within.is_none_or(|within| policy::intersects(&pass.begin.area, &within));
        }
        self.depth_store.note_read(image, within.as_ref(), by, self.passes_begun);
    }
    /// Whether an ended pass left depth unstored there that nothing has overwritten since: it is not there to be copied.
    pub fn depth_left_unstored(&self, image: vk::Image, within: Option<vk::Rect2D>) -> bool {
        self.depth_store.has_left_unstored(image, within.as_ref())
    }
    /// For an image whose depth is wanted after its passes, as a rule (results that are kept of command lists).
    pub fn always_store_depth(&mut self, image: vk::Image) {
        for pass in self.unfinished_on(image) {
            pass.depth_read = true;
        }
        if self.depth_store.always_store(image) {
            log::info!(
                target: "Render.Vulkan",
                "Depth of an image is wanted by the results kept of command lists: its passes store it from here on"
            );
        }
    }
    fn unfinished_on(&mut self, depth: vk::Image) -> impl Iterator<Item = &mut OpenPass> {
        let suspended = self.suspended.as_mut().map(|suspended| &mut suspended.pass);
        let passes = self.open.iter_mut().chain(suspended);
        passes.filter(move |pass| pass.depth.is_some_and(|of_pass| of_pass.image == depth))
    }
    pub fn defers_clears(&self) -> bool {
        self.defers_clears
    }

    /// How long the GPU took for the passes that were finished since the last call.
    pub fn take_pass_times(&self) -> Vec<PassSum> {
        self.meter.take()
    }
    /// See [`GpuPassMeter::count_fragments`].
    pub fn count_fragments(&self, on: bool) {
        self.meter.count_fragments(on);
    }
    /// Of the pass that is open, for its times: see [`PassTarget::depth_first`].
    pub fn note_depth_first(&mut self, mode: u32) {
        if let Some(open) = &mut self.open {
            open.target.depth_first |= mode;
        }
    }

    /// The open pass goes on with another draw.
    fn go_on(&mut self, reads: Option<ImageList>, tests: Option<vk::Rect2D>) {
        self.draws_since_flush += 1;
        let Some(open) = &mut self.open else { return };
        open.draws += 1;
        open.reads = open.reads.and_then(|all| all.with(&reads?));
        if let Some(drawn_to) = tests {
            self.depth_tested(&drawn_to);
        }
    }
    /// What the pass loaded there although it had been left unstored is read now.
    fn depth_tested(&mut self, drawn_to: &vk::Rect2D) {
        if let Some(open) = &mut self.open
            && let Some(depth) = open.depth
            && open.loaded_dropped
        {
            let area = &open.begin.area;
            open.loaded_dropped = self.depth_store.note_tested(depth.image, area, drawn_to, self.passes_begun);
        }
    }
}
/// On `Gfx`, because the end of a pass records the held draws first.
impl Gfx {
    /// Begins a pass on `target`, unless the one that is open can go on. The draw that follows is confined to `area`. If
    /// it overwrites all the colour, or all of depth and stencil, in there, a pass that begins here does not load those.
    pub fn begin_pass(
        &mut self,
        target: &Framebuffer,
        area: Rect<u32>,
        overwrites_colour: bool,
        overwrites_depth: bool,
    ) {
        let reads = self.passes.next_reads.take();
        let drawn_to = vk::Rect2D {
            offset: vk::Offset2D { x: area.left as i32, y: area.bottom as i32 },
            extent: vk::Extent2D { width: area.width(), height: area.height() },
        };
        let tests = take(&mut self.passes.next_tests_depth).then_some(drawn_to);
        let attached = target.images;
        let may_sample = |images: &[vk::Image]| reads.is_none_or(|reads| shares(&reads, images));

        if let Some(Suspended { pass, .. }) = &mut self.passes.suspended
            && may_sample(&pass.images)
        {
            // The pass that takes this draw may load what that one leaves, its depth as well.
            pass.depth_read |= shares(&attached, &pass.images);
            self.release_suspended(match reads {
                Some(_) => "a draw samples what it draws to",
                None => "a draw does not say what it samples",
            });
        }

        // Games draw into one part of a target and then into another: a quad that clears a few pixels more than the
        // scene after it covers, for one. Each draw is confined by its scissor, so the open pass goes on as long as its
        // area holds the draw. Ending it has the GPU store everything and load it again. When it does have to end for a
        // wider area, the new one takes the old area along, for the draws that go back to it.
        let mut area = drawn_to;
        if let Some(open) = &mut self.passes.open
            && open.begin.framebuffer == target.handle
        {
            area = union(&open.begin.area, &drawn_to);
            if area == open.begin.area {
                // Whatever it loaded when it began, this is the pass to go on with.
                if !self.passes.deferred.is_empty() && Experiment::PassLog.on() {
                    let (framebuffer, waiting) = (target.handle, self.passes.deferred.len());
                    pass_log(format_args!(
                        "a draw goes on in the open pass {framebuffer:?} with {waiting} clears waiting"
                    ));
                }
                return self.passes.go_on(reads, tests);
            }
            // What it leaves is loaded again.
            open.goes_on = true;
        }

        let cleared = self.take_clears(target, &mut area);

        if let Some(Suspended { pass, .. }) = &self.passes.suspended {
            if pass.begin.framebuffer == target.handle
                && cleared.iter().all(Option::is_none)
                && contains(&pass.begin.area, &drawn_to)
            {
                // The game is back at the pass that was put aside: the open one ends, and that one goes on.
                self.end_open_pass();
                if let Some(key) = self.resume_pass() {
                    self.passes.suspend.note_went_on(key, true, self.passes.passes_begun);
                    return self.passes.go_on(reads, tests);
                }
            } else if shares(&attached, &pass.images) || pass.reads.is_none_or(|reads| shares(&attached, &reads)) {
                // What it leaves is drawn over or loaded, its depth as well.
                self.end_open_pass();
                if let Some(Suspended { pass, .. }) = &mut self.passes.suspended {
                    pass.depth_read = true;
                    self.release_suspended("a pass begins on what it draws to or sampled");
                }
            }
        }

        if let Some(open) = &mut self.passes.open {
            let leaves = open.key != 0 && open.begin.framebuffer != target.handle;
            if leaves {
                self.passes.suspend.note_left(open.key, self.passes.passes_begun);
            }
            if let Some(depth) = open.depth {
                if attached[1] == depth.image && cleared[1].is_none() && !(overwrites_depth && area == drawn_to) {
                    // The pass that begins here loads the depth this one leaves.
                    open.goes_on = true;
                }
                if leaves && may_sample(&open.images) {
                    // The draw that ends the pass samples what it drew, or does not say: a copy of the picture taken
                    // while the game is still at work on it, for what is seen through it (water, hot air). What it draws
                    // after that may be tested against the depth this pass leaves, whatever the frames before did:
                    // Monster Hunter 4 Ultimate takes the copy every frame and draws something through it now and then.
                    open.goes_on = true;
                    open.ends_because = Some("a draw into another target that samples what it drew");
                }
            }
            let unrelated = leaves
                && !may_sample(&open.images)
                && !shares(&attached, &open.images)
                && open.reads.is_some_and(|reads| !shares(&attached, &reads));
            self.leave_pass(unrelated, None);
        }

        let mut pass = self.pass_on(target, drawn_to, area, cleared, [overwrites_colour, overwrites_depth]);
        pass.reads = reads;
        self.mark_before_clear(&pass, &cleared);
        self.begin_open_pass(pass);
        if let Some(open) = &mut self.passes.open
            && attached[1] != vk::Image::null()
        {
            open.depth_addr = self.passes.coming_depth;
        }
        if let Some(drawn_to) = tests {
            self.passes.depth_tested(&drawn_to);
        }
    }

    /// Clears that waited, as what a pass on `target` begins with. It can if they are all for its attachments and have one
    /// area that holds the draw. The pass then takes that area. Otherwise they are carried out.
    fn take_clears(&mut self, target: &Framebuffer, area: &mut vk::Rect2D) -> [Option<vk::ClearValue>; 2] {
        let mut cleared = [None; 2];
        let Some(first) = self.passes.deferred.first() else { return cleared };
        let cleared_area = first.area;
        let (right, top) = policy::ends(&cleared_area);
        let usable = target.pass.samples == 1
            && target.params.colour_level == 0
            && !target.params.shadow_rendering
            && contains(&cleared_area, area)
            && right <= target.width.into()
            && top <= target.height.into()
            && self
                .passes
                .deferred
                .iter()
                .all(|clear| clear.area == cleared_area && target.images.contains(&clear.image));
        if !usable {
            if Experiment::PassLog.on() {
                for clear in &self.passes.deferred {
                    pass_log(format_args!(
                        "a clear of image {:?} ({:?}) is not the pass's: {:?} images {:?}, area {area:?}",
                        clear.image, clear.area, target.handle, target.images
                    ));
                }
            }
            self.carry_out_clears();
            return cleared;
        }
        // On a GPU whose tiled passes can lose the clear they begin with, it is also carried out here, before the pass:
        // what the pass then fails to write holds the cleared values already, and its tiles still begin from them and are
        // not loaded.
        let also_first = self.device.features.loses_tile_clears;
        for clear in take(&mut self.passes.deferred) {
            cleared[(clear.image != target.images[0]) as usize] = Some(clear.value);
            if also_first {
                (clear.carry_out)(self);
            }
        }
        *area = cleared_area;
        cleared
    }

    /// Decides what the pass loads and stores.
    ///
    /// Loading is a copy of every pixel from memory into the GPU's tile buffer, which is for nothing if the first draw
    /// overwrites them all. That is how games clear a buffer and how they run a full-screen effect.
    fn pass_on(
        &mut self,
        target: &Framebuffer,
        drawn_to: vk::Rect2D,
        area: vk::Rect2D,
        cleared: [Option<vk::ClearValue>; 2],
        overwrites: [bool; 2],
    ) -> OpenPass {
        use vk::AttachmentLoadOp as Load;
        let surfaces = (target.params.colour.0 as u64) << 32 | target.params.depth.0 as u64 | 1 << 63;
        let mut key = target.pass;
        let formats = [key.colour, key.depth];
        let one_sample = key.samples == 1;
        let has = |index: usize| formats[index] != PixelFormat::Invalid;
        let mut depth = None;
        let mut loaded_dropped = false;
        if one_sample {
            let never_load = Experiment::NoAttachmentLoads.on();
            let load = |index: usize| match cleared[index] {
                _ if !has(index) => Load::LOAD,
                Some(_) => Load::CLEAR,
                None if overwrites[index] && area == drawn_to || never_load => Load::DONT_CARE,
                None => Load::LOAD,
            };
            key.colour_load = load(0);
            key.depth_load = load(1);
            key.store_depth = !Experiment::NoDepthStores.on() || !has(1);
            let now = self.passes.passes_begun;
            if has(0) && key.colour_load == Load::LOAD {
                // Had the pass on this target that was left a moment ago been put aside, it would go on here.
                self.passes.suspend.note_loads(surfaces, now);
            }
            if key != target.pass {
                frame_state::line(|| {
                    format!("  vk renderpass colour {:?} depth {:?}", key.colour_load, key.depth_load)
                });
            }
            let image = target.images[1];
            if has(1) && key.store_depth && image != vk::Image::null() {
                // Whether this pass's depth is likely to be read.
                let begins = self.passes.depth_store.begin_pass(image, &area, key.depth_load == Load::LOAD, now);
                loaded_dropped = begins.loads_dropped;
                let without_store =
                    begins.may_omit_store.then(|| self.passes.get(&PassKey { store_depth: false, ..key }));
                depth = Some(FollowedDepth { image, area: begins.area, without_store });
            }
        }

        // Clear values go by attachment, and colour is the first one if there is colour.
        let mut clears = [vk::ClearValue::default(); 2];
        let present = (0..2).filter(|index| has(*index));
        for (value, index) in clears.iter_mut().zip(present) {
            *value = cleared[index].unwrap_or_default();
        }
        let begin = PassBegin {
            framebuffer: target.handle,
            pass: self.passes.get(&key),
            area,
            clears,
            clear_count: if cleared.iter().any(Option::is_some) { 2 } else { 0 },
        };
        let shadow_rendering = target.params.shadow_rendering;
        let mut pass = OpenPass::new(begin);
        pass.key = surfaces;
        pass.images = target.images;
        pass.aspects = [vk::ImageAspectFlags::COLOR, self.device.format(key.depth).aspect];
        pass.shadow_rendering = shadow_rendering;
        pass.several_samples = !one_sample;
        pass.suspendable = one_sample && !shadow_rendering;
        pass.depth = depth;
        pass.loaded_dropped = loaded_dropped;
        pass.target.color = key.colour as u32;
        pass.target.depth = key.depth as u32;
        pass.target.loads = (key.colour_load == Load::LOAD) as u32
            | ((key.depth_load == Load::LOAD) as u32) << 1
            | (key.store_depth as u32) << 2;
        pass
    }

    /// Checking aids, see [`Experiment::MarkColourBeforePassClear`]: shows where a pass's own clears are not carried out.
    fn mark_before_clear(&mut self, pass: &OpenPass, cleared: &[Option<vk::ClearValue>; 2]) {
        let marks = [Experiment::MarkColourBeforePassClear, Experiment::MarkDepthBeforePassClear];
        if pass.begin.clear_count == 0 || self.scheduler.is_holding() || !marks.iter().any(|mark| mark.on()) {
            return;
        }
        for (index, mark) in marks.iter().enumerate() {
            let (image, aspect) = (pass.images[index], pass.aspects[index]);
            if !mark.on() || cleared[index].is_none() || image == vk::Image::null() {
                continue;
            }
            self.scheduler.record(move |device, commands| {
                let range = [vk::ImageSubresourceRange {
                    aspect_mask: aspect,
                    level_count: 1,
                    layer_count: 1,
                    ..Default::default()
                }];
                // SAFETY: the image is an attachment of the pass that follows, and no pass is open.
                unsafe {
                    if index == 0 {
                        let magenta = vk::ClearColorValue { float32: [1.0, 0.0, 1.0, 1.0] };
                        device.cmd_clear_color_image(commands, image, vk::ImageLayout::GENERAL, &magenta, &range);
                    } else {
                        let nearest = vk::ClearDepthStencilValue::default();
                        device.cmd_clear_depth_stencil_image(
                            commands,
                            image,
                            vk::ImageLayout::GENERAL,
                            &nearest,
                            &range,
                        );
                    }
                }
            });
        }
    }

    /// For what is not a draw of the game. Goes on with the open pass if it is the same one, unless it clears.
    pub fn begin_raw_pass(&mut self, begin: &PassBegin) {
        if let Some(PassBegin { framebuffer, pass, area, clear_count: 0, .. }) =
            self.passes.open.as_ref().map(|open| open.begin)
            && (framebuffer, pass, area, 0) == (begin.framebuffer, begin.pass, begin.area, begin.clear_count)
        {
            let reads = self.passes.open.as_ref().and_then(|open| open.reads);
            return self.passes.go_on(reads, None);
        }
        self.end_pass();
        self.begin_open_pass(OpenPass::new(*begin));
    }

    /// Begins a pass while none is open. `pass` says in `suspendable` and `reads` what it would be if it can be held.
    fn begin_open_pass(&mut self, mut pass: OpenPass) {
        self.time_gpu_work(|| "what came before this render pass".into());
        let begin = pass.begin;
        frame_state::line(|| {
            let PassBegin { framebuffer, area, clear_count, .. } = begin;
            format!("vk renderpass begin {framebuffer:?} area {area:?} clear={}", clear_count != 0)
        });
        self.passes.passes_begun += 1;
        if Experiment::PassLog.on() {
            pass_log(format_args!(
                "pass begins {:?} images {:?} area {:?} clears={} loads={}",
                begin.framebuffer,
                pass.images,
                begin.area,
                begin.clear_count != 0,
                pass.target.loads
            ));
        }
        let may_leave_depth = pass.depth.is_some_and(|depth| depth.without_store.is_some());
        if self.passes.suspended.as_ref().is_some_and(|suspended| suspended.for_depth)
            && (may_leave_depth
                || pass.suspendable && self.passes.suspend.comes_back_to(pass.key, self.passes.passes_begun))
        {
            self.release_suspended("a pass begins that is to be held itself");
        }
        // The commands of a pass of draws are held back: how it begins is recorded as it ends, when more is known of what
        // follows, for a pass whose depth may be left unstored; and it can be put aside. Not while another one is: its
        // commands are what is held then.
        let can_hold = !self.scheduler.is_holding() && !self.scheduler.has_held();
        pass.suspendable &= can_hold;
        pass.held = can_hold && (may_leave_depth || pass.suspendable);
        pass.reads = pass.reads.filter(|_| pass.suspendable);
        if pass.held {
            frame_state::line(|| {
                let why = if may_leave_depth { ": its depth may be left unstored" } else { "" };
                format!("  vk the pass is held back until it ends{why}")
            });
            self.scheduler.begin_holding();
        } else {
            self.record_begin(begin);
        }
        self.passes.open = Some(pass);
    }
    fn record_begin(&mut self, begin: PassBegin) {
        let meter = self.passes.meter.clone();
        #[cfg(test)]
        let recorded = self.passes.recorded.clone();
        self.scheduler.record(move |device, commands| {
            #[cfg(test)]
            recorded.lock().push(tests::Recorded::Begin(begin));
            meter.begin(commands);
            let info = vk::RenderPassBeginInfo::default()
                .render_pass(begin.pass)
                .framebuffer(begin.framebuffer)
                .render_area(begin.area)
                .clear_values(&begin.clears[..begin.clear_count as usize]);
            // SAFETY: passes and framebuffers live until the GPU is done, and no other pass is open.
            unsafe { device.cmd_begin_render_pass(commands, &info, vk::SubpassContents::INLINE) };
        });
    }

    /// Ends the pass that is open and the one that was put aside, and carries out the clears that wait. Everything that
    /// records commands of its own calls this first, and so does a submission.
    pub fn end_pass(&mut self) {
        // While a draw is getting ready, this is for something it needs before it can begin (a texture brought up, a copy
        // made): the draw comes next, and the pass it begins or goes on with loads the depth its target has. What is ended
        // here with that depth buffer stores it.
        let for_draw = self.passes.coming_depth != NO_ADDRESS && !self.passes.coming_overwrites_depth;
        self.passes.ends_for_coming_draw = for_draw;
        if let Some(open) = &mut self.passes.open {
            open.ends_because = Some(match for_draw {
                true => "something a draw needed before it began",
                false => "something that is not a draw",
            });
        }
        self.release_suspended(match for_draw {
            true => "something a draw needed before it began is recorded",
            false => "something else is recorded",
        });
        self.end_open_pass();
        self.passes.ends_for_coming_draw = false;
        self.carry_out_clears();
        self.passes.suspend.note_other_work();
    }

    /// Puts the open pass aside if what comes is `unrelated` to it and it is likely to pay, or ends it.
    fn leave_pass(&mut self, unrelated: bool, why: Option<&'static str>) {
        let passes = &mut self.passes;
        let Some(open) = &mut passes.open else { return };
        let comes_back = passes.suspend.comes_back_to(open.key, passes.passes_begun);
        // Also one whose depth may be left unstored: whether it is, is then still open when the game comes back to it or
        // begins a pass on what it draws to.
        let for_depth = open.may_leave_depth() && !open.goes_on;
        if unrelated && open.suspendable && passes.suspended.is_none() && (comes_back || for_depth) {
            self.suspend_pass(!comes_back);
        } else {
            open.ends_because = why.or(open.ends_because);
            self.end_open_pass();
        }
    }
    fn suspend_pass(&mut self, for_depth: bool) {
        self.record_held_draws();
        let Some(mut pass) = self.passes.open.take() else { return };
        frame_state::line(|| "vk renderpass put aside: what follows has nothing to do with it".into());
        self.scheduler.pause_holding();
        pass.goes_on = false;
        self.passes.suspended = Some(Suspended { pass, for_depth });
    }
    /// With no pass open. Gives the key of the pass that goes on.
    fn resume_pass(&mut self) -> Option<u64> {
        // It is gone if the end of the pass before it submitted.
        let pass = self.passes.suspended.take()?.pass;
        assert!(self.passes.open.is_none(), "a pass is open");
        frame_state::line(|| "vk renderpass that was put aside goes on".into());
        self.scheduler.resume_holding();
        let key = pass.key;
        self.passes.open = Some(pass);
        Some(key)
    }
    /// Ends the pass that is open and then the one that was put aside, in this order in the command buffer.
    fn release_suspended(&mut self, why: &'static str) {
        if self.passes.suspended.is_none() {
            return;
        }
        self.end_open_pass();
        let Some(key) = self.resume_pass() else { return };
        self.passes.suspend.note_went_on(key, false, self.passes.passes_begun);
        frame_state::line(|| format!("vk renderpass that was put aside is ended: {why}"));
        if let Some(open) = &mut self.passes.open {
            open.ends_because = Some(why);
        }
        self.end_open_pass();
    }

    /// Draws of the open pass that were held back so that their depth comes first go into it now.
    fn record_held_draws(&mut self) {
        if !self.depth_first.is_empty() {
            self.flush_held_draws();
        }
    }
    fn end_open_pass(&mut self) {
        if self.passes.open.is_none() {
            return;
        }
        self.record_held_draws();
        let Some(mut pass) = self.passes.open.take() else { return };

        // One that was held back says only now whether its depth is stored: not if this is the end of what is drawn
        // there, as far as can be told.
        let may_leave_depth = pass.may_leave_depth();
        let draw_loads_it = self.passes.ends_for_coming_draw
            && pass.depth_addr != NO_ADDRESS
            && pass.depth_addr == self.passes.coming_depth;
        let stores_depth =
            !may_leave_depth || self.passes.draw_goes_on || draw_loads_it || pass.goes_on || pass.depth_read;
        if !stores_depth {
            pass.target.loads &= !4;
        }
        frame_state::line(|| {
            let how = match (may_leave_depth, stores_depth) {
                (false, _) => "",
                (true, true) => " (held back; its depth is stored)",
                (true, false) => " (held back; its depth is not stored)",
            };
            format!("vk renderpass end{how}")
        });
        if Experiment::PassLog.on() {
            let held = if pass.held { ", was held back" } else { "" };
            let depth = if stores_depth { "" } else { ", depth not stored" };
            let framebuffer = pass.begin.framebuffer;
            pass_log(format_args!("pass ends {framebuffer:?} after {} draws{held}{depth}", pass.draws));
        }
        self.record_end(&pass);

        if pass.held {
            // Its beginning, and then all of it.
            self.scheduler.pause_holding();
            let mut begin = pass.begin;
            if !stores_depth && let Some(without_store) = pass.depth.and_then(|depth| depth.without_store) {
                begin.pass = without_store;
            }
            self.record_begin(begin);
            self.scheduler.release_held();
        }
        if let Some(depth) = pass.depth {
            // A pass that loaded depth nobody had stored leaves that, for all that is known.
            let stored = stores_depth && !pass.loaded_dropped;
            let ended_by = pass.ends_because.unwrap_or("a pass on another target");
            let (area, now) = (&pass.begin.area, self.passes.passes_begun);
            self.passes.depth_store.end_pass(depth.image, depth.area, area, stored, ended_by, now);
        }
        self.time_gpu_work(|| "render pass".into());

        // The Mali guide recommends a flush at the end of each larger pass, and tests have shown that it does a lot for
        // speed.
        if self.passes.draws_since_flush > MIN_DRAWS_TO_FLUSH && self.device.features.should_flush {
            // Counted anew before the flush, which ends what is put aside, through here.
            self.passes.draws_since_flush = 0;
            self.flush(None, None);
        }
    }
    fn record_end(&mut self, pass: &OpenPass) {
        let &OpenPass { images, aspects, shadow_rendering, several_samples, target, draws, .. } = pass;
        let meter = self.passes.meter.clone();
        #[cfg(test)]
        let recorded = self.passes.recorded.clone();
        self.scheduler.record(move |device, commands| {
            use vk::{AccessFlags as Access, PipelineStageFlags as Stages};
            #[cfg(test)]
            recorded.lock().push(tests::Recorded::End(target, draws));
            // SAFETY: the pass was begun in this command buffer.
            unsafe { device.cmd_end_render_pass(commands) };
            meter.end(commands, &target, draws);

            let read = Access::SHADER_READ | Access::TRANSFER_READ;
            let mut stages = Stages::empty();
            let mut barriers = [vk::ImageMemoryBarrier::default(); 2];
            let mut count = 0;
            for (image, aspect) in images.into_iter().zip(aspects) {
                if image == vk::Image::null() {
                    continue;
                }
                let (stage, written) = match (aspect.contains(vk::ImageAspectFlags::COLOR), shadow_rendering) {
                    (true, true) => (Stages::FRAGMENT_SHADER, Access::SHADER_WRITE),
                    (true, false) => (Stages::COLOR_ATTACHMENT_OUTPUT, Access::COLOR_ATTACHMENT_WRITE),
                    (false, _) => (
                        Stages::EARLY_FRAGMENT_TESTS | Stages::LATE_FRAGMENT_TESTS,
                        Access::DEPTH_STENCIL_ATTACHMENT_WRITE,
                    ),
                };
                stages |= stage;
                barriers[count] = vk::ImageMemoryBarrier::default()
                    .src_access_mask(written)
                    .dst_access_mask(read)
                    .old_layout(vk::ImageLayout::GENERAL)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(image)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: aspect,
                        level_count: 1,
                        layer_count: vk::REMAINING_ARRAY_LAYERS,
                        ..Default::default()
                    });
                count += 1;
            }
            if count == 0 {
                return;
            }
            // `Framebuffer` does not name the images with several samples, so all memory stands for them. Depth is
            // resolved as colour is, in the stage of colour output.
            let written = Access::COLOR_ATTACHMENT_WRITE | Access::DEPTH_STENCIL_ATTACHMENT_WRITE;
            let everything = [vk::MemoryBarrier::default().src_access_mask(written).dst_access_mask(read)];
            if several_samples {
                stages |= Stages::COLOR_ATTACHMENT_OUTPUT;
            }
            // SAFETY: images live until the GPU is done.
            unsafe {
                device.cmd_pipeline_barrier(
                    commands,
                    stages,
                    Stages::FRAGMENT_SHADER | Stages::TRANSFER,
                    vk::DependencyFlags::BY_REGION,
                    &everything[..several_samples as usize],
                    &[],
                    &barriers[..count],
                );
            }
        });
    }

    /// Holds a clear back, for a pass on its image to begin with. Only while clears are deferred.
    pub fn defer_clear(&mut self, clear: DeferredClear) {
        let image = clear.image;
        if let Some(Suspended { pass, .. }) = &self.passes.suspended
            && (pass.images.contains(&image) || pass.reads.is_none_or(|reads| reads.contains(&image)))
        {
            self.release_suspended("a clear of what it draws to or sampled");
        }
        // The open pass is put aside for a clear of something else as for a draw into something else: the clear is what a
        // pass on its image begins with, or recorded ahead of this one.
        if let Some(open) = &self.passes.open {
            let leaves = open.key != 0 && !open.images.contains(&image);
            if leaves {
                self.passes.suspend.note_left(open.key, self.passes.passes_begun);
            }
            let unrelated = leaves && open.reads.is_some_and(|reads| !reads.contains(&image));
            self.leave_pass(unrelated, Some("a clear"));
        }
        if Experiment::PassLog.on() {
            pass_log(format_args!("a clear of image {image:?} ({:?}) waits for a pass", clear.area));
        }
        if self.passes.deferred.len() == 2 || self.passes.deferred.iter().any(|held| held.image == image) {
            self.carry_out_clears();
        }
        self.passes.deferred.push(clear);
    }
    /// While a draw gets its target ready. Turning it off carries out what no pass took.
    pub fn set_clear_deferral(&mut self, on: bool) {
        self.passes.defers_clears = on;
        if !on {
            self.passes.note_draw_coming(false, NO_ADDRESS, false, false);
            self.carry_out_clears();
        }
    }
    fn carry_out_clears(&mut self) {
        for clear in take(&mut self.passes.deferred) {
            // As one that a pass begins with, it overwrites what passes left of depth. Without this, depth that was not
            // stored counts as loaded by the next pass.
            self.passes.depth_store.note_cleared(clear.image, &clear.area);
            if Experiment::PassLog.on() {
                let open = if self.passes.open.is_some() { " WITH A PASS OPEN" } else { "" };
                pass_log(format_args!("a clear of image {:?} is carried out on its own{open}", clear.image));
            }
            (clear.carry_out)(self);
        }
    }

    /// What the open pass has drawn so far is there for a draw that reads its colour as an input. Right before each such
    /// draw, in a pass with [`PassKey::colour_input`].
    pub fn color_input_barrier(&mut self) {
        let Some(image) =
            self.passes.open.as_ref().map(|open| open.images[0]).filter(|image| *image != vk::Image::null())
        else {
            return;
        };
        self.scheduler.record(move |device, commands| {
            // As the dependency of the subpass on itself has it.
            let barrier = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                .dst_access_mask(vk::AccessFlags::INPUT_ATTACHMENT_READ)
                .old_layout(vk::ImageLayout::GENERAL)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    level_count: 1,
                    layer_count: 1,
                    ..Default::default()
                });
            // SAFETY: the image is an attachment of the open pass.
            unsafe {
                device.cmd_pipeline_barrier(
                    commands,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                    vk::DependencyFlags::BY_REGION,
                    &[],
                    &[],
                    &[barrier],
                );
            }
        });
    }

    /// Before all surfaces are dropped, when a state is loaded: what was learned of their images is wrong afterwards.
    pub fn reset_passes(&mut self) {
        self.set_clear_deferral(false);
        self.end_pass();
        self.passes.depth_store.reset();
        self.passes.suspend.reset();
    }
}

fn pass_log(text: std::fmt::Arguments<'_>) {
    log::info!(target: "Render.Vulkan", "PassLog: {text}");
}
