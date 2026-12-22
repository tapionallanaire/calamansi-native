// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/cecd (cecd.cpp). Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-cecd`: the StreetPass boxes in the system save data 0x00010026, and how their files are kept in order.

use base64::Engine;
use base64::alphabet::Alphabet;
use base64::engine::general_purpose::{GeneralPurpose, NO_PAD};
use bytemuck::{Pod, Zeroable};
use cal3ds_api::KResult;
use cal3ds_common::files::UserDirs;
use cal3ds_common::math::utf16_to_string;
use cal3ds_fs::archive::{Archive, ArchiveFile, DirEntry, FormatInfo, Mode};
use cal3ds_fs::{errors, system_save};
use std::mem::offset_of;

/// Boxes that the list has room for.
const MAX_BOXES: usize = 24;
/// Messages of an outbox whose info does not say how many it takes.
const MAX_MESSAGES: usize = 99;
const BOX_INFO: &str = "BoxInfo_____";
const OUTBOX_INDEX: &str = "OBIndex_____";
const MBOX_LIST: &str = "MBoxList____";

/// The letters that the console's own module has for the names of messages.
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &match Alphabet::new("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+-") {
        Ok(alphabet) => alphabet,
        Err(_) => panic!("not an alphabet"),
    },
    NO_PAD,
);

/// `CecDataPathType`. Every number is the name of a file.
///
/// Missing here, as it is not known where they belong: `data:/CEC/TMP` and `data:/CEC/test`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PathType(pub u32);
impl PathType {
    pub const MBOX_LIST: Self = Self(1);
    pub const MBOX_INFO: Self = Self(2);
    pub const INBOX_INFO: Self = Self(3);
    pub const OUTBOX_INFO: Self = Self(4);
    pub const OUTBOX_INDEX: Self = Self(5);
    pub const INBOX_MESSAGE: Self = Self(6);
    pub const OUTBOX_MESSAGE: Self = Self(7);
    pub const ROOT_DIR: Self = Self(10);
    pub const MBOX_DIR: Self = Self(11);
    pub const INBOX_DIR: Self = Self(12);
    pub const OUTBOX_DIR: Self = Self(13);
    /// 100 and up are `MBoxData.000` and up: 101 is the icon, 110 the title.
    pub const MBOX_PROGRAM_ID: Self = Self(150);

    pub fn is_directory(self) -> bool {
        matches!(self, Self::ROOT_DIR | Self::MBOX_DIR | Self::INBOX_DIR | Self::OUTBOX_DIR)
    }
    pub fn path(self, program_id: u32) -> String {
        match self {
            Self::MBOX_LIST => format!("/CEC/{MBOX_LIST}"),
            Self::MBOX_INFO => format!("/CEC/{program_id:08x}/MBoxInfo____"),
            Self::INBOX_INFO => format!("/CEC/{program_id:08x}/InBox___/{BOX_INFO}"),
            Self::OUTBOX_INFO => format!("/CEC/{program_id:08x}/OutBox__/{BOX_INFO}"),
            Self::OUTBOX_INDEX => format!("/CEC/{program_id:08x}/OutBox__/{OUTBOX_INDEX}"),
            // The message without an id.
            Self::INBOX_MESSAGE => Self::INBOX_DIR.message(program_id, &[]),
            Self::OUTBOX_MESSAGE => Self::OUTBOX_DIR.message(program_id, &[]),
            Self::ROOT_DIR => "/CEC".into(),
            Self::MBOX_DIR => format!("/CEC/{program_id:08x}"),
            Self::INBOX_DIR => format!("/CEC/{program_id:08x}/InBox___"),
            Self::OUTBOX_DIR => format!("/CEC/{program_id:08x}/OutBox__"),
            Self(number) => format!("/CEC/{program_id:08x}/MBoxData.{:03}", number.wrapping_sub(100)),
        }
    }
    /// A message in this directory.
    pub fn message(self, program_id: u32, id: &[u8]) -> String {
        format!("{}/_{}", self.path(program_id), BASE64.encode(id))
    }
}

