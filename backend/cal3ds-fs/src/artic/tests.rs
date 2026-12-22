// SPDX-License-Identifier: GPL-3.0-or-later
//! A fake console that keeps its files in memory. No data of any game is in it.

use super::fake_server::{FakeServer, Reply};
use super::*;
use crate::errors;
use bytemuck::Zeroable;
use cal3ds_net::artic::{Callbacks, Parameter};
use std::sync::mpsc;
use std::time::Duration;

/// 0x400 bytes of a file in each request.
const MAX_SIZE: usize = 0x500;
const EVENT: u32 = 1 << 2;

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 131 + 17 + i / 256 * 7) as u8).collect()
}
fn int(request: &Request, at: usize) -> i64 {
    match request.parameters[at] {
        Parameter::I8(value) => value.into(),
        Parameter::I32(value) => value.into(),
        Parameter::I64(value) => value,
        _ => panic!("parameter {at} of {request:?}"),
    }
}
fn bytes(request: &Request, at: usize) -> Vec<u8> {
    match &request.parameters[at] {
        Parameter::Buffer(data) => data.clone(),
        _ => panic!("parameter {at} of {request:?}"),
    }
}

/// Archive 7, and one file whose handle is 5.
type Disk = Arc<Mutex<BTreeMap<Vec<u8>, Vec<u8>>>>;
fn console(disk: Disk) -> impl FnMut(&Request) -> Reply + Send {
    let mut open = Vec::new();
    move |request| {
        let mut disk = disk.lock();
        let done = Reply::Done(0, Vec::new());
        match &request.method[..] {
            "FSUSER_OpenArchive" => Reply::value(7i64),
            "FSUSER_OpenFile" => {
                open = bytes(request, 1);
                if int(request, 2) & 4 != 0 {
                    disk.entry(open.clone()).or_default();
                }
                match disk.get(&open) {
                    Some(file) => {
                        let size = (file.len() as u64).to_le_bytes().to_vec();
                        Reply::Done(0, vec![5i32.to_le_bytes().to_vec(), size])
                    }
                    None => Reply::Done(errors::FILE_NOT_FOUND.0 as i32, Vec::new()),
                }
            }
            "FSUSER_DeleteFile" => match disk.remove(&bytes(request, 1)) {
                Some(_) => done,
                None => Reply::Done(errors::FILE_NOT_FOUND.0 as i32, Vec::new()),
            },
            "FSUSER_RenameFile" => {
                let file = disk.remove(&bytes(request, 1)).unwrap();
                disk.insert(bytes(request, 3), file);
                done
            }
            "FSUSER_CreateFile" => {
                disk.insert(bytes(request, 1), vec![0; int(request, 3) as usize]);
                done
            }
            "FSFILE_Read" => {
                let [at, len] = [1, 2].map(|i| int(request, i) as usize);
                assert!(len <= MAX_SIZE - 0x100);
                let file = disk[&open].get(at..).unwrap_or_default();
                Reply::Done(0, vec![file[..len.min(file.len())].to_vec()])
            }
            "FSFILE_Write" => {
                let (at, data) = (int(request, 1) as usize, bytes(request, 4));
                assert_eq!(data.len() as i64, int(request, 2));
                let file = disk.get_mut(&open).unwrap();
                file.resize(file.len().max(at + data.len()), 0);
                file[at..at + data.len()].copy_from_slice(&data);
                Reply::value(data.len() as i32)
            }
            "FSFILE_GetSize" => Reply::value(disk[&open].len() as u64),
            "FSFILE_SetSize" => {
                disk.get_mut(&open).unwrap().resize(int(request, 1) as usize, 0);
                done
            }
            _ => done,
        }
    }
}

