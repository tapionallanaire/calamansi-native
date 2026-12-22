// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads settings files as inih does, the parser of the C++ program, and changes one value in them.
//!
//! inih splits lines of more than 199 bytes, and what is left over becomes a line of its own. That cuts long lists of
//! mods and is not ported.

use crate::logging::diagnostics::leading_number;

const BYTE_ORDER_MARK: char = '\u{feff}';

/// The values of a file in its order.
#[derive(Default)]
pub struct Ini {
    entries: Vec<Entry>,
}

struct Entry {
    section: String,
    key: String,
    value: String,
}

/// One line. The texts are parts of it.
enum Line<'a> {
    Blank,
    /// A comment, or nothing that inih understands.
    Other,
    Section(&'a str),
    Value(&'a str, &'a str),
    /// An indented line, which goes on with the value before it.
    More(&'a str),
}

/// `isspace`
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t'..='\r')
}

/// Where one of `ends` is, or a `;` behind a space, which starts a comment.
fn find_end(text: &str, ends: &str) -> usize {
    let mut after_space = false;
    let end = text.find(|c| {
        let found = ends.contains(c) || (after_space && c == ';');
        after_space = is_space(c);
        found
    });
    end.unwrap_or(text.len())
}

fn without_comment(text: &str) -> &str {
    text[..find_end(text, "")].trim_matches(is_space)
}

impl<'a> Line<'a> {
    /// `in_value`: whether a value came before this line in its section.
    fn parse(line: &'a str, in_value: &mut bool) -> Self {
        let text = line.trim_matches(is_space);
        if text.is_empty() {
            return Self::Blank;
        }
        if text.starts_with([';', '#']) {
            return Self::Other;
        }
        if *in_value && line.starts_with(is_space) {
            return Self::More(without_comment(text));
        }
        if let Some(text) = text.strip_prefix('[') {
            let end = find_end(text, "]");
            if !text[end..].starts_with(']') {
                return Self::Other;
            }
            *in_value = false;
            return Self::Section(&text[..end]);
        }
        let end = find_end(text, "=:");
        if !text[end..].starts_with(['=', ':']) {
            return Self::Other;
        }
        let key = text[..end].trim_end_matches(is_space);
        *in_value = !key.is_empty();
        Self::Value(key, without_comment(&text[end + 1..]))
    }
}

impl Ini {
    pub fn parse(text: &str) -> Self {
        // The C++ hands the text over as a C string.
        let text = text.split('\0').next().unwrap_or_default();
        let text = text.strip_prefix(BYTE_ORDER_MARK).unwrap_or(text);
        let mut entries: Vec<Entry> = Vec::new();
        let (mut section, mut in_value) = ("", false);
        for line in text.split('\n') {
            let (key, value) = match Line::parse(line, &mut in_value) {
                Line::Section(name) => {
                    section = name;
                    continue;
                }
                Line::Value(key, value) => (key.to_owned(), value),
                Line::More(value) => (entries.last().map(|last| last.key.clone()).unwrap_or_default(), value),
                Line::Blank | Line::Other => continue,
            };
            entries.push(Entry { section: section.into(), key, value: value.into() });
        }
        Self { entries }
    }

    /// The value as the C++ core sees it: several of one key are one text of several lines. `None` without the key.
    /// Upper and lower case are the same.
    pub fn get(&self, section: &str, key: &str) -> Option<String> {
        let is_it = |entry: &&Entry| entry.section.eq_ignore_ascii_case(section) && entry.key.eq_ignore_ascii_case(key);
        self.entries.iter().filter(is_it).map(|entry| entry.value.clone()).reduce(|mut all, value| {
            if !all.is_empty() {
                all.push('\n');
            }
            all + &value
        })
    }

    /// The value as the Kotlin side sees it: the last one that can be read, in any section.
    pub fn last<T>(&self, key: &str, read: impl Fn(&str) -> Option<T>) -> Option<T> {
        self.entries
            .iter()
            .rev()
            .filter(|entry| entry.key == key && !entry.value.is_empty())
            .find_map(|e| read(&e.value))
    }

