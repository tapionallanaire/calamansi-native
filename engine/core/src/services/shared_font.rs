//! a stand in for the console's shared font
//! its chars come from a host font for Japanese (the alphabets and Japanese a title writes in),
//! or if there's none, printable ASCII from a lil bitmap font of our own

/// where the font block a title gets starts, past the status word and the rest of the block header
pub const FONT_OFFSET: u32 = 0x80;

/// section offsets in a BCFNT point at the section's *body* (past its magic and size) and are absolute addrs in the block as mapped
const SECTION_BODY: u32 = 8;

/// every glyph's cell, in both fonts
const CELL_WIDTH: u8 = 24;
const CELL_HEIGHT: u8 = 24;
/// cells sit a pixel apart on the sheet, that's where a font's renderer looks for each glyph
const CELL_STRIDE_X: u16 = CELL_WIDTH as u16 + 1;
const CELL_STRIDE_Y: u16 = CELL_HEIGHT as u16 + 1;
const SHEET_WIDTH: u16 = 256;
const SHEET_HEIGHT: u16 = 256;
const COLUMNS: u16 = SHEET_WIDTH / CELL_STRIDE_X;
const ROWS: u16 = SHEET_HEIGHT / CELL_STRIDE_Y;
/// 4 bit alpha, the format a real shared font's sheets use
const SHEET_FORMAT_A4: u16 = 11;
/// the GPU takes a texture's addr in 8 byte steps, a console's font aligns its sheets further, to 128 bytes
const SHEET_ALIGN: u32 = 0x80;
/// the console's own font block, a title may map no more of it
const BLOCK_LIMIT: u32 = 0x33_2000;
/// chars in a row that get a map of their own instead of going in the list of the rest
const DIRECT_RUN: usize = 16;

/// the bitmap font blows each pixel up this much and moves on less than the cell, its glyphs leave a column or two of their eight blank
const GLYPH_SCALE: u16 = 3;
const CHARACTER_WIDTH: u8 = 21;

/// the host's font at this many pixels an em, w/ its baseline on this row of the cell, leaving room below for descenders
const EM: f32 = 22.0;
const HOST_BASELINE: u8 = 20;
/// the console's strokes for kana and kanji are heavier than a regular weight
/// of the host's fonts, which Pokémon X showed beside its own kana as thin
/// kanji. Every host font has the one weight at hand, so the strokes of the
/// characters from this code point up are thickened by about this many pixels.
const EMBOLDEN_FROM: u16 = 0x2E80;
const EMBOLDEN_STRENGTH: f32 = 0.5;

/// one char, its image in its cell and how wide it is
#[derive(Clone)]
struct Glyph {
    code: u16,
    /// the cell's pixels, rows of CELL_WIDTH, each 0 to 15
    alpha: Box<[u8]>,
    /// where the image starts from the pen, how much of it to draw, and
    /// how far the pen moves on
    left: i8,
    width: u8,
    advance: u8,
}

/// a font's glyphs in char order, the row its baseline is on, and how far its widest chars move the pen
struct Face {
    glyphs: Vec<Glyph>,
    baseline: u8,
    advance: u8,
}

/// builds the font block, laid out to be mapped at base
pub fn build(base: u32) -> Vec<u8> {
    match host_face() {
        Some(face) => write(base, face),
        None => write(base, &bitmap_face()),
    }
}

