// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-gdbstub`: a client on the network debugs small programs that run on a whole console, with each of
//! the processors.

use super::*;
use cal3ds_api::host::{Host, HostEvent, InputState};
use cal3ds_api::regions::{HEAP_VADDR, PAGE_SIZE};
use cal3ds_api::settings::{GraphicsApi, SinkType};
use cal3ds_api::{KRef, Settings, StateMode};
use cal3ds_fs::{LoadError, LoadResult};
use cal3ds_hle::loader_api::{AppLoader, FileType, Loaders};
use cal3ds_hle::services::LleModules;
use cal3ds_kernel::Machine;
use cal3ds_kernel::objects::{LimitCategory, NewThread};
use cal3ds_kernel::process::{Segment, VmaState, perm};
use std::fs;
use std::io::{ErrorKind, Read, Write as _};
use std::net::{Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::session::{OpenRequest, RunOutcome};
use crate::system::Parts;

const TITLE: u64 = 0x0004_0000_0000_1234;
const ENTRY: u32 = 0x10_0000;
const HEAP: u32 = HEAP_VADDR;

/// mov r4, #HEAP;  loop: ldr r1, [r4];  add r1, r1, #1;  str r1, [r4];  b loop
const SPINNER: [u32; 5] = [0xE3A0_4302, 0xE594_1000, 0xE281_1001, 0xE584_1000, 0xEAFF_FFFB];
/// add r0, pc, #1;  bx r0;  then in Thumb  loop: adds r1, #1;  nop;  b loop
const THUMB: [u32; 4] = [0xE28F_0001, 0xE12F_FF10, 0x46C0_3101, 0x46C0_E7FC];
/// mov r2, #0;  ldr r1, [r2];  str r1, [r2];  udf;  b .
const STRAY: [u32; 5] = [0xE3A0_2000, 0xE592_1000, 0xE582_1000, 0xE7F0_00F0, 0xEAFF_FFFE];
/// mov r0, #HEAP;  mov r1, #0;  svcOutputDebugString;  ldr r2, [r0, #136];  str r2, [r0, #0x200];  b .
const HIO: [u32; 6] = [0xE3A0_0302, 0xE3A0_1000, 0xEF00_003D, 0xE590_2088, 0xE580_2200, 0xEAFF_FFFE];
/// svcExitProcess
const LEAVER: [u32; 2] = [0xEF00_0003, 0xEAFF_FFFE];

struct Program(PathBuf);
impl AppLoader for Program {
    fn file_type(&self) -> FileType {
        FileType::Elf
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn program_id(&mut self) -> LoadResult<u64> {
        Ok(TITLE)
    }
    fn load(&mut self, m: &mut Machine) -> LoadResult<KRef> {
        let mut memory = fs::read(&self.0).map_err(|_| LoadError::Error)?;
        memory.resize(PAGE_SIZE as usize, 0);
        let segment = Segment { offset: 0, addr: VAddr(ENTRY), size: PAGE_SIZE };
        let segments = [segment, Segment::default(), Segment::default()];
        let code = CodeSet { name: "game".into(), program_id: TITLE, segments, entry: VAddr(ENTRY), memory };
        let process = m.kernel.create_process(&m.timing, code);
        let limit = m.kernel.limit(LimitCategory::Application).and_then(|limit| m.kernel.strong(limit));
        m.kernel.get_mut::<Process>(process.id()).unwrap().resource_limit = limit;
        m.run_process(process.id(), 48, PAGE_SIZE).unwrap();
        let rw = perm::READ | perm::WRITE;
        m.kernel.heap_allocate(process.id(), VAddr(HEAP), 4 * PAGE_SIZE, rw, VmaState::Private, false).unwrap();
        Ok(process)
    }
}

struct Nobody;
impl Host for Nobody {
    fn input(&self) -> InputState {
        InputState::default()
    }
    fn event(&self, _: HostEvent) {}
}

const TEST_PARTS: Parts = Parts {
    loaders: Loaders { open: |path, _, _| Ok(Box::new(Program(path.into()))) },
    services: |m, _, _, _| {
        m.ext.insert(LleModules::default());
        Ok(())
    },
    cheats: |_| {},
};

struct Rig {
    b: Backend,
    client: TcpStream,
    received: Vec<u8>,
    folder: PathBuf,
}
impl Drop for Rig {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.folder);
    }
}

