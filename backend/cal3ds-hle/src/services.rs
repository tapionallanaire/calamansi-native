// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/service.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-framework`: Service framework and module table, plus AC and ACT.
//!
//! The table of system modules, in the order they start, and their start. A module can run from the console's own
//! file instead of from this crate.

use crate::loader_api::Loaders;
use cal3ds_api::{KResult, Settings, State, StateError, StateReader, StateWriter};
use cal3ds_common::settings::{Hack, with_hack};
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::title_paths::content_path;
use cal3ds_kernel::framework::{ModuleEntry, install};
use cal3ds_kernel::{Machine, ModuleId};
use std::path::Path;

use crate::{
    ac, act, am, apt, boss, cam, cecd, cfg, csnd, dlp, dsp, err, frd, fs, gsp, hid, http, ir, ldr, mcu, mic, mvd, ndm,
    news, nfc, nim, ns, nwm, plgldr, pm, ps, ptm, pxi, qtm, sm, soc, ssl, y2r,
};

const fn title(id: u64) -> u64 {
    0x0004_0130_0000_0000 | id
}

macro_rules! modules {
    ($($name:literal $title:expr, $online:literal, [$($module:ty),*];)*) => {
        &[$(ModuleEntry { name: $name, title_id: $title, install: &[$(install::<$module>),*], online_recommended: $online }),*]
    };
}

/// `srv:` is not in the table: it starts first and always.
pub static MODULES: &[ModuleEntry] = modules! {
    "FS" title(0x1102), false, [fs::Fs];
    "PM" title(0x1202), false, [pm::Pm];
    "LDR" title(0x3702), false, [ldr::Ldr];
    "PXI" title(0x1402), false, [pxi::Pxi];
    "ERR" 0x0004_0030_0000_8A02, false, [err::Err];
    "AC" title(0x2402), false, [ac::Ac];
    "ACT" title(0x3802), true, [act::Act];
    "AM" title(0x1502), false, [am::Am];
    "BOSS" title(0x3402), true, [boss::Boss];
    "CAM" title(0x1602), false, [cam::Cam, y2r::Y2r];
    "CECD" title(0x2602), true, [cecd::Cecd];
    "CFG" title(0x1702), false, [cfg::Cfg];
    "DLP" title(0x2802), false, [dlp::Dlp];
    "DSP" title(0x1A02), false, [dsp::Dsp];
    "FRD" title(0x3202), true, [frd::Frd];
    "GSP" title(0x1C02), false, [gsp::Gsp];
    "HID" title(0x1D02), false, [hid::Hid];
    "IR" title(0x3302), false, [ir::Ir];
    "MIC" title(0x2002), false, [mic::Mic];
    "MVD" title(0x2000_4102), false, [mvd::Mvd];
    "NDM" title(0x2B02), false, [ndm::Ndm];
    "NEWS" title(0x3502), false, [news::News];
    "NFC" title(0x4002), false, [nfc::Nfc];
    "NIM" title(0x2C02), true, [nim::Nim];
    "NS" title(0x8002), false, [ns::Ns, apt::Apt];
    "NWM" title(0x2D02), false, [nwm::Nwm];
    "PTM" title(0x2202), false, [ptm::Ptm];
    "QTM" title(0x4202), false, [qtm::Qtm];
    "CSND" title(0x2702), false, [csnd::CsndSnd];
    "HTTP" title(0x2902), false, [http::Http];
    "SOC" title(0x2E02), false, [soc::Soc];
    "SSL" title(0x2F02), false, [ssl::Ssl];
    "PS" title(0x3102), false, [ps::Ps];
    "PLGLDR" title(0x6902), false, [plgldr::Plgldr];
    "MCU" title(0x1F02), false, [mcu::Mcu];
    // Only from the console's own files.
    "CDC" title(0x1802), false, [];
    "GPIO" title(0x1B02), false, [];
    "I2C" title(0x1E02), false, [];
    "MP" title(0x2A02), false, [];
    "PDN" title(0x2102), false, [];
    "SPI" title(0x2302), false, [];
};

/// Titles of the modules that run from the console's own files. They are part of the guest in a state, so a load
/// must not start them again.
#[derive(Clone, Debug, Default)]
pub struct LleModules(pub Vec<u64>);

impl State for LleModules {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"LLEm", 1, |w| w.slice(&self.0));
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        self.0 = r.section(*b"LLEm", |r, version| match version {
            1 => r.vec(),
            found => Err(StateError::Version { found, want: 1 }),
        })?;
        Ok(())
    }
}

