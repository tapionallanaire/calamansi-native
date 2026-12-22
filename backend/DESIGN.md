# The Rust 3DS backend

Calamansi Native plays 3DS games that were recompiled ahead of time. A game without native support falls back to this
backend, a port of the 3DS core of [azahar-rf](https://github.com/rfandango/azahar-rf) (branch `experimental`, commit
`c6b535df8`) from C++ to Rust.

This file says how the port is cut into parts, which rules the parts rely on, and where it differs from the C++ and from
the first design. `port_map.tsv` says which C++ file goes where, and what is left.

**State:** waves 1 and 2 are merged. What is left is `todo!("<unit id>")`; `port_map.tsv` says which files are done.

## 1. Crates

Dependencies go downwards only: a crate uses crates above it in this table, never below.

| crate | uses | what is in it |
|---|---|---|
| `cal3ds-api` | - | contracts: addresses, results, object ids, `State`, `CpuState`, `Settings`, `Host`, `GpuPort`, `DspPort` |
| `cal3ds-common` | api | files, settings files, strings, threads, logs, zstd containers, vectors and hashes |
| `cal3ds-mem` | api, common | guest RAM, page tables, GPU guard, Run-Ahead page log, the one fault handler |
| `cal3ds-cpu` | api, common, mem | reference interpreter, fast interpreter, JIT, NCE host side, fuzzer |
| `cal3ds-nce-runner` | api | 32-bit child process that runs guest code directly; a program of its own |
| `cal3ds-kernel` | api, common, mem | time, objects, processes, IPC, SVCs, and the frame that services plug into |
| `cal3ds-net` | api, common | Artic client, multiplayer rooms, web service |
| `cal3ds-fs` | api, common, net | console crypto, titles, NCCH, RomFS, archives |
| `cal3ds-pica` | api, common, mem | PICA200 registers, command lists, shaders, shader generators, software renderer |
| `cal3ds-video` | api, common, mem, pica | rasterizer cache, work rules, frame output, `Gpu` |
| `cal3ds-vulkan` | api, common, mem, pica, video | Vulkan 1.1 renderer with real render passes |
| `cal3ds-audio` | api, common, mem | DSP in HLE and LLE, CSND, output |
| `cal3ds-hle` | api, common, mem, kernel, fs, net, audio | system services. Reaches the GPU only through `GpuPort` |
| `cal3ds-core` | all above | `Backend`: boot, run loop, loaders, states, Run-Ahead, cheats, debugger. Program `cal3ds-run` |
| `cal3ds-android` | core and what it needs | the session for the app, devices as a `Host`, driver choice |

`engine/` (Zakuro) stays the host of native play. The backend does not extend it: that engine has one process and one
core, and its timing is tuned per title.

`crates/ctr-android` will link `cal3ds-android` and choose between a native library and the backend. That routing is not
part of this folder and is not written yet; section 7 has its rules.

## 2. How a unit works

There are 130 units. A unit is one agent's work, in one worktree.

- **Your files** are those whose header says ``Unit `<your id>` ``. You may add a folder beside a file, for example
  `nfc/` beside `nfc.rs`, and declare its modules in `nfc.rs`. No file has two units.
- **Find the C++** with `grep -P "\t<your id>\t" backend/port_map.tsv`. `am.cpp` is the only file of two units; the note
  column has the line numbers.
- **Do not edit** `lib.rs`, `Cargo.toml`, `cal3ds-api`, `port_map.tsv` or files without a unit header. The integrator
  does. If a contract does not work, say so and keep to your files.
- **A public signature is a promise.** Other units are written against it. Add to it freely, change it only through the
  integrator.
- **Done** means that no `todo!` with your id is left. `python tools/check_port_map.py --left` counts them.
  The integrator runs `--done <unit>`, which refuses if a stub is left.
- **Tests** of one module go into that module's file. `tests/` folders belong to the `rf-delta-tests-*` units.
- **No console keys, certificates, fonts or game data** in this repository, not in tests either. Keys come from the files
  of the user. `default_keys.h` and the certificate of `http:C` are not ported. The bundled mod patches wait for the
  owner's decision.
