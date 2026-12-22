// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-math-strings`: Vector maths, colour codecs, hashes, ResolutionScale, strings, ParamPackage, URL and room data.

/// Edges, not a size: `top` may lie above or below `bottom`, as in the C++.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect<T> {
    pub left: T,
    pub top: T,
    pub right: T,
    pub bottom: T,
}

impl Rect<u32> {
    pub fn width(&self) -> u32 {
        self.right.abs_diff(self.left)
    }
    pub fn height(&self) -> u32 {
        self.top.abs_diff(self.bottom)
    }
}
impl Rect<i32> {
    pub fn width(&self) -> u32 {
        self.right.abs_diff(self.left)
    }
    pub fn height(&self) -> u32 {
        self.top.abs_diff(self.bottom)
    }
}

/// Internal resolution in half steps, so that 1.5x stays exact. `ResolutionScale` of the C++.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResolutionScale(u16);

impl ResolutionScale {
    pub const ONE: Self = Self(2);
    pub const fn from_halves(halves: u16) -> Self {
        Self(halves)
    }
    pub const fn halves(self) -> u16 {
        self.0
    }
    pub fn from_factor(factor: f32) -> Self {
        todo!("common-math-strings")
    }
    pub fn scale(self, value: u32) -> u32 {
        todo!("common-math-strings")
    }
    pub fn unscale(self, value: u32) -> u32 {
        todo!("common-math-strings")
    }
}

/// CityHash64 1.0.x. Texture packs name pictures by it, so the result must match the C++ bit for bit.
pub fn city_hash64(data: &[u8]) -> u64 {
    todo!("common-math-strings")
}
pub fn city_hash128(data: &[u8]) -> [u64; 2] {
    todo!("common-math-strings")
}
/// `Common::ComputeHash64`: for keys that never leave the process or its disk caches.
pub fn hash64(data: &[u8]) -> u64 {
    todo!("common-math-strings")
}
pub fn hash_combine(seed: u64, value: u64) -> u64 {
    todo!("common-math-strings")
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quaternion {
    pub xyz: [f32; 3],
    pub w: f32,
}

/// UTF-16 of the console, up to the first NUL.
pub fn utf16_until_nul(units: &[u16]) -> String {
    todo!("common-math-strings")
}
/// NUL-terminated and zero-filled; a longer text is cut between characters.
pub fn copy_utf16(out: &mut [u16], text: &str) {
    todo!("common-math-strings")
}
/// Bytes up to the first NUL.
pub fn text_until_nul(bytes: &[u8]) -> String {
    todo!("common-math-strings")
}

/// `key:value,key:value` strings of input mappings and camera settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParamPackage(pub std::collections::BTreeMap<String, String>);

impl ParamPackage {
    pub fn parse(text: &str) -> Self {
        todo!("common-math-strings")
    }
    pub fn serialize(&self) -> String {
        todo!("common-math-strings")
    }
}

pub struct SplitUrl {
    pub https: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}
/// Parses a URL without following it. `None` if it has no host.
pub fn split_url(url: &str) -> Option<SplitUrl> {
    todo!("common-math-strings")
}

/// Colour conversions between console formats and RGBA8 (`common/color.h`).
pub mod color {
    pub fn decode_rgb5a1(pixel: u16) -> [u8; 4] {
        todo!("common-math-strings")
    }
    pub fn decode_rgb565(pixel: u16) -> [u8; 4] {
        todo!("common-math-strings")
    }
    pub fn decode_rgba4(pixel: u16) -> [u8; 4] {
        todo!("common-math-strings")
    }
    pub fn encode_rgb5a1(rgba: [u8; 4]) -> u16 {
        todo!("common-math-strings")
    }
    pub fn encode_rgb565(rgba: [u8; 4]) -> u16 {
        todo!("common-math-strings")
    }
    pub fn encode_rgba4(rgba: [u8; 4]) -> u16 {
        todo!("common-math-strings")
    }
}
