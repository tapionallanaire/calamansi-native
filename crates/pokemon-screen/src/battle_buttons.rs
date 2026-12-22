// SPDX-License-Identifier: GPL-3.0-only
//
// Based on PokeDaisy by Lidor Itzhari - https://pokedaisy.com
// (the battle corner of its ONE SCREEN layout: which buttons there are, where a touch on each
// goes on the game's screen, and the types' colours. See ../NOTICE.)

//! The one-screen layout's battle buttons: FIGHT, BAG, RUN and POKéMON, and the four moves with
//! Mega Evolution and the back button, drawn here in the games' colours as slanted banners, and
//! shown over the top screen's lower right. They are pictures of ours, whole on
//! every side, where the game's own buttons run off its screen's edges; a touch on one touches
//! the game's button on the touch screen, which shows the same page.
//!
//! Lengths are in units, the top screen's pixels (240 units its height), so the buttons keep
//! their size on a top screen of any shape, and are drawn at any scale.

use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use tiny_skia::{Color, FillRule, GradientStop, LinearGradient, Paint, Path, PathBuilder, Pixmap, Point, Shader, SpreadMode, Stroke, Transform};

/// a move as its button shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    pub name: String,
    /// its type's number, the games' (TYPE_COLOURS).
    pub kind: usize,
    pub kind_name: String,
    pub pp: u8,
    pub pp_most: u8,
}

/// what the command page has between BAG and POKéMON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leave {
    Run,
    /// back to the Pokémon before, in a battle of several.
    Back,
    /// nothing: a trainer's battle can't be run from.
    Nothing,
}

/// what the buttons show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Buttons {
    /// the four names, in the game's language: FIGHT, BAG, RUN, POKéMON.
    Command { names: [String; 4], leave: Leave },
    /// the choosing Pokémon's moves, none where it has none, and Mega Evolution for a species
    /// that has one.
    Moves { moves: [Option<Move>; 4], mega: Option<Mega> },
}

/// the Mega Evolution button of a Pokémon whose species has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mega {
    Off,
    /// switched on: it Mega Evolves with the move chosen.
    On,
    /// it can't now (no stone held, or the player's side has Mega Evolved this battle): grey,
    /// and no touch.
    Unusable,
}

/// which button one is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    Fight,
    Bag,
    Run,
    Pokemon,
    Move(usize),
    Mega,
    Back,
}

/// a button: where it is among the others (x, y, width, height in units) and the spot of the
/// game's touch screen (320x240) a touch on it touches, none for one that can't be used.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Button {
    pub which: Which,
    pub rect: [f32; 4],
    pub touch: Option<(u16, u16)>,
}

/// the buttons' distance from the top screen's right and lower edges.
pub const MARGIN: f32 = 6.0;
/// the room around a button in its picture, for its shadow and the cursor's glow.
pub const AROUND: f32 = 4.0;

const MOVE_SIZE: (f32, f32) = (92.0, 31.0);
const MOVE_GAP: f32 = 3.0;
/// the column left of the moves: Mega Evolution over the back button.
const SIDE_SIZE: (f32, f32) = (32.0, 24.0);
const FIGHT_SIZE: (f32, f32) = (112.0, 50.0);
const SMALL_SIZE: (f32, f32) = (48.0, 26.0);
const SMALL_GAP: f32 = 4.0;

/// where the games keep their buttons on the touch screen, the same in every Gen 6 game.
const FIGHT_TOUCH: (u16, u16) = (160, 100);
const BAG_TOUCH: (u16, u16) = (42, 212);
const LEAVE_TOUCH: (u16, u16) = (160, 220);
const POKEMON_TOUCH: (u16, u16) = (282, 212);
const MOVE_TOUCHES: [(u16, u16); 4] = [(76, 67), (241, 67), (76, 129), (241, 129)];
const BACK_TOUCH: (u16, u16) = (294, 217);
/// inside Mega Evolution's button, below the moves (run in X and Alpha Sapphire).
const MEGA_TOUCH: (u16, u16) = (160, 205);

