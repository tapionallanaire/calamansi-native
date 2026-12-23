package org.calamansi.native3ds.emulation

import org.calamansi.native3ds.settings.Control
import org.calamansi.native3ds.settings.Place
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.json.JSONObject
import java.util.TreeMap

/**
 * The settings of a game as the backend takes them, by its own names (`Settings` in backend/cal3ds-api, `FIELDS` in
 * backend/cal3ds-common): what [SettingsStore] has for all games, this game and Docked is one value here. All of them
 * go each time, since some defaults differ from the backend's.
 *
 * Not in it: the console's owner, language and number, which go to both ways of playing with
 * [org.calamansi.native3ds.PlayerOptions.launchJson], and the layout, which is the app's own rectangles.
 */
object EmulationSettings {
    /** Rows whose value does not go under the row's own name; [of] says what becomes of each. Coins are the game's to count. */
    private val otherwise = setOf(
        "play_coins", "preload_textures", "enable_audio_stretching", "camera_flip", "render_3d_which_display", "disable_right_eye_render",
    )

    fun of(store: SettingsStore, tid: String, docked: Boolean): Map<String, Any> {
        val out = TreeMap<String, Any>()
        fun number(id: String) = store.number(id, tid, docked)
        fun on(id: String) = store.on(id, tid, docked)

        for (row in SettingsTable.rows) {
            val own = (row.place as? Place.Pref)?.key == "emu_${row.id}" && row.control !is Control.Opens && row.id !in otherwise
            if (own) out[row.id] = store.value(row, tid, docked)
        }

        // 0 is the screen's own size, and for the bottom screen the top's
        val scale = number("scale")
        out["resolution_factor"] = scale
        out["bottom_resolution_factor"] = when (val bottom = store.value("half_bottom", tid, docked)) {
            false -> 0
            true -> (scale / 2.0).coerceAtLeast(1.0)
            else -> bottom
        }
        out["screen_supersampling"] = number("aa") == 5
        val upscaler = number("upscaler")
        // Sharp is only in native play; Light is the nearest to it
        out["screen_upscaling"] = when (upscaler) { 1, 3 -> 3; 4 -> 4; 5 -> 1; 6 -> 2; else -> 0 }
        out["filter_mode"] = upscaler != 2

        out["custom_textures"] = on("textures")
        val loadFirst = on("preload_textures")
        out["preload_textures"] = loadFirst
        out["async_custom_loading"] = !loadFirst

        out["shader_preset"] = store.value("pp_shader_name", tid, docked)
        out["fps_mod"] = store.value("included_mods", tid, docked)
        // the backend widens the scene to 16:9 and no further
        out["wide_top_screen"] = (store.value("top_width", tid, docked) as Number).toDouble() > 400.0

        out["frame_limit"] = number("speed_limit")
        out["turbo_limit"] = number("fast_forward_max").let { if (it == 1) 150 else it * 100 }

        out["volume"] = number("audio_volume") / 100.0
        out["audio_muted"] = on("audio_muted")
        val slow = number("enable_audio_stretching")
        out["enable_realtime_audio"] = slow == 0
        out["enable_audio_stretching"] = slow == 1

        val stereo = STEREO.indexOf(store.value("stereo", tid, docked))
        out["render_3d"] = stereo
        out["render_3d_which_display"] = if (stereo == 0) 0 else number("render_3d_which_display") + 1
        out["factor_3d"] = number("slider_3d")
        out["swap_eyes_3d"] = on("stereo_swap")
        // 3D needs the second eye
        out["disable_right_eye_render"] = stereo == 0 && on("disable_right_eye_render")

        val colour = number("border_colour")
        for ((name, shift) in listOf("bg_red" to 16, "bg_green" to 8, "bg_blue" to 0)) out[name] = (colour shr shift and 0xFF) / 255.0

        out["is_new_3ds"] = on("new3ds")
        out["region_value"] = number("region")
        out["input_type"] = if (on("microphone")) 0 else 1

        val camera = number("camera")
        for (which in listOf("inner", "outer_left", "outer_right")) {
            out["camera_${which}_name"] = when (camera) { 2 -> "blank"; 3 -> "image"; else -> "ndk" }
            // Back is a console held as usual: the camera beside its screen looks at the player
            out["camera_${which}_config"] = if (camera > 1) "" else if (camera == 1 || which == "inner") "_front" else "_back"
            out["camera_${which}_flip"] = number("camera_flip")
        }
        return out
    }

    fun json(store: SettingsStore, tid: String, docked: Boolean): String = JSONObject(of(store, tid, docked)).toString()

    /** `StereoRenderOption` of the backend, by the values of the row `stereo`. */
    private val STEREO = listOf("off", "half_side_by_side", "side_by_side", "anaglyph", "interlaced", "interlaced_reverse", "headset")
}
