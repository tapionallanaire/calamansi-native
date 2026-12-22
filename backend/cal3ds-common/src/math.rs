// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-math-strings`: Vector maths, colour codecs, hashes, ResolutionScale, strings, ParamPackage, URL and room data.
//!
//! Vectors are plain arrays; [`vector`] has what the standard library lacks for them. The room data and `WebResult`
//! of the C++ are `AnnouncedRoom` and `WebError` in `cal3ds_net::web`, next to their only users.

pub mod color;
mod hash;
mod strings;
mod timer;
pub mod vector;

pub use hash::*;
pub use strings::*;
pub use timer::*;

use std::ops::{Add, Div, Mul, Sub};

/// Edges, not a size: `top` may lie above or below `bottom`, as in the C++.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect<T> {
    pub left: T,
    pub top: T,
    pub right: T,
    pub bottom: T,
}

impl<T> Rect<T> {
    /// The same edges in another type.
    pub fn map<U>(self, mut f: impl FnMut(T) -> U) -> Rect<U> {
        Rect { left: f(self.left), top: f(self.top), right: f(self.right), bottom: f(self.bottom) }
    }
}
impl<T: Copy + Mul<Output = T>> Mul<T> for Rect<T> {
    type Output = Self;
    fn mul(self, value: T) -> Self {
        self.map(|edge| edge * value)
    }
}
impl<T: Copy + Div<Output = T>> Div<T> for Rect<T> {
    type Output = Self;
    fn div(self, value: T) -> Self {
        self.map(|edge| edge / value)
    }
}

macro_rules! rect_of {
    ($($int:ty)*) => {$(
        /// Moving wraps, because layouts move unsigned rectangles left and up by adding a "negative" number.
        /// So sizes are the wrapped difference too: `abs_diff` is wrong with one edge below zero and the other above.
        impl Rect<$int> {
            pub fn width(&self) -> u32 {
                (self.right.wrapping_sub(self.left) as i32).unsigned_abs()
            }
            pub fn height(&self) -> u32 {
                (self.bottom.wrapping_sub(self.top) as i32).unsigned_abs()
            }
            pub fn area(&self) -> u32 {
                self.width().wrapping_mul(self.height())
            }
            pub fn translate_x(self, x: $int) -> Self {
                Self { left: self.left.wrapping_add(x), right: self.right.wrapping_add(x), ..self }
            }
            pub fn translate_y(self, y: $int) -> Self {
                Self { top: self.top.wrapping_add(y), bottom: self.bottom.wrapping_add(y), ..self }
            }
            /// Keeps the corner at `left`, `top`. The result always has `right` and `bottom` as the greater edges.
            pub fn scale(self, factor: f32) -> Self {
                Self {
                    right: (self.left as f32 + self.width() as f32 * factor) as $int,
                    bottom: (self.top as f32 + self.height() as f32 * factor) as $int,
                    ..self
                }
            }
            pub fn vertical_mirror(self, ref_height: $int) -> Self {
                Self { top: ref_height.wrapping_sub(self.bottom), bottom: ref_height.wrapping_sub(self.top), ..self }
            }
        }
    )*};
}
rect_of!(u32 i32);

/// Host pixels per pixel of the console, in steps of a quarter. The console's images are made of tiles of eight by eight
/// pixels, so what is made of whole tiles takes up whole host pixels at each of these scales.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResolutionScale(u32);

impl ResolutionScale {
    /// Steps of a whole factor.
    pub const STEPS: u32 = 4;
    /// The console's own resolution.
    pub const ONE: Self = Self(Self::STEPS);

    pub const fn from_steps(steps: u32) -> Self {
        Self(steps)
    }
    pub const fn whole(factor: u32) -> Self {
        Self(factor * Self::STEPS)
    }
    pub const fn from_halves(halves: u16) -> Self {
        Self(halves as u32 * (Self::STEPS / 2))
    }
    /// The scale closest to a factor, the console's own resolution at the least.
    pub fn from_factor(factor: f32) -> Self {
        Self(((factor * Self::STEPS as f32).round() as u32).max(Self::STEPS))
    }
    /// The smallest scale at which `pixels` of the console take up `host_pixels`, the console's own resolution at the
    /// least.
    pub const fn covering(host_pixels: u32, pixels: u32) -> Self {
        let steps = (host_pixels * Self::STEPS).div_ceil(pixels);
        Self(if steps < Self::STEPS { Self::STEPS } else { steps })
    }

    pub const fn steps(self) -> u32 {
        self.0
    }
    /// Rounds a scale like 1.25x down. Use [`Self::steps`], which is exact.
    pub const fn halves(self) -> u16 {
        (self.0 / (Self::STEPS / 2)) as u16
    }
    pub fn factor(self) -> f32 {
        self.0 as f32 / Self::STEPS as f32
    }
    /// The whole factor that is the same or the next one above.
    pub const fn rounded_up(self) -> u32 {
        self.0.div_ceil(Self::STEPS)
    }
    pub const fn is_native(self) -> bool {
        self.0 == Self::STEPS
    }

