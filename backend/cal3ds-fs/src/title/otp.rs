// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-title-formats`: CIA container, ticket, TMD, certificates, OTP and seed database.
//!
//! The one-time-programmable memory of a console, with its number and the key of its certificate.

use super::{decrypt_cbc, field};
use crate::LoadError;
use sha2::{Digest, Sha256};

/// `otp.bin` of the user's console.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Otp {
    pub device_id: u32,
    /// 0 on a retail console. The name of its certificate ends with it.
    pub system_type: u8,
    /// Big endian in the file if the version of the OTP is below 5.
    pub certificate_expiration: u32,
    pub certificate_private_key: [u8; 0x20],
    pub certificate_signature: [u8; 0x3C],
}
/// Not derived: that would print the private key.
impl std::fmt::Debug for Otp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Otp").field("system_type", &self.system_type).finish_non_exhaustive()
    }
}
impl Otp {
    const SIZE: usize = 0x100;
    /// The SHA-256 of what is in front of it.
    const HASH: usize = 0xE0;
    const MAGIC: [u8; 4] = 0xDEAD_B00F_u32.to_le_bytes();

    pub fn is_dev(&self) -> bool {
        self.system_type != 0
    }
    /// Takes the file as the console has it or already decrypted.
    pub fn parse(data: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Result<Self, LoadError> {
        let Ok(mut otp) = <[u8; Self::SIZE]>::try_from(data) else {
            log::error!("Invalid OTP size");
            return Err(LoadError::Error);
        };
        if !otp.starts_with(&Self::MAGIC) {
            decrypt_cbc(key, iv, &mut otp);
            if !otp.starts_with(&Self::MAGIC) {
                log::error!("OTP failed to decrypt (or uses dev keys)");
                return Err(LoadError::Error);
            }
        }
        if Sha256::digest(&otp[..Self::HASH])[..] != otp[Self::HASH..] {
            log::error!("OTP is corrupted");
            return Err(LoadError::Error);
        }
        let expiration = field(&otp, 0x20);
        Ok(Self {
            device_id: u32::from_le_bytes(field(&otp, 4)),
            system_type: otp[0x19],
            certificate_expiration: if otp[0x18] < 5 {
                u32::from_be_bytes(expiration)
            } else {
                u32::from_le_bytes(expiration)
            },
            certificate_private_key: field(&otp, 0x24),
            certificate_signature: field(&otp, 0x44),
        })
    }
}
