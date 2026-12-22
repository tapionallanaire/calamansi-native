// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-c-system-stubs`: news, nim, ndm, mcu and mvd system services.

use super::*;
use crate::fs::ProgramInfo;
use crate::services::testing::Rig;
use cal3ds_api::{KRef, StateMode};
use cal3ds_common::files::UserDirs;
use cal3ds_fs::archive::MediaType;
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{CALLING_PID, header, mapped_buffer};
use std::path::PathBuf;

/// A console with an empty NAND. The folder goes with it.
struct Console(PathBuf);
impl Console {
    fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("cal3ds-news-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }
    fn start(&self) -> Rig {
        let mut rig = Rig::new();
        rig.m.dirs = UserDirs::new(self.0.clone());
        rig
    }
    fn news(&self) -> News {
        News::create(&mut self.start().m)
    }
    fn file(&self, name: &str) -> PathBuf {
        let folder = format!("nand/data/{}/sysdata/00010035/00000000", "0".repeat(32));
        self.0.join(folder).join(name)
    }
    fn has(&self, name: &str) -> bool {
        self.file(name).exists()
    }
}
impl Drop for Console {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const WHOLE: usize = size_of::<NotificationHeader>();

fn notification(date_time: u64) -> NotificationHeader {
    NotificationHeader { valid: 1, date_time, ..NotificationHeader::zeroed() }
}
fn times(news: &News) -> Vec<u64> {
    news.order[..news.total()].iter().map(|id| news.db.notifications[*id as usize].date_time).collect()
}

#[test]
fn notifications_are_sorted_and_survive_a_restart() {
    let console = Console::new("sorted");
    let mut news = console.news();
    assert_eq!(std::fs::metadata(console.file("news.db")).unwrap().len(), 0x2BD0);
    assert_eq!(INVALID_HEADER.0, 0xC8A1_2805);
    assert_eq!(news.add(&NotificationHeader::zeroed(), WHOLE, b"x", b""), Err(INVALID_HEADER));
    for time in [30, 10, 20] {
        news.add(&notification(time), WHOLE, format!("at {time}").as_bytes(), b"").unwrap();
    }
    assert_eq!((times(&news), &news.order[..4]), (vec![10, 20, 30], &[1, 2, 0, 3][..]));
    assert!(console.has("news000.txt") && !console.has("news000.mpo") && !console.has("news003.txt"));

    let news = console.news();
    assert_eq!(times(&news), [10, 20, 30]);
    assert_eq!(news.load_file(&message_file(news.order[0]), 100).unwrap(), b"at 10");
    assert_eq!(news.load_file(&message_file(news.order[0]), 2).unwrap(), b"at");
}

#[test]
fn the_oldest_goes_after_a_hundred() {
    let console = Console::new("hundred");
    let mut news = console.news();
    for time in 0..100 {
        news.add(&notification(1000 + time), WHOLE, b"message", b"image").unwrap();
    }
    assert_eq!(news.total(), 100);
    assert!(console.has("news000.mpo"));
    news.add(&notification(5000), WHOLE, b"the new one", b"").unwrap();
    assert_eq!((news.total(), times(&news)[0], times(&news)[99]), (100, 1001, 5000));
    // It got the number of the one that went, whose image went with it.
    assert_eq!(news.order[99], 0);
    assert_eq!(std::fs::read(console.file("news000.txt")).unwrap(), b"the new one");
    assert!(!console.has("news000.mpo") && console.has("news001.mpo"));
}

#[test]
fn more_than_the_free_space_takes_the_place_of_all() {
    let console = Console::new("space");
    let mut news = console.news();
    for time in 1..4 {
        news.add(&notification(time), WHOLE, b"message", b"").unwrap();
    }
    let free = news.archive().unwrap().free_bytes() as usize;
    news.add(&notification(9), WHOLE, b"", &vec![7; free]).unwrap();
    assert_eq!(times(&news), [1, 2, 3, 9]);
    news.add(&notification(10), WHOLE, b"1", &vec![7; free]).unwrap();
    assert_eq!(times(&news), [10]);
    // All files of the others went.
    let files = std::fs::read_dir(console.file("")).unwrap().count();
    assert_eq!(files, 3, "database, message and image");
}

#[test]
fn a_damaged_database_is_read_as_far_as_it_goes() {
    let console = Console::new("damaged");
    console.news().add(&notification(1), WHOLE, b"", b"").unwrap();
    let database = console.file("news.db");
    let whole = std::fs::read(&database).unwrap();
    std::fs::write(&database, &whole[..0x10 + 0x30]).unwrap();
    assert_eq!(times(&console.news()), [1]);

    std::fs::write(&database, [0xFF; 0x3000]).unwrap();
    let mut news = console.news();
    assert_eq!((news.total(), news.check_db()), (0, Err(INVALID_HEADER)));
    assert_eq!(news.add(&notification(1), WHOLE, b"", b""), Err(INVALID_HEADER));

    std::fs::write(&database, []).unwrap();
    assert_eq!(console.news().check_db(), Err(INVALID_HEADER));
    std::fs::remove_file(&database).unwrap();
    assert_eq!(console.news().check_db(), Ok(()));
}

#[test]
fn without_a_folder_there_are_errors() {
    let console = Console::new("folder");
    std::fs::write(console.0.join("nand"), []).unwrap();
    let mut news = console.news();
    assert!(news.archive.is_none());
    assert_eq!(news.add(&notification(1), WHOLE, b"1", b""), Err(errors::NOT_FOUND));
}

#[test]
fn a_frame_that_is_thrown_away_writes_nothing() {
    let console = Console::new("speculation");
    let mut news = console.news();
    let before = std::fs::read(console.file("news.db")).unwrap();
    let mut checkpoint = Vec::new();
    news.save(&mut StateWriter::new(&mut checkpoint, StateMode::RunAhead));
    speculation::set_active(true);
    news.add(&notification(1), WHOLE, b"1", b"2").unwrap();
    news.delete(news.order[0]).unwrap();
    speculation::set_active(false);
    assert!(speculation::take_abort());
    assert!(!console.has("news000.txt") && std::fs::read(console.file("news.db")).unwrap() == before);
    news.add(&notification(1), WHOLE, b"1", b"2").unwrap();

    news.load(&mut StateReader::new(&checkpoint, StateMode::RunAhead)).unwrap();
    assert_eq!((news.total(), news.order), (0, in_order()));
    // The order has every number once. It comes after the header of the section and the database.
    checkpoint[14 + 0x2BD0] = 1;
    assert!(news.load(&mut StateReader::new(&checkpoint, StateMode::RunAhead)).is_err());
}

/// `news:s` in a program, with one buffer.
struct Program {
    rig: Rig,
    session: KRef,
}
impl Program {
    fn new(console: &Console) -> Self {
        let mut rig = console.start();
        install::<News>(&mut rig.m);
        let session = rig.connect("news:s").unwrap();
        Self { rig, session }
    }
    /// Words, then a buffer of `size` bytes at the start of the memory. Returns the result and, if there is one, the word
    /// after it.
    fn call(&mut self, id: u16, words: &[u32], size: u32, reply: u32) -> [u32; 2] {
        let buffer = [mapped_buffer(size, 3), self.rig.memory().0];
        let mut command = vec![header(id, words.len() as u32, 2)];
        command.extend_from_slice(words);
        command.extend(buffer);
        let answer = self.rig.call(&self.session, &command);
        assert_eq!(answer[0], header(id, reply, 2), "{id:#x}");
        assert_eq!(answer[1 + reply as usize..][..2], buffer, "{id:#x}");
        [answer[1], if reply > 1 { answer[2] } else { 0 }]
    }
    fn plain(&mut self, id: u16, words: &[u32]) -> [u32; 3] {
        let mut command = vec![header(id, words.len() as u32, 0)];
        command.extend_from_slice(words);
        self.rig.call(&self.session, &command)[..3].try_into().unwrap()
    }
    fn put(&self, data: &[u8]) {
        self.rig.space().write_block(self.rig.memory(), data);
    }
    fn get(&self, size: usize) -> Vec<u8> {
        let mut data = vec![0; size];
        self.rig.space().read_block(self.rig.memory(), &mut data);
        data
    }
    /// 0x100 bytes for each of the buffers.
    fn add(&mut self, sizes: [u32; 3]) -> u32 {
        let memory = self.rig.memory();
        let mut command = vec![header(1, 3, 6), sizes[0], sizes[1], sizes[2]];
        command.extend((0..3).flat_map(|at| [mapped_buffer(0x100, 1), memory.0 + 0x100 * at]));
        let reply = self.rig.call(&self.session, &command);
        assert_eq!(reply[0], header(1, 1, 6));
        assert_eq!(reply[2..8], command[4..10]);
        reply[1]
    }
}

#[test]
fn commands_of_news_s() {
    let console = Console::new("commands");
    let mut p = Program::new(&console);
    let invalid = INVALID_HEADER.0;
    assert_eq!(p.call(0x0B, &[0, 0x70], 0x100, 2), [invalid, 0]);

    let mut data = [0; 0x300];
    data[..WHOLE].copy_from_slice(bytes_of(&notification(77)));
    data[0x100..0x105].copy_from_slice(b"hello");
    data[0x200..0x203].copy_from_slice(b"mpo");
    p.put(&data);
    assert_eq!(p.add([0x70, 5, 3]), 0);
    assert_eq!(p.plain(5, &[]), [header(5, 2, 0), 0, 1]);
    // There is something new, and it is in the file too.
    assert_eq!(p.call(0x0A, &[0x100], 0x100, 2), [0, 0x10]);
    assert_eq!(p.get(2), [1, HAS_NEW]);
    assert_eq!(std::fs::read(console.file("news.db")).unwrap()[..2], [1, HAS_NEW]);

    assert_eq!(p.call(0x0B, &[0, 0x1000], 0x100, 2), [0, 0x70]);
    assert_eq!(p.get(0x70), bytes_of(&notification(77)));
    assert_eq!(p.call(0x0B, &[1, 0x70], 0x100, 2), [invalid, 0]);
    assert_eq!(p.call(0x0B, &[100, 0x70], 0x100, 2), [invalid, 0]);
    // As much as is there, whatever the program asks for.
    assert_eq!(p.call(0x0C, &[0, u32::MAX], 0x100, 2), [0, 5]);
    assert_eq!(p.get(5), b"hello");
    assert_eq!(p.call(0x0D, &[0, 2], 0x100, 2), [0, 2]);
    assert_eq!(p.get(3), b"mpl");

    // The start of a message is written over.
    p.put(b"J");
    assert_eq!(p.call(8, &[0, 1], 0x100, 1), [0, 0]);
    assert_eq!(p.call(0x0C, &[0, 0x100], 0x100, 2), [0, 5]);
    assert_eq!(p.get(5), b"Jello");
    assert_eq!(p.call(9, &[1, 4], 0x100, 1), [0, 0]);
    assert!(console.has("news001.mpo"));
    assert_eq!(p.call(9, &[100, 4], 0x100, 1), [invalid, 0]);

    // The first two bytes of a header, once with and once without the file.
    let saved = |console: &Console| std::fs::read(console.file("news.db")).unwrap()[0x10..0x12].to_vec();
    p.put(&[1, 5]);
    assert_eq!(p.call(0x12, &[0, 2], 0x100, 1), [0, 0]);
    assert_eq!(saved(&console), [1, 0]);
    assert_eq!(p.plain(0x13, &[])[..2], [header(0x13, 1, 0), 0]);
    assert_eq!(saved(&console), [1, 5]);
    p.put(&[1, 6]);
    assert_eq!(p.call(7, &[0, 2], 0x100, 1), [0, 0]);
    assert_eq!(saved(&console), [1, 6]);
    assert_eq!(p.call(7, &[100, 2], 0x100, 1), [invalid, 0]);
    assert_eq!(p.call(0x0B, &[0, 0x70], 0x100, 2), [0, 0x70]);
    assert_eq!(p.get(0x70)[0x28], 77);

    assert_eq!(p.plain(0x11, &[0x101])[..2], [header(0x11, 1, 0), 0]);
    assert_eq!(p.rig.m.with::<News, _>(|news, _| news.automatic_sync), Some(1));
    assert_eq!(p.plain(0x14, &[]), [header(0x14, 2, 0), 0, 0]);
    // On the console too, a reset leaves the database in memory.
    assert_eq!(p.plain(4, &[])[..2], [header(4, 1, 0), 0]);
    assert_eq!(p.plain(5, &[])[1..], [0, 1]);

    p.put(&[0, 0]);
    assert_eq!(p.call(6, &[1], 0x100, 1), [0, 0]);
    assert_eq!(p.call(0x0A, &[0x10], 0x100, 2), [invalid, 0]);
    assert_eq!(std::fs::read(console.file("news.db")).unwrap()[..2], [0, HAS_NEW]);
    assert_eq!(p.add([0x70, 5, 3]), invalid);
}

#[test]
fn sizes_that_a_program_lies_about() {
    let console = Console::new("sizes");
    let mut p = Program::new(&console);
    let memory = p.rig.memory().0;
    p.put(bytes_of(&notification(1)));
    let bad = INVALID_BUFFER_DESCRIPTOR.0;
    for sizes in [[0x70, u32::MAX, 0], [0x70, 0, 0x101]] {
        let mut command = vec![header(1, 3, 6), sizes[0], sizes[1], sizes[2]];
        command.extend((0..3).flat_map(|_| [mapped_buffer(0x100, 1), memory]));
        assert_eq!(p.rig.call(&p.session, &command)[..2], [header(1, 1, 0), bad]);
    }
    for id in [8, 9] {
        let command = [header(id, 2, 2), 0, 0xFFFF_FFF0, mapped_buffer(0x100, 1), memory];
        assert_eq!(p.rig.call(&p.session, &command)[..2], [header(id, 1, 0), bad]);
    }
    assert_eq!(p.plain(5, &[])[1..], [0, 0]);
}

fn add_as_a_title(rig: &mut Rig) -> u32 {
    let session = rig.connect("news:u").unwrap();
    let memory = rig.memory();
    rig.space().write_block(memory, bytes_of(&notification(5)));
    let mut command = vec![header(1, 3, 8), 0x70, 4, 0, CALLING_PID, 0];
    command.extend((0..3).flat_map(|_| [mapped_buffer(0x100, 1), memory.0]));
    let reply = rig.call(&session, &command);
    assert_eq!((reply[0], &reply[2..8]), (header(1, 1, 6), &command[6..12]));
    reply[1]
}

#[test]
fn news_u_wants_to_know_the_title() {
    let console = Console::new("unknown");
    let mut rig = console.start();
    install::<News>(&mut rig.m);
    assert_eq!(add_as_a_title(&mut rig), 0xC880_4465);
    assert!(!console.has("news000.txt"));
}

#[test]
#[ignore = "needs Fs of fs-user-service"]
fn news_u_says_the_title_and_the_time_itself() {
    let console = Console::new("title");
    let mut rig = console.start();
    install::<Fs>(&mut rig.m);
    install::<News>(&mut rig.m);
    let process = rig.m.kernel.get::<cal3ds_kernel::process::Process>(rig.process).unwrap().id;
    let info = ProgramInfo { program_id: 0x0004_0000_1234_5678, media: MediaType::Sdmc, path: PathBuf::new() };
    rig.m.with::<Fs, _>(|fs, _| fs.register_program(process, info));
    assert_eq!(add_as_a_title(&mut rig), 0);
    let added = rig.m.with::<News, _>(|news, _| news.db.notifications[0]).unwrap();
    assert_eq!(added.program_id, 0x0004_0000_1234_5678);
    // The clock of the rig starts 1000 seconds after 2000.
    assert!((1_000_000..1_010_000).contains(&added.date_time), "{}", added.date_time);
}
