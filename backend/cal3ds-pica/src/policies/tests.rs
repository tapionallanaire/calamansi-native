// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-policies`: the cases of `renderer_policies.cpp`, and random draws that `oracle.cpp` in
//! `cal3ds-video/src/policies` gave to the C++.

use super::*;

const SOURCE: PAddr = PAddr(0x1840_0100);
const TARGET: PAddr = PAddr(0x1840_4180);

/// SplitMix64, the same as in the oracle.
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u32) -> u32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % u64::from(n)) as u32
    }
    fn one_in(&mut self, n: u32) -> bool {
        self.below(n) == 0
    }
}
/// FNV-1a of what was decided.
struct Hash(u64);
impl Hash {
    const NEW: Self = Self(0xCBF2_9CE4_8422_2325);
    fn add(&mut self, value: u64) {
        for byte in value.to_le_bytes() {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3);
        }
    }
}

struct Quad {
    target: BlurBuffer,
    positions: [[f32; 2]; 4],
    texels: [[f32; 2]; 4],
}
/// Turned over: the texture's top is at the bottom.
fn quad(dx: f32, dy: f32) -> Quad {
    Quad {
        target: BlurBuffer { addr: TARGET, width: 64, height: 64 },
        positions: [[64.0 + dx, dy], [dx, dy], [64.0 + dx, 64.0 + dy], [dx, 64.0 + dy]],
        texels: [[0.0, 64.0], [64.0, 64.0], [0.0, 0.0], [64.0, 0.0]],
    }
}
fn note(detector: &mut BlurTapDetector, quad: &Quad) -> bool {
    detector.note_draw(&TapDraw {
        target: quad.target,
        source: BlurBuffer { addr: SOURCE, width: 64, height: 64 },
        source_format: 0,
        viewport: (64.0, 64.0),
        positions: &quad.positions,
        texels: &quad.texels,
    })
}

#[test]
fn blur_taps_that_move_the_vertices() {
    // Stella Glow.
    let ring = [
        (-1.25, -1.25),
        (-1.25, 1.25),
        (1.25, 1.25),
        (1.25, -1.25),
        (0.0, 1.25),
        (0.0, -1.25),
        (1.25, 0.0),
        (-1.25, 0.0),
    ];
    let mut detector = BlurTapDetector::default();
    let found = ring.map(|(dx, dy)| note(&mut detector, &quad(dx, dy)));
    assert_eq!(found, [false, true, true, true, true, true, true, true]);
}

#[test]
fn blur_taps_that_move_the_texture() {
    let mut detector = BlurTapDetector::default();
    let corners = [[0.0, 0.0], [64.0, 0.0], [0.0, 64.0], [64.0, 64.0]];
    let found = [0.0, 1.0, 2.0].map(|du| {
        let texels = corners.map(|[x, y]| [x + du, y]);
        note(&mut detector, &Quad { positions: corners, texels, ..quad(0.0, 0.0) })
    });
    assert_eq!(found, [false, true, true]);
}

#[test]
fn no_blur_taps() {
    let mut detector = BlurTapDetector::default();
    let mut both = |make: &dyn Fn(f32) -> Quad| [0.0, 1.0].map(|dx| note(&mut detector, &make(dx)));

    let screen = BlurBuffer { addr: TARGET, width: 240, height: 320 };
    assert_eq!(both(&|dx| Quad { target: screen, ..quad(dx, 0.0) }), [false; 2]);
    // A sprite in an atlas.
    let sprite = [[0.0, 0.0], [16.0, 0.0], [0.0, 16.0], [16.0, 16.0]];
    let sprite = |dx| Quad { positions: sprite.map(|[x, y]| [x + dx, y]), texels: sprite, ..quad(0.0, 0.0) };
    assert_eq!(both(&sprite), [false; 2]);
    // Two texels per pixel.
    let scaled = |dx| Quad { texels: quad(dx, 0.0).texels.map(|[x, y]| [x * 2.0, y]), ..quad(dx, 0.0) };
    assert_eq!(both(&scaled), [false; 2]);

    // No step and too long a step.
    detector.reset();
    assert_eq!([0.0, 0.0, 8.0].map(|dx| note(&mut detector, &quad(dx, 0.0))), [false; 3]);
    assert!(!note(&mut detector, &quad(0.0, 0.0)));
    detector.reset();
    assert!(!note(&mut detector, &quad(1.0, 0.0)));
    // A draw that is no tap ends the blur, one with a value that is no number as well.
    let broken = Quad { positions: [[f32::NAN, 0.0]; 4], ..quad(0.0, 0.0) };
    detector.reset();
    assert_eq!(
        [&quad(0.0, 0.0), &broken, &quad(1.0, 0.0), &quad(2.0, 0.0)].map(|q| note(&mut detector, q)),
        [false, false, false, true]
    );
}