- **Environment variables** need a row in `docs/env_switches.tsv`, as in the rest of the project. Prefer `Settings`.
- **Shaders:** put GLSL into `cal3ds-vulkan/src/shaders`, run `python tools/compile_backend_shaders.py`, commit the `.spv`.
  `cal3ds-vulkan/src/shaders/README.md` has the details.
- **HTTPS:** start from `cal3ds_net::http_config()` or `http_agent()`. A plain `ureq::agent()` panics at the first `https`
  address, because `ring` is the only crypto provider and `ureq` does not find it by itself.
- **Format** with `cargo fmt -p <crate>`; `backend/rustfmt.toml` allows 120 columns.
- **Android check:** `aarch64-linux-android` needs `CC` and `AR` of the NDK, because `ring` and `zstd-sys` compile C.
- **AES on the phone:** `.cargo/config.toml` sets `--cfg aes_armv8`, without which the `aes` crate decrypts in software. A
  build that sets `RUSTFLAGS` itself replaces that and has to pass it on.

`#![allow(unused_variables, dead_code)]` in each `lib.rs` is for the stubs. It goes away with the last one, so do not
rely on it to hide mistakes in finished code.

## 3. Ownership and threads

| C++ | Rust |
|---|---|
| `Core::System`, `Global<>` | `&mut Machine` as an argument. `Backend` holds the cores beside the machine, so a core runs while it borrows the machine |
| `shared_ptr<Object>` | A slab. `KRef` keeps an object alive; `ObjId` names it. Wait lists, owners and sessions store `ObjId`, so there are no cycles |
| `shared_ptr<Module>` with several interfaces | One `Module` with several `PORTS` |
| `SessionData` | A map in the module with the session's `ObjId` as key; `Module::closed` removes it |
| Wakeup callbacks | `Wake`, given back to `Module::woken`. In the kernel, the enum `WakeAction` |
| `Settings::values` | `Arc<Settings>`, exchanged between frames |
| HLE lock | None. Only the emulation thread touches the kernel. Others use `TimingRemote`, `BackendHandle` or a worker |
| Globals of a feature (cheats, movie, mods) | A value in `Machine::ext`, found by its type |

Threads:

- **Emulation:** owns `Backend`. Loads and stores of the guest read atomics in `PageTable` and take no lock.
- **GPU decoder:** locks `GpuCore` once per command.
- **Audio:** shares only the mixing state of the DSP, behind a lock of its own.
- **Workers:** get copies or `MappedBuffer`s and return a value. They never see `Machine`.

### Rules

1. Lock order is `GpuCore`, the emulation or the decoder side of `GpuGuard`, page marks, page table, write guard. Never
   call `wait_idle` with any of the last four held. `GuestMemory::mark` tells the guard only through `set_page_marks`.
2. `RasterizerHooks` is for the emulation thread. The decoder thread already holds `GpuCore` and calls the rasterizer
   directly; through the hooks it would lock itself out.
3. To take a page off the fast path, store the kind first, then the null pointer. To bring it back, the pointer first,
   then the kind. Who finds a null pointer then finds the kind that goes with it, or looks again.
4. GPU and DSP events are queued. `Machine::pump_ports` hands them to the hooks after a DSP call and at the end of a slice.
   The C++ delivers GPU interrupts inside the wait. **If a game hangs on a GSP event, suspect this first.**
5. `cal3ds-mem` owns the one SIGSEGV handler. JIT and Run-Ahead register with it.
6. `Kernel::code_changes` is emptied before any core runs again.
7. A state is only taken when `Kernel::async_pending` is 0: work in flight cannot be saved.
8. The audio callback does not allocate, log or wait for a long lock.
9. A handler returns `Err(code)` for the plain error reply, which the framework writes. After `Ok` the reply is written or
   the thread sleeps.
