//! The handheld's accelerometer and gyroscope as the console's own: calibrated at rest, turned to the way
//! the display is held and scaled as the player set it. Ported from 3comp (`transform.rs`, `sensors.rs`).

use zakuro_core::services::hid::MotionSample;

const STANDARD_GRAVITY: f32 = 9.80665;
/// How far from 1 g a handheld at rest may read: an AYN Thor lying still reads 1.11 g. That it stays put is
/// told by the gyroscope and by gravity keeping its direction and size.
const REST_TOLERANCE_G: f32 = 0.15;
/// Samples further apart than this do not belong together.
const MAX_GAP_NS: i64 = 100_000_000;
const REST_NS: i64 = 500_000_000;
const REST_SAMPLES: u32 = 25;

/// What the gyroscope reads while nothing turns, taken once after half a second held still.
#[derive(Default)]
struct GyroCalibration {
    bias: Option<[f32; 3]>,
    count: u32,
    start: i64,
    last: i64,
    sum: [f64; 3],
    squares: [f64; 3],
    gravity: [f32; 3],
}

fn norm(v: [f32; 3]) -> f32 {
    v.iter().map(|v| v * v).sum::<f32>().sqrt()
}

impl GyroCalibration {
    /// Takes device-coordinate g, degrees a second and monotonic nanoseconds.
    fn observe(&mut self, acceleration: [f32; 3], gyro: [f32; 3], timestamp: i64) {
        if self.bias.is_some() {
            return;
        }
        let moved = norm(std::array::from_fn(|i| self.gravity[i] - acceleration[i]));
        let follows = self.count == 0
            || (moved <= 0.03 && timestamp > self.last && timestamp - self.last <= MAX_GAP_NS);
        let still = (norm(acceleration) - 1.0).abs() <= REST_TOLERANCE_G && norm(gyro) <= 0.5;
        if !still || !follows {
            *self = Self::default();
            return;
        }
        if self.count == 0 {
            self.start = timestamp;
            self.gravity = acceleration;
        }
        self.last = timestamp;
        self.count += 1;
        for (i, value) in gyro.into_iter().enumerate() {
            let v = f64::from(value);
            self.sum[i] += v;
            self.squares[i] += v * v;
        }
        if self.count >= REST_SAMPLES && timestamp - self.start >= REST_NS {
            let n = f64::from(self.count);
            let mean = self.sum.map(|v| v / n);
            if (0..3).any(|i| self.squares[i] / n - mean[i] * mean[i] > 0.01) {
                *self = Self::default();
                return;
            }
            let bias = mean.map(|v| v as f32);
            log::info!("gyroscope calibrated at rest, bias {bias:?} degrees a second");
            self.bias = Some(bias);
        }
    }
}

/// Android's sensor axes are fixed to the device's natural orientation, `Surface.ROTATION_*` counts
/// counterclockwise from it.
fn display_vector([x, y, z]: [f32; 3], rotation: i32) -> [f32; 3] {
    match rotation {
        1 => [-y, x, z],
        2 => [-x, -y, z],
        3 => [y, -x, z],
        _ => [x, y, z],
    }
}

/// How the player wants the gyroscope to act.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GyroSettings {
    /// `Surface.ROTATION_*` of the display the game shows on
    pub rotation: i32,
    pub sensitivity: f32,
    /// pitch, yaw and roll the other way round
    pub invert: [bool; 3],
}

impl Default for GyroSettings {
    fn default() -> Self {
        Self { rotation: 0, sensitivity: 1.0, invert: [false; 3] }
    }
}

#[derive(Default)]
pub struct DeviceMotion {
    pub settings: GyroSettings,
    acceleration: Option<([f32; 3], i64)>,
    gyro: Option<[f32; 3]>,
    calibration: GyroCalibration,
}

impl DeviceMotion {
    /// Forgets the readings and the calibration, as after a pause or when the player asks to calibrate again.
    pub fn reset(&mut self) {
        *self = Self { settings: self.settings, ..Self::default() };
    }

    /// An accelerometer reading in m/s².
    pub fn accelerometer(&mut self, value: [f32; 3], timestamp: i64) {
        if value.iter().all(|v| v.is_finite()) {
            self.acceleration = Some((value, timestamp));
        }
    }

    /// A gyroscope reading in radians a second.
    pub fn gyroscope(&mut self, value: [f32; 3], timestamp: i64) {
        if !value.iter().all(|v| v.is_finite()) {
            return;
        }
        let rate = value.map(f32::to_degrees);
        self.gyro = Some(rate);
        if let Some((acceleration, at)) = self.acceleration {
            if (timestamp - at).abs() <= MAX_GAP_NS {
                self.calibration.observe(acceleration.map(|v| v / STANDARD_GRAVITY), rate, timestamp);
            }
        }
    }

