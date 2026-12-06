//! Horizon OS `y2r:u` hardware YUV-to-RGB color space converter (`calamansi-3ds-rs`).
//!
//! Pure-Rust Horizon OS `y2r:u` hardware YUV-to-RGB color space converter.
//! Used by Mobiclip FMVs (e.g. *Fire Emblem Echoes: Shadows of Valentia* intro) and
//! camera feeds to convert planar YUV420/YUV422 or YUYV422 strips into linear or
//! PICA200 8x8 Morton-tiled RGBA8 / RGB8 / RGB5A1 / RGB565 textures and framebuffers.

use crate::mem::Memory3ds;

pub const STANDARD_COEFFICIENTS: [[i16; 8]; 4] = [
    [0x100, 0x166, 0xB6, 0x58, 0x1C5, -0x166F, 0x10EE, -0x1C5B], // ITU_Rec601
    [0x100, 0x193, 0x77, 0x2F, 0x1DB, -0x1933, 0x0A7C, -0x1D51], // ITU_Rec709
    [0x12A, 0x198, 0xD0, 0x64, 0x204, -0x1BDE, 0x10F2, -0x229B], // ITU_Rec601_Scaling
    [0x12A, 0x1CA, 0x88, 0x36, 0x21C, -0x1F04, 0x099C, -0x2421], // ITU_Rec709_Scaling
];

const LINEAR_LUT: [u8; 64] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49,
    50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63,
];

const MORTON_LUT: [u8; 64] = [
    0, 1, 4, 5, 16, 17, 20, 21, 2, 3, 6, 7, 18, 19, 22, 23, 8, 9, 12, 13, 24, 25, 28, 29, 10, 11,
    14, 15, 26, 27, 30, 31, 32, 33, 36, 37, 48, 49, 52, 53, 34, 35, 38, 39, 50, 51, 54, 55, 40, 41,
    44, 45, 56, 57, 60, 61, 42, 43, 46, 47, 58, 59, 62, 63,
];

#[derive(Debug, Clone, Copy, Default)]
pub struct ConversionBuffer {
    pub address: u32,
    pub image_size: u32,
    pub transfer_unit: u16,
    pub gap: u16,
}

#[derive(Debug, Clone)]
pub struct Y2rEngine {
    /// 0=YUV422_Indiv8, 1=YUV420_Indiv8, 2=YUV422_Indiv16, 3=YUV420_Indiv16, 4=YUYV422_Interleaved
    pub input_format: u8,
    /// 0=RGBA8, 1=RGB8, 2=RGB5A1, 3=RGB565
    pub output_format: u8,
    /// 0=None, 1=CW90, 2=CW180, 3=CW270
    pub rotation: u8,
    /// 0=Linear, 1=Block8x8 (Morton)
    pub block_alignment: u8,
    pub input_line_width: u16,
    pub input_lines: u16,
    pub coefficients: [i16; 8],
    pub padding: u8,
    pub alpha: u16,
    pub spacial_dithering: bool,
    pub temporal_dithering: bool,
    pub transfer_end_interrupt: bool,
    pub dithering_weights: [u16; 16],
    pub src_y: ConversionBuffer,
    pub src_u: ConversionBuffer,
    pub src_v: ConversionBuffer,
    pub src_yuyv: ConversionBuffer,
    pub dst: ConversionBuffer,
    pub completion_event: Option<u32>,
    pub conversions_done: u64,
}

impl Default for Y2rEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl Y2rEngine {
    pub fn new() -> Self {
        Self {
            input_format: 0,
            output_format: 0,
            rotation: 0,
            block_alignment: 0,
            input_line_width: 1024,
            input_lines: 1024,
            coefficients: STANDARD_COEFFICIENTS[0],
            padding: 0,
            alpha: 0xFF,
            spacial_dithering: false,
            temporal_dithering: false,
            transfer_end_interrupt: false,
            dithering_weights: [0; 16],
            src_y: ConversionBuffer::default(),
            src_u: ConversionBuffer::default(),
            src_v: ConversionBuffer::default(),
            src_yuyv: ConversionBuffer::default(),
            dst: ConversionBuffer::default(),
            completion_event: None,
            conversions_done: 0,
        }
    }

    pub fn driver_initialize(&mut self) {
        self.input_format = 0;
        self.output_format = 0;
        self.rotation = 0;
        self.block_alignment = 0;
        self.coefficients = [0; 8];
        self.input_line_width = 1024;
        self.input_lines = 1024;
        self.alpha = 0;
        self.src_y = ConversionBuffer::default();
        self.src_u = ConversionBuffer::default();
        self.src_v = ConversionBuffer::default();
        self.src_yuyv = ConversionBuffer::default();
        self.dst = ConversionBuffer::default();
    }

