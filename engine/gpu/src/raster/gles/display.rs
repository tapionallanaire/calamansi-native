//! the EGL context the renderer draws in, offscreen: the pictures are read
//! back and shown by the app's own presenter. Taken from Pocket Native's
//! display.rs without its panel, KMS, Wayland and SDL output for Linux
//! handhelds.
//!
//! From Pocket Native (github.com/whovian64/pocket-native, at 35d84e5),
//! Copyright (c) 2026 fearkov, Copyright (c) 2026 whovian, MIT License;
//! notice in android/app/src/main/assets/licenses/POCKET-NATIVE.txt.

use super::*;

/// the system's EGL and GLES on Android and Linux; on Windows ANGLE's, for
/// testing on the desktop, found on PATH.
#[cfg(not(windows))]
const EGL_LIBRARIES: &[&str] = &["libEGL.so.1", "libEGL.so"];
#[cfg(not(windows))]
const GLES_LIBRARIES: &[&str] = &["libGLESv2.so.2", "libGLESv2.so"];
#[cfg(windows)]
const EGL_LIBRARIES: &[&str] = &["libEGL.dll"];
#[cfg(windows)]
const GLES_LIBRARIES: &[&str] = &["libGLESv2.dll"];

pub(super) struct Egl {
    pub(super) libraries: (libloading::Library, Option<libloading::Library>),
    pub(super) egl: egl::Egl,
    pub(super) display: egl::types::EGLDisplay,
    pub(super) config: egl::types::EGLConfig,
    pub(super) context: egl::types::EGLContext,
}

// SAFETY: EGL's entry points can be called from any thread, and the handles
// here are only read once made
unsafe impl Send for Egl {}
unsafe impl Sync for Egl {}

/// glDrawRangeElementsBaseVertex, which glow does not wrap, as the loader
/// found it.
pub(super) static DRAW_RANGE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub(super) fn remember(name: &str, address: *const c_void) -> *const c_void {
    if name == "glDrawRangeElementsBaseVertex" {
        DRAW_RANGE.store(address as usize, std::sync::atomic::Ordering::Relaxed);
    }
    if let Some(index) = PIPELINE_NAMES.iter().position(|&wanted| wanted == name) {
        PIPELINE_FNS[index].store(address as usize, std::sync::atomic::Ordering::Relaxed);
    }
    address
}

pub(super) fn symbol(library: &libloading::Library, name: &str) -> *const c_void {
    let Ok(name) = CString::new(name) else { return std::ptr::null() };
    // SAFETY: the symbol is only read as an address
    unsafe { library.get::<*const c_void>(name.as_bytes_with_nul()).map_or(std::ptr::null(), |symbol| *symbol) }
}

/// the first of the names that loads, else why the first did not.
pub(super) fn open(names: &[&str]) -> Result<libloading::Library, String> {
    let mut first = None;
    for name in names {
        // SAFETY: loading the system's EGL and GLES libraries runs their
        // initializers, which is what using them takes
        match unsafe { libloading::Library::new(name) } {
            Ok(library) => return Ok(library),
            Err(why) => _ = first.get_or_insert(why.to_string()),
        }
    }
    Err(first.unwrap_or_default())
}

