// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-apt-manager`: AppletManager and NS title launch.
//!
//! `NS::LaunchTitle` and `RebootToTitle`.

use cal3ds_api::KRef;
use cal3ds_fs::LoadResult;
use cal3ds_fs::archive::MediaType;
use cal3ds_kernel::Machine;

/// Starts a title beside the running one and returns its process.
pub fn launch(m: &mut Machine, media: MediaType, title_id: u64) -> LoadResult<KRef> {
    todo!("svc-a-apt-manager")
}
/// Asks for a reset into another title, by putting a [`crate::loader_api::Chainload`] into `Machine::ext`.
pub fn reboot(
    m: &mut Machine,
    media: MediaType,
    title_id: u64,
    memory_mode: Option<cal3ds_kernel::process::MemoryMode>,
) {
    todo!("svc-a-apt-manager")
}
