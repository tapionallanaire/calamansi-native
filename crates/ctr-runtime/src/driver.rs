//! The custom Vulkan driver a player picked: checked before anything loads it, and told
//! apart from other drivers for the shader precompile.

use std::fs::File;
use std::hash::{DefaultHasher, Hasher};
use std::io::Read;
use std::path::Path;

const ELF_SHARED_LIBRARY: u16 = 3;
const ELF_AARCH64: u16 = 183;

/// Whether the file at `path` can be a driver: a `.so` with a plain name that is an arm64
/// ELF shared library. The error is a sentence for the player.
pub fn check(path: &Path) -> Result<(), String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let plain = name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    if !plain || !name.ends_with(".so") {
        return Err(format!("The graphics driver {name:?} is not a .so library"));
    }
    let mut header = [0u8; 20];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .map_err(|e| format!("The graphics driver {name} could not be read ({e})"))?;
    let half = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
    if &header[..6] != b"\x7fELF\x02\x01" || half(16) != ELF_SHARED_LIBRARY || half(18) != ELF_AARCH64 {
        return Err(format!("The graphics driver {name} is not an arm64 library"));
    }
    Ok(())
}

/// Whether the driver is Mesa's Turnip, the one that reads `TU_DEBUG`.
pub fn is_turnip(path: &Path) -> bool {
    let name = b"TU_DEBUG";
    std::fs::read(path).is_ok_and(|bytes| bytes.windows(name.len()).any(|at| at == name))
}

/// What tells the driver of a run apart without loading it: the custom driver's contents, or
/// the system's build, which brings its driver.
pub fn identity(custom: Option<&Path>, system_build: &str) -> String {
    match custom.and_then(|path| std::fs::read(path).ok()) {
        Some(bytes) => {
            let mut hasher = DefaultHasher::new();
            hasher.write(&bytes);
            format!("custom:{}:{:016x}", bytes.len(), hasher.finish())
        }
        None => format!("system:{system_build}"),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A file that passes for an arm64 library, with `contents` after its header.
    pub(crate) fn library(name: &str, machine: u8, contents: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("calamansi-driver-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut bytes = vec![0u8; 64];
        bytes[..6].copy_from_slice(b"\x7fELF\x02\x01");
        bytes[16] = 3;
        bytes[18] = machine;
        bytes.extend_from_slice(contents);
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn only_an_arm64_shared_library_with_a_plain_name_is_a_driver() {
        let good = library("vulkan.good.so", 183, b"");
        assert_eq!(check(&good), Ok(()));
        assert!(check(&library("vulkan.x86.so", 62, b"")).is_err());
        assert!(check(&library("driver.zip", 183, b"")).is_err());
        assert!(check(&library("a driver.so", 183, b"")).is_err());
        assert!(check(&good.with_file_name("gone.so")).is_err());
        let short = good.with_file_name("short.so");
        std::fs::write(&short, b"\x7fELF").unwrap();
        assert!(check(&short).is_err());
    }

    #[test]
    fn a_driver_is_known_by_its_contents() {
        let turnip = library("vulkan.turnip.so", 183, b"..TU_DEBUG..");
        let other = library("vulkan.other.so", 183, b"adreno");
        assert!(is_turnip(&turnip) && !is_turnip(&other));
        assert_ne!(identity(Some(&turnip), "a"), identity(Some(&other), "a"));
        assert_eq!(identity(Some(&turnip), "a"), identity(Some(&turnip), "b"));
        assert_ne!(identity(None, "a"), identity(None, "b"));
    }
}