/// the font block for face, laid out to be mapped at base
fn write(base: u32, face: &Face) -> Vec<u8> {
    let glyphs = &face.glyphs;
    let count = glyphs.len() as u32;
    let per_sheet = (COLUMNS * ROWS) as u32;
    let sheets = count.div_ceil(per_sheet).max(1);
    let sheet_size = SHEET_WIDTH as u32 * SHEET_HEIGHT as u32 / 2; // 4 bits per pixel
    let maps = maps(glyphs);

    // sizes first, so every section can get the addr of the next
    const CFNT_SIZE: u32 = 0x14;
    const FINF_SIZE: u32 = 0x20;
    const TGLP_HEADER_SIZE: u32 = 0x20;
    const CMAP_HEADER_SIZE: u32 = 0x14;
    const CWDH_HEADER_SIZE: u32 = 0x10;

    let finf_at = FONT_OFFSET + CFNT_SIZE;
    let tglp_at = finf_at + FINF_SIZE;
    let sheet_at = align_up(tglp_at + TGLP_HEADER_SIZE, SHEET_ALIGN);
    let cwdh_at = sheet_at + sheets * sheet_size;
    let cwdh_size = CWDH_HEADER_SIZE + align_up(count * 3, 4);
    let mut cmap_at = Vec::with_capacity(maps.len());
    let mut end = cwdh_at + cwdh_size;
    for map in &maps {
        cmap_at.push(end);
        end += CMAP_HEADER_SIZE + align_up(map.payload(), 4);
    }
    let total = end;
    if total > BLOCK_LIMIT {
        log::warn!("the shared font's stand-in takes 0x{total:X} bytes, more than a title may map");
    }

    let mut out = vec![0u8; total as usize];

    // the status word a title polls b4 touching anything else, the region's font, the standard one,
    // and how big the font is (some titles read that to tell the font from a resource of their own)
    write_status(&mut out, total);

    // the file header, CFNU instead of CFNT like the console keeps the font, its ptrs already absolute
    // the SDK takes it as is instead of turning offsets into ptrs a second time
    write_magic(&mut out, FONT_OFFSET, b"CFNU");
    put16(&mut out, FONT_OFFSET + 4, 0xFEFF); // little endian
    put16(&mut out, FONT_OFFSET + 6, CFNT_SIZE as u16);
    put32(&mut out, FONT_OFFSET + 8, 0x0300_0000); // version
    put32(&mut out, FONT_OFFSET + 12, total - FONT_OFFSET);
    put32(&mut out, FONT_OFFSET + 16, 3 + maps.len() as u32); // FINF, TGLP, CWDH, the CMAPs

    // FINF, the font's metrics and where the other sections are, a char the font lacks shows as its question mark
    let unknown = glyphs.iter().position(|glyph| glyph.code == u16::from(b'?')).unwrap_or(0);
    write_magic(&mut out, finf_at, b"FINF");
    put32(&mut out, finf_at + 4, FINF_SIZE);
    out[finf_at as usize + 8] = 1; // glyph sheet font
    out[finf_at as usize + 9] = CELL_HEIGHT + 1; // line feed
    put16(&mut out, finf_at + 10, unknown as u16);
    out[finf_at as usize + 12] = 0; // default left spacing
    out[finf_at as usize + 13] = CELL_WIDTH; // default glyph width
    out[finf_at as usize + 14] = face.advance; // default character width
    out[finf_at as usize + 15] = 1; // UTF-16
    put32(&mut out, finf_at + 16, base + tglp_at + SECTION_BODY);
    put32(&mut out, finf_at + 20, base + cwdh_at + SECTION_BODY);
    put32(&mut out, finf_at + 24, base + cmap_at[0] + SECTION_BODY);
    out[finf_at as usize + 28] = CELL_HEIGHT;
    out[finf_at as usize + 29] = CELL_WIDTH;
    out[finf_at as usize + 30] = face.baseline; // ascent

    // TGLP, the sheets the glyph images live in
    write_magic(&mut out, tglp_at, b"TGLP");
    put32(&mut out, tglp_at + 4, cwdh_at - tglp_at);
    out[tglp_at as usize + 8] = CELL_WIDTH;
    out[tglp_at as usize + 9] = CELL_HEIGHT;
    out[tglp_at as usize + 10] = face.baseline;
    out[tglp_at as usize + 11] = glyphs.iter().map(|glyph| glyph.advance).max().unwrap_or(CELL_WIDTH).max(CELL_WIDTH);
    put32(&mut out, tglp_at + 12, sheet_size);
    put16(&mut out, tglp_at + 16, sheets as u16);
    put16(&mut out, tglp_at + 18, SHEET_FORMAT_A4);
    put16(&mut out, tglp_at + 20, COLUMNS);
    put16(&mut out, tglp_at + 22, ROWS);
    put16(&mut out, tglp_at + 24, SHEET_WIDTH);
    put16(&mut out, tglp_at + 26, SHEET_HEIGHT);
    put32(&mut out, tglp_at + 28, base + sheet_at);
    for (index, glyph) in glyphs.iter().enumerate() {
        let (sheet, cell) = (index as u32 / per_sheet, index as u32 % per_sheet);
        draw_glyph(&mut out[(sheet_at + sheet * sheet_size) as usize..][..sheet_size as usize], cell as u16, glyph);
    }

    // CWDH, how wide each glyph is
    write_magic(&mut out, cwdh_at, b"CWDH");
    put32(&mut out, cwdh_at + 4, cwdh_size);
    put16(&mut out, cwdh_at + 8, 0);
    put16(&mut out, cwdh_at + 10, count.saturating_sub(1) as u16);
    put32(&mut out, cwdh_at + 12, 0); // no further width sections
    for (index, glyph) in glyphs.iter().enumerate() {
        let at = (cwdh_at + CWDH_HEADER_SIZE) as usize + index * 3;
        out[at] = glyph.left as u8;
        out[at + 1] = glyph.width;
        out[at + 2] = glyph.advance;
    }

    // CMAP, which glyph each char uses, each map pointing on to the next, runs of chars in a row first and the list of the rest last
    for (i, (map, &at)) in maps.iter().zip(&cmap_at).enumerate() {
        let next = cmap_at.get(i + 1).map_or(0, |&next| base + next + SECTION_BODY);
        write_magic(&mut out, at, b"CMAP");
        put32(&mut out, at + 4, CMAP_HEADER_SIZE + align_up(map.payload(), 4));
        put32(&mut out, at + 16, next);
        match map {
            Map::Direct { begin, end, first } => {
                put16(&mut out, at + 8, *begin);
                put16(&mut out, at + 10, *end);
                put16(&mut out, at + 12, 0); // direct
                put16(&mut out, at + 20, *first);
            }
            Map::Scan(pairs) => {
                put16(&mut out, at + 8, pairs.first().map_or(0, |pair| pair.0));
                put16(&mut out, at + 10, pairs.last().map_or(0, |pair| pair.0));
                put16(&mut out, at + 12, 2); // scan
                put16(&mut out, at + 20, pairs.len() as u16);
                for (n, &(code, index)) in pairs.iter().enumerate() {
                    put16(&mut out, at + 22 + n as u32 * 4, code);
                    put16(&mut out, at + 24 + n as u32 * 4, index);
                }
            }
        }
    }

    out
}

/// the block's status words, ahead of the font at FONT_OFFSET.
fn write_status(out: &mut [u8], total: u32) {
    put32(out, 0x00, 2);
    put32(out, 0x04, 1);
    put32(out, 0x08, total - FONT_OFFSET);
}

/// the standard font's file in the console's shared font archive, LZ11 packed.
const ARCHIVE_FONT: &str = "cbf_std.bcfnt.lz";
/// a BCFNT file's header: magic, byte order, header size, version, file size, section count.
const BCFNT_MAGIC: &[u8; 4] = b"CFNT";
/// more sections than a font has, and as many links as relocate follows.
const MAX_SECTIONS: u32 = 256;

/// the font block of a file the player took from their console, the way the file is kept: the
/// shared font's archive (an NCCH with the font LZ11-packed in its RomFS, which is how an emulator's
/// system files keep it), the packed or unpacked font file, or a block dumped from memory. none when
/// the file is no font of the console's; an error when it is one that can't be used.
pub fn block_from_file(data: &[u8]) -> Result<Option<Vec<u8>>, String> {
    if zakuro_fs::NcchHeader::detect(data) {
        let packed = zakuro_fs::data_archive::romfs_file(data, ARCHIVE_FONT).map_err(|error| format!("The system archive can't be read: {error}."))?;
        let Some(packed) = packed else { return Ok(None) };
        let font = zakuro_fs::data_archive::lz11_decompress(&packed).map_err(|error| format!("The font in the archive can't be unpacked: {error}."))?;
        return block_from_font(&font).map(Some);
    }
    // a game dump starts with a signature, whose first byte can be LZ11's too
    if data.first() == Some(&0x11) && data.get(0x100..0x104) != Some(b"NCSD") {
        let font = zakuro_fs::data_archive::lz11_decompress(data).map_err(|error| format!("The font can't be unpacked: {error}."))?;
        return block_from_font(&font).map(Some);
    }
    if data.starts_with(BCFNT_MAGIC) {
        return block_from_font(data).map(Some);
    }
    // a block as the console holds it, which a title is handed as it is
    Ok((data.len() <= BLOCK_LIMIT as usize && matches!(data.get(FONT_OFFSET as usize..FONT_OFFSET as usize + 4), Some(b"CFNU" | b"CFNT"))).then(|| data.to_vec()))
}