impl Buttons {
    /// the buttons and the size in units of the block they make.
    pub fn layout(&self) -> ((f32, f32), Vec<Button>) {
        match self {
            Buttons::Command { leave, .. } => {
                let width = SMALL_SIZE.0 * 3.0 + SMALL_GAP * 2.0;
                let row = FIGHT_SIZE.1 + SMALL_GAP;
                let small = |column: f32, which, touch| Button { which, rect: [column * (SMALL_SIZE.0 + SMALL_GAP), row, SMALL_SIZE.0, SMALL_SIZE.1], touch: Some(touch) };
                let mut buttons = vec![Button { which: Which::Fight, rect: [(width - FIGHT_SIZE.0) / 2.0, 0.0, FIGHT_SIZE.0, FIGHT_SIZE.1], touch: Some(FIGHT_TOUCH) }];
                buttons.push(small(0.0, Which::Bag, BAG_TOUCH));
                match leave {
                    Leave::Run => buttons.push(small(1.0, Which::Run, LEAVE_TOUCH)),
                    Leave::Back => buttons.push(small(1.0, Which::Back, LEAVE_TOUCH)),
                    Leave::Nothing => {}
                }
                buttons.push(small(2.0, Which::Pokemon, POKEMON_TOUCH));
                ((width, row + SMALL_SIZE.1), buttons)
            }
            Buttons::Moves { moves, mega } => {
                let left = SIDE_SIZE.0 + MOVE_GAP;
                let size = (left + MOVE_SIZE.0 * 2.0 + MOVE_GAP, MOVE_SIZE.1 * 2.0 + MOVE_GAP);
                let mut buttons = Vec::new();
                for (index, _) in moves.iter().enumerate().filter(|(_, slot)| slot.is_some()) {
                    let (column, row) = ((index % 2) as f32, (index / 2) as f32);
                    let rect = [left + column * (MOVE_SIZE.0 + MOVE_GAP), row * (MOVE_SIZE.1 + MOVE_GAP), MOVE_SIZE.0, MOVE_SIZE.1];
                    buttons.push(Button { which: Which::Move(index), rect, touch: Some(MOVE_TOUCHES[index]) });
                }
                if let Some(mega) = mega {
                    let touch = (*mega != Mega::Unusable).then_some(MEGA_TOUCH);
                    buttons.push(Button { which: Which::Mega, rect: [0.0, size.1 - SIDE_SIZE.1 * 2.0 - MOVE_GAP, SIDE_SIZE.0, SIDE_SIZE.1], touch });
                }
                buttons.push(Button { which: Which::Back, rect: [0.0, size.1 - SIDE_SIZE.1, SIDE_SIZE.0, SIDE_SIZE.1], touch: Some(BACK_TOUCH) });
                (size, buttons)
            }
        }
    }
}

/// how long a touched button springs, in seconds.
pub const SPRING_SECONDS: f32 = 0.36;

/// a touched button's size a moment after the touch, as a share of its own: it gives way, springs
/// out past its size and settles, as the games' buttons do.
pub fn spring(seconds: f32) -> f32 {
    if !(0.0..SPRING_SECONDS).contains(&seconds) {
        return 1.0;
    }
    1.0 - 0.13 * (-9.0 * seconds).exp() * (34.0 * seconds).cos()
}

/// the types' colours in the games' order: Normal, Fighting, Flying, Poison, Ground, Rock, Bug,
/// Ghost, Steel, Fire, Water, Grass, Electric, Psychic, Ice, Dragon, Dark, Fairy.
const TYPE_COLOURS: [[u8; 3]; 18] = [
    [0x9C, 0x9C, 0x9C],
    [0xCE, 0x66, 0x30],
    [0x86, 0xA4, 0xE6],
    [0x9A, 0x50, 0xBE],
    [0xC8, 0x9A, 0x48],
    [0xB4, 0x9E, 0x5A],
    [0xA0, 0xB6, 0x30],
    [0x6A, 0x5A, 0xAA],
    [0x8A, 0xA2, 0xB2],
    [0xEA, 0x5A, 0x3A],
    [0x4A, 0x8E, 0xE4],
    [0x68, 0xBE, 0x3A],
    [0xEF, 0xC1, 0x2E],
    [0xE8, 0x5C, 0x98],
    [0x62, 0xCA, 0xD6],
    [0x5A, 0x68, 0xD6],
    [0x5E, 0x50, 0x4C],
    [0xEE, 0x98, 0xD4],
];