    /// The first host pixel of a guest pixel, as `SurfaceScale` of the C++ has it. A host pixel belongs to the guest
    /// pixel its centre lies in, or to the second of two if it lies on their border. So guest rectangles that touch
    /// stay touching.
    pub const fn scale(self, value: u32) -> u32 {
        // The border less half a host pixel, rounded up.
        (value * self.0 + 1) / Self::STEPS
    }
    /// Number of guest pixels, counted from the first one, that so many host pixels belong to.
    pub const fn unscale(self, value: u32) -> u32 {
        match value {
            0 => 0,
            _ => ((value - 1) * Self::STEPS + Self::STEPS / 2) / self.0 + 1,
        }
    }
}
impl Default for ResolutionScale {
    fn default() -> Self {
        Self::ONE
    }
}
/// The factor, without a trailing `.0`.
impl std::fmt::Display for ResolutionScale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.factor().fmt(f)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quaternion {
    pub xyz: [f32; 3],
    pub w: f32,
}

impl Quaternion {
    pub fn from_axis_angle(axis: [f32; 3], angle: f32) -> Self {
        Self { xyz: vector::scale(axis, (angle / 2.0).sin()), w: (angle / 2.0).cos() }
    }
    /// The conjugate, which is the inverse of a unit quaternion only.
    pub fn inverse(self) -> Self {
        Self { xyz: self.xyz.map(|v| -v), w: self.w }
    }
    pub fn normalized(self) -> Self {
        let length = (vector::length2(self.xyz) + self.w * self.w).sqrt();
        Self { xyz: self.xyz.map(|v| v / length), w: self.w / length }
    }
    pub fn rotate(self, v: [f32; 3]) -> [f32; 3] {
        let inner = vector::add(vector::cross(self.xyz, v), vector::scale(v, self.w));
        vector::add(v, vector::scale(vector::cross(self.xyz, inner), 2.0))
    }
}
impl Add for Quaternion {
    type Output = Self;
    fn add(self, other: Self) -> Self {
        Self { xyz: vector::add(self.xyz, other.xyz), w: self.w + other.w }
    }
}
impl Sub for Quaternion {
    type Output = Self;
    fn sub(self, other: Self) -> Self {
        Self { xyz: vector::sub(self.xyz, other.xyz), w: self.w - other.w }
    }
}
impl Mul for Quaternion {
    type Output = Self;
    fn mul(self, other: Self) -> Self {
        let scaled = vector::add(vector::scale(self.xyz, other.w), vector::scale(other.xyz, self.w));
        Self {
            xyz: vector::add(scaled, vector::cross(self.xyz, other.xyz)),
            w: self.w * other.w - vector::dot(self.xyz, other.xyz),
        }
    }
}

// The compiler makes the NEON loop of the C++ from these, and the plain one for the short index lists of most draws.
/// Smallest and greatest value; `(0xFF, 0)` for an empty slice.
pub fn find_min_max_u8(data: &[u8]) -> (u8, u8) {
    data.iter().fold((u8::MAX, 0), |(low, high), &value| (low.min(value), high.max(value)))
}
/// Smallest and greatest value; `(0xFFFF, 0)` for an empty slice.
pub fn find_min_max_u16(data: &[u16]) -> (u16, u16) {
    data.iter().fold((u16::MAX, 0), |(low, high), &value| (low.min(value), high.max(value)))
}

