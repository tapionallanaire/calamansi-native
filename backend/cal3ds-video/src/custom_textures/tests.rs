// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-codec-packs`: tests of the texture packs.

use super::*;
use crate::surface::PixelFormat;
use cal3ds_api::PAddr;
use cal3ds_common::math::city_hash64;
use std::sync::atomic::AtomicUsize;

const TITLE: u64 = 0x0004_0000_0003_3500;

/// The folder of a user, which goes away with the value.
struct User(PathBuf);
impl User {
    fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let name = format!("cal3ds-pack-{}-{}", std::process::id(), COUNT.fetch_add(1, Relaxed));
        let folder = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&folder);
        Self(folder)
    }
    fn pack_folder(&self) -> PathBuf {
        self.0.join("load/textures/0004000000033500")
    }
    fn dump_folder(&self) -> PathBuf {
        self.0.join("dump/textures/0004000000033500")
    }
    fn put(&self, name: &str, data: impl AsRef<[u8]>) {
        let path = self.pack_folder().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }
    fn load(&self, change: impl FnOnce(&mut Settings)) -> TexturePack {
        let mut settings = Settings { custom_textures: true, async_custom_loading: false, ..Default::default() };
        change(&mut settings);
        TexturePack::load(&UserDirs::new(self.0.clone()), TITLE, &settings)
    }
}
impl Drop for User {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let pixels: Vec<u8> = (0..width * height * 4).map(|at| at as u8).collect();
    encode_png(width, height, &pixels).unwrap()
}
fn dds(four_cc: &[u8; 4], width: u32, height: u32, level: &[u8]) -> Vec<u8> {
    let mut words = [0u32; 32];
    words[0] = u32::from_le_bytes(*b"DDS ");
    (words[1], words[2], words[3], words[4]) = (124, 0x1007, height, width);
    (words[19], words[20], words[21], words[27]) = (32, 4, u32::from_le_bytes(*four_cc), 0x1000);
    [bytemuck::cast_slice(&words), level].concat()
}
fn ktx(gl_format: u32, width: u32, height: u32, level: &[u8]) -> Vec<u8> {
    // After the 12 bytes of the magic: the order of the bytes, sizes, 1 face, 1 level, no metadata, bytes of the level.
    let mut file = b"\xABKTX 11\xBB\r\n\x1A\n".to_vec();
    let words = [0x0403_0201, 0, 1, 0, gl_format, 0, width, height, 0, 0, 1, 1, 0, level.len() as u32];
    file.extend_from_slice(bytemuck::cast_slice(&words));
    file.extend_from_slice(level);
    file
}
fn decoded(pack: &TexturePack, hash: u64) -> Option<(CustomImage, Option<CustomImage>)> {
    let material = pack.material(hash)?;
    assert_eq!(pack.decode(&material), material.is_decoded());
    material.images.get().unwrap().clone()
}

#[test]
fn names() {
    assert_eq!(hash_in_name("tex1_256x128_00AB12CD34EF5678_13"), Some(0x00AB_12CD_34EF_5678));
    assert_eq!(hash_in_name("tex1_256x128_00ab12cd34ef5678_13_mip0"), Some(0x00AB_12CD_34EF_5678));
    assert_eq!(hash_in_name("tex1_8x8_1F_0anything"), Some(0x1F));
    assert_eq!(hash_in_name("tex1_8x8_0x1F_0"), Some(0x1F));
    for wrong in ["", "tex1_8x8_1F", "tex1_8x8__0", "tex2_8x8_1F_0", "tex1_8_1F_0", "tex1_x8_1F_0", "tex1_8x8_1F_x"] {
        assert_eq!(hash_in_name(wrong), None, "{wrong}");
    }
    assert_eq!(hash_in_name("tex1_8x8_10000000000000000_0"), None);

    let mut config = Config::default();
    config.hashes.insert("tex1_8x8_1F_0.png".into(), vec![1, 0x1F]);
    config.hashes.insert("other.norm.ktx".into(), vec![2, 3]);
    assert_eq!(config.parse_name("tex1_8x8_1F_0.png"), Some((Map::Colour, vec![1, 0x1F])));
    assert_eq!(config.parse_name("tex1_8x8_2F_0.norm.png"), Some((Map::Normal, vec![0x2F])));
    assert_eq!(config.parse_name("tex1_8x8_2F_0.what.png"), Some((Map::Colour, vec![0x2F])));
    assert_eq!(config.parse_name("other.norm.ktx"), Some((Map::Normal, vec![2, 3])));
    assert_eq!(config.parse_name("other.png"), Some((Map::Colour, vec![])));
    for wrong in ["pack.json", "tex1_8x8_2F_0", "tex1_8x8_2F_0.PNG", "a.b.c.png", "", "."] {
        assert_eq!(config.parse_name(wrong), None, "{wrong}");
    }
    assert!(config.parse_name("tex1_8x8_1F_0.dds").is_some());
    config.skip_mipmap = true;
    assert_eq!(config.parse_name("tex1_8x8_1F_0.dds"), None);
    assert!(config.parse_name("tex1_8x8_1F_0.ktx").is_some());
}

