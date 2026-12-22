// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-render-pass`: the policies alone, and the passes on the GPU of this computer.

use super::policy::BeginsOnDepth;
use super::*;
use crate::device::{Buffer, Image};
use crate::scheduler::tests::{assert_no_misuse, device};
use cal3ds_common::host::SlotId;
use cal3ds_common::math::ResolutionScale;
use cal3ds_video::surface::FramebufferParams;
use vk::Handle;

const fn rect(x: i32, y: i32, width: u32, height: u32) -> vk::Rect2D {
    vk::Rect2D { offset: vk::Offset2D { x, y }, extent: vk::Extent2D { width, height } }
}

// The two cases of `renderer_policies.cpp`.

#[test]
fn depth_nobody_reads_is_not_stored() {
    let mut policy = DepthStorePolicy::default();
    let image = vk::Image::from_raw(0xDEAD_BEEF);
    let (full, top, bottom) = (rect(0, 0, 240, 400), rect(0, 0, 240, 200), rect(0, 200, 240, 200));
    let mut now = 1;
    let mut pass = |policy: &mut DepthStorePolicy, image, loads, stored: Option<bool>| {
        let begins = policy.begin_pass(image, &full, loads, now);
        now += 1;
        if let Some(stored) = stored {
            policy.end_pass(image, begins.area, &full, stored, "next", now);
        }
        begins
    };
    for _ in 0..DepthStorePolicy::UNREAD_TO_TRUST {
        let begins = pass(&mut policy, image, false, Some(true));
        assert_eq!(begins, BeginsOnDepth { area: Some(0), may_omit_store: false, loads_dropped: false });
    }
    assert!(pass(&mut policy, image, false, Some(false)).may_omit_store);
    assert!(policy.has_left_unstored(image, Some(&full)));

    // A clear of a part leaves the rest.
    policy.note_cleared(image, &top);
    assert!(!policy.has_left_unstored(image, Some(&top)));
    assert!(policy.has_left_unstored(image, Some(&bottom)));

    // Loaded is not read yet, tested against is.
    assert!(pass(&mut policy, image, true, None).loads_dropped);
    assert_eq!(policy.misses(image), 0);
    assert!(!policy.note_tested(image, &full, &bottom, 63));
    assert_eq!(policy.misses(image), 1);
    assert!(!policy.has_left_unstored(image, None));
    for _ in 0..=DepthStorePolicy::UNREAD_TO_TRUST {
        assert!(!pass(&mut policy, image, false, Some(true)).may_omit_store);
    }

    // Tried again after a while, and given up the second time.
    let later = 64 + DepthStorePolicy::PASSES_AFTER_MISS;
    assert!(!policy.begin_pass(image, &full, false, later - 2).may_omit_store);
    let begins = policy.begin_pass(image, &full, false, later);
    assert!(begins.may_omit_store);
    policy.end_pass(image, begins.area, &full, false, "end", later);
    policy.note_read(image, Some(&full), Some("blit"), later);
    assert_eq!(policy.misses(image), 2);
    for _ in 0..=DepthStorePolicy::UNREAD_TO_TRUST {
        policy.end_pass(image, Some(0), &full, true, "next", later * 9);
        assert!(!policy.begin_pass(image, &full, false, later * 9).may_omit_store);
    }

    let kept = vk::Image::from_raw(0xCAFE_BABE);
    assert!(policy.always_store(kept));
    assert!(!policy.always_store(kept));
    for _ in 0..=DepthStorePolicy::UNREAD_TO_TRUST {
        assert!(!pass(&mut policy, kept, false, Some(true)).may_omit_store);
    }
}

#[test]
fn targets_the_game_comes_back_to() {
    let mut policy = PassSuspendPolicy::default();
    const TARGET: u64 = 0x1_0002;
    assert!(!policy.comes_back_to(TARGET, 10));
    // With something that is not a draw in between it does not count.
    policy.note_left(TARGET, 10);
    policy.note_other_work();
    policy.note_loads(TARGET, 15);
    assert!(!policy.comes_back_to(TARGET, 15));
    // Nor after too long.
    policy.note_left(TARGET, 16);
    policy.note_loads(TARGET, 17 + PassSuspendPolicy::COMES_BACK_WITHIN);
    assert!(!policy.comes_back_to(TARGET, 90));

    policy.note_left(TARGET, 100);
    policy.note_loads(TARGET, 110);
    assert!(policy.comes_back_to(TARGET, 110));
    assert!(policy.comes_back_to(TARGET, 110 + PassSuspendPolicy::COMES_BACK_FOR));
    assert!(!policy.comes_back_to(TARGET, 111 + PassSuspendPolicy::COMES_BACK_FOR));

    // Three times in vain.
    for (now, still) in [(115, true), (116, true), (117, false)] {
        policy.note_went_on(TARGET, false, now);
        assert_eq!(policy.comes_back_to(TARGET, now), still);
    }
    policy.note_left(TARGET, 130);
    policy.note_loads(TARGET, 135);
    assert!(!policy.comes_back_to(TARGET, 135));
    let later = 117 + PassSuspendPolicy::BLOCKED_FOR;
    policy.note_left(TARGET, later);
    policy.note_loads(TARGET, later + 5);
    assert!(policy.comes_back_to(TARGET, later + 5));

    // Sixteen others take its place.
    for other in 1..=16 {
        policy.note_left(other, later);
    }
    assert!(!policy.comes_back_to(TARGET, later + 5));
}

