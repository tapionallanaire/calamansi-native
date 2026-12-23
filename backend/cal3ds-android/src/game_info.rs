// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/android/app/src/main/jni/game_info.cpp and
// org/citra/citra_emu/utils/GameMetadataCache.kt. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `rf-delta-jni-session`: Session glue: boot order, pause, save-state slots, game info, cheats and multiplayer bridges, metadata cache.
//!
//! What the game list shows, read once and cached by path, size and time.

use cal3ds_common::files::{self, UserDirs};
use cal3ds_core::loader;
use cal3ds_fs::LoadError;
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::smdh::Smdh;
use cal3ds_fs::title_paths;
use cal3ds_hle::fs::installed_on;
use cal3ds_hle::loader_api::FileType;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Clone, Debug, PartialEq)]
pub struct GameInfo {
    pub path: PathBuf,
    /// 0 for homebrew.
    pub title_id: u64,
    /// The long one in English. Empty without an icon file, and then the app shows the name of the file.
    pub title: String,
    pub company: String,
    /// Bit 0 Japan, then North America, Europe, Australia, China, Korea, Taiwan. See [`Self::regions_text`].
    pub regions: u32,
    pub kind: FileType,
    pub compressed: bool,
    pub bundled: bool,
    /// 48x48, RGB565. Empty if there is none.
    pub icon: Vec<u16>,
    pub new_3ds_only: bool,
    pub encrypted: bool,
    /// Update and DLC packages are files too, but no games. Of an encrypted file nobody knows, so it says no.
    pub executable: bool,
    /// The HOME menu shows it. Some titles of the system are hidden.
    pub visible: bool,
}

const REGIONS: [&str; 7] = ["Japan", "North America", "Europe", "Australia", "China", "Korea", "Taiwan"];

impl GameInfo {
    /// The names of the regions with `|` between them, as the app expects them.
    pub fn regions_text(&self) -> String {
        if self.icon.is_empty() {
            return String::new();
        }
        let names: Vec<_> =
            (0..).zip(REGIONS).filter(|(bit, _)| (self.regions >> bit) & 1 != 0).map(|(_, n)| n).collect();
        match names.len() {
            0 => "Invalid region".into(),
            7 => "Region free".into(),
            _ => names.join("|"),
        }
    }
    /// `NCSD (Z)` and so on.
    pub fn kind_text(&self) -> &'static str {
        loader::type_name(self.kind, self.compressed, self.bundled)
    }
    pub fn is_system_title(&self) -> bool {
        is_system_title(self.title_id)
    }
    /// Whether it can be put into the card slot, for the HOME menu.
    pub fn is_insertable(&self) -> bool {
        self.kind == FileType::Cci
    }
}

pub fn is_system_title(title_id: u64) -> bool {
    title_id >> 32 == 0x0004_0010
}

/// An error for a file that is no title. An encrypted one is a title.
pub fn read(path: &Path, dirs: &UserDirs) -> io::Result<GameInfo> {
    let failed = |error: LoadError| io::Error::new(io::ErrorKind::InvalidData, format!("{error:?}"));
    let mut loader = loader::open(path, dirs).map_err(failed)?;
    let title_id = match loader.program_id() {
        // 3DSX and ELF have none.
        Err(LoadError::NotImplemented) => 0,
        other => other.map_err(failed)?,
    };
    // The icon of an update that is installed goes first: it is the newer one.
    let icon = loader.icon(true);
    let encrypted = matches!(icon, Err(LoadError::Encrypted));
    let smdh = icon.ok().and_then(|icon| Smdh::new(&icon));
    const ENGLISH: u8 = 1;
    let text = |get: fn(&Smdh, u8) -> String| smdh.as_ref().map(|smdh| get(smdh, ENGLISH)).unwrap_or_default();
    let (compressed, bundled) = loader::file_info(path).map_or((false, false), |info| (info.compressed, info.bundled));
    Ok(GameInfo {
        path: path.to_owned(),
        title_id,
        title: text(Smdh::long_title),
        company: text(Smdh::publisher),
        regions: smdh.iter().flat_map(Smdh::regions).fold(0, |bits, region| bits | (1 << region as u32)),
        kind: loader.file_type(),
        compressed,
        bundled,
        new_3ds_only: loader.is_new_3ds_exclusive() || smdh.as_ref().is_some_and(Smdh::is_new_3ds_exclusive),
        encrypted,
        executable: loader.is_executable().unwrap_or(false),
        visible: smdh.as_ref().is_some_and(|smdh| smdh.flags() & 1 != 0),
        icon: smdh.map(|smdh| smdh.icon(true)).unwrap_or_default(),
    })
}

