package org.calamansi.native3ds.settings

import android.content.Context
import org.calamansi.native3ds.FrameGeneration
import org.calamansi.native3ds.NativeBridge
import org.calamansi.native3ds.SoundSettings
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.emulation.EmulatedGame
import org.calamansi.native3ds.emulation.EmulationSettings

/** Hands the renderer and the sound of the running game what [SettingsStore] says. In the game's process. */
object LiveSettings {
    /**
     * Sends what [row] changes, or everything with null: after a change in a menu, and after a TV came or went. The
     * speed, the controls, the numbers over the game and which way the display turns belong to the game's screen, which
     * reads them itself (`RunningGame.settingChanged`).
     */
    fun send(context: Context, tid: String, docked: Boolean, way: Way, row: Row? = null) {
        val store = SettingsStore.of(context)
        fun changed(vararg ids: String) = row == null || row.id in ids
        if (changed("swap")) NativeBridge.nativeSetSwapScreens(store.on("swap", tid))
        if (row == null || row.place is Place.Screens) NativeBridge.nativeSetScreens(store.screens(tid, docked).toJson())
        if (way == Way.EMULATION) return EmulatedGame.nativeSetSettings(EmulationSettings.json(store, tid, docked))
        if (changed("scale")) NativeBridge.nativeSetResScale(store.nativeScale(tid, docked))
        if (changed("half_bottom")) NativeBridge.nativeSetHalfResBottom(store.on("half_bottom", tid))
        if (changed("aa", "upscaler")) NativeBridge.nativeSetAntiAliasing(store.pictureMode(tid, docked))
        if (changed("fg", "fg_flow", "fg_files")) FrameGeneration.configure(context, tid)
        if (changed("audio_volume", "audio_muted", "audio_low_latency")) SoundSettings.apply(appPrefs(context))
    }
}
