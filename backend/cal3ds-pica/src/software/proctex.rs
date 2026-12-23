// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-software-renderer`: texture unit 3, which makes its texture itself (`sw_proctex.cpp`).

use super::{error_once, std_max, std_min};
use crate::F16;
use crate::core::Luts;
use crate::regs::{ProcTexClamp, ProcTexCombiner, ProcTexFilter, ProcTexShift, TexturingRegs};
use cal3ds_common::math::vector;

/// Value and difference to the next one, 12 bits each.
fn entry(table: &[u32], index: usize) -> (f32, f32) {
    let raw = table.get(index).copied().unwrap_or(0);
    ((raw & 0xFFF) as f32 / 4095.0, ((raw << 8) as i32 >> 20) as f32 / 4095.0)
}

/// For NoiseLUT/ColorMap/AlphaMap, coord=0.0 is lut[0], coord=127.0/128.0 is lut[127] and coord=1.0 is
/// lut[127]+lut_diff[127]. For other indices, the result is interpolated using value entries and difference entries.
fn lookup(table: &[u32], coord: f32) -> f32 {
    let coord = coord * 128.0;
    let index = (coord as i32).min(127);
    let (value, difference) = entry(table, index.max(0) as usize);
    value + (coord - index as f32) * difference
}

// These functions are used to generate random noise for procedural texture. Their results are verified against real
// hardware, but it's not known if the algorithm is the same as hardware.
fn noise_1d(v: u32) -> u32 {
    const TABLE: [u32; 16] = [0, 4, 10, 8, 4, 9, 7, 12, 5, 15, 13, 14, 11, 15, 2, 11];
    (((v % 9 + 2) * 3) & 0xF) ^ TABLE[((v / 9) & 0xF) as usize]
}
fn noise_2d(x: u32, y: u32) -> f32 {
    const TABLE: [u32; 16] = [10, 2, 15, 8, 0, 7, 4, 5, 5, 13, 2, 6, 13, 9, 3, 14];
    let u = noise_1d(x);
    let mut v = noise_1d(y);
    v += if u & 3 == 1 { 4 } else { 0 };
    v ^= (u & 1) * 6;
    v += 10 + u;
    v &= 0xF;
    v ^= TABLE[u as usize];
    -1.0 + v as f32 * 2.0 / 15.0
}
fn noise(u: f32, v: f32, regs: &TexturingRegs, table: &[u32]) -> f32 {
    let half = |raw| F16::from_raw(raw).get();
    let frequency = regs.proctex_noise_frequency();
    let x = 9.0 * half(frequency.u()) * (u + half(regs.proctex_noise_u().phase())).abs();
    let y = 9.0 * half(frequency.v()) * (v + half(regs.proctex_noise_v().phase())).abs();
    let (x_int, y_int) = (x as i32, y as i32);
    let (x_part, y_part) = (x - x_int as f32, y - y_int as f32);
    let corner = |right: i32, down: i32, less: f32| {
        noise_2d(x_int.wrapping_add(right) as u32, y_int.wrapping_add(down) as u32) * (x_part + y_part - less)
    };
    vector::bilinear(
        corner(0, 0, 0.0),
        corner(1, 0, 1.0),
        corner(0, 1, 1.0),
        corner(1, 1, 2.0),
        lookup(table, x_part),
        lookup(table, y_part),
    )
}