/// The processors that this machine can have.
fn processors() -> Vec<Settings> {
    let settings = |use_cpu_jit, use_fastinterp| Settings { use_cpu_jit, use_fastinterp, ..Settings::default() };
    let mut all = vec![settings(false, false), settings(false, true)];
    if cfg!(target_arch = "aarch64") {
        all.push(settings(true, false));
    }
    all
}
fn on_each(name: &str, program: &[u32], test: impl Fn(&mut Rig)) {
    for (index, settings) in processors().into_iter().enumerate() {
        println!("{name}: processor {index}");
        test(&mut Rig::with(&format!("{name}{index}"), program, settings));
    }
}

impl Rig {
    fn new(name: &str, program: &[u32]) -> Self {
        Self::with(name, program, processors().remove(0))
    }
    fn with(name: &str, program: &[u32], settings: Settings) -> Self {
        let folder = std::env::temp_dir().join(format!("cal3ds-gdb-{}-{name}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let dump = folder.join("program");
        fs::write(&dump, bytemuck::cast_slice(program)).unwrap();
        let settings = Settings {
            graphics_api: GraphicsApi::Software,
            output_type: SinkType::Null,
            frame_limit: 0.0,
            is_new_3ds: false,
            use_gdbstub: true,
            gdbstub_port: 0,
            ..settings
        };
        let request = OpenRequest {
            dump,
            game_card: None,
            user_dir: folder.join("user"),
            cache_dir: folder.join("cache"),
            bundled_mods: None,
            settings: Arc::new(settings),
            driver: None,
            start_state: None,
            nce_runner: None,
            room: None,
            movie: None,
        };
        let b = Backend::open_with(request, Arc::new(Nobody), [None, None], TEST_PARTS).unwrap();
        let client = Self::connect(&b);
        Self { b, client, received: Vec::new(), folder }
    }
    fn connect(b: &Backend) -> TcpStream {
        let client = TcpStream::connect((Ipv4Addr::LOCALHOST, b.gdb.as_ref().unwrap().server.port)).unwrap();
        client.set_read_timeout(Some(Duration::from_millis(1))).unwrap();
        client.set_nodelay(true).unwrap();
        client
    }
    fn reconnect(&mut self) {
        self.client = Self::connect(&self.b);
        self.received.clear();
    }

    fn turn(&mut self) {
        self.b.poll_gdb();
        self.b.run_slice(false);
    }
    fn send(&mut self, command: &str) {
        let sum = command.bytes().fold(0u8, u8::wrapping_add);
        self.client.write_all(format!("${command}#{sum:02x}").as_bytes()).unwrap();
    }
    /// A whole packet that has come. `Err` if the connection is closed.
    fn receive(&mut self) -> Result<Option<String>, ()> {
        let mut buffer = [0; 4096];
        match self.client.read(&mut buffer) {
            Ok(0) => return Err(()),
            Ok(len) => self.received.extend(&buffer[..len]),
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return Err(()),
        }
        let Some(start) = self.received.iter().position(|byte| *byte == b'$') else { return Ok(None) };
        let Some(len) = self.received[start..].iter().position(|byte| *byte == b'#') else { return Ok(None) };
        if self.received.len() < start + len + 3 {
            return Ok(None);
        }
        let packet: Vec<u8> = self.received.drain(..start + len + 3).skip(start).collect();
        let (payload, sum) = (&packet[1..len], &packet[len + 1..]);
        assert_eq!(sum, format!("{:02x}", payload.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte))).as_bytes());
        Ok(Some(String::from_utf8(payload.into()).unwrap()))
    }
    /// The reply to a command, while no guest code runs.
    fn ask(&mut self, command: &str) -> String {
        self.send(command);
        for _ in 0..20_000 {
            self.b.poll_gdb();
            if let Some(reply) = self.receive().unwrap() {
                return reply;
            }
        }
        panic!("no reply to {command}");
    }
    /// The next packet while the console runs.
    fn wait(&mut self) -> String {
        for _ in 0..20_000 {
            self.turn();
            if let Some(reply) = self.receive().unwrap() {
                return reply;
            }
        }
        panic!("nothing came");
    }
    fn run(&mut self, command: &str) -> String {
        self.send(command);
        self.wait()
    }
    /// Nothing comes for a while.
    fn quiet(&mut self) {
        for _ in 0..30 {
            self.turn();
            assert_eq!(self.receive(), Ok(None));
        }
    }
    fn wait_for_end(&mut self) {
        for _ in 0..20_000 {
            self.turn();
            if self.receive().is_err() {
                return;
            }
        }
        panic!("the connection stays");
    }
    /// Lets the process go on and waits until it did.
    fn go(&mut self) {
        let stopped = |rig: &Self| !rig.b.gdb.as_ref().unwrap().target().unwrap().is_running;
        self.send("c");
        while stopped(self) {
            self.b.poll_gdb();
        }
    }

