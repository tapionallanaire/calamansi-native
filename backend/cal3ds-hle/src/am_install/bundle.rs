// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/am/am.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-am-install`: AM core: CIA/ticket/TMD install, NCCH write, bundles, title and ticket paths and scans, trust chain.
//!
//! Bundles: a tar archive with a game and the CIA files of its update and DLC, which are used without being installed.

use cal3ds_common::container::{TarArchive, open_z3ds};
use cal3ds_common::files::{self, RandomRead};
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::title::{Cia, Ticket, TitleMetadata};
use cal3ds_fs::title_paths::media_type;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

/// Update and DLC packed beside a game; `am` shows them as installed. A copy is cheap: a worker gets one.
#[derive(Clone, Default)]
pub struct BundledCias {
    cias: Vec<Arc<Cia>>,
    /// Title and position of contents that the game has deleted. The file stays as it is.
    deleted: HashSet<(u64, u64)>,
}

/// Whether a file of a bundle is one to install. They may be compressed.
pub(super) fn is_cia_name(name: &str) -> bool {
    name.ends_with(".cia") || name.ends_with(".zcia")
}

impl BundledCias {
    /// Adds what is in the file. If one of its CIAs is damaged or encrypted, nothing is left of any bundle.
    pub fn register(&mut self, path: &Path) -> bool {
        let archive = files::open_random(path).and_then(TarArchive::open);
        let Some(archive) = archive.ok().flatten().filter(|archive| !archive.files().is_empty()) else {
            log::error!("Failed to parse bundle file");
            return false;
        };
        for entry in archive.files().iter().filter(|entry| is_cia_name(&entry.name)) {
            match open(&archive, &entry.name) {
                Ok(cia) => self.cias.push(Arc::new(cia)),
                Err(error) => {
                    log::error!("Failed to use {} of the bundle: {error}", entry.name);
                    *self = Self::default();
                    return false;
                }
            }
        }
        true
    }
    pub fn titles(&self) -> Vec<(u64, MediaType)> {
        self.cias.iter().map(|cia| (cia.tmd.title_id, media_type(cia.tmd.title_id))).collect()
    }
    /// Whether the title is there, and has so many contents. It may be without the content: see [`Self::has_content`].
    pub fn has(&self, title_id: u64, media: MediaType, content: Option<u64>) -> bool {
        self.find(title_id, media, content).is_some()
    }
    pub fn has_content(&self, title_id: u64, media: MediaType, content: u64) -> bool {
        !self.deleted.contains(&(title_id, content))
            && self
                .find(title_id, media, None)
                .is_some_and(|cia| u16::try_from(content).is_ok_and(|content| cia.layout.is_present(content)))
    }
    /// For the rest of this run. `false` if it was not there.
    pub fn delete_content(&mut self, title_id: u64, media: MediaType, content: u64) -> bool {
        self.has_content(title_id, media, content) && self.deleted.insert((title_id, content))
    }
    pub fn ticket(&self, title_id: u64) -> Option<&Ticket> {
        self.cias.iter().find(|cia| cia.tmd.title_id == title_id).map(|cia| &cia.ticket)
    }
    pub fn metadata(&self, title_id: u64, media: MediaType) -> Option<&TitleMetadata> {
        self.find(title_id, media, None).map(|cia| &cia.tmd)
    }
    pub fn open_content(&self, title_id: u64, media: MediaType, index: u64) -> Option<Arc<dyn RandomRead>> {
        if self.deleted.contains(&(title_id, index)) {
            return None;
        }
        self.find(title_id, media, Some(index))?.content_file(index as usize).ok()
    }

    fn find(&self, title_id: u64, media: MediaType, content: Option<u64>) -> Option<&Cia> {
        // The medium follows from the id, so it only says whether the caller asks in the right place.
        let found = |cia: &&Arc<Cia>| {
            cia.tmd.title_id == title_id
                && media_type(title_id) == media
                && content.is_none_or(|content| content < cia.tmd.contents.len() as u64)
        };
        self.cias.iter().find(found).map(|cia| &**cia)
    }
}

fn open(archive: &TarArchive, name: &str) -> Result<Cia, String> {
    let file = archive.open_file(name).map_err(|error| error.to_string())?;
    let file = open_z3ds(file.clone()).map_err(|error| error.to_string())?.unwrap_or(file);
    let cia = Cia::open(file).map_err(|error| format!("{error:?}"))?;
    if cia.tmd.has_encrypted_content(Some(&cia.layout)) {
        return Err("it is encrypted".into());
    }
    Ok(cia)
}