#[test]
fn rectangles_that_are_cut() {
    let cut = |by: vk::Rect2D| {
        let mut policy = DepthStorePolicy::default();
        let image = vk::Image::from_raw(1);
        policy.end_pass(image, None, &rect(10, 10, 20, 20), false, "", 0);
        policy.note_cleared(image, &by);
        // Which rows and columns are still followed.
        let left = |x, y, width, height| policy.has_left_unstored(image, Some(&rect(x, y, width, height)));
        [left(10, 10, 1, 20), left(29, 10, 1, 20), left(10, 10, 20, 1), left(10, 29, 20, 1)]
    };
    assert_eq!(cut(rect(0, 0, 100, 15)), [true, true, false, true]);
    assert_eq!(cut(rect(0, 25, 100, 15)), [true, true, true, false]);
    assert_eq!(cut(rect(0, 0, 15, 100)), [false, true, true, true]);
    assert_eq!(cut(rect(25, 10, 5, 20)), [true, false, true, true]);
    assert_eq!(cut(rect(15, 10, 5, 20)), [true; 4], "a hole");
    assert_eq!(cut(rect(0, 0, 20, 20)), [true; 4], "a corner");
    assert_eq!(cut(rect(10, 10, 20, 20)), [false; 4]);
}

// On the GPU.

pub(super) enum Recorded {
    Begin(PassBegin),
    End(PassTarget, u32),
    Note(String),
}

const SIDE: u32 = 64;
/// Colour, depth (0: none) and samples of the targets, as numbers of images.
const TARGETS: [(u32, u32, u8); 7] = [(1, 5, 1), (2, 5, 1), (3, 0, 1), (4, 6, 1), (0, 6, 1), (7, 8, 4), (SHADOW, 6, 1)];
const SHADOW: u32 = 9;
/// Only ever sampled.
const TEXTURE: u32 = 10;
const AREAS: [vk::Rect2D; 5] =
    [rect(0, 0, 64, 64), rect(0, 0, 64, 32), rect(0, 32, 64, 32), rect(16, 16, 16, 16), rect(8, 0, 40, 64)];

fn is_depth(image: u32) -> bool {
    [5, 6, 8, 21].contains(&image)
}
fn has_depth(target: usize) -> bool {
    TARGETS[target].1 != 0 && TARGETS[target].0 != SHADOW
}