    pub fn set_standard_coefficient(&mut self, index: u32) -> bool {
        if let Some(c) = STANDARD_COEFFICIENTS.get(index as usize) {
            self.coefficients = *c;
            true
        } else {
            false
        }
    }

    /// Perform the full YUV -> RGB conversion into guest memory.
    pub fn perform_conversion(&mut self, mem: &mut Memory3ds) {
        let width = self.input_line_width as usize;
        let lines = self.input_lines as usize;
        if width == 0 || width > 1024 || width % 8 != 0 || lines == 0 || lines > 1024 {
            return;
        }
        if self.block_alignment == 1 && lines % 8 != 0 {
            return;
        }
        if self.dst.address == 0 || self.dst.transfer_unit == 0 {
            return;
        }

        let num_tiles = width / 8;
        let tile_remap = if self.block_alignment == 1 {
            &MORTON_LUT
        } else {
            &LINEAR_LUT
        };

        let mut src_y = self.src_y;
        let mut src_u = self.src_u;
        let mut src_v = self.src_v;
        let mut src_yuyv = self.src_yuyv;
        let mut dst = self.dst;

        let mut y_buf = vec![0u8; 8 * width * 2];
        let mut u_buf = vec![0u8; 4 * width];
        let mut v_buf = vec![0u8; 4 * width];
        let mut tiles = vec![[0u32; 64]; num_tiles];
        let mut tmp_tile = [0u32; 64];
        let mut out_rgb32 = vec![0u32; 8 * width];

        let coeffs = self.coefficients;
        let alpha = (self.alpha & 0xFF) as u8;

        let mut y = 0usize;
        while y < lines {
            let row_h = (lines - y).min(8);
            let row_pixels = row_h * width;

            match self.input_format {
                0 => {
                    // YUV422_Indiv8
                    receive_data::<1>(mem, &mut y_buf[..row_pixels], &mut src_y);
                    receive_data::<1>(mem, &mut u_buf[..row_pixels / 2], &mut src_u);
                    receive_data::<1>(mem, &mut v_buf[..row_pixels / 2], &mut src_v);
                    convert_strip(
                        0,
                        &y_buf,
                        &u_buf,
                        &v_buf,
                        &mut tiles,
                        width,
                        row_h,
                        &coeffs,
                    );
                }
                1 => {
                    // YUV420_Indiv8
                    receive_data::<1>(mem, &mut y_buf[..row_pixels], &mut src_y);
                    receive_data::<1>(mem, &mut u_buf[..row_pixels / 4], &mut src_u);
                    receive_data::<1>(mem, &mut v_buf[..row_pixels / 4], &mut src_v);
                    convert_strip(
                        1,
                        &y_buf,
                        &u_buf,
                        &v_buf,
                        &mut tiles,
                        width,
                        row_h,
                        &coeffs,
                    );
                }
                2 => {
                    // YUV422_Indiv16
                    receive_data::<2>(mem, &mut y_buf[..row_pixels], &mut src_y);
                    receive_data::<2>(mem, &mut u_buf[..row_pixels / 2], &mut src_u);
                    receive_data::<2>(mem, &mut v_buf[..row_pixels / 2], &mut src_v);
                    convert_strip(
                        0,
                        &y_buf,
                        &u_buf,
                        &v_buf,
                        &mut tiles,
                        width,
                        row_h,
                        &coeffs,
                    );
                }
                3 => {
                    // YUV420_Indiv16
                    receive_data::<2>(mem, &mut y_buf[..row_pixels], &mut src_y);
                    receive_data::<2>(mem, &mut u_buf[..row_pixels / 4], &mut src_u);
                    receive_data::<2>(mem, &mut v_buf[..row_pixels / 4], &mut src_v);
                    convert_strip(
                        1,
                        &y_buf,
                        &u_buf,
                        &v_buf,
                        &mut tiles,
                        width,
                        row_h,
                        &coeffs,
                    );
                }
                4 => {
                    // YUYV422_Interleaved
                    receive_data::<1>(mem, &mut y_buf[..row_pixels * 2], &mut src_yuyv);
                    convert_strip(
                        4,
                        &y_buf,
                        &u_buf,
                        &v_buf,
                        &mut tiles,
                        width,
                        row_h,
                        &coeffs,
                    );
                }
                _ => return,
            }

            let mut out_off = 0usize;
            for i in 0..num_tiles {
                let (strip_w, out_stride) = match self.rotation {
                    0 => {
                        rotate_tile_0(&tiles[i], &mut tmp_tile, row_h, tile_remap);
                        (width, 8)
                    }
                    1 => {
                        rotate_tile_90(&tiles[i], &mut tmp_tile, row_h, tile_remap);
                        (8, 8 * row_h)
                    }
                    2 => {
                        rotate_tile_180(
                            &tiles[num_tiles - i - 1],
                            &mut tmp_tile,
                            row_h,
                            tile_remap,
                        );
                        (width, 8)
                    }
                    3 => {
                        rotate_tile_270(
                            &tiles[num_tiles - i - 1],
                            &mut tmp_tile,
                            row_h,
                            tile_remap,
                        );
                        (8, 8 * row_h)
                    }
                    _ => return,
                };

                if self.block_alignment == 0 {
                    write_tile_to_output(&mut out_rgb32[out_off..], &tmp_tile, row_h, strip_w);
                    out_off += out_stride;
                } else {
                    write_tile_to_output(&mut out_rgb32[out_off..], &tmp_tile, 8, 8);
                    out_off += 64;
                }
            }

            send_data(
                mem,
                self.output_format,
                &out_rgb32[..row_pixels],
                &mut dst,
                alpha,
            );

            y += 8;
        }

        self.conversions_done = self.conversions_done.wrapping_add(1);
    }
}

