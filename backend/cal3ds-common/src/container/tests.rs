// SPDX-License-Identifier: GPL-3.0-or-later
use super::xxh64::Xxh64;
use super::*;
use crate::files::{OpenMode, open_random};
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// A folder of a test, gone at its end.
struct Folder(PathBuf);
impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("cal3ds-container-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn write(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, data).unwrap();
        path
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, end: usize) -> usize {
        (self.next() % end as u64) as usize
    }
}
/// Cannot be compressed.
fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut random = Random(seed + 1);
    (0..len).map(|_| (random.next() >> 32) as u8).collect()
}
/// Can be, with matches near and far.
fn text(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 131 + (i >> 8) * 17 + 7) as u8 ^ if i % 97 == 0 { (i >> 5) as u8 } else { 0 }).collect()
}
fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(u8::is_ascii_hexdigit).collect();
    digits.chunks(2).map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap()).collect()
}
fn memory(data: &[u8]) -> Arc<dyn RandomRead> {
    Arc::new(data.to_vec())
}
fn all_of(file: &dyn RandomRead) -> io::Result<Vec<u8>> {
    let mut out = vec![0; file.len() as usize];
    file.read_exact_at(0, &mut out)?;
    Ok(out)
}
fn go_on(_: u64, _: u64) -> bool {
    true
}

// zstd_compression.cpp of the C++ tests.

fn write_stream(data: &[u8]) -> Vec<u8> {
    let mut writer = ZstdWriter::new(Vec::new()).unwrap();
    writer.write_all(data).unwrap();
    writer.finish().unwrap()
}
fn read_stream(data: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    zstd_reader(data)?.read_to_end(&mut out)?;
    Ok(out)
}

#[test]
fn a_stream_survives_the_way_there_and_back() {
    const BUFFER: usize = 128 * 1024;
    for len in [0, 1, 1000, BUFFER, BUFFER + 1, 3 * BUFFER, 4 * BUFFER + 12345] {
        for data in [noise(len, len as u64), text(len)] {
            assert!(read_stream(&write_stream(&data)).unwrap() == data, "{len}");
        }
    }
}

/// Gives a few bytes at a time.
struct Drip<'a>(&'a [u8]);
impl Read for Drip<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let len = out.len().min(1000);
        self.0.read(&mut out[..len])
    }
}

#[test]
fn a_stream_is_read_in_small_and_large_steps() {
    let data = noise(700 * 1024, 42);
    let compressed = write_stream(&data);
    for step in [1000, 200 * 1024, data.len()] {
        let mut reader = zstd_reader(Drip(&compressed)).unwrap();
        let mut out = vec![0; data.len()];
        out.chunks_mut(step).for_each(|part| reader.read_exact(part).unwrap());
        assert!(out == data);
        assert_eq!(reader.read(&mut [0]).unwrap(), 0);
    }
}

/// Counts its calls and fails at each.
struct Broken<'a>(&'a mut u32);
impl Write for Broken<'_> {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        *self.0 += 1;
        Err(io::ErrorKind::StorageFull.into())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_sink_that_failed_is_not_called_again() {
    // At once, and in pieces of the size of the buffer.
    for step in [1 << 20, 128 * 1024] {
        let mut calls = 0;
        let mut writer = ZstdWriter::new(Broken(&mut calls)).unwrap();
        let data = noise(1 << 20, 99);
        let error = data.chunks(step).find_map(|part| writer.write_all(part).err());
        assert_eq!(error.unwrap().kind(), io::ErrorKind::StorageFull);
        assert!(writer.write_all(&data).is_err());
        assert!(writer.flush().is_err());
        assert!(writer.finish().is_err());
        assert_eq!(calls, 1);
    }
    // Small data reaches the sink only at the end.
    let mut calls = 0;
    let mut writer = ZstdWriter::new(Broken(&mut calls)).unwrap();
    writer.write_all(b"small").unwrap();
    assert!(writer.finish().is_err());
    assert_eq!(calls, 1);
}

