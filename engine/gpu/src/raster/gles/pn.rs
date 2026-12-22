//! Pocket Native's switches and helpers its renderer reads, from its
//! lib.rs, raster.rs and lighting.rs.
//!
//! From Pocket Native (github.com/whovian64/pocket-native, at 35d84e5),
//! Copyright (c) 2026 fearkov, Copyright (c) 2026 whovian, MIT License;
//! notice in android/app/src/main/assets/licenses/POCKET-NATIVE.txt.

use crate::lighting::{REG_CONFIG0, REG_CONFIG1, REG_DISABLE, REG_ENABLE, REG_LIGHTS, REG_LIGHT_COUNT, REG_LIGHT_SLOTS, REG_TABLE_ABSOLUTE, REG_TABLE_INPUT, REG_TABLE_SCALE};

/// whether ZAKURO_FAST asks for speed over exactness, the GPU's own copy of
/// what it drew trusted over checking guest memory for every change.
pub(crate) fn fast() -> bool {
    static FAST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FAST.get_or_init(|| {
        let fast = std::env::var_os("ZAKURO_FAST").is_some();
        if !fast {
            note("fast mode off");
        }
        fast
    })
}

/// whether a switch is set in the environment, noted in the log the first
/// time it is read set.
pub(crate) fn switch(variable: &str, what: &str) -> bool {
    let set = std::env::var_os(variable).is_some();
    if set {
        note(&format!("{what}, {variable}"));
    }
    set
}

fn note(what: &str) {
    log::info!("switch: {what}");
}

/// fast mode's speed-ups one by one, which ZAKURO_FAST_OFF=name,name turns
/// off while leaving the rest.
pub(crate) mod speedup {
    /// a surface checked against memory from a few spots.
    pub const SPOTS: u32 = 1;
    /// fragment colors at half precision.
    pub const HALF: u32 = 2;
    /// vertex programs multiplying as the host does.
    pub const PLAIN_MATH: u32 = 4;
    /// depth tiles one surface drew over another's taken over on the GPU.
    pub const TILES: u32 = 8;
    /// fills of a whole surface cleared on the GPU alone, and the depth a
    /// fill runs over in part left out of memory.
    pub const CLEARS: u32 = 16;
    /// vertex arrays kept in buffers on the GPU.
    pub const ARRAYS: u32 = 32;
    /// index buffers and vertex arrays trusted for a few command lists.
    pub const MESHES: u32 = 64;
    /// decoded textures trusted for a few command lists.
    pub const TEXTURES: u32 = 128;
    /// a quarter of the decoded texture cache, for a handheld's memory.
    pub const SMALL_CACHE: u32 = 256;
    pub const NAMES: [(&str, u32); 9] = [
        ("spots", SPOTS),
        ("half", HALF),
        ("plain-math", PLAIN_MATH),
        ("tiles", TILES),
        ("clears", CLEARS),
        ("arrays", ARRAYS),
        ("meshes", MESHES),
        ("textures", TEXTURES),
        ("small-cache", SMALL_CACHE),
    ];
}

/// whether fast mode is on with this speed-up.
pub(crate) fn fast_with(speedup: u32) -> bool {
    static OFF: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let off = *OFF.get_or_init(|| {
        let names = std::env::var("ZAKURO_FAST_OFF").unwrap_or_default();
        let off = speedup::NAMES.iter().filter(|(name, _)| names.split(',').any(|named| named.trim() == *name)).fold(0, |off, (_, bit)| off | bit);
        if off != 0 {
            note(&format!("fast mode without {names}"));
        }
        off
    });
    fast() && off & speedup == 0
}

/// the words after the uniforms' procedural texture registers: the six
/// combiner stages' constant colors and the buffer color as floats, then
/// the alpha test's reference, so the fragment shader unpacks none of them.
pub(super) const COLOR_WORDS: usize = 32;

pub(super) fn color_words(r: &[u32]) -> impl Iterator<Item = u32> + '_ {
    const COLORS: [usize; 7] = [0x0C3, 0x0CB, 0x0D3, 0x0DB, 0x0F3, 0x0FB, 0x0FD];
    let reference = ((r[crate::registers::REG_ALPHA_TEST] >> 8) & 0xFF) as f32;
    COLORS
        .into_iter()
        .flat_map(move |register| (0..4).map(move |byte| ((r[register] >> (byte * 8) & 0xFF) as f32 / 255.0).to_bits()))
        .chain([reference.to_bits(), 0, 0, 0])
}

/// ZAKURO_STAND_INS: a draw into a picture a screen shows goes on with the
/// generic stand-in while its own program builds, rather than being left
/// out, so nothing pops in late, at the cost of slower frames meanwhile.
pub(crate) fn stand_ins() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switch("ZAKURO_STAND_INS", "draws stand in while their shaders build, none left out"))
}

/// whether an error is new, to be logged the first time only: a draw that
/// could not go to the GPU fails the same way every frame.
pub(crate) fn first_time(error: &str) -> bool {
    static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if seen.len() >= 256 || seen.iter().any(|known| known == error) {
        return false;
    }
    seen.push(error.to_owned());
    true
}

/// the registers the lighting's shape comes from, each light's flags with
/// them.
pub(crate) const SHAPE_REGISTERS: [usize; 17] = {
    let mut registers = [REG_ENABLE, REG_LIGHT_COUNT, REG_CONFIG0, REG_CONFIG1, REG_DISABLE, REG_TABLE_ABSOLUTE, REG_TABLE_INPUT, REG_TABLE_SCALE, REG_LIGHT_SLOTS, 0, 0, 0, 0, 0, 0, 0, 0];
    let mut light = 0;
    while light < 8 {
        registers[9 + light] = REG_LIGHTS + light * 0x10 + 9;
        light += 1;
    }
    registers
};