#[test]
fn blur_taps_like_the_oracle() {
    const STEPS: [f32; 8] = [0.0, 0.25, 0.2, 1.0, -1.25, 4.0, 4.5, 2.5];
    const CORNERS: [[f32; 2]; 6] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0], [0.0, 1.0], [1.0, 0.0]];
    let (mut rng, mut hash) = (Rng(1), Hash::NEW);
    let mut detector = BlurTapDetector::default();
    let (mut target, mut source, mut format, mut viewport) = Default::default();
    for i in 0..20000 {
        if i == 0 || rng.one_in(8) {
            let width = if rng.one_in(6) { 512 } else { 64 };
            let addr = PAddr(0x1840_0000 + rng.below(2) * 0x1000);
            target = BlurBuffer { addr, width, height: 64 + rng.below(2) * 64 };
            source = BlurBuffer { addr: PAddr(if rng.one_in(20) { 0 } else { 0x1850_0000 }), width: 64, height: 64 };
            format = rng.below(2);
            viewport = (64.0, if rng.one_in(8) { 0.5 } else { 64.0 });
        }
        let count = if rng.one_in(8) { rng.below(8) } else { 4 + rng.below(3) } as usize;
        let step = [STEPS[rng.below(8) as usize], STEPS[rng.below(8) as usize]];
        let (swapped, moves_texture) = (rng.one_in(4), rng.one_in(2));
        let scale = if rng.one_in(10) { 1.02 + rng.below(4) as f32 * 0.02 } else { 1.0 };
        let size = if rng.one_in(10) { 16.0 + rng.below(3) as f32 * 16.0 } else { 64.0 };
        // The seventh only stands for "too many".
        let (mut positions, mut texels) = ([[0.0; 2]; 7], [[0.0; 2]; 7]);
        for (vertex, corner) in CORNERS.iter().enumerate() {
            let at = corner.map(|value| value * size);
            for axis in 0..2 {
                positions[vertex][axis] = at[axis] + if moves_texture { 0.0 } else { step[axis] };
                texels[vertex][axis ^ usize::from(swapped)] =
                    at[axis] * scale + if moves_texture { step[axis] } else { 0.0 };
            }
        }
        if rng.one_in(20) {
            let more = 0.05 + rng.below(3) as f32 * 0.02;
            texels[rng.below(4) as usize][0] += more;
        }
        if rng.one_in(40) {
            positions[rng.below(4) as usize][1] = f32::NAN;
        }
        if rng.one_in(50) {
            detector.reset();
        }
        let (positions, texels) = (&positions[..count], &texels[..count]);
        let draw = TapDraw { target, source, source_format: format, viewport, positions, texels };
        hash.add(detector.note_draw(&draw).into());
    }
    assert_eq!(hash.0, ORACLE_BLUR);
}
const ORACLE_BLUR: u64 = 0xCFC7_B558_E6DC_96E4;

fn unit(addr: u32, (width, height): (u32, u32), [x0, y0, x1, y1]: [f32; 4]) -> FilterUnit {
    FilterUnit {
        enabled: true,
        is_2d: true,
        linear_filter: true,
        addr: PAddr(addr),
        width,
        height,
        format: 0,
        texels: [[x0, y0], [x1, y0], [x0, y1], [x1, y0], [x0, y1], [x1, y1]],
    }
}
fn filter(units: &[FilterUnit]) -> MultiUnitFilter {
    let mut draw = MultiUnitFilter { vertices: 6, ..Default::default() };
    draw.units[..units.len()].copy_from_slice(units);
    draw
}

