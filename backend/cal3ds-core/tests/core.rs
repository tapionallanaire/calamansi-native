// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/tests/core and src/tests/common. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `rf-delta-tests-core`: the tests of the C++ core that need more than one crate, over what an app can call. No
//! data of any game is in them: the title is made here.
//!
//! A case that needs one module only is beside that module, where it can see its insides:
//!
//! | C++ | here |
//! |---|---|
//! | `core/core_timing.cpp` | `cal3ds-kernel` `timing.rs`, `perf.rs` (clock governor), `cal3ds-common` `host/queue.rs` |
//! | `core/run_ahead_policy.cpp` | `cal3ds-core` `run_ahead_policy/tests.rs`, `cal3ds-mem` `run_ahead_ram/tests.rs`, [`a_checkpoint_is_read_to_its_last_byte_and_not_beyond`], [`run_ahead_reads_at_once_what_is_cached_or_small`] |
//! | `core/file_sys/cia_install.cpp` | `cal3ds-hle` `am_install/tests.rs` |
//! | `core/file_sys/path_parser.cpp` | `cal3ds-fs` `disk.rs` |
//! | `core/hle/kernel/hle_ipc.cpp` | `cal3ds-kernel` `ipc/tests.rs` |
//! | `core/memory/gpu_guard.cpp` | `cal3ds-mem` `gpu_guard/tests.rs` and its submodules, `memory/tests.rs`, `cal3ds-common` `container/tests.rs` (zstd) |
//! | `core/memory/vm_manager.cpp` | `cal3ds-kernel` `process/tests.rs` |
//! | `core/memory/memory.cpp` | [`addresses_of_a_process_are_valid_once_mapped`] |
//! | `common/bit_field.cpp` | [`bit_fields_in_both_byte_orders`] |
//! | `common/file_util.cpp` | `cal3ds-common` `files/tests.rs`, `container/tests.rs`, `cal3ds-fs` `disk.rs`, `romfs.rs` |
//! | `common/param_package.cpp`, `slot_vector.cpp` | `cal3ds-common` `math/strings.rs`, `host/store.rs` |
//! | `common/zstd_compression.cpp` | `cal3ds-common` `container/tests.rs` |

#[allow(dead_code)]
#[path = "../src/loader/testing.rs"]
mod testing;

use cal3ds_api::gpu::{GpuWait, RasterizerHooks};
use cal3ds_api::host::{Host, HostEvent, InputState};
use cal3ds_api::regions::*;
use cal3ds_api::settings::{GraphicsApi, InitClock, InitTicks, SinkType};
use cal3ds_api::{CpuState, KResult, PAddr, Settings, StateError, StateMode, StateReader, StateWriter, VAddr};
use cal3ds_common::base::{Be32, bit_fields, sign_extend};
use cal3ds_common::logging::checked::{Role, set_role};
use cal3ds_core::{Backend, OpenRequest, RunOutcome};
use cal3ds_fs::archive::{ArchiveFile, MediaType};
use cal3ds_fs::errors::UNSUPPORTED_OPEN_FLAGS;
use cal3ds_fs::title_paths::{content_path, title_path};
use cal3ds_hle::am_install::{InstallStatus, install_cia};
use cal3ds_hle::fs::Fs;
use cal3ds_hle::gsp::HiddenFrames;
use cal3ds_kernel::Machine;
use cal3ds_kernel::ipc::{header, mapped_buffer};
use cal3ds_kernel::objects::{LimitCategory, Thread};
use cal3ds_kernel::process::{AddressMapping, CodeSet, Process, Segment, VmaState, perm};
use cal3ds_kernel::timing::{CLOCK_HZ, MAX_SLICE};
use cal3ds_mem::memory::PageTable;
use cal3ds_mem::{ArmRequest, GpuUse, GuestMemory};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;
use testing::Folder;

const TITLE: u64 = 0x0004_0000_0F70_0B00;
const PAGE_SIZE: u32 = 0x1000;

bit_fields! {
    struct Bits: u32 {
        a, set_a: 0, 6;
        b, set_b: 6, 4;
        c, set_c: 10, 8;
        d, set_d: 18, 14;
    }
}

