// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/news. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-c-system-stubs`: news, nim, ndm, mcu and mvd system services.
//!
//! `news:s` and `news:u`: notifications.

//!
//! The database is in system save data 0x00010035: `/news.db` has the headers, `/newsNNN.txt` and `/newsNNN.mpo` the
//! message and the image of notification NNN.

use crate::fs::Fs;
use bytemuck::{Pod, Zeroable, bytes_of, bytes_of_mut};
use cal3ds_api::{
    ErrorLevel, ErrorModule, ErrorSummary, KResult, ResultCode, State, StateError, StateReader, StateWriter,
};
use cal3ds_common::math::utf16_to_string;
use cal3ds_common::speculation;
use cal3ds_fs::archive::{Archive, FormatInfo, Mode};
use cal3ds_fs::{errors, system_save};
use cal3ds_kernel::Machine;
use cal3ds_kernel::errors::INVALID_BUFFER_DESCRIPTOR;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::{MappedBuffer, Request};

/// The header of the database or of a notification is not valid. 0xC8A12805
const INVALID_HEADER: ResultCode =
    ResultCode::new(5, ErrorModule::News, ErrorSummary::InvalidState, ErrorLevel::Status);
const MAX_NOTIFICATIONS: usize = 100;
const SAVE_DATA_ID: u32 = 0x0001_0035;
const DATABASE: &str = "/news.db";
/// Flag of the database: there is something new.
const HAS_NEW: u8 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
struct DbHeader {
    valid: u8,
    flags: u8,
    padding: [u8; 14],
}
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
struct NotificationHeader {
    valid: u8,
    read: u8,
    jpeg: u8,
    boss: u8,
    opt_out: u8,
    url: u8,
    unknown6: u8,
    padding7: u8,
    program_id: u64,
    /// This and the next only for notifications of SpotPass.
    ns_data_id: u32,
    version: u32,
    jump_param: u64,
    padding20: [u8; 8],
    /// Milliseconds since 2000.
    date_time: u64,
    title: [u16; 32],
}
#[derive(Clone, Copy, PartialEq, Pod, Zeroable)]
#[repr(C)]
struct NewsDb {
    header: DbHeader,
    notifications: [NotificationHeader; MAX_NOTIFICATIONS],
}
const _: () = {
    assert!(size_of::<DbHeader>() == 0x10);
    assert!(size_of::<NotificationHeader>() == 0x70);
    assert!(size_of::<NewsDb>() == 0x2BD0);
};

/// A program names a notification by its index, from the oldest. The number of the notification, which its files have,
/// stays the same.
pub struct News {
    db: NewsDb,
    /// Numbers by index: valid ones by time, then the free ones. Only `add` and `delete` sort it, as in the C++: a header
    /// that a program changes keeps its index until then.
    order: [u32; MAX_NOTIFICATIONS],
    automatic_sync: u8,
    /// `None` if the folder cannot be made. The C++ ends the program then.
    archive: Option<Box<dyn Archive>>,
}
impl Module for News {
    const NAME: &'static str = "NEWS";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "news:s", kind: PortKind::Service, max_sessions: 2, commands: NEWS_S },
        Port { name: "news:u", kind: PortKind::Service, max_sessions: 1, commands: NEWS_U },
    ];

    /// Reads the database once, at the start. A state brings its own, and is loaded into this module, so that a rollback of
    /// Run-Ahead reads no file.
    fn create(m: &mut Machine) -> Self {
        let mut news =
            Self { db: NewsDb::zeroed(), order: in_order(), automatic_sync: 0, archive: open_archive(m, false) };
        if let Err(code) = news.load_db() {
            log::error!(target: "Service.NEWS", "The database of notifications is neither there nor can it be made: {code:?}");
        }
        news
    }
}
impl State for News {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"NEWS", 1, |w| {
            w.pod(&self.db);
            w.pod(&self.order);
            w.pod(&self.automatic_sync);
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        (self.db, self.order, self.automatic_sync) = r.section(*b"NEWS", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            let (db, order) = (r.pod()?, r.pod::<[u32; MAX_NOTIFICATIONS]>()?);
            let mut sorted = order;
            sorted.sort_unstable();
            if sorted != in_order() {
                return Err(StateError::Invalid("a notification is missing"));
            }
            Ok((db, order, r.pod()?))
        })?;
        Ok(())
    }
}

