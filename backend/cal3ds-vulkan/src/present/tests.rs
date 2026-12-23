// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-present`: frames on their way, on whatever GPU there is.

use super::*;
use crate::scheduler::tests::{assert_no_misuse, device};
use presenter::copy_commands;

/// Fills the frame, and its left half with another colour.
pub(crate) fn draw(gfx: &mut Gfx, frame: &Frame, colours: [[f32; 4]; 2]) {
    let (target, pass, extent) = (frame.target(), frame.pass, frame.extent);
    gfx.end_pass();
    gfx.scheduler.record(move |raw, commands| {
        let Some(picture) = target.get() else { return };
        let value = |colour| vk::ClearValue { color: vk::ClearColorValue { float32: colour } };
        let clear = [value(colours[1])];
        let info = vk::RenderPassBeginInfo::default()
            .render_pass(pass)
            .framebuffer(picture.framebuffer)
            .render_area(extent.into())
            .clear_values(&clear);
        let left = vk::Extent2D { width: extent.width / 2, ..extent };
        let part = [vk::ClearRect { rect: left.into(), base_array_layer: 0, layer_count: 1 }];
        let fill = [vk::ClearAttachment {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            color_attachment: 0,
            clear_value: value(colours[0]),
        }];
        // SAFETY: a pass with one attachment, and a framebuffer of that size.
        unsafe {
            raw.cmd_begin_render_pass(commands, &info, vk::SubpassContents::INLINE);
            raw.cmd_clear_attachments(commands, &fill, &part);
            raw.cmd_end_render_pass(commands);
        }
    });
}
const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

#[test]
fn a_copy_shows_the_picture_at_the_size_of_the_window() {
    let Some(device) = device() else { return };
    let mut gfx = Gfx::new(&device);
    let format = vk::Format::R8G8B8A8_UNORM;
    let passes = Passes::new(&device, format, false).unwrap();
    let small = vk::Extent2D { width: 16, height: 8 };
    let large = vk::Extent2D { width: 32, height: 16 };
    let info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(format)
        .extent(large.into())
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .usage(vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST);
    let target = device.create_image(&info).unwrap();
    let info = vk::BufferCreateInfo::default().size(32 * 16 * 4).usage(vk::BufferUsageFlags::TRANSFER_DST);
    let buffer = device.create_buffer(&info, true).unwrap();
    for (from, filter) in [(small, Some(vk::Filter::NEAREST)), (large, None)] {
        let offscreen = Offscreen::new(&device, format, from, passes).unwrap();
        draw(&mut gfx, &offscreen.frame(), [RED, BLUE]);
        let (picture, image, bytes) = (offscreen.picture, target.handle, buffer.handle);
        gfx.scheduler.record(move |raw, commands| {
            let layout = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
            copy_commands(raw, commands, &picture, (image, large), filter, layout);
            let region = vk::BufferImageCopy::default().image_subresource(COLOUR_LAYER).image_extent(large.into());
            // SAFETY: the image is in that layout, and the buffer has room for it.
            unsafe { raw.cmd_copy_image_to_buffer(commands, image, layout, bytes, &[region]) };
        });
        gfx.finish();
        let pixels = buffer.memory.as_ref().unwrap().mapped_slice().unwrap();
        for (at, pixel) in pixels[..32 * 16 * 4].as_chunks::<4>().0.iter().enumerate() {
            let expected = if at % 32 < 16 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
            assert_eq!(*pixel, expected, "pixel {at}, {filter:?}");
        }
    }
    device.destroy_buffer(buffer);
    device.destroy_image(target);
    // SAFETY: the GPU is done.
    unsafe { passes.destroy(&device) };
    assert_no_misuse();
}

#[test]
fn the_size_of_a_copied_frame() {
    let size = |width, height| vk::Extent2D { width, height };
    let shown = Shown { window: size(100, 50), extent: size(40, 80), pre_rotation: 1, ..Default::default() };
    assert_eq!(shown.frame_extent(None), size(50, 100));
    assert_eq!(shown.frame_extent(Some(size(60, 30))), size(30, 60));
    assert_eq!(Shown { pre_rotation: 2, ..shown }.frame_extent(Some(size(60, 30))), size(60, 30));
    assert_eq!(Shown { reduced: true, ..shown }.frame_extent(Some(size(60, 30))), size(40, 80));
}