/// `b` is signed in the C++.
#[test]
fn bit_fields_in_both_byte_orders() {
    let bytes = [0b0110_1100u8, 0b1111_0110, 0b1011_1010, 0b1110_1100];
    let fields = |bits: Bits| (bits.a(), sign_extend(bits.b(), 4), bits.c(), bits.d());
    let little: Bits = bytemuck::cast(bytes);
    let big = Bits(bytemuck::cast::<_, Be32>(bytes).get());
    assert_eq!(fields(little), (0b10_1100, -7, 0b1011_1101, 0b11_1011_0010_1110));
    assert_eq!(fields(big), (0b10_1100, -5, 0b1010_1110, 0b01_1011_0011_1101));

    for mut bits in [little, big] {
        bits.set_a(0b00_0111);
        // What does not fit is cut off and leaves the neighbours alone.
        bits.set_b(-1i32 as u32);
        bits.set_c(0b0000_1111);
        bits.set_d(0b01_0101_0101_0101);
        assert_eq!(bits.0, 0x5554_3FC7);
        assert_eq!(bytemuck::bytes_of(&bits), [0xC7, 0x3F, 0x54, 0x55]);
        assert_eq!(bytemuck::bytes_of(&Be32::new(bits.0)), [0x55, 0x54, 0x3F, 0xC7]);
    }
}

/// `RunAheadWriter` and `RunAheadReader`.
#[test]
fn a_checkpoint_is_read_to_its_last_byte_and_not_beyond() {
    let mut data = Vec::new();
    let mut w = StateWriter::new(&mut data, StateMode::RunAhead);
    w.pod(&0xDEAD_BEEFu32);
    w.pod(&-1_234_567_890_123i64);
    w.slice(&[10u16, 20, 30, 40, 50]);
    w.slice::<u32>(&[]);
    w.bytes(&[1, 2, 3, 4]);

    let mut r = StateReader::new(&data, StateMode::RunAhead);
    assert_eq!((r.pod(), r.pod()), (Ok(0xDEAD_BEEFu32), Ok(-1_234_567_890_123i64)));
    assert_eq!((r.vec(), r.vec()), (Ok(vec![10u16, 20, 30, 40, 50]), Ok(Vec::<u32>::new())));
    assert_eq!((r.bytes(4), r.remaining()), (Ok(&[1, 2, 3, 4][..]), 0));
    assert_eq!(r.pod::<u32>(), Err(StateError::Truncated));
}

/// The policy's `ShouldCompleteReadSynchronously`, by what a program gets: the reply at once, or a wait for the file.
#[test]
fn run_ahead_reads_at_once_what_is_cached_or_small() {
    struct Slow {
        cached: bool,
    }
    #[rustfmt::skip]
    impl ArchiveFile for Slow {
        fn read(&self, _: u64, out: &mut [u8]) -> KResult<usize> { out.fill(7); Ok(out.len()) }
        fn write(&self, _: u64, _: &[u8], _: bool, _: bool) -> KResult<usize> { Err(UNSUPPORTED_OPEN_FLAGS) }
        fn size(&self) -> u64 { 1 << 20 }
        fn set_size(&self, _: u64) -> bool { false }
        fn is_slow(&self) -> bool { true }
        fn is_cached(&self, _: u64, _: usize) -> bool { self.cached }
    }
    const MOST: u32 = 64 * 1024;
    const ROOM: u32 = 4 * MOST + PAGE_SIZE;
    const TARGET: VAddr = VAddr(HEAP_VADDR);
    for (run_ahead, cached, len, at_once) in [
        (false, true, 1024, false),
        (false, false, 1024, false),
        (true, true, 4 * MOST, true),
        (true, false, MOST, true),
        (true, false, MOST + 1, false),
    ] {
        let folder = Folder::new("reads");
        let mut m = testing::machine(&folder, Settings::default());
        let process = m.kernel.create_process(&m.timing, one_page()).id();
        let limit = m.kernel.limit(LimitCategory::Application).and_then(|limit| m.kernel.strong(limit));
        m.kernel.get_mut::<Process>(process).unwrap().resource_limit = limit;
        let thread = m.run_process(process, 0x30, PAGE_SIZE).unwrap().id();
        m.kernel.heap_allocate(process, TARGET, ROOM, perm::READ | perm::WRITE, VmaState::Private, false).unwrap();
        let open = |fs: &mut Fs, m: &mut Machine| {
            fs.set_run_ahead(run_ahead);
            fs.open_file_session(m, Box::new(Slow { cached }))
        };
        let file = m.with(open).unwrap().unwrap();
        m.kernel.reschedule(&mut m.timing, 0, &mut CpuState::default());

        let space = m.kernel.get::<Process>(process).unwrap().vm.space.clone();
        let command = m.kernel.get::<Thread>(thread).unwrap().command_buffer();
        space.write(command, [header(0x0802, 3, 2), 0, 0, len, mapped_buffer(ROOM, perm::WRITE), TARGET.0]);
        m.send_sync_request(file.id(), thread).unwrap();
        let case = format!("run_ahead {run_ahead}, cached {cached}, {len} bytes");
        assert_eq!(m.kernel.async_pending, u32::from(!at_once), "{case}");
        if at_once {
            assert_eq!(space.read::<[u32; 3]>(command), [header(0x0802, 2, 2), 0, len], "{case}");
            assert_eq!(space.read::<[u8; 2]>(TARGET.offset(len - 1)), [7, 0], "{case}");
        }
    }
}

