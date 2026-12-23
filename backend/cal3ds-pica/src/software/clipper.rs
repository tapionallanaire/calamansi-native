// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-software-renderer`: vertices, clipping and the geometry of triangles (`sw_clipper.cpp`).

use crate::F24;
use crate::regs::{CubeFace, RasterizerRegs, Semantic, TexturingRegs};
use crate::shader::OutputVertex;
use cal3ds_api::PAddr;
use cal3ds_common::math::vector;

/// Certain games render 2D elements very close to clip plane 0 resulting in very tiny negative/positive z values when
/// computing with f32 precision, causing some vertices to get erroneously clipped. A very small epsilon value for clip
/// plane comparison works around this.
const EPSILON_Z: f32 = 0.00000001;

const POSITION: usize = Semantic::POSITION_X.0 as usize;
const QUATERNION: usize = Semantic::QUATERNION_X.0 as usize;

#[derive(Clone, Copy)]
pub(super) struct Vertex {
    /// By [`Semantic`]. After [`Self::project`] everything is divided by w, and in the place of w there is 1 / w.
    pub values: [F24; 24],
    pub screen: [F24; 3],
}

impl Vertex {
    pub fn new(vertex: &OutputVertex) -> Self {
        Self { values: bytemuck::cast(*vertex), screen: [F24::ZERO; 3] }
    }
    fn four(&self, first: usize) -> [F24; 4] {
        *self.values[first..].first_chunk().unwrap()
    }
    fn position(&self) -> [F24; 4] {
        self.four(POSITION)
    }
    /// 1 is this, 0 the other. Not after [`Self::project`].
    fn lerp(&self, factor: F24, other: &Self) -> Self {
        let rest = F24::ONE - factor;
        let values = std::array::from_fn(|i| self.values[i] * factor + other.values[i] * rest);
        Self { values, ..*self }
    }
    fn project(&mut self, regs: &RasterizerRegs) {
        let [x, y, z, w] = self.position();
        let inverse = F24::ONE / w;
        self.values[POSITION + 3] = inverse;
        for value in &mut self.values[QUATERNION..] {
            *value = *value * inverse;
        }
        let corner = regs.viewport_corner();
        let place = |value: F24, half_size, corner: i32| {
            (value * inverse + F24::ONE) * F24::from_raw(half_size) + F24::new(corner as f32)
        };
        self.screen =
            [place(x, regs.viewport_size_x(), corner.x()), place(y, regs.viewport_size_y(), corner.y()), z * inverse];
    }
}

/// Clips a triangle and calls `draw` with the vertices of each triangle that is left.
pub(super) fn clip_triangle(regs: &RasterizerRegs, triangle: &[OutputVertex; 3], mut draw: impl FnMut([&Vertex; 3])) {
    let mut polygon: Vec<_> = triangle.iter().map(Vertex::new).collect();
    // Opposite quaternions are the same rotation, but between them lies the wrong way round.
    let first = polygon[0].four(QUATERNION);
    for vertex in &mut polygon[1..] {
        if vector::dot(vertex.four(QUATERNION), first) < F24::ZERO {
            for value in &mut vertex.values[QUATERNION..QUATERNION + 4] {
                *value = *value * F24::new(-1.0);
            }
        }
    }

    // NOTE: We clip against a w=epsilon plane to guarantee that the output has a positive w value.
    // TODO: Not sure if this is a valid approach. Also should probably instead use the smallest epsilon possible within
    // f24 accuracy.
    const EPSILON: f32 = 0.00001;
    const EDGES: [([f32; 4], f32); 7] = [
        ([-1.0, 0.0, 0.0, 1.0], 0.0),    // x = +w
        ([1.0, 0.0, 0.0, 1.0], 0.0),     // x = -w
        ([0.0, -1.0, 0.0, 1.0], 0.0),    // y = +w
        ([0.0, 1.0, 0.0, 1.0], 0.0),     // y = -w
        ([0.0, 0.0, -1.0, 0.0], 0.0),    // z =  0
        ([0.0, 0.0, 1.0, 1.0], 0.0),     // z = -w
        ([0.0, 0.0, 0.0, 1.0], EPSILON), // w = EPSILON
    ];
    let edges = EDGES.map(|(plane, bias)| (plane.map(F24::new), F24::new(bias)));
    let own = regs.clip_enable().then(|| (regs.clip_coefficients(), F24::ZERO));
    for (plane, bias) in edges.into_iter().chain(own) {
        polygon = clip(&polygon, plane, bias);
        if polygon.len() < 3 {
            return;
        }
    }

    for vertex in &mut polygon {
        vertex.project(regs);
    }
    for pair in polygon[1..].windows(2) {
        draw([&polygon[0], &pair[0], &pair[1]]);
    }
}

