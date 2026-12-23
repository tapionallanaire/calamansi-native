// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/android/app/src/main/jni/native.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `rf-delta-jni-session`: the functions of the Java class `org.calamansi.native3ds.BackendBridge`, which is in
//! `BackendBridge.java` beside this file. Before `nativeInit` they do nothing.

use cal3ds_api::host::Display;
use jni::JNIEnv;
use jni::objects::{JByteArray, JClass, JObject, JString};
use jni::sys::{jboolean, jfloat, jint, jshortArray, jstring};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::OnceLock;

use super::{Frontend, Places, Touch};

static FRONTEND: OnceLock<Frontend> = OnceLock::new();

/// Empty for `null`.
fn text(env: &mut JNIEnv, text: &JString) -> String {
    if text.is_null() {
        return String::new();
    }
    env.get_string(text).map(Into::into).unwrap_or_default()
}
fn java_text(env: &JNIEnv, text: &str) -> jstring {
    // Only without memory, and then an exception is on its way.
    env.new_string(text).map_or(null_mut(), JString::into_raw)
}
fn display(second: jboolean) -> Display {
    if second == 0 { Display::Primary } else { Display::Secondary }
}

/// Once, before everything else and before a driver is loaded. `storage` is the class with the functions of
/// `cal3ds_common::files::JavaStorage`, or `null` if all files have paths of the system.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_BackendBridge_nativeInit(
    mut env: JNIEnv,
    _class: JClass,
    storage: JClass,
    user: JString,
    cache: JString,
    files: JString,
    native_libraries: JString,
    package: JString,
    api_level: jint,
) {
    if FRONTEND.get().is_some() {
        return;
    }
    #[cfg(target_os = "android")]
    if !storage.is_null() {
        // SAFETY: both are of this call.
        let storage = unsafe { cal3ds_common::files::JavaStorage::new(env.get_raw().cast(), storage.as_raw().cast()) };
        match storage {
            Ok(storage) => cal3ds_common::files::set_storage_provider(std::sync::Arc::new(storage)),
            Err(error) => log::error!("No access to Android's storage: {error}"),
        }
    }
    let mut path = |name: &JString| PathBuf::from(text(&mut env, name));
    let places = Places {
        user: path(&user),
        cache: path(&cache),
        files: path(&files),
        native_libraries: path(&native_libraries),
        package: text(&mut env, &package),
        api_level,
    };
    FRONTEND.get_or_init(|| {
        let frontend = Frontend::new(places);
        // SAFETY: the app calls this first, when no thread of ours is there. (The C++ does it at the same time.)
        unsafe { frontend.start() };
        frontend
    });
}

/// `surfaceChanged`, or `surfaceDestroyed` with `null`. Returns when the old one is out of use.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_BackendBridge_nativeSurface(
    env: JNIEnv,
    _class: JClass,
    second: jboolean,
    surface: JObject,
) {
    let Some(frontend) = FRONTEND.get() else { return };
    #[cfg(target_os = "android")]
    let window = match surface.is_null() {
        true => None,
        // SAFETY: both are of this call.
        false => unsafe { crate::runtime::Window::from_surface(env.get_raw(), surface.as_raw()) },
    };
    #[cfg(not(target_os = "android"))]
    let window = None;
    frontend.surfaces.change(display(second), window);
}

/// Runs a title until it ends, on the thread of the caller. `{"result": "Success", "details": ""}`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_BackendBridge_nativeRun(
    mut env: JNIEnv,
    _class: JClass,
    path: JString,
    expects_second: jboolean,
) -> jstring {
    let path = text(&mut env, &path);
    let Some(frontend) = FRONTEND.get() else { return null_mut() };
    let ending = frontend.run(Path::new(&path), expects_second != 0);
    let result = json!({ "result": format!("{:?}", ending.result), "details": ending.details });
    java_text(&env, &result.to_string())
}

/// Whether the app has something bound to it. `controller` for a key, `false` for a control on the screen.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_BackendBridge_nativeButton(
    _env: JNIEnv,
    _class: JClass,
    code: jint,
    pressed: jboolean,
    controller: jboolean,
) -> jboolean {
    let Some(host) = FRONTEND.get().map(Frontend::host) else { return 0 };
    let pressed = pressed != 0;
    (if controller != 0 { host.controller_button(code, pressed) } else { host.button(code, pressed) }).into()
}
/// Right and down positive, as Android has it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_BackendBridge_nativeAxis(
    _env: JNIEnv,
    _class: JClass,
    code: jint,
    x: jfloat,
    y: jfloat,
    controller: jboolean,
) -> jboolean {
    let Some(host) = FRONTEND.get().map(Frontend::host) else { return 0 };
    (if controller != 0 { host.controller_axis(code, x, -y) } else { host.axis(code, x, -y) }).into()
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_BackendBridge_nativeControllerGone(_env: JNIEnv, _class: JClass) {
    if let Some(frontend) = FRONTEND.get() {
        frontend.host().controller_gone();
    }
}
/// `action`: 0 down, 1 up, 2 move, as in `MotionEvent`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_BackendBridge_nativeTouch(
    _env: JNIEnv,
    _class: JClass,
    second: jboolean,
    action: jint,
    x: jfloat,
    y: jfloat,
) -> jboolean {
    let Some(frontend) = FRONTEND.get() else { return 0 };
    let touch = match action {
        0 => Touch::Down([x, y]),
        2 => Touch::Move([x, y]),
        _ => Touch::Up,
    };
    frontend.touch(display(second), touch).into()
}
/// A report of the GameCube adapter, or `null` when it was taken off.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_BackendBridge_nativeGcReport(
    env: JNIEnv,
    _class: JClass,
    report: JByteArray,
) -> jboolean {
    let Some(frontend) = FRONTEND.get() else { return 0 };
    if report.is_null() {
        frontend.gc_adapter.disconnect();
        return 1;
    }
    env.convert_byte_array(&report).is_ok_and(|report| frontend.gc_adapter.feed(&report)).into()
}