#[test]
fn a_stream_that_is_damaged_or_cut_off_is_an_error() {
    let data: Vec<u8> = (0..64 * 1024).map(|i| (i * 37 + 11) as u8).collect();
    for compressed in [compress(&data, 0), write_stream(&data), compress(&noise(300_000, 1), 0)] {
        assert!(read_stream(&compressed).is_ok());
        let mut damaged = compressed.clone();
        *damaged.iter_mut().nth_back(1).unwrap() ^= 0x55;
        assert!(read_stream(&damaged).is_err());
        for len in [compressed.len() / 2, compressed.len() - 1, 3] {
            assert!(read_stream(&compressed[..len]).is_err(), "{len}");
        }
    }
    // A read past the buffers, with the damage in the checksum: the read after it finds out at the latest.
    let mut damaged = compress(&[0xAB; 128 * 1024], 0);
    *damaged.last_mut().unwrap() ^= 0xFF;
    let mut reader = zstd_reader(&damaged[..]).unwrap();
    let mut out = vec![0; 128 * 1024];
    assert!(reader.read_exact(&mut out).and_then(|()| reader.read(&mut [0])).is_err());

    struct NoDisk;
    impl Read for NoDisk {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::TimedOut.into())
        }
    }
    let error = zstd_reader(NoDisk).unwrap().read(&mut [0]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
}

#[test]
fn data_in_memory() {
    for data in [vec![], text(100_000), noise(1000, 5)] {
        for level in [i32::MIN, -5, 0, 3, 19, 100] {
            let compressed = compress(&data, level);
            assert!(decompress(&compressed, data.len()).unwrap() == data);
        }
    }
    let compressed = compress(&text(1000), 0);
    assert!(decompress(&compressed, 999).is_err());
    assert!(decompress(&compressed[..compressed.len() - 1], 1000).is_err());
    assert!(decompress(b"no zstd data", 1000).is_err());
    assert!(decompress(&[], 1000).is_err());
    // It does not say its size.
    assert!(decompress(&write_stream(b"abc"), 1000).is_err());
}

#[test]
fn xxh64_matches_the_library() {
    let hash = |data: &[u8]| {
        let mut hash = Xxh64::new();
        hash.update(data);
        hash.digest()
    };
    assert_eq!(hash(b""), 0xEF46_DB37_51D8_E999);
    assert_eq!(hash(b"abc"), 0x44BC_2CF5_AD77_0999);
    // The checksum of a zstd frame is the low half of the XXH64 of its content.
    for len in (0..200).chain([1000, 4096, 100_001]) {
        let data = noise(len, len as u64);
        let frame = compress(&data, 1);
        let expected = u32::from_le_bytes(*frame.last_chunk().unwrap());
        assert_eq!(hash(&data) as u32, expected, "{len}");
        let mut parts = Xxh64::new();
        data.chunks(1 + len % 45).for_each(|part| parts.update(part));
        assert_eq!(parts.digest(), hash(&data), "{len}");
    }
}

fn z3ds(data: &[u8], frame_size: usize) -> Vec<u8> {
    let mut writer = Z3dsWriter::new(Cursor::new(Vec::new()), *b"NCSD", frame_size).unwrap();
    for part in data.chunks(100_000) {
        writer.write_all(part).unwrap();
    }
    assert_eq!(writer.written(), data.len() as u64);
    writer.finish().unwrap().into_inner()
}
fn open(data: &[u8]) -> Arc<dyn RandomRead> {
    open_z3ds(memory(data)).unwrap().unwrap()
}

