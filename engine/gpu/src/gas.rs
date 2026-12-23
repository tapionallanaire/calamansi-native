//! the PICA200's gas: draws add up a density per pixel, and a later draw turns the sum into an alpha thru the fog's table
//!
//! DMP's patent (WO2008015780) keeps two 16 bit sums a pixel, the plain one and one where what a surface cuts off is
//! left out: each fragment adds its density times how far the depth buffer lies behind it, times a scale, from 0 to 1.
//! Monster Hunter Stories does its depth of field w/ it, a quad at the camera leaves the scene's depth as the density
//! and the table, a V around the depth in focus, makes it how blurred a pixel is.
//!
//! ponytail: only the alpha is worked out, the color stays the combiners', no title seen shades gas in color (0x120 to 0x124)

use crate::blend;
use crate::fog;
use crate::registers::*;

/// a float16, what the density gets multiplied by on its way into the table
const REG_ATTENUATION: usize = 0x0E4;
/// the scale of the depth difference as 16.8 fixed point, and in bits 24 and 25 which side of the surface counts
const REG_DELTA_Z: usize = 0x126;
/// the low two bits of the color operation register: a draw that adds up gas
const OPERATION_GAS: u32 = 1;
/// additive for the color and the alpha
const ADD: u32 = 0x1111_0000;
/// the depth test's bits, on and always passing
const TEST_ALWAYS: u32 = 1 | 1 << 4;

/// how a draw adds its density to a pixel's sums
#[derive(Clone, Copy)]
pub(crate) struct Accumulate {
    pub(crate) scale: f32,
    /// 0 never, 1 always, 2 behind the surface, 3 in front of it
    pub(crate) function: u32,
}

impl Accumulate {
    pub(crate) fn read(registers: &[u32]) -> Option<Accumulate> {
        let delta = registers[REG_DELTA_Z];
        (registers[REG_COLOR_OPERATION] & 3 == OPERATION_GAS)
            .then_some(Accumulate { scale: (delta & 0xFF_FFFF) as f32 / 256.0, function: (delta >> 24) & 3 })
    }

    /// what a fragment adds, the plain sum in the pixel's low half and the cut off one in its high half,
    /// a whole density being 255
    pub(crate) fn density(self, density: u8, depth: f32, stored: Option<f32>) -> [u8; 4] {
        let cut = stored.map_or(1.0, |stored| {
            let counts = match self.function {
                0 => false,
                1 => true,
                2 => depth > stored,
                _ => depth < stored,
            };
            if counts { ((stored - depth).abs() * self.scale).clamp(0.0, 1.0) } else { 0.0 }
        });
        [0, (density as f32 * cut) as u8, 0, density]
    }
}

/// a draw that turns the sums into an alpha
#[derive(Clone, Copy)]
pub(crate) struct Shade {
    pub(crate) attenuation: f32,
    /// the sum w/ what surfaces cut off left out, not the plain one
    pub(crate) cut: bool,
    /// the texture unit holding the sums, the last combiner's third color source
    pub(crate) unit: usize,
}

impl Shade {
    pub(crate) fn read(registers: &[u32]) -> Option<Shade> {
        let mode = registers[fog::REG_MODE];
        let source = (registers[LAST_STAGE] >> 8) & 0xF;
        (mode & 7 == fog::MODE_GAS).then(|| Shade {
            attenuation: crate::proctex::half_to_f32(registers[REG_ATTENUATION] as u16),
            cut: mode & 8 != 0,
            unit: match source {
                4 => 1,
                5 => 2,
                _ => 0,
            },
        })
    }

    pub(crate) fn alpha(self, sums: [f32; 4], table: &fog::Table) -> u8 {
        let [r, g, b, a] = sums.map(|c| (c * 255.0).round());
        let sum = if self.cut { r * 256.0 + g } else { b * 256.0 + a };
        (table.factor(sum / 255.0 * self.attenuation) * 255.0) as u8
    }
}

/// the registers of the last combiner stage
const LAST_STAGE: usize = 0x0F8;

/// a draw that adds up gas as the rest of the pipeline takes it: it blends additively whatever the registers say,
/// has the depth buffer at hand w/ the test off too, and for the GPU, which can't read the depth it draws w/,
/// as texture unit 2
///
/// ponytail: sums past 255 in a byte stop there instead of carrying, which takes more than one whole layer of gas.
/// a draw that uses unit 2 itself, or a depth buffer other than d24s8, isn't cut off by surfaces on the GPU
pub(crate) fn accumulating(registers: &[u32], (width, height): (u32, u32), gpu: bool) -> Option<Vec<u32>> {
    Accumulate::read(registers)?;
    let mut changed = registers.to_vec();
    changed[REG_COLOR_OPERATION] |= 0x100;
    changed[REG_BLEND_FUNC] = ADD;
    debug_assert!(blend::Blend::read(&changed).is_some());
    if changed[REG_DEPTH_COLOR_MASK] & 1 == 0 {
        changed[REG_DEPTH_COLOR_MASK] = changed[REG_DEPTH_COLOR_MASK] & !0x70 | TEST_ALWAYS;
    }
    if gpu && reads_depth(registers) {
        const UNIT2: usize = 0x99;
        changed[REG_TEXTURE_CONFIG] |= 1 << 2;
        changed[UNIT2 + 1] = width << 16 | height;
        // nearest, clamped
        changed[UNIT2 + 2] = 0;
        changed[UNIT2 + 4] = registers[REG_DEPTH_BUFFER_ADDRESS];
        changed[UNIT2 + 5] = 0;
    }
    Some(changed)
}

/// if a gas draw on the GPU gets the depth buffer as unit 2
fn reads_depth(registers: &[u32]) -> bool {
    registers[REG_TEXTURE_CONFIG] & (1 << 2) == 0 && registers[REG_DEPTH_BUFFER_FORMAT] & 3 == 3
}