fn in_order() -> [u32; MAX_NOTIFICATIONS] {
    std::array::from_fn(|id| id as u32)
}
/// Makes the folder if it is not there, or always with `format`, which leaves the files that are in it.
fn open_archive(m: &Machine, format: bool) -> Option<Box<dyn Archive>> {
    let (factory, path) = (system_save::factory(&m.dirs), system_save::binary_path(0, SAVE_DATA_ID));
    let make = || {
        factory.format(&path, &FormatInfo::default(), 0, (0, 0))?;
        factory.open(&path, 0)
    };
    let opened = if format { make() } else { factory.open(&path, 0) };
    let opened = if opened.as_ref().err() == Some(&errors::NOT_FOUND) { make() } else { opened };
    opened.inspect_err(|code| log::error!(target: "Service.NEWS", "No save data for notifications: {code:?}")).ok()
}
fn message_file(id: u32) -> String {
    format!("/news{id:03}.txt")
}
fn image_file(id: u32) -> String {
    format!("/news{id:03}.mpo")
}
/// The first `size` bytes of a header; what a program leaves out stays as it is.
fn copy_start<T: Pod>(to: &mut T, from: &T, size: usize) {
    let size = size.min(size_of::<T>());
    bytes_of_mut(to)[..size].copy_from_slice(&bytes_of(from)[..size]);
}

impl News {
    fn archive(&self) -> KResult<&dyn Archive> {
        self.archive.as_deref().ok_or(errors::NOT_FOUND)
    }
    /// At most `limit` bytes of a file.
    fn load_file(&self, name: &str, limit: usize) -> KResult<Vec<u8>> {
        let file = self.archive()?.open_file(&name.into(), Mode::READ_ONLY, 0)?;
        // The limit comes from the program, so the size of the file decides how much memory this takes.
        let mut data = vec![0; limit.min(usize::try_from(file.size()).unwrap_or(usize::MAX))];
        let read = file.read(0, &mut data)?;
        data.truncate(read);
        Ok(data)
    }
    /// Writes over the start of the file. As in the C++ a file that was longer stays so.
    fn save_file(&self, name: &str, data: &[u8]) -> KResult {
        if speculation::is_active() {
            speculation::note_abort();
            return Ok(());
        }
        let mut mode = Mode(0);
        mode.set_write(1);
        mode.set_create(1);
        let file = self.archive()?.open_file(&name.into(), mode, 0)?;
        // The archive logs an error, and the C++ goes on after it.
        let _ = file.write(0, data, true, false);
        file.close();
        Ok(())
    }
    fn delete_file(&self, name: &str) -> KResult {
        if speculation::is_active() {
            speculation::note_abort();
            return Ok(());
        }
        match self.archive()?.delete_file(&name.into()) {
            Err(errors::FILE_NOT_FOUND) => Ok(()),
            result => result,
        }
    }
    fn load_db(&mut self) -> KResult {
        match self.load_file(DATABASE, size_of::<NewsDb>()) {
            Ok(data) => {
                // One that is too short is taken as far as it goes.
                bytes_of_mut(&mut self.db)[..data.len()].copy_from_slice(&data);
                self.sort();
                Ok(())
            }
            Err(_) => {
                self.db.header = DbHeader { valid: 1, ..DbHeader::default() };
                self.save_db()
            }
        }
    }
    fn save_db(&self) -> KResult {
        self.save_file(DATABASE, bytes_of(&self.db))
    }

