// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/audio_core/hle/filter.{h,cpp}. Copyright 2016 Citra Emulator Project.
//! Unit `audio-dsp-hle-voices`: the two filters that every source has.

use bytemuck::{Pod, Zeroable};

type Sample = [i16; 2];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub(super) struct Filters {
    /// Bits of `SourceConfig::filters_enabled`.
    enabled: u32,
    simple: Simple,
    biquad: Biquad,
}
const SIMPLE: u32 = 1;
const BIQUAD: u32 = 2;

impl Default for Filters {
    fn default() -> Self {
        Self { enabled: 0, simple: Simple::PASS, biquad: Biquad::PASS }
    }
}
impl Filters {
    /// A filter that is switched off loses its coefficients too.
    pub fn enable(&mut self, bits: u16) {
        self.enabled = u32::from(bits) & (SIMPLE | BIQUAD);
        if self.enabled & SIMPLE == 0 {
            self.simple = Simple::PASS;
        }
        if self.enabled & BIQUAD == 0 {
            self.biquad = Biquad::PASS;
        }
    }
    /// `SourceConfig::simple_filter`
    pub fn set_simple(&mut self, [b0, a1]: [i16; 2]) {
        self.simple = Simple { b0: b0.into(), a1: a1.into(), ..self.simple };
    }
    /// `SourceConfig::biquad_filter`
    pub fn set_biquad(&mut self, config: [i16; 5]) {
        let [a2, a1, b2, b1, b0] = config.map(i32::from);
        self.biquad = Biquad { a2, a1, b2, b1, b0, ..self.biquad };
    }
    pub fn process(&mut self, frame: &mut [Sample]) {
        if self.enabled & SIMPLE != 0 {
            frame.iter_mut().for_each(|s| *s = self.simple.next(*s));
        }
        if self.enabled & BIQUAD != 0 {
            frame.iter_mut().for_each(|s| *s = self.biquad.next(*s));
        }
    }
}

/// H(z) = b0 / (1 - a1 z^-1), with 15 fractional bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
struct Simple {
    b0: i32,
    a1: i32,
    y1: Sample,
}
impl Simple {
    const PASS: Self = Self { b0: 1 << 15, a1: 0, y1: [0; 2] };

    fn next(&mut self, x0: Sample) -> Sample {
        self.y1 = std::array::from_fn(|i| shifted([(self.b0, x0[i]), (self.a1, self.y1[i])], 15));
        self.y1
    }
}

/// H(z) = (b0 + b1 z^-1 + b2 z^-2) / (1 - a1 z^-1 - a2 z^-2), with 14 fractional bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
struct Biquad {
    b0: i32,
    b1: i32,
    b2: i32,
    a1: i32,
    a2: i32,
    x1: Sample,
    x2: Sample,
    y1: Sample,
    y2: Sample,
}
impl Biquad {
    const PASS: Self = Self { b0: 1 << 14, b1: 0, b2: 0, a1: 0, a2: 0, x1: [0; 2], x2: [0; 2], y1: [0; 2], y2: [0; 2] };

    fn next(&mut self, x0: Sample) -> Sample {
        let y0 = std::array::from_fn(|i| {
            let terms = [
                (self.b0, x0[i]),
                (self.b1, self.x1[i]),
                (self.b2, self.x2[i]),
                (self.a1, self.y1[i]),
                (self.a2, self.y2[i]),
            ];
            shifted(terms, 14)
        });
        (self.x2, self.x1) = (self.x1, x0);
        (self.y2, self.y1) = (self.y1, y0);
        y0
    }
}

/// The sum of the products, wrapped to 32 bits as in the C++, then shifted and clamped.
fn shifted<const N: usize>(terms: [(i32, i16); N], shift: u32) -> i16 {
    let sum = terms.iter().fold(0i32, |sum, &(factor, sample)| sum.wrapping_add(factor * i32::from(sample)));
    (sum >> shift).clamp(-32768, 32767) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_responses_to_an_impulse() {
        let mut filters = Filters::default();
        filters.enable(1);
        filters.set_simple([0x4000, -0x4000]);
        let mut frame = [[1000, -1000], [0; 2], [0; 2], [0; 2]];
        filters.process(&mut frame);
        // Halves with changing sign. The shift rounds down.
        assert_eq!(frame, [[500, -500], [-250, 250], [125, -125], [-63, 62]]);

        filters.enable(2);
        // b0 = 1, b1 = 0.5, b2 = 0.25, a1 = 0.5, a2 = -0.5
        filters.set_biquad([-0x2000, 0x2000, 0x1000, 0x2000, 0x4000]);
        let mut frame = [[800, 0], [0; 2], [0; 2], [0; 2]];
        filters.process(&mut frame);
        assert_eq!(frame, [[800, 0], [800, 0], [200, 0], [-300, 0]]);
    }

    #[test]
    fn switching_off_forgets_the_coefficients() {
        let mut filters = Filters::default();
        filters.set_simple([0; 2]);
        filters.set_biquad([0; 5]);
        let mut frame = [[7, 8]; 4];
        filters.process(&mut frame);
        assert_eq!(frame, [[7, 8]; 4], "both are off");
        filters.enable(0);
        filters.enable(3);
        filters.process(&mut frame);
        assert_eq!(frame, [[7, 8]; 4], "both pass everything on");
        filters.set_simple([0; 2]);
        filters.process(&mut frame);
        assert_eq!(frame, [[0; 2]; 4]);
    }
}
