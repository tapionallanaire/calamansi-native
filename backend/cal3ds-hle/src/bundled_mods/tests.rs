// SPDX-License-Identifier: GPL-3.0-or-later
//! The cases of `src/tests/core/file_sys/bundled_mods.cpp`, and what it does not look at.

use super::*;

const TITLE: u64 = 0x0004_0000_0005_3F00;
/// SHA-256 of 64 zeroes.
const ZERO64: &str = "f5a5fd42d16a20302798ef6ed309979b43003d2320d9f0e8ea9831a92759fb4b";
const CODE: [u8; 64] = [0; 64];

pub(crate) fn make_ips(records: &[(u32, &[u8])]) -> Vec<u8> {
    let mut ips = b"PATCH".to_vec();
    for (at, bytes) in records {
        ips.extend_from_slice(&at.to_be_bytes()[1..]);
        ips.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        ips.extend_from_slice(bytes);
    }
    ips.extend_from_slice(b"EOF");
    ips
}

/// A folder of mods that goes away again.
pub(crate) struct Mods(PathBuf);
impl Mods {
    pub fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("cal3ds-mods-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    pub fn add(&self, id: &str, ini: &str, files: &[(&str, &[u8])]) {
        let folder = self.0.join("0004000000053F00").join(id);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("mod.ini"), ini).unwrap();
        for (name, data) in files {
            std::fs::write(folder.join(name), data).unwrap();
        }
    }
    pub fn open(&self) -> BundledMods {
        BundledMods::new(self.0.clone())
    }
}
impl Drop for Mods {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn exheader() -> ExHeader {
    ExHeader { raw: vec![0; 0x800], ..ExHeader::default() }
}
fn begin(mods: &mut BundledMods, chosen: &str) -> Use {
    let settings = Settings { fps_mod: chosen.into(), ..Settings::default() };
    mods.begin(&settings, TITLE, &exheader(), &CODE)
}
fn ini(rest: &str) -> String {
    format!("[mod]\nname = 60 FPS\nfps = 60\nrefresh = 1\ncode_hash = {ZERO64}\n{rest}")
}
const PLACE: Place = Place { address: 0x003E_23E8, through_pointer: true, offset: 0x5C, size: 1 };

#[test]
fn records_that_overlap_are_recognised_in_a_state() {
    let folder = Mods::new("overlap");
    let ips = make_ips(&[(4, &[0x11, 0x22, 0x33, 0x44, 0x55, 0x66]), (6, &[0xAA, 0xBB])]);
    folder.add("fps60", &ini("state = [003E23E8]+5C 1 1 2\n"), &[("code.ips", &ips)]);
    let mut modded = CODE.to_vec();
    apply_ips(&ips, &mut modded).unwrap();
    assert_eq!(modded[4..10], [0x11, 0x22, 0xAA, 0xBB, 0x55, 0x66]);
    let change = |from, to, put_in| ValueChange {
        place: PLACE,
        when: vec![],
        from: vec![from],
        to,
        absolute: false,
        mod_name: "60 FPS".into(),
        put_in,
    };

    let mut mods = folder.open();
    assert!(!begin(&mut mods, "").active);
    assert_eq!(mods.state_value_changes(&modded), [change(1, 2, false)]);
    assert_eq!(mods.state_value_changes(&CODE), []);
    assert_eq!(mods.state_value_changes(&modded[..9]), []);

    assert!(begin(&mut mods, "fps60").active);
    assert_eq!(mods.state_value_changes(&modded), []);
    assert_eq!(mods.state_value_changes(&CODE), [change(2, 1, true)]);
    mods.cancel();
    assert_eq!(mods.state_value_changes(&modded), [change(1, 2, false)]);
}

#[test]
fn a_rule_with_a_condition_works_across_versions_of_a_mod() {
    let folder = Mods::new("condition");
    let ips = make_ips(&[(8, &[0xDE, 0xAD, 0xBE, 0xEF])]);
    let rule = "state = [003E23E8]+5C 1 1 2 when [003E23E8]+5C 1 !0\n";
    folder.add("fps60", &ini(rule), &[("code.ips", &ips)]);
    // Has the same rule, which counts once.
    folder.add("other", &ini(rule), &[]);
    let mut older = CODE.to_vec();
    older[8] = 0x42;
    let change = |to, name: &str, put_in| ValueChange {
        place: PLACE,
        when: vec![Condition { place: PLACE, value: 0, equal: false }],
        from: vec![],
        to,
        absolute: true,
        mod_name: name.into(),
        put_in,
    };
    let mut mods = folder.open();
    begin(&mut mods, "");
    assert_eq!(mods.state_value_changes(&older), [change(2, "no mod", false)]);
    begin(&mut mods, "fps60");
    assert_eq!(mods.state_value_changes(&CODE), [change(1, "60 FPS", true)]);
}

#[test]
fn a_mod_takes_over_the_value_of_another() {
    let folder = Mods::new("takeover");
    let (a, b) = (make_ips(&[(0, &[1])]), make_ips(&[(1, &[2])]));
    folder.add("a", &ini("state = 100 4 A 1\nstate = 200 2 B 1"), &[("code.ips", &a)]);
    folder.add("b", &ini("name = B\nstate = 100 4 C 1"), &[("code.ips", &b)]);
    let mut mods = folder.open();
    begin(&mut mods, "b");
    let mut state = CODE;
    state[0] = 1;
    let changes = mods.state_value_changes(&state);
    let short: Vec<_> = changes.iter().map(|c| (c.place.address, &*c.from, c.to, c.put_in)).collect();
    // Not the one at 0x100 back to the game's, because the new mod sets it.
    assert_eq!(short, [(0x200, &[0xB][..], 1, false), (0x100, &[0xA, 1], 0xC, true)]);
}

#[test]
fn mods_are_put_together() {
    let folder = Mods::new("together");
    // The second record writes one value five times.
    let first = [&make_ips(&[(4, &[1, 2])])[..11 + 1], &[0, 0, 0x20, 0, 0, 0, 5, 7], b"EOF", &[0, 0, 64]].concat();
    folder.add("fps120", &ini("name = 120 FPS ; fast\nrefresh = 9\nbss = 0x80"), &[("code.ips", &first)]);
    folder.add("cam", &ini("name = Camera\nbss = 0x100"), &[("code.ips", &make_ips(&[(6, &[3])]))]);
    folder.add("clash", &ini("name = Clash"), &[("code.ips", &make_ips(&[(0x24, &[3])]))]);
    folder.add("damaged", &ini("name = Damaged"), &[("code.ips", &make_ips(&[(0x30, &[3; 9])])[..14])]);
    folder.add("elsewhere", "name = Else\ncode_hash = 00\nexheader = 11", &[]);
    let mut mods = folder.open();
    let used = begin(&mut mods, "fps120++cam+fps120+clash+damaged+elsewhere+missing");
    assert!(used.active);
    assert_eq!((&*used.name, used.bss_size, mods.refresh_multiplier()), ("120 FPS + Camera", 0x100, 2));
    let mut code = CODE.to_vec();
    assert_eq!(apply_ips(&used.ips, &mut code).unwrap(), [(4, 2), (0x20, 5), (6, 1)]);
    assert_eq!((&code[4..8], &code[0x20..0x26]), (&[1, 2, 3, 0][..], &[7, 7, 7, 7, 7, 0][..]));
    assert_eq!(
        mods.take_notice().unwrap(),
        "Clash was not used: it changes the same code as 120 FPS + Camera. Damaged was not used: its patch is damaged. \
         Else was not used: it is for another version of this game (region, revision or update data)."
    );
    assert_eq!(mods.take_notice(), None);

    // The next boot starts anew. None fits, and none is chosen.
    assert!(!begin(&mut mods, "elsewhere").active);
    assert_eq!(mods.refresh_multiplier(), 1);
    assert!(!begin(&mut mods, "").active);
    assert!(!begin(&mut BundledMods::new(PathBuf::new()), "fps120").active);
}

#[test]
fn the_companion_of_the_wide_screen_comes_and_goes_with_it() {
    let folder = Mods::new("wide");
    folder.add("fps60", &ini(""), &[]);
    folder.add("wide", &ini("name = 16:9\nwide = 1"), &[("code.ips", &make_ips(&[(0, &[1])]))]);
    folder.add("wrong", "name = Wrong\nwide = 1\ncode_hash = 00", &[]);
    let mut mods = folder.open();
    let mut name = |fps_mod: &str, wide_top_screen| {
        let settings = Settings { fps_mod: fps_mod.into(), wide_top_screen, ..Settings::default() };
        // The update of a title uses the mods of the title.
        mods.begin(&settings, TITLE | 0xE_0000_0000, &exheader(), &CODE).name
    };
    assert_eq!(name("fps60", true), "60 FPS + 16:9");
    assert_eq!(name("wide+fps60", true), "16:9 + 60 FPS");
    assert_eq!(name("", true), "16:9");
    assert_eq!(name("fps60+wide", false), "60 FPS");
}

#[test]
fn a_mod_fits_by_header_first_and_then_by_code() {
    let mut raw = vec![7; 0x800];
    let hash = exheader_hash(&raw);
    raw[0x3C..0x40].fill(9);
    assert_eq!(exheader_hash(&raw), hash);
    raw[0x40] = 9;
    assert_ne!(exheader_hash(&raw), hash);
    assert_eq!(sha256(&CODE), ZERO64);

    let find = |text: &str, code: &str| {
        Ini::parse(text).variant("aa", code).map(|variant| (variant.ips_file.to_owned(), variant.bss))
    };
    let found = |file: &str, bss| Some((file.to_owned(), bss));
    let all =
        "bss = 16\nexheader = 00\ncode_hash = cc\nvariant = bb b.ips\nvariant = aa a.ips 0x20\nvariant = aa no.ips";
    assert_eq!(find(all, "cc"), found("a.ips", 0x20));
    assert_eq!(find("exheader = 00\nexheader = aa\nvariant = aa a.ips\nbss = 020", ""), found("code.ips", 16));
    assert_eq!(find("code_hash = cc\nbss = 1", "cc"), found("code.ips", 1));
    assert_eq!(find("code_variant = cc -\nvariant = aa", "cc"), found("", 0));
    assert_eq!(find("code_hash =\nexheader = 00", ""), None);
    assert_eq!(find("exheader = aa\nbss = much", ""), None);
}

#[test]
fn lines_of_a_mod_ini() {
    let ini = Ini::parse("[mod]\r\n name = A = B # not C\n;wide = 1\nwide=0\nrefresh = none\nno pair\n");
    let pairs: Vec<_> = ini.0.iter().map(|(key, value)| (&**key, &**value)).collect();
    assert_eq!(pairs, [("name", "A = B"), ("wide", "0"), ("refresh", "none")]);
    assert!(!ini.is_wide());
    assert_eq!(ini.refresh(), 1);
    let refresh = |text: &str| Ini::parse(&format!("refresh = {text}")).refresh();
    assert_eq!(["0", "1", "0x2", "3 times"].map(refresh), [1, 1, 2, 2]);

    let plain = |address, size| Place { address, through_pointer: false, offset: 0, size };
    let value = parse_value("004BEEFC 4 1 0x2 when 004BEF00 4 2 and [10] 2 !ff").unwrap();
    let pointer = Place { address: 0x10, through_pointer: true, offset: 0, size: 2 };
    let when = vec![
        Condition { place: plain(0x4B_EF00, 4), value: 2, equal: true },
        Condition { place: pointer, value: 0xFF, equal: false },
    ];
    assert_eq!(value, KeptValue { place: plain(0x4B_EEFC, 4), when, mod_value: 1, game_value: 2 });
    for wrong in [
        "",
        "100 4 1",
        "100 3 1 2",
        "100 4 x 2",
        "[100 4 1 2",
        "[100]+x 4 1 2",
        "100 4 1 2 when 100 4",
        "100 4 1 2 and 100 4 1",
        "100 4 1 2 when 100 4 1 when 100 4 1",
        "100 4 1 2 when 100 4 !!1",
    ] {
        assert_eq!(parse_value(wrong), None, "{wrong}");
    }
}

#[test]
fn the_bytes_of_a_patch_agree_with_applying_it() {
    let mut random = 1u32;
    let mut below = |end: u32| {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (random >> 8) % end
    };
    for _ in 0..200 {
        let records: Vec<(u32, Vec<u8>)> =
            (0..below(8)).map(|_| (below(50), (0..1 + below(8)).map(|_| below(256) as u8).collect())).collect();
        let ips = make_ips(&records.iter().map(|(at, bytes)| (*at, &**bytes)).collect::<Vec<_>>());
        assert_eq!(ips_records(&ips), &ips[5..ips.len() - 3]);
        // What no run says is written keeps either background.
        for background in [0, 0xFF] {
            let mut expected = vec![background; 64];
            apply_ips(&ips, &mut expected).unwrap();
            let mut code = vec![background; 64];
            let mut end = 0;
            for (at, bytes) in ips_bytes(&ips) {
                assert!(end == 0 || at > end);
                end = at + bytes.len();
                code[at..end].copy_from_slice(&bytes);
            }
            assert_eq!(code, expected);
        }
    }
}
