// SPDX-License-Identifier: GPL-3.0-or-later AND MIT
//! Unit `vulkan-shader-preset`: what is used of librashader's C interface, looked up at run time.
//!
//! The declarations are those of `librashader.h` and `librashader_ld.h`, which are under the MIT licence:
//! Copyright 2022 chyyran. librashader itself is MPL-2.0 or GPL-3.0, and is no part of this project.

use ash::vk;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;
use std::sync::OnceLock;

const NAME: &str = if cfg!(windows) { "librashader.dll" } else { "librashader.so" };
/// `LIBRASHADER_CURRENT_ABI`: a library with another one cannot be called.
const ABI: usize = 2;
/// `LIBRASHADER_CURRENT_VERSION`: which fields the options have. Older and newer libraries take them.
pub const VERSION: usize = 5;

/// A preset, a filter chain or an error of the library. Null is none of them.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handle(*mut c_void);
/// SAFETY: the library lets any thread use them, one at a time.
unsafe impl Send for Handle {}
impl Handle {
    pub const NULL: Self = Self(std::ptr::null_mut());

    pub fn is_null(self) -> bool {
        self.0.is_null()
    }
}

/// `libra_device_vk_t`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DeviceHandles {
    pub physical: vk::PhysicalDevice,
    pub instance: vk::Instance,
    pub device: vk::Device,
    pub queue: vk::Queue,
    pub entry: vk::PFN_vkGetInstanceProcAddr,
}
/// `filter_chain_vk_opt_t`
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ChainOptions {
    pub version: usize,
    pub frames_in_flight: u32,
    pub force_no_mipmaps: bool,
    pub use_dynamic_rendering: bool,
    pub disable_cache: bool,
}
/// `libra_image_vk_t`
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageHandle {
    pub handle: vk::Image,
    pub format: vk::Format,
    pub width: u32,
    pub height: u32,
}
/// `frame_vk_opt_t`
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameOptions {
    pub version: usize,
    pub clear_history: bool,
    pub frame_direction: i32,
    pub rotation: u32,
    pub total_subframes: u32,
    pub current_subframe: u32,
    pub aspect_ratio: f32,
    pub frames_per_second: f32,
    /// In milliseconds.
    pub frametime_delta: u32,
    pub color_space: i32,
    pub brightness_nits: f32,
    pub expand_gamut: u32,
    pub gyroscope: [f32; 3],
    pub accelerometer: [f32; 3],
    pub accelerometer_rest: [f32; 3],
}

type Count = unsafe extern "C" fn() -> usize;
pub type CreatePreset = unsafe extern "C" fn(path: *const c_char, out: *mut Handle) -> Handle;
pub type Free = unsafe extern "C" fn(*mut Handle) -> Handle;
pub type CreateChain = unsafe extern "C" fn(
    preset: *mut Handle,
    device: DeviceHandles,
    commands: vk::CommandBuffer,
    options: *const ChainOptions,
    out: *mut Handle,
) -> Handle;
pub type Frame = unsafe extern "C" fn(
    chain: *mut Handle,
    commands: vk::CommandBuffer,
    frame_count: usize,
    image: ImageHandle,
    out: ImageHandle,
    viewport: *const c_void,
    mvp: *const f32,
    options: *const FrameOptions,
) -> Handle;
pub type WriteError = unsafe extern "C" fn(error: Handle, out: *mut *mut c_char) -> i32;
pub type FreeError = unsafe extern "C" fn(*mut Handle) -> i32;
pub type FreeString = unsafe extern "C" fn(*mut *mut c_char) -> i32;

pub(super) static LOADED: OnceLock<Library> = OnceLock::new();

/// The library. It has threads of its own, so it is never unloaded.
pub struct Library {
    pub create_preset: CreatePreset,
    pub free_preset: Free,
    /// Uses the preset up, also where it fails.
    pub create_chain: CreateChain,
    pub frame: Frame,
    pub free_chain: Free,
    pub write_error: WriteError,
    pub free_error: FreeError,
    pub free_string: FreeString,
}

impl Library {
    /// The one that comes with the app. If it is not there it is looked for again at the next call.
    pub fn get() -> Result<&'static Self, String> {
        if let Some(library) = LOADED.get() {
            return Ok(library);
        }
        let library = Self::open(NAME)?;
        Ok(LOADED.get_or_init(|| library))
    }

    pub(super) fn open(name: &str) -> Result<Self, String> {
        // SAFETY: loading it runs nothing that asks for more than any library does.
        let library = unsafe { libloading::Library::new(name) };
        let library = library.map_err(|error| format!("{name} could not be loaded: {error}"))?;
        /// # Safety
        /// `T` must be the type of that function.
        unsafe fn find<T: Copy>(library: &libloading::Library, name: &str) -> Result<T, String> {
            // SAFETY: promised by the caller.
            let found = unsafe { library.get::<T>(name.as_bytes()) };
            found.map(|function| *function).map_err(|_| format!("librashader has no {name}"))
        }
        // SAFETY: the types are those of the C header for this version of the ABI, which is asked for first. That
        // question is the same in all versions.
        let found = unsafe {
            let abi = find::<Count>(&library, "libra_instance_abi_version")?();
            if abi != ABI {
                return Err(format!("{name} has version {abi} of the ABI, not {ABI}"));
            }
            let api = find::<Count>(&library, "libra_instance_api_version")?();
            let found = Self {
                create_preset: find(&library, "libra_preset_create")?,
                free_preset: find(&library, "libra_preset_free")?,
                create_chain: find(&library, "libra_vk_filter_chain_create_deferred")?,
                frame: find(&library, "libra_vk_filter_chain_frame")?,
                free_chain: find(&library, "libra_vk_filter_chain_free")?,
                write_error: find(&library, "libra_error_write")?,
                free_error: find(&library, "libra_error_free")?,
                free_string: find(&library, "libra_error_free_string")?,
            };
            log::info!(target: super::LOG, "Shader presets: librashader loaded, API version {api}");
            found
        };
        std::mem::forget(library);
        Ok(found)
    }

    /// What a function returned. The error is freed.
    pub fn check(&self, mut error: Handle) -> Result<(), String> {
        if error.is_null() {
            return Ok(());
        }
        let mut text = std::ptr::null_mut();
        // SAFETY: an error that nobody else has, and its text until that is freed.
        unsafe {
            (self.write_error)(error, &mut text);
            let message = if text.is_null() {
                "no description".into()
            } else {
                let message = CStr::from_ptr(text).to_string_lossy().into_owned();
                (self.free_string)(&mut text);
                message
            };
            (self.free_error)(&mut error);
            Err(message)
        }
    }

    /// Reads a `.slangp` file and all that it names.
    pub fn read_preset(&self, path: &Path) -> Result<Handle, String> {
        // It takes UTF-8 on every system.
        let path = path.to_str().and_then(|path| CString::new(path).ok()).ok_or("not a path that librashader takes")?;
        let mut preset = Handle::NULL;
        // SAFETY: a string with its end, and a place for the result.
        self.check(unsafe { (self.create_preset)(path.as_ptr(), &mut preset) })?;
        Ok(preset)
    }
}
