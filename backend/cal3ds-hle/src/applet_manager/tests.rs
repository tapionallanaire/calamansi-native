// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-apt-manager`: programs that hand over to each other, with loaders that only make a process.

use super::*;
use crate::fs::Fs;
use crate::loader_api::{AppLoader, Chainload, FileType, Loaders};
use crate::services::testing::Rig;
use cal3ds_api::host::{Host, HostEvent, InputState};
use cal3ds_api::regions::VRAM_PADDR;
use cal3ds_api::{PAddr, Settings, State, StateError, StateMode, StateReader, StateWriter};
use cal3ds_common::files::UserDirs;
use cal3ds_fs::{LoadError, LoadResult};
use cal3ds_kernel::framework::install;
use cal3ds_kernel::objects::Event;
use cal3ds_kernel::process::New3dsCapabilities;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

const APP: AppletId = AppletId::APPLICATION;
const HOME: AppletId = AppletId::HOME_MENU;
const KEYBOARD: AppletId = AppletId::SOFTWARE_KEYBOARD_2;
const AS_APP: AppletAttributes = AppletAttributes(0);
const AS_SYSTEM: AppletAttributes = AppletAttributes(2);
const AS_HOME: AppletAttributes = AppletAttributes(2 | 1 << 29);
const GAME: u64 = 0x0004_0000_0F70_0000;
/// The one of the USA.
const HOME_TITLE: u64 = 0x0004_0030_0000_8F02;

/// The last digit of a title says what it is like: 1 has no memory mode, 2 none that starts, 3 wants Dev2, and in the file
/// of 4 is another title.
struct Title(u64);
impl Title {
    fn open(path: &Path, _: &UserDirs, _: &Settings) -> LoadResult<Box<dyn AppLoader>> {
        let names: Vec<_> = path.iter().filter_map(|name| name.to_str()).collect();
        let id = match names[..] {
            [.., high, low, "content", _] => format!("{high}{low}"),
            [.., card] => card.into(),
            [] => return Err(LoadError::Error),
        };
        u64::from_str_radix(&id, 16).map(|id| Box::new(Self(id)) as _).map_err(|_| LoadError::InvalidFormat)
    }
}
impl AppLoader for Title {
    fn file_type(&self) -> FileType {
        FileType::Cxi
    }
    fn path(&self) -> &Path {
        Path::new("")
    }
    fn program_id(&mut self) -> LoadResult<u64> {
        Ok(if self.0 & 0xF == 4 { 77 } else { self.0 })
    }
    fn memory_mode(&mut self) -> LoadResult<Option<MemoryMode>> {
        Ok(match self.0 & 0xF {
            1 => None,
            3 => Some(MemoryMode::Dev2),
            _ => Some(MemoryMode::Prod),
        })
    }
    fn new_3ds_capabilities(&mut self) -> LoadResult<New3dsCapabilities> {
        Ok(New3dsCapabilities { clock_804mhz: true, ..Default::default() })
    }
    fn load(&mut self, m: &mut Machine) -> LoadResult<KRef> {
        if self.0 == GAME + 2 {
            return Err(LoadError::Encrypted);
        }
        m.ext.get_mut::<Started>().unwrap().0.push(self.0);
        Ok(m.kernel.create_process(&m.timing, CodeSet { program_id: self.0, ..Default::default() }))
    }
}
struct Started(Vec<u64>);

#[derive(Default)]
struct Pad(AtomicU32);
impl Host for Pad {
    fn input(&self) -> InputState {
        InputState { buttons: self.0.load(Relaxed), ..Default::default() }
    }
    fn event(&self, _: HostEvent) {}
}

struct Console {
    rig: Rig,
    apt: AppletManager,
    pad: Arc<Pad>,
}
impl Console {
    /// Has a game on NAND and all applets, if they are `installed`.
    fn new(installed: bool) -> Self {
        let mut rig = Rig::new();
        let pad = Arc::new(Pad::default());
        rig.m.host = pad.clone();
        rig.m.settings = Settings { region_value: 1, ..Settings::default() }.into();
        rig.m.ext.insert(Started(Vec::new()));
        let open = if installed { Title::open } else { |_: &Path, _: &UserDirs, _: &Settings| Err(LoadError::Error) };
        rig.m.ext.insert(Loaders { open });
        let apt = AppletManager::new(&mut rig.m);
        Self { rig, apt, pad }
    }
    /// With a program that has started.
    fn with(installed: bool, app: AppletId, attributes: AppletAttributes) -> Self {
        let mut console = Self::new(installed);
        console.register(app, attributes);
        console.expect(app, AppletId::NONE, SignalType::Wakeup);
        console
    }
    fn register(&mut self, app: AppletId, attributes: AppletAttributes) {
        self.apt.initialize(&mut self.rig.m, app, attributes).unwrap();
        self.apt.enable(&mut self.rig.m, attributes).unwrap();
    }
    /// The program `app` gets this message and no other.
    #[track_caller]
    fn expect(&mut self, app: AppletId, sender: AppletId, signal: SignalType) -> MessageParameter {
        let event = self.apt.slot_of(app).map(|slot| self.apt.place(slot).parameter_event.id()).unwrap();
        assert!(self.take_signal(event), "nobody woke {app:X?}");
        let parameter = self.apt.receive(&mut self.rig.m, app).ok().unwrap();
        assert_eq!((parameter.sender, parameter.destination, parameter.signal), (sender, app, signal));
        parameter
    }
    fn take_signal(&mut self, event: ObjId) -> bool {
        std::mem::take(&mut self.rig.m.kernel.get_mut::<Event>(event).unwrap().signalled)
    }
    fn started(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.rig.m.ext.get_mut::<Started>().unwrap().0)
    }
    fn send(&mut self, sender: AppletId, destination: AppletId, signal: SignalType, buffer: &[u8]) -> KResult {
        let parameter = MessageParameter { sender, destination, signal, object: None, buffer: buffer.into() };
        self.apt.send(&mut self.rig.m, parameter)
    }
    fn update(&mut self, app: AppletId) {
        self.rig.m.timing.unschedule(self.apt.applet_event, app.0.into());
        self.apt.update_applet(&mut self.rig.m, app, 100);
    }
    fn is_scheduled(&self, app: AppletId) -> bool {
        self.rig.m.timing.time_left(self.apt.applet_event, app.0.into()).is_some()
    }
    fn active(&self) -> (AppletPos, AppletId) {
        let info = self.apt.manager_info(AppletPos::Application).unwrap();
        (info.active_position, info.active)
    }
    /// An object that is passed along.
    fn object(&mut self) -> KRef {
        self.rig.m.kernel.create_event(Reset::OneShot, "object")
    }
    fn save(&self, mode: StateMode) -> Vec<u8> {
        let mut state = Vec::new();
        self.apt.save(&mut StateWriter::new(&mut state, mode));
        state
    }
    fn load(&mut self, state: &[u8], mode: StateMode) -> Result<(), StateError> {
        let kernel = &self.rig.m.kernel;
        let mut ids: Vec<_> = kernel.all::<Event>().map(|(id, _)| id).collect();
        ids.extend(kernel.all::<cal3ds_kernel::objects::Mutex>().map(|(id, _)| id));
        ids.extend(kernel.all::<cal3ds_kernel::process::SharedMemory>().map(|(id, _)| id));
        let mut objects = vec![None; 1 + ids.iter().map(|id| id.index as usize).max().unwrap()];
        ids.into_iter().for_each(|id| objects[id.index as usize] = kernel.strong(id));
        let mut r = StateReader::new(state, mode);
        r.set_objects(objects);
        self.apt.load(&mut r)
    }
}