/// the block for a BCFNT file: the status words and the font after them, marked CFNU as the console
/// keeps it, its pointers (file offsets in the file) laid out for a block mapped at 0, which
/// relocate moves to where the title maps it.
fn block_from_font(font: &[u8]) -> Result<Vec<u8>, String> {
    let read32 = |at: usize| font.get(at..at + 4).map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()));
    let read16 = |at: usize| font.get(at..at + 2).map(|bytes| u16::from_le_bytes(bytes.try_into().unwrap()));
    let (Some(header_size), Some(sections)) = (read16(6), read32(16)) else { return Err("The font file is cut short.".into()) };
    if !font.starts_with(BCFNT_MAGIC) || read16(4) != Some(0xFEFF) || font.len() > (BLOCK_LIMIT - FONT_OFFSET) as usize {
        return Err(format!("This is not a 3DS font file (it is {} bytes, from \"{}\").", font.len(), font.iter().take(4).map(|&b| if b.is_ascii_graphic() { b as char } else { '?' }).collect::<String>()));
    }
    let total = FONT_OFFSET + font.len() as u32;
    let mut out = vec![0u8; total as usize];
    out[FONT_OFFSET as usize..].copy_from_slice(font);
    write_status(&mut out, total);
    write_magic(&mut out, FONT_OFFSET, b"CFNU");

    // each section's pointers: FINF's three to the others, TGLP's to its sheets, and the links
    // that chain CWDH and CMAP sections
    let (mut at, mut found_finf, mut found_tglp) = (header_size as u32, false, false);
    if sections > MAX_SECTIONS {
        return Err(format!("The font file says it has {sections} sections."));
    }
    for _ in 0..sections {
        let (Some(magic), Some(size)) = (font.get(at as usize..at as usize + 4), read32(at as usize + 4)) else {
            return Err("A section of the font file is cut short.".into());
        };
        let pointers: &[u32] = match magic {
            b"FINF" => { found_finf = true; &[16, 20, 24] }
            b"TGLP" => { found_tglp = true; &[28] }
            b"CWDH" => &[12],
            b"CMAP" => &[16],
            _ => &[],
        };
        for &field in pointers {
            let place = FONT_OFFSET + at + field;
            let pointer = read32((at + field) as usize).ok_or("A section of the font file is cut short.")?;
            if pointer as usize >= font.len() {
                return Err("A section of the font file points outside it.".into());
            }
            if pointer != 0 {
                put32(&mut out, place, pointer + FONT_OFFSET);
            }
        }
        if size == 0 {
            break;
        }
        // within the file: the next round's read checks where it lands
        at = at.checked_add(size).ok_or("A section of the font file is too long.")?;
    }
    if !found_finf || !found_tglp {
        return Err("The font file has no FINF or TGLP section.".into());
    }
    Ok(out)
}

/// how a CMAP gives a char's glyph
enum Map {
    /// chars from begin to end, the glyphs from first on in order
    Direct { begin: u16, end: u16, first: u16 },
    /// pairs of a char and its glyph in char order, the SDK searches them
    Scan(Vec<(u16, u16)>),
}

impl Map {
    fn payload(&self) -> u32 {
        match self {
            Map::Direct { .. } => 2,
            Map::Scan(pairs) => 2 + pairs.len() as u32 * 4,
        }
    }
}

/// the maps that give each glyph's char, glyphs in char order
/// runs of chars in a row get a direct map each, the rest one scanned list after them
fn maps(glyphs: &[Glyph]) -> Vec<Map> {
    let mut maps = Vec::new();
    let mut rest = Vec::new();
    let mut start = 0;
    while start < glyphs.len() {
        let mut end = start + 1;
        while end < glyphs.len() && glyphs[end].code == glyphs[end - 1].code + 1 {
            end += 1;
        }
        if end - start >= DIRECT_RUN {
            maps.push(Map::Direct { begin: glyphs[start].code, end: glyphs[end - 1].code, first: start as u16 });
        } else {
            rest.extend((start..end).map(|index| (glyphs[index].code, index as u16)));
        }
        start = end;
    }
    if !rest.is_empty() || maps.is_empty() {
        maps.push(Map::Scan(rest));
    }
    maps
}

/// puts a glyph's image in a cell of a sheet, laid out like the GPU reads a texture
fn draw_glyph(sheet: &mut [u8], cell: u16, glyph: &Glyph) {
    // past the line that starts each cell
    let cell_x = (cell % COLUMNS) * CELL_STRIDE_X + 1;
    let cell_y = (cell / COLUMNS) * CELL_STRIDE_Y + 1;
    for (row, line) in glyph.alpha.chunks(CELL_WIDTH as usize).enumerate() {
        for (column, &alpha) in line.iter().enumerate().filter(|&(_, &alpha)| alpha != 0) {
            let texel = morton_index((cell_x + column as u16) as u32, (cell_y + row as u16) as u32, SHEET_WIDTH as u32);
            // two 4 bit texels per byte, low nibble first
            sheet[texel as usize / 2] |= (alpha & 0xF) << if texel.is_multiple_of(2) { 0 } else { 4 };
        }
    }
}

/// printable ASCII from the 8x8 bitmap font, each pixel blown up
fn bitmap_face() -> Face {
    use crate::services::glyphs::GLYPHS;

    let mut glyphs: Vec<Glyph> = GLYPHS
        .iter()
        .enumerate()
        .map(|(index, rows)| {
            let mut alpha = vec![0u8; CELL_WIDTH as usize * CELL_HEIGHT as usize].into_boxed_slice();
            for (row, bits) in rows.iter().enumerate() {
                for column in (0..8).filter(|column| bits >> (7 - column) & 1 != 0) {
                    for dy in 0..GLYPH_SCALE as usize {
                        for dx in 0..GLYPH_SCALE as usize {
                            let (x, y) = (column * GLYPH_SCALE as usize + dx, row * GLYPH_SCALE as usize + dy);
                            alpha[y * CELL_WIDTH as usize + x] = 15;
                        }
                    }
                }
            }
            Glyph { code: 0x20 + index as u16, alpha, left: 0, width: CELL_WIDTH, advance: CHARACTER_WIDTH }
        })
        .collect();
    add_symbols(&mut glyphs, CHARACTER_WIDTH);
    Face { glyphs, baseline: CELL_HEIGHT - GLYPH_SCALE as u8, advance: CHARACTER_WIDTH }
}

/// the console font's own symbols that titles write in their text, at the
/// private-use code points 3dbrew's "System Font" table gives them. no host
/// font has them, so without these a title prints its unknown character:
/// Rhythm Heaven Megamix showed "Press ? to hit." for "Press (A) to hit.".
/// the set is what that title's text uses. the shapes are our own.
const SYMBOLS: [(u16, Symbol); 13] = [
    (0xE000, Symbol::Round(b'A')),
    (0xE001, Symbol::Round(b'B')),
    (0xE002, Symbol::Round(b'X')),
    (0xE003, Symbol::Round(b'Y')),
    (0xE004, Symbol::Shoulder(b'L')),
    (0xE005, Symbol::Shoulder(b'R')),
    (0xE006, Symbol::Pad(None)),
    // the Wii Remote's A button
    (0xE042, Symbol::Round(b'A')),
    (0xE073, Symbol::Home),
    (0xE079, Symbol::Pad(Some(Arm::Up))),
    (0xE07A, Symbol::Pad(Some(Arm::Down))),
    (0xE07B, Symbol::Pad(Some(Arm::Left))),
    (0xE07C, Symbol::Pad(Some(Arm::Right))),
];