fn connect(server: &FakeServer) -> (Arc<Client>, mpsc::Receiver<u64>, mpsc::Receiver<String>) {
    let (event, events) = mpsc::channel();
    let (error, errors) = mpsc::channel();
    let callbacks = Callbacks {
        error: Some(Box::new(move |text| drop(error.send(text.into())))),
        event: Some(Box::new(move |bits| _ = event.send(bits))),
        traffic: None,
    };
    (Client::connect(&server.address, callbacks).unwrap(), events, errors)
}
fn save_archive(client: &Arc<Client>, caches: &Arc<Caches>) -> Box<dyn Archive> {
    open_archive(client, ArchiveId::SaveData, &ArchivePath::Empty, EVENT, caches, false).unwrap()
}
/// A server with the file `/f`, and an archive on it.
fn with_file(data: &[u8]) -> (FakeServer, Disk, Box<dyn Archive>, mpsc::Receiver<u64>) {
    let disk: Disk = Arc::new(Mutex::new(BTreeMap::from([(artic_path(&"/f".into()), data.to_vec())])));
    let server = FakeServer::start(MAX_SIZE, console(disk.clone()));
    let (client, events, _) = connect(&server);
    let archive = save_archive(&client, &Arc::default());
    server.take_requests();
    (server, disk, archive, events)
}
/// Answers everything in the same way.
fn always(reply: impl Fn(&Request) -> Reply + Send + 'static) -> (FakeServer, Arc<Client>) {
    let server = FakeServer::start(MAX_SIZE, move |request| match &request.method[..] {
        "FSUSER_OpenArchive" => Reply::value(7i64),
        "FSUSER_OpenFile" => Reply::Done(0, vec![5i32.to_le_bytes().to_vec(), 0x10_0000u64.to_le_bytes().to_vec()]),
        "FSUSER_OpenDirectory" => Reply::value(6i32),
        _ => reply(request),
    });
    let (client, ..) = connect(&server);
    (server, client)
}
fn writable() -> Mode {
    Mode(0b111)
}

#[test]
fn requests_are_those_of_the_cpp() {
    let (server, client) = always(|_| Reply::Done(0, Vec::new()));
    let path = ArchivePath::Binary(vec![1, 2, 3, 4]);
    let archive = open_archive(&client, ArchiveId::ExtSaveData, &path, 0, &Arc::default(), false).unwrap();
    let (a, b): (ArchivePath, ArchivePath) = ("/a".into(), ArchivePath::Wide(vec![0x2F, 0x62]));
    let (a_path, b_path) = (artic_path(&a), artic_path(&b));
    let file = archive.open_file(&a, writable(), 1).unwrap();
    archive.delete_file(&a).unwrap();
    archive.rename_file(&a, &b).unwrap();
    archive.delete_directory(&a, false).unwrap();
    archive.delete_directory(&a, true).unwrap();
    archive.create_file(&a, 1 << 33, 2).unwrap();
    archive.create_directory(&a, 3).unwrap();
    archive.rename_directory(&a, &b).unwrap();
    let directory = archive.open_directory(&b).unwrap();
    assert_eq!(archive.free_bytes(), 0);
    let mut out = [9; 3];
    archive.control(0xFFFF_0001, &[1, 2], &mut out).unwrap();
    assert_eq!(out, [9; 3]);
    archive.set_secure_value(4, u64::MAX, true).unwrap();
    assert_eq!(archive.secure_value(4), Err(ResultCode::UNKNOWN));
    file.flush();
    assert!(file.set_size(77));
    drop((file, directory));
    archive.close();
    drop(archive);

    let on = |method: &str| Request::new(method).i64(7);
    let expected = [
        Request::new("FSUSER_OpenArchive").i32(6).buffer(artic_path(&path)),
        on("FSUSER_OpenFile").buffer(&a_path[..]).i32(7).i32(1),
        on("FSUSER_DeleteFile").buffer(&a_path[..]),
        on("FSUSER_RenameFile").buffer(&a_path[..]).i64(7).buffer(&b_path[..]),
        on("FSUSER_DeleteDirectory").buffer(&a_path[..]),
        on("FSUSER_DeleteDirectoryRec").buffer(&a_path[..]),
        on("FSUSER_CreateFile").buffer(&a_path[..]).i32(2).i64(1 << 33),
        on("FSUSER_CreateDirectory").buffer(&a_path[..]).i32(3),
        on("FSUSER_RenameDirectory").buffer(&a_path[..]).i64(7).buffer(&b_path[..]),
        on("FSUSER_OpenDirectory").buffer(&b_path[..]),
        on("FSUSER_GetFreeBytes"),
        on("FSUSER_ControlArchive").i32(-65535).buffer([1, 2]).i32(3),
        on("FSUSER_SetSaveDataSecureValue").i32(4).i64(-1).i8(1),
        on("FSUSER_GetSaveDataSecureValue").i32(4),
        Request::new("FSFILE_Flush").i32(5),
        Request::new("FSFILE_SetSize").i32(5).i64(77),
        Request::new("FSFILE_Close").i32(5),
        Request::new("FSDIR_Close").i32(6),
        on("FSUSER_CloseArchive"),
    ];
    assert_eq!(server.take_requests(), expected);
}

