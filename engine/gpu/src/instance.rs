//! the system's Vulkan library and an instance of it, on any host incl macOS,
//! where Vulkan is MoltenVK over Metal and only shows up to an instance that asks for portable drivers

use ash::vk;
use std::ffi::{c_char, CStr};

/// where macOS keeps a Vulkan library when the loader's own name finds none,
/// Homebrew's on Apple silicon and on Intel, then MoltenVK by itself,
/// a program can start straight from it w/o the loader
#[cfg(target_os = "macos")]
const MACOS_LIBRARIES: [&str; 4] = [
    "/opt/homebrew/lib/libvulkan.1.dylib",
    "/usr/local/lib/libvulkan.1.dylib",
    "/opt/homebrew/lib/libMoltenVK.dylib",
    "/usr/local/lib/libMoltenVK.dylib",
];

/// the MoltenVK Zakuro.app ships w/, in its Frameworks folder, it asks nothing of the computer
#[cfg(target_os = "macos")]
fn bundled() -> Option<std::path::PathBuf> {
    let program = std::env::current_exe().ok()?;
    Some(program.parent()?.parent()?.join("Frameworks/libMoltenVK.dylib"))
}

/// a Vulkan library or driver the user named, by its path
fn library(path: &std::ffi::OsStr) -> Result<ash::Entry, ash::LoadingError> {
    // Android drivers built as a HAL module (Turnip's packages) export only HMI. they have no
    // window surfaces, which the platform's loader adds: enough for a program w/o a window
    #[cfg(target_os = "android")]
    if let Some(entry) = hal::entry(path) {
        return Ok(entry);
    }
    // SAFETY: a Vulkan library the user named, which exports vkGetInstanceProcAddr
    unsafe { ash::Entry::load_from(path) }
}

/// the driver the player picked, once it shows it has a GPU to draw with here: a driver for
/// other GPUs loads and finds none. kept for the process, as one is never unloaded.
fn picked(path: &str) -> Result<ash::Entry, String> {
    static LAST: std::sync::Mutex<Option<(String, ash::Entry)>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, entry)) = last.as_ref().filter(|(of, _)| of == path) {
        return Ok(entry.clone());
    }
    #[cfg(target_os = "android")]
    let entry = adrenotools::entry(path)?;
    #[cfg(not(target_os = "android"))]
    let entry = library(path.as_ref()).map_err(|error| error.to_string())?;
    let application = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
    let instance = new(&entry, &application, &[]).map_err(|error| format!("it makes no instance, {error}"))?;
    // SAFETY: queries on an instance of our own, which nothing outlives
    let draws = unsafe {
        let gpus = instance.enumerate_physical_devices().unwrap_or_default();
        let draws = gpus.iter().any(|&gpu| instance.get_physical_device_properties(gpu).api_version >= vk::API_VERSION_1_3);
        instance.destroy_instance(None);
        draws
    };
    if !draws {
        return Err("it has no Vulkan 1.3 GPU here".to_owned());
    }
    *last = Some((path.to_owned(), entry.clone()));
    Ok(entry)
}

/// the system's Vulkan library by the loader's name, or on macOS the one Zakuro.app ships w/ first,
/// then from where Homebrew and the Vulkan SDK put it
/// the error is the one for the loader's name, which says where it looked
pub(crate) fn entry() -> Result<ash::Entry, ash::LoadingError> {
    // CALAMANSI_VK_DRIVER=path is the driver the player picked, the system's draws when it doesn't load
    let custom = std::env::var("CALAMANSI_VK_DRIVER").unwrap_or_default();
    let custom = custom.trim();
    crate::CUSTOM_DRIVER_FAILED.store(false, std::sync::atomic::Ordering::Relaxed);
    if std::path::Path::new(custom).is_file() {
        match picked(custom) {
            Ok(entry) => {
                log::info!("loaded custom Vulkan driver: {custom}");
                return Ok(entry);
            }
            Err(error) => {
                crate::CUSTOM_DRIVER_FAILED.store(true, std::sync::atomic::Ordering::Relaxed);
                log::warn!("failed to load custom Vulkan driver {custom}, {error}, falling back to system libvulkan")
            }
        }
    }
    // ZAKURO_VULKAN_LIBRARY=path loads that library in the loader's place, a driver such as
    // Mesa's Turnip on its own, for the harness to compare drivers (the Android app loads one
    // through adrenotools, above)
    if let Some(path) = std::env::var_os("ZAKURO_VULKAN_LIBRARY") {
        return library(&path);
    }
    #[cfg(target_os = "macos")]
    if let Some(path) = bundled().filter(|path| path.is_file()) {
        // safe bc it's a Vulkan library at a path of its own
        if let Ok(entry) = unsafe { ash::Entry::load_from(path) } {
            return Ok(entry);
        }
    }
    // safe bc loading the system's Vulkan library is the documented way to start
    let error = match unsafe { ash::Entry::load() } {
        Ok(entry) => return Ok(entry),
        Err(error) => error,
    };
    #[cfg(target_os = "macos")]
    for path in MACOS_LIBRARIES {
        // safe for the same reason, a Vulkan library at a path of its own
        if let Ok(entry) = unsafe { ash::Entry::load_from(path) } {
            return Ok(entry);
        }
    }
    Err(error)
}

