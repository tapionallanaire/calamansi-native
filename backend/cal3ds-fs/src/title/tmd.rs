// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-title-formats`: CIA container, ticket, TMD, certificates, OTP and seed database.
//!
//! Title metadata: which contents a title has, with their hashes.

use super::{CiaLayout, field, put, put_text, signature_size, split_signature, text};
use crate::{LoadError, LoadResult};
use cal3ds_common::files;
use sha2::{Digest, Sha256};
use std::path::Path;

/// Positions of the contents that have a fixed meaning in a program.
pub mod content_index {
    pub const MAIN: usize = 0;
    pub const MANUAL: usize = 1;
    pub const DLP: usize = 2;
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
impl Content {
    pub const ENCRYPTED: u16 = 1 << 0;
    pub const DISC: u16 = 1 << 2;
    pub const CFM: u16 = 1 << 3;
    pub const OPTIONAL: u16 = 1 << 14;
    pub const SHARED: u16 = 1 << 15;
    const SIZE: usize = 0x30;

    pub fn is_encrypted(&self) -> bool {
        self.kind & Self::ENCRYPTED != 0
    }
    pub fn is_optional(&self) -> bool {
        self.kind & Self::OPTIONAL != 0
    }

    fn parse(data: &[u8; Self::SIZE]) -> Self {
        Self {
            id: u32::from_be_bytes(field(data, 0)),
            index: u16::from_be_bytes(field(data, 4)),
            kind: u16::from_be_bytes(field(data, 6)),
            size: u64::from_be_bytes(field(data, 8)),
            hash: field(data, 0x10),
        }
    }
    fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut out = [0; Self::SIZE];
        put(&mut out, 0, &self.id.to_be_bytes());
        put(&mut out, 4, &self.index.to_be_bytes());
        put(&mut out, 6, &self.kind.to_be_bytes());
        put(&mut out, 8, &self.size.to_be_bytes());
        put(&mut out, 0x10, &self.hash);
        out
    }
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
    /// As it was read; empty if it was not. Has the fields that nobody asks for.
    body: Vec<u8>,
}

const BODY_SIZE: usize = 0x9C4;
/// The signature is over what comes before the content infos. The last thing in it is their hash.
const INFO_HASH: usize = 0xA4;
const INFOS: usize = 0xC4;
/// First content, number of contents, and the hash over their records.
const INFO_SIZE: usize = 0x24;

impl TitleMetadata {
    pub fn parse(data: &[u8]) -> LoadResult<Self> {
        let (signature_type, signature, signed) = split_signature(data)?;
        let (body, contents) = signed.split_at_checked(BODY_SIZE).ok_or(LoadError::Error)?;
        let count = usize::from(u16::from_be_bytes(field(body, 0x9E)));
        let Some(contents) = contents.as_chunks().0.get(..count) else {
            log::error!("Malformed TMD: no room for {count} contents in {:#x} bytes", data.len());
            return Err(LoadError::InvalidFormat);
        };
        Ok(Self {
            signature_type,
            signature,
            issuer: text(&body[..0x40]),
            format_version: body[0x40],
            system_version: u64::from_be_bytes(field(body, 0x44)),
            title_id: u64::from_be_bytes(field(body, 0x4C)),
            title_type: u32::from_be_bytes(field(body, 0x54)),
            save_size: u32::from_be_bytes(field(body, 0x5A)),
            title_version: u16::from_be_bytes(field(body, 0x9C)),
            boot_content: u16::from_be_bytes(field(body, 0xA0)),
            contents: contents.iter().map(Content::parse).collect(),
            body: body.to_vec(),
        })
    }
    /// With the count and the hashes of the contents as they are now, all of them in the first content info. Metadata that
    /// came with several infos thus loses its valid signature, as in the C++. Empty for an unknown signature type.
    pub fn to_bytes(&self) -> Vec<u8> {
        let Some(signature_size) = signature_size(self.signature_type) else { return Vec::new() };
        let count = self.contents.len() as u16;
        let contents: Vec<u8> =
            self.contents[..usize::from(count)].iter().flat_map(|content| content.to_bytes()).collect();

        let mut body = self.body.clone();
        body.resize(BODY_SIZE, 0);
        put_text(&mut body[..0x40], &self.issuer);
        body[0x40] = self.format_version;
        put(&mut body, 0x44, &self.system_version.to_be_bytes());
        put(&mut body, 0x4C, &self.title_id.to_be_bytes());
        put(&mut body, 0x54, &self.title_type.to_be_bytes());
        put(&mut body, 0x5A, &self.save_size.to_be_bytes());
        put(&mut body, 0x9C, &self.title_version.to_be_bytes());
        put(&mut body, 0x9E, &count.to_be_bytes());
        put(&mut body, 0xA0, &self.boot_content.to_be_bytes());
        body[INFOS..].fill(0);
        put(&mut body, INFOS + 2, &count.to_be_bytes());
        put(&mut body, INFOS + 4, &Sha256::digest(&contents));
        let info_hash = Sha256::digest(&body[INFOS..]);
        put(&mut body, INFO_HASH, &info_hash);

        let mut out = self.signature_type.to_be_bytes().to_vec();
        out.extend_from_slice(&self.signature);
        out.resize(4 + signature_size, 0);
        out.resize(out.len().next_multiple_of(super::SECTION_ALIGNMENT), 0);
        out.extend(body);
        out.extend(contents);
        out
    }
    pub fn load(path: &Path) -> LoadResult<Self> {
        let data = files::read(path).map_err(|_| LoadError::Error)?;
        Self::parse(&data).inspect_err(|_| log::error!("Failed to load TMD from file {}", path.display()))
    }
    pub fn save(&self, path: &Path) -> LoadResult {
        let data = self.to_bytes();
        if data.is_empty() {
            return Err(LoadError::Error);
        }
        files::write_atomic(path, &data).map_err(|_| LoadError::Error)
    }

