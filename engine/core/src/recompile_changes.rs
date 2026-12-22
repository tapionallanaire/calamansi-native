//! what a title's update and mods change in the code and the modules that
//! 3dsrecomp recompiles. the desktop recompile and ExaltDS's setup read it the
//! same way.

use std::path::Path;

/// what a game's mods change in what gets recompiled.
pub struct Changes {
    /// the code, decompressed, when they change it.
    pub code: Option<Vec<u8>>,
    /// the game's modules and static.crs they replace or patch, by their
    /// paths in the RomFS, with their bytes.
    pub modules: Vec<(String, Vec<u8>)>,
    /// the exheader they give, which says where the code's segments lie.
    pub exheader: Option<Vec<u8>>,
}

impl Changes {
    /// what the update at update and the mods in data_dir change for the
    /// game at rom, none when they leave its code and its modules alone. an
    /// error when the game's code or the modules the mods put in can't be
    /// read: building the game's own code in their place would leave the mods
    /// running in the interpreter, or not at all, with nothing to say so.
    pub fn read(rom: &Path, update: Option<&Path>, program_id: u64, data_dir: Option<&Path>) -> Result<Option<Changes>, String> {
        let modded = data_dir.is_some_and(|data_dir| crate::mods::present(data_dir, program_id));
        if !modded && update.is_none() {
            return Ok(None);
        }
        let mut title = zakuro_fs::Title::load(rom).map_err(|error| format!("{}: {error}", rom.display()))?;
        let updated = update.is_some_and(|update| crate::loader::attach_update(&mut title, update));
        // the mods' exheader, or the update's, which says where its code's
        // segments are
        let modded_exheader = match data_dir {
            Some(data_dir) => crate::mods::exheader(&title, data_dir).map_err(|error| error.to_string())?,
            None => None,
        };
        let exheader = modded_exheader.map(|(bytes, _)| bytes).or_else(|| updated.then(|| title.exheader_bytes().to_vec()));
        crate::mods::lay(&mut title, data_dir).map_err(|error| error.to_string())?;
        let (code, code_modded) = crate::mods::code(&title, data_dir).map_err(|error| match error {
            zakuro_fs::FsError::ModFile { .. } => error.to_string(),
            _ => format!("the game's code can't be read: {error}"),
        })?;
        let code = (code_modded || updated).then_some(code);
        // 3dsrecomp reads the modules the game has, the update's version of
        // one, and the mods' over either. one either adds is left to the
        // interpreter
        let mut modules = match (title.update(), &title.romfs) {
            (Some(update), Some(game)) => update_modules(&update.title, game)?,
            _ => Vec::new(),
        };
        if let (Some(layered), Some(game)) = (&title.layered, &title.romfs) {
            for (path, bytes) in mods_modules(layered, |path| is_module(path) && game.lookup(path).is_ok())? {
                modules.retain(|(at, _)| !at.eq_ignore_ascii_case(&path));
                modules.push((path, bytes));
            }
        }
        Ok((code.is_some() || !modules.is_empty()).then_some(Changes { code, modules, exheader }))
    }

    /// the bytes the mods put in place of the module at path.
    pub fn module(&self, path: &str) -> Option<Vec<u8>> {
        self.modules.iter().find(|(at, _)| at.eq_ignore_ascii_case(path)).map(|(_, bytes)| bytes.clone())
    }

    /// what they change, the code and the modules by path.
    pub fn describe(&self) -> String {
        let code = self.code.as_ref().map(|_| "the code");
        code.into_iter().chain(self.modules.iter().map(|(path, _)| path.as_str())).collect::<Vec<_>>().join(", ")
    }
}

/// the modules of the game an update has a version of, by their paths, with
/// that version's bytes, with the mods over the update when there are any.
fn update_modules(update: &zakuro_fs::Title, game: &zakuro_fs::RomFs) -> Result<Vec<(String, Vec<u8>)>, String> {
    let Some(romfs) = &update.romfs else { return Ok(Vec::new()) };
    let modded: Vec<(String, Vec<u8>)> = match &update.layered {
        Some(layered) => mods_modules(layered, is_module)?,
        None => Vec::new(),
    };
    let mut modules = Vec::new();
    let Ok(root) = romfs.root() else { return Ok(modules) };
    let mut pending = vec![(String::new(), root)];
    while let Some((path, dir)) = pending.pop() {
        for (_, file) in romfs.files(&dir) {
            let path = if path.is_empty() { file.name.clone() } else { format!("{path}/{}", file.name) };
            if !is_module(&path) || game.lookup(&path).is_err() {
                continue;
            }
            let bytes = match modded.iter().find(|(at, _)| at.eq_ignore_ascii_case(&path)) {
                Some((_, bytes)) => Some(bytes.clone()),
                None => update.read_romfs(&file, 0, file.data_size as usize).map(<[u8]>::to_vec),
            };
            modules.extend(bytes.map(|bytes| (path, bytes)));
        }
        for (_, child) in romfs.subdirs(&dir) {
            pending.push((if path.is_empty() { child.name.clone() } else { format!("{path}/{}", child.name) }, child));
        }
    }
    Ok(modules)
}

/// the modules a layer's mods put in, the ones wanted takes. an error when
/// one can't be read.
fn mods_modules(layered: &zakuro_fs::layered::Layered, wanted: impl Fn(&str) -> bool) -> Result<Vec<(String, Vec<u8>)>, String> {
    layered.modded_files(wanted).map_err(|error| format!("the mods' modules can't be read: {error}"))
}

/// whether the RomFS file at path is code 3dsrecomp reads, a CRO module, a
/// cro.sarc packing them (Smash's, which its update replaces whole) or the
/// static module that describes the executable.
pub fn is_module(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    path.ends_with(".cro") || path.rsplit('/').next() == Some("cro.sarc") || path == "static.crs"
}

