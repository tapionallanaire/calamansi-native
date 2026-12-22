// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/am/am.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-am-ipc`: AM services am:app, am:net, am:sys, am:u.
//!
//! What a CIA says that is in a file of the guest. It may be a part of another file.

use super::*;
use crate::am_install::TitleInfo;
use crate::fs::SessionFile;
use cal3ds_common::files::RandomRead;
use cal3ds_fs::title::Cia;
use cal3ds_kernel::errors::INVALID_HANDLE;
use std::io;

/// In the metadata of a CIA, before the icon.
const METADATA_SIZE: u64 = 0x400;
const SMDH_SIZE: u32 = 0x36C0;
/// Of the list that the guest gets: 0x30 title ids, and as much again that is reserved.
const DEPENDENCIES_SIZE: u32 = 0x300;

struct Part(SessionFile);
impl RandomRead for Part {
    fn len(&self) -> u64 {
        self.0.size
    }
    /// Reads can go beyond the part, as in the C++.
    fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
        let offset = offset.checked_add(self.0.offset).ok_or(io::ErrorKind::InvalidInput)?;
        self.0.file.read(offset, out).map_err(|code| io::Error::other(format!("{code:?}")))
    }
}

fn open(m: &mut Machine, session: Option<KRef>) -> KResult<(Arc<dyn RandomRead>, Cia)> {
    // On the console an invalid handle hangs the system.
    let session = session.ok_or(INVALID_HANDLE)?;
    let part = m.with::<Fs, _>(|fs, m| fs.session_file(m, session.id())).ok_or(INVALID_HANDLE)?;
    let file: Arc<dyn RandomRead> = Arc::new(Part(part?));
    let cia = Cia::open(file.clone()).map_err(|_| codes::INVALID_CIA_HEADER)?;
    Ok((file, cia))
}
/// `size` bytes from `offset` in the metadata section.
fn read_metadata(file: &dyn RandomRead, cia: &Cia, offset: u64, size: u32) -> KResult<Vec<u8>> {
    let mut out = vec![0; size as usize];
    let read = file.read_exact_at(cia.layout.metadata.0.saturating_add(offset), &mut out);
    read.map_err(|_| codes::INVALID_CIA_HEADER)?;
    Ok(out)
}
// TODO of the C++: the sizes are said to depend on the medium, and to double on some. This is what is needed here.
fn main_content_size(cia: &Cia) -> u64 {
    cia.tmd.contents.first().map_or(0, |content| content.size)
}

impl Am {
    pub(super) fn get_program_info_from_cia(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let _media: u8 = args.raw()?;
        let session = args.object()?;
        let (_, cia) = open(m, session)?;
        cia.layout.print(Some(&cia.tmd));
        r.reply(ResultCode::SUCCESS, 7, 0).raw(TitleInfo {
            title_id: cia.tmd.title_id,
            size: main_content_size(&cia),
            version: cia.tmd.title_version,
            unused: 0,
            kind: cia.tmd.title_type,
        });
        Ok(())
    }
    pub(super) fn get_system_menu_data_from_cia(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let session = args.object()?;
        let out = args.mapped()?;
        let result = open(m, session).and_then(|(file, cia)| {
            let icon = read_metadata(&*file, &cia, METADATA_SIZE, out.len().min(SMDH_SIZE))?;
            write_list(&out, &icon)
        });
        r.reply(cal3ds_api::code_of(&result), 1, 2).mapped(&out);
        Ok(())
    }
    pub(super) fn get_meta_data_from_cia(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (size, session) = (args.raw::<u32>()?, args.object()?);
        let out = args.mapped()?;
        let (file, cia) = match open(m, session) {
            Ok(opened) => opened,
            Err(code) => {
                r.reply(code, 1, 2).mapped(&out);
                return Ok(());
            }
        };
        // Without the buffer if this fails.
        write_list(&out, &read_metadata(&*file, &cia, 0, size.min(out.len()))?)?;
        r.reply(ResultCode::SUCCESS, 1, 2).mapped(&out);
        Ok(())
    }
    pub(super) fn get_dependency_list_from_cia(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let session = r.args().object()?;
        let (file, cia) = open(m, session)?;
        // Zeros if the file has no metadata.
        let data = match cia.layout.metadata.1 {
            0 => vec![0; DEPENDENCIES_SIZE as usize],
            _ => read_metadata(&*file, &cia, 0, DEPENDENCIES_SIZE)?,
        };
        r.reply(ResultCode::SUCCESS, 1, 2).static_buffer(0, data);
        Ok(())
    }
    pub(super) fn get_transfer_size_from_cia(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let session = r.args().object()?;
        let (_, cia) = open(m, session)?;
        r.reply(ResultCode::SUCCESS, 3, 0).raw(cia.layout.metadata.0);
        Ok(())
    }
    pub(super) fn get_core_version_from_cia(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let session = r.args().object()?;
        let (_, cia) = open(m, session)?;
        r.reply(ResultCode::SUCCESS, 2, 0).raw(cia.core_version);
        Ok(())
    }
    pub(super) fn get_required_size_from_cia(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let _media: u8 = args.raw()?;
        let session = args.object()?;
        let (_, cia) = open(m, session)?;
        r.reply(ResultCode::SUCCESS, 3, 0).raw(main_content_size(&cia));
        Ok(())
    }
    pub(super) fn get_meta_size_from_cia(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let session = r.args().object()?;
        let (_, cia) = open(m, session)?;
        r.reply(ResultCode::SUCCESS, 2, 0).raw(cia.layout.metadata.1);
        Ok(())
    }
}
