// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-policies`: Pure heuristics: render-target scale, blur, readback and culling policies, and frame pacing and resolution policies.
//!
//! The heuristics that `draw_facts` needs, which only look at the vertices of small flat draws. The others are in
//! `cal3ds-video/src/policies.rs`; the same unit owns both files.
//!
//! The comparisons are written so that a value that is not a number falls on the side it does in the C++.

use cal3ds_api::PAddr;

#[cfg(test)]
mod tests;

/// Most pixels of a small blur or filter buffer: 128x256, less than either screen of the console has.
pub const MAX_BLUR_PIXELS: u32 = 128 * 256;

/// Vertices of a quad, as two separate triangles at the most.
fn is_quad(count: usize) -> bool {
    (3..=6).contains(&count)
}
/// Least and greatest value along each axis.
fn bounds(points: &[[f32; 2]]) -> ([f32; 2], [f32; 2]) {
    points.iter().fold((points[0], points[0]), |(low, high), point| {
        ([low[0].min(point[0]), low[1].min(point[1])], [high[0].max(point[0]), high[1].max(point[1])])
    })
}
fn all_finite(points: &[[f32; 2]]) -> bool {
    points.as_flattened().iter().all(|value| value.is_finite())
}

/// A buffer that a tap of a blur reads or writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlurBuffer {
    pub addr: PAddr,
    pub width: u32,
    pub height: u32,
}
impl BlurBuffer {
    pub fn is_small(&self) -> bool {
        u64::from(self.width) * u64::from(self.height) <= u64::from(MAX_BLUR_PIXELS)
    }
}

/// A flat blended draw that may be one tap of a blur.
#[derive(Clone, Copy, Debug)]
pub struct TapDraw<'a> {
    pub target: BlurBuffer,
    pub source: BlurBuffer,
    pub source_format: u32,
    pub viewport: (f32, f32),
    /// Where each vertex lies, in guest pixels.
    pub positions: &'a [[f32; 2]],
    /// Where each vertex takes the source, in guest texels. As many as `positions`.
    pub texels: &'a [[f32; 2]],
}

/// Texel at a pixel: `matrix` times the position, plus `origin`.
#[derive(Clone, Copy, Debug)]
struct TexelMap {
    matrix: [[f32; 2]; 2],
    origin: [f32; 2],
}
impl TexelMap {
    fn at(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        [0, 1].map(|axis| self.matrix[axis][0] * x + self.matrix[axis][1] * y + self.origin[axis])
    }
    fn fit(positions: &[[f32; 2]], texels: &[[f32; 2]]) -> Option<Self> {
        /// Least area of the triangle, doubled, in guest pixels.
        const MIN_TRIANGLE_DET: f32 = 1.0;

        // The largest triangle of any three vertices.
        let (mut det, mut corners) = (0.0_f32, [0, 1, 2]);
        for a in 0..positions.len() {
            for b in a + 1..positions.len() {
                for c in b + 1..positions.len() {
                    let [pa, pb, pc] = [a, b, c].map(|i| positions[i]);
                    let own = (pb[0] - pa[0]) * (pc[1] - pa[1]) - (pc[0] - pa[0]) * (pb[1] - pa[1]);
                    if own.abs() > det.abs() {
                        (det, corners) = (own, [a, b, c]);
                    }
                }
            }
        }
        if det.abs() < MIN_TRIANGLE_DET {
            return None;
        }

        let [p0, p1, p2] = corners.map(|i| positions[i]);
        let [t0, t1, t2] = corners.map(|i| texels[i]);
        let (px1, py1) = (p1[0] - p0[0], p1[1] - p0[1]);
        let (px2, py2) = (p2[0] - p0[0], p2[1] - p0[1]);
        let inverse = 1.0 / det;
        let matrix = [0, 1].map(|axis| {
            let (d1, d2) = (t1[axis] - t0[axis], t2[axis] - t0[axis]);
            [(d1 * py2 - d2 * py1) * inverse, (-d1 * px2 + d2 * px1) * inverse]
        });
        let origin = [0, 1].map(|axis| t0[axis] - matrix[axis][0] * p0[0] - matrix[axis][1] * p0[1]);
        Some(Self { matrix, origin })
    }
    /// One texel per pixel, along the axes or with the axes swapped.
    fn is_one_to_one(&self) -> bool {
        let one = |value: f32| (value.abs() - 1.0).abs() <= JACOBIAN_TOLERANCE;
        let zero = |value: f32| value.abs() <= JACOBIAN_TOLERANCE;
        let [[xx, xy], [yx, yy]] = self.matrix;
        (one(xx) && zero(xy) && zero(yx) && one(yy)) || (zero(xx) && one(xy) && one(yx) && zero(yy))
    }
}
/// How far the texels per pixel may be off.
const JACOBIAN_TOLERANCE: f32 = 1.0 / 32.0;