#[test]
fn z3ds_reads_anywhere() {
    let mut random = Random(7);
    for (len, frame_size) in [(0, 1000), (1, 1000), (5000, 1), (300_000, 16 * 1024), (262_144, 65536), (1_000_000, 0)] {
        let mut data = text(len);
        data[len / 2..].copy_from_slice(&noise(len - len / 2, 3));
        let raw = z3ds(&data, frame_size);
        let file = open(&raw);
        assert_eq!(file.len(), len as u64);
        assert!(all_of(&*file).unwrap() == data);
        for _ in 0..300 {
            let start = random.below(len + 10);
            let end = start + random.below(3 * frame_size.clamp(10, 100_000));
            let mut out = vec![0; end - start];
            let read = file.read_at(start as u64, &mut out).unwrap();
            let expected = &data[start.min(len)..end.min(len)];
            assert!(out[..read] == *expected, "{start}..{end} of {len}");
        }
        assert_eq!(file.read_at(u64::MAX, &mut [0]).unwrap(), 0);
    }
}

#[test]
fn z3ds_layout() {
    let data = text(2500);
    let raw = z3ds(&data, 1000);
    let metadata_size = u32::from_le_bytes(raw[0xC..0x10].try_into().unwrap()) as usize;
    assert_eq!(raw[..0xC], *b"Z3DSNCSD\x01\0\x20\0");
    assert_eq!(metadata_size % 0x10, 0);
    assert_eq!(u64::from_le_bytes(raw[0x10..0x18].try_into().unwrap()) as usize, raw.len() - 0x20 - metadata_size);
    assert_eq!(u64::from_le_bytes(raw[0x18..0x20].try_into().unwrap()), 2500);
    let table = &raw[raw.len() - (8 + 3 * 8 + 9)..];
    assert_eq!(table[..8], hex("5E2A4D18 21000000"));
    let sizes: Vec<u8> = table[8..32].chunks(8).flat_map(|entry| entry[4..].to_vec()).collect();
    assert_eq!(sizes, hex("E8030000 E8030000 F4010000"));
    assert_eq!(table[32..], hex("03000000 00 B1EA928F"));
    // The frames are plain zstd, and the table is a frame that zstd skips.
    assert_eq!(zstd::decode_all(&raw[0x20 + metadata_size..]).unwrap(), data);

    let metadata = z3ds_metadata(&raw).unwrap().unwrap();
    assert_eq!(metadata.get("maxframesize"), Some(&b"1000"[..]));
    assert!(metadata.get("compressor").is_some());
    assert_eq!(metadata.get("date").unwrap().len(), 20);
    assert_eq!(z3ds_inner_magic(&raw).unwrap(), Some(*b"NCSD"));
    assert_eq!(z3ds_inner_magic(&data).unwrap(), None);
    assert_eq!(z3ds_inner_magic(&b"Z3DS".to_vec()).unwrap(), None);
    assert!(open_z3ds(memory(&data)).unwrap().is_none());
    let mut other_version = raw.clone();
    other_version[8] = 2;
    assert!(open_z3ds(memory(&other_version)).unwrap().is_none());

    // The size in the header says where the frames end, so something may follow.
    let mut longer = raw.clone();
    longer.extend([1; 100]);
    assert_eq!(all_of(&*open(&longer)).unwrap(), data);
    // 0 is a header of a writer that did not get to the end, and still fine if the table is there.
    let mut no_size = raw.clone();
    no_size[0x10..0x18].fill(0);
    assert_eq!(all_of(&*open(&no_size)).unwrap(), data);
}

