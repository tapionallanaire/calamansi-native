// SPDX-License-Identifier: GPL-3.0-or-later
//! The mods of the app against the code that applies them. The cases of `src/tests/core/file_sys/bundled_mods.cpp` are in
//! `cal3ds_hle::bundled_mods::tests`, beside what they test.

use super::*;
use cal3ds_api::Settings;
use cal3ds_fs::ncch::ExHeader;
use cal3ds_fs::patch::apply_ips;
use cal3ds_hle::bundled_mods::BundledMods;

/// A folder that goes away again.
struct Temp(PathBuf);
impl Temp {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("cal3ds-core-mods-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn add(&self, id: &str, ini: &str, files: &[(&str, &[u8])]) {
        let folder = self.0.join("0004000000000100").join(id);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("mod.ini"), ini).unwrap();
        files.iter().for_each(|(name, data)| fs::write(folder.join(name), data).unwrap());
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn titles() -> BTreeSet<u64> {
    files::FILES.iter().map(|(name, _)| u64::from_str_radix(&name[..16], 16).unwrap()).collect()
}
fn ids(mods: &[BundledMod]) -> String {
    mods.iter().map(|m| &*m.id).collect::<Vec<_>>().join("+")
}

#[test]
fn the_table_has_every_file_of_the_folder() {
    fn walk(folder: &Path, files: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() { walk(&path, files) } else { files.push(path) }
        }
    }
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/bundled_mods/mods");
    let mut found = Vec::new();
    walk(&folder, &mut found);
    let name = |path: &PathBuf| path.strip_prefix(&folder).unwrap().to_str().unwrap().replace('\\', "/");
    let found: BTreeSet<String> = found.iter().map(name).collect();
    let table: Vec<String> = files::FILES.iter().map(|(name, _)| (*name).into()).collect();
    assert_eq!(table, found.into_iter().collect::<Vec<_>>());
}

#[test]
fn the_mods_are_unpacked_once_and_again_after_a_change() {
    let temp = Temp::new("unpack");
    let root = install(&temp.0);
    assert!(files::FILES.iter().all(|(name, data)| fs::read(root.join(name)).unwrap() == *data));

    let first: &[(&str, &[u8])] = &[("a/b", b"1"), ("a/c", b"")];
    let second: &[(&str, &[u8])] = &[("a/b", b"2")];
    unpack(&root, first).unwrap();
    assert!(!root.join(files::FILES[0].0).exists());
    fs::write(root.join("a/b"), "mine").unwrap();
    unpack(&root, first).unwrap();
    assert_eq!(fs::read(root.join("a/b")).unwrap(), b"mine");
    unpack(&root, second).unwrap();
    assert_eq!(fs::read(root.join("a/b")).unwrap(), b"2");
    assert!(!root.join("a/c").exists());
    // Stopped half way.
    fs::remove_file(root.join(".version")).unwrap();
    fs::remove_file(root.join("a/b")).unwrap();
    unpack(&root, second).unwrap();
    assert!(root.join("a/b").exists());
}

#[test]
fn what_there_is_for_a_title() {
    let temp = Temp::new("titles");
    let root = install(&temp.0);
    let of = |title| ids(&list(&root, title));
    assert_eq!(of(0x0004_0000_0003_3500), "freecam+fps60+fps120");
    // The update of a title.
    assert_eq!(of(0x0004_000E_0003_3500), "freecam+fps60+fps120");
    assert_eq!(of(0x0004_0000_0007_2000), "fps60+wide169+fps120");
    assert_eq!(of(0x0004_0000_0003_0600), "widefade+fps120");
    assert_eq!(of(0x0004_0000_0008_1E00), "fps30+fps60");
    assert_eq!(of(0x0004_0000_0F70_0200), "nolod");
    assert_eq!(of(0x0004_0000_0005_3F00), "wide169");
    assert_eq!(of(0x0004_0000_0009_6600), "");

    let mods = list(&root, 0x0004_0000_0012_5500);
    let fps120 = &mods[1];
    assert_eq!((fps120.fps, fps120.refresh_multiplier, fps120.addon, fps120.wide), (120, 2, false, false));
    assert_eq!((fps120.builds.len(), fps120.headers.len()), (2, 4));
    let files: BTreeSet<&str> = fps120.headers.values().map(|file| &**file).collect();
    assert_eq!(files.into_iter().collect::<Vec<_>>(), ["code.ips", "code_pr.ips", "code_rev0.ips"]);
    assert_eq!(titles().len(), 45);
    for title in titles() {
        for m in list(&root, title) {
            assert_ne!(m.kind, Kind::Other, "{title:016X} {}", m.id);
            assert_eq!(m.addon, matches!(m.kind, Kind::Wide | Kind::WideFade | Kind::FreeCamera | Kind::NoLod));
            assert_eq!(m.wide, matches!(m.kind, Kind::Wide | Kind::WideFade));
            assert_eq!(m.refresh_multiplier, if m.fps == 120 { 2 } else { 1 });
            assert!(!m.builds.is_empty() && !m.headers.is_empty() && !m.description.is_empty());
            for file in m.headers.values().filter(|_| m.patch(CODE_PATCH).is_some()) {
                assert!(!ips_ranges(&m.patch(file).unwrap()).is_empty(), "{title:016X} {} {file}", m.id);
            }
        }
    }
}