/// FIGHT's red, BAG's amber, RUN's blue and POKéMON's green, the games' own.
const COMMAND_COLOURS: [[u8; 3]; 4] = [[0xE8, 0x3A, 0x30], [0xF0, 0xA8, 0x30], [0x38, 0x8C, 0xE8], [0x58, 0xBC, 0x44]];
const BACK_COLOUR: [u8; 3] = [0x38, 0x8C, 0xE8];
/// Mega Evolution's violet, the gold of one switched on and the grey of one that can't be used.
const MEGA_COLOUR: [u8; 3] = [0x8A, 0x5A, 0xD8];
const MEGA_ON_COLOUR: [u8; 3] = [0xF2, 0xB8, 0x2A];
const UNUSABLE_COLOUR: [u8; 3] = [0x8C, 0x8E, 0x94];
/// the cursor's glow around the button it is on.
const CURSOR_COLOUR: [u8; 3] = [0xFF, 0xF2, 0x9A];
const RIM: [u8; 3] = [0xB4, 0xB8, 0xC0];
const WHITE: [u8; 3] = [0xFF, 0xFF, 0xFF];
const BLACK: [u8; 3] = [0, 0, 0];

/// a colour a share of the way to another.
fn toward(from: [u8; 3], to: [u8; 3], share: f32) -> [u8; 3] {
    std::array::from_fn(|channel| (from[channel] as f32 + (to[channel] as f32 - from[channel] as f32) * share).round() as u8)
}

fn colour(rgb: [u8; 3], alpha: f32) -> Color {
    Color::from_rgba8(rgb[0], rgb[1], rgb[2], (alpha * 255.0).round() as u8)
}

/// the fonts text is drawn with: the first that has a letter draws it.
pub struct Fonts(Vec<FontVec>);

impl Fonts {
    /// from font files' contents (TrueType or OpenType, a collection's first face). none of them
    /// usable is an error, as buttons without their words say nothing.
    pub fn new(files: Vec<Vec<u8>>) -> Result<Fonts, String> {
        let fonts: Vec<FontVec> = files.into_iter().filter_map(|file| FontVec::try_from_vec_and_index(file, 0).ok()).collect();
        if fonts.is_empty() {
            return Err("no usable font for the battle buttons".into());
        }
        Ok(Fonts(fonts))
    }

    /// from the fonts the host has for its own interface: a bold face for Latin text, then
    /// faces with Japanese and Korean. the folders are where each system keeps its fonts.
    pub fn host() -> Result<Fonts, String> {
        #[cfg(windows)]
        let (folders, names) = (
            vec![std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts")],
            ["segoeuib.ttf", "arialbd.ttf", "YuGothB.ttc", "meiryob.ttc", "malgunbd.ttf"].as_slice(),
        );
        #[cfg(target_os = "android")]
        let (folders, names) = (
            vec![std::path::PathBuf::from("/system/fonts")],
            ["Roboto-Bold.ttf", "Roboto-Regular.ttf", "NotoSansCJK-Regular.ttc", "DroidSansFallback.ttf"].as_slice(),
        );
        #[cfg(target_os = "macos")]
        let (folders, names) = (
            vec![std::path::PathBuf::from("/System/Library/Fonts"), std::path::PathBuf::from("/System/Library/Fonts/Supplemental")],
            ["Arial Bold.ttf", "Helvetica.ttc", "ヒラギノ角ゴシック W6.ttc", "AppleSDGothicNeo.ttc"].as_slice(),
        );
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
        let (folders, names) = (
            ["/usr/share/fonts/truetype/dejavu", "/usr/share/fonts/dejavu", "/usr/share/fonts/TTF", "/usr/share/fonts/opentype/noto", "/usr/share/fonts/noto-cjk"]
                .map(std::path::PathBuf::from)
                .to_vec(),
            ["DejaVuSans-Bold.ttf", "NotoSansCJK-Bold.ttc", "NotoSansCJK-Regular.ttc"].as_slice(),
        );
        let files = names.iter().filter_map(|name| folders.iter().find_map(|folder| std::fs::read(folder.join(name)).ok())).collect();
        Fonts::new(files).map_err(|error| format!("{error} (looked for {names:?} in {folders:?})"))
    }

    fn font_of(&self, letter: char) -> &FontVec {
        self.0.iter().find(|font| font.glyph_id(letter).0 != 0).unwrap_or(&self.0[0])
    }

    fn width(&self, text: &str, size: f32) -> f32 {
        text.chars().map(|letter| self.font_of(letter).as_scaled(PxScale::from(size)).h_advance(self.font_of(letter).glyph_id(letter))).sum()
    }
}

/// the picture being drawn: pixels at scale a unit.
struct Canvas<'a> {
    pixmap: Pixmap,
    scale: f32,
    fonts: &'a Fonts,
}