/// `CecMBoxListHeader`: the whole file. Magic 'hh'.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct MboxList {
    magic: u16,
    padding: u16,
    /// 1. Maybe a mark that StreetPass is on.
    version: u16,
    padding2: u16,
    num_boxes: u16,
    padding3: u16,
    /// Eight digits of the program id, and eight zeros.
    names: [[u8; 16]; MAX_BOXES],
}
/// `CecBoxInfoHeader`: magic 'bb'. In an outbox the headers of its messages follow.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
struct BoxInfo {
    magic: u16,
    padding: u16,
    box_info_size: u32,
    max_box_size: u32,
    box_size: u32,
    max_message_num: u32,
    message_num: u32,
    max_batch_size: u32,
    max_message_size: u32,
}
/// `CecOBIndexHeader`: magic 'gg'. The ids of the messages follow, 8 bytes each.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct OutboxIndex {
    magic: u16,
    padding: u16,
    message_num: u32,
}
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub(super) struct Time {
    year: u32,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    millisecond: u8,
    microsecond: u8,
    padding: u8,
}
/// `CecMessageHeader`: magic '``'.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub(super) struct MessageHeader {
    magic: u16,
    padding: u16,
    message_size: u32,
    pub header_size: u32,
    pub body_size: u32,
    title_id: u32,
    title_id2: u32,
    batch_id: u32,
    unknown_id: u32,
    message_id: [u8; 8],
    version: u32,
    message_id2: [u8; 8],
    flag: u8,
    send_method: u8,
    is_unopen: u8,
    is_new: u8,
    sender_id: u64,
    sender_id2: u64,
    send_time: Time,
    recv_time: Time,
    create_time: Time,
    send_count: u8,
    forward_count: u8,
    user_data: u16,
}
/// `CecMBoxInfoHeader`: magic 'cc', program id at 4, private id at 8, two flags at 0xC, the HMAC key at 0x10, and the times
/// of the last access at 0x34, of the last message at 0x44 and of something else at 0x54.
const MBOX_INFO_SIZE: usize = 0x60;
const _: () = {
    assert!(size_of::<MboxList>() == 0x18C);
    assert!(size_of::<BoxInfo>() == 0x20);
    assert!(size_of::<OutboxIndex>() == 8);
    assert!(size_of::<MessageHeader>() == 0x70);
    assert!(offset_of!(MessageHeader, message_id) == 0x20);
    assert!(offset_of!(MessageHeader, sender_id) == 0x38);
};

/// What is missing in data that is too short is 0. The C++ reads and writes past its end.
pub(super) fn header_of<T: Pod>(data: &[u8]) -> T {
    let mut header = T::zeroed();
    let len = data.len().min(size_of::<T>());
    bytemuck::bytes_of_mut(&mut header)[..len].copy_from_slice(&data[..len]);
    header
}
fn put_header<T: Pod>(data: &mut Vec<u8>, header: &T) {
    data.resize(data.len().max(size_of::<T>()), 0);
    data[..size_of::<T>()].copy_from_slice(bytemuck::bytes_of(header));
}
fn check_magic(magic: &mut u16, want: u16, file: &str) {
    if *magic != want {
        log::debug!(target: "Service.CECD", "{file}: magic number {magic:#06x} is not set or incorrect");
        *magic = want;
    }
}
fn log_order(file: &str, fine: bool, what: &str, value: u32) {
    if !fine {
        log::debug!(target: "Service.CECD", "{file}: {what} {value:#x} is not set or incorrect");
    }
}
fn name_of(entry: &DirEntry) -> String {
    let end = entry.name.iter().position(|unit| *unit == 0).unwrap_or(entry.name.len());
    utf16_to_string(&entry.name[..end])
}

/// The system save data of the module.
pub(super) struct Boxes {
    /// An error if it cannot be made, which ends the C++. Every command gives it then.
    archive: KResult<Box<dyn Archive>>,
}
impl Boxes {
    pub fn open(dirs: &UserDirs) -> Self {
        let archive = Self::open_archive(dirs);
        if let Err(code) = &archive {
            log::error!(target: "Service.CECD", "Could not open the CECD SystemSaveData archive: {code:?}");
        }
        Self { archive }
    }
    fn open_archive(dirs: &UserDirs) -> KResult<Box<dyn Archive>> {
        let factory = system_save::factory(dirs);
        let id = system_save::binary_path(0, 0x0001_0026);
        match factory.open(&id, 0) {
            Err(errors::NOT_FOUND) => {}
            other => return other,
        }
        factory.format(&id, &FormatInfo::default(), 0, (0, 0))?;
        let archive = factory.open(&id, 0)?;
        archive.create_directory(&PathType::ROOT_DIR.path(0).as_str().into(), 0)?;
        // On the console the rest is 0xDD from 0x1000 on, for what the module has not written yet. The C++ leaves it 0.
        let mut event_log = vec![0; 0x3_0D54];
        event_log[..3].copy_from_slice(&[0x01, 0x41, 0x12]);
        let mut list = MboxList::zeroed();
        (list.magic, list.version) = (0x6868, 1);
        for (path, data) in [("/eventlog.dat", &event_log[..]), ("/CEC/MBoxList____", bytemuck::bytes_of(&list))] {
            archive.open_file(&path.into(), super::CREATE, 0)?.write(0, data, true, false)?;
        }
        Ok(archive)
    }
    fn archive(&self) -> KResult<&dyn Archive> {
        self.archive.as_deref().map_err(|code| *code)
    }
    pub fn open_file(&self, path: &str, mode: Mode) -> KResult<Box<dyn ArchiveFile>> {
        self.archive()?.open_file(&path.into(), mode, 0)
    }
    pub fn delete_file(&self, path: &str) -> KResult {
        self.archive()?.delete_file(&path.into())
    }
    pub fn create_directory(&self, path: &str) -> KResult {
        self.archive()?.create_directory(&path.into(), 0)
    }
    pub fn delete_directory(&self, path: &str) -> KResult {
        self.archive()?.delete_directory(&path.into(), true)
    }
    /// At most `most` of what is in a directory.
    pub fn entries(&self, path: &str, most: usize) -> KResult<Vec<DirEntry>> {
        let mut directory = self.archive()?.open_directory(&path.into())?;
        let mut entries = vec![DirEntry::zeroed(); most];
        let read = directory.read(&mut entries);
        entries.truncate(read);
        Ok(entries)
    }
    /// Makes `data` all that is in the file, and closes it.
    ///
    /// The C++ sets the size before the data is put in order, and not at all for `SetData`. What was longer then keeps its
    /// old end, and a program that holds the count of an index against its size has to ask for it once more.
    pub fn replace(file: &dyn ArchiveFile, data: &[u8]) -> KResult {
        if file.size() != data.len() as u64 {
            file.set_size(data.len() as u64);
        }
        let written = file.write(0, data, true, false);
        file.close();
        written.map(drop)
    }

