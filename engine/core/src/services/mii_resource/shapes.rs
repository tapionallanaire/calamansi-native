//! the models of the built-in Mii parts, all made here from formulas: a
//! head is one closed surface, and the face, the back of the head, the
//! canvas the features are drawn on and the hair are pieces of it.
//!
//! x is to the Mii's left, y up from the chin and z out of the face, in the
//! units the console's own parts use, about 54 to the width of a head.

use super::container::Mesh;
use std::f32::consts::{PI, TAU};

pub(super) type Vec3 = [f32; 3];

pub(super) fn add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

pub(super) fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub(super) fn scale(a: Vec3, by: f32) -> Vec3 {
    [a[0] * by, a[1] * by, a[2] * by]
}

pub(super) fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

pub(super) fn normalize(a: Vec3) -> Vec3 {
    let length = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt();
    if length < 1e-6 { [0.0, 0.0, 1.0] } else { scale(a, 1.0 / length) }
}

/// the shape of a head.
#[derive(Clone, Copy)]
pub struct Head {
    /// half the width at the cheeks.
    pub half_width: f32,
    /// how far the chin is under the middle of the head, and the crown over
    /// it.
    pub chin: f32,
    pub crown: f32,
    /// how far the face is before the middle of the head, and the back of
    /// the head behind it.
    pub front: f32,
    pub back: f32,
    /// how much narrower the head is at the chin than at the cheeks, as a
    /// part of the width.
    pub jaw: f32,
    /// how late the narrowing starts on the way down: 2 for an even taper,
    /// more for cheeks that stay wide down to a jaw.
    pub jaw_power: f32,
    /// how square the outline is, 2 for an ellipse, at the cheeks and above
    /// and then at the chin.
    pub squareness: f32,
    pub chin_squareness: f32,
}

/// the directions from the middle of the head that the face covers, as the
/// angle from straight ahead. the back of the head is the rest.
const FACE_ANGLE: f32 = 0.62 * PI;
/// how far before that edge, as the cosine of the angle, a face has come
/// back to the round head's shape.
const FACE_BLEND: f32 = 0.3;
/// the angle the canvas for the features covers.
const CANVAS_ANGLE: f32 = 0.5 * PI;
/// how far the canvas floats before the skin, so that it is drawn over it.
const CANVAS_LIFT: f32 = 0.3;
/// the side, in the head's units, of the square the features' picture is
/// stretched over, and where its middle row is on the head.
pub const CANVAS_SIDE: f32 = 88.0;
/// the points around the head a model has per ring.
const AROUND: usize = 20;

impl Head {
    /// the head the hair, the skull and the noses are made for. the faces
    /// differ from it under the eyes and before the ears only, so that every
    /// hair fits every face.
    pub const ROUND: Head = Head { half_width: 27.0, chin: 29.0, crown: 34.0, front: 24.0, back: 25.0, jaw: 0.2, jaw_power: 2.0, squareness: 2.4, chin_squareness: 2.4 };

    /// the face shapes a Mii can have, by their index.
    pub fn face_shape(index: usize) -> Head {
        // the chin's depth, the narrowing, how late it starts, the chin's squareness
        let (chin, jaw, jaw_power, chin_squareness) = match index {
            0 => (29.0, 0.30, 2.0, 2.2),   // oval, soft point
            1 => (28.0, 0.16, 2.0, 2.4),   // oval, rounder chin
            2 => (33.0, 0.40, 2.0, 2.2),   // longer, narrower
            3 => (28.0, 0.05, 3.0, 3.6),   // wide square jaw
            4 => (29.5, 0.22, 3.5, 2.8),   // square, slight point
            5 => (26.0, 0.00, 2.0, 4.0),   // wide, flat chin
            6 => (27.0, 0.05, 2.0, 2.8),   // wide and soft
            7 => (32.0, 0.10, 3.0, 3.0),   // long soft square
            8 => (34.0, 0.55, 1.6, 2.0),   // narrow, long, pointed
            9 => (24.0, -0.05, 2.0, 2.4),  // short, wide, round
            10 => (29.0, 0.50, 3.0, 2.0),  // wide cheeks, pointed chin
            _ => (34.0, 0.05, 3.0, 3.6),   // long rectangle
        };
        Head { chin, jaw, jaw_power, chin_squareness, ..Head::ROUND }
    }

