// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-glue-ahead`: the file of kept blocks, whole and damaged.

use super::super::tests::TempDir;
use super::*;

const PROGRAM: u64 = 0x0004_0000_0012_3400;
const A: Location = Location(0x10_0000);
const B: Location = Location(0x10_0004);

fn open(folder: &TempDir) -> KeptBlocks {
    KeptBlocks::with_key(&folder.0, PROGRAM, Some(77))
}
fn path(folder: &TempDir) -> PathBuf {
    folder.0.join("0004000000123400-rest.bin")
}
fn blocks(kept: &mut KeptBlocks, location: Location) -> Vec<Vec<u8>> {
    (0..).map_while(|n| kept.lookup(location, n).map(<[u8]>::to_vec)).collect()
}

#[test]
fn bytes_of_the_cpp() {
    let folder = TempDir::new();
    let block: Vec<u8> = (1..14).collect();
    open(&folder).store(A, &block);
    let mut wanted = b"AZJC\x02\0\0\0".to_vec();
    wanted.extend(PROGRAM.to_le_bytes());
    wanted.extend(77u64.to_le_bytes());
    wanted.extend(A.0.to_le_bytes());
    wanted.extend(13u32.to_le_bytes());
    // By the reference xxHash, combined by hand.
    let hash = 0xA232_3352_B4F9_BD24u64;
    let sum = u128::from(A.0) + 0x9E37_79B9 + u128::from(hash << 6) + u128::from(hash >> 2);
    wanted.extend(((hash ^ sum as u64) as u32).to_le_bytes());
    wanted.extend(&block);
    wanted.extend([0; 3]);
    assert_eq!(std::fs::read(path(&folder)).unwrap(), wanted);
}

#[test]
fn from_one_session_to_the_next() {
    let folder = TempDir::new();
    let mut kept = open(&folder);
    for n in 1..=5 {
        kept.store(A, &[n; 9]);
    }
    kept.flush();
    kept.store(B, b"b");
    let four = [[5u8; 9], [4; 9], [3; 9], [2; 9]];
    assert_eq!(blocks(&mut kept, A), four, "the newest first, and not more than four");
    drop(kept);
    let mut kept = open(&folder);
    assert_eq!(blocks(&mut kept, A), four);
    assert_eq!(blocks(&mut kept, B), [b"b"]);
    // The one that was not of use was taken out. Adding goes on where the file ends.
    drop(kept);
    let mut kept = open(&folder);
    assert!(!kept.rewrite);
    let size = std::fs::metadata(path(&folder)).unwrap().len();
    kept.store(B, b"c");
    drop(kept);
    assert_eq!(std::fs::metadata(path(&folder)).unwrap().len(), size + 24);
    assert_eq!(blocks(&mut open(&folder), B), [b"c", b"b"]);

    let mut other = KeptBlocks::with_key(&folder.0, PROGRAM, Some(78));
    assert!(blocks(&mut other, A).is_empty(), "of another recompiler");
    drop(other);
    assert_eq!(std::fs::metadata(path(&folder)).unwrap().len(), 24, "started over");
}

#[test]
fn cut_off_and_damaged() {
    let folder = TempDir::new();
    let mut kept = open(&folder);
    kept.store(A, &[1; 16]);
    kept.store(A, &[2; 16]);
    kept.store(B, &[3; 13]);
    drop(kept);
    let good = std::fs::read(path(&folder)).unwrap();

    // Only the padding is missing.
    std::fs::write(path(&folder), &good[..good.len() - 3]).unwrap();
    let mut kept = open(&folder);
    assert_eq!(blocks(&mut kept, B), [[3; 13]]);
    kept.store(B, b"added");
    drop(kept);
    assert_eq!(blocks(&mut open(&folder), B), [&b"added"[..], &[3; 13]], "what is added is found again");

    std::fs::write(path(&folder), &good[..good.len() - 4]).unwrap();
    let mut kept = open(&folder);
    assert_eq!((blocks(&mut kept, A).len(), blocks(&mut kept, B).len()), (2, 0));
    drop(kept);
    assert_eq!(std::fs::read(path(&folder)).unwrap(), good[..good.len() - 32], "written without the rest");

    let mut bad = good.clone();
    bad[24 + 32 + 16] ^= 0x80; // In the newer one.
    std::fs::write(path(&folder), &bad).unwrap();
    let mut kept = open(&folder);
    assert_eq!(blocks(&mut kept, A), [[1; 16]], "the older one takes its place");
}

#[test]
fn what_is_not_used_goes() {
    let folder = TempDir::new();
    let mut kept = open(&folder);
    for n in 0..20 {
        kept.store(A, &[n; 100]);
    }
    kept.store(B, &[99; 7]);
    drop(kept);
    let before = std::fs::metadata(path(&folder)).unwrap().len();
    let mut kept = open(&folder);
    assert_eq!(blocks(&mut kept, A), [[19; 100], [18; 100], [17; 100], [16; 100]]);
    drop(kept);
    let after = std::fs::metadata(path(&folder)).unwrap().len();
    assert_eq!((before, after), (24 + 20 * 120 + 24, 24 + 4 * 120 + 24));
    let mut kept = open(&folder);
    assert_eq!(blocks(&mut kept, A).len(), 4);
    assert_eq!(blocks(&mut kept, B), [[99; 7]]);
}

#[test]
fn storage_that_fails() {
    let folder = TempDir::new();
    let mut kept = open(&folder);
    kept.store(A, b"a");
    kept.flush();
    kept.wait();
    // The file is gone, and nothing can be opened in its place.
    let (writer, _) = kept.writer.as_ref().unwrap();
    writer.file.lock().file = None;
    std::fs::remove_file(path(&folder)).unwrap();
    std::fs::create_dir(path(&folder)).unwrap();
    kept.store(A, b"b");
    kept.flush();
    kept.wait();
    std::fs::remove_dir(path(&folder)).unwrap();
    drop(kept);
    assert_eq!(blocks(&mut open(&folder), A), [b"b", b"a"], "all of it is written again");

    // A folder that cannot be made.
    let file = TempDir(folder.0.join("file"));
    std::fs::write(&file.0, b"").unwrap();
    let mut kept = open(&file);
    kept.store(A, b"a");
    kept.flush();
    kept.wait();
    kept.flush();
    assert!(kept.full);
    assert_eq!(blocks(&mut kept, A), [b"a"], "it is there for this session");
}

#[test]
fn without_a_version_nothing_is_written() {
    let folder = TempDir::new();
    let mut kept = KeptBlocks::with_key(&folder.0, PROGRAM, None);
    kept.store(A, b"a");
    assert_eq!(blocks(&mut kept, A), [b"a"]);
    drop(kept);
    assert!(!path(&folder).exists());
}
