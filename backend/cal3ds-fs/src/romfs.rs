// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/file_sys (romfs_reader, ivfc_archive).
// Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-romfs-layered-patch`: RomFS reader with page cache, IVFC archive, LayeredFS, IPS and BPS patches.
//!
//! RomFS as a byte source, and the IVFC archive that `fs:USER` shows it as.
//!
//! States hold none of this: who owns an open file opens it again by its path, or keeps it (`archive.rs`). So the system
//! archives that come with the emulator are not in a state either, for which the C++ has `BuiltInRomFS`.

use crate::archive::{
    Archive, ArchiveDirectory, ArchiveFile, ArchivePath, DEBUG_ROMFS_NS_PER_BYTE, Delays, DirEntry, Mode,
};
use crate::layered;
use cal3ds_api::{ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KResult, ResultCode};
use cal3ds_common::files::RandomRead;
use cal3ds_common::host::LruCache;
use parking_lot::Mutex;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Several sessions read at once, and Run-Ahead asks whether a read would touch the disk.
///
/// Offsets are from the header of the tables (level 3 of the IVFC tree).
pub trait RomFs: Send + Sync {
    fn size(&self) -> u64;
    /// Fewer bytes than asked for only at the end, or if the host cannot read.
    fn read(&self, offset: u64, out: &mut [u8]) -> usize;
    /// Reads take real time and go to a worker; those that are cached do not.
    fn allows_cached_reads(&self) -> bool {
        false
    }
    fn is_cached(&self, offset: u64, len: usize) -> bool {
        false
    }
}

/// One in memory, for the system archives that come with the emulator (`IVFCFileInMemory`). It is read at once.
impl RomFs for Vec<u8> {
    fn size(&self) -> u64 {
        self.len() as u64
    }
    fn read(&self, offset: u64, out: &mut [u8]) -> usize {
        read_slice(self, offset, out)
    }
}
impl RomFs for &'static [u8] {
    fn size(&self) -> u64 {
        self.len() as u64
    }
    fn read(&self, offset: u64, out: &mut [u8]) -> usize {
        read_slice(self, offset, out)
    }
}
fn read_slice(data: &[u8], offset: u64, out: &mut [u8]) -> usize {
    let data = usize::try_from(offset).ok().and_then(|offset| data.get(offset..)).unwrap_or_default();
    let len = data.len().min(out.len());
    out[..len].copy_from_slice(&data[..len]);
    len
}

pub fn from_file(file: Arc<dyn RandomRead>) -> Arc<dyn RomFs> {
    let make = || Page { data: Box::new([0; PAGE_SIZE]), valid: 0 };
    Arc::new(DirectRomFs { file, cache: Mutex::new(LruCache::new(PAGE_COUNT, make)) })
}

/// 32 pages of 8 KiB, 256 KiB in all.
const PAGE_SIZE: usize = 1 << 13;
const PAGE_COUNT: usize = 32;

struct Page {
    data: Box<[u8; PAGE_SIZE]>,
    /// Less than a page at the end of the file.
    valid: usize,
}

/// `DirectRomFSReader`. The C++ has a second lock for files that are decrypted or unpacked, which have a position there. A
/// [`RandomRead`] has none.
struct DirectRomFs {
    file: Arc<dyn RandomRead>,
    /// Never held while the file is read: a slow read must not block those that are cached, nor `is_cached`.
    cache: Mutex<LruCache<u64, Page>>,
}

impl DirectRomFs {
    /// `len` without what is behind the end of the file.
    fn clamp(&self, offset: u64, len: usize) -> usize {
        self.file.len().saturating_sub(offset).min(len as u64) as usize
    }
    fn read_file(&self, offset: u64, out: &mut [u8]) -> std::io::Result<usize> {
        self.file.read_at(offset, out).inspect_err(|error| log::error!("RomFS: no data at {offset:#x}: {error}"))
    }
}