/// Made by the seekable format of zstd itself, with checksums, which the C++ reads but does not write.
#[test]
fn z3ds_with_checksums() {
    let raw =
        hex("5A3344534E43534401002000000000002F01000000000000580200000000000028B52FFD00003D0200140200000306090C0F \
        1215181B1E2124272A2D303336393C3F4245484B4E51545454541C100043C60D3664DC6043C60D3664DC6043C60D3664DC60 \
        43C60D3664DC6043C60DBBDA28B52FFD0000DD01006402545454575A5D606366696C6F7275787B7E8184878A8D909396999C \
        9FA2A5A8A8A8A8A8A8A8AB1B140003724C8EC9313926C7E4981C9363728928B52FFD00004502002402ABABAEB1B4B7BABDC0 \
        C3C6C9CCCFD2D5D8DBDEE1E4E7EAEDF0F3F6F9FCFFFFFFFFFF1C100043C60D3664DC6043C60D3664DC6043C60D3664DC6043 \
        C60D3664DC6043C60D0BDA28B52FFD20000100005E2A4D183900000050000000C8000000B21405B144000000C8000000C9EC \
        239A51000000C8000000CA6EF410090000000000000099E9D8510400000080B1EA928F");
    let data: Vec<u8> = (0..600).map(|i| (i / 7 * 3) as u8).collect();
    assert_eq!(all_of(&*open(&raw)).unwrap(), data);
    let mut out = [0; 10];
    open(&raw).read_exact_at(395, &mut out).unwrap();
    assert_eq!(out, data[395..405]);
    // The checksum of the second of four frames.
    let mut damaged = raw.clone();
    let at = raw.len() - 9 - 3 * 12 + 8;
    damaged[at] ^= 1;
    let file = open(&damaged);
    assert!(file.read_at(0, &mut [0; 200]).is_ok());
    assert!(file.read_at(0, &mut [0; 400]).is_err());
    assert!(file.read_at(400, &mut [0; 200]).is_ok());
}

/// Counts what is read of it.
struct Counted(Vec<u8>, AtomicU64);
impl RandomRead for Counted {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
        self.1.fetch_add(out.len() as u64, Ordering::Relaxed);
        self.0.read_at(offset, out)
    }
}

#[test]
fn z3ds_goes_on_where_it_was() {
    let data = noise(1 << 20, 8);
    let raw = z3ds(&data, 1 << 20);
    let counted = Arc::new(Counted(raw, AtomicU64::new(0)));
    let file = open_z3ds(counted.clone()).unwrap().unwrap();
    counted.1.store(0, Ordering::Relaxed);
    // Two that read one large frame from front to back, one behind the other.
    let mut out = vec![0; 4096];
    for at in (0..data.len() / 2).step_by(4096) {
        for at in [at + data.len() / 2, at] {
            file.read_exact_at(at as u64, &mut out).unwrap();
            assert!(out == data[at..at + 4096]);
        }
    }
    assert!(counted.1.load(Ordering::Relaxed) < 2 * counted.len());
}

#[test]
fn z3ds_goes_on_although_another_reads_many_frames() {
    let data = noise(1 << 20, 9);
    let counted = Arc::new(Counted(z3ds(&data, 1 << 16), AtomicU64::new(0)));
    let file = open_z3ds(counted.clone()).unwrap().unwrap();
    let read = |at: usize, len: usize| {
        let mut out = vec![0; len];
        file.read_exact_at(at as u64, &mut out).unwrap();
        assert!(out == data[at..at + len]);
    };
    let paused = [0, 1, 2].map(|frame| (frame << 16) + 1000);
    paused.iter().for_each(|at| read(*at, 1000));
    (4 << 16..data.len()).step_by(4096).for_each(|at| read(at, 4096));
    // Each still has the rest of its frame in memory.
    counted.1.store(0, Ordering::Relaxed);
    paused.iter().for_each(|at| read(at + 1000, 1000));
    assert_eq!(counted.1.load(Ordering::Relaxed), 0);
}

