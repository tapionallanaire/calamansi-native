# Calamansi Native

Nintendo 3DS games statically recompiled and running natively on Android arm64 dual-screen handhelds (AYN Thor).

Pick your own `.cci` / `.3ds` game dump, tap **Build**, and **Play** directly at 3x native Vulkan with zero shader or JIT stutter.

## Architecture
- **Not an emulator:** During **Build**, `ctr-recomp` statically translates the title's ARMv6K + VFPv2 `.text` binary into native AArch64 machine code (`recomp.a64` + O(1) `jump_table.bin`) and pre-warms the title's persistent Vulkan 1.1 `VkPipelineCache` + `vk_pipelines.keys`.
- **Direct 3x Native Vulkan (`vk3x`):** Renders 3D geometry natively at 3x (`720x1200` -> `1200x720` top, `720x960` -> `960x720` bottom) and presents straight to Android `ANativeWindow` Vulkan swapchains with zero CPU readback.
- **Title-by-title profiles (`games/<title_id>/`):** Each supported game has a verified profile with optimal resolution, render timing, and pre-recorded pipeline keys.

## Supported Titles

| Game | Title ID | Region | Default Scale | Status |
|---|---|---|---|---|
| Castlevania: Lords of Shadow - Mirror of Fate | `0004000000096600` | USA | 3x (`1200x720`) | Supported |
