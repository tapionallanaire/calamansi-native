// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-title-formats`: CIA container, ticket, TMD, certificates, OTP and seed database.
//!
//! `seeddb.bin`.

use cal3ds_common::files::UserDirs;

pub fn add(dirs: &UserDirs, title_id: u64, seed: [u8; 16]) -> bool {
    todo!("fs-title-formats")
}
pub fn get(dirs: &UserDirs, title_id: u64) -> Option<[u8; 16]> {
    todo!("fs-title-formats")
}
pub fn delete(dirs: &UserDirs, title_id: u64) -> bool {
    todo!("fs-title-formats")
}
pub fn count(dirs: &UserDirs) -> u32 {
    todo!("fs-title-formats")
}