#[test]
fn pack_json() {
    let config = Config::parse(
        "\u{FEFF}{ // made by hand\n \"options\": { \"use_new_hash\": false, /* \"flip_png_files\": false */ \
         \"skip_mipmap\": true },\n \"textures\": { \"0x00000000000000AB\": \"ui/a.png\", \
         \"cd\": [\"b.png\", \"c\\\\d.png\", 5], \"no\": \"e.png\", \"ef\": 7, \
         \"12\": \"// no comment\", \"13\": \"\\\"/* nor this\" } }",
    )
    .unwrap();
    assert_eq!((config.use_new_hash, config.flip_png_files, config.skip_mipmap), (false, true, true));
    let hashes = [("a.png", 0xAB), ("b.png", 0xCD), ("d.png", 0xCD), (" no comment", 0x12), ("* nor this", 0x13)];
    assert_eq!(config.hashes, hashes.map(|(name, hash)| (name.to_owned(), vec![hash])).into());

    assert_eq!(Config::parse("{}").unwrap(), Config::default());
    assert_eq!(Config::parse(TEMPLATE).unwrap(), Config::default());
    for wrong in ["{ nope", "", "{ /*", "{} /"] {
        assert!(Config::parse(wrong).is_err(), "{wrong}");
    }
}

#[test]
fn a_pack_without_pack_json_is_an_old_one() {
    let user = User::new();
    let pack = user.load(|_| {});
    assert!(user.pack_folder().is_dir(), "for the user to put something into");
    assert_eq!((pack.uses_new_hash(), pack.skip_mipmaps(), pack.material(1).is_none()), (false, true, true));
    let pack = user.load(|settings| settings.custom_textures = false);
    assert_eq!((pack.uses_new_hash(), pack.skip_mipmaps()), (true, false));
}

