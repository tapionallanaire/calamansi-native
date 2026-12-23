// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/am/am.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-am-install`: AM core: CIA/ticket/TMD install, NCCH write, bundles, title and ticket paths and scans, trust chain.
//!
//! Which titles and tickets there are. Looking through all of them takes long on a phone, so a thread does it, unless
//! the setting `deterministic_async_operations` is on.

use super::{BundledCias, game_card_title};
use cal3ds_common::files::{self, UserDirs};
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::ncch::Ncch;
use cal3ds_fs::title_paths::{content_path, media_title_path, ticket_folder};
use parking_lot::{Condvar, MappedMutexGuard, Mutex, MutexGuard};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Not an NCCH but a program of the DSi.
const TWL_TITLE: u64 = 0x0000_8000_0000_0000;

/// The titles of a medium that can be used. Those of a bundle and the game card are not here: [`TitleLists`] has them.
pub fn installed_titles(dirs: &UserDirs, media: MediaType) -> Vec<u64> {
    scan_titles(dirs, media, &AtomicBool::new(false))
}
/// Title id and ticket id of each installed ticket.
pub fn installed_tickets(dirs: &UserDirs) -> Vec<(u64, u64)> {
    let names = files::list(&ticket_folder(dirs)).unwrap_or_default();
    let ids = names.iter().filter_map(|name| {
        let (title, ticket) = name.strip_suffix(".tik")?.split_once('.')?;
        Some((u64::from_str_radix(title, 16).ok()?, u64::from_str_radix(ticket, 16).ok()?))
    });
    // The host gives them in no order.
    ids.collect::<BTreeSet<_>>().into_iter().collect()
}

fn scan_titles(dirs: &UserDirs, media: MediaType, stop: &AtomicBool) -> Vec<u64> {
    if !super::is_installable(media) {
        return Vec::new();
    }
    let folder = media_title_path(dirs, media);
    let mut titles = Vec::new();
    for high in files::list(&folder).unwrap_or_default() {
        for low in files::list(&folder.join(&high)).unwrap_or_default() {
            if stop.load(Ordering::Relaxed) {
                return titles;
            }
            let name = format!("{high}{low}");
            let Some(title_id) = u64::from_str_radix(&name, 16).ok().filter(|_| name.len() == 16) else { continue };
            let path = content_path(dirs, media, title_id, 0, false);
            if path.as_os_str().is_empty() {
                continue;
            }
            let is_usable = if title_id & TWL_TITLE != 0 { files::exists(&path) } else { Ncch::open(&path, 0).is_ok() };
            if is_usable {
                titles.push(title_id);
            }
        }
    }
    titles.sort_unstable();
    titles
}

/// What `am` lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lists {
    /// By medium.
    pub titles: [Vec<u64>; 3],
    /// Title id and ticket id.
    pub tickets: BTreeSet<(u64, u64)>,
}
impl Lists {
    pub fn tickets_of(&self, title_id: u64) -> impl Iterator<Item = u64> {
        self.tickets.range((title_id, 0)..=(title_id, u64::MAX)).map(|(_, ticket_id)| *ticket_id)
    }
}

/// The lists, and the threads that fill them. A worker of `am` can have a clone of the `Arc` around it.
#[derive(Default)]
pub struct TitleLists {
    state: Mutex<State>,
    filled: Condvar,
    stop: Arc<AtomicBool>,
}
#[derive(Default)]
struct State {
    lists: Lists,
    /// Scans that have not ended.
    pending: u32,
    /// The last scan that was asked for, of each medium and of the tickets. An older one that ends later is of no use.
    newest: [u64; 4],
}
const TICKETS: usize = 3;

/// What there is beside the installed titles.
struct Sources {
    dirs: UserDirs,
    bundle: BundledCias,
    game_card: Option<PathBuf>,
}

