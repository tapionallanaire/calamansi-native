package org.calamansi.native3ds.settings

import org.calamansi.native3ds.PlayerOptions
import org.calamansi.native3ds.settings.Applies.AT_ONCE
import org.calamansi.native3ds.settings.Applies.LATER
import org.calamansi.native3ds.settings.Applies.LIVE
import org.calamansi.native3ds.settings.Applies.NEXT_APP_START
import org.calamansi.native3ds.settings.Applies.NEXT_START
import org.calamansi.native3ds.settings.Scope.APP
import org.calamansi.native3ds.settings.Scope.BOTH
import org.calamansi.native3ds.settings.Scope.GAME

/**
 * Every setting of the app, once. Settings, the game page, the game's menus, search, the settings file and the reset
 * of a game all read this list; none of them keeps a setting of its own.
 *
 * To add a row: put it in the group it is shown in, in the order it is shown. A row whose code is not there yet is
 * [Use.Needs] its part and stays hidden until the part names it in its `ready` set in `ui/Seams.kt`.
 */
object SettingsTable {
    const val LIBRARY = "Library"
    const val CONSOLE = "Console"
    const val GRAPHICS = "Graphics"
    const val SOUND = "Sound"
    const val CONTROLS = "Controls"
    const val SCREENS = "Screens"
    const val EMULATION = "Emulation"
    const val SAVES = "Saves"
    const val APP_SECTION = "App"
    const val HELP = "Help"

    /** The sections of Settings that have rows, in their order. About comes after them and has none. */
    val SECTIONS = listOf(LIBRARY, CONSOLE, GRAPHICS, SOUND, CONTROLS, SCREENS, EMULATION, SAVES, APP_SECTION, HELP)

    /** Rows that are only on the game page, or only in the game's menus. */
    const val GAME_PAGE = "Game page"
    const val IN_GAME = "In-game menu"

    const val AREA_GRAPHICS = "Graphics"
    const val AREA_SCREENS = "Screens"
    const val AREA_MODS = "Mods and cheats"
    const val AREA_SAVES = "Saves"
    const val AREA_OPTIONS = "Game options"
    const val AREA_CONTROLS = "Controls"
    const val AREA_LOCAL = "Local play"
    const val AREA_BUILD = "Build"
    const val AREA_EMULATION = "Emulation"
    const val AREA_FILES = "Files"
    const val AREA_HELP = "Help"

    /** The areas of the game page, in their order. */
    val AREAS = listOf(
        AREA_GRAPHICS, AREA_SCREENS, AREA_MODS, AREA_SAVES, AREA_OPTIONS, AREA_CONTROLS, AREA_LOCAL, AREA_BUILD,
        AREA_EMULATION, AREA_FILES, AREA_HELP,
    )

    const val TAB_SESSION = "Session"
    const val TAB_PERFORMANCE = "Performance"
    const val TAB_PICTURE = "Picture"
    const val TAB_SCREENS = "Screens"
    const val TAB_SOUND = "Sound"
    const val TAB_CHEATS = "Cheats"
    const val TAB_CONTROLS = "Controls"
    const val TAB_EMULATION = "Emulation"

    /** The tabs of the quick menu, in their order. Session has no rows. */
    val TABS = listOf(TAB_SESSION, TAB_PERFORMANCE, TAB_PICTURE, TAB_SCREENS, TAB_SOUND, TAB_CHEATS, TAB_CONTROLS, TAB_EMULATION)

    /** The Emulation group that opens as a page of its own. */
    const val ADVANCED = "Advanced"

    private val made = ArrayList<Row>()
    private val EMULATION_ONLY = setOf(Way.EMULATION)
    private val NATIVE_ONLY = setOf(Way.NATIVE)

    val rows: List<Row> get() = made
    private val byId: Map<String, Row>

    /** The row [id]; there is one, or the code that asks is wrong. */
    operator fun get(id: String): Row = byId[id] ?: error("There is no setting $id")

    fun find(id: String): Row? = byId[id]

    /** The rows of a section of Settings, by group. */
    fun section(section: String): Map<String, List<Row>> = made.filter { it.section == section && it.scope != GAME }.groupBy { it.group }

    /** The rows of an area of the game page, by group. */
    fun area(area: String): Map<String, List<Row>> = made.filter { it.area == area }.groupBy { it.group }

    /** The rows of a tab of the quick menu. */
    fun tab(tab: String): List<Row> = made.filter { it.tab == tab }

    // ---- how the list below is written ----

    private class Group(val section: String, val name: String, val area: String?, val tab: String?) {
        fun row(
            id: String, name: String, help: String, icon: String, scope: Scope, control: Control, default: Any = "",
            place: Place = Place.Nowhere, applies: Applies = LIVE, docked: Boolean = false, dockedDefault: Any? = null,
            native: Use = Use.Now, nativeAppWide: Boolean = true, emulation: Set<String>? = emptySet(), covers: Set<String> = emptySet(),
            switch: String? = null, shared: Boolean = true, onlyWith: Map<String, Set<Any>> = emptyMap(), override: String? = null,
            area: String? = this.area, tab: String? = this.tab,
        ) {
            made += Row(
                id, name, help, section, this.name, area.takeIf { scope != APP || section == GAME_PAGE }, tab, icon, scope, control, default, place, applies, docked,
                dockedDefault, native, nativeAppWide, emulation, covers, switch, shared, onlyWith, override,
            )
        }

        /** A setting only emulation has, kept as `emu_<[key]>`. [reads]: what the backend must read, when it is not [key] itself. */
        fun emu(
            key: String, name: String, help: String, icon: String, scope: Scope, control: Control, default: Any,
            applies: Applies = LIVE, reads: Set<String> = setOf(key), covers: Set<String> = emptySet(),
            onlyWith: Map<String, Set<Any>> = emptyMap(), shared: Boolean = true,
        ) = row(
            key, name, help, icon, scope, control, default, Place.Pref("emu_$key"), applies, native = Use.No, emulation = reads,
            covers = covers, onlyWith = onlyWith, shared = shared,
        )
    }

    private fun group(section: String, name: String, area: String? = null, tab: String? = null, rows: Group.() -> Unit) = Group(section, name, area, tab).rows()

    private fun options(vararg values: Pair<Any, String>) = values.map { Option(it.first, it.second) }
    private fun options(ways: Set<Way>, vararg values: Pair<Any, String>) = values.map { Option(it.first, it.second, ways) }
    private fun choice(vararg values: Pair<Any, String>) = Control.Choice(options(*values))
    private fun percents(vararg values: Int) = Control.Choice(values.map { Option(it, "$it %") })
    private fun times(vararg values: Float) = Control.Choice(values.map { Option(it, if (it % 1 == 0f) "${it.toInt()}x" else "${it}x") })