/// The answer to `"picture"` of `nextCameraRequest`: red, green, blue and alpha of each pixel, or `null`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_BackendBridge_nativeStillPicture(
    env: JNIEnv,
    _class: JClass,
    width: jint,
    height: jint,
    rgba: JByteArray,
) {
    let Some(frontend) = FRONTEND.get() else { return };
    let rgba = (!rgba.is_null()).then(|| env.convert_byte_array(&rgba).ok()).flatten();
    frontend.host().still_picture(rgba.map(|rgba| (width.max(0) as u32, height.max(0) as u32, rgba)));
}
/// 48x48 in RGB565 of a game that `nativeCall` told of, or `null`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_BackendBridge_nativeIcon(
    mut env: JNIEnv,
    _class: JClass,
    path: JString,
) -> jshortArray {
    let path = PathBuf::from(text(&mut env, &path));
    let icon = FRONTEND.get().and_then(|frontend| frontend.icons.lock().get(&path).cloned());
    let Some(icon) = icon.filter(|icon| !icon.is_empty()) else { return null_mut() };
    let pixels: Vec<i16> = icon.into_iter().map(|pixel| pixel as i16).collect();
    let array = env.new_short_array(pixels.len() as i32).and_then(|array| {
        env.set_short_array_region(&array, 0, &pixels)?;
        Ok(array)
    });
    array.map_or(null_mut(), |array| array.into_raw())
}

/// See [`super::calls`].
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_BackendBridge_nativeCall(
    mut env: JNIEnv,
    _class: JClass,
    call: JString,
) -> jstring {
    let call = text(&mut env, &call);
    let answer = FRONTEND.get().map_or_else(|| json!({ "error": "not started" }).to_string(), |it| it.call(&call));
    java_text(&env, &answer)
}

#[cfg(test)]
mod tests {
    /// Types of the parameters and of the result, in the words of Java.
    fn functions(text: &str, start: &str, split: impl Fn(&str) -> (String, Vec<String>, String)) -> Vec<String> {
        let functions = text.split(start).skip(1).map(|function| {
            let (name, parameters, result) = split(function);
            format!("{result} {name}({})", parameters.join(", "))
        });
        functions.collect()
    }

    /// A function that is there on one side only, or with other parameters, is a crash on the device.
    #[test]
    fn java_has_the_same_functions() {
        let rust = include_str!("bridge.rs").split("#[cfg(test)]").next().map(|text| {
            functions(text, "BackendBridge_native", |function| {
                let (name, rest) = function.split_once('(').unwrap();
                let (parameters, rest) = rest.split_once(')').unwrap();
                let java = |kind: &str| {
                    let known = [
                        ("JClass", "Class<?>"),
                        ("JString", "String"),
                        ("JObject", "Surface"),
                        ("JByteArray", "byte[]"),
                        ("jstring", "String"),
                        ("jshortArray", "short[]"),
                        ("jboolean", "boolean"),
                        ("jint", "int"),
                        ("jfloat", "float"),
                    ];
                    known.iter().find(|(rust, _)| *rust == kind).unwrap_or_else(|| panic!("{kind}")).1.to_owned()
                };
                let kinds = parameters.split(',').filter_map(|parameter| parameter.split_once(": "));
                let parameters = kinds.skip(2).map(|(_, kind)| java(kind.trim())).collect();
                let result = rest.split('{').next().unwrap().trim().strip_prefix("-> ").map_or("void".into(), java);
                (name.into(), parameters, result)
            })
        });
        let java = functions(include_str!("BackendBridge.java"), "public static native ", |function| {
            let (head, rest) = function.split_once('(').unwrap();
            let (result, name) = head.split_once(' ').unwrap();
            let parameters = rest.split_once(')').unwrap().0.split(", ").filter(|parameter| !parameter.is_empty());
            let kinds = parameters.map(|parameter| parameter.trim().rsplit_once(' ').unwrap().0.to_owned()).collect();
            (name.strip_prefix("native").unwrap().into(), kinds, result.into())
        });
        assert_eq!(rust.unwrap(), java);
        assert_eq!(java.len(), 11);
    }
}