struct Scene {
    gfx: Gfx,
    device: Arc<Device>,
    images: Vec<(u32, Image, vk::ImageView)>,
    targets: Vec<Framebuffer>,
    /// To clear or copy one image, by its number.
    alone: HashMap<u32, vk::Framebuffer>,
    recorded: Arc<Mutex<Vec<Recorded>>>,
    readback: Option<Buffer>,
}
impl Scene {
    fn new(loses_tile_clears: bool, should_flush: bool) -> Option<Self> {
        /// One device lives as long as the process. The driver of NVIDIA is unloaded with the last one while threads of
        /// its own still run, which now and then crashes a test that makes many devices.
        static KEEPS_THE_DRIVER: std::sync::LazyLock<Option<Arc<Device>>> = std::sync::LazyLock::new(device);
        KEEPS_THE_DRIVER.as_ref()?;
        let mut device = device()?;
        let features = &mut Arc::get_mut(&mut device).expect("nobody else has it").features;
        if !features.multisample {
            eprintln!("not tested, there is no multisampling here");
            return None;
        }
        (features.loses_tile_clears, features.should_flush) = (loses_tile_clears, should_flush);
        let mut gfx = Gfx::new(&device);
        let mut images = Vec::new();
        for number in [1, 2, 3, 4, 5, 6, 7, 8, SHADOW, TEXTURE, 20, 21] {
            use vk::ImageUsageFlags as Usage;
            let format = device.format(if is_depth(number) { PixelFormat::D24S8 } else { PixelFormat::Rgba8 });
            let usage = match (number, is_depth(number)) {
                (_, true) => Usage::DEPTH_STENCIL_ATTACHMENT,
                (SHADOW, _) => Usage::STORAGE,
                _ => Usage::COLOR_ATTACHMENT | Usage::INPUT_ATTACHMENT,
            };
            let samples = if number >= 20 { vk::SampleCountFlags::TYPE_4 } else { vk::SampleCountFlags::TYPE_1 };
            let info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(format.native)
                .extent(vk::Extent3D { width: SIDE, height: SIDE, depth: 1 })
                .mip_levels(1)
                .array_layers(1)
                .samples(samples)
                .usage(usage | Usage::TRANSFER_SRC | Usage::TRANSFER_DST);
            let image = device.create_image(&info).unwrap();
            let range = vk::ImageSubresourceRange {
                aspect_mask: format.aspect,
                level_count: 1,
                layer_count: 1,
                ..Default::default()
            };
            let view = vk::ImageViewCreateInfo::default()
                .image(image.handle)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(format.native)
                .subresource_range(range);
            // SAFETY: destroyed with the scene.
            let view = unsafe { device.raw.create_image_view(&view, None).unwrap() };
            let handle = image.handle;
            gfx.scheduler.record(move |device, commands| {
                let barrier = vk::ImageMemoryBarrier::default()
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .image(handle)
                    .subresource_range(range);
                let ready = vk::MemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE);
                let (top, transfer) = (vk::PipelineStageFlags::TOP_OF_PIPE, vk::PipelineStageFlags::TRANSFER);
                let all = vk::PipelineStageFlags::ALL_COMMANDS;
                let general = vk::ImageLayout::GENERAL;
                // SAFETY: as above.
                unsafe {
                    device.cmd_pipeline_barrier(commands, top, transfer, Default::default(), &[], &[], &[barrier]);
                    if range.aspect_mask.contains(vk::ImageAspectFlags::COLOR) {
                        device.cmd_clear_color_image(commands, handle, general, &Default::default(), &[range]);
                    } else {
                        device.cmd_clear_depth_stencil_image(commands, handle, general, &Default::default(), &[range]);
                    }
                    device.cmd_pipeline_barrier(commands, transfer, all, Default::default(), &[ready], &[], &[]);
                }
            });
            images.push((number, image, view));
        }
        let mut scene = Self {
            recorded: gfx.passes.recorded.clone(),
            gfx,
            device,
            images,
            targets: Vec::new(),
            alone: HashMap::new(),
            readback: None,
        };
        for (at, (colour, depth, samples)) in TARGETS.into_iter().enumerate() {
            let shadow_rendering = colour == SHADOW;
            let attached = [colour, if shadow_rendering { 0 } else { depth }];
            let format = |on, format| if on { format } else { PixelFormat::Invalid };
            let pass = PassKey::new(
                format(colour != 0 && !shadow_rendering, PixelFormat::Rgba8),
                format(attached[1] != 0, PixelFormat::D24S8),
                samples,
            );
            let mut views: Vec<_> = if shadow_rendering { vec![] } else { attached.to_vec() };
            if samples > 1 {
                views.extend([20, 21]);
            }
            let handle = scene.framebuffer(&pass, &views);
            scene.targets.push(Framebuffer {
                params: FramebufferParams {
                    colour: SlotId(colour),
                    depth: SlotId(depth),
                    colour_level: 0,
                    depth_level: 0,
                    shadow_rendering,
                    colour_swapped: false,
                    colour_input: false,
                    colour_slot: 0,
                    colour_generation: 0,
                    depth_generation: 0,
                },
                handle,
                pass,
                images: attached.map(|number| scene.image(number)),
                views: Default::default(),
                width: SIDE,
                height: SIDE,
                scale: ResolutionScale::default(),
            });
            assert_eq!(at + 1, scene.targets.len());
        }
        for number in 1..=8 {
            let framebuffer = scene.framebuffer(&alone(number), &[number]);
            scene.alone.insert(number, framebuffer);
        }
        Some(scene)
    }
    fn image(&self, number: u32) -> vk::Image {
        self.images.iter().find(|image| image.0 == number).map_or(vk::Image::null(), |image| image.1.handle)
    }
    fn framebuffer(&self, pass: &PassKey, numbers: &[u32]) -> vk::Framebuffer {
        let views: Vec<_> = numbers
            .iter()
            .filter_map(|number| self.images.iter().find(|image| image.0 == *number).map(|image| image.2))
            .collect();
        let info = vk::FramebufferCreateInfo::default()
            .render_pass(self.gfx.passes.get(pass))
            .attachments(&views)
            .width(SIDE)
            .height(SIDE)
            .layers(1);
        // SAFETY: destroyed with the scene.
        unsafe { self.device.raw.create_framebuffer(&info, None).unwrap() }
    }
    fn note(&mut self, text: String) {
        note(&mut self.gfx, &self.recorded, text);
    }
    fn begin(&mut self, target: usize, area: vk::Rect2D, overwrites: [bool; 2]) {
        let vk::Rect2D { offset, extent } = area;
        let (left, bottom) = (offset.x as u32, offset.y as u32);
        let area = Rect { left, bottom, right: left + extent.width, top: bottom + extent.height };
        self.gfx.begin_pass(&self.targets[target], area, overwrites[0], overwrites[1]);
    }
    /// What the worker has recorded, as text.
    fn log(&mut self) -> Vec<String> {
        self.gfx.scheduler.wait_worker();
        let names: HashMap<_, _> = self.gfx.passes.cache.made.lock().iter().map(|(key, pass)| (*pass, *key)).collect();
        let number = |handle| self.targets.iter().position(|target| target.handle == handle).unwrap();
        let name = |pass: vk::RenderPass| {
            let key = names[&pass];
            if key.samples > 1 {
                return "M".to_string();
            }
            let load = |op| match op {
                vk::AttachmentLoadOp::LOAD => 'L',
                vk::AttachmentLoadOp::CLEAR => 'C',
                _ => 'D',
            };
            let store = if key.store_depth { 'S' } else { '-' };
            [load(key.colour_load), load(key.depth_load), store].into_iter().collect()
        };
        let lines = take(&mut *self.recorded.lock());
        let text = |line| match line {
            Recorded::Note(text) => text,
            Recorded::End(target, draws) => format!("E{} n{draws} l{}", number(target.framebuffer), target.loads),
            Recorded::Begin(begin) => {
                let vk::Rect2D { offset, extent } = begin.area;
                let area = format!("{},{},{},{}", offset.x, offset.y, extent.width, extent.height);
                let mut text = format!("B{} {} {area}", number(begin.framebuffer), name(begin.pass));
                if begin.clear_count != 0 {
                    // SAFETY: the tests give clear values of four words.
                    let [first, second] = begin.clears.map(|value| unsafe { value.color.uint32[0] });
                    text += &format!(" c{first}:{second}");
                }
                text
            }
        };
        lines.into_iter().map(text).collect()
    }
}
fn note(gfx: &mut Gfx, recorded: &Arc<Mutex<Vec<Recorded>>>, text: String) {
    let recorded = recorded.clone();
    gfx.scheduler.record(move |_, _| recorded.lock().push(Recorded::Note(text)));
}
fn alone(number: u32) -> PassKey {
    let (rgba8, d24s8) = (PixelFormat::Rgba8, PixelFormat::D24S8);
    let (colour, depth) = if is_depth(number) { (PixelFormat::Invalid, d24s8) } else { (rgba8, PixelFormat::Invalid) };
    PassKey::new(colour, depth, 1)
}
impl Drop for Scene {
    fn drop(&mut self) {
        self.gfx.finish();
        let device = &self.device;
        // SAFETY: the GPU is done with all of it.
        unsafe {
            let framebuffers = self.targets.iter().map(|target| target.handle);
            for framebuffer in framebuffers.chain(self.alone.values().copied()) {
                device.raw.destroy_framebuffer(framebuffer, None);
            }
            for (_, image, view) in self.images.drain(..) {
                device.raw.destroy_image_view(view, None);
                device.destroy_image(image);
            }
        }
        if let Some(buffer) = self.readback.take() {
            device.destroy_buffer(buffer);
        }
    }
}