#[test]
fn secure_values_of_the_console() {
    let (server, client) = always(|request| match &request.method[..] {
        "FSUSER_ObsGetSaveDataSecureVal" | "FSUSER_GetThisSaveDataSecVal" => {
            Reply::value([[1u8, 1, 0xEE, 0, 0, 0, 0, 0], 0x1122_3344_5566_7788u64.to_le_bytes()])
        }
        "FSUSER_ControlSecureSave" => Reply::Done(0, vec![vec![4, 5]]),
        _ => Reply::Done(errors::NOT_FORMATTED.0 as i32, Vec::new()),
    });
    let store = secure_values(&client);
    assert!(store.is_slow());
    assert_eq!(store.obsolete_get(1, 0xF_0000, 2), Ok((true, 0x1122_3344_5566_7788)));
    assert_eq!(store.get_this(3), Ok((true, true, 0x1122_3344_5566_7788)));
    assert_eq!(store.obsolete_set(1, 2, 3, 4), Err(errors::NOT_FORMATTED));
    assert_eq!(store.set_this(5, 6), Err(errors::NOT_FORMATTED));
    let mut out = [0; 2];
    assert_eq!((store.control(8, &[7; 40], &mut out), out), (Ok(()), [4, 5]));
    // An answer of another size than was asked for.
    assert_eq!(store.control(8, &[], &mut [0; 3]), Err(ResultCode::UNKNOWN));
    let expected = [
        Request::new("FSUSER_ObsGetSaveDataSecureVal").i32(1).i32(0xF_0000).i8(2),
        Request::new("FSUSER_GetThisSaveDataSecVal").i32(3),
        Request::new("FSUSER_ObsSetSaveDataSecureVal").i64(4).i32(1).i32(2).i8(3),
        Request::new("FSUSER_SetThisSaveDataSecVal").i32(5).i64(6),
        Request::new("FSUSER_ControlSecureSave").i32(8).buffer([7; 40]).i32(2),
        Request::new("FSUSER_ControlSecureSave").i32(8).buffer([]).i32(3),
    ];
    assert_eq!(server.take_requests(), expected);
}

#[test]
fn reads_come_from_the_cache() {
    let data = pattern(0x9000);
    let (server, _, archive, _) = with_file(&data);
    let file = archive.open_file(&"/f".into(), Mode::READ_ONLY, 0).unwrap();
    assert!(file.is_slow() && archive.is_slow());
    server.take_requests();
    let read = |offset: usize, len: usize| {
        let mut out = vec![0; len];
        let done = file.read(offset as u64, &mut out).unwrap();
        assert!(out[..done] == data[offset..offset + done], "{offset:#x} {len:#x}");
        done
    };
    // The size came with the file. Two pages in pieces of 0x400.
    assert!(!file.is_cached(0xFF0, 0x20));
    assert_eq!((read(0xFF0, 0x20), server.take_methods().len()), (0x20, 8));
    assert!(file.is_cached(0xFF0, 0x20) && file.is_cached(0, 0x2000) && !file.is_cached(0, 0x2001));
    assert_eq!((read(0, 0x2000), server.take_methods().len()), (0x2000, 0));
    // A long read is kept in one piece.
    assert_eq!((read(0x10, 0x2001), server.take_methods().len()), (0x2001, 9));
    assert_eq!((read(0x10, 0x2001), server.take_methods().len()), (0x2001, 0));
    assert_eq!((read(0x11, 0x2001), server.take_methods().len()), (0x2001, 9));
    // Up to the end the console is asked each time, so that is not cached.
    read(0x8FF0, 0xF);
    assert!(file.is_cached(0x8FF0, 0xF) && !file.is_cached(0x8FF0, 0x10));
    server.take_requests();
    assert_eq!((read(0x8FF0, 0x40), server.take_methods()), (0x10, vec!["FSFILE_Read".to_owned()]));
    assert_eq!((file.read(0x9_0000, &mut [0; 8]), file.read(u64::MAX, &mut [0; 8])), (Ok(0), Ok(0)));

    // Another session has it too, and a second open of it.
    server.take_requests();
    drop(file);
    let again = archive.open_file(&"/f".into(), Mode::READ_ONLY, 0).unwrap();
    assert!(again.is_cached(0, 0x2000));
    assert_eq!(server.take_methods(), ["FSFILE_Close", "FSUSER_OpenFile"]);
}

