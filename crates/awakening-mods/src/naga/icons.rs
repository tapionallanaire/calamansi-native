//! Recall Fate's clock icon: `systems/icon_E.ctpk.lz` in a free corner of `menu.tga`, and the HD
//! pack's sheet for the changed texture.
//!
//! The map menu draws an item's icon with `0x2BF4D4(sheet, index, colour, ...)`: indices below 56
//! are 32x32 cells of `menu.tga` (256x256 RGBA4), 8 a row; 56-99 are 16x16 icons from y 224; 100
//! and up the 24x24 unit portraits at y 208 and 232. No 32x32 cell is free (the bottom halves of
//! cells 52-55 hold portraits), but a tile's art is only its middle 22x22 (`TILE_MARGIN` around
//! 24x24), and that fits the empty 24x24 at (64, 224), between the 16x16 icons and the portraits.
//! `recall_fate.c` draws index `RF_CLOCK_ICON` from there (its override of 0x2BF4D4).
//!
//! The sheet must not grow: the game loads the file into its heap early and everything after it
//! moves with its size. With the sheet 256x512, the army's gold was 0x20000 further on, and cheats
//! that write it at its address (Max Gold) wrote over something else (teton-dev/3comp#15).
//!
//! The tile is the game's own (Suspend's, cell 0x19) with its glyph painted out and recoloured
//! blue; the clock glyph is ours (`art/clock-32.png`, `art/clock-128.png`, from
//! `art/clock_glyph.py`). With the user's HD pack (`--hd <pack folder>`), its sheet for `menu.tga`
//! (found by the original texture's hash) gets the HD tile, made the same way, at the same
//! place (x4) and is written under the new texture's hash, once for each way packs hash, into the
//! layer's `textures` folder, which goes into the game's texture pack.

use std::path::Path;

/// where the clock is in menu.tga, CLOCK_SIZE square (RF_CLOCK_X and RF_CLOCK_Y in recall_fate.c)
pub const CLOCK_AT: (u32, u32) = (64, 224);
/// what of a 32x32 tile is empty on each side and is left out (RF_CLOCK_MARGIN in recall_fate.c)
const TILE_MARGIN: u32 = 4;
const CLOCK_SIZE: u32 = 32 - 2 * TILE_MARGIN;
const SHEET_SIZE: u32 = 256;
const SOURCE_CELL: u32 = 0x19; // Suspend's tile
const CLOCK_32: &[u8] = include_bytes!("../../art/clock-32.png");
const CLOCK_128: &[u8] = include_bytes!("../../art/clock-128.png");
/// the hue the tile turns to (0-1), a deep blue
const BLUE: f32 = 0.60;
const RGBA4: u32 = 4;

struct Entry {
    name: String,
    size: u32,
    offset: u32,
    format: u32,
    width: u16,
    height: u16,
}

fn u16_at(d: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([d[at], d[at + 1]])
}
fn u32_at(d: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(d[at..at + 4].try_into().unwrap())
}

fn entries(ctpk: &[u8]) -> Result<(usize, Vec<Entry>), String> {
    if ctpk.get(..4) != Some(b"CTPK") {
        return Err("icon_E.ctpk: not a CTPK".into());
    }
    let count = u16_at(ctpk, 6) as usize;
    let data = u32_at(ctpk, 8) as usize;
    let mut out = Vec::new();
    for i in 0..count {
        let at = 0x20 + i * 0x20;
        let name_at = u32_at(ctpk, at) as usize;
        let end = ctpk[name_at..].iter().position(|&b| b == 0).ok_or("icon_E.ctpk: bad name")? + name_at;
        out.push(Entry {
            name: String::from_utf8_lossy(&ctpk[name_at..end]).into_owned(),
            size: u32_at(ctpk, at + 4),
            offset: u32_at(ctpk, at + 8),
            format: u32_at(ctpk, at + 0xC),
            width: u16_at(ctpk, at + 0x10),
            height: u16_at(ctpk, at + 0x12),
        });
    }
    Ok((data, out))
}

fn morton(x: u32, y: u32) -> u32 {
    (0..3).fold(0, |m, i| m | ((x >> i) & 1) << (2 * i) | ((y >> i) & 1) << (2 * i + 1))
}

/// RGBA4 texels (as memory holds them, 8x8 tiles across then down, from the top) to RGBA8 rows
fn decode(data: &[u8], w: u32, h: u32) -> Vec<[u8; 4]> {
    let mut px = vec![[0; 4]; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y / 8 * (w / 8) + x / 8) * 64 + morton(x % 8, y % 8)) as usize;
            let v = u16_at(data, i * 2);
            px[(y * w + x) as usize] = [(v >> 12) as u8 * 17, (v >> 8 & 15) as u8 * 17, (v >> 4 & 15) as u8 * 17, (v & 15) as u8 * 17];
        }
    }
    px
}

