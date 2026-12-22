// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-host-input`: motion from a drag of the pointer (`motion_emu.cpp`).

use cal3ds_common::math::ParamPackage;
use cal3ds_common::math::{Quaternion, vector};
use std::f32::consts::PI;
use std::time::{Duration, Instant};

/// Motion from a drag of the pointer.
///
/// A tilt leans the console towards the drag while it lasts. A look holds it upright and turns it in pitch and yaw;
/// it goes on from the last look, and stays until the next tilt.
///
/// The C++ has a thread that measures every `update_period`. Here the measurements that are due are made up for when
/// someone asks or the pointer changes, which gives the same values without a thread.
#[derive(Clone, Copy, Debug)]
pub struct MotionFromPointer {
    period_ms: u32,
    sensitivity: f32,
    /// Radians.
    greatest_tilt: f32,

    tilt_origin: [i32; 2],
    look_origin: [i32; 2],
    tilt_direction: [f32; 2],
    look_direction: [f32; 2],
    previous_look_direction: [f32; 2],
    tilt_angle: f32,
    is_tilting: bool,
    is_looking: bool,
    look_mode: bool,

    next_update: Instant,
    orientation: Quaternion,
    status: ([f32; 3], [f32; 3]),
}

impl Default for MotionFromPointer {
    fn default() -> Self {
        Self::new(100, 0.01, 90.0, Instant::now())
    }
}

fn moved(to: [i32; 2], from: [i32; 2]) -> [f32; 2] {
    [to[0].wrapping_sub(from[0]) as f32, to[1].wrapping_sub(from[1]) as f32]
}

impl MotionFromPointer {
    fn new(period_ms: i32, sensitivity: f32, tilt_clamp: f32, now: Instant) -> Self {
        Self {
            period_ms: period_ms.max(1) as u32, // The C++ divides by zero.
            sensitivity,
            greatest_tilt: PI * tilt_clamp / 180.0,
            tilt_origin: [0; 2],
            look_origin: [0; 2],
            tilt_direction: [0.0; 2],
            look_direction: [0.0; 2],
            previous_look_direction: [0.0; 2],
            tilt_angle: 0.0,
            is_tilting: false,
            is_looking: false,
            look_mode: false,
            next_update: now,
            orientation: Quaternion { xyz: [0.0; 3], w: 1.0 },
            status: ([0.0; 3], [0.0; 3]),
        }
    }
    /// `update_period` in milliseconds, `sensitivity` from pixels to radians, `tilt_clamp` in degrees.
    pub fn from_params(params: &ParamPackage) -> Self {
        Self::new(
            params.get_int("update_period").unwrap_or(100),
            params.get_float("sensitivity").unwrap_or(0.01),
            params.get_float("tilt_clamp").unwrap_or(90.0),
            Instant::now(),
        )
    }

    /// A tilt begins. This also ends looking.
    pub fn begin(&mut self, x: i32, y: i32) {
        self.advance(Instant::now());
        self.tilt_origin = [x, y];
        self.look_direction = [0.0; 2];
        self.look_mode = false;
        self.is_looking = false;
        self.is_tilting = true;
    }
    pub fn drag(&mut self, x: i32, y: i32) {
        self.advance(Instant::now());
        if !self.is_tilting {
            return;
        }
        let direction = moved([x, y], self.tilt_origin);
        if direction == [0.0; 2] {
            self.tilt_angle = 0.0;
        } else {
            self.tilt_direction = vector::normalized(direction);
            self.tilt_angle = (vector::length(direction) * self.sensitivity).max(0.0).min(self.greatest_tilt);
        }
    }
    pub fn end(&mut self) {
        self.advance(Instant::now());
        self.tilt_angle = 0.0;
        self.is_tilting = false;
    }

    /// Looking begins, from where the last look ended.
    pub fn begin_look(&mut self, x: i32, y: i32) {
        self.advance(Instant::now());
        self.look_origin = [x, y];
        self.previous_look_direction = self.look_direction;
        self.look_mode = true;
        self.is_looking = true;
    }
    pub fn look(&mut self, x: i32, y: i32) {
        self.advance(Instant::now());
        if self.is_looking {
            self.look_direction = vector::add(self.previous_look_direction, moved([x, y], self.look_origin));
        }
    }
    /// The console stays as it is turned until the next tilt.
    pub fn end_look(&mut self) {
        self.advance(Instant::now());
        self.is_looking = false;
    }

    /// Acceleration and rotation rate.
    pub fn motion(&self) -> ([f32; 3], [f32; 3]) {
        self.motion_at(Instant::now())
    }
    fn motion_at(&self, now: Instant) -> ([f32; 3], [f32; 3]) {
        let mut copy = *self;
        copy.advance(now);
        copy.status
    }

    /// Makes the measurements that were due until `now`.
    fn advance(&mut self, now: Instant) {
        let Some(late) = now.checked_duration_since(self.next_update) else { return };
        let period = Duration::from_millis(self.period_ms.into());
        let due = late.as_nanos() / period.as_nanos() + 1;
        // Nothing changed in between, so all from the second on are the same.
        for _ in 0..due.min(2) {
            self.measure();
        }
        self.next_update = now + period - Duration::from_nanos((late.as_nanos() % period.as_nanos()) as u64);
    }

