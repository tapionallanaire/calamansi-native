# The Rust 3DS backend

Pomelo Native plays 3DS games that were recompiled ahead of time. A game without native support falls back to this
backend, a port of the 3DS core of [azahar-rf](https://github.com/rfandango/azahar-rf) (branch `experimental`, commit
`c6b535df8`) from C++ to Rust.

This file says how the port is cut into parts, which rules the parts rely on, and where it differs from the C++ and from
the first design. `port_map.tsv` says which C++ file goes where, and what is left.

**State:** waves 1 to 9 are merged, and the backend boots games (section 4). No `todo!` is left. Of the 1,514 rows of
`port_map.tsv` 1,378 are done and 131 are not ported, each with its reason. Five files of two units work but stay open:

- `svc-b-http` (`http_c.cpp`, `http_c.h`): TLS 1.0, TLS 1.1 and the exchange of keys with RSA, which `rustls` does not have, so
  old servers are out of reach. In a URL replacement `$LAST_SUBMATCH_RESULT` stays as it is written.
- `svc-a-am-install` (`am.cpp`, `trust_chain.cpp`, `trust_chain.h`): the certificates of the console that the C++ has built in. They
  wait for the owner (section 9).

No handheld has run the backend yet. The app starts it (section 7).

## 1. Crates

Dependencies go downwards only: a crate uses crates above it in this table, never below.

| crate | uses | what is in it |
|---|---|---|
| `cal3ds-api` | - | contracts: addresses, results, object ids, `State`, `CpuState`, `Settings`, `Host`, `GpuPort`, `DspPort` |
| `cal3ds-common` | api | files, settings files, strings, threads, logs, zstd containers, vectors and hashes |
| `cal3ds-mem` | api, common | guest RAM, page tables, GPU guard, Run-Ahead page log, the one fault handler |
| `cal3ds-cpu` | api, common, mem | reference interpreter, fast interpreter, JIT, NCE host side, fuzzer |
| `cal3ds-nce-runner` | - | 32-bit child process that runs guest code directly; a program of its own, without `std`. Shares `cal3ds-cpu/src/nce_host/shared.rs` |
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

`crates/ctr-android` links `cal3ds-android`. Its `emulated.rs` gives the app's native calls to the backend when the app
starts a game with it; section 7 has the rules.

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
- **No console keys, certificates, fonts or game data** in this repository, not in tests either. (The font in
  `cal3ds-fs/src/ncch_archive` is a free one; `THIRD_PARTY_LICENSES.txt` says whose.) Keys come from the files
  of the user. `default_keys.h` and the certificate of `http:C` are not ported. Of the bundled mod patches
  those that are azahar-rf's own are in `cal3ds-core/src/bundled_mods/mods`; its `NOTICE.txt` names the five that are not.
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
- Who has to see a fault before the guard does calls `add_fault_client_first`: Run-Ahead, whose log needs the page as it was.
- `close_backing_descriptor` comes before the host GPU imports the pool. Only `with_descriptor` makes one.
- `host_view` is `None` on the PC and on hosts with pages larger than 4 KiB; keep the page tables as the way around it.
- The kernel's configuration page and shared page are in guest memory at `AXI_WRAM_PADDR`; map them from there.
- `AddressSpace::map` leaves a target that is not memory unmapped, as in the C++.

**Time and speed** (`cal3ds-kernel`)

- Each module registers each event once, in `create`. `Machine::register_event` stops at a second one of the same name.
- After a state was loaded the kernel calls `Timing::set_804mhz`: the clock is not in the state.
- Per VBlank the run loop calls `Machine::end_frame` after `GpuPort::vblank`, except in a frame that Run-Ahead does not
  show. It has the whole order: figures,
  `GpuPort::end_frame`, the limiter, the clock, `Hooks::frame_begin` (`hid` restarts its pad updates there).
- A core looks at `Kernel::code_changes` and at the page table only when it is run, so `CpuEnv::svc` returns
  `SvcExit::Stop` when the call changed either.
- `FrameLimiter::configure` at boot and after each change of the settings; `wait_once` after a state was saved or
  loaded; frame advance off before shutdown. Who hands work to the emulation thread wakes it with `PendingWork`, and the limiter
  then calls `finish_wait` for the rest of its wait.
- The presenter writes `Pacing::pacing_scale` and `Pacing::pacing_active`.
- `hitch_tracker`: the thread that emulates is the one that calls `end_period`. The session of the app calls `set_enabled` for the overlay
  and shows `take_report`; `Backend` calls `note_paused`. Before `Machine::end_frame` it hands over `GuestMemory::take_announced`
  (`note_gpu_calls`), and `Gpu` what `PicaCore::take_measures` has (`note_called_lists`, `note_draw_sites`).
- Around each `GpuPort::vblank`, replays of Run-Ahead included: `Gsp::show_framebuffers` right before it, or what a game
  swaps through shared memory appears a frame late, and `Machine::pump_ports` right after it.
- `Gsp` counts the frames of a game, for `PerfStats` and for `hitch_tracker::note_game_frame`. `Gpu` does not.
- `Settings::frame_limit` is the limit in force. For turbo the host sends settings with the turbo speed in it.
  `svcKernelSetState` sets `Machine::frame_limit_override`, which `Backend` puts into the settings between frames.

**Kernel objects and scheduler** (`cal3ds-kernel`)

- Boot: `Kernel::new`, `init_memory`, `init_resource_limits`, then `Machine::register_kernel_events` once, before a
  service registers an event. Timers and sleeps panic without it.
- A core's turn: `set_running_core`, its events, `deliver_wakes`, `reschedule`, the slice, and `reschedule` again right
  after it, before any event and any other core. `deliver_wakes` also after each SVC; it does `run_deferred`. In another
  order a woken thread loses its result registers, or goes on without its reply.
- IPC: `Machine::collect` after service calls and at VBlank. The framework calls `Request::note_command` with the command it
  found. A module that opens a session to itself does not hear of it through `connected`, since it is on the stack.
- After every `reschedule`, whatever it returns, clear the reservation of the core. `process_on(core)` gives the page
  table. The kernel only sets the flag `Kernel::reschedule`; the run loop clears it. After `set_unscheduled` sets it, every
  core reschedules.
- State load: kernel and timing first, then `Kernel::after_load`, then the page table of each core again.
- `apply_memory_layout` has no timing: its caller also calls `set_running_804mhz` on a New 3DS.
- `init_memory(mode, Some(process::initial_time(&settings, movie_time)))`. A New 3DS is `MemoryMode::NewProd`. It is
  `NewDev1` only if the title's own capability says `New3dsMemoryMode::Dev1` and nobody asked for a mode by a FIRM launch.