    /// the height of the middle of the head over the chin, where the eyes
    /// are.
    pub fn middle(&self) -> f32 {
        self.chin
    }

    /// the point of the skin in a direction from the middle of the head.
    pub(super) fn skin(&self, direction: Vec3) -> Vec3 {
        let [x, y, z] = normalize(direction);
        let below = (-y).max(0.0);
        // behind the ears every head is the round one, where the skull joins
        let own = ((z - FACE_ANGLE.cos()) / FACE_BLEND).clamp(0.0, 1.0);
        let mix = |round: f32, face: f32| round + (face - round) * own;
        let (jaw, jaw_power) = (mix(Head::ROUND.jaw, self.jaw), mix(Head::ROUND.jaw_power, self.jaw_power));
        // narrower towards the chin, and the chin sits a little forward
        let taper = 1.0 - jaw * below.powf(jaw_power);
        let radii = [self.half_width * taper, if y < 0.0 { mix(Head::ROUND.chin, self.chin) } else { self.crown }, if z < 0.0 { self.back } else { self.front } * (1.0 - 0.5 * jaw * below * below)];
        let power = self.squareness + (mix(Head::ROUND.chin_squareness, self.chin_squareness) - self.squareness) * below;
        let reach = ((x / radii[0]).abs().powf(power) + (y / radii[1]).abs().powf(power) + (z / radii[2]).abs().powf(power)).powf(-1.0 / power);
        [x * reach, y * reach + self.middle(), z * reach]
    }

    /// the point a height over the skin, and the way the skin faces there.
    pub(super) fn lifted(&self, direction: Vec3, lift: f32) -> (Vec3, Vec3) {
        let direction = normalize(direction);
        // two directions beside this one give the slope of the skin
        let side = normalize(cross(direction, if direction[1].abs() > 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] }));
        let other = cross(direction, side);
        const STEP: f32 = 0.01;
        let point = self.skin(direction);
        let slope = |toward: Vec3| sub(self.skin(add(direction, scale(toward, STEP))), self.skin(sub(direction, scale(toward, STEP))));
        let mut normal = normalize(cross(slope(side), slope(other)));
        if normal[0] * direction[0] + normal[1] * direction[1] + normal[2] * direction[2] < 0.0 {
            normal = scale(normal, -1.0);
        }
        (add(point, scale(normal, lift)), normal)
    }

    /// rings around the way the face looks, from one angle off it to
    /// another, as a model. a ring at angle 0 or half a turn is one point.
    fn rings(&self, from: f32, to: f32, rings: usize, lift: f32) -> Mesh {
        let mut mesh = Mesh::default();
        let mut starts = Vec::new();
        for ring in 0..=rings {
            let angle = from + (to - from) * ring as f32 / rings as f32;
            let pole = angle < 1e-4 || angle > PI - 1e-4;
            starts.push((mesh.positions.len(), pole));
            for step in 0..if pole { 1 } else { AROUND } {
                let turn = TAU * step as f32 / AROUND as f32;
                let (position, normal) = self.lifted([angle.sin() * turn.cos(), angle.sin() * turn.sin(), angle.cos()], lift);
                mesh.positions.push(position);
                mesh.normals.push(normal);
            }
        }
        for pair in starts.windows(2) {
            let ((near, near_pole), (far, far_pole)) = (pair[0], pair[1]);
            for step in 0..AROUND {
                let next = (step + 1) % AROUND;
                let near_at = |step: usize| (near + if near_pole { 0 } else { step }) as u8;
                let far_at = |step: usize| (far + if far_pole { 0 } else { step }) as u8;
                if !far_pole {
                    mesh.triangles.push([near_at(step), far_at(step), far_at(next)]);
                }
                if !near_pole {
                    mesh.triangles.push([near_at(step), far_at(next), near_at(next)]);
                }
            }
        }
        mesh
    }

    /// the face and the jaw, with the texture coordinates for what is drawn
    /// on the skin (wrinkles, makeup, a beard): a picture of the right half
    /// of the face that the left mirrors, from under the chin to over the
    /// crown.
    pub fn face(&self) -> Mesh {
        let mut mesh = self.rings(0.0, FACE_ANGLE, 9, 0.0);
        let height = self.chin + self.crown;
        mesh.texcoords = mesh.positions.iter().map(|&[x, y, _]| [1.0 + x / self.half_width, y / height]).collect();
        mesh
    }

    /// the back of the head.
    pub fn back(&self) -> Mesh {
        self.rings(FACE_ANGLE, PI, 4, 0.0)
    }

    /// the canvas the eyes, eyebrows, mouth, mustache and mole are drawn on,
    /// their picture laid flat over the face.
    pub fn canvas(&self) -> Mesh {
        let mut mesh = self.rings(0.0, CANVAS_ANGLE, 7, CANVAS_LIFT);
        mesh.texcoords = mesh.positions.iter().map(|&[x, y, _]| self.canvas_texcoord(x, y)).collect();
        mesh
    }

    /// where a point of the face is in the features' picture. titles draw
    /// the eyes a little over the picture's middle row.
    fn canvas_texcoord(&self, x: f32, y: f32) -> [f32; 2] {
        const EYE_ROW: f32 = 0.58;
        [0.5 + x / CANVAS_SIDE, EYE_ROW + (y - self.middle()) / CANVAS_SIDE]
    }

    /// where the nose and the glasses go, just before the skin.
    pub fn nose_place(&self) -> Vec3 {
        const NOSE_DROP: f32 = 7.0;
        const NOSE_LIFT: f32 = 0.5;
        let front = self.skin([0.0, 0.0, 1.0])[2];
        [0.0, self.middle() - NOSE_DROP, front + NOSE_LIFT]
    }

    /// where a beard hangs from, the front of the chin.
    pub fn beard_place(&self) -> Vec3 {
        self.skin([0.0, -0.8, 0.6])
    }

    /// where a title's hat sits: a little over the crown, so that its dome
    /// clears the hair. the height was picked by eye with the cap of Mario
    /// Golf: World Tour.
    pub fn hat_place(&self) -> Vec3 {
        const OVER_CROWN: f32 = 9.0;
        [0.0, self.middle() + self.crown + OVER_CROWN, 0.0]
    }
}