fn one_page() -> CodeSet {
    let entry = VAddr(PROCESS_IMAGE_VADDR);
    CodeSet {
        segments: [Segment { offset: 0, addr: entry, size: PAGE_SIZE }, Segment::default(), Segment::default()],
        entry,
        memory: vec![0; PAGE_SIZE as usize],
        ..CodeSet::default()
    }
}

#[test]
fn addresses_of_a_process_are_valid_once_mapped() {
    let folder = Folder::new("addresses");
    let mut m = testing::machine(&folder, Settings::default());
    let process = m.kernel.create_process(&m.timing, one_page());
    let id = process.id();
    let valid = |m: &Machine, at| m.kernel.get::<Process>(id).unwrap().vm.space.is_mapped(VAddr(at), 1);
    let all = [
        PROCESS_IMAGE_VADDR,
        HEAP_VADDR,
        LINEAR_HEAP_VADDR,
        VRAM_VADDR,
        CONFIG_MEMORY_VADDR,
        SHARED_PAGE_VADDR,
        TLS_AREA_VADDR,
        IO_AREA_VADDR,
    ];
    assert_eq!(all.map(|at| valid(&m, at)), [false; 8]);

    // The start of a program maps its code, the shared pages, its thread's storage and the devices it asks for. IO is not
    // implemented, in the C++ either.
    let device = |address, size| AddressMapping { address: VAddr(address), size, read_only: false, unknown: false };
    m.kernel.get_mut::<Process>(id).unwrap().address_mappings =
        [device(VRAM_VADDR, VRAM_SIZE), device(IO_AREA_VADDR, IO_AREA_SIZE)].into_iter().collect();
    m.kernel.start_process(&mut m.timing, id, 0x30, PAGE_SIZE).unwrap();
    assert_eq!(all.map(|at| valid(&m, at)), [true, false, false, true, true, true, true, false]);
    assert!(valid(&m, VRAM_VADDR_END - 1) && !valid(&m, VRAM_VADDR_END));

    m.kernel.get_mut::<Process>(id).unwrap().vm.unmap(VAddr(CONFIG_MEMORY_VADDR), CONFIG_MEMORY_SIZE).unwrap();
    assert_eq!((valid(&m, CONFIG_MEMORY_VADDR), valid(&m, SHARED_PAGE_VADDR)), (false, true));
}

/// A GPU whose decoder is a thread: who has to wait for it does.
#[derive(Default)]
struct Gpu {
    queued: AtomicU64,
    done: AtomicU64,
    waits: AtomicU64,
}
#[rustfmt::skip]
impl RasterizerHooks for Gpu {
    fn flush(&self, _: PAddr, _: u32) {}
    fn invalidate(&self, _: PAddr, _: u32) {}
    fn flush_and_invalidate(&self, _: PAddr, _: u32) {}
    fn has_pending(&self) -> bool { self.done.load(Ordering::Acquire) != self.queued.load(Ordering::Relaxed) }
    fn wait_idle(&self, _: GpuWait) {
        self.waits.fetch_add(self.has_pending().into(), Ordering::Relaxed);
        while self.has_pending() {
            thread::yield_now();
        }
    }
    fn note_access(&self, _: GpuWait) {}
    fn note_game_access(&self, _: PAddr, _: u32, _: bool) {}
    fn read_reg(&self, _: VAddr) -> u32 { 0 }
    fn write_reg(&self, _: VAddr, _: u32) {}
}

