// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/file_sys/patch.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-romfs-layered-patch`: RomFS reader with page cache, IVFC archive, LayeredFS, IPS and BPS patches.
//!
//! IPS and BPS patches.
//!
//! A patch that fails leaves its target as it was. The C++ leaves it half patched, and reads outside of patches that end
//! too early.

/// Why a patch was not applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchError {
    /// Damaged, not of this format, or it writes outside of the target (`ErrorPatches`).
    Damaged,
    /// Made for other data, so for another title or version (`ErrorPatchesInvalidTitle`).
    WrongSource,
}

/// Applies in place and returns the changed ranges (offset, length), in the order of the patch. `None` if the patch is
/// damaged.
///
/// As in the C++ the target never grows: a record past its end is an error. The size that some patches have after `EOF`
/// is ignored, and so is a missing `EOF`.
pub fn apply_ips(patch: &[u8], target: &mut Vec<u8>) -> Option<Vec<(u32, u32)>> {
    let Some(records) = ips_records(patch, target.len()) else {
        log::error!("IPS patch is damaged, or not for a file of {:#x} bytes", target.len());
        return None;
    };
    let ranges = records.iter().map(|record| (record.offset as u32, record.length as u32)).collect();
    for IpsRecord { offset, length, data } in records {
        let out = &mut target[offset..offset + length];
        match data {
            IpsData::Bytes(bytes) => out.copy_from_slice(bytes),
            IpsData::Run(value) => out.fill(value),
        }
    }
    Some(ranges)
}

/// `BootCode::IpsStretches`: what [`apply_ips`] would change (offset, length), without a look at the target. Empty if the
/// patch is damaged.
pub fn ips_ranges(patch: &[u8]) -> Vec<(u32, u32)> {
    let records = ips_records(patch, usize::MAX).unwrap_or_default();
    records.iter().map(|record| (record.offset as u32, record.length as u32)).collect()
}

struct IpsRecord<'a> {
    offset: usize,
    length: usize,
    data: IpsData<'a>,
}
enum IpsData<'a> {
    Bytes(&'a [u8]),
    /// One value `length` times.
    Run(u8),
}

fn ips_records(patch: &[u8], target_len: usize) -> Option<Vec<IpsRecord<'_>>> {
    let number = |at: usize, len: usize| {
        Some(patch.get(at..at + len)?.iter().fold(0, |value, &byte| value << 8 | usize::from(byte)))
    };
    if !patch.starts_with(b"PATCH") {
        return None;
    }
    let end = patch.len().checked_sub(3)?;
    let mut records = Vec::new();
    let mut at = 5;
    while at < end && !patch[at..].starts_with(b"EOF") {
        let offset = number(at, 3)?;
        let (length, data) = match number(at + 3, 2)? {
            0 => {
                let run = (number(at + 5, 2)?, IpsData::Run(*patch.get(at + 7)?));
                at += 8;
                run
            }
            length => {
                let bytes = patch.get(at + 5..at + 5 + length)?;
                at += 5 + length;
                (length, IpsData::Bytes(bytes))
            }
        };
        if offset + length > target_len {
            return None;
        }
        records.push(IpsRecord { offset, length, data });
    }
    Some(records)
}

/// [`bps`] for callers that only want to know whether it worked. The reason is in the log.
pub fn apply_bps(patch: &[u8], target: &mut Vec<u8>) -> bool {
    bps(patch, target).inspect_err(|error| log::error!("BPS patch not applied: {error:?}")).is_ok()
}

