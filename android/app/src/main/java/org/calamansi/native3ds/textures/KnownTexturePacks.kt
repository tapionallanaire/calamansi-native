package org.calamansi.native3ds.textures

import org.calamansi.native3ds.content.GameKey

/**
 * Curated catalog of known 3DS HD / custom texture packs (Citra / Azahar / Zakuro PNG format),
 * keyed by 16-hex 3DS Title ID, plus verified GameBanana game IDs for live search fallback.
 *
 * Every pack is fetched directly from its original host (GitHub Releases, GameBanana, archive.org,
 * or author page) with author attribution and zero rehosting.
 */
object KnownTexturePacks {

    enum class SourceKind {
        /** Direct HTTPS .zip or .7z download (supports multi-part archives merged into one folder). */
        DIRECT_ARCHIVE,

        /** GameBanana mod ID resolved live via apiv11 ProfilePage (selects clean .zip/.7z or alternate links). */
        GAMEBANANA_MOD,

        /** External author page / Google Drive / MediaFire (opens in browser; user can import downloaded zip/7z). */
        BROWSER_LINK,
    }

    data class PackEntry(
        val id: String,
        val titleIds: Set<String>,
        val name: String,
        val author: String,
        val version: String,
        val sizeLabel: String,
        val approxBytes: Long,
        val source: SourceKind,
        val urls: List<String> = emptyList(),
        val gbModId: Long? = null,
        val pageUrl: String = "",
        val notes: String = "",
    )

    // Verified GameBanana Game IDs per 3DS Title ID (for instant live GameBanana search fallback)
    private val GAMEBANANA_GAME_IDS: Map<String, Long> = mapOf(
        "000400000011C400" to 5877L, // Pokemon Omega Ruby
        "000400000011C500" to 5877L, // Pokemon Alpha Sapphire
        "00040000001B5000" to 6192L, // Pokemon Ultra Sun
        "00040000001B5100" to 6192L, // Pokemon Ultra Moon
        "0004000000055D00" to 7496L, // Pokemon X
        "0004000000055E00" to 7496L, // Pokemon Y
        "0004000000164800" to 5897L, // Pokemon Sun
        "0004000000175E00" to 5897L, // Pokemon Moon
        "0004000000030800" to 5955L, // Mario Kart 7
        "0004000000054000" to 7644L, // Super Mario 3D Land
        "00040000000EC300" to 8177L, // Zelda: A Link Between Worlds
        "0004000000033500" to 7534L, // Zelda: Ocarina of Time 3D (US)
        "0004000000033600" to 7534L, // Zelda: Ocarina of Time 3D (EU)
        "0004000000125500" to 7533L, // Zelda: Majora's Mask 3D (US)
        "0004000000125600" to 7533L, // Zelda: Majora's Mask 3D (EU)
        "00040000000A0500" to 7800L, // Fire Emblem: Awakening
        "000400000009F100" to 7800L, // Fire Emblem: Awakening (EU)
        "0004000000179800" to 6285L, // Fire Emblem Fates: Special Edition
        "000400000E4C3100" to 7496L, // Pokemon X Legacy
        "000400000E4C3200" to 7496L, // Pokemon Y Legacy
        "0004000000179400" to 6285L, // Fire Emblem Fates: Birthright
        "0004000000179600" to 6285L, // Fire Emblem Fates: Conquest
        "00040000001B4000" to 8191L, // Fire Emblem Echoes: Shadows of Valentia
        "000400000007AE00" to 7101L, // New Super Mario Bros. 2
        "00040000000A5E00" to 6571L, // Paper Mario: Sticker Star
        "000400000010BF00" to 7079L, // Kirby: Triple Deluxe
        "0004000000113200" to 22668L, // Fantasy Life
        "0004000000132700" to 6572L, // Mario & Luigi: Paper Jam
        "000400000018EF00" to 23925L, // Dragon Quest VII: Fragments of the Forgotten Past
        "000400000018F100" to 18820L, // Dragon Quest VIII (3DS)
        "00040000001BB200" to 17976L, // Metroid: Samus Returns
        "00040000001CD900" to 16124L, // Radiant Historia: Perfect Chronology
    )