/// `gpu_guard.cpp` with real pages and a real second thread: the game writes the next frame's vertices right after it
/// handed a list over, and the list must see those of its own frame. By a wait at first, then by a copy.
#[test]
fn a_decoder_thread_never_sees_the_next_frame() {
    const PAGES: u32 = 3;
    const WORDS: u32 = PAGES * PAGE_SIZE / 4;
    const LISTS: u64 = 2000;
    // Not at the start of a page, so that the first and the last are used in part.
    const START: u32 = 0x5100;
    const LEN: u32 = PAGES * PAGE_SIZE - 0x200;
    set_role(Role::Emulation);
    let memory = GuestMemory::new(true).unwrap();
    let gpu = Arc::<Gpu>::default();
    let table = PageTable::new();
    memory.register_table(&table);
    let space = memory.space(&table);
    space.map(VAddr(LINEAR_HEAP_VADDR + 0x5000), PAGES * PAGE_SIZE, PAddr(FCRAM_PADDR + 0x5000));
    memory.bind_rasterizer(gpu.clone());
    memory.guard.track_references(true);

    let see = |memory: &GuestMemory| {
        let vertices = memory.gpu_read(PAddr(FCRAM_PADDR + START), LEN, GpuUse::VertexData).unwrap();
        let mut seen: Vec<u32> = (0..LEN as usize / 4).map(|i| vertices.read(i * 4).unwrap()).collect();
        seen.dedup();
        seen
    };
    let write =
        |frame: u32| space.write_block(VAddr(LINEAR_HEAP_VADDR + 0x5000), &frame.to_le_bytes().repeat(WORDS as usize));
    write(1);
    // The guard learns from the first list what lists read.
    assert_eq!(see(&memory), [1]);

    let (lists, to_decode) = mpsc::channel();
    let decoder = {
        let (memory, gpu) = (memory.clone(), gpu.clone());
        thread::spawn(move || {
            set_role(Role::Decoder);
            let mut wrong = Vec::new();
            for (serial, snapshot) in to_decode {
                memory.guard.use_snapshot(snapshot);
                // Late now and then, so that the game is often ahead.
                if serial % 3 == 0 {
                    thread::yield_now();
                }
                let seen = see(&memory);
                if seen != [serial as u32] {
                    wrong.push((serial, seen));
                }
                memory.guard.use_snapshot(None);
                gpu.done.store(serial, Ordering::Release);
            }
            wrong
        })
    };
    let mut copies = 0;
    for serial in 1..=LISTS {
        let done = gpu.done.load(Ordering::Acquire);
        gpu.queued.store(serial, Ordering::Relaxed);
        let armed = memory.guard.arm(&ArmRequest {
            serial,
            for_list: true,
            for_transfer: false,
            queued_before: serial - 1,
            done,
            source: None,
            written: &[],
            narrow: false,
        });
        copies += u64::from(armed.snapshot.is_some());
        lists.send((serial, armed.snapshot)).unwrap();
        write(serial as u32 + 1);
    }
    drop(lists);
    assert_eq!(decoder.join().unwrap(), []);
    assert_eq!(see(&memory), [LISTS as u32 + 1]);
    let waits = gpu.waits.load(Ordering::Relaxed);
    assert!(copies > LISTS / 2 && waits < LISTS / 2, "{copies} copies, {waits} waits");
}