fn rounded(rect: [f32; 4], radius: f32) -> Path {
    let [x, y, width, height] = rect;
    let radius = radius.min(width / 2.0).min(height / 2.0);
    let k = radius * 0.5523; // a quarter circle's control point
    let (right, bottom) = (x + width, y + height);
    let mut path = PathBuilder::new();
    path.move_to(x + radius, y);
    path.line_to(right - radius, y);
    path.cubic_to(right - radius + k, y, right, y + radius - k, right, y + radius);
    path.line_to(right, bottom - radius);
    path.cubic_to(right, bottom - radius + k, right - radius + k, bottom, right - radius, bottom);
    path.line_to(x + radius, bottom);
    path.cubic_to(x + radius - k, bottom, x, bottom - radius + k, x, bottom - radius);
    path.line_to(x, y + radius);
    path.cubic_to(x, y + radius - k, x + radius - k, y, x + radius, y);
    path.close();
    path.finish().expect("a rounded rectangle has an area")
}

/// a shape of straight sides whose corners are rounded a little.
fn rounded_corners(corners: &[(f32, f32)], radius: f32) -> Path {
    let toward = |from: (f32, f32), to: (f32, f32), by: f32| {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let length = (dx * dx + dy * dy).sqrt().max(f32::EPSILON);
        let by = by.min(length / 2.0);
        (from.0 + dx / length * by, from.1 + dy / length * by)
    };
    let mut path = PathBuilder::new();
    for (index, &corner) in corners.iter().enumerate() {
        let before = corners[(index + corners.len() - 1) % corners.len()];
        let after = corners[(index + 1) % corners.len()];
        let (start, end) = (toward(corner, before, radius), toward(corner, after, radius));
        if index == 0 {
            path.move_to(start.0, start.1);
        } else {
            path.line_to(start.0, start.1);
        }
        path.quad_to(corner.0, corner.1, end.0, end.1);
    }
    path.close();
    path.finish().expect("a shape of three corners or more has an area")
}

/// a button's outline.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Banner,
    Burst,
}

impl Shape {
    fn path(self, rect: [f32; 4]) -> Path {
        match self {
            Shape::Banner => banner(rect),
            Shape::Burst => burst(rect),
        }
    }
}

/// a banner: a rectangle whose ends lean, its top to the right of its bottom.
fn banner(rect: [f32; 4]) -> Path {
    let [x, y, width, height] = rect;
    let slant = height * 0.2;
    rounded_corners(&[(x + slant, y), (x + width, y), (x + width - slant, y + height), (x, y + height)], 2.4)
}

/// a burst: a star of spikes around an oval.
fn burst(rect: [f32; 4]) -> Path {
    const SPIKES: usize = 14;
    let [x, y, width, height] = rect;
    let (cx, cy) = (x + width / 2.0, y + height / 2.0);
    let corners: Vec<(f32, f32)> = (0..SPIKES * 2)
        .map(|step| {
            let angle = step as f32 * std::f32::consts::PI / SPIKES as f32;
            let reach = if step % 2 == 0 { 1.0 } else { 0.84 };
            (cx + angle.cos() * width / 2.0 * reach, cy + angle.sin() * height / 2.0 * reach)
        })
        .collect();
    rounded_corners(&corners, 1.2)
}

