//! `ctr-android`: Pure-Rust JNI bridge for Calamansi Native (`org.calamansi.native3ds`).
//!
//! Connects Android Kotlin launcher + dual-screen GameActivity + on-device LLVM 18.1.8 builder
//! to `ctr-runtime` (Zakuro v0.2.33 + 3dsrecomp v9 + Vulkan 1.3 dual-screen + AAudio WSOLA).

#![allow(non_snake_case)]

#[cfg(any(target_os = "android", test))]
mod log_level;
mod awakening;
mod content;
mod emulation;
mod input;
mod performance;
mod screens;
mod session;
mod states;
mod warmup;
mod options;
mod capture;
mod framegen;
mod wireless;

use ctr_runtime::builder::{
    build_title_package, inspect_ctr_dump, judge_android_device, load_build_manifest, outdated, BuildRequest,
};
use ctr_runtime::profiles::supported_titles;
use ctr_runtime::toolchain::Toolchain;
use ctr_runtime::{CtrInputState, NativeTitleSession, NeedsBuild};
use jni::objects::{JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jfloat, jint, jlong, jstring};
use jni::JNIEnv;
use parking_lot::Mutex;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

mod flight;

#[cfg(target_os = "android")]
mod movie_codec;
#[cfg(target_os = "android")]
mod movie_import;
#[cfg(any(target_os = "android", test))]
mod movie_layout;

#[cfg(target_os = "android")]
mod android_log {
    use libloading::Library;
    use log::{Level, Log, Metadata, Record};
    use std::ffi::{c_char, c_int, CString};
    use std::sync::OnceLock;

    type FnLogWrite = unsafe extern "C" fn(c_int, *const c_char, *const c_char) -> c_int;

    struct Logger {
        _lib: Library,
        write: FnLogWrite,
        filter: crate::log_level::Filter,
        floor: c_int,
    }
    unsafe impl Send for Logger {}
    unsafe impl Sync for Logger {}

