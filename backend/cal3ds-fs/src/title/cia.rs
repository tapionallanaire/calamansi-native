// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-title-formats`: CIA container, ticket, TMD, certificates, OTP and seed database.
//!
//! CIA files. One that arrives in pieces is read with [`CiaLayout::parse`], [`Ticket::parse`] and
//! [`TitleMetadata::parse`]; [`Cia::open`] reads a whole one, also from memory (`Vec<u8>` is a [`RandomRead`]).

use super::{Ticket, TitleMetadata, field};
use crate::smdh::Smdh;
use crate::{LoadError, LoadResult};
use cal3ds_common::files::{FileLayer, RandomRead};
use std::io;
use std::sync::Arc;

/// CIA file. Contents stay in the file.
pub struct Cia {
    pub ticket: Ticket,
    pub tmd: TitleMetadata,
    /// Always 0x30, zeros if the file has none.
    pub dependencies: Vec<u64>,
    pub core_version: u32,
    pub smdh: Option<Smdh>,
    pub layout: CiaLayout,
    file: Option<Arc<dyn RandomRead>>,
}
/// Offsets and sizes of the sections, known once the 0x2020 bytes of the header are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CiaLayout {
    pub kind: u16,
    pub version: u16,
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
        /// The end of a section, up to the start of the next one. Wraps as in the C++ if the file is damaged.
        fn next(start: u64, size: u64) -> u64 {
            start.wrapping_add(size).wrapping_add(0x3F) & !0x3F
        }
        let header = header.first_chunk::<{ Self::HEADER_SIZE }>().ok_or(LoadError::Error)?;
        let size = |at| u32::from_le_bytes(field(header, at));
        let certificates = (next(0, size(0).into()), size(8));
        let ticket = (next(certificates.0, certificates.1.into()), size(0xC));
        let tmd = (next(ticket.0, ticket.1.into()), size(0x10));
        let contents = (next(tmd.0, tmd.1.into()), u64::from_le_bytes(field(header, 0x18)));
        Ok(Self {
            kind: u16::from_le_bytes(field(header, 4)),
            version: u16::from_le_bytes(field(header, 6)),
            certificates,
            ticket,
            tmd,
            contents,
            metadata: (next(contents.0, contents.1), size(0x14)),
            present: header[0x20..].to_vec(),
        })
    }
    /// The first content is the top bit of the first byte.
    pub fn is_present(&self, index: u16) -> bool {
        self.present.get(index as usize >> 3).is_some_and(|byte| byte & (0x80 >> (index & 7)) != 0)
    }
    /// Offset in the file and size of the content at this position in the metadata. One that the file leaves out has the
    /// size 0 and takes no room. `None` if the title does not have so many contents.
    ///
    /// As in the C++, the position is also what is looked up in the header, not the index that the content says it has.
    /// They only differ if the metadata skips an index.
    pub fn content(&self, tmd: &TitleMetadata, index: usize) -> Option<(u64, u64)> {
        let size = |i: usize| if self.is_present(i as u16) { tmd.contents[i].size } else { 0 };
        // Damaged sizes end up behind every file.
        (index < tmd.contents.len())
            .then(|| ((0..index).fold(self.contents.0, |offset, i| offset.saturating_add(size(i))), size(index)))
    }

    /// To the debug log, with the contents if `tmd` is known.
    pub fn print(&self, tmd: Option<&TitleMetadata>) {
        log::debug!("Type: {}, version: {}", self.kind, self.version);
        for (name, offset, size) in [
            ("Certificates", self.certificates.0, self.certificates.1.into()),
            ("Ticket", self.ticket.0, self.ticket.1.into()),
            ("TMD", self.tmd.0, self.tmd.1.into()),
            ("Meta", self.metadata.0, self.metadata.1.into()),
            ("Contents", self.contents.0, self.contents.1),
        ] {
            log::debug!("{name}: {size:#010x} bytes at {offset:#010x}");
        }
        // Each offset is a sum over the contents before it, so do not work them out for nothing.
        if !log::log_enabled!(log::Level::Debug) {
            return;
        }
        for i in 0..tmd.map_or(0, |tmd| tmd.contents.len()) {
            if let Some((offset, size)) = tmd.and_then(|tmd| self.content(tmd, i)) {
                log::debug!("Content {i:x}: {size:#010x} bytes at {offset:#010x}");
            }
        }
    }
}