#[test]
fn changes_empty_the_cache() {
    let path = ArchivePath::from("/f");
    let (_, disk, archive, _) = with_file(&pattern(0x3000));
    let mut file = archive.open_file(&path, writable(), 0).unwrap();
    let raw = artic_path(&path);
    let warm = |file: &dyn ArchiveFile| {
        file.read(0, &mut [0; 16]).unwrap();
        assert!(file.is_cached(0, 16));
    };
    warm(&*file);
    // More than one request, with both flags.
    assert_eq!(file.write(0x2F00, &[0xAB; 0x900], true, true), Ok(0x900));
    assert!(!file.is_cached(0, 16));
    assert_eq!((file.size(), disk.lock()[&raw][0x37FF]), (0x3800, 0xAB));
    warm(&*file);
    // The C++ goes on with the old size.
    assert!(file.set_size(0x1000));
    assert_eq!((file.is_cached(0, 16), file.size()), (false, 0x1000));

    warm(&*file);
    archive.create_file(&path, 0x800, 0).unwrap();
    assert_eq!((file.is_cached(0, 16), file.size()), (false, 0x800));
    warm(&*file);
    archive.rename_directory(&"/x".into(), &"/y".into()).unwrap();
    assert!(!file.is_cached(0, 16));
    file.size();
    warm(&*file);
    archive.rename_file(&path, &"/g".into()).unwrap();
    assert!(!file.is_cached(0, 16));
    drop(file);
    assert_eq!(archive.open_file(&path, Mode::READ_ONLY, 0).err(), Some(errors::FILE_NOT_FOUND));

    file = archive.open_file(&"/g".into(), Mode::READ_ONLY, 0).unwrap();
    warm(&*file);
    file = archive.open_file(&"/g".into(), writable(), 0).unwrap();
    assert!(!file.is_cached(0, 16));
    warm(&*file);
    archive.delete_file(&"/g".into()).unwrap();
    assert!(!file.is_cached(0, 16));
}

/// Against a plain array.
#[test]
fn random_reads_and_writes() {
    let mut model = pattern(0xC000);
    let (_, disk, archive, _) = with_file(&model);
    let file = archive.open_file(&"/f".into(), writable(), 0).unwrap();
    let mut random = 0x1001u32;
    let mut next = |below: usize| {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (random >> 8) as usize % below
    };
    for i in 0..400 {
        let len = if i % 4 == 0 { next(0x3000) } else { next(0x300) };
        let offset = next(model.len() + 0x40);
        if i % 9 == 0 {
            let data = vec![i as u8; len];
            assert_eq!(file.write(offset as u64, &data, false, false), Ok(len));
            if len != 0 {
                model.resize(model.len().max(offset + len), 0);
                model[offset..offset + len].copy_from_slice(&data);
            }
        } else {
            let mut out = vec![0; len];
            let expected = model.get(offset..).unwrap_or_default();
            let expected = &expected[..len.min(expected.len())];
            assert_eq!(file.read(offset as u64, &mut out), Ok(expected.len()));
            assert!(out[..expected.len()] == *expected, "{i}");
        }
        assert_eq!(file.size(), model.len() as u64);
    }
    assert!(disk.lock()[&artic_path(&"/f".into())] == model);
}

#[test]
fn events_say_when_files_are_open() {
    let (_, _, archive, events) = with_file(b"abc");
    let (on, off) = (1 << 32 | u64::from(EVENT), u64::from(EVENT));
    let open = || archive.open_file(&"/f".into(), Mode::READ_ONLY, 0).unwrap();
    let (first, second) = (open(), open());
    first.close();
    first.close();
    drop(first);
    assert_eq!(events.try_iter().collect::<Vec<_>>(), [on]);
    drop(second);
    assert_eq!(events.try_iter().collect::<Vec<_>>(), [off]);
    drop(archive);
    assert_eq!(events.try_iter().collect::<Vec<_>>(), [off]);
}