- `Machine::start_shared_page` once after `register_kernel_events`. `Machine::pass_on_memory_changes` after each SVC and
  before a core runs, or the JIT keeps code that is gone.
- Work on `Lane::Files` that holds a `MappedBuffer` ends before `exit_process` or `terminate_process`. Late results of
  `Lane::Net` are dropped.
- Run-Ahead keeps `vm.areas()` and `vm.changes()`, and calls `vm.restore` only if the number changed.
- `kernel-svc` waits with `wait_on` and `resolve_waitable`, and sets `limit` on each object it creates for a process.
- Loaders use `create_main_thread`, `apply_app_max_cpu` and `set_process_on`. `MemoryState::extended_sleep` is only for
  `delay_start_for_lle_modules`.
- `Kernel::reserve` never fails: as in the C++, going over a limit is only logged.
- `Request::save_state` and `load_state` (`kernel-ipc`) are what a state with a sleeping request needs.
- `cal3ds-hle/src/services/guest_program.rs` is the smallest whole example: a program gets a service through `srv:` and
  calls it. It has a core's turn in the right order.
- `ShutdownRequest` (`machine.rs`) is a value in `Machine::ext`. The run loop takes it after the slice and ends with
  `RunOutcome::Exited`. `svcKernelSetState` and the power-off notification of `srv:` leave one; `apt` and the debugger are to.
- `svc::wait_trace::note_vblank` at each VBlank. The app calls `start`, `arm_points` and `disarm_points` between slices.
  `fs` calls `note_point` while `points_armed`.
- `svc-d-plgldr` puts a `svc::MemoryChangedHandle` into `Machine::ext`. `(VAddr(0), u32::MAX)` in `Kernel::code_changes` means
  all code.
- `core-root-system` reads `LleModules` of a state into `Machine::ext` before it calls `services::init` with `loading`.
- Run-Ahead (`core-root-run-ahead`): `HostStateTransfer::checkpoint` says which modules a checkpoint holds: those that
  are always active, those with a session, and those without a registered service. Save the kernel, then these in that
  order, and load them in the same order, between `before_restore` and `after_restore`. `drop_restore` if the load
  failed. `DynModule::run_ahead` has what the module says of itself. Objects that are still there are used again, not
  made anew.
- `Backend` sets `Scheduler::on_thread_waits` to `hitch_tracker::note_guest_thread_waits`.
- A module that gives an event a notifier needs `keeps_host_state`: `Kernel::load` makes events without one, and
  `Module::loaded` runs at a rollback only with that flag.
- `Backend` drops the `Machine` at the end of a session: `mcu` turns the LED off then.
- `err:f` calls `hooks.guest_error` from inside a service call. That ends the run loop, as after `svcBreak`.
- `boot_code::restore` comes after kernel and memory of a state were loaded and before a core runs.

**Processor** (`cal3ds-cpu`)

- Native execution: `Backend` starts one `NceSession` for four cores while the descriptor of the guest's memory is open and
  before the renderer is made. Its cores wrap those of the recompiler. The runner is the package's `libnce_runner.so`
  (`tools/build_android.py` builds it, `runner_path()` finds it); without it, or on a processor without 32-bit code, the recompiler goes on alone.
- `CpuEnv::kernel_facts` is asked by native execution before each run, for the calls that the runner answers by itself.
  Who wraps a `CpuEnv` passes it on, or these calls come back to the emulator.
- `CpuCore::is_native` is true only while guest code really runs on the processor: Run-Ahead stays off then. `arm-nce-host`
  gives the core back to the JIT while `CpuEnv` says that a debugger is there.
- `ExclusiveMonitor` keeps 64-bit addresses, and "none" is `u64::MAX`: generated code compares 64 bits.
- `Halt::Fault` has no cause. The run loop reads the instruction at `pc` and asks `ExceptionType::of_fault`. A
  conditional ARM `BKPT` runs conditionally.
- The run loop calls `ExceptionHandler::begin_run` at the start of each run, `monitor.clear(core)` at each thread
  switch, and after a load `clear_all`, after a save state also `clear_code`.
- The reference interpreter uses `ref_decode::BlockCache` and clears it when the process changes. Not every instruction
  that writes the PC ends a block (`ldrb pc`, SVC), so look whether it changed. The first half of a Thumb `bl` has 0 ticks.
  `lsr` and `asr` by 32 arrive as 32, which a Rust shift cannot do. An undefined instruction faults only if its condition
  holds.
- `fast_exec_arm/tests/lockstep.rs` runs random programs on both interpreters. `is_defined` there is what an ARMv6K says
  of an instruction; outside of it each goes its own way, as in the C++. `arm-fastinterp-exec-thumb` adds Thumb to it,
  and the fuzzer can take programs from there. `jit_thumb/tests/running.rs` has programs for the JIT, in memory of its
  own. The cores pass on different parts of an SVC's number (8 bits, 16, or all 24).
- Fast interpreter: `FastOp::ticks` counts from the start of the block, so only the op where the block is left adds them.
  The table on `FastOp` says what each handler finds in the fields. Its ticks are those of the C++ fast interpreter, not of
  the table the other cores share: compare registers and memory between the cores, not ticks. The ARMv6 instructions it
  decodes as `Invalid` (`swp`, `umaal`, `smlad`, `setend` and others) go to `ref_exec::execute`; the C++ steps over them.
- JIT: the state has r0 to r14 at most 204 bytes in, and S0 to S23 at most 164. `add_sub_imm` takes what
  `is_add_sub_imm` accepts. `Assembler::finish` comes last and may fail; NEON, CRC32 and exclusive bytes and halfwords are
  written with `Assembler::word`.
- VFP: `ref_exec` calls `vfp::execute` for each `V*` handler after it tested the condition, with r15 at the instruction,
  and moves r15 on itself. `None` for the system registers means user mode, `false` an undefined instruction. The top of
  `softfloat.rs` has the few results that differ from the C++.
- `arm-jit-runtime`: `translate` returns `Translated::Direct` or `Ir`. The runtime has a state of its own, with the upper half
  of the `Location` behind the PC, and copies `CpuState` in and out. Offsets: PC a multiple of 4 up to 252, VFP registers
  a multiple of 8, or of 4 up to 132. The table of blocks and the pointers for memory lie on the stack.
  `Guest::read_only_word` gives the same answer during one translation. `alu_interworks` is on, as in the C++ build. The
  runtime counts `STATISTICS.slow_accesses`, and places the cold part, `across` and the `otherwise` of a `BlockLink`.