fn inset(rect: [f32; 4], by: f32) -> [f32; 4] {
    [rect[0] + by, rect[1] + by, rect[2] - by * 2.0, rect[3] - by * 2.0]
}

/// a fill that runs down a rectangle through stops (share of its height, colour).
fn down(rect: [f32; 4], stops: &[(f32, [u8; 3])]) -> Shader<'static> {
    let stops = stops.iter().map(|&(at, rgb)| GradientStop::new(at, colour(rgb, 1.0))).collect();
    let (top, bottom) = (Point::from_xy(rect[0], rect[1]), Point::from_xy(rect[0], rect[1] + rect[3]));
    LinearGradient::new(top, bottom, stops, SpreadMode::Pad, Transform::identity()).expect("a gradient down a rectangle with a height")
}

impl Canvas<'_> {
    fn fill(&mut self, path: &Path, shader: Shader) {
        let paint = Paint { shader, anti_alias: true, ..Paint::default() };
        self.pixmap.fill_path(path, &paint, FillRule::Winding, Transform::from_scale(self.scale, self.scale), None);
    }

    fn fill_flat(&mut self, path: &Path, rgb: [u8; 3], alpha: f32) {
        self.fill(path, Shader::SolidColor(colour(rgb, alpha)));
    }

    fn stroke(&mut self, path: &Path, rgb: [u8; 3], alpha: f32, width: f32) {
        let paint = Paint { shader: Shader::SolidColor(colour(rgb, alpha)), anti_alias: true, ..Paint::default() };
        let stroke = Stroke { width, ..Stroke::default() };
        self.pixmap.stroke_path(path, &paint, &stroke, Transform::from_scale(self.scale, self.scale), None);
    }

    /// text of this size (units) whose middle is at x and whose letters stand on the line y,
    /// narrowed to fit a width. edge is an outline's colour and width around it.
    fn text(&mut self, text: &str, middle: f32, line: f32, size: f32, fits: f32, rgb: [u8; 3], edge: Option<([u8; 3], f32)>) {
        let size = size * (fits / self.fonts.width(text, size)).min(1.0);
        let left = middle - self.fonts.width(text, size) / 2.0;
        if let Some((edge, width)) = edge {
            // an outline: the text stamped around itself
            const AROUND: usize = 12;
            for step in 0..AROUND {
                let angle = step as f32 * std::f32::consts::TAU / AROUND as f32;
                self.stamp(text, left + angle.cos() * width, line + angle.sin() * width, size, edge);
            }
        }
        self.stamp(text, left, line, size, rgb);
    }

    fn stamp(&mut self, text: &str, left: f32, line: f32, size: f32, rgb: [u8; 3]) {
        let (width, height) = (self.pixmap.width() as i32, self.pixmap.height() as i32);
        let scale = PxScale::from(size * self.scale);
        let mut pen = left * self.scale;
        for letter in text.chars() {
            let font = self.fonts.font_of(letter).as_scaled(scale);
            let glyph = font.glyph_id(letter).with_scale_and_position(scale, ab_glyph::point(pen, line * self.scale));
            pen += font.h_advance(glyph.id);
            let Some(outline) = font.outline_glyph(glyph) else { continue };
            let bounds = outline.px_bounds();
            let pixels = self.pixmap.pixels_mut();
            outline.draw(|x, y, cover| {
                let (x, y) = (bounds.min.x as i32 + x as i32, bounds.min.y as i32 + y as i32);
                if !(0..width).contains(&x) || !(0..height).contains(&y) {
                    return;
                }
                // source over, both premultiplied
                let pixel = &mut pixels[(y * width + x) as usize];
                let cover = cover.clamp(0.0, 1.0);
                let over = |source: u8, under: u8| (source as f32 * cover + under as f32 * (1.0 - cover)).round() as u8;
                let blended = [over(rgb[0], pixel.red()), over(rgb[1], pixel.green()), over(rgb[2], pixel.blue()), over(255, pixel.alpha())];
                *pixel = tiny_skia::PremultipliedColorU8::from_rgba(blended[0], blended[1], blended[2], blended[3])
                    .expect("a colour no stronger than its alpha stays so under source over");
            });
        }
    }

    /// a button's body: the cursor's glow when it is on it, a soft shadow, a dark edge, a silver
    /// rim, and a face that runs down through stops.
    fn raised(&mut self, shape: Shape, rect: [f32; 4], edge: [u8; 3], stops: &[(f32, [u8; 3])], lit: bool) {
        if lit {
            self.fill_flat(&shape.path(inset(rect, -3.0)), CURSOR_COLOUR, 0.45);
            self.fill_flat(&shape.path(inset(rect, -1.8)), WHITE, 1.0);
        } else {
            self.fill_flat(&shape.path([rect[0], rect[1] + 1.4, rect[2], rect[3]]), BLACK, 0.3);
        }
        self.fill_flat(&shape.path(rect), edge, 1.0);
        let rim = inset(rect, 0.9);
        self.fill(&shape.path(rim), down(rim, &[(0.0, WHITE), (1.0, RIM)]));
        let face = inset(rim, 1.1);
        self.fill(&shape.path(face), down(face, stops));
    }
}

