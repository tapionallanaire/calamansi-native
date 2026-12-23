# Game Profiles

Each 3DS title known to Pomelo Native has a folder `profiles/games/<title_id>/` containing `game.tsv` (tab-separated `key<TAB>value` rows with `#` comments).

Everything game-specific belongs here. Shared runtime code (`crates/ctr-runtime/` and `engine/`) reads the resolved profile and baseline gates rather than hardcoding per-game branches or silently flipping defaults for untested games.

## Resolution Precedence

Every runtime switch registered in [docs/env_switches.tsv](../../docs/env_switches.tsv) is resolved in strict order (first match wins):

1. Explicit player choice or external environment override
2. Per-game `env<TAB>KEY=VALUE` row in `profiles/games/<title_id>/game.tsv`
3. Epoch gate row in `docs/env_switches.tsv` when `profile.baseline < gate.epoch` or `hold<TAB>KEY` is listed in `game.tsv` (applies `old_default` and logs `[gate]`)
4. Shared runtime default

## `game.tsv` Keys

| Key | Required | Repeatable | Meaning |
|---|---|---|---|
| `title_id` | yes | no | 16-hex-digit uppercase 3DS title ID (must match folder name) |
| `product_code` | yes | no | Nintendo product code (e.g. `CTR-P-ECRE`) |
| `name` | yes | no | Display name |
| `region` | yes | no | Release region (`USA`, `EUR`, `JPN`, etc.) |
| `status` | yes | no | Verification status (`Verified 30 FPS (10m)`, `Built`, `Supported`, etc.) |
| `baseline` | yes | no | Highest epoch in `docs/env_switches.tsv` verified on hardware for this title (`0` keeps all pre-epoch `old_default` values) |
| `hold` | no | yes | Keeps one specific gated switch at its `old_default` even when `baseline >= epoch` |
| `res_scale` | no | no | Tested default internal Vulkan scale (`1`-`4`, default `2`) |
| `anti_aliasing` | no | no | Tested default presentation AA (`0`=Off, `1`=FXAA, `2`=FXAA High, `3`=Sharp, `4`=Pixels). `6` and `7`, 3D models drawn with 2 and 4 samples a pixel, are the player's to pick |
| `swap_screens` | no | no | Tested default top/bottom swap (`0` or `1`) |
| `texture_packs` | no | no | Tested default custom HD texture pack toggle (`0` or `1`) |
| `new_3ds` | no | no | Console model: `1` New 3DS (the default), `0` Old 3DS for a title that misbehaves on the New one |
| `route` | no | no | `emulation` for a title that native play can't run although it has a profile. Without the row the game is played natively |
| `env` | no | yes | Per-game `KEY=VALUE` switch override (must be registered in `docs/env_switches.tsv`) |
| `overrides` | no | no | Space-separated native C override files under `titles/<title_id>/overrides/<build>/` (`titles/README.md`). The Pokemon games' `native60.c` and `start_skip.c` are written by `tools/pokemon_native60.py` |
| `search_tokens` | no | no | Space-separated tokens used to match ROM filenames on storage |
| `notes` | no | no | Short summary of profile characteristics and verification notes |

## Validation

A profile's `env ZAKURO_ENHANCE=...` names the enhancements a game starts with, from `engine/core/src/enhancements.txt`. The player's own choice in the app replaces the whole list. Names the installed build has no code for do nothing. `16:9` also shows the top screen 16:9, and of the frame rates (`60 FPS`, `Combat ...`) only the first named runs.

Run `python tools/check_profiles.py --gates` after editing `docs/env_switches.tsv` or any `game.tsv`.

## Games

