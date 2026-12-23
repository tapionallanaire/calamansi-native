// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/act. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-framework`: Service framework and module table, plus AC and ACT.
//!
//! `act:a` and `act:u`: the Nintendo Network account.

use cal3ds_api::{ErrorModule, KResult, ResultCode, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;

/// The code of an error that is not in [`ERROR_CODES`]: 022-9999.
const UNKNOWN_ERROR: u32 = 229_999;

/// First and last description of a range, and the code that the first one has. The others follow in order. The numbers
/// are those of `act_errors.h`, where each has a name.
#[rustfmt::skip]
static ERROR_CODES: &[(u32, u32, u32)] = &[
    (0, 1, 220000),
    (100, 102, 220500),
    (103, 104, 225103),
    (111, 111, 220511),
    (112, 112, 225112),
    (191, 193, 220591),
    (200, 206, 220600),
    (300, 301, 220700),
    (310, 314, 220710),
    (315, 315, 225315),
    (330, 331, 220730),
    (340, 341, 220740),
    (350, 352, 225350),
    (360, 363, 225360),
    (400, 402, 221000),
    (411, 413, 221011),
    (421, 423, 221021),
    (431, 433, 225431),
    (451, 451, 221101),
    (500, 500, 222000),
    (501, 501, 222100),
    (502, 553, 225502),
    (600, 604, 222400),
    (620, 623, 222420),
    (650, 661, 222450),
    (671, 673, 222471),
    (681, 685, 222481),
    (701, 703, 222501),
    (710, 712, 222510),
    (720, 720, 222520),
    (722, 722, 222522),
    (730, 738, 222530),
    (740, 743, 222540),
    (770, 787, 222570),
    (791, 797, 222591),
    (810, 816, 222610),
    (831, 836, 222631),
    (841, 843, 222641),
    (844, 844, 225844),
    (851, 851, 222651),
    (861, 862, 222661),
    (870, 881, 222670),
    (900, 905, 222800),
    (911, 915, 222811),
    (921, 925, 222821),
    (931, 935, 222831),
    (950, 954, 222880),
    (970, 971, 222900),
    (980, 981, 222910),
    (991, 992, 222931),
    (998, 999, 222998),
];

/// Turns an account error into the code that an applet shows: 225103 is 022-5103.
pub fn error_code(result: ResultCode) -> u32 {
    let description = result.description();
    let range = ERROR_CODES.iter().find(|(first, last, _)| (*first..=*last).contains(&description));
    match range {
        Some((first, _, code)) if result.module() == ErrorModule::ACT as u32 => code + (description - first),
        _ => UNKNOWN_ERROR,
    }
}

pub struct Act {
    _private: (),
}
impl Module for Act {
    const NAME: &'static str = "ACT";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "act:a", kind: PortKind::Service, max_sessions: 3, commands: ACT_A },
        Port { name: "act:u", kind: PortKind::Service, max_sessions: 3, commands: ACT_U },
    ];

    fn create(_: &mut Machine) -> Self {
        Self { _private: () }
    }
}
impl State for Act {
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> {
        Ok(())
    }
}

