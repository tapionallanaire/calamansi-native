// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-hw-crypto`: Console crypto: AES key slots, CCM, RSA, sect233r1 ECC and console-unique data.
//!
//! Files of the user's console: SecureInfo, friend code seed, OTP, movable.sed, and files that are
//! encrypted for it.

use crate::title::{Certificate, Otp};
use cal3ds_common::files::{RandomRead, UserDirs};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UniqueFile {
    SecureInfo,
    LocalFriendCodeSeed,
    Otp,
    Movable,
}
/// Values as the settings screen shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum UniqueStatus {
    Loaded = 0,
    InvalidSignature = 1,
    RegionChanged = 2,
    CannotValidateSignature = 3,
    NotFound = -1,
    Invalid = -2,
    IoError = -3,
    NoCryptoKeys = -4,
}

#[derive(Clone, Debug, Default)]
pub struct UniqueData {
    pub region: Option<u8>,
    pub serial: [u8; 0xF],
    pub secure_info: Vec<u8>,
    pub friend_code_seed: Option<u64>,
    pub friend_code_seed_raw: Vec<u8>,
    pub otp: Option<Otp>,
    pub console_certificate: Option<Certificate>,
    pub movable_key_y: Option<[u8; 16]>,
    pub movable_raw: Vec<u8>,
}
impl UniqueData {
    pub fn load(dirs: &UserDirs) -> Self {
        todo!("core-root-hw-crypto")
    }
    pub fn status(&self, dirs: &UserDirs, which: UniqueFile) -> UniqueStatus {
        todo!("core-root-hw-crypto")
    }
    pub fn is_linked(&self) -> bool {
        todo!("core-root-hw-crypto")
    }
}
pub fn path(dirs: &UserDirs, which: UniqueFile) -> PathBuf {
    todo!("core-root-hw-crypto")
}
pub fn unlink_console(dirs: &UserDirs) -> io::Result<()> {
    todo!("core-root-hw-crypto")
}

pub fn is_unique_crypto(file: &dyn RandomRead) -> bool {
    todo!("core-root-hw-crypto")
}
pub fn open_unique_crypto(file: Arc<dyn RandomRead>) -> io::Result<Arc<dyn RandomRead>> {
    todo!("core-root-hw-crypto")
}
pub fn create_unique_crypto(path: &Path) -> io::Result<Box<dyn Write + Send>> {
    todo!("core-root-hw-crypto")
}
