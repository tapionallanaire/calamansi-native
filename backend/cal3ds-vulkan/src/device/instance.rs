// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-device`: Vulkan instance, device, feature and format negotiation, allocator, image memory blocks.
//!
//! The Vulkan library, the instance, its messages, and windows (`vk_platform`).

use ash::{ext, khr, vk};
use cal3ds_api::host::NativeWindow;
use libloading::Library;
use log::Level;
use std::ffi::{CStr, c_char, c_void};
use std::sync::Arc;

pub(super) const TARGET_VERSION: u32 = vk::API_VERSION_1_1;

#[cfg(target_os = "android")]
const PLATFORM_SURFACE: Option<&CStr> = Some(khr::android_surface::NAME);
#[cfg(windows)]
const PLATFORM_SURFACE: Option<&CStr> = Some(khr::win32_surface::NAME);
#[cfg(not(any(windows, target_os = "android")))]
const PLATFORM_SURFACE: Option<&CStr> = None;

enum Messenger {
    Utils(ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT),
    Report(ext::debug_report::Instance, vk::DebugReportCallbackEXT),
}

/// The instance. The owner calls `destroy` when everything made from it is gone.
pub(super) struct Host {
    pub entry: ash::Entry,
    pub instance: ash::Instance,
    /// Whether windows can be drawn into.
    pub shows_windows: bool,
    messenger: Option<Messenger>,
    /// Code of the driver, which must stay loaded for as long as the instance lives.
    _driver: Option<Arc<Library>>,
}

impl Host {
    /// `messages` puts what the driver and the validation layer say into the log, `dump` writes each call.
    pub fn new(driver: Option<Arc<Library>>, messages: bool, dump: bool) -> Result<Self, String> {
        let entry = open_library(driver.as_deref())?;
        // SAFETY: queries of a loaded library.
        let version = unsafe { entry.try_enumerate_instance_version() };
        let version = version.ok().flatten().unwrap_or(vk::API_VERSION_1_0);
        if version < TARGET_VERSION {
            return Err(too_old(version, "instance"));
        }

        // SAFETY: as above.
        let available = unsafe { entry.enumerate_instance_extension_properties(None) }.unwrap_or_default();
        if available.is_empty() {
            log::error!(target: "Render.Vulkan", "Failed to query extension properties");
        }
        let offered = |name: &CStr| available.iter().any(|offer| offer.extension_name_as_c_str() == Ok(name));
        // Surfaces even if there is no window yet: one may come later, and swapchains depend on them.
        let mut extensions: Vec<&CStr> = PLATFORM_SURFACE.into_iter().chain([khr::surface::NAME]).collect();
        if messages {
            extensions.extend([ext::debug_utils::NAME, ext::debug_report::NAME]);
        }
        extensions.retain(|name| {
            offered(name) || {
                log::info!(target: "Render.Vulkan", "Candidate instance extension {name:?} is not available");
                false
            }
        });

        let mut layers: Vec<&CStr> = Vec::new();
        if messages {
            layers.push(c"VK_LAYER_KHRONOS_validation");
        }
        if dump {
            layers.push(c"VK_LAYER_LUNARG_api_dump");
        }
        if !layers.is_empty() {
            // SAFETY: as above.
            let available = unsafe { entry.enumerate_instance_layer_properties() }.unwrap_or_default();
            layers.retain(|name| {
                available.iter().any(|offer| offer.layer_name_as_c_str() == Ok(name)) || {
                    log::info!(target: "Render.Vulkan", "Candidate instance layer {name:?} is not available");
                    false
                }
            });
        }

        // Drivers choose workarounds by these names, so they stay those of the C++ emulator.
        let application = vk::ApplicationInfo::default()
            .application_name(c"Citra")
            .application_version(vk::make_api_version(0, 1, 0, 0))
            .engine_name(c"Citra Vulkan")
            .engine_version(vk::make_api_version(0, 1, 0, 0))
            .api_version(TARGET_VERSION);
        let extension_names: Vec<*const c_char> = extensions.iter().map(|name| name.as_ptr()).collect();
        let layer_names: Vec<*const c_char> = layers.iter().map(|name| name.as_ptr()).collect();
        let info = vk::InstanceCreateInfo::default()
            .application_info(&application)
            .enabled_extension_names(&extension_names)
            .enabled_layer_names(&layer_names);
        // SAFETY: the names live through the call, and the library offers them.
        let instance = unsafe { entry.create_instance(&info, None) };
        let instance = instance.map_err(|error| format!("Vulkan gave no instance: {error}"))?;

        // Messengers are preferred over the older callbacks.
        let messenger = if extensions.contains(&ext::debug_utils::NAME) {
            messenger(&entry, &instance)
        } else if extensions.contains(&ext::debug_report::NAME) {
            report_callback(&entry, &instance)
        } else {
            None
        };
        let shows_windows = PLATFORM_SURFACE.is_some_and(|name| extensions.contains(&name));
        Ok(Self { entry, instance, shows_windows, messenger, _driver: driver })
    }