struct Rng(u64);
impl Rng {
    fn new(seed: u32) -> Self {
        Self(0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(seed as u64 + 1))
    }
    fn below(&mut self, count: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 33) % count as u64) as u32
    }
}

/// One step of the comparison with the C++.
#[derive(Clone, Copy)]
struct Step {
    kind: u32,
    target: usize,
    area: usize,
    reads: u32,
    overwrites: u32,
    tests: bool,
    work: u32,
    same: bool,
}
impl Step {
    fn random(rng: &mut Rng, others: bool) -> Self {
        let kind = rng.below(6);
        let kind = if others && kind <= 1 { 1 + rng.below(6) } else { 0 };
        let targets = if rng.below(4) != 0 { 4 } else { 7 };
        let target = rng.below(targets) as usize;
        let area = if rng.below(2) != 0 { 0 } else { rng.below(5) as usize };
        Self {
            kind,
            target,
            area,
            reads: rng.below(12),
            overwrites: rng.below(4),
            tests: rng.below(5) == 0,
            work: rng.below(16),
            same: rng.below(3) == 0,
        }
    }
}
struct Comparison {
    scene: Scene,
    count: u32,
    areas: [vk::Rect2D; 5],
    /// Target and area of the last draw.
    drawn: (usize, usize),
}
impl Comparison {
    fn defer(&mut self, number: u32, area: usize) {
        self.count += 1;
        let recorded = self.scene.recorded.clone();
        self.scene.gfx.defer_clear(DeferredClear {
            image: self.scene.image(number),
            area: self.areas[area],
            value: vk::ClearValue { color: vk::ClearColorValue { uint32: [self.count, 0, 0, 0] } },
            carry_out: Box::new(move |gfx| note(gfx, &recorded, format!("C{number}"))),
        });
    }
    fn end(&mut self) {
        self.scene.gfx.end_pass();
        self.scene.note("X".into());
    }
    fn run(&mut self, step: Step) {
        let Step { target, area, .. } = step;
        let one_of_two = self.scene.image(5 + target as u32 % 2);
        match step.kind {
            0 => self.draw(step),
            2 => {
                let within = (!step.same).then_some(self.areas[area]);
                self.scene.gfx.passes.note_depth_read(one_of_two, within);
            }
            3 => {
                // Often the pass that is open.
                let (target, area) = if step.same { (target, area) } else { self.drawn };
                let target = &self.scene.targets[target];
                let (framebuffer, pass) = (target.handle, self.scene.gfx.passes.get(&target.pass));
                let begin =
                    PassBegin { framebuffer, pass, area: self.areas[area], clears: Default::default(), clear_count: 0 };
                self.scene.gfx.begin_raw_pass(&begin);
                self.scene.note("R".into());
            }
            4 => self.flush(),
            5 => {
                let passes = &self.scene.gfx.passes;
                let first = passes.depth_left_unstored(self.scene.image(5), None);
                let second = passes.depth_left_unstored(self.scene.image(6), Some(self.areas[area]));
                self.scene.note(format!("U{}{}", first as u32, second as u32));
            }
            6 if area == 1 => self.scene.gfx.passes.always_store_depth(one_of_two),
            6 if area == 2 => self.scene.gfx.reset_passes(),
            _ => self.end(),
        }
    }
    fn flush(&mut self) {
        self.scene.gfx.flush(None, None);
    }
    fn draw(&mut self, step: Step) {
        self.drawn = (step.target, step.area);
        let (colour, depth, samples) = TARGETS[step.target];
        let (plain, depth_there) = (samples == 1 && colour != SHADOW, has_depth(step.target));
        let overwrites = [step.overwrites & 1 != 0, step.overwrites & 2 != 0];
        self.scene.gfx.set_clear_deferral(true);
        let addr = if depth_there { depth * 0x100 } else { 0 };
        self.scene.gfx.passes.note_draw_coming(step.same, PAddr(addr), overwrites[1], false);
        let area = if step.work >= 5 { 0 } else { step.area };
        match step.work {
            0 => self.end(),
            4 => self.defer(TEXTURE, area),
            work @ 1..=7 => {
                let which = if work > 4 { work - 4 } else { work };
                if which & 1 != 0 && plain && colour != 0 {
                    self.defer(colour, area);
                }
                if which & 2 != 0 && plain && depth != 0 {
                    self.defer(depth, area);
                }
            }
            _ => (),
        }
        let texture = self.scene.image(TEXTURE);
        match step.reads {
            11 => (),
            10 => self.scene.gfx.passes.note_draw_reads(&[texture; 13]),
            5..=9 => self.scene.gfx.passes.note_draw_reads(&[texture, vk::Image::null()]),
            image => self.scene.gfx.passes.note_draw_reads(&[self.scene.image(1 + image), texture]),
        }
        self.scene.gfx.passes.note_draw_tests_depth(depth_there && step.tests);
        self.scene.begin(step.target, self.areas[step.area], overwrites);
        self.scene.gfx.set_clear_deferral(false);
        self.count += 1;
        self.scene.note(format!("D{}", self.count));
    }
}