#[derive(Clone, Copy)]
enum Symbol {
    /// a face button: its letter cut out of a disc.
    Round(u8),
    /// a shoulder button: its letter cut out of a rounded bar.
    Shoulder(u8),
    /// the +Control Pad, with the arm pressed drawn solid and the rest light.
    Pad(Option<Arm>),
    /// the HOME button: a house.
    Home,
}

#[derive(Clone, Copy, PartialEq)]
enum Arm {
    Up,
    Down,
    Left,
    Right,
}

/// the square every symbol is drawn in, in cell pixels: from about the top
/// of a capital to the baseline, in both faces.
const SYMBOL_LEFT: f32 = 1.5;
const SYMBOL_TOP: f32 = 2.0;
const SYMBOL_SIZE: f32 = 19.0;
/// how big a cut-out letter's bitmap pixels are, and how strong the arms of
/// the +Control Pad that are not pressed are drawn.
const LETTER_SCALE: f32 = 1.6;
const PAD_REST: f32 = 0.35;
/// samples a pixel is split into a side, for smooth edges.
const SUBSAMPLES: usize = 4;

/// adds the console's symbols to a face's glyphs, kept in order of their
/// characters as the maps need, each moving the pen on as far as advance.
fn add_symbols(glyphs: &mut Vec<Glyph>, advance: u8) {
    glyphs.extend(SYMBOLS.iter().map(|&(code, symbol)| symbol_glyph(code, symbol, advance)));
    glyphs.sort_unstable_by_key(|glyph| glyph.code);
}

fn symbol_glyph(code: u16, symbol: Symbol, advance: u8) -> Glyph {
    let (width, height) = (CELL_WIDTH as usize, CELL_HEIGHT as usize);
    let mut alpha = vec![0u8; width * height].into_boxed_slice();
    for y in 0..height {
        for x in 0..width {
            let mut sum = 0.0;
            for sy in 0..SUBSAMPLES {
                for sx in 0..SUBSAMPLES {
                    // the point, in units of the symbol's square
                    let u = (x as f32 + (sx as f32 + 0.5) / SUBSAMPLES as f32 - SYMBOL_LEFT) / SYMBOL_SIZE;
                    let v = (y as f32 + (sy as f32 + 0.5) / SUBSAMPLES as f32 - SYMBOL_TOP) / SYMBOL_SIZE;
                    sum += symbol_coverage(symbol, u, v);
                }
            }
            alpha[y * width + x] = (sum / (SUBSAMPLES * SUBSAMPLES) as f32 * 15.0).round() as u8;
        }
    }
    let drawn = (SYMBOL_LEFT + SYMBOL_SIZE).ceil() as u8;
    Glyph { code, alpha, left: 0, width: drawn, advance: advance.max(drawn) }
}

/// how strongly a symbol covers the point (u, v) of its square, 0 to 1.
fn symbol_coverage(symbol: Symbol, u: f32, v: f32) -> f32 {
    let (x, y) = (u - 0.5, v - 0.5);
    let inside = |hit: bool| if hit { 1.0 } else { 0.0 };
    match symbol {
        Symbol::Round(letter) => inside(x * x + y * y <= 0.25 && !letter_covers(letter, x, y)),
        Symbol::Shoulder(letter) => inside(in_rounded_box(x, y, 0.5, 0.36, 0.18) && !letter_covers(letter, x, y)),
        Symbol::Pad(pressed) => {
            let arm = if y.abs() <= x.abs() { if x < 0.0 { Arm::Left } else { Arm::Right } } else if y < 0.0 { Arm::Up } else { Arm::Down };
            let on_pad = in_rounded_box(x, y, 0.5, 0.17, 0.05) || in_rounded_box(x, y, 0.17, 0.5, 0.05);
            match (on_pad, pressed) {
                (false, _) => 0.0,
                (true, Some(pressed)) if pressed != arm => PAD_REST,
                (true, _) => 1.0,
            }
        }
        Symbol::Home => {
            // a roof over a body with a door cut out
            let roof = y >= -0.46 && y <= -0.04 && x.abs() <= (y + 0.46) * 1.15;
            let body = x.abs() <= 0.33 && (-0.04..=0.42).contains(&y);
            let door = x.abs() <= 0.08 && y >= 0.16;
            inside((roof || body) && !door)
        }
    }
}

/// whether a point, from the centre of a box of half-width w and half-height
/// h whose corners are rounded by r, is inside it.
fn in_rounded_box(x: f32, y: f32, w: f32, h: f32, r: f32) -> bool {
    let (dx, dy) = ((x.abs() - (w - r)).max(0.0), (y.abs() - (h - r)).max(0.0));
    x.abs() <= w && y.abs() <= h && dx * dx + dy * dy <= r * r
}

/// whether the bitmap font's letter, centred on the symbol, covers the point
/// at (x, y) from the symbol's centre.
fn letter_covers(letter: u8, x: f32, y: f32) -> bool {
    use crate::services::glyphs::GLYPHS;

    let rows = &GLYPHS[usize::from(letter - b' ')];
    let lit = |column: usize, row: usize| rows[row] >> (7 - column) & 1 != 0;
    let columns: Vec<usize> = (0..8).filter(|&column| (0..8).any(|row| lit(column, row))).collect();
    let lines: Vec<usize> = (0..8).filter(|&row| (0..8).any(|column| lit(column, row))).collect();
    let (Some(&first_column), Some(&last_column), Some(&first_row), Some(&last_row)) =
        (columns.first(), columns.last(), lines.first(), lines.last())
    else {
        return false;
    };
    // the letter's pixels are LETTER_SCALE cell pixels, a symbol's square
    // SYMBOL_SIZE of them
    let pixel = LETTER_SCALE / SYMBOL_SIZE;
    let column = x / pixel + (first_column + last_column + 1) as f32 / 2.0;
    let row = y / pixel + (first_row + last_row + 1) as f32 / 2.0;
    (0.0..8.0).contains(&column) && (0.0..8.0).contains(&row) && lit(column as usize, row as usize)
}