    fn space(&self) -> AddressSpace {
        let kernel = &self.b.machine.kernel;
        let process = kernel.process_by_id(self.b.title_process).unwrap();
        kernel.get::<Process>(process).unwrap().vm.space.clone()
    }
    fn word(&self, addr: u32) -> u32 {
        self.space().read(VAddr(addr))
    }
    fn register(&mut self, id: u32) -> u32 {
        let digits = self.ask(&format!("p{id:x}"));
        u32::from_str_radix(&digits, 16).unwrap().swap_bytes()
    }
    fn thread(&self) -> u32 {
        let kernel = &self.b.machine.kernel;
        kernel.threads().map(|(_, thread)| thread.id).min().unwrap()
    }
    fn add_thread(&mut self, entry: u32) -> u32 {
        let m = &mut self.b.machine;
        let owner = m.kernel.process_by_id(self.b.title_process).unwrap();
        let new = NewThread {
            name: "second".into(),
            entry: VAddr(entry),
            priority: 48,
            arg: 0,
            processor: 1,
            stack_top: VAddr(HEAP + 0x4000),
            owner,
            ready: true,
        };
        let thread = m.kernel.create_thread(&mut m.timing, new).unwrap();
        m.kernel.get::<Thread>(thread.id()).unwrap().id
    }
}

/// The start of the report of a stop.
fn at(signal: i32, pc: u32) -> String {
    format!("T{signal:02x}0f:{:08x};0d:", pc.swap_bytes())
}
macro_rules! assert_stop {
    ($report:expr, $signal:expr, $pc:expr) => {{
        let report = $report;
        assert!(report.starts_with(&at($signal, $pc)), "{report} is not {}", at($signal, $pc));
        report
    }};
}

#[test]
fn a_client_looks_around() {
    let mut rig = Rig::new("look", &SPINNER);
    let supported = "PacketSize=270c;qXfer:features:read+;qXfer:osdata:read+;qXfer:threads:read+;vContSupported+";
    assert_eq!(rig.ask("qSupported:multiprocess+;swbreak+"), supported);
    assert_eq!(rig.ask("vMustReplyEmpty"), "");
    assert_eq!(rig.ask("vCont?"), "vCont;c;C;s;S");
    assert_eq!(rig.ask("qTStatus"), "T0");
    assert_eq!(rig.ask("qSymbol::"), "");
    assert_eq!(rig.ask("X"), "");
    // No process yet.
    for command in ["g", "p0", "m100000,4", "Z0,100000,4", "T1", "Hg0", "qfThreadInfo", "vCont;c", "s", "vAttach;1"] {
        assert_eq!(rig.ask(command), "E01", "{command}");
    }
    assert_eq!(rig.ask("Hc-1"), "OK");
    assert!(!rig.b.gdb.as_ref().unwrap().is_connected());

    let thread = rig.thread();
    let report = assert_stop!(rig.ask("?"), 0, ENTRY);
    assert!(report.ends_with(&format!(";thread:{thread:x};")), "{report}");
    assert!(rig.b.gdb.as_ref().unwrap().is_connected());
    // In case it was lost.
    rig.client.write_all(b"-").unwrap();
    while rig.receive().unwrap().is_none_or(|again| again != report) {}
    // A damaged packet is asked for again, and not handled.
    rig.client.write_all(b"$g#00").unwrap();
    while !rig.received.ends_with(b"-") {
        assert_eq!(rig.receive(), Ok(None));
    }
    let xml = rig.ask("qXfer:features:read:target.xml:0,fff");
    assert!(xml.starts_with("l<?xml version=\"1.0\"?>\n<!DOCTYPE") && xml.ends_with("</target>\n"));
    assert_eq!(xml.matches("<reg ").count(), 17 + 16 + 2);
    assert_eq!(rig.ask("qAttached"), "1");
    assert_eq!(rig.ask("qfThreadInfo"), format!("m{thread:x}"));
    assert_eq!(rig.ask("qsThreadInfo"), "l");
    let threads = format!("<threads><thread id=\"{thread:x}\" name=\"Thread {thread:x}\"></thread></threads>");
    assert_eq!(rig.ask("qXfer:threads:read::0,fff"), format!("l<?xml version=\"1.0\"?>{threads}"));
    let item = format!("<column name=\"pid\">{}</column><column name=\"command\">game</column>", rig.b.title_process);
    assert_eq!(
        rig.ask("qXfer:osdata:read:processes:0,fff"),
        format!("l<osdata type=\"processes\"><item>{item}</item></osdata>")
    );
    assert_eq!([rig.ask(&format!("T{thread:x}")), rig.ask("T999")], ["OK", "E01"]);
    assert_eq!([rig.ask(&format!("Hg{thread:x}")), rig.ask("Hg999"), rig.ask("Hc999")], ["OK", "OK", "E01"]);
    // It stays where it is, while time passes.
    let before = rig.b.machine.timing.global_ticks();
    rig.quiet();
    assert!(rig.b.machine.timing.global_ticks() > before);
    assert_eq!(rig.word(HEAP), 0);
}

