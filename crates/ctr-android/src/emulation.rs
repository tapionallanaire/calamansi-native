//! JNI for playing a game with emulation: what the app may offer for it.

use crate::{android_log, emulated, jstr, ret_jstr, session};
use jni::objects::{JByteArray, JClass, JString};
use jni::sys::{jboolean, jfloat, jint, jstring};
use jni::JNIEnv;

#[cfg(test)]
#[path = "emulation_ready.rs"]
mod ready;

// `READY`, by the build script
include!(concat!(env!("OUT_DIR"), "/emulation_features.rs"));

/// What the emulation can do and the app does not hand over yet, so the app must not offer it.
/// Download Play: the guest's part is a program of the console's own there.
const NOT_HANDED_OVER: [&str; 1] = ["download_play"];

fn features() -> Vec<&'static str> {
    READY.iter().copied().filter(|name| !NOT_HANDED_OVER.contains(name)).collect()
}

/// The settings that emulation reads, as a JSON list of the names in `emulation_features.tsv`. It does not change while the
/// app runs.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_emulation_EmulationBridge_nativeEmulationFeatures(
    env: JNIEnv,
    _cls: JClass,
) -> jstring {
    ret_jstr(&env, &serde_json::json!(features()).to_string())
}

/// Plays a game, in place of the one that runs: `nativeStartSession` for emulation. `start` is what `EmulatedGame.kt`
/// writes. The answer is the first of `nativeGetStatsJson`, or `{"error": why}`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_emulation_EmulatedGame_nativeStart(mut env: JNIEnv, _cls: JClass, start: JString) -> jstring {
    android_log::init();
    let start = jstr(&mut env, &start);
    let out = session::caught(|| emulated::start(&start)).unwrap_or_else(|error| {
        log::error!("the game did not start: {error:#}");
        serde_json::json!({ "error": format!("{error:#}") }).to_string()
    });
    ret_jstr(&env, &out)
}

/// `EmulationSettings.json` for the game that runs.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_emulation_EmulatedGame_nativeSetSettings(mut env: JNIEnv, _cls: JClass, settings: JString) {
    let settings = jstr(&mut env, &settings);
    match serde_json::from_str(&settings) {
        Ok(settings) => {
            if let Some(game) = emulated::playing() {
                game.set_settings(settings);
            }
        }
        Err(error) => log::error!("emulation settings: {error}"),
    }
}

/// The next thing the game has to show or to ask, as JSON (`Game::next_ask`), or null. Also while the game loads.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_emulation_EmulatedGame_nativeNextAsk(env: JNIEnv, _cls: JClass) -> jstring {
    match emulated::playing().and_then(|game| game.next_ask()) {
        Some(ask) => ret_jstr(&env, &ask.to_string()),
        None => std::ptr::null_mut(),
    }
}

/// See `Game::answer`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_emulation_EmulatedGame_nativeAnswer(mut env: JNIEnv, _cls: JClass, ask: JString, answer: jint) {
    let ask = jstr(&mut env, &ask);
    if let Some(game) = emulated::playing() {
        game.answer(&ask, answer);
    }
}

/// Ends the recording that is made or played. False when it could not be written.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_emulation_EmulatedGame_nativeEndRecording(_env: JNIEnv, _cls: JClass) -> jboolean {
    emulated::playing().is_none_or(|game| game.end_recording()).into()
}

/// What the console says of its battery.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_emulation_EmulatedGame_nativeSetBattery(_env: JNIEnv, _cls: JClass, percent: jint, charging: jboolean) {
    emulated::set_battery(percent.clamp(0, 100) as u8, charging != 0);
}

/// Pictures a second that a display shows and the most it can, both 0 for a second one that is gone.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_emulation_EmulatedGame_nativeSetDisplay(_env: JNIEnv, _cls: JClass, second: jboolean, active: jfloat, highest: jfloat) {
    use cal3ds_api::host::Display::{Primary, Secondary};
    let (display, active) = (if second != 0 { Secondary } else { Primary }, (active > 0.0).then_some(active));
    cal3ds_android::runtime::report_display(display, active, &[highest]);
}

/// Holds an amiibo to the console, from the file with its data.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_emulation_EmulatedGame_nativeAmiibo(mut env: JNIEnv, _cls: JClass, path: JString) {
    let path = jstr(&mut env, &path);
    if let Some(game) = emulated::playing() {
        game.scan_amiibo(path.into());
    }
}

/// The player's picture for the camera in RGBA, null when they chose none.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_emulation_EmulatedGame_nativeAnswerPicture(env: JNIEnv, _cls: JClass, rgba: JByteArray, width: jint, height: jint) {
    let rgba = (!rgba.is_null()).then(|| env.convert_byte_array(&rgba).ok()).flatten();
    if let Some(game) = emulated::playing() {
        game.answer_picture(rgba.map(|rgba| (width.max(0) as u32, height.max(0) as u32, rgba)));
    }
}

#[cfg(test)]
mod tests {
    use super::ready::ready;

    const FEATURES: &str = "# setting\tunits\nvolume\taudio-output\nuse_vsync\tvulkan-present vulkan-device\n";

    fn map(todo: &[&str]) -> String {
        ["rf-delta-jni-session", "rf-delta-settings", "audio-output", "vulkan-present", "vulkan-device"]
            .iter()
            .map(|unit| format!("a.cpp\t{unit}\ta.rs\tdone\t\nb.cpp\t{unit}\tb.rs\t{}\t\n", if todo.contains(unit) { "todo" } else { "excluded" }))
            .collect()
    }

    #[test]
    fn a_setting_waits_for_all_of_its_units() {
        let now = |todo: &[&str]| ready(FEATURES, &map(todo)).unwrap();
        assert_eq!(now(&[]), ["volume", "use_vsync"]);
        assert_eq!(now(&["vulkan-device"]), ["volume"]);
        assert_eq!(now(&["rf-delta-settings"]), [""; 0]);
        assert_eq!(now(&["rf-delta-jni-session"]), [""; 0]);
        assert!(ready("volume\taudio-outptu\n", &map(&[])).unwrap_err().contains("audio-outptu"));
        assert!(ready("volume\taudio-output\nvolume\taudio-output\n", &map(&[])).is_err());
    }
}
