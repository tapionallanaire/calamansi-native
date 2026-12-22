// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-b-dsp-err-frd`: Small services: dsp::DSP, err:f, frd:u and frd:a.
//!
//! `frd:u` and `frd:a`: friends.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

pub struct Frd {
    _private: (),
}
impl Module for Frd {
    const NAME: &'static str = "FRD";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "frd:u", kind: PortKind::Service, max_sessions: 8, commands: FRD_U },
        Port { name: "frd:a", kind: PortKind::Service, max_sessions: 8, commands: FRD_A },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-b-dsp-err-frd")
    }
}
impl State for Frd {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-b-dsp-err-frd")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-b-dsp-err-frd")
    }
}

static FRD_U: &[Command<Frd>] = &[
    Command { id: 0x0001, name: "HasLoggedIn", run: Some(Frd::has_logged_in) },
    Command { id: 0x0002, name: "IsOnline", run: Some(Frd::is_online) },
    Command { id: 0x0003, name: "Login", run: Some(Frd::login) },
    Command { id: 0x0004, name: "Logout", run: None },
    Command { id: 0x0005, name: "GetMyFriendKey", run: Some(Frd::get_my_friend_key) },
    Command { id: 0x0006, name: "GetMyPreference", run: Some(Frd::get_my_preference) },
    Command { id: 0x0007, name: "GetMyProfile", run: Some(Frd::get_my_profile) },
    Command { id: 0x0008, name: "GetMyPresence", run: Some(Frd::get_my_presence) },
    Command { id: 0x0009, name: "GetMyScreenName", run: Some(Frd::get_my_screen_name) },
    Command { id: 0x000A, name: "GetMyMii", run: Some(Frd::get_my_mii) },
    Command { id: 0x000B, name: "GetMyLocalAccountId", run: None },
    Command { id: 0x000C, name: "GetMyPlayingGame", run: Some(Frd::get_my_playing_game) },
    Command { id: 0x000D, name: "GetMyFavoriteGame", run: Some(Frd::get_my_favorite_game) },
    Command { id: 0x000E, name: "GetMyNcPrincipalId", run: None },
    Command { id: 0x000F, name: "GetMyComment", run: Some(Frd::get_my_comment) },
    Command { id: 0x0010, name: "GetMyPassword", run: None },
    Command { id: 0x0011, name: "GetFriendKeyList", run: Some(Frd::get_friend_key_list) },
    Command { id: 0x0012, name: "GetFriendPresence", run: None },
    Command { id: 0x0013, name: "GetFriendScreenName", run: None },
    Command { id: 0x0014, name: "GetFriendMii", run: None },
    Command { id: 0x0015, name: "GetFriendProfile", run: Some(Frd::get_friend_profile) },
    Command { id: 0x0016, name: "GetFriendRelationship", run: None },
    Command { id: 0x0017, name: "GetFriendAttributeFlags", run: Some(Frd::get_friend_attribute_flags) },
    Command { id: 0x0018, name: "GetFriendPlayingGame", run: None },
    Command { id: 0x0019, name: "GetFriendFavoriteGame", run: None },
    Command { id: 0x001A, name: "GetFriendInfo", run: None },
    Command { id: 0x001B, name: "IsIncludedInFriendList", run: None },
    Command { id: 0x001C, name: "UnscrambleLocalFriendCode", run: Some(Frd::unscramble_local_friend_code) },
    Command { id: 0x001D, name: "UpdateGameModeDescription", run: None },
    Command { id: 0x001E, name: "UpdateGameMode", run: None },
    Command { id: 0x001F, name: "SendInvitation", run: None },
    Command { id: 0x0020, name: "AttachToEventNotification", run: None },
    Command { id: 0x0021, name: "SetNotificationMask", run: None },
    Command { id: 0x0022, name: "GetEventNotification", run: None },
    Command { id: 0x0023, name: "GetLastResponseResult", run: Some(Frd::get_last_response_result) },
    Command { id: 0x0024, name: "PrincipalIdToFriendCode", run: None },
    Command { id: 0x0025, name: "FriendCodeToPrincipalId", run: None },
    Command { id: 0x0026, name: "IsValidFriendCode", run: None },
    Command { id: 0x0027, name: "ResultToErrorCode", run: None },
    Command { id: 0x0028, name: "RequestGameAuthentication", run: None },
    Command { id: 0x0029, name: "GetGameAuthenticationData", run: None },
    Command { id: 0x002A, name: "RequestServiceLocator", run: None },
    Command { id: 0x002B, name: "GetServiceLocatorData", run: None },
    Command { id: 0x002C, name: "DetectNatProperties", run: None },
    Command { id: 0x002D, name: "GetNatProperties", run: None },
    Command { id: 0x002E, name: "GetServerTimeInterval", run: None },
    Command { id: 0x002F, name: "AllowHalfAwake", run: None },
    Command { id: 0x0030, name: "GetServerTypes", run: None },
    Command { id: 0x0031, name: "GetFriendComment", run: None },
    Command { id: 0x0032, name: "SetClientSdkVersion", run: Some(Frd::set_client_sdk_version) },
    Command { id: 0x0033, name: "GetMyApproachContext", run: None },
    Command { id: 0x0034, name: "AddFriendWithApproach", run: None },
    Command { id: 0x0035, name: "DecryptApproachContext", run: None },
];