/// How far a coordinate is moved, by the other one.
fn shift(other: f32, mode: ProcTexShift, clamp: ProcTexClamp) -> f32 {
    let offset = if clamp == ProcTexClamp::MIRRORED_REPEAT { 1.0 } else { 0.5 };
    let other = other as i32;
    match mode {
        ProcTexShift::NONE => 0.0,
        ProcTexShift::ODD => offset * (other / 2 % 2) as f32,
        ProcTexShift::EVEN => offset * (other.wrapping_add(1) / 2 % 2) as f32,
        _ => {
            error_once!("Unknown shift mode {}", mode.0);
            0.0
        }
    }
}
fn clamp(coord: f32, mode: ProcTexClamp) -> f32 {
    match mode {
        ProcTexClamp::TO_ZERO => {
            if coord > 1.0 {
                0.0
            } else {
                coord
            }
        }
        ProcTexClamp::TO_EDGE => std_min(coord, 1.0),
        ProcTexClamp::SYMMETRICAL_REPEAT => coord - coord.floor(),
        ProcTexClamp::MIRRORED_REPEAT => {
            let whole = coord as i32;
            let part = coord - whole as f32;
            if whole % 2 == 0 { part } else { 1.0 - part }
        }
        ProcTexClamp::PULSE => {
            if coord <= 0.5 {
                0.0
            } else {
                1.0
            }
        }
        _ => {
            error_once!("Unknown clamp mode {}", mode.0);
            std_min(coord, 1.0)
        }
    }
}
fn combine_and_map(u: f32, v: f32, combiner: ProcTexCombiner, map: &[u32]) -> f32 {
    let value = match combiner {
        ProcTexCombiner::U => u,
        ProcTexCombiner::U2 => u * u,
        ProcTexCombiner::V => v,
        ProcTexCombiner::V2 => v * v,
        ProcTexCombiner::ADD => (u + v) * 0.5,
        ProcTexCombiner::ADD2 => (u * u + v * v) * 0.5,
        ProcTexCombiner::SQRT_ADD2 => std_min((u * u + v * v).sqrt(), 1.0),
        ProcTexCombiner::MIN => std_min(u, v),
        ProcTexCombiner::MAX => std_max(u, v),
        ProcTexCombiner::R_MAX => std_min(((u + v) * 0.5 + (u * u + v * v).sqrt()) * 0.5, 1.0),
        _ => {
            error_once!("Unknown combiner {}", combiner.0);
            0.0
        }
    };
    lookup(map, value)
}

pub(super) fn sample(u: f32, v: f32, regs: &TexturingRegs, luts: &Luts) -> [u8; 4] {
    let config = regs.proctex();
    let (mut u, mut v) = (u.abs(), v.abs());
    // Get shift offset before noise generation
    let u_shift = shift(v, config.u_shift(), config.u_clamp());
    let v_shift = shift(u, config.v_shift(), config.v_clamp());
    if config.noise_enable() {
        let noise = noise(u, v, regs, &luts.proctex_noise);
        u = (u + noise * regs.proctex_noise_u().amplitude() as f32 / 4095.0).abs();
        v = (v + noise * regs.proctex_noise_v().amplitude() as f32 / 4095.0).abs();
    }
    let u = clamp(u + u_shift, config.u_clamp());
    let v = clamp(v + v_shift, config.v_clamp());

    // For the color lut, coord=0.0 is lut[offset] and coord=1.0 is lut[offset+width-1]
    let coord = combine_and_map(u, v, config.color_combiner(), &luts.proctex_color_map);
    let lut = regs.proctex_lut();
    let index = regs.proctex_lut_offset().level0() as f32 + coord * lut.width().wrapping_sub(1) as f32;
    let color = |table: &[u32], index: i32| table.get(index.clamp(0, 255) as usize).copied().unwrap_or(0).to_le_bytes();
    // TODO(wwylele): implement mipmap
    let rgba = match lut.filter() {
        ProcTexFilter::LINEAR | ProcTexFilter::LINEAR_MIPMAP_LINEAR | ProcTexFilter::LINEAR_MIPMAP_NEAREST => {
            let whole = index as i32;
            let part = index - whole as f32;
            let value = color(&luts.proctex_color, whole);
            // Half of the difference to the next colour, signed.
            let difference = color(&luts.proctex_diff, whole);
            std::array::from_fn(|i| {
                let difference = i32::from(difference[i] as i8) * 2;
                (f32::from(value[i]) + part * difference as f32) as i32 as u8
            })
        }
        ProcTexFilter::NEAREST | ProcTexFilter::NEAREST_MIPMAP_LINEAR | ProcTexFilter::NEAREST_MIPMAP_NEAREST => {
            color(&luts.proctex_color, index.round() as i32)
        }
        _ => [0; 4],
    };
    if !config.separate_alpha() {
        return rgba;
    }
    // Note: in separate alpha mode, the alpha channel skips the color LUT look up stage. It uses the output of
    // combine_and_map directly instead.
    let alpha = combine_and_map(u, v, config.alpha_combiner(), &luts.proctex_alpha_map);
    [rgba[0], rgba[1], rgba[2], (alpha * 255.0) as i32 as u8]
}