    fn is_valid(&self, id: u32) -> bool {
        self.db.notifications[id as usize].valid == 1
    }
    fn total(&self) -> usize {
        self.order.iter().filter(|id| self.is_valid(**id)).count()
    }
    /// Valid ones first, so that programs like the one that shows notifications can count an index up.
    fn sort(&mut self) {
        let notifications = &self.db.notifications;
        self.order.sort_by_key(|&id| {
            let notification = &notifications[id as usize];
            if notification.valid == 1 { (false, notification.date_time) } else { (true, 0) }
        });
    }
    /// The number of the notification at an index, which can be a free one.
    fn id_at(&self, index: u32) -> KResult<u32> {
        self.order.get(index as usize).copied().ok_or(INVALID_HEADER)
    }
    /// The same for a command that reads.
    fn valid_id_at(&self, index: u32) -> KResult<u32> {
        self.check_db()?;
        self.id_at(index).and_then(|id| if self.is_valid(id) { Ok(id) } else { Err(INVALID_HEADER) })
    }
    fn check_db(&self) -> KResult {
        if self.db.header.valid == 1 { Ok(()) } else { Err(INVALID_HEADER) }
    }

    /// Takes the place of the oldest ones if there are too many or not enough space is left. The first `size` bytes of the
    /// header count.
    fn add(&mut self, header: &NotificationHeader, size: usize, message: &[u8], image: &[u8]) -> KResult {
        self.check_db()?;
        if header.valid != 1 {
            return Err(INVALID_HEADER);
        }
        let mut count = self.total();
        if count >= MAX_NOTIFICATIONS {
            log::warn!(target: "Service.NEWS", "There are {count} notifications. The oldest, {}, goes", self.order[0]);
            self.delete(self.order[0])?;
            count -= 1;
        }
        // The header has its place in the database already.
        let needed = message.len() as u64 + image.len() as u64;
        while count > 0 && needed > self.archive()?.free_bytes() {
            log::warn!(target: "Service.NEWS", "No space for {needed:#X} bytes. The oldest notification, {}, goes", self.order[0]);
            self.delete(self.order[0])?;
            count -= 1;
        }
        let id = self.order[count];
        log::debug!(target: "Service.NEWS", "Notification {id} is new: {}", utf16_to_string(&header.title));
        if !image.is_empty() {
            self.save_file(&image_file(id), image)?;
        }
        if !message.is_empty() {
            self.save_file(&message_file(id), message)?;
        }
        copy_start(&mut self.db.notifications[id as usize], header, size);
        self.save_db()?;
        self.sort();
        Ok(())
    }
    /// Also removes the files of all others that are not valid.
    fn delete(&mut self, id: u32) -> KResult {
        let deleted = self.is_valid(id);
        if deleted {
            self.db.notifications[id as usize] = NotificationHeader::zeroed();
            self.save_db()?;
        }
        for id in (0..MAX_NOTIFICATIONS as u32).filter(|id| !self.is_valid(*id)) {
            self.delete_file(&image_file(id))?;
            self.delete_file(&message_file(id))?;
        }
        if deleted {
            self.sort();
        }
        Ok(())
    }
}

static NEWS_S: &[Command<News>] = &[
    Command { id: 0x0001, name: "AddNotification", run: Some(News::add_notification_system) },
    Command { id: 0x0004, name: "ResetNotifications", run: Some(News::reset_notifications) },
    Command { id: 0x0005, name: "GetTotalNotifications", run: Some(News::get_total_notifications) },
    Command { id: 0x0006, name: "SetNewsDBHeader", run: Some(News::set_news_db_header) },
    Command { id: 0x0007, name: "SetNotificationHeader", run: Some(News::set_notification_header) },
    Command { id: 0x0008, name: "SetNotificationMessage", run: Some(News::set_notification_message) },
    Command { id: 0x0009, name: "SetNotificationImage", run: Some(News::set_notification_image) },
    Command { id: 0x000A, name: "GetNewsDBHeader", run: Some(News::get_news_db_header) },
    Command { id: 0x000B, name: "GetNotificationHeader", run: Some(News::get_notification_header) },
    Command { id: 0x000C, name: "GetNotificationMessage", run: Some(News::get_notification_message) },
    Command { id: 0x000D, name: "GetNotificationImage", run: Some(News::get_notification_image) },
    Command { id: 0x000E, name: "SetInfoLEDPattern", run: None },
    Command { id: 0x000F, name: "SyncArrivedNotifications", run: None },
    Command { id: 0x0010, name: "SyncOneArrivedNotification", run: None },
    Command { id: 0x0011, name: "SetAutomaticSyncFlag", run: Some(News::set_automatic_sync_flag) },
    Command { id: 0x0012, name: "SetNotificationHeaderOther", run: Some(News::set_notification_header_other) },
    Command { id: 0x0013, name: "WriteNewsDBSavedata", run: Some(News::write_news_db_savedata) },
    Command { id: 0x0014, name: "GetTotalArrivedNotifications", run: Some(News::get_total_arrived_notifications) },
];