#[test]
fn codes_of_the_console() {
    let codes =
        [PARAMETER_PRESENT, INVALID_APPLET_SLOT, INCORRECT_MEMORY_MODE, ALREADY_EXISTS, BUSY, NO_DATA, NOT_FOUND];
    let known = [0xC8A0_CC02, 0xC8A0_CC04, 0xC8A0_CC05, 0xC8A0_CFFC, 0xC8A0_CFF0, 0xC8A0_CFEF, 0xC880_CFFA];
    assert_eq!(codes.map(|code| code.0), known);
}

#[test]
fn the_first_program_is_woken_at_once() {
    let mut console = Console::new(false);
    let game = console.rig.m.kernel.get::<Process>(console.rig.process).unwrap().code_set.id();
    console.rig.m.kernel.get_mut::<CodeSet>(game).unwrap().program_id = GAME;
    let game = console.rig.m.kernel.strong(console.rig.process).unwrap();
    console.rig.m.kernel.set_process_on(0, game);
    assert_eq!((console.apt.registered_count(), console.active()), (0, (AppletPos::Invalid, AppletId::NONE)));
    assert_eq!(console.apt.running_mode(&console.rig.m), 0);

    let m = &mut console.rig.m;
    assert_eq!(console.apt.initialize(m, APP, AppletAttributes(4)), Err(INVALID_APPLET_SLOT));
    assert_eq!(console.apt.initialize(m, APP, AppletAttributes(7)), Err(INVALID_APPLET_SLOT));
    let (notification, parameter) = console.apt.initialize(m, APP, AS_APP).unwrap();
    assert_ne!(notification, parameter);
    // It is registered before it asks for that.
    assert!(console.apt.is_registered(APP));
    assert_eq!(console.apt.initialize(m, APP, AS_APP), Err(ALREADY_EXISTS));
    assert_eq!(console.apt.enable(m, AppletAttributes(4)), Err(INVALID_APPLET_SLOT));
    console.apt.enable(m, AS_APP).unwrap();
    console.expect(APP, AppletId::NONE, SignalType::Wakeup);
    assert_eq!(console.active(), (AppletPos::Application, APP));

    // Nobody said where it came from, but its title does.
    let info = console.apt.applet_info(&console.rig.m, APP).unwrap();
    assert_eq!((info.title_id, info.media, info.registered, info.loaded), (GAME, MediaType::Sdmc, true, false));
    console.apt.program_id_for_debug(APP, 5, MediaType::GameCard);
    let info = console.apt.applet_info(&console.rig.m, APP).unwrap();
    assert_eq!((info.title_id, info.media), (5, MediaType::GameCard));

    let m = &mut console.rig.m;
    assert_eq!(console.apt.inquire_notification(APP), Ok(Notification::None));
    console.apt.notify(m, Notification::SleepQuery).unwrap();
    assert!(console.take_signal(notification));
    assert_eq!(console.apt.inquire_notification(APP), Ok(Notification::SleepQuery));
    assert_eq!(console.apt.inquire_notification(APP), Ok(Notification::None));

    let m = &mut console.rig.m;
    console.apt.finalize(m, APP).unwrap();
    assert_eq!(console.apt.finalize(m, APP), Err(NOT_FOUND));
    assert_eq!(console.apt.notify(m, Notification::Shutdown), Err(NOT_FOUND));
    assert_eq!(console.apt.inquire_notification(APP).err(), Some(NOT_FOUND));
    assert_eq!(console.apt.attributes(APP).err(), Some(NOT_FOUND));
    assert_eq!(console.apt.active, None);
}

#[test]
fn there_is_room_for_one_message() {
    let mut console = Console::with(false, APP, AS_APP);
    let glance = |console: &mut Console, app| console.apt.glance(&mut console.rig.m, app).map(|p| p.signal);
    assert_eq!(glance(&mut console, APP), Err(NO_DATA));
    console.send(HOME, APP, SignalType::Message, &[1, 2]).unwrap();
    assert_eq!(console.send(HOME, APP, SignalType::Exit, &[]), Err(PARAMETER_PRESENT));
    assert_eq!(glance(&mut console, HOME), Err(NOT_FOUND));
    assert_eq!(glance(&mut console, APP), Ok(SignalType::Message));
    assert_eq!(console.expect(APP, HOME, SignalType::Message).buffer, [1, 2]);
    assert_eq!(console.apt.receive(&mut console.rig.m, APP).err(), Some(NO_DATA));

    // Those about the DSP are gone after a look.
    for signal in [SignalType::DspSleep, SignalType::DspWakeup] {
        console.send(HOME, APP, signal, &[]).unwrap();
        assert_eq!(glance(&mut console, APP), Ok(signal));
        assert_eq!(glance(&mut console, APP), Err(NO_DATA));
    }

    console.send(HOME, APP, SignalType::Message, &[]).unwrap();
    assert!(!console.apt.cancel(Some(APP), None) && !console.apt.cancel(None, Some(HOME)));
    assert!(!console.apt.cancel(Some(HOME), Some(HOME)));
    assert!(console.apt.cancel(Some(HOME), Some(APP)));
    assert!(!console.apt.cancel(None, None));
}

#[test]
fn system_applets_give_applications_no_objects() {
    let mut console = Console::with(false, APP, AS_APP);
    let object = console.object();
    for (sender, arrives) in [(HOME, false), (AppletId::MIIVERSE, false), (APP, true), (KEYBOARD, true)] {
        let object = Some(object.clone());
        let parameter =
            MessageParameter { sender, destination: APP, signal: SignalType::Message, object, buffer: vec![] };
        console.apt.send(&mut console.rig.m, parameter).unwrap();
        assert_eq!(console.expect(APP, sender, SignalType::Message).object.is_some(), arrives);
    }
}