/// where a move button's halves meet, as a share of its height: the name above, the type and
/// the PP below.
const MOVE_SPLIT: f32 = 0.47;

impl Canvas<'_> {
    fn a_move(&mut self, rect: [f32; 4], shown: &Move, lit: bool) {
        let kind = TYPE_COLOURS[shown.kind.min(TYPE_COLOURS.len() - 1)];
        let [x, y, width, height] = rect;
        let dark = toward(kind, BLACK, 0.6);
        let stops = [(0.0, toward(kind, WHITE, 0.82)), (MOVE_SPLIT, toward(kind, WHITE, 0.58)), (MOVE_SPLIT, kind), (1.0, toward(kind, BLACK, 0.32))];
        self.raised(Shape::Banner, rect, dark, &stops, lit);
        self.text(&shown.name, x + width / 2.0, y + height * MOVE_SPLIT - 3.4, 10.5, width - 18.0, toward(kind, BLACK, 0.78), None);
        // the type's name in its plate, and the PP beside it
        let plate = [x + 8.0, y + height * MOVE_SPLIT + 3.0, 31.0, 9.6];
        self.fill_flat(&rounded(plate, 4.8), WHITE, 1.0);
        self.fill_flat(&rounded(inset(plate, 0.8), 4.0), toward(kind, BLACK, 0.3), 1.0);
        self.text(&shown.kind_name.to_uppercase(), plate[0] + plate[2] / 2.0, plate[1] + 7.2, 6.4, plate[2] - 5.0, WHITE, None);
        let pp = format!("PP {}/{}", shown.pp, shown.pp_most);
        let pp_ink = if shown.pp == 0 { [0xFF, 0x70, 0x60] } else { WHITE };
        let room = width - 20.0 - plate[2] - 4.0;
        self.text(&pp, x + width - 12.0 - room / 2.0, plate[1] + 8.4, 9.6, room, pp_ink, Some((dark, 0.9)));
    }

    /// a button of one colour with a word on it.
    fn worded(&mut self, shape: Shape, rect: [f32; 4], base: [u8; 3], word: &str, size: f32, lit: bool) {
        let dark = toward(base, BLACK, 0.6);
        let stops = [(0.0, toward(base, WHITE, 0.4)), (0.5, base), (1.0, toward(base, BLACK, 0.3))];
        self.raised(shape, rect, toward(base, BLACK, 0.72), &stops, lit);
        let [x, y, width, height] = rect;
        self.text(word, x + width / 2.0, y + height / 2.0 + size * 0.36, size, width - size * 1.4, WHITE, Some((dark, size * 0.09)));
    }

    fn back(&mut self, rect: [f32; 4], lit: bool) {
        let stops = [(0.0, toward(BACK_COLOUR, WHITE, 0.4)), (1.0, toward(BACK_COLOUR, BLACK, 0.3))];
        self.raised(Shape::Banner, rect, toward(BACK_COLOUR, BLACK, 0.72), &stops, lit);
        // a turned-back arrow: a shaft that comes round to a head pointing left
        let (cx, cy, reach) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0, rect[3] * 0.2);
        let mut shaft = PathBuilder::new();
        shaft.move_to(cx - reach * 0.6, cy - reach * 0.5);
        shaft.line_to(cx + reach * 0.5, cy - reach * 0.5);
        shaft.cubic_to(cx + reach * 1.5, cy - reach * 0.5, cx + reach * 1.5, cy + reach, cx + reach * 0.5, cy + reach);
        shaft.line_to(cx - reach, cy + reach);
        let shaft = shaft.finish().expect("an arrow's shaft");
        let mut head = PathBuilder::new();
        head.move_to(cx - reach * 1.5, cy - reach * 0.5);
        head.line_to(cx - reach * 0.4, cy - reach * 1.4);
        head.line_to(cx - reach * 0.4, cy + reach * 0.4);
        head.close();
        let head = head.finish().expect("an arrow's head");
        self.stroke(&shaft, WHITE, 1.0, reach * 0.55);
        self.fill_flat(&head, WHITE, 1.0);
    }

    fn button(&mut self, shows: &Buttons, button: &Button, rect: [f32; 4], lit: bool) {
        match (shows, button.which) {
            (Buttons::Command { names, .. }, Which::Fight) => self.worded(Shape::Burst, rect, COMMAND_COLOURS[0], &names[0], 17.0, lit),
            (Buttons::Command { names, .. }, Which::Bag) => self.worded(Shape::Banner, rect, COMMAND_COLOURS[1], &names[1], 9.6, lit),
            (Buttons::Command { names, .. }, Which::Run) => self.worded(Shape::Banner, rect, COMMAND_COLOURS[2], &names[2], 9.6, lit),
            (Buttons::Command { names, .. }, Which::Pokemon) => self.worded(Shape::Banner, rect, COMMAND_COLOURS[3], &names[3], 9.6, lit),
            (Buttons::Moves { moves, .. }, Which::Move(index)) => {
                let shown = moves[index].as_ref().expect("a button is laid out for a move that is there");
                self.a_move(rect, shown, lit);
            }
            (Buttons::Moves { mega: Some(mega), .. }, Which::Mega) => {
                let base = match mega {
                    Mega::Off => MEGA_COLOUR,
                    Mega::On => MEGA_ON_COLOUR,
                    Mega::Unusable => UNUSABLE_COLOUR,
                };
                self.worded(Shape::Banner, rect, base, "MEGA", 7.6, lit || *mega == Mega::On);
            }
            (_, Which::Back) => self.back(rect, lit),
            (shows, which) => unreachable!("{shows:?} lays out no {which:?}"),
        }
    }
}

