//! The shaders frame generation runs, out of the player's own Lossless.dll. It is Lossless Scaling's,
//! which the player buys, so nothing of it is in this app: the player picks the file, its shaders are
//! translated on the device, and the copy that was read is deleted.

use std::path::Path;

use super::dxbc::{to_spirv, Bindings};

/// one shader of the performance graph: its name here, the resource it is in the library, what it binds
/// and the format of the images it writes.
pub(super) struct Shader {
    pub name: &'static str,
    resource: u32,
    pub binds: Bindings,
    format: &'static str,
}

const fn shader(name: &'static str, resource: u32, [buffers, samplers, sampled, storage]: [u32; 4], format: &'static str) -> Shader {
    Shader { name, resource, binds: Bindings { buffers, samplers, sampled, storage }, format }
}

const COLOR: &str = "rgba8unorm";
const GRAY: &str = "r8unorm";
const FLOW: &str = "rgba16float";

/// which resource is which, from lsfg-vk (MIT, see THIRD_PARTY_LICENSES.txt).
pub(super) const SHADERS: [Shader; 26] = [
    shader("mipmaps", 255, [1, 1, 1, 7], GRAY),
    shader("generate", 256, [1, 2, 5, 1], COLOR),
    shader("alpha0", 290, [0, 1, 1, 1], COLOR),
    shader("alpha1", 291, [0, 1, 1, 1], COLOR),
    shader("alpha2", 292, [0, 1, 1, 2], COLOR),
    shader("alpha3", 293, [0, 1, 2, 2], COLOR),
    shader("beta0", 298, [0, 1, 6, 2], COLOR),
    shader("beta1", 299, [0, 1, 2, 2], COLOR),
    shader("beta2", 300, [0, 1, 2, 2], COLOR),
    shader("beta3", 301, [0, 1, 2, 2], COLOR),
    shader("beta4", 302, [1, 1, 2, 6], GRAY),
    shader("gamma0", 280, [1, 2, 5, 3], COLOR),
    shader("gamma1", 282, [0, 1, 3, 2], COLOR),
    shader("gamma2", 283, [0, 1, 2, 2], COLOR),
    shader("gamma3", 284, [0, 1, 2, 2], COLOR),
    shader("gamma4", 285, [1, 2, 4, 1], FLOW),
    shader("delta0", 280, [1, 2, 5, 3], COLOR),
    shader("delta1", 286, [0, 1, 3, 2], COLOR),
    shader("delta2", 287, [0, 1, 2, 2], COLOR),
    shader("delta3", 288, [0, 1, 2, 2], COLOR),
    shader("delta4", 289, [1, 2, 4, 1], FLOW),
    shader("delta5", 281, [1, 2, 6, 1], COLOR),
    shader("delta6", 294, [0, 1, 1, 1], COLOR),
    shader("delta7", 295, [0, 1, 1, 1], COLOR),
    shader("delta8", 296, [0, 1, 1, 1], COLOR),
    shader("delta9", 297, [1, 2, 2, 1], FLOW),
];

/// more than the library has ever been, so a wrong file is not read into memory whole.
pub const MOST_BYTES: u64 = 64 << 20;

/// whether the folder holds a whole translated set, written only by the import.
pub fn shaders_ready(dir: &Path) -> bool {
    std::fs::read_dir(dir.join("spv")).is_ok_and(|entries| {
        entries.flatten().filter(|entry| entry.path().extension().is_some_and(|extension| extension == "spv")).count() == SHADERS.len()
    })
}

/// translates the shaders of the library at `library` into `dir`, whole or not at all: a failure leaves
/// the set that was there. the library is deleted either way, so pass a copy.
pub fn import(library: &Path, dir: &Path) -> Result<(), String> {
    let imported = translate(library, dir);
    let deleted = std::fs::remove_file(library);
    imported?;
    deleted.map_err(|error| format!("the copy of the library can't be deleted: {error}"))
}