/// "Z3DSReadIOFile concurrent OpenCopy over dup'd fd:// handles" of the C++ tests.
#[test]
fn z3ds_with_many_readers() {
    const FRAME_SIZE: usize = 16 * 1024;
    let folder = Folder::new("readers");
    let data = text(512 * 1024);
    let path = folder.write("sample.zcci", &z3ds(&data, FRAME_SIZE));
    let holder = HostFile::open(&path, OpenMode::Read).unwrap();
    #[cfg(unix)]
    let path = PathBuf::from(format!("fd://{}", std::os::fd::AsRawFd::as_raw_fd(holder.file())));
    let shared = open_z3ds(open_random(&path).unwrap()).unwrap().unwrap();
    let stop = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        // Moves the position that all duplicates of a descriptor share.
        scope.spawn(|| {
            let mut sibling = holder.file();
            while !stop.load(Ordering::Relaxed) {
                io::Seek::seek(&mut sibling, io::SeekFrom::End(0)).unwrap();
                io::Seek::seek(&mut sibling, io::SeekFrom::Start(0)).unwrap();
                sibling.read_exact(&mut [0; 64]).unwrap();
            }
        });
        let workers: Vec<_> = (0..6)
            .map(|seed| {
                // Some of their own, some shared.
                let own = open_z3ds(open_random(&path).unwrap()).unwrap().unwrap();
                let file = if seed % 2 == 0 { shared.clone() } else { own };
                let data = &data;
                scope.spawn(move || {
                    let mut random = Random(seed + 1);
                    (0..400).all(|_| {
                        let at = random.below(data.len() - 1);
                        let len = (1 + random.below(2 * FRAME_SIZE)).min(data.len() - at);
                        let mut out = vec![0; len];
                        file.read_exact_at(at as u64, &mut out).is_ok() && out == data[at..at + len]
                    })
                })
            })
            .collect();
        let fine = workers.into_iter().map(|worker| worker.join().unwrap_or(false)).collect::<Vec<_>>();
        stop.store(true, Ordering::Relaxed);
        assert_eq!(fine, [true; 6]);
    });
}

#[test]
fn z3ds_that_is_damaged_does_no_harm() {
    let data = text(5000);
    let raw = z3ds(&data, 1000);
    for len in 0x20..raw.len() {
        assert!(open_z3ds(memory(&raw[..len])).is_err(), "{len}");
    }
    let mut random = Random(3);
    for _ in 0..20_000 {
        let mut damaged = raw.clone();
        for _ in 0..1 + random.below(3) {
            // The header, the table or anywhere.
            let at = match random.below(3) {
                0 => random.below(0x20),
                1 => damaged.len() - 1 - random.below(60),
                _ => random.below(damaged.len()),
            };
            damaged[at] = [0, 0xFF, random.next() as u8][random.below(3)];
        }
        let _ = z3ds_metadata(&damaged);
        if let Ok(Some(file)) = open_z3ds(memory(&damaged)) {
            for _ in 0..4 {
                let mut out = vec![0; random.below(3000)];
                let _ = file.read_at(random.below(6000) as u64, &mut out);
            }
        }
    }

    // Frames and table that do not agree.
    let table = raw.len() - (8 + 6 * 8 + 9);
    let entry = table + 8;
    for change in [-1, 1] {
        let mut damaged = raw.clone();
        let size = 1000 + change;
        damaged[entry + 4..entry + 8].copy_from_slice(&(size as u32).to_le_bytes());
        let file = open(&damaged);
        assert!(file.read_at(0, &mut vec![0; size as usize]).is_err());
    }
}

/// The C++ ends the program.
#[test]
fn z3ds_in_z3ds_is_refused() {
    let raw = z3ds(&z3ds(b"content", 1000), 1000);
    let outer = open(&raw);
    assert_eq!(outer.layers(), [FileLayer::Z3ds]);
    assert!(open_z3ds(outer).is_err());
}

#[test]
fn z3ds_writer_stays_failed() {
    /// Full after so many bytes.
    struct Small(Cursor<Vec<u8>>);
    impl Write for Small {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if self.0.position() as usize + data.len() > 200_000 {
                return Err(io::ErrorKind::StorageFull.into());
            }
            self.0.write(data)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl io::Seek for Small {
        fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
            self.0.seek(to)
        }
    }
    let mut writer = Z3dsWriter::new(Small(Cursor::default()), *b"NCSD", 1000).unwrap();
    assert_eq!(writer.write_all(&noise(300_000, 1)).unwrap_err().kind(), io::ErrorKind::StorageFull);
    assert!(writer.write_all(b"x").is_err());
    assert!(writer.finish().is_err());
    assert!(Z3dsWriter::new(Cursor::new(Vec::new()), *b"NCSD", (1 << 30) + 1).is_err());
}