/// Lines and their FNV-1a, by seed: what the C++ `RenderManager` of azahar-rf records for the same steps, compiled against
/// a scheduler that only collects. Bit 0 of the seed: `loses_tile_clears`, bit 1: `should_flush`.
#[rustfmt::skip]
const OF_THE_CPP: [(usize, u64); 32] = [
    (4865, 0x6ecb922d182f084d), (3966, 0x2c74f8c632616394), (3899, 0x018ac5343a1cd86e),
    (3401, 0xffb59d526db1f095), (4585, 0x5da1b88550bd03a7), (4936, 0x964884954522c725),
    (5628, 0xafccdfcbcc2743a9), (4241, 0x41085ecafc0d635f), (3470, 0x732e9cccc9de1c8e),
    (4981, 0x3f977b270cc0f776), (4290, 0x42878c4ddfe230f2), (7649, 0x4a9b0ec291cad216),
    (3209, 0xeb5f45ec4809c56d), (4601, 0x20e1cd8aae1fb3d1), (5540, 0xf0e269d3ab9aa05a),
    (4414, 0x55d109c43c21a404), (5337, 0x6bd2bc921c90e8a6), (4859, 0x64f230d2913955cd),
    (2576, 0x3276bb5c4d5ff909), (8572, 0xbb55adf7ed510460), (3601, 0xc8d350a2602dd7fd),
    (3202, 0x82148ca2db0a4300), (3697, 0xad5ebf6c69f4fb66), (3938, 0xbe72560d519028f5),
    (4068, 0x54a5845b7e7eae21), (3285, 0xc1c453e119cb86e1), (3876, 0xb209ee6fd6a10e73),
    (5235, 0xad54a96e12a8870e), (4040, 0x5e2cd04b4957fc52), (5737, 0x4ae0232544b95f54),
    (5402, 0xc557c5878166e593), (4274, 0x815ee02bb0a4d6e8),
];