    /// By position in `contents`. Zeros if there is no such content.
    pub fn content_iv(&self, index: usize) -> [u8; 16] {
        let mut iv = [0; 16];
        if let Some(content) = self.contents.get(index) {
            put(&mut iv, 0, &content.index.to_be_bytes());
        }
        iv
    }
    /// Of all contents, or of those that are in the CIA.
    pub fn combined_size(&self, cia: Option<&CiaLayout>) -> u64 {
        self.present(cia).fold(0, |sum, content| sum.wrapping_add(content.size))
    }
    /// Whether one of the contents is encrypted, or one of those that are in the CIA.
    pub fn has_encrypted_content(&self, cia: Option<&CiaLayout>) -> bool {
        self.present(cia).any(Content::is_encrypted)
    }
    fn present<'a>(&'a self, cia: Option<&'a CiaLayout>) -> impl Iterator<Item = &'a Content> {
        self.contents.iter().filter(move |content| cia.is_none_or(|cia| cia.is_present(content.index)))
    }

    /// As it was read. Changes to the fields do not show here.
    pub fn signed_data(&self) -> &[u8] {
        self.body.get(..INFOS).unwrap_or_default()
    }
    /// Checks the hash of the content infos, and with these the records of the contents. The signature does not cover
    /// either.
    pub fn hashes_match(&self) -> bool {
        let Some(infos) = self.body.get(INFOS..) else { return false };
        if Sha256::digest(infos)[..] != self.body[INFO_HASH..INFOS] {
            return false;
        }
        let mut rest = &self.contents[..];
        for info in infos.as_chunks::<INFO_SIZE>().0 {
            let first = usize::from(u16::from_be_bytes(field(info, 0)));
            let count = usize::from(u16::from_be_bytes(field(info, 2)));
            if count == 0 {
                break;
            }
            if first != self.contents.len() - rest.len() || count > rest.len() {
                return false;
            }
            let (covered, behind) = rest.split_at(count);
            let mut hash = Sha256::new();
            covered.iter().for_each(|content| hash.update(content.to_bytes()));
            if hash.finalize()[..] != info[4..] {
                return false;
            }
            rest = behind;
        }
        rest.is_empty()
    }

    /// To the debug log.
    pub fn print(&self) {
        log::debug!("{} chunks", self.contents.len());
        let infos = self.body.get(INFOS..).unwrap_or_default().as_chunks::<INFO_SIZE>().0;
        for (i, info) in infos.iter().enumerate() {
            let first = usize::from(u16::from_be_bytes(field(info, 0)));
            let count = usize::from(u16::from_be_bytes(field(info, 2)));
            if count == 0 {
                continue;
            }
            log::debug!("Content info {i}: index {first:04X}, command count {count:04X}");
            for Content { id, index, kind, size, .. } in self.contents.iter().skip(first).take(count) {
                log::debug!("    ID {id:08X}, Index {index:04X}, Type {kind:04x}, Size {size:016X}");
            }
        }
    }
}