static NEWS_U: &[Command<News>] = &[Command { id: 0x0001, name: "AddNotification", run: Some(News::add_notification) }];

/// `size` bytes of what a program sends. No more memory than it has itself is taken for it.
fn read_sized(buffer: &MappedBuffer, size: u32) -> KResult<Vec<u8>> {
    if size > buffer.len() {
        log::error!(target: "Service.NEWS", "{size:#X} bytes are more than the buffer has, {:#X}", buffer.len());
        return Err(INVALID_BUFFER_DESCRIPTOR);
    }
    let mut data = vec![0; size as usize];
    if size != 0 {
        buffer.read(0, &mut data)?;
    }
    Ok(data)
}
/// A header of which `size` bytes are sent; the rest is 0.
fn read_header<T: Pod>(buffer: &MappedBuffer, size: u32) -> KResult<T> {
    let mut header = T::zeroed();
    buffer.read(0, &mut bytes_of_mut(&mut header)[..size_of::<T>().min(size as usize)])?;
    Ok(header)
}
/// Replies with how much was copied, or an error and 0, and the buffer.
fn reply_data(r: &mut Request, buffer: &MappedBuffer, data: KResult<Vec<u8>>) -> KResult {
    let (code, size) = match data {
        Ok(data) => {
            buffer.write(0, &data)?;
            (ResultCode::SUCCESS, data.len() as u32)
        }
        Err(code) => (code, 0),
    };
    r.reply(code, 2, 2).raw(size).mapped(buffer);
    Ok(())
}
fn reply_done(r: &mut Request, buffer: &MappedBuffer, result: KResult) -> KResult {
    r.reply(cal3ds_api::code_of(&result), 1, 2).mapped(buffer);
    Ok(())
}
/// Index, size and buffer.
fn indexed(r: &mut Request) -> KResult<(u32, u32, MappedBuffer)> {
    let id = r.command_id();
    let mut args = r.args();
    let (index, size, buffer) = (args.raw()?, args.raw()?, args.mapped()?);
    log::debug!(target: "Service.NEWS", "Command {id:#04X} for notification {index}, size {size:#X}");
    Ok((index, size, buffer))
}