#[test]
fn metadata() {
    let mut metadata = Z3dsMetadata::default();
    assert!(metadata.to_bytes().is_empty());
    assert_eq!(Z3dsMetadata::parse(&[]), metadata);
    metadata.add("name", "value");
    metadata.add("name", "another");
    metadata.add("b", [1, 2, 3]);
    let raw = metadata.to_bytes();
    assert_eq!(raw, b"\x01\x01\x01\x03\0b\x01\x02\x03\x01\x04\x05\0namevalue\0\0\0\0");
    assert_eq!(Z3dsMetadata::parse(&raw), metadata);
    // Another version, an item of another type, and data that is cut off.
    assert_eq!(Z3dsMetadata::parse(&[&[2], &raw[1..]].concat()), Z3dsMetadata::default());
    let parsed = Z3dsMetadata::parse(&[b"\x01\x07\x02\x01\0xxx", &raw[1..]].concat());
    assert_eq!(parsed, metadata);
    for len in 0..raw.len() {
        assert!(Z3dsMetadata::parse(&raw[..len]).iter().all(|(name, value)| metadata.get(name) == Some(value)));
    }
    let mut long = Z3dsMetadata::default();
    long.add(&"n".repeat(300), vec![7; 70_000]);
    assert_eq!(Z3dsMetadata::parse(&long.to_bytes()).get(&"n".repeat(255)), Some(&[7; 65535][..]));
    assert_eq!(metadata.remove("b"), Some(vec![1, 2, 3]));
}

#[test]
fn files_are_compressed_and_decompressed() {
    let folder = Folder::new("whole");
    let data = [text(1_500_000), noise(700_000, 2)].concat();
    let packed = folder.0.join("game.zcci");
    let mut extra = Z3dsMetadata::default();
    extra.add("titleinfo", [1, 2, 3]);
    extra.add("date", "never");
    let mut calls = Vec::new();
    compress_z3ds_with(&data, &packed, *b"NCSD", &extra, &mut |done, total| {
        calls.push((done, total));
        true
    })
    .unwrap();
    assert!(calls.is_sorted() && calls.last() == Some(&(data.len() as u64, data.len() as u64)));

    let file = open_random(&packed).unwrap();
    assert!(file.len() < data.len() as u64);
    let metadata = z3ds_metadata(&*file).unwrap().unwrap();
    assert_eq!(metadata.get("titleinfo"), Some(&[1, 2, 3][..]));
    assert_eq!(metadata.get("maxframesize"), Some(&b"262144"[..]));
    assert_ne!(metadata.get("date"), Some(&b"never"[..]));
    assert_eq!(open_z3ds(file.clone()).unwrap().unwrap().layers(), [FileLayer::Z3ds, FileLayer::Host]);

    let plain = folder.0.join("game.cci");
    decompress_z3ds(file.clone(), &plain, &mut go_on).unwrap();
    assert!(std::fs::read(&plain).unwrap() == data);

    // What is wrong leaves the old file, and cancelling too.
    let kind = |result: io::Result<()>| result.unwrap_err().kind();
    assert_eq!(kind(compress_z3ds(&*file, &plain, *b"NCSD", &mut go_on)), io::ErrorKind::InvalidInput);
    assert_eq!(kind(decompress_z3ds(memory(&data), &plain, &mut go_on)), io::ErrorKind::InvalidInput);
    assert_eq!(kind(decompress_z3ds(file, &plain, &mut |_, _| false)), io::ErrorKind::Interrupted);
    assert!(std::fs::read(&plain).unwrap() == data);
    assert_eq!(std::fs::read_dir(&folder.0).unwrap().count(), 2);

    compress_z3ds(&vec![5; 10], &packed, *b"CIA\0", &mut go_on).unwrap();
    let metadata = z3ds_metadata(&*open_random(&packed).unwrap()).unwrap().unwrap();
    assert_eq!(metadata.get("maxframesize"), Some(&b"33554432"[..]));
}

