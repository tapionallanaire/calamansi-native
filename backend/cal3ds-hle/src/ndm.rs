// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/ndm. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-c-system-stubs`: news, nim, ndm, mcu and mvd system services.
//!
//! `ndm:u`: which wireless daemons run.

use crate::nim::log_stub;
use bytemuck::{Pod, Zeroable};
use cal3ds_api::{
    ErrorLevel, ErrorModule, ErrorSummary, KResult, ResultCode, State, StateError, StateReader, StateWriter,
};
use cal3ds_kernel::Machine;
use cal3ds_kernel::errors::OUT_OF_RANGE;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;

/// Somebody resumes a daemon that is not suspended. 0xC8A0680D
const NOT_SUSPENDED: ResultCode = ResultCode::new(13, ErrorModule::NDM, ErrorSummary::InvalidState, ErrorLevel::Status);

/// The daemons, by bit of a mask and by index: StreetPass (`cec`), SpotPass (`boss`), `nim` and friends.
const DAEMONS: usize = 4;
const ALL_DAEMONS: u32 = (1 << DAEMONS) - 1;
/// StreetPass and friends.
const DEFAULT_DAEMONS: u32 = 1 << 0 | 1 << 3;

/// `DaemonStatus`. The others are 0, busy, and 2, on the way to suspended.
const IDLE: u32 = 1;
const SUSPENDED: u32 = 3;

/// Nothing here has an effect on the wireless services; the program gets back what it set.
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct Ndm {
    daemons: u32,
    default_daemons: u32,
    status: [u32; DAEMONS],
    /// How often each daemon was suspended and not resumed.
    suspended: [u32; DAEMONS],
    /// 0 none, 1 infrastructure, 2 local communications, 3 StreetPass, 4 StreetPass data.
    exclusive_state: u32,
    scan_interval: u32,
    retry_interval: u32,
    locked: u32,
}
impl Module for Ndm {
    const NAME: &'static str = "NDM";
    const PORTS: &'static [Port<Self>] =
        &[Port { name: "ndm:u", kind: PortKind::Service, max_sessions: 6, commands: NDM_U }];

    fn create(_: &mut Machine) -> Self {
        Self {
            daemons: DEFAULT_DAEMONS,
            default_daemons: DEFAULT_DAEMONS,
            status: [IDLE; DAEMONS],
            suspended: [0; DAEMONS],
            exclusive_state: 0,
            scan_interval: 30,
            retry_interval: 10,
            locked: 0,
        }
    }
}
impl State for Ndm {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"NDM ", 1, |w| w.pod(self));
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        *self = r.section(*b"NDM ", |r, version| match version {
            1 => r.pod(),
            found => Err(StateError::Version { found, want: 1 }),
        })?;
        Ok(())
    }
}

/// The daemons that the first argument names.
fn mask(r: &mut Request) -> KResult<u32> {
    Ok(r.args().raw::<u32>()? & ALL_DAEMONS)
}
fn daemons_in(mask: u32) -> impl Iterator<Item = usize> {
    (0..DAEMONS).filter(move |daemon| mask & 1 << daemon != 0)
}
/// The daemon that the first argument names. The C++ throws for one that does not exist.
fn daemon(r: &mut Request) -> KResult<usize> {
    let daemon = usize::from(r.args().raw::<u8>()?);
    if daemon < DAEMONS { Ok(daemon) } else { Err(OUT_OF_RANGE) }
}
fn reply_word(r: &mut Request, word: u32) -> KResult {
    r.reply(ResultCode::SUCCESS, 2, 0).raw(word);
    Ok(())
}

static NDM_U: &[Command<Ndm>] = &[
    Command { id: 0x0001, name: "EnterExclusiveState", run: Some(Ndm::enter_exclusive_state) },
    Command { id: 0x0002, name: "LeaveExclusiveState", run: Some(Ndm::leave_exclusive_state) },
    Command { id: 0x0003, name: "QueryExclusiveMode", run: Some(Ndm::query_exclusive_mode) },
    Command { id: 0x0004, name: "LockState", run: Some(Ndm::lock_state) },
    Command { id: 0x0005, name: "UnlockState", run: Some(Ndm::unlock_state) },
    Command { id: 0x0006, name: "SuspendDaemons", run: Some(Ndm::suspend_daemons) },
    Command { id: 0x0007, name: "ResumeDaemons", run: Some(Ndm::resume_daemons) },
    Command { id: 0x0008, name: "SuspendScheduler", run: Some(Ndm::suspend_scheduler) },
    Command { id: 0x0009, name: "ResumeScheduler", run: Some(Ndm::resume_scheduler) },
    Command { id: 0x000A, name: "GetCurrentState", run: None },
    Command { id: 0x000B, name: "GetTargetState", run: None },
    Command { id: 0x000C, name: "<Stubbed>", run: None },
    Command { id: 0x000D, name: "QueryStatus", run: Some(Ndm::query_status) },
    Command { id: 0x000E, name: "GetDaemonDisableCount", run: Some(Ndm::get_daemon_disable_count) },
    Command { id: 0x000F, name: "GetSchedulerDisableCount", run: Some(Ndm::get_scheduler_disable_count) },
    Command { id: 0x0010, name: "SetScanInterval", run: Some(Ndm::set_scan_interval) },
    Command { id: 0x0011, name: "GetScanInterval", run: Some(Ndm::get_scan_interval) },
    Command { id: 0x0012, name: "SetRetryInterval", run: Some(Ndm::set_retry_interval) },
    Command { id: 0x0013, name: "GetRetryInterval", run: Some(Ndm::get_retry_interval) },
    Command { id: 0x0014, name: "OverrideDefaultDaemons", run: Some(Ndm::override_default_daemons) },
    Command { id: 0x0015, name: "ResetDefaultDaemons", run: Some(Ndm::reset_default_daemons) },
    Command { id: 0x0016, name: "GetDefaultDaemons", run: Some(Ndm::get_default_daemons) },
    Command { id: 0x0017, name: "ClearHalfAwakeMacFilter", run: Some(Ndm::clear_half_awake_mac_filter) },
];