static FRD_A: &[Command<Frd>] = &[
    Command { id: 0x0001, name: "HasLoggedIn", run: Some(Frd::has_logged_in) },
    Command { id: 0x0002, name: "IsOnline", run: Some(Frd::is_online) },
    Command { id: 0x0003, name: "Login", run: Some(Frd::login) },
    Command { id: 0x0004, name: "Logout", run: None },
    Command { id: 0x0005, name: "GetMyFriendKey", run: Some(Frd::get_my_friend_key) },
    Command { id: 0x0006, name: "GetMyPreference", run: Some(Frd::get_my_preference) },
    Command { id: 0x0007, name: "GetMyProfile", run: Some(Frd::get_my_profile) },
    Command { id: 0x0008, name: "GetMyPresence", run: Some(Frd::get_my_presence) },
    Command { id: 0x0009, name: "GetMyScreenName", run: Some(Frd::get_my_screen_name) },
    Command { id: 0x000A, name: "GetMyMii", run: Some(Frd::get_my_mii) },
    Command { id: 0x000B, name: "GetMyLocalAccountId", run: None },
    Command { id: 0x000C, name: "GetMyPlayingGame", run: Some(Frd::get_my_playing_game) },
    Command { id: 0x000D, name: "GetMyFavoriteGame", run: Some(Frd::get_my_favorite_game) },
    Command { id: 0x000E, name: "GetMyNcPrincipalId", run: None },
    Command { id: 0x000F, name: "GetMyComment", run: Some(Frd::get_my_comment) },
    Command { id: 0x0010, name: "GetMyPassword", run: None },
    Command { id: 0x0011, name: "GetFriendKeyList", run: Some(Frd::get_friend_key_list) },
    Command { id: 0x0012, name: "GetFriendPresence", run: None },
    Command { id: 0x0013, name: "GetFriendScreenName", run: None },
    Command { id: 0x0014, name: "GetFriendMii", run: None },
    Command { id: 0x0015, name: "GetFriendProfile", run: Some(Frd::get_friend_profile) },
    Command { id: 0x0016, name: "GetFriendRelationship", run: None },
    Command { id: 0x0017, name: "GetFriendAttributeFlags", run: Some(Frd::get_friend_attribute_flags) },
    Command { id: 0x0018, name: "GetFriendPlayingGame", run: None },
    Command { id: 0x0019, name: "GetFriendFavoriteGame", run: None },
    Command { id: 0x001A, name: "GetFriendInfo", run: None },
    Command { id: 0x001B, name: "IsIncludedInFriendList", run: None },
    Command { id: 0x001C, name: "UnscrambleLocalFriendCode", run: Some(Frd::unscramble_local_friend_code) },
    Command { id: 0x001D, name: "UpdateGameModeDescription", run: None },
    Command { id: 0x001E, name: "UpdateGameMode", run: None },
    Command { id: 0x001F, name: "SendInvitation", run: None },
    Command { id: 0x0020, name: "AttachToEventNotification", run: None },
    Command { id: 0x0021, name: "SetNotificationMask", run: None },
    Command { id: 0x0022, name: "GetEventNotification", run: None },
    Command { id: 0x0023, name: "GetLastResponseResult", run: Some(Frd::get_last_response_result) },
    Command { id: 0x0024, name: "PrincipalIdToFriendCode", run: None },
    Command { id: 0x0025, name: "FriendCodeToPrincipalId", run: None },
    Command { id: 0x0026, name: "IsValidFriendCode", run: None },
    Command { id: 0x0027, name: "ResultToErrorCode", run: None },
    Command { id: 0x0028, name: "RequestGameAuthentication", run: None },
    Command { id: 0x0029, name: "GetGameAuthenticationData", run: None },
    Command { id: 0x002A, name: "RequestServiceLocator", run: None },
    Command { id: 0x002B, name: "GetServiceLocatorData", run: None },
    Command { id: 0x002C, name: "DetectNatProperties", run: None },
    Command { id: 0x002D, name: "GetNatProperties", run: None },
    Command { id: 0x002E, name: "GetServerTimeInterval", run: None },
    Command { id: 0x002F, name: "AllowHalfAwake", run: None },
    Command { id: 0x0030, name: "GetServerTypes", run: None },
    Command { id: 0x0031, name: "GetFriendComment", run: None },
    Command { id: 0x0032, name: "SetClientSdkVersion", run: Some(Frd::set_client_sdk_version) },
    Command { id: 0x0033, name: "GetMyApproachContext", run: None },
    Command { id: 0x0034, name: "AddFriendWithApproach", run: None },
    Command { id: 0x0035, name: "DecryptApproachContext", run: None },
    Command { id: 0x0405, name: "SaveData", run: None },
    Command { id: 0x0406, name: "AddFriendOnline", run: None },
    Command { id: 0x0409, name: "RemoveFriend", run: None },
    Command { id: 0x040A, name: "UpdatePlayingGame", run: None },
    Command { id: 0x040B, name: "UpdatePreference", run: None },
    Command { id: 0x040C, name: "UpdateMii", run: None },
    Command { id: 0x040D, name: "UpdateFavoriteGame", run: None },
    Command { id: 0x040E, name: "UpdateNcPrincipalId", run: None },
    Command { id: 0x040F, name: "UpdateComment", run: None },
];

// Handlers of the tables above.
impl Frd {
    fn has_logged_in(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn is_online(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn login(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn get_my_friend_key(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn get_my_preference(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn get_my_profile(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn get_my_presence(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn get_my_screen_name(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn get_my_mii(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn get_my_playing_game(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn get_my_favorite_game(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn get_my_comment(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn get_friend_key_list(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn get_friend_profile(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn get_friend_attribute_flags(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn unscramble_local_friend_code(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn get_last_response_result(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn set_client_sdk_version(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
}
