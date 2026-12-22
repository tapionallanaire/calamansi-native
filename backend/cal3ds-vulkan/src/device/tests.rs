// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-device`: Vulkan instance, device, feature and format negotiation, allocator, image memory blocks.

use super::open::{largest_rate, own_driver, refused};
use super::*;
use ash::khr;
use vk::DriverId as Id;
use vk::MemoryPropertyFlags as Kind;

#[test]
fn own_driver_says_its_version() {
    let turnip = |info| own_driver(Id::MESA_TURNIP, info);
    assert_eq!(turnip("Mesa 26.0.0-devel azahar-v21"), (21, false));
    assert_eq!(turnip("Mesa 26.0.0 azahar-v47 feedback-by-primitive (git-0)"), (47, true));
    assert_eq!(turnip("Mesa azahar-v123456"), (12345, false));
    assert_eq!(turnip("Mesa azahar-vX feedback-by-primitive"), (0, false));
    assert_eq!(turnip("Mesa 26.0.0 feedback-by-primitive"), (0, false));
    assert_eq!(own_driver(Id::QUALCOMM_PROPRIETARY, "x azahar-v21"), (0, false));
}

#[test]
fn versions_of_drivers() {
    let name = |driver, driver_version| Features { driver, driver_version, ..Default::default() }.driver_version_name();
    assert_eq!(name(Id::NVIDIA_PROPRIETARY, 621 << 22 | 14 << 14), "621.14.0.0");
    assert_eq!(name(Id::INTEL_PROPRIETARY_WINDOWS, 101 << 14 | 5590), "101.5590");
    assert_eq!(name(Id::MESA_TURNIP, vk::make_api_version(0, 26, 0, 3)), "26.0.3");
    // Qualcomm's begin at 512.
    assert_eq!(name(Id::QUALCOMM_PROPRIETARY, 512 << 22 | 744 << 12 | 9), "512.744.9");
}

#[test]
fn drivers_that_do_it_wrong() {
    let names = [
        khr::timeline_semaphore::NAME,
        ext::extended_dynamic_state::NAME,
        ext::custom_border_color::NAME,
        ext::fragment_shader_interlock::NAME,
        ext::pipeline_creation_cache_control::NAME,
        ext::shader_stencil_export::NAME,
        ext::external_memory_host::NAME,
        khr::swapchain::NAME,
    ];
    let refused = |driver, without| names.map(|name| u8::from(refused(name, driver, without).is_some()));
    assert_eq!(refused(Id::QUALCOMM_PROPRIETARY, 0), [1, 1, 1, 0, 0, 0, 0, 0]);
    assert_eq!(refused(Id::MESA_TURNIP, 0), [1, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(refused(Id::ARM_PROPRIETARY, 0), [0, 1, 0, 0, 0, 0, 0, 0]);
    assert_eq!(refused(Id::NVIDIA_PROPRIETARY, 0), [0, 0, 0, 1, 1, 0, 0, 0]);
    assert_eq!(refused(Id::MESA_RADV, 0), [0; 8]);
    assert_eq!(refused(Id::MESA_TURNIP, 31), [1, 1, 1, 0, 0, 1, 1, 0]);
}

#[test]
fn shading_rates_need_two_before_four() {
    let rate = |width, height, sample_counts| vk::PhysicalDeviceFragmentShadingRateKHR {
        sample_counts,
        fragment_size: vk::Extent2D { width, height },
        ..Default::default()
    };
    let one = vk::SampleCountFlags::TYPE_1;
    assert_eq!(largest_rate(&[]), 0);
    assert_eq!(largest_rate(&[rate(4, 4, one)]), 0);
    assert_eq!(largest_rate(&[rate(4, 4, one), rate(2, 2, one | vk::SampleCountFlags::TYPE_4)]), 2);
    assert_eq!(largest_rate(&[rate(4, 4, vk::SampleCountFlags::TYPE_2), rate(4, 2, one), rate(2, 2, one)]), 1);
}

#[test]
fn memory_types() {
    let mut memory = vk::PhysicalDeviceMemoryProperties { memory_type_count: 4, ..Default::default() };
    memory.memory_types[0].property_flags = Kind::DEVICE_LOCAL | Kind::PROTECTED;
    memory.memory_types[1].property_flags = Kind::HOST_VISIBLE;
    memory.memory_types[2].property_flags = Kind::DEVICE_LOCAL;
    memory.memory_types[3].property_flags = Kind::DEVICE_LOCAL | Kind::HOST_VISIBLE;
    // Beyond the count.
    memory.memory_types[4].property_flags = Kind::HOST_CACHED;
    let find = |wanted, among| find_memory_type(&memory, wanted, among, Kind::PROTECTED);
    assert_eq!(find(Kind::DEVICE_LOCAL, !0), Some(2));
    assert_eq!(find(Kind::DEVICE_LOCAL, 0b1001), Some(3));
    assert_eq!(find(Kind::DEVICE_LOCAL | Kind::HOST_VISIBLE, !0), Some(3));
    assert_eq!(find(Kind::DEVICE_LOCAL, 0b11), None);
    assert_eq!(find(Kind::HOST_CACHED, !0), None);
}

fn colour_image(side: u32) -> vk::ImageCreateInfo<'static> {
    vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk::Format::R8G8B8A8_UNORM)
        .extent(vk::Extent3D { width: side, height: side, depth: 1 })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC)
}