/// From the tests of the engine for native play, like the two after it.
#[test]
fn a_library_applet_is_there_only_once_prepared() {
    let mut console = Console::with(false, APP, AS_APP);
    assert!(!console.apt.is_registered(AppletId::ANY_LIBRARY) && !console.apt.is_registered(HOME));
    assert_eq!(console.apt.cancel_library(&mut console.rig.m, false), Err(INVALID_APPLET_SLOT));
    assert!(!console.apt.has_active_applet());

    console.apt.prepare_library(&mut console.rig.m, KEYBOARD).unwrap();
    assert!(console.apt.is_registered(AppletId::ANY_LIBRARY) && console.apt.is_registered(KEYBOARD));
    assert!(!console.apt.is_registered(AppletId::ED_2) && !console.apt.is_registered(AppletId::ANY_SYSTEM_LIBRARY));
    // The game has started it, so it is a library applet and not one of the system.
    assert_eq!(console.apt.attributes(KEYBOARD), Ok(AppletAttributes(1)));
    assert!(!console.apt.applet_info(&console.rig.m, KEYBOARD).unwrap().loaded);
    assert!(console.is_scheduled(KEYBOARD) && console.apt.has_active_applet());
    assert_eq!(console.active(), (AppletPos::Application, APP));
    assert_eq!(console.apt.manager_info(AppletPos::Library).unwrap().requested, KEYBOARD);

    let m = &mut console.rig.m;
    assert_eq!(console.apt.prepare_library(m, AppletId::ED_2), Err(ALREADY_EXISTS));
    assert_eq!(console.apt.preload_library(m, AppletId::ED_2), Err(ALREADY_EXISTS));

    // One that nobody has.
    let mut console = Console::with(false, APP, AS_APP);
    assert_eq!(console.apt.prepare_library(&mut console.rig.m, AppletId(0x409)), Err(NO_SUCH_APPLET));
    assert!(!console.apt.has_active_applet());
    console.apt.preload_library(&mut console.rig.m, KEYBOARD).unwrap();
    assert!(console.apt.applet_info(&console.rig.m, KEYBOARD).unwrap().loaded);
}

#[test]
fn library_applets_answer_and_close() {
    let mut console = Console::with(false, APP, AS_APP);
    let error = AppletId::ERROR_2;
    // The second time before the first one was cleaned up.
    for _ in 0..2 {
        console.apt.prepare_library(&mut console.rig.m, error).unwrap();
        assert!(console.apt.is_registered(error));
        let mut info = [0; 0x20];
        info[..4].copy_from_slice(&0x11_8000u32.to_le_bytes());
        console.send(APP, error, SignalType::Request, &info).unwrap();
        assert!(console.expect(APP, error, SignalType::Response).object.is_some());

        console.apt.start_library(&mut console.rig.m, error, None, vec![5; 0xF80]).unwrap();
        // It shows nothing, so it is through at once.
        assert_eq!(console.expect(APP, error, SignalType::WakeupByExit).buffer.len(), 0xF80);
        assert_eq!(console.active(), (AppletPos::Application, APP));
        assert!(!console.apt.is_registered(error) && !console.apt.is_registered(AppletId::ANY_LIBRARY));
        assert_eq!(console.apt.applets.len(), 1);
    }
    assert!(console.is_scheduled(error));
    console.update(error);
    assert!(!console.is_scheduled(error) && !console.apt.has_active_applet());
    // An event that comes too late does nothing.
    console.update(error);
    assert!(!console.is_scheduled(error));
}

#[test]
fn the_mii_selector_picks_the_mii_that_the_user_picks() {
    let mut console = Console::with(false, APP, AS_APP);
    let selector = AppletId::ED_2;
    console.apt.prepare_library(&mut console.rig.m, selector).unwrap();
    console.apt.start_library(&mut console.rig.m, selector, None, vec![0; 0x104]).unwrap();
    assert_eq!(console.active(), (AppletPos::Library, selector));
    console.update(selector);
    assert!(console.apt.next_parameter.is_none() && console.is_scheduled(selector));
    let left = console.rig.m.timing.time_left(console.apt.applet_event, 0x402).unwrap();
    assert_eq!(left, us_to_cycles(16_666) - 100);

    console.apt.host_reply(HostReply::Mii(Some(0)));
    console.update(selector);
    let answer = console.expect(APP, selector, SignalType::WakeupByExit).buffer;
    assert_eq!((answer.len(), &answer[..4]), (0x84, &[0; 4][..]));
    assert_ne!(answer[0xC..0x6C], [0; 0x60]);
    assert!(!console.is_scheduled(selector) && !console.apt.has_active_applet());
    assert_eq!(console.active(), (AppletPos::Application, APP));
}

#[test]
fn a_game_can_cancel_a_library_applet() {
    let mut console = Console::with(false, APP, AS_APP);
    console.apt.prepare_library(&mut console.rig.m, AppletId::ED_2).unwrap();
    console.apt.start_library(&mut console.rig.m, AppletId::ED_2, None, vec![0; 0x104]).unwrap();
    console.apt.cancel_library(&mut console.rig.m, false).unwrap();
    console.expect(APP, AppletId::ED_2, SignalType::WakeupByExit);
}

#[test]
fn nothing_is_started_while_a_message_waits() {
    let mut console = Console::with(false, APP, AS_APP);
    console.send(APP, APP, SignalType::Message, &[]).unwrap();
    let (apt, m) = (&mut console.apt, &mut console.rig.m);
    assert_eq!(apt.prepare_close_application(m, true), Err(PARAMETER_PRESENT));
    let refused = [
        apt.prepare_library(m, KEYBOARD),
        apt.start_library(m, KEYBOARD, None, vec![]),
        apt.prepare_close_library(true, false, false),
        apt.cancel_library(m, false),
        apt.prepare_system(HOME),
        apt.prepare_close_system(),
        apt.prepare_jump_home(m),
        apt.prepare_leave_home(),
    ];
    assert_eq!(refused, [Err(PARAMETER_PRESENT); 8]);
    // Whoever tried to start an applet goes on.
    assert_eq!(apt.active, None);
    apt.active = Some(Slot::Application);
    assert_eq!(apt.preload_library(m, KEYBOARD), Ok(()));
}

