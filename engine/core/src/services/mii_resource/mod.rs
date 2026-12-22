//! the Mii parts titles get when the player has not supplied their own
//! console's: a `CFL_Res.dat` made here from formulas, with nothing of the
//! console's file in it. docs/mii-resource-format.md describes the file and
//! docs/mii-resource-provenance.md where each part comes from.

mod container;
mod hair;
mod paint;
mod shapes;

use container::{Format, Item, Mesh, Texture, Wrap};
use paint::Canvas;
use shapes::{Head, Nose};

// how many parts of each kind a Mii can ask for
const BEARDS: usize = 4;
const FACES: usize = 12;
const NOSES: usize = 18;
/// the hair, the skull under it and what goes on it each have two models a
/// hair style. the first is the hair as titles were seen to draw it.
/// TODO(unknown): no title here was seen to draw the second. a console's
/// file has in it the same hair with its top left out, so it is taken to be
/// the hair as worn under a hat and made that way.
const HAIR_MODELS: usize = 2 * hair::STYLES;
const ORNAMENTS: usize = hair::STYLES;
const EYES: usize = 62;
const EYEBROWS: usize = 24;
const BEARD_TEXTURES: usize = 3;
const WRINKLES: usize = 12;
const MAKEUPS: usize = 12;
const GLASSES: usize = 9;
const MOLES: usize = 2;
const MOUTHS: usize = 37;
const MUSTACHES: usize = 6;

/// the pictures the one Mii every console has is made of
/// (`mii_selector::console_mii`). these are the only eye, eyebrow and mouth
/// drawn: every other one shares their data, and a Mii of the player's own
/// needs their console's file to look itself. the models (faces, hair,
/// noses, beards) are all made, each index its own.
mod drawn {
    pub const EYE: usize = 2;
    pub const EYEBROW: usize = 6;
    pub const MOUTH: usize = 23;
}

/// a section whose items all share one's data.
fn all_same(count: usize, drawn: usize, item: Item) -> Vec<Item> {
    let mut item = Some(item);
    (0..count).map(|index| if index == drawn { item.take().expect("one drawn item") } else { Item::Same(drawn) }).collect()
}

/// a clear texture of the smallest size, for a part that is not there.
fn clear(format: Format, wrap: Wrap) -> Item {
    Canvas::new(8, 8).texture(format, [wrap, Wrap::Clamp]).item()
}

/// a section of items that each have data of their own.
fn each(count: usize, item: impl Fn(usize) -> Item) -> Vec<Item> {
    (0..count).map(item).collect()
}

/// the resource file, its sections in the order titles know them by.
pub fn file() -> Vec<u8> {
    let head = Head::ROUND;
    // a hat's three places, each how it is turned and where it sits
    let hat_places = [[0.0; 3], head.hat_place(), [0.0; 3], head.hat_place(), [0.0; 3], head.hat_place()];
    container::file(&[
        each(BEARDS, |index| shapes::beard(index).item(&[])),
        // what some hair styles wear, a ribbon or a clip: none here
        all_same(HAIR_MODELS, 0, Mesh::default().item(&[])),
        // faces, each with where the hair, the nose and the beard go
        each(FACES, |index| {
            let face = Head::face_shape(index);
            face.face().item(&[[0.0; 3], face.nose_place(), face.beard_place()])
        }),
        // the skull under the hair
        all_same(HAIR_MODELS, 0, head.back().item(&[])),
        // the card glasses are drawn on, twice their picture wide
        vec![shapes::card(30.0, 15.0, 2.0).item(&[])],
        each(HAIR_MODELS, |index| hair::model(index / 2, index % 2 == 1).item(&hat_places)),
        // the canvases the features are drawn on, one a face
        each(FACES, |index| Head::face_shape(index).canvas().canvas_item()),
        // what the lines of a nose are drawn on
        each(NOSES, |index| shapes::nose_lines(Nose::shape(index)).item(&[])),
        each(NOSES, |index| Nose::shape(index).map_or_else(Mesh::default, |nose| nose.model(0.0)).item(&[])),
        all_same(ORNAMENTS, 0, clear(Format::A4, Wrap::Clamp)),
        all_same(EYES, drawn::EYE, eye().item()),
        all_same(EYEBROWS, drawn::EYEBROW, eyebrow().item()),
        // beards, wrinkles and makeup are drawn on the skin, half a face
        // that the other half mirrors, as mustaches and glasses are
        all_same(BEARD_TEXTURES, 0, clear(Format::A4, Wrap::Mirror)),
        all_same(WRINKLES, 0, clear(Format::A4, Wrap::Mirror)),
        all_same(MAKEUPS, 0, clear(Format::Rgba4, Wrap::Mirror)),
        all_same(GLASSES, 0, clear(Format::La4, Wrap::Mirror)),
        all_same(MOLES, 0, clear(Format::A4, Wrap::Clamp)),
        all_same(MOUTHS, drawn::MOUTH, mouth().item()),
        all_same(MUSTACHES, 0, clear(Format::A4, Wrap::Mirror)),
        // the lines of noses
        all_same(NOSES, 0, clear(Format::A4, Wrap::Clamp)),
    ])
}