#[test]
fn registers_and_memory_can_be_changed() {
    let mut rig = Rig::new("change", &SPINNER);
    rig.ask("?");
    let all = rig.ask("g");
    assert_eq!(all.len(), ALL_REGISTERS_LEN);
    assert_eq!(all[8 * 15..][..8], *"00001000");
    // One after the other, and all of them come out in their places.
    for (id, value) in [(0, "78563412"), (0xE, "01000000"), (0x19, "1f000060")] {
        assert_eq!([rig.ask(&format!("P{id:x}={value}")), rig.ask(&format!("p{id:x}"))], ["OK", value]);
    }
    for (id, value) in [(0x1A, "0102030405060708"), (0x29, "1112131415161718")] {
        assert_eq!([rig.ask(&format!("P{id:x}={value}")), rig.ask(&format!("p{id:x}"))], ["OK", value]);
    }
    for (id, value) in [(0x2A, "00000003"), (0x2B, "00000040")] {
        assert_eq!([rig.ask(&format!("P{id:x}={value}")), rig.ask(&format!("p{id:x}"))], ["OK", value]);
    }
    let target = rig.b.gdb.as_ref().unwrap().target().unwrap();
    let context = target.context(&rig.b).unwrap();
    assert_eq!((context.r[0], context.r[14], context.cpsr), (0x1234_5678, 1, 0x6000_001F));
    assert_eq!((context.fpr[0], context.fpr[1], context.fpr[31]), (0x0403_0201, 0x0807_0605, 0x1817_1615));
    assert_eq!((context.fpscr, context.fpexc), (0x0300_0000, 0x4000_0000));
    let now = rig.ask("g");
    assert_eq!((&now[..8], &now[128..152], &now[392..]), ("78563412", "1f0000600102030405060708", "0000000300000040"));
    assert_eq!(rig.ask(&format!("G{all}")), "OK");
    assert_eq!(rig.ask("g"), all);
    for bad in [format!("G{}", &all[2..]), "p10".into(), "p2c".into(), "P10=00000000".into(), "P0".into()] {
        assert_eq!(rig.ask(&bad), "E01", "{bad}");
    }

    assert_eq!(rig.ask("m100000,8"), "0243a0e3001094e5");
    assert_eq!(rig.ask("m0,4"), "E0E");
    assert_eq!([rig.ask("m100000,1387"), rig.ask("m100000"), rig.ask("m100000,ffffffff")], ["E01"; 3]);
    assert_eq!(rig.ask("m100000,1386").len(), 2 * 0x1386);
    assert_eq!(rig.ask("M8000001,3:aBcDeF"), "OK");
    assert_eq!(rig.word(HEAP), 0xEFCD_AB00);
    assert_eq!([rig.ask("M0,1:00"), rig.ask("M8000000,3:0000"), rig.ask("M8000000,0:")], ["E0E", "E01", "OK"]);
    // It runs what is there now: the counter goes up by 2.
    rig.ask("M8000000,4:00000000");
    let stop = |rig: &mut Rig| assert_stop!(rig.run("c"), SIGTRAP, ENTRY + 4);
    rig.ask("Z0,100004,4");
    stop(&mut rig);
    rig.ask("z0,100004,4");
    rig.run("s");
    rig.ask("Z0,100004,4");
    stop(&mut rig);
    assert_eq!(rig.word(HEAP), 1);
    rig.ask("M100008,4:021081e2");
    rig.ask("z0,100004,4");
    rig.run("s");
    rig.ask("Z0,100004,4");
    stop(&mut rig);
    assert_eq!(rig.word(HEAP), 3);
}

