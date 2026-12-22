# Calamansi Native

Nintendo 3DS games statically recompiled ahead-of-time and running natively on Android arm64 dual-screen handhelds (AYN Thor).

Pick your own decrypted `.cci` / `.3ds` game dump, tap **Build**, and **Play** directly at 2x (up to 4x) native Vulkan 1.3 with dual-screen swapchain presentation, zero shader stutter, and AAudio WSOLA synchronized audio.

## Architecture

- **Static AOT Recompilation (`recompiler/`):** Powered by 3dsrecomp v8 (`locals`, page-table span `hoist`, inline `GetSystemTick` / lent mutexes, native division overrides, full CRO module discovery and relocation, and per-title hand-written C overrides such as Pokemon Omega Ruby's LZ10/LZ11 decompressor and Mario Kart 7's `memcpy`). Compiles directly on-device via bundled freestanding Android LLVM 18.1.8 (`clang` + `ld.lld` invoked via `/system/bin/linker64`).
- **Zero-Stutter Vulkan 1.3 PICA200 GPU (`engine/gpu/`):** Powered by Zakuro v0.2.33's hardware Vulkan 1.3 renderer (`VK_KHR_dynamic_rendering`, `VK_EXT_extended_dynamic_state3`, `pipeline_creation_cache_control`, precompiled SPIR-V uber-fragment + compute passes, background `naga` vertex shader compiler) combined with GARC/mini/LZ11/BCH `DVLB` vertex shader extraction and startup pre-warming into a persistent per-title `vk_pipeline_cache.bin`.
- **Dual-Screen Direct Swapchain:** Renders both 3DS screens directly GPU-to-swapchain across primary (`FIFO` VSync-paced at exact `59.8312 Hz` 3DS VBlank cadence) and secondary `Presentation` (`MAILBOX`/`IMMEDIATE` non-blocking) displays with zero CPU readback, plus optional custom Turnip/Adreno Vulkan ICD loading.
- **Synchronized Audio (`crates/ctr-runtime/src/audio.rs`):** Android AAudio at native device sample rate with linear 32728 Hz resampling, 90 ms startup pre-fill, and WSOLA adaptive pacing (bit-exact 1:1 passthrough inside the target deadzone, live sync/underrun telemetry).
- **Handheld-First Launcher, Companion Bottom Screen & In-Game Side Panel (`android/`):** Calamansi Grove dark UI with drifting vector citrus background, pure-Kotlin 3DS SMDH icon extraction (`SmdhIconExtractor`), 4-column responsive square cover `TileGrid`, `L1`/`R1` filter chips, live `SPAN` build banner with Cancel & OLED **Screens Off** blackout, Per-Game Detail Sheet, a dedicated non-focusable **Bottom Companion Screen** on secondary OLED displays (`LauncherBottomPresentation` + system brightness sync + `onStop`/`onStart` hide/show + quick resolution/swap/play/build controls), and an in-game bottom quick-bar plus translucent 4-tab slide-in `SidePanel` (`Performance | Display | Controls | General`) with full gamepad navigation.
- **Calamansi-Compatible Save Sync (`android/app/src/main/java/org/calamansi/native3ds/sync/`):** Embedded Syncthing (`libsyncthing.so` v2.1.7.0 on dedicated non-colliding ports `18388`/`22104`) syncing into the shared `calamansi-saves` folder (`3ds/<hi>/<lo>/00000001` mapped 1-to-1 with Zakuro's `data/savedata/<HI><LO>`) with `.stignore` scoped strictly to `!/3ds`, three-way SQLite merge, conflict resolution dialogs, before-launch pull, expedited `JobScheduler` after-exit upload, and 15-minute periodic sync.
- **Known HD Texture Pack Loader (`android/app/src/main/java/org/calamansi/native3ds/textures/`):** Curated catalog of known 3DS HD texture packs keyed by Title ID (Pokémon ORAS/USUM/XY, Zelda ALBW/OoT3D/MM3D, SM3DL, Paper Jam, Fire Emblem Awakening/Fates/Echoes, DQ VIII, Radiant Historia, Metroid Samus Returns) plus live GameBanana apiv11 lookup and local `.zip`/`.7z` import, with zip-slip sanitization, multi-part extraction, and instant enable/disable directly into Zakuro's Vulkan PNG texture loader (`data/mods/<TID>/textures/`).

## Supported Titles (30 Profiles)

- **Pokemon Series (8):** Omega Ruby (`000400000011C400`), Alpha Sapphire (`000400000011C500`), Ultra Sun (`00040000001B5000`), Ultra Moon (`00040000001B5100`), X (`0004000000055D00`), Y (`0004000000055E00`), Sun (`0004000000164800`), Moon (`0004000000175E00`)
- **Action / Platformers / Racing:** Mario Kart 7 (`0004000000030800`), Super Mario 3D Land (`0004000000054000`), The Legend of Zelda: A Link Between Worlds (`00040000000EC300`), New Super Mario Bros. 2 (`000400000007AE00`), Kirby: Triple Deluxe (`000400000010BF00`), Metroid: Samus Returns (`00040000001BB200`), Castlevania: Lords of Shadow - Mirror of Fate (`0004000000096600`), One Piece: Unlimited World Red (`0004000000123D00`), Shinobi (`0004000000055B00`), Tekken 3D: Prime Edition (`0004000000080300`)
- **RPG & Strategy:** Fire Emblem: Awakening (`00040000000A0500`), Fire Emblem Fates: Birthright (`0004000000179400`), Fire Emblem Fates: Conquest (`0004000000179600`), Fire Emblem Echoes: Shadows of Valentia (`00040000001B4000`), Dragon Quest VII (`000400000018EF00`), Dragon Quest VIII (`000400000018F100`), Fantasy Life (`0004000000113200`), Mario & Luigi: Dream Team (`00040000000D5A00`), Mario & Luigi: Paper Jam (`0004000000132700`), Mario & Luigi: Superstar Saga + Bowser's Minions (`00040000001B8F00`), Paper Mario: Sticker Star (`00040000000A5E00`), Radiant Historia: Perfect Chronology (`00040000001CD900`)

## Credits

Built on components from [Zakuro](https://github.com/fearkov/zakuro) (fearkov), [3dsrecomp](https://github.com/fearkov/3dsrecomp) (fearkov), [Pocket Native](https://github.com/whovian64/pocket-native) (whovian64) and 3comp (fearkov, Sekyleky), a Rust port of the [Azahar](https://github.com/rfandango/azahar-rf) 3DS emulator, LLVM 18.1.8 and Syncthing / Syncthing-Fork v2.1.7.0. No copyrighted game data, keys, or proprietary logos are included.

## License

Calamansi Native is licensed under the GNU General Public License, version 3 or later (GPL-3.0-or-later); see `LICENSE`. The licenses and copyright notices of third-party code are in `THIRD_PARTY_LICENSES.txt`.