/// the chars the console's font has, near enough
/// JIS X 0208's, w/ the NEC row of circled numbers, the Latin alphabets of European titles, and full and half width forms
fn characters() -> Vec<char> {
    let mut characters: Vec<char> = include_str!("jis0208.txt").chars().filter(|&c| c != '\n').collect();
    let ranges = [
        0x20..=0x7E,
        0xA0..=0x17F,
        0x2010..=0x2027,
        0x2030..=0x203B,
        0x20AC..=0x20AC,
        0x2122..=0x2122,
        0x2190..=0x2199,
        0x2460..=0x2473,
        0x3000..=0x30FF,
        0xFF01..=0xFF9F,
        0xFFE0..=0xFFE6,
    ];
    characters.extend(ranges.into_iter().flatten().filter_map(char::from_u32));
    characters.sort_unstable();
    characters.dedup();
    characters
}

/// thickens a cell's strokes: each pixel takes up the strongest of its four
/// neighbours, scaled by EMBOLDEN_STRENGTH, on top of its own coverage.
fn embolden(alpha: &mut [u8], width: usize) {
    let source = alpha.to_vec();
    let height = source.len() / width;
    for y in 0..height {
        for x in 0..width {
            let at = |dx: isize, dy: isize| -> u8 {
                let (nx, ny) = (x as isize + dx, y as isize + dy);
                if nx < 0 || ny < 0 || nx >= width as isize || ny >= height as isize { 0 } else { source[ny as usize * width + nx as usize] }
            };
            let neighbour = at(-1, 0).max(at(1, 0)).max(at(0, -1)).max(at(0, 1));
            let own = source[y * width + x];
            alpha[y * width + x] = (own as f32 + neighbour as f32 * EMBOLDEN_STRENGTH).round().min(15.0) as u8;
        }
    }
}

/// the host's Japanese font made into glyphs the first time a title asks for the shared font, none when the host has no such font
fn host_face() -> Option<&'static Face> {
    static FACE: std::sync::OnceLock<Option<Face>> = std::sync::OnceLock::new();
    FACE.get_or_init(|| {
        let (path, data) = host_font()?;
        let face = rasterize(&data)?;
        log::info!("the shared font's stand-in draws {} characters from {}", face.glyphs.len(), path.display());
        Some(face)
    })
    .as_ref()
}

/// glyphs for the chars a font has, at EM pixels an em
fn rasterize(data: &[u8]) -> Option<Face> {
    use ab_glyph::{point, Font, FontRef, PxScale};
    use rayon::prelude::*;

    let font = FontRef::try_from_slice_and_index(data, 0).ok()?;
    let per_unit = EM / font.units_per_em()?;
    let scale = PxScale::from(font.height_unscaled() * per_unit);
    let (width, height) = (CELL_WIDTH as usize, CELL_HEIGHT as usize);
    let mut glyphs: Vec<Glyph> = characters()
        .par_iter()
        .filter_map(|&character| {
            let id = font.glyph_id(character);
            // the glyph a font has for what it lacks
            if id.0 == 0 {
                return None;
            }
            let advance = (font.h_advance_unscaled(id) * per_unit).round().clamp(0.0, 255.0) as u8;
            let mut alpha = vec![0u8; width * height].into_boxed_slice();
            let bold = character as u16 >= EMBOLDEN_FROM;
            // a bold glyph is drawn a column in, so its strokes can grow to the left as well
            let pad = usize::from(bold);
            let (mut left, mut drawn) = (0, 0);
            if let Some(outline) = font.outline_glyph(id.with_scale_and_position(scale, point(0.0, HOST_BASELINE as f32))) {
                let bounds = outline.px_bounds();
                left = bounds.min.x.clamp(-128.0, 127.0) as i8;
                drawn = (bounds.max.x - bounds.min.x).clamp(0.0, CELL_WIDTH as f32) as u8;
                outline.draw(|x, y, coverage| {
                    let (x, y) = (x as usize + pad, bounds.min.y as i32 + y as i32);
                    if x < width && (0..height as i32).contains(&y) {
                        let pixel = &mut alpha[y as usize * width + x];
                        *pixel = (*pixel).max((coverage * 15.0).round().clamp(0.0, 15.0) as u8);
                    }
                });
            }
            if bold {
                embolden(&mut alpha, width);
                left -= pad as i8;
                drawn = (drawn + 2 * pad as u8).min(CELL_WIDTH);
            }
            Some(Glyph { code: character as u16, alpha, left, width: drawn, advance })
        })
        .collect();
    // a font w/ no Japanese at all is no better than the bitmap one
    if !glyphs.iter().any(|glyph| glyph.code == 0x3042) {
        return None;
    }
    let advance = (font.h_advance_unscaled(font.glyph_id('\u{3042}')) * per_unit).round().clamp(0.0, 255.0) as u8;
    add_symbols(&mut glyphs, advance);
    Some(Face { glyphs, baseline: HOST_BASELINE, advance })
}

/// the first Japanese font the host has, and where it is
fn host_font() -> Option<(std::path::PathBuf, Vec<u8>)> {
    font_candidates().into_iter().find_map(|path| Some((path.clone(), std::fs::read(&path).ok()?)))
}

/// where Windows keeps its Japanese fonts
#[cfg(windows)]
fn font_candidates() -> Vec<std::path::PathBuf> {
    let folder = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts");
    ["YuGothM.ttc", "meiryo.ttc", "msgothic.ttc"].iter().map(|name| folder.join(name)).collect()
}

/// where macOS keeps its Japanese fonts
#[cfg(target_os = "macos")]
fn font_candidates() -> Vec<std::path::PathBuf> {
    ["/System/Library/Fonts/ヒラギノ角ゴシック W4.ttc", "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc"]
        .iter()
        .map(std::path::PathBuf::from)
        .collect()
}

/// where Android keeps its fonts, Noto's CJK ones first (their first face is the Japanese one)
/// w/o any of them the stand-in falls back to the bitmap font, which is blocky beside the console's own
#[cfg(target_os = "android")]
fn font_candidates() -> Vec<std::path::PathBuf> {
    [
        "NotoSansCJK-Regular.ttc",
        "NotoSansCJK-Medium.ttc",
        "NotoSansCJKjp-Regular.otf",
        "NotoSansJP-Regular.otf",
        "DroidSansJapanese.ttf",
    ]
    .iter()
    .map(|name| std::path::Path::new("/system/fonts").join(name))
    .collect()
}

/// where Linux distros put Noto's Japanese fonts, the medium weight closest to the console's, or else whatever fontconfig picks
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
fn font_candidates() -> Vec<std::path::PathBuf> {
    let folders = ["/usr/share/fonts/noto-cjk", "/usr/share/fonts/opentype/noto", "/usr/share/fonts/google-noto-cjk", "/usr/share/fonts/noto"];
    let mut paths: Vec<std::path::PathBuf> = ["NotoSansCJK-Medium.ttc", "NotoSansCJK-Regular.ttc", "NotoSansCJK-Bold.ttc"]
        .iter()
        .flat_map(|name| folders.iter().map(move |folder| std::path::Path::new(folder).join(name)))
        .collect();
    if !paths.iter().any(|path| path.exists()) {
        let matched = std::process::Command::new("fc-match").args(["--format=%{file}", ":lang=ja"]).output();
        if let Some(output) = matched.ok().filter(|output| output.status.success()) {
            paths.push(String::from_utf8_lossy(&output.stdout).into_owned().into());
        }
    }
    paths
}

