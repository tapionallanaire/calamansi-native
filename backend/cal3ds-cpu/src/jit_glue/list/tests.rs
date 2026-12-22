// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-glue-ahead`: the lists, whole and damaged.

use super::super::tests::TempDir;
use super::*;

const PROGRAM: u64 = 0x0004_0000_0012_3400;

fn entry(n: u32) -> Entry {
    Entry { location: Location(0x0010_0000 + u64::from(n) * 4), first_word: 0xE280_0000 + n }
}
fn write(folder: &Path, entries: impl IntoIterator<Item = Entry>) -> PathBuf {
    let mut list = CodeList::load(Some(folder), PROGRAM);
    entries.into_iter().for_each(|entry| list.add(entry));
    list.write();
    assert!(!list.has_news());
    folder.join("0004000000123400.list")
}
fn read(folder: &Path) -> CodeList {
    CodeList::load(Some(folder), PROGRAM)
}

#[test]
fn bytes_of_the_cpp() {
    let folder = TempDir::new();
    let path = write(&folder.0, [Entry { location: Location(0x1F_0010_0008), first_word: 0xE92D_4010 }]);
    let mut wanted = b"AZJL\x01\0\0\0".to_vec();
    wanted.extend(PROGRAM.to_le_bytes());
    wanted.extend(0x1F_0010_0008u64.to_le_bytes());
    wanted.extend(0xE92D_4010u32.to_le_bytes());
    wanted.extend(0x42DE_AC08u32.to_le_bytes()); // By the reference xxHash.
    assert_eq!(std::fs::read(path).unwrap(), wanted);
}

#[test]
fn what_is_new_is_added() {
    let folder = TempDir::new();
    let path = write(&folder.0, (0..3).map(entry));
    let before = std::fs::read(&path).unwrap();
    write(&folder.0, (0..5).map(entry));
    let after = std::fs::read(&path).unwrap();
    assert!(after.starts_with(&before) && after.len() == before.len() + 2 * RECORD);
    let list = read(&folder.0);
    assert_eq!(list.entries(), (0..5).map(entry).collect::<Vec<_>>());
    assert!(!list.has_news());
}

#[test]
fn a_bad_record_costs_only_itself() {
    let folder = TempDir::new();
    let path = write(&folder.0, (0..4).map(entry));
    let mut data = std::fs::read(&path).unwrap();
    data[HEADER_SIZE + RECORD + 8] ^= 1;
    data.pop();
    std::fs::write(&path, &data).unwrap();
    let mut list = read(&folder.0);
    assert_eq!(list.entries(), [entry(0), entry(2)]);
    assert!(list.has_news(), "it is written from scratch");
    list.write();
    assert_eq!(std::fs::read(&path).unwrap().len(), HEADER_SIZE + 2 * RECORD);
}
const HEADER_SIZE: usize = 16;

#[test]
fn of_another_title_or_version() {
    let folder = TempDir::new();
    let path = write(&folder.0, [entry(0)]);
    let good = std::fs::read(&path).unwrap();
    for at in [0, 4, 8] {
        let mut data = good.clone();
        data[at] ^= 2;
        std::fs::write(&path, data).unwrap();
        assert!(read(&folder.0).entries().is_empty());
    }
    std::fs::write(&path, &good[..10]).unwrap();
    assert!(read(&folder.0).entries().is_empty());
}

#[test]
fn stopped_while_it_was_replaced() {
    let folder = TempDir::new();
    let path = write(&folder.0, [entry(0), entry(1)]);
    std::fs::rename(&path, beside(&path)).unwrap();
    let mut list = read(&folder.0);
    assert_eq!(list.entries().len(), 2);
    assert!(list.has_news());
    list.write();
    assert!(path.exists() && !beside(&path).exists());
}

#[test]
fn an_addition_that_fails_is_made_good() {
    let folder = TempDir::new();
    let path = write(&folder.0, [entry(0)]);
    let mut list = read(&folder.0);
    list.add(entry(1));
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    list.write();
    assert!(list.has_news());
    std::fs::remove_dir(&path).unwrap();
    list.write();
    assert_eq!(read(&folder.0).entries().len(), 2);
}

#[test]
fn words_per_location() {
    let mut list = CodeList::load(None, PROGRAM);
    for first_word in [1, 2, 2, 3, 4, 5, 6] {
        list.add(Entry { location: Location(8), first_word });
    }
    assert_eq!(list.entries().iter().map(|entry| entry.first_word).collect::<Vec<_>>(), [1, 2, 3, 4]);
    assert!(!list.has_news(), "it has no file");
}

/// A file of the recompiler of before.
#[test]
fn stored_code() {
    let block = |start_pc: u32, words: u32, constants: u32, first_word: u32| {
        let mut block = vec![0x3642_4A44, start_pc, start_pc + words * 4, words];
        block.resize(10, 0);
        block.push(constants);
        block.resize(11 + constants as usize, 0xCCCC_CCCC);
        block.extend([first_word, 0, 0]);
        block.into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>()
    };
    let good = block(0x10_0000, 2, 0, 0xAAAA);
    let with_constants = block(0x10_0010, 2, 3, 0xBBBB);
    let records = [
        (0x10_0000, good.clone()),
        (0x10_0000, good.clone()), // Twice.
        (0x10_0010, with_constants),
        (0x1_0010_0020, block(0x10_0020, 1, 0, 1)), // Thumb.
        (0x10_0030, block(0x10_0034, 1, 0, 1)),     // Of another place.
        (0x10_0040, block(0x10_0040, 0, 0, 1)),
        (0x10_0050, block(0x10_0050, 1, 200, 1)), // Further in than is read.
        (0x10_0060, vec![1; 5]),
        (0x10_0070, block(0x10_0070, 1, 0, 0xDDDD)),
    ];
    let mut file = b"AZJC\x07\0\0\0".to_vec();
    file.extend(PROGRAM.to_le_bytes());
    file.extend([0xEE; 8]);
    for (location, block) in &records {
        file.extend(u64::to_le_bytes(*location));
        file.extend((block.len() as u32).to_le_bytes());
        file.extend([0; 4]);
        file.extend(block);
        file.resize(file.len().next_multiple_of(8), 0);
    }
    // One that was cut off.
    file.extend(0x10_0080u64.to_le_bytes());
    file.extend([100, 0, 0, 0, 0, 0, 0, 0, 1]);

    let folder = TempDir::new();
    let path = folder.0.join("0004000000123400.bin");
    std::fs::write(&path, &file).unwrap();
    assert!(Location(0x1_0010_0020).thumb());
    let guesses = read_stored_code(&folder.0, PROGRAM);
    let found: Vec<_> = guesses.iter().map(|entry| (entry.location.0, entry.first_word)).collect();
    assert_eq!(found, [(0x10_0000, 0xAAAA), (0x10_0010, 0xBBBB), (0x10_0070, 0xDDDD)]);
    file[8] ^= 1;
    std::fs::write(&path, &file).unwrap();
    assert!(read_stored_code(&folder.0, PROGRAM).is_empty(), "another title's");
}