/// Opens a file of its save data, and every 40 ms adds a count from its memory where `GetSize` says that the file ends,
/// then reads it back and counts if it is not the same. It stops at an error of the kernel or a service.
///
/// ```text
/// start:  adr     r1, srv
///         svc     0x2D                    @ ConnectToPort
///         mov     r4, r1
///         mrc     p15, 0, r5, c13, c0, 3
///         add     r5, r5, #0x80           @ the command buffer
///         adr     r9, get_fs
///         bl      call
///         ldr     r4, [r5, #12]           @ fs:USER
///         adr     r9, initialize
///         bl      call
///         adr     r9, format
///         bl      call
///         adr     r9, open_archive
///         bl      call
///         ldr     r6, [r5, #8]            @ the archive
///         ldr     r7, [r5, #12]
///         adr     r9, open_file
///         bl      load
///         str     r6, [r5, #8]
///         str     r7, [r5, #12]
///         bl      send
///         ldr     r4, [r5, #12]           @ the file
///         ldr     r8, =0x103000
/// again:  ldr     r0, [r8]
///         add     r0, r0, #1
///         str     r0, [r8]
///         adr     r9, get_size
///         bl      call
///         ldr     r6, [r5, #8]
///         adr     r9, write
///         bl      load
///         str     r6, [r5, #4]            @ at the end
///         bl      send
///         adr     r9, read
///         bl      load
///         str     r6, [r5, #4]
///         bl      send
///         ldr     r0, [r8]
///         ldr     r1, [r8, #4]
///         cmp     r0, r1
///         ldrne   r0, [r8, #8]
///         addne   r0, r0, #1
///         strne   r0, [r8, #8]            @ a mismatch
///         ldr     r0, =40000000
///         mov     r1, #0
///         svc     0x0A                    @ SleepThread
///         b       again
/// call:   mov     r10, lr
///         bl      load
///         mov     lr, r10
/// send:   mov     r0, r4
///         svc     0x32                    @ SendSyncRequest
///         cmp     r0, #0
///         ldreq   r0, [r5, #4]
///         cmpeq   r0, #0
///         bxeq    lr
/// fail:   udf     #0
/// load:   ldm     r9!, {r0-r3, r12}
///         stm     r5, {r0-r3, r12}
///         ldm     r9, {r0-r3, r12}
///         add     r9, r5, #20
///         stm     r9, {r0-r3, r12}
///         bx      lr
///         .ltorg
/// srv, get_fs, initialize, format, open_archive, get_size, write, read, open_file, name
/// ```
#[rustfmt::skip]
const SAVER: [u32; 115] = [
    0xE28F_10FC, 0xEF00_002D, 0xE1A0_4001, 0xEE1D_5F70, 0xE285_5080, 0xE28F_90F0, 0xEB00_0027, 0xE595_400C, 0xE28F_90F8,
    0xEB00_0024, 0xE28F_90FC, 0xEB00_0022, 0xE28F_9E11, 0xEB00_0020, 0xE595_6008, 0xE595_700C, 0xE28F_9F55, 0xEB00_0026,
    0xE585_6008, 0xE585_700C, 0xEB00_001C, 0xE595_400C, 0xE59F_809C, 0xE598_0000, 0xE280_0001, 0xE588_0000, 0xE28F_90F0,
    0xEB00_0012, 0xE595_6008, 0xE28F_90E8, 0xEB00_0019, 0xE585_6004, 0xEB00_0010, 0xE28F_90F4, 0xEB00_0015, 0xE585_6004,
    0xEB00_000C, 0xE598_0000, 0xE598_1004, 0xE150_0001, 0x1598_0008, 0x1280_0001, 0x1588_0008, 0xE59F_004C, 0xE3A0_1000,
    0xEF00_000A, 0xEAFF_FFE7, 0xE1A0_A00E, 0xEB00_0007, 0xE1A0_E00A, 0xE1A0_0004, 0xEF00_0032, 0xE350_0000, 0x0595_0004,
    0x0350_0000, 0x012F_FF1E, 0xE7F0_00F0, 0xE8B9_100F, 0xE885_100F, 0xE899_100F, 0xE285_9014, 0xE889_100F, 0xE12F_FF1E,
    0x0010_3000, 0x0262_5A00, 0x3A76_7273, 0xA000_0000, 0x0005_0100, 0x553A_7366, 0x0052_4553, 0x0000_0007, 0x0000_0000,
    0x0801_0002, 0x0000_0020, 0x0000_0000, 0x080F_0180, 0x0000_0200, 0x0000_000A, 0x0000_000A, 0x0000_000B, 0x0000_000B,
    0x0000_0000, 0x080C_00C2, 0x0000_0004, 0x0000_0001, 0x0000_0001, 0x0000_4002, 0x0010_01C4, 0x0804_0000, 0x0803_0102,
    0x0000_0000, 0x0000_0000, 0x0000_0004, 0x0001_0001, 0x0000_004A, 0x0010_3000, 0x0802_00C2, 0x0000_0000, 0x0000_0000,
    0x0000_0004, 0x0000_004C, 0x0010_3004, 0x0000_0000, 0x0802_01C2, 0x0000_0000, 0x0000_0000, 0x0000_0000, 0x0000_0003,
    0x0000_0005, 0x0000_0007, 0x0000_0000, 0x0001_4002, 0x0010_01C4, 0x676F_6C2F, 0xA000_0000,
];
/// Its three numbers, see [`counts`].
const COUNTER: VAddr = VAddr(0x10_3000);