    /// The headers of at most `most` messages in the outbox. `None` if the title has none.
    fn outbox_messages(&self, program_id: u32, most: usize) -> Option<Vec<[u8; size_of::<MessageHeader>()]>> {
        const ENTRIES_AT_ONCE: usize = 32;
        const ID_END: u64 = offset_of!(MessageHeader, message_id) as u64 + 8;
        let folder = PathType::OUTBOX_DIR.path(program_id);
        let mut directory = self.archive().ok()?.open_directory(&folder.as_str().into()).ok()?;
        let mut entries = vec![DirEntry::zeroed(); ENTRIES_AT_ONCE];
        let mut messages = Vec::new();
        loop {
            let read = directory.read(&mut entries);
            for entry in &entries[..read] {
                if messages.len() >= most {
                    return Some(messages);
                }
                let name = name_of(entry);
                // The box's info and the index are in there too.
                if entry.is_directory != 0 || name == BOX_INFO || name == OUTBOX_INDEX {
                    continue;
                }
                let Ok(file) = self.open_file(&format!("{folder}/{name}"), super::READ) else { continue };
                let mut header = [0; size_of::<MessageHeader>()];
                let is_message = file.size() >= ID_END && file.read(0, &mut header).is_ok();
                file.close();
                if is_message {
                    messages.push(header);
                }
            }
            if read < ENTRIES_AT_ONCE {
                return Some(messages);
            }
        }
    }
    /// Ids of the messages that are in the outbox now, for as many as its info says that it takes at the most: a program
    /// reads the index into a buffer that it made for that many.
    fn outbox_ids(&self, program_id: u32) -> Option<Vec<[u8; 8]>> {
        let mut info = BoxInfo::zeroed();
        if let Ok(file) = self.open_file(&PathType::OUTBOX_INFO.path(program_id), super::READ) {
            let read = file.read(0, bytemuck::bytes_of_mut(&mut info));
            file.close();
            if read != Ok(size_of::<BoxInfo>()) || info.magic != 0x6262 {
                info = BoxInfo::zeroed();
            }
        }
        let most = if info.max_message_num == 0 { MAX_MESSAGES } else { info.max_message_num as usize };
        let messages = self.outbox_messages(program_id, most)?;
        Some(messages.iter().map(|message| header_of::<MessageHeader>(message).message_id).collect())
    }
    /// Writes the index of the messages that are in the outbox now, exactly as long as its count says. `None` if the title
    /// has no outbox.
    pub fn rebuild_outbox_index(&self, program_id: u32) -> Option<()> {
        let ids = self.outbox_ids(program_id)?;
        let mut index = Vec::new();
        put_header(&mut index, &OutboxIndex { magic: 0x6767, padding: 0, message_num: ids.len() as u32 });
        index.extend_from_slice(ids.as_flattened());
        let file = self.open_file(&PathType::OUTBOX_INDEX.path(program_id), super::CREATE).ok()?;
        let _ = Self::replace(&*file, &index);
        log::debug!(target: "Service.CECD", "Outbox index of {program_id:08x} made anew: {} bytes", index.len());
        Some(())
    }