fn encode(px: &[[u8; 4]], w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0; (w * h * 2) as usize];
    let q = |c: u8| (c as u16 * 15 + 127) / 255;
    for y in 0..h {
        for x in 0..w {
            let [r, g, b, a] = px[(y * w + x) as usize];
            let i = ((y / 8 * (w / 8) + x / 8) * 64 + morton(x % 8, y % 8)) as usize;
            out[i * 2..i * 2 + 2].copy_from_slice(&(q(r) << 12 | q(g) << 8 | q(b) << 4 | q(a)).to_le_bytes());
        }
    }
    out
}

/// an RGBA8 picture
#[derive(Clone)]
pub struct Picture {
    pub w: u32,
    pub h: u32,
    pub px: Vec<[u8; 4]>,
}

impl Picture {
    fn crop(&self, x0: u32, y0: u32, w: u32, h: u32) -> Picture {
        let px = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).map(|(x, y)| self.px[((y0 + y) * self.w + x0 + x) as usize]).collect();
        Picture { w, h, px }
    }
    fn paste(&mut self, other: &Picture, x0: u32, y0: u32) {
        for y in 0..other.h {
            for x in 0..other.w {
                self.px[((y0 + y) * self.w + x0 + x) as usize] = other.px[(y * other.w + x) as usize];
            }
        }
    }
    /// paints the rectangle [x0, x1) x [y0, y1) row by row between the texels just outside it
    fn blank(&mut self, x0: u32, x1: u32, y0: u32, y1: u32) {
        for y in y0..y1 {
            let a = self.px[(y * self.w + x0 - 1) as usize];
            let b = self.px[(y * self.w + x1) as usize];
            for x in x0..x1 {
                let t = (x - x0 + 1) as f32 / (x1 - x0 + 1) as f32;
                self.px[(y * self.w + x) as usize] = std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round() as u8);
            }
        }
    }
    /// keeps each texel's saturation and value, at hue
    fn hue(&mut self, hue: f32) {
        for p in &mut self.px {
            let [r, g, b] = [p[0], p[1], p[2]].map(|c| c as f32 / 255.0);
            let (max, min) = (r.max(g).max(b), r.min(g).min(b));
            let s = if max > 0.0 { (max - min) / max } else { 0.0 };
            let (v, h6) = (max, hue * 6.0);
            let (i, f) = (h6.floor() as i32 % 6, h6 - h6.floor());
            let (pp, qq, tt) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
            let (r, g, b) = match i {
                0 => (v, tt, pp),
                1 => (qq, v, pp),
                2 => (pp, v, tt),
                3 => (pp, qq, v),
                4 => (tt, pp, v),
                _ => (v, pp, qq),
            };
            p[0] = (r * 255.0).round() as u8;
            p[1] = (g * 255.0).round() as u8;
            p[2] = (b * 255.0).round() as u8;
        }
    }
    /// other over this, alpha blended
    fn over(&mut self, other: &Picture) {
        for (d, s) in self.px.iter_mut().zip(&other.px) {
            let (sa, da) = (s[3] as f32 / 255.0, d[3] as f32 / 255.0);
            let a = sa + da * (1.0 - sa);
            if a <= 0.0 {
                continue;
            }
            for i in 0..3 {
                d[i] = ((s[i] as f32 * sa + d[i] as f32 * da * (1.0 - sa)) / a).round() as u8;
            }
            d[3] = (a * 255.0).round() as u8;
        }
    }
}

pub fn read_png(bytes: &[u8]) -> Result<Picture, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("png: too large")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let (w, h) = (info.width, info.height);
    let px = match info.color_type {
        png::ColorType::Rgba => buf.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect(),
        png::ColorType::GrayscaleAlpha => buf.chunks_exact(2).map(|c| [c[0], c[0], c[0], c[1]]).collect(),
        other => return Err(format!("png: unexpected colour type {other:?}")),
    };
    Ok(Picture { w, h, px })
}

fn write_png(path: &Path, picture: &Picture) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), picture.w, picture.h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(picture.px.as_flattened()).map_err(|e| e.to_string())
}