// Handlers of the tables above.
//
// TODO of the C++: for a notification of SpotPass the console also changes or asks whether the program may send some,
// with the commands 0x0406 (setting a header) and 0x0407 (getting one) of `boss:P`.
impl News {
    /// `news:s`: the sizes of header, message and image, and a buffer for each.
    fn add_notification_system(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.add_from(m, r, false)
    }
    /// `news:u`: a process id comes before the buffers. The title and the time are ours to say.
    fn add_notification(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.add_from(m, r, true)
    }
    fn add_from(&mut self, m: &mut Machine, r: &mut Request, by_process: bool) -> KResult {
        let mut args = r.args();
        let sizes: [u32; 3] = args.raw()?;
        let process = if by_process { Some(args.pid()?) } else { None };
        log::info!(target: "Service.NEWS", "New notification: header, message and image have {sizes:#X?} bytes, process {process:?}");
        let buffers = [args.mapped()?, args.mapped()?, args.mapped()?];
        let mut header = read_header::<NotificationHeader>(&buffers[0], sizes[0])?;
        let (message, image) = (read_sized(&buffers[1], sizes[1])?, read_sized(&buffers[2], sizes[2])?);
        let mut add = || {
            if let Some(process) = process {
                let program = m.with::<Fs, _>(|fs, _| fs.program(process).map(|program| program.program_id)).flatten();
                // What `GetProgramLaunchInfo` of `fs:USER` answers.
                header.program_id = program.ok_or(errors::INVALID_ARCHIVE_HANDLE)?;
                header.date_time = m.kernel.console_time_since_2000_ms(&m.timing);
            }
            self.add(&header, sizes[0] as usize, &message, &image)?;
            if self.db.header.flags & HAS_NEW == 0 {
                self.db.header.flags |= HAS_NEW;
                self.save_db()?;
            }
            Ok(())
        };
        let code = cal3ds_api::code_of(&add());
        let [header, message, image] = &buffers;
        r.reply(code, 1, 6).mapped(header).mapped(message).mapped(image);
        Ok(())
    }
    /// The database in memory stays, as on the console, and so do the files.
    fn reset_notifications(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::info!(target: "Service.NEWS", "ResetNotifications");
        self.order = in_order();
        if speculation::is_active() {
            speculation::note_abort();
        } else {
            self.archive = open_archive(m, true);
        }
        r.reply_ok();
        Ok(())
    }
    fn get_total_notifications(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(self.total() as u32);
        Ok(())
    }
    fn set_news_db_header(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (size, buffer) = (args.raw()?, args.mapped()?);
        copy_start(&mut self.db.header, &read_header(&buffer, size)?, size as usize);
        reply_done(r, &buffer, self.save_db())
    }
    fn set_notification_header(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.change_header(r, true)
    }
    /// The same, without writing the database.
    fn set_notification_header_other(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.change_header(r, false)
    }
    fn change_header(&mut self, r: &mut Request, save: bool) -> KResult {
        let (index, size, buffer) = indexed(r)?;
        let header = read_header(&buffer, size)?;
        let result = self.id_at(index).and_then(|id| {
            copy_start(&mut self.db.notifications[id as usize], &header, size as usize);
            if save { self.save_db() } else { Ok(()) }
        });
        reply_done(r, &buffer, result)
    }
    fn set_notification_message(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.change_file(r, message_file)
    }
    fn set_notification_image(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.change_file(r, image_file)
    }
    fn change_file(&mut self, r: &mut Request, name: fn(u32) -> String) -> KResult {
        let (index, size, buffer) = indexed(r)?;
        let data = read_sized(&buffer, size)?;
        let result = self.id_at(index).and_then(|id| self.save_file(&name(id), &data));
        reply_done(r, &buffer, result)
    }
    fn get_news_db_header(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (size, buffer) = (args.raw::<u32>()?, args.mapped()?);
        let header = bytes_of(&self.db.header);
        let data = self.check_db().map(|()| header[..header.len().min(size as usize)].to_vec());
        reply_data(r, &buffer, data)
    }
    fn get_notification_header(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let (index, size, buffer) = indexed(r)?;
        let data = self.valid_id_at(index).map(|id| {
            let header = bytes_of(&self.db.notifications[id as usize]);
            header[..header.len().min(size as usize)].to_vec()
        });
        reply_data(r, &buffer, data)
    }
    fn get_notification_message(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.reply_file(r, message_file)
    }
    fn get_notification_image(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.reply_file(r, image_file)
    }
    fn reply_file(&mut self, r: &mut Request, name: fn(u32) -> String) -> KResult {
        let (index, size, buffer) = indexed(r)?;
        let data = self.valid_id_at(index).and_then(|id| self.load_file(&name(id), size as usize));
        reply_data(r, &buffer, data)
    }
    fn set_automatic_sync_flag(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.automatic_sync = r.args().raw()?;
        log::info!(target: "Service.NEWS", "SetAutomaticSyncFlag {:#X}", self.automatic_sync);
        r.reply_ok();
        Ok(())
    }
    fn write_news_db_savedata(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.save_db()?;
        r.reply_ok();
        Ok(())
    }
    /// How many came with SpotPass and are not in the database yet: none.
    fn get_total_arrived_notifications(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.NEWS", "(STUBBED) GetTotalArrivedNotifications");
        r.reply(ResultCode::SUCCESS, 2, 0).raw(0u32);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