#[test]
fn closing_an_archive_can_empty_all_caches() {
    let (_, client) = always(|_| Reply::Done(0, Vec::new()));
    let caches = Arc::<Caches>::default();
    for clear in [false, true] {
        let archive = open_archive(&client, ArchiveId::SaveData, &ArchivePath::Empty, 0, &caches, clear).unwrap();
        drop(archive.open_file(&"/f".into(), Mode::READ_ONLY, 0).unwrap());
        archive.close();
        assert_eq!(caches.files.lock().len(), usize::from(!clear));
    }
}

/// Only a negative result is an error. The game gets the code either way.
#[test]
fn results_above_0_are_no_errors() {
    let (server, client) = always(|_| Reply::Done(1, Vec::new()));
    let archive = save_archive(&client, &Arc::default());
    let file = archive.open_file(&"/f".into(), writable(), 0).unwrap();
    assert!(file.set_size(1));
    assert_eq!(archive.create_directory(&"/d".into(), 0), Err(ResultCode(1)));
    server.take_requests();
    file.close();
    drop(file);
    archive.close();
    drop(archive);
    assert_eq!(server.take_methods(), ["FSFILE_Close", "FSUSER_CloseArchive"]);
}

/// What the console refused to close is closed once more at the end, and does not count as open after that.
#[test]
fn a_refused_close_is_tried_again() {
    let server = FakeServer::start(MAX_SIZE, |request| match &request.method[..] {
        "FSUSER_OpenArchive" => Reply::value(7i64),
        "FSUSER_OpenFile" => Reply::Done(0, vec![vec![5, 0, 0, 0]]),
        _ => Reply::Done(-1, Vec::new()),
    });
    let (client, events, _) = connect(&server);
    let archive = save_archive(&client, &Arc::default());
    let file = archive.open_file(&"/f".into(), writable(), 0).unwrap();
    server.take_requests();
    file.close();
    assert_eq!(events.try_iter().count(), 1);
    drop(file);
    assert_eq!(events.try_iter().collect::<Vec<_>>(), [u64::from(EVENT)]);
    assert_eq!(server.take_methods(), ["FSFILE_Close", "FSFILE_Close"]);
}

#[test]
fn directories() {
    let mut entry = DirEntry::zeroed();
    entry.name[0] = 0x61;
    let (server, client) = always(move |request| match &request.method[..] {
        // One more than anybody asked for, and half of one.
        "FSDIR_Read" => {
            let count = int(request, 1) as usize + 1;
            let mut data = bytemuck::bytes_of(&entry).repeat(count);
            data.extend([1; 0x114]);
            Reply::Done(0, vec![data])
        }
        _ => Reply::Done(0, Vec::new()),
    });
    let archive = save_archive(&client, &Arc::default());
    let mut directory = archive.open_directory(&"/".into()).unwrap();
    let mut out = [DirEntry::zeroed(); 3];
    assert!(directory.is_slow());
    assert_eq!((directory.read(&mut out[..2]), out.map(|entry| entry.name[0])), (2, [0x61, 0x61, 0]));
    drop(directory);
    assert_eq!(server.take_methods().last().unwrap(), "FSDIR_Close");
}

#[test]
fn bad_answers() {
    // Too long, an error of the console, nothing, a method that failed.
    let replies: [(fn() -> Reply, KResult<usize>); 4] = [
        (|| Reply::Done(0, vec![vec![1; 0x401]]), Err(ResultCode::UNKNOWN)),
        (|| Reply::Done(errors::NOT_FORMATTED.0 as i32, vec![vec![1; 0x400]]), Err(errors::NOT_FORMATTED)),
        (|| Reply::Done(0, Vec::new()), Ok(0)),
        (|| Reply::Failed, Err(ResultCode::UNKNOWN)),
    ];
    for (reply, expected) in replies {
        let (_, client) = always(move |_| reply());
        let archive = save_archive(&client, &Arc::default());
        let file = archive.open_file(&"/f".into(), Mode::READ_ONLY, 0).unwrap();
        for len in [0x10, 0x2001, 0x10_0000] {
            assert_eq!(file.read(0, &mut vec![0; len]), expected, "{len:#x}");
            // Nor does it look as if there were data.
            assert_eq!(file.read(0, &mut vec![0; len]), expected, "{len:#x}");
        }
        assert!(!file.is_cached(0, 0x10));
    }
    // More written than was given, less than nothing, and no number.
    for (reply, expected) in [
        (Some(3), Ok(3)),
        (Some(0x401), Err(ResultCode::UNKNOWN)),
        (Some(-1), Err(ResultCode::UNKNOWN)),
        (None, Err(ResultCode::UNKNOWN)),
    ] {
        let (_, client) = always(move |_| reply.map_or(Reply::Done(0, Vec::new()), |value: i32| Reply::value(value)));
        let archive = save_archive(&client, &Arc::default());
        let file = archive.open_file(&"/f".into(), writable(), 0).unwrap();
        assert_eq!(file.write(0, &[1; 0x500], false, false), expected);
    }
    // A handle of the wrong size.
    let server = FakeServer::start(MAX_SIZE, |_| Reply::value(7i32));
    let (client, ..) = connect(&server);
    let archive = open_archive(&client, ArchiveId::SaveData, &ArchivePath::Empty, 0, &Arc::default(), false);
    assert_eq!(archive.err(), Some(ResultCode::UNKNOWN));
}

