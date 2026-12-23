//! What a built game was made from, so one the app would build differently now is built again before
//! it starts instead of running old code as if it were this version's.

use crate::content;
use crate::object_cache::{field, hex};
use crate::title_code::{self, CodeBuild};
use crate::toolchain::ANDROID_FLAGS;
use anyhow::{anyhow, bail, Context, Result};
use recomp3ds::abi::Memory;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use zakuro_fs::cia::TitleKind;

/// The update a game was built with. The runtime has to attach the same one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuiltUpdate {
    pub path: String,
    pub title_id: u64,
    pub version: u16,
    pub remaster_version: u16,
    /// of its code and extended header: the same version can come with other code
    pub code_hash: String,
}

/// What a game's native code is made from besides the game file and the app's own part.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodeSources {
    /// of the game file's own code
    pub remaster_version: u16,
    pub update: Option<BuiltUpdate>,
    /// the data folder whose mods/<title ID> is built in, empty for none
    pub mods_dir: String,
    /// a hash of the files there that change code, empty when none do
    pub mods_hash: String,
}

impl CodeSources {
    pub fn read(title_id: u64, remaster_version: u16, update: Option<&Path>, mods_dir: Option<&Path>) -> Result<CodeSources> {
        let update = update.map(|path| read_update(title_id, path)).transpose()?;
        let mods_hash = mods_dir.map(|dir| mods_hash(dir, title_id)).transpose()?.unwrap_or_default();
        let mods_dir = mods_dir.map(|dir| dir.display().to_string()).unwrap_or_default();
        Ok(CodeSources { remaster_version, update, mods_dir, mods_hash })
    }

    /// The build of the title's code that gets compiled.
    pub fn build(&self) -> CodeBuild {
        match &self.update {
            Some(update) => CodeBuild::Update(update.remaster_version),
            None => CodeBuild::Cartridge(self.remaster_version),
        }
    }

    /// Everything that decides the game's code, as 64 hex digits: the recompiler, its hints for the title, the overrides for
    /// this build of the title, how the code reaches memory, the update and the mods.
    pub fn identity(&self, title_id: u64, memory: Memory) -> String {
        let mut hash = Sha256::new();
        field(&mut hash, title_code::RECOMPILER.as_bytes());
        field(&mut hash, recomp3ds::build::bundled_for(title_id).as_bytes());
        field(&mut hash, ANDROID_FLAGS.as_bytes());
        field(&mut hash, format!("{memory:?}").as_bytes());
        let update = self.update.as_ref().map(|u| format!("{:016X} {} {} {}", u.title_id, u.version, u.remaster_version, u.code_hash));
        field(&mut hash, update.unwrap_or_default().as_bytes());
        field(&mut hash, self.mods_hash.as_bytes());
        for (name, source) in title_code::overrides(title_id, self.build()) {
            field(&mut hash, name.as_bytes());
            field(&mut hash, source.as_bytes());
        }
        hex(&hash.finalize())
    }
}

fn read_update(title_id: u64, path: &Path) -> Result<BuiltUpdate> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if content::inspect(title_id, path, &name)?.kind() != TitleKind::Update {
        bail!("{name} is DLC, not the game's update");
    }
    let update = zakuro_fs::Update::load(path).map_err(|e| anyhow!("{name}: {e}. The update has to be a decrypted .cia"))?;
    let mut code = Sha256::new();
    field(&mut code, update.title.exheader_bytes());
    field(&mut code, &update.title.code().map_err(|e| anyhow!("{name}: its code can't be read ({e})"))?);
    Ok(BuiltUpdate {
        path: path.display().to_string(),
        title_id: update.title_id,
        version: update.version,
        remaster_version: update.title.exheader.remaster_version,
        code_hash: hex(&code.finalize()),
    })
}

fn mods_hash(data_dir: &Path, title_id: u64) -> Result<String> {
    let files = zakuro_core::mods::code_files(data_dir, title_id).context("the game's mods can't be read")?;
    if files.is_empty() {
        return Ok(String::new());
    }
    let root = zakuro_core::mods::dir(data_dir, title_id);
    let mut hash = Sha256::new();
    for file in files {
        field(&mut hash, file.strip_prefix(&root).unwrap_or(&file).to_string_lossy().replace('\\', "/").as_bytes());
        field(&mut hash, &std::fs::read(&file).with_context(|| format!("the mod file {} can't be read", file.display()))?);
    }
    Ok(hex(&hash.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TITLE: u64 = 0x0004_0000_0003_0800;

    #[test]
    fn anything_the_code_is_made_from_changes_the_identity() {
        let update = |remaster_version, version| Some(BuiltUpdate { path: "u.cia".into(), title_id: 0x0004_000E_0003_0800, version, remaster_version, code_hash: String::new() });
        let plain = CodeSources::default();
        let mut seen = std::collections::HashSet::new();
        for sources in [
            plain.clone(),
            CodeSources { update: update(1, 1040), ..plain.clone() },
            CodeSources { update: update(1, 1041), ..plain.clone() },
            CodeSources { update: update(2, 1040), ..plain.clone() },
            CodeSources { update: update(1, 1040).map(|u| BuiltUpdate { code_hash: "cd".into(), ..u }), ..plain.clone() },
            CodeSources { mods_hash: "ab".into(), ..plain.clone() },
        ] {
            assert!(seen.insert(sources.identity(TITLE, Memory::Views)), "{sources:?}");
        }
        assert!(seen.insert(plain.identity(TITLE, Memory::PageTables)));
        assert!(seen.insert(plain.identity(TITLE + 1, Memory::Views)), "a title without these overrides");
        // where the same files lie says nothing about the code
        assert!(!seen.insert(CodeSources { mods_dir: "elsewhere".into(), ..plain }.identity(TITLE, Memory::Views)));
    }

    #[test]
    fn only_mods_that_change_code_ask_for_a_rebuild() {
        let data = std::env::temp_dir().join(format!("ctr-mods-hash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let dir = zakuro_core::mods::dir(&data, TITLE);
        std::fs::create_dir_all(dir.join("romfs/cro")).unwrap();
        std::fs::create_dir_all(dir.join("textures")).unwrap();
        std::fs::write(dir.join("textures/code.bin"), "picture").unwrap();
        std::fs::write(dir.join("romfs/title.arc"), "data").unwrap();
        let none = mods_hash(&data, TITLE).unwrap();
        std::fs::write(dir.join("romfs/cro/Battle.cro"), "module").unwrap();
        let module = mods_hash(&data, TITLE).unwrap();
        std::fs::write(dir.join("code.ips"), "patch").unwrap();
        let patch = mods_hash(&data, TITLE).unwrap();
        std::fs::write(dir.join("code.ips"), "patcH").unwrap();
        let other = mods_hash(&data, TITLE).unwrap();
        let _ = std::fs::remove_dir_all(&data);
        assert_eq!(none, "");
        assert!(module != none && patch != module && other != patch);
    }

    #[test]
    fn an_add_on_of_the_wrong_kind_is_refused_with_why() {
        let path = std::env::temp_dir().join(format!("ctr-add-on-{}.cia", std::process::id()));
        std::fs::write(&path, b"not a cia").unwrap();
        let error = read_update(TITLE, &path).unwrap_err().to_string();
        let _ = std::fs::remove_file(&path);
        assert!(error.contains("is not a .cia"), "{error}");
    }
}