/// The `mod.ini` made for `CODE` in place of `version`, and the patch it then uses. The titles are not at hand, so their
/// hashes cannot come out of the code that matches.
fn made_for_the_test(ini: &str, version: &str) -> (String, String) {
    let is_hash_line = |line: &&str| {
        ["exheader =", "variant =", "code_hash =", "code_variant ="].iter().any(|key| line.starts_with(key))
    };
    let line = ini.lines().filter(is_hash_line).find(|line| line.contains(version)).unwrap();
    let mut words = line.split_whitespace().skip(3);
    let (file, bss) = (words.next().unwrap_or(CODE_PATCH), words.next().unwrap_or_default());
    let rest: Vec<&str> = ini.lines().filter(|line| !is_hash_line(line)).collect();
    let own = format!("code_variant = {:x} {file} {bss}", Sha256::digest(CODE));
    (format!("{}\n{own}\n", rest.join("\n")), file.into())
}
const CODE: &[u8] = b"code";

/// Every mod with and without the add-ons beside it, for every version of its title, as the loader starts it.
#[test]
fn every_allowed_choice_starts() {
    let temp = Temp::new("choices");
    let root = install(&temp.0);
    let mut choices = 0;
    for title in titles() {
        let mods = list(&root, title);
        let original: Vec<String> =
            mods.iter().map(|m| fs::read_to_string(m.folder.join("mod.ini")).unwrap()).collect();
        let versions: BTreeSet<Hash> =
            mods.iter().flat_map(|m| m.builds.iter().chain(m.headers.keys())).copied().collect();
        for version in versions {
            let version: String = version.iter().map(|byte| format!("{byte:02x}")).collect();
            // By id: the patch, and how many `state` lines there are.
            let mut made = BTreeMap::new();
            for (m, ini) in mods.iter().zip(&original) {
                let (ini, file) = made_for_the_test(ini, &version);
                fs::write(m.folder.join("mod.ini"), &ini).unwrap();
                let lines = ini.lines().filter(|line| line.starts_with("state =")).count();
                made.insert(&*m.id, (m.patch(&file).unwrap_or_default(), lines));
            }
            for frame_rate in mods.iter().filter(|m| !m.addon).map(Some).chain([None]) {
                for with_addons in [false, true] {
                    let addons = mods.iter().filter(|m| m.addon && with_addons);
                    let choice: Vec<_> = frame_rate.into_iter().chain(addons).cloned().collect();
                    if choice.is_empty() {
                        continue;
                    }
                    choices += 1;
                    let fps_mod = ids(&choice);
                    let context = format!("{title:016X} {fps_mod} {version}");
                    assert_eq!(conflicts(&choice), [], "{context}");

                    let settings = Settings { fps_mod, wide_top_screen: with_addons, ..Settings::default() };
                    let mut bundled = BundledMods::new(root.clone());
                    let exheader = ExHeader { raw: vec![0; 0x800], ..ExHeader::default() };
                    let used = bundled.begin(&settings, title, &exheader, CODE);
                    assert_eq!(bundled.take_notice(), None, "{context}");
                    assert_eq!(used.name, choice.iter().map(|m| &*m.name).collect::<Vec<_>>().join(" + "));
                    let refresh = choice.iter().map(|m| m.refresh_multiplier).max().unwrap();
                    assert_eq!(bundled.refresh_multiplier(), refresh, "{context}");

                    // Together they write what they write one after the other.
                    let patches: Vec<&[u8]> =
                        choice.iter().map(|m| &*made[&*m.id].0).filter(|p| !p.is_empty()).collect();
                    let ranges = patches.iter().flat_map(|ips| ips_ranges(ips));
                    let size = ranges.map(|(at, len)| at + len).max().unwrap_or(0) as usize;
                    let (mut one_by_one, mut together) = (vec![0; size], vec![0; size]);
                    patches.iter().for_each(|ips| assert!(apply_ips(ips, &mut one_by_one).is_some()));
                    assert_eq!(used.ips.is_empty(), patches.is_empty(), "{context}");
                    assert!(used.ips.is_empty() || apply_ips(&used.ips, &mut together).is_some());
                    assert!(one_by_one == together, "{context}");

                    // A state without mods needs the value of every `state` line, so each was understood. One with the
                    // same mods needs only those that are set whatever it holds.
                    let changes = bundled.state_value_changes(&[]);
                    let lines: usize = choice.iter().map(|m| made[&*m.id].1).sum();
                    assert_eq!(changes.iter().filter(|change| change.put_in).count(), lines, "{context}");
                    assert!(bundled.state_value_changes(&together).iter().all(|change| change.absolute), "{context}");
                }
            }
        }
    }
    assert!(choices > 100, "{choices}");
}