/// the clock tile: Suspend's tile from sheet (scale 1 or 4), its glyph painted out, blue, the
/// clock on it, without its margin
fn clock_tile(sheet: &Picture, scale: u32) -> Result<Picture, String> {
    let (x, y) = (SOURCE_CELL % 8 * 32 * scale, SOURCE_CELL / 8 * 32 * scale);
    let mut tile = sheet.crop(x, y, 32 * scale, 32 * scale);
    // the two bars and their dark rim: x 11-20, y 9-21 at 1x; the HD pack's softer shadow reaches
    // further
    match scale {
        1 => tile.blank(10, 21, 9, 22),
        _ => tile.blank(36, 90, 28, 94),
    }
    tile.hue(BLUE);
    tile.over(&read_png(if scale == 1 { CLOCK_32 } else { CLOCK_128 })?);
    Ok(tile.crop(TILE_MARGIN * scale, TILE_MARGIN * scale, CLOCK_SIZE * scale, CLOCK_SIZE * scale))
}

/// the texture's hash as packs name it, both ways: (bytes as memory holds them, Citra's rows)
pub fn pack_hashes(data: &[u8], w: u32, h: u32) -> (u64, u64) {
    // Citra's rows: from the bottom, texels kept as two bytes
    let mut rows = vec![0u8; (w * h * 2) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y / 8 * (w / 8) + x / 8) * 64 + morton(x % 8, y % 8)) as usize;
            let o = (((h - 1 - y) * w + x) * 2) as usize;
            rows[o..o + 2].copy_from_slice(&data[i * 2..i * 2 + 2]);
        }
    }
    (cityhasher::hash::<u64>(data), cityhasher::hash::<u64>(&rows))
}

pub struct Icons {
    /// icon_E.ctpk (not packed)
    pub ctpk: Vec<u8>,
    /// hashes of the original and the new menu.tga, (bytes, rows) each
    pub old_hashes: (u64, u64),
    pub new_hashes: (u64, u64),
    tile: Picture,
}

/// icon_E.ctpk with the clock at CLOCK_AT in menu.tga, every size and place in it unchanged
pub fn build(ctpk: &[u8]) -> Result<Icons, String> {
    let (data_at, list) = entries(ctpk)?;
    let menu = list.iter().find(|e| e.name == "menu.tga").ok_or("icon_E.ctpk has no menu.tga")?;
    if (menu.format, menu.width, menu.height, menu.size) != (RGBA4, 256, 256, 0x20000) {
        return Err(format!("menu.tga is {}x{} format {} ({} bytes), not the 256x256 RGBA4 expected", menu.width, menu.height, menu.format, menu.size));
    }
    let start = data_at + menu.offset as usize;
    let old = &ctpk[start..start + menu.size as usize];
    let size = SHEET_SIZE;
    let mut sheet = Picture { w: size, h: size, px: decode(old, size, size) };
    if sheet.crop(CLOCK_AT.0, CLOCK_AT.1, CLOCK_SIZE, CLOCK_SIZE).px.iter().any(|p| p[3] != 0) {
        return Err(format!("menu.tga is not empty at {CLOCK_AT:?}, where the clock goes"));
    }
    let tile = clock_tile(&sheet, 1)?;
    sheet.paste(&tile, CLOCK_AT.0, CLOCK_AT.1);
    let new = encode(&sheet.px, size, size);
    let mut out = ctpk.to_vec();
    out[start..start + old.len()].copy_from_slice(&new);
    Ok(Icons { old_hashes: pack_hashes(old, size, size), new_hashes: pack_hashes(&new, size, size), ctpk: out, tile })
}

