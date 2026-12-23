// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/android/app/src/main/jni/ndk_motion.cpp. Copyright Citra / Azahar Emulator Project
// contributors.
//! Unit `rf-delta-host-devices`: accelerometer and gyroscope.

use parking_lot::Mutex;
use std::sync::Arc;
#[cfg(target_os = "android")]
use std::sync::atomic::{AtomicBool, Ordering};

/// `ASENSOR_STANDARD_GRAVITY`
const GRAVITY: f32 = 9.80665;

/// From the axes of the phone to those of the console.
///
/// ```text
/// 3DS   Y+            Phone     Z+
/// on    |             laying    |
/// table |             in        |
///       |_______ X-   portrait  |_______ X+
///      /              mode     /
///     /                       /
///    Z-                      Y-
/// ```
/// Rotations are 90 degrees counter-clockwise from portrait.
fn transform([x, y, z]: [f32; 3], rotation: u8) -> [f32; 3] {
    match rotation & 3 {
        0 => [-x, z, y],
        1 => [y, z, x],
        2 => [x, z, -y],
        _ => [-y, z, -x],
    }
}

#[derive(Clone, Copy, Default)]
struct State {
    rotation: u8,
    /// g and degrees per second. Zero until the sensors say something.
    acceleration: [f32; 3],
    rate: [f32; 3],
}

/// The values of the last events, behind one lock because sensors deliver on a thread of their own.
#[derive(Clone, Default)]
pub struct Motion(Arc<Mutex<State>>);

impl Motion {
    pub fn set_rotation(&self, rotation: u8) {
        self.0.lock().rotation = rotation & 3;
    }
    pub fn rotation(&self) -> u8 {
        self.0.lock().rotation
    }
    /// `accelerometer` in m/s², `gyroscope` in rad/s, as Android has them. `None` leaves the last value.
    pub fn set(&self, accelerometer: Option<[f32; 3]>, gyroscope: Option<[f32; 3]>) {
        let mut state = self.0.lock();
        let rotation = state.rotation;
        if let Some(value) = accelerometer {
            // The console counts what pulls it down, the phone what holds it up.
            state.acceleration = transform(value, rotation).map(|axis| axis / -GRAVITY);
        }
        if let Some(value) = gyroscope {
            state.rate = transform(value, rotation).map(f32::to_degrees);
        }
    }
    /// On the axes of the console already, in g and degrees per second.
    pub fn set_of_console(&self, acceleration: [f32; 3], rate: [f32; 3]) {
        let mut state = self.0.lock();
        (state.acceleration, state.rate) = (acceleration, rate);
    }
    pub fn get(&self) -> ([f32; 3], [f32; 3]) {
        let state = self.0.lock();
        (state.acceleration, state.rate)
    }
}

/// The sensors of the device, on for as long as this lives. The last values stay.
#[cfg(target_os = "android")]
pub struct Sensors(Arc<AtomicBool>);

#[cfg(target_os = "android")]
impl Drop for Sensors {
    fn drop(&mut self) {
        // The thread ends by itself, a little later. The caller may be the UI thread, which should not wait for it.
        self.0.store(true, Ordering::Relaxed);
    }
}

#[cfg(target_os = "android")]
impl Sensors {
    /// `package` is the name of the app, `period` the time between two values in milliseconds.
    pub fn start(motion: Motion, package: &str, period: i32) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let sensors = Self(stop.clone());
        let package = std::ffi::CString::new(package).unwrap_or_default();
        let thread = std::thread::Builder::new().name("Motion".into());
        // SAFETY: `listen` has no conditions beyond the package being a string of C.
        if let Err(error) = thread.spawn(move || unsafe { listen(&motion, &package, period, &stop) }) {
            log::error!("The thread for the sensors did not start: {error}");
        }
        sensors
    }
}