/// the buttons' pictures: pixels (RGBA, the colour already times the alpha, clear around the
/// buttons) and, for each button of the layout in order, where its picture is in them plain and
/// with the cursor on it (x, y, width, height in pixels). each picture is its button with AROUND
/// units of room on every side.
pub struct Pictures {
    pub size: [u32; 2],
    pub pixels: Vec<u8>,
    pub cells: Vec<[[f32; 4]; 2]>,
}

/// draws the buttons at scale pixels a unit.
pub fn pictures(shows: &Buttons, scale: f32, fonts: &Fonts) -> Pictures {
    let (_, buttons) = shows.layout();
    let cell = |button: &Button| (button.rect[2] + AROUND * 2.0, button.rect[3] + AROUND * 2.0);
    let width = buttons.iter().map(|button| cell(button).0).fold(0.0, f32::max) * 2.0;
    let height: f32 = buttons.iter().map(|button| cell(button).1).sum();
    let pixmap = Pixmap::new(((width * scale).ceil() as u32).max(1), ((height * scale).ceil() as u32).max(1)).expect("pictures of some size");
    let mut canvas = Canvas { pixmap, scale, fonts };
    let mut cells = Vec::new();
    let mut top = 0.0;
    for button in &buttons {
        let (cell_width, cell_height) = cell(button);
        let mut pair = [[0.0; 4]; 2];
        for (lit, place) in pair.iter_mut().enumerate() {
            let left = lit as f32 * width / 2.0;
            canvas.button(shows, button, [left + AROUND, top + AROUND, button.rect[2], button.rect[3]], lit == 1);
            *place = [left, top, cell_width, cell_height].map(|length| length * scale);
        }
        cells.push(pair);
        top += cell_height;
    }
    Pictures { size: [canvas.pixmap.width(), canvas.pixmap.height()], pixels: canvas.pixmap.take(), cells }
}

