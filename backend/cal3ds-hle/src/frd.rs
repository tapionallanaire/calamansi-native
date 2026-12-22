// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/frd. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-b-dsp-err-frd`: Small services: dsp::DSP, err:f, frd:u and frd:a.
//!
//! `frd:u` and `frd:a`: friends. There are none, and the user has what never changes: a comment, a game, a Mii.

use crate::cfg::{Cfg, Config};
use cal3ds_api::{KRef, KResult, ResultCode, State, StateError, StateReader, StateWriter};
use cal3ds_fs::mii::{ChecksummedMii, MiiData};
use cal3ds_kernel::Machine;
use cal3ds_kernel::errors::INVALID_BUFFER_DESCRIPTOR;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::objects::Event;
use cal3ds_kernel::timing::{EventId, ms_to_cycles};

/// `FriendKey`: id of the friend, a word that is not known, and the friend code (64 bits).
type FriendKey = [u32; 4];
const FRIEND_KEY_SIZE: usize = size_of::<FriendKey>();
/// `MyPresence`
const PRESENCE_SIZE: usize = 0x12C;
/// `Profile`: region, country, area, language, platform, and padding.
type Profile = [u8; 8];
/// `Game`: title id (64 bits), version (16 bits), and padding.
type Game = [u32; 4];
/// Title 0004000E00030700, version 1.
const GAME: Game = [0x0003_0700, 0x0004_000E, 1, 0];
/// Units of UTF-16 in a name.
const SCREEN_NAME_LEN: usize = 10;
const COMMENT_LEN: usize = 16;
const SCRAMBLED_FRIEND_CODE_SIZE: usize = 12;
const FRIEND_CODE_SIZE: usize = 8;
/// The size of a static buffer has 18 bits.
const MAX_STATIC_BUFFER: usize = 0x3_FFFF;

/// How long a login takes.
const LOGIN_DELAY_MS: i64 = 500;

