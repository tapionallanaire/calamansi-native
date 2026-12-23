//! JNI for the microphone and the cameras: what the game uses, what the player allows, and the
//! camera's pictures, which Kotlin takes from Camera2.

use crate::emulated;
use ctr_runtime::capture::{self, YuvPicture};
use jni::objects::{JByteBuffer, JClass};
use jni::sys::jint;
use jni::JNIEnv;

/// What the running game listens to or looks through: 1 the microphone, 2 a camera.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeCapturesWanted(
    _env: JNIEnv,
    _cls: JClass,
) -> jint {
    emulated::playing().map_or_else(capture::wanted, |game| game.captures_wanted()) as jint
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeAllowCaptures(
    _env: JNIEnv,
    _cls: JClass,
    captures: jint,
) {
    match emulated::playing() {
        Some(game) => game.allow_captures(captures as u32),
        None => capture::allow(captures as u32),
    }
}

/// A camera picture in YUV_420_888, whose planes are the direct buffers of an android.media.Image.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeCameraPicture(
    env: JNIEnv,
    _cls: JClass,
    y: JByteBuffer,
    u: JByteBuffer,
    v: JByteBuffer,
    y_stride: jint,
    uv_stride: jint,
    uv_step: jint,
    width: jint,
    height: jint,
    turn: jint,
) {
    let plane = |buffer: &JByteBuffer| {
        let start = env.get_direct_buffer_address(buffer).ok()?;
        let length = env.get_direct_buffer_capacity(buffer).ok()?;
        // SAFETY: the Image keeps its planes until Kotlin closes it, after this call
        Some(unsafe { std::slice::from_raw_parts(start, length) })
    };
    let (Some(y), Some(u), Some(v)) = (plane(&y), plane(&u), plane(&v)) else { return };
    let size = |value: jint| value.max(0) as usize;
    capture::camera_picture(&YuvPicture {
        y,
        u,
        v,
        y_stride: size(y_stride),
        uv_stride: size(uv_stride),
        uv_step: size(uv_step),
        width: size(width),
        height: size(height),
        turn: turn.rem_euclid(360) as u32,
    });
}