fn receive_data<const N: usize>(mem: &mut Memory3ds, out: &mut [u8], buf: &mut ConversionBuffer) {
    let unit = (buf.transfer_unit as usize) / N;
    if unit == 0 || buf.address == 0 {
        out.fill(0);
        return;
    }
    let mut rem = out.len();
    let mut dst_off = 0usize;
    while rem > 0 {
        let take = unit.min(rem);
        if let Some(src) = mem.slice_at(buf.address) {
            if N == 1 {
                let avail = take.min(src.len());
                out[dst_off..dst_off + avail].copy_from_slice(&src[..avail]);
            } else {
                for i in 0..take {
                    out[dst_off + i] = src.get(i * N).copied().unwrap_or(0);
                }
            }
        } else {
            for i in 0..take {
                out[dst_off + i] = mem.read8(buf.address.wrapping_add((i * N) as u32));
            }
        }
        dst_off += take;
        rem -= take;
        let step = (buf.transfer_unit as u32).wrapping_add(buf.gap as u32);
        buf.address = buf.address.wrapping_add(step);
        buf.image_size = buf.image_size.saturating_sub(buf.transfer_unit as u32);
    }
}

#[allow(clippy::too_many_arguments)]
fn convert_strip(
    mode: u8,
    input_y: &[u8],
    input_u: &[u8],
    input_v: &[u8],
    tiles: &mut [[u32; 64]],
    width: usize,
    height: usize,
    c: &[i16; 8],
) {
    let c0 = c[0] as i32;
    let c1 = c[1] as i32;
    let c2 = c[2] as i32;
    let c3 = c[3] as i32;
    let c4 = c[4] as i32;
    let c5 = c[5] as i32 + 0x18;
    let c6 = c[6] as i32 + 0x18;
    let c7 = c[7] as i32 + 0x18;

    for y in 0..height {
        let row = y * width;
        let uv_row_420 = (y >> 1) * (width >> 1);
        for x in 0..width {
            let (yv, uv, vv) = match mode {
                0 => {
                    let idx = row + x;
                    (
                        input_y[idx] as i32,
                        input_u[idx >> 1] as i32,
                        input_v[idx >> 1] as i32,
                    )
                }
                1 => {
                    let y_idx = row + x;
                    let uv_idx = uv_row_420 + (x >> 1);
                    (
                        input_y[y_idx] as i32,
                        input_u[uv_idx] as i32,
                        input_v[uv_idx] as i32,
                    )
                }
                4 => {
                    let base = (row + (x & !1)) * 2;
                    (
                        input_y[(row + x) * 2] as i32,
                        input_y[base + 1] as i32,
                        input_y[base + 3] as i32,
                    )
                }
                _ => (0, 128, 128),
            };

            let cy = c0 * yv;
            let r = (((cy + c1 * vv) >> 3) + c5) >> 5;
            let g = (((cy - c2 * vv - c3 * uv) >> 3) + c6) >> 5;
            let b = (((cy + c4 * uv) >> 3) + c7) >> 5;

            let r8 = r.clamp(0, 255) as u32;
            let g8 = g.clamp(0, 255) as u32;
            let b8 = b.clamp(0, 255) as u32;
            tiles[x >> 3][y * 8 + (x & 7)] = (r8 << 24) | (g8 << 16) | (b8 << 8);
        }
    }
}

