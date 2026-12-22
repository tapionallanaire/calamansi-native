// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/apt/applet_manager.cpp. Copyright Citra / Azahar Emulator Project
// contributors.
//! Unit `svc-a-apt-manager`: the picture of a title that makes way for a system applet.
//!
//! `GSPGPU::SaveVramSysArea` has put it into video memory. From there it goes into memory of APT, in the tiles of a
//! texture, and then to where applets expect it.

use super::CaptureBufferInfo;
use cal3ds_api::regions::{VRAM_PADDR, VRAM_VADDR};
use cal3ds_api::{PAddr, VAddr};
use cal3ds_kernel::Machine;
use cal3ds_kernel::process::Process;

/// The memory that APT has for it.
pub(super) const SIZE: usize = 0xE_7000;
/// Where in video memory the applets look for it.
const SHOWN_AT: u32 = 0x50_0000;

/// Where `GSPGPU::SaveVramSysArea` puts the screens.
const SAVED_TOP_LEFT: u32 = 0x27_3000;
const SAVED_TOP_RIGHT: u32 = 0x2B_9800;
const SAVED_BOTTOM: u32 = 0x4C_7800;
const WIDTH: u32 = 240;
/// Of the texture.
const WIDTH_POW2: u32 = 256;
const TOP_HEIGHT: u32 = 400;
const BOTTOM_HEIGHT: u32 = 320;

fn bytes_per_pixel(format: u32) -> u32 {
    match format {
        // Not 4 for the first, R8G8B8A8: APT does take 3 bytes.
        0 | 1 => 3,
        2..=4 => 2,
        // The title says that the screen does not matter.
        u32::MAX => 0,
        // The C++ ends the program.
        _ => {
            log::error!("Unknown display buffer mode {format}");
            0
        }
    }
}

/// Place of a pixel in a texture, whose tiles of 8 x 8 pixels are in Morton order.
fn texel(x: u32, y: u32) -> u32 {
    let spread = |v: u32| v & 1 | (v & 2) << 1 | (v & 4) << 2;
    (y & !7) * WIDTH_POW2 + (x & !7) * 8 + (spread(x) | spread(y) << 1)
}

/// `CaptureFrameBuffers`
pub(super) fn take(m: &Machine, info: &CaptureBufferInfo, backup: &mut Vec<u8>) {
    backup.resize(SIZE, 0);
    take_screen(m, info.bottom_left, backup, SAVED_BOTTOM, BOTTOM_HEIGHT, info.bottom_format);
    take_screen(m, info.top_left, backup, SAVED_TOP_LEFT, TOP_HEIGHT, info.top_format);
    if info.is_3d != 0 {
        take_screen(m, info.top_right, backup, SAVED_TOP_RIGHT, TOP_HEIGHT, info.top_format);
    }
}

fn take_screen(m: &Machine, offset: u32, backup: &mut [u8], saved: u32, height: u32, format: u32) {
    let bytes = bytes_per_pixel(format);
    if bytes == 0 {
        return;
    }
    // Where the game wants it. The C++ ends the program if it does not fit.
    let end = u64::from(offset) + u64::from(height * WIDTH_POW2 * bytes);
    // The last tile of a row ends before the texture does.
    let end = end - u64::from((WIDTH_POW2 - WIDTH) * 8 * bytes);
    let Some(tiles) = backup.get_mut(offset as usize..).filter(|_| end <= SIZE as u64) else {
        return log::error!("A captured screen at {offset:#x} does not fit, skipping it");
    };

    let len = WIDTH * height * bytes;
    let process = m.kernel.current_process().and_then(|process| m.kernel.get::<Process>(process));
    if let Some(process) = process {
        process.vm.space.flush_gpu(VAddr(VRAM_VADDR + saved), len, false);
    }
    let mut picture = vec![0; len as usize];
    if !m.mem.phys(PAddr(VRAM_PADDR + saved), len).is_some_and(|saved| saved.copy_to(0, &mut picture)) {
        return log::error!("Could not read the framebuffer to capture, skipping the screen");
    }
    for (at, pixel) in (0..).zip(picture.chunks_exact(bytes as usize)) {
        let to = (texel(at % WIDTH, at / WIDTH) * bytes) as usize;
        tiles[to..to + pixel.len()].copy_from_slice(pixel);
    }
}

