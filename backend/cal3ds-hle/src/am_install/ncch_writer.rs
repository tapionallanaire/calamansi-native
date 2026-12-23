// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/am/am.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-am-install`: AM core: CIA/ticket/TMD install, NCCH write, bundles, title and ticket paths and scans, trust chain.
//!
//! Writes a content while it arrives. An encrypted NCCH is decrypted on the way: extended header, ExeFS and RomFS each
//! have a counter of their own, and which key a part of the ExeFS needs says its header, which is encrypted too.

use aes::Aes128;
use aes::cipher::{KeyIvInit, StreamCipher, StreamCipherSeek};
use cal3ds_common::container::Z3dsWriter;
use cal3ds_common::files::UserDirs;
use cal3ds_fs::aes_keys::{Keys, slot};
use cal3ds_fs::ncch::NcchHeader;
use cal3ds_fs::seed;
use sha2::{Digest, Sha256};
use std::io::{self, Seek, Write};
use std::ops::Range;

const HEADER_SIZE: usize = size_of::<NcchHeader>();
const EXHEADER: Range<u64> = 0x200..0xA00;
const EXEFS_HEADER_SIZE: usize = 0x200;
const MEDIA_UNIT: u64 = 0x200;

type Key = [u8; 16];

/// A file for a content.
pub(super) trait Target: Write + Seek + Send {}
impl<T: Write + Seek + Send> Target for T {}

