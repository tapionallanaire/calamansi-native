use super::*;
use crate::romfs_file;
use cal3ds_common::container::{Z3dsMetadata, compress_z3ds, create_tar};

pub(crate) const TITLE: u64 = 0x0004_0000_00AB_CD00;
/// A small one that is there anyway: `0.txt` to `16.txt` and `version.dat`.
pub(crate) const ROMFS: &[u8] = include_bytes!("../ncch_archive/bad_word_list.romfs");

pub(crate) struct Folder(pub PathBuf);
impl Folder {
    pub fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("cal3ds-ncch-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    pub fn put(&self, path: &str, data: &[u8]) -> PathBuf {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, data).unwrap();
        path
    }
    pub fn remove(&self, path: &str) {
        std::fs::remove_file(self.0.join(path)).unwrap();
    }
    pub fn dirs(&self) -> UserDirs {
        UserDirs::new(self.0.clone())
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn put(data: &mut [u8], at: usize, bytes: &[u8]) {
    data[at..at + bytes.len()].copy_from_slice(bytes);
}
fn put_words(data: &mut [u8], at: usize, words: &[u32]) {
    put(data, at, bytemuck::cast_slice(words));
}

/// Every field has a value of its own.
fn exheader(program_id: u64) -> Vec<u8> {
    let mut data = vec![0; EXHEADER_SIZE];
    put(&mut data, 0, b"Process\0");
    put(&mut data, 0x0D, &[2, 0x34, 0x12]);
    put_words(&mut data, 0x10, &[0x10_0000, 5, 0x4321, 0x4000, 0x10_5000, 2, 0x1FFF, 9, 0x10_7000, 3, 0x2ABC, 0x7777]);
    put(&mut data, 0x1C0, &0x8_0000u64.to_le_bytes());
    put(&mut data, 0x1C8, &program_id.to_le_bytes());
    put(&mut data, 0x200, &program_id.to_le_bytes());
    put_words(&mut data, 0x208, &[2]);
    put(&mut data, 0x20C, &[3, 7, 0x56, 0x31, 0xCF, 0x99]);
    put(&mut data, 0x230, &0x1234_5678_9ABCu64.to_le_bytes());
    put(&mut data, 0x248, &[1, 2, 3, 4, 5, 6, 7, 0]);
    put(&mut data, 0x250, b"APT:U\0\0\0longname");
    put(&mut data, 0x350, b"extra");
    data[0x36F] = 1;
    put_words(&mut data, 0x370 + 27 * 4, &[0xAABB_CCDD]);
    data
}

fn exefs(sections: &[(&str, &[u8])], header: usize) -> Vec<u8> {
    let mut data = vec![0; 0x200];
    for (i, (name, content)) in sections.iter().enumerate() {
        let at = data.len();
        put(&mut data, i * 16, name.as_bytes());
        put_words(&mut data, i * 16 + 8, &[(at - header) as u32, content.len() as u32]);
        data.extend(*content);
        data.resize(data.len().next_multiple_of(0x200), 0);
    }
    data
}

/// Extended header, logo region, ExeFS, RomFS.
pub(crate) fn image(program_id: u64, sections: &[(&str, &[u8])]) -> Vec<u8> {
    let mut data = vec![0; 0xC00];
    put(&mut data, 0x100, b"NCCH");
    put_words(&mut data, 0x104, &[1000]);
    put(&mut data, 0x110, b"01");
    put(&mut data, 0x118, &program_id.to_le_bytes());
    put(&mut data, 0x150, b"CTR-P-TEST");
    put_words(&mut data, 0x180, &[0x400]);
    // Executable data, a manual, without encryption.
    put(&mut data, 0x18D, &[0b1011, 1, 4]);
    put(&mut data, 0x200, &exheader(program_id));
    put(&mut data, 0xA00, b"logo region");
    put_words(&mut data, 0x198, &[5, 1]);
    let content = exefs(sections, 0x200);
    put_words(&mut data, 0x1A0, &[6, content.len() as u32 / 0x200]);
    data.extend(content);
    let at = data.len();
    put_words(&mut data, 0x1B0, &[at as u32 / 0x200, (0x1000 + ROMFS.len()).div_ceil(0x200) as u32]);
    data.resize(data.len() + 0x1000, 0xEE);
    data.extend(ROMFS);
    data.resize(data.len().next_multiple_of(0x200), 0);
    data
}
const SECTIONS: &[(&str, &[u8])] =
    &[(".code", b"the code"), ("icon", b"the icon"), ("banner", b"the banner"), ("logo", b"old")];

fn open(data: Vec<u8>) -> LoadResult<Ncch> {
    Ncch::from_file(Arc::new(data), PathBuf::new(), 0)
}
fn bytes(romfs: &dyn RomFs) -> Vec<u8> {
    let mut data = vec![0; romfs.size() as usize];
    assert_eq!(romfs.read(0, &mut data), data.len());
    data
}

#[test]
fn parts_of_a_title() {
    let ncch = open(image(TITLE, SECTIONS)).unwrap();
    assert_eq!((ncch.program_id(), ncch.is_ncsd, ncch.offset), (TITLE, false, 0));
    assert_eq!(&ncch.header.product_code[..10], b"CTR-P-TEST");
    let header = &ncch.header;
    assert!(header.is_data() && header.is_executable() && !header.is_encrypted());
    assert_eq!((header.content_type(), header.content_unit(), &header.maker_code), (2, 0x400, b"01"));
    assert_eq!(ncch.exefs_section(".code").unwrap(), b"the code");
    assert_eq!(ncch.exefs_section("icon").unwrap(), b"the icon");
    assert_eq!(ncch.exefs_section("banner").unwrap(), b"the banner");
    assert!(ncch.exefs_section("logo").unwrap().starts_with(b"logo region\0"));
    assert_eq!(ncch.exefs_section("ico"), Err(LoadError::NotUsed));
    let romfs = bytes(&*ncch.romfs(None).unwrap());
    assert_eq!((&romfs[..ROMFS.len()], romfs.len() % 0x200), (ROMFS, 0));
    assert!(ncch.has_exefs() && ncch.has_romfs() && !ncch.is_compressed_file() && !ncch.is_bundle());

    // Without a region of its own the logo is in the ExeFS.
    let mut data = image(TITLE, SECTIONS);
    put_words(&mut data, 0x198, &[0, 1]);
    assert_eq!(open(data).unwrap().exefs_section("logo").unwrap(), b"old");

    // A name may fill its field. The offset behind it is not part of it.
    let data = image(TITLE, &[("eightchr", b"8")]);
    assert_eq!(open(data).unwrap().exefs_section("eightchr").unwrap(), b"8");
}

#[test]
fn extended_header() {
    let header = parse_exheader(&exheader(TITLE)).unwrap();
    assert_eq!(header.raw, exheader(TITLE));
    assert_eq!((header.name.as_str(), header.compressed_code, header.sd_application), ("Process", false, true));
    assert_eq!(header.remaster_version, 0x1234);
    assert_eq!((header.text, header.stack_size), ([0x10_0000, 5, 0x4321], 0x4000));
    assert_eq!((header.rodata, header.data), ([0x10_5000, 2, 0x1FFF], [0x10_7000, 3, 0x2ABC]));
    assert_eq!((header.bss_size, header.save_data_size), (0x7777, 0x8_0000));
    assert_eq!((header.jump_id, header.program_id, header.core_version), (TITLE, TITLE, 2));
    assert_eq!((header.new_3ds_flags, header.new_3ds_mode), (3, 7));
    assert_eq!((header.ideal_processor, header.system_mode, header.priority), (2, 5, 0x31));
    assert_eq!((header.core1_max_cpu, header.core1_multi), (0x4F, true));
    assert_eq!((header.ext_save_data_id, header.access_info), (0x1234_5678_9ABC, [1, 2, 3, 4, 5, 6, 7]));
    assert_eq!(header.services, ["APT:U", "longname", "extra"]);
    assert_eq!((header.resource_limit_category, header.kernel_caps[27]), (1, 0xAABB_CCDD));
    assert_eq!(parse_exheader(&[0; EXHEADER_SIZE - 1]), Err(LoadError::InvalidFormat));
}

#[test]
fn extra_save_data() {
    let id = |low: u64, high: u64, attributes: u8| {
        let mut data = image(TITLE, SECTIONS);
        put(&mut data, 0x200 + 0x230, &low.to_le_bytes());
        put(&mut data, 0x200 + 0x240, &high.to_le_bytes());
        data[0x200 + 0x24F] = attributes;
        open(data).unwrap().ext_data_id()
    };
    assert_eq!(id(0x1234_5678_9ABC, 9, 1), Ok(0x1234_5678_9ABC));
    assert_eq!(id(0, 0, 0), Ok(0));
    assert_eq!(id(5, 0xA_BCDE << 40 | 1 << 20 | 2, 2), Ok(0xA_BCDE));
    assert_eq!(id(5, 0xF << 60 | 1 << 20 | 2, 2), Ok(1));
    assert_eq!(id(7 << 20 | 5, 0, 3), Ok(7));
    assert_eq!(id(0, 0, 2), Err(LoadError::NotUsed));
}

#[test]
fn game_card() {
    let (first, second) = (image(TITLE, SECTIONS), image(TITLE + 1, SECTIONS));
    let mut card = vec![0; 0x4000];
    put(&mut card, 0x100, b"NCSD");
    put_words(&mut card, 0x120, &[0x20, first.len() as u32 / 0x200]);
    put_words(&mut card, 0x128, &[0x20 + first.len() as u32 / 0x200, second.len() as u32 / 0x200]);
    // A card in a card, and one that ends behind the file.
    put_words(&mut card, 0x130, &[0, 0x20, 0x20, 0x10_0000]);
    card.extend(&first);
    card.extend(second);
    let open = |partition| Ncch::from_file(Arc::new(card.clone()), PathBuf::new(), partition);
    let main = open(0).unwrap();
    assert_eq!((main.program_id(), main.offset, main.is_ncsd), (TITLE, 0x4000, true));
    assert_eq!(main.exefs_section(".code").unwrap(), b"the code");
    assert_eq!(&bytes(&*main.romfs(None).unwrap())[..ROMFS.len()], ROMFS);
    let manual = open(1).unwrap();
    assert_eq!((manual.program_id(), manual.offset), (TITLE + 1, 0x4000 + first.len() as u64));
    assert_eq!(open(2).err(), Some(LoadError::InvalidFormat));
    for partition in [3, 4, 8, u32::MAX] {
        assert_eq!(open(partition).err(), Some(LoadError::Error), "{partition}");
    }
    // Any number will do for a file with one partition.
    assert!(Ncch::from_file(Arc::new(first), PathBuf::new(), 9).is_ok());
}

#[test]
fn what_does_not_open() {
    let mut data = image(TITLE, SECTIONS);
    data[0x18F] = 0;
    assert_eq!(open(data.clone()).err(), Some(LoadError::Encrypted));
    // Its header can be read all the same.
    let partition = Partition::open(Arc::new(data), 0).unwrap();
    assert_eq!((partition.header.program_id(), partition.header.is_encrypted()), (TITLE, true));

    assert_eq!(open(vec![0; 0x1000]).err(), Some(LoadError::Error));
    assert_eq!(open(Vec::new()).err(), Some(LoadError::Error));
    assert_eq!(Ncch::open(Path::new("/no/such/file.cxi"), 0).err(), Some(LoadError::Error));

    // DLC has no extended header. A title with neither ExeFS nor RomFS is none.
    let mut data = image(TITLE, SECTIONS);
    put_words(&mut data, 0x180, &[0]);
    let dlc = open(data.clone()).unwrap();
    assert!(dlc.exheader.is_none() && dlc.ext_data_id() == Err(LoadError::NotUsed));
    put_words(&mut data, 0x1A4, &[0]);
    let dlc = open(data.clone()).unwrap();
    assert_eq!(dlc.exefs_section("icon"), Err(LoadError::NotUsed));
    assert_eq!(dlc.exefs_section("other"), Err(LoadError::Error));
    put_words(&mut data, 0x1B0, &[0]);
    assert_eq!(open(data).err(), Some(LoadError::Error));

    // The RomFS is only looked for when it is wanted.
    let mut data = image(TITLE, SECTIONS);
    put_words(&mut data, 0x1B4, &[0x10_0000]);
    let ncch = open(data.clone()).unwrap();
    assert_eq!(ncch.romfs(None).err(), Some(LoadError::Error));
    put_words(&mut data, 0x1B4, &[1]);
    assert_eq!(open(data.clone()).unwrap().romfs(None).err(), Some(LoadError::Error));
    put_words(&mut data, 0x1B4, &[0]);
    assert_eq!(open(data).unwrap().romfs(None).err(), Some(LoadError::NotUsed));
}

/// Offsets count bytes, and the code is in three parts.
#[test]
fn prototype() {
    let parts: &[(&str, &[u8])] = &[(".text", b"text"), (".ro", &[1; 0x10]), (".rw", &[2; 0x11]), ("icon", b"i")];
    let mut data = image(TITLE, &[]);
    data.truncate(0xC00);
    let content = exefs(parts, 0);
    put_words(&mut data, 0x180, &[0]);
    put_words(&mut data, 0x198, &[0xA00, 11, 0xC00, content.len() as u32]);
    put_words(&mut data, 0x1A0, &[0xC00, content.len() as u32]);
    data.extend(content);
    let at = data.len();
    put_words(&mut data, 0x1B0, &[at as u32, 0x1000 + ROMFS.len() as u32]);
    data.resize(data.len() + 0x1000, 0);
    data.extend(ROMFS);
    let size = data.len() as u32;
    put_words(&mut data, 0x104, &[size]);

    let ncch = open(data).unwrap();
    let exheader = ncch.exheader.as_ref().unwrap();
    assert_eq!((exheader.priority, exheader.resource_limit_category), (0x30, 0));
    assert_eq!((exheader.raw[0x20F], exheader.raw[0x36F]), (0x30, 0));
    // Sizes are rounded up to 16.
    let code = [b"text".as_slice(), &[0; 12], &[1; 0x10], &[2; 0x11], &[0; 15]].concat();
    assert_eq!(ncch.exefs_section(".code").unwrap(), code);
    assert_eq!(ncch.exefs_section("logo").unwrap(), b"logo region");
    assert_eq!(bytes(&*ncch.romfs(None).unwrap()), ROMFS);
}

#[test]
fn files_around_a_title() {
    let folder = Folder::new("around");
    let title = image(TITLE, SECTIONS);
    let plain = folder.put("title.cxi", &title);
    let compressed = folder.0.join("title.zcxi");
    compress_z3ds(&title, &compressed, *b"NCCH", &mut |_, _| true).unwrap();
    let ncch = Ncch::open(&compressed, 0).unwrap();
    assert!(ncch.is_compressed_file() && !ncch.is_bundle());
    assert_eq!(ncch.exefs_section(".code").unwrap(), b"the code");

    let other = folder.put("readme.txt", b"text");
    for (title, is_compressed) in [(&plain, false), (&compressed, true)] {
        let bundle = folder.0.join("bundle");
        let name = title.file_name().unwrap().to_str().unwrap().to_owned();
        let files = [(other.clone(), "readme.txt".to_owned()), (title.clone(), name)];
        create_tar(&bundle, &files, Z3dsMetadata::default(), &mut |_, _| true).unwrap();
        let ncch = Ncch::open(&bundle, 0).unwrap();
        assert_eq!((ncch.is_bundle(), ncch.is_compressed_file()), (true, is_compressed));
        assert_eq!(ncch.exefs_section("icon").unwrap(), b"the icon");
    }
    let bundle = folder.0.join("without");
    create_tar(&bundle, &[(other, "readme.txt".to_owned())], Z3dsMetadata::default(), &mut |_, _| true).unwrap();
    assert_eq!(Ncch::open(&bundle, 0).err(), Some(LoadError::Error));
}

#[test]
fn files_beside_a_title() {
    let folder = Folder::new("beside");
    let path = folder.put("title.cxi", &image(TITLE, SECTIONS));
    let open = || Ncch::open(&path, 0).unwrap();

    // Too short, so not in use.
    folder.put("title.cxi.exheader", &[0; 0x7FF]);
    folder.put("title.cxi.exefs", &[0; 0x1FF]);
    let ncch = open();
    assert!(!ncch.exheader_overridden && ncch.exheader.unwrap().name == "Process");
    let mut header = exheader(TITLE + 5);
    header[0] = b'p';
    folder.put("title.cxi.exheader", &header);
    folder.put("title.cxi.exefs", &exefs(&[("icon", b"other icon")], 0x200));
    let ncch = open();
    assert!(ncch.exheader_overridden && ncch.exheader.as_ref().unwrap().name == "process");
    assert_eq!(ncch.exefs_section("icon").unwrap(), b"other icon");
    assert_eq!(ncch.exefs_section(".code"), Err(LoadError::NotUsed));

    folder.put("title.cxi.exefsdir/code.bin", b"code from a file");
    folder.put("title.cxi.exefsdir/logo.bcma.lz", b"logo from a file");
    assert_eq!(open().exefs_section(".code").unwrap(), b"code from a file");
    assert_eq!(open().exefs_section("logo").unwrap(), b"logo from a file");
    folder.put("title.cxi.romfs", b"whole image");
    assert_eq!(bytes(&*open().romfs(None).unwrap()), b"whole image");

    // Such a file alone makes up for all that is missing.
    let mut empty = image(TITLE, SECTIONS);
    put_words(&mut empty, 0x1A4, &[0]);
    put_words(&mut empty, 0x1B0, &[0]);
    folder.put("title.cxi", &empty);
    for name in ["exheader", "exefs"] {
        folder.remove(&format!("title.cxi.{name}"));
    }
    assert!(!open().has_romfs() && open().romfs(None).is_ok());
}

/// `at` is one byte, three times.
fn ips(at: u8, value: u8) -> Vec<u8> {
    [b"PATCH".as_slice(), &[0, 0, at, 0, 0, 0, 3, value], b"EOF"].concat()
}
/// Turns 16 times 0 into 16 times 7.
fn bps() -> Vec<u8> {
    let crc = |data: &[u8]| {
        !data.iter().fold(!0u32, |crc, &byte| {
            (0..8).fold(crc ^ u32::from(byte), |crc, _| if crc & 1 == 0 { crc >> 1 } else { crc >> 1 ^ 0xEDB8_8320 })
        })
    };
    // 16 bytes from the patch.
    let mut patch = [b"BPS1".as_slice(), &[0x90, 0x90, 0x80, 0xBD], &[7; 16]].concat();
    patch.extend(crc(&[0; 16]).to_le_bytes());
    patch.extend(crc(&[7; 16]).to_le_bytes());
    patch.extend(crc(&patch).to_le_bytes());
    patch
}

#[test]
fn mods_of_a_title() {
    let folder = Folder::new("mods");
    let dirs = folder.dirs();
    let mods = format!("load/mods/{TITLE:016X}");
    let put = |path: &str, data: &[u8]| folder.put(&format!("{mods}/{path}"), data);
    let path = folder.put("title.cxi", &image(TITLE, SECTIONS));
    // An update has a number of its own, but the mods of its title.
    let update = image(TITLE | 0xE_0000_0000, SECTIONS);
    let external = "b++../mods+a/x+a\\x+a+missing";

    put("romfs/0.txt", b"loose");
    put("romfs/1.txt", b"loose");
    put("external/b/romfs/1.txt", b"b");
    put("external/b/romfs/2.txt", b"b");
    put("external/a/romfs/2.txt", b"a");
    put("external/off/romfs/2.txt", b"off");
    put("icon.bin", b"loose icon");
    put("external/a/icon.bin", b"icon of a");
    put("exefs/banner.bnr", b"loose banner");
    put("banner.bnr", b"not this");
    put("external/b/exheader.bin", &[0; 0x700]);
    let mut header = exheader(TITLE);
    put("exheader.bin", &header);
    header[0] = b'A';
    put("external/a/exheader.bin", &header);

    for mut ncch in [Ncch::open(&path, 0).unwrap(), Ncch::from_file(Arc::new(update), path.clone(), 0).unwrap()] {
        let mods = ncch.find_mods(&dirs, external);
        assert_eq!(ncch.exheader.as_ref().unwrap().name, "Arocess");
        assert!(ncch.exheader_overridden);
        let romfs = bytes(&*ncch.romfs(Some(&mods)).unwrap());
        for (name, content) in [("0.txt", "loose"), ("1.txt", "b"), ("2.txt", "a")] {
            assert_eq!(romfs_file::find(&romfs, &[name]), Some(content.as_bytes()), "{name}");
        }
        assert_eq!(romfs_file::find(&romfs, &["3.txt"]), romfs_file::find(ROMFS, &["3.txt"]));
        assert_eq!(ncch.exefs_section_with("icon", Some(&mods)).unwrap(), b"icon of a");
        assert_eq!(ncch.exefs_section_with("banner", Some(&mods)).unwrap(), b"loose banner");
        assert_eq!(ncch.exefs_section_with(".code", Some(&mods)).unwrap(), b"the code");
        assert_eq!(ncch.exefs_section("icon").unwrap(), b"the icon");

        // Without the files of mods.
        let out = folder.0.join("dump");
        ncch.dump_romfs(&out, Some(&mods)).unwrap();
        assert_eq!(Some(std::fs::read(out.join("0.txt")).unwrap().as_slice()), romfs_file::find(ROMFS, &["0.txt"]));
    }
    // A whole image, and nothing over it.
    put("romfs.bin", b"only managed mods can have one");
    put("external/a/romfs.bin", ROMFS);
    let mut ncch = Ncch::open(&path, 0).unwrap();
    let mods = ncch.find_mods(&dirs, external);
    assert_eq!(bytes(&*ncch.romfs(Some(&mods)).unwrap()), ROMFS);
    assert_eq!(ModSources::for_title(&dirs, TITLE, "").romfs_images, [] as [PathBuf; 0]);
}

#[test]
fn code_patches() {
    let folder = Folder::new("patches");
    let dirs = folder.dirs();
    let mods = format!("load/mods/{TITLE:016X}");
    let put = |path: &str, data: &[u8]| folder.put(&format!("{mods}/{path}"), data);
    let path = folder.put("title.cxi", &image(TITLE, SECTIONS));
    let patch = |external: &str| {
        let ncch = Ncch::open(&path, 0).unwrap();
        let mut code = vec![0; 16];
        let info = ncch.patch_code(&mut code, &ModSources::for_title(&dirs, TITLE, external))?;
        Ok((code, info))
    };
    let names = |external: &str| patch(external).unwrap().1.names;

    assert_eq!(patch(""), Ok((vec![0; 16], CodePatchInfo::default())));
    // One loose patch only: the first of these places that has one.
    folder.put("title.cxi.exefsdir/code.bps", &bps());
    assert_eq!(names(""), ["exefsdir"]);
    assert_eq!(patch("").unwrap().0, [7; 16]);
    folder.put(&format!("user/sdmc/luma/titles/{TITLE:016X}/code.ips"), &ips(8, 9));
    assert_eq!(names(""), ["luma"]);
    put("code.bps", &bps());
    assert_eq!(names(""), ["load/mods"]);
    put("exefs/code.ips", &ips(12, 1));
    let (code, info) = patch("").unwrap();
    assert_eq!(code, [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 0]);
    assert_eq!((info.applied, info.used_bps, info.ips_ranges), (true, false, vec![(12, 3)]));

    // Managed mods come first, each with one patch.
    put("external/a/code.ips", &ips(0, 2));
    put("external/a/code.bps", b"not looked at");
    put("external/b/exefs/code.ips", &ips(2, 3));
    put("external/c/code.ips", &ips(3, 4));
    put("external/d/code.bps", &bps());
    let (code, info) = patch("a+b+c+d").unwrap();
    assert_eq!(code, [2, 2, 2, 4, 4, 4, 0, 0, 0, 0, 0, 0, 1, 1, 1, 0]);
    assert_eq!(
        (info.names, info.ips_ranges),
        (vec!["a".into(), "c".into(), "load/mods".into()], vec![(0, 3), (3, 3), (12, 3)])
    );
    assert_eq!(
        info.notices,
        [
            "External mod b was skipped because it patches the same code as another mod.",
            "External mod d was skipped because another code patch is already active.",
        ]
    );
    // An IPS patch goes over a BPS patch.
    let (code, info) = patch("d+a").unwrap();
    assert_eq!(code, [2, 2, 2, 7, 7, 7, 7, 7, 7, 7, 7, 7, 1, 1, 1, 7]);
    assert!(info.used_bps && info.notices.is_empty());

    // Damaged, past the end of the code, or for another version.
    put("external/a/code.ips", b"");
    assert_eq!(patch("a"), Err(LoadError::Patches));
    put("external/a/code.ips", &ips(14, 1));
    assert_eq!(patch("a"), Err(LoadError::Patches));
    let mut other = vec![1; 16];
    let ncch = Ncch::open(&path, 0).unwrap();
    let mods = ModSources::for_title(&dirs, TITLE, "d");
    assert_eq!(ncch.patch_code(&mut other, &mods), Err(LoadError::PatchesInvalidTitle));
    assert_eq!(other, [1; 16]);
}

#[test]
fn where_patches_of_luma_are() {
    let folder = Folder::new("luma");
    for (title, path) in [
        (0x0004_0130_0000_1000, "user/sdmc/luma/sysmodules/0004013000001000.ips"),
        // By its bits: this is no system module, but the C++ takes it for one.
        (0x0004_01B0_0000_1000, "user/sdmc/luma/sysmodules/000401B000001000.ips"),
        (0x0004_0010_0000_1000, "user/sdmc/luma/titles/0004001000001000/code.ips"),
        // Not under the number of the title, unlike the mods.
        (0x0004_000E_0000_1000, "user/sdmc/luma/titles/0004000E00001000/code.ips"),
    ] {
        assert_eq!(ModSources::for_title(&folder.dirs(), title, "").loose_code, None);
        let path = folder.put(path, b"");
        assert_eq!(ModSources::for_title(&folder.dirs(), title, "").loose_code, Some(("luma".into(), path)));
    }
    assert_eq!(mod_id(0x0004_000E_0000_1000), 0x0004_0000_0000_1000);
    assert_eq!(mod_id(0x0004_008C_0000_1000), 0x0004_008C_0000_1000);
}

#[test]
fn eshop_titles_are_not_dumped() {
    struct Installed(Vec<u8>);
    impl RandomRead for Installed {
        fn len(&self) -> u64 {
            RandomRead::len(&self.0)
        }
        fn read_at(&self, offset: u64, out: &mut [u8]) -> std::io::Result<usize> {
            self.0.read_at(offset, out)
        }
        fn layers(&self) -> Vec<FileLayer> {
            vec![FileLayer::Crypto, FileLayer::Host]
        }
    }
    let ncch = Ncch::from_file(Arc::new(Installed(image(TITLE, SECTIONS))), PathBuf::new(), 0).unwrap();
    assert!(ncch.romfs(None).is_ok());
    let to = std::env::temp_dir().join("cal3ds-ncch-never");
    assert_eq!(ncch.dump_romfs(&to, None), Err(LoadError::Encrypted));
    assert!(!to.exists());
}

#[test]
fn compressed_code() {
    // Two bytes as they are, "cba" backwards, then 5 more bytes from what is 3 behind.
    let data = [b"XY".as_slice(), &[0, 0x20], b"abc", &[0b0001_0000]].concat();
    let footer = |data: &[u8], grows: u32| {
        let mut data = data.to_vec();
        let bottom = data.len() as u32 - 2 + 8;
        data.extend((8 << 24 | bottom).to_le_bytes());
        data.extend(grows.to_le_bytes());
        data
    };
    let packed = footer(&data, 0);
    assert_eq!(packed.len(), 16);
    let code = decompress_code(&packed).unwrap();
    // 16 bytes: three literals and a run of five at the end; between them is what was there.
    assert_eq!(&code[8..], b"bcabcabc");
    assert_eq!(&code[..8], &packed[..8]);

    // Through the container, which reads the flag of the extended header.
    let mut title = image(TITLE, &[(".code", &packed)]);
    assert_eq!(open(title.clone()).unwrap().exefs_section(".code").unwrap(), packed);
    title[0x200 + 0x0D] |= 1;
    assert_eq!(open(title.clone()).unwrap().exefs_section(".code").unwrap(), code);

    assert_eq!(decompress_code(&packed[..7]), Err(LoadError::InvalidFormat));
    assert_eq!(decompress_code(&footer(&data, u32::MAX - 100)), Err(LoadError::InvalidFormat));
    title[0xC00 + 0x200 + 8] = 0xFF;
    assert_eq!(open(title).unwrap().exefs_section(".code"), Err(LoadError::InvalidFormat));
}

/// The sum was made with `LZSS_Decompress` of the C++ (compiled out of `ncch_container.cpp`) and the same 20,000 inputs.
#[test]
fn compressed_code_as_the_cpp() {
    let mut state = 1u64;
    let mut random = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    let mut add = |byte: u8| hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3);
    let (mut good, mut total) = (0, 0);
    for case in 0..20_000 {
        let len = 8 + random() as usize % 122;
        let mask = if case & 1 == 1 { 0xFF } else { 0x11 };
        let mut data: Vec<u8> = (0..len).map(|_| (random() >> 20) as u8 & mask).collect();
        let (top, bottom) = (random() % 16, random() % (len as u64 + 2));
        let grows = random() % (len as u64 * 4);
        put_words(&mut data, len - 8, &[(top << 24 | bottom) as u32, grows as u32]);
        let result = decompress_code(&data);
        add(result.is_ok().into());
        if let Ok(code) = result {
            good += 1;
            total += code.len();
            code.into_iter().for_each(&mut add);
        }
    }
    assert_eq!((hash, good, total), (0x46D2_64B1_FFA5_0A54, 6709, 996_146));
}

/// Nothing a file can say makes the reader panic.
#[test]
fn damaged_titles() {
    let image = image(TITLE, SECTIONS);
    let mut state = 1u64;
    for _ in 0..3000 {
        let mut bad = image.clone();
        for _ in 0..3 {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            // Headers of the NCCH and the ExeFS, and now and then the rest.
            let at = (state >> 33) as usize;
            let at = match state >> 62 {
                0 => 0x100 + at % 0x100,
                1 => 0xC00 + at % 0x80,
                2 => 0x200 + at % 0x400,
                _ => at % bad.len(),
            };
            bad[at] = (state >> 24) as u8;
        }
        if let Ok(ncch) = open(bad) {
            for name in [".code", "icon", "logo"] {
                let _ = ncch.exefs_section(name);
            }
            let _ = (ncch.ext_data_id(), ncch.romfs(None).map(|romfs| romfs.read(0, &mut [0; 0x40])));
        }
    }
    for len in (0..image.len()).step_by(37) {
        let _ = open(image[..len].to_vec());
    }
}
