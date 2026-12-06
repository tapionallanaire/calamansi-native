# Castlevania: Lords of Shadow - Mirror of Fate (`0004000000096600`)

## Status
Supported (3x Native Vulkan + Static AOT ARM32/VFPv2 -> AArch64 Build & Play).

## Tested on
- AYN Thor (Snapdragon 8 Gen 2 / Adreno 740, Android 13+, Dual OLED)

## Builds
- Build outputs (`recomp.a64`, `jump_table.bin`, `vk_pipeline_cache.bin`, `vk_pipelines.keys`, `manifest.json`) are generated on-device from the user's own `.cci` / `.3ds` dump.
- Default internal resolution: **3x** (`1200x720` top / `960x720` bottom) rendered directly on Vulkan 1.1 and presented straight to Android `ANativeWindow` swapchains with zero CPU readback.

## Open
- Active combat gameplay save testing and additional MercurySteam shaders will be refined as title coverage expands.