#[test]
fn a_mod_ini_as_the_app_reads_it() {
    let temp = Temp::new("ini");
    let (a, b) = ("aB".repeat(32), "cd".repeat(32));
    temp.add(
        "odd",
        &format!(
            "[mod]\r\nname = A = B ; not C\nfps = fast\nrefresh = 9\n#addon = 1\naddon = yes\nwide = 0\n\
             exheader = {a}\nvariant = {b} -\nvariant = {a}\nvariant = short x.ips\ncode_variant = {b} b.ips 1\n\
             code_hash = {a}\nno pair\n"
        ),
        &[("code.ips", b"x")],
    );
    temp.add("bare", &format!("variant = {a} own.ips\nexheader = {a}\nfps = 30"), &[]);
    fs::create_dir_all(temp.0.join("0004000000000100/empty")).unwrap();
    let mods = list(&temp.0, 0x0004_0000_0000_0100);
    assert_eq!(ids(&mods), "bare+odd");
    let (bare, odd) = (&mods[0], &mods[1]);
    assert_eq!((&*bare.name, bare.fps, bare.refresh_multiplier, bare.addon), ("bare", 30, 1, false));
    assert_eq!(bare.headers, BTreeMap::from([([0xAB; 32], "own.ips".into())]));
    assert_eq!(bare.patch("own.ips"), None);
    assert_eq!((&*odd.name, odd.fps, odd.refresh_multiplier, odd.addon, odd.wide), ("A = B", 60, 2, true, false));
    assert_eq!(odd.headers, BTreeMap::from([([0xAB; 32], "code.ips".into()), ([0xCD; 32], String::new())]));
    assert_eq!(odd.builds, [[0xAB; 32], [0xCD; 32]]);
    assert_eq!((odd.patch(""), odd.patch("code.ips")), (None, Some(b"x".to_vec())));
    assert_eq!(ids(&chosen(&temp.0, 0x0004_0000_0000_0100, "odd++gone+../0004000000000100/odd+bare")), "odd+bare");
    assert_eq!(parse_hash(&"é".repeat(32)), None);
}

#[test]
fn mods_that_do_not_go_together() {
    let temp = Temp::new("conflicts");
    let ips = |at: u8| [b"PATCH\0\0", &[at, 0, 2, 1, 2][..], b"EOF"].concat();
    temp.add("fps60", "fps = 60", &[("code.ips", &ips(0))]);
    temp.add("fps120", "fps = 120", &[]);
    temp.add("freecam", "addon = 1", &[("code.ips", &ips(1))]);
    temp.add("nolod", "addon = 1", &[("code.ips", &ips(3))]);
    let of = |fps_mod| conflicts(&chosen(&temp.0, 0x0004_0000_0000_0100, fps_mod));
    assert_eq!(of("fps60+fps120"), [(Kind::Fps60, Kind::Fps120)]);
    assert_eq!(of("fps60+freecam+nolod"), [(Kind::Fps60, Kind::FreeCamera)]);
    assert_eq!(of("fps120+freecam+nolod"), []);
    assert_eq!(of("fps60+fps60"), []);
}

#[test]
fn the_companion_of_the_wide_screen_follows_the_setting_of_the_title() {
    let temp = Temp::new("wide");
    temp.add("fps60", "fps = 60", &[]);
    temp.add("fps120", "fps = 120", &[]);
    temp.add("nolod", "addon = 1", &[]);
    let without = list(&temp.0, 0x0004_0000_0000_0100);
    temp.add("wide169", "addon = 1\nwide = 1", &[]);
    temp.add("freecam", "addon = 1", &[]);
    let mods = list(&temp.0, 0x0004_0000_0000_0100);
    let sync = |fps_mod, wide| sync_wide_mods(&mods, fps_mod, wide);
    let some = |text: &str| Some(text.to_owned());
    assert_eq!(sync(None, Some(true)), some("wide169"));
    assert_eq!(sync(Some("nolod+fps60+freecam"), Some(true)), some("fps60+freecam+nolod+wide169"));
    assert_eq!(sync(Some("fps60+wide169"), None), some("fps60"));
    assert_eq!(sync(Some("fps120+wide169+fps60+gone"), Some(false)), some("fps120"));
    assert_eq!(sync(Some("wide169"), None), None);
    assert_eq!(sync(None, None), None);
    // Nothing to keep in step, so nothing changes.
    assert_eq!(sync_wide_mods(&without, Some("nolod+gone"), Some(true)), some("nolod+gone"));
    assert_eq!(sync_wide_mods(&without, None, Some(true)), None);
}

#[test]
fn which_screens_show_120_pictures() {
    assert!(screen_does_120_hz(&[60.0, 119.88]));
    assert!(!screen_does_120_hz(&[60.0, 90.0]));
    assert!(!screen_does_120_hz(&[]));
}