/// Applies in place. Checks the checksums of source, target and patch; the C++ does not check the one of the patch, whose
/// sizes are used to allocate.
///
/// The target grows if the patch says so. If the patch wants it smaller it keeps its size and ends in zeros.
pub fn bps(patch: &[u8], target: &mut Vec<u8>) -> Result<(), PatchError> {
    let damaged = || PatchError::Damaged;
    let (rest, checksum) = patch.split_last_chunk().ok_or_else(damaged)?;
    let (rest, target_checksum) = rest.split_last_chunk().ok_or_else(damaged)?;
    let (body, source_checksum) = rest.split_last_chunk().ok_or_else(damaged)?;
    let commands = body.strip_prefix(b"BPS1").ok_or_else(damaged)?;
    if crc32(&patch[..patch.len() - 4]) != u32::from_le_bytes(*checksum) {
        return Err(PatchError::Damaged);
    }

    let mut patch = BpsReader(commands);
    let source_size = patch.number().ok_or_else(damaged)?;
    let target_size = patch.number().ok_or_else(damaged)?;
    if patch.number().ok_or_else(damaged)? != 0 {
        log::error!("BPS patch with metadata, which is not supported");
        return Err(PatchError::Damaged);
    }
    // As in the C++ the target grows first, so a patch made for data with zeros behind it fits data without them.
    let mut source = target.clone();
    source.resize(target.len().max(target_size), 0);
    // A source shorter than the patch wants cannot be the one it was made for.
    let original = source.get(..source_size).ok_or(PatchError::WrongSource)?;
    if crc32(original) != u32::from_le_bytes(*source_checksum) {
        return Err(PatchError::WrongSource);
    }
    let mut out = vec![0; source.len()];
    patch.run(&source, &mut out).ok_or_else(damaged)?;
    if crc32(&out[..target_size]) != u32::from_le_bytes(*target_checksum) {
        return Err(PatchError::Damaged);
    }
    *target = out;
    Ok(())
}

/// What is left of the commands.
struct BpsReader<'a>(&'a [u8]);
impl<'a> BpsReader<'a> {
    fn bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let (bytes, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(bytes)
    }
    /// Seven bits per byte, the lowest first. The top bit marks the last byte, and every byte before it adds one more, so
    /// that each number can be written in one way only. 32 bits are enough for all that is patched here.
    fn number(&mut self) -> Option<usize> {
        let (mut value, mut shift) = (0u64, 1u64);
        loop {
            let byte = self.bytes(1)?[0];
            value += u64::from(byte & 0x7F) * shift;
            if value > u32::MAX.into() {
                return None;
            }
            if byte & 0x80 != 0 {
                return Some(value as usize);
            }
            shift <<= 7;
            value += shift;
        }
    }
    /// Moves `position` by a number with its sign in the lowest bit.
    fn seek(&mut self, position: usize) -> Option<usize> {
        let distance = self.number()?;
        if distance & 1 != 0 { position.checked_sub(distance >> 1) } else { position.checked_add(distance >> 1) }
    }

    fn run(mut self, source: &[u8], out: &mut [u8]) -> Option<()> {
        let (mut at, mut source_at, mut target_at) = (0, 0, 0);
        while !self.0.is_empty() {
            let command = self.number()?;
            let length = (command >> 2) + 1;
            let to = at..at + length;
            match command & 3 {
                0 => out.get_mut(to.clone())?.copy_from_slice(source.get(to)?),
                1 => out.get_mut(to)?.copy_from_slice(self.bytes(length)?),
                2 => {
                    source_at = self.seek(source_at)?;
                    out.get_mut(to)?.copy_from_slice(source.get(source_at..source_at + length)?);
                    source_at += length;
                }
                _ => {
                    target_at = self.seek(target_at)?;
                    if to.end > out.len() || target_at + length > out.len() {
                        return None;
                    }
                    // Byte by byte: what is copied may be what this command wrote, to repeat a pattern.
                    for to in to {
                        out[to] = out[target_at];
                        target_at += 1;
                    }
                }
            }
            at += length;
        }
        Some(())
    }
}

