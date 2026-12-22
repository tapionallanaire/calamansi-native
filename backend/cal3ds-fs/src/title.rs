// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-title-formats`: CIA container, ticket, TMD, certificates, OTP and seed database.
//!
//! CIA, ticket, title metadata, certificates and OTP. Sizes and offsets come from files the user picked:
//! check them before use.

use crate::ecc;
use crate::smdh::Smdh;
use crate::{LoadError, LoadResult};
use cal3ds_common::files::RandomRead;
use std::sync::Arc;

/// Bytes of the signature after the type word; `None` for an unknown type.
pub fn signature_size(kind: u32) -> Option<usize> {
    match kind {
        0x10000 | 0x10003 => Some(0x200),
        0x10001 | 0x10004 => Some(0x100),
        0x10002 | 0x10005 => Some(0x3C),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Content {
    pub id: u32,
    pub index: u16,
    /// Bits 0 encrypted, 14 optional, 15 shared.
    pub kind: u16,
    pub size: u64,
    pub hash: [u8; 0x20],
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TitleMetadata {
    pub signature_type: u32,
    pub signature: Vec<u8>,
    pub issuer: String,
    pub format_version: u8,
    pub system_version: u64,
    pub title_id: u64,
    pub title_type: u32,
    pub save_size: u32,
    pub title_version: u16,
    pub boot_content: u16,
    pub contents: Vec<Content>,
    signed: Vec<u8>,
}
impl TitleMetadata {
    pub fn parse(data: &[u8]) -> LoadResult<Self> {
        todo!("fs-title-formats")
    }
    pub fn to_bytes(&self) -> Vec<u8> {
        todo!("fs-title-formats")
    }
    pub fn content_iv(&self, index: usize) -> [u8; 16] {
        todo!("fs-title-formats")
    }
    pub fn signed_data(&self) -> &[u8] {
        &self.signed
    }
    pub fn hashes_match(&self) -> bool {
        todo!("fs-title-formats")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ticket {
    pub signature_type: u32,
    pub signature: Vec<u8>,
    pub issuer: String,
    pub format_version: u8,
    pub title_key: [u8; 16],
    pub ticket_id: u64,
    pub console_id: u32,
    pub title_id: u64,
    pub title_version: u16,
    pub common_key_index: u8,
    raw: Vec<u8>,
}
impl Ticket {
    pub fn parse(data: &[u8]) -> LoadResult<Self> {
        todo!("fs-title-formats")
    }
    pub fn to_bytes(&self) -> Vec<u8> {
        self.raw.clone()
    }
    /// `None` without the common key.
    pub fn decrypted_title_key(&self) -> Option<[u8; 16]> {
        todo!("fs-title-formats")
    }
    pub fn is_personal(&self) -> bool {
        todo!("fs-title-formats")
    }
    pub fn has_rights(&self, content: u16) -> bool {
        todo!("fs-title-formats")
    }
    pub fn signed_data(&self) -> Vec<u8> {
        todo!("fs-title-formats")
    }
}

/// CIA file. Contents stay in the file.
pub struct Cia {
    pub ticket: Ticket,
    pub tmd: TitleMetadata,
    pub dependencies: Vec<u64>,
    pub core_version: u32,
    pub smdh: Option<Smdh>,
    pub layout: CiaLayout,
    file: Option<Arc<dyn RandomRead>>,
}
/// Offsets and sizes of the sections, known once the 0x2020 bytes of the header are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CiaLayout {
    pub certificates: (u64, u32),
    pub ticket: (u64, u32),
    pub tmd: (u64, u32),
    pub contents: (u64, u64),
    pub metadata: (u64, u32),
    present: Vec<u8>,
}
impl CiaLayout {
    pub const HEADER_SIZE: usize = 0x2020;
    pub fn parse(header: &[u8]) -> LoadResult<Self> {
        todo!("fs-title-formats")
    }
    pub fn is_present(&self, index: u16) -> bool {
        self.present.get(index as usize >> 3).is_some_and(|byte| byte & (0x80 >> (index & 7)) != 0)
    }
}
impl Cia {
    pub fn open(file: Arc<dyn RandomRead>) -> LoadResult<Self> {
        todo!("fs-title-formats")
    }
    /// Offset in the file and size.
    pub fn content(&self, index: usize) -> Option<(u64, u64)> {
        todo!("fs-title-formats")
    }
    pub fn content_file(&self, index: usize) -> LoadResult<Arc<dyn RandomRead>> {
        todo!("fs-title-formats")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Certificate {
    pub signature_type: u32,
    pub signature: Vec<u8>,
    pub issuer: [u8; 0x40],
    pub key_type: u32,
    pub name: [u8; 0x40],
    pub expiration: u32,
    pub public_key: Vec<u8>,
    private_key: Option<ecc::PrivateKey>,
}
impl Certificate {
    /// With the bytes it took.
    pub fn parse(data: &[u8]) -> LoadResult<(Self, usize)> {
        todo!("fs-title-formats")
    }
    /// The signature with its type is padded to 0x40 bytes (0x80 for ECDSA), and the signed part behind it to a multiple
    /// of 0x40 above its size.
    pub fn to_bytes(&self) -> Vec<u8> {
        todo!("fs-title-formats")
    }
    pub fn verify_issued_by(&self, issuer: &Certificate) -> bool {
        todo!("fs-title-formats")
    }
    pub fn verify(&self, data: &[u8], signature: &ecc::Signature) -> bool {
        todo!("fs-title-formats")
    }
    pub fn sign(&self, data: &[u8]) -> Option<ecc::Signature> {
        todo!("fs-title-formats")
    }
    pub fn agree(&self, other: &ecc::PublicKey) -> Option<Vec<u8>> {
        todo!("fs-title-formats")
    }
    /// A child certificate with a new key, signed by `parent`.
    pub fn issue_ecc(parent: &Certificate, issuer: [u8; 0x40], name: [u8; 0x40], expiration: u32) -> Option<Self> {
        todo!("fs-title-formats")
    }
    pub fn from_private_key(
        issuer: [u8; 0x40],
        name: [u8; 0x40],
        expiration: u32,
        key: ecc::PrivateKey,
        signature: ecc::Signature,
    ) -> Self {
        todo!("fs-title-formats")
    }
}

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
    pub fn is_dev(&self) -> bool {
        self.system_type != 0
    }
    pub fn parse(data: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Result<Self, LoadError> {
        todo!("fs-title-formats")
    }
}