#[test]
fn a_part_of_a_file() {
    let file = memory(b"0123456789");
    let part = sub_file(file.clone(), 2, 5).unwrap();
    assert_eq!(all_of(&*part).unwrap(), b"23456");
    let mut out = [0; 4];
    assert_eq!(part.read_at(3, &mut out).unwrap(), 2);
    assert_eq!(out, *b"56\0\0");
    assert_eq!(part.read_at(5, &mut out).unwrap(), 0);
    assert_eq!(part.read_at(u64::MAX, &mut out).unwrap(), 0);
    assert_eq!(part.layers(), [FileLayer::Range]);
    assert!(sub_file(file.clone(), 10, 0).is_ok());
    for (offset, len) in [(0, 11), (10, 1), (11, 0), (2, u64::MAX), (u64::MAX, 2)] {
        assert!(sub_file(file.clone(), offset, len).is_err());
    }
}

/// Made by the `tar` crate.
fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = ::tar::Builder::new(Vec::new());
    for (name, data) in files {
        let mut header = ::tar::Header::new_ustar();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(::tar::EntryType::Regular);
        builder.append_data(&mut header, name, *data).unwrap();
    }
    builder.into_inner().unwrap()
}
fn names(raw: &[u8]) -> Vec<String> {
    let archive = TarArchive::open(memory(raw)).unwrap().unwrap();
    archive.files().iter().map(|file| file.name.clone()).collect()
}

#[test]
fn tar_reads_what_others_write() {
    let long = noise(1500, 4);
    let raw = archive(&[("metadata", b"m"), (".hidden", b"h"), ("a.cci", &long), ("empty", b"")]);
    let archive_ = TarArchive::open(memory(&raw)).unwrap().unwrap();
    assert_eq!(names(&raw), ["metadata", "a.cci", "empty"]);
    assert_eq!(archive_.files()[1], TarFile { name: "a.cci".into(), position: 5 * 512, size: 1500 });
    let file = archive_.open_file("a.cci").unwrap();
    assert_eq!(all_of(&*file).unwrap(), long);
    assert_eq!(file.layers(), [FileLayer::Tar]);
    assert_eq!(archive_.open_file(".hidden").err().unwrap().kind(), io::ErrorKind::NotFound);
    assert_eq!(all_of(&*open_in_tar(memory(&raw), "metadata").unwrap()).unwrap(), b"m");
    for name in ["../a.cci", "/a.cci", "missing"] {
        assert!(open_in_tar(memory(&raw), name).is_err());
    }

    // 50 files at most, whatever comes after them.
    let many: Vec<String> = (0..60).map(|i| format!("file {i}")).collect();
    let mut raw = archive(&many.iter().map(|name| (name.as_str(), &b"x"[..])).collect::<Vec<_>>());
    raw[55 * 1024] ^= 1;
    assert_eq!(names(&raw), many[..50]);
}