/// Clears an image through one queue and gives what a pixel of it reads as.
fn clear_and_read(device: &Device, image: &Image, side: u32, buffer: &Buffer) -> [u8; 4] {
    let whole =
        vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
    let to_general = vk::ImageMemoryBarrier::default()
        .new_layout(vk::ImageLayout::GENERAL)
        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
        .image(image.handle)
        .subresource_range(whole);
    let written = vk::MemoryBarrier::default()
        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
        .dst_access_mask(vk::AccessFlags::TRANSFER_READ);
    let to_host = vk::MemoryBarrier::default()
        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
        .dst_access_mask(vk::AccessFlags::HOST_READ);
    let copy = vk::BufferImageCopy::default()
        .image_subresource(
            vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1),
        )
        .image_offset(vk::Offset3D { x: side as i32 - 1, y: side as i32 - 1, z: 0 })
        .image_extent(vk::Extent3D { width: 1, height: 1, depth: 1 });
    let raw = &device.raw;
    let (transfer, top) = (vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::TOP_OF_PIPE);
    let none = vk::DependencyFlags::empty();
    // SAFETY: a plain recording, waited for before anything goes.
    unsafe {
        let info = vk::CommandPoolCreateInfo::default().queue_family_index(device.graphics.0);
        let pool = raw.create_command_pool(&info, None).unwrap();
        let info = vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1);
        let commands = raw.allocate_command_buffers(&info).unwrap();
        let c = commands[0];
        raw.begin_command_buffer(c, &Default::default()).unwrap();
        raw.cmd_pipeline_barrier(c, top, transfer, none, &[], &[], &[to_general]);
        let colour = vk::ClearColorValue { float32: [1.0, 0.2, 0.0, 0.6] };
        raw.cmd_clear_color_image(c, image.handle, vk::ImageLayout::GENERAL, &colour, &[whole]);
        raw.cmd_pipeline_barrier(c, transfer, transfer, none, &[written], &[], &[]);
        raw.cmd_copy_image_to_buffer(c, image.handle, vk::ImageLayout::GENERAL, buffer.handle, &[copy]);
        raw.cmd_pipeline_barrier(c, transfer, vk::PipelineStageFlags::HOST, none, &[to_host], &[], &[]);
        raw.end_command_buffer(c).unwrap();
        let _held = device.queue_lock.lock();
        raw.queue_submit(device.graphics.1, &[vk::SubmitInfo::default().command_buffers(&commands)], vk::Fence::null())
            .unwrap();
        raw.queue_wait_idle(device.graphics.1).unwrap();
        raw.destroy_command_pool(pool, None);
    }
    buffer.memory.as_ref().unwrap().mapped_slice().unwrap()[..4].try_into().unwrap()
}

/// What the validation layer finds wrong, where there is one (`VK_ADD_LAYER_PATH`).
static MISUSE: Mutex<Vec<String>> = Mutex::new(Vec::new());
struct Collect;
impl log::Log for Collect {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        let text = record.args().to_string();
        if text.starts_with("VUID") {
            MISUSE.lock().push(text);
        }
    }
    fn flush(&self) {}
}