    impl Log for Logger {
        fn enabled(&self, metadata: &Metadata) -> bool {
            metadata.level() <= self.filter.level(metadata.target())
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
            }
            .max(self.floor);
            let msg = format!("[{}] {}", record.target(), record.args());
            crate::flight::record(&msg);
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
                    let (filter, floor) = crate::log_level::from_properties();
                    let most = filter.most();
                    let logger = Box::leak(Box::new(Logger { _lib: lib, write, filter, floor }));
                    let _ = log::set_logger(logger);
                    log::set_max_level(most);
                    crate::session::log_panics();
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
    /// the top and the bottom screen's surfaces, with the generation of the view each is of
    windows: [Option<(i32, session::Window)>; 2],
}

impl SessionHolder {
    fn new() -> Self {
        Self {
            session: None,
            windows: [None, None],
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
    let json = session::caught(|| Ok(serde_json::to_string(&judge_android_device())?)).unwrap_or_else(|_| "{}".to_owned());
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
    let out = match session::caught(|| inspect_ctr_dump(&PathBuf::from(&path_s))) {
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
    let dir = PathBuf::from(&dir_s);
    let out = match session::caught(|| load_build_manifest(&dir)) {
        Ok(m) => serde_json::to_string(&m).unwrap_or_default(),
        // built, but not to be started: the launcher says why and offers a rebuild
        Err(_) => outdated(&dir).map(|why| serde_json::json!({ "outdated": why }).to_string()).unwrap_or_default(),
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
    title_id: JString,
    save_root: JString,
    llvm_dir: JString,
    sysroot_dir: JString,
    jobs: jint,
    progress_cb: JObject,
) -> jstring {
    android_log::init();
    BUILD_CANCEL.store(false, Ordering::Relaxed);

    let dump = PathBuf::from(jstr(&mut env, &dump_path));
    let out_dir = PathBuf::from(jstr(&mut env, &build_dir));
    let title_id = jstr(&mut env, &title_id);
    let data_dir = PathBuf::from(jstr(&mut env, &save_root));
    let llvm = PathBuf::from(jstr(&mut env, &llvm_dir));
    let toolchain = Toolchain::on_device(&llvm, &PathBuf::from(jstr(&mut env, &sysroot_dir)));

    let vm = env.get_java_vm().ok();
    let cb_ref = if !progress_cb.is_null() {
        env.new_global_ref(&progress_cb).ok()
    } else {
        None
    };

    let build_res = session::caught(|| {
        let title_id = u64::from_str_radix(&title_id, 16).map_err(|_| anyhow::anyhow!("{title_id} is not a title ID"))?;
        let update = ctr_runtime::content::laid(&data_dir, title_id)?.update;
        build_title_package(
            &BuildRequest {
                title_id: Some(title_id),
                update: update.as_deref(),
                mods_dir: Some(&data_dir),
                toolchain: Some(&toolchain),
                jobs: usize::try_from(jobs).ok().filter(|&jobs| jobs > 0),
                cancel: Some(&BUILD_CANCEL),
                ..BuildRequest::new(&dump, &out_dir)
            },
            |p| {
                if let (Some(vm), Some(cb)) = (&vm, &cb_ref) {
                    if let Ok(mut guard) = vm.attach_current_thread() {
                        if let Ok(jmsg) = guard.new_string(&p.detail) {
                            let _ = guard.call_method(
                                cb.as_obj(),
                                "onProgress",
                                "(ILjava/lang/String;I)V",
                                &[
                                    JValue::Int(p.pct as i32),
                                    JValue::Object(&jmsg),
                                    JValue::Int(p.seconds_left.map_or(-1, |seconds| seconds as i32)),
                                ],
                            );
                            let _ = guard.exception_clear();
                        }
                    }
                }
            },
        )
    });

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

    // HD movies the player imported are decoded with MediaCodec
    #[cfg(target_os = "android")]
    movie_codec::install();
    let started = session::start(|window, width, height| {
        NativeTitleSession::launch(
            &PathBuf::from(&dir_s),
            &PathBuf::from(&save_s),
            drv_pb.as_deref(),
            res_scale.clamp(1, 4) as u32,
            swap_screens != 0,
            window,
            width,
            height,
        )
    });
    let out = started.unwrap_or_else(|e| {
        serde_json::json!({ "error": format!("{e:#}"), "rebuild": e.is::<NeedsBuild>() }).to_string()
    });
    ret_jstr(&env, &out)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetSurface(
    env: JNIEnv,
    _cls: JClass,
    slot: jint,
    generation: jint,
    surface: JObject,
    width: jint,
    height: jint,
) {
    if !(0..=1).contains(&slot) {
        return;
    }
    let idx = slot as usize;
    if surface.is_null() || width <= 0 || height <= 0 {
        session::detach_surface(idx, generation);
        return;
    }
    // SAFETY: both are valid for this call, and the window's reference goes to `Window`
    let ptr = unsafe {
        android_window::from_surface(
            env.get_raw() as *mut c_void,
            surface.as_raw() as *mut c_void,
        )
    };
    if !ptr.is_null() {
        let window = session::Window { ptr, width: width as u32, height: height as u32 };
        session::attach_surface(idx, generation, window);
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
) -> jint {
    session::turn(&mut state().lock(), |sess, _| {
        sess.step_frame(CtrInputState {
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
            motion: input::motion(sess.device_motion()),
        })
    })
}

/// The game thread's turn while the game is paused: what changed since is applied and shown.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeIdle(
    _env: JNIEnv,
    _cls: JClass,
) -> jint {
    session::turn(&mut state().lock(), |sess, changed| {
        if changed {
            sess.redraw();
        }
        zakuro_core::FrameOutcome::Completed
    })
}

/// Why the game ended by itself, once `nativeStepFrame` or `nativeIdle` said it did.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeTakeEndedMessage(
    env: JNIEnv,
    _cls: JClass,
) -> jstring {
    ret_jstr(&env, &session::take_ended())
}

/// Deletes the pipelines kept for the game in `build_dir`, closing it first if it runs. The bytes freed, or -1.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeClearShaderCache(
    mut env: JNIEnv,
    _cls: JClass,
    build_dir: JString,
) -> jlong {
    let dir = PathBuf::from(jstr(&mut env, &build_dir));
    let mut holder = state().lock();
    if holder.session.as_ref().is_some_and(|sess| sess.build_dir == dir) {
        session::close(&mut holder);
    }
    match session::caught(|| Ok(ctr_runtime::clear_shader_cache(&dir)?)) {
        Ok(freed) => {
            log::info!("cleared {} KB of kept pipelines in {}", freed / 1024, dir.display());
            freed as jlong
        }
        Err(error) => {
            log::error!("could not clear the kept pipelines in {}: {error:#}", dir.display());
            -1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeGetKeyboardPromptJson(
    env: JNIEnv,
    _cls: JClass,
) -> jstring {
    ret_jstr(&env, &session::keyboard_json())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeAnswerKeyboard(
    mut env: JNIEnv,
    _cls: JClass,
    text: JString,
    button: jint,
) -> jboolean {
    let t = jstr(&mut env, &text);
    session::answer_keyboard(&t, button.max(0) as usize).into()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetResScale(
    _env: JNIEnv,
    _cls: JClass,
    scale: jint,
) {
    session::post(move |sess| sess.set_resolution_scale(scale.clamp(1, 4) as u32));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetHalfResBottom(
    _env: JNIEnv,
    _cls: JClass,
    on: jboolean,
) {
    session::post(move |sess| sess.set_half_res_bottom(on != 0));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetSwapScreens(
    _env: JNIEnv,
    _cls: JClass,
    swap: jboolean,
) {
    session::post(move |sess| sess.set_swap_screens(swap != 0));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetAntiAliasing(
    _env: JNIEnv,
    _cls: JClass,
    mode: jint,
) {
    session::post(move |sess| sess.set_anti_aliasing(mode.max(0) as u32));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetSound(
    _env: JNIEnv,
    _cls: JClass,
    volume_percent: jint,
    low_latency: jboolean,
) {
    session::post(move |sess| {
        sess.audio.set_volume(volume_percent.max(0) as u32);
        sess.audio.set_low_latency(low_latency != 0);
    });
}

/// native60: 1 on, 0 off, -1 as the game's profile has it
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetPokemonOptions(
    _env: JNIEnv,
    _cls: JClass,
    native60: jint,
    start_skip: jboolean,
) {
    let choose = move || ctr_runtime::pokemon60::choose((native60 >= 0).then_some(native60 != 0), start_skip != 0);
    // under the lock the game runs with: its code reads these from the environment
    match state().try_lock() {
        Some(_holder) => choose(),
        None => session::post(move |_| choose()),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeGetStatsJson(
    env: JNIEnv,
    _cls: JClass,
) -> jstring {
    ret_jstr(&env, &session::stats_json())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeStopSession(
    _env: JNIEnv,
    _cls: JClass,
) {
    session::stop();
}
