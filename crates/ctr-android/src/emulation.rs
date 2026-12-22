//! JNI for playing a game with emulation: what the app may offer for it.

use jni::objects::JClass;
use jni::sys::jstring;
use jni::JNIEnv;

#[cfg(test)]
#[path = "emulation_ready.rs"]
mod ready;

// `READY`, by the build script
include!(concat!(env!("OUT_DIR"), "/emulation_features.rs"));

/// Whether this library can start a game with emulation. It has no `backend/` crate in it yet, so it can't, and the app
/// must not offer what a finished unit reads. Turn it on with the call that starts such a game.
const STARTS: bool = false;

fn features() -> &'static [&'static str] {
    if STARTS { READY } else { &[] }
}

/// The settings that emulation reads, as a JSON list of the names in `emulation_features.tsv`. Empty while it can't start
/// a game. It does not change while the app runs.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_emulation_EmulationBridge_nativeEmulationFeatures(
    env: JNIEnv,
    _cls: JClass,
) -> jstring {
    crate::ret_jstr(&env, &serde_json::json!(features()).to_string())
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