    fn measure(&mut self) {
        let old = self.orientation;
        let q = if self.look_mode {
            let turn = |distance: f32| PI * (-distance * self.sensitivity * 100.0) / 360.0;
            let pitch = -(PI * 0.25 + turn(self.look_direction[1]));
            let yaw = turn(self.look_direction[0]);
            Quaternion {
                xyz: [pitch.sin() * yaw.cos(), pitch.cos() * yaw.sin(), -(pitch.sin() * yaw.sin())],
                w: pitch.cos() * yaw.cos(),
            }
        } else {
            let [x, y] = self.tilt_direction;
            Quaternion::from_axis_angle([-y, 0.0, x], self.tilt_angle)
        };
        self.orientation = q;
        let inverse = q.inverse();

        // Gravity and the angular rate in the space of the world, then both in that of the console.
        let gravity = [0.0, -1.0, 0.0];
        let rate = vector::scale(((q - old) * inverse).xyz, 2.0);
        // The whole-number division is that of the C++.
        let rate = vector::scale(rate, (1000 / self.period_ms) as f32 / PI * 180.0);
        self.status = (inverse.rotate(gravity), inverse.rotate(rate));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: [f32; 3], b: [f32; 3]) {
        assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3), "{a:?} is not {b:?}");
    }
    /// Later than all measurements the calls of a test can have caused, in steps of the period.
    fn after(motion: &MotionFromPointer, periods: u32) -> Instant {
        motion.next_update + Duration::from_millis(100) * periods
    }

    #[test]
    fn at_rest() {
        let motion = MotionFromPointer::default();
        near(motion.motion().0, [0.0, -1.0, 0.0]);
        near(motion.motion().1, [0.0; 3]);
    }

    #[test]
    fn tilt() {
        let mut motion = MotionFromPointer::default();
        motion.begin(100, 100);
        motion.drag(150, 100); // 0.5 rad to the right, around z.
        let (accel, gyro) = motion.motion_at(after(&motion, 0));
        near(accel, [-0.5f32.sin(), -0.5f32.cos(), 0.0]);
        // 2 sin(angle / 2) per 100 ms, in degrees.
        near(gyro, [0.0, 0.0, 2.0 * 0.25f32.sin() * 10.0 / PI * 180.0]);
        // It is a rate: it lasts one period.
        let (accel, gyro) = motion.motion_at(after(&motion, 1));
        near(accel, [-0.5f32.sin(), -0.5f32.cos(), 0.0]);
        near(gyro, [0.0; 3]);
        near(motion.motion_at(after(&motion, 1000)).1, [0.0; 3]);

        motion.drag(100, 5000); // No further than 90 degrees, and down is around -x.
        near(motion.motion_at(after(&motion, 5)).0, [0.0, 0.0, -1.0]);
        motion.drag(100, 100);
        near(motion.motion_at(after(&motion, 5)).0, [0.0, -1.0, 0.0]);
        motion.drag(150, 100);
        motion.end();
        near(motion.motion_at(after(&motion, 5)).0, [0.0, -1.0, 0.0]);
        motion.drag(150, 100); // Without a begin.
        near(motion.motion_at(after(&motion, 5)).0, [0.0, -1.0, 0.0]);
    }

    #[test]
    fn look_holds_the_console_upright_and_goes_on() {
        let mut motion = MotionFromPointer::default();
        motion.look(100, 100); // Without a begin.
        near(motion.motion_at(after(&motion, 5)).0, [0.0, -1.0, 0.0]);

        motion.begin_look(0, 0);
        near(motion.motion_at(after(&motion, 5)).0, [0.0, 0.0, -1.0]);
        motion.look(180, 0); // Yaw does not change where gravity is.
        near(motion.motion_at(after(&motion, 5)).0, [0.0, 0.0, -1.0]);
        motion.look(0, 45); // A pixel is a degree of pitch: twice the half angle.
        motion.end_look();
        let half = (PI / 4.0).sin();
        near(motion.motion_at(after(&motion, 5)).0, [0.0, -half, -half]);
        motion.begin_look(500, 500);
        motion.look(500, 545);
        near(motion.motion_at(after(&motion, 5)).0, [0.0, -1.0, 0.0]);
        motion.begin_look(0, 0);
        motion.begin(0, 0); // Forgets the look.
        motion.begin_look(0, 0);
        near(motion.motion_at(after(&motion, 5)).0, [0.0, 0.0, -1.0]);
    }

    /// The same as the thread of the C++, which measures at every period.
    #[test]
    fn measurements_made_up_for_equal_those_in_time() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut sparse = MotionFromPointer::new(100, 0.01, 90.0, start);
        let mut dense = sparse;
        for (ms, angle) in [(0, 0.3), (50, 0.9), (420, 0.1), (1005, 0.7), (1010, 0.0)] {
            sparse.advance(at(ms));
            while dense.next_update <= at(ms) {
                dense.measure();
                dense.next_update += Duration::from_millis(100);
            }
            assert_eq!((sparse.status, sparse.next_update), (dense.status, dense.next_update));
            for motion in [&mut sparse, &mut dense] {
                (motion.tilt_direction, motion.tilt_angle) = ([0.6, 0.8], angle);
            }
        }
    }
}
