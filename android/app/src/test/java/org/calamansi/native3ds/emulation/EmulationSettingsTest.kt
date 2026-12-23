package org.calamansi.native3ds.emulation

import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.settings.memoryPrefs
import org.junit.Assert.assertEquals
import org.junit.Test
import java.io.File

private const val TID = "000400000011C400"

class EmulationSettingsTest {
    private fun of(vararg kept: Pair<String, Any?>, docked: Boolean = false, tested: Map<String, String> = emptyMap()) =
        EmulationSettings.of(SettingsStore(memoryPrefs(hashMapOf(*kept)), memoryPrefs()) { tested }, TID, docked)

    private fun root(path: String) = File("../..", path).readText()

    /** The keys of the backend's configuration that are not the names of its fields. */
    private val renamed = mapOf("plugin_loader" to "plugin_loader_enabled")

    @Test
    fun everyValueIsASettingOfTheBackendWithItsKind() {
        val source = root("backend/cal3ds-api/src/settings.rs")
        val fields = Regex("""(?m)^    pub (\w+): (\w+)""").findAll(source).associate { it.groupValues[1] to it.groupValues[2] }
        for ((name, value) in of()) {
            if (name.startsWith("camera_")) continue // `cameras`, by each one's name
            val fits = when (val kind = fields[renamed[name] ?: name]) {
                "bool" -> value is Boolean
                "String" -> value is String
                "f32", "f64" -> value is Number
                null -> false
                else -> value is Int || value is Long && kind == "u64"
            }
            assertEquals("$name = $value: ${fields[name]}", true, fits)
        }
    }

    /** What a row waits for before it shows must be told to the backend, or be something the app asks for by a call. */
    @Test
    fun everySettingARowWaitsForIsHandedOver() {
        val byCall = setOf(
            // with PlayerOptions.launchJson
            "username", "birthday", "mii", "language", "country", "sound_output_mode", "console_id",
            // things to do or to add
            "setup_system_files", "mac_address", "content", "external_mods", "cheats", "rooms", "download_play", "save_states", "movies",
            "menu_emulation_amiibo_load",
            // as shader_preset
            "pp_shader_name",
            // the app's own numbers over the game
            "performance_overlay_enable", "hitch_overlay_enable",
            // frame_limit is 0 instead
            "use_frame_limit",
        )
        val waits = SettingsTable.rows.flatMap { it.emulation.orEmpty() }.toSet()
        assertEquals(setOf("play_coins"), waits - of().keys - byCall)
        val listed = root("crates/ctr-android/src/emulation_features.tsv").lines().filter { it.isNotEmpty() && !it.startsWith("#") }.map { it.substringBefore('\t') }
        val unused = setOf("play_coins", "web_api_url", "network_token", "use_artic_base_controller")
        assertEquals("a row the backend's list can never show", unused, waits - listed.toSet())
        assertEquals("a name no row has", emptySet<String>(), listed.toSet() - waits)
    }

    private fun Map<String, Any>.has(vararg wanted: Pair<String, Any>) = assertEquals(wanted.toMap(), filterKeys { it in wanted.toMap() })

    @Test
    fun sharedSettingsBecomeTheBackendsOwn() {
        of().has(
            "resolution_factor" to 2, "bottom_resolution_factor" to 0, "screen_supersampling" to false, "screen_upscaling" to 0, "filter_mode" to true,
            "custom_textures" to true, "preload_textures" to false, "async_custom_loading" to true, "frame_limit" to 100, "turbo_limit" to 300,
            "volume" to 1.0, "enable_realtime_audio" to true, "enable_audio_stretching" to false, "render_3d" to 0, "render_3d_which_display" to 0,
            "disable_right_eye_render" to true, "is_new_3ds" to true, "region_value" to -1, "input_type" to 0, "camera_inner_config" to "_front",
            "camera_outer_left_config" to "_back", "shaders_accurate_mul" to false, "lle_applets" to false, "init_time" to 946_684_800L,
        )
        of(
            "scale_$TID" to 3, "half_bottom" to true, "upscaler" to 6, "fast_forward_max" to 1, "audio_volume" to 40, "emu_enable_audio_stretching_$TID" to 1,
            "emu_preload_textures" to true, "border_colour" to 0x10204A, "microphone" to false, "camera" to 2, "emu_camera_flip" to 3,
            "screens_$TID" to """{"stereo":"side_by_side","slider_3d":0.75}""", "emu_render_3d_which_display" to 2,
        ).has(
            "resolution_factor" to 3, "bottom_resolution_factor" to 1.5, "screen_upscaling" to 2, "turbo_limit" to 150, "volume" to 0.4,
            "enable_realtime_audio" to false, "enable_audio_stretching" to true, "preload_textures" to true, "async_custom_loading" to false,
            "bg_red" to 0x10 / 255.0, "bg_green" to 0x20 / 255.0, "bg_blue" to 0x4A / 255.0, "input_type" to 1, "camera_inner_name" to "blank", "camera_outer_right_flip" to 3,
            "render_3d" to 2, "factor_3d" to 75, "render_3d_which_display" to 3, "disable_right_eye_render" to false,
        )
        of().has("shader_preset" to "", "fps_mod" to "", "wide_top_screen" to false)
        of("emu_pp_shader_name" to "crt/a.slangp", "emu_fps_mod_$TID" to "fps60+freecam", "screens" to """{"top_width":426.67}""")
            .has("shader_preset" to "crt/a.slangp", "fps_mod" to "fps60+freecam", "wide_top_screen" to true)
        of("upscaler" to 2).has("screen_upscaling" to 0, "filter_mode" to false)
        of("scale" to 0, "half_bottom" to true).has("resolution_factor" to 0, "bottom_resolution_factor" to 1.0)
    }

    @Test
    fun dockedAndTestedValuesCount() {
        of("scale" to 2, "tv_scale" to 4, docked = true).has("resolution_factor" to 4)
        of("scale" to 2, "tv_scale" to 4).has("resolution_factor" to 2)
        of(tested = mapOf("CALAMANSI_NEW_3DS" to "0")).has("is_new_3ds" to false)
    }
}