#[test]
fn applets_of_the_console_come_first() {
    let mut console = Console::with(true, APP, AS_APP);
    console.apt.prepare_library(&mut console.rig.m, KEYBOARD).unwrap();
    assert_eq!(console.started(), [0x0004_0030_0000_C802]);
    assert!(!console.apt.is_registered(KEYBOARD) && console.apt.applets.is_empty());

    // It registers itself, and its position says who started it.
    let (attributes, state, lock) = console.apt.lock_handle(&mut console.rig.m, AppletAttributes(0x105)).unwrap();
    assert_eq!((attributes, state), (AppletAttributes(0x101), 0));
    assert!(console.rig.m.kernel.get::<cal3ds_kernel::objects::Mutex>(lock).is_some());
    assert_eq!(console.apt.lock_handle(&mut console.rig.m, AS_HOME).unwrap().0, AS_HOME);
    console.register(KEYBOARD, attributes);
    let object = console.object();
    console.apt.start_library(&mut console.rig.m, KEYBOARD, Some(object.clone()), vec![9]).unwrap();
    let parameter = console.expect(KEYBOARD, APP, SignalType::Wakeup);
    assert_eq!((parameter.object, &parameter.buffer[..]), (Some(object), &[9][..]));

    // It needs the DSP. This one arrives as DspSleep, too.
    console.apt.dsp_sleep(&mut console.rig.m, KEYBOARD, None).unwrap();
    console.expect(APP, KEYBOARD, SignalType::DspSleep);
    console.apt.dsp_wake(&mut console.rig.m, KEYBOARD, None).unwrap();
    console.expect(APP, KEYBOARD, SignalType::DspSleep);
    console.apt.dsp_sleep(&mut console.rig.m, HOME, None).unwrap();
    assert!(console.apt.next_parameter.is_none());

    // A pause keeps it, all else ends it.
    let ends = [
        ((false, true, true), SignalType::WakeupByPause),
        ((true, true, true), SignalType::WakeupToJumpHome),
        ((true, true, false), SignalType::WakeupByCancel),
        ((true, false, false), SignalType::WakeupByExit),
    ];
    for ((not_pause, exiting, jump_home), signal) in ends {
        console.apt.prepare_close_library(not_pause, exiting, jump_home).unwrap();
        console.apt.close_library(&mut console.rig.m, None, vec![7]).unwrap();
        assert_eq!(console.expect(APP, KEYBOARD, signal).buffer, [7]);
        assert_eq!(console.apt.is_registered(KEYBOARD), !not_pause);
        assert_eq!(console.active(), (AppletPos::Application, APP));
        if not_pause {
            console.register(KEYBOARD, attributes);
        }
    }

    // With the setting off there are ours.
    let mut console = Console::with(true, APP, AS_APP);
    console.rig.m.settings = Settings { lle_applets: false, ..Settings::default() }.into();
    console.apt.prepare_library(&mut console.rig.m, KEYBOARD).unwrap();
    assert!(console.started().is_empty() && console.apt.is_registered(KEYBOARD));
}

#[test]
fn a_system_applet_and_back() {
    let mut console = Console::with(true, APP, AS_APP);
    console.rig.m.settings = Settings { region_value: 1, is_new_3ds: true, ..Settings::default() }.into();
    let browser = AppletId::INTERNET_BROWSER;
    let m = &mut console.rig.m;
    console.apt.prepare_system(browser).unwrap();
    console.apt.start_system(m, browser, None, vec![3]).unwrap();
    assert_eq!(console.started(), [0x0004_0030_2000_9402]);
    // The game stays, and the message waits for the applet.
    assert!(console.apt.is_registered(APP) && console.apt.next_parameter.is_none());
    console.register(browser, AS_SYSTEM);
    assert_eq!(console.expect(browser, APP, SignalType::Wakeup).buffer, [3]);
    assert_eq!((console.active(), console.apt.registered_count()), ((AppletPos::System, browser), 2));
    assert!(console.apt.is_registered(AppletId::ANY_SYSTEM) && console.apt.has_active_applet());

    // Its keyboard belongs to the system.
    let m = &mut console.rig.m;
    console.apt.prepare_library(m, AppletId::SOFTWARE_KEYBOARD_1).unwrap();
    let attributes = console.apt.lock_handle(m, AppletAttributes(1)).unwrap().0;
    assert_eq!(attributes, AppletAttributes(3));
    console.register(AppletId::SOFTWARE_KEYBOARD_1, attributes);
    assert!(!console.apt.is_registered(AppletId::ANY_LIBRARY));
    assert!(console.apt.is_registered(AppletId::ANY_SYSTEM_LIBRARY));
    console.apt.dsp_sleep(&mut console.rig.m, AppletId::SOFTWARE_KEYBOARD_1, None).unwrap();
    console.expect(browser, AppletId::SOFTWARE_KEYBOARD_1, SignalType::DspSleep);
    console.apt.finalize(&mut console.rig.m, AppletId::SOFTWARE_KEYBOARD_1).unwrap();

    let m = &mut console.rig.m;
    console.apt.prepare_close_system().unwrap();
    console.apt.close_system(m, None, vec![]).unwrap();
    assert!(!console.apt.is_registered(browser) && console.apt.next_parameter.is_none());
    assert_eq!(console.active(), (AppletPos::Application, APP));
    let m = &mut console.rig.m;
    assert_eq!(console.apt.close_system(m, None, vec![]), Err(INVALID_APPLET_SLOT));
    assert_eq!(console.apt.order_close_system(m), Err(NOT_FOUND));

    // The game can also order it to close, and is told.
    console.register(browser, AS_SYSTEM);
    console.apt.order_close_system(&mut console.rig.m).unwrap();
    console.expect(browser, APP, SignalType::WakeupByCancel);
    assert_eq!(console.apt.order_close_system(&mut console.rig.m), Err(INVALID_APPLET_SLOT));
    console.apt.close_system(&mut console.rig.m, None, vec![4]).unwrap();
    assert_eq!(console.expect(APP, browser, SignalType::WakeupByExit).buffer, [4]);
}

#[test]
fn a_system_applet_that_starts_another_is_gone() {
    for (stays, attributes) in [(false, AS_SYSTEM), (true, AppletAttributes(2 | 1 << 28))] {
        let mut console = Console::with(true, AppletId::FRIEND_LIST, attributes);
        console.apt.prepare_system(HOME).unwrap();
        console.apt.start_system(&mut console.rig.m, HOME, None, vec![]).unwrap();
        assert_eq!(console.apt.is_registered(AppletId::FRIEND_LIST), stays);
        assert_eq!(console.started(), [HOME_TITLE]);
        console.register(HOME, AS_HOME);
        console.expect(HOME, AppletId::FRIEND_LIST, SignalType::Wakeup);
    }
    let mut console = Console::with(false, APP, AS_APP);
    console.apt.prepare_system(HOME).unwrap();
    assert_eq!(console.apt.start_system(&mut console.rig.m, HOME, None, vec![]), Err(NO_SUCH_APPLET));
    assert_eq!(console.active(), (AppletPos::Application, APP));
}