10. `Machine::with::<M>` returns `None` while a call into `M` is already on the stack. Do not call back into the module you
    came from; pass what it needs.

### What the finished units expect of the later ones

**Guest memory and the GPU guard** (`cal3ds-mem`)

- Register a page table before anything is mapped in it, and register the tables again after `reset_for_state_load`.
- The hooks given to `bind_rasterizer` hold `GuestMemory` weakly, or neither is ever freed.
- What the emulated GPU writes: `GuestMemory::note_gpu_written` (Run-Ahead log and guard), besides
  `write_phys_from_gpu`. A surface that is written back, and a late write, are not noted.
- `GpuGuard::apply_late_writes` runs exactly once per VBlank: it is the guard's clock. Call `exempt_reads` before
  `post_late_write`, or the write is dropped.
- `gpu_read` notes the read. `gpu_peek` does not; it is for ranges that were noted elsewhere.
- Run-Ahead implements `WriteLog`, installs it with `set_write_log` and brackets its checkpoints with
  `set_checkpoint_mode`. `view_made_writable` is called with the mark and table locks held.
- `close_backing_descriptor` comes before the host GPU imports the pool. Only `with_descriptor` makes one.
- `host_view` is `None` on the PC and on hosts with pages larger than 4 KiB; keep the page tables as the way around it.
- The kernel's configuration page and shared page are in guest memory at `AXI_WRAM_PADDR`; map them from there.
- `AddressSpace::map` leaves a target that is not memory unmapped, as in the C++.

**Time and speed** (`cal3ds-kernel`)

- Each module registers each event once, in `create`. `Machine::register_event` stops at a second one of the same name.
- After a state was loaded the kernel calls `Timing::set_804mhz`: the clock is not in the state.
- Per VBlank, in this order: `PerfStats::note_presented`, `end_system_frame`, the wait for the GPU,
  `FrameLimiter::limit` in a hitch scope `Limiter`, `Timing::govern_clock` with `last_interval` and the limit over 100,
  the HID pad's restart, `begin_system_frame`.
- `FrameLimiter::configure` at boot and after each change of the settings; `wait_once` after a state was saved or
  loaded; frame advance off before shutdown.
- The presenter writes `Pacing::pacing_scale` and `Pacing::pacing_active`.
- The limiter reports to `hitch_tracker`, which is a stub until wave 4: nothing may run the limiter before that.
- `Settings::frame_limit` is the limit in force. For turbo the host sends settings with the turbo speed in it.
  `svcKernelSetState` sets `Machine::frame_limit_override`, which `Backend` puts into the settings between frames.

**Kernel objects and scheduler** (`cal3ds-kernel`)

- Boot: `Kernel::new`, `init_memory`, `init_resource_limits`, then `Machine::register_kernel_events` once, before a
  service registers an event. Timers and sleeps panic without it.
- A core's turn: `set_running_core`, its events, `run_deferred`, `reschedule`, the slice, and `reschedule` again right
  after it, before any event and any other core. `run_deferred` also after each SVC. In another order a woken thread loses
  its result registers.
- After every `reschedule`, whatever it returns, clear the reservation of the core. `process_on(core)` gives the page
  table. The kernel only sets the flag `Kernel::reschedule`; the run loop clears it. After `set_unscheduled` sets it, every
  core reschedules.
- State load: kernel and timing first, then `Kernel::after_load`, then the page table of each core again.
- `apply_memory_layout` has no timing: its caller also calls `set_running_804mhz` on a New 3DS.
- `kernel-svc` waits with `wait_on` and `resolve_waitable`, and sets `limit` on each object it creates for a process.
- Loaders use `create_main_thread`, `apply_app_max_cpu` and `set_process_on`. `MemoryState::extended_sleep` is only for
  `delay_start_for_lle_modules`.
- `Kernel::reserve` never fails: as in the C++, going over a limit is only logged.
- `Request::save_state` and `load_state` (`kernel-ipc`) are what a state with a sleeping request needs.
- `Backend` sets `Scheduler::on_thread_waits` to `hitch_tracker::note_guest_thread_waits`.