static ACT_A: &[Command<Act>] = &[
    Command { id: 0x0001, name: "Initialize", run: Some(Act::initialize) },
    Command { id: 0x0002, name: "GetErrorCode", run: Some(Act::get_error_code) },
    Command { id: 0x0003, name: "GetLastResponseCode", run: None },
    Command { id: 0x0005, name: "GetCommonInfo", run: None },
    Command { id: 0x0006, name: "GetAccountInfo", run: Some(Act::get_account_info) },
    Command { id: 0x0007, name: "GetResultAsync", run: None },
    Command { id: 0x0008, name: "GetMiiImageData", run: None },
    Command { id: 0x0009, name: "SetNfsPassword", run: None },
    Command { id: 0x000B, name: "AcquireEulaList", run: None },
    Command { id: 0x000C, name: "AcquireTimeZoneList", run: None },
    Command { id: 0x000D, name: "GenerateUuid", run: None },
    Command { id: 0x000F, name: "FindSlotNoByUuid", run: None },
    Command { id: 0x0010, name: "SaveData", run: None },
    Command { id: 0x0011, name: "GetTransferableId", run: None },
    Command { id: 0x0012, name: "AcquireNexServiceToken", run: None },
    Command { id: 0x0013, name: "GetNexServiceToken", run: None },
    Command { id: 0x0014, name: "AcquireIndependentServiceToken", run: None },
    Command { id: 0x0015, name: "GetIndependentServiceToken", run: None },
    Command { id: 0x0016, name: "AcquireAccountInfo", run: None },
    Command { id: 0x0017, name: "AcquireAccountIdByPrincipalId", run: None },
    Command { id: 0x0018, name: "AcquirePrincipalIdByAccountId", run: None },
    Command { id: 0x0019, name: "AcquireMii", run: None },
    Command { id: 0x001A, name: "AcquireAccountInfoEx", run: None },
    Command { id: 0x001D, name: "InquireMailAddress", run: None },
    Command { id: 0x001E, name: "AcquireEula", run: None },
    Command { id: 0x001F, name: "AcquireEulaLanguageList", run: None },
    Command { id: 0x0402, name: "CreateConsoleAccount", run: None },
    Command { id: 0x0403, name: "CommitConsoleAccount", run: None },
    Command { id: 0x0404, name: "UnbindServerAccount", run: None },
    Command { id: 0x0405, name: "DeleteConsoleAccount", run: None },
    Command { id: 0x0407, name: "UnloadConsoleAccount", run: None },
    Command { id: 0x0408, name: "EnableAccountPasswordCache", run: None },
    Command { id: 0x0409, name: "SetDefaultAccount", run: None },
    Command { id: 0x040A, name: "ReplaceAccountId", run: None },
    Command { id: 0x040B, name: "GetSupportContext", run: None },
    Command { id: 0x0412, name: "UpdateMii", run: None },
    Command { id: 0x0413, name: "UpdateMiiImage", run: None },
    Command { id: 0x0414, name: "InquireAccountIdAvailability", run: None },
    Command { id: 0x0415, name: "BindToNewServerAccount", run: None },
    Command { id: 0x0416, name: "BindToExistentServerAccount", run: None },
    Command { id: 0x0417, name: "InquireBindingToExistentServerAccount", run: None },
    Command { id: 0x041A, name: "AcquireAccountTokenEx", run: None },
    Command { id: 0x041B, name: "AgreeEula", run: None },
    Command { id: 0x041C, name: "SyncAccountInfo", run: None },
    Command { id: 0x041E, name: "UpdateAccountPassword", run: None },
    Command { id: 0x041F, name: "ReissueAccountPassword", run: None },
    Command { id: 0x0420, name: "SetAccountPasswordInput", run: None },
    Command { id: 0x0421, name: "UploadMii", run: None },
    Command { id: 0x0423, name: "ValidateMailAddress", run: None },
    Command { id: 0x0428, name: "ApproveByCreditCard", run: None },
    Command { id: 0x042F, name: "UpdateAccountInfoEx", run: None },
    Command { id: 0x0430, name: "UpdateAccountMailAddress", run: None },
    Command { id: 0x0435, name: "DeleteServerAccount", run: None },
];

static ACT_U: &[Command<Act>] = &[
    Command { id: 0x0001, name: "Initialize", run: Some(Act::initialize) },
    Command { id: 0x0002, name: "GetErrorCode", run: Some(Act::get_error_code) },
    Command { id: 0x0003, name: "GetLastResponseCode", run: None },
    Command { id: 0x0005, name: "GetCommonInfo", run: None },
    Command { id: 0x0006, name: "GetAccountInfo", run: Some(Act::get_account_info) },
    Command { id: 0x0007, name: "GetResultAsync", run: None },
    Command { id: 0x0008, name: "GetMiiImageData", run: None },
    Command { id: 0x0009, name: "SetNfsPassword", run: None },
    Command { id: 0x000B, name: "AcquireEulaList", run: None },
    Command { id: 0x000C, name: "AcquireTimeZoneList", run: None },
    Command { id: 0x000D, name: "GenerateUuid", run: None },
    Command { id: 0x000F, name: "FindSlotNoByUuid", run: None },
    Command { id: 0x0010, name: "SaveData", run: None },
    Command { id: 0x0011, name: "GetTransferableId", run: None },
    Command { id: 0x0012, name: "AcquireNexServiceToken", run: None },
    Command { id: 0x0013, name: "GetNexServiceToken", run: None },
    Command { id: 0x0014, name: "AcquireIndependentServiceToken", run: None },
    Command { id: 0x0015, name: "GetIndependentServiceToken", run: None },
    Command { id: 0x0016, name: "AcquireAccountInfo", run: None },
    Command { id: 0x0017, name: "AcquireAccountIdByPrincipalId", run: None },
    Command { id: 0x0018, name: "AcquirePrincipalIdByAccountId", run: None },
    Command { id: 0x0019, name: "AcquireMii", run: None },
    Command { id: 0x001A, name: "AcquireAccountInfoEx", run: None },
    Command { id: 0x001D, name: "InquireMailAddress", run: None },
    Command { id: 0x001E, name: "AcquireEula", run: None },
    Command { id: 0x001F, name: "AcquireEulaLanguageList", run: None },
];