#[test]
fn the_home_menu_starts_an_application_and_takes_it_back() {
    let mut console = Console::with(true, HOME, AS_HOME);
    assert_eq!(console.active(), (AppletPos::System, HOME));
    let m = &mut console.rig.m;
    *console.apt.capture_info() = Some(CaptureBufferInfo::default());
    assert_eq!(console.apt.prepare_application(m, GAME + 1, MediaType::Sdmc), Err(ResultCode::UNKNOWN));
    assert_eq!(console.apt.prepare_application(m, GAME + 3, MediaType::Sdmc), Err(INCORRECT_MEMORY_MODE));
    // No card.
    assert_eq!(console.apt.prepare_application(m, GAME, MediaType::GameCard), Err(ResultCode::UNKNOWN));
    assert_eq!(console.apt.start_application(m, vec![], vec![], false), Err(INVALID_APPLET_SLOT));
    assert!(console.apt.capture_info().is_some());
    console.apt.prepare_application(m, GAME, MediaType::Nand).unwrap();
    assert!(console.apt.capture_info().is_none());
    assert_eq!(console.apt.prepare_application(m, GAME, MediaType::Nand), Err(BUSY));
    assert_eq!(console.apt.active, Some(Slot::HomeMenu));

    console.apt.start_application(m, vec![1], vec![2], false).unwrap();
    assert_eq!(console.started(), [GAME]);
    let arg = DeliverArg { param: vec![1], hmac: vec![2], source_program_id: u64::MAX };
    assert_eq!((console.apt.take_deliver_arg(), console.apt.take_deliver_arg()), (Some(arg), None));
    // It runs at the speed of a New 3DS, and is woken once it is enabled.
    let m = &mut console.rig.m;
    console.apt.initialize(m, APP, AS_APP).unwrap();
    assert!(console.apt.next_parameter.is_none());
    assert_eq!(console.apt.running_mode(m), 4);
    console.apt.enable(m, AS_APP).unwrap();
    assert_eq!(console.apt.running_mode(m), 2);
    console.expect(APP, HOME, SignalType::Wakeup);
    // Where it was started from, whatever its id says.
    assert_eq!(console.apt.applet_info(&console.rig.m, APP).unwrap().media, MediaType::Nand);

    // HOME and back.
    let m = &mut console.rig.m;
    assert_eq!(console.apt.prepare_application(m, GAME, MediaType::Nand), Err(INVALID_APPLET_SLOT));
    console.apt.prepare_jump_home(m).unwrap();
    console.apt.jump_home(m, None, vec![8]).unwrap();
    assert_eq!(console.expect(HOME, APP, SignalType::WakeupByPause).buffer, [8]);
    assert_eq!(console.active(), (AppletPos::System, HOME));
    let m = &mut console.rig.m;
    assert_eq!(console.apt.prepare_application(m, GAME, MediaType::Nand), Err(ALREADY_EXISTS));
    console.apt.prepare_leave_home().unwrap();
    console.apt.leave_home(m, None, vec![]).unwrap();
    console.expect(APP, HOME, SignalType::WakeupByPause);
    assert!(console.started().is_empty());

    // The HOME menu closes it.
    let m = &mut console.rig.m;
    assert_eq!(console.apt.order_close_application(m), Err(INVALID_APPLET_SLOT));
    console.apt.prepare_jump_home(m).unwrap();
    console.apt.jump_home(m, None, vec![]).unwrap();
    console.expect(HOME, APP, SignalType::WakeupByPause);
    console.apt.order_close_application(&mut console.rig.m).unwrap();
    console.expect(APP, HOME, SignalType::WakeupByCancel);
    let m = &mut console.rig.m;
    console.apt.prepare_close_application(m, true).unwrap();
    console.apt.close_application(m, None, vec![6]).unwrap();
    assert_eq!(console.expect(HOME, APP, SignalType::WakeupByExit).buffer, [6]);
    assert!(!console.apt.is_registered(APP) && console.rig.m.ext.get::<ShutdownRequest>().is_none());
    assert_eq!(console.active(), (AppletPos::System, HOME));
    assert_eq!(console.apt.prepare_leave_home(), Err(INVALID_APPLET_SLOT));
}

#[test]
fn a_cancelled_application_is_told() {
    let mut console = Console::with(true, HOME, AS_HOME);
    let m = &mut console.rig.m;
    assert_eq!(console.apt.cancel_application(m), Err(INVALID_APPLET_SLOT));
    console.apt.prepare_application(m, GAME, MediaType::Sdmc).unwrap();
    console.apt.start_application(m, vec![], vec![], true).unwrap();
    assert!(console.apt.delayed_parameter.is_none());
    console.register(APP, AS_APP);
    console.apt.cancel_application(&mut console.rig.m).unwrap();
    console.expect(APP, APP, SignalType::WakeupByCancel);
    // Nobody goes on.
    let m = &mut console.rig.m;
    console.apt.prepare_close_application(m, true).unwrap();
    assert_eq!(console.apt.application_close_target, None);
    console.apt.close_application(m, None, vec![]).unwrap();
    assert!(console.apt.next_parameter.is_none() && !console.apt.application_cancelled);
}

#[test]
fn without_a_home_menu_the_emulation_ends() {
    let mut console = Console::with(true, APP, AS_APP);
    let m = &mut console.rig.m;
    assert_eq!(console.apt.prepare_close_application(m, false), Err(INVALID_APPLET_SLOT));
    console.apt.prepare_close_application(m, true).unwrap();
    console.apt.close_application(m, None, vec![]).unwrap();
    assert!(m.ext.take::<ShutdownRequest>().is_some());
    assert_eq!(console.apt.prepare_close_application(m, true), Err(INVALID_APPLET_SLOT));

    // Neither is there one after a game that does not start.
    let mut console = Console::with(true, HOME, AS_HOME);
    for title in [GAME + 2, GAME + 4] {
        console.apt.active = Some(Slot::HomeMenu);
        let m = &mut console.rig.m;
        console.apt.prepare_application(m, title, MediaType::Sdmc).unwrap();
        console.apt.start_application(m, vec![], vec![], false).unwrap();
        assert!(m.ext.take::<ShutdownRequest>().is_some());
    }
}

#[test]
fn who_makes_way_for_the_home_menu() {
    // A game without a running HOME menu starts it.
    let mut console = Console::with(true, APP, AS_APP);
    *console.apt.capture_info() = Some(CaptureBufferInfo::default());
    console.apt.prepare_jump_home(&mut console.rig.m).unwrap();
    assert_eq!((console.started(), console.apt.capture_info().is_some()), (vec![HOME_TITLE], false));
    // Not beside a system applet, where the C++ ends the program.
    console.register(AppletId::CAMERA, AS_SYSTEM);
    console.apt.prepare_jump_home(&mut console.rig.m).unwrap();
    assert!(console.started().is_empty());

    let cases = [
        (KEYBOARD, AppletAttributes(1), false, Some(SignalType::WakeupByCancel)),
        (KEYBOARD, AppletAttributes(3), false, Some(SignalType::WakeupToJumpHome)),
        (KEYBOARD, AppletAttributes(3), true, Some(SignalType::WakeupByCancel)),
        (HOME, AS_HOME, false, Some(SignalType::WakeupToJumpHome)),
        (AppletId::CAMERA, AS_SYSTEM, false, None),
    ];
    for (app, attributes, has_system, signal) in cases {
        let mut console = Console::with(true, app, attributes);
        if has_system {
            console.register(AppletId::MIIVERSE, AS_SYSTEM);
        }
        console.apt.prepare_jump_home(&mut console.rig.m).unwrap();
        console.apt.jump_home(&mut console.rig.m, None, vec![]).unwrap();
        match signal {
            Some(signal) => _ = console.expect(app, app, signal),
            None => assert!(console.apt.next_parameter.is_none()),
        }
    }
}