/// The C++ asks for 0 bytes for ever, or for more than the server can give.
#[test]
fn a_server_without_room() {
    for size in [0, 0xFF, 0x100] {
        let server = FakeServer::start(size, |request| match &request.method[..] {
            "FSUSER_OpenArchive" => Reply::value(7i64),
            _ => Reply::Done(0, vec![vec![5, 0, 0, 0], vec![0, 1, 0, 0, 0, 0, 0, 0]]),
        });
        let (client, ..) = connect(&server);
        let file = save_archive(&client, &Arc::default()).open_file(&"/f".into(), writable(), 0).unwrap();
        assert_eq!(file.read(0, &mut [0; 4]), Err(ResultCode::UNKNOWN));
        assert_eq!(file.write(0, &[0; 4], false, false), Err(ResultCode::UNKNOWN));
    }
}

#[test]
fn the_console_goes_away_in_the_middle_of_a_read() {
    let mut reads = 0;
    let server = FakeServer::start(MAX_SIZE, move |request| match &request.method[..] {
        "FSUSER_OpenArchive" => Reply::value(7i64),
        "FSUSER_OpenFile" => Reply::Done(0, vec![vec![5, 0, 0, 0], 0x1_0000u64.to_le_bytes().to_vec()]),
        "FSFILE_Read" if reads == 2 => Reply::HangUp,
        "FSFILE_Read" => {
            reads += 1;
            Reply::Done(0, vec![vec![1; 0x400]])
        }
        method => panic!("{method}"),
    });
    let (client, events, lost) = connect(&server);
    let archive = save_archive(&client, &Arc::default());
    let file = archive.open_file(&"/f".into(), writable(), 0).unwrap();
    assert_eq!(file.read(0, &mut [0; 0x1000]), Err(ResultCode::UNKNOWN));
    assert_eq!(lost.recv_timeout(Duration::from_secs(10)), Ok(String::new()));
    // The rest fails at once.
    assert_eq!(file.read(0, &mut [0; 0x1000]), Err(ResultCode::UNKNOWN));
    assert_eq!(file.write(0, &[1], false, false), Err(ResultCode::UNKNOWN));
    assert!(!file.set_size(1) && !file.is_cached(0, 1));
    assert_eq!((file.size(), archive.free_bytes()), (0, 0));
    assert_eq!(archive.delete_file(&"/f".into()), Err(ResultCode::UNKNOWN));
    drop((file, archive));
    let off = u64::from(EVENT);
    assert_eq!(events.try_iter().collect::<Vec<_>>(), [1 << 32 | off, off, off]);
}