/// Whether a game goes into the list, for one after the other: a title once and a file once, but each installed one.
pub fn shown_once(dirs: &UserDirs) -> impl FnMut(&GameInfo) -> bool {
    let (mut titles, mut paths) = (HashSet::new(), HashSet::new());
    move |game| {
        paths.insert(game.path.clone())
            && (installed_on(dirs, &game.path).is_some() || game.title_id == 0 || titles.insert(game.title_id))
    }
}

/// When the answer was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    size: u64,
    /// Milliseconds since 1970.
    modified: u64,
    /// Of the installed update, see [`update_stamp`].
    update: u64,
}
#[derive(Clone, Debug, PartialEq)]
struct Entry {
    stamp: Stamp,
    game: GameInfo,
}

/// For one look through the library: what nobody asked for between [`Self::open`] and [`Self::store`] is not there any more,
/// and is left out of the file.
///
/// The app shows [`Self::games`] at once when it starts, and what the scan says after it.
pub struct MetadataCache {
    file: PathBuf,
    /// As the file has it, in its order.
    known: Vec<Entry>,
    places: HashMap<PathBuf, usize>,
    found: Vec<Entry>,
    asked: HashSet<PathBuf>,
}

impl MetadataCache {
    /// An unreadable cache is an empty one.
    pub fn open(file: &Path) -> Self {
        let data = files::read(file).unwrap_or_default();
        let known = decode(&data).unwrap_or_else(|| {
            if !data.is_empty() {
                log::warn!(target: "Frontend", "The list of games in {} cannot be read, making it anew", file.display());
            }
            Vec::new()
        });
        let places = known.iter().enumerate().map(|(place, entry)| (entry.game.path.clone(), place)).collect();
        Self { file: file.to_owned(), known, places, found: Vec::new(), asked: HashSet::new() }
    }

    /// What the last scan found. A title that is there twice is shown once, unless it is an installed one or homebrew.
    pub fn games(&self, dirs: &UserDirs) -> Vec<GameInfo> {
        let mut is_shown = shown_once(dirs);
        self.known.iter().map(|entry| &entry.game).filter(|game| is_shown(game)).cloned().collect()
    }

    pub fn get(&mut self, path: &Path, dirs: &UserDirs) -> io::Result<GameInfo> {
        let (size, modified) = std::fs::metadata(path).map_or((0, 0), |data| (data.len(), modified(&data)));
        self.get_known(path, size, modified, dirs)
    }
    /// [`Self::get`] for a caller that knows size and time (milliseconds since 1970), as Android's list of a folder has
    /// them. A `content://` file has no time here, and is read each time without this. 0 is not known.
    pub fn get_known(&mut self, path: &Path, size: u64, modified: u64, dirs: &UserDirs) -> io::Result<GameInfo> {
        let update = |title_id| update_stamp(dirs, title_id);
        let known = self.places.get(path).map(|&place| &self.known[place]).filter(|entry| {
            let now = Stamp { size, modified, update: update(entry.game.title_id) };
            size > 0 && modified > 0 && entry.stamp == now
        });
        let entry = match known {
            Some(entry) => entry.clone(),
            None => {
                let game = read(path, dirs)?;
                Entry { stamp: Stamp { size, modified, update: update(game.title_id) }, game }
            }
        };
        let game = entry.game.clone();
        if size > 0 && modified > 0 && self.asked.insert(path.to_owned()) {
            self.found.push(entry);
        }
        Ok(game)
    }