/// an instance w/ the extensions given, plus the drivers that implement Vulkan on top of another API (MoltenVK's)
/// when the library lists them apart, like the loader does from 1.3.216 on
pub(crate) fn new(entry: &ash::Entry, application: &vk::ApplicationInfo, extensions: &[*const c_char]) -> ash::prelude::VkResult<ash::Instance> {
    // safe bc it's a query of the library w/ no layer named
    let available = unsafe { entry.enumerate_instance_extension_properties(None) }.unwrap_or_default();
    let portable = available.iter().any(|e| e.extension_name_as_c_str() == Ok(ash::khr::portability_enumeration::NAME));
    let mut extensions = extensions.to_vec();
    let mut flags = vk::InstanceCreateFlags::empty();
    if portable {
        extensions.push(ash::khr::portability_enumeration::NAME.as_ptr());
        flags |= vk::InstanceCreateFlags::ENUMERATE_PORTABILITY_KHR;
    }
    let info = vk::InstanceCreateInfo::default().application_info(application).enabled_extension_names(&extensions).flags(flags);
    // safe bc these are extensions the library lists, the caller's included
    unsafe { entry.create_instance(&info, None) }
}

/// the extension a device made on a GPU has to be made w/ when the GPU only does part of Vulkan (like MoltenVK's), none on any other
pub(crate) fn portability_subset(instance: &ash::Instance, physical: vk::PhysicalDevice) -> Option<&'static CStr> {
    // safe bc it's a query on a GPU of the instance
    let available = unsafe { instance.enumerate_device_extension_properties(physical) }.unwrap_or_default();
    available
        .iter()
        .any(|e| e.extension_name_as_c_str() == Ok(ash::khr::portability_subset::NAME))
        .then_some(ash::khr::portability_subset::NAME)
}

/// the system's Vulkan loader with a driver of the player's in place of the device's, by
/// libadrenotools (android/third_party). an app can't load such a driver itself: it needs
/// libhardware, which apps are kept from, and has no window surfaces of its own.
#[cfg(target_os = "android")]
mod adrenotools {
    use ash::vk;
    use std::ffi::{c_char, c_int, c_void, CStr, CString};

    #[repr(C)]
    struct Symbol {
        file: *const c_char,
        base: *mut c_void,
        name: *const c_char,
        address: *mut c_void,
    }

    extern "C" {
        fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
        fn dladdr(address: *const c_void, symbol: *mut Symbol) -> c_int;
    }

    /// adrenotools_open_libvulkan: dlopen flags, features, a temporary folder (Android 9 only),
    /// the hooks' folder, the driver's folder and name, a folder for file redirection, a GPU mapping.
    type Open = unsafe extern "C" fn(
        c_int,
        c_int,
        *const c_char,
        *const c_char,
        *const c_char,
        *const c_char,
        *const c_char,
        *mut *mut c_void,
    ) -> *mut c_void;

    const RTLD_NOW: c_int = 2;
    const DRIVER_CUSTOM: c_int = 1;

    /// the app's folder of libraries, where this one and the hooks lie.
    fn libraries() -> Option<String> {
        let mut here = Symbol { file: std::ptr::null(), base: std::ptr::null_mut(), name: std::ptr::null(), address: std::ptr::null_mut() };
        // SAFETY: an address in this library, whose name lives as long as it does
        let file = unsafe {
            if dladdr(libraries as fn() -> Option<String> as *const c_void, &mut here) == 0 || here.file.is_null() {
                return None;
            }
            CStr::from_ptr(here.file).to_str().ok()?
        };
        Some(file.rsplit_once('/')?.0.to_owned())
    }