#[derive(Default)]
struct Player(Mutex<InputState>);
impl Host for Player {
    fn input(&self) -> InputState {
        *self.0.lock()
    }
    fn event(&self, event: HostEvent) {
        if let HostEvent::GuestError { .. } = event {
            println!("{event:?}");
        }
    }
}

/// What VBlanks say about frames that are played ahead.
#[derive(Default)]
struct Ahead {
    /// Not shown to the player.
    hidden: u32,
    /// The program could not read back what it wrote, because a write waits until its frame is real. One that comes too
    /// early would not show at the end: the real one goes to the same place.
    left_out: u32,
}
impl Ahead {
    fn note(m: &mut Machine) {
        let (hidden, [.., wrong]) = (m.ext.get::<HiddenFrames>().is_some(), counts(m));
        let ahead = m.ext.get_mut::<Self>().unwrap();
        ahead.hidden += u32::from(hidden);
        ahead.left_out += u32::from(wrong != 0);
    }
}
/// How often the title counted, what it read back last, and how often that was wrong.
fn counts(m: &Machine) -> [u32; 3] {
    m.kernel.all::<Process>().next().unwrap().1.vm.space.read(COUNTER)
}

struct Console {
    backend: Backend,
    player: Arc<Player>,
    save: PathBuf,
    _folder: Folder,
}
impl Console {
    /// Installs the title from a CIA and starts what was installed.
    fn new(name: &str, program: &[u32], run_ahead_frames: u32) -> Self {
        let folder = Folder::new(name);
        let dirs = folder.dirs();
        let mut code = bytemuck::cast_slice(program).to_vec();
        code.resize(testing::code().len(), 0);
        let ncch = testing::ncch(TITLE, &testing::exheader(TITLE), &[(".code", &code)]);
        let cia = folder.put("game.cia", &testing::cia(TITLE, 0x10, &ncch, &[]));
        let mut progress = Vec::new();
        let status = install_cia(&dirs, &cia, &mut |done, total| {
            progress.push((done, total));
            true
        });
        assert_eq!(status, InstallStatus::Success);
        assert!(progress.last().is_some_and(|(done, total)| done == total), "{progress:?}");

        let player = Arc::new(Player::default());
        let settings = Settings {
            use_cpu_jit: cfg!(target_arch = "aarch64"),
            graphics_api: GraphicsApi::Software,
            output_type: SinkType::Null,
            frame_limit: 0.0,
            is_new_3ds: false,
            init_ticks_type: InitTicks::Fixed,
            init_clock: InitClock::FixedTime,
            deterministic_async_operations: true,
            run_ahead_frames: run_ahead_frames as _,
            ..Settings::default()
        };
        let request = OpenRequest {
            dump: content_path(&dirs, MediaType::Sdmc, TITLE, 0, false),
            game_card: None,
            user_dir: folder.0.join("user"),
            cache_dir: folder.0.join("cache"),
            bundled_mods: None,
            settings: Arc::new(settings),
            driver: None,
            start_state: None,
            nce_runner: None,
            room: None,
            movie: None,
        };
        let mut backend = Backend::open(request, player.clone(), [None, None]).unwrap();
        let m = backend.machine();
        assert_eq!(m.title_id, TITLE);
        m.ext.insert(Ahead::default());
        m.hooks.vblank.push(Ahead::note);
        let save = title_path(&dirs, MediaType::Sdmc, TITLE).join("data/00000001/log");
        Self { backend, player, save, _folder: folder }
    }
    /// The input changes with each number.
    fn frame(&mut self, input: u32) {
        *self.player.0.lock() = InputState { buttons: input % 4, ..InputState::default() };
        // The host's clock is no part of the test.
        self.backend.machine().pacing.stable_frame_time_scale.set(1.0);
        assert_eq!(self.backend.run_frame(), RunOutcome::Frame, "input {input}");
    }
    fn saved(&self) -> Vec<u32> {
        let data = std::fs::read(&self.save).unwrap();
        data.chunks(4).map(|word| u32::from_le_bytes(word.try_into().unwrap())).collect()
    }
}

