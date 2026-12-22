//! the console's data archives, such as the shared font's and the Mii resources': an NCCH
//! with a RomFS and no code, whose files are often LZ11-packed.

use crate::{FsError, NcchHeader, RomFs};

/// the most an LZ11 stream may unpack to, far beyond the console's biggest system file, so a
/// damaged size field can't ask for gigabytes.
const LZ11_LIMIT: usize = 64 * 1024 * 1024;

/// the file called name, in any folder, from the RomFS of a bare NCCH. none when the NCCH has
/// no such file or no RomFS.
pub fn romfs_file(ncch: &[u8], name: &str) -> Result<Option<Vec<u8>>, FsError> {
    let header = NcchHeader::parse(ncch)?;
    if !header.is_readable(ncch) {
        return Err(FsError::Encrypted(header.crypto_method()));
    }
    if !header.has_romfs() {
        return Ok(None);
    }
    let romfs = RomFs::parse(ncch, header.romfs_offset).map_err(|error| FsError::UnreadableRomFs(error.to_string()))?;
    let Some(file) = romfs.files_named(name).into_iter().next() else { return Ok(None) };
    let start = usize::try_from(romfs.file_data_offset(&file)).map_err(|_| FsError::Truncated { offset: usize::MAX, len: ncch.len() })?;
    let end = start.saturating_add(file.data_size as usize);
    ncch.get(start..end).map(|bytes| Some(bytes.to_vec())).ok_or(FsError::Truncated { offset: end, len: ncch.len() })
}

/// unpacks an LZ11 stream: a 0x11 byte and the size in three bytes (or, when those are zero,
/// in the four after), then groups of eight blocks led by a flag byte, each a literal or a copy
/// of earlier output.
pub fn lz11_decompress(data: &[u8]) -> Result<Vec<u8>, FsError> {
    let byte = |at: usize| data.get(at).copied().ok_or(FsError::BadLz11("the stream ends early"));
    if byte(0)? != 0x11 {
        return Err(FsError::BadLz11("it does not start with 0x11"));
    }
    let mut size = u32::from_le_bytes([byte(1)?, byte(2)?, byte(3)?, 0]) as usize;
    let mut at = 4;
    if size == 0 {
        size = u32::from_le_bytes([byte(4)?, byte(5)?, byte(6)?, byte(7)?]) as usize;
        at = 8;
    }
    if size > LZ11_LIMIT {
        return Err(FsError::BadLz11("it unpacks to more than any system file does"));
    }
    let mut out = Vec::with_capacity(size);
    while out.len() < size {
        let flags = byte(at)?;
        at += 1;
        for bit in (0..8).rev() {
            if out.len() >= size {
                break;
            }
            if flags >> bit & 1 == 0 {
                out.push(byte(at)?);
                at += 1;
                continue;
            }
            let first = byte(at)? as usize;
            let (length, distance) = match first >> 4 {
                0 => {
                    let (b1, b2) = (byte(at + 1)? as usize, byte(at + 2)? as usize);
                    at += 3;
                    ((first & 0xF) << 4 | b1 >> 4, (b1 & 0xF) << 8 | b2)
                }
                1 => {
                    let (b1, b2, b3) = (byte(at + 1)? as usize, byte(at + 2)? as usize, byte(at + 3)? as usize);
                    at += 4;
                    ((first & 0xF) << 12 | b1 << 4 | b2 >> 4, (b2 & 0xF) << 8 | b3)
                }
                short => {
                    let b1 = byte(at + 1)? as usize;
                    at += 2;
                    (short, (first & 0xF) << 8 | b1)
                }
            };
            // the length is stored less a bias that grows with the form's size
            let length = length + match first >> 4 { 0 => 0x11, 1 => 0x111, _ => 1 };
            // a distance is stored less one
            let from = out.len().checked_sub(distance + 1).ok_or(FsError::BadLz11("a copy reaches before the start"))?;
            for offset in 0..length {
                let copied = out[from + offset];
                out.push(copied);
            }
        }
    }
    out.truncate(size);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;

    fn repeat_last_three(out: &mut Vec<u8>, count: usize) {
        for _ in 0..count {
            out.push(out[out.len() - 3]);
        }
    }

    #[test]
    fn lz11_unpacks_a_literal_and_each_form_of_copy() {
        // "abc", then copies of 3 (short form, indicator 2), 0x12 (three-byte form), 0x112
        // (four-byte form), each from 3 back, so each one overlaps what it writes
        let mut packed = vec![0x11, 0, 0, 0];
        let mut expected = b"abc".to_vec();
        packed.extend([0b0001_1100, b'a', b'b', b'c', 0x20, 0x02, 0x00, 0x10, 0x02, 0x10, 0x00, 0x10, 0x02]);
        expected.extend(b"abc");
        repeat_last_three(&mut expected, 0x12);
        repeat_last_three(&mut expected, 0x112);
        let size = expected.len() as u32;
        packed[1..4].copy_from_slice(&size.to_le_bytes()[..3]);
        assert_eq!(lz11_decompress(&packed).unwrap(), expected);
    }

    #[test]
    fn lz11_refuses_damaged_streams() {
        assert!(lz11_decompress(&[0x10, 1, 0, 0, 0, b'a']).is_err(), "wrong type byte");
        assert!(lz11_decompress(&[0x11, 4, 0, 0, 0, b'a']).is_err(), "ends early");
        assert!(lz11_decompress(&[0x11, 4, 0, 0, 0x80, 0x20, 0x00]).is_err(), "copy from before the start");
        assert!(lz11_decompress(&[0x11, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0x7F]).is_err(), "absurd size");
    }

    #[test]
    fn a_romfs_file_is_found_in_any_folder() {
        let ncch = testing::ncch(0x0004_009B_0001_4002, None, &[("a/cbf_std.bcfnt.lz", b"font"), ("CFL_Res.dat", b"mii")]);
        assert_eq!(romfs_file(&ncch, "cbf_std.bcfnt.lz").unwrap().as_deref(), Some(&b"font"[..]));
        assert_eq!(romfs_file(&ncch, "CFL_Res.dat").unwrap().as_deref(), Some(&b"mii"[..]));
        assert_eq!(romfs_file(&ncch, "nothing").unwrap(), None);
    }

    #[test]
    fn an_encrypted_ncch_is_refused() {
        let mut ncch = testing::ncch(1, None, &[("f", b"x")]);
        ncch[0x18F] = 0; // not NoCrypto
        ncch[0x18B] = 0x0A; // a newer key
        assert!(matches!(romfs_file(&ncch, "f"), Err(FsError::Encrypted(0x0A))));
    }
}
