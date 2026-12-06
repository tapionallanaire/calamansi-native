//! Streaming Nintendo 3DS NCSD/NCCH/ExeFS/ExHeader/RomFS dump reader for on-device Build.
//!
//! Reads the user's own decrypted `.cci` / `.3ds` / `.cxi` dump without shipping any Nintendo
//! code, firmware, or keys.

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const MEDIA_UNIT: u64 = 0x200;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct CodeSegment {
    pub vaddr: u32,
    pub num_pages: u32,
    pub size: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CtrDumpInfo {
    pub title_id: u64,
    pub title_id_hex: String,
    pub product_code: String,
    pub app_title: String,
    pub encrypted: bool,
    pub entry_point: u32,
    pub stack_size: u32,
    pub bss_size: u32,
    pub system_mode: u8,
    pub n3ds_mode: u8,
    pub text: CodeSegment,
    pub rodata: CodeSegment,
    pub data: CodeSegment,
    pub romfs_offset: u64,
    pub romfs_size: u64,
    pub code_size: u64,
}

#[derive(Debug, Clone)]
pub struct ExtractedCtrDump {
    pub info: CtrDumpInfo,
    pub code_bytes: Vec<u8>,
    pub exheader_bytes: Vec<u8>,
}

fn r_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn r_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

/// Inspect a `.cci` / `.3ds` / `.cxi` header without extracting the full `.code` binary.
pub fn inspect_ctr_dump(path: &Path) -> Result<CtrDumpInfo> {
    let mut f = File::open(path).with_context(|| format!("open 3DS dump {}", path.display()))?;
    let mut hdr = [0u8; 0x200];
    f.read_exact(&mut hdr).context("read NCSD/NCCH header")?;

    let ncch_off = if &hdr[0x100..0x104] == b"NCSD" {
        (r_u32(&hdr, 0x120) as u64) * MEDIA_UNIT
    } else if &hdr[0x100..0x104] == b"NCCH" {
        0
    } else {
        return Err(anyhow!("Not a valid 3DS NCSD/NCCH dump: {}", path.display()));
    };

    f.seek(SeekFrom::Start(ncch_off))?;
    let mut ncch = [0u8; 0x200];
    f.read_exact(&mut ncch).context("read partition 0 NCCH header")?;
    if &ncch[0x100..0x104] != b"NCCH" {
        return Err(anyhow!("Missing NCCH magic at {ncch_off:#x}"));
    }

    let title_id = r_u64(&ncch, 0x118);
    let product_code = String::from_utf8_lossy(&ncch[0x150..0x160])
        .trim_end_matches('\0')
        .trim()
        .to_owned();
    let flags7 = ncch[0x18F];
    let encrypted = (flags7 & 0x04) == 0;
    let exheader_size = r_u32(&ncch, 0x180) as u64;
    let exefs_off = ncch_off + (r_u32(&ncch, 0x1A0) as u64) * MEDIA_UNIT;
    let romfs_off = ncch_off + (r_u32(&ncch, 0x1B0) as u64) * MEDIA_UNIT;
    let romfs_sz = (r_u32(&ncch, 0x1B4) as u64) * MEDIA_UNIT;

    let mut app_title = product_code.clone();
    let mut text = CodeSegment::default();
    let mut rodata = CodeSegment::default();
    let mut data = CodeSegment::default();
    let mut stack_size = 0x4000u32;
    let mut bss_size = 0u32;
    let mut system_mode = 0u8;
    let mut n3ds_mode = 0u8;

    if exheader_size >= 0x400 {
        f.seek(SeekFrom::Start(ncch_off + 0x200))?;
        let mut exh = vec![0u8; 0x800];
        let _ = f.read_exact(&mut exh);
        let name = String::from_utf8_lossy(&exh[0..8])
            .trim_end_matches('\0')
            .trim()
            .to_owned();
        if !name.is_empty() {
            app_title = name;
        }
        text = CodeSegment {
            vaddr: r_u32(&exh, 0x10),
            num_pages: r_u32(&exh, 0x14),
            size: r_u32(&exh, 0x18),
        };
        stack_size = r_u32(&exh, 0x1C);
        rodata = CodeSegment {
            vaddr: r_u32(&exh, 0x20),
            num_pages: r_u32(&exh, 0x24),
            size: r_u32(&exh, 0x28),
        };
        data = CodeSegment {
            vaddr: r_u32(&exh, 0x30),
            num_pages: r_u32(&exh, 0x34),
            size: r_u32(&exh, 0x38),
        };
        bss_size = r_u32(&exh, 0x3C);
        system_mode = (exh[0x200 + 0x1C] >> 4) & 0xF;
        n3ds_mode = exh[0x200 + 0x1D] & 0xF;
    }

    let mut code_size = 0u64;
    if exefs_off > ncch_off {
        f.seek(SeekFrom::Start(exefs_off))?;
        let mut exefs_hdr = [0u8; 0x200];
        if f.read_exact(&mut exefs_hdr).is_ok() {
            for slot in 0..10 {
                let off = slot * 16;
                let fname = String::from_utf8_lossy(&exefs_hdr[off..off + 8])
                    .trim_end_matches('\0')
                    .to_owned();
                if fname == ".code" {
                    code_size = r_u32(&exefs_hdr, off + 12) as u64;
                    break;
                }
            }
        }
    }

    let entry_point = if text.vaddr >= 0x0010_0000 {
        text.vaddr
    } else {
        0x0010_0000
    };

    Ok(CtrDumpInfo {
        title_id,
        title_id_hex: format!("{title_id:016X}"),
        product_code,
        app_title,
        encrypted,
        entry_point,
        stack_size,
        bss_size,
        system_mode,
        n3ds_mode,
        text,
        rodata,
        data,
        romfs_offset: romfs_off,
        romfs_size: romfs_sz,
        code_size,
    })
}

/// Extract ExHeader + decompressed `.code` binary from a user's decrypted `.cci`/`.3ds`/`.cxi`.
pub fn extract_ctr_dump(path: &Path) -> Result<ExtractedCtrDump> {
    let mut info = inspect_ctr_dump(path)?;
    if info.encrypted {
        return Err(anyhow!(
            "Dump is encrypted ({}). Please use a decrypted .cci/.3ds dump.",
            info.title_id_hex
        ));
    }

    let mut f = File::open(path).with_context(|| format!("open 3DS dump {}", path.display()))?;
    let mut hdr = [0u8; 0x200];
    f.read_exact(&mut hdr)?;
    let ncch_off = if &hdr[0x100..0x104] == b"NCSD" {
        (r_u32(&hdr, 0x120) as u64) * MEDIA_UNIT
    } else {
        0
    };

    f.seek(SeekFrom::Start(ncch_off))?;
    let mut ncch = [0u8; 0x200];
    f.read_exact(&mut ncch)?;
    let exefs_off = ncch_off + (r_u32(&ncch, 0x1A0) as u64) * MEDIA_UNIT;

    f.seek(SeekFrom::Start(ncch_off + 0x200))?;
    let mut exheader_bytes = vec![0u8; 0x800];
    f.read_exact(&mut exheader_bytes)?;
    let code_compressed = (exheader_bytes[0x0D] & 1) != 0;

    f.seek(SeekFrom::Start(exefs_off))?;
    let mut exefs_hdr = [0u8; 0x200];
    f.read_exact(&mut exefs_hdr)?;

    let mut raw_code = Vec::new();
    for slot in 0..10 {
        let off = slot * 16;
        let fname = String::from_utf8_lossy(&exefs_hdr[off..off + 8])
            .trim_end_matches('\0')
            .to_owned();
        if fname == ".code" {
            let file_off = r_u32(&exefs_hdr, off + 8) as u64;
            let file_sz = r_u32(&exefs_hdr, off + 12) as usize;
            f.seek(SeekFrom::Start(exefs_off + 0x200 + file_off))?;
            raw_code.resize(file_sz, 0);
            f.read_exact(&mut raw_code)?;
            break;
        }
    }
    if raw_code.is_empty() {
        return Err(anyhow!("No .code section found in ExeFS"));
    }

    let code_bytes = if code_compressed {
        decompress_blz(&raw_code).context("decompress ExeFS .code (BLZ)")?
    } else {
        raw_code
    };
    info.code_size = code_bytes.len() as u64;

    Ok(ExtractedCtrDump {
        info,
        code_bytes,
        exheader_bytes,
    })
}

/// Nintendo 3DS reverse-LZ77 (BLZ) decompressor for ExeFS `.code`.
fn decompress_blz(input: &[u8]) -> Result<Vec<u8>> {
    if input.len() < 8 {
        return Err(anyhow!("BLZ input too small"));
    }
    let extra_size = r_u32(input, input.len() - 4) as usize;
    let footer = r_u32(input, input.len() - 8);
    let buffer_top_and_bottom = footer;
    let top_off = (buffer_top_and_bottom & 0x00FF_FFFF) as usize;
    let bottom_off = ((buffer_top_and_bottom >> 24) & 0xFF) as usize;
    if top_off == 0 || top_off > input.len() || bottom_off < 8 || bottom_off > top_off {
        return Ok(input.to_vec());
    }

    let out_len = input.len() + extra_size;
    let mut out = vec![0u8; out_len];
    out[..input.len()].copy_from_slice(input);

    let mut read_idx = input.len() - bottom_off;
    let stop_idx = input.len() - top_off;
    let mut write_idx = out_len;

    while read_idx > stop_idx {
        read_idx -= 1;
        let flags = input[read_idx];
        for bit in 0..8 {
            if read_idx <= stop_idx {
                break;
            }
            if (flags & (0x80 >> bit)) != 0 {
                if read_idx < 2 {
                    break;
                }
                read_idx -= 2;
                let lo = input[read_idx] as usize;
                let hi = input[read_idx + 1] as usize;
                let len = ((hi >> 4) & 0xF) + 3;
                let disp = (((hi & 0xF) << 8) | lo) + 3;
                for _ in 0..len {
                    if write_idx == 0 || write_idx + disp > out_len {
                        break;
                    }
                    let b = out[write_idx + disp - 1];
                    write_idx -= 1;
                    out[write_idx] = b;
                }
            } else {
                read_idx -= 1;
                if write_idx == 0 {
                    break;
                }
                write_idx -= 1;
                out[write_idx] = input[read_idx];
            }
        }
    }
    Ok(out)
}