**Processor** (`cal3ds-cpu`)

- `ExclusiveMonitor` keeps 64-bit addresses, and "none" is `u64::MAX`: generated code compares 64 bits.
- `Halt::Fault` has no cause. The run loop reads the instruction at `pc` and asks `ExceptionType::of_fault`. A
  conditional ARM `BKPT` runs conditionally.
- The run loop calls `ExceptionHandler::begin_run` at the start of each run, `monitor.clear(core)` at each thread
  switch, and after a load `clear_all`, after a save state also `clear_code`.
- The reference interpreter uses `ref_decode::BlockCache` and clears it when the process changes. Not every instruction
  that writes the PC ends a block (`ldrb pc`, SVC), so look whether it changed. The first half of a Thumb `bl` has 0 ticks.
  `lsr` and `asr` by 32 arrive as 32, which a Rust shift cannot do. An undefined instruction faults only if its condition
  holds.
- Fast interpreter: `FastOp::ticks` counts from the start of the block, so only the op where the block is left adds them.
  The table on `FastOp` says what each handler finds in the fields. Its ticks are those of the C++ fast interpreter, not of
  the table the other cores share: compare registers and memory between the cores, not ticks. The ARMv6 instructions it
  decodes as `Invalid` (`swp`, `umaal`, `smlad`, `setend` and others) go to `ref_exec::execute`; the C++ steps over them.
- JIT: the state has r0 to r14 at most 204 bytes in, and S0 to S23 at most 164. `add_sub_imm` takes what
  `is_add_sub_imm` accepts. `Assembler::finish` comes last and may fail; NEON, CRC32 and exclusive bytes and halfwords are
  written with `Assembler::word`.
- `svcBreak` calls `hooks.guest_error` and returns `SvcExit::Stop`. The kernel does not know `cal3ds-cpu`, so `Backend`
  calls `ExceptionHandler::raise` before it reschedules.

**Shaders and draws** (`cal3ds-pica`)

- An engine's `prepare` sets `ShaderSetup::entry`, since one engine serves two shaders. The JIT keeps its program in
  `cached_shader` and overrides `prepare_if_ready`; on `false` the caller runs the batch with `Interpreter`.
- `pica-core` calls `GeometryPipeline::setup` after `reconfigure` and before each run of vertices.
- Registers that contradict each other and entry points past the program panic, where the C++ ends the program. `pica-core`
  checks them first and leaves the draw out.
- `UniformSync::shaping_hash` comes before anyone clears the dirty bits. `analyze_vertex_array` gives `None` if nothing is
  to be drawn, which counts as drawn.
- `Gpu` calls `frame_state::on_vblank` and `on_game_start`, which call those of `logging::diagnostics`. Text about a draw
  comes from the functions `frame_state::line` and `draw`.

**Surfaces and Vulkan**

- `raster-cache-core` owns `validity_epoch` and counts it beside each `mark_*` call and each change of `invalid`. For
  `InvalidateRows` it uses `Regions::of_rows` with `set_all`, `remove_all` and `insert_all`: the owner's tick counts
  always, the rest only if something changed. `DrawAreas::written` is what `finish_draw` invalidates.
- `create_buffer` for the host prefers cached memory. A stream buffer that should be the GPU's own and visible to the host
  chooses with `find_memory_type`.
- `Renderer::set_visible` has an empty default; the Vulkan renderer implements it, or the second window is always drawn.

**Sound**

- `DspHle` mixes with `Output::produce`, not `frame`. `mix_ahead` runs with the output's lock held: it calls no `Output`
  and locks with `output::lock_briefly`. The DSP does not call `Output` with its own lock held.
- `Source::tick_ahead` may decode a whole buffer and allocate. That is the exception to rule 8, as in the C++.
- `Backend` gives `hitch_tracker::note_audio_output` to `output::on_report`, and tells `DspPort` of movies
  (`allow_mix_ahead`) and of the video dumper (`set_recording`).

