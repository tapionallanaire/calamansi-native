// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/system_titles.cpp and src/core/nus_download.cpp. Copyright Citra / Azahar Emulator
// Project contributors.
//! Unit `core-root-system-titles`: System title tables and Nintendo update-server download.
//!
//! Which system titles a console has, per region and model, and their download from the update server.
//!
//! Regions are numbers: Japan, USA, Europe, Australia, China, Korea, Taiwan. Australia has the titles of Europe.

mod table;

use crate::am_install;
use cal3ds_common::files::{self, UserDirs};
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::title_paths;
use std::path::PathBuf;
use std::time::Duration;
use table::CATEGORIES;

const REGIONS: u32 = 7;
const CHINA: u32 = 4;
const TAIWAN: u32 = 6;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SystemTitleSet {
    Minimal,
    Old3ds,
    New3ds,
}
impl SystemTitleSet {
    const fn bit(self) -> u8 {
        1 << self as u8
    }
}
const MINIMAL: u8 = SystemTitleSet::Minimal.bit();
const OLD: u8 = SystemTitleSet::Old3ds.bit();
const NEW: u8 = SystemTitleSet::New3ds.bit();
const BOTH: u8 = OLD | NEW;

struct Category {
    name: &'static str,
    high: u32,
    titles: &'static [Title],
}
struct Title {
    name: &'static str,
    /// Bits of [`SystemTitleSet`].
    sets: u8,
    /// The lower half of the title id in each region. 0 where the title does not exist.
    lows: [u32; REGIONS as usize],
}
impl Title {
    fn low(&self, region: u32) -> Option<u32> {
        self.lows.get(region as usize).copied().filter(|low| *low != 0)
    }
}

fn join(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}
/// The titles of a region, with their ids.
fn titles_in(region: u32) -> impl Iterator<Item = (u64, &'static Category, &'static Title)> {
    CATEGORIES.iter().flat_map(move |category| {
        let titles = category.titles.iter();
        titles.filter_map(move |title| Some((join(category.high, title.low(region)?), category, title)))
    })
}

/// `GetSystemTitleIds`. Empty for a region that does not exist.
pub fn title_ids(set: SystemTitleSet, region: u32) -> Vec<u64> {
    titles_in(region).filter(|(.., title)| title.sets & set.bit() != 0).map(|(id, ..)| id).collect()
}
/// `GetHomeMenuTitleId`.
pub fn home_menu_id(region: u32) -> Option<u64> {
    const LOWS: [u32; REGIONS as usize] = [0x8202, 0x8F02, 0x9802, 0x9802, 0xA102, 0xA902, 0xB102];
    LOWS.get(region as usize).map(|low| join(0x0004_0030, *low))
}
/// `GetHomeMenuNcchPath`. The file need not be there: a HOME Menu that is not installed has a path too.
pub fn home_menu_path(dirs: &UserDirs, region: u32) -> Option<PathBuf> {
    let path = title_paths::content_path(dirs, MediaType::Nand, home_menu_id(region)?, 0, false);
    // Metadata without contents.
    (!path.as_os_str().is_empty()).then_some(path)
}
/// `GetSystemTitleRegion`: the first region with this title, so Japan for one that all regions have and Europe for one of
/// Australia. The C++ finds the gaps of its table too: there the lower half 0 is a title of the first region that lacks one.
pub fn region_of(title_id: u64) -> Option<u32> {
    let category = CATEGORIES.iter().find(|category| category.high == (title_id >> 32) as u32)?;
    let low = Some(title_id as u32);
    category.titles.iter().find_map(|title| (0..REGIONS).find(|region| title.low(*region) == low))
}

/// `AreSystemTitlesInstalled`: whether some region has all titles of an Old 3DS, and of a New 3DS.
pub fn installed(dirs: &UserDirs) -> (bool, bool) {
    // Stops at the first title that is missing. The C++ looks for all titles of all regions.
    let is_complete = |region: u32, set: SystemTitleSet| {
        titles_in(region).filter(|(.., title)| title.sets & set.bit() != 0).all(|(id, category, title)| {
            let is_there = files::exists(&title_paths::metadata_path(dirs, MediaType::Nand, id, false));
            if !is_there {
                log::debug!("{set:?}, region {region}: {}, {} ({id:016X}) not found", category.name, title.name);
            }
            is_there
        })
    };
    let old = (0..REGIONS).find(|region| is_complete(*region, SystemTitleSet::Old3ds));
    // There is no New 3DS for China and Taiwan. As in the C++, only the first complete region counts for this.
    let new =
        matches!(old, Some(CHINA | TAIWAN)) || (0..REGIONS).any(|region| is_complete(region, SystemTitleSet::New3ds));
    (old.is_some(), new)
}
/// `UninstallSystemFiles`, in all regions. The titles that both models have go with those of the Old 3DS: for the New 3DS
/// only its own are deleted. Nothing happens for [`SystemTitleSet::Minimal`]. Save data stays.
pub fn uninstall(dirs: &UserDirs, set: SystemTitleSet) {
    let is_meant = |title: &Title| match set {
        SystemTitleSet::Minimal => false,
        SystemTitleSet::Old3ds => title.sets & OLD != 0,
        SystemTitleSet::New3ds => title.sets & BOTH == NEW,
    };
    for (id, ..) in (0..REGIONS).flat_map(titles_in).filter(|(.., title)| is_meant(title)) {
        // Most are not there: nobody has all regions.
        let _ = am_install::uninstall(dirs, MediaType::Nand, id);
    }
}

/// `nus_download`: one file of the update server. `path` starts with a slash. Blocks until the file is there.
pub fn download(path: &str) -> Option<Vec<u8>> {
    download_from("http://nus.cdn.c.shop.nintendowifi.net", path)
}
fn download_from(host: &str, path: &str) -> Option<Vec<u8>> {
    // What the HTTP library of the C++ does if it is not told otherwise.
    const CONNECT_TIMEOUT: Duration = Duration::from_secs(300);
    const TIMEOUT: Duration = Duration::from_secs(5);
    const MAX_REDIRECTS: u32 = 20;

    let url = format!("{host}{path}");
    // Without the slash the path would become a part of the host name.
    if !path.starts_with('/') {
        log::error!("Invalid URL {url}");
        return None;
    }
    let agent = cal3ds_net::http_config()
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(TIMEOUT))
        .timeout_per_read(Some(TIMEOUT))
        .timeout_per_write(Some(TIMEOUT))
        .max_redirects(MAX_REDIRECTS)
        .http_status_as_error(false)
        .build()
        .new_agent();
    let failed = |error: ureq::Error| log::error!("GET to {url} failed: {error}");
    let mut response = agent.get(&url).call().map_err(failed).ok()?;
    let status = response.status().as_u16();
    // A redirection that is still here leads nowhere.
    if status > 300 {
        log::error!("GET to {url} returned error status code: {status}");
        return None;
    }
    if !response.headers().contains_key("content-type") {
        log::error!("GET to {url} returned no content");
        return None;
    }
    // Contents of titles are larger than the 10 MiB that `ureq` reads by itself.
    response.body_mut().with_config().limit(u64::MAX).read_to_vec().map_err(failed).ok()
}

#[cfg(test)]
mod tests;