impl RomFs for DirectRomFs {
    fn size(&self) -> u64 {
        self.file.len()
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> usize {
        let len = self.clamp(offset, out.len());
        let out = &mut out[..len];
        // Bigger reads will hardly come again.
        if len > PAGE_SIZE {
            return self.read_file(offset, out).unwrap_or(0);
        }
        let mut done = 0;
        while done < len {
            let at = offset + done as u64;
            let in_page = (at % PAGE_SIZE as u64) as usize;
            let page = at - in_page as u64;
            let wanted = (len - done).min(PAGE_SIZE - in_page);
            let mut copy = |data: &[u8; PAGE_SIZE], valid: usize| {
                let from = &data[..valid].get(in_page..).unwrap_or_default();
                let copied = from.len().min(wanted);
                out[done..done + copied].copy_from_slice(&from[..copied]);
                copied
            };

            let hit = self.cache.lock().get(&page).map(|entry| copy(&entry.data, entry.valid));
            let copied = match hit {
                Some(copied) => copied,
                None => {
                    let mut data = [0; PAGE_SIZE];
                    // The C++ keeps a page that could not be read, as an empty one.
                    let Ok(valid) = self.read_file(page, &mut data) else { break };
                    let mut cache = self.cache.lock();
                    // Another thread may have been faster.
                    let (present, entry) = cache.request(page);
                    if !present {
                        *entry.data = data;
                        entry.valid = valid;
                    }
                    drop(cache);
                    copy(&data, valid)
                }
            };
            done += copied;
            if copied < wanted {
                break;
            }
        }
        done
    }

    fn allows_cached_reads(&self) -> bool {
        true
    }

    fn is_cached(&self, offset: u64, len: usize) -> bool {
        if len > PAGE_SIZE {
            return false;
        }
        let len = self.clamp(offset, len) as u64;
        if len == 0 {
            return true;
        }
        let page = |at: u64| at - at % PAGE_SIZE as u64;
        let cache = self.cache.lock();
        // At most a page long, so it touches the pages of its two ends only.
        cache.contains(&page(offset)) && cache.contains(&page(offset + len - 1))
    }
}

/// `RomFSDelayGenerator`: what [`file`] gets for the RomFS of a title. `game_card_timing` is the setting
/// `game_card_read_timing`.
///
/// The numbers of [`Delays::DEFAULT`] are from a test that read the start of its own RomFS over and over, from a title
/// installed on the SD card: about 10 MB a second. A game card gives about 2 MB a second, and a game can depend on it.
/// Ridge Racer 3D's loader drops queued files when a read is done within one pass of its main loop.
pub fn romfs_delays(game_card_timing: bool) -> Delays {
    let read_ns_per_byte = if game_card_timing { 450.0 } else { Delays::DEFAULT.read_ns_per_byte };
    Delays { read_ns_per_byte, ..Delays::DEFAULT }
}

/// `IVFCArchive`: every path is the whole image, and nothing can be changed. `delays` are those of the archive; its files
/// have [`Delays::DEFAULT`].
pub fn archive(romfs: Arc<dyn RomFs>, delays: Delays) -> Box<dyn Archive> {
    Box::new(IvfcArchive { romfs, delays })
}
/// `IVFCFile` and `IVFCFileInMemory`: the whole image as a file.
pub fn file(romfs: Arc<dyn RomFs>, delays: Delays) -> Box<dyn ArchiveFile> {
    Box::new(IvfcFile { romfs, delays })
}
/// Unpacks to a folder, without the patches or replacements of a mod folder unless `romfs` has them.
pub fn dump(romfs: Arc<dyn RomFs>, to: &Path) -> std::io::Result<()> {
    layered::dump(&*romfs, to)
}

struct IvfcArchive {
    romfs: Arc<dyn RomFs>,
    delays: Delays,
}
/// The error codes were not checked on a console.
impl Archive for IvfcArchive {
    fn name(&self) -> String {
        "IVFC".into()
    }
    fn open_file(&self, path: &ArchivePath, mode: Mode, attributes: u32) -> KResult<Box<dyn ArchiveFile>> {
        Ok(file(self.romfs.clone(), Delays::DEFAULT))
    }
    fn open_directory(&self, path: &ArchivePath) -> KResult<Box<dyn ArchiveDirectory>> {
        Ok(Box::new(IvfcDirectory))
    }
    fn delete_file(&self, path: &ArchivePath) -> KResult {
        log::error!("IVFC archive: cannot delete the file {path:?}");
        Err(ResultCode::new(
            ErrorDescription::NoData as u32,
            ErrorModule::FS,
            ErrorSummary::Canceled,
            ErrorLevel::Status,
        ))
    }
    fn rename_file(&self, from: &ArchivePath, to: &ArchivePath) -> KResult {
        log::error!("IVFC archive: cannot rename the file {from:?}");
        Err(ResultCode::UNKNOWN)
    }
    fn delete_directory(&self, path: &ArchivePath, recursively: bool) -> KResult {
        log::error!("IVFC archive: cannot delete the directory {path:?}");
        Err(ResultCode::UNKNOWN)
    }
    fn create_file(&self, path: &ArchivePath, size: u64, attributes: u32) -> KResult {
        log::error!("IVFC archive: cannot create the file {path:?}");
        Err(ResultCode::new(
            ErrorDescription::NotAuthorized as u32,
            ErrorModule::FS,
            ErrorSummary::NotSupported,
            ErrorLevel::Permanent,
        ))
    }
    fn create_directory(&self, path: &ArchivePath, attributes: u32) -> KResult {
        log::error!("IVFC archive: cannot create the directory {path:?}");
        Err(ResultCode::UNKNOWN)
    }
    fn rename_directory(&self, from: &ArchivePath, to: &ArchivePath) -> KResult {
        log::error!("IVFC archive: cannot rename the directory {from:?}");
        Err(ResultCode::UNKNOWN)
    }
    fn free_bytes(&self) -> u64 {
        log::warn!("IVFC archive: asked for its free space");
        0
    }
    fn open_delay_ns(&self) -> u64 {
        self.delays.open_ns
    }
}

/// `delays` with what [`DEBUG_ROMFS_NS_PER_BYTE`] has.
fn with_slope(delays: Delays, tried: u32) -> Delays {
    match tried {
        0 => delays,
        tried => Delays { read_ns_per_byte: tried.into(), ..delays },
    }
}

struct IvfcFile {
    romfs: Arc<dyn RomFs>,
    delays: Delays,
}
impl ArchiveFile for IvfcFile {
    fn read(&self, offset: u64, out: &mut [u8]) -> KResult<usize> {
        Ok(self.romfs.read(offset, out))
    }
    fn write(&self, offset: u64, data: &[u8], flush: bool, update_time: bool) -> KResult<usize> {
        // The code of the console is not known.
        log::error!("IVFC file: cannot be written to");
        Ok(0)
    }
    fn size(&self) -> u64 {
        self.romfs.size()
    }
    fn set_size(&self, size: u64) -> bool {
        log::error!("IVFC file: cannot be resized");
        false
    }
    fn delays(&self) -> Delays {
        with_slope(self.delays, DEBUG_ROMFS_NS_PER_BYTE.load(Ordering::Relaxed))
    }
    fn is_slow(&self) -> bool {
        self.romfs.allows_cached_reads()
    }
    fn is_cached(&self, offset: u64, len: usize) -> bool {
        self.romfs.is_cached(offset, len)
    }
}

struct IvfcDirectory;
impl ArchiveDirectory for IvfcDirectory {
    fn read(&mut self, out: &mut [DirEntry]) -> usize {
        0
    }
}

#[cfg(test)]
#[path = "artic/fake_server.rs"]
mod fake_server;
#[cfg(test)]
mod tests {
    use super::fake_server::{FakeServer, Reply};
    use super::*;
    use cal3ds_api::code_of;
    use cal3ds_net::artic::{Callbacks, Client, Parameter};
    use std::io;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::sync::mpsc;
    use std::time::Duration;

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 131 + 17 + i / 256 * 7) as u8).collect()
    }
    /// Counts reads, and fails when told to.
    struct Source {
        data: Vec<u8>,
        reads: AtomicUsize,
        broken: AtomicBool,
    }
    impl RandomRead for Source {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }
        fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            if self.broken.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            Ok(read_slice(&self.data, offset, out))
        }
    }
    fn source(len: usize) -> (Arc<Source>, Arc<dyn RomFs>) {
        let source =
            Arc::new(Source { data: pattern(len), reads: AtomicUsize::new(0), broken: AtomicBool::new(false) });
        (source.clone(), from_file(source))
    }

    /// The C++ test "DirectRomFSReader CacheReady accuracy and concurrent thread-safety".
    #[test]
    fn cache_answers_and_threads() {
        const TOTAL: usize = 320 * 1024 + 137;
        let (source, romfs) = source(TOTAL);
        let truth = &source.data;
        assert!(romfs.allows_cached_reads());
        assert!(romfs.is_cached(0, 0));
        assert!(romfs.is_cached(TOTAL as u64, 64));
        assert!(!romfs.is_cached(0, 8193));

        assert!(!romfs.is_cached(0x1F00, 0x200));
        let mut out = [0; 0x200];
        assert_eq!(romfs.read(0x1F00, &mut out), 0x200);
        assert_eq!(out, truth[0x1F00..0x2100]);
        assert!(romfs.is_cached(0x1F00, 0x200));
        assert!(romfs.is_cached(0, 0x2000));
        assert!(romfs.is_cached(0x2000, 0x2000));
        assert!(!romfs.is_cached(0x4000, 0x10));

        let mut out = [0; 256];
        assert_eq!(romfs.read(TOTAL as u64 - 50, &mut out), 50);
        assert_eq!(out[..50], truth[TOTAL - 50..]);

        std::thread::scope(|scope| {
            for thread in 1..=4u32 {
                let romfs = &romfs;
                scope.spawn(move || {
                    let mut out = vec![0; 16384];
                    let mut random = 0x1001 * thread;
                    let mut next = || {
                        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        random as usize
                    };
                    for i in 0..300 {
                        let len = if i % 5 == 0 { 8193 + next() % 4096 } else { 1 + next() % 8192 };
                        let offset = next() % (TOTAL - 1);
                        let expected = len.min(TOTAL - offset);
                        romfs.is_cached(offset as u64, len);
                        assert_eq!(romfs.read(offset as u64, &mut out[..len]), expected);
                        assert!(out[..expected] == truth[offset..offset + expected]);
                    }
                });
            }
        });
    }

    #[test]
    fn pages_are_read_once_and_the_oldest_goes() {
        let (source, romfs) = source(40 * PAGE_SIZE);
        let reads = || source.reads.load(Ordering::Relaxed);
        let mut byte = [0];
        for page in 0..32 {
            romfs.read(page * PAGE_SIZE as u64, &mut byte);
        }
        assert_eq!(reads(), 32);
        // A whole page still goes through the cache.
        assert_eq!(romfs.read(0, &mut [0; PAGE_SIZE]), PAGE_SIZE);
        assert_eq!(reads(), 32);
        // Page 0 was used last, so page 1 makes room.
        romfs.read(32 * PAGE_SIZE as u64, &mut byte);
        assert!(romfs.is_cached(0, 1) && !romfs.is_cached(PAGE_SIZE as u64, 1));
        // A big read leaves the cache alone, and does not use it.
        assert_eq!(romfs.read(0, &mut [0; PAGE_SIZE + 1]), PAGE_SIZE + 1);
        assert_eq!(reads(), 34);
        assert!(!romfs.is_cached(PAGE_SIZE as u64, 1));
        assert_eq!(romfs.read(40 * PAGE_SIZE as u64, &mut byte), 0);
        assert_eq!(romfs.read(u64::MAX, &mut byte), 0);
        assert_eq!(reads(), 34);
    }

    #[test]
    fn a_failed_read_is_tried_again() {
        let (source, romfs) = source(3 * PAGE_SIZE);
        let mut out = [0; 16];
        romfs.read(0, &mut out);
        source.broken.store(true, Ordering::Relaxed);
        // What the first page has comes, the rest does not.
        assert_eq!(romfs.read(PAGE_SIZE as u64 - 8, &mut out), 8);
        assert_eq!(romfs.read(0, &mut [0; PAGE_SIZE + 1]), 0);
        assert!(!romfs.is_cached(PAGE_SIZE as u64, 1));
        source.broken.store(false, Ordering::Relaxed);
        assert_eq!(romfs.read(PAGE_SIZE as u64 - 8, &mut out), 16);
        assert_eq!(out, source.data[PAGE_SIZE - 8..PAGE_SIZE + 8]);
    }

    #[test]
    fn a_slow_read_blocks_no_cached_one() {
        /// The second page comes when the test says so.
        struct Slow(Mutex<mpsc::Receiver<()>>, mpsc::Sender<()>);
        impl RandomRead for Slow {
            fn len(&self) -> u64 {
                2 * PAGE_SIZE as u64
            }
            fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
                if offset != 0 {
                    self.1.send(()).unwrap();
                    self.0.lock().recv_timeout(Duration::from_secs(20)).expect("the cached read was blocked");
                }
                Ok(out.len())
            }
        }
        let (go, wait) = mpsc::channel();
        let (started, reading) = mpsc::channel();
        let romfs = from_file(Arc::new(Slow(Mutex::new(wait), started)));
        romfs.read(0, &mut [0]);
        std::thread::scope(|scope| {
            scope.spawn(|| assert_eq!(romfs.read(PAGE_SIZE as u64, &mut [0]), 1));
            reading.recv().unwrap();
            assert!(romfs.is_cached(0, 1) && !romfs.is_cached(PAGE_SIZE as u64, 1));
            assert_eq!(romfs.read(0, &mut [0]), 1);
            go.send(()).unwrap();
        });
    }

    /// As `fs:USER` reads the RomFS of a console: several sessions at once, each with a file of the IVFC archive.
    #[test]
    fn sessions_share_a_romfs_over_artic() {
        const TOTAL: usize = 0x2_0123;
        // Reads of more than 0x1000 bytes take several requests.
        const MAX_REQUEST: usize = 0x1100;
        let truth = pattern(TOTAL);
        let content = truth.clone();
        let server = FakeServer::start(MAX_REQUEST, move |request| match &request.method[..] {
            "FSUSER_OpenFileDirectly" => Reply::value(3i32),
            "FSFILE_GetSize" => Reply::value(TOTAL as u64),
            "FSFILE_Read" => {
                let [Parameter::I32(3), Parameter::I64(at), Parameter::I32(len)] = request.parameters[..] else {
                    panic!("{request:?}")
                };
                assert!(len as usize <= MAX_REQUEST - 0x100);
                let mut out = vec![0; len as usize];
                let len = read_slice(&content, at as u64, &mut out);
                out.truncate(len);
                Reply::Done(0, vec![out])
            }
            _ => Reply::Done(0, Vec::new()),
        });
        let client = Client::connect(&server.address, Callbacks::default()).unwrap();
        let archive = archive(crate::artic::romfs(&client, false).unwrap(), romfs_delays(false));
        std::thread::scope(|scope| {
            for thread in 1..=4u32 {
                let file = archive.open_file(&ArchivePath::Empty, Mode::READ_ONLY, 0).unwrap();
                assert!(file.is_slow() && file.size() == TOTAL as u64);
                let truth = &truth;
                scope.spawn(move || {
                    let mut out = vec![0; 0x5000];
                    let mut random = 0x1001 * thread;
                    let mut next = || {
                        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        (random >> 8) as usize
                    };
                    for i in 0..150 {
                        let len = 1 + next() % if i % 5 == 0 { 0x5000 } else { 0x2000 };
                        let offset = next() % TOTAL;
                        let expected = len.min(TOTAL - offset);
                        assert_eq!(file.read(offset as u64, &mut out[..len]), Ok(expected));
                        assert!(out[..expected] == truth[offset..offset + expected], "{offset:#x} {len:#x}");
                    }
                });
            }
        });
        // All of it fits in the pages, so what one session read is there for the next.
        let file = archive.open_file(&ArchivePath::Empty, Mode::READ_ONLY, 0).unwrap();
        file.read(0x1FF0, &mut [0; 0x20]).unwrap();
        drop(file);
        server.take_requests();
        let file = archive.open_file(&ArchivePath::Empty, Mode::READ_ONLY, 0).unwrap();
        let mut out = [0; 0x20];
        assert!(file.is_cached(0x1FF0, 0x20) && !file.is_cached(0, 0x2001));
        assert_eq!(file.read(0x1FF0, &mut out), Ok(0x20));
        assert_eq!(out, truth[0x1FF0..0x2010]);
        assert!(server.take_requests().is_empty());
        // The last one that lets go closes the file of the console.
        drop(archive);
        assert!(server.take_requests().is_empty());
        drop(file);
        assert_eq!(server.take_methods(), ["FSFILE_Close"]);
    }

    #[test]
    fn archive_and_files() {
        let (_, romfs) = source(100);
        let archive = archive(romfs.clone(), Delays { open_ns: 5, ..Delays::DEFAULT });
        let path = ArchivePath::Empty;
        assert_eq!((archive.name(), archive.free_bytes(), archive.open_delay_ns()), ("IVFC".into(), 0, 5));
        assert_eq!(archive.open_directory(&path).unwrap().read(&mut [bytemuck::Zeroable::zeroed()]), 0);
        assert_eq!(code_of(&archive.delete_file(&path)).0, 0xC920_47EF);
        assert_eq!(code_of(&archive.create_file(&path, 1, 0)).0, 0xD8C0_47EA);
        for result in [
            archive.rename_file(&path, &path),
            archive.delete_directory(&path, false),
            archive.delete_directory(&path, true),
            archive.create_directory(&path, 0),
            archive.rename_directory(&path, &path),
        ] {
            assert_eq!(code_of(&result), ResultCode::UNKNOWN);
        }

        let opened = archive.open_file(&path, Mode::READ_ONLY, 0).unwrap();
        let mut out = [0; 8];
        assert_eq!((opened.size(), opened.is_slow(), opened.is_cached(0, 8)), (100, true, false));
        assert_eq!(opened.read(96, &mut out).unwrap(), 4);
        assert_eq!(out[..4], pattern(100)[96..]);
        assert!(opened.is_cached(0, 8));
        assert_eq!(opened.write(0, &[1], true, true).unwrap(), 0);
        assert!(!opened.set_size(5));

        // In memory: at once, as for save data.
        let memory = file(Arc::new(pattern(100)), Delays::DEFAULT);
        assert_eq!((memory.size(), memory.is_slow(), memory.is_cached(0, 8)), (100, false, false));
        assert_eq!(memory.read(96, &mut out).unwrap(), 4);
        assert_eq!(memory.read(101, &mut out).unwrap(), 0);
        let fixed: &'static [u8] = b"abc";
        assert_eq!(file(Arc::new(fixed), Delays::DEFAULT).read(1, &mut out).unwrap(), 2);
        assert_eq!(out[..2], *b"bc");
    }

    #[test]
    fn delays_of_a_romfs() {
        let romfs: Arc<dyn RomFs> = Arc::new(Vec::new());
        for (card, slope) in [(false, 94), (true, 450)] {
            let delays = file(romfs.clone(), romfs_delays(card)).delays();
            assert_eq!(delays.open_ns, 9_438_006);
            for len in [0u64, 1, 178, 179, 854, 855, 0x8000, 0x10_0000] {
                assert_eq!(delays.read_ns(len as usize), (len * slope + 582_778).max(663_124), "{card} {len}");
            }
        }
        // Not by way of the global, which other tests read at the same time.
        assert_eq!(with_slope(romfs_delays(true), 1000).read_ns(1000), 1_582_778);
    }
}
