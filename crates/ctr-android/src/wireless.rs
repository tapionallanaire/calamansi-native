//! JNI for local wireless: the room, and Download Play as a guest in it. Those that say they wait do so
//! on the network or the storage, call them off the main thread.

use crate::{air, android_log, jstr, ret_jstr};
use ctr_runtime::wireless::{self, Who};
use jni::objects::{JClass, JString};
use jni::sys::{jint, jlong, jstring};
use jni::JNIEnv;
use std::path::PathBuf;

/// `folders` are the ones the player's games are in, a line each. Waits.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeWirelessPlayer(
    mut env: JNIEnv,
    _cls: JClass,
    nickname: JString,
    console_id: jlong,
    files: JString,
    folders: JString,
) {
    android_log::init();
    wireless::set_player(Who {
        nickname: jstr(&mut env, &nickname),
        console_id: console_id as u64,
        files: PathBuf::from(jstr(&mut env, &files)),
        folders: jstr(&mut env, &folders).lines().map(PathBuf::from).collect(),
    });
}

/// Opens a room on this device. Empty when it worked, else why not. Waits.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeWirelessHost(
    mut env: JNIEnv,
    _cls: JClass,
    name: JString,
    port: jint,
    password: JString,
) -> jstring {
    let (name, password) = (jstr(&mut env, &name), jstr(&mut env, &password));
    let port = u16::try_from(port).unwrap_or(wireless::DEFAULT_PORT);
    let error = wireless::host(&name, port, &password).err().map(|error| format!("{error:#}")).unwrap_or_default();
    air::follow_server();
    ret_jstr(&env, &error)
}

/// Joins a room by its address. Empty when it worked, else why not. Waits.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeWirelessJoin(
    mut env: JNIEnv,
    _cls: JClass,
    address: JString,
    password: JString,
) -> jstring {
    let (address, password) = (jstr(&mut env, &address), jstr(&mut env, &password));
    let error = wireless::join(&address, &password).err().map(|error| format!("{error:#}")).unwrap_or_default();
    air::follow_server(); // the one that was open here is not any more
    ret_jstr(&env, &error)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeWirelessLeave(_env: JNIEnv, _cls: JClass) {
    wireless::leave();
    air::follow_server();
}

/// The seat in the room as text for the app's other process, see `wireless::hand_over`. Empty without one.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeWirelessHandOver(env: JNIEnv, _cls: JClass) -> jstring {
    ret_jstr(&env, &wireless::hand_over())
}

/// Takes the seat the other process handed over. Empty when it worked, else why not. Waits.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeWirelessTakeOver(
    mut env: JNIEnv,
    _cls: JClass,
    handover: JString,
) -> jstring {
    let handover = jstr(&mut env, &handover);
    let error = wireless::take_over(&handover).err().map(|error| format!("{error:#}")).unwrap_or_default();
    air::follow_server();
    ret_jstr(&env, &error)
}

/// `wireless::Status` as JSON. A message and a game to start are in it once.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeWirelessStatusJson(
    env: JNIEnv,
    _cls: JClass,
) -> jstring {
    let status = wireless::status();
    air::follow_server(); // the room may have closed by itself
    ret_jstr(&env, &serde_json::to_string(&status).unwrap_or_else(|_| "{}".to_owned()))
}

/// The Download Play programs at hand, `wireless::Child` in a JSON list. Waits.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeDownloadPlayChildrenJson(
    env: JNIEnv,
    _cls: JClass,
) -> jstring {
    ret_jstr(&env, &serde_json::to_string(&wireless::children()).unwrap_or_else(|_| "[]".to_owned()))
}

/// Joins an offer by its place in the last status, or leaves the one joined with -1.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_NativeBridge_nativeDownloadPlayJoin(
    _env: JNIEnv,
    _cls: JClass,
    offer: jint,
) {
    match usize::try_from(offer) {
        Ok(offer) => wireless::join_offer(offer),
        Err(_) => wireless::leave_offer(),
    }
}