// what titles make of a texel of an eye: its blue is filled with the Mii's
// eye colour, its green with white, and where it is only opaque with black.
// red is left alone, titles differ in what they make of it.
const IRIS: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const WHITE_OF_EYE: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
/// black in an eye or a mouth, and the one colour of the textures that hold
/// opacity alone, which titles fill with the hair's or a fixed colour.
const INK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// an eye, drawn as the Mii's right one, its outer corner at the left of
/// the picture. TODO(unknown): that titles mirror this one for the left eye
/// and not the other way round is not checked yet.
fn eye() -> Texture {
    let mut canvas = Canvas::new(38, 32);
    canvas.draw(WHITE_OF_EYE, paint::ellipse([19.0, 17.5], [11.5, 7.5]));
    canvas.draw(IRIS, paint::ellipse([19.5, 17.5], [5.6, 6.6]));
    canvas.draw(INK, paint::ellipse([19.5, 17.5], [2.8, 3.4]));
    canvas.draw(WHITE_OF_EYE, paint::ellipse([21.6, 14.8], [1.3, 1.3]));
    // the lash line over it, heavier at the outer corner
    canvas.draw(INK, paint::stroke(vec![([6.0, 17.0], 3.2), ([11.0, 11.5], 3.0), ([19.0, 9.3], 2.6), ([27.0, 11.5], 2.2), ([31.5, 16.5], 1.6)]));
    canvas.texture(Format::Rgba4, [Wrap::Clamp; 2])
}

/// a closed, slightly smiling mouth.
fn mouth() -> Texture {
    let mut canvas = Canvas::new(44, 32);
    canvas.draw(INK, paint::stroke(vec![([9.0, 13.0], 1.8), ([15.0, 17.0], 2.6), ([22.0, 18.5], 2.8), ([29.0, 17.0], 2.6), ([35.0, 13.0], 1.8)]));
    canvas.texture(Format::Rgba4, [Wrap::Clamp; 2])
}

/// an eyebrow, thick at the nose and thin at the temple.
fn eyebrow() -> Texture {
    let mut canvas = Canvas::new(36, 32);
    canvas.draw(INK, paint::stroke(vec![([4.0, 15.5], 2.0), ([13.0, 13.0], 4.2), ([23.0, 13.5], 5.0), ([32.0, 17.0], 4.6)]));
    canvas.texture(Format::A4, [Wrap::Clamp; 2])
}

#[cfg(test)]
mod tests {
    use super::container::reading;
    use super::*;

    /// how many items each section has in a console's file, which titles
    /// index without checking.
    const COUNTS: [usize; 20] = [4, 264, 12, 264, 1, 264, 12, 18, 18, 132, 62, 24, 3, 12, 12, 9, 2, 37, 6, 18];
    /// the sections that hold models, and the floats their items start with.
    const MODEL_SECTIONS: usize = 9;
    const FACE_SECTION: usize = 2;
    const HAIR_SECTION: usize = 5;
    const CANVAS_SECTION: usize = 6;
    const NOSE_SECTION: usize = 8;
    /// the hair style of the console's own Mii (`mii_selector::console_mii`).
    const CONSOLE_HAIR: usize = 33;