    init {
        group(LIBRARY, "Folders", AREA_FILES) {
            row(
                "game_folders", "Game folder", "Where the app looks for your 3DS games.", "folder_games", APP, Control.Opens(),
                place = Place.Pref("game_folders"), applies = AT_ONCE, native = Use.Needs(3), shared = false,
            )
            row("rescan", "Rescan", "Looks for new games now.", "sync", APP, Control.Opens(), applies = AT_ONCE)
            row(
                "dump", "Dump to use", "Picks the file when you have several copies of one game.", "cartridge", GAME, Control.Opens(),
                place = Place.Pref("dump"), applies = NEXT_START, shared = false,
            )
            row("save_folder", "Save folder", "Shows where saves are kept and opens them in a file manager.", "folder_saves", APP, Control.Opens(), applies = AT_ONCE)
            row("frontend_files", "Frontend files", "Writes launch files for other launchers, such as ES-DE or Daijisho.", "link", APP, Control.Opens(), applies = AT_ONCE)
        }
        group(LIBRARY, "Space") {
            row("storage", "Storage", "Shows what each game takes and frees builds, shader caches and pictures.", "storage", APP, Control.Opens(), applies = AT_ONCE)
            emu("compress_cia_installs", "Compress installed content", "Keeps updates and DLC smaller on your storage.", "pack_in", APP, Control.Toggle, false, LATER)
        }

        group(CONSOLE, "System files") {
            row("console_keys", "Console keys", "Lets the app read encrypted games.", "key", APP, Control.Opens(), applies = AT_ONCE)
            row(
                "mii_files", "Mii and font files", "Adds the console's own Mii parts and font, from a file or from one of your games.", "language", APP,
                Control.Opens(), applies = NEXT_START,
            )
            row(
                "system_titles", "Install system titles", "Adds system applications from your own console.", "download", APP, Control.Opens(),
                applies = NEXT_START, native = Use.No, emulation = setOf("setup_system_files"),
            )
        }
        group(CONSOLE, "Owner") {
            row(
                "name", "Name", "The name games greet you with.", "user", APP, Control.Text(PlayerOptions.MAX_NAME_LENGTH, PlayerOptions.DEFAULT_NAME),
                PlayerOptions.DEFAULT_NAME, Place.Pref(PlayerOptions.NAME), NEXT_START, emulation = setOf("username"),
            )
            row(
                "birthday", "Birthday", "Some games celebrate it.", "star", APP, Control.Birthday, 101,
                Place.MonthDay(PlayerOptions.BIRTH_MONTH, PlayerOptions.BIRTH_DAY), NEXT_START, emulation = setOf("birthday"),
            )
            row(
                "mii", "Your Mii", "The Mii that stands for you in games.", "users", APP, Control.Opens(), place = Place.Pref(PlayerOptions.MII),
                applies = NEXT_START, emulation = setOf("mii"), shared = false,
            )
            emu("play_coins", "Play Coins", "Coins that some games let you spend.", "sun", APP, Control.Number(0..300), 0, NEXT_START)
            emu("steps_per_hour", "Steps per hour", "How far the console thinks you walk.", "history", APP, Control.Number(0..65_535), 0)
        }
        group(CONSOLE, "Language and region", AREA_OPTIONS) {
            row(
                "language", "Language", "The language games use, when they have it.", "language", BOTH,
                Control.Choice(PlayerOptions.LANGUAGES.mapIndexed { i, name -> Option(i, name) }), 1,
                Place.Pref("language", app = PlayerOptions.LANGUAGE), NEXT_START, emulation = setOf("language"), switch = "CALAMANSI_LANGUAGE",
            )
            row(
                "country", "Country", "Some games use it for online play and local events.", "globe", APP, Control.Choice(options = ::countries),
                PlayerOptions.AUTOMATIC_COUNTRY, Place.Pref(PlayerOptions.COUNTRY), NEXT_START, emulation = setOf("country"),
            )
            row(
                "region", "Region", "The console region a game sees.", "globe", BOTH,
                Control.Choice(options(-1 to "Automatic") + PlayerOptions.REGIONS.mapIndexed { i, name -> Option(i, name) }), -1,
                Place.Pref("region"), NEXT_START, nativeAppWide = false, emulation = setOf("region_value"), switch = "CALAMANSI_REGION",
            )
            emu("apply_region_free_patch", "Play games from any region", "Lets games of other regions start.", "unlink", APP, Control.Toggle, true, NEXT_START)
        }
        group(CONSOLE, "Clock") {
            emu("init_clock", "Time in games", "Uses the real time, or always starts at the time you set.", "clock", APP, choice(0 to "Device clock", 1 to "Fixed time"), 0, NEXT_START)
            emu(
                "init_time", "Fixed time", "The time games start at.", "clock", APP, Control.Moment, 946_684_800L, NEXT_START,
                onlyWith = mapOf("init_clock" to setOf(1)),
            )
        }
        group(CONSOLE, "Console details", AREA_OPTIONS) {
            row(
                "new3ds", "New 3DS features", "A faster console with a C-stick and ZL and ZR. Some old game changes need it off.", "handheld", BOTH, Control.Toggle, true,
                Place.Pref("new3ds"), NEXT_START, emulation = setOf("is_new_3ds"), switch = "CALAMANSI_NEW_3DS",
            )
            row(
                "console_number", "New console number", "Gives this console a new identity. Some saves refuse to load after it.", "random", APP,
                Control.Opens("Some games tie a save to the console it was made on and refuse it after this. The old number can't be brought back."),
                applies = NEXT_START, emulation = setOf("console_id"), covers = setOf("console_id", "wireless_console_id"),
            )
            row(
                "network_address", "New network address", "Gives this console a new address for local play.", "link", APP,
                Control.Opens("Players who know this console may see it as a new one."), applies = NEXT_START, native = Use.No, emulation = setOf("mac_address"),
            )
        }

        group(GRAPHICS, "Driver") {
            row(
                "driver", "Graphics driver", "Another driver can fix or speed up games on Snapdragon devices.", "driver", APP, Control.Opens(),
                place = Place.Pref("custom_driver_path"), applies = NEXT_START, shared = false,
            )
        }
        group(GRAPHICS, "Picture", AREA_GRAPHICS, TAB_PICTURE) {
            row(
                "dock_mode", "Console mode", "Picks which set of picture settings is used. Automatic uses Docked while the game is on a TV or monitor.", "docked", BOTH,
                choice(0 to "Automatic", 1 to "Handheld", 2 to "Docked"), 0, Place.Pref("dock_mode"), native = Use.Needs(6),
            )
            row(
                "scale", "Resolution", "How sharp the 3D picture is. 6x and 8x also smooth jagged edges, and need a fast device.", "resolution", BOTH,
                Control.Choice(
                    options(EMULATION_ONLY, 0 to "Match the screen") + options(1 to "1x", 2 to "2x", 3 to "3x", 4 to "4x", 5 to "5x", 6 to "6x", 8 to "8x") +
                        options(EMULATION_ONLY, 10 to "10x"),
                ),
                2, Place.Pref("scale"), docked = true, emulation = setOf("resolution_factor"), switch = "CALAMANSI_RES_SCALE",
            )
            row(
                "half_bottom", "Bottom screen resolution", "A lower one saves work, as the bottom screen is shown smaller.", "scale", BOTH,
                Control.Choice(options(false to "Same as the top", true to "Half") + options(EMULATION_ONLY, 1 to "1x", 2 to "2x", 3 to "3x", 4 to "4x")),
                false, Place.Pref("half_bottom"), emulation = setOf("bottom_resolution_factor"),
            )
            // 3 and 4 were Sharp and Pixels before those became an upscaler (OldKeys)
            row(
                "aa", "Anti-aliasing", "Smooths jagged edges.", "clarity", BOTH,
                Control.Choice(options(0 to "Off") + options(NATIVE_ONLY, 1 to "FXAA", 2 to "FXAA High", 6 to "Smooth 3D edges, light", 7 to "Smooth 3D edges") + options(EMULATION_ONLY, 5 to "Supersampling")),
                0, Place.Pref("aa"), docked = true, emulation = setOf("screen_supersampling"), switch = "CALAMANSI_AA",
            )
            row(
                "upscaler", "Upscaler", "How the picture is enlarged to fill your screen.", "upscale", BOTH,
                Control.Choice(
                    options(0 to "Smooth") + options(NATIVE_ONLY, 1 to "Sharp") + options(2 to "Pixels") +
                        options(EMULATION_ONLY, 3 to "Light", 4 to "Cubic", 5 to "SGSR", 6 to "SGSR Edge"),
                ),
                0, Place.Pref("upscaler"), docked = true, emulation = setOf("screen_upscaling", "filter_mode"),
            )
            emu(
                "screen_upscaling_sharpness", "Upscaler sharpness", "How much the upscaler sharpens.", "contrast", BOTH, Control.Slider(0..200, 10), 100,
                onlyWith = mapOf("upscaler" to setOf(3, 4, 5, 6)),
            )
            emu(
                "screen_upscaling_bottom", "Upscale the bottom screen", "Uses the upscaler for the bottom screen too.", "upscale", BOTH, Control.Toggle, false,
                onlyWith = mapOf("upscaler" to setOf(3, 4, 5, 6)),
            )
            row(
                "textures", "HD textures", "Replaces the game's textures with those of an installed pack.", "picture", BOTH, Control.Toggle, true,
                Place.Pref("textures"), NEXT_START, emulation = setOf("custom_textures"), switch = "CALAMANSI_TEXTURE_PACKS", tab = null,
            )
            emu(
                "preload_textures", "Load HD textures", "Loading first avoids textures that pop in, and needs much memory.", "memory", BOTH,
                choice(false to "In the background", true to "Before the game starts"), false, NEXT_START, reads = setOf("async_custom_loading", "preload_textures"),
            )
        }
        group(GRAPHICS, "Speed", AREA_GRAPHICS, TAB_PERFORMANCE) {
            row(
                "speed_limit", "Speed", "How fast the game runs.", "gauge", BOTH,
                choice(50 to "50 %", 75 to "75 %", 100 to "100 %", 125 to "125 %", 150 to "150 %", 200 to "200 %", 0 to "No limit"), 100,
                Place.Pref("speed_limit"), emulation = setOf("frame_limit", "use_frame_limit"), switch = "CALAMANSI_SPEED_LIMIT",
            )
            row(
                "fast_forward_max", "Fast forward speed", "How fast the fast-forward button goes.", "fast_forward", APP,
                // 1 stands for 1.5x: the key holds whole numbers
                Control.Choice(options(EMULATION_ONLY, 1 to "1.5x") + options(2 to "2x", 3 to "3x") + options(EMULATION_ONLY, 4 to "4x")), 3,
                Place.Pref("fast_forward_max"), emulation = setOf("turbo_limit"), switch = "CALAMANSI_FAST_FORWARD", tab = null,
            )
            row(
                "fast_forward_mode", "Fast forward button", "Whether you hold the button or press it to start and stop.", "fast_forward", APP,
                choice(0 to "Press once", 1 to "Hold"), 0, Place.Pref("fast_forward_mode"), switch = "CALAMANSI_FAST_FORWARD_MODE", tab = null,
            )
            row(
                "frame_cap", "Frame rate cap", "A lower cap saves battery in games that draw more frames than they need.", "frame", BOTH,
                choice(60 to "60", 30 to "30", 20 to "20"), 60, Place.Pref("frame_cap"), emulation = null, switch = "CALAMANSI_FRAME_CAP",
            )
            row(
                "interpolate", "Smooth motion", "Blends frames in 30 FPS games. Costs less than frame generation and looks softer.", "motion", BOTH, Control.Toggle, false,
                Place.Pref("interpolate", number = true), emulation = null, switch = "CALAMANSI_INTERPOLATE",
            )
            row(
                "fg", "Frame generation", "Makes extra frames for smoother motion and adds some input delay. 4x needs a 120 Hz screen.", "frame_gen", BOTH,
                choice(0 to "Off", 2 to "2x", 4 to "4x"), 0, Place.Pref("fg"), docked = true, emulation = null,
            )
            row(
                "fg_flow", "Motion detail", "Lower is lighter on the device and follows fast motion less well.", "layers", BOTH, percents(100, 75, 50, 25), 100,
                Place.Pref("fg_flow"), docked = true, emulation = null, onlyWith = mapOf("fg" to setOf(2, 4)),
            )
            row(
                "fg_files", "Frame generation files", "Reads Lossless.dll from your own copy of Lossless Scaling. Frame generation needs it.", "folder", APP,
                Control.Opens(), applies = AT_ONCE, emulation = null, tab = null,
            )
            row(
                "warm_hold", "Finish shaders before start", "Waits at the start so the game stutters less later.", "hourglass", BOTH, Control.Toggle, false,
                Place.Pref("warm_hold"), NEXT_START, emulation = null, switch = "CALAMANSI_WARM_HOLD", tab = null,
            )
            row(
                "hud_mode", "On-screen numbers", "Shows speed and frame rate over the game.", "gauge", APP,
                choice(2 to "Off", 1 to "Compact", 0 to "Full", 3 to "Graph"), 2, Place.Pref("hud_mode"),
                emulation = setOf("performance_overlay_enable", "hitch_overlay_enable"), switch = "CALAMANSI_HUD_MODE",
            )
            row(
                "hud_items", "Numbers to show", "Chooses what On-screen numbers shows.", "list", APP,
                Control.Several(options("fps" to "Frame rate", "frame_time" to "Frame time", "speed" to "Speed", "app_ram" to "App memory", "free_ram" to "Free memory", "battery_temp" to "Battery temperature")),
                setOf("fps"), Place.Pref("hud_items"), native = Use.Needs(5), tab = null,
                covers = setOf(
                    "performance_overlay_show_fps", "performance_overlay_show_frame_time", "performance_overlay_show_speed",
                    "performance_overlay_show_app_ram_usage", "performance_overlay_show_available_ram", "performance_overlay_show_battery_temp",
                ),
            )
            row(
                "hud_place", "Place of the numbers", "Where On-screen numbers sits.", "aim", APP,
                choice(0 to "Top left", 1 to "Top centre", 2 to "Top right", 3 to "Bottom left", 4 to "Bottom centre", 5 to "Bottom right"), 0,
                Place.Pref("hud_place"), native = Use.Needs(5), covers = setOf("performance_overlay_position"), tab = null,
            )
            row(
                "hud_back", "Dark strip behind the numbers", "Makes the numbers easier to read.", "contrast", APP, Control.Toggle, false,
                Place.Pref("hud_back"), native = Use.Needs(5), covers = setOf("performance_overlay_background"), tab = null,
            )
            row(
                "device_bar", "Time and battery", "Shows the time, battery, temperature and power below the bottom screen.", "battery", APP, Control.Toggle, false,
                Place.Pref("device_bar", number = true), switch = "CALAMANSI_DEVICE_BAR", tab = null,
            )
        }

        group(SOUND, "Sound", AREA_OPTIONS, TAB_SOUND) {
            row(
                "audio_volume", "Volume", "How loud games are.", "sound", APP, Control.Slider(0..100, 5), 100, Place.Pref("audio_volume"),
                emulation = setOf("volume"), switch = "CALAMANSI_AUDIO_VOLUME",
            )
            row(
                "audio_muted", "Mute", "Turns game sound off and keeps your volume.", "stop", APP, Control.Toggle, false, Place.Pref("audio_muted"),
                emulation = setOf("audio_muted"), switch = "CALAMANSI_AUDIO_MUTE",
            )
            row(
                "audio_low_latency", "Faster sound", "Less delay between picture and sound. Can crackle on some devices.", "timing", APP, Control.Toggle, false,
                Place.Pref("audio_low_latency"), switch = "CALAMANSI_AUDIO_LOW_LATENCY",
            )
            row(
                "console_sound", "Sound type", "What kind of speakers games think you have.", "audio", APP,
                Control.Choice(PlayerOptions.SOUND_OUTPUTS.mapIndexed { i, name -> Option(i, name) }), 1, Place.Pref(PlayerOptions.SOUND), NEXT_START,
                emulation = setOf("sound_output_mode"), tab = null,
            )
            emu("simulate_headphones_plugged", "Headphones plugged in", "Tells the game that you wear headphones, for games that ask.", "audio", BOTH, Control.Toggle, false)
            // 0 is the backend's enable_realtime_audio, 1 its enable_audio_stretching, 2 neither
            emu(
                "enable_audio_stretching", "When the game slows down", "What happens to the sound when the device can't keep up.", "sound", BOTH,
                choice(0 to "Keep the pitch", 1 to "Stretch the sound", 2 to "Leave it"), 0, reads = setOf("enable_realtime_audio", "enable_audio_stretching"),
            )
        }
        group(SOUND, "Microphone and camera") {
            row(
                "microphone", "Microphone", "Lets games hear you. Android asks for permission.", "audio", APP, choice(true to "Device", false to "Off"), true,
                Place.Pref("microphone"), NEXT_START, emulation = setOf("input_type"),
            )
            row(
                "camera", "Camera", "What games see through the 3DS cameras.", "eye", APP,
                Control.Choice(options(0 to "Back", 1 to "Front") + options(EMULATION_ONLY, 3 to "A picture") + options(2 to "Off")), 0, Place.Pref("camera"), NEXT_START,
                emulation = setOf("camera_outer_left_name"),
                covers = setOf(
                    "camera_inner_name", "camera_inner_config", "camera_outer_left_config", "camera_outer_right_name", "camera_outer_right_config",
                ),
            )
            emu(
                "camera_flip", "Mirror the camera", "Turns the picture around for cameras that show it the wrong way.", "flip", APP,
                choice(0 to "No", 1 to "Left and right", 2 to "Upside down", 3 to "Both"), 0,
                reads = setOf("camera_inner_flip", "camera_outer_left_flip", "camera_outer_right_flip"),
            )
        }

        group(CONTROLS, "Controllers", AREA_CONTROLS, TAB_CONTROLS) {
            row(
                "controls_own", "Own controls for this game", "Gives this game its own buttons and sticks.", "user", GAME, Control.Toggle, false,
                Place.Pref("controls_own"),
            )
            row(
                "button_layout", "Button layout", "Sets all buttons at once. Detect asks for one press.", "controller", BOTH,
                Control.Choice(options("Nintendo" to "Nintendo", "Xbox" to "Xbox") + Option("Custom", "Custom", picked = false)), "Xbox",
                Place.Controls("controls_layout"),
            )
            row(
                "button_map", "Button mapping", "Chooses which button does what.", "buttons", BOTH, Control.Opens(), place = Place.Controls("controls_map"),
                covers = setOf(
                    "button_a", "button_b", "button_x", "button_y", "button_l", "button_r", "button_zl", "button_zr", "button_start", "button_select", "button_home",
                    "dpad_up", "dpad_down", "dpad_left", "dpad_right", "circlepad_up", "circlepad_down", "circlepad_left", "circlepad_right",
                    "cstick_up", "cstick_down", "cstick_left", "cstick_right",
                ),
            )
            row(
                "shortcuts", "Shortcuts", "Buttons that act on the app and not the game.", "shortcut", BOTH, Control.Opens(),
                covers = setOf(
                    "controls_map", "fast_forward_key", "hotkey_enable", "hotkey_swap", "hotkey_pause_resume", "hotkey_quicksave", "hotkey_quickload", "hotkey_turbo_toggle",
                    "hotkey_turbo_hold", "hotkey_close", "hotkey_cycle_layout", "hotkey_combo_button", "hotkey_swap_left_stick_dpad",
                ),
            )
            row(
                "combo_buttons", "Several buttons at once", "Presses the chosen buttons together with one shortcut.", "addons", BOTH, Control.Opens(),
                native = Use.Needs(5), covers = setOf("combo_button_buttons", "controls_map"),
            )
            row("swap_faces", "Swap A and B, X and Y", "Turns the face buttons around.", "swap_on", BOTH, Control.Opens(), covers = setOf("controls_map"))
            row(
                "reset_controls", "Reset controls", "Puts buttons and sticks back as they were at first.", "undo", BOTH,
                Control.Opens("Your buttons, shortcuts and stick settings are lost."), covers = setOf("controls_map", "controls_sticks"),
            )
        }
        group(CONTROLS, "Sticks", AREA_CONTROLS, TAB_CONTROLS) {
            row(
                "dead_zone", "Stick dead zone", "How far you push a stick before the game notices.", "aim", BOTH,
                Control.Choice(listOf(0, 5, 8, 12, 15, 20, 25, 30, 40, 50).map { Option(it / 100f, "$it %") }), 0.12f, Place.Sticks("dead_zone"),
            )
            row(
                "left_dpad", "Swap left stick and D-pad", "The left stick presses the D-pad and the D-pad moves the Circle Pad.", "swap_on", BOTH, Control.Toggle, false,
                Place.Sticks("left_dpad"), covers = setOf("swap_left_stick_dpad"),
            )
            row("right_cursor", "Right stick is a touch pointer", "Moves a pointer over the touch screen. ZR taps.", "touch_controls", BOTH, Control.Toggle, false, Place.Sticks("right_cursor"))
            row(
                "cursor_speed", "Pointer speed", "How fast the pointer moves.", "gauge", BOTH, times(0.5f, 0.75f, 1f, 1.5f, 2f, 3f, 4f, 5f), 1f,
                Place.Sticks("cursor_speed"), onlyWith = mapOf("right_cursor" to setOf(true)),
            )
        }
        group(CONTROLS, "Motion", AREA_CONTROLS, TAB_CONTROLS) {
            val strengths = floatArrayOf(0.25f, 0.5f, 0.75f, 1f, 1.25f, 1.5f, 2f, 3f, 5f)
            row("motion", "Motion controls", "Tilting the device tilts the console.", "motion", BOTH, choice(0 to "Automatic", 1 to "On", 2 to "Off"), 0, Place.Sticks("motion"))
            row("gyro_sensitivity", "Motion strength", "How strongly the game follows your movement.", "gauge", BOTH, times(*strengths), 1f, Place.Sticks("gyro_sensitivity"))
            row(
                "invert_motion", "Turn motion around", "For devices that report motion the wrong way.", "flip", BOTH,
                Control.Several(options("invert_pitch" to "Up and down", "invert_yaw" to "Left and right", "invert_roll" to "Roll")), emptySet<String>(), Place.Sticks(),
            )
            row(
                "stick_motion", "Tilt with the right stick", "Lets the right stick stand in for tilting the device.", "controller", BOTH,
                choice(0 to "Off", 1 to "While holding a button", 2 to "Always"), 0, Place.Sticks("stick_motion"),
            )
            row(
                "stick_motion_sensitivity", "Stick tilt strength", "How far the stick tilts the console.", "gauge", BOTH, times(*strengths), 1f,
                Place.Sticks("stick_motion_sensitivity"), onlyWith = mapOf("stick_motion" to setOf(1, 2)),
            )
            row(
                "reverse_tilt", "Turn stick tilt around", "Reverses the tilt of the right stick.", "flip", BOTH,
                Control.Several(options("reverse_tilt_x" to "Left and right", "reverse_tilt_y" to "Up and down")), emptySet<String>(), Place.Sticks(),
                onlyWith = mapOf("stick_motion" to setOf(1, 2)),
            )
            row("centre_motion", "Centre motion", "Takes how you hold the device now as straight ahead.", "aim", GAME, Control.Opens(), area = null)
        }
        group(CONTROLS, "Touch", AREA_CONTROLS, TAB_CONTROLS) {
            row(
                "touch_controls", "Touch buttons", "Buttons on the screen. Automatic hides them while a controller is used.", "touch_controls", APP,
                choice(0 to "Automatic", 1 to "On", 2 to "Off"), 0, Place.Pref("touch_controls"),
            )
            row(
                "touch_layout", "Touch button layout", "Places the touch buttons, once sideways and once upright.", "buttons", APP, Control.Opens(),
                covers = setOf(
                    "touch_preset_sideways", "touch_preset_upright", "touch_places_sideways", "touch_places_upright", "touch_hidden_sideways", "touch_hidden_upright",
                ),
            )
            row("touch_opacity", "Touch button strength", "How see-through the touch buttons are.", "eye", APP, percents(100, 80, 60, 40, 25), 80, Place.Pref("touch_opacity"))
            row("touch_haptics", "Vibrate on touch", "A short buzz when you press a touch button.", "haptics", APP, Control.Toggle, true, Place.Pref("touch_haptics"))
            row("pause_button", "Menu button on the screen", "A small button that opens the menu during a game.", "menu", APP, Control.Toggle, false, Place.Pref("pause_button"))
        }

        val largeTop = "large_top" to "Large top"
        val sideBySide = "side_by_side" to "Side by side"
        val stacked = "stacked" to "Stacked"
        val inside = "picture_in_picture" to "Small screen inside"
        val oneScreen = "one_screen" to "One screen"
        val topOnly = "top_only" to "Top only"
        val bottomOnly = "bottom_only" to "Bottom only"
        val largeBoth = "large_both" to "Large with both"
        val custom = "custom" to "Custom"
        val places = arrayOf<Pair<Any, String>>(
            "bottom" to "Bottom", "bottom_left" to "Bottom left", "bottom_right" to "Bottom right", "top_left" to "Top left", "top_right" to "Top right",
        )
        fun withLayout(vararg layouts: Any) = mapOf("layout" to layouts.toSet(), "portrait_layout" to layouts.toSet())
        val withInside = withLayout("picture_in_picture")
        group(SCREENS, "Layout", AREA_SCREENS, TAB_SCREENS) {
            row(
                "layout", "Layout", "How the two 3DS screens share one display.", "layers", BOTH,
                Control.Choice(options(largeTop, sideBySide, stacked, inside, oneScreen, topOnly, bottomOnly, largeBoth, custom), picture = true), "large_top",
                Place.Screens("layout"), docked = true, dockedDefault = "large_top", covers = setOf("one_screen", "layout_option"),
            )
            row(
                "portrait_layout", "Layout when upright", "The layout while you hold the device upright.", "phone", BOTH,
                // the side panel of before let the others be chosen upright too: they stay readable
                Control.Choice(
                    options(stacked, inside, topOnly, bottomOnly, custom) + listOf(largeTop, sideBySide, oneScreen, largeBoth).map { Option(it.first, it.second, picked = false) },
                    picture = true,
                ),
                "stacked", Place.Screens("portrait_layout"), covers = setOf("portrait_layout_option"),
            )
            row(
                "pip_size", "Small screen size", "How large the second screen is over the first.", "scale", BOTH, percents(25, 35, 45, 60), 35,
                Place.Screens("pip_size"), docked = true, onlyWith = withInside, covers = setOf("large_screen_proportion"),
            )
            row(
                "pip_place", "Small screen place", "Which corner the small screen sits in.", "aim", BOTH, choice(*places), "bottom_right",
                Place.Screens("pip_place"), docked = true, onlyWith = withInside, covers = setOf("small_screen_position"),
            )
            row(
                "large_size", "Small screen size", "How large the small screen is beside the large one.", "scale", BOTH, percents(25, 35, 50, 65, 80, 100), 50,
                Place.Screens("large_size"), docked = true, onlyWith = withLayout("large_top"),
            )
            row(
                "large_place", "Small screen place", "Which side of the large screen the small one is on.", "aim", BOTH,
                choice("bottom_right" to "Right, low", "top_right" to "Right, high", "bottom_left" to "Left, low", "top_left" to "Left, high", "bottom" to "Below"),
                "bottom_right", Place.Screens("large_place"), docked = true, onlyWith = withLayout("large_top"),
            )
            row(
                "popup_size", "Touch screen size", "How large the touch screen opens in One screen.", "scale", BOTH, percents(50, 65, 75, 85, 100), 75,
                Place.Screens("popup_size"), docked = true, onlyWith = mapOf("layout" to setOf("one_screen")),
            )
            row(
                "popup_place", "Touch screen place", "Where the touch screen opens in One screen.", "aim", BOTH, choice(*places), "bottom",
                Place.Screens("popup_place"), docked = true, onlyWith = mapOf("layout" to setOf("one_screen")),
            )
            row(
                "screen_gap", "Gap between the screens", "Leaves space between the two screens.", "beside", BOTH, Control.Slider(0..480, 8, say = { "$it" }), 0,
                Place.Screens("screen_gap"), docked = true, native = Use.Needs(6), onlyWith = withLayout("large_top", "large_both", "side_by_side", "stacked"),
            )
            row(
                "custom_layout", "Custom layout", "Puts each screen exactly where you want it, sideways and upright.", "aim", BOTH, Control.Opens(),
                place = Place.Screens("custom"), docked = true, native = Use.Needs(6), onlyWith = withLayout("custom"),
                covers = listOf("custom", "custom_portrait").flatMap { base -> listOf("top", "bottom").flatMap { at -> listOf("x", "y", "width", "height").map { "${base}_${at}_$it" } } }.toSet(),
            )
            row(
                "second_opacity", "See-through second screen", "How solid the screen on top is, in Custom and Small screen inside.", "eye", BOTH, Control.Slider(0..100, 5), 100,
                Place.Screens("second_opacity"), docked = true, native = Use.Needs(6), onlyWith = withLayout("custom", "picture_in_picture"), covers = setOf("custom_second_layer_opacity"),
            )
            row(
                "layout_cycle", "Layouts to step through", "Which layouts the Next layout shortcut uses.", "list", APP,
                Control.Several(options(largeTop, sideBySide, stacked, inside, oneScreen, topOnly, bottomOnly, largeBoth, custom)),
                setOf("large_top", "side_by_side", "stacked", "picture_in_picture", "one_screen", "top_only", "bottom_only"),
                Place.Pref("layout_cycle"), native = Use.Needs(5), covers = setOf("layouts_to_cycle"), tab = null,
            )
            row(
                "swap", "Swap screens", "Shows the top screen where the bottom one was, and the other way round.", "swap_on", BOTH, Control.Toggle, false,
                Place.Pref("swap"), covers = setOf("swap_screen"), switch = "CALAMANSI_SWAP_SCREENS",
            )
            row(
                "orientation", "Turn with the device", "Which way the picture stands.", "screen_rotate", BOTH,
                choice("landscape" to "Sideways", "portrait" to "Upright", "auto" to "Automatic"), "landscape", Place.Screens("orientation"),
                covers = setOf("screen_orientation", "upright_screen"), tab = null,
            )
            row(
                "top_width", "Top screen shape", "Shows more of the scene in games that allow it. Other games look stretched.", "aspect", BOTH,
                choice(400.0 to "Original", 426.67 to "Wide 16:9", 560.0 to "Wide 21:9"), 400.0, Place.Screens("top_width"), docked = true, dockedDefault = 400.0,
                covers = setOf("wide_top_screen", "aspect_ratio", "enhancements"),
            )
            row("stretch", "Fill the display", "Stretches the picture over the black borders.", "scale", BOTH, Control.Toggle, false, Place.Screens("stretch"), covers = setOf("aspect_ratio"))
            row("second_stretch", "Fill the second display", "Does the same on the second display.", "scale", BOTH, Control.Toggle, false, Place.Screens("second_stretch"), tab = null)
            row(
                "integer_scale", "Whole pixels only", "Only enlarges by whole steps, for a clean pixel look with wider borders.", "block", BOTH, Control.Toggle, false,
                Place.Screens("integer_scale"), covers = setOf("use_integer_scaling"), tab = null,
            )
            row(
                "border_colour", "Colour around the picture", "The colour of the borders.", "sun", APP,
                choice(0x000000 to "Black", 0x202020 to "Dark grey", 0x808080 to "Grey", 0xFFFFFF to "White", 0x10204A to "Dark blue", 0x143D1E to "Dark green", 0x4A1020 to "Dark red"),
                0, Place.Pref("border_colour"), native = Use.Needs(6), emulation = setOf("bg_red", "bg_green", "bg_blue"), tab = null,
            )
            row(
                "cutout", "Use the area beside the camera hole", "Draws over the notch or camera hole on phones.", "phone", APP, Control.Toggle, false,
                Place.Pref("cutout"), NEXT_START, native = Use.Needs(6), covers = setOf("expand_to_cutout_area"), tab = null,
            )
        }
        group(SCREENS, "Second screen", AREA_SCREENS) {
            row(
                "second_screen", "Use the second screen", "Shows the 3DS bottom screen on the device's second screen.", "external", APP, Control.Toggle, true,
                Place.Pref("second_screen"), NEXT_START, native = Use.Needs(6), covers = setOf("enable_secondary_display"),
            )
            row(
                "second_shows", "What the second screen shows", "Chooses the picture on the second screen or the TV's partner screen.", "external", BOTH,
                choice("other" to "The other screen", "top" to "Top screen", "bottom" to "Bottom screen", "both" to "Both"), "other", Place.Screens("second_shows"),
                native = Use.Needs(6), covers = setOf("secondary_display_layout"),
            )
            row("bottom_dim", "Dim the bottom screen", "Darkens the bottom screen for games that hardly use it.", "eye_off", APP, Control.Toggle, false, Place.Pref("bottom_dim"), tab = TAB_SCREENS)
            row("screens_off", "Screens off", "Turns both screens black while a game builds or downloads.", "sleep", APP, Control.Opens(), applies = AT_ONCE)
        }
        group(SCREENS, "TV", AREA_SCREENS) {
            row(
                "tv_play", "TV and monitors", "What happens when you connect a TV or monitor.", "tv", APP,
                choice(true to "Play on the TV", false to "Copy this screen"), true, Place.Pref("tv_play"), native = Use.Needs(6),
            )
            row(
                "tv_touch", "The touch screen while on a TV", "Keeps the 3DS touch screen in your hands, or puts both screens on the TV.", "tv_companion", BOTH,
                choice("device" to "On this device", "tv" to "On the TV too"), "device", Place.Screens("tv_touch"), docked = true, dockedDefault = "device",
                native = Use.Needs(6),
            )
        }
        group(SCREENS, "3D", AREA_SCREENS, TAB_SCREENS) {
            val on = setOf<Any>("anaglyph", "side_by_side", "half_side_by_side", "interlaced", "interlaced_reverse", "headset")
            row(
                "stereo", "3D picture", "For 3D glasses, 3D TVs and headsets. Costs speed.", "glass", BOTH,
                Control.Choice(
                    options("off" to "Off", "anaglyph" to "Red and cyan", "side_by_side" to "Side by side", "half_side_by_side" to "Half side by side", "interlaced" to "Rows") +
                        options(EMULATION_ONLY, "interlaced_reverse" to "Rows reversed", "headset" to "Headset"),
                ),
                "off", Place.Screens("stereo"), emulation = setOf("render_3d"),
            )
            row(
                "slider_3d", "3D depth", "The console's 3D slider.", "layers", BOTH, Control.Slider(25..100, 25, emulation = 25..255), 50,
                Place.Screens("slider_3d", percent = true), emulation = setOf("factor_3d"), onlyWith = mapOf("stereo" to on),
            )
            row(
                "stereo_swap", "Swap eyes", "For crossed-eye viewing or glasses worn the other way.", "swap_on", BOTH, Control.Toggle, false, Place.Screens("stereo_swap"),
                emulation = setOf("swap_eyes_3d"), onlyWith = mapOf("stereo" to on),
            )
            emu(
                "render_3d_which_display", "3D on which screen", "Shows 3D on one display only.", "external", BOTH,
                choice(0 to "All", 1 to "Main display", 2 to "Second display"), 0, onlyWith = mapOf("stereo" to on),
            )
            val headset = mapOf("stereo" to setOf<Any>("headset"))
            emu("cardboard_screen_size", "Headset picture size", "How large the picture is in a phone headset.", "scale", APP, Control.Slider(30..100, 5), 85, onlyWith = headset)
            emu("cardboard_x_shift", "Headset picture place", "Moves the picture for each eye to the side.", "aim", APP, Control.Slider(-100..100, 5), 0, onlyWith = headset)
            emu("cardboard_y_shift", "Headset picture height", "Moves the picture for both eyes up or down.", "aim", APP, Control.Slider(-100..100, 5), 0, onlyWith = headset)
        }

        group(EMULATION, "When it is used", AREA_EMULATION) {
            row(
                "route", "How to play", "Automatic plays natively when a game is ready for it and uses emulation otherwise.", "play", APP,
                choice(0 to "Automatic", 1 to "Native when ready", 2 to "Always emulation"), 0, Place.Pref("route"), NEXT_START, native = Use.Needs(7),
            )
            row(
                "game_route", "Play this game with", "Chooses for this game. Your save is the same in both.", "play", GAME,
                choice(0 to "Automatic", 1 to "Native", 2 to "Emulation"), 0, Place.Pref("route"), NEXT_START, native = Use.Needs(7),
            )
        }
        group(EMULATION, "Better picture", AREA_EMULATION, TAB_EMULATION) {
            emu(
                "texture_filter", "Sharper textures", "Redraws the game's textures with finer detail.", "clarity", BOTH,
                choice(0 to "Off", 1 to "Anime4K", 2 to "Bicubic", 3 to "ScaleForce", 4 to "xBRZ", 5 to "MMPX"), 0,
            )
            emu(
                "texture_sampling", "Texture smoothing", "Helps when textures show lines at a high resolution.", "quality", BOTH,
                choice(0 to "As the game asks", 1 to "Never", 2 to "Always"), 0,
            )
            emu(
                "pp_shader_name", "Screen effect", "Draws the picture like an old screen, or changes its colours.", "crt", BOTH, Control.Opens(), "",
                covers = setOf("shader_preset", "anaglyph_shader_name"),
            )
        }
        group(EMULATION, "Smoother play", AREA_EMULATION, TAB_EMULATION) {
            emu("dynamic_resolution", "Dynamic resolution", "Lowers the resolution for a moment when the device can't keep up.", "dynamic", BOTH, Control.Toggle, false)
            emu("output_resolution", "Draw size", "Draws fewer pixels than your screen has. Helps weak devices with large screens.", "scale", BOTH, Control.Slider(30..100, 5), 100)
            emu("async_shader_compilation", "Prepare shaders in the background", "Avoids stutter when something new appears.", "pipeline", BOTH, Control.Toggle, true, NEXT_START)
            emu(
                "stand_in_shaders", "Fill in while shaders load", "Draws a simple version instead of leaving things out for a moment.", "passes", BOTH,
                choice(0 to "Off", 1 to "Automatic", 2 to "On"), 1, NEXT_START,
            )
            emu("use_disk_shader_cache", "Keep shaders for next time", "Saves finished shaders, so the next start is smoother.", "storage", BOTH, Control.Toggle, true, NEXT_START)
            emu("disable_right_eye_render", "Skip the second eye", "Doesn't draw what you only see in 3D. Turn off if something flickers.", "eye_off", BOTH, Control.Toggle, true)
            emu("use_skip_duplicate_frames", "Skip repeated frames", "Shows only new frames. Helps frame generation apps.", "copies", BOTH, Control.Toggle, false)
            emu("use_vsync", "Even frame timing", "Shows every frame at a steady pace. Off reacts sooner and can look uneven.", "timing", BOTH, Control.Toggle, true, NEXT_START)
            emu("async_fs_operations", "Load files in the background", "Less stutter while a game reads files.", "folder", APP, Control.Toggle, true, NEXT_START)
        }
        group(EMULATION, "Faster response", AREA_EMULATION, TAB_EMULATION) {
            emu(
                "latency_mode", "Input delay", "Shows your button presses sooner. Leaves less room for slow moments.", "timing", BOTH,
                choice(0 to "Standard", 1 to "Low", 2 to "Lowest"), 0,
            )
            emu(
                "run_ahead_frames", "Run ahead", "Hides the delay built into a game. Needs a fast device.", "fast_forward", BOTH,
                choice(0 to "Off", 1 to "1 frame", 2 to "2 frames"), 0,
            )
            emu("use_limit_frames_ahead_of_gpu", "Don't work ahead", "Shortens the delay a little and can cost speed.", "stop", BOTH, Control.Toggle, false)
        }
        group(EMULATION, "Mods for emulation", AREA_EMULATION) {
            row(
                "included_mods", "Included mods", "Turns on 60 FPS, wide view and other changes that come with the app for this game.", "mods", GAME, Control.Opens(),
                place = Place.Pref("emu_fps_mod"), applies = NEXT_START, native = Use.No, emulation = setOf("fps_mod"),
            )
            row(
                "your_mods", "Your mods", "The mods you installed. The same list as in native play.", "mods", GAME, Control.Opens(), applies = NEXT_START,
                native = Use.No, emulation = setOf("external_mods"),
            )
            emu("plugin_loader", "Plugins", "Runs 3GX plugins that you put in the folder for plugins.", "addons", APP, Control.Toggle, false, NEXT_START)
            row(
                "emulation_folders", "Plugin and texture folders", "Where plugins go, and where textures are that a game saved.", "folder", APP, Control.Opens(), applies = AT_ONCE,
                native = Use.No, emulation = setOf("plugin_loader", "dump_textures"),
            )
            emu("allow_plugin_loader", "Let homebrew turn plugins on", "Homebrew may start plugins even when Plugins is off.", "addons", APP, Control.Toggle, true, NEXT_START)
        }
        group(EMULATION, "Playing online") {
            emu("web_api_url", "Public room list", "The address where public rooms are listed.", "link", APP, Control.Text(256, "https://"), "")
            emu("network_token", "Room token", "Your sign-in for public rooms.", "lock", APP, Control.Text(1024, secret = true), "", shared = false)
            emu(
                "use_artic_base_controller", "Use the 3DS as the controller", "Uses the buttons of your own 3DS while a game streams from it.", "handheld", APP,
                Control.Toggle, false, NEXT_START,
            )
        }
        group(EMULATION, ADVANCED, AREA_EMULATION) {
            emu("cpu_clock_percentage", "Console speed", "Makes the emulated processor faster or slower. Some games run smoother, some break.", "cpu", BOTH, Control.Slider(25..400, 25), 100)
            emu("shaders_accurate_mul", "Exact colour maths", "Fixes wrong colours in a few games and costs speed.", "contrast", BOTH, Control.Toggle, false, NEXT_START)
            emu("simulate_3ds_gpu_timings", "Real graphics timing", "Copies how long the real console takes to draw. Steadies games with a changing frame rate.", "clock", BOTH, Control.Toggle, false)
            emu(
                "delay_game_render_thread_us", "Slow the game's drawing", "Helps the very few games whose frame rate jumps around.", "hourglass", BOTH,
                Control.Slider(0..16_000, 500, say = { if (it % 1000 == 0) "${it / 1000} ms" else "${it / 1000f} ms" }), 0,
            )
            emu("game_card_read_timing", "Game card speed", "Loads as slowly as a real card. Fixes menus in games such as Ridge Racer 3D.", "cartridge", BOTH, Control.Toggle, false, NEXT_START)
            emu("use_native_execution", "Run code directly", "Runs the game's code straight on processors that can. Faster where it works.", "cores", APP, Control.Toggle, false, NEXT_START)
            emu("use_cpu_jit", "Fast processor mode", "Translates the game's code. Off is very slow and only for finding faults.", "cpu", APP, Control.Toggle, true, NEXT_START)
            emu(
                "use_fastinterp", "Quick interpreter", "Used while Fast processor mode is off.", "cpu", APP, Control.Toggle, true, NEXT_START,
                onlyWith = mapOf("use_cpu_jit" to setOf(false)),
            )
            emu("use_hw_shader", "Shaders on the graphics chip", "Off is very slow and only for finding faults.", "gpu", BOTH, Control.Toggle, true)
            emu("use_shader_jit", "Fast shader mode", "Used for the shader work that stays on the processor.", "gpu", APP, Control.Toggle, true)
            emu("spirv_shader_gen", "Direct shader format", "Makes shaders in the graphics chip's own format. Leave it on.", "pipeline", BOTH, Control.Toggle, true)
            emu("disable_spirv_optimizer", "Skip shader clean-up", "Less stutter for nearly the same speed.", "pipeline", BOTH, Control.Toggle, true)
            emu("lle_applets", "Use the console's own menus", "Uses the real keyboard and other pop-ups when they are installed.", "window", BOTH, Control.Toggle, false, NEXT_START)
            emu("enable_required_online_lle_modules", "Online system modules", "Needed for online play with installed system files.", "globe", BOTH, Control.Toggle, false, NEXT_START)
            emu("delay_start_for_lle_modules", "Wait for system modules", "Gives installed system files time to start before the game.", "hourglass", APP, Control.Toggle, true, NEXT_START)
            emu("toggle_unique_data_console_type", "Act as the other console type", "Lets System Settings download files for the other console type.", "handheld", APP, Control.Toggle, false, NEXT_START)
            emu("dump_textures", "Save the game's textures", "Writes textures to the folder for saved textures, for making packs.", "save_down", BOTH, Control.Toggle, false)
            emu("deterministic_async_operations", "Repeatable timing", "For finding faults. Games can freeze.", "self_test", BOTH, Control.Toggle, false, NEXT_START)
            emu("renderer_debug", "Graphics fault log", "Writes much more about drawing to the log. Very slow.", "log", APP, Control.Toggle, false, NEXT_START)
            emu("instant_debug_log", "Write the log at once", "Keeps the last lines of the log when the app closes by itself.", "log_run", APP, Control.Toggle, false)
            emu("enable_rpc_server", "Remote memory access", "Lets a program on your network read and change the game's memory.", "warning", APP, Control.Toggle, false)
            row(
                "reset_emulation", "Reset emulation settings", "Puts this page back as it was. For a game: back to the settings for all games.", "undo", BOTH,
                Control.Opens("Everything set under Emulation goes back to how it was at first."), applies = NEXT_START, native = Use.No,
            )
        }

        group(SAVES, "Save Sync") {
            // the hub's address, name and key are this device's and in the file save_sync
            row(
                "save_sync", "Save Sync", "Keeps saves the same on all your devices through your own PC.", "sync", APP, Control.Opens(), applies = AT_ONCE,
                covers = setOf("save_sync", "api_key", "hub", "hub_name", "configured", "console"),
            )
        }
        group(SAVES, "Backups", AREA_SAVES) {
            row(
                "export_saves", "Export saves", "Makes a copy of this game's save as a file.", "save_up", GAME, Control.Opens(), applies = AT_ONCE,
                covers = setOf("save_sheet", "title", "name"),
            )
            row(
                "import_save", "Bring in a save", "Replaces this game's save with one from a file. Undo brings the old one back.", "save_down", GAME, Control.Opens(),
                applies = AT_ONCE, covers = setOf("saves", "extdata"),
            )
        }

        group(APP_SECTION, "Look") {
            row("theme", "Theme", "Changes colours, background and shapes of the app. Games keep their own look.", "picture", APP, Control.Opens(), "calamansi", Place.Ui("theme"))
            row(
                "home_view", "Home view", "How your games are shown.", "view_covers", APP,
                choice("grid" to "Grid", "row" to "Row", "compact" to "Compact", "carousel" to "Carousel", "covers" to "Covers"), "grid", Place.Pref("home_view"),
                native = Use.Needs(3),
            )
            row(
                "home_sort", "Order of games", "How your games are sorted.", "list", APP, choice("played" to "Last played", "name" to "Name", "size" to "Size"), "played",
                Place.Pref("home_sort"), native = Use.Needs(3), covers = setOf("last_played"),
            )
            row(
                "feel", "Buzz and movement", "A short buzz and moving pages when you use the menus.", "haptics", APP,
                Control.Several(options("haptics_off" to "Buzz", "motion_reduced" to "Movement")), setOf("haptics_off", "motion_reduced"), Place.Ui(),
                covers = setOf("ui_haptics", "ui_motion"),
            )
        }
        group(APP_SECTION, "Updates") {
            row(
                "update_check_at_start", "Look for updates", "Tells you at the start when a new version is out.", "update", APP, Control.Toggle, true,
                Place.Pref("update_check_at_start"), NEXT_APP_START, covers = setOf("update_refused", "update_checked_ms", "check_for_update_on_start"),
            )
            row(
                "update_channel", "Updates to get", "Test versions come sooner and have more faults.", "flask", APP,
                choice(0 to "Finished", 1 to "Test versions too"), 0, Place.Pref("update_channel"), LATER, native = Use.Needs(2), covers = setOf("update_check_channel"),
            )
        }
        group(APP_SECTION, "Settings file") {
            row("settings_file", "Export and import settings", "Writes all settings to a file, or reads them from one.", "share", APP, Control.Opens(), applies = AT_ONCE)
            row(
                "hide_images", "Hide 3DS pictures from the gallery", "Keeps screenshots and textures out of your photo app.", "eye_off", APP, Control.Toggle, false,
                Place.Pref("hide_images"), NEXT_APP_START, native = Use.Needs(2), covers = setOf("android_hide_images"),
            )
        }

        group(HELP, "Logs", AREA_HELP) {
            row("save_log", "Save log", "Writes a report you can send when something goes wrong.", "log", APP, Control.Opens(), applies = AT_ONCE)
            row("questions", "Questions and answers", "Short answers to common questions.", "question", APP, Control.Opens(), applies = AT_ONCE, native = Use.Needs(2))
        }
        group(HELP, "Developer") {
            row("switches", "Active switches", "Shows the switches and tested defaults of the last game.", "developer", APP, Control.Opens(), applies = AT_ONCE)
        }

        group(GAME_PAGE, "Enhancements", AREA_GRAPHICS) {
            row(
                "enhancements", "Enhancements", "Changes made for this game, such as 60 FPS or a wide view.", "star", GAME, Control.Opens(),
                place = Place.Pref("enhancements"), applies = NEXT_START, emulation = null, switch = "CALAMANSI_ENHANCEMENTS",
            )
            row(
                "native60", "60 FPS", "Runs the Pokemon games that support it at 60 FPS.", "frame", GAME, choice(-1 to "Tested default", 1 to "On", 0 to "Off"), -1,
                Place.Pref("native60"), NEXT_START, emulation = null, override = "native60.c",
            )
            row(
                "start_skip", "Skip the intro", "Goes straight to the save in Pokemon Sun, Moon, Ultra Sun and Ultra Moon.", "fast_forward", GAME, Control.Toggle, false,
                Place.Pref("start_skip"), NEXT_START, emulation = null, override = "start_skip.c", area = AREA_OPTIONS,
            )
            row(
                "tu_sysmem", "Older Qualcomm fix", "Can remove wrong blocks in the picture with a downloaded driver.", "driver", GAME, Control.Toggle, false,
                Place.Pref("tu_sysmem"), NEXT_APP_START, switch = "CALAMANSI_TU_SYSMEM", onlyWith = mapOf("driver" to emptySet()),
            )
            row("precompile", "Prepare shaders now", "Makes the game's shaders ahead, so play stutters less.", "pipeline", GAME, Control.Opens(), applies = AT_ONCE, emulation = null)
            row(
                "clear_shaders", "Clear shader cache", "Makes all shaders again at the next start. For wrong graphics only.", "trash", GAME,
                Control.Opens("The game may stutter until its shaders are made again."), applies = NEXT_START, emulation = setOf("use_disk_shader_cache"),
            )
        }
        group(GAME_PAGE, "Mods, content and cheats", AREA_MODS) {
            row("content", "Updates and DLC", "Adds the game's update and extra content from your files.", "dlc", GAME, Control.Opens(), applies = NEXT_START, emulation = setOf("content"))
            row("mods", "Mods", "Changes you add to the game. Find looks on GameBanana.", "mods", GAME, Control.Opens(), applies = NEXT_START, emulation = setOf("external_mods"))
            row("texture_packs", "HD texture packs", "Gets and manages texture packs for this game.", "picture", GAME, Control.Opens(), applies = NEXT_START, emulation = setOf("custom_textures"))
            row("movies", "HD movies", "Replaces the game's films with sharper ones.", "play", GAME, Control.Opens(), applies = NEXT_START, emulation = null)
            row(
                "extras", "Extras", "Things only some games have, such as Naga's Tear in Fire Emblem Awakening.", "addons", GAME, Control.Opens(), applies = NEXT_START,
                emulation = null, covers = setOf("nagas_tear", "feet", "bonus_box"),
            )
            row("cheats", "Cheats", "Codes that change the game.", "terminal", GAME, Control.Opens(), emulation = setOf("cheats"), tab = TAB_CHEATS)
        }
        group(GAME_PAGE, "Build and files", AREA_BUILD) {
            row("build", "Build for native play", "Turns the game into a program made for this device.", "build", GAME, Control.Opens(), applies = AT_ONCE, emulation = null)
            row("remove_build", "Remove build", "Frees space. Your save, textures and game file stay.", "trash", GAME, Control.Opens(), applies = AT_ONCE, emulation = null)
            row("home_screen", "Add to home screen", "Starts this game from the Android home screen.", "add", GAME, Control.Opens(), applies = AT_ONCE, area = AREA_FILES)
        }
        group(GAME_PAGE, "Local play", AREA_LOCAL) {
            row(
                "nickname", "Nickname", "The name other players see.", "user", APP, Control.Text(PlayerOptions.MAX_NAME_LENGTH, PlayerOptions.DEFAULT_NAME), PlayerOptions.DEFAULT_NAME,
                Place.Merged(PlayerOptions.NAME, old = "wireless_nickname"), NEXT_START, emulation = setOf("username"),
            )
            row(
                "rooms", "Rooms", "Plays local multiplayer over the network.", "users", APP, Control.Opens(), place = Place.Pref("wireless_address"),
                emulation = setOf("rooms"), shared = false,
            )
            row("download_play", "Download Play", "Joins a game that another console shares.", "download", APP, Control.Opens(), emulation = setOf("download_play"))
        }
        group(IN_GAME, "Game menu") {
            row("pause", "Pause", "Stops the game until you go on.", "pause", GAME, Control.Opens())
            row("quick_state", "Quick save and Quick load", "Saves or loads the exact moment.", "save_down", GAME, Control.Opens(), emulation = setOf("save_states"))
            row("moments", "Saved moments", "All exact moments of this game. Each works only in the way of playing it was made in.", "history", GAME, Control.Opens(), emulation = setOf("save_states"))
            row("record", "Record buttons", "Records what you press and plays it back.", "aim", GAME, Control.Opens(), emulation = setOf("movies"))
            row("amiibo", "Scan amiibo", "Uses an amiibo file with the game.", "star", GAME, Control.Opens(), native = Use.No, emulation = setOf("menu_emulation_amiibo_load"))
            row("restart", "Restart game", "Starts the game again. Anything not saved is lost.", "undo", GAME, Control.Opens(), applies = AT_ONCE)
            row("stop", "Stop game", "Goes back to your games.", "stop", GAME, Control.Opens(), applies = AT_ONCE)
        }

        byId = made.associateBy { it.id }
    }

    private fun countries(): List<Option> = listOf(Option(PlayerOptions.AUTOMATIC_COUNTRY, "Automatic")) +
        (PlayerOptions.AMERICAS + PlayerOptions.EUROPE_AND_AUSTRALIA)
            .map { (id, code) -> Option(id, PlayerOptions.displayCountry(code)) }.sortedBy { it.name }
}
