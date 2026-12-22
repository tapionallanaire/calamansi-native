// SPDX-License-Identifier: GPL-3.0-or-later
//! Files of the console: crypto and per-console data, title formats, and the archives of `fs:USER`.
//! Nothing here knows the kernel; `cal3ds-hle` turns it into sessions.
#![allow(unused_variables, dead_code)] // Stubs. The integrator removes this with the last todo!.

pub mod aes_keys;
pub mod archive;
pub mod artic;
pub mod disk;
pub mod ecc;
pub mod errors;
pub mod ext_save;
pub mod layered;
pub mod mii;
pub mod ncch;
pub mod ncch_archive;
pub mod patch;
pub mod romfs;
pub mod romfs_file;
pub mod rsa;
pub mod save;
pub mod sdmc;
pub mod seed;
pub mod smdh;
pub mod system_save;
pub mod title;
pub mod title_paths;
pub mod unique;

/// Why a title or container could not be read (`Loader::ResultStatus`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    Error,
    InvalidFormat,
    NotImplemented,
    NotLoaded,
    NotUsed,
    AlreadyLoaded,
    MemoryAllocationFailed,
    /// The console's keys are not in the user's folder.
    Encrypted,
    GbaTitle,
    /// A patch is damaged or was not made for a file of this size.
    Patches,
    /// A patch is for another title or version.
    PatchesInvalidTitle,
    PortMode,
    /// Region or console lock.
    Region,
    ArticDisconnected,
    N3dsApplication,
}
pub type LoadResult<T = ()> = Result<T, LoadError>;