| Game | Title ID | Product Code | Region | Baseline | Status |
|---|---|---|---|---|---|
| [Pokemon Omega Ruby](000400000011C400/game.tsv) | `000400000011C400` | `CTR-P-ECRE` | USA | 2 | Verified 30 FPS (10m) |
| [Pokemon Alpha Sapphire](000400000011C500/game.tsv) | `000400000011C500` | `CTR-P-ECLE` | USA | 2 | Verified 30 FPS (10m) |
| [Pokemon Ultra Sun](00040000001B5000/game.tsv) | `00040000001B5000` | `CTR-P-A2AA` | USA | 2 | Verified 60 Hz (10m) |
| [Mario Kart 7](0004000000030800/game.tsv) | `0004000000030800` | `CTR-P-AMKE` | USA | 0 | Built & Boot Verified (Override) |
| [Super Mario 3D Land](0004000000054000/game.tsv) | `0004000000054000` | `CTR-P-AREE` | USA | 0 | Built & Boot Verified |
| [The Legend of Zelda: A Link Between Worlds](00040000000EC300/game.tsv) | `00040000000EC300` | `CTR-P-BZLE` | USA | 0 | Built & Boot Verified |
| [New Super Mario Bros. 2](000400000007AE00/game.tsv) | `000400000007AE00` | `CTR-P-ABEE` | USA | 0 | Built & Boot Verified |
| [Kirby: Triple Deluxe](000400000010BF00/game.tsv) | `000400000010BF00` | `CTR-P-BALE` | USA | 0 | Built & Boot Verified |
| [Metroid: Samus Returns](00040000001BB200/game.tsv) | `00040000001BB200` | `CTR-P-A9AE` | USA | 0 | Built & Boot Verified |
| [Fire Emblem: Awakening](00040000000A0500/game.tsv) | `00040000000A0500` | `CTR-P-AFEE` | USA | 0 | Built & Boot Verified |
| [Fire Emblem: Awakening](000400000009F100/game.tsv) | `000400000009F100` | `CTR-P-AFEP` | EUR | 0 | Supported |
| [Fire Emblem Fates: Birthright](0004000000179400/game.tsv) | `0004000000179400` | `CTR-P-BFWE` | USA | 0 | Built & Boot Verified |
| [Fire Emblem Fates: Conquest](0004000000179600/game.tsv) | `0004000000179600` | `CTR-P-BFXE` | USA | 0 | Built & Boot Verified |
| [Fire Emblem Echoes: Shadows of Valentia](00040000001B4000/game.tsv) | `00040000001B4000` | `CTR-P-AJJE` | USA | 3 | Verified (Baseline 3) |
| [Castlevania: Lords of Shadow - Mirror of Fate](0004000000096600/game.tsv) | `0004000000096600` | `CTR-P-ACFE` | USA | 0 | Built & Boot Verified |
| [Dragon Quest VII: Fragments of the Forgotten Past](000400000018EF00/game.tsv) | `000400000018EF00` | `CTR-P-AD7E` | USA | 0 | Boots (Stalled) |
| [Dragon Quest VIII: Journey of the Cursed King](000400000018F100/game.tsv) | `000400000018F100` | `CTR-P-BQ8E` | USA | 0 | Built & Boot Verified |
| [Fantasy Life](0004000000113200/game.tsv) | `0004000000113200` | `CTR-P-AFLE` | USA | 0 | Built & Boot Verified |
| [Mario & Luigi: Dream Team](00040000000D5A00/game.tsv) | `00040000000D5A00` | `CTR-P-AYME` | USA | 0 | Supported |
| [Mario & Luigi: Paper Jam](0004000000132700/game.tsv) | `0004000000132700` | `CTR-P-AYNE` | USA | 0 | Supported |
| [Mario & Luigi: Superstar Saga + Bowser's Minions](00040000001B8F00/game.tsv) | `00040000001B8F00` | `CTR-P-BRME` | USA | 0 | Supported |
| [One Piece: Unlimited World Red](0004000000123D00/game.tsv) | `0004000000123D00` | `CTR-P-BUWE` | USA | 0 | Supported |
| [Paper Mario: Sticker Star](00040000000A5E00/game.tsv) | `00040000000A5E00` | `CTR-P-AG5E` | USA | 0 | Supported |
| [Radiant Historia: Perfect Chronology](00040000001CD900/game.tsv) | `00040000001CD900` | `CTR-P-BRJP` | EUR | 0 | Supported |
| [Shinobi](0004000000055B00/game.tsv) | `0004000000055B00` | `CTR-P-ASBE` | USA | 0 | Supported |
| [Tekken 3D: Prime Edition](0004000000080300/game.tsv) | `0004000000080300` | `CTR-P-ATKE` | USA | 0 | Supported |
| [Pokemon Ultra Moon](00040000001B5100/game.tsv) | `00040000001B5100` | `CTR-P-A2BA` | USA | 0 | Supported |
| [Pokemon X](0004000000055D00/game.tsv) | `0004000000055D00` | `CTR-P-EKJA` | USA | 0 | Supported |
| [Pokemon Y](0004000000055E00/game.tsv) | `0004000000055E00` | `CTR-P-EK2A` | USA | 0 | Supported |
| [Pokemon Sun](0004000000164800/game.tsv) | `0004000000164800` | `CTR-P-BNDA` | USA | 0 | Supported |
| [Pokemon Moon](0004000000175E00/game.tsv) | `0004000000175E00` | `CTR-P-BNEA` | USA | 0 | Supported |
| [Fire Emblem: Awakening (Europe)](000400000009F100/game.tsv) | `000400000009F100` | `CTR-P-AFEP` | EUR | 0 | Supported |
| [Fire Emblem Fates: Special Edition](0004000000179800/game.tsv) | `0004000000179800` | `CTR-P-BFZE` | USA | 0 | Supported |
| [Super Smash Bros. for Nintendo 3DS](00040000000EDF00/game.tsv) | `00040000000EDF00` | `CTR-P-AXCE` | USA | 0 | Supported |
| [Kirby: Planet Robobot](0004000000183600/game.tsv) | `0004000000183600` | `CTR-P-AT3A` | USA | 0 | Supported |
| [The Legend of Zelda: Ocarina of Time 3D](0004000000033500/game.tsv) | `0004000000033500` | `CTR-P-AQEE` | USA | 0 | Supported |
| [The Legend of Zelda: Majora's Mask 3D](0004000000125500/game.tsv) | `0004000000125500` | `CTR-P-AJRE` | USA | 0 | Supported |
| [Luigi's Mansion](00040000001D1900/game.tsv) | `00040000001D1900` | `CTR-P-BGNE` | USA | 0 | Supported |
| [Pokemon X Legacy](000400000E4C3100/game.tsv) | `000400000E4C3100` | `CTR-P-EKJA` | USA | 0 | Supported |
| [Pokemon Y Legacy](000400000E4C3200/game.tsv) | `000400000E4C3200` | `CTR-P-EK2A` | USA | 0 | Supported |
| [Kid Icarus: Uprising](0004000000030100/game.tsv) | `0004000000030100` | `CTR-P-AKDE` | USA | 0 | Supported |
| [Monster Hunter Stories](00040000001BC500/game.tsv) | `00040000001BC500` | `CTR-P-AAHE` | USA | 0 | Supported |