enum Output {
    Plain(Box<dyn Target>),
    Compressed(Box<Z3dsWriter<Box<dyn Target>>>),
}
impl Output {
    fn write(&mut self, data: &[u8]) -> Result<(), WriteError> {
        match self {
            Self::Plain(file) => file.write_all(data),
            Self::Compressed(file) => file.write_all(data),
        }
        .map_err(failed)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum WriteError {
    /// The NCCH is encrypted, and that is not allowed here.
    Encrypted,
    Failed,
}
fn failed(error: io::Error) -> WriteError {
    log::error!("Could not write a content: {error}");
    WriteError::Failed
}

/// A part that is encrypted. The rest is not.
struct Region {
    range: Range<u64>,
    /// Where the counter starts.
    base: u64,
    key: Key,
    counter: Key,
    is_exefs_header: bool,
}
impl Region {
    fn decrypt(&self, position: u64, data: &mut [u8]) {
        let mut cipher = ctr::Ctr128BE::<Aes128>::new(&self.key.into(), &self.counter.into());
        cipher.seek(position - self.base);
        cipher.apply_keystream(data);
    }
}

pub(super) struct NcchWriter {
    /// `None` once all is written.
    output: Option<Output>,
    may_decrypt: bool,
    error: Option<WriteError>,
    /// As it was received, for its signature.
    header: Vec<u8>,
    /// Anything else, for example a program of the DSi. It is stored as it is.
    is_ncch: bool,
    position: u64,
    regions: Vec<Region>,
    exefs_header: Vec<u8>,
    second_key: Key,
    /// Decrypted, for the signature of the header. Empty if there was none.
    exheader: Vec<u8>,
    buffer: Vec<u8>,
}
impl NcchWriter {
    pub fn new(file: Box<dyn Target>, may_decrypt: bool, compress: bool) -> io::Result<Self> {
        let output = if compress {
            Output::Compressed(Box::new(Z3dsWriter::new(
                file,
                *b"NCCH",
                Z3dsWriter::<Box<dyn Target>>::DEFAULT_FRAME_SIZE,
            )?))
        } else {
            Output::Plain(file)
        };
        Ok(Self {
            output: Some(output),
            may_decrypt,
            error: None,
            header: Vec::new(),
            is_ncch: false,
            position: 0,
            regions: Vec::new(),
            exefs_header: Vec::new(),
            second_key: [0; 16],
            exheader: Vec::new(),
            buffer: Vec::new(),
        })
    }

    /// After an error every later call gives the same one.
    pub fn write(&mut self, keys: &Keys, dirs: &UserDirs, data: &[u8]) -> Result<(), WriteError> {
        if let Some(error) = self.error {
            return Err(error);
        }
        let result = self.write_part(keys, dirs, data);
        self.error = result.err();
        result
    }
    /// Without this a compressed file is of no use.
    pub fn finish(&mut self) -> Result<(), WriteError> {
        match self.output.take() {
            Some(Output::Plain(mut file)) => file.flush().map_err(failed),
            Some(Output::Compressed(file)) => file.finish().map(drop).map_err(failed),
            None => Ok(()),
        }
    }
    /// Header and extended header of an NCCH.
    pub fn headers(&self) -> Option<(NcchHeader, &[u8])> {
        self.is_ncch.then(|| (bytemuck::pod_read_unaligned(&self.header), &self.exheader[..]))
    }

    fn write_part(&mut self, keys: &Keys, dirs: &UserDirs, mut data: &[u8]) -> Result<(), WriteError> {
        if self.header.len() < HEADER_SIZE {
            let (start, rest) = data.split_at(data.len().min(HEADER_SIZE - self.header.len()));
            self.header.extend_from_slice(start);
            data = rest;
            if self.header.len() < HEADER_SIZE {
                return Ok(());
            }
            let header: NcchHeader = bytemuck::pod_read_unaligned(&self.header);
            self.is_ncch = &header.magic == b"NCCH";
            let mut stored = self.header.clone();
            if self.is_ncch {
                if header.is_encrypted() {
                    if !self.may_decrypt {
                        log::error!("Blocked unauthorized encrypted CIA installation.");
                        return Err(WriteError::Encrypted);
                    }
                    self.prepare(&header, keys, dirs)?;
                }
                const NO_CRYPTO: u8 = 1 << 2;
                stored[std::mem::offset_of!(NcchHeader, flags) + 7] |= NO_CRYPTO;
            }
            self.output(&stored)?;
        }
        while !data.is_empty() {
            let region = self.next_region();
            let (is_encrypted, end) = match region {
                Some(i) if self.regions[i].range.contains(&self.position) => (true, self.regions[i].range.end),
                Some(i) => (false, self.regions[i].range.start),
                None => (false, u64::MAX),
            };
            let len = (data.len() as u64).min(end - self.position) as usize;
            let (part, rest) = data.split_at(len);
            data = rest;
            match region.filter(|_| is_encrypted) {
                Some(i) => {
                    let mut buffer = std::mem::take(&mut self.buffer);
                    buffer.clear();
                    buffer.extend_from_slice(part);
                    self.regions[i].decrypt(self.position, &mut buffer);
                    self.output(&buffer)?;
                    if self.regions[i].is_exefs_header {
                        self.exefs_header.extend_from_slice(&buffer);
                        if self.exefs_header.len() == EXEFS_HEADER_SIZE {
                            self.add_exefs_sections(i);
                        }
                    }
                    self.buffer = buffer;
                }
                None => self.output(part)?,
            }
        }
        Ok(())
    }
    /// Writes what is ready, and keeps the extended header.
    fn output(&mut self, data: &[u8]) -> Result<(), WriteError> {
        if self.is_ncch {
            let start = self.position.max(EXHEADER.start);
            let end = (self.position + data.len() as u64).min(EXHEADER.end);
            if start < end {
                self.exheader.resize((EXHEADER.end - EXHEADER.start) as usize, 0);
                let part = &data[(start - self.position) as usize..(end - self.position) as usize];
                self.exheader[(start - EXHEADER.start) as usize..][..part.len()].copy_from_slice(part);
            }
        }
        self.position += data.len() as u64;
        self.output.as_mut().ok_or(WriteError::Failed)?.write(data)
    }

    /// The region at the position, or else the next one behind it.
    fn next_region(&self) -> Option<usize> {
        let regions = || self.regions.iter().enumerate();
        let here = regions().find(|(_, region)| region.range.contains(&self.position));
        let next = || {
            let behind = regions().filter(|(_, region)| region.range.start > self.position);
            behind.min_by_key(|(_, region)| region.range.start)
        };
        here.or_else(next).map(|(i, _)| i)
    }

    fn prepare(&mut self, header: &NcchHeader, keys: &Keys, dirs: &UserDirs) -> Result<(), WriteError> {
        let (first_key, second_key) = keys_of(header, keys, dirs)?;
        self.second_key = second_key;
        let exefs = u64::from(header.exefs_offset) * MEDIA_UNIT;
        let romfs = u64::from(header.romfs_offset) * MEDIA_UNIT;

        // After GodMode9 (arm9/source/game/ncch.c).
        let counter = |section: u8, offset: u64| {
            let mut counter = [0; 16];
            counter[..8].copy_from_slice(&header.partition_id);
            if header.version == 1 {
                // As if one counter ran through the whole file.
                counter[12..].copy_from_slice(&(offset as u32).to_be_bytes());
            } else {
                counter[..8].reverse();
                counter[8] = section;
            }
            counter
        };
        if header.version > 2 {
            log::error!("Unknown NCCH version {}", header.version);
            return Err(WriteError::Failed);
        }
        let mut add = |range: Range<u64>, key, counter, is_exefs_header| {
            self.regions.push(Region { base: range.start, range, key, counter, is_exefs_header });
        };
        if header.exheader_size != 0 {
            add(EXHEADER, first_key, counter(1, EXHEADER.start), false);
        }
        if header.exefs_size != 0 {
            add(exefs..exefs + EXEFS_HEADER_SIZE as u64, first_key, counter(2, exefs), true);
        }
        if header.romfs_size != 0 {
            let end = romfs + u64::from(header.romfs_size) * MEDIA_UNIT;
            add(romfs..end, second_key, counter(3, romfs), false);
        }
        Ok(())
    }
    /// `index` is the region of the header of the ExeFS.
    fn add_exefs_sections(&mut self, index: usize) {
        let &Region { base, key: first_key, counter, .. } = &self.regions[index];
        for section in self.exefs_header.as_chunks::<0x10>().0.iter().take(8) {
            let [offset, size] = [8, 12].map(|at| u32::from_le_bytes(*section[at..].first_chunk().expect("in range")));
            if size == 0 {
                continue;
            }
            let is_first = section.starts_with(b"icon") || section.starts_with(b"banner");
            let start = base + EXEFS_HEADER_SIZE as u64 + u64::from(offset);
            self.regions.push(Region {
                range: start..start + u64::from(size).next_multiple_of(MEDIA_UNIT),
                base,
                key: if is_first { first_key } else { self.second_key },
                counter,
                is_exefs_header: false,
            });
        }
    }
}

/// The first key is for the extended header, the header of the ExeFS, icon and banner, the second for code and RomFS.
fn keys_of(header: &NcchHeader, keys: &Keys, dirs: &UserDirs) -> Result<(Key, Key), WriteError> {
    const FIXED_KEY: u8 = 1 << 0;
    const SEED_CRYPTO: u8 = 1 << 5;
    if header.flags[7] & FIXED_KEY != 0 {
        return Ok(([0; 16], [0; 16]));
    }
    let first_y: Key = *header.signature.first_chunk().expect("the signature is longer");
    let mut second_y = first_y;
    if header.flags[7] & SEED_CRYPTO != 0 {
        let Some(seed) = seed::get(dirs, header.program_id()) else {
            log::error!("Seed for program {:016X} not found", header.program_id());
            return Err(WriteError::Failed);
        };
        let hash = Sha256::new().chain_update(first_y).chain_update(seed).finalize();
        second_y.copy_from_slice(&hash[..16]);
    }
    let second_slot = match header.flags[3] {
        0 => slot::NCCH_SECURE1,
        1 => slot::NCCH_SECURE2,
        10 => slot::NCCH_SECURE3,
        11 => slot::NCCH_SECURE4,
        // The C++ goes on with a key of zeros and installs garbage.
        other => {
            log::error!("Unknown key slot {other} of an NCCH");
            return Err(WriteError::Failed);
        }
    };
    let key = |slot, y| {
        keys.with_y(slot, y).ok_or_else(|| {
            log::error!("The key X of slot {slot:#x} is missing");
            WriteError::Failed
        })
    };
    Ok((key(slot::NCCH_SECURE1, &first_y)?, key(second_slot, &second_y)?))
}