fn rotate_tile_0(input: &[u32; 64], output: &mut [u32; 64], height: usize, map: &[u8; 64]) {
    for i in 0..height * 8 {
        output[map[i] as usize] = input[i];
    }
}

fn rotate_tile_90(input: &[u32; 64], output: &mut [u32; 64], height: usize, map: &[u8; 64]) {
    let mut out_i = 0usize;
    for x in 0..8 {
        for y in (0..height).rev() {
            output[map[out_i] as usize] = input[y * 8 + x];
            out_i += 1;
        }
    }
}

fn rotate_tile_180(input: &[u32; 64], output: &mut [u32; 64], height: usize, map: &[u8; 64]) {
    let mut out_i = 0usize;
    for i in (0..height * 8).rev() {
        output[map[out_i] as usize] = input[i];
        out_i += 1;
    }
}

fn rotate_tile_270(input: &[u32; 64], output: &mut [u32; 64], height: usize, map: &[u8; 64]) {
    let mut out_i = 0usize;
    for x in (0..8).rev() {
        for y in 0..height {
            output[map[out_i] as usize] = input[y * 8 + x];
            out_i += 1;
        }
    }
}

fn write_tile_to_output(out: &mut [u32], tile: &[u32; 64], height: usize, stride: usize) {
    for y in 0..height {
        let dst = y * stride;
        let src = y * 8;
        if dst + 8 <= out.len() {
            out[dst..dst + 8].copy_from_slice(&tile[src..src + 8]);
        }
    }
}

fn send_data(
    mem: &mut Memory3ds,
    fmt: u8,
    input: &[u32],
    buf: &mut ConversionBuffer,
    alpha: u8,
) {
    let bpp: usize = match fmt {
        0 => 4,
        1 => 3,
        2 | 3 => 2,
        _ => return,
    };
    let unit_bytes = buf.transfer_unit as usize;
    let unit_pixels = unit_bytes / bpp;
    if unit_pixels == 0 {
        return;
    }

    let mut idx = 0usize;
    while idx < input.len() {
        let count = unit_pixels.min(input.len() - idx);
        let bytes_needed = count * bpp;
        if let Some(dst) = mem.slice_at_mut(buf.address) {
            if dst.len() >= bytes_needed {
                let mut off = 0usize;
                match fmt {
                    0 => {
                        // RGBA8 ([A, B, G, R])
                        for &c in &input[idx..idx + count] {
                            dst[off] = alpha;
                            dst[off + 1] = (c >> 8) as u8;
                            dst[off + 2] = (c >> 16) as u8;
                            dst[off + 3] = (c >> 24) as u8;
                            off += 4;
                        }
                    }
                    1 => {
                        // RGB8 ([B, G, R])
                        for &c in &input[idx..idx + count] {
                            dst[off] = (c >> 8) as u8;
                            dst[off + 1] = (c >> 16) as u8;
                            dst[off + 2] = (c >> 24) as u8;
                            off += 3;
                        }
                    }
                    2 => {
                        // RGB5A1
                        let a1 = (alpha >> 7) as u16;
                        for &c in &input[idx..idx + count] {
                            let r5 = ((c >> 27) & 0x1F) as u16;
                            let g5 = ((c >> 19) & 0x1F) as u16;
                            let b5 = ((c >> 11) & 0x1F) as u16;
                            let p = (r5 << 11) | (g5 << 6) | (b5 << 1) | a1;
                            let b = p.to_le_bytes();
                            dst[off] = b[0];
                            dst[off + 1] = b[1];
                            off += 2;
                        }
                    }
                    3 => {
                        // RGB565
                        for &c in &input[idx..idx + count] {
                            let r5 = ((c >> 27) & 0x1F) as u16;
                            let g6 = ((c >> 18) & 0x3F) as u16;
                            let b5 = ((c >> 11) & 0x1F) as u16;
                            let p = (r5 << 11) | (g6 << 5) | b5;
                            let b = p.to_le_bytes();
                            dst[off] = b[0];
                            dst[off + 1] = b[1];
                            off += 2;
                        }
                    }
                    _ => {}
                }
            }
        }
        idx += count;
        let step = (buf.transfer_unit as u32).wrapping_add(buf.gap as u32);
        buf.address = buf.address.wrapping_add(step);
        buf.image_size = buf.image_size.saturating_sub(buf.transfer_unit as u32);
    }
}