impl Egl {
    pub(super) fn new() -> Result<(Egl, glow::Context), String> {
        let library = open(EGL_LIBRARIES).map_err(|why| format!("could not load libEGL, {why}"))?;
        let gles = open(GLES_LIBRARIES).ok();
        let loaded = egl::Egl::load_with(|name| symbol(&library, name));
        // SAFETY: plain EGL calls with attribute lists that end in NONE and
        // live as long as each call
        unsafe {
            let display = loaded.GetDisplay(egl::DEFAULT_DISPLAY);
            let (mut major, mut minor) = (0, 0);
            if display.is_null() || loaded.Initialize(display, &mut major, &mut minor) == 0 {
                return Err(format!("could not initialize EGL, 0x{:X}", loaded.GetError()));
            }
            loaded.BindAPI(egl::OPENGL_ES_API);
            let mut config = std::ptr::null();
            let mut pbuffer = false;
            for surface_type in [egl::PBUFFER_BIT, 0] {
                let attributes = [
                    egl::RENDERABLE_TYPE as i32,
                    egl::OPENGL_ES3_BIT as i32,
                    egl::SURFACE_TYPE as i32,
                    surface_type as i32,
                    egl::NONE as i32,
                ];
                let mut count = 0;
                if loaded.ChooseConfig(display, attributes.as_ptr(), &mut config, 1, &mut count) != 0 && count > 0 {
                    pbuffer = surface_type != 0;
                    break;
                }
                config = std::ptr::null();
            }
            if config.is_null() {
                return Err("no EGL config for OpenGL ES 3".into());
            }
            let context_attributes = [egl::CONTEXT_CLIENT_VERSION as i32, 3, egl::CONTEXT_MINOR_VERSION as i32, 1, egl::NONE as i32];
            let context = loaded.CreateContext(display, config, egl::NO_CONTEXT, context_attributes.as_ptr());
            if context.is_null() {
                return Err(format!("could not create an OpenGL ES 3.1 context, 0x{:X}", loaded.GetError()));
            }
            let surface_attributes = [egl::WIDTH as i32, 16, egl::HEIGHT as i32, 16, egl::NONE as i32];
            let surface = match pbuffer {
                true => loaded.CreatePbufferSurface(display, config, surface_attributes.as_ptr()),
                false => egl::NO_SURFACE,
            };
            if loaded.MakeCurrent(display, surface, surface, context) == 0 {
                return Err(format!("could not make the context current, 0x{:X}", loaded.GetError()));
            }
            let gl = glow::Context::from_loader_function(|name| {
                let direct = gles.as_ref().map_or(std::ptr::null(), |gles| symbol(gles, name));
                if !direct.is_null() {
                    return remember(name, direct);
                }
                let Ok(c_name) = CString::new(name) else { return std::ptr::null() };
                remember(name, loaded.GetProcAddress(c_name.as_ptr()) as *const c_void)
            });
            Ok((Egl { libraries: (library, gles), egl: loaded, display, config, context }, gl))
        }
    }

    pub(super) fn shared_context(&self) -> Option<glow::Context> {
        // SAFETY: plain EGL calls with attribute lists that end in NONE and
        // live as long as each call
        unsafe {
            let attributes = [egl::CONTEXT_CLIENT_VERSION as i32, 3, egl::CONTEXT_MINOR_VERSION as i32, 1, egl::NONE as i32];
            let context = self.egl.CreateContext(self.display, self.config, self.context, attributes.as_ptr());
            if context.is_null() {
                log::warn!("no context to compile shaders in, 0x{:X}", self.egl.GetError());
                return None;
            }
            let mut current = self.egl.MakeCurrent(self.display, egl::NO_SURFACE, egl::NO_SURFACE, context) != 0;
            if !current {
                let size = [egl::WIDTH as i32, 16, egl::HEIGHT as i32, 16, egl::NONE as i32];
                let surface = self.egl.CreatePbufferSurface(self.display, self.config, size.as_ptr());
                current = !surface.is_null() && self.egl.MakeCurrent(self.display, surface, surface, context) != 0;
            }
            if !current {
                log::warn!("could not make the context to compile shaders in current, 0x{:X}", self.egl.GetError());
                self.egl.DestroyContext(self.display, context);
                return None;
            }
            let gles = self.libraries.1.as_ref();
            Some(glow::Context::from_loader_function(|name| {
                let direct = gles.map_or(std::ptr::null(), |gles| symbol(gles, name));
                if !direct.is_null() {
                    return direct;
                }
                let Ok(c_name) = CString::new(name) else { return std::ptr::null() };
                self.egl.GetProcAddress(c_name.as_ptr()) as *const c_void
            }))
        }
    }
}