- There is one IR, `jit_ir`: the front end writes it, the pass changes it, `jit_ops` makes code of it. The top of `jit_ops.rs`
  says what each operation means. `arm-jit-ir-regalloc` places values; none may live across `CondBegin`, `CondEnd`, `Svc`,
  `Interpret` and `Raise`.
- An access that the view refuses looks into the page table in place. `State::page_table` is null while somebody keeps a
  log of writes, and is asked for at the start of each run: `set_write_log` comes between runs.
- `arm-jit-glue-ahead` tries `jit_direct` first and gives `jit_thumb` the rest. A block for a single step is neither
  linked nor found by the dispatcher.
- `arm-jit-glue-ahead`: one `JitRuntime` per process, and code for one page table at a time. The glue wraps its `Guest` for
  `read_only_word`, compares kept regions with memory and says so with `is_checked`. `run` does not ask for breakpoints:
  with a debugger attached, use `step`.
- `arm-jit-glue-ahead` calls `jit_ir::optimize_for` with the `cx` that `jit_ops::emit` gets, and puts the addresses it returns
  into `Block::constants`, or code with a folded word stays when that word changes. The fuzzer's `translate` is an example.
- The code of an operation in `jit_ops` reads its arguments before it writes its result, which may have the register of one.
- `JitRuntime::tune` is for tests: how many faults an access may have, and code without host returns.
- The reference interpreter gives its reservation up at an SVC, the other engines do not.
- `cal3ds-jitfuzz` compares engines on programs at random (`jit` against `ref` leaves out about a tenth of them, where the
  interpreter is known not to be the processor, so run `jit` against `jit` too). A change to the JIT is run through it.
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
- `Rasterizer::draw_triangles` may get no triangles. The Vulkan renderer ends the draw it put off there.
- One `ShaderEngine` serves the draws and `draw_facts`, which borrows it for each call. Nothing is known of the coverage
  while the assembler holds vertices. Hints on blur, texels, culling and bounds are for accelerated draws only.
- Fragment shaders: the caller sets `texture.set_hardware_lod(resolution_factor != 1.0)`, `depth_from_viewport`,
  `rows_from_top` and `own_pixel` in the `FsConfig`, then calls `fold_flat_tables`, and `keep_depth_only` for a pass
  without colour, before it uses it as a key. The arguments `half_combiners` and `light_blocks` belong into the key as
  well. The cache on disk does not store shaders with a `custom_normal`.
- `Gpu` calls `PicaCore::reset_heuristics` after a state was loaded, when the title changes, when the renderer is reset
  and when all caches are cleared. `Experiment::VerifyListRepeat` draws every fourth of the repeated lists all the same
  and compares.
- Still a panic where the C++ ends the program: a geometry shader's `setemit` with vertex 3, and an immediate vertex with an
  entry point past the program.
- The top of `shader_jit`'s `compiler.rs` lists how the shader JIT differs.
- `VsConfig::new` leaves `wide_top_screen`, `used_attributes` and `attributes` at 0. The draw path fills them in before it
  uses the config as a key. `pica-glsl-gen` gives the outer loop its counter back too (point 32).
- Lighting tables are hashed again when `Luts::lighting_writes` changed.
- `Gpu` calls `frame_state::on_vblank` and `on_game_start`, which call those of `logging::diagnostics`. Text about a draw
  comes from the functions `frame_state::line` and `draw`.

**Surfaces and Vulkan**

- `raster-cache-core` owns `validity_epoch` and counts it beside each `mark_*` call and each change of `invalid`. For
  `InvalidateRows` it uses `Regions::of_rows` with `set_all`, `remove_all` and `insert_all`: the owner's tick counts
  always, the rest only if something changed. `DrawAreas::written` is what `finish_draw` invalidates.
- `RasterizerCache`: `set_scales` and `set_screens` before the transfers of a frame, `note_cpu_read` before the `flush` that
  a read of the CPU causes, `draw_target` before the textures of a draw, and `clear_all(runtime, false)` before it is
  dropped. The texture runtime gives retired framebuffers the same wait as surfaces; `Runtime::submit` does not wait.
- `FrameLiveness`: `apply_settings` at boot and with new settings, `note_screens` at each swap before the end of the frame
  (also of one Run-Ahead does not show) and after a state was loaded. A rule makes no game access.
- `Gpu` calls `Renderer::end_frame` with `EmulationTimes::of(&pacing)` after each image, and tells `Renderer::frame_state`
  of changes on the screens. `FrameFigures` answers without the lock of the GPU. The presenter puts its wait for an image
  between `begin_image_wait` and `end_image_wait`, and `set_shader_preset_folder` comes at start.
- `Gpu`: `Backend` makes one `Arc<FrameLiveness>`, gives it to the renderer and calls `Gpu::with_decoder` with
  `Decoder::of(&settings)`. `Gpu::new` is for a renderer that asks for none. `bind_rasterizer` gets `gpu.hooks()`.
- `vblank` takes the time that was due and comes every `vblank_period()`. `set_refresh_multiplier` has the number of
  `BundledMods` (Run-Ahead needs it too), `set_load_dir` the folder for wide screen patches.
- The GPU's part of a state is saved before memory. When nothing can run, `has_pending()` is true and `completes_early()` is
  false, the run loop calls `wait_idle(GpuWait::NothingToRun)` and then `take_interrupts`.
- `Gsp` copies the memory of a `GxCommand::Dma` before it submits it. At `Module::loaded` it calls `apply_settings` and
  `switch_disk_resources`, with the GPU loaded; `Backend` does not.
- `gsp::ShaderCacheCrash` in `Machine::ext` asks for the question whether to load the shader cache: the run loop takes it after
  the slice, before more events. Run-Ahead has `gsp::HiddenFrames` in there while the GPU shows nothing.
- `create_buffer` for the host prefers cached memory. A stream buffer that should be the GPU's own and visible to the host
  chooses with `find_memory_type`.
- Texture packs: `raster-cache-core` keeps its own hash in `UploadQueue<T>`, not the one of the material. `dump` takes
  the bytes of the guest. Queue an upload if `decode` returns `false` or `decodes_async`. `take_ready` once per tick. A
  new `TexturePack` when `custom_textures`, `dump_textures` or `async_custom_loading` changed.
- Policies: `ScreenScales` goes `note_screens`, `screen_of`, then `note_use`, `scale_of` or `note_copied_out`, with a tick per
  VBlank; a `TargetUseId` is good until the next `note_use` or tick. `SubpixelCull::cull` counts guest pixels.
  `LateReadback` needs the reads of the guard exempted for `BecomesLate` and `Late`. `FrontBufferPacing` is in nanoseconds
  of `CLOCK_MONOTONIC`. After `RenderPacing::end_period` comes `release_held`, and `clear_filled` if it gave nothing.
