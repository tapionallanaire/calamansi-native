// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-draw-facts`: whether the triangles of a draw cover its viewport (`cover_cache.h`,
//! `viewport_cover_policy.h`).
//!
//! What cannot be told counts as not covered: a wrong "covered" has the renderer drop a picture that shows.

use super::shading::{DEPTH_TOLERANCE, Draw, SLIVER, dump, is_list, kept_side, viewport_size};
use crate::F24;
use crate::core::{MAX_COVER_VERTICES, MAX_COVER_VERTICES_LARGE};
use crate::regs::{CompareFunc, RegsInternal, TriangleTopology};
use cal3ds_common::logging::PROFILING;

pub(super) type Point = [f32; 2];
/// Works out what a draw is known by among the meshes that did not cover.
pub(super) type StateOf<'s, 'a> = &'s mut dyn FnMut(&mut Draw<'a>) -> u64;

/// Every pixel is covered whose middle is, so triangles may end up to nearly half a pixel inside of the viewport.
const MAX_INSIDE: f32 = 0.45;
/// How far inside still counts as at the edge itself.
const MAX_INSIDE_EXACTLY: f32 = 0.01;

/// The part of a convex polygon where the value is not negative.
pub(super) fn clip<const N: usize>(polygon: &[[f32; N]], out: &mut Vec<[f32; N]>, value: impl Fn(&[f32; N]) -> f32) {
    out.clear();
    for (from, to) in edges(polygon) {
        let (from_value, to_value) = (value(&from), value(&to));
        if from_value >= 0.0 {
            out.push(from);
        }
        if (from_value > 0.0 && to_value < 0.0) || (from_value < 0.0 && to_value > 0.0) {
            let along = from_value / (from_value - to_value);
            out.push(std::array::from_fn(|i| from[i] + (to[i] - from[i]) * along));
        }
    }
}
fn edges<const N: usize>(polygon: &[[f32; N]]) -> impl Iterator<Item = ([f32; N], [f32; N])> {
    polygon.iter().zip(polygon.iter().cycle().skip(1)).map(|(from, to)| (*from, *to))
}
/// The part of the polygon to the left of the line from `a` to `b`, or to its right.
fn side_of(polygon: &[Point], a: Point, b: Point, left: bool) -> Vec<Point> {
    let mut part = Vec::with_capacity(polygon.len() + 1);
    clip(polygon, &mut part, |c| {
        let cross = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if left { cross } else { -cross }
    });
    part
}
/// The part of the polygon in the box.
pub(super) fn inside_box(polygon: &[Point], low: Point, high: Point) -> Vec<Point> {
    let corners = [low, [high[0], low[1]], high, [low[0], high[1]]];
    edges(&corners).fold(polygon.to_vec(), |part, (from, to)| side_of(&part, from, to, true))
}
/// Positive if the corners go round counter-clockwise.
pub(super) fn signed_area(polygon: &[Point]) -> f32 {
    edges(polygon).fold(0.0, |twice, (from, to)| twice + (from[0] * to[1] - to[0] * from[1])) / 2.0
}
/// Takes the convex shape away from the pieces.
fn take_away(pieces: &mut Vec<Vec<Point>>, shape: &[Point]) {
    // Counter-clockwise, so that its inside is to the left of each of its edges.
    let mut shape = shape.to_vec();
    if signed_area(&shape) < 0.0 {
        shape.reverse();
    }
    let mut left_over = Vec::new();
    for mut inside in pieces.drain(..) {
        for (from, to) in edges(&shape) {
            if inside.len() < 3 {
                break;
            }
            // Cutting leaves corners that fall together: no edge between those.
            if (to[0] - from[0]).abs() + (to[1] - from[1]).abs() < 1e-6 {
                continue;
            }
            let outside = side_of(&inside, from, to, false);
            if outside.len() >= 3 && signed_area(&outside).abs() > SLIVER {
                left_over.push(outside);
            }
            inside = side_of(&inside, from, to, true);
        }
    }
    *pieces = left_over;
}

/// Whether triangles cover the four edges of the viewport without a gap.
///
/// Beside a look at the middle of each pixel this makes sure that every pixel of an upscaled target is overwritten, so
/// that what the target held need not be loaded.
#[derive(Default)]
pub(super) struct EdgeCoverage {
    /// Bottom, top, left and right: from where to where triangles cover them.
    spans: [Vec<(f32, f32)>; 4],
    overflowed: bool,
}
impl EdgeCoverage {
    /// From the edge of the viewport, as in [`MAX_INSIDE_EXACTLY`].
    const INSET: f32 = 0.01;
    /// For the seams that rounding leaves where triangles are cut.
    const MAX_GAP: f32 = 1e-3;
    /// More of them on one edge count as not covered.
    const MAX_SPANS: usize = 256;