/// pictures for the layer's textures folder from the user's HD pack, when it has menu.tga's sheet:
/// the sheet with the HD clock tile, under the new hash (both ways)
pub fn hd(icons: &Icons, pack: &Path, out: &Path) -> Result<Option<String>, String> {
    let names = [icons.old_hashes.0, icons.old_hashes.1].map(|h| format!("_{h:016X}_"));
    let mut found = None;
    let mut stack = vec![pack.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_uppercase();
            if path.is_dir() {
                stack.push(path);
            } else if name.ends_with(".PNG") && names.iter().any(|n| name.contains(n.as_str())) {
                found = Some(path);
            }
        }
    }
    let Some(path) = found else { return Ok(None) };
    let mut sheet = read_png(&std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?)?;
    if sheet.w != sheet.h || sheet.w % SHEET_SIZE != 0 {
        return Err(format!("{}: {}x{}, not a square multiple of 256", path.display(), sheet.w, sheet.h));
    }
    let scale = sheet.w / SHEET_SIZE;
    let tile = if scale == 4 {
        clock_tile(&sheet, 4)?
    } else {
        // another scale: the 1x tile, enlarged
        let k = scale;
        let size = CLOCK_SIZE * k;
        let px = (0..size).flat_map(|y| (0..size).map(move |x| (x, y))).map(|(x, y)| icons.tile.px[((y / k) * CLOCK_SIZE + x / k) as usize]).collect();
        Picture { w: size, h: size, px }
    };
    sheet.paste(&tile, CLOCK_AT.0 * scale, CLOCK_AT.1 * scale);
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    for hash in [icons.new_hashes.0, icons.new_hashes.1] {
        let file = out.join(format!("tex1_{SHEET_SIZE}x{SHEET_SIZE}_{hash:016X}_{RGBA4}.png"));
        write_png(&file, &sheet)?;
    }
    Ok(Some(path.display().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba4_round_trips() {
        let px: Vec<[u8; 4]> = (0..64 * 16).map(|i| [(i * 17 % 256) as u8 / 17 * 17, 0x11, 0xEE, 0xFF]).collect();
        assert_eq!(decode(&encode(&px, 32, 32), 32, 32), px);
    }

    /// a CTPK of opaque 256x256 RGBA4 textures of these names, with the clock's place empty
    fn ctpk(names: &[&str]) -> Vec<u8> {
        const TEXTURE: usize = 0x20000;
        let mut texels = vec![[0x22, 0x66, 0xAA, 0xFF]; (SHEET_SIZE * SHEET_SIZE) as usize];
        for y in 0..CLOCK_SIZE {
            for x in 0..CLOCK_SIZE {
                texels[((CLOCK_AT.1 + y) * SHEET_SIZE + CLOCK_AT.0 + x) as usize] = [0; 4];
            }
        }
        let mut out = vec![0; 0x20 + names.len() * 0x20];
        out[..4].copy_from_slice(b"CTPK");
        out[6..8].copy_from_slice(&(names.len() as u16).to_le_bytes());
        for (i, name) in names.iter().enumerate() {
            let (at, name_at) = (0x20 + i * 0x20, out.len() as u32);
            out.extend_from_slice(name.as_bytes());
            out.push(0);
            for (field, value) in [(0, name_at), (4, TEXTURE as u32), (8, (i * TEXTURE) as u32), (0xC, RGBA4), (0x10, SHEET_SIZE << 16 | SHEET_SIZE)] {
                out[at + field..at + field + 4].copy_from_slice(&value.to_le_bytes());
            }
        }
        let data = out.len() as u32;
        out[8..12].copy_from_slice(&data.to_le_bytes());
        for _ in names {
            out.extend(encode(&texels, SHEET_SIZE, SHEET_SIZE));
        }
        out
    }

    /// a bigger file would move the game's heap, and what cheats write in it (teton-dev/3comp#15)
    #[test]
    fn the_clock_changes_its_own_texels_and_no_size_or_place() {
        let before = ctpk(&["item.tga", "menu.tga", "skill.tga"]);
        let after = build(&before).unwrap().ctpk;
        assert_eq!(after.len(), before.len());
        let (data, list) = entries(&before).unwrap();
        assert_eq!(after[..data], before[..data]);
        for e in &list {
            let at = data + e.offset as usize;
            let (old, new) = (&before[at..at + e.size as usize], &after[at..at + e.size as usize]);
            if e.name != "menu.tga" {
                assert_eq!(old, new, "{}", e.name);
                continue;
            }
            let (old, new) = (decode(old, SHEET_SIZE, SHEET_SIZE), decode(new, SHEET_SIZE, SHEET_SIZE));
            let clock = |i: usize| {
                let (x, y) = (i as u32 % SHEET_SIZE, i as u32 / SHEET_SIZE);
                (CLOCK_AT.0..CLOCK_AT.0 + CLOCK_SIZE).contains(&x) && (CLOCK_AT.1..CLOCK_AT.1 + CLOCK_SIZE).contains(&y)
            };
            assert!((0..old.len()).all(|i| clock(i) || old[i] == new[i]));
            assert!((0..old.len()).any(|i| clock(i) && new[i][3] != 0));
        }
    }

    #[test]
    fn a_sheet_with_something_where_the_clock_goes_is_refused() {
        let mut full = ctpk(&["menu.tga"]);
        let data = entries(&full).unwrap().0;
        full[data..].fill(0xFF);
        assert!(build(&full).is_err_and(|e| e.contains("not empty")));
    }

    #[test]
    fn the_glyphs_are_the_cell_sizes() {
        assert_eq!((read_png(CLOCK_32).unwrap().w, read_png(CLOCK_128).unwrap().w), (32, 128));
    }
}