    /// The readings on the console's axes, none until both sensors reported (a handheld with no gyroscope never does).
    pub fn sample(&self) -> Option<MotionSample> {
        let (acceleration, _) = self.acceleration?;
        let gyro = self.gyro?;
        let GyroSettings { rotation, sensitivity, invert } = self.settings;
        let bias = self.calibration.bias.unwrap_or_default();
        let rate = display_vector(std::array::from_fn(|i| gyro[i] - bias[i]), rotation);
        Some(MotionSample {
            // Android measures what holds the device up, the console reads gravity: upright is -Y
            acceleration: display_vector(acceleration, rotation).map(|v| -v / STANDARD_GRAVITY),
            angular_velocity: std::array::from_fn(|i| {
                rate[i] * sensitivity * if invert[i] { -1.0 } else { 1.0 }
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: i64 = 10_000_000;

    fn rest(acceleration: [f32; 3], gyro: impl Fn(i64) -> [f32; 3], samples: i64) -> GyroCalibration {
        let mut calibration = GyroCalibration::default();
        for i in 0..samples {
            calibration.observe(acceleration, gyro(i), i * STEP);
        }
        calibration
    }

    #[test]
    fn calibrates_at_rest_even_where_the_accelerometer_reads_heavy() {
        let bias = [0.1, -0.2, 0.05];
        assert_eq!(rest([0.0, 1.0, 0.0], |_| bias, 51).bias, Some(bias));
        // an AYN Thor lying still: -0.32, -2.52, 10.55 m/s²
        assert_eq!(rest([-0.033, -0.257, 1.076], |_| bias, 51).bias, Some(bias));
    }

    #[test]
    fn does_not_calibrate_while_moving_shaking_or_across_a_gap() {
        assert_eq!(rest([0.0, 1.0, 0.0], |_| [0.0, 0.0, 5.0], 100).bias, None);
        assert_eq!(rest([0.0, 1.2, 0.0], |_| [0.0; 3], 100).bias, None);
        let shaking = |i| [if i % 2 == 0 { 0.3 } else { -0.3 }, 0.0, 0.0];
        assert_eq!(rest([0.0, 1.0, 0.0], shaking, 100).bias, None);
        let mut gap = GyroCalibration::default();
        gap.observe([0.0, 1.0, 0.0], [0.1; 3], 0);
        gap.observe([0.0, 1.0, 0.0], [0.1; 3], 1_000_000_000);
        assert_eq!((gap.bias, gap.count), (None, 0));
    }

    #[test]
    fn a_sample_is_calibrated_turned_and_scaled() {
        let mut motion = DeviceMotion::default();
        motion.accelerometer([STANDARD_GRAVITY, 0.0, 0.0], 0);
        assert_eq!(motion.sample(), None, "no gyroscope yet");
        let bias = [0.004, 0.0, -0.002];
        for i in 0..=50 {
            motion.accelerometer([STANDARD_GRAVITY, 0.0, 0.0], i * STEP);
            motion.gyroscope(bias, i * STEP);
        }
        motion.settings = GyroSettings { rotation: 1, sensitivity: 2.0, invert: [false, true, false] };
        motion.gyroscope([bias[0] + 1.0, 0.0, bias[2]], 51 * STEP);
        let sample = motion.sample().unwrap();
        // held in landscape, the device's x is the console's y
        assert_eq!(sample.acceleration.map(|v| v.round()), [0.0, -1.0, 0.0]);
        let turn = 1f32.to_degrees();
        for (got, want) in sample.angular_velocity.into_iter().zip([0.0, -2.0 * turn, 0.0]) {
            assert!((got - want).abs() < 0.01, "{got} instead of {want}");
        }
        motion.reset();
        assert_eq!(motion.sample(), None);
        assert_eq!(motion.settings.rotation, 1);
    }

    #[test]
    fn rotates_with_the_display_and_keeps_yaw() {
        assert_eq!(display_vector([1.0, 2.0, 3.0], 0), [1.0, 2.0, 3.0]);
        assert_eq!(display_vector([1.0, 2.0, 3.0], 1), [-2.0, 1.0, 3.0]);
        assert_eq!(display_vector([1.0, 2.0, 3.0], 2), [-1.0, -2.0, 3.0]);
        assert_eq!(display_vector([1.0, 2.0, 3.0], 3), [2.0, -1.0, 3.0]);
    }
}