#[test]
fn tar_that_is_damaged_has_no_files() {
    let raw = archive(&[("one", b"1"), ("two", &[2; 600])]);
    assert_eq!(names(&raw), ["one", "two"]);
    for no_tar in [&raw[..511], &[0; 1024], &z3ds(b"content", 1000), &[]] {
        assert!(TarArchive::open(memory(no_tar)).unwrap().is_none());
    }
    // Without its end, with a damaged second header, and with a file that is cut off.
    assert!(names(&raw[..1024 + 512 + 1024]).is_empty());
    let mut damaged = raw.clone();
    damaged[1024] ^= 1;
    assert!(names(&damaged).is_empty());
    assert!(names(&raw[..1024 + 512 + 599]).is_empty());
    assert!(names(&archive(&[("same", b"1"), ("same", b"2")])).is_empty());
    // Sizes that wrap around.
    for size in [&b"\x80\0\0\0\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF"[..], b"\x80\0\0\0\x7F\xFF\xFF\xFF\xFF\xFF\xFF\xFF"] {
        let mut damaged = raw.clone();
        damaged[124..136].copy_from_slice(size);
        let header = ::tar::Header::from_byte_slice(&damaged[..512]);
        let sum: u32 = header
            .as_bytes()
            .iter()
            .enumerate()
            .map(|(i, b)| if (148..156).contains(&i) { 32 } else { *b as u32 })
            .sum();
        damaged[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        assert!(names(&damaged).is_empty());
    }
}

#[test]
fn bundles_are_made_and_unpacked() {
    let folder = Folder::new("bundle");
    let data = noise(1_100_000, 6);
    let files = [
        (folder.write("in1", &data), "Game - Title.zcci".to_owned()),
        (folder.write("in2", b""), "empty".to_owned()),
        (folder.write("in3", b"three"), "a:b/c.cia".to_owned()),
    ];
    let bundle = folder.0.join("game.bcci");
    let mut metadata = Z3dsMetadata::default();
    metadata.add("mainfile", "Game - Title.zcci");
    let mut last = (0, 0);
    let mut progress = |done, total| {
        assert!(done >= last.0);
        last = (done, total);
        true
    };
    create_tar(&bundle, &files, metadata, &mut progress).unwrap();
    assert_eq!(last, (1_100_005, 1_100_005));

    // As the `tar` crate sees it.
    let mut archive = ::tar::Archive::new(std::fs::File::open(&bundle).unwrap());
    let mut seen = Vec::new();
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        assert_eq!(entry.header().mode().unwrap(), 0o664);
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        seen.push((String::from_utf8(entry.path_bytes().into_owned()).unwrap(), data));
    }
    let metadata = Z3dsMetadata::parse(&seen.remove(0).1);
    assert_eq!(metadata.get("mainfile"), Some(&b"Game - Title.zcci"[..]));
    assert!(metadata.get("bundler").is_some() && metadata.get("date").is_some());
    let expected = [("Game - Title.zcci", &data[..]), ("empty", b""), ("a:b/c.cia", b"three")];
    assert!(seen.iter().map(|(name, data)| (name.as_str(), &data[..])).eq(expected));

    let out = folder.0.join("out");
    extract_tar(&out, open_random(&bundle).unwrap(), &mut go_on).unwrap();
    assert!(std::fs::read(out.join("Game - Title.zcci")).unwrap() == data);
    assert_eq!(std::fs::read(out.join("a_b_c.cia")).unwrap(), b"three");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 4);
    assert!(extract_tar(&out, memory(&data), &mut go_on).is_err());

    let new = folder.0.join("new");
    assert!(create_tar(&new, &files, Z3dsMetadata::default(), &mut |_, _| false).is_err());
    let long = [(files[2].0.clone(), "x".repeat(101))];
    assert!(create_tar(&new, &long, Z3dsMetadata::default(), &mut go_on).is_err());
    let missing = [(folder.0.join("missing"), "x".to_owned())];
    assert!(create_tar(&new, &missing, Z3dsMetadata::default(), &mut go_on).is_err());
    assert!(!new.exists());
}

#[test]
fn sizes_of_large_files_in_tar() {
    // As GNU tar and microtar write them: octal up to 8 GiB, then binary.
    for size in [0, 1, (1 << 33) - 1, 1 << 33, 0x1234_5678_9ABC] {
        assert_eq!(tar::header_size_there_and_back(size), size);
    }
}

#[test]
fn dates() {
    for (seconds, text) in [
        (0, "1970-01-01T00:00:00Z"),
        (951_782_399, "2000-02-28T23:59:59Z"),
        (951_782_400, "2000-02-29T00:00:00Z"),
        (1_000_000_000, "2001-09-09T01:46:40Z"),
        (1_798_761_599, "2026-12-31T23:59:59Z"),
        (4_107_542_400, "2100-03-01T00:00:00Z"),
    ] {
        assert_eq!(utc_text(seconds), text);
    }
}
