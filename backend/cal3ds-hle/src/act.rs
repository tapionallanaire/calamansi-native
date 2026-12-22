// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-framework`: Service framework and module table, plus AC and ACT.
//!
//! `act:a` and `act:u`: the Nintendo Network account.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

/// `act_errors.h`: turns an account error into the code an applet shows.
pub fn error_code(result: cal3ds_api::ResultCode) -> u32 {
    todo!("svc-a-framework")
}

pub struct Act {
    _private: (),
}
impl Module for Act {
    const NAME: &'static str = "ACT";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "act:a", kind: PortKind::Service, max_sessions: 10, commands: ACT_A },
        Port { name: "act:u", kind: PortKind::Service, max_sessions: 10, commands: ACT_U },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-a-framework")
    }
}
impl State for Act {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-a-framework")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-a-framework")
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
    fn initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
    fn get_error_code(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
    fn get_account_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
}