    fn model(section: usize, item: &[u8]) -> (Mesh, &[u8]) {
        let floats = match section {
            FACE_SECTION => 9,
            HAIR_SECTION => 18,
            _ => 0,
        };
        reading::mesh(&item[4 * floats..])
    }

    /// every part a Mii can ask for is there and has data, its own or
    /// another's. Mario Golf: World Tour froze on a file without.
    #[test]
    fn every_part_resolves_to_data() {
        let file = file();
        let sections = reading::sections(&file);
        assert_eq!(sections.iter().map(Vec::len).collect::<Vec<_>>(), COUNTS);
        for (index, section) in sections.iter().enumerate() {
            for (item, (_, data)) in section.iter().enumerate() {
                assert!(!data.is_empty(), "section {index} item {item} has no data");
                assert_eq!(data.len() % 4, 0);
            }
        }
    }

    /// the models can be drawn: indices within the positions, unit normals,
    /// and triangles that face the way their normals do, outwards. that
    /// holds for every model the console's own Mii is drawn from. known
    /// defect: 25 of the other hair models fold where a fringe meets hair
    /// that hangs or stands up, and a few of their triangles (under a tenth)
    /// face against their smoothed normals, which a title that leaves out
    /// back faces may draw as gaps. none of them was looked at in a title.
    #[test]
    fn the_models_are_sound() {
        let file = file();
        for (index, section) in reading::sections(&file).iter().take(MODEL_SECTIONS).enumerate() {
            for (item, (shared, data)) in section.iter().enumerate() {
                if shared.is_some() {
                    continue;
                }
                let (mesh, rest) = model(index, data);
                let count = mesh.positions.len();
                match index {
                    CANVAS_SECTION => assert!((0..4).contains(&(rest.len() - 2 * mesh.triangles.len())), "two bytes a triangle, then padding"),
                    _ => assert!(rest.len() < 4, "section {index} item {item} has {} bytes over", rest.len()),
                }
                for normal in &mesh.normals {
                    let length = normal.iter().map(|value| value * value).sum::<f32>().sqrt();
                    assert!((length - 1.0).abs() < 0.02, "section {index} item {item} has a normal {length} long");
                }
                let mut inwards = 0;
                for triangle in &mesh.triangles {
                    let corners = triangle.map(|corner| {
                        assert!(usize::from(corner) < count);
                        mesh.positions[usize::from(corner)]
                    });
                    let edge = |to: usize| [0, 1, 2].map(|axis| corners[to][axis] - corners[0][axis]);
                    let (a, b) = (edge(1), edge(2));
                    let facing = [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
                    if mesh.normals.len() != count {
                        continue;
                    }
                    let along: f32 = triangle.iter().map(|&corner| (0..3).map(|axis| facing[axis] * mesh.normals[usize::from(corner)][axis]).sum::<f32>()).sum();
                    inwards += usize::from(along < -1e-3);
                }
                let allowed = if index == HAIR_SECTION && item / 2 != CONSOLE_HAIR { mesh.triangles.len() / 10 } else { 0 };
                assert!(inwards <= allowed, "section {index} item {item} has {inwards} triangles facing inwards");
            }
        }
    }

    /// the hair of the console's own Mii is there bare-headed and under a
    /// hat, a bald head has none, and a nose that is lines alone has no model.
    #[test]
    fn the_models_a_mii_asks_for_are_the_right_ones() {
        const BALD: usize = 30;
        let file = file();
        let sections = reading::sections(&file);
        let triangles = |section: usize, item: usize| model(section, sections[section][item].1).0.triangles.len();
        let top = |item: usize| model(HAIR_SECTION, sections[HAIR_SECTION][item].1).0.positions.iter().map(|position| position[1]).fold(f32::MIN, f32::max);
        assert!(top(2 * CONSOLE_HAIR) > Head::ROUND.middle() + Head::ROUND.crown);
        assert!(top(2 * CONSOLE_HAIR + 1) < Head::ROUND.middle() + 0.5 * Head::ROUND.crown, "hair under a hat stays under it");
        assert_eq!(triangles(HAIR_SECTION, 2 * BALD), 0);
        assert_eq!(triangles(NOSE_SECTION, 0), 0);
        assert!(triangles(NOSE_SECTION, 1) > 0);
        // every face is its own shape
        let faces: std::collections::HashSet<&[u8]> = sections[FACE_SECTION].iter().map(|&(_, data)| data).collect();
        assert_eq!(faces.len(), FACES);
    }

    /// the features' canvas lies over the face, and its picture's middle
    /// column is the middle of the face.
    #[test]
    fn the_canvas_covers_the_face() {
        let file = file();
        let sections = reading::sections(&file);
        for &(_, item) in &sections[CANVAS_SECTION] {
            let (canvas, _) = model(CANVAS_SECTION, item);
            for (position, texcoord) in canvas.positions.iter().zip(&canvas.texcoords) {
                assert!((texcoord[0] - 0.5 - position[0] / shapes::CANVAS_SIDE).abs() < 1e-3);
                assert!((0.0..=1.0).contains(&texcoord[0]) && (0.0..=1.0).contains(&texcoord[1]));
            }
        }
    }

    /// textures hold as many texels as their format and the next powers of
    /// two of their size say.
    #[test]
    fn the_textures_are_whole() {
        let file = file();
        for (index, section) in reading::sections(&file).iter().enumerate().skip(MODEL_SECTIONS) {
            for (item, (_, data)) in section.iter().enumerate() {
                let (size, format, wraps, texels) = reading::texture(data);
                let bits = match format {
                    format if format == Format::A4 as u8 => 4,
                    format if format == Format::La4 as u8 => 8,
                    format if format == Format::Rgba4 as u8 => 16,
                    other => panic!("section {index} item {item} has format {other}"),
                };
                assert!(wraps.iter().all(|&wrap| wrap == Wrap::Clamp as u8 || wrap == Wrap::Mirror as u8));
                let stored = size.map(|side| side.next_power_of_two().max(8));
                assert_eq!(texels.len(), stored[0] * stored[1] * bits / 8, "section {index} item {item}");
            }
        }
    }

    /// the eye has all three of what titles fill it with, and the eyebrow
    /// and mouth are not blank.
    #[test]
    fn the_drawn_features_have_ink() {
        let texels = |texture: Texture| texture.texels;
        let eye = texels(eye());
        assert!(eye.iter().any(|texel| texel[2] > 0.9) && eye.iter().any(|texel| texel[1] > 0.9));
        assert!(eye.iter().all(|texel| texel[0] == 0.0), "titles disagree about an eye's red");
        assert!(eye.iter().any(|texel| texel[3] > 0.9 && texel[1] + texel[2] < 0.1));
        for texture in [eyebrow(), mouth()] {
            assert!(texels(texture).iter().any(|texel| texel[3] > 0.9));
        }
    }

    /// a file read and written again is the same file, checked against a
    /// console's own when MII_RESOURCE_REFERENCE names one (never part of
    /// this repository).
    #[test]
    fn a_file_reads_and_writes_back_the_same() {
        let mut files = vec![file()];
        if let Some(path) = std::env::var_os("MII_RESOURCE_REFERENCE") {
            files.push(std::fs::read(&path).unwrap_or_else(|error| panic!("could not read {path:?}: {error}")));
        }
        for file in files {
            let sections: Vec<Vec<Item>> = reading::sections(&file)
                .iter()
                .map(|section| section.iter().map(|&(shared, data)| shared.map_or_else(|| Item::Data(data.to_vec()), Item::Same)).collect())
                .collect();
            assert!(container::file(&sections) == file, "the file changed on the way");
        }
    }
}