/// One step of the Sutherland-Hodgman algorithm. It changes the order of vertices in some cases.
fn clip(polygon: &[Vertex], plane: [F24; 4], bias: F24) -> Vec<Vertex> {
    let distance = |vertex: &Vertex| {
        let [x, y, z, w] = vertex.position();
        vector::dot([x + F24::ZERO, y + F24::ZERO, z + F24::ZERO, w + bias], plane)
    };
    let is_inside = |distance: F24| distance >= F24::new(-EPSILON_Z);
    let mut clipped = Vec::with_capacity(polygon.len() + 1);
    let mut before = &polygon[polygon.len() - 1];
    let mut before_distance = distance(before);
    for vertex in polygon {
        let here = distance(vertex);
        if is_inside(here) != is_inside(before_distance) {
            clipped.push(vertex.lerp(before_distance / (before_distance - here), before));
        }
        if is_inside(here) {
            clipped.push(*vertex);
        }
        (before, before_distance) = (vertex, here);
    }
    clipped
}

/// Place on the screen in 12.4 fixed point. It is assumed that this is what the rasterizer calculates with.
pub(super) type Fixed = [u16; 2];

pub(super) fn to_fixed(vertex: &Vertex) -> Fixed {
    // Rounding here is necessary to prevent garbage pixels at triangle borders. What does not fit wraps.
    [0, 1].map(|axis| (vertex.screen[axis].get() * 16.0).round() as i32 as u16)
}

/// Twice the area of a triangle. Positive if it is wound counter-clockwise. It wraps for triangles of more than half
/// the range of the coordinates.
pub(super) fn signed_area([ax, ay]: Fixed, [bx, by]: Fixed, [cx, cy]: Fixed) -> i32 {
    let difference = |a: u16, b: u16| i32::from(a) - i32::from(b);
    let left = difference(bx, ax).wrapping_mul(difference(cy, ay));
    left.wrapping_sub(difference(by, ay).wrapping_mul(difference(cx, ax)))
}

/// Triangle filling rules: pixels on the right-sided edge or on flat bottom edges are not drawn. Pixels on any other
/// triangle border are drawn. This is implemented with three bias values which are added to the barycentric coordinates
/// w0, w1 and w2, respectively.
///
/// NOTE: These are the PSP filling rules. Not sure if the 3DS uses the same ones...
pub(super) fn is_right_side_or_flat_bottom(vertex: Fixed, line1: Fixed, line2: Fixed) -> bool {
    if line1[1] == line2[1] {
        // Just check if vertex is above us => bottom line parallel to x-axis
        return vertex[1] < line1[1];
    }
    // Check if vertex is on our left => right side
    let ([x, y], [x1, y1], [x2, y2]) = (vertex.map(i32::from), line1.map(i32::from), line2.map(i32::from));
    x < x1.wrapping_add((x2 - x1).wrapping_mul(y - y1).wrapping_div(y2 - y1))
}

/// Coordinates in a face of a cube map, the distance for shadows, and the texture of the face.
pub(super) fn cube_coordinates(u: F24, v: F24, w: F24, regs: &TexturingRegs) -> (F24, F24, F24, PAddr) {
    let [abs_u, abs_v, abs_w] = [u, v, w].map(|c| c.get().abs());
    let (face, x, y, z) = if abs_u > abs_v && abs_u > abs_w {
        if u > F24::ZERO { (CubeFace::PositiveX, -w, -v, u) } else { (CubeFace::NegativeX, -w, v, u) }
    } else if abs_v > abs_w {
        if v > F24::ZERO { (CubeFace::PositiveY, u, w, v) } else { (CubeFace::NegativeY, -u, w, v) }
    } else if w > F24::ZERO {
        (CubeFace::PositiveZ, u, -v, w)
    } else {
        (CubeFace::NegativeZ, u, v, w)
    };
    let half = F24::new(0.5);
    let distance = F24::new(z.get().abs());
    (x / z * half + half, y / z * half + half, distance, regs.cube_physical_address(face))
}
