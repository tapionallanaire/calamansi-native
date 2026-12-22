//! an encrypted .cia as a decrypted .cia, for an update or DLC, which the
//! engine reads by their TMD and so can't take as a card image.

use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;

use super::{body, contents, copy_region, ncch, reads_plain, title_key, word, Keys, Opened, ReadAt};

const HEADER_SIZE: u64 = 0x2020;
/// a header, certificates, ticket or TMD past this is no .cia's.
const MAX_SECTION: u64 = 4 << 20;

/// where a .cia's parts are.
struct Layout {
    bitmap: Vec<u8>,
    ticket: Vec<u8>,
    tmd: Vec<u8>,
    tmd_at: u64,
    contents_at: u64,
}

fn align(at: u64) -> u64 {
    at.next_multiple_of(0x40)
}

fn io(error: std::io::Error) -> String {
    format!("reading the .cia, {error}")
}

fn layout(src: &mut File) -> Result<Layout, String> {
    let mut header = vec![0u8; HEADER_SIZE as usize];
    src.read_at(0, &mut header).map_err(io)?;
    if word(&header, 0) != HEADER_SIZE {
        return Err("the file is not a .cia".into());
    }
    let sizes = [0x08, 0x0C, 0x10].map(|at| word(&header, at));
    if sizes.iter().any(|&size| size > MAX_SECTION) {
        return Err("the .cia's header is damaged".into());
    }
    let ticket_at = align(align(HEADER_SIZE) + sizes[0]);
    let tmd_at = align(ticket_at + sizes[1]);
    let mut read = |at: u64, size: u64| {
        let mut data = vec![0u8; size as usize];
        src.read_at(at, &mut data).map(|_| data).map_err(io)
    };
    Ok(Layout { ticket: read(ticket_at, sizes[1])?, tmd: read(tmd_at, sizes[2])?, tmd_at, contents_at: align(tmd_at + sizes[2]), bitmap: header.split_off(0x20) })
}

/// a content the file holds: its place among the TMD's records, its index,
/// whether the title key encrypts it, where it is and its size.
type Held = (usize, u16, bool, u64, u64);

fn held(layout: &Layout) -> Result<Vec<Held>, String> {
    let mut at = layout.contents_at;
    let mut held = Vec::new();
    for (record, (_, index, kind, size)) in contents(&layout.tmd)?.into_iter().enumerate() {
        if layout.bitmap[index as usize / 8] & (0x80 >> (index % 8)) != 0 {
            held.push((record, index, kind & 1 != 0, at, size));
            at = at.checked_add(size).and_then(|end| end.checked_next_multiple_of(0x40)).ok_or("the TMD is damaged")?;
        }
    }
    Ok(held)
}

/// the NCCH header at from, none when what is there is no NCCH.
fn ncch_header(src: &mut dyn ReadAt, from: u64, size: u64) -> Result<Option<[u8; 0x200]>, String> {
    let mut header = [0u8; 0x200];
    if size < 0x200 {
        return Ok(None);
    }
    src.read_at(from, &mut header).map_err(io)?;
    Ok((&header[0x100..0x104] == b"NCCH").then_some(header))
}

