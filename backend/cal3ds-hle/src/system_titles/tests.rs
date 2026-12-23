// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-system-titles`: its tests. The numbers come from the C++ file, compiled and run on its own.

use super::SystemTitleSet::{Minimal, New3ds, Old3ds};
use super::*;
use cal3ds_fs::title_paths::{content_folder, title_path};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::JoinHandle;

/// FNV-1a over the titles as little-endian numbers.
fn hash(ids: impl IntoIterator<Item = u64>) -> u64 {
    let bytes = ids.into_iter().flat_map(u64::to_le_bytes);
    bytes.fold(0xCBF2_9CE4_8422_2325, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3))
}
fn all_ids() -> BTreeSet<u64> {
    (0..REGIONS).flat_map(titles_in).map(|(id, ..)| id).collect()
}

struct User(UserDirs, PathBuf);
impl User {
    fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("cal3ds-system-titles-{}-{number}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        Self(UserDirs::new(root.clone()), root)
    }
    fn install(&self, ids: impl IntoIterator<Item = u64>) {
        for id in ids {
            let folder = content_folder(&self.0, MediaType::Nand, id);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("00000003.tmd"), "").unwrap();
        }
    }
    fn present(&self) -> Vec<u64> {
        all_ids().into_iter().filter(|id| content_folder(&self.0, MediaType::Nand, *id).exists()).collect()
    }
}
impl Drop for User {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

#[test]
fn titles_are_those_of_the_cpp() {
    #[rustfmt::skip]
    let expected = [
        (Minimal, [(23, 0xBEAC_C386_DCC3_8834), (26, 0xD70F_DD02_AEBC_BD58), (30, 0x7E3A_A023_0688_ABE8), (30, 0x7E3A_A023_0688_ABE8), (17, 0xE359_8906_5EB6_F60E), (19, 0x171E_46AC_32FC_DFDF), (18, 0xFB59_1C04_684F_A2F5)]),
        (Old3ds, [(125, 0x0235_4D89_35CA_DBB6), (128, 0xF0E6_0B32_B242_693B), (132, 0xBD13_2DD1_4FD9_617C), (132, 0xBD13_2DD1_4FD9_617C), (107, 0x9476_2E2C_65AF_3446), (113, 0xE2CA_DD7E_FA92_AC5D), (112, 0xBD4F_C289_3474_3FCA)]),
        (New3ds, [(132, 0x421B_C325_FEAE_ECDA), (135, 0x02C4_D6B9_4CBB_B2CB), (139, 0xEA63_6299_22BB_D398), (139, 0xEA63_6299_22BB_D398), (108, 0x1F78_8983_1BD3_9AFC), (122, 0x1400_1284_92D9_D855), (113, 0x9AA8_9756_5B5F_E3FC)]),
    ];
    for (set, regions) in expected {
        for (region, expected) in (0..).zip(regions) {
            let ids = title_ids(set, region);
            assert_eq!((ids.len(), hash(ids)), expected, "{set:?} {region}");
        }
        assert!(title_ids(set, REGIONS).is_empty());
    }
    assert_eq!(CATEGORIES.iter().map(|category| category.titles.len()).sum::<usize>(), 187);
    // No New 3DS in China: the gap is not a title.
    assert!(all_ids().iter().all(|id| *id as u32 != 0));
}

#[test]
fn regions_of_titles() {
    let ids = all_ids();
    assert_eq!(ids.len(), 382);
    let with_regions = ids.iter().flat_map(|id| [*id, region_of(*id).unwrap().into()]);
    assert_eq!(hash(with_regions), 0xCBD1_3857_C464_FF69);
    assert_eq!(region_of(0x0004_0010_0002_1000), Some(1));
    // A game, an unknown title of a known category, and a gap.
    assert_eq!([0x0004_0000_0002_1000, 0x0004_0010_0002_1001, 0x0004_0010_0000_0000].map(region_of), [None; 3]);
}

#[test]
fn home_menus() {
    let ids: Vec<_> = (0..=REGIONS).map(home_menu_id).collect();
    let lows = [0x8202, 0x8F02, 0x9802, 0x9802, 0xA102, 0xA902, 0xB102];
    assert_eq!(ids[..7], lows.map(|low| Some(0x0004_0030_0000_0000 | low)));
    assert_eq!(ids[7], None);

    let user = User::new();
    let folder = content_folder(&user.0, MediaType::Nand, ids[1].unwrap());
    assert_eq!(home_menu_path(&user.0, 1), Some(folder.join("00000000.app")));
    assert_eq!(home_menu_path(&user.0, 7), None);
}

#[test]
fn one_complete_region_is_enough() {
    let expected = [
        (Minimal, [(false, false); 7]),
        // China and Taiwan have no New 3DS, so there both are complete.
        (Old3ds, [0, 1, 2, 3, 4, 5, 6].map(|region| (true, region == 4 || region == 6))),
        (New3ds, [(false, true); 7]),
    ];
    for (set, regions) in expected {
        for (region, expected) in (0..).zip(regions) {
            let user = User::new();
            user.install(title_ids(set, region));
            assert_eq!(installed(&user.0), expected, "{set:?} {region}");
        }
    }
    let user = User::new();
    assert_eq!(installed(&user.0), (false, false));
    // Japan is found first, and with it China does not count for the New 3DS.
    user.install([0, 4].into_iter().flat_map(|region| title_ids(Old3ds, region)));
    assert_eq!(installed(&user.0), (true, false));
    // One title less.
    let last = *title_ids(Old3ds, 0).last().unwrap();
    std::fs::remove_dir_all(title_path(&user.0, MediaType::Nand, last)).unwrap();
    assert_eq!(installed(&user.0), (false, false));
}

#[test]
fn uninstalls_all_regions() {
    let expected = [
        (Minimal, 382, 0x1253_2ACE_E551_1987, (true, true)),
        (Old3ds, 78, 0xF1F5_0AB3_AF66_D69A, (false, false)),
        (New3ds, 304, 0x745D_AF40_06CF_9514, (true, false)),
    ];
    for (set, count, left, state) in expected {
        let user = User::new();
        user.install(all_ids());
        let save = title_path(&user.0, MediaType::Nand, title_ids(set, 0)[0]).join("data");
        std::fs::create_dir_all(&save).unwrap();
        uninstall(&user.0, set);
        let present = user.present();
        assert_eq!((present.len(), hash(present), installed(&user.0)), (count, left, state), "{set:?}");
        assert!(save.exists());
    }
}

/// Answers one request after the other, each on a connection of its own. Its thread returns the paths.
fn serve(responses: Vec<Vec<u8>>) -> (String, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let answer = move |response: Vec<u8>| {
        let mut stream = listener.accept().unwrap().0;
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        stream.write_all(&response).unwrap();
        String::from_utf8(head).unwrap().lines().next().unwrap().to_owned()
    };
    (address, std::thread::spawn(move || responses.into_iter().map(answer).collect()))
}
fn response(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let head = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n", body.len());
    [head.as_bytes(), body].concat()
}
const BINARY: &str = "Content-Type: application/octet-stream\r\n";

#[test]
fn downloads_a_file() {
    // Larger than what `ureq` reads by itself.
    let file: Vec<u8> = (0..11 << 20).map(|i: u32| ((i * 31) ^ (i >> 8)) as u8).collect();
    let responses = vec![response("302 Found", "Location: /other/tmd\r\n", b""), response("200 OK", BINARY, &file)];
    let (host, server) = serve(responses);
    let title = "/ccs/download/0004001000021000/tmd";
    assert!(download_from(&host, title) == Some(file));
    assert_eq!(server.join().unwrap(), [format!("GET {title} HTTP/1.1"), "GET /other/tmd HTTP/1.1".into()]);
}

#[test]
fn failed_downloads_give_nothing() {
    let mut cut = response("200 OK", BINARY, b"0123456789");
    cut.truncate(cut.len() - 1);
    let refused = [
        response("404 Not Found", BINARY, b"no"),
        response("500 Internal Server Error", BINARY, b"no"),
        // No type, no address to go to, and not all of the file.
        response("200 OK", "", b"data"),
        response("302 Found", BINARY, b"data"),
        response("304 Not Modified", BINARY, b""),
        cut,
    ];
    for refused in refused {
        let (host, server) = serve(vec![refused.clone()]);
        assert_eq!(download_from(&host, "/file"), None, "{}", String::from_utf8_lossy(&refused));
        server.join().unwrap();
    }
    // An empty file is a file.
    let (host, server) = serve(vec![response("200 OK", BINARY, b"")]);
    assert_eq!(download_from(&host, "/file"), Some(vec![]));
    server.join().unwrap();

    assert_eq!(download_from("http://127.0.0.1", ".example/file"), None);
    let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    assert_eq!(download_from(&format!("http://{closed}"), "/file"), None);
}

#[test]
fn stops_going_in_circles() {
    let again = response("301 Moved Permanently", "Location: /file\r\n", b"");
    let (host, server) = serve(vec![again; 21]);
    assert_eq!(download_from(&host, "/file"), None);
    assert_eq!(server.join().unwrap().len(), 21);
}

#[test]
fn gives_up_on_a_server_that_goes_silent() {
    let start = response("200 OK", BINARY, b"0123456789");
    // Before the answer, and in the middle of the file.
    for sent in [0, start.len() - 1] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let start = start[..sent].to_vec();
        let server = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            stream.write_all(&start).unwrap();
            // Until the client hangs up.
            let _ = stream.read_to_end(&mut Vec::new());
        });
        let begin = std::time::Instant::now();
        assert_eq!(download_from(&host, "/file"), None);
        assert!((4..20).contains(&begin.elapsed().as_secs()), "{sent}: {:?}", begin.elapsed());
        server.join().unwrap();
    }
}