/// `TransferCapturedFramebuffers`. Without a picture the place becomes black.
pub(super) fn show(m: &Machine, backup: &mut Vec<u8>) {
    backup.resize(SIZE, 0);
    // The caches hear of it before and after.
    if let Some(mut write) = m.mem.begin_write(PAddr(VRAM_PADDR + SHOWN_AT), SIZE as u32) {
        write.write(0, backup);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::testing::Rig;

    /// The table in the comment of `GetMortonOffset`, from the last row to the first.
    #[test]
    fn a_tile() {
        let row = |y| std::array::from_fn::<_, 8, _>(|x| texel(x as u32, y));
        assert_eq!(row(0), [0, 1, 4, 5, 16, 17, 20, 21]);
        assert_eq!(row(1), [2, 3, 6, 7, 18, 19, 22, 23]);
        assert_eq!(row(6), [40, 41, 44, 45, 56, 57, 60, 61]);
        assert_eq!(row(7), [42, 43, 46, 47, 58, 59, 62, 63]);
        assert_eq!([texel(8, 0), texel(0, 8), texel(239, 9)], [64, 256 * 8, 256 * 8 + 29 * 64 + 23]);
    }

    fn fill(m: &Machine, at: u32, len: u32, salt: u32) {
        let bytes: Vec<u8> = (0..len).map(|i| (i.wrapping_mul(31) + i / 253 + salt) as u8).collect();
        assert!(m.mem.write_phys(PAddr(VRAM_PADDR + at), &bytes));
    }
    fn vram(m: &Machine, at: u32, len: usize) -> Vec<u8> {
        let mut bytes = vec![0; len];
        assert!(m.mem.phys(PAddr(VRAM_PADDR + at), len as u32).unwrap().copy_to(0, &mut bytes));
        bytes
    }

    #[test]
    fn the_picture_goes_through_the_memory_of_apt() {
        let rig = Rig::new();
        let m = &rig.m;
        fill(m, SAVED_TOP_LEFT, 240 * 400 * 3, 1);
        fill(m, SAVED_TOP_RIGHT, 240 * 400 * 3, 2);
        fill(m, SAVED_BOTTOM, 240 * 320 * 2, 3);
        let right = 256 * 400 * 3;
        // R8G8B8A8 above, R5G6B5 below. What is not 3D has no picture for the right eye.
        for is_3d in [0, 1] {
            let info = CaptureBufferInfo {
                is_3d,
                top_right: right,
                bottom_left: 2 * right,
                bottom_format: 2,
                ..Default::default()
            };
            let mut backup = Vec::new();
            take(m, &info, &mut backup);
            assert_eq!(backup.len(), SIZE);
            let mut expected = vec![0; SIZE];
            let mut screen = |at: u32, saved, height, bytes: u32| {
                let picture = vram(m, saved, (240 * height * bytes) as usize);
                for (y, x) in (0..height).flat_map(|y| (0..240).map(move |x| (y, x))) {
                    for byte in 0..bytes {
                        expected[(at + texel(x, y) * bytes + byte) as usize] =
                            picture[((y * 240 + x) * bytes + byte) as usize];
                    }
                }
            };
            screen(0, SAVED_TOP_LEFT, 400, 3);
            screen(2 * right, SAVED_BOTTOM, 320, 2);
            if is_3d != 0 {
                screen(right, SAVED_TOP_RIGHT, 400, 3);
            }
            assert!(backup == expected);
            show(m, &mut backup);
            assert!(vram(m, SHOWN_AT, SIZE) == expected);
        }
        show(m, &mut Vec::new());
        assert!(vram(m, SHOWN_AT, SIZE).iter().all(|byte| *byte == 0));
    }

    #[test]
    fn what_a_game_gets_wrong_is_left_out() {
        let rig = Rig::new();
        fill(&rig.m, SAVED_TOP_LEFT, 240 * 400 * 3, 1);
        let fits = (SIZE - 256 * 400 * 3 + 16 * 8 * 3) as u32;
        let cases = [(0, 0, true), (fits, 1, true), (fits + 1, 1, false), (u32::MAX, 1, false), (0, 5, false)];
        for (top_left, top_format, is_there) in cases {
            let info = CaptureBufferInfo { top_left, top_format, bottom_format: u32::MAX, ..Default::default() };
            let mut backup = Vec::new();
            take(&rig.m, &info, &mut backup);
            assert_eq!(backup.iter().any(|byte| *byte != 0), is_there, "{top_left:#x} {top_format}");
        }
    }
}