#[test]
fn a_slow_read_blocks_no_cached_one_and_is_dropped_after_a_change() {
    let (go, wait) = mpsc::channel::<()>();
    let (started, has_started) = mpsc::channel();
    let server = FakeServer::start(0x2000, move |request| match &request.method[..] {
        "FSUSER_OpenArchive" => Reply::value(7i64),
        "FSUSER_OpenFile" => Reply::Done(0, vec![vec![5, 0, 0, 0], 0x1_0000u64.to_le_bytes().to_vec()]),
        "FSFILE_Read" => {
            if int(request, 1) != 0 {
                started.send(()).unwrap();
                wait.recv().unwrap();
            }
            Reply::Done(0, vec![vec![1; int(request, 2) as usize]])
        }
        _ => Reply::Done(0, Vec::new()),
    });
    let (client, ..) = connect(&server);
    let archive = save_archive(&client, &Arc::default());
    let file = archive.open_file(&"/f".into(), Mode::READ_ONLY, 0).unwrap();
    file.read(0, &mut [0; 1]).unwrap();
    std::thread::scope(|scope| {
        let slow = scope.spawn(|| file.read(0x1000, &mut [0; 1]));
        has_started.recv().unwrap();
        assert!(file.is_cached(0, 1) && !file.is_cached(0x1000, 1));
        assert_eq!(file.read(1, &mut [0; 1]), Ok(1));
        // As a write does when it is over.
        let key = cache_key(&ArchivePath::Empty, &"/f".into());
        file_caches(&*file).forget(&key);
        go.send(()).unwrap();
        assert_eq!(slow.join().unwrap(), Ok(1));
    });
    file_caches(&*file).get(&cache_key(&ArchivePath::Empty, &"/f".into())).0.lock().size = Some(0x1_0000);
    assert!(!file.is_cached(0x1000, 1));
}
fn file_caches(file: &dyn ArchiveFile) -> &Caches {
    &(file as &dyn std::any::Any).downcast_ref::<ArticFile>().unwrap().caches
}

#[test]
fn romfs_of_the_title() {
    let data = pattern(0x5123);
    let content = data.clone();
    let server = FakeServer::start(MAX_SIZE, move |request| match &request.method[..] {
        "FSUSER_OpenFileDirectly" if bytes(request, 2)[8] == 5 => Reply::Done(errors::NOT_FOUND.0 as i32, Vec::new()),
        "FSUSER_OpenFileDirectly" => Reply::value(3i32),
        "FSFILE_GetSize" => Reply::value(content.len() as u64),
        "FSFILE_Read" => {
            let [at, len] = [1, 2].map(|i| int(request, i) as usize);
            Reply::Done(0, vec![content[at..(at + len).min(content.len())].to_vec()])
        }
        _ => Reply::Done(0, Vec::new()),
    });
    let (client, ..) = connect(&server);
    assert_eq!(romfs(&client, true).err(), Some(LoadError::NotUsed));
    server.take_requests();
    let romfs = ArticRomFs::open(&client, false).unwrap();
    let direct = Request::new("FSUSER_OpenFileDirectly")
        .i32(3)
        .buffer([1, 0, 0, 0, 1, 0, 0, 0, 0])
        .buffer([2, 0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
        .i32(1)
        .i32(0);
    assert_eq!(server.take_requests(), [direct, Request::new("FSFILE_GetSize").i32(3)]);
    assert_eq!((romfs.size(), romfs.allows_cached_reads()), (0x5123, true));

    let mut out = [0; 0x40];
    assert_eq!(romfs.read(0x5100, &mut out), 0x23);
    assert!(out[..0x23] == data[0x5100..]);
    // Here the end is cached too, and past it there is nothing to wait for.
    assert!(romfs.is_cached(0x5100, 0x40) && romfs.is_cached(0x9000, 0x10) && !romfs.is_cached(0x4FFF, 2));
    server.take_requests();
    assert_eq!((romfs.read(0x5110, &mut out), romfs.read(0x9000, &mut out)), (0x13, 0));
    assert!(server.take_requests().is_empty());
    let mut all = vec![0; 0x6000];
    assert_eq!(romfs.read(0, &mut all), 0x5123);
    assert!(all[..0x5123] == data);

    server.take_requests();
    romfs.close();
    assert_eq!(romfs.read(0, &mut out), 0);
    drop(romfs);
    assert_eq!(server.take_requests(), [Request::new("FSFILE_Close").i32(3)]);
}

#[test]
fn romfs_with_bad_answers() {
    let reply = |second: Reply| {
        let mut second = Some(second);
        FakeServer::start(MAX_SIZE, move |request| match &request.method[..] {
            "FSUSER_OpenFileDirectly" => Reply::value(3i32),
            "FSFILE_GetSize" => second.take().unwrap(),
            _ => Reply::Done(0, Vec::new()),
        })
    };
    for (second, error) in [
        (Reply::Failed, LoadError::Error),
        (Reply::value(1u32), LoadError::Error),
        (Reply::Done(1, Vec::new()), LoadError::NotUsed),
    ] {
        let server = reply(second);
        let (client, ..) = connect(&server);
        assert_eq!(romfs(&client, false).err(), Some(error));
        // The file does not stay open on the console.
        assert_eq!(server.take_methods().last().unwrap(), "FSFILE_Close");
    }
}
