// SPDX-License-Identifier: GPL-3.0-or-later
//! `tar_file.cpp`: bundles of a title, its update and its DLC in one tar archive.
//!
//! Headers are read and written as microtar does, which the C++ uses, and not with the `tar` crate: that one also
//! knows the extensions for long names and joins the prefix of ustar to a name, and would find other files.

use super::{SubFile, Z3dsMetadata, copy_all, invalid, program_name, utc_now, write_whole};
use crate::files::{self, FileLayer, OpenMode, RandomRead};
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

const BLOCK: usize = 512;
/// The most that an archive is searched for.
const MAX_FILES: usize = 50;
const REGULAR: u8 = b'0';

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TarFile {
    pub name: String,
    pub position: u64,
    pub size: u64,
}

struct TarHeader {
    name: Vec<u8>,
    size: u64,
    kind: u8,
}
impl TarHeader {
    /// `None` for the record of zeros at the end.
    fn parse(raw: &[u8; BLOCK]) -> io::Result<Option<Self>> {
        if raw[148] == 0 {
            return Ok(None);
        }
        if octal(&raw[148..156]) != Some(checksum(raw).into()) {
            return Err(invalid("damaged header in a tar archive"));
        }
        let size = &raw[124..136];
        let size = if size[0] & 0x80 != 0 {
            // GNU tar, for files that are too large for 11 octal digits. Bits above the 64th are lost, as in microtar.
            size[1..].iter().fold(u64::from(size[0] & 0x7F), |size, byte| size << 8 | u64::from(*byte))
        } else {
            octal(size).ok_or_else(|| invalid("damaged size in a tar archive"))?
        };
        let name = raw[..100].split(|byte| *byte == 0).next().unwrap_or_default().to_vec();
        Ok(Some(Self { name, size, kind: raw[156] }))
    }
    fn write(name: &str, size: u64) -> io::Result<[u8; BLOCK]> {
        // microtar cuts it, and the end of a name says what the file is.
        if name.len() > 100 || name.contains('\0') {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "name that a tar archive cannot have"));
        }
        let mut raw = [0; BLOCK];
        raw[..name.len()].copy_from_slice(name.as_bytes());
        raw[100..107].copy_from_slice(b"0000664");
        raw[108..115].copy_from_slice(b"0000000");
        if size < 1 << 33 {
            raw[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
        } else {
            raw[124] = 0x80;
            raw[128..136].copy_from_slice(&size.to_be_bytes());
        }
        raw[136..147].copy_from_slice(b"00000000000");
        raw[156] = REGULAR;
        let sum = format!("{:06o}\0 ", checksum(&raw));
        raw[148..156].copy_from_slice(sum.as_bytes());
        Ok(raw)
    }
}
/// The sum of the bytes, with spaces for the field that it is written to.
fn checksum(raw: &[u8; BLOCK]) -> u32 {
    let field = &raw[148..156];
    let sum = |data: &[u8]| data.iter().map(|byte| u32::from(*byte)).sum::<u32>();
    sum(raw) - sum(field) + 8 * u32::from(b' ')
}
/// Spaces, digits, and then the end of the field, a space or a zero.
fn octal(field: &[u8]) -> Option<u64> {
    let digits = &field[field.iter().take_while(|byte| **byte == b' ').count()..];
    let len = digits.iter().take_while(|byte| matches!(byte, b'0'..=b'7')).count();
    if len == 0 || digits.get(len).is_some_and(|byte| !matches!(byte, 0 | b' ')) {
        return None;
    }
    digits[..len].iter().try_fold(0u64, |value, digit| Some(value.checked_mul(8)? | u64::from(digit - b'0')))
}

pub struct TarArchive {
    file: Arc<dyn RandomRead>,
    files: Vec<TarFile>,
}
impl TarArchive {
    /// `None` if the file is not a tar archive. A damaged one is opened, but has no files: whoever finds a bundle
    /// must not go on and treat it as something else.
    pub fn open(file: Arc<dyn RandomRead>) -> io::Result<Option<Self>> {
        let mut first = [0; BLOCK];
        if file.read_at(0, &mut first)? < BLOCK || !matches!(TarHeader::parse(&first), Ok(Some(_))) {
            return Ok(None);
        }
        let files = list(&*file).unwrap_or_else(|error| {
            log::error!("could not list the files of a tar archive: {error}");
            Vec::new()
        });
        Ok(Some(Self { file, files }))
    }
    /// Without hidden files and those that are no files. All of them are inside the archive and have different names.
    /// The names come from the archive: do not make a path of one.
    pub fn files(&self) -> &[TarFile] {
        &self.files
    }
    pub fn open_file(&self, name: &str) -> io::Result<Arc<dyn RandomRead>> {
        let file = self.files.iter().find(|file| file.name == name).ok_or(io::ErrorKind::NotFound)?;
        Ok(Arc::new(SubFile::new(self.file.clone(), file.position, file.size, FileLayer::Tar)?))
    }
}