- `Gfx::new(&Arc<Device>)`. `Gfx` waits for the GPU when it is dropped, so stream buffers, heaps, meters and `GuestBuffer`s
  are dropped after it. Units above use `Gfx::{flush, flush_late, finish, wait, time_gpu_work}`; those of the `Scheduler` only
  where no pass is open.
- `Device::present_lock` guards the presentation queue. Who needs both takes `queue_lock` first.
- `InPlaceWatch::bind` comes first; then the rasterizer calls `on_write`, `on_read`, `end_frame` and `reset`. The meters
  measure when their owner says so (`count_fragments`), from `hitch_tracker::is_enabled`.
- Render passes: `vulkan-rasterizer` says with `note_draw_reads` what each draw samples. Everything that is not a draw goes
  through `Gfx::end_pass`, and so do the copies, blits and uploads of the texture runtime.
- Work rules: `Gpu::new` adds `repeated_eye`, `repeated_run` and `twin_pass_with_copy`, in this order, after
  `FrameLiveness`. The `PixelCopier` does what `GPU::CarryOutPixelCopy` does and must not call the rules.
- `PipelineCache`: `set_accurate_mul` for a title, then `load` or `switch_title`. It connects the disk cache with the
  workers and builds what was stored. If `load_crashed` says yes, `load` is not called. Each title has its own shaders,
  because it keeps on disk what it makes; only those of the stand-in and those that pass vertices on are common.
- `VulkanRasterizer` hands each draw to `Gfx::hold_or_record`, with its `DepthFirstFacts` and a function that finds the pipelines
  for depth first. `vulkan-rasterizer-policies` writes what happens where that is asked for, the content of
  `DepthFirst::reset`, `draw_as_clear` and `draw_as_depth_clear`. A held draw is recorded before the tick it was handed over in
  is submitted. `vulkan-renderer` passes `take_pass_times` on to `DepthFirst::note_pass_time`.
- `StandIn::end_frame` is called every frame and stores its driver cache every 512. Which pipeline is bound is in `Gfx`, for
  whoever draws (`Gfx::bind_draw`).
- `vulkan-stand-in`, `vulkan-rasterizer-policies`: run the tests of `rasterizer/tests.rs` with these settings on as well. They
  have them off.
- The driver cache given to `set_stand_in_driver_cache` lives until all pipelines are built.
- Conversions write a surface of several samples in a compute shader: `make_storage_capable` serves its multisampled image
  too. `BlitHelper::resolve` clears the mark that something is left to resolve.
- `PresentWindow`: flush before `acquire`; `target` is only good inside of a recorded command. `set_window`, `apply_settings`,
  `set_display_rates` and `publish_pacing` are called by the renderer, on its thread.
- `GpuSpanMeter` and `GpuPassMeter` ask for time stamps that the GPU may not have reset yet, as the C++ does. The validation
  layer says so (VUID-vkGetQueryPoolResults-None-09401), and nothing follows from it.
- A device with 256 MiB of memory that both sides see (a PC without resizable BAR) has room for about one renderer. Tests
  with a `BlitHelper` hold `scheduler::tests::ONE_BLIT_HELPER`.
- `Renderer::set_visible` has an empty default; the Vulkan renderer implements it, or the second window is always drawn.

**Sound**

- `DspHle` mixes with `Output::produce`, not `frame`. `mix_ahead` runs with the output's lock held: it calls no `Output`
  and locks with `output::lock_briefly`. The DSP does not call `Output` with its own lock held.
- `Source::tick_ahead` may decode a whole buffer and allocate. That is the exception to rule 8, as in the C++.
- `Backend` gives `hitch_tracker::note_audio_output` to `output::on_report`, and tells `DspPort` of movies
  (`allow_mix_ahead`) and of the video dumper (`set_recording`).
- `allow_mix_ahead(false)` before a state replaces guest memory, and back when all of it is loaded. A state is saved with
  the DSP before guest memory, because its thread may be a slice ahead and still write.
- `core-root-system` calls `DspPort::tick`. It gives it `Pacing::stable_frame_time_scale` and takes off how late it is, down to 0. The
  first tick comes 1,310,720 cycles after the DSP was made or a state was loaded. `svc-a-csnd` ticks with the same
  scale.

**Console files and keys** (`cal3ds-fs`)

- At start: `init_keys`, then `UniqueData::load` before any NCCH is opened, and again after console files were installed.
- There is no `generatorConstant` in the program: it comes from `keys.txt`, and without it only normal keys work.
- `create_dir_all` makes the last part of a path too. Two threads must not replace the same file at once.
- `am` loads `UniqueData` and passes it to `Ticket::is_personal` and `fix_up_title_key`, once, before it checks the signature.
- Archives are made by `save::factories`, `system_save::factory_with_artic` and `sdmc::available_factory`. `ext_save::create`
  and `delete` serve `fs`. `SelfNcch` and the NCCH archive share one `AtomicBool`: whether RomFS reads take the time of a
  game card, which is asked when a RomFS is opened.
- `patch::ips_ranges`: the loader compares them with the stretches of the bundled patches by `ncch::ranges_overlap`, after
  `patch_code`. It passes `CodePatchInfo.notices` on to `BundledMods::add_notice`.
- `NcchSources::factory` is for `fs-user-service`, `read_installed_romfs` for `apt`. Loaders use `Ncch::find_mods`,
  `exefs_section_with` and `ModSources::for_title`.
- `AppLoader::load` calls `Machine::run_process` itself.
- `svc-a-am-install` writes `title_paths::content_path`, and takes the `ignore` off
  `a_module_of_the_console_takes_the_place_of_ours`.
- Run-Ahead: `core-root-run-ahead` calls `speculation::set_active` around a speculative frame and asks `take_abort` after it.
  `fs-user-service` asks `is_active` on the emulation thread, before `run_async`. If it is, writing, resizing, creating,
  deleting, renaming and formatting only note an abort and never reach the host. `ClientPort::connect` notes one at the
  first session of a port. Mapping and unmapping memory does so by itself.
- `Fs`: Run-Ahead calls `set_run_ahead` when it starts and stops. A loader asks `media_of` for `ProgramInfo::media`, and the
  Artic loader calls `archives().set_artic` and `set_secure_values`. Bundled titles go in through
  `archives().ncch_sources()`. `rf-delta-jni-session` asks `fs::installed_on`.
- `am` takes a file of the guest with `Fs::session_file` and does not keep it: no state can be loaded while somebody holds
  one. `registered_gamecard` is for the title paths of `am`, `gamecard` (the card in the slot) for `apt` and `ns`.