**Console files and keys** (`cal3ds-fs`)

- At start: `init_keys`, then `UniqueData::load` before any NCCH is opened, and again after console files were installed.
- There is no `generatorConstant` in the program: it comes from `keys.txt`, and without it only normal keys work.
- `create_dir_all` makes the last part of a path too. Two threads must not replace the same file at once.

**The app's side**

- The session sets `files::set_storage_provider(JavaStorage)` at start. The Java class with the functions of the C++
  `NativeLibrary` is not written yet, and `content://` paths do not work without it. The root of `UserDirs` is a host path.
- `AndroidHost::input` keeps a press until a read of the pad has seen it, and `layout::TouchState` a tap. It puts the
  values of the sensors over those of `HostInput`, for which the engine `motion_emu` is the pointer.
- The still camera asks for a picture at the first `Host::camera`, and forgets it when `camera_in_use` says the last camera
  is closed.
- The GameCube adapter is opened with `UsbManager` and fed: `fed`, `feed`, and `disconnect` after 20 failures in a row.
- The manifest needs `RECORD_AUDIO`. `portrait` of `GpuPort::resize` is `IsPortraitMode` of the C++.
- `web`, `Room::create`, `leave` and `join` may block for seconds: not on the UI or emulation thread. Who subscribes to a
  `RoomMember` empties the queue. `is_connected` means in the room, not joining.
- Artic events: bit 32 says on or off. `Client::send` gives `None` also for a method that failed.

**Video, sound, files**

- `DepthFormat`, `PixelFormat` and `LightingConfig` helpers panic on values that do not exist, where the C++ ends the
  program. A game can write such values: check them first where the port is to go on.
- `Link::Mapped` needs `row_bytes` and a `scale` above 1/64 (either sign), as `frame_liveness.cpp` makes sure.
- `TeakBus` masks or checks every address. `take_interrupts` is called at every instruction.
- `romfs_file::find` gives `Some(&[])` for an empty file. The C++ callers test for length 0: treat it as missing there.
- A C++ `.raw = 0x...` on a big-endian union is written big endian; the bit fields are read from the little-endian word.

**Logs and checks**

- `cal3ds_common::logging::init` comes before any other logger of the process, and `logging::stop` before the program
  exits.
- The features of `cal3ds-common` are `profiling` and `checks` (`ENABLE_PROFILING` and `ENABLE_CHECKS` of the C++), both
  off. `cal3ds-mem/checks` turns the second on and compares armed pages as well. With it each thread says what it is
  (`logging::checked::set_role`), tests too, or the first `checked_role!` ends the program. `Gpu` calls
  `set_decoder_busy`.
- A profiling build calls `load_control_file`, `collect_files`, `prepare_driver_environment`, `refresh_settings` and
  `log_device_report`, in this order, before it loads the driver.

### A service

```rust
static MIC_U: &[Command<Mic>] = &[
    Command { id: 0x0001, name: "MapSharedMem", run: Some(Mic::map_shared_mem) },
    ...
];
```

- The tables were generated from the C++. An unimplemented command has `run: None`; the framework logs and answers it.
- `Module::create` registers timing events, shared memory and hooks. `State::load` runs on a module that `create` made.
- `Module::loaded` runs after a whole state was read, to open files and devices again.
- `RUN_AHEAD.keeps_host_state` modules pass devices on when Run-Ahead rolls back (`sm::HostStateTransfer`).
- Blocking work: `Request::run_async`. Waiting for an event of the guest: `Request::sleep`.

## 4. Waves

A unit starts after the units it uses. Where the C++ has a cycle, code against the stub.