fn translate(library: &Path, dir: &Path) -> Result<(), String> {
    let disk = |error: std::io::Error| format!("the shaders can't be kept: {error}");
    let size = std::fs::metadata(library).map_err(|error| format!("the file can't be read: {error}"))?.len();
    if size > MOST_BYTES {
        return Err("the file is too large to be Lossless.dll".into());
    }
    let bytes = std::fs::read(library).map_err(|error| format!("the file can't be read: {error}"))?;
    let (new, kept, old) = (dir.join("spv.new"), dir.join("spv"), dir.join("spv.old"));
    let _ = std::fs::remove_dir_all(&new);
    std::fs::create_dir_all(&new).map_err(disk)?;
    let made = SHADERS.iter().try_for_each(|shader| {
        let dxbc = resource(&bytes, shader.resource)?;
        let spirv = to_spirv(dxbc, shader.binds, shader.format)
            .map_err(|error| format!("this version of Lossless.dll is not supported (shader {}: {error})", shader.resource))?;
        let bytes: Vec<u8> = spirv.iter().flat_map(|word| word.to_le_bytes()).collect();
        std::fs::write(new.join(shader.name).with_extension("spv"), bytes).map_err(disk)
    });
    if let Err(error) = made {
        let _ = std::fs::remove_dir_all(&new);
        return Err(error);
    }
    let _ = std::fs::remove_dir_all(&old);
    let had = kept.exists();
    if had {
        std::fs::rename(&kept, &old).map_err(disk)?;
    }
    if let Err(error) = std::fs::rename(&new, &kept) {
        if had {
            let _ = std::fs::rename(&old, &kept);
        }
        return Err(disk(error));
    }
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// the words of a translated shader.
pub(super) fn spirv(dir: &Path, name: &str) -> Result<Vec<u32>, String> {
    let bytes = std::fs::read(dir.join("spv").join(name).with_extension("spv")).map_err(|error| format!("shader {name}: {error}"))?;
    let words: Vec<u32> = bytes.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    match words.first() {
        Some(0x0723_0203) if bytes.len() % 4 == 0 => Ok(words),
        _ => Err(format!("shader {name} is damaged, import Lossless.dll again")),
    }
}

const NOT_A_LIBRARY: &str = "this is not Lossless.dll";

/// the raw data resource (RT_RCDATA) with a number, in a Windows library.
fn resource(library: &[u8], wanted: u32) -> Result<&[u8], String> {
    let half = |at: usize| library.get(at..at.checked_add(2)?).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let word = |at: usize| library.get(at..at.checked_add(4)?).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    // the headers: where the resources are, and which part of the file each section is
    let headers = || {
        let pe = word(60).filter(|_| library.starts_with(b"MZ"))?;
        if library.get(pe..pe.checked_add(4)?)? != b"PE\0\0" {
            return None;
        }
        let (sections, optional) = (half(pe + 6)?, pe + 24);
        let directories = optional + if half(optional)? == 0x20b { 112 } else { 96 };
        let table = optional + half(pe + 20)?;
        Some((word(directories + 16)?, table, sections))
    };
    let (root, table, sections) = headers().ok_or(NOT_A_LIBRARY)?;
    let in_file = |address: usize| {
        (0..sections).find_map(|i| {
            let section = table + 40 * i;
            let (start, size, at) = (word(section + 12)?, word(section + 16)?, word(section + 20)?);
            (address >= start && address - start < size).then(|| at + (address - start))
        })
    };
    let root = in_file(root).filter(|_| root != 0).ok_or(NOT_A_LIBRARY)?;
    // three levels of directories: the kind, the number and the language
    let entry = |directory: usize, id: Option<usize>| {
        let entries = half(directory + 12)? + half(directory + 14)?;
        (0..entries).map(|i| directory + 16 + 8 * i).find(|&at| id.is_none() || word(at) == id).and_then(|at| word(at + 4))
    };
    let below = |found: usize| (found >> 31 != 0).then_some(root + (found & 0x7fff_ffff));
    let data = entry(root, Some(10))
        .and_then(below)
        .and_then(|numbers| entry(numbers, Some(wanted as usize)))
        .and_then(below)
        .and_then(|languages| entry(languages, None))
        .filter(|found| found >> 31 == 0);
    let found = data.and_then(|data| {
        let (address, size) = (word(root + data)?, word(root + data + 4)?);
        let at = in_file(address)?;
        library.get(at..at.checked_add(size)?)
    });
    found.ok_or_else(|| format!("this version of Lossless.dll is not supported (it has no shader {wanted})"))
}

#[cfg(test)]
mod tests {
    use super::super::dxbc::tests::{example, EXAMPLE};
    use super::*;

    /// a library with the shaders given as raw data resources, and nothing else.
    fn library(shaders: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut resources = Vec::new();
        let directory = |out: &mut Vec<u8>, entries: &[(u32, u32)]| {
            out.extend([0; 14]);
            out.extend((entries.len() as u16).to_le_bytes());
            for (id, at) in entries {
                out.extend(id.to_le_bytes());
                out.extend(at.to_le_bytes());
            }
        };
        let count = shaders.len() as u32;
        let (numbers, languages) = (24, 24 + 16 + 8 * count);
        let (data, bytes) = (languages + 24 * count, languages + 40 * count);
        directory(&mut resources, &[(10, 1 << 31 | numbers)]);
        directory(&mut resources, &shaders.iter().zip(0..).map(|((id, _), i)| (*id, 1 << 31 | (languages + 24 * i))).collect::<Vec<_>>());
        for i in 0..count {
            directory(&mut resources, &[(1033, data + 16 * i)]);
        }
        let mut at = 0x1000 + bytes;
        for (_, shader) in shaders {
            for word in [at, shader.len() as u32, 0, 0] {
                resources.extend(word.to_le_bytes());
            }
            at += shader.len() as u32;
        }
        resources.extend(shaders.iter().flat_map(|(_, shader)| shader));

        let mut out = b"MZ".to_vec();
        out.resize(60, 0);
        out.extend(64u32.to_le_bytes());
        out.extend(b"PE\0\0");
        for half in [0x8664u16, 1, 0, 0, 0, 0, 0, 0, 240, 0, 0x20b] {
            out.extend(half.to_le_bytes());
        }
        out.resize(64 + 24 + 112 + 16, 0);
        out.extend(0x1000u32.to_le_bytes());
        out.resize(64 + 24 + 240 + 8, 0);
        for word in [resources.len() as u32, 0x1000, resources.len() as u32, 0x400] {
            out.extend(word.to_le_bytes());
        }
        out.resize(0x400, 0);
        out.extend(resources);
        out
    }

    #[test]
    fn an_import_is_whole_or_leaves_what_was_there_and_deletes_the_library() {
        let dir = std::env::temp_dir().join(format!("zakuro-lossless-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("spv")).unwrap();
        std::fs::write(dir.join("spv/kept.spv"), b"before").unwrap();
        let file = dir.join("Lossless.dll");
        // a wrong file, a library without the shaders, one whose shaders bind something else
        let other = library(&SHADERS.iter().map(|shader| (shader.resource, example())).collect::<Vec<_>>());
        for bytes in [b"MZ but no more".to_vec(), library(&[(7, example())]), other] {
            std::fs::write(&file, bytes).unwrap();
            assert!(import(&file, &dir).is_err());
            assert!(!file.exists());
            assert_eq!(std::fs::read(dir.join("spv/kept.spv")).unwrap(), b"before");
            assert!(!dir.join("spv.new").exists());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_resource_is_found_by_its_number_and_a_damaged_library_is_no_panic() {
        let whole = library(&[(255, vec![1, 2, 3]), (256, example())]);
        assert_eq!(resource(&whole, 255).unwrap(), [1, 2, 3]);
        assert!(to_spirv(resource(&whole, 256).unwrap(), EXAMPLE, COLOR).is_ok());
        assert!(resource(&whole, 257).is_err());
        for end in 0..whole.len() {
            assert!(resource(&whole[..end], 256).is_err());
        }
        for at in 0..whole.len() {
            let mut changed = whole.clone();
            changed[at] = 0xff;
            let _ = resource(&changed, 256);
        }
    }
}