- `fs-app-loaders` keeps `BundledMods` in `Machine::ext` across boots and calls `begin` with the code before it is enlarged for
  the `.bss`. `BootCode` is for applications only. `own_data_size` is the `code_size` of the data and the title's own `.bss`,
  rounded up to a page, and at most what is mapped (`ncch.cpp:254`).
- `svc-a-am-ipc`, on what `am_install` has: `authorize_decryption` before anything is written (the DLP client too);
  `set_done` and `close`, or `cancel`; `prepare_metadata` without the lock and `apply_metadata` with it; `verify_content` at the
  end of each content and `discard_content` if that fails; the writer's lock before that of the contexts. `game_card_info`
  for each title of a card, the `scan_*` functions of `TitleLists` for the others, and `stop` at shutdown. `TitleLists::lock` is
  not taken twice. `BundledCias::has_content` says whether a content is there. `install_cia_with` heeds
  `compress_cia_installs`. The structures `ContentInfo` and `TicketInfo` and the start of the module are still to be written.
- An open file in a state: its owner saves archive, path and mode, opens it again without creating it, then loads it.
- `SaveDataArchive` has public fields, which extra save data sets to other values. `errors::TOO_LARGE` goes to the game as
  it is. RomFS timing takes `DEBUG_ROMFS_NS_PER_BYTE`.
- Archives: names in a loader's `TarArchive` are unique and at most 99 bytes. A damaged archive opens as an empty list.
  Read a `ZstdReader` once past its end, which checks the sum. `decompress` does not take what `ZstdWriter` writes, and
  `fd://` paths cannot be written to.

**Settings** (`cal3ds-common`)

- `hacks::is_listed`, not `hack_mode`, for the keys of `am`, the texture copy delay of `gsp`, and the friend seed of `nwm`: the C++ passes `DISALLOW` as its default there.
- `log_settings` at boot, and `log_storage` beside it.
- A build that is not a release has no revision and no cache versions, so it keeps no such caches on disk. New files with
  shaders or a recompiler in them go into the lists of `cal3ds-common/build.rs`, and so does the layout of the page table if
  stored code has its offsets in it.
- The app: `reset_native_execution_once` before the settings are first read. `input_lines` gives the lines that `HostInput`
  takes, and `needs_restart` says whether a change waits for the next start.

**The app's side**

- `crates/ctr-android/src/emulated.rs` is the border. It calls `Frontend` directly, and `Frontend::call` takes the rest as JSON.
- `Frontend::set_app_settings` and `set_app_layout` are what the app says: they count more than the files, and the app's
  rectangles more than every layout setting. `config.ini` keeps the defaults of what the app has no setting for.
- `shaderPresets` lists the presets of the user's folder. `downloadShaderPresets` fetches a pack: only when the user asks for it, on
  a thread that may block, with progress and a way to stop.
- `cal3ds_audio::output::microphone_listens` says that a game samples the microphone. The app asks for `RECORD_AUDIO` then; the
  stream is opened again each second until it is allowed.
- The app gives paths of the system only. For `content://` paths somebody has to write the Java class with the functions of
  the C++ `NativeLibrary` and set `files::set_storage_provider(JavaStorage)`. The root of `UserDirs` is a host path.
- `AndroidHost::input` keeps a press until a read of the pad has seen it, and `layout::TouchState` a tap. It puts the
  values of the sensors over those of `HostInput`, for which the engine `motion_emu` is the pointer.
- `Host::camera_captures` says when a camera is on, and `Host::camera` names the format that the game wants
  (`OutputFormat`). - The GameCube adapter is opened with `UsbManager` and fed: `fed`, `feed`, and `disconnect` after 20 failures in a row.
- The manifest needs `RECORD_AUDIO`. `portrait` of `GpuPort::resize` is `IsPortraitMode` of the C++.
- `web`, `Room::create`, `leave` and `join` may block for seconds: not on the UI or emulation thread. Who subscribes to a
  `RoomMember` empties the queue. `is_connected` means in the room, not joining.
- `DriverStore::choose` picks the driver before `Backend` is made. `Surfaces` has the windows of both displays: the thread of
  the UI calls `change`, the session `for_open`, `attach` and `detach`. `detach` comes before the renderer goes away.
- `DebugHooks::poll` runs between frames. It reads system properties and has `Backend::dump_translated_code`.
- `bundled_mods::install` runs once at the start of the app, and its folder goes into the `OpenRequest`.
- `librashader.so` and the libraries of adrenotools have to be in the package: without the first a shader preset is logged and
  left out, without the others only the driver of the system can be used.
- Artic events: bit 32 says on or off. `Client::send` gives `None` also for a method that failed.

**Services** (`cal3ds-hle`)

- `cfg::PreferredRegions` of the loader is in `Machine::ext` before anything asks for the region, also if the list is empty.
  `Cfg::region` is `GetRegionValue(false)`, `Cfg::region_of_console` is `GetRegionValue(true)`. The settings screen makes a console
  id with `Config::generate_console_id`.
- The pad: `ir` and `apt` read the host with `Hid::read_host` (`ZL | ZR`, `HOME | POWER`), because the host forgets a short press
  once it was read. `Initialize` of `ir:rst` calls it once and drops the result. Run-Ahead calls `Hid::freeze` and
  `Ir::freeze`, and compares rounded sticks, not motion. `ArticController::data` has the exact numbers.
- Artic: `Hid::use_artic_client` with `use_artic_base_controller`, and `Cfg::use_artic_client`. The remote control of the PC sets
  `Hid::set_input_override`.
- `ptm:sysm` 0x0801 to 0x0804 work on `Mcu::led`.
- A command of `soc` that needs the network aborts a speculative frame, and its thread sleeps for ever in there: never keep
  such a frame. An `accept` or `poll` without end keeps `Kernel::async_pending` above 0, so look at that before a state is
  saved, and do not wait for it.
- `csnd` is part of each checkpoint of Run-Ahead.
- Library applets: `svc-a-apt-manager` takes the applet out of its place while it calls `receive` or `update`, looks at
  `is_running` only after `update`, and makes a new one if the old one does not run any more. `take_host_reply` gives `None`
  once it is empty. A host without dialogs answers with `applets::default_reply`. The game goes on while a dialog is open.
- At process exit `plgldr` frees `memory_block` in the region that it lies in, and reads `plugin_3gx::LAUNCH_STATUS_ADDRESS`.

- `sm::HostStateTransfer`: `before_restore(machine, slot)` and `after_restore`. The second closes the sessions that a rolled back
  frame had opened with a module the checkpoint does not hold: their numbers come again. A module that keeps something of
  a game without a session needs `RUN_AHEAD.always_active`, as `fs` does for open archives.