/// a flat rectangle facing out of the face around the origin, a picture
/// stretched over it, the way the glasses and the lines of a nose are drawn.
/// `repeats` is how many times the picture goes across it.
pub fn card(half_width: f32, half_height: f32, repeats: f32) -> Mesh {
    Mesh {
        positions: vec![[-half_width, -half_height, 0.0], [half_width, -half_height, 0.0], [-half_width, half_height, 0.0], [half_width, half_height, 0.0]],
        normals: vec![[0.0, 0.0, 1.0]],
        texcoords: vec![[0.0, 0.0], [repeats, 0.0], [0.0, 1.0], [repeats, 1.0]],
        triangles: vec![[0, 1, 2], [2, 1, 3]],
    }
}

/// a closed or open surface from rows of points that each go once around
/// it, with smooth normals. a row of one point is a tip all of the next
/// row's points meet at. seen from the first row's side, the points of a
/// row go counterclockwise.
pub(super) fn surface(rows: &[Vec<Vec3>]) -> Mesh {
    let mut mesh = Mesh::default();
    let mut starts = Vec::new();
    for row in rows {
        starts.push(mesh.positions.len());
        mesh.positions.extend(row);
    }
    let at = |row: usize, step: isize| rows[row][step.rem_euclid(rows[row].len() as isize) as usize];
    for (index, row) in rows.iter().enumerate() {
        for step in 0..row.len() as isize {
            // the slope along the row and across the rows gives the facing
            let (before, after) = (index.saturating_sub(1), (index + 1).min(rows.len() - 1));
            let across = sub(at(after, if rows[after].len() == 1 { 0 } else { step }), at(before, if rows[before].len() == 1 { 0 } else { step }));
            let normal = match row.len() {
                1 => scale(normalize(sub(rows[after].iter().fold([0.0; 3], |sum, &point| add(sum, point)), scale(row[0], rows[after].len() as f32))), -1.0),
                _ => normalize(cross(across, sub(at(index, step + 1), at(index, step - 1)))),
            };
            mesh.normals.push(normal);
        }
    }
    for (pair, start) in rows.windows(2).zip(starts.windows(2)) {
        let around = pair[0].len().max(pair[1].len());
        let corner = |row: usize, step: usize| (start[row] + if pair[row].len() == 1 { 0 } else { step % around }) as u8;
        for step in 0..around {
            if pair[1].len() > 1 {
                mesh.triangles.push([corner(0, step), corner(1, step), corner(1, step + 1)]);
            }
            if pair[0].len() > 1 {
                mesh.triangles.push([corner(0, step), corner(1, step + 1), corner(0, step + 1)]);
            }
        }
    }
    mesh
}