/// whether any content the .cia at path holds has to be decrypted to be read.
pub fn encrypted_cia(path: &Path) -> Result<bool, String> {
    let mut src = File::open(path).map_err(|e| format!("{}, {e}", path.display()))?;
    let layout = layout(&mut src)?;
    for (_, _, encrypted, at, size) in held(&layout)? {
        if encrypted {
            return Ok(true);
        }
        if let Some(header) = ncch_header(&mut src, at, size)? {
            if header[0x18F] & 0x04 == 0 && !reads_plain(&mut src, at, &header).map_err(io)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// input decrypted into output, both .cia files of the same layout. the TMD's
/// hashes stay the encrypted contents', which nothing here reads.
pub fn cia(input: &Path, output: &Path, keys: &Keys) -> Result<(), String> {
    if output.exists() && std::fs::canonicalize(input).ok() == std::fs::canonicalize(output).ok() {
        return Err("refusing to write over the file being decrypted".into());
    }
    let mut src = File::open(input).map_err(|e| format!("{}, {e}", input.display()))?;
    let mut layout = layout(&mut src)?;
    let mut dst = File::create(output).map_err(|e| format!("{}, {e}", output.display()))?;
    let write = |e: std::io::Error| format!("writing the decrypted .cia, {e}");
    copy_region(&mut src, 0, &mut dst, 0, layout.contents_at, None).map_err(write)?;
    let held = held(&layout)?;
    let key = if held.iter().any(|content| content.2) { Some(title_key(&layout.ticket, Some(keys))?) } else { None };
    let records = body(&layout.tmd)? + 0x9C4;
    for (record, index, encrypted, at, size) in held {
        let mut opened;
        let content: &mut dyn ReadAt = match key.clone().filter(|_| encrypted) {
            Some(key) => {
                opened = Opened { file: &mut src, base: at, key, index };
                &mut opened
            }
            None => &mut src,
        };
        match ncch_header(content, at, size)? {
            Some(_) => ncch(content, at, &mut dst, at, size, Some(keys), true)?,
            // content 0 is a program or its data: anything else means the keys aren't this console's
            None if index == 0 => return Err("the keys given don't open this .cia".into()),
            None => copy_region(content, at, &mut dst, at, size, None).map_err(write)?,
        }
        layout.tmd[records + record * 0x30 + 7] &= !1;
    }
    dst.seek(SeekFrom::Start(layout.tmd_at)).and_then(|_| dst.write_all(&layout.tmd)).and_then(|_| dst.sync_all()).map_err(write)
}

#[cfg(test)]
mod tests {
    use super::super::{normal_key, Ctr};
    use super::*;
    use aes::cipher::generic_array::GenericArray;
    use aes::cipher::{BlockEncrypt, KeyInit};
    use aes::Aes128;
    use zakuro_fs::testing;

    const DLC: u64 = 0x0004_008C_00AB_CD00;

    fn encrypt_cbc(key: &Aes128, mut iv: [u8; 16], data: &mut [u8]) {
        for block in data.chunks_exact_mut(16) {
            block.iter_mut().zip(iv).for_each(|(byte, iv)| *byte ^= iv);
            key.encrypt_block(GenericArray::from_mut_slice(block));
            iv = (&*block).try_into().unwrap();
        }
    }

    /// DLC of two contents, encrypted as the eShop's is with keys made up
    /// here, comes out as it was before, and reads.
    #[test]
    fn an_encrypted_cia_comes_out_readable() {
        let keys: Keys = [("common0", 0x11u128), ("slot0x3dkeyx", 0x22 << 64), ("slot0x2ckeyx", 0x33 << 32), ("generator", 0x1234_5678 << 40)].map(|(name, key)| (name.to_owned(), key)).into();
        let files: [&[u8]; 2] = [b"one", b"three"];
        let mut parts = files.map(|data| testing::ncch(DLC, None, &[("quests/a.bin", data)]));
        // the second is encrypted by the partition's own key as well
        let romfs = word(&parts[1], 0x1B0) as usize * 0x200;
        let key_y = u128::from_be_bytes(parts[1][..16].try_into().unwrap());
        parts[1][0x18F] = 0;
        Ctr::new(&normal_key(&keys, 0x2C, key_y).unwrap(), 0, 3, 0).apply(&mut parts[1][romfs..]);
        let mut data = testing::cia(DLC, 0x0410, &[(0, Some(&parts[0])), (1, None), (2, Some(&parts[1]))]);

        let title_key = Aes128::new(&GenericArray::from([7u8; 16]));
        let tmd = 0x2040;
        let mut at = align((tmd + word(&data, 0x10) as usize) as u64) as usize;
        for (record, part) in [(0usize, &parts[0]), (2, &parts[1])] {
            data[tmd + 0x140 + 0x9C4 + record * 0x30 + 7] |= 1;
            encrypt_cbc(&title_key, super::super::content_iv(record as u16), &mut data[at..at + part.len()]);
            at += part.len().next_multiple_of(0x40);
        }
        // the ticket, with the title key under the common key
        let mut ticket = vec![0u8; 0x380];
        ticket[..4].copy_from_slice(&0x0001_0004u32.to_be_bytes());
        ticket[0x140 + 0x9C..0x140 + 0xA4].copy_from_slice(&DLC.to_be_bytes());
        let mut iv = [0u8; 16];
        iv[..8].copy_from_slice(&DLC.to_be_bytes());
        let mut sealed = [7u8; 16];
        encrypt_cbc(&normal_key(&keys, 0x3D, 0x11).unwrap(), iv, &mut sealed);
        ticket[0x140 + 0x7F..0x140 + 0x8F].copy_from_slice(&sealed);
        data[0x0C..0x10].copy_from_slice(&0x380u32.to_le_bytes());
        data.splice(tmd..tmd, ticket);

        let input = testing::write("decrypt", "sealed.cia", &data);
        let output = testing::write("decrypt", "open.cia", b"");
        assert!(encrypted_cia(&input).unwrap());
        assert!(matches!(zakuro_fs::Dlc::load(&input), Err(zakuro_fs::FsError::EncryptedCia)));
        cia(&input, &output, &keys).unwrap();
        assert!(!encrypted_cia(&output).unwrap());
        let dlc = zakuro_fs::Dlc::load(&output).unwrap();
        assert_eq!((dlc.title_id, dlc.version), (DLC, 0x0410));
        assert!(dlc.romfs(1).is_none());
        let image = dlc.image();
        for (index, expected) in [(0, files[0]), (2, files[1])] {
            let (offset, size) = dlc.romfs(index).unwrap();
            let window = &image.data()[offset as usize..(offset + size) as usize];
            let romfs = zakuro_fs::RomFs::parse_level3(window, 0).unwrap();
            let file = romfs.lookup("quests/a.bin").unwrap();
            assert_eq!(&window[romfs.file_data_offset(&file) as usize..][..expected.len()], expected);
        }
        let wrong: Keys = keys.iter().map(|(name, key)| (name.clone(), key ^ 1)).collect();
        assert!(cia(&input, &output, &wrong).is_err());
        drop((dlc, image));
        let _ = std::fs::remove_file(input);
        let _ = std::fs::remove_file(output);
    }
}
