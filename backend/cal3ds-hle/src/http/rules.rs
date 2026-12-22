// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-b-http`: rules that send requests for one host to another (`URLReplacer`).
//!
//! `http_hle_replace_rules.txt` in the folder for system data has two lines for each: a pattern and what takes the place of
//! each of its matches. The first rule that matches counts.

use super::pattern::Pattern;
use cal3ds_common::files::{self, UserDirs, UserPath};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const FILE_NAME: &str = "http_hle_replace_rules.txt";

struct Rule {
    pattern: Pattern,
    text: Vec<u8>,
    replacement: Vec<u8>,
}
impl Rule {
    fn new(text: &[u8], replacement: &[u8]) -> Option<Self> {
        match Pattern::new(text) {
            Ok(pattern) => Some(Self { pattern, text: text.into(), replacement: replacement.into() }),
            Err(error) => {
                log::error!("The pattern {:?} for hosts cannot be used: {error}", String::from_utf8_lossy(text));
                None
            }
        }
    }
}

/// Read at the first use, and not again: `None` until then.
#[derive(Default)]
pub struct Rules(Option<List>);
/// What a request takes with it to its thread.
#[derive(Clone, Default)]
pub struct List(Arc<Vec<Arc<Rule>>>);

impl Rules {
    pub fn list(&mut self, dirs: &UserDirs) -> &mut List {
        self.0.get_or_insert_with(|| List(Arc::new(read(&path(dirs)))))
    }
    pub fn has(&mut self, dirs: &UserDirs, pattern: &[u8]) -> bool {
        self.list(dirs).0.iter().any(|rule| rule.text == pattern)
    }
    /// `false` if the pattern is none.
    pub fn add(&mut self, dirs: &UserDirs, pattern: &[u8], replacement: &[u8]) -> bool {
        let rule = Rule::new(pattern, replacement);
        let found = rule.is_some();
        Arc::make_mut(&mut self.list(dirs).0).extend(rule.map(Arc::new));
        found
    }
    /// `false` if there is none.
    pub fn delete(&mut self, dirs: &UserDirs, pattern: &[u8]) -> bool {
        let rules = Arc::make_mut(&mut self.list(dirs).0);
        let before = rules.len();
        rules.retain(|rule| rule.text != pattern);
        rules.len() != before
    }
    pub fn save(&mut self, dirs: &UserDirs) -> bool {
        let lines = self.list(dirs).0.iter().flat_map(|rule| [&rule.text[..], b"\n", &rule.replacement, b"\n"]);
        let text = lines.collect::<Vec<_>>().concat();
        files::write_atomic(&path(dirs), &text)
            .inspect_err(|error| log::error!("The rules for hosts cannot be written: {error}"))
            .is_ok()
    }
}
impl List {
    pub fn apply(&self, host: String) -> String {
        // Characters of a host are bytes here, see `super::latin1`.
        let bytes: Vec<u8> = host.chars().map(|char| char as u8).collect();
        for rule in self.0.iter() {
            if let Some(new) = rule.pattern.replace(&bytes, &rule.replacement) {
                let new = super::latin1(&new);
                log::warn!("The rule {:?} has sent {host:?} to {new:?}", super::latin1(&rule.text));
                return new;
            }
        }
        host
    }
}

fn path(dirs: &UserDirs) -> PathBuf {
    dirs.path(UserPath::SysData).join(FILE_NAME)
}
fn read(path: &Path) -> Vec<Arc<Rule>> {
    let Ok(text) = files::read(path) else { return Vec::new() };
    let text: Vec<u8> = text.into_iter().filter(|byte| *byte != b'\r').collect();
    // What follows the last line end is a line only if there is something.
    let lines: Vec<&[u8]> = text.strip_suffix(b"\n").unwrap_or(&text).split(|byte| *byte == b'\n').collect();
    lines.as_chunks::<2>().0.iter().filter_map(|[pattern, to]| Rule::new(pattern, to)).map(Arc::new).collect()
}