- `boss` reads all files of SpotPass, the C++ stops after 32.

**The session** (`cal3ds-core`)

- `Backend::write_state` needs `Backend::is_settled`: with work of the host in flight, a program would wait for ever after the
  load. `cal3ds-run` goes on frame by frame until then, and Run-Ahead has to look at it before each state.
- `core-root-run-ahead`: not while a room is connected, a movie is active or `AppletManager::has_active_applet()`. Call
  `Hid::sample` only, then `Hid::freeze` and `Ir::freeze`.
- `GdbStub::listen` and `RpcServer::listen` take the `PendingWork` of the limiter. `Backend` asks scripts once per frame and GDB before each slice, both also while it is paused.
- `applets-misc-gdbstub` owns the watch handler of a page table while it is on, so it reports unmapped accesses as `SIGSEGV`.
- `AppLoader::load` is also called for a state that needs a console of its own; the state replaces the process it makes.
  `dump_romfs` and `dump_update_romfs` are methods of `NcchLoader`.
- `Backend::load_shader_cache` loads what the disk has for the title. The session calls it after `open` and before a window is
  attached, and sends the event `shaders` with how far it is.
- `rf-delta-jni-session`: the hitch overlay is its own (`set_enabled`, `take_report`). `Am::register_bundle` takes tar bundles
  only, so loose files are installed by the app. A nickname in a room has 4 to 20 characters. `HostEvent::ShaderCacheCrash`
  asks whether to go on; the title has ended by then.
- The host calls `front_buffer::set_display_rates`, and gives `FrameReport` the floor `Backend::run_ahead_work_floor`.
- A `shader_preset` that does not load is logged, and the picture is shown without it.
- `cal3ds_core::system::regions(memory, mode)` are those of the model that runs. `GuestMemory::regions` is always all of a New 3DS.
- To have two runs the same: `init_clock` and `init_ticks_type` fixed, `deterministic_async_operations`, no
  `enable_realtime_audio`, no `async_shader_compilation`, and copies of one user folder, because a new one has no save and gets
  a MAC address at random. `disable_right_eye_render` learns while the game runs: the pictures stay the same, the image of the right eye in
  memory does not. `cal3ds-run` sets all of this but the folder: start both runs with copies of one.
- To compare Run-Ahead with a run without it: `cal3ds-run --set run_ahead_frames=1 --record FILE --every 1`, then the same with
  `--input FILE` and no Run-Ahead. A frame that is played ahead sees the buttons at another moment, so the second run needs what
  the first really saw. Frames are counted by the clock of the console, so one that was taken back counts once.
- The interpreter and the JIT count ticks differently, as in the C++, so the same frame number is not the same moment.
- A screenshot of Vulkan is composed when it is asked for, one of the software renderer is that of the last VBlank.

**Video, sound, files**

- The software renderer's picture is one row lower than Vulkan's, and has a wrong pixel at the top right of each screen, as in
  the C++. Text on a plate at the same depth loses pixels to rounding there, also as in the C++.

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
| 8 | svc-a-apt-ipc, svc-a-cam-y2r, svc-b-dlp, svc-d-plgldr, fs-artic, core-root-run-ahead, core-root-system-titles, applets-misc-gdbstub, applets-misc-rpc, applets-misc-dumping, rf-delta-bundled-mods, rf-delta-android-runtime, rf-delta-host-devices, vulkan-shader-preset, rf-delta-tests-video-policies (all done) | the app plays a title without a profile on a handheld; Run-Ahead on and off give the same hash |
| 9 | rf-delta-jni-session, rf-delta-external-mods, rf-delta-shader-presets, rf-delta-tests-core, rf-delta-device-regression, arm-nce-host, arm-nce-runner (all done) | regression script, then 10 minutes of real play per title with the sound in sync |

**The first boot** (wave 7, `cal3ds-run`, pictures looked at)

| title | interpreter + software, PC | interpreter + Vulkan, PC | JIT + software, arm64 under QEMU |
|---|---|---|---|
| a small 3DSX that draws two screens by itself | same as Vulkan but for the row below | right | right |
| Fire Emblem Fates (retail, decrypted) | to the making of a character | the same scenes | to the title screen |
| Radiant Historia (retail, decrypted) | to the first scenes of the story | the same scenes | to the choice of a mode |

Two runs gave the same pictures, for Fates on the PC as far as the choice of a difficulty (what comes after ran once; see point 71). A state that is loaded twice and played on for up to 120 frames gave the same memory
and pictures in each of the three. Not tried: a handheld, Vulkan together with the JIT, sound (nobody listened), titles that ask
for the shared font, encrypted titles. QEMU shows that instructions do the right thing, not memory ordering, the
maintenance of caches or speed.

**Run-Ahead** (wave 8, `cal3ds-run` on the PC with the interpreter, buttons pressed every 50 or 60 frames, the hash of each frame)

| title | renderer | frames | depth | pictures that differ from a run without |
|---|---|---|---|---|
| Radiant Historia | Vulkan | 1500 | 1 and 2 | none (513 different pictures) |
| Radiant Historia | software | 1000 | 1 | none |
| a small 3DSX with two buffers | both | 300 | 1, on Vulkan also 2 | none |
| Fire Emblem Fates | software | 1500 | 1 | 3 single frames |
| Fire Emblem Fates | Vulkan | 1500 | 1 | 8 to 12 single frames, each right after a button; the next one is the same again |

About 97 % of the frames that were played ahead at depth 1 were kept. (For the software row of Fates the test for a PC that is too
slow was switched off, or Run-Ahead stops after 40 frames there.) What differs has two causes, both in the C++ as well:

- Work was left out in a hidden frame and needed after all (`frame_liveness`, "Replay-skipped work was needed"): the bottom
  screen shows a picture of the top one for a frame. The rule trusts itself less after each time. Without the rule the software renderer
  gives the same 1500 pictures.
- With Vulkan also in scenes at 30 fps: a rollback brings back guest memory and registers, not what a frame that was
  taken back had drawn into images of the GPU. For the same reason memory gets its older content back when a surface from before the
  checkpoint was written back in such a frame. To mend it, surfaces would have to be copied at each checkpoint.

The three titles of the first boot still start, with both renderers. Not tried in wave 8: a handheld, sound, encrypted titles, Artic
with a console, cameras, drivers from packages, librashader itself.

