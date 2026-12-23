# The Rust backend on a device

`tools/backend_device.py` checks that the backend leaves out the work it should in each game, and finds out why a game
runs slowly on a device. It takes the place of `tools/device`, `tools/android-profiling` and the census scripts of
[azahar-rf](https://github.com/rfandango/azahar-rf), from which much of this text comes as well.

It runs with Python 3.10 on Windows, Linux and macOS and needs `adb`, and an NDK for `sample`. The device needs USB or
wireless debugging, not root. It is always named: `ANDROID_SERIAL` or `--serial`. Without one nothing runs, because adb
would take any device that is connected. Exit status 2 means that nothing was run.

| command | does |
|---|---|
| `rules [NAME...]` | plays the games of `rule_coverage.txt` and compares what the work rules left out |
| `tests BINARY [ARGS]` | runs a test program built for arm64 from the shell of the device. Touches no app |
| `install` | builds the profiling build and installs it over the app, whose data stays |
| `trace` | system trace (Perfetto) with the markers of the backend, and a summary as text |
| `sample` | where the CPU time goes (simpleperf) |
| `gpu start\|stop\|list\|config` | hardware counters of the GPU |
| `summary TRACE` | the summary of a trace that was recorded before. Needs no device |
| `census heuristics\|thresholds\|switches` | lists them from the sources. Needs no device |

Results go to `target/device/<kind>-<time>/`, or where `-o` says. The tools are tested with
`python -m unittest device.test_device`, run in `tools`.

## The table of games

`rule_coverage.txt` has the least share of a frame's draws that the rules of `work_rules.rs` have to leave out in each of
23 scenes. This is what the backend has to reach, game by game.

    ANDROID_SERIAL=... ROM_DIR=/storage/XXXX-XXXX/Roms/n3ds python tools/backend_device.py rules kiu mgs mh4u

For each game, about 80 seconds: start it with the app's `play` intent, wait, load the state, press the buttons, run
for 25 seconds, take a screenshot, end the app and read its log. **Look at the screenshots.** The share only counts in the scene that the
table names. The run stops when a game ends by itself.

- It needs the profiling build. Only that one logs `Work rules, a frame: ...` and loads states by request.
- "Disable Right Eye Rendering" has to be on, which is the default.
- The title has to run in the backend. One that is played natively logs no such line, and the check says so.
  `--extra NAME=VALUE` adds to the intent what it takes to choose the backend.
- The run ends the app between games, so it refuses to start while a game is open. In some scenes it presses A on the
  title screen and goes on with the save that is there. Back up saves that matter.
- A touch during a run is noted beside the verdict. With `--stop-on-touch` the run gives the device up instead, and ends
  with 2.
- The log is `files/log/azahar_log.txt` in the app's folder on the shared storage, or `--log`. If this run did not write it, what
  Android's log has of the process is taken.

**Save states** of the C++ emulator do not load. Eight lines want one. Make it once for each game: play to the scene that
the line describes, then, with 2 instead of 1 for `lmdm`:

    adb shell "setprop debug.azahar.save_state 1; sleep 1; setprop debug.azahar.save_state 0"

## The profiling build

`install` runs `tools/build_android.py` with the feature `profiling` of `cal3ds-common`, frame pointers (a few percent at
the most) and symbols, in a target folder of its own: `target/android-profile`. The code is optimized as in a release. The
app is debuggable, which lets simpleperf, Perfetto and Android GPU Inspector at it on devices without root.
`target/android-profile` keeps the library with the symbols, so keep that folder for as long as the APK is installed.

The first run of a game compiles shaders. Do one to warm up before measuring.

## Workflow

1. **Reproduce.** Start the game and go to the slow scene. Keep the device in the same state between runs: the same
   performance mode and fan, not charging, about as warm. `device-info.txt` beside each result has clocks, governor, heat
   and battery.
2. **System trace:** `trace -d 10`. This shows what holds the game up, see below. Open `trace.perfetto-trace` at
   <https://ui.perfetto.dev>. With the package `perfetto` (`pip install perfetto`) there is a summary as well.
3. **The CPU is the limit:** `sample -d 15`. `report.html` has flame graphs per thread, `symbols.txt` the hottest functions
   per thread, `emu-thread.txt` the call graph of the emulation thread.
4. **The GPU is the limit:** `trace --gpu` adds counters and render stages, see "GPU".

## Reading a system trace

| Thread | Does |
|---|---|
| `NativeEmulation` or `CalamansiNative` | Everything of the console: the JIT, kernel and services, and recording of Vulkan work. The second is what Android shows of the app's `CalamansiNativeLoop` |
| `GpuDecoder` | PICA command lists, where they are decoded beside the emulation |
| `VulkanWorker` | Turns recorded work into Vulkan commands and submits them (the driver's cost) |
| `VulkanPresent` | Copies finished frames to the swapchain and presents them |
| `Shader workers`, `Pipeline workers` | Compile shaders and build pipelines |

A game that does not keep up shows one of these on the emulation thread:

- **Bound by the CPU:** *running* nearly all the time, `EmuFrame` longer than 16.7 ms, `FrameLimiter` near zero. Go on with
  `sample`. See which cores it runs on, too: time on the little ones, or low clocks on the big ones, is a problem of the
  scheduler or the governor and not of the emulator.
- **Waiting for the GPU:** long `Vulkan::WaitGpu`, `LimitFramesAheadOfGpu`, `Vulkan::WaitPresentFrame` or
  `Vulkan::Finish`. `Surface::Download` forces such waits. Look at the clock and the counters of the GPU.
- **Compiling:** peaks with `Vulkan::GenerateVS`, `Vulkan::WaitPipeline`, `Vulkan::WaitShader` or `ShaderJit::Compile`, and
  `azahar.shader_compiles` or `azahar.pipeline_builds` above zero in those frames.
- **Short of CPU time:** much *runnable* time. Other threads or programs hold the cores it wants.

### Markers

At the default level (`debug.azahar.trace` not set, or 1). Cheap enough to leave on while measuring:

| Marker | Meaning |
|---|---|
| `EmuFrame` | Emulation work for one VBlank (1/59.83 s), without the frame limiter and waits for the GPU to catch up. On a track of its own |
| `VBlank::SwapBuffers` | Work of a VBlank for the display, with the two below |
| `FrameLimiter` | Sleeping to hold 100 % speed: what is left over |
| `LimitFramesAheadOfGpu` | Waiting until the GPU is at most one frame of the game behind |
| `GPU::CommandList` | A PICA command list with all its draws |
| `GPU::DisplayTransfer`, `GPU::TextureCopy`, `GPU::MemoryFill` | The transfer engine of the PICA |
| `Surface::Upload` | Decoding a texture of the game and uploading it |
| `Surface::Download` | Reading a surface back into the game's memory, which mostly waits for the GPU |
| `Vulkan::WaitGpu` | A thread waits for the GPU to finish earlier work |
| `Vulkan::Finish` | Submit, then wait for the GPU |
| `Vulkan::WaitWorker` | Waiting for `VulkanWorker` to empty its queue |
| `Vulkan::ExecuteChunk`, `vkQueueSubmit` | `VulkanWorker` records and submits |
| `Vulkan::WaitPresentFrame` | The emulation waits for a free frame to present |
| `Vulkan::CopyToSwapchain`, `vkAcquireNextImageKHR`, `vkQueuePresentKHR` | Presentation |
| `Vulkan::GenerateVS` | Translating a new vertex shader of the PICA |
| `Vulkan::CompileVS`, `Vulkan::CompileFS`, `Vulkan::CompileShader` | Compiling a shader for the host |
| `Vulkan::BuildPipeline`, `Vulkan::BuildPipeline (cache probe)` | Building a pipeline, or asking the driver's cache for it |
| `Vulkan::WaitPipeline`, `Vulkan::WaitShader` | Waiting for a compilation |
| `ShaderJit::Compile` | Compiling a PICA shader for vertices on the CPU |

Counters start anew at every VBlank, on tracks called `azahar.*`:

| Counter | Meaning |
|---|---|
| `draws_hw`, `draws_sw` | Draws with their vertices shaded on the GPU, and on the CPU. The CPU does it for geometry shaders or without hardware shaders, and it is expensive |
| `vertices_sw` | Vertices shaded on the CPU |
| `command_lists` | PICA command lists |
| `shader_compiles`, `shader_jit_compiles`, `pipeline_builds` | Compilation |
| `surface_uploads`, `surface_downloads`, `surface_copies` | Transfers of the surface cache |
| `submits`, `gpu_waits` | Submissions, and times a thread waited for the GPU |
| `game_frame` | One more with each frame of the game: its slope is the frame rate |
| `frame_interval_us`, `frame_vblanks`, `hitch_ms` | What the hitch tracker saw, see below |

The detail level (`trace -l 2`, then start the app again) adds these, every SVC by its name, and every call of a service as
`<service>::<function>`. That is thousands of markers a frame, which changes the timing. Use it to see what happens in a
frame, not to measure, and set it back with `trace -l 1`.

| Marker | Meaning |
|---|---|
| `ARM::Run` | A time slice of the JIT |
| `PICA::DrawArrays`, `PICA::SoftwareVertexShading` | A draw |
| `Surface::Copy` | A copy between surfaces |

## CPU profiles

`sample` takes samples of the time on a CPU, in user space and in the kernel, for every thread of the app.

simpleperf turns profiling from the shell on by itself (`security.perf_harden=0`, until the device starts again). The first
recording after a start can fail while that takes effect. Try again.

- Recompiled code of the game and of PICA shaders has no symbols and shows as memory without a name (`[anon:...]`). Much of
  that on the emulation thread is the game's own code.
- Time in the kernel on the emulation thread or `VulkanWorker`, such as in `kgsl_ioctl`, is work of the driver.
- `-c dwarf` finds the way through code without frame pointers (system libraries, the driver) and costs far more.
  `-c none` gives flat profiles.

## GPU

Begin with what works everywhere: in the system trace, the clock of the GPU beside `Vulkan::WaitGpu` and
`Vulkan::WaitPresentFrame`. A GPU at its highest clock while the CPU waits for it is the limit. One at a low clock while the CPU
waits points at latency: readbacks, `Finish`, or too little work under way for the governor to raise the clock.

- **Counters and render stages:** `trace --gpu` uses the producer of Android GPU Inspector (AGI). Install that once with its
  desktop app. The counters differ from GPU to GPU: `gpu list` shows them, `CAL3DS_GPU_COUNTERS=id,id,...` picks. On Adreno
  the game has to be started after the producer for its render stages to arrive. In the C++ emulator they stopped once a save
  state was loaded. If they do here, use the counters and a timed frame dump for such a scene.
- **What a frame costs:** divide the rates by the frame rate of the game. Memory read and written per frame, beside the shares
  of time stalled on memory, stalled on textures and with the shaders at work, tell a frame that is short of arithmetic
  from one that is short of bandwidth. At high scales it is often bandwidth: every pass over the screen reads and writes the
  whole target.
- AGI, Snapdragon Profiler, Arm Performance Studio and RenderDoc work with the profiling build, since it is debuggable.

## What a frame does

A frame dump lists what the emulated GPU is asked to do and what the renderer makes of it. Any new value takes one:

    adb shell setprop debug.azahar.dump_frame $(date +%s)          # what is done
    adb shell setprop debug.azahar.dump_frame gpu$(date +%s)       # with the GPU's time for each render pass
    adb shell setprop debug.azahar.dump_frame gpud$(date +%s)      # and for each draw
    adb pull /sdcard/Android/data/org.calamansi.native3ds/files/frame-dump-<value>.txt

With times the renderer waits for the GPU after each pass or draw, and each wait adds a little of its own, which the lines of work that
does nothing show. The times of passes add up to about the real frame. Those of draws do not: compare draws that are
near each other. `cal3ds-pica/src/frame_state.rs` has the rest.

- `cache DOWNLOAD` lines: the emulation waited for the GPU there. The lines before say which operation wanted the data.
- `vk renderpass begin` lines: on GPUs with tiles each costs a load and a store of its targets. A frame should have about as
  many as the game has targets, not as many as it changes state.
- `vk tex0 is the colour target` lines: the draw reads what it draws to, which may take a copy (`vk full-surface copy`).
- How often the scene is drawn per VBlank, and at which sizes.
- `nobody sees its result`: work that a rule left out. It is listed all the same.

The log has more about work left out: `Leaving out work nobody sees` when it begins, and `Work that was left out turned out
to be needed` when a guess was wrong, after which everything is drawn for a while. `rules` counts the latter.

## Hitches

A game can run at full speed and still stutter. `cal3ds_common::hitch_tracker` follows how long each frame of the game
took and, where the display says so, how long it stayed on screen. In a profiling build it always runs, and logs a
`Hitch summary` every five seconds and each hitch with its cause:

    adb logcat | grep Hitch

- `held` is the share of frames shown for so many refreshes. A steady game has one value near 100 %.
- `dropped` counts images the display never showed, `new` those that were the first of a frame of the game.
- `pacing` says how far ahead of its refresh an image is handed over (`lead`), how many came late, and how many were in time and
  still shown late (`missed`).
- `emu` has the length of a VBlank period, how much that varies, and where the time went.
- The line about audio says how much sound waited each time the device asked for some, at which speed it was played, and
  the gaps: times the device got silence.

The switch `LogPresents` (8192) writes a line for each image. To look at the sound itself, a new value of
`debug.azahar.record_audio` records twelve seconds of it as raw 16-bit stereo at 32728 Hz:

    adb shell setprop debug.azahar.record_audio $(date +%s)
    adb pull /sdcard/Android/data/org.calamansi.native3ds/files/audio-<value>.raw

A stretch of the same sample is a gap that is heard as a crack. A stretch of zeros is one that was faded out and in.

## Switches

`debug.azahar.experiment`, and `experiment2` to `experiment6`, each hold a sum of values of `cal3ds_common::logging::Experiment`.
They are read twice a second, so two ways can be compared in one build and one scene:

    adb shell setprop debug.azahar.experiment 4      # leaves out every draw with lighting
    adb shell setprop debug.azahar.experiment 0      # as usual

`census switches` lists them with their values, and says which of them no code asks for. Some bring an old path back, some leave work out to
measure what it costs and draw a wrong picture on purpose, and `DumpShaders` (16) writes every shader that is made from
then on. `cal3ds-android/src/runtime/hooks.rs` has the other properties of a profiling build.

For numbers to trust:

- Switches that change shaders make the renderer build pipelines anew, for a minute or more in a 3D scene. Wait, and see
  that the trace has no `Vulkan::BuildPipeline` or `Vulkan::Compile*`.
- Compare per frame of the game, not per second or VBlank: divide by the slope of `game_frame`. Otherwise a change that makes the
  game faster looks like more work.

## The census

`census heuristics` lists what the backend guesses by: the 23 heuristics of the list of azahar-rf and the policies that list
lacked, with their constants and tests. It ends with 1 if one is missing: a policy of the C++ in `port_map.tsv`, a new work rule, or a
new file that is called a policy. Add it to `census.py`. `census thresholds --missing-only` shows the constants that have
no comment of their own.