    /// The sections besides `section` in which [`Ini::last`] would find the key.
    pub fn other_sections(&self, section: &str, key: &str) -> Vec<String> {
        let found = |entry: &&Entry| {
            entry.key == key && !entry.value.is_empty() && !entry.section.eq_ignore_ascii_case(section)
        };
        self.entries.iter().filter(found).map(|entry| entry.section.clone()).collect()
    }
}

/// `text` with the key set, or without it. The rest stays, comments and line ends too. `None` if the value would not be
/// read back as it is, because of a line end or a ` ;` in it.
pub fn with_value(text: &str, section: &str, key: &str, value: Option<&str>) -> Option<String> {
    let value = value.map(|value| value.trim_matches(is_space));
    let line_end = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(text.len() + 64);
    let text = match text.strip_prefix(BYTE_ORDER_MARK) {
        Some(rest) => {
            out.push(BYTE_ORDER_MARK);
            rest
        }
        None => text,
    };
    let (mut in_section, mut in_value, mut in_changed) = (section.is_empty(), false, false);
    let mut written = false;
    // Behind the last line of the section that is not blank.
    let mut section_end = None;
    for line in text.split_inclusive('\n') {
        let mut keep = true;
        match Line::parse(line, &mut in_value) {
            Line::Blank => {
                out.push_str(line);
                continue;
            }
            Line::Other => {}
            Line::Section(name) => (in_section, in_changed) = (name.eq_ignore_ascii_case(section), false),
            Line::More(_) => keep = !in_changed,
            Line::Value(name, _) => {
                in_changed = in_section && name.eq_ignore_ascii_case(key);
                keep = !in_changed;
                if let Some(value) = value.filter(|_| in_changed && !written) {
                    written = true;
                    let (body, end) = line.split_at(line.trim_end_matches(['\r', '\n']).len());
                    let old = &body[body.find(['=', ':']).map_or(0, |at| at + 1)..];
                    let comment = &old[find_end(old, "")..];
                    let space = if comment.is_empty() { "" } else { " " };
                    out.push_str(&format!("{key} = {value}{space}{comment}{end}"));
                }
            }
        }
        if keep {
            out.push_str(line);
        }
        if in_section {
            section_end = Some(out.len());
        }
    }
    if let Some(value) = value.filter(|_| !written) {
        let line = format!("{key} = {value}{line_end}");
        let at = section_end.unwrap_or(out.len());
        let before = if out[..at].is_empty() || out[..at].ends_with('\n') { "" } else { line_end };
        match section_end {
            Some(_) => out.insert_str(at, &format!("{before}{line}")),
            None => {
                let gap = if out.is_empty() { "" } else { line_end };
                out.push_str(&format!("{before}{gap}[{section}]{line_end}{line}"));
            }
        }
    }
    (Ini::parse(&out).get(section, key).as_deref() == value).then_some(out)
}

/// Whether nothing but section names is left.
pub fn is_bare(text: &str) -> bool {
    let mut in_value = false;
    text.trim_start_matches(BYTE_ORDER_MARK)
        .lines()
        .all(|line| matches!(Line::parse(line, &mut in_value), Line::Blank | Line::Section(_)))
}

/// `INIReader::GetBoolean`
pub fn boolean(text: &str) -> Option<bool> {
    match text.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// `INIReader::GetInteger`: the number in front, in the base that it says.
pub fn integer(text: &str) -> Option<i64> {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    digits.starts_with(|c: char| c.is_ascii_digit()).then(|| leading_number(text, 0))
}

/// `INIReader::GetReal`: the number in front.
pub fn real(text: &str) -> Option<f64> {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let lower = digits.to_ascii_lowercase();
    if lower.starts_with("0x") {
        return integer(text).map(|number| number as f64);
    }
    if let Some(word) = ["inf", "nan"].into_iter().find(|word| lower.starts_with(word)) {
        return text[..text.len() - digits.len() + word.len()].parse().ok();
    }
    // Every number in front of a longer one is one too, so the first end that works, from behind, is the right one.
    let end = digits.find(|c: char| !matches!(c, '0'..='9' | '.' | 'e' | 'E' | '+' | '-')).unwrap_or(digits.len());
    let front = text.len() - digits.len();
    (1..=end).rev().find_map(|end| text[..front + end].parse().ok())
}