The unit tests of all crates also run as programs for arm64 in Docker (QEMU). Ten fail there for reasons of the place: eight of
`mic`, which speak to `Host::microphone` while Android takes AAudio; one that reads the source folder; and
`a_request_breaks_off_the_wait_for_a_frame`, because a frame takes 60 ms under QEMU, so that nothing waits.

**The regression** (wave 9, `cal3ds-run` with the same buttons for both renderers, pictures looked at)

| title (retail, decrypted) | interpreter, software and Vulkan, PC, 7200 frames | interpreter + Vulkan, PC, 16000 frames | JIT + software, arm64 under QEMU, 1200 frames |
|---|---|---|---|
| Fire Emblem Fates: Birthright | to the name of a character, the same scenes | the first map, played | to the making of a character |
| Radiant Historia: Perfect Chronology | to the first scenes of the story, the same scenes | further in the story | to the first scene |
| Pokemon Omega Ruby | to the start, the same scenes | the player walks | to the professor |
| Pokemon Ultra Sun | to the name, the same scenes | the first house | to the professor |

- Refused as encrypted, since there are no keys on this PC: A Link Between Worlds, Tri Force Heroes, Olaf's Quest, another dump of
  Fates.
- A second run gave the same pictures at nine points up to frame 9000, for Fates only with a copy of the same user folder. A state that
  was loaded and played on for 120 frames gave the same memory and pictures in all four.
- Native execution ran for the first time together with its runner, on an emulated machine (QEMU with a Linux kernel of its own, arm64,
  one processor): `nce_selftest`, the test `a_real_runner`, and Radiant Historia for 900 frames, to the choice of a mode.
- `cal3ds-jitfuzz` found no difference in 6,500 programs: direct code against the IR, the interpreter against `JitCore`, and the IR against
  code translated ahead.
- Not tried: a handheld, Vulkan with the JIT, sound, encrypted titles. The scripts in `tools/device` have only seen a made-up device.

Of the unit tests three fail on arm64 under QEMU besides the eight of `mic`: the two named above, and `the_cache_reads_a_file_once`, since a
program linked statically has no `futimens`.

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
18. Shaders of our own are compiled when they are written. Generated GLSL goes through `naga`. What that lacks (combined
    samplers, texel buffers, input attachments, atomic operations on images, interlocks, functions that are defined after
    their use) is rewritten before or mended after, see `pipelines/glsl.rs`. It has no geometry shaders: those are always
    made by the SPIR-V generator.
19. The shader cache on disk and the save states have new formats with versions. Those of the C++ emulator do not load.
    In-game saves have the same files, but are in the folders of native play, see "User folder" in section 7.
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

**Found in wave 3**

36. Whether the console is a New 3DS is part of its `MemoryMode`, so `init_memory` has no second argument that could
    contradict it.
37. Speculation is in `cal3ds-common`: the kernel aborts it as well as the file system.
38. The software renderer puts screenshots and videos together itself. In the C++ that was the work of its window.
39. In a vertex shader made for Vulkan the outer loop gets its counter back after an inner one, and the shader JIT takes the
    frame of a loop off the stack when a jump leaves it. The C++ does neither.
40. The software renderer draws rows in order if they are wider than the target, so that overlapping ones come out the same
    each time.

**Found in wave 4**

41. The end of a frame is cut in two: `Machine::end_frame` has what the emulation does, `Renderer::end_frame` what the GPU
    does. In the C++ one function has both, with a switch for each.
42. The fast interpreter keeps the carry that the offset of a load or store takes with `rrx`. The C++ drops it if a later
    instruction of the block sets the flags anew.
43. An exclusive store succeeds whatever its size, if the address is reserved. The fast interpreter of the C++ wants the
    size of the load; the monitor of dynarmic does not look at it either.
44. A surface with several levels only stands in for what lies in one of them, `interval_of_rect` takes the height of the level,
    and a fill never stands in for ETC1A4. The C++ copies from beside the image in the first case, and claims the memory
    behind a small level in the second.
45. The cache can blit between two levels of one surface, and gives framebuffers back to the runtime, which knows when the
    GPU is through with them.
46. The archive NAND RO cannot be written to. In the C++ as it is built it can.

**Found in wave 5**

47. A module is loaded in place when Run-Ahead rolls back, so its devices stay where they are. The C++ makes new services
    and hands the devices over.
48. A vertex shader made from GLSL is compiled before it is handed out, and one that does not compile leaves the vertices to
    the CPU. Shaders with normals of a texture pack have keys of their own.
49. The disk cache keeps what comes before the damage in a damaged file.
50. Conditional instructions of the JIT's front end stay in their block and are jumped over, where dynarmic ends the block.
51. After a program of the DSP is loaded, the emulation waits for the slice in which it started, so that the game finds
    memory the same each time.

**Found in wave 6**

52. What a transfer that is handed over is still to read counts as read by the GPU, so that a write of the game there waits.
    In the C++ it goes through until the decoder has read the page once.
53. Whether a draw writes stencil is told by its own depth buffer. The C++ looks at the one of the draw before, and does not
    bring the stencil of a draw back to memory that follows one without a depth buffer.
54. Library applets do not hold the emulation up while the user types. `HostEvent::CloseDialog` takes a dialog away that the game
    has cancelled.
55. `fs` has one worker for everything slow, where the C++ starts a thread for each read, write and flush. If streaming
    suffers in a game, `Lane::Other` in `file_read` gives the way of the C++.
56. Without the console's files the serial number and friend code seed of `cfg` are errors. The C++ answers with success and
    zeros.

**Found in wave 7**

57. A session gets its room, movie, game card and runner in the `OpenRequest`. The C++ has them in globals.
58. Loaders get the settings, and the memory mode with `set_memory_mode`. What a chainload hands on is taken from `Apt` and
    `Plgldr`, not from the `Chainload`.
59. One recompiler serves all cores. `CpuCore::code_loaded` says of each area whether the process can write there; loads from
    the others become constants.
60. A stream buffer that gets no memory of the GPU falls back to that of the processor.
61. With `deterministic_async_operations` the software renderer does not decode on a thread, because the end of its work
    follows the host's time. The C++ does so all the same.
62. The licences of amiitool and SGSR are in `THIRD_PARTY_LICENSES.txt`.
63. A render target that the game shrinks is drawn at half the scale after two pictures in a row that were only shrunk
    (`DownscaledTargets`). The C++ does so after one. Fire Emblem Fates shrinks its scene for a blur, draws the blur and its
    menus over the scene, and shows that in full size: the C++ draws all that comes after the shrinking with half the
    pixels each way, so that at 1x letters lose their stems and at 4x the picture has the detail of 2x. The number of
    pictures is a parameter, and the comparison with the C++ runs with 1.

**Found in wave 8**