#[test]
fn breakpoints_stop_the_process() {
    on_each("break", &SPINNER, |rig| {
        rig.ask("?");
        for command in ["Z0,100008,4", "Z0,100008,4"] {
            assert_eq!(rig.ask(command), "OK");
        }
        // As in the C++, GDB sees what is there.
        assert_eq!(rig.ask("m100008,4"), "700020e1");
        for round in 0..3 {
            assert_stop!(rig.run("c"), SIGTRAP, ENTRY + 8);
            assert_eq!((rig.word(HEAP), rig.register(1)), (round, round));
            // It is still there.
            assert_stop!(rig.run("vCont;c"), SIGTRAP, ENTRY + 8);
            // As GDB goes on: without it, one step, and with it again.
            assert_eq!(rig.ask("z0,100008,4"), "OK");
            assert_eq!(rig.ask("m100008,4"), "011081e2");
            assert_stop!(rig.run("s"), SIGTRAP, ENTRY + 12);
            assert_eq!(rig.ask("Z1,100008,4"), "OK");
        }
        assert_eq!(
            [rig.ask("Z0,100000,8"), rig.ask("Z5,100000,4"), rig.ask("Z0"), rig.ask("z1,0,4")],
            ["E02", "", "E01", "OK"]
        );
        // To somewhere else.
        assert_eq!(rig.ask("z1,100008,4"), "OK");
        assert_eq!(rig.ask("Z0,10000c,4"), "OK");
        rig.ask("P1=e8030000");
        assert_stop!(rig.run("c100008"), SIGTRAP, ENTRY + 12);
        assert_eq!(rig.register(1), 1001);
    });
}

#[test]
fn breakpoints_in_thumb_code() {
    on_each("thumb", &THUMB, |rig| {
        rig.ask("?");
        assert_eq!(rig.ask("Z0,10000a,2"), "OK");
        assert_eq!(rig.ask("m100008,4"), "013100be");
        assert_stop!(rig.run("c"), SIGTRAP, ENTRY + 10);
        assert_eq!((rig.register(1), rig.register(25) & 0x20), (1, 0x20));
        rig.ask("z0,10000a,2");
        // Of an instruction of four bytes the first half does.
        assert_eq!(rig.ask("Z0,100008,3"), "OK");
        assert_eq!(rig.ask("m100008,4"), "00bec046");
        assert_stop!(rig.run("c"), SIGTRAP, ENTRY + 8);
        rig.ask("z0,100008,3");
        assert_stop!(rig.run("s"), SIGTRAP, ENTRY + 10);
        assert_stop!(rig.run("s"), SIGTRAP, ENTRY + 12);
        assert_stop!(rig.run("s"), SIGTRAP, ENTRY + 8);
        assert_eq!(rig.register(1), 2);
    });
}

#[test]
fn watchpoints_stop_after_the_access() {
    on_each("watch", &SPINNER, |rig| {
        rig.ask("?");
        let stop = |rig: &mut Rig, pc, what: &str| {
            let report = assert_stop!(rig.run("c"), SIGTRAP, pc);
            assert!(report.ends_with(&format!(";{what};")), "{report}");
        };
        // One byte in the middle of the word, and one before it that belongs to nobody.
        assert_eq!(rig.ask("Z2,8000002,1"), "OK");
        stop(rig, ENTRY + 16, "watch:8000002");
        assert_eq!(rig.word(HEAP), 1);
        stop(rig, ENTRY + 16, "watch:8000002");
        rig.ask("Z3,8000000,4");
        stop(rig, ENTRY + 8, "rwatch:8000000");
        stop(rig, ENTRY + 16, "watch:8000002");
        rig.ask("z3,8000000,4");
        rig.ask("z2,8000002,1");
        rig.ask("Z4,8000000,2");
        stop(rig, ENTRY + 8, "awatch:8000000");
        stop(rig, ENTRY + 16, "awatch:8000000");
        // A step over an access is a hit as well.
        for _ in 0..1 {
            assert_stop!(rig.run("s"), SIGTRAP, ENTRY + 4);
        }
        let report = assert_stop!(rig.run("s"), SIGTRAP, ENTRY + 8);
        assert!(report.ends_with(";awatch:8000000;"), "{report}");
        rig.ask("z4,8000000,2");
        // Others in the same page do not count, and neither does what GDB itself reads.
        rig.ask("Z4,8000010,4");
        rig.ask("Z4,8000ffc,8");
        rig.ask("m8000010,4");
        rig.ask("M8000010,4:01000000");
        let before = rig.word(HEAP);
        rig.go();
        rig.quiet();
        assert!(rig.word(HEAP) > before);
    });
}

#[test]
fn faults_have_their_signals() {
    on_each("faults", &STRAY, |rig| {
        rig.ask("?");
        // The access is made: it reads zero, and the write is lost.
        let report = assert_stop!(rig.run("c"), SIGSEGV, ENTRY + 8);
        assert!(!report.contains("watch"));
        assert_stop!(rig.run("s"), SIGSEGV, ENTRY + 12);
        for command in ["s", "c", "vCont;s"] {
            assert_stop!(rig.run(command), 4, ENTRY + 12);
        }
        // Without a client the console says what it thinks of it.
        assert_eq!(rig.ask("D"), "OK");
        rig.wait_for_end();
        assert!((0..100).any(|_| rig.b.run_frame() == RunOutcome::Fault));
    });
}