    pub fn add(&mut self, polygon: &[Point], size: Point) {
        if self.overflowed || polygon.len() < 3 || !size.iter().all(|&size| size > 2.0 * Self::INSET) {
            return;
        }
        for (edge, spans) in self.spans.iter_mut().enumerate() {
            let (line, across, along) = Self::edge(edge, size);
            let (mut low, mut high) = (f32::MAX, f32::MIN);
            let mut reach = |value: f32| (low, high) = (low.min(value), high.max(value));
            for (a, b) in edges(polygon) {
                if a[across] == line && b[across] == line {
                    reach(a[along]);
                    reach(b[along]);
                } else if (a[across] <= line) != (b[across] <= line) {
                    let t = (line - a[across]) / (b[across] - a[across]);
                    reach(a[along] + (b[along] - a[along]) * t);
                } else if a[across] == line {
                    reach(a[along]);
                }
            }
            let (low, high) = (low.max(Self::INSET), high.min(size[along] - Self::INSET));
            if high > low {
                if spans.len() >= Self::MAX_SPANS {
                    self.overflowed = true;
                    return;
                }
                spans.push((low, high));
            }
        }
    }
    /// Where the edge lies, the axis across it and the one along it.
    fn edge(edge: usize, size: Point) -> (f32, usize, usize) {
        let across = if edge < 2 { 1 } else { 0 };
        (if edge.is_multiple_of(2) { Self::INSET } else { size[across] - Self::INSET }, across, 1 - across)
    }
    pub fn covers_all(&mut self, size: Point) -> bool {
        !self.overflowed
            && size.iter().all(|&size| size > 2.0 * Self::INSET)
            && self.spans.iter_mut().enumerate().all(|(edge, spans)| {
                let end = size[Self::edge(edge, size).2] - Self::INSET;
                spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                let mut covered = Self::INSET;
                for &(low, high) in &*spans {
                    if low > covered + Self::MAX_GAP {
                        return false;
                    }
                    covered = covered.max(high);
                }
                covered + Self::MAX_GAP >= end
            })
    }
}

/// A mesh that did not cover its viewport.
#[derive(Clone, Copy, Default)]
struct Miss {
    state: u64,
    misses: u32,
    /// How many times it is not looked at.
    rest: u32,
}

/// Kept between draws.
#[derive(Default)]
pub(super) struct CoverCache {
    /// Bit per pixel of the console, row by row. Here for its room.
    bits: Vec<u64>,
    misses: [Miss; 8],
    next_miss: usize,
    /// Backdrops that the log has had.
    told: u32,
}

/// Whether the triangles cover the viewport: `Some(true)` up to its edges, `Some(false)` every pixel of the console.
type Covers = Option<bool>;

