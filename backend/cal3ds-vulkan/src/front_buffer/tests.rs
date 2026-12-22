// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-present`: the front buffer of a second display, with a platform made up for it. That of the main display
//! needs a real one: the GPU writes into a buffer of Android there.

use super::android::*;
use super::*;
use crate::Gfx;
use crate::present::tests::draw;
use crate::present::{Offscreen, PresentWindow};
use crate::scheduler::tests::{assert_no_misuse, device};
use cal3ds_api::settings::LatencyMode;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::ffi::{c_char, c_int};

#[derive(Default)]
struct Platform {
    next: usize,
    /// Size and pixels.
    buffers: BTreeMap<usize, (BufferDesc, Box<[u8]>)>,
    /// Visible, and the buffer.
    layers: BTreeMap<usize, (bool, usize)>,
    completes: Vec<(usize, OnComplete)>,
    /// What the callbacks of transactions are told.
    fence: c_int,
    holds_back: bool,
    fails_to_lock: bool,
}
static PLATFORM: Mutex<Option<Platform>> = Mutex::new(None);
fn platform<T>(work: impl FnOnce(&mut Platform) -> T) -> T {
    work(PLATFORM.lock().get_or_insert_default())
}
impl Platform {
    fn name(&mut self) -> usize {
        self.next += 1;
        self.next
    }
}

const PADDING: u32 = 5;
unsafe extern "C" fn allocate(desc: *const BufferDesc, to: *mut Buffer) -> c_int {
    platform(|platform| {
        // SAFETY: from `HardwareBuffer::new`.
        let mut desc = unsafe { *desc };
        desc.stride = desc.width + PADDING;
        let name = platform.name();
        platform.buffers.insert(name, (desc, vec![0xEE; (desc.stride * desc.height * 4) as usize].into()));
        unsafe { *to = name as Buffer };
    });
    0
}
unsafe extern "C" fn release(buffer: Buffer) {
    assert!(platform(|platform| platform.buffers.remove(&(buffer as usize))).is_some());
}
unsafe extern "C" fn window_size(_: *mut c_void) -> i32 {
    100
}
unsafe extern "C" fn create_control(_: *mut c_void, _: *const c_char) -> Control {
    platform(|platform| {
        let name = platform.name();
        platform.layers.insert(name, (false, 0));
        name as Control
    })
}
unsafe extern "C" fn release_control(layer: Control) {
    assert!(platform(|platform| platform.layers.remove(&(layer as usize))).is_some());
}
unsafe extern "C" fn begin() -> Transaction {
    std::ptr::null_mut()
}
unsafe extern "C" fn delete(_: Transaction) {}
unsafe extern "C" fn apply(_: Transaction) {
    let completes =
        platform(|platform| if platform.holds_back { Vec::new() } else { std::mem::take(&mut platform.completes) });
    for (context, complete) in completes {
        // SAFETY: from `send_probe`.
        unsafe { complete(context as *mut c_void, std::ptr::null_mut()) };
    }
}
unsafe extern "C" fn set_visibility(_: Transaction, layer: Control, shown: i8) {
    platform(|platform| platform.layers.get_mut(&(layer as usize)).unwrap().0 = shown == 1);
}
unsafe extern "C" fn set_z(_: Transaction, _: Control, _: i32) {}
unsafe extern "C" fn set_buffer(_: Transaction, layer: Control, buffer: Buffer, fence: c_int) {
    platform(|platform| {
        assert!(platform.buffers.contains_key(&(buffer as usize)) && fence == -1);
        platform.layers.get_mut(&(layer as usize)).unwrap().1 = buffer as usize;
    });
}
unsafe extern "C" fn set_transparency(_: Transaction, _: Control, _: i8) {}
unsafe extern "C" fn set_geometry(_: Transaction, _: Control, _: *const Rect, _: *const Rect, _: i32) {}
unsafe extern "C" fn describe(buffer: Buffer, to: *mut BufferDesc) {
    // SAFETY: from `HardwareBuffer::pitch`.
    platform(|platform| unsafe { *to = platform.buffers[&(buffer as usize)].0 });
}
unsafe extern "C" fn lock(buffer: Buffer, usage: u64, _: i32, _: *const Rect, to: *mut *mut c_void) -> c_int {
    platform(|platform| {
        assert_eq!(usage, 48);
        if platform.fails_to_lock {
            return -1;
        }
        // SAFETY: from `HardwareBuffer::write`.
        unsafe { *to = platform.buffers.get_mut(&(buffer as usize)).unwrap().1.as_mut_ptr().cast() };
        0
    })
}
unsafe extern "C" fn unlock(_: Buffer, _: *mut i32) -> c_int {
    0
}
unsafe extern "C" fn set_on_complete(_: Transaction, context: *mut c_void, complete: OnComplete) {
    platform(|platform| platform.completes.push((context as usize, complete)));
}
/// 15 refreshes at 60 Hz, as there are frames between two probes. The descriptor is the time in microseconds, see `take_fence`.
unsafe extern "C" fn previous_release_fence(_: *mut c_void, _: Control) -> c_int {
    platform(|platform| {
        platform.fence += 250_000;
        platform.fence
    })
}