| wave | units | check at its end |
|---|---|---|
| 1 | common-base-types (done), common-math-strings, common-concurrency-host, common-logging-diagnostics, core-root-timing-pacing, core-root-memory, core-root-gpu-guard, arm-interface-state, pica-regs, kernel-mii-romfs, raster-cache-liveness, audio-teakra-cpu | tests of common, mem, kernel, pica, with the C++ timing, memory and guard cases |
| 2 | common-files, core-root-hw-crypto, kernel-core-objects-scheduler, arm-ref-interp-decode, arm-fastinterp-decode, arm-jit-decode-asm, pica-shader-exec, raster-cache-surface-model, video-root-rasterizer-base, vulkan-device, audio-dsp-hle-voices, audio-output, applets-misc-artic-client, applets-misc-multiplayer-rooms, applets-misc-frontend-surface, applets-misc-host-input | crypto vectors, scheduler, decoder tables; a Vulkan device opens on the PC |
| 3 | common-settings-hacks, common-container-files, kernel-memory-process, arm-vfp-softfloat, arm-jit-direct-translator, fs-archive-base, fs-title-formats, pica-core, pica-shader-jit-a64, pica-vs-spirv, pica-software-renderer, raster-cache-codec-packs, raster-cache-policies, vulkan-scheduler, audio-dsp-hle-core, audio-csnd | softfloat vectors, `spirv-val` on vertex shaders, a software triangle |
| 4 | kernel-ipc, arm-ref-interp-exec, arm-jit-runtime, arm-fastinterp-exec-arm, fs-writable-archives, fs-romfs-layered-patch, common-hitch-tracker, rf-delta-settings, pica-fs-spirv, pica-draw-facts, video-root-liveness, video-root-frame-output, raster-cache-core, vulkan-render-pass, audio-dsp-lle, rf-delta-tests-shader | both interpreters in lockstep, IPC translation, shader tests |
| 5 | kernel-svc, svc-d-sm, svc-a-framework, arm-fastinterp-exec-thumb, arm-jit-thumb-frontend, arm-jit-remaining-ops, fs-ncch-container, pica-list-repeat, pica-glsl-gen, raster-cache-work-rules, vulkan-texture-runtime, vulkan-blit-helper, vulkan-pipelines, vulkan-shader-disk-cache, vulkan-present, rf-delta-tests-audio | a small guest program gets a service through `srv:`; JIT tests on an arm64 device |
| 6 | fs-user-service, fs-boot-mods-plugins, video-root-gpu, vulkan-rasterizer, rf-delta-jit-fuzz, svc-b-gsp, svc-b-hid, svc-b-dsp-err-frd, svc-a-cfg, svc-a-csnd, svc-c-ldr-ro, svc-d-soc, svc-c-system-stubs, svc-a-am-install, applets-misc-hle-applets, arm-jit-ir-regalloc | JIT fuzz against the interpreter; one recorded command list drawn by both renderers |
| 7 | core-root-system, fs-app-loaders, svc-a-apt-manager, arm-jit-glue-ahead, vulkan-stand-in, vulkan-rasterizer-policies, vulkan-renderer, svc-a-cecd, svc-a-boss, svc-a-am-ipc, core-root-cheats-movie-y2r, svc-c-nwm, svc-c-ir-mic, svc-b-http, svc-c-nfc, svc-d-system | **first boot** with `cal3ds-run`: a 3DSX and a retail title, first interpreter and software, then JIT and Vulkan, the same hash twice; then a state round trip |
| 8 | svc-a-apt-ipc, svc-a-cam-y2r, svc-b-dlp, svc-d-plgldr, fs-artic, core-root-run-ahead, core-root-system-titles, applets-misc-gdbstub, applets-misc-rpc, applets-misc-dumping, rf-delta-bundled-mods, rf-delta-android-runtime, rf-delta-host-devices, vulkan-shader-preset, rf-delta-tests-video-policies | the app plays a title without a profile on a handheld; Run-Ahead on and off give the same hash |
| 9 | rf-delta-jni-session, rf-delta-external-mods, rf-delta-shader-presets, rf-delta-tests-core, rf-delta-device-regression, arm-nce-host, arm-nce-runner | regression script, then 10 minutes of real play per title with the sound in sync |

## 5. Where the port differs from the first design