#[cfg(windows)]
mod windows {
    use super::*;
    use crate::Device;
    use std::ffi::c_char;
    use std::ptr::{null, null_mut};
    #[link(name = "user32")]
    unsafe extern "system" {
        #[rustfmt::skip]
        fn CreateWindowExA(
            extended: u32,
            class: *const c_char,
            title: *const c_char,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: *mut c_void,
            menu: *mut c_void,
            instance: *mut c_void,
            data: *const c_void,
        ) -> *mut c_void;
        fn DestroyWindow(window: *mut c_void) -> i32;
        fn SetWindowPos(window: *mut c_void, after: *mut c_void, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32;
    }
    const POPUP: u32 = 0x8000_0000;
    /// Hidden.
    fn window(width: i32, height: i32) -> NativeWindow {
        // SAFETY: a window of a class that Windows brings along, used and destroyed on this thread.
        unsafe {
            let (class, none) = (c"STATIC".as_ptr(), null_mut());
            let handle = CreateWindowExA(0, class, class, POPUP, 0, 0, width, height, none, none, none, null());
            NativeWindow::new(NonNull::new(handle).unwrap(), |handle| {
                DestroyWindow(handle.as_ptr());
            })
        }
    }
    fn size_window(window: *mut c_void, width: i32, height: i32) {
        const NO_MOVE_NO_ORDER_NO_FOCUS: u32 = 0x2 | 0x4 | 0x10;
        // SAFETY: a live window of this thread.
        assert_ne!(unsafe { SetWindowPos(window, null_mut(), 0, 0, width, height, NO_MOVE_NO_ORDER_NO_FOCUS) }, 0);
    }
    struct Bench {
        gfx: Gfx,
        window: PresentWindow,
        vblank: u64,
    }
    impl Bench {
        /// The size of the last of so many frames.
        fn show(&mut self, frames: u32) -> Option<vk::Extent2D> {
            let mut size = None;
            for _ in 0..frames {
                let frame = self.window.acquire(&mut self.gfx)?;
                size = Some(frame.extent);
                draw(&mut self.gfx, &frame, [RED, BLUE]);
                self.vblank += 1;
                self.window.present(&mut self.gfx, frame, self.vblank);
            }
            size
        }
        /// Until frames have that size: the swapchain is made anew when one of the old size has been shown.
        fn show_until(&mut self, width: u32, height: u32) {
            let wanted = Some(vk::Extent2D { width, height });
            let end = Instant::now() + Duration::from_secs(10);
            // A frame that is copied has the new size at once. The images may still be made.
            while self.show(1) != wanted || self.window.shared.pipe.state().lost || Some(self.window.extent()) != wanted
            {
                assert!(Instant::now() < end, "no frame of that size");
                std::thread::sleep(Duration::from_millis(5));
            }
            self.window.wait_idle();
        }
    }
    fn bench(direct: bool, threaded: bool) -> Option<(Bench, *mut c_void, Arc<Settings>)> {
        crate::scheduler::tests::kept_device()?;
        let first = window(64, 48);
        let raw = first.handle().as_ptr();
        let settings = Settings { renderer_debug: true, async_presentation: threaded, ..Default::default() };
        let settings = Arc::new(settings);
        let device: Arc<Device> = Device::new(Some(&first), None, &settings).ok()?;
        let mut gfx = Gfx::new(&device);
        let window = PresentWindow::open(&mut gfx, true, first, &settings, Default::default(), direct, None).unwrap();
        Some((Bench { gfx, window, vblank: 0 }, raw, settings))
    }

    #[test]
    fn windows_show_frames() {
        for (direct, threaded) in [(false, false), (false, true), (true, true)] {
            eprintln!("direct {direct}, threaded {threaded}");
            let Some((mut bench, handle, settings)) = bench(direct, threaded) else { return };
            assert!(bench.window.image_count() >= 2);
            assert_eq!(bench.window.extent(), vk::Extent2D { width: 64, height: 48 });
            assert_eq!(bench.show(20), Some(bench.window.extent()));
            bench.window.wait_idle();
            let copied = bench.window.take_copy_time();
            eprintln!("late {:?}, copies {copied:?}", bench.window.take_late_images());

            size_window(handle, 96, 32);
            bench.window.resize(96, 32);
            bench.show_until(96, 32);
            assert_eq!(bench.window.extent(), vk::Extent2D { width: 96, height: 32 });

            // Other settings.
            bench.window.apply_settings(&Arc::new(Settings { use_vsync: false, ..(*settings).clone() }));
            assert!(bench.show(5).is_some());
            bench.window.wait_idle();
            assert_ne!(bench.window.shared.shown.lock().mode, "fifo");

            // Another window. The old one is out of use then, so that it can go.
            bench.window.set_window(Some(window(40, 80)));
            bench.window.resize(40, 80);
            bench.show_until(40, 80);

            // None for a while, which does not hold up the emulation.
            bench.window.set_window(None);
            let start = Instant::now();
            assert_eq!(bench.show(20), None);
            assert!(start.elapsed() < Duration::from_secs(5));
            bench.window.wait_idle();
            bench.window.set_window(Some(window(50, 50)));
            bench.window.resize(50, 50);
            bench.show_until(50, 50);

            // It goes away with frames under way.
            bench.show(2);
            drop(bench.window);
            assert_no_misuse();
        }
    }
    #[test]
    fn a_window_goes_away_without_a_surface() {
        for (direct, threaded) in [(false, false), (false, true), (true, true)] {
            let Some((mut bench, ..)) = bench(direct, threaded) else { return };
            bench.show(3);
            bench.window.set_window(None);
            bench.show(20);
            drop(bench.window);
        }
    }
    #[test]
    fn a_minimized_window_comes_back() {
        for (direct, threaded) in [(false, false), (false, true), (true, true)] {
            let Some((mut bench, handle, _)) = bench(direct, threaded) else { return };
            bench.show(3);
            size_window(handle, 0, 0);
            bench.window.resize(0, 0);
            bench.show(30);
            size_window(handle, 70, 30);
            bench.window.resize(70, 30);
            bench.show_until(70, 30);
        }
    }
    #[test]
    fn a_frame_without_its_image_is_drawn_into_the_next() {
        let Some((mut bench, ..)) = bench(true, true) else { return };
        let frame = bench.window.acquire(&mut bench.gfx).unwrap();
        // The first one is asked for before the thread has any.
        assert!(frame.image == vk::Image::null() || frame.target().get().is_some());
        let target = frame.target();
        draw(&mut bench.gfx, &frame, [RED, BLUE]);
        bench.window.present(&mut bench.gfx, frame, 1);
        bench.window.wait_idle();
        assert_ne!(target.get().unwrap().image, vk::Image::null());
    }
}