#[test]
fn a_watchpoint_does_not_hide_a_fault() {
    let mut rig = Rig::new("fault-watch", &STRAY);
    rig.ask("?");
    // One where the program reads, and one beside it.
    assert_eq!([rig.ask("Z4,0,4"), rig.ask("Z4,10,4")], ["OK", "OK"]);
    let report = assert_stop!(rig.run("c"), SIGSEGV, ENTRY + 8);
    assert!(!report.contains("watch"), "{report}");
}

#[test]
fn a_stopped_process_does_not_stop_again() {
    let mut rig = Rig::new("stopped", &SPINNER);
    rig.ask("?");
    rig.ask("Z2,8000100,4");
    // As a service does that answers late.
    rig.space().write(VAddr(HEAP + 0x100), 1u32);
    rig.quiet();
    rig.go();
    rig.quiet();
    rig.space().write(VAddr(HEAP + 0x100), 2u32);
    let report = rig.wait();
    assert!(report.starts_with("T05") && report.ends_with(";watch:8000100;"), "{report}");
}

#[test]
fn a_fault_is_that_of_its_thread() {
    on_each("fault-thread", &STRAY, |rig| {
        let first = rig.thread();
        let second = rig.add_thread(ENTRY + 12); // the udf
        rig.ask("?");
        // The first steps on its core, and the second fails on the other in the same slice.
        let report = assert_stop!(rig.run(&format!("vCont;s:{first:x};c")), 4, ENTRY + 12);
        assert!(report.ends_with(&format!("thread:{second:x};")), "{report}");
        rig.ask(&format!("Hg{first:x}"));
        assert_eq!(rig.register(15), ENTRY + 4);
        // Alone, the step counts.
        let report = assert_stop!(rig.run(&format!("vCont;s:{first:x}")), SIGSEGV, ENTRY + 8);
        assert!(report.ends_with(&format!("thread:{first:x};")), "{report}");
    });
}

#[test]
fn threads_go_on_one_by_one() {
    on_each("threads", &SPINNER, |rig| {
        let first = rig.thread();
        let second = rig.add_thread(ENTRY + 16);
        rig.ask("?");
        assert_eq!(rig.ask("qfThreadInfo"), format!("m{first:x},{second:x}"));
        assert_eq!(rig.ask(&format!("Hg{second:x}")), "OK");
        assert_eq!(rig.register(15), ENTRY + 16);
        rig.ask("P4=00010008"); // its own counter

        // The second steps, the first stays.
        let report = assert_stop!(rig.run(&format!("vCont;s:{second:x}")), SIGTRAP, ENTRY + 4);
        assert!(report.ends_with(&format!("thread:{second:x};")));
        assert_eq!((rig.word(HEAP), rig.register(15)), (0, ENTRY + 4));
        rig.ask(&format!("Hg{first:x}"));
        assert_eq!(rig.register(15), ENTRY);

        // The first steps, and the second runs until then or not at all.
        let report = assert_stop!(rig.run(&format!("vCont;s:{first:x};c")), SIGTRAP, ENTRY + 4);
        assert!(report.ends_with(&format!("thread:{first:x};")));

        // Only the second, for as long as it likes.
        let before = rig.word(HEAP + 0x100);
        rig.send(&format!("vCont;c:{second:x}"));
        rig.quiet();
        assert_eq!(rig.word(HEAP), 0);
        assert!(rig.word(HEAP + 0x100) > before);
        rig.client.write_all(b"\x03").unwrap();
        assert!(rig.wait().starts_with("T02"));

        // `Hc` is for one command. The other stays with `s`, and with -1 it goes on.
        assert_eq!(rig.ask(&format!("Hc{first:x}")), "OK");
        let before = rig.word(HEAP + 0x100);
        assert_stop!(rig.run("s"), SIGTRAP, ENTRY + 8);
        assert_eq!(rig.word(HEAP + 0x100), before);

        for bad in ["vCont;", "vCont;x", "vCont;s:999", "vCont;c;s:999"] {
            assert_eq!(rig.ask(bad), "E01", "{bad}");
        }
        rig.quiet();
        assert_eq!(rig.word(HEAP), 0);
    });
}