/// Whether the console's own version of a module is to run, if it is installed.
fn wants_lle(settings: &Settings, entry: &ModuleEntry, program_id: u64) -> bool {
    let online = with_hack(Hack::OnlineLleRequired, program_id, settings.enable_required_online_lle_modules);
    settings.lle_modules.get(entry.name).copied().unwrap_or_default() || (online && entry.online_recommended)
}

/// Starts the console's own version. `false` if this crate's has to do.
fn start_lle(m: &mut Machine, entry: &ModuleEntry, path: &Path) -> bool {
    let name = entry.name;
    let Some(loaders) = m.ext.get::<Loaders>().copied() else {
        log::error!(target: "Service", "There are no loaders for service module \"{name}\"; Defaulting to HLE implementation.");
        return false;
    };
    match (loaders.open)(path, &m.dirs, &m.settings).and_then(|mut loader| loader.load(m)) {
        Ok(_) => {
            log::debug!(target: "Service", "Service module \"{name}\" has been successfully loaded.");
            true
        }
        Err(error) => {
            log::error!(target: "Service", "Service module \"{name}\" could not be loaded ({error:?}); Defaulting to HLE implementation.");
            false
        }
    }
}

/// Installs `srv:` and every module, for the title `program_id`. `allow_lle` is false for the Artic setup title.
///
/// With `loading` a state is about to be read into the machine, and its [`LleModules`] are in `Machine::ext` already:
/// those modules come with the kernel's part of the state, so they are neither installed nor started.
pub fn init(m: &mut Machine, program_id: u64, allow_lle: bool, loading: bool) -> KResult {
    install::<sm::Sm>(m);
    install_all(m, MODULES, program_id, allow_lle, loading);
    log::debug!(target: "Service", "initialized OK");
    Ok(())
}

fn install_all(m: &mut Machine, modules: &[ModuleEntry], program_id: u64, allow_lle: bool, loading: bool) {
    let known = m.ext.take::<LleModules>();
    let mut lle = known.filter(|_| loading).map(|lle| *lle).unwrap_or_default();
    m.kernel.memory.extended_sleep = false;
    for entry in modules {
        if loading && lle.0.contains(&entry.title_id) {
            continue;
        }
        let has_lle = !loading && allow_lle && wants_lle(&m.settings, entry, program_id) && {
            let path = content_path(&m.dirs, MediaType::Nand, entry.title_id, 0, false);
            start_lle(m, entry, &path)
        };
        if has_lle {
            lle.0.push(entry.title_id);
        } else if entry.name == "NIM" && !allow_lle {
            // The setup title does without it (`NIM::InstallInterfaces`, `IsInitialSetup`).
        } else {
            entry.install.iter().for_each(|install| _ = install(m));
        }
    }
    // The first program that is not one of these modules gives them time to start.
    m.kernel.memory.extended_sleep = !lle.0.is_empty() && m.settings.delay_start_for_lle_modules;
    m.ext.insert(lle);
}

/// Calls `Module::loaded` of every module, after a state was read.
pub fn after_state_load(m: &mut Machine) {
    for id in 0..m.modules().count() {
        m.with_dyn(ModuleId(id as u16), |module, m| module.loaded(m));
    }
}

#[cfg(test)]
mod guest_program;
#[cfg(test)]
pub(crate) mod testing;

#[cfg(test)]
mod tests {
    use super::testing::Rig;
    use super::*;
    use crate::loader_api::{AppLoader, FileType};
    use cal3ds_api::{KRef, ObjId, ResultCode, StateMode};
    use cal3ds_fs::{LoadError, LoadResult};
    use cal3ds_kernel::errors::MAX_CONNECTIONS_REACHED;
    use cal3ds_kernel::framework::{
        Command, ERR_ALREADY_REGISTERED, ERR_INVALID_NAME_SIZE, ERR_NAME_CONTAINS_NUL, Module, Port, PortKind, Target,
    };
    use cal3ds_kernel::ipc::{RecordStatus, Request, Wake, copy_handles, header};
    use cal3ds_kernel::objects::WakeReason;
    use std::collections::BTreeSet;
    use std::time::Duration;