    /// Whether a function of the instance is there. `ash` panics at the call of one that is not.
    pub fn has_function(&self, name: &CStr) -> bool {
        // SAFETY: a query.
        unsafe { self.entry.get_instance_proc_addr(self.instance.handle(), name.as_ptr()) }.is_some()
    }

    /// # Safety
    /// Nothing made from the instance may be left, and nothing of it be used any more.
    #[allow(deprecated)] // The older callbacks are for drivers without the newer ones.
    pub unsafe fn destroy(&mut self) {
        // SAFETY: promised by the caller.
        unsafe {
            match self.messenger.take() {
                Some(Messenger::Utils(functions, handle)) => functions.destroy_debug_utils_messenger(handle, None),
                Some(Messenger::Report(functions, handle)) => functions.destroy_debug_report_callback(handle, None),
                None => {}
            }
            self.instance.destroy_instance(None);
        }
    }
}

pub(super) fn too_old(version: u32, what: &str) -> String {
    let number = |version| format!("{}.{}", vk::api_version_major(version), vk::api_version_minor(version));
    format!("Vulkan {} is required, but only {} is supported by {what}!", number(TARGET_VERSION), number(version))
}

fn open_library(driver: Option<&Library>) -> Result<ash::Entry, String> {
    let Some(library) = driver else {
        // SAFETY: the system's Vulkan library, loaded the documented way.
        return unsafe { ash::Entry::load() }.map_err(|error| format!("Failed to load Vulkan driver library: {error}"));
    };
    // SAFETY: the symbol has this type in every Vulkan library, and `Host` keeps the library loaded.
    unsafe {
        let function = library
            .get::<vk::PFN_vkGetInstanceProcAddr>(b"vkGetInstanceProcAddr\0")
            .map_err(|error| format!("Failed GetSymbol vkGetInstanceProcAddr: {error}"))?;
        Ok(ash::Entry::from_static_fn(ash::StaticFn { get_instance_proc_addr: *function }))
    }
}

fn messenger(entry: &ash::Entry, instance: &ash::Instance) -> Option<Messenger> {
    use vk::DebugUtilsMessageSeverityFlagsEXT as Severity;
    use vk::DebugUtilsMessageTypeFlagsEXT as Type;
    let functions = ext::debug_utils::Instance::new(entry, instance);
    let info = vk::DebugUtilsMessengerCreateInfoEXT::default()
        .message_severity(Severity::INFO | Severity::ERROR | Severity::WARNING | Severity::VERBOSE)
        .message_type(Type::GENERAL | Type::VALIDATION | Type::PERFORMANCE)
        .pfn_user_callback(Some(on_utils_message));
    // SAFETY: the extension is enabled, and the callback has no state.
    let made = unsafe { functions.create_debug_utils_messenger(&info, None) };
    made.map(|handle| Messenger::Utils(functions, handle)).map_err(no_messages).ok()
}

#[allow(deprecated)] // As above.
fn report_callback(entry: &ash::Entry, instance: &ash::Instance) -> Option<Messenger> {
    use vk::DebugReportFlagsEXT as Flags;
    let functions = ext::debug_report::Instance::new(entry, instance);
    let info = vk::DebugReportCallbackCreateInfoEXT::default()
        .flags(Flags::DEBUG | Flags::INFORMATION | Flags::ERROR | Flags::PERFORMANCE_WARNING | Flags::WARNING)
        .pfn_callback(Some(on_report));
    // SAFETY: the extension is enabled, and the callback has no state.
    let made = unsafe { functions.create_debug_report_callback(&info, None) };
    made.map(|handle| Messenger::Report(functions, handle)).map_err(no_messages).ok()
}

fn no_messages(error: vk::Result) {
    log::warn!(target: "Render.Vulkan", "No messages of the driver: {error}");
}