    /// Only writes if something is different. Being killed meanwhile leaves the old file.
    pub fn store(&self) -> io::Result<()> {
        if self.found == self.known && files::exists(&self.file) {
            return Ok(());
        }
        let found = &self.found[..self.found.len().min(MOST_ENTRIES)];
        files::write_atomic(&self.file, &encode(found)?)
    }
}

fn modified(data: &std::fs::Metadata) -> u64 {
    let since = data.modified().ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    since.map_or(0, |time| time.as_millis() as u64)
}

/// Changes when an update of the title is installed, replaced or removed, as title and icon may come from it.
fn update_stamp(dirs: &UserDirs, title_id: u64) -> u64 {
    if title_id == 0 {
        return 0;
    }
    let folder = title_paths::content_folder(dirs, MediaType::Sdmc, title_paths::update_id(title_id));
    let mut found: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|file| {
            let data = file.metadata().ok().filter(std::fs::Metadata::is_file)?;
            Some((file.file_name(), data.len(), modified(&data)))
        })
        .collect();
    if found.is_empty() {
        return 0;
    }
    // A folder has no order.
    found.sort_unstable();
    // Kept in the file, so not std's hasher, which another compiler may change.
    let mix = |hash: u64, byte: u8| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3);
    found.iter().fold(0xCBF2_9CE4_8422_2325, |hash, (name, size, modified)| {
        let numbers = [*size, *modified].map(u64::to_le_bytes);
        name.as_encoded_bytes().iter().chain(numbers.as_flattened()).fold(hash, |hash, &byte| mix(hash, byte))
    })
}

/// Changes with the layout of the file, and with what [`read`] says of the same title.
const MAGIC: [u8; 8] = *b"CALGAME\x01";
const MOST_ENTRIES: usize = 10_000;
const ICON_PIXELS: usize = 48 * 48;
const KINDS: [FileType; 7] = [
    FileType::Unknown,
    FileType::Cci,
    FileType::Cxi,
    FileType::Cia,
    FileType::Elf,
    FileType::Threedsx,
    FileType::Artic,
];

fn encode(entries: &[Entry]) -> io::Result<Vec<u8>> {
    let mut out = MAGIC.to_vec();
    out.write_all(&(entries.len() as u32).to_le_bytes())?;
    for Entry { stamp, game } in entries {
        for number in [stamp.size, stamp.modified, stamp.update, game.title_id] {
            out.write_all(&number.to_le_bytes())?;
        }
        out.write_all(&game.regions.to_le_bytes())?;
        let flags = [game.compressed, game.bundled, game.new_3ds_only, game.encrypted, game.executable, game.visible];
        let flags = flags.iter().rev().fold(0, |bits, &on| (bits << 1) | u8::from(on));
        let kind = KINDS.iter().position(|&kind| kind == game.kind).unwrap_or(0);
        out.write_all(&[flags, kind as u8, u8::from(!game.icon.is_empty())])?;
        for text in [&*game.path.to_string_lossy(), &game.title, &game.company] {
            out.write_all(&(text.len() as u32).to_le_bytes())?;
            out.write_all(text.as_bytes())?;
        }
        game.icon.iter().try_for_each(|pixel| out.write_all(&pixel.to_le_bytes()))?;
    }
    Ok(out)
}