/// Finds blurs of several draws, whose targets stay at native size.
///
/// They are flat blended quads one after the other, from the same small texture to the same small target at one texel
/// per pixel, each a few texels off the one before (Stella Glow's bloom of 8 taps on 64x64 targets). It does not matter
/// whether the positions or the texture coordinates move. At a higher scale the taps would stamp separate copies.
#[derive(Clone, Debug, Default)]
pub struct BlurTapDetector {
    last: Option<(BlurBuffer, BlurBuffer, u32, TexelMap)>,
}
impl BlurTapDetector {
    /// Whether the draw is a small step from the one before. The first tap of a blur is never told.
    pub fn note_draw(&mut self, draw: &TapDraw) -> bool {
        // Up to the 2.5 texels between the diagonal taps of Stella Glow, and some more.
        const TEXEL_STEP: std::ops::RangeInclusive<f32> = 0.25..=4.0;

        let last = self.last.take();
        let Some(map) = Self::tap(draw) else { return false };
        self.last = Some((draw.target, draw.source, draw.source_format, map));

        last.is_some_and(|(target, source, format, before)| {
            let same_matrix = before.matrix.as_flattened().iter().zip(map.matrix.as_flattened());
            (target, source, format) == (draw.target, draw.source, draw.source_format)
                && same_matrix.into_iter().all(|(a, b)| (a - b).abs() <= JACOBIAN_TOLERANCE)
                && TEXEL_STEP
                    .contains(&(map.origin[0] - before.origin[0]).abs().max((map.origin[1] - before.origin[1]).abs()))
        })
    }
    /// A draw came between that cannot be a tap.
    pub fn reset(&mut self) {
        self.last = None;
    }

    fn tap(draw: &TapDraw) -> Option<TexelMap> {
        /// Part of the viewport that the quad spans at least, which leaves out sprites drawn into an atlas.
        const MIN_COVERAGE: f32 = 0.5;
        /// How far a vertex may be off the fitted map, in texels.
        const VERTEX_FIT_TOLERANCE: f32 = 1.0 / 16.0;

        let (width, height) = draw.viewport;
        if draw.target.addr.is_null()
            || draw.source.addr.is_null()
            || !is_quad(draw.positions.len())
            || !draw.target.is_small()
            || !draw.source.is_small()
            || width < 1.0
            || height < 1.0
            || !all_finite(draw.positions)
            || !all_finite(draw.texels)
        {
            return None;
        }
        let (low, high) = bounds(draw.positions);
        if high[0] - low[0] < width * MIN_COVERAGE || high[1] - low[1] < height * MIN_COVERAGE {
            return None;
        }
        let map = TexelMap::fit(draw.positions, draw.texels).filter(TexelMap::is_one_to_one)?;
        let off = draw.positions.iter().zip(draw.texels).any(|(&position, texel)| {
            let fit = map.at(position);
            (fit[0] - texel[0]).abs() > VERTEX_FIT_TOLERANCE || (fit[1] - texel[1]).abs() > VERTEX_FIT_TOLERANCE
        });
        (!off).then_some(map)
    }
}

/// A texture unit of a draw, as [`MultiUnitFilter`] sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FilterUnit {
    pub enabled: bool,
    pub is_2d: bool,
    /// Both when it is made larger and smaller.
    pub linear_filter: bool,
    pub addr: PAddr,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    /// Where each vertex takes the texture, in guest texels. Only [`MultiUnitFilter::detect`] looks at them.
    pub texels: [[f32; 2]; 6],
}

/// Finds filters of one draw: a flat quad with the same small texture on several units.
///
/// - Taps of a blur, a small step apart along an axis or aslant: one texel in Majora's Mask 3D, (0.5, 1.5) and
///   (1.5, 0.5) in the turned blur of 5 taps of Fire Emblem Awakening.
/// - Levels of a pyramid in one atlas: parts of 60x100, 30x50 and 15x25 in the bloom of Fire Emblem Awakening.
#[derive(Clone, Copy, Debug, Default)]
pub struct MultiUnitFilter {
    pub vertices: usize,
    pub units: [FilterUnit; 3],
}
impl MultiUnitFilter {
    const PAIRS: [(usize, usize); 3] = [(0, 1), (0, 2), (1, 2)];

    /// Bit per unit that shares a small texture with another one: whether it is worth it to work out texels at all.
    pub fn candidates(&self) -> u32 {
        self.units_of_pairs(|_, _| true)
    }
    /// Bit per unit that takes part in a filter.
    pub fn detect(&self) -> u32 {
        self.units_of_pairs(|a, b| {
            Self::is_step(&a.texels[..self.vertices], &b.texels[..self.vertices])
                || (a.linear_filter
                    && b.linear_filter
                    && Self::is_pyramid(&a.texels[..self.vertices], &b.texels[..self.vertices]))
        })
    }