#[test]
fn filters_of_one_draw() {
    // Along an axis.
    let tap = |rect| unit(0x1842_2000, (32, 64), rect);
    assert_eq!(filter(&[tap([0.0, 0.0, 32.0, 64.0]), tap([1.0, 0.0, 33.0, 64.0])]).detect(), 0b011);
    // Aslant.
    let tap = |rect| unit(0x1842_2000, (16, 32), rect);
    let turned = [tap([0.0, 0.0, 15.0, 25.0]), tap([0.5, -1.5, 15.5, 23.5]), tap([-0.5, 1.5, 14.5, 26.5])];
    assert_eq!(filter(&turned).detect(), 0b111);
    assert_eq!(filter(&[tap([1.5, 0.5, 16.5, 25.5]), tap([-1.5, -0.5, 13.5, 24.5])]).detect(), 0b011);
    // The pyramid of Fire Emblem Awakening.
    let level = |rect| unit(0x1841_2000, (128, 128), rect);
    let pyramid = [level([0.0, 0.0, 60.0, 100.0]), level([64.0, 0.0, 94.0, 50.0]), level([96.0, 0.0, 111.0, 25.0])];
    assert_eq!(filter(&pyramid).detect(), 0b111);
    assert_eq!(filter(&pyramid.map(|unit| FilterUnit { linear_filter: false, ..unit })).detect(), 0);
}

#[test]
fn no_filters_of_one_draw() {
    let level = |rect| unit(0x1841_2000, (128, 128), rect);
    assert_eq!(filter(&[level([0.0, 0.0, 32.0, 32.0]), level([32.0, 0.0, 64.0, 32.0])]).detect(), 0);
    let scene = |rect| unit(0x1836_8000, (256, 512), rect);
    assert_eq!(filter(&[scene([0.0, 0.0, 240.0, 400.0]), scene([1.0, 0.0, 241.0, 400.0])]).candidates(), 0);
    let other = filter(&[level([0.0, 0.0, 60.0, 100.0]), unit(0x1842_2000, (128, 128), [64.0, 0.0, 94.0, 50.0])]);
    assert_eq!((other.candidates(), other.detect()), (0, 0));
    // Smaller along one axis only.
    let skewed = filter(&[level([0.0, 0.0, 60.0, 100.0]), level([64.0, 0.0, 94.0, 100.0])]);
    assert_eq!((skewed.candidates(), skewed.detect()), (0b011, 0));
}

#[test]
fn filters_like_the_oracle() {
    const STEPS: [f32; 8] = [0.0, 0.5, -1.5, 1.0, 3.0, 3.5, 64.0, 0.45];
    const CORNERS: [[f32; 2]; 6] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
    let (mut rng, mut hash) = (Rng(2), Hash::NEW);
    for _ in 0..20000 {
        let vertices = if rng.one_in(10) { rng.below(9) } else { 6 } as usize;
        let mut draw = MultiUnitFilter { vertices, ..Default::default() };
        let size = [8.0 + rng.below(60) as f32, 8.0 + rng.below(60) as f32];
        for unit in &mut draw.units {
            unit.enabled = !rng.one_in(6);
            unit.is_2d = !rng.one_in(6);
            unit.linear_filter = !rng.one_in(5);
            unit.addr = PAddr(0x1840_0000 + if rng.one_in(5) { 0x1000 } else { 0 });
            unit.width = if rng.one_in(20) { 0 } else { 128 };
            unit.height = if rng.one_in(8) { 512 } else { 128 };
            unit.format = rng.one_in(10).into();
            let x = 1.0 / (1.0 + 0.5 * rng.below(5) as f32);
            let mut part = [x, if rng.one_in(3) { x * (0.7 + 0.1 * rng.below(6) as f32) } else { x }];
            let step = [STEPS[rng.below(8) as usize], STEPS[rng.below(8) as usize]];
            if rng.one_in(2) {
                part = [1.0; 2];
            }
            unit.texels = CORNERS.map(|corner| [0, 1].map(|axis| corner[axis] * size[axis] * part[axis] + step[axis]));
            if rng.one_in(15) {
                let more = 0.05 + 0.02 * rng.below(2) as f32;
                unit.texels[rng.below(6) as usize][0] += more;
            }
            if rng.one_in(30) {
                unit.texels[rng.below(6) as usize][1] = f32::INFINITY;
            }
        }
        hash.add(draw.candidates().into());
        // More vertices than a quad has never get as far as the texels.
        hash.add(draw.detect().into());
    }
    assert_eq!(hash.0, ORACLE_FILTER);
}
const ORACLE_FILTER: u64 = 0xF84F_B1EA_E544_1AC4;