/// two models as one.
pub(super) fn joined(mut first: Mesh, second: Mesh) -> Mesh {
    let shift = first.positions.len() as u8;
    first.positions.extend(second.positions);
    first.normals.extend(second.normals);
    first.texcoords.extend(second.texcoords);
    first.triangles.extend(second.triangles.iter().map(|triangle| triangle.map(|corner| corner + shift)));
    first
}

/// a rounded lump around a point, with few sides: a bun, a tuft, a braid's
/// link.
pub(super) fn lump(center: Vec3, radii: Vec3) -> Mesh {
    const AROUND: usize = 6;
    const RINGS: usize = 3;
    let mut rows = vec![vec![add(center, [0.0, radii[1], 0.0])]];
    for ring in 1..=RINGS {
        let angle = PI * ring as f32 / (RINGS + 1) as f32;
        rows.push((0..AROUND).map(|step| {
            let turn = TAU * step as f32 / AROUND as f32;
            add(center, [radii[0] * angle.sin() * turn.sin(), radii[1] * angle.cos(), radii[2] * angle.sin() * turn.cos()])
        }).collect());
    }
    rows.push(vec![sub(center, [0.0, radii[1], 0.0])]);
    surface(&rows)
}

/// a spike from a base around one point to a tip at another.
pub(super) fn spike(base: Vec3, tip: Vec3, half_width: f32) -> Mesh {
    const AROUND: usize = 4;
    let along = normalize(sub(tip, base));
    let side = normalize(cross(along, if along[1].abs() > 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] }));
    let other = cross(along, side);
    let ring = (0..AROUND).map(|step| {
        let turn = TAU * step as f32 / AROUND as f32;
        add(base, add(scale(side, half_width * turn.cos()), scale(other, half_width * turn.sin())))
    }).collect();
    surface(&[vec![tip], ring])
}

/// what a nose's model is made from.
pub struct Nose {
    pub half_width: f32,
    pub half_height: f32,
    pub depth: f32,
    /// how wide the top is, as a part of the width at the nostrils.
    pub bridge: f32,
}

impl Nose {
    /// the noses a Mii can have, by their index. two of them are lines on
    /// the face alone and have no model.
    pub fn shape(index: usize) -> Option<Nose> {
        let (half_width, half_height, depth, bridge) = match index {
            1 => (2.4, 5.5, 4.5, 0.5),   // thin and tall
            3 => (4.5, 4.5, 5.5, 0.4),   // wide, pointed
            4 => (3.2, 2.5, 3.2, 0.2),   // small low triangle
            5 => (5.0, 4.0, 5.0, 0.9),   // wide blob
            6 => (3.2, 6.5, 5.2, 0.6),   // long
            7 => (5.0, 4.2, 4.8, 0.2),   // wide triangle
            8 => (2.8, 6.0, 5.0, 0.5),   // tall, narrow
            9 => (4.6, 5.0, 5.0, 0.25),  // narrow bridge, flared base
            10 => (3.6, 3.2, 4.6, 0.9),  // short round bulb
            11 => (3.4, 5.4, 4.6, 0.3),  // narrow bridge, split base
            12 => (2.2, 5.6, 4.4, 0.9),  // thin tall block
            13 => (3.8, 4.2, 4.6, 0.3),  // medium triangle
            14 => (2.8, 4.0, 4.4, 0.8),  // narrow, round
            15 => (4.8, 6.0, 6.2, 0.8),  // large bulb
            16 => (4.0, 4.6, 5.0, 0.5),  // medium
            17 => (3.4, 6.2, 5.0, 0.85), // tall, straight
            _ => return None,
        };
        Some(Nose { half_width, half_height, depth, bridge })
    }

