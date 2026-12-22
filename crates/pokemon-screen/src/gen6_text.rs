// SPDX-License-Identifier: GPL-3.0-only
//
// Based on PokeDaisy by Lidor Itzhari - https://pokedaisy.com
// (a port to Rust of its Gen 6 text and move reading, n3ds/Gen6Text.kt and N3dsLayout.kt:
// the archives, the files' numbers and the text's cipher. See ../NOTICE.)

//! What the battle buttons say, read from the player's own game: the moves' names, their types
//! and the types' names, in the save's language. Nothing of the game is kept in the app, and a
//! hack that renames or retypes moves shows its own.

/// where a Gen 6 game keeps its text and its moves in its files, and the save's language in
/// memory.
pub struct Rom {
    /// the save's trainer block, whose byte at LANGUAGE_AT is the language the game was started in.
    pub trainer: u32,
    /// the text archive of each language: (the save's language, the archive's number under a/0/7).
    text_archives: [(u8, u8); 7],
    /// the text archive's files of the moves' and the types' names.
    move_names: usize,
    kind_names: usize,
    /// the archive of the moves' records, and whether its first file packs them all.
    moves: &'static str,
    moves_packed: bool,
    /// the archive of the species' Mega Evolutions, a file a species.
    mega_evolutions: &'static str,
}

pub const LANGUAGE_AT: u32 = 0x2D;
const ENGLISH: u8 = 2;

/// X and Y (their 1.5 update, and X Legacy and Y Legacy built on it, keep the files; the trainer
/// block is 0x10 further).
pub const XY: Rom = Rom {
    trainer: 0x08C7_9C2C,
    text_archives: [(1, 3), (2, 4), (3, 5), (4, 6), (5, 7), (7, 8), (8, 9)],
    move_names: 13,
    kind_names: 17,
    moves: "a/2/1/2",
    moves_packed: false,
    mega_evolutions: "a/2/1/6",
};
pub const XY_UPDATED: Rom = Rom { trainer: XY.trainer + 0x10, ..XY };

/// Omega Ruby and Alpha Sapphire.
pub const ORAS: Rom = Rom {
    trainer: 0x08C7_D350,
    text_archives: [(1, 2), (2, 3), (3, 4), (4, 5), (5, 6), (7, 7), (8, 8)],
    move_names: 14,
    kind_names: 18,
    moves: "a/1/8/9",
    moves_packed: true,
    mega_evolutions: "a/1/9/3",
};
/// Omega Ruby and Alpha Sapphire 1.4: the same files, the trainer block moved.
pub const ORAS_UPDATED: Rom = Rom { trainer: 0x08C8_1340, ..ORAS };

fn u16_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn u32_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// a GARC archive's files, each one's first sub-file, in order. none when it is no GARC.
fn garc_files(archive: &[u8]) -> Option<Vec<&[u8]>> {
    if archive.get(..4)? != b"CRAG" {
        return None;
    }
    let data = u32_at(archive, 0x10)?;
    let mut at = u32_at(archive, 4)?;
    if archive.get(at..at + 4)? != b"OTAF" {
        return None;
    }
    at += u32_at(archive, at + 4)?;
    if archive.get(at..at + 4)? != b"BTAF" {
        return None;
    }
    let count = u32_at(archive, at + 8)?;
    at += 12;
    let mut files = Vec::new();
    for _ in 0..count {
        let sub_files = u32_at(archive, at)?;
        at += 4;
        let mut first: &[u8] = &[];
        for sub_file in 0..sub_files.count_ones() {
            if sub_file == 0 {
                first = archive.get(data + u32_at(archive, at)?..data + u32_at(archive, at + 4)?)?;
            }
            at += 12;
        }
        files.push(first);
    }
    Some(files)
}

/// a packed file's parts: a count at +2, then one more offset than parts, from the file's start.
fn packed(file: &[u8]) -> Option<Vec<&[u8]>> {
    let count = u16_at(file, 2)?;
    (0..count).map(|part| file.get(u32_at(file, 4 + part * 4)?..u32_at(file, 8 + part * 4)?)).collect()
}

/// the text's cipher: each line is XORed with a key that starts at LINE_KEY, grows by LINE_STEP
/// a line and turns three bits a letter.
const LINE_KEY: u16 = 0x7C89;
const LINE_STEP: u16 = 0x2983;
/// a letter that begins one of the game's variables: a count of words follows, then the words.
const VARIABLE: u16 = 0x10;