#[test]
fn pictures_of_all_kinds() {
    let user = User::new();
    let (block, astc) = ([5; 16], [6; 32]);
    user.put("pack.json", r#"{"options": {}, "textures": {"EE": "x/mapped.png", "EF": ["mapped.png"]}}"#);
    user.put("UI/tex1_8x8_00000000000000AA_13_mip0.png", png(2, 3));
    user.put("UI/deeper/mapped.png", png(4, 4));
    user.put("tex1_8x8_00000000000000BB_0.dds", dds(b"DXT5", 4, 4, &block));
    user.put("tex1_8x8_00000000000000BB_0.norm.dds", dds(b"DXT5", 4, 4, &[7; 16]));
    user.put("tex1_8x8_00000000000000CC_0.ktx", ktx(0x93B4, 12, 6, &astc));
    // These cannot be used.
    user.put("tex1_8x8_00000000000000D0_0.png", "no picture");
    user.put("tex1_8x8_00000000000000D1_0.norm.png", png(2, 2));
    user.put("tex1_8x8_00000000000000D2_0.png", png(2, 2));
    user.put("tex1_8x8_00000000000000D2_0.norm.png", png(2, 3));
    user.put("tex1_8x8_00000000000000D3_0.dds", dds(b"DXT5", 4, 4, &block));
    user.put("tex1_8x8_00000000000000D3_0.norm.dds", dds(b"ATI2", 4, 4, &block));
    user.put("tex1_8x8_00000000000000D4_0.png", png(2, 2));
    user.put("tex1_8x8_00000000000000D4_0.norm.png", "");
    let pack = user.load(|_| {});
    assert_eq!((pack.entries.len(), pack.file_count), (10, 14));

    let (picture, normal) = decoded(&pack, 0xAA).unwrap();
    assert_eq!((picture.width, picture.height, picture.format, normal), (2, 3, CustomFormat::Rgba8, None));
    let rows: Vec<u8> = (16..24).chain(8..16).chain(0..8).collect();
    assert_eq!(picture.levels, [rows], "the bottom row is first");
    assert_eq!(decoded(&pack, 0xEE), decoded(&pack, 0xEF));
    assert_eq!(decoded(&pack, 0xEE).unwrap().0.width, 4);

    let image = |width, height, format, level: &[u8]| CustomImage { width, height, format, levels: vec![level.into()] };
    let bc3 = |level| image(4, 4, CustomFormat::Bc3, level);
    assert_eq!(decoded(&pack, 0xBB).unwrap(), (bc3(&block), Some(bc3(&[7; 16]))));
    assert_eq!(decoded(&pack, 0xCC).unwrap(), (image(12, 6, CustomFormat::Astc6, &astc), None));
    for hash in 0xD0..=0xD4 {
        assert_eq!(decoded(&pack, hash), None, "{hash:x}");
    }

    user.put("pack.json", r#"{"options": {"flip_png_files": false}}"#);
    let upright = decoded(&user.load(|_| {}), 0xAA).unwrap().0;
    assert_eq!(upright.levels, [(0..24).collect::<Vec<u8>>()]);
}

/// A picture as the first level of what the dump says must come back when the dump is used as a pack.
#[test]
fn a_dump_is_a_pack() {
    let user = User::new();
    let dumping = |settings: &mut Settings| (settings.dump_textures, settings.custom_textures) = (true, false);
    let pack = user.load(dumping);
    assert_eq!(std::fs::read_to_string(user.dump_folder().join("pack.json")).unwrap(), TEMPLATE);
    assert!(pack.uses_new_hash());

    let mut params = SurfaceParams {
        addr: PAddr(0x1800_0000),
        width: 16,
        height: 8,
        is_tiled: true,
        format: PixelFormat::Rgb565,
        ..Default::default()
    };
    params.update();
    let data: Vec<u8> = (0..params.size).map(|at| (at * 7) as u8).collect();
    let hash = city_hash64(&data);
    pack.dump(&params, 0, &data, hash);
    pack.dump(&SurfaceParams { width: 24, ..params.clone() }, 0, &data, 1);
    pack.workers().wait_idle();
    let name = format!("tex1_16x8_{hash:016X}_3_mip0.png");
    let mut names = files::list(&user.dump_folder()).unwrap();
    names.sort();
    assert_eq!(names, ["pack.json", &name]);

    // Neither in the same run nor in the next one is it written again.
    std::fs::write(user.dump_folder().join(&name), "mine").unwrap();
    pack.dump(&params, 0, &data, hash);
    user.load(dumping).dump(&params, 0, &data, hash);
    pack.workers().wait_idle();
    assert_eq!(std::fs::read(user.dump_folder().join(&name)).unwrap(), b"mine");
    std::fs::remove_file(user.dump_folder().join(&name)).unwrap();
    let again = user.load(dumping);
    again.dump(&params, 0, &data, hash);
    again.workers().wait_idle();

    for name in names {
        user.put(&name, std::fs::read(user.dump_folder().join(&name)).unwrap());
    }
    let mut pixels = vec![0; 16 * 8 * 4];
    codec::decode(&params, params.interval(), &data, &mut pixels, true);
    assert_eq!(decoded(&user.load(|_| {}), hash).unwrap().0.levels, [pixels]);

    // A pack without a file has the old hash, and what is dumped for it as well.
    std::fs::remove_file(user.pack_folder().join("pack.json")).unwrap();
    let pack = user.load(dumping);
    assert_eq!((pack.uses_new_hash(), pack.skip_mipmaps()), (false, false));
}

#[test]
fn workers_decode_and_the_queue_hands_out() {
    let user = User::new();
    for hash in 0..12 {
        user.put(&format!("tex1_8x8_{hash:X}_0.png"), if hash == 3 { b"broken".to_vec() } else { png(1, 1) });
    }
    let pack = user.load(|settings| settings.async_custom_loading = true);
    let mut queue = UploadQueue::default();
    for hash in 0..12u64 {
        let material = pack.material(hash).unwrap();
        pack.decode(&material);
        queue.push(material, hash);
    }
    let waiting = Material { hash: 99, colour_file: PathBuf::new(), normal_file: None, images: OnceLock::new() };
    queue.0.push_front((Arc::new(waiting), 99));
    pack.workers().wait_idle();
    let mut take = || queue.take_ready().into_iter().map(|(_, hash)| hash).collect::<Vec<_>>();
    assert_eq!(take(), [0, 1, 2, 4, 5, 6, 7, 8]);
    assert_eq!(take(), [9, 10, 11]);
    assert!(take().is_empty());
    assert_eq!(queue.0.len(), 1, "one still waits");

    assert!(pack.decode(&pack.material(0).unwrap()));
    assert!(!pack.decode(&pack.material(3).unwrap()));
}

#[test]
fn preloading_ends_with_the_memory_or_the_user() {
    let user = User::new();
    for hash in 0..5 {
        user.put(&format!("tex1_8x8_{hash:X}_0.png"), png(8, 8));
    }
    let run = |max_bytes, stop: bool| {
        let pack = user.load(|settings| settings.async_custom_loading = true);
        assert!(pack.decodes_async());
        let seen = Mutex::new(Vec::new());
        pack.preload_up_to(max_bytes, &AtomicBool::new(stop), &|stage, done, total, _| {
            assert_eq!((stage, total), (LoadStage::Preload, 5));
            seen.lock().push(done);
        });
        assert!(!pack.decodes_async(), "what is left is decoded at once");
        let decoded = pack.entries.values().filter(|entry| entry.material.is_decoded()).count();
        assert_eq!(seen.into_inner(), (0..decoded).collect::<Vec<_>>());
        decoded
    };
    assert_eq!((run(u64::MAX, false), run(u64::MAX, true)), (5, 0));
    // 256 bytes each, and it stops after the one that goes over.
    assert_eq!((run(0, false), run(256, false), run(511, false)), (1, 2, 2));
}

/// A picture for many textures is in memory once, and counts once.
#[test]
fn textures_with_the_same_files_share_them() {
    let user = User::new();
    user.put(
        "pack.json",
        r#"{"textures": {"1": "a.png", "2": "a.png", "3": "a.png", "4": "b.png", "5": "a.norm.png"}}"#,
    );
    for name in ["a.png", "b.png", "a.norm.png"] {
        user.put(name, png(8, 8));
    }
    let pack = user.load(|settings| settings.async_custom_loading = true);
    let material = |hash| pack.material(hash).unwrap();
    assert!(Arc::ptr_eq(&material(1), &material(2)) && Arc::ptr_eq(&material(1), &material(3)));
    assert!(!Arc::ptr_eq(&material(1), &material(4)) && !Arc::ptr_eq(&material(1), &material(5)));
    pack.decode(&material(3));
    pack.workers().wait_idle();
    assert!(material(1).is_decoded() && material(2).is_decoded() && !material(4).is_decoded());

    let pack = user.load(|_| {});
    // Two pictures of 256 bytes, whatever the order.
    pack.preload_up_to(256, &AtomicBool::new(false), &|_, _, _, _| {});
    assert!([1, 2, 3, 4].iter().all(|&hash| pack.material(hash).unwrap().is_decoded()));
}
