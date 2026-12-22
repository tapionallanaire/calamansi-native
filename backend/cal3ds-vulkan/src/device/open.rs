// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-device`: Vulkan instance, device, feature and format negotiation, allocator, image memory blocks.
//!
//! Opens the GPU: which extensions and features are used with which driver.

use super::instance::{self, Host};
use super::{Features, name_of, version_name};
use ash::{ext, google, khr, vk};
use cal3ds_api::Settings;
use cal3ds_common::logging::{PROFILING, diagnostics};
use std::ffi::{CStr, c_char};

/// Our own Turnip gives its number in its info string (" azahar-vN"), and from 47 on what it does with passes
/// that read their target. The version, and whether it says "feedback-by-primitive".
pub(super) fn own_driver(driver: vk::DriverId, info: &str) -> (u32, bool) {
    let Some((_, rest)) = info.split_once(" azahar-v").filter(|_| driver == vk::DriverId::MESA_TURNIP) else {
        return (0, false);
    };
    // Five digits at most.
    let digits = rest.bytes().take(5).take_while(u8::is_ascii_digit);
    let version = digits.fold(0, |version, digit| version * 10 + u32::from(digit - b'0'));
    (version, version != 0 && info.contains(" feedback-by-primitive"))
}

/// What the property `debug.azahar.vk_without` of a profiling build leaves unused, to find which of the paths
/// that differ between two drivers a fault follows. With 31 a Turnip driver is used like Qualcomm's own.
mod without {
    pub const DYNAMIC_STATE: u32 = 1;
    pub const BORDER_COLOR: u32 = 2;
    pub const STENCIL_EXPORT: u32 = 4;
    pub const HOST_MEMORY: u32 = 8;
    /// Commands are submitted after each larger pass, as with the drivers of Qualcomm and ARM.
    pub const LONG_SUBMITS: u32 = 16;
}
fn left_out() -> u32 {
    let value = if PROFILING { diagnostics::property("debug.azahar.vk_without") } else { None };
    let bits = value.map_or(0, |text| match text.trim().strip_prefix("0x") {
        Some(digits) => u32::from_str_radix(digits, 16).unwrap_or(0),
        None => text.trim().parse().unwrap_or(0),
    });
    if bits != 0 {
        log::warn!(target: "Render.Vulkan", "debug.azahar.vk_without = {bits}");
    }
    bits
}

/// Why an extension that is offered is not used with this driver.
pub(super) fn refused(name: &CStr, driver: vk::DriverId, without: u32) -> Option<&'static str> {
    let nvidia = driver == vk::DriverId::NVIDIA_PROPRIETARY;
    let arm = driver == vk::DriverId::ARM_PROPRIETARY;
    let qualcomm = driver == vk::DriverId::QUALCOMM_PROPRIETARY;
    let turnip = driver == vk::DriverId::MESA_TURNIP;
    let left_out = |bit| (without & bit != 0).then_some("debug.azahar.vk_without says so");
    let broken = |broken: bool, on| broken.then_some(on);
    if name == khr::timeline_semaphore::NAME {
        broken(qualcomm || turnip, "it is broken on Qualcomm drivers")
    } else if name == ext::extended_dynamic_state::NAME {
        left_out(without::DYNAMIC_STATE).or(broken(arm || qualcomm, "it is broken on Qualcomm and ARM drivers"))
    } else if name == ext::custom_border_color::NAME {
        left_out(without::BORDER_COLOR).or(broken(qualcomm, "it is broken on most Qualcomm driver versions"))
    } else if name == ext::shader_stencil_export::NAME {
        left_out(without::STENCIL_EXPORT)
    } else if name == ext::external_memory_host::NAME {
        left_out(without::HOST_MEMORY)
    } else if name == ext::fragment_shader_interlock::NAME || name == ext::pipeline_creation_cache_control::NAME {
        broken(nvidia, "it is broken on Nvidia drivers")
    } else {
        None
    }
}