struct Folder(PathBuf);
impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("cal3ds-apt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        Self(path)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_jump_restarts_the_console() {
    let folder = Folder::new("jump");
    let mut console = Console::with(true, APP, AS_APP);
    console.rig.m.dirs = UserDirs::new(folder.0.clone());
    install::<Cfg>(&mut console.rig.m);
    install::<Fs>(&mut console.rig.m);
    console.apt.place_mut(Slot::Application).title_id = GAME;
    assert_eq!(console.apt.jump_parameters(), ((u64::MAX, MediaType::Nand), (u64::MAX, MediaType::Nand)));

    // The eShop of Japan is that of the USA here. It is not installed, so the game starts again.
    let m = &mut console.rig.m;
    console.apt.prepare_jump(m, 0x0004_0010_0002_0900, MediaType::Nand, JumpFlags::UseInput).unwrap();
    let shop = 0x0004_0010_0002_1900;
    assert_eq!(console.apt.jump_parameters(), ((GAME, MediaType::Sdmc), (shop, MediaType::Nand)));
    let arg = DeliverArg { param: vec![1], hmac: vec![2], source_program_id: u64::MAX };
    console.apt.jump(m, arg.clone()).unwrap();
    let chainload = m.ext.take::<Chainload>().unwrap();
    assert_eq!((chainload.path, chainload.memory_mode), (PathBuf::new(), None));
    assert!(!console.apt.is_registered(APP));
    assert_eq!(console.apt.take_deliver_arg(), Some(DeliverArg { source_program_id: GAME, ..arg.clone() }));

    let path = title_paths::content_path(&console.rig.m.dirs, MediaType::Nand, shop, 0, false);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, []).unwrap();
    console.apt.jump(&mut console.rig.m, arg.clone()).unwrap();
    assert_eq!(console.rig.m.ext.take::<Chainload>().unwrap().path, path);

    // Itself, from a card.
    let card = folder.0.join(format!("{GAME:X}"));
    std::fs::write(&card, []).unwrap();
    console.rig.m.with::<Fs, _>(|fs, _| fs.set_gamecard(Some(card.clone())));
    let place = console.apt.place_mut(Slot::Application);
    (place.title_id, place.media) = (GAME, Some(MediaType::GameCard));
    let m = &mut console.rig.m;
    console.apt.prepare_jump(m, 0, MediaType::Nand, JumpFlags::UseCurrent).unwrap();
    console.apt.jump(m, arg.clone()).unwrap();
    assert_eq!(m.ext.take::<Chainload>().unwrap().path, card);
    assert_eq!(console.apt.take_deliver_arg(), Some(arg.clone()));
    assert!(console.apt.prepare_jump(m, 0, MediaType::Nand, JumpFlags::UseStored).is_err());
    assert!(title_launch::launch(m, MediaType::GameCard, GAME).is_ok());
    assert_eq!(title_launch::launch(m, MediaType::GameCard, GAME + 1).err(), Some(LoadError::InvalidFormat));

    // A HOME menu does it itself.
    console.register(HOME, AS_HOME);
    console.apt.jump(&mut console.rig.m, arg).unwrap();
    console.expect(HOME, APP, SignalType::WakeupToLaunchApplication);
    assert!(console.rig.m.ext.get::<Chainload>().is_none());
    assert_eq!(console.active(), (AppletPos::System, HOME));
}

#[test]
fn the_setup_of_the_console_starts_applets_of_its_region() {
    let folder = Folder::new("setup");
    let mut console = Console::with(true, APP, AS_APP);
    console.rig.m.dirs = UserDirs::new(folder.0.clone());
    // Of a console from Korea. The setting says USA.
    let mut secure_info = vec![1; 0x111];
    secure_info[0x100] = 5;
    std::fs::create_dir_all(folder.0.join("user/nand/rw/sys")).unwrap();
    std::fs::write(folder.0.join("user/nand/rw/sys/SecureInfo_A"), secure_info).unwrap();
    install::<Cfg>(&mut console.rig.m);

    for (is_setup, keyboard, home) in
        [(false, 0x0004_0030_0000_C802, HOME_TITLE), (true, 0x0004_0030_0000_DE02, 0x0004_0030_0000_A902)]
    {
        let m = &mut console.rig.m;
        if is_setup {
            m.ext.insert(InitialSetup);
        }
        console.apt.prepare_library(m, KEYBOARD).unwrap();
        console.apt.preload_library(m, KEYBOARD).unwrap();
        console.apt.prepare_system(HOME).unwrap();
        console.apt.start_system(m, HOME, None, vec![]).unwrap();
        console.apt.active = Some(Slot::Application);
        // A jump does not ask whose region it is.
        console.apt.prepare_jump_home(m).unwrap();
        assert_eq!(console.started(), [keyboard, keyboard, home, HOME_TITLE]);
    }
}

#[test]
fn the_newest_home_menu() {
    let mut console = Console::with(true, APP, AS_APP);
    assert_eq!(console.apt.prepare_newest_home(&console.rig.m), Err(INVALID_APPLET_SLOT));
    let mut console = Console::with(true, HOME, AS_HOME);
    console.apt.place_mut(Slot::HomeMenu).title_id = HOME_TITLE;
    for (is_new_3ds, mode, is_standard) in [
        (true, MemoryMode::NewProd, true),
        (true, MemoryMode::NewDev1, false),
        (false, MemoryMode::Prod, true),
        (false, MemoryMode::Dev2, false),
    ] {
        let m = &mut console.rig.m;
        m.settings = Settings { is_new_3ds, ..Settings::default() }.into();
        m.kernel.memory.mode = mode;
        assert_eq!(console.apt.start_newest_home(m), Err(ALREADY_EXISTS));
        let result = console.apt.prepare_newest_home(m);
        assert_eq!(result, if is_standard { Err(ALREADY_EXISTS) } else { Ok(()) });
        if !is_standard {
            console.apt.start_newest_home(m).unwrap();
            assert!(m.ext.take::<Chainload>().is_some());
        }
    }
}

#[test]
fn old_and_new_consoles() {
    let mut console = Console::with(true, APP, AS_APP);
    for is_new_3ds in [false, true] {
        let m = &mut console.rig.m;
        m.settings = Settings { is_new_3ds, ..Settings::default() }.into();
        assert_eq!(console.apt.target_platform(m), u8::from(is_new_3ds));
        assert_eq!(console.apt.running_mode(m), 1);
        title_launch::launch(m, MediaType::Sdmc, GAME).unwrap();
        assert_eq!(m.kernel.running_804mhz(), is_new_3ds);
    }
    assert_eq!(console.apt.running_mode(&console.rig.m), 2);
    console.apt.place_mut(Slot::Application).registered = false;
    assert_eq!(console.apt.running_mode(&console.rig.m), 4);
}

#[test]
fn command_0x54() {
    let mut console = Console::new(false);
    assert_eq!(console.apt.unknown54(0), Err(APP_NOT_RUNNING));
    console.register(APP, AS_APP);
    assert_eq!(console.apt.unknown54(0x80), Err(INVALID_ARGUMENT));
    let ask = |console: &mut Console, media, parameters: [u32; 4]| {
        console.apt.program_id_for_debug(APP, GAME, media);
        parameters.map(|parameter| console.apt.unknown54(parameter).unwrap())
    };
    let (no, yes) = (MediaType::Nand, MediaType::Sdmc);
    // The update of a title on a card is on the SD card.
    assert_eq!(ask(&mut console, MediaType::GameCard, [0, 1, 0x40, 0x42]), [no, yes, yes, yes]);
    assert_eq!(ask(&mut console, MediaType::Sdmc, [0, 1, 0x40, 0x42]), [yes, yes, no, no]);
    assert_eq!(ask(&mut console, MediaType::Nand, [0, 1, 0x40, 0x42]), [no, yes, no, no]);
}

