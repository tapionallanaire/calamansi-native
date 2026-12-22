//! The app's functions a game's handwritten overrides (`titles/<id>/overrides`) call.
//!
//! A game's library is linked on the device without a C library, so it can call neither dlsym nor
//! sinf. Each override names what it needs as an exported function pointer called
//! `calamansi_<function>`, null until `bind` fills it at launch, and does without while it is null.

use libloading::Library;
use std::ffi::c_void;
use std::path::Path;

extern "C" fn sinf(x: f32) -> f32 {
    x.sin()
}

extern "C" fn cosf(x: f32) -> f32 {
    x.cos()
}

extern "C" fn asinf(x: f32) -> f32 {
    x.asin()
}

/// Android's `__android_log_print`, null where there is none.
fn log_print() -> *const c_void {
    #[cfg(target_os = "android")]
    {
        // SAFETY: liblog runs nothing when loaded, and stays loaded for the app's life (the app's
        // own logger keeps it too)
        unsafe {
            if let Ok(library) = Library::new("liblog.so") {
                let print = library.get::<*const c_void>(b"__android_log_print").map_or(std::ptr::null(), |symbol| *symbol);
                std::mem::forget(library);
                return print;
            }
        }
    }
    std::ptr::null()
}

/// Gives the library at `path`, which the engine has already loaded, the functions it names.
/// Gives how many it asked for.
pub fn bind(path: &Path) -> Result<usize, String> {
    let functions: [(&str, *const c_void); 9] = [
        ("calamansi_sinf", sinf as *const c_void),
        ("calamansi_cosf", cosf as *const c_void),
        ("calamansi_asinf", asinf as *const c_void),
        ("calamansi_log_print", log_print()),
        ("calamansi_bonus_box", crate::awakening::bonus_box as *const c_void),
        ("calamansi_recall_entries", crate::recall::entries as *const c_void),
        ("calamansi_recall_go", crate::recall::go as *const c_void),
        ("calamansi_recall_command", crate::recall::command as *const c_void),
        ("calamansi_recall_uses", crate::recall::uses as *const c_void),
    ];
    // SAFETY: the loader gives back the image the engine loaded from this path. The symbols are
    // the overrides' own function pointers, of the types written beside them there, and none of
    // the game's code runs yet.
    unsafe {
        let library = Library::new(path).map_err(|e| e.to_string())?;
        let mut bound = 0;
        for (name, function) in functions {
            if let Ok(place) = library.get::<*mut *const c_void>(name.as_bytes()) {
                **place = function;
                bound += 1;
            }
        }
        Ok(bound)
    }
}