fn utils_level(severity: vk::DebugUtilsMessageSeverityFlagsEXT) -> Level {
    use vk::DebugUtilsMessageSeverityFlagsEXT as Severity;
    match severity {
        Severity::ERROR => Level::Error,
        Severity::INFO | Severity::VERBOSE => Level::Debug,
        // Warnings too.
        _ => Level::Info,
    }
}

fn report_level(flags: vk::DebugReportFlagsEXT) -> Level {
    use vk::DebugReportFlagsEXT as Flags;
    match flags {
        Flags::ERROR => Level::Error,
        Flags::INFORMATION => Level::Warn,
        Flags::DEBUG | Flags::WARNING | Flags::PERFORMANCE_WARNING => Level::Debug,
        _ => Level::Info,
    }
}

unsafe extern "system" fn on_utils_message(
    severity: vk::DebugUtilsMessageSeverityFlagsEXT,
    _: vk::DebugUtilsMessageTypeFlagsEXT,
    data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    _: *mut c_void,
) -> vk::Bool32 {
    // SAFETY: the driver passes a valid struct.
    let data = unsafe { &*data };
    // A vertex attribute that the shader does not read, by two layers.
    if !matches!(data.message_id_number as u32, 0x609A13B | 0xC81A_D50E) {
        // SAFETY: strings of the driver, or null.
        let (id, message) = unsafe { (text(data.p_message_id_name), text(data.p_message)) };
        log::log!(target: "Render.Vulkan", utils_level(severity), "{id}: {message}");
    }
    vk::FALSE
}

unsafe extern "system" fn on_report(
    flags: vk::DebugReportFlagsEXT,
    kind: vk::DebugReportObjectTypeEXT,
    object: u64,
    _: usize,
    code: i32,
    layer: *const c_char,
    message: *const c_char,
    _: *mut c_void,
) -> vk::Bool32 {
    // SAFETY: strings of the driver, or null.
    let (layer, message) = unsafe { (text(layer), text(message)) };
    log::log!(
        target: "Render.Vulkan",
        report_level(flags),
        "type = {kind:?}, object = {object} | MessageCode = {code:#x}, LayerPrefix = {layer} | {message}"
    );
    vk::FALSE
}

/// # Safety
/// Null, or a C string that outlives the result.
unsafe fn text<'a>(pointer: *const c_char) -> std::borrow::Cow<'a, str> {
    if pointer.is_null() {
        return "<null>".into();
    }
    // SAFETY: promised by the caller.
    unsafe { CStr::from_ptr(pointer) }.to_string_lossy()
}

pub(super) fn create_surface(
    entry: &ash::Entry,
    instance: &ash::Instance,
    window: &NativeWindow,
) -> Result<vk::SurfaceKHR, vk::Result> {
    let handle = window.handle();
    #[cfg(target_os = "android")]
    let surface = {
        let info = vk::AndroidSurfaceCreateInfoKHR::default().window(handle.as_ptr().cast());
        // SAFETY: the window is a valid `ANativeWindow`.
        unsafe { khr::android_surface::Instance::new(entry, instance).create_android_surface(&info, None) }
    };
    #[cfg(windows)]
    let surface = {
        let info = vk::Win32SurfaceCreateInfoKHR::default().hwnd(handle.as_ptr() as vk::HWND);
        // SAFETY: the window is a valid `HWND`.
        unsafe { khr::win32_surface::Instance::new(entry, instance).create_win32_surface(&info, None) }
    };
    #[cfg(not(any(windows, target_os = "android")))]
    let surface = Err(vk::Result::ERROR_EXTENSION_NOT_PRESENT);
    surface.inspect_err(|error| {
        log::error!(target: "Render.Vulkan", "Failed to initialize the surface of a window: {error}");
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_of_messages() {
        use vk::{DebugReportFlagsEXT as Flags, DebugUtilsMessageSeverityFlagsEXT as Severity};
        assert_eq!(utils_level(Severity::WARNING), Level::Info);
        assert_eq!(utils_level(Severity::VERBOSE), Level::Debug);
        assert_eq!(report_level(Flags::INFORMATION), Level::Warn);
        assert_eq!(report_level(Flags::WARNING), Level::Debug);
    }
    #[test]
    fn version_in_the_error() {
        let error = too_old(vk::API_VERSION_1_0, "device");
        assert_eq!(error, "Vulkan 1.1 is required, but only 1.0 is supported by device!");
    }
}