#[test]
fn the_picture_of_the_game_comes_back() {
    let mut console = Console::with(true, APP, AS_APP);
    let shown = |console: &Console| {
        let mut bytes = vec![0; 256 * 400 * 2];
        console.rig.m.mem.phys(PAddr(VRAM_PADDR + 0x50_0000), bytes.len() as u32).unwrap().copy_to(0, &mut bytes);
        bytes
    };
    console.rig.m.mem.write_phys(PAddr(VRAM_PADDR + 0x27_3000), &[0xA5; 240 * 400 * 2]);
    // Too short: the answer comes all the same.
    console.send(APP, HOME, SignalType::RequestForSysApplet, &[0; 0x1F]).unwrap();
    console.expect(APP, HOME, SignalType::Response);
    assert!(console.apt.suspended_capture_info().is_none() && console.apt.picture.is_empty());

    let info = CaptureBufferInfo { size: 0x20, top_format: 2, bottom_format: u32::MAX, ..Default::default() };
    console.send(APP, HOME, SignalType::RequestForSysApplet, bytemuck::bytes_of(&info)).unwrap();
    let answer = console.expect(APP, HOME, SignalType::Response);
    assert!(answer.buffer.is_empty() && answer.object.is_none());
    assert_eq!(*console.apt.suspended_capture_info(), Some(info));
    let picture = shown(&console);
    assert_eq!(picture.iter().filter(|byte| **byte == 0xA5).count(), 240 * 400 * 2);

    // A state only has it while there is an applet.
    let small = console.save(StateMode::SaveState).len();
    console.register(AppletId::CAMERA, AS_SYSTEM);
    assert!(small < 0x1000 && console.save(StateMode::SaveState).len() > 0xE_7000);

    // A library applet over the system applet drew there.
    console.apt.active = Some(Slot::SystemApplet);
    console.apt.prepare_library(&mut console.rig.m, KEYBOARD).unwrap();
    console.register(KEYBOARD, AppletAttributes(3));
    console.rig.m.mem.write_phys(PAddr(VRAM_PADDR + 0x50_0000), &[1; 256 * 400 * 2]);
    console.apt.prepare_close_library(true, false, false).unwrap();
    console.apt.close_library(&mut console.rig.m, None, vec![]).unwrap();
    console.expect(AppletId::CAMERA, KEYBOARD, SignalType::WakeupByExit);
    assert!(shown(&console) == picture);
}

#[test]
fn run_ahead_does_not_start_programs() {
    let mut console = Console::with(true, HOME, AS_HOME);
    console.apt.jumped_home_from = Some(Slot::HomeMenu);
    console.apt.home_menu_to_start = Some(HOME_TITLE);
    let before = console.save(StateMode::RunAhead);
    type Step = fn(&mut AppletManager, &mut Machine) -> KResult;
    let steps: [Step; 9] = [
        |apt, m| apt.prepare_library(m, KEYBOARD),
        |apt, m| apt.preload_library(m, KEYBOARD),
        |apt, m| apt.start_library(m, KEYBOARD, None, vec![]),
        |apt, _| apt.prepare_system(KEYBOARD),
        |apt, m| apt.start_system(m, AppletId::CAMERA, None, vec![]),
        |apt, m| apt.jump_home(m, None, vec![]),
        |apt, m| apt.prepare_application(m, GAME, MediaType::Sdmc),
        |apt, m| apt.start_application(m, vec![], vec![], false),
        // These come from a program that ends.
        |_, m| {
            request_shutdown(m);
            title_launch::reboot(m, MediaType::Nand, GAME, None);
            assert!(title_launch::launch(m, MediaType::Nand, GAME).is_err());
            Ok(())
        },
    ];
    for (i, step) in steps.into_iter().enumerate() {
        speculation::set_active(true);
        let result = step(&mut console.apt, &mut console.rig.m);
        speculation::set_active(false);
        assert_eq!((result, speculation::take_abort()), (Ok(()), true), "{i}");
        assert!(console.save(StateMode::RunAhead) == before, "{i}");
    }
    let ext = &console.rig.m.ext;
    assert!(ext.get::<ShutdownRequest>().is_none() && ext.get::<Chainload>().is_none());
    assert!(console.started().is_empty());
}

#[test]
fn home_and_power() {
    for has_hid in [true, false] {
        let mut console = Console::with(true, APP, AS_APP);
        if has_hid {
            install::<Hid>(&mut console.rig.m);
        }
        let press = |console: &mut Console, buttons| {
            console.pad.0.store(buttons, Relaxed);
            console.rig.m.timing.unschedule(console.apt.button_event, 0);
            console.apt.update_buttons(&mut console.rig.m, 0);
            assert!(console.rig.m.timing.time_left(console.apt.button_event, 0).is_some());
            [APP, HOME].map(|app| console.apt.inquire_notification(app).ok())
        };
        let nothing = Some(Notification::None);
        // Without a HOME menu they do nothing, later neither.
        assert_eq!(press(&mut console, button::HOME), [nothing, None]);
        assert_eq!(press(&mut console, 0), [nothing, None]);
        if has_hid {
            console.pad.0.store(button::HOME, Relaxed);
            console.rig.m.with::<Hid, _>(|hid, m| hid.read_host(m, button::ZL));
        }
        console.register(HOME, AS_HOME);
        assert_eq!(press(&mut console, 0), [nothing; 2]);

        // To the active one, once per press.
        let home = Some(Notification::HomeButtonSingle);
        assert_eq!(press(&mut console, button::HOME), [home, nothing]);
        assert_eq!(press(&mut console, button::HOME), [nothing; 2]);
        assert_eq!(press(&mut console, 0), [nothing; 2]);
        // A frame that is thrown away does not take it.
        speculation::set_active(true);
        assert_eq!(press(&mut console, button::HOME), [nothing; 2]);
        speculation::set_active(false);
        assert_eq!(press(&mut console, button::HOME), [home, nothing]);
        // To all.
        let power = Some(Notification::PowerButtonClick);
        assert_eq!(press(&mut console, button::HOME | button::POWER), [power; 2]);
        assert_eq!(press(&mut console, 0), [nothing; 2]);
        if has_hid {
            let input = crate::hid::InputOverride { power: true, ..Default::default() };
            console.rig.m.with::<Hid, _>(|hid, _| hid.set_input_override(input));
            assert_eq!(press(&mut console, 0), [power; 2]);
        }
    }
}