/// the area of a rectangle, for tests of the layout.
#[cfg(test)]
fn overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a_move(name: &str, kind: usize) -> Option<Move> {
        Some(Move { name: name.into(), kind, kind_name: "Type".into(), pp: 10, pp_most: 10 })
    }

    fn command(leave: Leave) -> Buttons {
        Buttons::Command { names: ["FIGHT", "BAG", "RUN", "POKéMON"].map(String::from), leave }
    }

    #[test]
    fn the_buttons_lie_inside_their_block_apart_from_each_other() {
        let moves = Buttons::Moves { moves: [a_move("Scratch", 0), a_move("Growl", 0), a_move("Ember", 9), None], mega: Some(Mega::Off) };
        for shows in [command(Leave::Run), command(Leave::Back), moves] {
            let ((width, height), buttons) = shows.layout();
            for (index, button) in buttons.iter().enumerate() {
                let [x, y, w, h] = button.rect;
                assert!(x >= 0.0 && y >= 0.0 && x + w <= width && y + h <= height, "{button:?}");
                assert!(button.touch.is_some_and(|touch| touch.0 < 320 && touch.1 < 240));
                assert!(buttons[index + 1..].iter().all(|other| !overlap(button.rect, other.rect) && other.which != button.which));
            }
        }
    }

    #[test]
    fn what_the_page_lacks_has_no_button_and_the_others_keep_their_spots() {
        let whiches = |shows: &Buttons| shows.layout().1.iter().map(|button| (button.which, button.touch)).collect::<Vec<_>>();
        let moves = Buttons::Moves { moves: [a_move("Scratch", 0), None, a_move("Ember", 9), None], mega: None };
        assert_eq!(whiches(&moves), [(Which::Move(0), Some(MOVE_TOUCHES[0])), (Which::Move(2), Some(MOVE_TOUCHES[2])), (Which::Back, Some(BACK_TOUCH))]);
        // a Mega Evolution that can't be used is there, and not to be touched
        let unusable = Buttons::Moves { moves: [a_move("Scratch", 0), None, None, None], mega: Some(Mega::Unusable) };
        assert_eq!(whiches(&unusable)[1], (Which::Mega, None));
        // a trainer's battle has no RUN; a second Pokémon has a way back where RUN was
        assert_eq!(whiches(&command(Leave::Nothing)), [(Which::Fight, Some(FIGHT_TOUCH)), (Which::Bag, Some(BAG_TOUCH)), (Which::Pokemon, Some(POKEMON_TOUCH))]);
        assert_eq!(whiches(&command(Leave::Back))[2], (Which::Back, Some(LEAVE_TOUCH)));
        assert_eq!(command(Leave::Run).layout().1[3].rect, command(Leave::Nothing).layout().1[2].rect);
    }

    #[test]
    fn a_touched_button_gives_way_springs_out_and_settles() {
        assert!(spring(0.0) < 0.9);
        assert!((0..36).map(|step| spring(step as f32 * 0.01)).fold(0.0, f32::max) > 1.03);
        assert!((spring(SPRING_SECONDS - 0.01) - 1.0).abs() < 0.01);
        assert_eq!((spring(SPRING_SECONDS), spring(-1.0)), (1.0, 1.0));
    }
}