    /// `CheckAndUpdateFile`: what the console's module corrects in a file that a program writes. The fields that have no
    /// repair here are only looked at for the log, as in the C++.
    pub fn put_in_order(&self, path_type: PathType, program_id: u32, data: &mut Vec<u8>) {
        match path_type {
            PathType::MBOX_LIST => self.put_list_in_order(program_id, data),
            PathType::MBOX_INFO => {
                data.resize(data.len().max(MBOX_INFO_SIZE), 0);
                let [mut magic, _] = header_of::<[u16; 2]>(data);
                check_magic(&mut magic, 0x6363, "MBoxInfo____");
                put_header(data, &magic);
                let [_, stored] = header_of::<[u32; 2]>(data);
                log_order("MBoxInfo____", stored == program_id, "program id", stored);
            }
            PathType::INBOX_INFO => {
                let info = Self::box_info_in_order(data);
                put_header(data, &info);
            }
            PathType::OUTBOX_INFO => {
                let mut info = Self::box_info_in_order(data);
                // From 0, whatever the file says: the C++ counts on from there, and fills the headers before with what
                // is on its stack.
                let messages = self.outbox_messages(program_id, info.max_message_num as usize).unwrap_or_default();
                info.message_num = messages.len() as u32;
                let headers = messages.as_flattened();
                if !messages.is_empty() {
                    info.box_info_size = (size_of::<BoxInfo>() + headers.len()) as u32;
                    data.clear();
                }
                put_header(data, &info);
                data.extend_from_slice(headers);
            }
            PathType::OUTBOX_INDEX => {
                let mut index: OutboxIndex = header_of(data);
                check_magic(&mut index.magic, 0x6767, OUTBOX_INDEX);
                // The C++ takes six messages at most, and starts at -1 or out of bounds if the count of the file is 0.
                let ids = self.outbox_ids(program_id).unwrap_or_default();
                index.message_num = ids.len() as u32;
                if !ids.is_empty() {
                    data.clear();
                }
                put_header(data, &index);
                data.extend_from_slice(ids.as_flattened());
            }
            _ => {}
        }
    }

    fn put_list_in_order(&self, program_id: u32, data: &mut Vec<u8>) {
        let mut list: MboxList = header_of(data);
        log_order(MBOX_LIST, data.len() == size_of::<MboxList>(), "size", data.len() as u32);
        if list.magic != 0x6868 {
            log_order(MBOX_LIST, false, "magic number", list.magic.into());
            list = MboxList::zeroed();
            list.magic = 0x6868;
        }
        log_order(MBOX_LIST, list.version == 1, "version", list.version.into());
        list.version = 1;

        let mut count = usize::from(list.num_boxes);
        if count > MAX_BOXES {
            log_order(MBOX_LIST, false, "number of boxes", count as u32);
        } else {
            let names = if program_id != 0 {
                let name = format!("{program_id:08x}");
                let is_there = list.names[..count].iter().any(|there| there[..8] == *name.as_bytes());
                if is_there { Vec::new() } else { vec![name] }
            } else {
                // Without a title the folders say who takes part. As in the C++ they come after those of the list, so
                // that a program that keeps its list has a title in it twice.
                let entries = self.entries(&PathType::ROOT_DIR.path(0), MAX_BOXES + 1).unwrap_or_default();
                entries.iter().map(name_of).filter(|name| name != MBOX_LIST).collect()
            };
            // The C++ writes past the end of the list if there are too many folders.
            for name in names.iter().take(MAX_BOXES - count) {
                log::debug!(target: "Service.CECD", "Adding title to {MBOX_LIST}: {name}");
                let len = name.len().min(8);
                list.names[count] = [0; 16];
                list.names[count][..len].copy_from_slice(&name.as_bytes()[..len]);
                count += 1;
            }
            list.num_boxes = count as u16;
        }
        put_header(data, &list);
    }

    /// The header of an inbox or outbox. The count of the messages is up to the caller.
    fn box_info_in_order(data: &[u8]) -> BoxInfo {
        let mut info: BoxInfo = header_of(data);
        log::debug!(target: "Service.CECD", "{info:x?}");
        check_magic(&mut info.magic, 0x6262, BOX_INFO);
        if info.box_info_size as usize != data.len() {
            log_order(BOX_INFO, false, "box info size", info.box_info_size);
            info.box_info_size = size_of::<BoxInfo>() as u32;
        }
        log_order(BOX_INFO, (1..=0x10_0000).contains(&info.max_box_size), "max box size", info.max_box_size);
        log_order(BOX_INFO, (1..=99).contains(&info.max_message_num), "max message number", info.max_message_num);
        log_order(BOX_INFO, (1..=0x1_9000).contains(&info.max_message_size), "max message size", info.max_message_size);
        log_order(BOX_INFO, info.max_batch_size == info.max_message_num, "max batch size", info.max_batch_size);
        if info.max_batch_size == 0 {
            info.max_batch_size = info.max_message_num;
        }
        info
    }
}