Each point is what the C++ callers needed.

**Contracts**

1. `DspPort` can raise an interrupt on any call, so it has `take_events`, and its tick takes the time scale of the frame.
2. `GpuPort` and `RasterizerHooks` grew to what the C++ calls: 21 reasons to wait, reset reasons, buffer swaps, free camera,
   GPU time. The idle token is the held `GpuCore` lock.
3. One `ExclusiveMonitor` for all cores, in `RunContext`. A field per `CpuState` could not break another core's reservation.
4. `Machine` has typed extensions and hooks, because features above the kernel must be told of VBlank, process start and
   exit, layout changes, guest errors and debugger requests.
5. `Target` has an `object` number: `fs` files and directories are sessions on one port each.
6. `Kernel::reschedule` takes the timing and the state of the core, which live outside the kernel.
7. `PicaCore` gets the rasterizer, judge and interrupts as an argument (`ListContext`). `DrawJudge` is a trait in `pica`, so
   that the work rules can live in `video`.
8. The `Runtime` trait of the rasterizer cache is passed to each call instead of being stored. Operations on a surface are
   methods of the runtime, a pair of surfaces is borrowed with `SlotVector::pair_mut`, and what a destructor did in the C++
   (`FramebufferHelper`) is `finish_draw`.
9. Settings are resolved before they arrive, and input arrives mapped, through `Host::input`.
10. `Pod` is the one of `bytemuck`. Register blocks are word arrays with fixed offsets; `bit_fields!` makes accessors.

**Places**

11. `cal3ds-net` is below `cal3ds-fs`, which reads archives over Artic. The kernel does not use `fs`.
12. Title paths are in `fs/title_paths.rs`: archives need them below `am`.
13. Loaders are in `cal3ds-core`, above the services that start titles. The services see the trait in `hle/loader_api.rs`.
    A launch that needs a reset leaves a `Chainload` in the machine.
14. Movies, the Y2R conversion and the camera interface are in `hle`, next to their only callers. Cheats are in `core`.
15. The Run-Ahead page log is in `mem`, with the fault handler.
16. The font, icon and RomFS of the running title reach the `SelfNCCH` archive as `SelfNcchData` from the loader. Mods reach
    the NCCH code as `ModSources` from `core`.

**Vulkan and sound**

17. `Gfx` holds device, scheduler, updates, render passes and held draws, because ending a pass records them. The texture
    runtime owns it.
18. Shaders of our own are compiled when they are written. Generated GLSL goes through `naga`, which has no combined
    samplers, so a sampler becomes a texture and a sampler at one binding.
19. The shader cache on disk and the save states have new formats with versions. Those of the C++ emulator do not load;
    in-game saves do.
20. RetroArch presets need `librashader`, loaded at runtime if it is there.
21. The Teak core takes its peripherals as an argument (`TeakBus`) and asks for interrupts, instead of callbacks.
22. AAC is decoded by `symphonia`, and stretching is our own. faad2 and SoundTouch are references only. Sound goes to AAudio,
    and nowhere on the PC.
23. The shader JIT has a small A64 encoder of its own, so that `pica` does not use `cpu`.

**Services**

24. `act:a` has the ids 0x0423 and 0x0428 twice in the C++, unimplemented. The first name is kept.
25. NCCH mods that the C++ keeps in globals (`BundledMods`, `BootCode`) are extensions of the machine.

**Memory, time and logs** (found in wave 1)

26. `GuestMemory` makes its `GpuGuard`, and the guard keeps the table of the native runner. The memory system asks the guard
    and only tells it which marks a page has.
27. The kernel's two pages are in the backing, so that every mapping has a physical address.
28. States of the timing keep the fraction of a tick. An event of a name that is not known any more is dropped and logged.
29. The speed the sound is made at changes once per VBlank instead of once per DSP tick.
30. A full log holds a caller up for 250 ms at most. After that lines are dropped and counted.
31. `ResolutionScale` counts quarters, as in the C++.

**Found in wave 2**