#[test]
fn the_first_action_counts() {
    let parse = |actions: &str| parse_actions(actions.as_bytes(), &[1, 2, 0x1A]);
    assert_eq!(parse("c"), Some((vec![], vec![1, 2, 0x1A])));
    assert_eq!(parse("s:2;c"), Some((vec![2], vec![1, 0x1A])));
    assert_eq!(parse("S05:1a;C05:1;s:1;c:-1;"), Some((vec![0x1A], vec![1, 2])));
    assert_eq!(parse("s:1:2"), Some((vec![1, 2], vec![])));
    for bad in ["", ";", "s;;c", "t", "s:3", "c;s:3"] {
        assert_eq!(parse(bad), None, "{bad}");
    }
    assert_eq!(parse_actions(b"c", &[]), None);
}

#[test]
fn ctrl_c_stops_it() {
    let mut rig = Rig::new("interrupt", &SPINNER);
    rig.ask("?");
    rig.go();
    rig.quiet();
    rig.client.write_all(b"\x03").unwrap();
    assert!(rig.wait().starts_with("T020f:"));
    let count = rig.word(HEAP);
    assert!(count > 0);
    // One that comes too late is for the next time.
    rig.client.write_all(b"\x03").unwrap();
    rig.quiet();
    for command in ["c", "s"] {
        assert!(rig.ask(command).starts_with("T02"), "{command}");
        assert_eq!(rig.word(HEAP), count);
        if command == "c" {
            rig.client.write_all(b"\x03").unwrap();
            rig.quiet();
        }
    }
    assert_stop!(rig.ask("?"), 0, rig.b.gdb.as_ref().unwrap().target().unwrap().context(&rig.b).unwrap().r[15]);
}

#[test]
fn the_process_is_whole_again_without_a_client() {
    for says_so in [true, false] {
        on_each(&format!("detach{says_so}"), &SPINNER, |rig| {
            rig.ask("?");
            rig.ask("Z0,100008,4");
            rig.ask("Z2,8000000,4");
            assert!(rig.run("c").starts_with("T05"));
            rig.ask("Hc-1");
            if says_so {
                assert_eq!(rig.ask("D"), "OK");
                rig.wait_for_end();
            } else {
                rig.client = Rig::connect(&rig.b);
                while rig.b.gdb.as_ref().unwrap().is_connected() {
                    rig.b.poll_gdb();
                }
            }
            assert_eq!(rig.word(ENTRY + 8), SPINNER[2]);
            let before = rig.word(HEAP);
            (0..30).for_each(|_| rig.turn());
            assert!(rig.word(HEAP) > before + 100);
            // The next one starts from the beginning.
            if says_so {
                rig.reconnect();
            }
            assert_eq!(rig.ask("g"), "E01");
            assert!(rig.ask("?").starts_with("T00"));
            assert_eq!(rig.ask("m100008,4"), "011081e2");
        });
    }
}

#[test]
fn a_client_picks_a_process() {
    let mut rig = Rig::new("extended", &SPINNER);
    assert_eq!([rig.ask("!"), rig.ask("?")], ["OK", "W00"]);
    assert_eq!(rig.ask("vAttach;ffff"), "E02");
    let process = rig.b.title_process;
    assert_stop!(rig.ask(&format!("vAttach;{process:x}")), 0, ENTRY);
    rig.ask("Z0,100004,4");
    assert_stop!(rig.run("c"), SIGTRAP, ENTRY + 4);
    assert_stop!(rig.ask("?"), SIGTRAP, ENTRY + 4);
}

#[test]
fn the_end_of_the_process_is_told() {
    let mut rig = Rig::new("exit", &LEAVER);
    rig.ask("?");
    rig.ask("Z4,8000000,4");
    assert_eq!(rig.run("c"), "W00");
    assert_eq!(rig.ask("g"), "E01");
    rig.quiet();
}

#[test]
fn gdb_ends_the_emulation() {
    let mut rig = Rig::new("kill", &SPINNER);
    rig.ask("?");
    rig.send("k");
    let end = (0..1000).map(|_| rig.b.run_frame()).find(|outcome| *outcome != RunOutcome::Frame);
    assert_eq!(end, Some(RunOutcome::Exited));
    assert!(rig.b.gdb.is_none());
}

#[test]
fn a_new_console_has_no_client() {
    let mut rig = Rig::new("reset", &SPINNER);
    rig.ask("?");
    rig.ask("Z0,100004,4");
    rig.b.reset().unwrap();
    rig.wait_for_end();
    assert_eq!(rig.word(ENTRY + 4), SPINNER[1]);
    assert!(rig.word(HEAP) > 0);

    rig.reconnect();
    let mut state = Vec::new();
    rig.b.write_state(StateMode::SaveState, &mut state);
    rig.ask("?");
    rig.b.read_state(StateMode::SaveState, &state).unwrap();
    rig.wait_for_end();
    let before = rig.word(HEAP);
    (0..10).for_each(|_| rig.turn());
    assert!(rig.word(HEAP) > before);
}

