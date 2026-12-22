// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-pipelines`: the files alone, with data that only looks like a driver's.

use super::*;
use crate::pipelines::tests::{Folder, gpu};

const TITLE: u64 = 0x0004_0000_0012_3400;
fn driver(version: u32) -> Driver {
    Driver { vendor: 0x5143, device: 0x43051401, uuid: [7; 16], identity: format!("driver {version}") }
}
fn data(vendor: u32, uuid: u8, content: &[u8]) -> Vec<u8> {
    let head: Vec<u8> = [32, 1, vendor, 0x43051401].iter().flat_map(|word: &u32| word.to_le_bytes()).collect();
    [&head[..], &[uuid; 16], content].concat()
}
fn store(folder: &Folder, version: u32) -> Store {
    Store { folder: folder.0.clone(), driver: driver(version) }
}
fn names(folder: &Folder) -> usize {
    std::fs::read_dir(&folder.0).unwrap().count()
}
fn set_used(path: &Path, time: u64) {
    let mut file = std::fs::read(path).unwrap();
    file[8..16].copy_from_slice(&time.to_le_bytes());
    std::fs::write(path, file).unwrap();
}

#[test]
fn the_form_of_a_file() {
    let folder = Folder::new("form");
    let (store, data) = (store(&folder, 1), data(0x5143, 7, b"pipelines"));
    let path = folder.0.join(store.driver.file(TITLE));
    store.write(&path, &data).unwrap();
    let name = path.file_name().unwrap().to_str().unwrap();
    assert_eq!(name, format!("0004000000123400-514343051401-{:016X}.bin", hash64(b"driver 1")));
    let file = std::fs::read(&path).unwrap();
    assert_eq!(file[..8], *b"AZDRVPC1");
    assert!(now() - u64::from_le_bytes(file[8..16].try_into().unwrap()) < 60);
    assert_eq!(file[16..24], [8, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(file[24..32], *b"driver 1");
    assert_eq!(file[32..], data);
    assert_eq!(store.load(TITLE), Some(data));
    assert_eq!(store.load(TITLE + 1), None);
}

#[test]
fn data_that_the_driver_is_not_given() {
    let valid = data(0x5143, 7, b"");
    let check = |data: &[u8]| driver(1).validate(data);
    assert_eq!(check(&valid), Ok(()));
    let with = |at: usize, value: u8| {
        let mut data = valid.clone();
        data[at] = value;
        data
    };
    for wrong in [&valid[..31], &with(0, 31), &with(4, 2), &with(8, 0), &with(12, 0), &with(31, 0), &[]] {
        assert!(check(wrong).is_err(), "{wrong:?}");
    }

    let folder = Folder::new("faulty");
    let store = store(&folder, 1);
    let path = folder.0.join(store.driver.file(TITLE));
    // Faulty data goes, that of another driver stays until it is written over.
    store.write(&path, &with(8, 0)).unwrap();
    assert_eq!(store.load(TITLE), None);
    assert!(!path.exists());
    for identity in [&b"driver 2"[..], b"driver 10"] {
        let header = Header { magic: MAGIC, used_at: now(), identity_size: identity.len() as u32, reserved: 0 };
        std::fs::write(&path, [bytemuck::bytes_of(&header), identity, &valid].concat()).unwrap();
        assert_eq!(store.load(TITLE), None);
        assert!(path.exists());
    }
    let endless = Header { magic: MAGIC, used_at: 0, identity_size: u32::MAX, reserved: 0 };
    for file in [bytemuck::bytes_of(&endless), b"AZDR", b""] {
        std::fs::write(&path, file).unwrap();
        assert_eq!(store.load(TITLE), None);
    }
}

#[test]
fn a_file_from_before_there_was_one_for_each_driver() {
    let folder = Folder::new("legacy");
    let store = store(&folder, 1);
    let old = folder.0.join(store.driver.legacy_file(TITLE));
    std::fs::write(&old, data(0x5143, 8, b"")).unwrap();
    assert_eq!(store.load(TITLE), None);
    assert!(old.exists(), "it is left for its driver");
    let content = data(0x5143, 7, b"old");
    std::fs::write(&old, &content).unwrap();
    assert_eq!(store.load(TITLE), Some(content.clone()));
    assert!(!old.exists());
    assert_eq!(store.load(TITLE), Some(content));
}

#[test]
fn the_time_of_use() {
    let folder = Folder::new("used");
    let (store, data) = (store(&folder, 1), data(0x5143, 7, b"x"));
    let path = folder.0.join(store.driver.file(TITLE));
    store.write(&path, &data).unwrap();
    let loaded_at = |time| {
        set_used(&path, time);
        assert_eq!(store.load(TITLE).as_ref(), Some(&data));
        used_at(&path)
    };
    let recent = now() - 60;
    assert_eq!(loaded_at(recent), recent);
    assert!(loaded_at(recent - USE_STEP.as_secs()) > recent);
    assert!(loaded_at(now() + 100_000) < now() + 60, "the clock was wrong");
}

#[test]
fn files_of_drivers_not_used_lately_go() {
    let folder = Folder::new("prune");
    let paths: Vec<_> = (0..10u64)
        .map(|number| {
            let store = store(&folder, number as u32);
            let path = folder.0.join(store.driver.file(TITLE));
            store.write(&path, b"").unwrap();
            set_used(&path, now() - 1000 * (number + 1));
            path
        })
        .collect();
    // Of another title, and of another kind.
    std::fs::write(folder.0.join(driver(1).file(TITLE + 1)), b"").unwrap();
    std::fs::write(folder.0.join(format!("{TITLE:016X}-loading.flag")), b"").unwrap();
    set_used(&paths[1], now() - KEPT.as_secs() - 100);
    // The driver in use is the last of them, and keeps its file.
    store(&folder, 9).prune(TITLE);
    let kept: Vec<_> = (0..10).filter(|number| paths[*number].exists()).collect();
    assert_eq!(kept, [0, 2, 3, 4, 5, 9]);
    assert_eq!(names(&folder), 6 + 2);
}

#[test]
fn a_library_by_its_ends() {
    use std::io::Cursor;
    let of = |content: &[u8]| library::of_file(Cursor::new(content.to_vec())).unwrap();
    assert_eq!(of(b"abc"), format!("library 3 bytes, content {:016X}", hash64(b"abc")));
    assert!(library::of_file(Cursor::new(Vec::new())).is_err());
    let mut large = vec![0u8; (16 << 20) + 2];
    let all = of(&large);
    large[8 << 20] = 1;
    assert_eq!(of(&large), all, "the middle is not read");
    large[(8 << 20) + 2] = 1;
    assert_ne!(of(&large), all);
}

#[test]
fn a_cache_that_is_as_stored_is_not_written() {
    let Some(device) = gpu() else { return };
    let folder = Folder::new("save");
    let dirs = folder.dirs();
    let cache = DriverCache::new(&device, &dirs, true);
    cache.save();
    assert_eq!(names(&folder), 0, "it is no title's yet");
    cache.load(TITLE);
    cache.save();
    let path = super::folder(&dirs).join(Driver::new(&device).file(TITLE));
    let file = std::fs::read(&path).unwrap();
    assert_eq!(split(&file).unwrap().0, Driver::new(&device).identity.as_bytes());
    std::fs::remove_file(&path).unwrap();
    cache.save();
    assert!(!path.exists());
    // Another title begins with none.
    cache.load(TITLE + 1);
    cache.save();
    assert!(super::folder(&dirs).join(Driver::new(&device).file(TITLE + 1)).exists());
    // Without files there are none.
    let other = Folder::new("none");
    let cache = DriverCache::new(&device, &other.dirs(), false);
    cache.load(TITLE);
    cache.save();
    assert_eq!(names(&other), 0);
}