    val CATALOG: List<PackEntry> = listOf(
        // ---- Pokemon Omega Ruby & Alpha Sapphire ----
        PackEntry(
            id = "oras-faithful-types",
            titleIds = setOf("000400000011C400", "000400000011C500"),
            name = "Faithful HD Pokémon Types",
            author = "MetalTxus",
            version = "CC BY-NC 4.0",
            sizeLabel = "~0.2 MB",
            approxBytes = 250_000L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 635123L,
            pageUrl = "https://gamebanana.com/mods/635123",
            notes = "Crisp redrawn HD battle/summary type icons (lightweight, fast install).",
        ),
        PackEntry(
            id = "oras-ghibli-style",
            titleIds = setOf("000400000011C400", "000400000011C500"),
            name = "ORAS Ghibli Style Texture Pack",
            author = "DinoPandaa30",
            version = "v0.0.3",
            sizeLabel = "68 MB",
            approxBytes = 71_000_000L,
            source = SourceKind.DIRECT_ARCHIVE,
            urls = listOf("https://github.com/DinoPandaa30/Pokemon-Alpha-Sapphire-Ghibli-Style/releases/download/v0.0.3/Poke.Texture.zip"),
            pageUrl = "https://github.com/DinoPandaa30/Pokemon-Alpha-Sapphire-Ghibli-Style",
            notes = "Stylized Ghibli-inspired overworld and UI textures (direct GitHub .zip).",
        ),
        PackEntry(
            id = "oras-hd-poketex",
            titleIds = setOf("000400000011C400", "000400000011C500"),
            name = "Pokémon ORAS Full HD Texture Pack",
            author = "Donel (archived via PokeTex-3DS)",
            version = "2023-09-20",
            sizeLabel = "2.94 GB (2 parts)",
            approxBytes = 3_080_000_000L,
            source = SourceKind.DIRECT_ARCHIVE,
            urls = listOf(
                "https://github.com/Gray-Rice/PokeTex-3DS/releases/download/ORAS/Part-1.7z",
                "https://github.com/Gray-Rice/PokeTex-3DS/releases/download/ORAS/Part-2.7z",
            ),
            pageUrl = "https://github.com/Gray-Rice/PokeTex-3DS/releases",
            notes = "Full Hoenn HD overhaul (Part-1.7z + Part-2.7z merged automatically).",
        ),
        PackEntry(
            id = "oras-hd-archive-org",
            titleIds = setOf("000400000011C400", "000400000011C500"),
            name = "Pokémon ORAS Full HD Pack (archive.org ZIP Mirror)",
            author = "Donel (mirrored by GeniusBug)",
            version = "2023-09-20",
            sizeLabel = "3.08 GB",
            approxBytes = 3_082_408_121L,
            source = SourceKind.DIRECT_ARCHIVE,
            urls = listOf("https://archive.org/download/pokemon-omega-ruby-alpha-sapphire-hd-textures/pokemon%20omega%20ruby%20alpha%20sapphire%20hd%20textures.zip"),
            pageUrl = "https://archive.org/details/pokemon-omega-ruby-alpha-sapphire-hd-textures",
            notes = "Single-file ZIP mirror of Donel's full ORAS HD pack.",
        ),

        // ---- Pokemon Ultra Sun & Ultra Moon ----
        PackEntry(
            id = "usum-faithful-types",
            titleIds = setOf("00040000001B5000", "00040000001B5100"),
            name = "Faithful HD Pokémon Types",
            author = "MetalTxus",
            version = "CC BY-NC 4.0",
            sizeLabel = "~0.2 MB",
            approxBytes = 250_000L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 635130L,
            pageUrl = "https://gamebanana.com/mods/635130",
            notes = "Crisp redrawn HD battle/summary type icons.",
        ),
        PackEntry(
            id = "usum-hd-fonts-ui",
            titleIds = setOf("00040000001B5000", "00040000001B5100"),
            name = "Faithful HD Fonts & UI",
            author = "Motorblade",
            version = "2026-07",
            sizeLabel = "1.3 MB",
            approxBytes = 1_350_000L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 691013L,
            pageUrl = "https://gamebanana.com/mods/691013",
            notes = "Sharp redrawn fonts, menus, and HUD elements for Ultra Sun / Ultra Moon.",
        ),
        PackEntry(
            id = "usum-hd-volya",
            titleIds = setOf("00040000001B5000", "00040000001B5100"),
            name = "Pokémon USUM HD Texture Pack",
            author = "Volya (archived via PokeTex-3DS)",
            version = "2023-05-24",
            sizeLabel = "124 MB",
            approxBytes = 124_548_993L,
            source = SourceKind.DIRECT_ARCHIVE,
            urls = listOf("https://github.com/Gray-Rice/PokeTex-3DS/releases/download/usum/USUM.7z"),
            pageUrl = "https://github.com/Gray-Rice/PokeTex-3DS/releases",
            notes = "Alola HD UI and world textures (direct GitHub .7z).",
        ),

        // ---- Pokemon X & Y ----
        PackEntry(
            id = "xy-faithful-types",
            titleIds = setOf("0004000000055D00", "0004000000055E00"),
            name = "Faithful HD Pokémon Types",
            author = "MetalTxus",
            version = "CC BY-NC 4.0",
            sizeLabel = "~0.2 MB",
            approxBytes = 250_000L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 633609L,
            pageUrl = "https://gamebanana.com/mods/633609",
            notes = "Crisp redrawn HD type icons for Kalos.",
        ),
        PackEntry(
            id = "xy-5x-ui",
            titleIds = setOf("0004000000055D00", "0004000000055E00"),
            name = "5X Redrawn UI HD Texture Pack",
            author = "blivveries",
            version = "v2.5",
            sizeLabel = "60.3 MB",
            approxBytes = 60_300_000L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 578206L,
            pageUrl = "https://gamebanana.com/mods/578206",
            notes = "Hand-redrawn 5x UI and menus for Pokémon X/Y.",
        ),
        PackEntry(
            id = "xy-hd-poketex",
            titleIds = setOf("0004000000055D00", "0004000000055E00"),
            name = "Pokémon X/Y Full HD Texture Pack",
            author = "Ullr8 & Gray-Rice (PokeTex-3DS)",
            version = "2025-02-28",
            sizeLabel = "1.83 GB",
            approxBytes = 1_834_769_856L,
            source = SourceKind.DIRECT_ARCHIVE,
            urls = listOf("https://github.com/Gray-Rice/PokeTex-3DS/releases/download/xy/XY.7z"),
            pageUrl = "https://github.com/Gray-Rice/PokeTex-3DS/releases",
            notes = "Full Kalos HD texture overhaul (direct GitHub .7z).",
        ),

        // ---- Zelda: A Link Between Worlds ----
        PackEntry(
            id = "albw-hd-font",
            titleIds = setOf("00040000000EC300"),
            name = "ALBW HD Font Pack",
            author = "NetizenKing",
            version = "1.0",
            sizeLabel = "4.1 MB",
            approxBytes = 4_200_000L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 33853L,
            pageUrl = "https://gamebanana.com/mods/33853",
            notes = "Crisp high-resolution font pack for A Link Between Worlds.",
        ),
        PackEntry(
            id = "albw-henriko-4k",
            titleIds = setOf("00040000000EC300"),
            name = "ALBW 4K Texture Pack (Google Drive)",
            author = "Henriko Magnifico",
            version = "v2.0b",
            sizeLabel = "External Drive",
            approxBytes = 0L,
            source = SourceKind.BROWSER_LINK,
            pageUrl = "https://www.henrikomagnifico.com/zelda-a-link-between-worlds-4k",
            notes = "Opens author page with the download. Bring the .zip in with From a file.",
        ),

        PackEntry(
            id = "albw-hd-menus",
            titleIds = setOf("00040000000EC300"),
            name = "ALBW HD Inventory and Menus",
            author = "MalVR",
            version = "GameBanana",
            sizeLabel = "GameBanana",
            approxBytes = 0L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 740328L,
            pageUrl = "https://gamebanana.com/mods/740328",
            notes = "Made as an add-on to Henriko Magnifico's 4K pack.",
        ),

        // ---- Super Mario 3D Land ----
        PackEntry(
            id = "sm3dl-hd-ui",
            titleIds = setOf("0004000000054000"),
            name = "SM3DL HD UI Pack",
            author = "GalacticMoblin",
            version = "v2.0",
            sizeLabel = "3.0 MB",
            approxBytes = 3_100_000L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 394597L,
            pageUrl = "https://gamebanana.com/mods/394597",
            notes = "Crisp redrawn HUD, title screen, and UI icons.",
        ),
        PackEntry(
            id = "sm3dl-henriko-4k",
            titleIds = setOf("0004000000054000"),
            name = "Super Mario 3D Land HD/4K (Google Drive)",
            author = "Henriko Magnifico",
            version = "v1.2.0b",
            sizeLabel = "External Drive",
            approxBytes = 0L,
            source = SourceKind.BROWSER_LINK,
            pageUrl = "https://www.henrikomagnifico.com/super-mario-3d-land-hd",
            notes = "Opens author page with the download. Bring the .zip in with From a file.",
        ),

        // ---- Mario & Luigi: Paper Jam ----
        PackEntry(
            id = "paperjam-4x",
            titleIds = setOf("0004000000132700"),
            name = "Paper Jam 4× Texture Pack",
            author = "zillaHD",
            version = "2026-05",
            sizeLabel = "1.41 GB",
            approxBytes = 1_408_000_000L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 679668L,
            pageUrl = "https://gamebanana.com/mods/679668",
            notes = "Full 4x upscaled texture pack for Mario & Luigi: Paper Jam.",
        ),
        PackEntry(
            id = "paperjam-pixelart",
            titleIds = setOf("0004000000132700"),
            name = "Paper Jam 4× PixelArt+ Variant",
            author = "zillaHD",
            version = "2026-05",
            sizeLabel = "1.01 GB",
            approxBytes = 1_013_000_000L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 680601L,
            pageUrl = "https://gamebanana.com/mods/680601",
            notes = "Crisp pixel-art-preserving 4x variant.",
        ),

        // ---- Fire Emblem Series ----
        PackEntry(
            id = "fe-awakening-plus",
            titleIds = setOf("00040000000A0500"),
            name = "Awakening Textures+",
            author = "Mathcat",
            version = "GameBanana",
            sizeLabel = "6.7 MB",
            approxBytes = 6_800_000L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 252179L,
            pageUrl = "https://gamebanana.com/mods/252179",
            notes = "Enhanced UI and portrait textures for Fire Emblem: Awakening.",
        ),
        PackEntry(
            id = "fe-awakening-amateur-hd",
            titleIds = setOf("00040000000A0500"),
            name = "Amateur Awakening HD",
            author = "L498",
            version = "2025-10",
            sizeLabel = "167 MB+",
            approxBytes = 167_000_000L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 400809L,
            pageUrl = "https://gamebanana.com/mods/400809",
            notes = "HD Awakening pack (optional files on GameBanana; main packs via alternate links).",
        ),
        PackEntry(
            id = "fe-fates-hd-additions",
            titleIds = setOf("0004000000179400", "0004000000179600"),
            name = "Fates HD Additions",
            author = "L498",
            version = "2024-07",
            sizeLabel = "243.5 MB",
            approxBytes = 243_500_000L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 403826L,
            pageUrl = "https://gamebanana.com/mods/403826",
            notes = "Additional HD textures for Fire Emblem Fates.",
        ),
        PackEntry(
            id = "fe-fates-combined-drive",
            titleIds = setOf("0004000000179400", "0004000000179600"),
            name = "Fates Combined HD Pack (Google Drive)",
            author = "Zoran501",
            version = "External",
            sizeLabel = "External Drive",
            approxBytes = 0L,
            source = SourceKind.BROWSER_LINK,
            pageUrl = "https://gamebanana.com/mods/351105",
            notes = "Opens GameBanana page with Google Drive download link.",
        ),
        PackEntry(
            id = "fe-echoes-hd",
            titleIds = setOf("00040000001B4000"),
            name = "FE Echoes SoV HD Texture Pack",
            author = "ilikepizza107",
            version = "External",
            sizeLabel = "MediaFire",
            approxBytes = 0L,
            source = SourceKind.BROWSER_LINK,
            pageUrl = "https://gamebanana.com/mods/506672",
            notes = "Opens GameBanana page with MediaFire 7z download link.",
        ),

        // ---- Kid Icarus: Uprising ----
        PackEntry(
            id = "kid-icarus-hd",
            titleIds = setOf("0004000000030100"),
            name = "Kid Icarus: Uprising HD",
            author = "simplysanatori & Darkshade",
            version = "1.4.2",
            sizeLabel = "2.7 GB, External Drive",
            approxBytes = 0L,
            source = SourceKind.BROWSER_LINK,
            pageUrl = "https://github.com/simplysanatori/3ds-game-fixes/blob/main/docs/kid-icarus-uprising-hd.md",
            notes = "The whole game at 4x. Opens the author page with the download. Bring the archive in with From a file.",
        ),

        // ---- Kirby: Triple Deluxe ----
        PackEntry(
            id = "kirby-td-hd",
            titleIds = setOf("000400000010BF00"),
            name = "Kirby: Triple Deluxe in HD",
            author = "ShadowThenHedHog",
            version = "GameBanana",
            sizeLabel = "808 MB",
            approxBytes = 808_000_000L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 626409L,
            pageUrl = "https://gamebanana.com/mods/626409",
            notes = "The whole game in HD.",
        ),

        // ---- Dragon Quest VIII ----
        PackEntry(
            id = "dq8-hd-pack",
            titleIds = setOf("000400000018F100"),
            name = "Dragon Quest VIII HD Texture Pack",
            author = "Magic Banana",
            version = "v1.10",
            sizeLabel = "14–187 MB",
            approxBytes = 186_700_000L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 489556L,
            pageUrl = "https://gamebanana.com/mods/489556",
            notes = "Menus and patches come from GameBanana. The full 2x and 4x packs are Google Drive links on the same page.",
        ),

        // ---- Radiant Historia: Perfect Chronology ----
        PackEntry(
            id = "radiant-historia-hd",
            titleIds = setOf("00040000001CD900"),
            name = "Radiant Historia HD Texture Pack",
            author = "Serbagz",
            version = "v1.0",
            sizeLabel = "727 MB",
            approxBytes = 727_000_000L,
            source = SourceKind.BROWSER_LINK,
            pageUrl = "https://gamebanana.com/mods/373806",
            notes = "Full HD upscaled pack. It is a .rar file: unpack it, then bring the folder in as a .zip with From a file.",
        ),

        // ---- Metroid: Samus Returns ----
        PackEntry(
            id = "msr-new-hd",
            titleIds = setOf("00040000001BB200"),
            name = "NEW HD Textures",
            author = "Jereciah137",
            version = "GameBanana",
            sizeLabel = "1.29 GB",
            approxBytes = 1_286_000_000L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 760921L,
            pageUrl = "https://gamebanana.com/mods/760921",
            notes = "The whole game in HD.",
        ),
        PackEntry(
            id = "msr-hd-samus",
            titleIds = setOf("00040000001BB200"),
            name = "HD Samus Texture Pack",
            author = "GameBanana",
            version = "1.0",
            sizeLabel = "8.1 MB",
            approxBytes = 8_100_000L,
            source = SourceKind.BROWSER_LINK,
            pageUrl = "https://gamebanana.com/mods/428781",
            notes = "High-definition Samus armor textures. It is a .rar file: unpack it, then bring it in as a .zip with From a file.",
        ),
        PackEntry(
            id = "msr-dread-pack",
            titleIds = setOf("00040000001BB200"),
            name = "Metroid Dread Texture Pack",
            author = "GameBanana",
            version = "1.0",
            sizeLabel = "84 MB",
            approxBytes = 84_000_000L,
            source = SourceKind.GAMEBANANA_MOD,
            gbModId = 537085L,
            pageUrl = "https://gamebanana.com/mods/537085",
            notes = "Metroid Dread-inspired suit and environment textures.",
        ),
    )

    fun packsFor(titleIdHex: String): List<PackEntry> {
        val norm = GameKey.programId(titleIdHex)
        return CATALOG.filter { norm in it.titleIds }
    }

    fun gbGameIdFor(titleIdHex: String): Long? =
        GAMEBANANA_GAME_IDS[GameKey.programId(titleIdHex)]
}
