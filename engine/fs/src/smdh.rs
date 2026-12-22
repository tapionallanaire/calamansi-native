//! SMDH, a title's icon file (the ExeFS "icon"): its names and its large icon, as the HOME Menu shows
//! them. The desktop library and the Android app's game picker both read it from here.

/// the large icon's width and height, in pixels.
pub const ICON_SIZE: usize = 48;

/// what a title's icon file (the ExeFS "icon") says about it.
pub struct Smdh {
    /// the long title (the full name, "The Legend of Zelda: A Link Between Worlds"), else the short one.
    pub name: String,
    pub publisher: String,
    /// the console regions it runs on, one bit each (REGION_USA and the others here).
    pub regions: u32,
    /// RGBA, ICON_SIZE square.
    pub icon: Vec<u8>,
}

pub const REGION_JAPAN: u32 = 1;
pub const REGION_USA: u32 = 1 << 1;
pub const REGION_EUROPE: u32 = 1 << 2;

impl Smdh {
    /// where the titles start, 16 of them, one per language.
    const TITLES: usize = 0x08;
    const TITLE_SIZE: usize = 0x200;
    /// English, which comes second.
    const ENGLISH: usize = 1;
    /// the region lockout, in the application settings after the titles.
    const REGIONS: usize = 0x2018;
    /// the 48 pixel icon, RGB565 in 8 by 8 tiles.
    const LARGE_ICON: usize = 0x24C0;

    pub fn parse(data: &[u8]) -> Option<Smdh> {
        if data.get(..4)? != b"SMDH" || data.len() < Self::LARGE_ICON + ICON_SIZE * ICON_SIZE * 2 {
            return None;
        }
        // English, or the first language that has a name. The short title can be a series name alone ("The
        // Legend of Zelda"), so the long one names the game.
        let title = |language: usize| {
            let at = Self::TITLES + language * Self::TITLE_SIZE;
            let text = |offset: usize, size: usize| utf16(&data[at + offset..at + offset + size]);
            let (short, long) = (text(0, 0x80), text(0x80, 0x100));
            (if long.is_empty() { short } else { long }, text(0x180, 0x80))
        };
        let (name, publisher) = std::iter::once(Self::ENGLISH)
            .chain(0..16)
            .map(title)
            .find(|(name, _)| !name.is_empty())
            .unwrap_or_default();
        let regions = u32::from_le_bytes(data[Self::REGIONS..Self::REGIONS + 4].try_into().ok()?);
        Some(Smdh { name, publisher, regions, icon: decode_icon(&data[Self::LARGE_ICON..]) })
    }
}

/// UTF-16 up to the first zero, with line breaks as spaces.
fn utf16(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|&unit| unit != 0)
        .collect();
    String::from_utf16_lossy(&units).replace('\n', " ").trim().to_owned()
}

/// the icon as RGBA, from RGB565 in 8 by 8 tiles whose pixels go in Z order.
fn decode_icon(data: &[u8]) -> Vec<u8> {
    let mut rgba = vec![0u8; ICON_SIZE * ICON_SIZE * 4];
    let tiles = ICON_SIZE / 8;
    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let tile = (y / 8) * tiles + x / 8;
            let (tx, ty) = (x % 8, y % 8);
            let within = (tx & 1) | ((ty & 1) << 1) | ((tx & 2) << 1) | ((ty & 2) << 2) | ((tx & 4) << 2) | ((ty & 4) << 3);
            let at = (tile * 64 + within) * 2;
            let value = u16::from_le_bytes([data[at], data[at + 1]]);
            let scale = |bits: u16, max: u16| (bits as u32 * 255 / max as u32) as u8;
            let out = (y * ICON_SIZE + x) * 4;
            rgba[out..out + 4].copy_from_slice(&[
                scale(value >> 11, 31),
                scale((value >> 5) & 63, 63),
                scale(value & 31, 31),
                255,
            ]);
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_read_in_english_first() {
        let mut data = vec![0u8; 0x36C0];
        data[..4].copy_from_slice(b"SMDH");
        let put = |data: &mut Vec<u8>, at: usize, text: &str| {
            for (i, unit) in text.encode_utf16().enumerate() {
                data[at + i * 2..at + i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
            }
        };
        // Japanese first, then English
        put(&mut data, 0x08, "ポケモン");
        put(&mut data, 0x208, "Pokémon\nAlpha Sapphire");
        put(&mut data, 0x208 + 0x180, "Nintendo");
        data[0x2018] = REGION_USA as u8;
        let smdh = Smdh::parse(&data).unwrap();
        assert_eq!(smdh.name, "Pokémon Alpha Sapphire");
        assert_eq!(smdh.publisher, "Nintendo");
        assert_eq!(smdh.regions, REGION_USA);
    }

    #[test]
    fn the_long_title_names_the_game() {
        let mut data = vec![0u8; 0x36C0];
        data[..4].copy_from_slice(b"SMDH");
        let put = |data: &mut Vec<u8>, at: usize, text: &str| {
            for (i, unit) in text.encode_utf16().enumerate() {
                data[at + i * 2..at + i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
            }
        };
        put(&mut data, 0x208, "The Legend of Zelda");
        put(&mut data, 0x208 + 0x80, "The Legend of Zelda:\nA Link Between Worlds");
        assert_eq!(Smdh::parse(&data).unwrap().name, "The Legend of Zelda: A Link Between Worlds");
    }

    #[test]
    fn icon_pixels_come_out_of_their_tiles() {
        let mut data = vec![0u8; ICON_SIZE * ICON_SIZE * 2];
        // the second pixel of the first tile is (1, 0), the third (0, 1)
        data[2..4].copy_from_slice(&0xF800u16.to_le_bytes());
        data[4..6].copy_from_slice(&0x001Fu16.to_le_bytes());
        // the first pixel of the second tile is (8, 0)
        data[128..130].copy_from_slice(&0x07E0u16.to_le_bytes());
        let rgba = decode_icon(&data);
        let pixel = |x: usize, y: usize| &rgba[(y * ICON_SIZE + x) * 4..(y * ICON_SIZE + x) * 4 + 4];
        assert_eq!(pixel(1, 0), [255, 0, 0, 255]);
        assert_eq!(pixel(0, 1), [0, 0, 255, 255]);
        assert_eq!(pixel(8, 0), [0, 255, 0, 255]);
    }
}