impl CoverCache {
    /// Of a draw of [`MAX_COVER_VERTICES`] at the most.
    pub fn covers_viewport<'a>(&mut self, draw: &mut Draw<'a>, state: StateOf<'_, 'a>) -> Covers {
        let regs = draw.regs;
        let topology = regs.pipeline.triangle_topology();
        let list = is_list(topology);
        let count = if list { 6 } else { 4 };
        if !draw.is_plain() {
            return None;
        }
        if draw.count() != count {
            return self.mesh_covers_viewport(draw, state);
        }
        // A full-screen pass is often drawn a fraction of a pixel off the viewport. It replaces what the target holds as
        // long as its triangles cover the centre of every pixel, which they do with each vertex less than half a pixel
        // inside of its corner. A pixel is one of the console's here: that is where the game means the triangles to end.
        let size = viewport_size(&regs.rasterizer);
        if !(size[0] >= 1.0 && size[1] >= 1.0) || !draw.can_shade(4..=6) {
            return None;
        }
        const MAX_OUTSIDE: f32 = 1.0;
        let mut at_corners = true;
        // Where each vertex ends up, in pixels from the corner it is at (positive to the outside), and that corner: bit 0
        // for the right, bit 1 for the top.
        let (mut offsets, mut positions, mut corners) = ([[0.0; 2]; 6], [[0.0; 2]; 6], [0; 6]);
        for index in 0..count {
            // This is the quick way, for two triangles with their corners at those of the viewport, which is how nearly
            // every full-screen pass is drawn. Two triangles that are not that may cover the viewport all the same (New
            // Super Mario Bros. 2 clears with a quad many times its size): the way for any small mesh finds out, which
            // cuts triangles at the depth range and at the viewport as the GPU does.
            let [x, y, z, w] = draw.wide_vertex(index).position.map(F24::get);
            // A vertex in front of or behind the depth range has its triangle cut.
            if !(w > 0.0) || !(-1.0 - DEPTH_TOLERANCE..=DEPTH_TOLERANCE).contains(&(z / w)) {
                return self.mesh_covers_viewport(draw, state);
            }
            let position = [x / w, y / w];
            let offset = [0, 1].map(|axis| (position[axis].abs() - 1.0) * size[axis] / 2.0);
            if !offset.iter().all(|&offset| offset >= -MAX_INSIDE) {
                // Inside the viewport: with a corner of theirs in it two triangles leave a part of it uncovered (but for
                // one of them covering it alone, which no game was seen to draw). This is where every sprite ends,
                // without more being asked of it.
                dump(|| format!("vertex {index} at {position:?} is {offset:?} pixels off a corner of the viewport"));
                return None;
            }
            if !offset.iter().all(|&offset| offset <= MAX_OUTSIDE) {
                dump(|| {
                    format!(
                        "vertex {index} at {position:?} is {offset:?} pixels outside of the viewport: looked at as a mesh"
                    )
                });
                return self.mesh_covers_viewport(draw, state);
            }
            at_corners &= offset.iter().all(|&offset| offset >= -MAX_INSIDE_EXACTLY);
            (offsets[index], positions[index]) = (offset, position);
            corners[index] = u32::from(position[0] > 0.0) | u32::from(position[1] > 0.0) << 1;
        }

        let first = [0, 1, 2];
        let second = match topology {
            _ if list => [3, 4, 5],
            TriangleTopology::STRIP => [1, 2, 3],
            _ => [0, 2, 3],
        };
        // The corner a triangle lacks, if its vertices are at three different ones.
        let lacking = |triangle: [usize; 3]| {
            let present = triangle.iter().fold(0u32, |present, &index| present | 1 << corners[index]);
            (present.count_ones() == 3).then(|| (!present).trailing_zeros())
        };
        // Two halves of the viewport along a diagonal lack corners opposite each other.
        let halves = lacking(first).zip(lacking(second)).is_some_and(|(first, second)| first ^ second == 3);
        // No gap along that diagonal: the two triangles end in the same places.
        let meet = first.iter().all(|&a| second.iter().all(|&b| corners[a] != corners[b] || offsets[a] == offsets[b]));
        if !halves || !meet {
            return self.mesh_covers_viewport(draw, state);
        }
        // A triangle that faces away from what is kept is not drawn at all.
        if let Some(kept) = kept_side(regs.rasterizer.cull_mode()) {
            let second = if topology == TriangleTopology::STRIP { [2, 1, 3] } else { second };
            let faces = |triangle: [usize; 3]| signed_area(&triangle.map(|index| positions[index])) * kept > 0.0;
            if !(faces(first) && faces(second)) {
                dump(|| format!("covers the viewport but faces away, {:?}", regs.rasterizer.cull_mode()));
                return None;
            }
        }
        Some(at_corners)
    }

    /// Takes every triangle away from the viewport and looks at what is left.
    fn mesh_covers_viewport<'a>(&mut self, draw: &mut Draw<'a>, state: StateOf<'_, 'a>) -> Covers {
        /// Square pixels that may be left uncovered in all, as rounding leaves them.
        const LEFT_BY_ROUNDING: f32 = 1e-2;
        const MOST_PIECES: usize = 256;

        let regs = draw.regs;
        let size = viewport_size(&regs.rasterizer);
        // All of the viewport but a hair at its edges.
        let (low, high) = ([MAX_INSIDE_EXACTLY; 2], size.map(|size| size - MAX_INSIDE_EXACTLY));
        let mut pieces = vec![vec![low, [high[0], low[1]], high, [low[0], high[1]]]];
        let mut triangles = 0;
        let shaded = draw.for_drawn_triangles(MAX_COVER_VERTICES, |shape| {
            triangles += 1;
            take_away(&mut pieces, shape);
            !pieces.is_empty() && pieces.len() <= MOST_PIECES
        });
        let too_many = pieces.len() > MOST_PIECES;

        if !shaded || triangles == 0 || too_many {
            self.tell_backdrop(regs, || {
                format!(
                    "is not taken to cover its viewport: shaded {shaded}, too many pieces {too_many} ({triangles} \
                     triangles gone through, {} pieces left)",
                    pieces.len()
                )
            });
            return None;
        }
        let area = |pieces: &[Vec<Point>]| pieces.iter().fold(0.0, |sum, piece| sum + signed_area(piece).abs());
        if area(&pieces) <= LEFT_BY_ROUNDING {
            dump(|| format!("its {triangles} triangles cover the viewport"));
            return Some(true);
        }
        // Not up to the edges: whether at least to the middles of the pixels there.
        for piece in &mut pieces {
            *piece = inside_box(piece, [MAX_INSIDE; 2], size.map(|size| size - MAX_INSIDE));
        }
        pieces.retain(|piece| piece.len() >= 3);
        let left = area(&pieces);
        dump(|| format!("its {triangles} triangles leave {left:.2} square pixels of the viewport uncovered"));
        if left <= LEFT_BY_ROUNDING {
            return Some(false);
        }
        // What is left may be seams. Each triangle is cut on its own, at the depth range and beside the viewport, and
        // where two that share an edge are cut, the cuts come out a rounding error apart: a gap a hundred-thousandth of a
        // pixel wide and as long as the edge, which adds up to more than rounding is allowed here. A seam is no hole,
        // since no pixel's middle lies in it (the GPU draws the triangles uncut, and their shared edge is one edge). So
        // where little is left, the pixels' middles are asked one by one, as of a large mesh. (Star Fox 64 3D begins each
        // eye's image with a backdrop of 34 vertices that resets colour and depth: after the two of its triangles that
        // span the viewport, 0.01 to 0.02 square pixels were left along the edge they share in some frames and none in
        // others, as the craft turned. In the frames with a seam the image counted as made from the depth the other eye's
        // draws had left, and where those were left out as unseen that was a wrong guess, four in 75 seconds of flight.)
        const SEAMS_AT_MOST: f32 = 1.0;
        if left <= SEAMS_AT_MOST {
            let state = state(draw);
            if self.large_mesh_covers(draw, state, false).is_some() {
                return Some(false);
            }
        }
        self.tell_backdrop(regs, || {
            let points = pieces.iter().flatten();
            let (low, high) = points.fold((size, [0.0f32; 2]), |(low, high), point| {
                ([0, 1].map(|i| low[i].min(point[i])), [0, 1].map(|i| high[i].max(point[i])))
            });
            format!(
                "leaves {left:.2} square pixels of its viewport of {size:?} uncovered after {triangles} triangles, within \
                 {low:.1?} to {high:.1?}"
            )
        });
        None
    }
    /// For the log of builds that say more: a backdrop (a mesh drawn with the depth test at always that writes depth)
    /// found not to cover its viewport, and by what.
    fn tell_backdrop(&mut self, regs: &RegsInternal, text: impl FnOnce() -> String) {
        let (merger, vertices) = (regs.framebuffer.output_merger(), regs.pipeline.num_vertices());
        if PROFILING
            && self.told < 24
            && vertices >= 8
            && merger.depth_test_enable()
            && merger.depth_write_enable()
            && merger.depth_test_func() == CompareFunc::ALWAYS
        {
            self.told += 1;
            log::info!(target: "HW.GPU", "Cover test: a backdrop of {vertices} vertices {}", text());
        }
    }

    /// Looks at the middle of every pixel, which shades all vertices of the mesh. `state` names it. With `edges` also
    /// whether it covers the viewport up to its edges.
    pub fn large_mesh_covers(&mut self, draw: &mut Draw<'_>, state: u64, edges: bool) -> Covers {
        // A mesh that was found not to cover its viewport a few times running is not looked at for a while: one that
        // covers nothing would cost all its vertices with every frame. (One that does cover is looked at every time: that
        // it did the frame before says nothing of this one.)
        const MISSES_BEFORE_REST: u32 = 3;
        const REST: u32 = 512;
        let known = self.misses.iter().rposition(|miss| miss.state == state);
        if let Some(miss) = known.map(|known| &mut self.misses[known])
            && miss.rest != 0
        {
            miss.rest -= 1;
            return None;
        }

        let covers = self.covers_pixels(draw, edges);
        dump(|| format!("a mesh covers every pixel of its viewport: {}", covers.is_some()));
        if covers.is_some() {
            if let Some(known) = known {
                self.misses[known].misses = 0;
            }
            return covers;
        }
        let known = known.unwrap_or_else(|| {
            let place = self.next_miss % self.misses.len();
            self.next_miss = place + 1;
            self.misses[place] = Miss { state, ..Miss::default() };
            place
        });
        let miss = &mut self.misses[known];
        miss.misses += 1;
        if miss.misses >= MISSES_BEFORE_REST {
            (miss.misses, miss.rest) = (0, REST);
        }
        None
    }
    fn covers_pixels(&mut self, draw: &mut Draw<'_>, edges: bool) -> Covers {
        const MOST_ACROSS: f32 = 1024.0;
        let size = viewport_size(&draw.regs.rasterizer);
        // (Written so that sizes that are not numbers do not pass.)
        if !size.iter().all(|size| (1.0..=MOST_ACROSS).contains(&size.round()) && (size - size.round()).abs() <= HAIR) {
            return None;
        }
        let mut grid = PixelGrid::new(&mut self.bits, size.map(|size| size.round() as i32));
        let mut edge_coverage = EdgeCoverage::default();
        let shaded = draw.for_drawn_triangles(MAX_COVER_VERTICES_LARGE, |shape| {
            if edges {
                edge_coverage.add(shape, size);
            }
            grid.fill(shape);
            true
        });
        (shaded && grid.is_full()).then(|| edges && edge_coverage.covers_all(size))
    }
}