    /// the libraries stay loaded for the process.
    pub(super) fn entry(driver: &str) -> Result<ash::Entry, String> {
        let text = |text: &str| CString::new(text).map_err(|error| error.to_string());
        let (folder, name) = driver.rsplit_once('/').ok_or("its path is not absolute")?;
        // the folder is put before the name as it is
        let (folder, name) = (text(&format!("{folder}/"))?, text(name)?);
        let hooks = text(&libraries().ok_or("the app's libraries were not found")?)?;
        // SAFETY: the function's type is libadrenotools' own (driver.h), and nothing is unloaded,
        // so what is taken from it stays valid
        unsafe {
            let tools = dlopen(c"libadrenotools.so".as_ptr(), RTLD_NOW);
            if tools.is_null() {
                return Err("libadrenotools is not in the app".to_owned());
            }
            let open = dlsym(tools, c"adrenotools_open_libvulkan".as_ptr());
            if open.is_null() {
                return Err("libadrenotools has no adrenotools_open_libvulkan".to_owned());
            }
            let open: Open = std::mem::transmute(open);
            let none = std::ptr::null();
            let vulkan = open(RTLD_NOW, DRIVER_CUSTOM, none, hooks.as_ptr(), folder.as_ptr(), name.as_ptr(), none, std::ptr::null_mut());
            if vulkan.is_null() {
                return Err("libadrenotools could not load it".to_owned());
            }
            let proc = dlsym(vulkan, c"vkGetInstanceProcAddr".as_ptr());
            if proc.is_null() {
                return Err("the Vulkan library has no vkGetInstanceProcAddr".to_owned());
            }
            let get_instance_proc_addr: vk::PFN_vkGetInstanceProcAddr = std::mem::transmute(proc);
            Ok(ash::Entry::from_static_fn(ash::StaticFn { get_instance_proc_addr }))
        }
    }
}

/// an Android Vulkan HAL module opened the way the platform's loader opens it, for
/// library: the module's "vk0" device gives vkGetInstanceProcAddr.
#[cfg(target_os = "android")]
mod hal {
    use ash::vk;
    use std::ffi::{c_char, c_int, c_void};

    extern "C" {
        fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
    }

    /// hardware/libhardware's hw_module_t, as far as its methods.
    #[repr(C)]
    struct Module {
        tag: u32,
        module_api_version: u16,
        hal_api_version: u16,
        id: *const c_char,
        name: *const c_char,
        author: *const c_char,
        methods: *const Methods,
    }

    #[repr(C)]
    struct Methods {
        open: unsafe extern "C" fn(*const Module, *const c_char, *mut *mut Device) -> c_int,
    }

    /// hwvulkan_device_t: hw_device_t, then the three functions.
    #[repr(C)]
    struct Device {
        tag: u32,
        version: u32,
        module: *const Module,
        reserved: [u64; 12],
        close: *const c_void,
        enumerate_instance_extension_properties: *const c_void,
        create_instance: *const c_void,
        get_instance_proc_addr: vk::PFN_vkGetInstanceProcAddr,
    }

    /// the module's entry, none where the library is not a HAL module or does not open.
    /// the library stays loaded for the process.
    pub(super) fn entry(path: &std::ffi::OsStr) -> Option<ash::Entry> {
        let path = std::ffi::CString::new(path.as_encoded_bytes()).ok()?;
        // SAFETY: the library and its HMI are laid out as libhardware's headers say; it is
        // never unloaded, so the functions taken from it stay valid
        unsafe {
            let library = dlopen(path.as_ptr(), 2);
            if library.is_null() {
                return None;
            }
            let module = dlsym(library, c"HMI".as_ptr()) as *const Module;
            if module.is_null() || (*module).methods.is_null() {
                return None;
            }
            let mut device: *mut Device = std::ptr::null_mut();
            if ((*(*module).methods).open)(module, c"vk0".as_ptr(), &mut device) != 0 || device.is_null() {
                log::warn!("the Vulkan HAL module {} did not open", path.to_string_lossy());
                return None;
            }
            log::info!("Vulkan from the HAL module {}", path.to_string_lossy());
            Some(ash::Entry::from_static_fn(ash::StaticFn { get_instance_proc_addr: (*device).get_instance_proc_addr }))
        }
    }
}