pub struct Frd {
    logged_in: bool,
    /// The caller of `Login` waits for it. It stays after the login: when Run-Ahead goes back to before that, without this
    /// module if nobody has a session with it, the login comes again.
    login_event: Option<KRef>,
    login_timer: EventId,
}
impl Module for Frd {
    const NAME: &'static str = "FRD";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "frd:u", kind: PortKind::Service, max_sessions: 8, commands: FRD_U },
        Port { name: "frd:a", kind: PortKind::Service, max_sessions: 8, commands: FRD_A },
    ];

    fn create(m: &mut Machine) -> Self {
        let login_timer = m.register_event("frd::login_event", |m, _, _| {
            m.with::<Self, _>(|frd, m| frd.finish_login(m));
        });
        Self { logged_in: false, login_event: None, login_timer }
    }
}
const SECTION: [u8; 4] = *b"FRD ";
const VERSION: u16 = 1;
/// The C++ leaves the event out, so a state from the middle of a login ends the program there.
impl State for Frd {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(SECTION, VERSION, |w| {
            w.flag(self.logged_in);
            w.object(self.login_event.as_ref());
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        (self.logged_in, self.login_event) = r.section(SECTION, |r, version| match version {
            VERSION => Ok((r.flag()?, r.object()?)),
            found => Err(StateError::Version { found, want: VERSION }),
        })?;
        Ok(())
    }
}

/// `text` as UTF-16, cut or filled with zeroes.
fn utf16<const N: usize>(text: &str) -> [u16; N] {
    let mut units = text.encode_utf16();
    std::array::from_fn(|_| units.next().unwrap_or(0))
}

/// `count` empty entries for a static buffer. A program can ask for more than fits.
fn empty(count: u32, size: usize) -> KResult<Vec<u8>> {
    let bytes = (count as usize).checked_mul(size).filter(|bytes| *bytes <= MAX_STATIC_BUFFER);
    bytes.map(|bytes| vec![0; bytes]).ok_or_else(|| {
        log::error!(target: "Service.FRD", "{count} entries of {size} bytes do not fit into a static buffer");
        INVALID_BUFFER_DESCRIPTOR
    })
}
/// Reads a count and a static buffer with so many entries. Replies with as many empty ones of another size.
fn reply_empty(r: &mut Request, entry: usize, reply_entry: usize) -> KResult {
    let mut args = r.args();
    let (count, entries) = (args.raw::<u32>()?, args.static_buffer()?);
    if entries.len() as u64 != u64::from(count) * entry as u64 {
        log::error!(target: "Service.FRD", "{:#X} bytes are not {count} entries of {entry} bytes", entries.len());
        return Err(INVALID_BUFFER_DESCRIPTOR);
    }
    let data = empty(count, reply_entry)?;
    r.reply(ResultCode::SUCCESS, 1, 2).static_buffer(0, data);
    Ok(())
}

impl Frd {
    fn finish_login(&mut self, m: &mut Machine) {
        self.logged_in = true;
        if let Some(event) = &self.login_event {
            m.signal(event.id());
        }
        // Another login in between ends with this one.
        m.timing.unschedule_all(self.login_timer);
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
    fn has_logged_in(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FRD", "(STUBBED) HasLoggedIn: {}", self.logged_in);
        r.reply(ResultCode::SUCCESS, 2, 0).flag(self.logged_in);
        Ok(())
    }
    fn is_online(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FRD", "(STUBBED) IsOnline: {}", self.logged_in);
        r.reply(ResultCode::SUCCESS, 2, 0).flag(self.logged_in);
        Ok(())
    }
    /// The event is signalled when the login is done.
    fn login(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FRD", "(STUBBED) Login");
        self.login_event = r.args().object()?.filter(|event| m.kernel.get::<Event>(event.id()).is_some());
        m.timing.schedule(ms_to_cycles(LOGIN_DELAY_MS), self.login_timer, 0, None);
        r.reply_ok();
        Ok(())
    }
    fn get_my_friend_key(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FRD", "(STUBBED) GetMyFriendKey");
        r.reply(ResultCode::SUCCESS, 5, 0).raw(FriendKey::default());
        Ok(())
    }
    /// Whether the user is public, shows the game that runs, and shows those played before.
    fn get_my_preference(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FRD", "(STUBBED) GetMyPreference");
        r.reply(ResultCode::SUCCESS, 4, 0).flag(true).flag(true).flag(false);
        Ok(())
    }
    fn get_my_profile(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FRD", "(STUBBED) GetMyProfile");
        r.reply(ResultCode::SUCCESS, 3, 0).raw::<Profile>([1, 1, 1, 1, 1, 0, 0, 0]);
        Ok(())
    }
    fn get_my_presence(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FRD", "(STUBBED) GetMyPresence");
        r.reply(ResultCode::SUCCESS, 1, 2).static_buffer(0, vec![0; PRESENCE_SIZE]);
        Ok(())
    }
    /// The name from the settings of the console, and a zero after it.
    fn get_my_screen_name(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        // The console's own module may stand in for `cfg`. Then the name comes from the file, as in the C++.
        let name =
            m.with::<Cfg, _>(|cfg, _| cfg.config().username()).unwrap_or_else(|| Config::open(&m.dirs).username());
        r.reply(ResultCode::SUCCESS, 7, 0).raw(utf16::<SCREEN_NAME_LEN>(&name)).raw(0u32);
        Ok(())
    }
    fn get_my_mii(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FRD", "(STUBBED) GetMyMii");
        r.reply(ResultCode::SUCCESS, 0x19, 0).raw(ChecksummedMii::from(MiiData::standard()));
        Ok(())
    }
    fn get_my_playing_game(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FRD", "(STUBBED) GetMyPlayingGame");
        r.reply(ResultCode::SUCCESS, 5, 0).raw(GAME);
        Ok(())
    }
    fn get_my_favorite_game(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FRD", "(STUBBED) GetMyFavoriteGame");
        r.reply(ResultCode::SUCCESS, 5, 0).raw(GAME);
        Ok(())
    }
    fn get_my_comment(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FRD", "(STUBBED) GetMyComment");
        r.reply(ResultCode::SUCCESS, 10, 0).raw(utf16::<COMMENT_LEN>("Hey!")).raw(0u32);
        Ok(())
    }
    /// A word that is not known, and how many friends the buffer has place for. There are 0, but all of it is written.
    fn get_friend_key_list(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let [unknown, count] = r.args().raw::<[u32; 2]>()?;
        log::warn!(target: "Service.FRD", "(STUBBED) GetFriendKeyList of {count} friends, unknown={unknown}");
        let keys = empty(count, FRIEND_KEY_SIZE)?;
        r.reply(ResultCode::SUCCESS, 2, 2).raw(0u32).static_buffer(0, keys);
        Ok(())
    }
    fn get_friend_profile(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FRD", "(STUBBED) GetFriendProfile");
        reply_empty(r, FRIEND_KEY_SIZE, size_of::<Profile>())
    }
    /// TODO of the C++: how large a flag is. It takes one byte for it.
    fn get_friend_attribute_flags(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FRD", "(STUBBED) GetFriendAttributeFlags");
        reply_empty(r, FRIEND_KEY_SIZE, 1)
    }
    /// Replies with 0 for each code, which means that it is not in the list of friends.
    ///
    /// TODO of the C++: unscramble the codes and look for them there. To unscramble one would be to combine each of the
    /// first four of its six 16-bit words with the last one by exclusive or, which nobody compared with a console.
    fn unscramble_local_friend_code(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FRD", "(STUBBED) UnscrambleLocalFriendCode");
        reply_empty(r, SCRAMBLED_FRIEND_CODE_SIZE, FRIEND_CODE_SIZE)
    }
    fn get_last_response_result(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FRD", "(STUBBED) GetLastResponseResult");
        r.reply_ok();
        Ok(())
    }
    fn set_client_sdk_version(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (version, _pid) = (args.raw::<u32>()?, args.pid()?);
        log::warn!(target: "Service.FRD", "(STUBBED) SetClientSdkVersion {version:#010X}");
        r.reply_ok();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::testing::Rig;
    use cal3ds_api::StateMode;
    use cal3ds_kernel::framework::install;
    use cal3ds_kernel::ipc::{CALLING_PID, copy_handles, header, static_buffer};
    use cal3ds_kernel::objects::Reset;

    const MS: i64 = 1_000_000;

    fn rig() -> (Rig, KRef) {
        let mut rig = Rig::new();
        install::<Frd>(&mut rig.m);
        let session = rig.connect("frd:u").unwrap();
        (rig, session)
    }
    fn event(rig: &mut Rig) -> (KRef, u32) {
        let event = rig.m.kernel.create_event(Reset::Sticky, "login");
        let handle = rig.give(&event);
        (event, handle)
    }
    fn is_signalled(rig: &Rig, event: &KRef) -> bool {
        rig.m.kernel.get::<Event>(event.id()).unwrap().signalled
    }
    fn logged_in(rig: &mut Rig, session: &KRef) -> [u32; 2] {
        [1, 2].map(|id| {
            let reply = rig.call(session, &[header(id, 0, 0)]);
            assert_eq!(reply[..2], [header(id, 2, 0), 0]);
            reply[2]
        })
    }

    #[test]
    fn a_login_takes_half_a_second() {
        let (mut rig, user) = rig();
        let applet = rig.connect("frd:a").unwrap();
        assert_eq!(logged_in(&mut rig, &user), [0, 0]);
        let (event, handle) = event(&mut rig);
        assert_eq!(rig.call(&user, &[header(3, 0, 2), copy_handles(1), handle])[..2], [header(3, 1, 0), 0]);
        rig.reply_after(498 * MS);
        assert!(!is_signalled(&rig, &event));
        assert_eq!(logged_in(&mut rig, &user), [0, 0]);
        rig.reply_after(3 * MS);
        assert!(is_signalled(&rig, &event));
        // Both services share the module.
        assert_eq!(logged_in(&mut rig, &applet), [1, 1]);
    }

    #[test]
    fn a_second_login_ends_with_the_first() {
        let (mut rig, user) = rig();
        let ((first, one), (second, two)) = (event(&mut rig), event(&mut rig));
        rig.call(&user, &[header(3, 0, 2), copy_handles(1), one]);
        rig.reply_after(300 * MS);
        rig.call(&user, &[header(3, 0, 2), copy_handles(1), two]);
        rig.reply_after(201 * MS);
        assert_eq!([&first, &second].map(|event| is_signalled(&rig, event)), [false, true]);
        rig.m.kernel.clear(second.id());
        rig.reply_after(400 * MS);
        assert!(!is_signalled(&rig, &second));
        // Without an event only the flag tells.
        assert_eq!(rig.call(&user, &[header(3, 0, 2), copy_handles(1), 0])[1], 0);
        rig.reply_after(501 * MS);
        assert_eq!(logged_in(&mut rig, &user), [1, 1]);
    }

    #[test]
    fn a_state_from_the_middle_of_a_login() {
        let (mut rig, user) = rig();
        let (event, handle) = event(&mut rig);
        rig.call(&user, &[header(3, 0, 2), copy_handles(1), handle]);
        rig.reply_after(100 * MS);
        let mut state = Vec::new();
        let mut w = StateWriter::new(&mut state, StateMode::SaveState);
        rig.m.kernel.save(&mut w);
        rig.m.timing.save(&mut w);
        rig.m.with::<Frd, _>(|frd, _| frd.save(&mut w)).unwrap();

        rig.reply_after(500 * MS);
        rig.m.with::<Frd, _>(|frd, _| frd.login_event = None).unwrap();
        let mut r = StateReader::new(&state, StateMode::SaveState);
        rig.m.kernel.load(&mut r).unwrap();
        rig.m.timing.load(&mut r).unwrap();
        rig.m.with::<Frd, _>(|frd, _| frd.load(&mut r)).unwrap().unwrap();
        assert!(!is_signalled(&rig, &event));
        assert_eq!(rig.m.with::<Frd, _>(|frd, _| frd.logged_in), Some(false));
        rig.reply_after(399 * MS);
        assert!(!is_signalled(&rig, &event));
        rig.reply_after(2 * MS);
        assert!(is_signalled(&rig, &event));
    }

    #[test]
    fn what_the_user_has() {
        let (mut rig, user) = rig();
        let mut ask = |id, len: usize| {
            let reply = rig.call(&user, &[header(id, 0, 0)]);
            assert_eq!(reply[..2], [header(id, len as u32 + 1, 0), 0], "{id:#x}");
            reply[2..2 + len].to_vec()
        };
        assert_eq!(ask(0x05, 4), [0; 4]);
        assert_eq!(ask(0x06, 3), [1, 1, 0]);
        assert_eq!(ask(0x07, 2), [0x0101_0101, 1]);
        for id in [0x0C, 0x0D] {
            assert_eq!(ask(id, 4), [0x0003_0700, 0x0004_000E, 1, 0]);
        }
        let hey = ['H', 'e', 'y', '!'].map(|c| c as u32);
        assert_eq!(ask(0x0F, 9), [hey[0] | hey[1] << 16, hey[2] | hey[3] << 16, 0, 0, 0, 0, 0, 0, 0]);
        let mii: ChecksummedMii = bytemuck::pod_read_unaligned(bytemuck::cast_slice(&ask(0x0A, 24)));
        assert!(mii.is_valid());
        assert_eq!(mii.data.name(), "Citra");
        assert!(ask(0x23, 0).is_empty());
        assert_eq!(rig.call(&user, &[header(0x32, 1, 2), 0x0B05_0000, CALLING_PID, 0])[..2], [header(0x32, 1, 0), 0]);
    }

    #[test]
    fn names_are_cut_and_filled() {
        assert_eq!(utf16::<4>("ab"), [0x61, 0x62, 0, 0]);
        assert_eq!(utf16::<2>("a\u{1F600}"), [0x61, 0xD83D]);
    }

    /// The name of the user comes from `cfg`, or from its file if that module is not there.
    #[test]
    #[ignore = "needs Config of svc-a-cfg"]
    fn the_name_of_the_user() {
        // `cfg` writes its files at once, so not into the folder that the tests run in.
        let folder = std::env::temp_dir().join(format!("cal3ds-frd-{}", std::process::id()));
        let digits = |n: u32| (0x30 + n) | (0x31 + n) << 16;
        for installed in [true, false] {
            let (mut rig, user) = rig();
            rig.m.dirs = cal3ds_common::files::UserDirs::new(folder.clone());
            if installed {
                install::<Cfg>(&mut rig.m);
                rig.m
                    .with::<Cfg, _>(|cfg, _| {
                        cfg.config().set_username("0123456789");
                        cfg.config().store()
                    })
                    .unwrap()
                    .unwrap();
            }
            let reply = rig.call(&user, &[header(9, 0, 0)]);
            let name = [digits(0), digits(2), digits(4), digits(6), digits(8)];
            assert_eq!(reply[..2], [header(9, 7, 0), 0]);
            assert_eq!((&reply[2..7], reply[7]), (&name[..], 0), "installed: {installed}");
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// Each command with the size of an entry it takes and of one it writes.
    #[test]
    fn lists_are_empty_but_written() {
        let (mut rig, user) = rig();
        let (input, output) = (rig.memory(), rig.memory().offset(0x1000));
        let check = |rig: &mut Rig, command: &[u32], expected: &[u32], size: u32| {
            let space = rig.space();
            space.write_block(output, &[0xEE; 0x400]);
            rig.receive_static(0, size, output);
            let reply = rig.call(&user, command);
            assert_eq!(reply[..expected.len()], *expected);
            assert_eq!(reply[expected.len()..][..2], [static_buffer(size, 0), output.0]);
            let written = space.read::<[u8; 0x400]>(output);
            assert_eq!(written.iter().position(|byte| *byte != 0), Some(size as usize));
        };
        check(&mut rig, &[header(8, 0, 0)], &[header(8, 1, 2), 0], 0x12C);
        check(&mut rig, &[header(0x11, 2, 0), 0, 5], &[header(0x11, 2, 2), 0, 0], 5 * 16);
        for (id, entry, size) in [(0x15, 16, 8), (0x17, 16, 1), (0x1C, 12, 8)] {
            let command = [header(id, 1, 2), 3, static_buffer(3 * entry, 0), input.0];
            check(&mut rig, &command, &[header(id, 1, 2), 0], 3 * size);
            // A buffer that does not fit the count. The C++ ends the program.
            let command = [header(id, 1, 2), 4, static_buffer(3 * entry, 0), input.0];
            assert_eq!(rig.call(&user, &command)[..2], [header(id, 1, 0), INVALID_BUFFER_DESCRIPTOR.0]);
        }
        let reply = rig.call(&user, &[header(0x11, 2, 0), 0, u32::MAX]);
        assert_eq!(reply[..2], [header(0x11, 1, 0), INVALID_BUFFER_DESCRIPTOR.0]);
    }
}
