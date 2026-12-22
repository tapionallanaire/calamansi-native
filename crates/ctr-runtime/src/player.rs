//! Switches the player set in the app for the next start, below the `env/` files and above
//! the game's profile (`gates::apply_profile_env`).

use crate::gates::ENV_SWITCHES;
use parking_lot::Mutex;
use std::collections::BTreeMap;

static CHOICES: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// Takes the player's switches as a JSON object of names and values, in place of the last.
/// A name `docs/env_switches.tsv` does not have as a switch is left out.
pub fn set(json: &str) -> Result<(), serde_json::Error> {
    let mut choices: BTreeMap<String, String> = serde_json::from_str(json)?;
    choices.retain(|name, _| ENV_SWITCHES.iter().any(|s| s.class == "switch" && s.name == name));
    *CHOICES.lock() = choices;
    Ok(())
}

/// Sets one switch as the player chose it, for the next start and for the game that runs now where its code reads the
/// environment again. None takes the choice back. Under the lock the game runs with.
pub(crate) fn choose(name: &str, value: Option<&str>) {
    let mut choices = CHOICES.lock();
    match value {
        Some(value) => {
            unsafe { std::env::set_var(name, value) };
            choices.insert(name.to_owned(), value.to_owned());
        }
        None => {
            if choices.remove(name).is_some() {
                unsafe { std::env::remove_var(name) };
            }
        }
    }
}

pub(crate) fn choices() -> BTreeMap<String, String> {
    CHOICES.lock().clone()
}
