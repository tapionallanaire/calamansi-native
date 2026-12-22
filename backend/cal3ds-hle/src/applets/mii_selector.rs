// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/applets/mii_selector and src/core/frontend/applets/mii_selector. Copyright Citra /
// Azahar Emulator Project contributors.
//! Unit `applets-misc-hle-applets`: the Mii selector, and the Miis of the user.

use super::{Action, Dialog, HostReply, read_parameter};
use bytemuck::{Pod, Zeroable};
use cal3ds_api::host::HostEvent;
use cal3ds_api::{StateError, StateReader, StateWriter};
use cal3ds_common::base::Be32;
use cal3ds_common::files::UserDirs;
use cal3ds_common::math::utf16_until_nul;
use cal3ds_fs::archive::{ArchiveId, MediaType, Mode};
use cal3ds_fs::ext_save;
use cal3ds_fs::mii::{ChecksummedMii, MiiData};
use cal3ds_kernel::Machine;

/// `MiiConfig`. Guest Miis are not offered, as in the C++.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct Config {
    pub enable_cancel_button: u8,
    pub enable_guest_mii: u8,
    pub show_on_top_screen: u8,
    pub padding: [u8; 5],
    pub title: [u16; 0x40],
    pub padding2: [u8; 4],
    pub show_guest_miis: u8,
    pub padding3: [u8; 3],
    pub initially_selected_mii_index: u32,
    pub guest_mii_whitelist: [u8; 6],
    pub user_mii_whitelist: [u8; 0x64],
    pub padding4: [u8; 2],
    pub magic_value: u32,
}
/// `MiiResult`
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct Answer {
    /// 1 if the user cancelled.
    pub return_code: Be32,
    pub is_guest_mii_selected: Be32,
    pub selected_guest_mii_index: Be32,
    pub mii: ChecksummedMii,
    pub guest_mii_name: [u16; 12],
}
const _: () = {
    assert!(size_of::<Config>() == 0x104);
    assert!(std::mem::offset_of!(Config, title) == 0x08);
    assert!(std::mem::offset_of!(Config, show_guest_miis) == 0x8C);
    assert!(std::mem::offset_of!(Config, initially_selected_mii_index) == 0x90);
    assert!(std::mem::offset_of!(Config, guest_mii_whitelist) == 0x94);
    assert!(size_of::<Answer>() == 0x84);
    assert!(std::mem::offset_of!(Answer, mii) == 0x0C);
    assert!(std::mem::offset_of!(Answer, guest_mii_name) == 0x6C);
};

pub(super) struct MiiSelector {
    config: Config,
    /// Those the user was asked to choose from, the standard Mii first.
    miis: Vec<MiiData>,
    dialog: Dialog,
}
impl Default for MiiSelector {
    fn default() -> Self {
        Self { config: Config::zeroed(), miis: Vec::new(), dialog: Dialog::Closed }
    }
}

impl MiiSelector {
    pub fn start(&mut self, m: &mut Machine, buffer: &[u8]) -> Action {
        self.config = read_parameter(buffer);
        self.miis = vec![MiiData::standard()];
        self.miis.extend(load_miis(&m.dirs));
        self.ask(m);
        Action::Nothing
    }

    /// The application wants no answer any more, and gets one of zeros.
    pub fn cancel(&mut self) -> Action {
        self.close(Answer::zeroed())
    }

    pub fn poll(&mut self, m: &mut Machine, reply: Option<HostReply>) -> Action {
        if self.dialog == Dialog::Lost {
            self.ask(m);
            return Action::Nothing;
        }
        let choice = match reply {
            _ if self.dialog == Dialog::Closed => return Action::Nothing,
            None => return Action::Nothing,
            Some(HostReply::Mii(choice)) => choice,
            Some(other) => {
                log::error!("the Mii selector cannot do anything with {other:?}");
                return Action::Nothing;
            }
        };
        let mii = match choice {
            None => MiiData::zeroed(),
            Some(index) => self.miis.get(index).copied().unwrap_or_else(|| {
                log::error!("there is no Mii {index}");
                MiiData::standard()
            }),
        };
        self.close(Answer {
            return_code: Be32::new(choice.is_none().into()),
            selected_guest_mii_index: Be32::new(u32::MAX),
            mii: mii.into(),
            ..Answer::zeroed()
        })
    }

    fn close(&mut self, answer: Answer) -> Action {
        self.dialog = Dialog::Closed;
        Action::Close(bytemuck::bytes_of(&answer).to_vec())
    }

    fn ask(&mut self, m: &mut Machine) {
        self.dialog = Dialog::Open;
        // Entry 0 is the standard Mii, for which the host may have a word in the language of the user. In the C++ each
        // frontend adds it.
        let names = std::iter::once("Standard Mii".into()).chain(self.miis.iter().skip(1).map(MiiData::name)).collect();
        let initial = self.config.initially_selected_mii_index as usize;
        m.host.event(HostEvent::MiiSelector {
            title: utf16_until_nul(&self.config.title),
            cancel: self.config.enable_cancel_button == 1,
            names,
            initial: if initial < self.miis.len() { initial } else { 0 },
        });
    }

    pub fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&self.config);
        w.slice(&self.miis);
        self.dialog.save(w);
    }
    pub fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        self.config = r.pod()?;
        self.miis = r.vec()?;
        self.dialog = Dialog::load(r)?;
        Ok(())
    }
}

/// The Miis the user made, from the save data of the Mii maker.
pub fn load_miis(dirs: &UserDirs) -> Vec<MiiData> {
    /// The shared extra data that also has the play coins (`ptm_shared_extdata_id`).
    const SHARED_ID: u64 = 0xF000_000B;
    /// The Mii Maker has this limit.
    const MOST: usize = 100;
    let path = ext_save::binary_path(MediaType::Nand, SHARED_ID);
    let file = ext_save::factory(dirs, ArchiveId::SharedExtSaveData, None)
        .open(&path, 0)
        .and_then(|archive| archive.open_file(&"/CFL_DB.dat".into(), Mode::READ_ONLY, 0));
    let Ok(file) = file else { return Vec::new() };
    // What a short file lacks stays 0, which is an empty place.
    let mut miis = vec![MiiData::zeroed(); MOST];
    if let Err(error) = file.read(8, bytemuck::cast_slice_mut(&mut miis)) {
        log::error!("could not read the Miis of the user: {error:?}");
        return Vec::new();
    }
    miis.retain(|mii| mii.mii_id() != 0);
    miis
}
