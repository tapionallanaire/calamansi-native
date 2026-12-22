//! `ctr-android`: Pure-Rust JNI bridge for Calamansi Native (`org.calamansi.native3ds`).
//!
//! Connects Android Kotlin launcher + dual-screen GameActivity + on-device LLVM 18.1.8 builder
//! to `ctr-runtime` (Zakuro v0.2.33 + 3dsrecomp v9 + Vulkan 1.3 dual-screen + AAudio WSOLA).

#![allow(non_snake_case)]

use ctr_runtime::builder::{
    build_title_package, inspect_ctr_dump, judge_android_device, load_build_manifest,
};
use ctr_runtime::profiles::supported_titles;
use ctr_runtime::{CtrInputState, NativeTitleSession};
use jni::objects::{JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jfloat, jint, jstring};
use jni::JNIEnv;
use parking_lot::Mutex;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

#[cfg(target_os = "android")]
mod android_log {
    use libloading::Library;
    use log::{Level, LevelFilter, Log, Metadata, Record};
    use std::ffi::{c_char, c_int, CString};
    use std::sync::OnceLock;

    type FnLogWrite = unsafe extern "C" fn(c_int, *const c_char, *const c_char) -> c_int;

    struct Logger {
        _lib: Library,
        write: FnLogWrite,
    }
    unsafe impl Send for Logger {}
    unsafe impl Sync for Logger {}

    impl Log for Logger {
        fn enabled(&self, metadata: &Metadata) -> bool {
            metadata.level() <= Level::Info && !metadata.target().starts_with("cranelift")
        }
        fn log(&self, record: &Record) {
            if !self.enabled(record.metadata()) {
                return;
            }
            let prio = match record.level() {
                Level::Error => 6,
                Level::Warn => 5,
                Level::Info => 4,
                Level::Debug => 3,
                Level::Trace => 2,
            };
            let msg = format!("[{}] {}", record.target(), record.args());
            if let Ok(cmsg) = CString::new(msg.replace('\0', " ")) {
                unsafe {
                    (self.write)(prio, c"CalamansiNative".as_ptr(), cmsg.as_ptr());
                }
            }
        }
        fn flush(&self) {}
    }

    static INIT: OnceLock<()> = OnceLock::new();

    pub fn init() {
        INIT.get_or_init(|| {
            if let Ok(lib) = unsafe { Library::new("liblog.so") } {
                if let Ok(sym) = unsafe { lib.get::<FnLogWrite>(b"__android_log_write\0") } {
                    let write = *sym;
                    let logger = Box::leak(Box::new(Logger { _lib: lib, write }));
                    let _ = log::set_logger(logger);
                    log::set_max_level(LevelFilter::Info);
                }
            }
        });
    }
}

#[cfg(not(target_os = "android"))]
mod android_log {
    pub fn init() {}
}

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
            let from_surface =
                unsafe { *lib.get::<FnFromSurface>(b"ANativeWindow_fromSurface\0").ok()? };
            let release = unsafe { *lib.get::<FnRelease>(b"ANativeWindow_release\0").ok()? };
            Some(LibAndroid {
                _lib: lib,
                from_surface,
                release,
            })
        })
        .as_ref()
    }

    pub unsafe fn from_surface(env: *mut c_void, surface: *mut c_void) -> *mut c_void {
        if surface.is_null() {
            return std::ptr::null_mut();
        }
        get()
            .map(|l| unsafe { (l.from_surface)(env, surface) })
            .unwrap_or(std::ptr::null_mut())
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
    window_sizes: [(u32, u32); 2],
}

unsafe impl Send for SessionHolder {}

impl SessionHolder {
    fn new() -> Self {
        Self {
            session: None,
            windows: [std::ptr::null_mut(); 2],
            window_sizes: [(0, 0); 2],
        }
    }
}