/// a text file's lines, the game's variables left out.
fn text_lines(file: &[u8]) -> Option<Vec<String>> {
    let count = u16_at(file, 2)?;
    let base = u32_at(file, 0x0C)?;
    let mut key = LINE_KEY;
    let mut lines = Vec::with_capacity(count);
    for line in 0..count {
        let start = base + u32_at(file, base + 4 + line * 8)?;
        let length = u16_at(file, base + 8 + line * 8)?;
        let mut letter_key = key;
        let mut letters = Vec::with_capacity(length);
        for letter in 0..length {
            letters.push(u16_at(file, start + letter * 2)? as u16 ^ letter_key);
            letter_key = letter_key.rotate_left(3);
        }
        key = key.wrapping_add(LINE_STEP);
        let mut text = Vec::new();
        let mut at = 0;
        while at < letters.len() && letters[at] != 0 {
            if letters[at] == VARIABLE {
                at += 2 + letters.get(at + 1).copied().unwrap_or(0) as usize;
            } else {
                text.push(letters[at]);
                at += 1;
            }
        }
        lines.push(String::from_utf16_lossy(&text));
    }
    Some(lines)
}

/// the moves' names and types and the types' names, by the games' numbers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MoveText {
    names: Vec<String>,
    kinds: Vec<u8>,
    kind_names: Vec<String>,
}

impl MoveText {
    /// a move's name, its type's number and its type's name. none for a move the game lacks.
    pub fn of(&self, a_move: u16) -> Option<(&str, usize, &str)> {
        let name = self.names.get(a_move as usize).filter(|name| !name.is_empty())?;
        let kind = *self.kinds.get(a_move as usize)? as usize;
        Some((name, kind, self.kind_names.get(kind)?))
    }
}

impl Rom {
    /// the game's move text in the save's language (English for one the game has no text of).
    /// read gives a file of the game's by its path. an error says what could not be read.
    pub fn move_text(&self, language: u8, read: impl Fn(&str) -> Option<Vec<u8>>) -> Result<MoveText, String> {
        let archive_of = |language: u8| self.text_archives.iter().find(|(of, _)| *of == language).map(|(_, archive)| *archive);
        let archive = archive_of(language).or(archive_of(ENGLISH)).expect("every Gen 6 game has English text");
        let path = format!("a/0/7/{archive}");
        let text = read(&path).ok_or_else(|| format!("the game has no text archive {path}"))?;
        let files = garc_files(&text).ok_or_else(|| format!("{path} is no GARC archive"))?;
        let lines = |file: usize| files.get(file).and_then(|file| text_lines(file)).ok_or_else(|| format!("{path} has no text file {file}"));
        let records = read(self.moves).ok_or_else(|| format!("the game has no move archive {}", self.moves))?;
        let records = garc_files(&records).ok_or_else(|| format!("{} is no GARC archive", self.moves))?;
        let records = match self.moves_packed {
            true => records.first().and_then(|file| packed(file)).ok_or_else(|| format!("{}'s moves are not packed", self.moves))?,
            false => records,
        };
        // a move's record begins with its type
        let kinds = records.iter().map(|record| record.first().copied().unwrap_or(0)).collect();
        Ok(MoveText { names: lines(self.move_names)?, kinds, kind_names: lines(self.kind_names)? })
    }

