//! What Fire Emblem Awakening's extras need besides the overrides in
//! `titles/00040000000A0500/overrides`: the feet mod's models and Naga's Tear's files, built from
//! the player's own copy of the game (nothing of the game is shipped), and the address of
//! everything the overrides name in the European release. From 3comp's exalt-mods; see NOTICE.md.

pub mod feet;
pub mod lz;
pub mod naga;

/// Fire Emblem Awakening, USA and EUR
pub const USA: u64 = 0x0004_0000_000A_0500;
pub const EUR: u64 = 0x0004_0000_0009_F100;

/// The release `titles/` keeps the overrides of, whose addresses they are written at.
pub const OVERRIDES_TITLE: u64 = USA;

/// Every USA address the overrides and Recall Fate (ctr-runtime's recall.rs) use, with its EUR
/// address: `<USA> <EUR> <how>` per line, matched between both executables.
const EUR_ADDRESSES: &str = include_str!("awakening_eur.txt");

/// Whether a title is a release of Awakening the extras are made for.
pub fn is_awakening(program_id: u64) -> bool {
    matches!(program_id, USA | EUR)
}

/// Whether a literal is an address of Awakening's executable (text, rodata, data and bss of both
/// releases), which must be mapped for EUR.
fn is_address(value: u32) -> bool {
    (0x0010_0000..0x0053_0000).contains(&value)
}

/// A USA address's place in another Awakening release: itself for USA, from the table for EUR,
/// None for an address the table doesn't have or a title that isn't Awakening.
pub fn address(program_id: u64, usa: u32) -> Option<u32> {
    match program_id {
        USA => Some(usa),
        EUR => EUR_ADDRESSES
            .lines()
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                Some((u32::from_str_radix(words.next()?, 16).ok()?, u32::from_str_radix(words.next()?, 16).ok()?))
            })
            .find(|&(from, _)| from == usa)
            .map(|(_, to)| to),
        _ => None,
    }
}

/// C source written at USA addresses, with every address literal (`0x` and 5 to 8 hex digits in
/// Awakening's range) replaced by its place in program_id's release, the same number of digits.
/// Fails on an address the table lacks, so nothing is built half moved.
pub fn relocate_source(program_id: u64, name: &str, text: &str) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("0x") {
        out.push_str(&rest[..at + 2]);
        rest = &rest[at + 2..];
        let digits = rest.bytes().take_while(u8::is_ascii_hexdigit).count();
        let followed = rest.as_bytes().get(digits).is_some_and(|&b| b == b'_');
        let value = u32::from_str_radix(&rest[..digits.min(8)], 16).ok().filter(|_| (5..=8).contains(&digits) && !followed);
        match value.filter(|&v| is_address(v)) {
            Some(usa) => {
                let moved = address(program_id, usa)
                    .ok_or_else(|| format!("{name}: 0x{usa:08X} has no place in {program_id:016X} (awakening-mods src/awakening_eur.txt)"))?;
                out.push_str(&format!("{moved:0width$X}", width = digits));
            }
            None => out.push_str(&rest[..digits]),
        }
        rest = &rest[digits..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OVERRIDES: [(&str, &str); 3] = [
        ("recall_fate.c", include_str!("../../../titles/00040000000A0500/overrides/cartridge-0/recall_fate.c")),
        ("feet.c", include_str!("../../../titles/00040000000A0500/overrides/cartridge-0/feet.c")),
        ("bonus_box.c", include_str!("../../../titles/00040000000A0500/overrides/cartridge-0/bonus_box.c")),
    ];

    /// USA's overrides stay as written, and every address in them has a place in EUR's code: each
    /// literal of the moved copy is one of the table's EUR side. The replaced function and its
    /// loop's return were checked by hand (fe-awakening-recomp's feet hook, EUR 0x306964, 0x2607CC).
    #[test]
    fn eur_overrides_are_at_eur_addresses() {
        let eur_side: Vec<u32> = EUR_ADDRESSES
            .lines()
            .filter(|line| !line.starts_with('#'))
            .map(|line| u32::from_str_radix(line.split_whitespace().nth(1).unwrap(), 16).unwrap())
            .collect();
        for (name, original) in OVERRIDES {
            assert_eq!(relocate_source(USA, name, original).unwrap(), original);
            let text = relocate_source(EUR, name, original).unwrap();
            let mut rest = text.as_str();
            while let Some(at) = rest.find("0x") {
                rest = &rest[at + 2..];
                let digits = rest.bytes().take_while(u8::is_ascii_hexdigit).count();
                if (5..=8).contains(&digits) && rest.as_bytes().get(digits) != Some(&b'_') {
                    let value = u32::from_str_radix(&rest[..digits], 16).unwrap();
                    assert!(!is_address(value) || eur_side.contains(&value), "{name}: 0x{value:X} is not an EUR address of the table");
                }
                rest = &rest[digits..];
            }
        }
        let feet = relocate_source(EUR, OVERRIDES[1].0, OVERRIDES[1].1).unwrap();
        assert!(feet.contains("RECOMP_OVERRIDE(0x00306964)") && feet.contains("#define FEET_LOOP_RETURN 0x002607CCu"));
        assert!(!feet.contains("0x00306300"));
        assert_eq!(address(EUR, 0x004D_1100), Some(0x004D_2100));
        assert_eq!(address(USA, 0x004D_1100), Some(0x004D_1100));
        assert_eq!(address(0x0004_0000_001B_4000, 0x004D_1100), None);
    }

    /// An address the table lacks fails the whole relocation instead of staying at USA's place.
    #[test]
    fn an_address_without_a_place_is_refused() {
        let error = relocate_source(EUR, "x.c", "#define X 0x00123458u").unwrap_err();
        assert!(error.contains("0x00123458"), "{error}");
        // not addresses: short or long numbers, flags, sizes, digit groups
        let kept = "0x110 0x7_0000 0x8000_0000 0x54454546u 0x12C";
        assert_eq!(relocate_source(EUR, "x.c", kept).unwrap(), kept);
    }
}