/// How large a square of pixels one fragment can shade, as the log2 of its side: 0, 1 or 2.
pub(super) fn largest_rate(rates: &[vk::PhysicalDeviceFragmentShadingRateKHR<'_>]) -> u32 {
    let has = |side| {
        rates.iter().any(|rate| {
            rate.sample_counts.contains(vk::SampleCountFlags::TYPE_1)
                && rate.fragment_size == vk::Extent2D { width: side, height: side }
        })
    };
    match (has(2), has(4)) {
        (true, true) => 2,
        (true, false) => 1,
        _ => 0,
    }
}

/// A device and what was found out about it.
pub(super) struct Opened {
    pub physical: vk::PhysicalDevice,
    pub raw: ash::Device,
    pub features: Features,
    pub family: u32,
    /// 1 or 2.
    pub queue_count: u32,
    pub etc2: bool,
}

impl Opened {
    pub fn new(host: &Host, settings: &Settings) -> Result<Self, String> {
        let instance = &host.instance;
        // SAFETY: a query.
        let devices = unsafe { instance.enumerate_physical_devices() }.map_err(|error| format!("No GPU: {error}"))?;
        let physical = *devices.get(settings.physical_device as usize).ok_or_else(|| {
            let (index, count) = (settings.physical_device, devices.len());
            format!("Invalid physical device index {index} provided when only {count} devices exist")
        })?;

        let mut driver = vk::PhysicalDeviceDriverProperties::default();
        let mut portability_limits = vk::PhysicalDevicePortabilitySubsetPropertiesKHR::default();
        let mut host_memory_limits = vk::PhysicalDeviceExternalMemoryHostPropertiesEXT::default();
        let mut library_limits = vk::PhysicalDeviceGraphicsPipelineLibraryPropertiesEXT::default();
        let mut properties = vk::PhysicalDeviceProperties2::default()
            .push_next(&mut driver)
            .push_next(&mut portability_limits)
            .push_next(&mut host_memory_limits)
            .push_next(&mut library_limits);
        // SAFETY: a query. Structs that the driver does not know stay as they are.
        unsafe { instance.get_physical_device_properties2(physical, &mut properties) };
        let properties = properties.properties;
        if properties.api_version < instance::TARGET_VERSION {
            return Err(instance::too_old(properties.api_version, "device"));
        }
        // SAFETY: a query.
        let offered = unsafe { instance.enumerate_device_extension_properties(physical) }.unwrap_or_default();
        if offered.is_empty() {
            return Err("No extensions supported by device.".into());
        }

        // What the device can do. Below, the same structs say what is wanted of it.
        let mut portability = vk::PhysicalDevicePortabilitySubsetFeaturesKHR::default();
        let mut dynamic_state = vk::PhysicalDeviceExtendedDynamicStateFeaturesEXT::default();
        let mut timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
        let mut border = vk::PhysicalDeviceCustomBorderColorFeaturesEXT::default();
        let mut index_uint8 = vk::PhysicalDeviceIndexTypeUint8FeaturesEXT::default();
        let mut robustness = vk::PhysicalDeviceRobustness2FeaturesEXT::default();
        let mut interlock = vk::PhysicalDeviceFragmentShaderInterlockFeaturesEXT::default();
        let mut cache_control = vk::PhysicalDevicePipelineCreationCacheControlFeatures::default();
        let mut barycentric = vk::PhysicalDeviceFragmentShaderBarycentricFeaturesKHR::default();
        let mut library = vk::PhysicalDeviceGraphicsPipelineLibraryFeaturesEXT::default();
        let mut shading_rate = vk::PhysicalDeviceFragmentShadingRateFeaturesKHR::default();
        let mut all = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut portability)
            .push_next(&mut dynamic_state)
            .push_next(&mut timeline)
            .push_next(&mut border)
            .push_next(&mut index_uint8)
            .push_next(&mut robustness)
            .push_next(&mut interlock)
            .push_next(&mut cache_control)
            .push_next(&mut barycentric)
            .push_next(&mut library)
            .push_next(&mut shading_rate);
        // SAFETY: a query.
        unsafe { instance.get_physical_device_features2(physical, &mut all) };
        let core = all.features;

        let without = left_out();
        let mut enabled: Vec<&CStr> = Vec::new();
        let mut add = |name: &'static CStr| {
            if let Some(reason) = refused(name, driver.driver_id, without) {
                log::warn!(target: "Render.Vulkan", "Extension {name:?} has been blacklisted because {reason}");
                return false;
            }
            if !offered.iter().any(|offer| offer.extension_name_as_c_str() == Ok(name)) {
                log::warn!(target: "Render.Vulkan", "Extension {name:?} unavailable.");
                return false;
            }
            log::info!(target: "Render.Vulkan", "Enabling extension: {name:?}");
            enabled.push(name);
            true
        };
        let (yes, no) = (vk::TRUE, vk::FALSE);
        let turnip = driver.driver_id == vk::DriverId::MESA_TURNIP;

        add(khr::swapchain::NAME);
        if cfg!(target_os = "android") {
            add(ash::android::external_memory_android_hardware_buffer::NAME);
            add(ext::queue_family_foreign::NAME);
        }
        let image_format_list = add(khr::image_format_list::NAME);
        let separate_stencil_usage = add(ext::separate_stencil_usage::NAME);
        let display_timing = add(google::display_timing::NAME);
        let render_pass2 = add(khr::create_renderpass2::NAME);
        let depth_stencil_resolve = add(khr::depth_stencil_resolve::NAME);
        let shader_stencil_export = add(ext::shader_stencil_export::NAME);
        let external_memory_host = add(ext::external_memory_host::NAME);
        let tooling_info = add(ext::tooling_info::NAME);
        let has_timeline = add(khr::timeline_semaphore::NAME);
        let has_portability = add(khr::portability_subset::NAME);
        let has_dynamic_state = add(ext::extended_dynamic_state::NAME);
        let has_border = add(ext::custom_border_color::NAME);
        let has_index_uint8 = add(ext::index_type_uint8::NAME);
        let has_robustness = add(ext::robustness2::NAME);
        let has_interlock = add(ext::fragment_shader_interlock::NAME);
        let has_cache_control = add(ext::pipeline_creation_cache_control::NAME);
        let has_barycentric = add(khr::fragment_shader_barycentric::NAME);
        // Pipelines put together from parts the driver builds and keeps one by one: a vertex shader is then
        // compiled once, not again for every fragment shader it is drawn with. Only where putting the parts
        // together takes no compiling, and so far only tried with Turnip.
        let has_library = turnip
            && library.graphics_pipeline_library == yes
            && library_limits.graphics_pipeline_library_fast_linking == yes
            && add(khr::pipeline_library::NAME)
            && add(ext::graphics_pipeline_library::NAME);
        // A pipeline whose fragments shade more than a pixel each, for the stand-in shader: it is drawn with for
        // a few frames and costs several times what the shader does that it stands in for. Only tried with Turnip.
        let has_shading_rate =
            turnip && shading_rate.pipeline_fragment_shading_rate == yes && add(khr::fragment_shading_rate::NAME);
        // For the timing log of pipeline builds: what the driver spent on each stage.
        let pipeline_feedback = PROFILING && add(ext::pipeline_creation_feedback::NAME);

        // SAFETY: a query.
        let families = unsafe { instance.get_physical_device_queue_family_properties(physical) };
        // The last one, as the C++ takes it.
        let family = families
            .iter()
            .rposition(|family| family.queue_flags.contains(vk::QueueFlags::GRAPHICS))
            .ok_or("Unable to find graphics and/or present queues.")?;
        let queue_count = families[family].queue_count.min(2);
        let family = family as u32;
        let priorities = [1.0f32; 2];
        let queue_info = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&priorities[..queue_count as usize])];

        // Of each extension only the features that are used, and only if the device has them.
        let mut wanted = vk::PhysicalDeviceFeatures2::default().features(vk::PhysicalDeviceFeatures {
            robust_buffer_access: core.robust_buffer_access,
            geometry_shader: core.geometry_shader,
            sample_rate_shading: core.sample_rate_shading,
            logic_op: core.logic_op,
            sampler_anisotropy: core.sampler_anisotropy,
            fragment_stores_and_atomics: core.fragment_stores_and_atomics,
            shader_storage_image_multisample: core.shader_storage_image_multisample,
            shader_clip_distance: core.shader_clip_distance,
            // ETC1 textures kept in their blocks.
            texture_compression_etc2: core.texture_compression_etc2,
            // Measuring: how often the pixels of a pass are shaded.
            pipeline_statistics_query: if PROFILING { core.pipeline_statistics_query } else { no },
            ..Default::default()
        });
        let mut portability = vk::PhysicalDevicePortabilitySubsetFeaturesKHR::default()
            .triangle_fans(portability.triangle_fans == yes)
            .image_view_format_reinterpretation(portability.image_view_format_reinterpretation == yes);
        let mut timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default()
            .timeline_semaphore(has_timeline && timeline.timeline_semaphore == yes);
        let mut dynamic_state = vk::PhysicalDeviceExtendedDynamicStateFeaturesEXT::default()
            .extended_dynamic_state(has_dynamic_state && dynamic_state.extended_dynamic_state == yes);
        // The second is what sets it apart: the colour is the same for a sampler of any format.
        let borders = border.custom_border_colors == yes && border.custom_border_color_without_format == yes;
        let mut border = vk::PhysicalDeviceCustomBorderColorFeaturesEXT::default()
            .custom_border_colors(has_border && borders)
            .custom_border_color_without_format(has_border && borders);
        let mut index_uint8 = vk::PhysicalDeviceIndexTypeUint8FeaturesEXT::default()
            .index_type_uint8(has_index_uint8 && index_uint8.index_type_uint8 == yes);
        let mut robustness = vk::PhysicalDeviceRobustness2FeaturesEXT::default()
            .null_descriptor(has_robustness && robustness.null_descriptor == yes);
        let mut interlock = vk::PhysicalDeviceFragmentShaderInterlockFeaturesEXT::default()
            .fragment_shader_pixel_interlock(has_interlock && interlock.fragment_shader_pixel_interlock == yes);
        let mut cache_control = vk::PhysicalDevicePipelineCreationCacheControlFeatures::default()
            .pipeline_creation_cache_control(has_cache_control && cache_control.pipeline_creation_cache_control == yes);
        let mut barycentric = vk::PhysicalDeviceFragmentShaderBarycentricFeaturesKHR::default()
            .fragment_shader_barycentric(has_barycentric && barycentric.fragment_shader_barycentric == yes);
        let mut library =
            vk::PhysicalDeviceGraphicsPipelineLibraryFeaturesEXT::default().graphics_pipeline_library(has_library);
        let mut shading_rate = vk::PhysicalDeviceFragmentShadingRateFeaturesKHR::default()
            .pipeline_fragment_shading_rate(has_shading_rate);

        let (own_driver_version, own_pixel_by_primitive) = {
            let info = driver.driver_info_as_c_str().unwrap_or_default().to_string_lossy();
            own_driver(driver.driver_id, &info)
        };
        let limits = &properties.limits;
        let mut features = Features {
            api_version: properties.api_version,
            vendor: properties.vendor_id,
            device: properties.device_id,
            driver: driver.driver_id,
            driver_version: properties.driver_version,
            own_driver_version,
            driver_name: driver.driver_name_as_c_str().unwrap_or_default().to_string_lossy().into_owned(),
            driver_info: driver.driver_info_as_c_str().unwrap_or_default().to_string_lossy().into_owned(),
            name: name_of(&properties),
            pipeline_cache_uuid: properties.pipeline_cache_uuid,
            timeline_semaphore: timeline.timeline_semaphore == yes,
            extended_dynamic_state: dynamic_state.extended_dynamic_state == yes,
            custom_border_color: border.custom_border_colors == yes,
            index_type_uint8: index_uint8.index_type_uint8 == yes,
            null_descriptor: robustness.null_descriptor == yes,
            fragment_shader_interlock: interlock.fragment_shader_pixel_interlock == yes,
            fragment_shader_barycentric: barycentric.fragment_shader_barycentric == yes,
            image_format_list,
            separate_stencil_usage,
            display_timing,
            pipeline_library: has_library,
            pipeline_feedback,
            pipeline_cache_control: cache_control.pipeline_creation_cache_control == yes,
            shader_stencil_export,
            external_memory_host,
            geometry_shader: core.geometry_shader == yes && !cfg!(target_os = "android"),
            clip_distance: core.shader_clip_distance == yes,
            triangle_fan: !has_portability || portability.triangle_fans == yes,
            multisample: core.shader_storage_image_multisample == yes
                && core.sample_rate_shading == yes
                && render_pass2
                && depth_stencil_resolve,
            // Only MoltenVK can be without.
            layered_rendering: true,
            anisotropy: core.sampler_anisotropy == yes,
            logic_op: core.logic_op == yes,
            dynamic_image_index: core.shader_sampled_image_array_dynamic_indexing == yes,
            debug_tool: false,
            shading_rate_log2: 0,
            loses_tile_clears: turnip && properties.vendor_id == 0x5143 && properties.device_id == 0x4302_0100,
            own_pixel_by_primitive,
            should_flush: without & without::LONG_SUBMITS != 0
                || matches!(driver.driver_id, vk::DriverId::ARM_PROPRIETARY | vk::DriverId::QUALCOMM_PROPRIETARY),
            uniform_alignment: limits.min_uniform_buffer_offset_alignment,
            non_coherent_atom: limits.non_coherent_atom_size,
            max_texel_buffer: limits.max_texel_buffer_elements.into(),
            vertex_stride_alignment: if has_portability {
                portability_limits.min_vertex_input_binding_stride_alignment
            } else {
                1
            },
            host_pointer_alignment: if external_memory_host {
                host_memory_limits.min_imported_host_pointer_alignment
            } else {
                0
            },
        };
        if has_shading_rate && host.has_function(c"vkGetPhysicalDeviceFragmentShadingRatesKHR") {
            features.shading_rate_log2 = largest_rate(&shading_rates(host, physical));
        }
        if tooling_info && host.has_function(c"vkGetPhysicalDeviceToolPropertiesEXT") {
            features.debug_tool = attached_tool(host, physical);
        }
        log_device(&features);

        let names: Vec<*const c_char> = enabled.iter().map(|name| name.as_ptr()).collect();
        let mut info = vk::DeviceCreateInfo::default().queue_create_infos(&queue_info).enabled_extension_names(&names);
        // Structs of extensions that are off may not be there.
        macro_rules! chain {
            ($($on:ident: $features:ident,)*) => { $(if $on { info = info.push_next(&mut $features); })* };
        }
        chain! {
            has_portability: portability,
            has_timeline: timeline,
            has_dynamic_state: dynamic_state,
            has_border: border,
            has_index_uint8: index_uint8,
            has_robustness: robustness,
            has_interlock: interlock,
            has_cache_control: cache_control,
            has_barycentric: barycentric,
            has_library: library,
            has_shading_rate: shading_rate,
        }
        info = info.push_next(&mut wanted);
        // SAFETY: extensions and features that the device offers. All structs live through the call.
        let raw = unsafe { instance.create_device(physical, &info, None) };
        let raw = raw.map_err(|error| format!("The GPU {} cannot be used: {error}", features.name))?;
        Ok(Self { physical, raw, features, family, queue_count, etc2: core.texture_compression_etc2 == yes })
    }
}

