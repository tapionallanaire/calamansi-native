// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-title-formats`: CIA container, ticket, TMD, certificates, OTP and seed database.
//!
//! Tickets: the key of a title, and which of its contents were bought.

use super::{decrypt_cbc, field, iv_of, put, put_text, split_signature, text};
use crate::aes_keys::{self, Keys};
use crate::ecc;
use crate::unique::UniqueData;
use crate::{LoadError, LoadResult};
use cal3ds_common::files;
use sha1::{Digest, Sha1};
use std::path::Path;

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
    /// As it was read; empty if it was not. Has the fields that nobody asks for.
    body: Vec<u8>,
    content_index: Vec<u8>,
    loaded_size: usize,
}

const BODY_SIZE: usize = 0x164;
/// Of the main header of the content index and of each index header behind it.
const HEADER_SIZE: usize = 0x14;
/// The index header of the rights has this type.
const RIGHTS: u16 = 3;
/// Two bytes nobody knows, the first content, and a bit for each of the 1024 contents from there.
const RIGHTS_SIZE: usize = 0x84;

impl Ticket {
    pub fn parse(data: &[u8]) -> LoadResult<Self> {
        let (signature_type, signature, signed) = split_signature(data)?;
        let (body, index) = signed.split_at_checked(BODY_SIZE).ok_or(LoadError::Error)?;
        // The size of the content index is its second word.
        let index_size = index.get(4..).and_then(|rest| rest.first_chunk()).ok_or(LoadError::Error)?;
        let index = index.get(..u32::from_be_bytes(*index_size) as usize).ok_or(LoadError::Error)?;
        Ok(Self {
            signature_type,
            signature,
            issuer: text(&body[..0x40]),
            format_version: body[0x7C],
            title_key: field(body, 0x7F),
            ticket_id: u64::from_be_bytes(field(body, 0x90)),
            console_id: u32::from_be_bytes(field(body, 0x98)),
            title_id: u64::from_be_bytes(field(body, 0x9C)),
            title_version: u16::from_be_bytes(field(body, 0xA6)),
            common_key_index: body[0xB1],
            body: body.to_vec(),
            content_index: index.to_vec(),
            loaded_size: data.len(),
        })
    }
    /// Without what followed the content index in the file.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = self.signature_type.to_be_bytes().to_vec();
        out.extend_from_slice(&self.signature);
        // Never none, so it is 0x40 behind an ECDSA signature.
        out.resize((out.len() + 1).next_multiple_of(super::SECTION_ALIGNMENT), 0);
        out.extend(self.signed_data());
        out
    }
    pub fn load(path: &Path) -> LoadResult<Self> {
        Self::parse(&files::read(path).map_err(|_| LoadError::Error)?)
    }
    pub fn save(&self, path: &Path) -> LoadResult {
        files::write_atomic(path, &self.to_bytes()).map_err(|_| LoadError::Error)
    }
    /// Of the data it was read from, with anything behind the ticket. `am` reports it as the size of the ticket.
    pub fn loaded_size(&self) -> usize {
        self.loaded_size
    }

    /// `None` without the common key.
    pub fn decrypted_title_key(&self) -> Option<[u8; 16]> {
        self.title_key_with(aes_keys::keys())
    }
    pub(super) fn title_key_with(&self, keys: &Keys) -> Option<[u8; 16]> {
        let Some(common) = keys.common(self.common_key_index) else {
            log::error!("CommonKey {} missing", self.common_key_index);
            return None;
        };
        let mut key = self.title_key;
        decrypt_cbc(&common, &iv_of(self.title_id), &mut key);
        Some(key)
    }
    /// Takes the encryption for one console off the title key. The signature is over the ticket without it, so this comes
    /// before a check of the signature, and once only. Does nothing to a ticket that is for every console.
    pub fn fix_up_title_key(&mut self, console: &UniqueData) -> LoadResult {
        if self.console_id == 0 {
            return Ok(());
        }
        let (Some(otp), Some(certificate)) = (&console.otp, &console.console_certificate) else {
            log::error!("Tried to fixup a ticket without a valid OTP/CTCert");
            return Err(LoadError::Error);
        };
        if self.console_id != otp.device_id {
            log::error!("Tried to fixup a ticket that does not correspond to this console");
            return Err(LoadError::Error);
        }
        let public = ecc::PublicKey::from_bytes(&field(&self.patched_body(), 0x40));
        let Some(shared) = certificate.agree(&public) else {
            log::error!("Failed to perform ECDH agreement");
            return Err(LoadError::Error);
        };
        let key = field(&Sha1::digest(shared), 0);
        decrypt_cbc(&key, &iv_of(self.ticket_id), &mut self.title_key);
        Ok(())
    }
    /// Whether it was issued to this console alone.
    pub fn is_personal(&self, console: &UniqueData) -> bool {
        if self.console_id == 0 {
            return false;
        }
        let Some(otp) = &console.otp else {
            log::error!("Invalid OTP");
            return false;
        };
        self.console_id == otp.device_id
    }

    /// False for every content if the content index is damaged.
    pub fn has_rights(&self, content: u16) -> bool {
        let Some(fields) = self.rights() else {
            log::error!("Bad content index in ticket {:016X} of title {:016X}", self.ticket_id, self.title_id);
            return false;
        };
        // From GodMode9 (arm9/source/game/ticket.c): without fields the first 256 contents, else the fields in order until
        // one starts behind the content or has its bit set.
        if fields.is_empty() {
            return content < 256;
        }
        fields
            .iter()
            .map_while(|entry| Some((entry, content.checked_sub(u16::from_be_bytes(field(*entry, 2)))?)))
            .any(|(entry, bit)| entry[4..].get(usize::from(bit / 8)).is_some_and(|byte| byte & 1 << (bit % 8) != 0))
    }
    /// `None` if the index is damaged.
    fn rights(&self) -> Option<Vec<&[u8; RIGHTS_SIZE]>> {
        let index = &self.content_index[..];
        let u16_at = |data: &[u8], at| u16::from_be_bytes(field(data, at));
        let u32_at = |data: &[u8], at| u32::from_be_bytes(field(data, at)) as usize;
        let header = index.first_chunk::<HEADER_SIZE>()?;
        if u16_at(header, 0) != 1
            || usize::from(u16_at(header, 2)) != HEADER_SIZE
            || u32_at(header, 4) != index.len()
            || usize::from(u16_at(header, 0xE)) != HEADER_SIZE
        {
            return None;
        }
        let headers = index.get(u32_at(header, 8)..)?.as_chunks::<HEADER_SIZE>().0;
        let mut fields = Vec::new();
        for header in headers.get(..usize::from(u16_at(header, 0xC)))? {
            let kind = u16_at(header, 0x10);
            if kind != RIGHTS || u32_at(header, 8) != RIGHTS_SIZE {
                log::warn!("Unsupported index header type {kind} in ticket {:016X}", self.ticket_id);
                continue;
            }
            let entries = index.get(u32_at(header, 0)..)?.as_chunks().0.get(..u32_at(header, 4))?;
            // More than there is room for means that headers share entries. The C++ takes that, but a small file could
            // then ask for terabytes.
            if fields.len() + entries.len() > index.len() / RIGHTS_SIZE {
                return None;
            }
            fields.extend(entries);
        }
        Some(fields)
    }

    /// The body with the fields as they are now, and the content index.
    pub fn signed_data(&self) -> Vec<u8> {
        let mut out = self.patched_body();
        out.extend_from_slice(&self.content_index);
        out
    }
    fn patched_body(&self) -> Vec<u8> {
        let mut body = self.body.clone();
        body.resize(BODY_SIZE, 0);
        put_text(&mut body[..0x40], &self.issuer);
        body[0x7C] = self.format_version;
        put(&mut body, 0x7F, &self.title_key);
        put(&mut body, 0x90, &self.ticket_id.to_be_bytes());
        put(&mut body, 0x98, &self.console_id.to_be_bytes());
        put(&mut body, 0x9C, &self.title_id.to_be_bytes());
        put(&mut body, 0xA6, &self.title_version.to_be_bytes());
        body[0xB1] = self.common_key_index;
        body
    }
}