32. The shader interpreter keeps the loop counter of the outer loop, as the JIT does. The one of the C++ loses it, so its
    picture could change once the JIT had compiled a shader.
33. `create_unique_crypto` gives a writer that can seek, and `Z3dsWriter` goes around it, for titles that are installed
    compressed.
34. The fast interpreter does not decode ahead into unmapped pages. The C++ does, and logs a fault that did not happen.
35. The host hears when cameras are in use (`Host::camera_in_use`), which was the lifetime of an object in the C++.

**Not ported** (106 rows in `port_map.tsv`, each with its reason)

- The OpenGL renderer, about 8,200 lines. Vulkan and the software renderer cover Android and the PC. The owner has to confirm this.
- SDL, libretro, macOS and gamemode code, the GPU debugger of the Qt window with its tracer, microprofile, the x86-64 shader
  JIT, build files.

## 6. Reused code

`calamansi-3ds-rs` is our own earlier Rust core. Parts to start from, each to be checked against the C++:

| file there | for unit |
|---|---|
| `jit_a64.rs`, `aot_arm.rs` (encoders and their tests) | arm-jit-decode-asm |
| `cro.rs` | svc-c-ldr-ro |
| `y2r.rs` | core-root-cheats-movie-y2r |
| `dsp_hle.rs` (delay, resampler) | audio-dsp-hle-core, audio-dsp-hle-voices |
| `loader.rs` (BLZ, SMDH) | fs-ncch-container |
| `pica.rs`, `pica_spv.rs` | pica-regs, pica-shader-exec, pica-software-renderer, pica-vs-spirv |
| `vk_backend.rs` (enum maps, scanout) | vulkan-device, vulkan-present |

Its CPU, kernel, memory and file system are not worth moving. `engine/` has an interpreter with tests, DSP voices, a
shader JIT and lighting helpers that may be copied with their notices.

## 7. Choosing between native code and the backend

For the agent that changes `crates/`. First match wins:

1. The user's choice. "Native" only if a valid library exists.
2. No profile for the title, or the profile says backend: backend.
3. The last native run crashed, or a mod changes code: backend.
4. The library fails its schema, ABI or code hash check: backend, and say so.
5. A valid library: native.
6. No library: offer to prepare it, or play now with the backend.

The route is fixed before boot and shown to the user. What has to change there: `NativeTitleSession::launch` must return
an error when the library is missing instead of interpreting; `game.tsv` needs a `route` row; the game list must show
every readable game; `GameActivity.kt` must not pace a backend session; a `BackendHandle` must be kept outside the
session lock; input needs accelerometer and gyroscope; and both routes need one save folder.
`crates/ctr-android/src/lib.rs` installs a logger of its own when it is loaded, and a process has only one:
`cal3ds_common::logging::init` has to come first or replace it.

## 8. Licence

The whole project is GPL-3.0-or-later (`LICENSE`). Code translated from Azahar can be used anywhere in it.

`cal3ds-android` was first meant to keep GPL code out of `crates/ctr-android`. That reason is gone. It stays because it is a
useful border: `jni` and `ndk` stay out of the other crates, the backend builds without `crates/`, and agents can work on it
without touching the app.

A unit that adds code from someone else also adds the notice to `THIRD_PARTY_LICENSES.txt`, through the integrator. Known
cases: dynarmic (0BSD) for the JIT, and the SGSR and scaling shaders. faad2 (GPLv2 or later)
and SoundTouch (LGPL) count only if their code is translated after all.

`video_core/debug_utils/debug_utils.h` says "GPLv2" without "or later". It is not ported.

## 9. Open points

- **Fixes on the other branch:** `master` of azahar-rf has a newer plugin loader (#2833) and a fix for a crash on Android 17.
  svc-d-plgldr and rf-delta-android-runtime should look there.
- **What ships:** the bundled mod patches need the owner's yes. Keys and certificates do not ship.
- **NCE** needs a 32-bit child process and comes last. Nothing depends on it.