fn api() -> &'static Api {
    let core = Core {
        allocate,
        release,
        window_width: window_size,
        window_height: window_size,
        create_control,
        release_control,
        begin,
        delete,
        apply,
        set_visibility,
        set_z,
        set_buffer,
        set_transparency,
        set_geometry,
    };
    let secondary = Secondary { describe, lock, unlock, set_on_complete, previous_release_fence };
    Box::leak(Box::new(Api {
        core,
        reparent: None,
        damage: None,
        vsync: None,
        timeline: None,
        frame_time: None,
        refresh_rate: None,
        secondary: Some(secondary),
        has_front: false,
        has_cpu_front: true,
    }))
}

struct Bench {
    device: Arc<Device>,
    gfx: Gfx,
    image: Offscreen,
    picture: Picture,
    pool: vk::CommandPool,
    pacer: FramePacer,
    settings: Settings,
}
impl Bench {
    fn new() -> Option<Self> {
        let device = device()?;
        let extent = vk::Extent2D { width: 32, height: 16 };
        let image = PresentWindow::offscreen_of(&device, vk::Format::R8G8B8A8_UNORM, extent).unwrap();
        let info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(device.graphics.0);
        let mut picture = image.frame().target().get().unwrap();
        // SAFETY: plain objects.
        let pool = unsafe {
            let pool = device.raw.create_command_pool(&info, None).unwrap();
            let info = vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1);
            picture.commands = device.raw.allocate_command_buffers(&info).unwrap()[0];
            picture.present_done = device.raw.create_fence(&Default::default(), None).unwrap();
            picture.render_ready = device.raw.create_semaphore(&Default::default(), None).unwrap();
            pool
        };
        let settings = Settings { latency_mode: LatencyMode::DirectFrontBuffer, use_vsync: true, ..Default::default() };
        Some(Self { gfx: Gfx::new(&device), device, image, picture, pool, pacer: FramePacer::new(), settings })
    }
    fn show(&mut self, front: &mut FrontBuffer, colours: [[f32; 4]; 2]) -> bool {
        draw(&mut self.gfx, &self.image.frame(), colours);
        self.gfx.flush(Some(self.picture.render_ready), None);
        self.gfx.scheduler.wait_worker();
        let stamp = Stamp { game_frame: 0, submitted: Instant::now(), present_id: 0, desired_ns: 0, tick: 0 };
        let input = Input {
            window: NonNull::dangling(),
            picture: &self.picture,
            stamp: &stamp,
            destination: self.picture.extent,
            pre_rotation: 0,
        };
        let shown = front.present(&input, &self.settings, &self.pacer);
        // SAFETY: a frame that was not shown leaves its semaphore signalled and its fence alone.
        unsafe {
            if !shown {
                let (wait, stages) = ([self.picture.render_ready], [vk::PipelineStageFlags::ALL_COMMANDS]);
                let info = vk::SubmitInfo::default().wait_semaphores(&wait).wait_dst_stage_mask(&stages);
                submit(&self.device, false, &info, Ok(()), self.picture.present_done);
            }
            self.device.raw.reset_fences(&[self.picture.present_done]).unwrap();
        }
        shown
    }
}
impl Drop for Bench {
    fn drop(&mut self) {
        self.gfx.finish();
        // SAFETY: the GPU is done.
        unsafe {
            self.device.raw.destroy_command_pool(self.pool, None);
            self.device.raw.destroy_fence(self.picture.present_done, None);
            self.device.raw.destroy_semaphore(self.picture.render_ready, None);
        }
    }
}

/// The one that is shown, with its layer visible.
fn front_pixels() -> Option<(BufferDesc, Box<[u8]>)> {
    platform(|platform| {
        let shown = platform.layers.values().filter(|layer| layer.0).map(|layer| &platform.buffers[&layer.1]);
        shown.filter(|buffer| buffer.0.width != 4).map(|(desc, pixels)| (*desc, pixels.clone())).next()
    })
}

