// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-boot-mods-plugins`: Bundled game mods, boot-code restore after state load, 3GX plugin loader.
//!
//! Uses the mods that come with the app: reads `mod.ini`, picks what fits the title and the settings, and gives the
//! loader one patch. Which mods there are, and how they are made, is `cal3ds_core::bundled_mods`.

use cal3ds_api::Settings;
use cal3ds_fs::ncch::ExHeader;
use std::path::PathBuf;

/// What the loader applies. Inactive if no mod fits.
#[derive(Clone, Debug, Default)]
pub struct Use {
    pub active: bool,
    pub name: String,
    pub bss_size: u32,
    pub ips: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub address: u32,
    pub through_pointer: bool,
    pub offset: u32,
    pub size: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Condition {
    pub place: Place,
    pub value: u32,
    pub equal: bool,
}

/// A value to set in a state made with another choice of mods.
#[derive(Clone, Debug, PartialEq)]
pub struct ValueChange {
    pub place: Place,
    pub when: Vec<Condition>,
    pub from: Vec<u32>,
    pub to: u32,
    pub absolute: bool,
    pub mod_name: String,
    pub put_in: bool,
}

/// The mods in use. An extension of the machine, made by the loader; the C++ keeps this in globals.
pub struct BundledMods {
    _private: (),
}

impl BundledMods {
    pub fn new(root: PathBuf) -> Self {
        todo!("fs-boot-mods-plugins")
    }
    pub fn begin(&mut self, settings: &Settings, program_id: u64, exheader: &ExHeader, code: &[u8]) -> Use {
        todo!("fs-boot-mods-plugins")
    }
    /// The title turned out to have its own patch.
    pub fn cancel(&mut self) {
        todo!("fs-boot-mods-plugins")
    }
    /// Times 60 Hz that the title draws with its mod. The frame limiter and the vblank event use it.
    pub fn refresh_multiplier(&self) -> u32 {
        todo!("fs-boot-mods-plugins")
    }
    pub fn add_notice(&mut self, text: String) {
        todo!("fs-boot-mods-plugins")
    }
    /// For the overlay, once.
    pub fn take_notice(&mut self) -> Option<String> {
        todo!("fs-boot-mods-plugins")
    }
    pub fn state_value_changes(&self, state_code: &[u8]) -> Vec<ValueChange> {
        todo!("fs-boot-mods-plugins")
    }
}