#[test]
fn culls_what_lies_between_pixel_centres() {
    // Draw 130 of Ridge Racer 3D: a visible quad, and the bar that is half a pixel wide.
    let visible = [[47.0, 400.0], [23.0, 400.0], [47.0, 288.0], [47.0, 288.0], [23.0, 400.0], [23.0, 288.0]];
    let bar = [[130.25, 372.0], [129.75, 372.0], [130.25, 28.0], [130.25, 28.0], [129.75, 372.0], [129.75, 28.0]];
    let flat = |points: &[[f32; 2]]| points.iter().map(|&[x, y]| [x, y, 1.0]).collect::<Vec<_>>();
    assert_eq!(SubpixelCull::cull(&flat(&[visible, bar].concat())), (0b1100, false));
    assert_eq!(SubpixelCull::cull(&flat(&bar)), (0b11, true));
    assert_eq!(SubpixelCull::cull(&flat(&bar.map(|[x, y]| [y, x]))), (0b11, true));
    assert_eq!(SubpixelCull::cull(&flat(&visible)), (0, false));

    // In perspective, behind the eye, not a list, too long, and the longest one.
    let bar = flat(&bar);
    let with_w = |w: [f32; 3]| [0, 1, 2].map(|i| [bar[i][0], bar[i][1], w[i]]);
    for w in [[1.0, 1.0, 2.0], [0.0; 3], [-1.0; 3], [f32::NAN; 3], [f32::INFINITY; 3]] {
        assert_eq!(SubpixelCull::cull(&with_w(w)), (0, false), "{w:?}");
    }
    assert_eq!(SubpixelCull::cull(&bar[..4]), (0, false));
    assert_eq!(SubpixelCull::cull(&[]), (0, false));
    assert_eq!(SubpixelCull::cull(&bar.repeat(33)), (0, false));
    assert_eq!(SubpixelCull::cull(&bar.repeat(32)), (u64::MAX, true));
}

#[test]
fn ranges_without_a_pixel_centre() {
    let misses = |(low, high)| SubpixelCull::misses_centres(low, high);
    assert!([(129.75, 130.25), (0.0, 0.4), (-0.25, 0.25)].into_iter().all(misses));
    let hits = [(129.5, 130.0), (130.0, 130.5), (129.0, 130.0), (129.4, 129.6), (0.0, 0.499), (f32::NAN, 1.0)];
    assert!(!hits.into_iter().any(misses));
}

#[test]
fn culls_like_the_oracle() {
    let (mut rng, mut hash) = (Rng(3), Hash::NEW);
    for _ in 0..20000 {
        let count = if rng.one_in(10) { rng.below(200) } else { 3 * (1 + rng.below(64)) };
        let w = if rng.one_in(20) { -1.0 } else { 1.0 + rng.below(3) as f32 };
        let thin = rng.below(4);
        let mut around = [0.0; 2];
        let mut vertices = Vec::new();
        for vertex in 0..count {
            if vertex % 3 == 0 {
                around = [rng.below(400 * 256) as f32 / 256.0, rng.below(240 * 256) as f32 / 256.0];
            }
            let x = around[0] + rng.below(if thin == 0 { 20000 } else { 200 }) as f32 / 256.0;
            let y = around[1] + rng.below(if thin == 1 { 200 } else { 20000 }) as f32 / 256.0;
            vertices.push([x, y, w * if rng.one_in(3000) { 1.0001 } else { 1.0 }]);
        }
        if count != 0 && rng.one_in(20) {
            vertices[rng.below(count) as usize][0] = f32::NAN;
        }
        let (mask, all) = SubpixelCull::cull(&vertices);
        hash.add(mask);
        hash.add(all.into());
    }
    assert_eq!(hash.0, ORACLE_CULL);
}
const ORACLE_CULL: u64 = 0xE5E7_61BF_07D9_6BE4;