#[test]
fn a_second_display_is_written_by_the_cpu() {
    const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
    const WHITE: [f32; 4] = [1.0; 4];
    let Some(mut bench) = Bench::new() else { return };
    let mut front = FrontBuffer::with(&bench.device, api(), false);
    // Nothing is known of the display.
    assert!(!bench.show(&mut front, [GREEN, WHITE]));
    assert!(platform(|platform| platform.buffers.is_empty()));

    set_display_rates(60.0, 120.0, true);
    for turn in 0..60 {
        let colours = if turn % 2 == 0 { [GREEN, WHITE] } else { [WHITE, GREEN] };
        assert!(bench.show(&mut front, colours), "frame {turn}");
        let (desc, pixels) = front_pixels().expect("it is seen");
        assert_eq!((desc.width, desc.height, desc.usage), (32, 16, usage::BY_CPU));
        for (y, row) in pixels.chunks_exact((desc.stride * 4) as usize).enumerate() {
            for (x, pixel) in row.as_chunks::<4>().0.iter().enumerate() {
                let expected = match x {
                    32.. => [0xEE; 4],
                    _ if (x < 16) == (turn % 2 == 0) => [0, 255, 0, 255],
                    _ => [255; 4],
                };
                assert_eq!(*pixel, expected, "{x} {y} of frame {turn}");
            }
        }
        if front.pacing.secondary_clock().locked && turn > 30 {
            break;
        }
    }
    assert!(front.logged_clock && front.pacing.secondary_clock().locked);
    let period = front.pacing.secondary_clock().period_ns;
    assert!((16_600_000..16_700_000).contains(&period), "{period}");

    // Hidden, and shown again with the next frame.
    front.hide();
    assert!(front_pixels().is_none());
    assert!(bench.show(&mut front, [GREEN, WHITE]) && front_pixels().is_some());
    // Turbo goes through the swapchain.
    bench.settings.frame_limit = 200.0;
    assert!(!bench.show(&mut front, [GREEN, WHITE]) && front_pixels().is_none());
    bench.settings.frame_limit = 100.0;

    // The compositor answers when the layers are gone.
    platform(|platform| platform.holds_back = true);
    for _ in 0..20 {
        assert!(bench.show(&mut front, [GREEN, WHITE]));
    }
    front.surface_lost();
    platform(|platform| {
        assert!(platform.buffers.is_empty() && platform.layers.is_empty(), "everything is given back");
        assert!(!platform.completes.is_empty());
        platform.holds_back = false;
    });
    // SAFETY: as the platform does.
    unsafe { apply(std::ptr::null_mut()) };

    // A clock that never tells the time.
    platform(|platform| platform.holds_back = true);
    let mut frames = 0;
    while bench.show(&mut front, [GREEN, WHITE]) {
        frames += 1;
        assert!(frames <= FrontBufferPacing::CLOCK_TIMEOUT_FRAMES, "it goes on without a clock");
    }
    assert!(front_pixels().is_none());
    drop(front);
    platform(|platform| platform.holds_back = false);
    // SAFETY: as above.
    unsafe { apply(std::ptr::null_mut()) };

    // A buffer that cannot be written: that frame is done with, and there are no more.
    let mut front = FrontBuffer::with(&bench.device, api(), false);
    assert!(bench.show(&mut front, [GREEN, WHITE]));
    platform(|platform| platform.fails_to_lock = true);
    assert!(bench.show(&mut front, [GREEN, WHITE]) && front.failed);
    platform(|platform| platform.fails_to_lock = false);
    assert!(!bench.show(&mut front, [GREEN, WHITE]));
    drop(front);
    platform(|platform| assert!(platform.buffers.is_empty() && platform.layers.is_empty()));
    assert_no_misuse();
}

#[test]
fn a_display_that_is_gone_is_forgotten() {
    let rates = Rates::new();
    rates.set([60.0, 120.0], true);
    assert_eq!(rates.get(), [60.0, 120.0]);
    rates.set([0.0, -1.0], false);
    assert_eq!(rates.get(), [60.0, 120.0]);
    rates.set([0.0, f32::NAN], true);
    assert_eq!(rates.get(), [0.0, 0.0]);
    assert_eq!([60.0, 120.0, 0.0].map(period_of), [16_666_667, 8_333_333, 0]);
}
#[test]
fn turned_back_the_other_way() {
    // `NATIVE_WINDOW_TRANSFORM_ROT_90` is 4, `_180` 3 and `_270` 7.
    assert_eq!([0, 1, 2, 3].map(super::layers::transform), [0, 7, 3, 4]);
}