#[test]
fn a_state_has_everything() {
    let mut console = Console::with(false, HOME, AS_HOME);
    console.register(APP, AS_APP);
    console.apt.active = Some(Slot::Application);
    console.apt.prepare_library(&mut console.rig.m, AppletId::ED_2).unwrap();
    console.apt.start_library(&mut console.rig.m, AppletId::ED_2, None, vec![0; 0x104]).unwrap();
    let object = Some(console.object());
    let parameter =
        |signal, object| MessageParameter { sender: APP, destination: HOME, signal, object, buffer: vec![1, 2, 3] };
    console.apt.send(&mut console.rig.m, parameter(SignalType::Message, object)).unwrap();
    let apt = &mut console.apt;
    apt.delayed_parameter = Some(parameter(SignalType::WakeupToLaunchApplication, None));
    apt.jump = Jump { next: (1, MediaType::Sdmc), flags: JumpFlags::UseCurrent, current: (2, MediaType::GameCard) };
    apt.start = Some((3, MediaType::GameCard));
    apt.set_deliver_arg(Some(DeliverArg { param: vec![4], hmac: vec![5; 0x20], source_program_id: 6 }));
    apt.set_sys_menu_arg(Some([7; 0x40]));
    apt.home_menu_to_start = Some(8);
    apt.next_app_media = Some(MediaType::Sdmc);
    apt.capture_info = Some(CaptureBufferInfo { size: 9, ..Default::default() });
    apt.suspended_capture_info = Some(CaptureBufferInfo { size: 10, ..Default::default() });
    apt.picture = vec![11; capture::SIZE];
    apt.library_closing_signal = SignalType::WakeupByPause;
    apt.system_launcher = Some(Slot::SystemApplet);
    apt.jumped_home_from = Some(Slot::HomeMenu);
    (apt.closing_system, apt.closing_application, apt.application_cancelled) = (true, false, true);
    apt.application_close_target = Some(Slot::LibraryApplet);
    apt.place_mut(Slot::Application).notification = Notification::TrySleep;

    for mode in [StateMode::SaveState, StateMode::RunAhead] {
        let state = console.save(mode);
        let empty = AppletManager { applet_event: console.apt.applet_event, ..blank(&mut console.rig) };
        let old = std::mem::replace(&mut console.apt, empty);
        assert!(console.save(mode) != state);
        for len in [0, 20, 100, state.len() - 1] {
            assert_eq!(console.load(&state[..len], mode), Err(StateError::Truncated));
        }
        assert_eq!(console.load(&state, mode), Ok(()));
        assert!(console.save(mode) == state);
        assert_eq!(console.apt.lock, old.lock);
        assert_eq!(console.apt.places[0].parameter_event, old.places[0].parameter_event);
    }
    // The selector goes on.
    console.apt.cancel(None, None);
    if console.apt.applets[0].applet.is_active() {
        console.update(AppletId::ED_2);
        console.apt.host_reply(HostReply::Mii(None));
        console.update(AppletId::ED_2);
    }
    assert_eq!(console.expect(APP, AppletId::ED_2, SignalType::WakeupByExit).buffer[3], 1);
}
/// A manager on a machine that has the events already.
fn blank(rig: &mut Rig) -> AppletManager {
    let mut other = Rig::new();
    let mut apt = AppletManager::new(&mut other.m);
    apt.lock = rig.m.kernel.create_mutex(None, "");
    apt.places = Slot::ALL.map(|_| Place::new(&mut rig.m));
    apt
}

/// Commands in any order and with any numbers get answers.
#[test]
fn no_order_of_commands_ends_the_program() {
    let mut seed = 0x2545_F491u32;
    let mut random = |below: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % below
    };
    let apps = [0, 0x100, 0x101, 0x103, 0x110, 0x200, 0x201, 0x300, 0x400, 0x401, 0x402, 0x406, 0x407, 0x409, 0x999];
    for round in 0..150 {
        let mut console = Console::new(round % 2 == 0);
        for _ in 0..80 {
            let app = AppletId(apps[random(15) as usize]);
            let other = AppletId(apps[random(15) as usize]);
            let attributes = AppletAttributes(random(8) | random(4) << 28);
            let [a, b, c] = std::array::from_fn(|_| random(2) == 0);
            let media = [MediaType::Nand, MediaType::Sdmc, MediaType::GameCard][random(3) as usize];
            let title = GAME + u64::from(random(5));
            let buffer = vec![random(6) as u8; [0, 0x20, 0x104, 0x400][random(4) as usize]];
            let signal = SignalType::ALL[random(18) as usize];
            let flags = [JumpFlags::UseInput, JumpFlags::UseStored, JumpFlags::UseCurrent][random(3) as usize];
            let (apt, m) = (&mut console.apt, &mut console.rig.m);
            match random(40) {
                0..4 => _ = apt.initialize(m, app, attributes),
                4..6 => _ = apt.enable(m, attributes),
                6 => _ = apt.finalize(m, app),
                7..9 => _ = apt.receive(m, app),
                9 => _ = apt.glance(m, app),
                10 => _ = apt.cancel(a.then_some(app), b.then_some(other)),
                11 | 12 => {
                    let object = None;
                    _ = apt.send(m, MessageParameter { sender: app, destination: other, signal, object, buffer });
                }
                13 => _ = apt.prepare_library(m, app),
                14 => _ = apt.preload_library(m, app),
                15 => _ = apt.start_library(m, app, None, buffer),
                16 => _ = apt.prepare_close_library(a, b, c),
                17 => _ = apt.close_library(m, None, buffer),
                18 => _ = apt.cancel_library(m, a),
                19 => _ = apt.dsp_sleep(m, app, None),
                20 => _ = apt.prepare_system(app),
                21 => _ = apt.start_system(m, app, None, buffer),
                22 => _ = apt.close_system(m, None, buffer),
                23 => _ = apt.order_close_system(m),
                24 => _ = apt.prepare_jump_home(m),
                25 => _ = apt.jump_home(m, None, buffer),
                26 => _ = apt.leave_home(m, None, buffer),
                27 => _ = apt.order_close_application(m),
                28 => _ = apt.prepare_close_application(m, a),
                29 => _ = apt.close_application(m, None, buffer),
                30 => _ = apt.prepare_jump(m, title, media, flags),
                31 => _ = apt.jump(m, DeliverArg { param: buffer, hmac: vec![], source_program_id: 0 }),
                32 => _ = apt.prepare_application(m, title, media),
                33 => _ = apt.start_application(m, buffer, vec![], a),
                34 => _ = apt.cancel_application(m),
                35 => _ = apt.notify(m, Notification::SleepQuery),
                36 => apt.host_reply(HostReply::Mii(a.then_some(0))),
                37 => apt.host_reply(HostReply::Keyboard { text: "a".into(), button: 0 }),
                _ => {
                    let running: Vec<_> = apt.applets.iter().map(|host| host.applet.id()).collect();
                    running.into_iter().for_each(|app| console.update(app));
                }
            }
            // At most one update is due for each applet, and none for others.
            for app in apps.map(AppletId) {
                let hosted = console.apt.applets.iter().filter(|host| host.applet.id() == app).count();
                assert_eq!(hosted, usize::from(console.is_scheduled(app)), "{app:X?}");
            }
        }
    }
}