// Handlers of the tables above.
impl Act {
    fn initialize(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (sdk_version, shared_memory_size) = (args.raw::<u32>()?, args.raw::<u32>()?);
        let caller_pid = args.pid()?;
        let _shared_memory = args.object()?;
        log::debug!(
            target: "Service.ACT",
            "(STUBBED) called sdk_version={sdk_version:08X}, shared_memory_size={shared_memory_size:08X}, caller_pid={caller_pid}"
        );
        r.reply_ok();
        Ok(())
    }
    fn get_error_code(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let result = r.args().raw::<ResultCode>()?;
        log::debug!(target: "Service.ACT", "called result={result:?}");
        r.reply(ResultCode::SUCCESS, 2, 0).raw(error_code(result));
        Ok(())
    }
    fn get_account_info(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let account_slot = args.raw::<u8>()?;
        let (size, block_id) = (args.raw::<u32>()?, args.raw::<u32>()?);
        let _output = args.mapped()?;
        log::debug!(
            target: "Service.ACT",
            "(STUBBED) called account_slot={account_slot:02X}, size={size:08X}, block_id={block_id:08X}"
        );
        r.reply_ok();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::testing::Rig;
    use cal3ds_api::{ErrorLevel, ErrorSummary};
    use cal3ds_kernel::ipc::{CALLING_PID, copy_handles, header, mapped_buffer};

    fn error(description: u32, module: ErrorModule) -> ResultCode {
        ResultCode::new(description, module, ErrorSummary::InvalidState, ErrorLevel::Status)
    }

    #[test]
    fn error_codes_are_those_of_the_table() {
        let code = |description| error_code(error(description, ErrorModule::ACT));
        // Some whose code does not follow from the number.
        for (description, expected) in [
            (0, 220_000),
            (103, 225_103),
            (111, 220_511),
            (451, 221_101),
            (501, 222_100),
            (844, 225_844),
            (999, 222_999),
        ] {
            assert_eq!(code(description), expected, "{description}");
        }
        assert_eq!(error_code(error(103, ErrorModule::AC)), UNKNOWN_ERROR);
        // All of them, by a checksum over `act_errors.cpp`, which a script computed.
        let all: Vec<u8> = (0..1024).flat_map(|description| code(description).to_le_bytes()).collect();
        assert_eq!((0..1024).filter(|description| code(*description) != UNKNOWN_ERROR).count(), 246);
        assert_eq!(crc32fast::hash(&all), 0x106B_AA02);
    }

    #[test]
    fn commands_reply() {
        let mut rig = Rig::new();
        cal3ds_kernel::framework::install::<Act>(&mut rig.m);
        for service in ["act:a", "act:u"] {
            let session = rig.connect(service).unwrap();
            let command = [header(1, 2, 4), 0xB05_0000, 0x1000, CALLING_PID, 0, copy_handles(1), 0];
            assert_eq!(rig.call(&session, &command)[..2], [header(1, 1, 0), 0]);
            let command = [header(2, 1, 0), error(103, ErrorModule::ACT).0];
            assert_eq!(rig.call(&session, &command)[..3], [header(2, 2, 0), 0, 225_103]);
            let command = [header(6, 3, 2), 0xFE, 4, 5, mapped_buffer(4, 2), rig.memory().0];
            assert_eq!(rig.call(&session, &command)[..2], [header(6, 1, 0), 0]);
            // Three programs at a time, not the ten of most services.
            let _others = [rig.connect(service).unwrap(), rig.connect(service).unwrap()];
            assert_eq!(rig.connect(service).err(), Some(cal3ds_kernel::errors::MAX_CONNECTIONS_REACHED));
        }
    }
}