const DEPENDENCIES: usize = 0x30;
/// Dependencies, zeros, core version, zeros. The icon follows it.
const METADATA_SIZE: usize = 0x400;

impl Cia {
    pub fn open(file: Arc<dyn RandomRead>) -> LoadResult<Self> {
        let layout = CiaLayout::parse(&read(&*file, 0, CiaLayout::HEADER_SIZE)?)?;
        let ticket = Ticket::parse(&read(&*file, layout.ticket.0, layout.ticket.1 as usize)?)?;
        let tmd = TitleMetadata::parse(&read(&*file, layout.tmd.0, layout.tmd.1 as usize)?)?;

        let (offset, size) = layout.metadata;
        let metadata = if size == 0 { vec![0; METADATA_SIZE] } else { read(&*file, offset, METADATA_SIZE)? };
        let smdh = if size as usize >= METADATA_SIZE + Smdh::SIZE {
            Smdh::new(&read(&*file, offset.wrapping_add(METADATA_SIZE as u64), Smdh::SIZE)?)
        } else {
            None
        };
        Ok(Self {
            ticket,
            tmd,
            dependencies: metadata.as_chunks().0[..DEPENDENCIES].iter().map(|id| u64::from_le_bytes(*id)).collect(),
            core_version: u32::from_le_bytes(field(&metadata, 0x300)),
            smdh,
            layout,
            file: Some(file),
        })
    }
    /// Offset in the file and size; see [`CiaLayout::content`].
    pub fn content(&self, index: usize) -> Option<(u64, u64)> {
        self.layout.content(&self.tmd, index)
    }
    /// For titles that are used without being installed. Not for a CIA with anything encrypted in it.
    pub fn content_file(&self, index: usize) -> LoadResult<Arc<dyn RandomRead>> {
        let Some(file) = &self.file else {
            log::error!("The CIA has no file");
            return Err(LoadError::Error);
        };
        if self.tmd.has_encrypted_content(Some(&self.layout)) {
            log::error!("Not supported for encrypted CIA files");
            return Err(LoadError::Encrypted);
        }
        let Some((offset, size)) = self.content(index).filter(|(_, size)| *size != 0) else {
            log::error!("Content {index} not found");
            return Err(LoadError::Error);
        };
        if offset.checked_add(size).is_none_or(|end| end > file.len()) {
            return Err(LoadError::Error);
        }
        Ok(Arc::new(Section { file: file.clone(), offset, size }))
    }
}

/// All of it or an error. The size comes from the file, so memory is only taken as the data turns out to exist.
fn read(file: &dyn RandomRead, offset: u64, size: usize) -> LoadResult<Vec<u8>> {
    const STEP: usize = 1 << 20;
    let mut out = Vec::new();
    while out.len() < size {
        let done = out.len();
        out.resize(size.min(done + STEP), 0);
        file.read_exact_at(offset.saturating_add(done as u64), &mut out[done..]).map_err(|_| LoadError::Error)?;
    }
    Ok(out)
}

/// `offset + size` is within the file.
struct Section {
    file: Arc<dyn RandomRead>,
    offset: u64,
    size: u64,
}
impl RandomRead for Section {
    fn len(&self) -> u64 {
        self.size
    }
    fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
        let len = self.size.saturating_sub(offset).min(out.len() as u64) as usize;
        if len == 0 {
            return Ok(0);
        }
        self.file.read_at(self.offset + offset, &mut out[..len])
    }
    fn layers(&self) -> Vec<FileLayer> {
        let mut layers = vec![FileLayer::Range];
        layers.extend(self.file.layers());
        layers
    }
}