    /// A module with two services, a named port and an object, that notes what it hears.
    #[derive(Default)]
    struct Echo {
        seen: Vec<String>,
        event: Option<KRef>,
    }
    static FIRST: &[Command<Echo>] = &[
        Command { id: 1, name: "Add", run: Some(Echo::add) },
        Command { id: 2, name: "Missing", run: None },
        Command { id: 4, name: "Fail", run: Some(|_, _, _| Err(ResultCode(0xDEAD_0001))) },
        Command { id: 0x401, name: "Sleep", run: Some(Echo::sleep) },
    ];
    static SECOND: &[Command<Echo>] = &[Command { id: 1, name: "Sum", run: Some(|echo, m, r| echo.add(m, r)) }];
    impl Module for Echo {
        const NAME: &'static str = "ECHO";
        const PORTS: &'static [Port<Self>] = &[
            Port { name: "echo:u", kind: PortKind::Service, max_sessions: 2, commands: FIRST },
            Port { name: "echo:obj", kind: PortKind::Session, max_sessions: 1, commands: SECOND },
            Port { name: "echo:f", kind: PortKind::Named, max_sessions: 1, commands: SECOND },
        ];
        fn create(_: &mut Machine) -> Self {
            Self::default()
        }
        fn connected(&mut self, _: &mut Machine, target: Target, _: ObjId) {
            self.seen.push(format!("connected {} {}", target.port, target.object));
        }
        fn closed(&mut self, _: &mut Machine, target: Target, _: ObjId) {
            self.seen.push(format!("closed {} {}", target.port, target.object));
        }
        fn woken(&mut self, _: &mut Machine, r: &mut Request, wake: Wake, why: WakeReason) -> KResult {
            if why == WakeReason::Timeout {
                return Err(ResultCode(0xDEAD_0002));
            }
            r.reply(ResultCode::SUCCESS, 2, 0).raw(u32::from(wake.tag));
            Ok(())
        }
        fn loaded(&mut self, m: &mut Machine) {
            self.seen.push(format!("loaded {}", m.module_name(m.module_id::<Self>().unwrap())));
        }
    }
    impl State for Echo {
        fn save(&self, _: &mut StateWriter<'_>) {}
        fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> {
            Ok(())
        }
    }
    impl Echo {
        fn add(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
            let port = u32::from(r.target.port);
            let [a, b] = r.args().raw::<[u32; 2]>()?;
            r.reply(ResultCode::SUCCESS, 3, 0).raw(a + b).raw(port);
            Ok(())
        }
        fn sleep(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
            let wake = Wake { tag: 77, data: Vec::new() };
            self.event = Some(r.sleep(m, "test", Some(Duration::from_millis(1)), wake));
            Ok(())
        }
    }
    fn seen(m: &mut Machine) -> Vec<String> {
        m.with::<Echo, _>(|echo, _| std::mem::take(&mut echo.seen)).unwrap()
    }

    #[test]
    fn commands_reach_their_handlers() {
        let mut rig = Rig::new();
        let module = install::<Echo>(&mut rig.m);
        let services = &rig.m.kernel.services;
        assert_eq!(services.services.keys().collect::<Vec<_>>(), ["echo:u"]);
        assert_eq!(services.named_ports.keys().collect::<Vec<_>>(), ["echo:f"]);

        let session = rig.connect("echo:u").unwrap();
        let named = rig.connect("echo:f").unwrap();
        let object = rig.m.connect_hle(Target { module, port: 1, object: 9 });
        assert_eq!(seen(&mut rig.m), ["connected 0 0", "connected 2 0", "connected 1 9"]);
        for (session, port) in [(&session, 0), (&named, 2), (&object, 1)] {
            assert_eq!(rig.call(session, &[header(1, 2, 0), 5, 6])[..4], [header(1, 3, 0), 0, 11, port]);
        }
        assert_eq!(rig.call(&session, &[header(4, 0, 0)])[..2], [header(4, 1, 0), 0xDEAD_0001]);

        rig.connect("echo:u").unwrap();
        assert_eq!(rig.connect("echo:u").err(), Some(MAX_CONNECTIONS_REACHED));
        drop((session, named, object));
        rig.m.collect();
        // The other session of the service went with them, since nobody kept it.
        let mut closed = seen(&mut rig.m);
        closed.sort();
        assert_eq!(closed, ["closed 0 0", "closed 0 0", "closed 1 9", "closed 2 0", "connected 0 0"]);
    }

    #[test]
    fn a_missing_command_succeeds_and_is_recorded() {
        let mut rig = Rig::new();
        install::<Echo>(&mut rig.m);
        let session = rig.connect("echo:u").unwrap();
        rig.m.kernel.ipc.recording = true;
        // One that is known, one that is not, one with more parameters than the buffer has words.
        let calls = [(header(2, 1, 2), "Missing"), (header(3, 0, 0), ""), (header(3, 63, 0), "")];
        for (command, name) in calls {
            let reply = rig.call(&session, &[command, 7, copy_handles(1), 0]);
            assert_eq!(reply[..4], [header((command >> 16) as u16, 1, 0), 0, copy_handles(1), 0]);
            let record = rig.m.kernel.ipc.records.last().unwrap();
            assert_eq!((record.function.as_str(), record.status), (name, RecordStatus::HleUnimplemented));
        }
        rig.call(&session, &[header(1, 2, 0), 1, 1]);
        let record = rig.m.kernel.ipc.records.last().unwrap();
        assert_eq!((record.function.as_str(), record.status), ("Add", RecordStatus::Handled));
    }

    #[test]
    fn a_sleeping_command_is_answered_when_it_wakes() {
        let mut rig = Rig::new();
        install::<Echo>(&mut rig.m);
        let session = rig.connect("echo:u").unwrap();
        let command = [header(0x401, 0, 0)];
        rig.send(&session, &command);
        assert_eq!(rig.reply_after(100_000)[0], command[0]);
        let event = rig.m.with::<Echo, _>(|echo, _| echo.event.take()).flatten().unwrap();
        rig.m.signal(event.id());
        assert_eq!(rig.reply_after(1000)[..3], [header(0x401, 2, 0), 0, 77]);
        // An error of `woken` is a reply as well.
        rig.send(&session, &command);
        assert_eq!(rig.reply_after(2_000_000)[..2], [header(0x401, 1, 0), 0xDEAD_0002]);
    }

    #[test]
    fn names_of_services_are_checked() {
        let codes = [ERR_INVALID_NAME_SIZE, ERR_NAME_CONTAINS_NUL, ERR_ALREADY_REGISTERED];
        assert_eq!(codes.map(|code| code.0), [0xD900_6405, 0xD900_6407, 0xD900_1BFC]);
        #[derive(Default)]
        struct Heard(Vec<String>);
        let mut rig = Rig::new();
        rig.m.ext.insert(Heard::default());
        rig.m.hooks.service_registered.push(|m, name| m.ext.get_mut::<Heard>().unwrap().0.push(name.into()));
        let names = [
            ("", Err(ERR_INVALID_NAME_SIZE)),
            ("123456789", Err(ERR_INVALID_NAME_SIZE)),
            ("a\0b", Err(ERR_NAME_CONTAINS_NUL)),
            ("12345678", Ok(())),
            ("12345678", Err(ERR_ALREADY_REGISTERED)),
            ("a", Ok(())),
        ];
        for (name, expected) in names {
            let (_, client) = rig.m.kernel.create_port(1, name, None);
            assert_eq!(rig.m.register_service(name, client), expected, "{name:?}");
        }
        assert_eq!(rig.m.ext.get::<Heard>().unwrap().0, ["12345678", "a"]);
    }

    struct Title;
    impl AppLoader for Title {
        fn file_type(&self) -> FileType {
            FileType::Cxi
        }
        fn path(&self) -> &Path {
            Path::new("")
        }
        fn load(&mut self, m: &mut Machine) -> LoadResult<KRef> {
            Ok(m.kernel.create_process(&m.timing, Default::default()))
        }
    }
    static TWO: &[ModuleEntry] = modules! {
        "ECHO" title(1), true, [Echo];
        "AC" title(2), false, [ac::Ac];
        "NIM" title(3), true, [nim::Nim];
    };

    #[test]
    fn who_wants_the_modules_of_the_console() {
        let (friends, clock) = (&MODULES[14], &MODULES[11]);
        assert_eq!((friends.name, clock.name), ("FRD", "CFG"));
        let wants = |settings: &Settings, title| [friends, clock].map(|entry| wants_lle(settings, entry, title));
        let mut settings = Settings::default();
        assert_eq!(wants(&settings, 0), [false, false]);
        // A title that cannot go online without them.
        assert_eq!(wants(&settings, 0x0004_0010_0002_1900), [true, false]);
        settings.enable_required_online_lle_modules = true;
        assert_eq!(wants(&settings, 0), [true, false]);
        settings.lle_modules = [("CFG".into(), true), ("FRD".into(), false)].into();
        assert_eq!(wants(&settings, 0), [true, true]);
    }

    #[test]
    fn a_module_of_the_console_that_does_not_load_is_replaced() {
        let mut rig = Rig::new();
        assert!(!start_lle(&mut rig.m, &TWO[0], Path::new("x")));
        rig.m.ext.insert(Loaders { open: |_, _, _| Err(LoadError::Encrypted) });
        assert!(!start_lle(&mut rig.m, &TWO[0], Path::new("x")));
        rig.m.ext.insert(Loaders {
            open: |path, _, _| if path == Path::new("x") { Ok(Box::new(Title)) } else { Err(LoadError::Error) },
        });
        assert!(start_lle(&mut rig.m, &TWO[0], Path::new("x")));
    }

    #[test]
    fn modules_of_a_state_are_left_out() {
        let mut rig = Rig::new();
        let mut state = Vec::new();
        LleModules(vec![title(1)]).save(&mut StateWriter::new(&mut state, StateMode::SaveState));
        let mut lle = LleModules::default();
        lle.load(&mut StateReader::new(&state, StateMode::SaveState)).unwrap();
        rig.m.ext.insert(lle);
        // Asking for AC too starts nothing: only what the state has runs from the console's files.
        let ask = |rig: &mut Rig| {
            let lle_modules = [("ECHO".into(), true), ("AC".into(), true)].into();
            rig.m.settings = Settings { lle_modules, ..Settings::default() }.into();
            rig.m.ext.insert(Loaders { open: |_, _, _| panic!("a loader was asked") });
        };
        ask(&mut rig);
        install_all(&mut rig.m, TWO, 0, true, true);
        assert!(rig.m.module_id::<Echo>().is_none() && rig.m.module_id::<ac::Ac>().is_some());
        assert!(rig.m.module_id::<nim::Nim>().is_some());
        assert_eq!(rig.m.ext.get::<LleModules>().unwrap().0, [title(1)]);
        assert!(rig.m.kernel.memory.extended_sleep);

        // A new start forgets them, and the Artic setup title gets ours whatever the settings say.
        let mut rig = Rig::new();
        ask(&mut rig);
        rig.m.ext.insert(LleModules(vec![title(1)]));
        install_all(&mut rig.m, TWO, 0, false, false);
        assert!(rig.m.ext.get::<LleModules>().unwrap().0.is_empty() && !rig.m.kernel.memory.extended_sleep);
        assert!(rig.m.module_id::<ac::Ac>().is_some() && rig.m.module_id::<nim::Nim>().is_none());
        after_state_load(&mut rig.m);
        assert_eq!(seen(&mut rig.m), ["loaded ECHO"]);
    }

    #[test]
    fn a_module_of_the_console_takes_the_place_of_ours() {
        for delay in [true, false] {
            let mut rig = Rig::new();
            let mut settings = Settings { delay_start_for_lle_modules: delay, ..Settings::default() };
            settings.lle_modules.insert("ECHO".into(), true);
            rig.m.settings = settings.into();
            rig.m.ext.insert(Loaders { open: |_, _, _| Ok(Box::new(Title)) });
            install_all(&mut rig.m, TWO, 0, true, false);
            assert!(rig.m.module_id::<Echo>().is_none() && rig.m.module_id::<ac::Ac>().is_some());
            assert_eq!(rig.m.ext.get::<LleModules>().unwrap().0, [title(1)]);
            assert_eq!(rig.m.kernel.memory.extended_sleep, delay);
        }
    }

    /// Port names of a module, and a check that no command id is there twice.
    fn ports<M: Module>(names: &mut BTreeSet<&'static str>) {
        for port in M::PORTS {
            assert!(port.kind == PortKind::Session || names.insert(port.name), "{} twice", port.name);
            assert!(port.commands.windows(2).all(|c| c[0].id < c[1].id), "{} is not sorted", port.name);
        }
    }

    #[test]
    fn tables_are_complete() {
        assert_eq!(MODULES.len(), 41);
        assert_eq!(MODULES.iter().map(|m| m.title_id).collect::<BTreeSet<_>>().len(), 41);
        let mut names = BTreeSet::new();
        macro_rules! all { ($($module:ty),*) => { $(ports::<$module>(&mut names);)* }; }
        all!(
            ac::Ac,
            act::Act,
            am::Am,
            apt::Apt,
            boss::Boss,
            cam::Cam,
            cecd::Cecd,
            cfg::Cfg,
            csnd::CsndSnd,
            dlp::Dlp,
            dsp::Dsp,
            err::Err,
            frd::Frd,
            fs::Fs,
            gsp::Gsp,
            hid::Hid,
            http::Http,
            ir::Ir,
            ldr::Ldr,
            mcu::Mcu,
            mic::Mic,
            mvd::Mvd,
            ndm::Ndm,
            news::News,
            nfc::Nfc,
            nim::Nim,
            ns::Ns,
            nwm::Nwm,
            plgldr::Plgldr,
            pm::Pm,
            ps::Ps,
            ptm::Ptm,
            pxi::Pxi,
            qtm::Qtm,
            sm::Sm,
            soc::Soc,
            ssl::Ssl,
            y2r::Y2r
        );
        assert_eq!(names.len(), 82);
    }
}