/// CIA install, loader, kernel, `srv:`, `fs:USER` and Run-Ahead in one: a frame that is played ahead and thrown away must
/// leave neither a write in the file nor a wrong count in memory.
#[test]
fn an_installed_title_saves_once_with_and_without_run_ahead() {
    for depth in 0..=2 {
        let mut console = Console::new(&format!("saver-{depth}"), &SAVER, depth);
        // Four seconds of the console. A frame that is played again is one more call.
        let mut frame = 0;
        while console.backend.machine().timing.global_ticks() < 4 * CLOCK_HZ as i64 {
            // Still for a while, then a change in every seventh frame: each takes frames back.
            console.frame(if frame < 60 { 0 } else { frame / 7 });
            frame += 1;
        }
        let ahead = console.backend.machine().ext.take::<Ahead>().unwrap();
        assert_eq!((ahead.hidden > 0, ahead.left_out > 0), (depth > 0, depth > 0), "depth {depth}");
        // Ends what is played ahead.
        let settings = console.backend.machine().settings.clone();
        console.backend.apply_settings(settings);
        let ([count, read, wrong], saved) = (counts(console.backend.machine()), console.saved());
        assert!((90..=101).contains(&count), "depth {depth}: {count}");
        assert_eq!((read, wrong), (count, 0), "depth {depth}");
        assert_eq!(saved, (1..=count).collect::<Vec<_>>(), "depth {depth}");
    }
}

/// A write in a frame that is played ahead is left out, and the frame is thrown away for it. Until it ends the program
/// goes on, and one that stops when its save does not read back as written stops there. The player must not hear of that.
/// The C++ answers such a write in the same way.
#[test]
#[ignore = "core-root-run-ahead: a fault in a frame that is thrown away is reported as if it were real"]
fn a_fault_in_a_frame_that_is_thrown_away_is_not_reported() {
    let fail = SAVER.iter().position(|word| *word == 0xE7F0_00F0).unwrap() as u32;
    let mismatch = SAVER.iter().position(|word| *word == 0x1598_0008).unwrap();
    let mut program = SAVER;
    // `bne fail`.
    program[mismatch] = 0x1A00_0000 | (fail - mismatch as u32 - 2);
    // Without Run-Ahead it never stops.
    for depth in 0..=1 {
        let mut console = Console::new(&format!("fault-{depth}"), &program, depth);
        (0..120).for_each(|frame| console.frame(frame / 7));
    }
}

/// `core_timing.cpp` has one thread only, but what the host does ends on others: each such event runs once, on the
/// emulation thread, in the order in which its thread asked for it, while a program runs.
#[test]
fn events_of_other_threads_come_once_and_in_order() {
    #[derive(Default)]
    struct Seen {
        events: Vec<(u64, u64, thread::ThreadId)>,
        late: usize,
    }
    let mut console = Console::new("events", &SAVER, 0);
    let m = console.backend.machine();
    m.ext.insert(Seen::default());
    let event = m.register_event("test: from the host", |m, user, late| {
        let seen = m.ext.get_mut::<Seen>().unwrap();
        seen.events.push((user >> 32, user & 0xFFFF_FFFF, thread::current().id()));
        seen.late += usize::from(late > MAX_SLICE);
    });
    let remote = m.timing.remote();
    let running = AtomicBool::new(true);
    let posted: Vec<u64> = thread::scope(|scope| {
        let post = |poster: u64| {
            let (remote, running) = (remote.clone(), &running);
            move || {
                let mut posted = 0;
                // Ends by itself too, or a frame that panics would wait for it for ever.
                while running.load(Ordering::Relaxed) && posted < 200_000 {
                    for _ in 0..20 {
                        remote.schedule(0, event, poster << 32 | posted, 0);
                        posted += 1;
                    }
                    thread::sleep(Duration::from_micros(50));
                }
                posted
            }
        };
        let posters = [0, 1, 2].map(|poster| scope.spawn(post(poster)));
        (0..60).for_each(|_| console.frame(0));
        running.store(false, Ordering::Relaxed);
        posters.into_iter().map(|poster| poster.join().unwrap()).collect()
    });
    // The last ones.
    console.frame(0);
    console.frame(0);
    let seen = console.backend.machine().ext.take::<Seen>().unwrap();
    // They are due two slices after their core last looked at the clock, and it looks once a slice. Only those of a thread
    // that the host held up between its own look at the clock and the queue come later.
    assert!(seen.late < seen.events.len() / 4, "{} of {}", seen.late, seen.events.len());
    assert!(seen.events.iter().all(|(_, _, thread)| *thread == thread::current().id()));
    for (poster, posted) in (0..).zip(posted) {
        assert!(posted > 0);
        assert!(seen.events.iter().filter(|(from, ..)| *from == poster).map(|(_, i, _)| *i).eq(0..posted), "{poster}");
    }
}
