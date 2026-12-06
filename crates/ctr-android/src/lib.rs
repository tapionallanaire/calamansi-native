//! `ctr-android`: Pure-Rust JNI bridge for Calamansi Native (`org.calamansi.native3ds`).
//!
//! Wires Peanuts-Native-style on-device Build (AOT ARMv6K+VFPv2 -> AArch64 + Vulkan pipeline
//! pre-warm) and Play (`mmap` native execution + direct `ANativeWindow` 3x Vulkan swapchains).

#![allow(non_snake_case)]

use ctr_recomp::builder::{build_title_package, load_build_manifest};
use ctr_recomp::ncch::inspect_ctr_dump;
use ctr_recomp::profiles::supported_titles;
use ctr_runtime::input::CtrInputState;
use ctr_runtime::{NativeTitleSession, prewarm_vulkan_for_build};
use jni::JNIEnv;
use jni::objects::{JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jfloat, jint, jstring};
use parking_lot::Mutex;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;

#[cfg(target_os = "android")]
mod android_window {
    use libloading::Library;
    use std::ffi::c_void;
    use std::sync::OnceLock;

    type FnFromSurface = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
    type FnRelease = unsafe extern "C" fn(*mut c_void);

    struct LibAndroid {
        _lib: Library,
        from_surface: FnFromSurface,
        release: FnRelease,
    }
    unsafe impl Send for LibAndroid {}
    unsafe impl Sync for LibAndroid {}

    static LIB: OnceLock<Option<LibAndroid>> = OnceLock::new();

    fn get() -> Option<&'static LibAndroid> {
        LIB.get_or_init(|| {
            let lib = unsafe { Library::new("libandroid.so").ok()? };
            let from_surface = unsafe { *lib.get::<FnFromSurface>(b"ANativeWindow_fromSurface\0").ok()? };
            let release = unsafe { *lib.get::<FnRelease>(b"ANativeWindow_release\0").ok()? };
            Some(LibAndroid { _lib: lib, from_surface, release })
        })
        .as_ref()
    }

    pub unsafe fn from_surface(env: *mut c_void, surface: *mut c_void) -> *mut c_void {
        if surface.is_null() {
            return std::ptr::null_mut();
        }
        get().map(|l| unsafe { (l.from_surface)(env, surface) }).unwrap_or(std::ptr::null_mut())
    }

    pub unsafe fn release(win: *mut c_void) {
        if !win.is_null() {
            if let Some(l) = get() {
                unsafe { (l.release)(win) };
            }
        }
    }
}

#[cfg(not(target_os = "android"))]
mod android_window {
    use std::ffi::c_void;
    pub unsafe fn from_surface(_env: *mut c_void, _surface: *mut c_void) -> *mut c_void {
        std::ptr::null_mut()
    }
    pub unsafe fn release(_win: *mut c_void) {}
}

struct SessionHolder {
    session: Option<NativeTitleSession>,
    windows: [*mut c_void; 2],
}

unsafe impl Send for SessionHolder {}

impl SessionHolder {
    fn new() -> Self {
        Self {
            session: None,
            windows: [std::ptr::null_mut(); 2],
        }
    }
}

static STATE: OnceLock<Mutex<SessionHolder>> = OnceLock::new();

fn state() -> &'static Mutex<SessionHolder> {
    STATE.get_or_init(|| Mutex::new(SessionHolder::new()))
}

fn jstr(env: &mut JNIEnv, s: &JString) -> String {
    if s.is_null() {
        return String::new();
    }
    env.get_string(s).map(|v| v.into()).unwrap_or_default()
}