fn list(archive: &dyn RandomRead) -> io::Result<Vec<TarFile>> {
    let mut files = Vec::new();
    let mut names = HashSet::new();
    let mut position = 0u64;
    loop {
        let mut raw = [0; BLOCK];
        // The archive must end with a record of zeros, or have more files than we want.
        let header = archive.read_exact_at(position, &mut raw).and_then(|()| TarHeader::parse(&raw));
        if files.len() >= MAX_FILES {
            break;
        }
        let Some(header) = header? else { break };
        position += BLOCK as u64;
        if !header.name.starts_with(b".") && header.kind == REGULAR {
            if archive.len().checked_sub(position).is_none_or(|rest| header.size > rest) {
                return Err(invalid("file that reaches past the end of a tar archive"));
            }
            let name = String::from_utf8_lossy(&header.name).into_owned();
            if !names.insert(name.clone()) {
                return Err(invalid("two files of one name in a tar archive"));
            }
            files.push(TarFile { name, position, size: header.size });
        }
        let next = header.size.checked_next_multiple_of(BLOCK as u64).and_then(|size| position.checked_add(size));
        position = next.ok_or_else(|| invalid("file that reaches past the end of a tar archive"))?;
    }
    Ok(files)
}

/// One file inside a tar archive, readable without unpacking. Names with `..` or a root are refused.
pub fn open_in_tar(archive: Arc<dyn RandomRead>, name: &str) -> io::Result<Arc<dyn RandomRead>> {
    if !Path::new(name).components().all(|part| matches!(part, Component::Normal(_))) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "name that leaves the tar archive"));
    }
    TarArchive::open(archive)?.ok_or_else(|| invalid("not a tar archive"))?.open_file(name)
}

/// Makes a bundle. `files` are paths and their names in the archive, of 100 bytes at most. The first file of the archive
/// is `metadata`.
///
/// `progress` gets bytes done and total, and returns `false` to cancel. If it fails or is cancelled, there is no new file.
pub fn create_tar(
    to: &Path,
    files: &[(PathBuf, String)],
    mut metadata: Z3dsMetadata,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> io::Result<()> {
    metadata.add("bundler", program_name());
    metadata.add("date", utc_now());
    let metadata = metadata.to_bytes();
    // Not `files::size`, which does not know `fd://`.
    let size = |path: &PathBuf| files::HostFile::open(path, OpenMode::Read).map(|file| file.len());
    let total = files.iter().map(|(path, _)| size(path)).sum::<io::Result<u64>>()?;
    write_whole(to, |out| {
        let pad = |size: u64| vec![0; (size.next_multiple_of(BLOCK as u64) - size) as usize];
        out.write_all(&TarHeader::write("metadata", metadata.len() as u64)?)?;
        out.write_all(&metadata)?;
        out.write_all(&pad(metadata.len() as u64))?;
        let mut before = 0;
        for (path, name) in files {
            let file = files::HostFile::open(path, OpenMode::Read)?;
            let size = file.len();
            out.write_all(&TarHeader::write(name, size)?)?;
            copy_all(&file, &mut |data| out.write_all(data), &mut |done| progress(before + done, total))?;
            out.write_all(&pad(size))?;
            before += size;
        }
        out.write_all(&[0; 2 * BLOCK])
    })
}

/// Writes the files of a bundle into a folder, `metadata` as well. For `progress` see [`create_tar`]. Files that were
/// complete before an error stay.
///
/// An archive without files that can be read is an error. The C++ logs one only if the first header is damaged.
pub fn extract_tar(
    folder: &Path,
    archive: Arc<dyn RandomRead>,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> io::Result<()> {
    let archive = TarArchive::open(archive)?.ok_or_else(|| invalid("not a tar archive"))?;
    if archive.files().is_empty() {
        return Err(invalid("a tar archive without files, or a damaged one"));
    }
    let total = archive.files().iter().map(|file| file.size).sum();
    let mut before = 0;
    for file in archive.files() {
        let from = archive.open_file(&file.name)?;
        write_whole(&folder.join(safe_name(&file.name)), |out| {
            copy_all(&*from, &mut |data| out.write_all(data), &mut |done| progress(before + done, total))
        })?;
        before += file.size;
    }
    Ok(())
}
/// A name in this folder, also on Windows.
fn safe_name(name: &str) -> String {
    name.replace(|c: char| c.is_ascii_control() || "/\\:*?\"<>|".contains(c), "_")
}

#[cfg(test)]
pub(super) fn header_size_there_and_back(size: u64) -> u64 {
    let raw = TarHeader::write("name", size).unwrap();
    assert_eq!(::tar::Header::from_byte_slice(&raw).entry_size().unwrap(), size);
    TarHeader::parse(&raw).unwrap().unwrap().size
}