// Handlers of the table above.
impl Ndm {
    fn enter_exclusive_state(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        let mut args = r.args();
        self.exclusive_state = args.raw()?;
        args.pid()?;
        r.reply_ok();
        Ok(())
    }
    /// The state stays as it is, as in the C++.
    fn leave_exclusive_state(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        r.args().pid()?;
        r.reply_ok();
        Ok(())
    }
    fn query_exclusive_mode(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        reply_word(r, self.exclusive_state)
    }
    fn lock_state(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        r.args().pid()?;
        self.locked = 1;
        r.reply_ok();
        Ok(())
    }
    fn unlock_state(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        r.args().pid()?;
        self.locked = 0;
        r.reply_ok();
        Ok(())
    }
    fn suspend_daemons(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        let mask = mask(r)?;
        self.daemons = self.default_daemons & !mask;
        for daemon in daemons_in(mask) {
            if self.suspended[daemon] == 0 {
                self.status[daemon] = SUSPENDED;
            }
            self.suspended[daemon] = self.suspended[daemon].wrapping_add(1);
        }
        r.reply_ok();
        Ok(())
    }
    /// Resumes all of them or none.
    fn resume_daemons(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        let mask = mask(r)?;
        // The C++ takes them away here too, even if it fails. Nobody reads it.
        self.daemons &= !mask;
        if daemons_in(mask).any(|daemon| self.suspended[daemon] == 0) {
            return Err(NOT_SUSPENDED);
        }
        for daemon in daemons_in(mask) {
            self.suspended[daemon] -= 1;
            if self.suspended[daemon] == 0 {
                self.status[daemon] = IDLE;
            }
        }
        r.reply_ok();
        Ok(())
    }
    /// The argument says whether to do it in the background.
    fn suspend_scheduler(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        r.reply_ok();
        Ok(())
    }
    fn resume_scheduler(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        r.reply_ok();
        Ok(())
    }
    fn query_status(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        let daemon = daemon(r)?;
        reply_word(r, self.status[daemon])
    }
    /// Replies with the count of the calling process and that of all.
    ///
    /// TODO of the C++: a count of its own for each process.
    fn get_daemon_disable_count(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        let count = self.suspended[daemon(r)?];
        r.reply(ResultCode::SUCCESS, 3, 0).raw([count; 2]);
        Ok(())
    }
    /// The same two counts.
    fn get_scheduler_disable_count(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        r.reply(ResultCode::SUCCESS, 3, 0).raw([0u32; 2]);
        Ok(())
    }
    fn set_scan_interval(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        self.scan_interval = r.args().raw()?;
        r.reply_ok();
        Ok(())
    }
    fn get_scan_interval(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        reply_word(r, self.scan_interval)
    }
    fn set_retry_interval(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        self.retry_interval = r.args().raw()?;
        r.reply_ok();
        Ok(())
    }
    fn get_retry_interval(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        reply_word(r, self.retry_interval)
    }
    /// A suspended daemon is idle after this, but its count stays.
    fn override_default_daemons(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        let mask = mask(r)?;
        self.default_daemons = mask;
        self.daemons = mask;
        daemons_in(mask).for_each(|daemon| self.status[daemon] = IDLE);
        r.reply_ok();
        Ok(())
    }
    fn reset_default_daemons(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        self.default_daemons = DEFAULT_DAEMONS;
        r.reply_ok();
        Ok(())
    }
    fn get_default_daemons(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        reply_word(r, self.default_daemons)
    }
    fn clear_half_awake_mac_filter(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NDM", NDM_U, r);
        r.reply_ok();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::testing::Rig;
    use cal3ds_api::{KRef, StateMode};
    use cal3ds_kernel::framework::install;
    use cal3ds_kernel::ipc::{CALLING_PID, header};

    fn ndm() -> (Rig, KRef) {
        let mut rig = Rig::new();
        install::<Ndm>(&mut rig.m);
        let session = rig.connect("ndm:u").unwrap();
        (rig, session)
    }
    /// Sends one argument and expects `reply` behind the header, which has to count as many words.
    fn check(rig: &mut Rig, session: &KRef, id: u16, argument: u32, reply: &[u32]) {
        let words = rig.call(session, &[header(id, 1, 0), argument]);
        assert_eq!(words[0], header(id, reply.len() as u32, 0), "{id:#x}");
        assert_eq!(&words[1..=reply.len()], reply, "{id:#x}");
    }

    #[test]
    fn daemons_count_how_often_they_are_suspended() {
        let (mut rig, session) = ndm();
        let mut check = |id, argument, reply: &[u32]| check(&mut rig, &session, id, argument, reply);
        assert_eq!(NOT_SUSPENDED.0, 0xC8A0_680D);
        check(0x0D, 0, &[0, IDLE]);
        // Bits above the fourth name nothing.
        check(6, 0xF3, &[0]);
        check(6, 1, &[0]);
        for (daemon, count, status) in [(0, 2, SUSPENDED), (1, 1, SUSPENDED), (2, 0, IDLE), (3, 0, IDLE)] {
            check(0x0E, daemon, &[0, count, count]);
            check(0x0D, daemon, &[0, status]);
        }
        // Daemon 2 is not suspended, so 0 and 1 stay as they are.
        check(7, 7, &[NOT_SUSPENDED.0]);
        check(0x0E, 1, &[0, 1, 1]);
        check(7, 3, &[0]);
        check(0x0D, 0, &[0, SUSPENDED]);
        check(0x0D, 1, &[0, IDLE]);
        check(7, 3, &[NOT_SUSPENDED.0]);
        check(7, 1, &[0]);
        check(0x0D, 0, &[0, IDLE]);
        // Only a byte of the argument counts, and there are four daemons.
        check(0x0D, 0x0103, &[0, IDLE]);
        check(0x0D, 4, &[OUT_OF_RANGE.0]);
        check(0x0E, 0xFF, &[OUT_OF_RANGE.0]);
    }

    #[test]
    fn settings_come_back_and_are_in_a_state() {
        let (mut rig, session) = ndm();
        let pid = |rig: &mut Rig, command: &[u32]| {
            let id = (command[0] >> 16) as u16;
            assert_eq!(rig.call(&session, command)[..2], [header(id, 1, 0), 0], "{id:#x}");
        };
        let getters = |rig: &mut Rig, values: [u32; 4]| {
            for (id, value) in [3, 0x11, 0x13, 0x16].into_iter().zip(values) {
                check(rig, &session, id, 0, &[0, value]);
            }
        };
        getters(&mut rig, [0, 30, 10, 0b1001]);
        pid(&mut rig, &[header(1, 1, 2), 2, CALLING_PID, 0]);
        pid(&mut rig, &[header(4, 0, 2), CALLING_PID, 0]);
        for (id, value) in [(0x10, 5), (0x12, 6), (0x14, 0xF6)] {
            check(&mut rig, &session, id, value, &[0]);
        }
        getters(&mut rig, [2, 5, 6, 6]);
        let saved = rig.m.with::<Ndm, _>(|ndm, _| *ndm).unwrap();
        assert_eq!((saved.daemons, saved.locked), (6, 1));
        let mut state = Vec::new();
        saved.save(&mut StateWriter::new(&mut state, StateMode::SaveState));

        check(&mut rig, &session, 0x15, 0, &[0]);
        pid(&mut rig, &[header(2, 0, 2), CALLING_PID, 0]);
        pid(&mut rig, &[header(5, 0, 2), CALLING_PID, 0]);
        getters(&mut rig, [2, 5, 6, 0b1001]);
        for id in [8, 9, 0x17] {
            check(&mut rig, &session, id, 1, &[0]);
        }
        check(&mut rig, &session, 0x0F, 0, &[0, 0, 0]);

        let mut loaded = rig.m.with::<Ndm, _>(|ndm, _| *ndm).unwrap();
        assert_eq!((loaded.daemons, loaded.locked), (6, 0));
        loaded.load(&mut StateReader::new(&state, StateMode::SaveState)).unwrap();
        assert_eq!(loaded, saved);
    }

    #[test]
    fn overriding_wakes_a_suspended_daemon_but_keeps_its_count() {
        let (mut rig, session) = ndm();
        for (id, argument, reply) in [(6, 2, &[0][..]), (0x14, 2, &[0]), (0x0D, 1, &[0, IDLE]), (0x0E, 1, &[0, 1, 1])] {
            check(&mut rig, &session, id, argument, reply);
        }
    }
}