fn ret_jstr(env: &JNIEnv, s: &str) -> jstring {
    env.new_string(s)
        .map(|v| v.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeGetSupportedTitlesJson(
    env: JNIEnv,
    _cls: JClass,
) -> jstring {
    let json = serde_json::to_string(&supported_titles()).unwrap_or_else(|_| "[]".to_owned());
    ret_jstr(&env, &json)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeInspectDumpJson(
    mut env: JNIEnv,
    _cls: JClass,
    dump_path: JString,
) -> jstring {
    let path_s = jstr(&mut env, &dump_path);
    let out = match inspect_ctr_dump(&PathBuf::from(&path_s)) {
        Ok(info) => serde_json::to_string(&info).unwrap_or_else(|_| "{}".to_owned()),
        Err(e) => serde_json::json!({ "error": format!("{e:#}") }).to_string(),
    };
    ret_jstr(&env, &out)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeGetBuildManifestJson(
    mut env: JNIEnv,
    _cls: JClass,
    build_dir: JString,
) -> jstring {
    let dir_s = jstr(&mut env, &build_dir);
    let out = match load_build_manifest(&PathBuf::from(&dir_s)) {
        Ok(m) => serde_json::to_string(&m).unwrap_or_default(),
        Err(_) => String::new(),
    };
    ret_jstr(&env, &out)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeBuildTitle(
    mut env: JNIEnv,
    _cls: JClass,
    dump_path: JString,
    build_dir: JString,
    custom_driver_path: JString,
    bundled_keys: JString,
    progress_cb: JObject,
) -> jstring {
    let dump_s = jstr(&mut env, &dump_path);
    let out_s = jstr(&mut env, &build_dir);
    let drv_s = jstr(&mut env, &custom_driver_path);
    let keys_s = jstr(&mut env, &bundled_keys);
    let drv_pb = if drv_s.is_empty() { None } else { Some(PathBuf::from(&drv_s)) };
    let keys_opt = if keys_s.is_empty() { None } else { Some(keys_s.as_str()) };

    let mut emit_progress = |pct: i32, msg: &str| {
        if !progress_cb.is_null() {
            if let Ok(jmsg) = env.new_string(msg) {
                let _ = env.call_method(
                    &progress_cb,
                    "onProgress",
                    "(ILjava/lang/String;)V",
                    &[JValue::Int(pct), JValue::Object(&jmsg)],
                );
                let _ = env.exception_clear();
            }
        }
    };

    let build_res = build_title_package(&PathBuf::from(&dump_s), &PathBuf::from(&out_s), |p| {
        emit_progress(p.pct as i32, &p.detail);
    });

    let out_json = match build_res {
        Ok(mut manifest) => {
            emit_progress(92, "Pre-warming 3x Vulkan pipeline cache (zero stutter)...");
            match prewarm_vulkan_for_build(&PathBuf::from(&out_s), drv_pb.as_deref(), keys_opt) {
                Ok(n) => {
                    manifest.vk_prewarmed_pipelines = n;
                    emit_progress(100, &format!("Ready! Pre-warmed {n} Vulkan pipelines."));
                }
                Err(e) => {
                    emit_progress(100, &format!("AOT built (Vulkan pre-warm deferred: {e})"));
                }
            }
            serde_json::to_string(&manifest).unwrap_or_else(|_| "{}".to_owned())
        }
        Err(e) => serde_json::json!({ "error": format!("{e:#}") }).to_string(),
    };

    ret_jstr(&env, &out_json)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeStartSession(
    mut env: JNIEnv,
    _cls: JClass,
    build_dir: JString,
    save_root: JString,
    custom_driver_path: JString,
    res_scale: jint,
    swap_screens: jboolean,
    bundled_keys: JString,
) -> jstring {
    let dir_s = jstr(&mut env, &build_dir);
    let save_s = jstr(&mut env, &save_root);
    let drv_s = jstr(&mut env, &custom_driver_path);
    let keys_s = jstr(&mut env, &bundled_keys);
    let drv_pb = if drv_s.is_empty() { None } else { Some(PathBuf::from(&drv_s)) };
    let keys_opt = if keys_s.is_empty() { None } else { Some(keys_s.as_str()) };

    let mut holder = state().lock();
    if let Some(old) = holder.session.take() {
        old.save_caches();
        drop(old);
    }
    for w in &mut holder.windows {
        unsafe { android_window::release(*w) };
        *w = std::ptr::null_mut();
    }

    let out = match NativeTitleSession::launch(
        &PathBuf::from(&dir_s),
        &PathBuf::from(&save_s),
        drv_pb.as_deref(),
        res_scale.clamp(1, 4) as u32,
        swap_screens != 0,
        keys_opt,
    ) {
        Ok(sess) => {
            let stats = serde_json::to_string(&sess.stats()).unwrap_or_else(|_| "{}".to_owned());
            holder.session = Some(sess);
            stats
        }
        Err(e) => serde_json::json!({ "error": format!("{e:#}") }).to_string(),
    };
    ret_jstr(&env, &out)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetSurface(
    env: JNIEnv,
    _cls: JClass,
    slot: jint,
    surface: JObject,
    width: jint,
    height: jint,
) {
    if !(0..=1).contains(&slot) {
        return;
    }
    let idx = slot as usize;
    let mut holder = state().lock();

    // Detach old swapchain BEFORE releasing old ANativeWindow (Vulkan WSI spec!)
    if let Some(sess) = holder.session.as_mut() {
        let _ = sess.set_android_surface(idx, std::ptr::null_mut(), 0, 0);
    }
    if !holder.windows[idx].is_null() {
        unsafe { android_window::release(holder.windows[idx]) };
        holder.windows[idx] = std::ptr::null_mut();
    }

    if !surface.is_null() && width > 0 && height > 0 {
        let win = unsafe {
            android_window::from_surface(env.get_raw() as *mut c_void, surface.as_raw() as *mut c_void)
        };
        if !win.is_null() {
            holder.windows[idx] = win;
            if let Some(sess) = holder.session.as_mut() {
                let _ = sess.set_android_surface(idx, win, width as u32, height as u32);
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeStepFrame(
    _env: JNIEnv,
    _cls: JClass,
    buttons_mask: jint,
    stick_x: jfloat,
    stick_y: jfloat,
    cstick_x: jfloat,
    cstick_y: jfloat,
    touch_pressed: jboolean,
    touch_x: jint,
    touch_y: jint,
) {
    let mut holder = state().lock();
    if let Some(sess) = holder.session.as_mut() {
        sess.step_frame(CtrInputState {
            buttons_mask: buttons_mask as u32,
            stick_x,
            stick_y,
            cstick_x,
            cstick_y,
            touch_pressed: touch_pressed != 0,
            touch_x: touch_x.clamp(0, 319) as u16,
            touch_y: touch_y.clamp(0, 239) as u16,
        });
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetResScale(
    _env: JNIEnv,
    _cls: JClass,
    scale: jint,
) {
    let mut holder = state().lock();
    if let Some(sess) = holder.session.as_mut() {
        sess.set_resolution_scale(scale.clamp(1, 4) as u32);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetSwapScreens(
    _env: JNIEnv,
    _cls: JClass,
    swap: jboolean,
) {
    let mut holder = state().lock();
    if let Some(sess) = holder.session.as_mut() {
        sess.set_swap_screens(swap != 0);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeGetStatsJson(
    env: JNIEnv,
    _cls: JClass,
) -> jstring {
    let holder = state().lock();
    let json = match holder.session.as_ref() {
        Some(sess) => serde_json::to_string(&sess.stats()).unwrap_or_else(|_| "{}".to_owned()),
        None => "{}".to_owned(),
    };
    ret_jstr(&env, &json)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeStopSession(
    _env: JNIEnv,
    _cls: JClass,
) {
    let mut holder = state().lock();
    if let Some(sess) = holder.session.take() {
        sess.save_caches();
        drop(sess);
    }
    for w in &mut holder.windows {
        unsafe { android_window::release(*w) };
        *w = std::ptr::null_mut();
    }
}