/// The C++ asks the queue at each read of the pad, from the emulation thread. Its queue needs a looper of the thread that
/// made it, so here all of it stays on one.
#[cfg(target_os = "android")]
unsafe fn listen(motion: &Motion, package: &std::ffi::CStr, period: i32, stop: &AtomicBool) {
    use ndk_sys::*;
    use std::ptr::null_mut;
    // SAFETY: handles are checked before use, and everything of the queue happens on this thread, which has its looper
    // until it ends.
    unsafe {
        let manager = ASensorManager_getInstanceForPackage(package.as_ptr());
        let looper = ALooper_prepare(ALOOPER_PREPARE_ALLOW_NON_CALLBACKS as _);
        if manager.is_null() || looper.is_null() {
            log::error!("Could not retrieve sensor manager");
            return;
        }
        let queue = ASensorManager_createEventQueue(manager, looper, 0, None, null_mut());
        if queue.is_null() {
            log::error!("Could not create sensor event queue");
            return;
        }
        let kinds = [ASENSOR_TYPE_ACCELEROMETER, ASENSOR_TYPE_GYROSCOPE];
        let sensors = kinds.map(|kind| ASensorManager_getDefaultSensor(manager, kind));
        for (sensor, kind) in sensors.into_iter().zip(kinds) {
            if sensor.is_null() {
                log::error!("Could not find sensor of type {kind}");
                continue;
            }
            let period = period.saturating_mul(1000).max(ASensor_getMinDelay(sensor));
            let error = ASensorEventQueue_registerSensor(queue, sensor, period, 0);
            if error < 0 {
                log::error!("Registering sensor returned error code {error}");
            }
        }
        while !stop.load(Ordering::Relaxed) {
            ALooper_pollOnce(100, null_mut(), null_mut(), null_mut());
            let (mut accelerometer, mut gyroscope) = (None, None);
            let mut event: ASensorEvent = std::mem::zeroed();
            while ASensorEventQueue_getEvents(queue, &mut event, 1) > 0 {
                let data = event.__bindgen_anon_1.__bindgen_anon_1.data;
                let value = Some([data[0], data[1], data[2]]);
                // Now and then there is an event with additional information, which nothing needs.
                match event.type_ {
                    kind if kind == kinds[0] => accelerometer = value,
                    kind if kind == kinds[1] => gyroscope = value,
                    _ => {}
                }
            }
            // One that was told to stop may have a successor already.
            if !stop.load(Ordering::Relaxed) {
                motion.set(accelerometer, gyroscope);
            }
        }
        for sensor in sensors.into_iter().filter(|sensor| !sensor.is_null()) {
            ASensorEventQueue_disableSensor(queue, sensor);
        }
        ASensorManager_destroyEventQueue(manager, queue);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axes_follow_the_turn_of_the_screen() {
        let turned = [0, 1, 2, 3].map(|rotation| transform([1.0, 2.0, 3.0], rotation));
        assert_eq!(turned, [[-1.0, 3.0, 2.0], [2.0, 3.0, 1.0], [1.0, 3.0, -2.0], [-2.0, 3.0, -1.0]]);
    }

    #[test]
    fn units() {
        let motion = Motion::default();
        assert_eq!(motion.get(), ([0.0; 3], [0.0; 3]));
        // On a table with the screen up a phone measures what holds it. The console has -1 g on Y then.
        motion.set(Some([0.0, 0.0, GRAVITY]), None);
        assert_eq!(motion.get(), ([0.0, -1.0, 0.0], [0.0; 3]));
        motion.set_rotation(5);
        motion.set(None, Some([std::f32::consts::PI, 0.0, 0.0]));
        assert_eq!(motion.get(), ([0.0, -1.0, 0.0], [0.0, 0.0, 180.0]));
        // Held upright in landscape: gravity along the short side of the phone.
        motion.set(Some([GRAVITY, 0.0, 0.0]), None);
        assert_eq!(motion.get().0, [0.0, 0.0, -1.0]);
    }

    /// Also shows that they stop, and that the last values stay.
    #[cfg(target_os = "android")]
    #[test]
    #[ignore = "needs a device with sensors that lies still"]
    fn sensors_of_the_device() {
        let motion = Motion::default();
        let sensors = Sensors::start(motion.clone(), "org.calamansi.test", 20);
        let start = std::time::Instant::now();
        while motion.get().0 == [0.0; 3] {
            assert!(start.elapsed().as_secs() < 10, "no value came");
            std::thread::yield_now();
        }
        let length = motion.get().0.iter().map(|axis| axis * axis).sum::<f32>().sqrt();
        assert!((length - 1.0).abs() < 0.1, "{length} g");
        drop(sensors);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_ne!(motion.get().0, [0.0; 3]);
        motion.set(Some([0.0; 3]), None);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(motion.get().0, [0.0; 3]);
    }
}