/// How far outside of a triangle the middle of a pixel still counts as inside: where two triangles meet, the middle of a
/// pixel on their edge belongs to one of them.
const HAIR: f32 = 1e-3;

/// A bit for each pixel of the console, set where the middle of the pixel is within a triangle that is drawn.
pub(super) struct PixelGrid<'a> {
    bits: &'a mut Vec<u64>,
    columns: i32,
    rows: i32,
}
impl<'a> PixelGrid<'a> {
    pub fn new(bits: &'a mut Vec<u64>, [columns, rows]: [i32; 2]) -> Self {
        let grid = Self { bits, columns, rows };
        grid.bits.clear();
        grid.bits.resize(grid.words() * rows as usize, 0);
        grid
    }
    fn words(&self) -> usize {
        (self.columns as usize).div_ceil(64)
    }
    /// Pixels whose middle lies from `low` to `high`, of `count` in the row or column.
    fn middles(low: f32, high: f32, count: i32) -> std::ops::RangeInclusive<i32> {
        ((low - 0.5 - HAIR).ceil() as i32).max(0)..=((high - 0.5 + HAIR).floor() as i32).min(count - 1)
    }
    pub fn fill(&mut self, shape: &[Point]) {
        /// An edge from its lower end to its upper one, with how far it goes sideways for each row it goes up: then a row
        /// asks every edge where it is with a multiplication and no division.
        #[derive(Clone, Copy, Default)]
        struct Edge {
            low: Point,
            high: Point,
            slope: f32,
        }
        let mut lines = [Edge::default(); 12];
        // One with more edges is not counted on.
        let Some(lines) = lines.get_mut(..shape.len()) else { return };
        let (mut lowest, mut highest) = (f32::MAX, f32::MIN);
        for (line, (from, to)) in lines.iter_mut().zip(edges(shape)) {
            let (low, high) = if from[1] <= to[1] { (from, to) } else { (to, from) };
            let slope = if high[1] != low[1] { (high[0] - low[0]) / (high[1] - low[1]) } else { 0.0 };
            *line = Edge { low, high, slope };
            (lowest, highest) = (lowest.min(from[1]), highest.max(from[1]));
        }
        let words = self.words();
        for row in Self::middles(lowest, highest, self.rows) {
            // Where the line through the middles of this row's pixels is inside the shape.
            let y = row as f32 + 0.5;
            let (mut left, mut right) = (f32::MAX, f32::MIN);
            for Edge { low, high, slope } in lines.iter().filter(|edge| edge.low[1] <= y && edge.high[1] >= y) {
                let ends = if low[1] == high[1] { [low[0], high[0]] } else { [low[0] + (y - low[1]) * slope; 2] };
                (left, right) = (left.min(ends[0]).min(ends[1]), right.max(ends[0]).max(ends[1]));
            }
            if right < left {
                continue;
            }
            let (first, last) = Self::middles(left, right, self.columns).into_inner();
            if first > last {
                continue;
            }
            let (first, last) = (first as usize, last as usize);
            let line = &mut self.bits[row as usize * words..][..words];
            for (word, bits) in line.iter_mut().enumerate().take(last / 64 + 1).skip(first / 64) {
                let from = first.saturating_sub(word * 64);
                let to = (last - word * 64).min(63);
                *bits |= u64::MAX << from & u64::MAX >> (63 - to);
            }
        }
    }
    pub fn is_full(&self) -> bool {
        let words = self.words();
        let last = u64::MAX >> (words * 64 - self.columns as usize);
        self.bits.chunks_exact(words).all(|row| {
            let (end, whole) = row.split_last().expect("a row has a word");
            end & last == last && whole.iter().all(|&word| word == u64::MAX)
        })
    }
}