/// moves a font block's internal ptrs to the addr the guest just mapped it at,
/// from wherever it was laid out for b4 (a dump's console or an earlier mapping)
pub fn relocate(memory: &mut crate::memory::Memory, block: u32, paddr: u32) {
    use zakuro_cpu::Bus;

    let header = block + FONT_OFFSET;
    let mut magic = [0u8; 4];
    memory.read_bytes(header, &mut magic);
    if &magic != b"CFNU" && &magic != b"CFNT" {
        return;
    }

    let header_size = memory.read16(header + 6) as u32;
    let sections = memory.read32(header + 16);
    let (mut finf, mut tglp) = (None, None);
    let mut at = header + header_size;
    for _ in 0..sections.min(16) {
        let mut magic = [0u8; 4];
        memory.read_bytes(at, &mut magic);
        let size = memory.read32(at + 4);
        match &magic {
            b"FINF" => finf = finf.or(Some(at)),
            b"TGLP" => tglp = tglp.or(Some(at)),
            _ => {}
        }
        if size == 0 || (finf.is_some() && tglp.is_some()) {
            break;
        }
        at += size;
    }
    let (Some(finf), Some(tglp)) = (finf, tglp) else { return };

    // FINF's pointer to TGLP tells where the block was laid out for
    let laid_out = memory.read32(finf + 16).wrapping_sub(tglp - block + SECTION_BODY);
    let delta = block.wrapping_sub(laid_out);
    if delta == 0 {
        return;
    }
    // the block is mapped read only, so the edits go to the physical pages behind it, not thru the guest's view of them
    let moved = |memory: &mut crate::memory::Memory, at: u32| -> u32 {
        let pointer = memory.read32(at);
        let moved = pointer.wrapping_add(delta);
        memory.write_physical(paddr + (at - block), &moved.to_le_bytes());
        moved
    };
    // FINF's three, the sheet's, then the widths and maps chained on, each
    // pointing at the body of the next past its magic and size
    for field in [16, 20, 24] {
        moved(memory, finf + field);
    }
    moved(memory, tglp + 28);
    for (first, link) in [(finf + 20, 4), (finf + 24, 8)] {
        let mut body = memory.read32(first);
        for _ in 0..256 {
            if memory.read32(body + link) == 0 {
                break;
            }
            body = moved(memory, body + link);
        }
    }

    log::debug!("relocated the shared font for its mapping at 0x{block:08X}");
}

/// index of a texel in a PICA tiled image, 8x8 tiles in raster order and a Z order curve inside each tile
fn morton_index(x: u32, y: u32, width: u32) -> u32 {
    let (tile_x, tile_y) = (x / 8, y / 8);
    let (px, py) = (x % 8, y % 8);
    let mut inside = 0;
    for bit in 0..3 {
        inside |= ((px >> bit) & 1) << (2 * bit);
        inside |= ((py >> bit) & 1) << (2 * bit + 1);
    }
    (tile_y * (width / 8) + tile_x) * 64 + inside
}

fn write_magic(out: &mut [u8], at: u32, magic: &[u8; 4]) {
    out[at as usize..at as usize + 4].copy_from_slice(magic);
}

fn put32(out: &mut [u8], at: u32, value: u32) {
    out[at as usize..at as usize + 4].copy_from_slice(&value.to_le_bytes());
}

fn put16(out: &mut [u8], at: u32, value: u16) {
    out[at as usize..at as usize + 2].copy_from_slice(&value.to_le_bytes());
}