    /// the nose as a rounded bump this far over its own surface, its base on
    /// the face at the origin, the tip low so that the bridge slopes.
    pub fn model(&self, lift: f32) -> Mesh {
        const RINGS: usize = 4;
        const AROUND: usize = 10;
        /// how far under the middle the tip is, as a part of the height.
        const TIP_DROP: f32 = 0.35;
        let drop = TIP_DROP * self.half_height;
        let mut rows = vec![vec![[0.0, -drop, self.depth + lift]]];
        for ring in 1..=RINGS {
            let angle = 0.5 * PI * ring as f32 / RINGS as f32;
            rows.push((0..AROUND).map(|step| {
                let turn = TAU * step as f32 / AROUND as f32;
                let up = turn.sin().max(0.0) * angle.sin();
                let width = (self.half_width + lift) * (1.0 - (1.0 - self.bridge) * up);
                [width * angle.sin() * turn.cos(), (self.half_height + lift) * angle.sin() * turn.sin() - drop * angle.cos(), (self.depth + lift) * angle.cos()]
            }).collect());
        }
        surface(&rows)
    }
}

/// the side, in the head's units, of the square a nose's picture of lines
/// is stretched over.
pub const NOSE_LINES_SIDE: f32 = 14.0;

/// what the lines of a nose are drawn on: the nose's own surface, a little
/// over it, or a flat card on the face for a nose without a model. the
/// picture lies flat over it, seen from the front.
pub fn nose_lines(nose: Option<Nose>) -> Mesh {
    const LIFT: f32 = 0.25;
    let mut mesh = match nose {
        Some(nose) => nose.model(LIFT),
        None => return card(0.5 * NOSE_LINES_SIDE, 0.5 * NOSE_LINES_SIDE, 1.0),
    };
    mesh.texcoords = mesh.positions.iter().map(|&[x, y, _]| [0.5 + x / NOSE_LINES_SIDE, 0.5 + y / NOSE_LINES_SIDE]).collect();
    mesh.normals = vec![[0.0, 0.0, 1.0]];
    mesh
}

/// a beard that hangs from the chin, around the place a face gives for it.
pub fn beard(index: usize) -> Mesh {
    match index {
        1 => lump([0.0, -1.5, 0.5], [4.5, 4.0, 3.0]),
        2 => joined(lump([0.0, -1.0, 0.0], [9.0, 5.0, 4.0]), spike([0.0, -4.0, 0.5], [0.0, -9.0, 1.5], 3.0)),
        3 => jaw_beard(),
        _ => Mesh::default(),
    }
}

/// a full beard: a band over the jaw from ear to ear.
fn jaw_beard() -> Mesh {
    const ACROSS: usize = 15;
    const THICKNESS: f32 = 2.2;
    let head = Head::face_shape(0);
    let place = head.beard_place();
    // the band's rows from its upper edge on the skin, over its thick middle, to its lower edge
    let rows: Vec<Vec<Vec3>> = [(-0.30, 0.0), (-0.42, THICKNESS), (-0.75, THICKNESS), (-0.98, 0.0)]
        .iter()
        .map(|&(down, lift): &(f32, f32)| {
            (0..ACROSS).map(|step| {
                let turn = 0.56 * PI * (2.0 * step as f32 / (ACROSS - 1) as f32 - 1.0);
                // ragged along its lower edge
                let down = if down < -0.9 && step % 2 == 1 { down + 0.1 } else { down };
                let level = (1.0 - down * down).max(0.0).sqrt();
                sub(head.lifted([level * turn.sin(), down, level * turn.cos()], lift).0, place)
            }).collect()
        })
        .collect();
    let mut mesh = surface(&rows);
    // the band is open at its ends: drop the triangles that would close it around
    mesh.triangles.retain(|triangle| !(triangle.iter().any(|&corner| usize::from(corner) % ACROSS == 0) && triangle.iter().any(|&corner| usize::from(corner) % ACROSS == ACROSS - 1)));
    mesh
}
