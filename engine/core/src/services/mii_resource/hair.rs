//! the hair of the built-in Mii parts: every style is a layer over the
//! round head, described by how far down it comes at each point around the
//! head, with lumps and spikes added for buns, tails and tufts.
//!
//! heights are in the head's units over the eyes: the eyebrows are near 7,
//! a hairline near 20, the crown at 34, the ears' lower end near -8, the
//! chin near -29 and the shoulders near -40.

use super::container::Mesh;
use super::shapes::{add, joined, lump, scale, spike, sub, surface, Head, Vec3};
use std::f32::consts::{PI, TAU};

/// the points around the head a hair model has per ring, and how many of
/// them, in the middle of the front, a style gives its own height.
const AROUND: usize = 20;
const FRONT: usize = 9;
/// the rings from where the hair starts to where it ends.
const RINGS: usize = 6;
/// the height of the crown, where a full head of hair starts.
const CROWN: f32 = 34.0;
/// under a hat only the hair lower than this is left (the second model of
/// a style, see `HAIR_MODELS`).
const HAT_LINE: f32 = 11.0;

/// something added to the layer of hair.
#[derive(Clone, Copy)]
enum Extra {
    /// a rounded lump around a point (over the eyes, as heights are), with
    /// its half sizes.
    Lump(Vec3, Vec3),
    /// a spike from a point to a tip, with its half width.
    Spike(Vec3, Vec3, f32),
}

/// a hair style.
#[derive(Clone)]
struct Style {
    /// how far down the hair comes over the face, at nine points from the
    /// Mii's right temple to the left.
    front: [f32; FRONT],
    /// how far down it comes at the sides and at the back.
    side: f32,
    back: f32,
    /// the height the hair starts at, the crown or more for a full head of
    /// hair, less for a bald top.
    top: f32,
    /// how thick the layer is.
    volume: f32,
    /// how far hanging hair spreads outward for each unit it hangs.
    flare: f32,
    /// how much shorter every other strand ends, at the sides and back.
    ragged: f32,
    /// how far every other point stands out of the layer.
    spikes: f32,
    extras: Vec<Extra>,
}

/// a hairline that leaves the forehead open up to a height, lower at the
/// temples.
fn open(height: f32) -> [f32; FRONT] {
    [-8.0, -3.0, 0.0, 1.0, 1.0, 1.0, 0.0, -3.0, -8.0].map(|drop: f32| height + drop)
}

/// a fringe cut straight across at a height.
fn straight(height: f32) -> [f32; FRONT] {
    [height - 3.0, height, height, height, height, height, height, height, height - 3.0]
}

/// a fringe swept from the Mii's right, where it starts high, down to the
/// left.
fn swept(high: f32, low: f32) -> [f32; FRONT] {
    std::array::from_fn(|index| match index {
        0 => high - 9.0,
        _ => high + (low - high) * index as f32 / (FRONT - 1) as f32,
    })
}

/// hair parted in the middle, high there and lower to both sides.
fn parted(middle: f32, sides: f32) -> [f32; FRONT] {
    std::array::from_fn(|index| {
        let off = (index as f32 - 4.0).abs() / 4.0;
        middle + (sides - middle) * off.sqrt()
    })
}

/// a fringe of strands that end in turn lower and higher around a height.
fn jagged(height: f32, by: f32) -> [f32; FRONT] {
    std::array::from_fn(|index| match index {
        0 | 8 => height - 4.0,
        index if index % 2 == 1 => height - by,
        _ => height + by,
    })
}