fn align_up(value: u32, align: u32) -> u32 {
    value.div_ceil(align) * align
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read16(data: &[u8], at: u32) -> u16 {
        u16::from_le_bytes(data[at as usize..at as usize + 2].try_into().unwrap())
    }

    fn read32(data: &[u8], at: u32) -> u32 {
        u32::from_le_bytes(data[at as usize..at as usize + 4].try_into().unwrap())
    }

    const BASE: u32 = 0x1800_0000;
    const FINF: u32 = FONT_OFFSET + 0x14;

    /// the glyph a char has, the way a title's font library finds it
    /// down the maps from FINF's first, a direct one counting from its first glyph, a scanned one searched
    fn glyph_of(font: &[u8], code: u16) -> Option<u16> {
        let mut body = read32(font, FINF + 24);
        while body != 0 {
            let at = body - BASE - SECTION_BODY;
            let (begin, end, method) = (read16(font, at + 8), read16(font, at + 10), read16(font, at + 12));
            if (begin..=end).contains(&code) {
                match method {
                    0 => return Some(read16(font, at + 20) + (code - begin)),
                    2 => {
                        let count = read16(font, at + 20) as u32;
                        let pairs: Vec<(u16, u16)> = (0..count).map(|n| (read16(font, at + 22 + n * 4), read16(font, at + 24 + n * 4))).collect();
                        if let Ok(found) = pairs.binary_search_by_key(&code, |pair| pair.0) {
                            return Some(pairs[found].1);
                        }
                    }
                    _ => panic!("map method {method}"),
                }
            }
            body = read32(font, at + 16);
        }
        None
    }

    /// a one pixel stroke gains about EMBOLDEN_STRENGTH of a pixel on each side, a solid area and
    /// an empty cell stay as they are, and nothing goes past the 4-bit maximum.
    #[test]
    fn embolden_thickens_strokes_only() {
        let width = 5;
        let mut stroke = vec![0u8; width * 3];
        for row in 0..3 {
            stroke[row * width + 2] = 15;
        }
        embolden(&mut stroke, width);
        let middle = &stroke[width..2 * width];
        assert_eq!(middle, [0, 8, 15, 8, 0], "the stroke's neighbours take half a pixel");

        let mut solid = vec![15u8; width * 3];
        embolden(&mut solid, width);
        assert!(solid.iter().all(|&alpha| alpha == 15));
        let mut empty = vec![0u8; width * 3];
        embolden(&mut empty, width);
        assert!(empty.iter().all(|&alpha| alpha == 0));
    }

    /// with a host font, a kanji has ink and its image takes in the column the strokes grew
    /// into at its left, which a title draws from the glyph's left and width.
    #[test]
    fn the_host_font_gives_bold_kanji_room_to_grow() {
        let Some(face) = host_face() else {
            eprintln!("no font for Japanese on this host");
            return;
        };
        let kanji = face.glyphs.iter().find(|glyph| glyph.code == '語' as u16).unwrap();
        let ink: u32 = kanji.alpha.iter().map(|&alpha| u32::from(alpha)).sum();
        assert!(ink > 1500, "語 has {ink} ink");
        let width = CELL_WIDTH as usize;
        let first_column = (0..width).find(|&column| (0..CELL_HEIGHT as usize).any(|row| kanji.alpha[row * width + column] != 0)).unwrap();
        // the image starts at column 1 plus the growth; the glyph's left is where column 0 falls
        assert!(first_column <= 1, "the strokes start in column {first_column}");
        assert!(i32::from(kanji.left) <= 0 && kanji.width >= 18, "left {}, width {}", kanji.left, kanji.width);
    }

    /// the 4 bit alpha of a pixel of a glyph's cell
    fn pixel(font: &[u8], glyph: u16, x: u16, y: u16) -> u8 {
        let tglp = read32(font, FINF + 16) - BASE - SECTION_BODY;
        let sheet_size = read32(font, tglp + 12);
        let sheet_at = read32(font, tglp + 28) - BASE;
        let per_sheet = (COLUMNS * ROWS) as u32;
        let (sheet, cell) = (glyph as u32 / per_sheet, glyph % per_sheet as u16);
        let texel = morton_index(((cell % COLUMNS) * CELL_STRIDE_X + 1 + x) as u32, ((cell / COLUMNS) * CELL_STRIDE_Y + 1 + y) as u32, SHEET_WIDTH as u32);
        let byte = font[(sheet_at + sheet * sheet_size + texel / 2) as usize];
        if texel.is_multiple_of(2) { byte & 0xF } else { byte >> 4 }
    }

    /// the font file the console's archive holds for a block laid out at 0: the block without its
    /// status words, as CFNT, its pointers file offsets.
    fn font_file_of(block: &[u8]) -> Vec<u8> {
        let mut file = block[FONT_OFFSET as usize..].to_vec();
        file[..4].copy_from_slice(BCFNT_MAGIC);
        let sections = read32(&file, 16);
        let mut at = read16(&file, 6) as u32;
        for _ in 0..sections {
            let fields: &[u32] = match &file[at as usize..at as usize + 4] {
                b"FINF" => &[16, 20, 24],
                b"TGLP" => &[28],
                b"CWDH" => &[12],
                b"CMAP" => &[16],
                _ => &[],
            };
            for &field in fields {
                let pointer = read32(&file, at + field);
                if pointer != 0 {
                    put32(&mut file, at + field, pointer - FONT_OFFSET);
                }
            }
            at += read32(&file, at + 4);
        }
        file
    }

    /// a font file, in each way a player's files hold it, becomes the block a title is handed, the
    /// one this stand-in is written as: so the maps, widths and sheets a title walks are the
    /// font's own.
    #[test]
    fn a_font_file_becomes_the_block_a_title_reads() {
        let mut codes: Vec<u16> = (0x20..=0x7E).collect();
        codes.extend(0x3041..=0x3096);
        codes.extend([0x4E00, 0x6F22, 0x9F8D]);
        let block = write(0, &face_of(&codes));
        let file = font_file_of(&block);
        assert!(file.len() < block.len() && &file[..4] == b"CFNT");

        assert_eq!(block_from_file(&file).unwrap().as_deref(), Some(&block[..]), "the bare font");
        let packed = crate::services::system_archives::lz11_store(&file);
        assert_eq!(block_from_file(&packed).unwrap().as_deref(), Some(&block[..]), "the packed font");
        let archive = zakuro_fs::testing::ncch(0x0004_009B_0001_4002, None, &[("cbf_std.bcfnt.lz", &packed)]);
        assert_eq!(block_from_file(&archive).unwrap().as_deref(), Some(&block[..]), "the archive");
        assert_eq!(block_from_file(&block).unwrap().as_deref(), Some(&block[..]), "a block as it is");
    }

    /// what is not the standard font is left alone or refused with its reason, never made into one.
    #[test]
    fn what_is_no_font_is_not_taken_for_one() {
        let other = zakuro_fs::testing::ncch(0x0004_009B_0001_0202, None, &[("CFL_Res.dat", b"mii")]);
        assert_eq!(block_from_file(&other).unwrap(), None, "an archive without the font");
        assert_eq!(block_from_file(b"some other file").unwrap(), None);
        let mut cut = font_file_of(&write(0, &bitmap_face()));
        cut.truncate(0x30);
        assert!(block_from_file(&cut).is_err(), "a font cut short");
        let mut no_sections = font_file_of(&write(0, &bitmap_face()));
        no_sections[16..20].copy_from_slice(&0u32.to_le_bytes());
        assert!(block_from_file(&no_sections).unwrap_err().contains("FINF"));
        let mut too_many = font_file_of(&write(0, &bitmap_face()));
        too_many[16..20].copy_from_slice(&(MAX_SECTIONS + 1).to_le_bytes());
        assert!(block_from_file(&too_many).unwrap_err().contains("257 sections"));
        // FINF comes first, its pointers 16 bytes in
        let mut outside = font_file_of(&write(0, &bitmap_face()));
        let finf = u16::from_le_bytes([outside[6], outside[7]]) as usize;
        outside[finf + 16..finf + 20].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
        assert!(block_from_file(&outside).unwrap_err().contains("outside"));
        let mut dump = vec![0u8; 0x200];
        dump[0] = 0x11;
        dump[0x100..0x104].copy_from_slice(b"NCSD");
        assert_eq!(block_from_file(&dump).unwrap(), None, "a game dump whose signature starts as LZ11 does");
    }

    /// a face of the given chars, each w/ one pixel lit where its char says, and its code for a width
    fn face_of(codes: &[u16]) -> Face {
        let glyphs = codes
            .iter()
            .map(|&code| {
                let mut alpha = vec![0u8; CELL_WIDTH as usize * CELL_HEIGHT as usize].into_boxed_slice();
                alpha[(code as usize % CELL_HEIGHT as usize) * CELL_WIDTH as usize + code as usize % CELL_WIDTH as usize] = 9;
                Glyph { code, alpha, left: -1, width: 20, advance: (code % 23) as u8 }
            })
            .collect();
        Face { glyphs, baseline: 20, advance: 22 }
    }

    /// walks the block like a title's font loader does, check the status, find the header,
    /// then follow each section offset and confirm it lands on that section's magic
    #[test]
    fn the_block_parses_as_a_font() {
        let font = write(BASE, &bitmap_face());

        assert_eq!(read32(&font, 0), 2, "the status word should say loaded");
        assert_eq!(&font[0x80..0x84], b"CFNU");
        // FINF, TGLP, CWDH, and two CMAPs: ASCII in a run, the symbols listed
        assert_eq!(read32(&font, FONT_OFFSET + 16), 5, "five sections");
        assert_eq!(
            read32(&font, FONT_OFFSET + 12) as usize,
            font.len() - FONT_OFFSET as usize,
            "the recorded size should match the block"
        );

        // FINF follows the header and its three offsets are absolute
        assert_eq!(&font[FINF as usize..FINF as usize + 4], b"FINF");
        for (offset_at, magic) in [(16, b"TGLP"), (20, b"CWDH"), (24, b"CMAP")] {
            let pointer = read32(&font, FINF + offset_at);
            // the offset points past the magic and size, so step back
            let at = (pointer - BASE - SECTION_BODY) as usize;
            assert_eq!(
                &font[at..at + 4],
                magic,
                "offset at +{offset_at} should reach {}",
                std::str::from_utf8(magic).unwrap()
            );
        }
        assert_eq!(glyph_of(&font, u16::from(b'A')), Some(0x41 - 0x20));
        assert_eq!(glyph_of(&font, 0x3042), None);
    }

    /// the sheets are where the GPU can be pointed at, an addr it takes in 8 byte steps
    /// one 4 bytes off had it read every glyph shifted
    #[test]
    fn the_glyph_sheets_are_aligned() {
        let font = write(BASE, &face_of(&(0x20..0x400).collect::<Vec<u16>>()));
        let tglp = read32(&font, FINF + 16) - BASE - SECTION_BODY;
        assert_eq!(read32(&font, tglp + 28) % SHEET_ALIGN, 0);
        assert_eq!(read32(&font, tglp + 12) % SHEET_ALIGN, 0, "and each sheet after the first");
    }

    /// the sheets have to be fully inside the block, or a title reading a glyph walks off the end of the mapping
    #[test]
    fn the_glyph_sheets_are_within_the_block() {
        for face in [bitmap_face(), face_of(&(0x20..0x1000).collect::<Vec<u16>>())] {
            let font = write(BASE, &face);
            let tglp = read32(&font, FINF + 16) - BASE - SECTION_BODY;
            let sheets = read16(&font, tglp + 16) as u32;
            let end = read32(&font, tglp + 28) - BASE + sheets * read32(&font, tglp + 12);
            assert!(end <= read32(&font, FINF + 20) - BASE - SECTION_BODY, "the sheets run into the widths");
            assert!(sheets as usize * (COLUMNS * ROWS) as usize >= face.glyphs.len());
        }
    }

    /// every char finds its own glyph, in runs of chars in a row and scattered ones alike,
    /// the glyph's pixel and widths where it put them, and a char the font lacks finds none
    #[test]
    fn every_character_finds_its_glyph() {
        let mut codes: Vec<u16> = (0x20..=0x7E).collect();
        codes.extend([0xA9, 0xE9, 0x2026]);
        codes.extend(0x3041..=0x3096);
        codes.extend([0x4E00, 0x4E03, 0x4E07, 0x4E09, 0x4E0A, 0x6F22, 0x9F8D, 0xFF1F]);
        let face = face_of(&codes);
        let font = write(BASE, &face);
        assert!(read32(&font, FONT_OFFSET + 16) > 4, "runs and a list of the rest");
        let cwdh = read32(&font, FINF + 20) - BASE - SECTION_BODY + 0x10;
        for (index, &code) in codes.iter().enumerate() {
            assert_eq!(glyph_of(&font, code), Some(index as u16), "character {code:04X}");
            let (x, y) = (code % CELL_WIDTH as u16, code % CELL_HEIGHT as u16);
            assert_eq!(pixel(&font, index as u16, x, y), 9, "character {code:04X}'s pixel");
            let widths = &font[(cwdh + index as u32 * 3) as usize..][..3];
            assert_eq!(widths, [0xFF, 20, (code % 23) as u8], "character {code:04X}'s widths");
        }
        for missing in [0x1F, 0x7F, 0x3040, 0x4E01, 0xFFFF] {
            assert_eq!(glyph_of(&font, missing), None, "character {missing:04X}");
        }
    }

    /// w/ a Japanese font on the host, kana, kanji and the alphabet all have glyphs w/ something drawn,
    /// and the block stays as small as the console's
    #[test]
    fn the_host_font_draws_japanese() {
        let Some(face) = host_face() else {
            eprintln!("no font for Japanese on this host");
            return;
        };
        let font = write(BASE, face);
        assert!(font.len() as u32 <= BLOCK_LIMIT, "0x{:X} bytes", font.len());
        for character in ['あ', 'ア', '漢', '字', 'A', 'z', 'é', '！', '・'] {
            let glyph = glyph_of(&font, character as u16).unwrap_or_else(|| panic!("no glyph for {character}"));
            let lit = (0..CELL_HEIGHT as u16).flat_map(|y| (0..CELL_WIDTH as u16).map(move |x| (x, y))).filter(|&(x, y)| pixel(&font, glyph, x, y) != 0).count();
            assert!(lit > 4, "{character} has {lit} pixels drawn");
        }
        assert!(glyph_of(&font, ' ' as u16).is_some());
    }

    /// the console's button symbols find glyphs of their own with something
    /// drawn, in the bitmap face and the host's alike, not the '?' a title
    /// draws for what the font lacks, and no two symbols look the same.
    #[test]
    fn the_button_symbols_have_glyphs() {
        let host = host_face();
        if host.is_none() {
            eprintln!("no font for Japanese on this host, only the bitmap face checked");
        }
        let bitmap = bitmap_face();
        for face in std::iter::once(&bitmap).chain(host) {
            let font = write(BASE, face);
            let image = |glyph: u16| -> Vec<u8> { (0..CELL_HEIGHT as u16).flat_map(|y| (0..CELL_WIDTH as u16).map(move |x| (x, y))).map(|(x, y)| pixel(&font, glyph, x, y)).collect() };
            let unknown = image(glyph_of(&font, u16::from(b'?')).unwrap());
            let mut seen: Vec<(u16, Vec<u8>)> = Vec::new();
            for (code, _) in SYMBOLS {
                let glyph = glyph_of(&font, code).unwrap_or_else(|| panic!("no glyph for {code:04X}"));
                let drawn = image(glyph);
                let lit = drawn.iter().filter(|&&alpha| alpha != 0).count();
                assert!(lit > 60, "{code:04X} has {lit} pixels drawn");
                assert_ne!(drawn, unknown, "{code:04X} looks like '?'");
                // the Wii Remote's A button is drawn as the 3DS's
                if let Some((other, _)) = seen.iter().find(|(other, image)| *image == drawn && !matches!((*other, code), (0xE000, 0xE042))) {
                    panic!("{code:04X} looks like {other:04X}");
                }
                seen.push((code, drawn));
            }
        }
    }
}