static STATE: OnceLock<Mutex<SessionHolder>> = OnceLock::new();
static BUILD_CANCEL: AtomicBool = AtomicBool::new(false);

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
    android_log::init();
    let json = serde_json::to_string(&supported_titles()).unwrap_or_else(|_| "[]".to_owned());
    ret_jstr(&env, &json)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeGetEnvSwitchesJson(
    env: JNIEnv,
    _cls: JClass,
) -> jstring {
    android_log::init();
    let json = serde_json::to_string(&ctr_runtime::gates::env_switch_registry())
        .unwrap_or_else(|_| "{}".to_owned());
    ret_jstr(&env, &json)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeJudgeDeviceJson(
    env: JNIEnv,
    _cls: JClass,
) -> jstring {
    android_log::init();
    let json = serde_json::to_string(&judge_android_device()).unwrap_or_else(|_| "{}".to_owned());
    ret_jstr(&env, &json)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeInspectDumpJson(
    mut env: JNIEnv,
    _cls: JClass,
    dump_path: JString,
) -> jstring {
    android_log::init();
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
    android_log::init();
    let dir_s = jstr(&mut env, &build_dir);
    let out = match load_build_manifest(&PathBuf::from(&dir_s)) {
        Ok(m) => serde_json::to_string(&m).unwrap_or_default(),
        Err(_) => String::new(),
    };
    ret_jstr(&env, &out)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeCancelBuild(
    _env: JNIEnv,
    _cls: JClass,
) {
    BUILD_CANCEL.store(true, Ordering::Relaxed);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeBuildTitle(
    mut env: JNIEnv,
    _cls: JClass,
    dump_path: JString,
    build_dir: JString,
    titles_dir: JString,
    llvm_dir: JString,
    jobs: jint,
    progress_cb: JObject,
) -> jstring {
    android_log::init();
    BUILD_CANCEL.store(false, Ordering::Relaxed);

    let dump_s = jstr(&mut env, &dump_path);
    let out_s = jstr(&mut env, &build_dir);
    let titles_s = jstr(&mut env, &titles_dir);
    let llvm_s = jstr(&mut env, &llvm_dir);

    let titles_pb = if titles_s.is_empty() {
        None
    } else {
        Some(PathBuf::from(&titles_s))
    };
    let llvm_pb = if llvm_s.is_empty() {
        None
    } else {
        Some(PathBuf::from(&llvm_s))
    };
    let jobs_opt = if jobs > 0 { Some(jobs as usize) } else { None };

    let vm = env.get_java_vm().ok();
    let cb_ref = if !progress_cb.is_null() {
        env.new_global_ref(&progress_cb).ok()
    } else {
        None
    };

    let build_res = build_title_package(
        &PathBuf::from(&dump_s),
        &PathBuf::from(&out_s),
        titles_pb.as_deref(),
        llvm_pb.as_deref(),
        jobs_opt,
        Some(&BUILD_CANCEL),
        |p| {
            if let (Some(vm), Some(cb)) = (&vm, &cb_ref) {
                if let Ok(mut guard) = vm.attach_current_thread() {
                    if let Ok(jmsg) = guard.new_string(&p.detail) {
                        let _ = guard.call_method(
                            cb.as_obj(),
                            "onProgress",
                            "(ILjava/lang/String;)V",
                            &[JValue::Int(p.pct as i32), JValue::Object(&jmsg)],
                        );
                        let _ = guard.exception_clear();
                    }
                }
            }
        },
    );

    let out_json = match build_res {
        Ok(manifest) => serde_json::to_string(&manifest).unwrap_or_else(|_| "{}".to_owned()),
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
    primary_surface: JObject,
    primary_w: jint,
    primary_h: jint,
) -> jstring {
    android_log::init();
    let dir_s = jstr(&mut env, &build_dir);
    let save_s = jstr(&mut env, &save_root);
    let drv_s = jstr(&mut env, &custom_driver_path);
    let drv_pb = if drv_s.is_empty() {
        None
    } else {
        Some(PathBuf::from(&drv_s))
    };

    let mut holder = state().lock();
    if let Some(old) = holder.session.take() {
        old.save_caches();
        drop(old);
    }
    // Preserve slot 1 if BottomScreenPresentation already attached before launch!
    if !holder.windows[0].is_null() {
        unsafe { android_window::release(holder.windows[0]) };
        holder.windows[0] = std::ptr::null_mut();
        holder.window_sizes[0] = (0, 0);
    }

    let primary_win = if !primary_surface.is_null() && primary_w > 0 && primary_h > 0 {
        let win = unsafe {
            android_window::from_surface(
                env.get_raw() as *mut c_void,
                primary_surface.as_raw() as *mut c_void,
            )
        };
        holder.windows[0] = win;
        holder.window_sizes[0] = (primary_w as u32, primary_h as u32);
        win
    } else {
        std::ptr::null_mut()
    };

    let out = match NativeTitleSession::launch(
        &PathBuf::from(&dir_s),
        &PathBuf::from(&save_s),
        drv_pb.as_deref(),
        res_scale.clamp(1, 4) as u32,
        swap_screens != 0,
        primary_win,
        primary_w.max(0) as u32,
        primary_h.max(0) as u32,
    ) {
        Ok(mut sess) => {
            if !holder.windows[1].is_null() && holder.window_sizes[1].0 > 0 && holder.window_sizes[1].1 > 0 {
                let (sw, sh) = holder.window_sizes[1];
                if let Err(e) = sess.set_android_surface(1, holder.windows[1], sw, sh) {
                    log::error!("late attach of secondary surface failed: {e:#}");
                }
            }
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
        holder.window_sizes[idx] = (0, 0);
    }

    if !surface.is_null() && width > 0 && height > 0 {
        let win = unsafe {
            android_window::from_surface(
                env.get_raw() as *mut c_void,
                surface.as_raw() as *mut c_void,
            )
        };
        if !win.is_null() {
            holder.windows[idx] = win;
            holder.window_sizes[idx] = (width as u32, height as u32);
            if let Some(sess) = holder.session.as_mut() {
                if let Err(e) = sess.set_android_surface(idx, win, width as u32, height as u32) {
                    log::error!("set_android_surface(slot={idx}) failed: {e:#}");
                }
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
    tilt_x: jfloat,
    tilt_y: jfloat,
) {
    let mut holder = state().lock();
    if let Some(sess) = holder.session.as_mut() {
        let _ = sess.step_frame(CtrInputState {
            buttons_mask: buttons_mask as u32,
            stick_x,
            stick_y,
            cstick_x,
            cstick_y,
            touch_pressed: touch_pressed != 0,
            touch_x: touch_x.clamp(0, 319) as u16,
            touch_y: touch_y.clamp(0, 239) as u16,
            tilt_x,
            tilt_y,
        });
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeGetKeyboardPromptJson(
    env: JNIEnv,
    _cls: JClass,
) -> jstring {
    let holder = state().lock();
    let json = holder
        .session
        .as_ref()
        .and_then(|s| s.keyboard_prompt())
        .and_then(|p| serde_json::to_string(&p).ok())
        .unwrap_or_default();
    ret_jstr(&env, &json)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeAnswerKeyboard(
    mut env: JNIEnv,
    _cls: JClass,
    text: JString,
    button: jint,
) {
    let t = jstr(&mut env, &text);
    let mut holder = state().lock();
    if let Some(sess) = holder.session.as_mut() {
        sess.answer_keyboard(&t, button.max(0) as usize);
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
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetAntiAliasing(
    _env: JNIEnv,
    _cls: JClass,
    mode: jint,
) {
    let mut holder = state().lock();
    if let Some(sess) = holder.session.as_mut() {
        sess.set_anti_aliasing(mode.max(0) as u32);
    }
}

/// native60: 1 on, 0 off, -1 as the game's profile has it
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetPokemonOptions(
    _env: JNIEnv,
    _cls: JClass,
    native60: jint,
    start_skip: jboolean,
) {
    // under the lock the game runs with: its code reads these from the environment
    let _holder = state().lock();
    ctr_runtime::pokemon60::choose((native60 >= 0).then_some(native60 != 0), start_skip != 0);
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
    holder.window_sizes = [(0, 0); 2];
}