/// Scenes that repeat for as long as it takes to learn from them, with something else now and then.
#[test]
fn records_what_the_cpp_records() {
    for (seed, expected) in OF_THE_CPP.into_iter().enumerate() {
        let Some(scene) = Scene::new(seed & 1 != 0, seed & 2 != 0) else { return };
        let mut comparison = Comparison { scene, count: 0, areas: AREAS, drawn: (0, 0) };
        let first_tick = comparison.scene.gfx.scheduler.ticks().current();
        let mut rng = Rng::new(seed as u32);
        for area in &mut comparison.areas[1..] {
            let start = [rng.below(4), rng.below(4)];
            let size = start.map(|start| 16 * (1 + rng.below(4 - start)));
            *area = rect(start[0] as i32 * 16, start[1] as i32 * 16, size[0], size[1]);
        }
        for _ in 0..3 {
            let others = rng.below(2) != 0;
            let steps = 3 + rng.below(8);
            let steps: Vec<_> = (0..steps).map(|_| Step::random(&mut rng, others)).collect();
            for _ in 0..70 + rng.below(30) {
                for step in &steps {
                    let odd = rng.below(200) == 0;
                    comparison.run(if odd { Step::random(&mut rng, true) } else { *step });
                }
            }
        }
        comparison.flush();
        let mut lines = comparison.scene.log();
        lines.push(format!("T{}", comparison.scene.gfx.scheduler.ticks().current() - first_tick));
        if let Ok(folder) = std::env::var("RENDER_PASS_LOGS") {
            std::fs::write(format!("{folder}/{seed}.txt"), lines.join("\n") + "\n").unwrap();
        }
        let bytes = lines.iter().flat_map(|line| line.bytes().chain([b'\n']));
        let hash = bytes.fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ byte as u64).wrapping_mul(0x100_0000_01b3));
        assert_eq!((lines.len(), hash), expected, "seed {seed}");
    }
    assert_no_misuse();
}

