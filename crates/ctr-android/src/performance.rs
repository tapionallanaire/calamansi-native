//! JNI for pacing, performance hints, the player's speed settings and the frame-time graph
//! (`PaceControls.kt`, `PerformanceHints.kt`, `PerfGraphView.kt`).

use super::{emulated, state};
use cal3ds_common::hitch_tracker;
use ctr_runtime::performance::{picture_times, work_threads, PaceSettings};
use jni::objects::JClass;
use jni::sys::{jboolean, jint, jintArray, jlong};
use jni::JNIEnv;

fn int_array(env: &JNIEnv, values: &[i32]) -> jintArray {
    env.new_int_array(values.len() as i32)
        .and_then(|array| env.set_int_array_region(&array, 0, values).map(|()| array.into_raw()))
        .unwrap_or(std::ptr::null_mut())
}

/// Waits until the next frame is due, and gives the last one's emulation time in nanoseconds.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativePaceFrame(_env: JNIEnv, _cls: JClass) -> jlong {
    if emulated::playing().is_some() {
        // It paces itself.
        // ponytail: a tick this short adds little to the way of a button; a signal for each frame would add less.
        std::thread::sleep(std::time::Duration::from_millis(4));
        return 0;
    }
    // the session's lock is free again before the wait
    let paced = state().lock().session.as_ref().map(|s| (s.perf.due(), s.perf.work()));
    let Some((due, work)) = paced else {
        std::thread::sleep(std::time::Duration::from_millis(16));
        return 0;
    };
    due.wait();
    work.as_nanos() as jlong
}

/// The threads to give Android's performance hints, none when the game's profile leaves hints off. Call it on the
/// thread that steps the game.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeHintThreads(env: JNIEnv, _cls: JClass) -> jintArray {
    let wanted = state().lock().session.as_ref().is_some_and(|s| s.perf.wants_hints());
    int_array(&env, &if wanted { work_threads() } else { Vec::new() })
}

/// `speed` in percent, 0 for no limit.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSetPace(
    _env: JNIEnv,
    _cls: JClass,
    speed: jint,
    frame_cap: jint,
    interpolate: jboolean,
) {
    if let Some(game) = emulated::playing() {
        return game.set_speed(speed.max(0) as u32);
    }
    if let Some(session) = state().lock().session.as_mut() {
        session.perf.set(PaceSettings {
            speed: speed.max(0) as u32,
            frame_cap: frame_cap.max(0) as u32,
            interpolate: interpolate != 0,
        });
    }
}

/// The newest `count` times between the game's pictures in microseconds, oldest first. Takes no lock.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativePictureTimes(
    env: JNIEnv,
    _cls: JClass,
    count: jint,
) -> jintArray {
    let count = count.max(0) as usize;
    let times = if crate::emulated::playing().is_some() { hitch_tracker::game_frame_times(count) } else { picture_times(count) };
    let times: Vec<i32> = times.into_iter().map(|t| t.min(i32::MAX as u32) as i32).collect();
    int_array(&env, &times)
}

/// Writes the compiled pipelines to disk, for when Android may end the app.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeSaveCaches(_env: JNIEnv, _cls: JClass) {
    if let Some(session) = state().lock().session.as_ref() {
        session.save_caches();
    }
}