/// Turns a picture of four bytes per pixel upside down.
pub fn flip_rgba8_texture(texture: &mut [u8], width: u32, height: u32) {
    let line = width as usize * 4;
    assert_eq!(texture.len(), line * height as usize);
    if line == 0 {
        return;
    }
    let (upper, lower) = texture.split_at_mut(height as usize / 2 * line);
    for (a, b) in upper.chunks_exact_mut(line).zip(lower.chunks_exact_mut(line).rev()) {
        a.swap_with_slice(b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_edges() {
        let rect = Rect { left: 10u32, top: 40, right: 30, bottom: 10 };
        assert_eq!((rect.width(), rect.height(), rect.area()), (20, 30, 600));
        assert_eq!(rect.translate_x(5u32.wrapping_neg()), Rect { left: 5, right: 25, ..rect });
        // Across zero the size stays.
        let across = rect.translate_x(20u32.wrapping_neg()).translate_y(25u32.wrapping_neg());
        assert_eq!((across.left, across.right), (10u32.wrapping_neg(), 10));
        assert_eq!((across.width(), across.height(), across.area()), (20, 30, 600));
        assert_eq!(rect.translate_y(2), Rect { top: 42, bottom: 12, ..rect });
        assert_eq!(rect.scale(1.5), Rect { left: 10, top: 40, right: 40, bottom: 85 });
        assert_eq!(rect.vertical_mirror(240), Rect { left: 10, top: 230, right: 30, bottom: 200 });
        assert_eq!(rect * 2, Rect { left: 20, top: 80, right: 60, bottom: 20 });
        assert_eq!(rect * 2 / 2, rect);
        let signed = rect.map(|edge| edge as i32 - 20);
        assert_eq!(signed, Rect { left: -10, top: 20, right: 10, bottom: -10 });
        assert_eq!((signed.width(), signed.height()), (20, 30));
        assert_eq!(signed.scale(0.5), Rect { left: -10, top: 20, right: 0, bottom: 35 });
    }

    // `ResolutionScale::Covering` and `::Closest` of src/tests/video_core/surface_scale.cpp.
    #[test]
    fn resolution_scale_covering() {
        let closest = ResolutionScale::from_factor;
        assert_eq!(ResolutionScale::covering(1800, 400), closest(4.5));
        assert_eq!(ResolutionScale::covering(1416, 400), closest(3.75));
        assert_eq!(ResolutionScale::covering(1801, 400), closest(4.75));
        for host in [400, 100, 0] {
            assert!(ResolutionScale::covering(host, 400).is_native());
        }
    }

    #[test]
    fn resolution_scale_closest() {
        let closest = ResolutionScale::from_factor;
        assert_eq!(closest(5.0), ResolutionScale::whole(5));
        assert_eq!(closest(4.6).factor(), 4.5);
        assert_eq!(closest(4.625).factor(), 4.75); // Halves round away from zero.
        assert_eq!((closest(4.5).rounded_up(), closest(5.0).rounded_up()), (5, 5));
        for factor in [0.3, 0.0, -3.0, f32::NAN] {
            assert!(closest(factor).is_native());
        }
        assert_eq!(format!("{} {}", closest(4.75), ResolutionScale::whole(5)), "4.75 5");
        assert_eq!(ResolutionScale::default(), ResolutionScale::from_halves(2));
        assert_eq!(ResolutionScale::from_halves(3).factor(), 1.5);
        assert_eq!(ResolutionScale::from_halves(3).halves(), 3);
    }

    #[test]
    fn resolution_scale_gives_each_host_pixel_to_the_guest_pixel_of_its_centre() {
        for steps in 4..=72 {
            let scale = ResolutionScale::from_steps(steps);
            let mut host = 0;
            for guest in 0..100 {
                assert_eq!(scale.scale(guest), host, "guest pixel {guest} at {scale}x");
                // The centre of the host pixel, in eighths of a host pixel, is before the end of the guest pixel.
                while host * 8 + 4 < (guest + 1) * steps * 2 {
                    host += 1;
                    assert_eq!(scale.unscale(host), guest + 1, "{host} host pixels at {scale}x");
                }
            }
        }
        // Whole tiles take up whole host pixels at every scale.
        assert_eq!(ResolutionScale::from_steps(5).scale(8), 10);
        assert_eq!(ResolutionScale::ONE.unscale(0), 0);
    }

    fn assert_near<const N: usize>(a: [f32; N], b: [f32; N]) {
        assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-6), "{a:?} {b:?}");
    }

    #[test]
    fn quaternions_rotate() {
        let turn = std::f32::consts::FRAC_PI_2;
        let about_z = Quaternion::from_axis_angle([0.0, 0.0, 1.0], turn);
        let about_x = Quaternion::from_axis_angle([1.0, 0.0, 0.0], turn);
        assert_near(about_z.rotate([1.0, 0.0, 0.0]), [0.0, 1.0, 0.0]);
        assert_near(about_z.inverse().rotate([1.0, 0.0, 0.0]), [0.0, -1.0, 0.0]);
        // The right factor turns first.
        assert_near((about_x * about_z).rotate([1.0, 2.0, 3.0]), about_x.rotate(about_z.rotate([1.0, 2.0, 3.0])));
        let doubled = about_z + about_z;
        assert_eq!(doubled - about_z, about_z);
        let unit = doubled.normalized();
        assert_near([unit.xyz[2], unit.w], [about_z.xyz[2], about_z.w]);
    }

    #[test]
    fn min_max_at_every_length_and_place() {
        assert_eq!(find_min_max_u8(&[]), (0xFF, 0));
        assert_eq!(find_min_max_u16(&[]), (0xFFFF, 0));
        for len in 1..70 {
            for at in 0..len {
                let mut data = vec![100u8; len];
                data[at] = 3;
                data[(at + 1) % len] = 250;
                let expected = if len == 1 { (250, 250) } else { (3, 250) };
                assert_eq!(find_min_max_u8(&data), expected);
                let wide: Vec<u16> = data.iter().map(|&v| u16::from(v) * 257).collect();
                assert_eq!(find_min_max_u16(&wide), (expected.0 as u16 * 257, expected.1 as u16 * 257));
            }
        }
    }

    #[test]
    fn flip_swaps_lines() {
        for height in 0..5 {
            let mut picture: Vec<u8> = (0..height as u8).flat_map(|line| [line; 12]).collect();
            flip_rgba8_texture(&mut picture, 3, height);
            assert_eq!(picture, (0..height as u8).rev().flat_map(|line| [line; 12]).collect::<Vec<_>>());
        }
        flip_rgba8_texture(&mut [], 0, 5);
    }
}