    fn units_of_pairs(&self, matches: impl Fn(&FilterUnit, &FilterUnit) -> bool) -> u32 {
        if !is_quad(self.vertices) {
            return 0;
        }
        Self::PAIRS
            .into_iter()
            .filter(|&(a, b)| self.same_small_texture(a, b) && matches(&self.units[a], &self.units[b]))
            .fold(0, |units, (a, b)| units | 1 << a | 1 << b)
    }
    fn same_small_texture(&self, a: usize, b: usize) -> bool {
        let texture = |unit: &FilterUnit| (unit.addr, unit.width, unit.height, unit.format);
        let (one, other) = (&self.units[a], &self.units[b]);
        one.enabled
            && other.enabled
            // Only the first unit can be anything else.
            && (a != 0 || one.is_2d)
            && texture(one) == texture(other)
            && one.width != 0
            && one.height != 0
            && BlurBuffer { addr: one.addr, width: one.width, height: one.height }.is_small()
    }
    /// All vertices of `b` are off those of `a` by the same small step.
    fn is_step(a: &[[f32; 2]], b: &[[f32; 2]]) -> bool {
        const STEP_TOLERANCE: f32 = 1.0 / 16.0;
        /// Length of the step. The outer taps of the turned blur are (3, 1) apart, which is 3.16.
        const TEXEL_STEP: std::ops::RangeInclusive<f32> = 0.5..=3.5;

        let mut steps = a.iter().zip(b).map(|(a, b)| [b[0] - a[0], b[1] - a[1]]);
        let Some(first) = steps.next().filter(|step| all_finite(&[*step])) else { return false };
        steps.all(|step| (step[0] - first[0]).abs() <= STEP_TOLERANCE && (step[1] - first[1]).abs() <= STEP_TOLERANCE)
            && TEXEL_STEP.contains(&first[0].hypot(first[1]))
    }
    /// One takes a part of the texture that is larger than the other's by about the same factor along both axes.
    fn is_pyramid(a: &[[f32; 2]], b: &[[f32; 2]]) -> bool {
        const MIN_SPAN: f32 = 4.0;
        const MIN_RATIO: f32 = 1.8;
        /// Difference between the ratios of width and height, as a part of the greater one.
        const MAX_ASPECT_DIFFERENCE: f32 = 0.25;

        if !all_finite(a) || !all_finite(b) {
            return false;
        }
        let span = |points| {
            let (low, high) = bounds(points);
            [high[0] - low[0], high[1] - low[1]]
        };
        let (a, b) = (span(a), span(b));
        if a.iter().chain(&b).any(|&span| span < MIN_SPAN) {
            return false;
        }
        let ratio = |axis: usize| if a[axis] >= b[axis] { a[axis] / b[axis] } else { b[axis] / a[axis] };
        let (x, y) = (ratio(0), ratio(1));
        (a[0] >= b[0]) == (a[1] >= b[1])
            && x >= MIN_RATIO
            && y >= MIN_RATIO
            && (x - y).abs() <= MAX_ASPECT_DIFFERENCE * x.max(y)
    }
}

/// Finds triangles of flat draws that cover no pixel on the console.
///
/// Games hide parts of their HUD by making them thinner than a pixel, on the border between two pixels: Ridge Racer 3D
/// draws a warning bar from x 129.75 to 130.25. The centres of the pixels are at 129.5 and 130.5, so the console draws
/// nothing. At a higher scale host pixels have their centres in between and a stray line shows.
#[derive(Clone, Copy, Debug, Default)]
pub struct SubpixelCull;
impl SubpixelCull {
    /// Vertices of the longest triangle list that is looked at: a bit for each of 64 triangles.
    pub const MAX_VERTICES: usize = 64 * 3;

    /// Bit per triangle that lies strictly between the pixel centres of the console, and whether all do.
    ///
    /// `vertices` is a triangle list: x and y in guest pixels, and w of clip space. Nothing is left out of a draw in
    /// perspective, where detail smaller than a pixel has to show at a higher scale.
    pub fn cull(vertices: &[[f32; 3]]) -> (u64, bool) {
        /// How far w may be off that of the first vertex, as a part of it.
        const W_TOLERANCE: f32 = 1e-5;
        const NONE: (u64, bool) = (0, false);

        let (triangles, rest) = vertices.as_chunks::<3>();
        if triangles.is_empty() || !rest.is_empty() || vertices.len() > Self::MAX_VERTICES {
            return NONE;
        }
        let first_w = vertices[0][2];
        let flat = |w: f32| w.is_finite() && (w - first_w).abs() <= W_TOLERANCE * first_w;
        if !(first_w > 0.0 && vertices.iter().all(|vertex| flat(vertex[2]))) {
            return NONE;
        }

        let mut culled = 0;
        for (index, triangle) in triangles.iter().enumerate() {
            let points = triangle.map(|[x, y, _]| [x, y]);
            if !all_finite(&points) {
                return NONE;
            }
            let (low, high) = bounds(&points);
            if Self::misses_centres(low[0], high[0]) || Self::misses_centres(low[1], high[1]) {
                culled |= 1 << index;
            }
        }
        (culled, culled.count_ones() as usize == triangles.len())
    }

    /// No pixel centre of the console, `k + 0.5`, lies in the range or right beside it. `false` for values that are not
    /// finite.
    fn misses_centres(low: f32, high: f32) -> bool {
        /// Triangles that all but touch a centre are kept.
        const MARGIN: f32 = 1.0 / 256.0;

        low.is_finite() && high.is_finite() && low <= high && (low - MARGIN - 0.5).ceil() + 0.5 > high + MARGIN
    }
}