/// What is in the images afterwards is what a list of rectangles gives, whatever was put aside, deferred or not stored.
/// The draws are clears inside of the pass, so there are no pipelines here.
#[test]
fn the_picture_is_right() {
    for seed in 0..8 {
        let Some(mut scene) = Scene::new(seed & 1 != 0, seed & 2 != 0) else { return };
        let size = (SIDE * SIDE * 4) as vk::DeviceSize;
        let info = vk::BufferCreateInfo::default().size(size).usage(vk::BufferUsageFlags::TRANSFER_DST);
        scene.readback = Some(scene.device.create_buffer(&info, true).unwrap());
        let mut rng = Rng::new(seed + 100);
        // By image: the value of each pixel, from 0 to 15.
        let mut model = vec![vec![0_u32; (SIDE * SIDE) as usize]; 9];
        fn fill(model: &mut [u32], area: vk::Rect2D, value: u32) {
            for y in area.offset.y as u32..area.offset.y as u32 + area.extent.height {
                let start = (y * SIDE) as usize + area.offset.x as usize;
                model[start..start + area.extent.width as usize].fill(value);
            }
        }
        for _ in 0..6 {
            // Target, area, what the draw covers of it, what it writes, what is cleared first.
            let steps: Vec<_> = (0..4 + rng.below(6))
                .map(|_| (rng.below(6) as usize, rng.below(5) as usize, rng.below(3), 1 + rng.below(3), rng.below(8)))
                .collect();
            for _ in 0..70 {
                for &(target, area, covers, writes, clears) in &steps {
                    let (colour, depth, samples) = TARGETS[target];
                    let area = AREAS[area];
                    let numbers = [colour, depth];
                    scene.gfx.set_clear_deferral(true);
                    scene.gfx.passes.note_draw_coming(false, PAddr(depth * 0x100), false, false);
                    for (index, number) in numbers.into_iter().enumerate() {
                        if clears & (1 << index) == 0 || clears >= 4 || number == 0 || samples > 1 {
                            continue;
                        }
                        let value = rng.below(16);
                        fill(&mut model[number as usize], AREAS[0], value);
                        defer_clear_of(&mut scene, number, AREAS[0], value);
                    }
                    let covered =
                        if covers == 0 { area } else { vk::Rect2D { extent: rect(0, 0, 8, 8).extent, ..area } };
                    let written = [0, 1].map(|index| writes & (1 << index) != 0 && numbers[index] != 0);
                    let overwrites = written.map(|written| written && covers == 0);
                    scene.gfx.passes.note_draw_reads(&[]);
                    scene.begin(target, area, overwrites);
                    scene.gfx.set_clear_deferral(false);
                    let mut attachments = Vec::new();
                    for index in 0..2 {
                        if written[index] {
                            let value = rng.below(16);
                            fill(&mut model[numbers[index] as usize], covered, value);
                            attachments.push(
                                vk::ClearAttachment::default()
                                    .aspect_mask([vk::ImageAspectFlags::COLOR, vk::ImageAspectFlags::DEPTH][index])
                                    .clear_value(value_of(numbers[index], value)),
                            );
                        }
                    }
                    if attachments.is_empty() {
                        continue;
                    }
                    scene.gfx.scheduler.record(move |device, commands| {
                        let covered = vk::ClearRect { rect: covered, base_array_layer: 0, layer_count: 1 };
                        // SAFETY: a pass is open that has these attachments.
                        unsafe { device.cmd_clear_attachments(commands, &attachments, &[covered]) };
                    });
                }
            }
            for number in 1..=8 {
                let image = scene.image(number);
                let lost = scene.gfx.passes.depth_left_unstored(image, None);
                if is_depth(number) {
                    scene.gfx.passes.note_depth_read(image, None);
                }
                scene.gfx.end_pass();
                // A pass may have ended just now without its depth, unless it was told of the read.
                let found = read_back(&mut scene, number);
                if !lost {
                    let wrong = found.iter().zip(&model[number as usize]).position(|(found, wanted)| found != wanted);
                    assert_eq!(wrong, None, "seed {seed}, image {number}");
                }
                // Known again from here on.
                model[number as usize] = found;
            }
        }
    }
    assert_no_misuse();
}
/// Each of the 16 values is exact in eight bits, and told apart in depth.
fn value_of(number: u32, value: u32) -> vk::ClearValue {
    let level = value as f32 / 15.0;
    if is_depth(number) {
        vk::ClearValue { depth_stencil: vk::ClearDepthStencilValue { depth: level, stencil: 0 } }
    } else {
        vk::ClearValue { color: vk::ClearColorValue { float32: [level; 4] } }
    }
}
fn defer_clear_of(scene: &mut Scene, number: u32, area: vk::Rect2D, value: u32) {
    let clear = vk::AttachmentLoadOp::CLEAR;
    let key = PassKey { colour_load: clear, depth_load: clear, ..alone(number) };
    let (pass, framebuffer) = (scene.gfx.passes.get(&key), scene.alone[&number]);
    let value = value_of(number, value);
    scene.gfx.defer_clear(DeferredClear {
        image: scene.image(number),
        area,
        value,
        carry_out: Box::new(move |gfx| {
            gfx.scheduler.record(move |device, commands| {
                everything_waits(device, commands);
                let values = [value];
                let begin = vk::RenderPassBeginInfo::default()
                    .render_pass(pass)
                    .framebuffer(framebuffer)
                    .render_area(area)
                    .clear_values(&values);
                // SAFETY: both outlive the test's wait.
                unsafe {
                    device.cmd_begin_render_pass(commands, &begin, vk::SubpassContents::INLINE);
                    device.cmd_end_render_pass(commands);
                }
                everything_waits(device, commands);
            });
        }),
    });
}
fn everything_waits(device: &ash::Device, commands: vk::CommandBuffer) {
    let all = vk::PipelineStageFlags::ALL_COMMANDS;
    let access = vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE;
    let barrier = [vk::MemoryBarrier::default().src_access_mask(access).dst_access_mask(access)];
    // SAFETY: outside of a pass.
    unsafe { device.cmd_pipeline_barrier(commands, all, all, Default::default(), &barrier, &[], &[]) };
}
fn read_back(scene: &mut Scene, number: u32) -> Vec<u32> {
    let buffer = scene.readback.as_ref().unwrap();
    let (to, from) = (buffer.handle, scene.image(number));
    let aspect = if is_depth(number) { vk::ImageAspectFlags::DEPTH } else { vk::ImageAspectFlags::COLOR };
    scene.gfx.scheduler.record(move |device, commands| {
        everything_waits(device, commands);
        let region = vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers { aspect_mask: aspect, layer_count: 1, ..Default::default() })
            .image_extent(vk::Extent3D { width: SIDE, height: SIDE, depth: 1 });
        // SAFETY: both live until the wait below.
        unsafe { device.cmd_copy_image_to_buffer(commands, from, vk::ImageLayout::GENERAL, to, &[region]) };
        everything_waits(device, commands);
    });
    scene.gfx.finish();
    let bytes = scene.readback.as_ref().unwrap().memory.as_ref().unwrap().mapped_slice().unwrap();
    let native = scene.device.format(PixelFormat::D24S8).native;
    let level = |word: [u8; 4]| match (is_depth(number), native) {
        (false, _) => word[0] as f32 / 255.0,
        (true, vk::Format::D32_SFLOAT_S8_UINT) => f32::from_le_bytes(word),
        (true, _) => (u32::from_le_bytes(word) & 0xFF_FFFF) as f32 / 0xFF_FFFF as f32,
    };
    let words = bytes[..(SIDE * SIDE * 4) as usize].chunks_exact(4);
    words.map(|word| (level(word.try_into().unwrap()) * 15.0).round() as u32).collect()
}