/// `write(1, 0x08000300, 5)`
fn put_request(rig: &Rig) {
    let mut request = [0u8; 152];
    request[..4].copy_from_slice(b"GDB\0");
    request[8..13].copy_from_slice(b"write");
    request[25..28].copy_from_slice(b"ipi");
    for (index, param) in [1u64, 0x0800_0300, 5].into_iter().enumerate() {
        request[40 + 8 * index..][..8].copy_from_slice(&param.to_le_bytes());
    }
    rig.space().write_block(VAddr(HEAP), &request);
    rig.space().write_block(VAddr(HEAP + 0x300), b"hello");
}

#[test]
fn a_program_uses_a_file_of_the_pc() {
    on_each("hio", &HIO, |rig| {
        put_request(rig);
        rig.ask("?");
        rig.space().write(VAddr(HEAP + 0x200), 77u32);
        assert_eq!(rig.run("c"), "Fwrite,1,8000300,5");
        // GDB reads what it is to write, and the program waits in the call.
        assert_eq!(rig.ask("m8000300,5"), "68656c6c6f");
        rig.quiet();
        assert_eq!((rig.word(HEAP + 0x200), rig.register(15)), (77, ENTRY + 12));
        rig.send("F5");
        rig.quiet();
        assert_eq!((rig.word(HEAP + 0x200), rig.word(HEAP + 140), rig.word(HEAP + 144)), (5, 0, 0));
        assert_eq!(rig.space().read::<u8>(VAddr(HEAP + 25)), 0);
        rig.client.write_all(b"\x03").unwrap();
        assert_stop!(rig.wait(), SIGINT, ENTRY + 20);
        // Nobody asked.
        rig.send("F5");
        rig.quiet();
    });
}

#[test]
fn a_file_request_ends_in_other_ways() {
    // In a step the stop comes after the answer.
    let mut rig = Rig::new("hio-step", &HIO);
    put_request(&rig);
    rig.ask("?");
    rig.ask("Z0,100008,4");
    rig.run("c");
    rig.ask("z0,100008,4");
    assert_eq!(rig.run("s"), "Fwrite,1,8000300,5");
    rig.quiet();
    assert_stop!(rig.ask("F-1,9"), SIGTRAP, ENTRY + 12);
    assert_eq!((rig.word(HEAP + 136), rig.word(HEAP + 140), rig.word(HEAP + 144)), (u32::MAX, u32::MAX, 9));

    // Ctrl-C in GDB.
    put_request(&rig);
    assert_eq!(rig.run("c100008"), "Fwrite,1,8000300,5");
    assert_stop!(rig.ask("F-1,4,C"), SIGINT, ENTRY + 12);
    assert_eq!(rig.word(HEAP + 148) & 0xFF, 1);

    // An answer without sense is a failure.
    put_request(&rig);
    assert_eq!(rig.run("c100008"), "Fwrite,1,8000300,5");
    rig.send("F,,");
    rig.quiet();
    assert_eq!((rig.word(HEAP + 0x200), rig.word(HEAP + 144)), (u32::MAX, 22));

    // So is a request without sense, and GDB does not hear of it.
    rig.client.write_all(b"\x03").unwrap();
    rig.wait();
    put_request(&rig);
    rig.space().write(VAddr(HEAP + 25), b'?');
    rig.space().write(VAddr(HEAP + 0x200), 0u32);
    rig.send("c100008");
    rig.quiet();
    assert_eq!(rig.word(HEAP + 0x200), u32::MAX);

    // Without a client it stays without an answer.
    let mut rig = Rig::new("hio-alone", &HIO);
    put_request(&rig);
    (0..30).for_each(|_| rig.turn());
    assert_eq!((rig.word(HEAP + 0x200), rig.space().read::<u8>(VAddr(HEAP + 25))), (0, b'i'));
}

/// For a real GDB: `target remote <this PC>:24690`. `CAL3DS_GDB` is a number of `SPINNER`, `HIO`, and so on.
#[test]
#[ignore = "waits for a GDB"]
fn serve_gdb() {
    let programs: [&[u32]; 3] = [&SPINNER, &HIO, &THUMB];
    let program = std::env::var("CAL3DS_GDB").map_or(0, |number| number.parse().unwrap());
    let mut rig = Rig::new("serve", programs[program]);
    put_request(&rig);
    let settings = Settings { frame_limit: 100.0, gdbstub_port: 24690, ..Settings::clone(&rig.b.machine.settings) };
    rig.b.gdb = None;
    rig.b.apply_settings(Arc::new(settings));
    while rig.b.run_frame() != RunOutcome::Exited {}
}
