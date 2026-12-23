//! What the app feeds and asks outside the frame call: motion sensors, the software keyboard's state and
//! where the bottom screen is. The first two take no session lock, which the game thread holds for whole frames.

use ctr_runtime::motion::{DeviceMotion, GyroSettings};
use ctr_runtime::MotionSample;
use jni::objects::JClass;
use jni::sys::{jboolean, jfloat, jfloatArray, jint, jlong};
use jni::JNIEnv;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::LazyLock;

static MOTION: LazyLock<Mutex<DeviceMotion>> = LazyLock::new(Mutex::default);
/// The player chose the gyroscope, whatever the game's profile says
static MOTION_FORCED: AtomicBool = AtomicBool::new(false);
/// The right stick tilts the console for now
static MOTION_SUSPENDED: AtomicBool = AtomicBool::new(false);

/// The sensors' sample for this frame. `profile_allows` is `CALAMANSI_DEVICE_MOTION`; without a sample the
/// game gets the accelerometer tilt of the frame call.
pub fn motion(profile_allows: bool) -> Option<MotionSample> {
    let wanted = profile_allows || MOTION_FORCED.load(Ordering::Relaxed);
    if !wanted || MOTION_SUSPENDED.load(Ordering::Relaxed) {
        return None;
    }
    MOTION.lock().sample()
}

/// How far the display is turned, in quarters
pub fn rotation() -> u8 {
    MOTION.lock().settings.rotation as u8 & 3
}

/// Which software keyboard is open: 0 for none, else a number of its own for each one
struct KeyboardWatch {
    open: AtomicI32,
    last: AtomicI32,
}

impl KeyboardWatch {
    fn see(&self, open: bool) {
        if !open {
            self.open.store(0, Ordering::Relaxed);
        } else if self.open.load(Ordering::Relaxed) == 0 {
            let serial = self.last.load(Ordering::Relaxed) % i32::MAX + 1;
            self.last.store(serial, Ordering::Relaxed);
            self.open.store(serial, Ordering::Relaxed);
        }
    }
}

static KEYBOARD: KeyboardWatch = KeyboardWatch { open: AtomicI32::new(0), last: AtomicI32::new(0) };

/// Tells the app whether the game waits on the software keyboard; called with the session lock held.
pub fn see_keyboard(open: bool) {
    KEYBOARD.see(open);
}

/// 0 for none
pub fn keyboard_serial() -> i32 {
    KEYBOARD.open.load(Ordering::Relaxed)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeKeyboardSerial(
    _env: JNIEnv,
    _cls: JClass,
) -> jint {
    keyboard_serial()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeMotionSample(
    _env: JNIEnv,
    _cls: JClass,
    gyroscope: jboolean,
    x: jfloat,
    y: jfloat,
    z: jfloat,
    timestamp: jlong,
) {
    let mut motion = MOTION.lock();
    if gyroscope != 0 {
        motion.gyroscope([x, y, z], timestamp);
    } else {
        motion.accelerometer([x, y, z], timestamp);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeMotionSettings(
    _env: JNIEnv,
    _cls: JClass,
    forced: jboolean,
    rotation: jint,
    sensitivity: jfloat,
    invert_x: jboolean,
    invert_y: jboolean,
    invert_z: jboolean,
) {
    MOTION_FORCED.store(forced != 0, Ordering::Relaxed);
    MOTION.lock().settings = GyroSettings {
        rotation,
        sensitivity: if sensitivity.is_finite() { sensitivity.clamp(0.0, 5.0) } else { 1.0 },
        invert: [invert_x != 0, invert_y != 0, invert_z != 0],
    };
    if let Some(game) = crate::emulated::playing() {
        game.display_turned();
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeMotionReset(
    _env: JNIEnv,
    _cls: JClass,
) {
    MOTION.lock().reset();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeMotionSuspend(
    _env: JNIEnv,
    _cls: JClass,
    suspended: jboolean,
) {
    MOTION_SUSPENDED.store(suspended != 0, Ordering::Relaxed);
}

/// Where the bottom screen is drawn: display slot (0 or 1), then left, top, width and height in its pixels.
/// Null while it does not show.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeBottomPlace(
    env: JNIEnv,
    _cls: JClass,
) -> jfloatArray {
    let place = match crate::emulated::playing() {
        Some(game) => game.bottom_place(),
        None => crate::state().lock().session.as_ref().and_then(|s| s.bottom_place()),
    };
    let Some((slot, [x, y, width, height])) = place else {
        return std::ptr::null_mut();
    };
    let made = env.new_float_array(5).and_then(|array| {
        env.set_float_array_region(&array, 0, &[slot as f32, x, y, width, height])?;
        Ok(array.into_raw())
    });
    made.unwrap_or(std::ptr::null_mut())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_keyboard_gets_a_number_of_its_own() {
        let watch = KeyboardWatch { open: AtomicI32::new(0), last: AtomicI32::new(0) };
        let mut seen = Vec::new();
        for open in [false, true, true, false, true] {
            watch.see(open);
            seen.push(watch.open.load(Ordering::Relaxed));
        }
        assert_eq!(seen, [0, 1, 1, 0, 2]);
    }
}