/// On the GPU of this computer. Computers without Vulkan pass.
fn use_a_real_device(driver: Option<Arc<libloading::Library>>) {
    if log::set_logger(&Collect).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
    let settings = Settings { renderer_debug: true, ..Default::default() };
    let device = match Device::new(None, driver, &settings) {
        Ok(device) => device,
        Err(error) => return eprintln!("not tested, there is no Vulkan here: {error}"),
    };
    eprintln!("{:#?}\n{:?}", device.features, device.budget);
    assert!(Device::list().contains(&device.features.name));
    assert_eq!(device.graphics.0, device.present.0);
    assert!(device.memory_budget() > 0);

    assert_eq!(device.format(PixelFormat::Invalid), &Format::default());
    for format in [PixelFormat::Rgba8, PixelFormat::D16, PixelFormat::D24S8, PixelFormat::Etc1A4] {
        let got = device.format(format);
        assert!(got.transfer && got.usage.contains(vk::ImageUsageFlags::SAMPLED), "{format:?}: {got:?}");
    }
    let floats = device.vertex_format(3, 3);
    assert_eq!(floats.native, vk::Format::R32G32B32_SFLOAT);
    let profile = device.profile(&settings);
    assert_eq!(profile.formats[14].format, floats.native.as_raw());
    assert_eq!(profile.logic_op, device.features.logic_op);

    let info = vk::BufferCreateInfo::default().size(4096).usage(vk::BufferUsageFlags::TRANSFER_DST);
    let buffer = device.create_buffer(&info, true).unwrap();
    let own = device.create_buffer(&info, false).unwrap();
    // Two in a block, and one that is too large for that.
    let images: Vec<_> =
        [64, 64, 3072].into_iter().map(|side| (device.create_image(&colour_image(side)).unwrap(), side)).collect();
    assert!(images[2].0.place.is_none() && images[2].0.memory.is_some());
    if let (Some(a), Some(b)) = (&images[0].0.place, &images[1].0.place) {
        assert!(a.memory == b.memory && a.offset != b.offset);
    }
    for (image, side) in &images {
        device.set_name(image.handle, "an image\0 with a name");
        assert_eq!(clear_and_read(&device, image, *side, &buffer), [255, 51, 0, 153]);
    }
    images.into_iter().for_each(|(image, _)| device.destroy_image(image));
    device.destroy_buffer(buffer);
    device.destroy_buffer(own);
    let report = device.allocator.lock().as_ref().unwrap().generate_report();
    assert_eq!(report.total_reserved_bytes, 0, "{report:?}");
    drop(device);
    assert_eq!(*MISUSE.lock(), Vec::<String>::new());
}

#[test]
fn real_device() {
    use_a_real_device(None);
}

/// A driver handed over by the app is a library like any other, here the system's.
#[test]
fn real_device_with_a_driver_of_our_own() {
    let name = if cfg!(windows) { "vulkan-1.dll" } else { "libvulkan.so.1" };
    // SAFETY: the system's Vulkan library.
    if let Ok(library) = unsafe { libloading::Library::new(name) } {
        use_a_real_device(Some(Arc::new(library)));
    }
}

#[test]
fn a_gpu_that_is_not_there() {
    let settings = Settings { physical_device: 99, ..Default::default() };
    assert!(Device::new(None, None, &settings).is_err());
}

#[cfg(windows)]
#[test]
fn a_window_gets_a_surface() {
    use std::ffi::{c_char, c_void};
    use std::ptr::{NonNull, null, null_mut};
    #[link(name = "user32")]
    unsafe extern "system" {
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
    }
    // SAFETY: a hidden window of a class that Windows brings along, used and destroyed on this thread.
    unsafe {
        let (class, none) = (c"STATIC".as_ptr(), null_mut());
        let handle = CreateWindowExA(0, class, class, 0, 0, 0, 64, 64, none, none, none, null());
        let window = NativeWindow::new(NonNull::new(handle).unwrap(), |handle| {
            DestroyWindow(handle.as_ptr());
        });
        let Ok(device) = Device::new(Some(&window), None, &Settings { renderer_debug: true, ..Default::default() })
        else {
            return;
        };
        let surface = device.create_surface(&window).unwrap();
        let functions = ash::khr::surface::Instance::new(&device.entry, &device.instance);
        let family = device.present.0;
        assert_eq!(functions.get_physical_device_surface_support(device.physical, family, surface), Ok(true));
        functions.destroy_surface(surface, None);
    }
}