fn shading_rates(host: &Host, physical: vk::PhysicalDevice) -> Vec<vk::PhysicalDeviceFragmentShadingRateKHR<'static>> {
    let functions = khr::fragment_shading_rate::Instance::new(&host.entry, &host.instance);
    let get = functions.fp().get_physical_device_fragment_shading_rates_khr;
    let mut count = 0;
    // SAFETY: a query, first of the number and then of as many.
    unsafe {
        if get(physical, &mut count, std::ptr::null_mut()) != vk::Result::SUCCESS {
            return Vec::new();
        }
        let mut rates = vec![vk::PhysicalDeviceFragmentShadingRateKHR::default(); count as usize];
        if get(physical, &mut count, rates.as_mut_ptr()) != vk::Result::SUCCESS {
            return Vec::new();
        }
        rates.truncate(count as usize);
        rates
    }
}

fn attached_tool(host: &Host, physical: vk::PhysicalDevice) -> bool {
    let functions = ext::tooling_info::Instance::new(&host.entry, &host.instance);
    // SAFETY: a query.
    let tools = unsafe { functions.get_physical_device_tool_properties(physical) }.unwrap_or_default();
    let mut known = false;
    for tool in &tools {
        let name = tool.name_as_c_str().unwrap_or_default().to_string_lossy();
        log::info!(target: "Render.Vulkan", "Attached debugging tool: {name}");
        known |= name == "RenderDoc" || name == "NVIDIA Nsight Graphics";
    }
    known
}

fn log_device(features: &Features) {
    log::info!(target: "Render.Vulkan", "VK_DRIVER: {} {}", features.driver_name, features.driver_version_name());
    log::info!(target: "Render.Vulkan", "VK_DEVICE: {}", features.name);
    log::info!(target: "Render.Vulkan", "VK_VERSION: {}", version_name(features.api_version));
    // This is what tells two logs of one device with different drivers apart.
    log::info!(target: "Render.Vulkan", "VK_DRIVER_INFO: {}", features.driver_info);
}