    /// the species that have a Mega Evolution in this game, in order. a species' file lists its
    /// Mega Evolutions, eight bytes each: the form, the way to it (0 for none), what that needs.
    pub fn mega_species(&self, read: impl Fn(&str) -> Option<Vec<u8>>) -> Result<Vec<u16>, String> {
        const ENTRY_BYTES: usize = 8;
        const ENTRY_WAY: usize = 2;
        let path = self.mega_evolutions;
        let archive = read(path).ok_or_else(|| format!("the game has no Mega Evolution archive {path}"))?;
        let files = garc_files(&archive).ok_or_else(|| format!("{path} is no GARC archive"))?;
        let has_one = |file: &&[u8]| file.chunks_exact(ENTRY_BYTES).any(|entry| entry[ENTRY_WAY..ENTRY_WAY + 2] != [0, 0]);
        Ok(files.iter().enumerate().filter(|(_, file)| has_one(file)).map(|(species, _)| species as u16).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a text file of these lines, ciphered as the games do.
    fn text_file(lines: &[&[u16]]) -> Vec<u8> {
        let base = 0x10;
        let mut file = vec![0u8; base];
        file[2..4].copy_from_slice(&(lines.len() as u16).to_le_bytes());
        file[0x0C..0x10].copy_from_slice(&(base as u32).to_le_bytes());
        let mut table = vec![0u8; 4 + lines.len() * 8];
        let mut letters = Vec::new();
        let mut key = LINE_KEY;
        for (index, line) in lines.iter().enumerate() {
            let start = (table.len() + letters.len()) as u32;
            table[4 + index * 8..8 + index * 8].copy_from_slice(&start.to_le_bytes());
            table[8 + index * 8..10 + index * 8].copy_from_slice(&(line.len() as u16).to_le_bytes());
            let mut letter_key = key;
            for letter in *line {
                letters.extend((letter ^ letter_key).to_le_bytes());
                letter_key = letter_key.rotate_left(3);
            }
            key = key.wrapping_add(LINE_STEP);
        }
        file.extend(table);
        file.extend(letters);
        file
    }

    /// a GARC archive of these files, one sub-file each.
    fn garc(files: &[Vec<u8>]) -> Vec<u8> {
        let mut archive = vec![0u8; 0x1C];
        archive[..4].copy_from_slice(b"CRAG");
        archive[4..8].copy_from_slice(&0x1Cu32.to_le_bytes());
        archive.extend(b"OTAF");
        archive.extend(8u32.to_le_bytes());
        archive.extend(b"BTAF");
        archive.extend(0u32.to_le_bytes());
        archive.extend((files.len() as u32).to_le_bytes());
        let mut start = 0u32;
        for file in files {
            archive.extend(1u32.to_le_bytes());
            archive.extend(start.to_le_bytes());
            archive.extend((start + file.len() as u32).to_le_bytes());
            archive.extend((file.len() as u32).to_le_bytes());
            start += file.len() as u32;
        }
        let data = archive.len() as u32;
        archive[0x10..0x14].copy_from_slice(&data.to_le_bytes());
        files.iter().for_each(|file| archive.extend(file));
        archive
    }

    fn utf16(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn a_moves_text_comes_from_the_games_files_in_the_saves_language() {
        let rom = Rom { trainer: 0, text_archives: [(1, 3), (2, 4), (3, 5), (4, 6), (5, 7), (7, 8), (8, 9)], move_names: 1, kind_names: 0, moves: "moves", moves_packed: false, mega_evolutions: "megas" };
        let text = |names: [&str; 3]| {
            let names: Vec<Vec<u16>> = names.iter().map(|name| utf16(name)).collect();
            let kinds = [utf16("Normale"), utf16("Lotta")];
            garc(&[text_file(&kinds.iter().map(Vec::as_slice).collect::<Vec<_>>()), text_file(&names.iter().map(Vec::as_slice).collect::<Vec<_>>())])
        };
        let read = |path: &str| match path {
            "a/0/7/6" => Some(text(["", "Botta", "Colpokarate"])),
            "a/0/7/4" => Some(text(["", "Pound", "Karate Chop"])),
            "moves" => Some(garc(&[vec![0; 36], vec![0; 36], vec![1; 36]])),
            _ => None,
        };
        let italian = rom.move_text(4, read).unwrap();
        assert_eq!(italian.of(2), Some(("Colpokarate", 1, "Lotta")));
        assert_eq!(italian.of(1), Some(("Botta", 0, "Normale")));
        // no move 0, none past the game's last
        assert_eq!((italian.of(0), italian.of(3)), (None, None));
        // a language the game has no text of reads English
        assert_eq!(rom.move_text(9, read).unwrap().of(2).unwrap().0, "Karate Chop");
        assert!(rom.move_text(3, read).unwrap_err().contains("a/0/7/5"));
    }

    #[test]
    fn a_lines_variables_are_left_out() {
        let line: Vec<u16> = "PP ".encode_utf16().chain([VARIABLE, 2, 0x0100, 7]).chain("!".encode_utf16()).chain([0, 0x41]).collect();
        assert_eq!(text_lines(&text_file(&[&line])).unwrap(), ["PP !"]);
    }

    #[test]
    fn packed_moves_are_split_at_their_offsets() {
        let mut file = vec![0u8; 4 + 12];
        file[2..4].copy_from_slice(&2u16.to_le_bytes());
        for (index, offset) in [16u32, 18, 21].into_iter().enumerate() {
            file[4 + index * 4..8 + index * 4].copy_from_slice(&offset.to_le_bytes());
        }
        file.extend([9, 9, 10, 10, 10]);
        assert_eq!(packed(&file).unwrap(), [&[9u8, 9][..], &[10, 10, 10]]);
    }
}
