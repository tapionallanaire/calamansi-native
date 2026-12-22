// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-writable-archives`: Save data, other-title save data, extdata, system save data, SDMC, NAND archives and secure-value backend.
//!
//! Save data of the running title and of others, and secure values.

use crate::archive::ArchiveFactory;
use cal3ds_api::KResult;
use cal3ds_common::files::UserDirs;
use cal3ds_net::artic::Client;
use std::path::PathBuf;
use std::sync::Arc;

/// `ArchiveFactory_SaveData`. `artic` redirects to the console that runs the server.
pub fn save_data(dirs: &UserDirs, artic: Option<Arc<Client>>) -> Arc<dyn ArchiveFactory> {
    todo!("fs-writable-archives")
}
/// `0x567890B2` and `0x567890B4`.
pub fn other_save_data(dirs: &UserDirs, permitted: bool) -> Arc<dyn ArchiveFactory> {
    todo!("fs-writable-archives")
}
pub fn save_data_path(dirs: &UserDirs, program_id: u64) -> PathBuf {
    todo!("fs-writable-archives")
}

/// Where `fs:USER` keeps secure values.
pub trait SecureValueBackend: Send + Sync {
    /// Exists, value.
    fn obsolete_get(&self, slot: u32, title_unique_id: u32) -> KResult<(bool, u64)>;
    fn obsolete_set(&self, slot: u32, title_unique_id: u32, value: u64) -> KResult;
    fn control(&self, action: u32, input: &[u8], output: &mut [u8]) -> KResult;
    fn get_this(&self, slot: u32) -> KResult<(bool, bool, u64)>;
    fn set_this(&self, slot: u32, value: u64) -> KResult;
    fn is_slow(&self) -> bool {
        false
    }
}
pub fn default_secure_values(dirs: &UserDirs) -> Arc<dyn SecureValueBackend> {
    todo!("fs-writable-archives")
}
