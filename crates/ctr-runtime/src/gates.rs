//! Peanuts-style per-game baseline epoch & switch gate resolution for Calamansi Native.
//!
//! Switch catalog and gate table are generated at compile time from `docs/env_switches.tsv`
//! by `crates/ctr-runtime/build.rs`.
//!
//! Resolution order (first hit wins):
//!   1. Explicit override (external process env var not written by an earlier game session)
//!   2. Per-game explicit `env KEY=VALUE` row in `profiles/games/<id>/game.tsv`
//!   3. Epoch gate row when `profile.baseline < gate.epoch` or `profile.holds` contains `key`
//!      (applies `old_default` and emits a `[gate]` log line)
//!   4. Shared call-site runtime default

use crate::profiles::TitleProfile;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, Serialize)]
pub struct EnvSwitchSpec {
    pub name: &'static str,
    pub class: &'static str,
    pub epoch: u32,
    pub old_default: &'static str,
    pub meaning: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct EnvGateSpec {
    pub key: &'static str,
    pub epoch: u32,
    pub old_default: &'static str,
}

include!(concat!(env!("OUT_DIR"), "/env_gates_gen.rs"));

/// Tracks managed environment variables written by `apply_profile_env` so switching games
/// within the same Android process never leaks one title's switches into the next title,
/// while preserving any truly external environment variables set before the first launch.
static SESSION_OWNED_ENV: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// Switches the player chose in the app, which win over the profile and the gates.
static PLAYER_CHOICES: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// Sets a switch as the player chose it, now and for the games that start after; none takes the choice back.
pub fn choose(key: &str, value: Option<&str>) {
    let mut choices = PLAYER_CHOICES.lock();
    match value {
        Some(value) => {
            unsafe { std::env::set_var(key, value) };
            choices.insert(key.to_owned(), value.to_owned());
        }
        None => {
            if choices.remove(key).is_some() {
                unsafe { std::env::remove_var(key) };
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedSwitch {
    pub key: String,
    pub value: String,
    /// One of: `"explicit"`, `"profile"`, `"gate"`, `"default"`
    pub source: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResolvedProfileEnv {
    pub title_id_hex: String,
    pub profile_baseline: u32,
    pub max_epoch: u32,
    pub holds: Vec<String>,
    pub frame_pace: String,
    pub bg_pause: bool,
    pub active_switches: Vec<ResolvedSwitch>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnvSwitchRegistryJson {
    pub max_epoch: u32,
    pub switches: &'static [EnvSwitchSpec],
}

pub fn env_switch_registry() -> EnvSwitchRegistryJson {
    EnvSwitchRegistryJson {
        max_epoch: ENV_CURRENT_EPOCH,
        switches: ENV_SWITCHES,
    }
}

/// Pure gate + profile resolution helper (easy to unit test without mutating process env).
pub fn resolve_switch(
    key: &str,
    default_value: &str,
    profile: Option<&TitleProfile>,
    explicit_overrides: &BTreeMap<String, String>,
) -> ResolvedSwitch {
    // 1. Explicit external override
    if let Some(val) = explicit_overrides.get(key) {
        return ResolvedSwitch {
            key: key.to_owned(),
            value: val.clone(),
            source: "explicit".to_owned(),
            reason: "external environment override".to_owned(),
        };
    }

    // 2. Per-game explicit `env KEY=VALUE` row in game.tsv
    if let Some(p) = profile {
        if let Some((_, val)) = p.env_overrides.iter().rev().find(|(k, _)| k == key) {
            return ResolvedSwitch {
                key: key.to_owned(),
                value: val.clone(),
                source: "profile".to_owned(),
                reason: format!("profiles/games/{}/game.tsv env override", p.title_id_hex),
            };
        }
    }

    // 3. Epoch gate check against profile baseline & holds
    let baseline = profile.map_or(0, |p| p.baseline);
    if let Some(gate) = ENV_GATES.iter().find(|g| g.key == key && g.epoch > 0) {
        if baseline < gate.epoch {
            return ResolvedSwitch {
                key: key.to_owned(),
                value: gate.old_default.to_owned(),
                source: "gate".to_owned(),
                reason: format!(
                    "[gate] {}={} because baseline {} < epoch {}",
                    gate.key, gate.old_default, baseline, gate.epoch
                ),
            };
        }
        if profile.is_some_and(|p| p.holds.iter().any(|h| h == key)) {
            return ResolvedSwitch {
                key: key.to_owned(),
                value: gate.old_default.to_owned(),
                source: "gate".to_owned(),
                reason: format!(
                    "[gate] {}={} because profile holds it (epoch {})",
                    gate.key, gate.old_default, gate.epoch
                ),
            };
        }
    }

    // 4. Call-site shared default
    ResolvedSwitch {
        key: key.to_owned(),
        value: default_value.to_owned(),
        source: "default".to_owned(),
        reason: "shared default".to_owned(),
    }
}

/// Parse Peanuts-style `KEY=VALUE` lines from an optional `env.txt` file.
fn load_env_file(path: &Path, dst: &mut BTreeMap<String, String>) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() {
                dst.insert(key.to_owned(), val.to_owned());
            }
        }
    }
}

/// Resolve and apply all managed runtime/engine switches for a game launch.
/// Clears any switches written by a previous session in this process first so games stay isolated.
pub fn apply_profile_env(
    title_id_hex: &str,
    profile: Option<&TitleProfile>,
    data_dir: &Path,
    cache_path: &Path,
    custom_driver: Option<&Path>,
) -> ResolvedProfileEnv {
    let mut owned = SESSION_OWNED_ENV.lock();

    // Clear managed switches we set for an earlier title in this Android process.
    for key in owned.drain() {
        unsafe {
            std::env::remove_var(&key);
        }
    }

    // Snapshot any remaining (truly external) env overrides across registered switch keys,
    // then layer optional Peanuts-style `<data_dir>/env/global.txt` and `<data_dir>/env/<TID>.txt`.
    let mut explicit = BTreeMap::new();
    for &key in MANAGED_SWITCH_KEYS {
        if let Ok(val) = std::env::var(key) {
            explicit.insert(key.to_owned(), val);
        }
    }
    // The player's choices, which the clearing above may have taken out with an earlier game's switches
    for (k, v) in PLAYER_CHOICES.lock().iter() {
        explicit.insert(k.clone(), v.clone());
        unsafe {
            std::env::set_var(k, v);
        }
    }
    let env_dir = data_dir.join("env");
    let mut file_overrides = BTreeMap::new();
    load_env_file(&env_dir.join("global.txt"), &mut file_overrides);
    load_env_file(&env_dir.join(format!("{title_id_hex}.txt")), &mut file_overrides);
    for (k, v) in &file_overrides {
        explicit.insert(k.clone(), v.clone());
        unsafe {
            std::env::set_var(k, v);
        }
        owned.insert(k.clone());
    }

    let baseline = profile.map_or(0, |p| p.baseline);
    let holds = profile.map_or_else(Vec::new, |p| p.holds.clone());

    let mut resolved_list = Vec::new();
    let mut set_managed = |key: &str, val: &str| {
        if !explicit.contains_key(key) {
            unsafe {
                std::env::set_var(key, val);
            }
            owned.insert(key.to_owned());
        }
    };

    // Always bind per-title pipeline cache & optional custom driver
    let cache_str = cache_path.to_string_lossy().into_owned();
    set_managed("ZAKURO_PIPELINE_CACHE", &cache_str);

    if let Some(drv) = custom_driver.filter(|p| p.is_file()) {
        let drv_str = drv.to_string_lossy().into_owned();
        set_managed("CALAMANSI_VK_DRIVER", &drv_str);
        resolved_list.push(ResolvedSwitch {
            key: "CALAMANSI_VK_DRIVER".to_owned(),
            value: drv_str,
            source: "explicit".to_owned(),
            reason: "selected custom Vulkan driver".to_owned(),
        });
    } else if !explicit.contains_key("CALAMANSI_VK_DRIVER") {
        unsafe {
            std::env::remove_var("CALAMANSI_VK_DRIVER");
        }
    }

    // Core gated & shared switches
    let present_mode = resolve_switch("ZAKURO_PRESENT_MODE", "mailbox", profile, &explicit);
    set_managed(&present_mode.key, &present_mode.value);
    resolved_list.push(present_mode);

    let frame_pace_sw = resolve_switch("CALAMANSI_FRAME_PACE", "hybrid", profile, &explicit);
    let frame_pace = frame_pace_sw.value.clone();
    set_managed(&frame_pace_sw.key, &frame_pace_sw.value);
    resolved_list.push(frame_pace_sw);

    let bg_pause_sw = resolve_switch("CALAMANSI_BG_PAUSE", "1", profile, &explicit);
    let bg_pause = bg_pause_sw.value != "0";
    set_managed(&bg_pause_sw.key, &bg_pause_sw.value);
    resolved_list.push(bg_pause_sw);

    let shader_jit_default = if cfg!(target_os = "android") { "0" } else { "1" };
    let shader_jit = resolve_switch("ZAKURO_SHADER_JIT", shader_jit_default, profile, &explicit);
    set_managed(&shader_jit.key, &shader_jit.value);
    resolved_list.push(shader_jit);

    let overwrite_discard = resolve_switch("ZAKURO_OVERWRITE_DISCARD", "1", profile, &explicit);
    set_managed(&overwrite_discard.key, &overwrite_discard.value);
    resolved_list.push(overwrite_discard);

    let leading_surface = resolve_switch("ZAKURO_LEADING_SURFACE", "1", profile, &explicit);
    set_managed(&leading_surface.key, &leading_surface.value);
    resolved_list.push(leading_surface);

    let gpu_tile_ops = resolve_switch("ZAKURO_GPU_TILE_OPS", "1", profile, &explicit);
    set_managed(&gpu_tile_ops.key, &gpu_tile_ops.value);
    resolved_list.push(gpu_tile_ops);

    // What came with 3comp's engine: verified titles get the new way, the others keep the old one
    for (key, new_default) in [
        ("ZAKURO_SURFACE_REUSE", "1"),
        ("ZAKURO_DIRECT_TEXTURES", "1"),
        ("ZAKURO_DIRECT_SCREENS", "1"),
        ("ZAKURO_FRAGMENT_TRANSFERS", "1"),
        ("ZAKURO_RIGHT_EYE", "0"),
        ("ZAKURO_REQUEST_WAIT", "0"),
    ] {
        let switch = resolve_switch(key, new_default, profile, &explicit);
        set_managed(&switch.key, &switch.value);
        resolved_list.push(switch);
    }

    // Native 60 fps of the Gen 6 and Gen 7 Pokemon games, compiled into their libraries
    if let Some((key, on)) =
        u64::from_str_radix(title_id_hex, 16).ok().and_then(crate::pokemon60::native60_switch)
    {
        let native60 = resolve_switch(key, on, profile, &explicit);
        set_managed(&native60.key, &native60.value);
        resolved_list.push(native60);
    }

    // Apply any additional per-game `env KEY=VALUE` rows from profiles/games/<id>/game.tsv
    // and any extra keys from `<data_dir>/env/<TID>.txt`
    let mut already: HashSet<String> = resolved_list.iter().map(|s| s.key.clone()).collect();
    if let Some(p) = profile {
        for (ek, ev) in &p.env_overrides {
            if already.contains(ek) {
                continue;
            }
            let sw = resolve_switch(ek, ev, profile, &explicit);
            set_managed(&sw.key, &sw.value);
            already.insert(sw.key.clone());
            resolved_list.push(sw);
        }
    }
    for (ek, ev) in &file_overrides {
        if already.contains(ek) {
            continue;
        }
        already.insert(ek.clone());
        resolved_list.push(ResolvedSwitch {
            key: ek.clone(),
            value: ev.clone(),
            source: "explicit".to_owned(),
            reason: format!("env/{title_id_hex}.txt override"),
        });
    }

    // Emit Peanuts-style startup log lines so agents and developers can verify gates in logcat
    log::info!(
        "[profile] title={} baseline={}/{} holds=[{}]",
        title_id_hex,
        baseline,
        ENV_CURRENT_EPOCH,
        holds.join(", ")
    );
    for sw in &resolved_list {
        if sw.source == "gate" {
            log::info!("{}", sw.reason);
        } else if sw.source == "profile" {
            log::info!("[profile] {}={} ({})", sw.key, sw.value, sw.reason);
        } else if sw.source == "explicit" {
            log::info!("[env] {}={} ({})", sw.key, sw.value, sw.reason);
        }
    }

    ResolvedProfileEnv {
        title_id_hex: title_id_hex.to_owned(),
        profile_baseline: baseline,
        max_epoch: ENV_CURRENT_EPOCH,
        holds,
        frame_pace,
        bg_pause,
        active_switches: resolved_list,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::profile_for_title;

    /// Held by every test that calls apply_profile_env: the environment and SESSION_OWNED_ENV are the process's.
    static ENV_TESTS: Mutex<()> = Mutex::new(());

    #[test]
    fn untested_baseline_zero_keeps_old_defaults() {
        // Mario Kart 7 starts at baseline 0 until verified on device
        let mk7 = profile_for_title(0x0004000000030800).expect("Mario Kart 7 profile");
        assert_eq!(mk7.baseline, 0);

        let empty = BTreeMap::new();
        let pm = resolve_switch("ZAKURO_PRESENT_MODE", "mailbox", Some(&mk7), &empty);
        assert_eq!(pm.value, "fifo");
        assert_eq!(pm.source, "gate");
        assert!(pm.reason.contains("baseline 0 < epoch 1"));

        let fp = resolve_switch("CALAMANSI_FRAME_PACE", "hybrid", Some(&mk7), &empty);
        assert_eq!(fp.value, "sleep");
        assert_eq!(fp.source, "gate");
        assert!(fp.reason.contains("baseline 0 < epoch 2"));
    }

    #[test]
    fn verified_baseline_adopts_new_defaults() {
        let or = profile_for_title(0x000400000011C400).expect("Omega Ruby profile");
        assert!(or.baseline >= 2);

        let empty = BTreeMap::new();
        let pm = resolve_switch("ZAKURO_PRESENT_MODE", "mailbox", Some(&or), &empty);
        assert_eq!(pm.value, "mailbox");
        assert_eq!(pm.source, "default");

        let fp = resolve_switch("CALAMANSI_FRAME_PACE", "hybrid", Some(&or), &empty);
        assert_eq!(fp.value, "hybrid");
        assert_eq!(fp.source, "default");

        // Epoch 3 switch stays gated off for baseline 2 games
        let od_or = resolve_switch("ZAKURO_OVERWRITE_DISCARD", "1", Some(&or), &empty);
        assert_eq!(od_or.value, "0");
        assert_eq!(od_or.source, "gate");

        // Baseline 4 title (Fire Emblem: Awakening) opts into epoch 3 & 4, stays gated off for epoch 5
        let fea = profile_for_title(0x00040000000A0500).expect("Fire Emblem Awakening profile");
        assert_eq!(fea.baseline, 4);
        let od_fea = resolve_switch("ZAKURO_OVERWRITE_DISCARD", "1", Some(&fea), &empty);
        assert_eq!(od_fea.value, "1");
        assert_eq!(od_fea.source, "default");
        let ls_fea = resolve_switch("ZAKURO_LEADING_SURFACE", "1", Some(&fea), &empty);
        assert_eq!(ls_fea.value, "1");
        assert_eq!(ls_fea.source, "default");
        let tile_fea = resolve_switch("ZAKURO_GPU_TILE_OPS", "1", Some(&fea), &empty);
        assert_eq!(tile_fea.value, "0");
        assert_eq!(tile_fea.source, "gate");

        // Baseline 5 title (Shadows of Valentia) opts into epoch 5, stays gated off for epoch 6
        let sov = profile_for_title(0x00040000001B4000).expect("Shadows of Valentia profile");
        assert_eq!(sov.baseline, 5);
        let tile_sov = resolve_switch("ZAKURO_GPU_TILE_OPS", "1", Some(&sov), &empty);
        assert_eq!(tile_sov.value, "1");
        assert_eq!(tile_sov.source, "default");
        assert_eq!(ENV_CURRENT_EPOCH, 6);
        for (key, new_default, old_default) in [
            ("ZAKURO_SURFACE_REUSE", "1", "0"),
            ("ZAKURO_DIRECT_TEXTURES", "1", "0"),
            ("ZAKURO_DIRECT_SCREENS", "1", "0"),
            ("ZAKURO_FRAGMENT_TRANSFERS", "1", "0"),
            ("ZAKURO_RIGHT_EYE", "0", "1"),
            ("ZAKURO_REQUEST_WAIT", "0", "1"),
        ] {
            let gated = resolve_switch(key, new_default, Some(&sov), &empty);
            assert_eq!((gated.value.as_str(), gated.source.as_str()), (old_default, "gate"), "{key}");
            let mut tested = sov.clone();
            tested.baseline = 6;
            assert_eq!(resolve_switch(key, new_default, Some(&tested), &empty).value, new_default, "{key}");
        }
    }

    #[test]
    fn hold_pins_only_one_switch_at_old_default() {
        let mut p = profile_for_title(0x000400000011C400).unwrap();
        p.holds.push("ZAKURO_PRESENT_MODE".to_owned());

        let empty = BTreeMap::new();
        let pm = resolve_switch("ZAKURO_PRESENT_MODE", "mailbox", Some(&p), &empty);
        assert_eq!(pm.value, "fifo");
        assert_eq!(pm.source, "gate");
        assert!(pm.reason.contains("profile holds it"));

        let fp = resolve_switch("CALAMANSI_FRAME_PACE", "hybrid", Some(&p), &empty);
        assert_eq!(fp.value, "hybrid");
        assert_eq!(fp.source, "default");
    }

    #[test]
    fn profile_env_and_explicit_override_precedence() {
        let mut p = profile_for_title(0x0004000000030800).unwrap();
        p.env_overrides
            .push(("ZAKURO_GPU_SHADERS".to_owned(), "1".to_owned()));

        let empty = BTreeMap::new();
        let gpu = resolve_switch("ZAKURO_GPU_SHADERS", "0", Some(&p), &empty);
        assert_eq!(gpu.value, "1");
        assert_eq!(gpu.source, "profile");

        let mut explicit = BTreeMap::new();
        explicit.insert("ZAKURO_GPU_SHADERS".to_owned(), "0".to_owned());
        let gpu_override = resolve_switch("ZAKURO_GPU_SHADERS", "0", Some(&p), &explicit);
        assert_eq!(gpu_override.value, "0");
        assert_eq!(gpu_override.source, "explicit");
    }

    #[test]
    fn switch_registry_is_populated() {
        let reg = env_switch_registry();
        assert!(reg.max_epoch >= 2);
        assert!(reg.switches.len() >= 70);
        assert!(reg.switches.iter().any(|s| s.name == "ZAKURO_PRESENT_MODE"));
        assert!(reg.switches.iter().any(|s| s.name == "CALAMANSI_FRAME_PACE"));
    }

    /// Native 60 stays off for a game not verified with it, the player's choice wins over that and outlives a
    /// launch, and taking the choice back leaves nothing to the next game.
    #[test]
    fn the_players_native60_choice_wins_over_the_gate() {
        let _env = ENV_TESTS.lock();
        let data = std::env::temp_dir().join(format!("ctr-gates-native60-{}", std::process::id()));
        let start = |title_id: u64| {
            let profile = profile_for_title(title_id);
            let resolved = apply_profile_env(&format!("{title_id:016X}"), profile.as_ref(), &data, &data.join("vk.bin"), None);
            let native60 = |s: &&ResolvedSwitch| s.key.ends_with("_NATIVE60");
            resolved.active_switches.iter().find(native60).map(|s| (s.key.clone(), s.value.clone(), s.source.clone()))
        };
        let is = |key: &str, value: &str, source: &str| Some((key.to_owned(), value.to_owned(), source.to_owned()));
        let (ruby, moon, kart) = (0x0004_0000_0011_C400, 0x0004_0000_0017_5E00, 0x0004_0000_0003_0800);
        crate::pokemon60::choose(None, false);
        assert_eq!(start(ruby), is("ORAS_NATIVE60", "0", "gate"));
        assert_eq!(std::env::var("ORAS_NATIVE60").unwrap(), "0");
        crate::pokemon60::choose(Some(true), true);
        for _ in 0..2 {
            assert_eq!(start(ruby), is("ORAS_NATIVE60", "0x3D87", "explicit"));
            assert_eq!(start(moon), is("GEN7_NATIVE60", "0x3", "explicit"));
            assert_eq!(std::env::var("ORAS_NATIVE60").unwrap(), "0x3D87");
            assert_eq!(std::env::var("GEN7_START_SKIP").unwrap(), "1");
        }
        crate::pokemon60::choose(None, false);
        assert_eq!(start(moon), is("GEN7_NATIVE60", "0", "gate"));
        assert_eq!(std::env::var("GEN7_START_SKIP").unwrap(), "0");
        assert_eq!(start(kart), None);
        assert!(std::env::var("GEN7_NATIVE60").is_err());
    }
}