const CRC32: [u32; 256] = {
    let mut table = [0; 256];
    let mut index = 0;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = (value >> 1) ^ (0xEDB8_8320 & (value & 1).wrapping_neg());
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
};
fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0, |crc, &byte| (crc >> 8) ^ CRC32[usize::from(crc as u8 ^ byte)])
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn ips(records: &[&[u8]], end: &[u8]) -> Vec<u8> {
        [b"PATCH", records.concat().as_slice(), end].concat()
    }

    #[test]
    fn ips_records_and_runs() {
        let patch = ips(&[&[0, 0, 1, 0, 2, 0xAA, 0xBB], &[0, 0, 4, 0, 0, 0, 3, 0xCC], &[0, 0, 2, 0, 1, 0xDD]], b"EOF");
        let mut data = vec![0; 8];
        assert_eq!(ips_ranges(&patch), [(1, 2), (4, 3), (2, 1)]);
        assert_eq!(apply_ips(&patch, &mut data).unwrap(), ips_ranges(&patch));
        // A later record wins.
        assert_eq!(data, [0, 0xAA, 0xDD, 0, 0xCC, 0xCC, 0xCC, 0]);

        // The size after EOF does nothing, and EOF may be missing.
        let mut data = vec![0; 8];
        assert!(apply_ips(&ips(&[&[0, 0, 7, 0, 1, 9]], b"EOF\0\0\x02"), &mut data).is_some());
        assert_eq!(data, [0, 0, 0, 0, 0, 0, 0, 9]);
        assert!(apply_ips(&ips(&[&[0, 0, 0, 0, 1, 5]], b""), &mut data).is_some());
        assert_eq!(data[0], 5);
        for nothing in [b"PATCHEOF".as_slice(), b"PATCHE", b"PATCH"] {
            assert_eq!(apply_ips(nothing, &mut data), Some(vec![]));
        }
    }

    #[test]
    fn damaged_ips_changes_nothing() {
        let good: &[u8] = &[0, 0, 0, 0, 1, 1];
        for patch in [
            b"".to_vec(),
            b"IPS32\0\0\0\0\0\x01\x01EEOF".to_vec(),
            // Past the end, by a record and by a run.
            ips(&[good, &[0, 0, 7, 0, 2, 1, 1]], b"EOF"),
            ips(&[good, &[0, 0, 7, 0, 0, 0, 2, 1]], b"EOF"),
            // Cut short.
            ips(&[good, &[0, 0, 0, 0, 9, 1, 1]], b"EOF"),
            ips(&[good, &[0, 0, 0, 0, 0, 0, 1]], b""),
            ips(&[good, &[0, 0, 0, 0]], b""),
        ] {
            let mut data = vec![7; 8];
            assert_eq!(apply_ips(&patch, &mut data), None, "{patch:?}");
            assert_eq!(data, [7; 8]);
        }
    }

    fn number(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = (value & 0x7F) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte | 0x80);
                return out;
            }
            out.push(byte);
            value -= 1;
        }
    }
    /// `commands` are already encoded.
    pub(crate) fn make_bps(source: &[u8], target: &[u8], commands: &[Vec<u8>]) -> Vec<u8> {
        let sizes = [number(source.len() as u64), number(target.len() as u64), number(0)].concat();
        let mut patch = [b"BPS1", sizes.as_slice(), &commands.concat()].concat();
        patch.extend(crc32(source).to_le_bytes());
        patch.extend(crc32(target).to_le_bytes());
        patch.extend(crc32(&patch).to_le_bytes());
        patch
    }
    fn command(kind: u64, length: u64) -> Vec<u8> {
        number((length - 1) << 2 | kind)
    }
    /// The whole target from the patch itself.
    pub(crate) fn literal(target: &[u8]) -> Vec<Vec<u8>> {
        vec![command(1, target.len() as u64), target.to_vec()]
    }

    #[test]
    fn checksum_and_numbers() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        for value in [0, 1, 127, 128, 129, 16_511, 16_512, 0x1234_5678, u32::MAX.into()] {
            assert_eq!(BpsReader(&number(value)).number(), Some(value as usize));
        }
        // From the description of the format.
        assert_eq!((number(127), number(128)), (vec![0xFF], vec![0x00, 0x80]));
        assert_eq!(BpsReader(&number(1 << 32)).number(), None);
        assert_eq!(BpsReader(&[0; 100]).number(), None);
        assert_eq!(BpsReader(&[1]).number(), None);
    }

    #[test]
    fn bps_commands() {
        let source = b"0123456789";
        let target = b"0123xy890121212121";
        let commands = [
            command(0, 4),
            [command(1, 2), b"xy".to_vec()].concat(),
            // To 8, then back from 10 to 0.
            [command(2, 2), number(8 << 1)].concat(),
            [command(2, 2), number(10 << 1 | 1)].concat(),
            // "1" at 9 is the last byte; "2" follows, then the two repeat.
            [command(1, 1), b"2".to_vec()].concat(),
            [command(3, 7), number(9 << 1)].concat(),
        ];
        let patch = make_bps(source, target, &commands);
        let mut data = source.to_vec();
        assert_eq!(bps(&patch, &mut data), Ok(()));
        assert_eq!(data, target);

        // Smaller: the size stays.
        let mut data = source.to_vec();
        assert!(apply_bps(&make_bps(source, b"01", &[command(0, 2)]), &mut data));
        assert_eq!(data, b"01\0\0\0\0\0\0\0\0");
        // The file may be longer than the source, and what follows is cleared.
        let mut data = b"0123456789+".to_vec();
        assert!(apply_bps(&make_bps(source, b"01", &[command(0, 2)]), &mut data));
        assert_eq!(data, [b"01".as_slice(), &[0; 9]].concat());
        // Made for a dump with zeros up to the end of its page.
        let mut data = source.to_vec();
        let padded = [source.as_slice(), &[0; 6]].concat();
        let target = [b"x123456789".as_slice(), &[0; 6]].concat();
        let commands = [[command(1, 1), b"x".to_vec()].concat(), command(0, 15)];
        assert_eq!(bps(&make_bps(&padded, &target, &commands), &mut data), Ok(()));
        assert_eq!(data, target);
    }

    #[test]
    fn refused_bps_changes_nothing() {
        let source = b"0123456789".to_vec();
        let good = make_bps(&source, b"abc", &literal(b"abc"));
        let refused = |patch: &[u8], data: &[u8]| {
            let mut out = data.to_vec();
            let error = bps(patch, &mut out).unwrap_err();
            assert_eq!(out, data);
            error
        };
        assert_eq!(refused(&good, b"0123456780"), PatchError::WrongSource);
        assert_eq!(refused(&good, b"01"), PatchError::WrongSource);
        for len in 0..good.len() {
            assert_eq!(refused(&good[..len], &source), PatchError::Damaged, "{len}");
        }
        for at in 0..good.len() {
            let mut patch = good.clone();
            patch[at] ^= 0x10;
            assert_eq!(refused(&patch, &source), PatchError::Damaged, "{at}");
        }
        for commands in [
            // Out of source, target and patch, and before the start.
            vec![command(0, 11)],
            vec![[command(2, 3), number(8 << 1)].concat()],
            vec![[command(2, 3), number(1 << 1 | 1)].concat()],
            vec![[command(3, 3), number(8 << 1)].concat()],
            vec![command(1, 3), b"ab".to_vec()],
            vec![command(1, 11), b"0123456789a".to_vec()],
            // Another result.
            vec![command(1, 3), b"abd".to_vec()],
            vec![],
        ] {
            assert_eq!(refused(&make_bps(&source, b"abc", &commands), &source), PatchError::Damaged, "{commands:?}");
        }
        let mut metadata = [b"BPS1", number(10).as_slice(), &number(3), &number(1), b"m"].concat();
        metadata.extend([0; 8]);
        metadata.extend(crc32(&metadata).to_le_bytes());
        assert_eq!(refused(&metadata, &source), PatchError::Damaged);
    }
}