impl Style {
    fn new(front: [f32; FRONT], side: f32, back: f32) -> Style {
        Style { front, side, back, top: CROWN, volume: 3.4, flare: 0.0, ragged: 0.0, spikes: 0.0, extras: Vec::new() }
    }
    fn volume(self, volume: f32) -> Style {
        Style { volume, ..self }
    }
    fn flare(self, flare: f32) -> Style {
        Style { flare, ..self }
    }
    fn ragged(self, ragged: f32) -> Style {
        Style { ragged, ..self }
    }
    fn spikes(self, spikes: f32) -> Style {
        Style { spikes, ..self }
    }
    fn top(self, top: f32) -> Style {
        Style { top, ..self }
    }
    fn lump(mut self, center: Vec3, radii: Vec3) -> Style {
        self.extras.push(Extra::Lump(center, radii));
        self
    }
    /// the same lump at both sides of the head.
    fn lumps(self, [x, y, z]: Vec3, radii: Vec3) -> Style {
        self.lump([x, y, z], radii).lump([-x, y, z], radii)
    }
    fn spike(mut self, base: Vec3, tip: Vec3, half_width: f32) -> Style {
        self.extras.push(Extra::Spike(base, tip, half_width));
        self
    }
    /// a row of spikes standing on the crown, from the back to the front.
    fn crest(mut self, count: usize, height: f32) -> Style {
        for index in 0..count {
            let z = -10.0 + 22.0 * index as f32 / (count - 1).max(1) as f32;
            self = self.spike([0.0, 33.0 - 0.012 * z * z, z], [0.0, 39.0 + height, z + 2.0], 3.6);
        }
        self
    }
    /// a tail from a point down by a length, in a number of links: one for
    /// a loose tail, more for a braid.
    fn tail(mut self, [x, y, z]: Vec3, length: f32, width: f32, links: usize) -> Style {
        for link in 0..links {
            let down = length * (link as f32 + 0.5) / links as f32;
            self = self.lump([x, y - down, z], [width, 0.56 * length / links as f32 + 0.6, width]);
        }
        self
    }
    /// the same tail at both sides of the head.
    fn tails(self, [x, y, z]: Vec3, length: f32, width: f32, links: usize) -> Style {
        self.tail([x, y, z], length, width, links).tail([-x, y, z], length, width, links)
    }
}

