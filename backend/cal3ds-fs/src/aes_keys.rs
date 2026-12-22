// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-hw-crypto`: Console crypto: AES key slots, CCM, RSA, sect233r1 ECC and console-unique data.
//!
//! AES key slots, the key scrambler and CCM. Keys come only from `aes_keys.txt` or a boot ROM dump in
//! the user's folder. `default_keys.h` of the C++ carries console keys; none of it is ported.

use cal3ds_common::files::UserDirs;
use std::sync::OnceLock;

pub type Key = [u8; 16];
pub type Iv = [u8; 16];

/// Key slots by use.
pub mod slot {
    pub const SSL: usize = 0x0D;
    pub const NCCH_SECURE3: usize = 0x18;
    pub const NCCH_SECURE4: usize = 0x1B;
    pub const NCCH_SECURE2: usize = 0x25;
    pub const NCCH_SECURE1: usize = 0x2C;
    pub const UDS_DATA: usize = 0x2D;
    pub const CECD_DATA: usize = 0x2E;
    pub const APT_WRAP: usize = 0x31;
    pub const FRD: usize = 0x36;
    pub const BOSS_DATA: usize = 0x38;
    pub const DLP_NFC_DATA: usize = 0x39;
    pub const TICKET_COMMON: usize = 0x3D;
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NfcSecret {
    pub phrase: Vec<u8>,
    pub seed: Vec<u8>,
    pub hmac_key: Vec<u8>,
}

/// All keys that were found. Read once; every user holds the same.
#[derive(Default)]
pub struct Keys {
    slots: Vec<KeySlot>,
}
#[derive(Clone, Copy, Default)]
struct KeySlot {
    x: Option<Key>,
    y: Option<Key>,
    normal: Option<Key>,
}

impl Keys {
    pub fn load(dirs: &UserDirs) -> Self {
        todo!("core-root-hw-crypto")
    }
    pub fn normal(&self, slot: usize) -> Option<Key> {
        todo!("core-root-hw-crypto")
    }
    /// The scrambler with the slot's X and this Y.
    pub fn with_y(&self, slot: usize, y: &Key) -> Option<Key> {
        todo!("core-root-hw-crypto")
    }
    pub fn common(&self, index: u8) -> Option<Key> {
        todo!("core-root-hw-crypto")
    }
    /// The slot 0x39 with the DLP or the NFC key Y.
    pub fn dlp_nfc(&self, nfc: bool) -> Option<Key> {
        todo!("core-root-hw-crypto")
    }
    pub fn nfc_secret(&self, locked: bool) -> Option<&NfcSecret> {
        todo!("core-root-hw-crypto")
    }
    pub fn nfc_iv(&self) -> Option<Iv> {
        todo!("core-root-hw-crypto")
    }
    pub fn otp(&self) -> Option<(Key, Iv)> {
        todo!("core-root-hw-crypto")
    }
    pub fn movable(&self, cmac: bool) -> Option<Key> {
        todo!("core-root-hw-crypto")
    }
    pub fn dlp_checksum_iv(&self) -> Option<Iv> {
        todo!("core-root-hw-crypto")
    }
}

/// The user's keys, for code that gets no [`Keys`] handed in.
pub fn keys() -> &'static Keys {
    KEYS.get_or_init(Keys::default)
}
/// Before the first use of [`keys`].
pub fn init_keys(dirs: &UserDirs) {
    KEYS.get_or_init(|| Keys::load(dirs));
}
static KEYS: OnceLock<Keys> = OnceLock::new();

/// AES-CCM as `ps:PS` and `apt` use it: 12-byte nonce, 16-byte MAC at the end.
pub fn ccm_encrypt(key: &Key, nonce: &[u8; 12], data: &[u8]) -> Vec<u8> {
    todo!("core-root-hw-crypto")
}
/// Empty if the MAC does not match.
pub fn ccm_decrypt(key: &Key, nonce: &[u8; 12], data: &[u8]) -> Vec<u8> {
    todo!("core-root-hw-crypto")
}