/// A larger pass that ends submits, also while a submission is what ends it: `finish` waits for both.
#[test]
fn finish_waits_for_what_the_end_of_a_pass_submits() {
    let Some(mut scene) = Scene::new(false, true) else { return };
    scene.gfx.finish();
    let before = scene.gfx.scheduler.ticks().current();
    for _ in 0..=MIN_DRAWS_TO_FLUSH + 1 {
        scene.gfx.passes.note_draw_reads(&[]);
        scene.begin(0, AREAS[0], [false; 2]);
    }
    assert_eq!(scene.gfx.passes.open_framebuffer(), Some(scene.targets[0].handle));
    scene.gfx.finish();
    assert_eq!(scene.gfx.passes.open_framebuffer(), None);
    let ticks = scene.gfx.scheduler.ticks();
    assert_eq!(ticks.current(), before + 2);
    assert_eq!(ticks.known(), before + 1);
    assert!(!scene.gfx.scheduler.has_unsent() && !scene.gfx.scheduler.has_held());
    assert_no_misuse();
}

/// All there are, asked for from several threads, and those that mean the same are the same.
#[test]
fn passes_are_made_once() {
    let Some(scene) = Scene::new(false, false) else { return };
    use vk::AttachmentLoadOp as Load;
    let mut keys = Vec::new();
    for colour in [PixelFormat::Rgba8, PixelFormat::Rgb565, PixelFormat::Invalid] {
        for depth in [PixelFormat::D16, PixelFormat::D24S8, PixelFormat::Invalid] {
            for samples in [1, 4] {
                for (store_depth, colour_input) in [(true, false), (false, false), (true, true), (false, true)] {
                    for loads in 0..9 {
                        let load = |index: usize| [Load::LOAD, Load::CLEAR, Load::DONT_CARE][index];
                        let (colour_load, depth_load) = (load(loads / 3), load(loads % 3));
                        keys.push(PassKey {
                            colour,
                            depth,
                            colour_load,
                            depth_load,
                            store_depth,
                            samples,
                            colour_input,
                        });
                    }
                }
            }
        }
    }
    let passes = scene.gfx.passes.cache();
    let of = |keys: &[PassKey]| keys.iter().map(|key| passes.get(key)).collect::<Vec<_>>();
    let made: Vec<Vec<_>> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..4).map(|_| scope.spawn(|| of(&keys))).collect();
        threads.into_iter().map(|thread| thread.join().unwrap()).collect()
    });
    assert!(made.iter().all(|all| *all == made[0]));
    let normal: std::collections::HashSet<_> = keys.iter().map(|key| key.normal()).collect();
    let distinct: std::collections::HashSet<_> = made[0].iter().collect();
    assert_eq!(normal.len(), distinct.len());
    // Of one sample: 2 * 2 with both, 2 with colour, 2 with depth alone, one with neither. Of four: the loads.
    assert_eq!(normal.len(), 4 * 9 * 4 + 2 * 3 * 2 + 2 * 3 * 2 + 1 + 4 * 9 + 2 * 3 + 2 * 3 + 1);
    assert_no_misuse();
}

/// A pass whose draws read their own pixel begins, has its barrier and ends as any other.
#[test]
fn a_target_that_is_an_input() {
    let Some(mut scene) = Scene::new(false, false) else { return };
    let pass = PassKey { colour_input: true, ..scene.targets[0].pass };
    let handle = scene.framebuffer(&pass, &[1, 5]);
    let plain = std::mem::replace(&mut scene.targets[0].handle, handle);
    scene.targets[0].pass = pass;
    scene.targets[0].params.colour_input = true;
    scene.gfx.color_input_barrier(); // Nothing without a pass.
    scene.gfx.passes.note_draw_reads(&[]);
    scene.begin(0, AREAS[0], [true, false]);
    scene.gfx.color_input_barrier();
    scene.gfx.finish();
    assert_eq!(scene.log(), ["B0 DLS 0,0,64,64", "E0 n1 l6"]);
    let made = scene.gfx.passes.cache.made.lock().keys().filter(|key| key.colour_input).count();
    assert_eq!(made, 2, "the one that loads and this one");
    // SAFETY: nothing was drawn with it.
    unsafe { scene.device.raw.destroy_framebuffer(plain, None) };
    drop(scene);
    assert_no_misuse();
}