/// `None` for anything that [`encode`] does not write.
fn decode(mut data: &[u8]) -> Option<Vec<Entry>> {
    fn bytes<const N: usize>(data: &mut &[u8]) -> Option<[u8; N]> {
        let mut out = [0; N];
        data.read_exact(&mut out).ok()?;
        Some(out)
    }
    fn long(data: &mut &[u8]) -> Option<u64> {
        bytes(data).map(u64::from_le_bytes)
    }
    fn word(data: &mut &[u8]) -> Option<u32> {
        bytes(data).map(u32::from_le_bytes)
    }
    fn text(data: &mut &[u8]) -> Option<String> {
        let len = word(data)? as usize;
        let (text, rest) = data.split_at_checked(len)?;
        *data = rest;
        String::from_utf8(text.into()).ok()
    }

    let data = &mut data;
    if bytes(data)? != MAGIC {
        return None;
    }
    let count = word(data)? as usize;
    if count > MOST_ENTRIES {
        return None;
    }
    let mut entries = Vec::new();
    for _ in 0..count {
        let stamp = Stamp { size: long(data)?, modified: long(data)?, update: long(data)? };
        let (title_id, regions) = (long(data)?, word(data)?);
        let [flags, kind, has_icon] = bytes(data)?;
        let flag = |bit: u8| (flags >> bit) & 1 != 0;
        let kind = *KINDS.get(usize::from(kind))?;
        let (path, title, company) = (text(data)?.into(), text(data)?, text(data)?);
        let icon = match has_icon {
            0 => Vec::new(),
            _ => (0..ICON_PIXELS).map(|_| bytes(data).map(u16::from_le_bytes)).collect::<Option<_>>()?,
        };
        let game = GameInfo {
            path,
            title_id,
            title,
            company,
            regions,
            kind,
            compressed: flag(0),
            bundled: flag(1),
            icon,
            new_3ds_only: flag(2),
            encrypted: flag(3),
            executable: flag(4),
            visible: flag(5),
        };
        entries.push(Entry { stamp, game });
    }
    data.is_empty().then_some(entries)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, SystemTime};

    /// A folder that goes away with the value. `name` is for one test only.
    pub(crate) struct Folder(pub PathBuf);
    impl Folder {
        pub fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("cal3ds-session-{}-{name}", std::process::id()));
            _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        pub fn dirs(&self) -> UserDirs {
            UserDirs::new(self.0.join("user"))
        }
        pub fn put(&self, path: &str, data: &[u8]) -> PathBuf {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, data).unwrap();
            path
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            _ = fs::remove_dir_all(&self.0);
        }
    }

    fn put(data: &mut [u8], at: usize, bytes: &[u8]) {
        data[at..at + bytes.len()].copy_from_slice(bytes);
    }
    /// The title has all 0x80 characters of its field.
    fn long_name(name: &str) -> String {
        format!("{name:.<128}")
    }
    pub(crate) fn smdh(title: &str, regions: u32, flags: u32) -> Vec<u8> {
        let mut data = vec![0; Smdh::SIZE];
        put(&mut data, 0, b"SMDH");
        // English comes after Japanese. Short title, long title, publisher.
        for (at, text) in [(0x208, "short"), (0x288, title), (0x388, "Maker é")] {
            for (i, unit) in text.encode_utf16().enumerate() {
                put(&mut data, at + i * 2, &unit.to_le_bytes());
            }
        }
        put(&mut data, 0x2018, &regions.to_le_bytes());
        put(&mut data, 0x2028, &flags.to_le_bytes());
        put(&mut data, 0x24C0, &0xF800u16.to_le_bytes());
        data
    }
    /// An NCCH without code. `executable` is a bit of its header, and so is `encrypted`.
    pub(crate) fn ncch(title_id: u64, icon: &[u8], executable: bool, encrypted: bool) -> Vec<u8> {
        let mut files = vec![0; 0x200];
        put(&mut files, 0, b"icon");
        put(&mut files, 12, &(icon.len() as u32).to_le_bytes());
        files.extend(icon);
        files.resize(files.len().next_multiple_of(0x200), 0);
        let units = |len: usize| (len as u32 / 0x200).to_le_bytes();
        let mut data = vec![0; 0xA00];
        put(&mut data, 0x100, b"NCCH");
        put(&mut data, 0x104, &units(0xA00 + files.len()));
        put(&mut data, 0x108, &title_id.to_le_bytes());
        put(&mut data, 0x118, &title_id.to_le_bytes());
        put(&mut data, 0x150, b"CTR-P-TEST");
        put(&mut data, 0x180, &0x400u32.to_le_bytes());
        put(&mut data, 0x18D, &[if executable { 0b11 } else { 0b01 }, 0, if encrypted { 0 } else { 4 }]);
        put(&mut data, 0x1A0, &5u32.to_le_bytes());
        put(&mut data, 0x1A4, &units(files.len()));
        put(&mut data, 0x200 + 0x1C8, &title_id.to_le_bytes());
        put(&mut data, 0x200 + 0x200, &title_id.to_le_bytes());
        data.extend(files);
        data
    }
    pub(crate) fn ncsd(ncch: &[u8]) -> Vec<u8> {
        let mut data = vec![0; 0x4000];
        put(&mut data, 0x100, b"NCSD");
        put(&mut data, 0x120, &0x20u32.to_le_bytes());
        put(&mut data, 0x124, &(ncch.len() as u32 / 0x200).to_le_bytes());
        data.extend(ncch);
        data
    }
    pub(crate) const TITLE: u64 = 0x0004_0000_0012_3400;

    #[test]
    fn a_game_card() {
        let folder = Folder::new("card");
        let name = long_name("A title");
        let path = folder.put("a.cci", &ncsd(&ncch(TITLE, &smdh(&name, 0b10_0110, 0x1001), true, false)));
        let game = read(&path, &folder.dirs()).unwrap();
        assert_eq!((game.title_id, &game.title, &*game.company), (TITLE, &name, "Maker é"));
        assert_eq!((game.regions, game.regions_text().as_str()), (0b10_0110, "North America|Europe|Korea"));
        assert_eq!((game.kind_text(), game.is_insertable(), game.is_system_title()), ("NCSD", true, false));
        assert_eq!((game.new_3ds_only, game.encrypted, game.executable, game.visible), (true, false, true, true));
        assert_eq!((game.icon.len(), game.icon[0], game.icon[1]), (48 * 48, 0xF800, 0));

        let text = |regions| GameInfo { regions, ..game.clone() }.regions_text();
        assert_eq!((text(0x7F), text(0), text(0x40)), ("Region free".into(), "Invalid region".into(), "Taiwan".into()));
        assert_eq!(text(0x7FFF_FFFF & 0x7F), "Region free");
    }

    #[test]
    fn files_that_are_not_all_there() {
        let folder = Folder::new("partly");
        let dirs = folder.dirs();
        // Without an icon there is no name and no region.
        let system = 0x0004_0010_0002_0000;
        let game = read(&folder.put("a.app", &ncch(system, &[], false, false)), &dirs).unwrap();
        assert_eq!((&*game.title, &*game.company, &*game.regions_text(), game.icon.len()), ("", "", "", 0));
        assert_eq!((game.kind_text(), game.is_insertable(), game.is_system_title()), ("NCCH", false, true));
        assert!(!game.executable && !game.encrypted && !game.visible);
        // The number of an encrypted title can be read.
        let game = read(&folder.put("b.cxi", &ncch(TITLE, &smdh("x", 1, 0), true, true)), &dirs).unwrap();
        assert_eq!((game.title_id, game.encrypted, &*game.title), (TITLE, true, ""));
        // Homebrew has no number.
        let game = read(&folder.put("c.3dsx", &crate::session::tests::homebrew()), &dirs).unwrap();
        assert_eq!((game.title_id, game.kind_text(), game.executable), (0, "3DSX", true));

        for (name, data) in [("d.txt", &b"text"[..]), ("e.cia", b"no"), ("f.cci", b"")] {
            assert!(read(&folder.put(name, data), &dirs).is_err(), "{name}");
        }
        assert!(read(&folder.0.join("nothing"), &dirs).is_err());
    }

    #[test]
    fn the_cache_reads_a_file_once() {
        let folder = Folder::new("cache");
        let dirs = folder.dirs();
        let cache = folder.0.join("cache/games.bin");
        let image = |title: &str| ncch(TITLE, &smdh(title, 1, 1), true, false);
        let (path, bare) = (folder.put("a.cxi", &image("one")), folder.put("b.app", &ncch(5, &[], false, false)));
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let set_time = |time| fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
        set_time(time);

        let mut first = MetadataCache::open(&cache);
        assert!(first.games(&dirs).is_empty());
        let games = [first.get(&path, &dirs).unwrap(), first.get(&bare, &dirs).unwrap()];
        assert_eq!(first.get(&path, &dirs).unwrap(), games[0]);
        assert_eq!(games[0], read(&path, &dirs).unwrap());
        first.store().unwrap();
        assert_eq!(MetadataCache::open(&cache).games(&dirs), games);

        // Another content with the same size and time goes unnoticed, which shows that the file is not read.
        fs::write(&path, image("two")).unwrap();
        set_time(time);
        let title = |cache: &mut MetadataCache| cache.get(&path, &dirs).unwrap().title;
        let mut second = MetadataCache::open(&cache);
        assert_eq!(title(&mut second), "one");
        // The time of the file, then its size.
        set_time(time + Duration::from_secs(1));
        assert_eq!(title(&mut MetadataCache::open(&cache)), "two");
        set_time(time);
        let known = |size, modified| MetadataCache::open(&cache).get_known(&path, size, modified, &dirs).unwrap().title;
        let (size, modified) = (image("one").len() as u64, 1_700_000_000_000);
        assert_eq!((known(size, modified), known(size + 1, modified)), ("one".into(), "two".into()));
        assert_eq!((known(0, modified), known(size, 0)), ("two".into(), "two".into()), "not known");

        // An update brings another title. Without its files the old one is right again.
        let update = title_paths::content_folder(&dirs, MediaType::Sdmc, title_paths::update_id(TITLE));
        fs::create_dir_all(&update).unwrap();
        assert_eq!(title(&mut MetadataCache::open(&cache)), "one", "an empty folder is no update");
        fs::write(update.join("00000000.app"), "x").unwrap();
        assert_eq!(title(&mut MetadataCache::open(&cache)), "two");
        fs::remove_dir_all(&update).unwrap();
        assert_eq!(title(&mut MetadataCache::open(&cache)), "one");

        // What was not found again is gone, and nothing is written if all is the same.
        second.store().unwrap();
        assert_eq!(MetadataCache::open(&cache).games(&dirs), games[..1]);
        fs::File::options().write(true).open(&cache).unwrap().set_modified(time).unwrap();
        let mut same = MetadataCache::open(&cache);
        same.get(&path, &dirs).unwrap();
        same.store().unwrap();
        assert_eq!(fs::metadata(&cache).unwrap().modified().unwrap(), time);
        fs::remove_file(&cache).unwrap();
        same.store().unwrap();
        assert!(cache.exists());
        // An error is not kept.
        assert!(same.get(&folder.put("bad.txt", b"bad"), &dirs).is_err());
        assert_eq!(same.found.len(), 1);
    }

    #[test]
    fn a_damaged_cache_is_an_empty_one() {
        let folder = Folder::new("damaged");
        let game = |path: &str, title_id, icon: Vec<u16>| GameInfo {
            path: path.into(),
            title_id,
            title: "ポケモン".into(),
            company: "𝄞".into(),
            regions: 0x55,
            kind: FileType::Cci,
            compressed: true,
            bundled: false,
            icon,
            new_3ds_only: true,
            encrypted: false,
            executable: true,
            visible: false,
        };
        let stamp = Stamp { size: 1 << 40, modified: 2, update: u64::MAX };
        let entries: Vec<_> =
            [game("a", 1, (0..2304).collect()), game("b", 1, vec![]), game("c", 0, vec![]), game("d", 0, vec![])]
                .map(|game| Entry { stamp, game })
                .into();
        let data = encode(&entries).unwrap();
        assert_eq!(decode(&data).unwrap(), entries);
        let file = folder.put("cache", &data);
        let paths: Vec<_> =
            MetadataCache::open(&file).games(&folder.dirs()).into_iter().map(|game| game.path).collect();
        assert_eq!(paths, ["a", "c", "d"].map(PathBuf::from), "a title once, homebrew each time");

        for len in (0..data.len()).step_by(7).chain([data.len() - 1]) {
            assert!(decode(&data[..len]).is_none(), "{len}");
        }
        assert!(decode(&[&data[..], &[0]].concat()).is_none());
        for at in [0, 7, 8, 11, 8 + 4 + 36 + 1] {
            let mut data = data.clone();
            data[at] = 0xFE;
            assert!(decode(&data).is_none(), "{at}");
        }
        assert!(MetadataCache::open(&folder.put("cache", &data[..99])).games(&folder.dirs()).is_empty());
        // A length that is larger than memory.
        let mut long = data;
        put(&mut long, 8 + 4 + 36 + 3, &[0xFF; 4]);
        assert!(decode(&long).is_none());
    }
}