/// the styles a Mii can have, by their index (docs/mii-resource-parts.md).
fn style(index: usize) -> Option<Style> {
    let s = Style::new;
    // places things are put: on the crown, at the back of the head, at its sides
    let crown_bun = |style: Style| style.lump([0.0, 41.0, -5.0], [10.0, 8.5, 10.0]);
    let back_bun = |style: Style| style.lump([0.0, -4.0, -30.0], [9.5, 9.0, 8.0]);
    let top_knot = |style: Style| style.lump([0.0, 40.0, -2.0], [6.5, 5.0, 6.5]).spike([0.0, 42.0, -2.0], [-6.0, 52.0, -4.0], 2.8).spike([0.0, 42.0, -2.0], [6.0, 52.0, -1.0], 2.8).spike([0.0, 42.0, -2.0], [0.0, 54.0, 2.0], 2.8);
    let side_buns = |style: Style| style.lumps([31.0, 16.0, -4.0], [10.0, 11.0, 10.0]);
    let pony = |style: Style, length: f32| style.lump([0.0, 6.0, -30.0], [6.5, 6.5, 6.0]).tail([0.0, 6.0, -35.0], length, 6.0, 1);
    let high_pony = |style: Style| style.lump([0.0, 26.0, -26.0], [8.0, 8.0, 8.0]).tail([0.0, 26.0, -36.0], 30.0, 9.1, 1);
    Some(match index {
        0 => s(swept(19.0, 4.0), -24.0, -24.0).flare(0.12),
        1 => top_knot(s(jagged(12.0, 2.0), 2.0, -6.0)),
        2 => back_bun(s(swept(19.0, 7.0), 0.0, -4.0)),
        3 => s(parted(20.0, 2.0), -38.0, -38.0),
        4 => s(straight(8.0), -52.0, -54.0),
        5 => s(swept(18.0, 5.0), -2.0, -12.0).ragged(4.0),
        6 => s(open(19.0), -24.0, -22.0).flare(0.25),
        7 => s(parted(20.0, 0.0), -44.0, -46.0).ragged(4.0).spikes(1.2),
        8 => s(swept(19.0, 5.0), -26.0, -28.0).ragged(5.0),
        9 => pony(s(open(21.0), 2.0, -2.0).volume(1.8), 30.0),
        10 => s(swept(17.0, 1.0), -20.0, -20.0).volume(4.0),
        11 => s(jagged(8.0, 3.0), -12.0, -14.0).ragged(5.0).flare(0.5),
        12 => s(swept(17.0, 5.0), -10.0, -10.0).volume(3.6),
        13 => s(jagged(11.0, 3.0), 0.0, -8.0),
        14 => s(swept(19.0, 6.0), -22.0, -24.0),
        15 => s(parted(20.0, 2.0), -38.0, -40.0).ragged(4.0).spikes(1.5),
        16 => s(jagged(13.0, 1.5), -4.0, -8.0).volume(3.4),
        17 => s(parted(8.0, 14.0), -28.0, -30.0).ragged(5.0),
        18 => crown_bun(s(open(21.0), 3.0, -3.0).volume(1.6)),
        19 => s(swept(19.0, 8.0), 0.0, -6.0).tails([24.0, -6.0, -8.0], 22.0, 7.7, 1),
        20 => s(straight(13.0), -44.0, -46.0).ragged(5.0),
        21 => s(straight(9.0), -20.0, -20.0).volume(3.4),
        22 => s(parted(20.0, 4.0), -38.0, -38.0).ragged(5.0),
        23 => s(open(24.0), 4.0, -4.0).volume(1.2),
        24 => s(parted(20.0, 2.0), -40.0, -42.0).flare(0.3).spikes(1.5).volume(3.6),
        25 => s(straight(9.0), -4.0, -6.0).volume(3.6),
        26 => high_pony(s(straight(10.0), 2.0, -4.0)),
        27 => s(swept(19.0, 6.0), -26.0, -26.0).flare(0.55),
        28 => s(parted(20.0, 8.0), 0.0, -6.0).tails([22.0, -6.0, -6.0], 30.0, 5.6, 2),
        29 => top_knot(s(open(20.0), 2.0, -4.0)).tails([25.0, 0.0, 4.0], 24.0, 3.4, 1),
        30 => return None,
        31 => s(jagged(13.0, 4.0), 2.0, -8.0).spikes(7.0).volume(3.5),
        32 => s(jagged(10.0, 5.0), 0.0, -8.0).volume(3.0),
        33 => s(jagged(13.0, 2.5), 1.0, -8.0),
        34 => s([40.0; FRONT], 40.0, -6.0).top(2.0).volume(1.2),
        35 => s(open(17.0), 4.0, -4.0).volume(1.0),
        36 => s(straight(19.0), 4.0, -5.0).volume(3.2),
        37 => s(jagged(14.0, 1.5), 2.0, -8.0),
        38 => s(open(20.0), 2.0, -8.0).volume(3.0).crest(4, 7.0),
        39 => s(swept(22.0, 15.0), 2.0, -8.0).volume(4.2),
        40 => s(jagged(12.0, 2.5), 0.0, -9.0).volume(3.6),
        41 => s([40.0; FRONT], 2.0, -8.0).top(16.0).volume(1.6),
        42 => s(parted(18.0, 0.0), -40.0, -42.0).ragged(7.0).spikes(3.0).volume(3.5),
        43 => s(swept(21.0, 14.0), 2.0, -8.0).volume(3.0).spike([-10.0, 30.0, 12.0], [-16.0, 40.0, 16.0], 3.5),
        44 => s(parted(19.0, 9.0), 0.0, -8.0),
        45 => s(open(25.0), 5.0, -4.0).volume(1.2),
        46 => side_buns(s(jagged(12.0, 2.0), 2.0, -6.0)),
        47 => s(jagged(15.0, 2.0), 2.0, -7.0).volume(2.0),
        48 => s(parted(20.0, 12.0), 1.0, -8.0).volume(3.0),
        49 => s(open(21.0), 3.0, -6.0).volume(2.4).crest(5, 5.0).spikes(2.0),
        50 => s(parted(19.0, 4.0), -12.0, -12.0).flare(0.3),
        51 => s(swept(20.0, 13.0), 2.0, -8.0).volume(3.2),
        52 => s([12.0, 17.0, 19.0, 20.0, 9.0, 20.0, 19.0, 17.0, 12.0], 2.0, -8.0),
        53 => s(parted(18.0, 6.0), -20.0, -20.0).spikes(2.5).volume(4.5),
        54 => s(open(17.0), -6.0, -8.0).volume(11.0).spikes(1.5),
        55 => s(swept(20.0, 11.0), 2.0, -8.0).volume(2.2),
        56 => s(jagged(14.0, 3.0), 2.0, -8.0).spikes(3.0),
        57 => s([40.0; FRONT], 40.0, -9.0).top(-3.0).volume(1.0),
        58 => s(parted(24.0, 0.0), -22.0, -24.0).volume(4.0),
        59 => s(open(24.0), 4.0, -8.0).volume(3.4),
        60 => s([4.0, 12.0, 16.0, 12.0, 4.0, 12.0, 16.0, 12.0, 4.0], -22.0, -24.0).ragged(6.0),
        61 => s(swept(19.0, 8.0), 2.0, -6.0).lump([27.0, 6.0, -10.0], [5.0, 5.0, 5.0]).tail([30.0, 4.0, -10.0], 26.0, 7.0, 1),
        62 => s(swept(18.0, 11.0), 2.0, -8.0),
        63 => s(jagged(8.0, 4.0), -34.0, -36.0).ragged(6.0),
        64 => s(jagged(13.0, 3.0), 0.0, -8.0).spikes(2.5).volume(4.5),
        65 => s([40.0; FRONT], 3.0, 40.0).top(12.0).volume(0.8),
        66 => s([6.0, 14.0, 17.0, 12.0, 6.0, 12.0, 17.0, 14.0, 6.0], 1.0, -8.0),
        67 => s(straight(21.0), 4.0, -6.0).volume(2.2),
        68 => s(swept(19.0, 6.0), 2.0, -8.0).volume(4.4),
        69 => s(parted(18.0, 9.0), 1.0, -9.0).ragged(3.0),
        70 => s(swept(17.0, 3.0), -6.0, -8.0).volume(5.0),
        71 => s(jagged(9.0, 3.0), -30.0, -32.0).ragged(6.0).flare(0.4),
        72 => s(straight(9.0), -22.0, -22.0).flare(0.5).volume(3.2),
        73 => s(jagged(10.0, 5.0), -10.0, -16.0).spikes(10.0).ragged(8.0).volume(4.0),
        74 => s(swept(19.0, 7.0), -12.0, -12.0),
        75 => s(jagged(11.0, 4.0), -2.0, -10.0).spikes(6.0).volume(4.5),
        76 => s(open(21.0), 2.0, -8.0).spikes(2.0).volume(4.5),
        77 => s(swept(18.0, -10.0), -22.0, -22.0).volume(3.4),
        78 => s(parted(20.0, 8.0), 2.0, -6.0).lumps([26.0, 20.0, -6.0], [5.5, 5.5, 5.5]).tails([30.0, 18.0, -8.0], 44.0, 7.0, 1),
        79 => s(straight(11.0), 2.0, -6.0).crest(5, 6.0).spikes(2.0),
        80 => s(open(26.0), 2.0, -22.0).volume(0.9).spike([-12.0, 30.0, 8.0], [12.0, 32.0, 10.0], 1.4).spike([-12.0, 31.0, 0.0], [12.0, 33.0, 2.0], 1.4).spike([-12.0, 30.0, -8.0], [12.0, 32.0, -6.0], 1.4),
        81 => s(swept(19.0, 9.0), 2.0, -8.0).ragged(2.0),
        82 => s(parted(22.0, -4.0), -56.0, -58.0),
        83 => s(jagged(10.0, 2.0), -18.0, -18.0).spikes(2.5).volume(5.5),
        84 => s(swept(20.0, 11.0), 2.0, -6.0).tail([0.0, -6.0, -24.0], 12.0, 4.2, 1),
        85 => s(swept(19.0, 3.0), -38.0, -38.0).ragged(3.0),
        86 => s(open(22.0), 5.0, -3.0).volume(1.4),
        87 => s(swept(19.0, 5.0), -20.0, -24.0).ragged(6.0),
        88 => s([40.0; FRONT], 4.0, -8.0).top(20.0).volume(1.8),
        89 => s([40.0; FRONT], 3.0, -8.0).top(17.0).volume(1.4).crest(3, 4.0),
        90 => s(jagged(9.0, 3.0), -32.0, -34.0).ragged(4.0).flare(0.5),
        91 => top_knot(s(straight(10.0), 2.0, -5.0)),
        92 => back_bun(s([8.0, 10.0, 14.0, 16.0, 17.0, 16.0, 14.0, 10.0, 8.0], 0.0, -4.0)),
        93 => s(swept(20.0, 4.0), -62.0, -62.0),
        94 => s(jagged(12.0, 2.0), -2.0, -8.0).volume(3.6),
        95 => s(swept(19.0, 5.0), -36.0, -36.0).volume(3.2),
        96 => s(swept(19.0, 4.0), -48.0, -50.0).spikes(1.8).ragged(4.0),
        97 => pony(s(open(21.0), 2.0, -2.0).volume(1.8), 12.0),
        98 => s(jagged(13.0, 2.5), 0.0, -14.0).ragged(5.0).flare(0.6),
        99 => s(swept(18.0, 7.0), 1.0, -8.0),
        100 => s(straight(8.0), -44.0, -48.0).ragged(3.0),
        101 => s(jagged(9.0, 3.0), -36.0, -38.0).spikes(1.8).ragged(4.0),
        102 => s(swept(17.0, 6.0), -10.0, -14.0).ragged(4.0),
        103 => crown_bun(s(swept(19.0, 8.0), 2.0, -4.0)),
        104 => s(straight(10.0), 0.0, -6.0).tails([24.0, -4.0, -8.0], 14.0, 7.0, 1),
        105 => s(swept(19.0, 4.0), -24.0, -24.0).ragged(5.0),
        106 => s(swept(19.0, 6.0), -22.0, -22.0).volume(3.2),
        107 => s(jagged(12.0, 4.0), 2.0, -8.0).spike([14.0, 16.0, 16.0], [26.0, 20.0, 18.0], 3.0),
        108 => s(parted(21.0, 0.0), -12.0, -12.0),
        109 => high_pony(s(swept(19.0, 8.0), 2.0, -4.0)),
        110 => s(jagged(9.0, 3.0), -36.0, -38.0),
        111 => s(straight(10.0), 0.0, -6.0).tails([22.0, -6.0, -6.0], 30.0, 5.6, 2),
        112 => top_knot(s(straight(10.0), 2.0, -5.0)).tails([25.0, 0.0, 4.0], 30.0, 3.1, 1),
        113 => s([8.0, 10.0, 13.0, 15.0, 16.0, 15.0, 13.0, 10.0, 8.0], -2.0, -6.0).volume(3.4),
        114 => side_buns(s(open(21.0), 2.0, -6.0)),
        115 => s(jagged(12.0, 3.5), 1.0, -8.0).volume(3.0),
        116 => s(swept(18.0, -4.0), -22.0, -18.0),
        117 => s(open(20.0), -24.0, -28.0).ragged(6.0),
        118 => s([8.0, 9.0, 9.0, 10.0, 15.0, 10.0, 9.0, 9.0, 8.0], -4.0, -6.0).volume(3.4),
        119 => s(jagged(12.0, 3.0), 0.0, -8.0).volume(4.2),
        120 => s(jagged(9.0, 2.5), -22.0, -22.0),
        121 => s(jagged(13.0, 3.0), 1.0, -8.0).spikes(2.2).ragged(2.0),
        122 => s(straight(10.0), -4.0, -6.0).volume(4.2),
        123 => s(swept(19.0, 5.0), -34.0, -34.0).flare(0.45),
        124 => s(straight(10.0), -14.0, -14.0).flare(0.6).volume(3.2),
        125 => s(open(22.0), 0.0, -18.0).spikes(9.0).ragged(8.0).volume(3.5),
        126 => s(jagged(10.0, 3.0), 2.0, -6.0).lumps([26.0, 20.0, -6.0], [5.5, 5.5, 5.5]).tails([30.0, 18.0, -8.0], 36.0, 7.0, 1),
        127 => s(open(22.0), 3.0, -6.0).spikes(1.6).volume(2.6),
        128 => s(swept(20.0, 6.0), -36.0, -36.0).flare(0.5).volume(3.2),
        129 => s(straight(9.0), -36.0, -38.0),
        130 => pony(s(open(21.0), 2.0, -2.0).volume(1.8), 26.0).tails([25.0, 2.0, 6.0], 20.0, 3.1, 1),
        _ => s(parted(22.0, 2.0), -36.0, -38.0).ragged(4.0),
    })
}

