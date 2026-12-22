// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-title-formats`: CIA container, ticket, TMD, certificates, OTP and seed database.
//!
//! CIA, ticket, title metadata, certificates and OTP. Sizes and offsets come from files the user picked:
//! check them before use.
//!
//! Except for the CIA header and the OTP everything is big endian. Tickets, title metadata and certificates start with a
//! signature: its type, the signature, and zeros up to a multiple of 0x40, where the signed part begins.

use crate::{LoadError, LoadResult};
use aes::Aes128;
use aes::cipher::block_padding::NoPadding;
use aes::cipher::{BlockDecryptMut, KeyIvInit};

mod certificate;
mod cia;
mod otp;
#[cfg(test)]
mod tests;
mod ticket;
mod tmd;

pub use certificate::{Certificate, public_key_type};
pub use cia::{Cia, CiaLayout};
pub use otp::Otp;
pub use ticket::Ticket;
pub use tmd::{Content, TitleMetadata, content_index};

/// `FileSys::SignatureType`.
pub mod signature_type {
    pub const RSA_4096_SHA1: u32 = 0x10000;
    pub const RSA_2048_SHA1: u32 = 0x10001;
    pub const ELLIPTIC_SHA1: u32 = 0x10002;
    pub const RSA_4096_SHA256: u32 = 0x10003;
    pub const RSA_2048_SHA256: u32 = 0x10004;
    pub const ECDSA_SHA256: u32 = 0x10005;
}

/// Bytes of the signature after the type word; `None` for an unknown type.
pub fn signature_size(kind: u32) -> Option<usize> {
    use signature_type::*;
    match kind {
        RSA_4096_SHA1 | RSA_4096_SHA256 => Some(0x200),
        RSA_2048_SHA1 | RSA_2048_SHA256 => Some(0x100),
        ELLIPTIC_SHA1 | ECDSA_SHA256 => Some(0x3C),
        _ => None,
    }
}

const SECTION_ALIGNMENT: usize = 0x40;

/// Type, signature, and the rest of `data` from the signed part on.
///
/// As in the C++, the signed part behind an ECDSA signature is expected at 0x40, although certificates and tickets are
/// written with it at 0x80. No title of the shop has such a signature.
fn split_signature(data: &[u8]) -> LoadResult<(u32, Vec<u8>, &[u8])> {
    let kind = u32::from_be_bytes(*data.first_chunk().ok_or(LoadError::Error)?);
    let Some(size) = signature_size(kind) else {
        log::error!("Bad signature {kind:#x}");
        return Err(LoadError::Error);
    };
    let signature = data.get(4..4 + size).ok_or(LoadError::Error)?;
    let signed = data.get((4 + size).next_multiple_of(SECTION_ALIGNMENT)..).ok_or(LoadError::Error)?;
    Ok((kind, signature.to_vec(), signed))
}

/// The caller has checked that `data` is long enough.
fn field<const N: usize>(data: &[u8], at: usize) -> [u8; N] {
    *data[at..].first_chunk().expect("the length was checked")
}
fn put(data: &mut [u8], at: usize, value: &[u8]) {
    data[at..at + value.len()].copy_from_slice(value);
}
/// A text field ends at its first zero.
fn text(field: &[u8]) -> String {
    let end = field.iter().position(|byte| *byte == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}
/// Leaves a field alone that has this text already, because what follows the zero is signed too.
fn put_text(field: &mut [u8], value: &str) {
    if text(field) != value {
        let len = value.len().min(field.len());
        field.fill(0);
        put(field, 0, &value.as_bytes()[..len]);
    }
}

/// AES-CBC in place. The length is a multiple of 16.
fn decrypt_cbc(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) {
    cbc::Decryptor::<Aes128>::new(key.into(), iv.into())
        .decrypt_padded_mut::<NoPadding>(data)
        .expect("a whole number of blocks");
}
/// Titles and tickets take their big-endian id as the start of the IV.
fn iv_of(id: u64) -> [u8; 16] {
    (u128::from(id) << 64).to_be_bytes()
}