64. A state of the other model of the console loads, and the model can change at a reset: the backend makes memory and
    cores anew, as the C++ does.
65. Sessions that were opened in a frame that Run-Ahead takes back are closed, also with a service nobody used before it.
66. With `deterministic_async_operations` Run-Ahead does not shorten small reads of files, because the game would notice.
67. `Host::camera` gives pictures in the format of the game, so that YUV of a camera is not converted twice.
68. The plugin loader is that of `master` (#2833), with plugins of format 3 besides 2.
69. The size of the blocks of GPU memory goes by the memory of the device (`Budget::allocator_block`).
70. A dump of the shared font (`shared_font.bin`) goes before the built-in one. The C++ never gets to the dump.
71. The software renderer draws rows in order if a texture lies in the target. The C++ has several threads there, so that a game that
    blurs its own picture (Fates) gets another one each time.

**Found in wave 9**

72. `CpuCore::code_loaded` also says whether the process may run what lies there: native execution patches only that.
73. A session that starts without native execution cannot turn it on later: the descriptor of the memory is closed by then. The setting
    waits for the next start, as others do.
74. A fault of the guest in a frame that is played ahead is taken back with the frame, and reported only if the frame that counts has it
    too. The C++ reports it at once.
75. The camera and the microphone are opened anew only if their own settings changed, not after each change of any.
76. The certificate of `http:C` and its key come only from the title of the user's console, never from the program.

**Not ported** (131 rows in `port_map.tsv`, each with its reason)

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

`android/.../emulation/Route.kt` decides this. The route is fixed before boot and shown to the user: `GameActivity` gets it as
`way` and the game's file as `dump_path`.

In the process of a game, `crates/ctr-android/src/emulated.rs` holds the one game that the backend plays. The calls of
`NativeBridge` that a running game uses ask `emulated::playing()` first: with a game there they go to it, without one to the
native session. What only the backend needs is in `emulation/EmulatedGame.kt`, whose native side is
`crates/ctr-android/src/emulation.rs`.

- **Pace:** the backend's own thread. The app's game thread hands over input, waits 4 ms, and learns that the game ended.
- **Settings:** `EmulationSettings.kt` sends all of them at the start and after each change.
- **Screens:** `ctr_runtime::screens` places them for both ways. The 3D pictures for a headset or side by side are laid out by the
  backend, around what the app says is shown.
- **Folder:** `emulated::user_folder` says where the backend's user folder is, from the game's save folder.
- **Moments:** the app keeps them in `emulation/states` with its own names and pictures. The backend writes or reads its own
  slot file for a moment, and `HostEvent::StateDone` says when that is over.
- **Cheats:** the file of native play counts. It is copied at each start and after each change.
- **Log:** a process has one logger, which is `ctr-android`'s. It hands lines on to `cal3ds_common::logging::handed_on`
  from the first start of a backend game on.
- **Not handed over yet:** `NOT_HANDED_OVER` in `emulation.rs` has the list. The app does not offer these.

`NativeTitleSession::launch` returns an error when the library is missing. Only the developer switch `CALAMANSI_INTERPRET`
interprets a game without one.

### User folder

A game has one save, whichever way it is played. Nothing is copied or converted for that, and a save that was there before opens
as it is: the backend has the folders of native play for it. The app gives the backend `<data>/emulation` as its user folder.
`<data>` is the data folder of native play, the one of all games or that of a ROM hack, and native play has its saves in
`<data>/user`. `UserDirs` knows the name `emulation` and takes saves, SD card and NAND from the `user` **beside** it. In a user
folder with any other name (`cal3ds-run --user`, tests) `user` is **inside**. So the name must not change on one side alone.

| Folder or file | What | Native play |
|---|---|---|
| `<data>/user/savedata/<title id>/`, `<title id>.format` | Save data and its sizes | the same |
| `<data>/user/extdata/<id>/`, `<id>.format` | Extra save data and its sizes | the same |
| `<data>/user/extdata/<id>.boss/`, `<id>.icon` | SpotPass files and icon of extra save data | does not have them |
| `<data>/user/extdata/shared/<id>/`, `<id>.format` | Shared extra save data: play coins, Miis | the same |
| `<data>/user/nand/system-save/<id>/` | Save data of the system | the same, but no `config`, StreetPass or news in it |
| `<data>/user/sdmc/`, `<data>/user/nand/` | The rest of SD card and NAND, with the installed titles | the same, but installs nothing |
| `<data>/emulation/states/<title id>.<slot>.cst` | Save states | `<data>/states/<title id>/<slot>.state`; neither reads the other's |
| `<data>/emulation/load/`, `cheats/` | Mods, texture packs, cheats: links and copies that the app makes at each start | `<data>/mods/`, `<data>/cheats/` |
| `<data>/emulation/`, the rest | The backend's own: `config`, `sysdata`, `shaders`, `log`... | `<data>/sysdata` |

- Ids are 16 hex digits. Games give the high word of a shared id as they like: the folder is the first that is there of the id as
  given, with 0 and with 0x48000, or else the one as given. Both sides do so, and both have to.
- An installed title has its save in the same place as a card, by its title id. Removing or updating the title leaves the save.
- The console is the same one too, as games tie saves to it. `GetTransferableId` answers `cfg::CONSOLE_HASH` and a new
  configuration has `cfg::DEFAULT_CONSOLE_ID`. The player's name, birthday, language, country, sound and console number are settings
  of the app, which gives them with `changeSystemSave` before each start.
- A game that asks its save to be committed gets it on the storage (`fsync`), as natively.
- `cal3ds-hle/tests/native_saves.rs` opens in each what the other wrote. A change of a path or of the record of the sizes on one
  side fails there.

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

- **Fixes on the other branch:** the crash on Android 17 that `master` of azahar-rf fixes (`3e4c09de5`) is in its dialog about access
  to the local network, which has no counterpart here.
- **What ships:** keys and certificates do not. The patches for 60 and 120 fps of Super Mario 3D Land do not either, until it is known
  who made the patch below them.
- **Shared font:** the built-in one has no Korean, and only the Chinese characters that Japanese has. Titles of those regions
  need the console's own.
- **Certificates:** the C++ has three certificates of the console built in, which section 2 keeps out of this repository. Without
  them `am` can only check a signature after a CIA with a whole chain was installed, and with `esRoot` in the user's keys. If
  the owner finds another way, `svc-a-am-install` is done.
- **Native execution on a real processor:** run `nce_selftest`, then `a_real_runner` with `CAL3DS_NCE_RUNNER`, on a handheld whose
  processor runs 32-bit code. The emulated machine says nothing about memory ordering, caches or speed.