impl TitleLists {
    /// Waits for scans that are not through. The guard is not for keeping: a scan needs it at its end.
    pub fn lock(&self) -> MappedMutexGuard<'_, Lists> {
        let mut state = self.state.lock();
        self.filled.wait_while(&mut state, |state| state.pending != 0);
        MutexGuard::map(state, |state| &mut state.lists)
    }
    /// Ends running scans early. For the end of the emulation.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// `wait` is the setting `deterministic_async_operations`.
    pub fn scan_tickets(self: &Arc<Self>, dirs: &UserDirs, bundle: &BundledCias, wait: bool) {
        self.scan(dirs, bundle, None, &[TICKETS], wait);
    }
    /// `game_card` is the file that stands for one.
    pub fn scan_titles(
        self: &Arc<Self>,
        dirs: &UserDirs,
        bundle: &BundledCias,
        game_card: Option<&Path>,
        media: MediaType,
        wait: bool,
    ) {
        self.scan(dirs, bundle, game_card, &[media as usize], wait);
    }
    pub fn scan_all(self: &Arc<Self>, dirs: &UserDirs, bundle: &BundledCias, game_card: Option<&Path>, wait: bool) {
        let all = [TICKETS, MediaType::Nand as usize, MediaType::Sdmc as usize, MediaType::GameCard as usize];
        self.scan(dirs, bundle, game_card, &all, wait);
    }

    fn scan(
        self: &Arc<Self>,
        dirs: &UserDirs,
        bundle: &BundledCias,
        game_card: Option<&Path>,
        lists: &[usize],
        wait: bool,
    ) {
        let sources =
            Sources { dirs: dirs.clone(), bundle: bundle.clone(), game_card: game_card.map(Path::to_path_buf) };
        let numbers = {
            let mut state = self.state.lock();
            state.pending += 1;
            lists.iter().map(|list| (*list, count(&mut state.newest[*list]))).collect::<Vec<_>>()
        };
        // Also if the scan panics, or everybody would wait for ever.
        let end = Ended(self.clone());
        let scan = move || {
            for (list, number) in numbers {
                if !end.0.stop.load(Ordering::Relaxed) {
                    end.0.fill(&sources, list, number);
                }
            }
            drop(end);
        };
        if wait {
            scan();
        } else if let Err(error) = std::thread::Builder::new().name("AM scan".into()).spawn(scan) {
            log::error!("Could not scan for titles: {error}");
        }
    }
    fn fill(&self, sources: &Sources, list: usize, number: u64) {
        let Sources { dirs, bundle, game_card } = sources;
        if list == TICKETS {
            let mut tickets = BTreeSet::from_iter(installed_tickets(dirs));
            for (title_id, _) in bundle.titles() {
                let is_known = tickets.range((title_id, 0)..=(title_id, u64::MAX)).next().is_some();
                if let Some(ticket) = bundle.ticket(title_id).filter(|_| !is_known) {
                    tickets.insert((title_id, ticket.ticket_id));
                }
            }
            self.store(list, number, |lists| lists.tickets = tickets);
            return;
        }
        let media = [MediaType::Nand, MediaType::Sdmc, MediaType::GameCard][list];
        let mut titles = match media {
            MediaType::GameCard => game_card.as_deref().and_then(game_card_title).into_iter().collect(),
            _ => scan_titles(dirs, media, &self.stop),
        };
        for (title_id, bundled) in bundle.titles() {
            if bundled == media && !titles.contains(&title_id) {
                titles.push(title_id);
            }
        }
        self.store(list, number, |lists| lists.titles[list] = titles);
    }
    fn store(&self, list: usize, number: u64, store: impl FnOnce(&mut Lists)) {
        let mut state = self.state.lock();
        if state.newest[list] == number {
            store(&mut state.lists);
        }
    }
}
fn count(number: &mut u64) -> u64 {
    *number += 1;
    *number
}

struct Ended(Arc<TitleLists>);
impl Drop for Ended {
    fn drop(&mut self) {
        self.0.state.lock().pending -= 1;
        self.0.filled.notify_all();
    }
}
