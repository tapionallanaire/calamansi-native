//! Which settings of `emulation_features.tsv` the emulation reads, by the units `backend/port_map.tsv` calls done. The
//! build script runs it, so the app ships the answer and not the port's list of files.

use std::collections::{BTreeMap, BTreeSet};

/// Without these nothing starts and no setting arrives.
const ALWAYS: [&str; 2] = ["rf-delta-jni-session", "rf-delta-settings"];

fn rows(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines().filter(|line| !line.is_empty() && !line.starts_with('#')).map(|line| line.split('\t').collect())
}

/// The settings whose units are all done, in the order of `features`. An unknown unit is an error: it would hide its row
/// for good.
pub fn ready<'a>(features: &'a str, port_map: &str) -> Result<Vec<&'a str>, String> {
    let mut done: BTreeMap<&str, bool> = BTreeMap::new();
    for row in rows(port_map) {
        let [_, unit, _, status, ..] = row[..] else { return Err(format!("backend/port_map.tsv: {row:?}")) };
        *done.entry(unit).or_insert(true) &= status != "todo";
    }
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for row in rows(features) {
        let [setting, units] = row[..] else { return Err(format!("emulation_features.tsv: {row:?}")) };
        if !seen.insert(setting) {
            return Err(format!("emulation_features.tsv: {setting} is there twice"));
        }
        let mut all = true;
        for unit in units.split(' ').chain(ALWAYS) {
            all &= done.get(unit).ok_or_else(|| format!("emulation_features.tsv: {setting} waits for {unit:?}, which is no unit"))?;
        }
        if all {
            out.push(setting);
        }
    }
    Ok(out)
}