/// how many styles there are.
pub const STYLES: usize = 132;

/// the hair of a style, as worn bare-headed or under a hat. a bald head has
/// no model.
pub fn model(index: usize, under_hat: bool) -> Mesh {
    let Some(mut style) = style(index) else { return Mesh::default() };
    if under_hat {
        style.top = style.top.min(HAT_LINE);
        style.extras.retain(|extra| match extra {
            Extra::Lump(center, _) => center[1] < HAT_LINE,
            Extra::Spike(base, ..) => base[1] < HAT_LINE,
        });
    }
    let head = Head::ROUND;
    let eyes = head.middle();
    let mut mesh = layer(&head, &style);
    for extra in &style.extras {
        let raised = |[x, y, z]: Vec3| [x, y + eyes, z];
        mesh = joined(mesh, match *extra {
            Extra::Lump(center, radii) => lump(raised(center), radii),
            Extra::Spike(base, tip, half_width) => spike(raised(base), raised(tip), half_width),
        });
    }
    mesh
}

/// the layer of hair over the head.
fn layer(head: &Head, style: &Style) -> Mesh {
    let eyes = head.middle();
    // the angle from the crown at which the skin is at a height, around the head
    let angle_at = |turn: f32, height: f32| {
        let (mut high, mut low) = (0.0, 0.5 * PI);
        for _ in 0..24 {
            let angle: f32 = 0.5 * (high + low);
            match head.skin([angle.sin() * turn.sin(), angle.cos(), angle.sin() * turn.cos()])[1] - eyes > height {
                true => high = angle,
                false => low = angle,
            }
        }
        0.5 * (high + low)
    };
    let mut rows: Vec<Vec<Vec3>> = (0..=RINGS + 1).map(|_| Vec::with_capacity(AROUND)).collect();
    for step in 0..AROUND {
        let turn = TAU * step as f32 / AROUND as f32;
        let outward = [turn.sin(), 0.0, turn.cos()];
        // the front's points are the middle of the nine around turn 0
        let end = match (step + FRONT / 2) % AROUND {
            // at the temples the hair is as long as at the sides, if that is longer
            front if front == 0 || front == FRONT - 1 => style.front[front].min(style.side),
            front if front < FRONT => style.front[front],
            _ => {
                let behind = step.abs_diff(AROUND / 2);
                let length = if behind <= 3 { style.back } else { style.side };
                length + if step % 2 == 1 { style.ragged } else { 0.0 }
            }
        };
        let start = angle_at(turn, style.top);
        // hair follows the skin down to the widest of the head and hangs from there
        let on_skin = (angle_at(turn, end.max(0.0)) - start).max(0.0);
        let hanging = (-end).max(0.0);
        const HANG_SCALE: f32 = 30.0;
        const HANG_SPREAD: f32 = 0.1;
        let way = on_skin + hanging / HANG_SCALE;
        let place = |along: f32, lift: f32| {
            let angle = start + along.min(on_skin);
            let (point, _) = head.lifted([angle.sin() * turn.sin(), angle.cos(), angle.sin() * turn.cos()], lift);
            let hung = (along - on_skin).max(0.0) * HANG_SCALE;
            // hanging hair stands off the neck a little and may spread
            add(point, add([0.0, -hung, 0.0], scale(outward, HANG_SPREAD * hung.min(HANG_SCALE) + style.flare * hung * hung / 30.0)))
        };
        for ring in 0..=RINGS {
            let along = way * ring as f32 / RINGS as f32;
            let stands = if (ring + step) % 2 == 1 && ring > 0 { style.spikes } else { 0.0 };
            let lift = match ring {
                // a full head of hair is thick from the crown, a bald top starts thin
                0 if start > 0.01 => 0.0,
                RINGS => 0.8 * style.volume,
                _ => style.volume + stands,
            };
            rows[ring].push(if way <= 0.0 { place(0.0, 0.0) } else { place(along, lift) });
        }
        // the edge turns in to the skin, or under hanging hair towards the neck
        let edge = place(way, 0.0);
        let last = rows[RINGS][step];
        rows[RINGS + 1].push(match hanging > 0.0 {
            true => sub(last, scale(outward, style.volume + 1.5)),
            false => edge,
        });
    }
    if angle_at(0.0, style.top) <= 0.01 {
        rows[0] = vec![head.lifted([0.0, 1.0, 0.0], style.volume).0];
    }
    surface(&rows)
}
