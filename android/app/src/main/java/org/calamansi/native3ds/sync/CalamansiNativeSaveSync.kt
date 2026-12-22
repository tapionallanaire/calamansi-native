// SPDX-License-Identifier: GPL-2.0-or-later
// Calamansi Native's SaveSync wiring: maps Zakuro's filesDir/data/savedata/<HI><LO>
// 1-to-1 with Calamansi's calamansi-saves/3ds/<hi>/<lo>/00000001 save tree.

package org.calamansi.native3ds.sync

import android.app.Activity
import android.content.Context
import org.calamansi.native3ds.NativeBridge
import org.json.JSONArray
import java.io.File
import java.util.Locale
import java.util.concurrent.atomic.AtomicBoolean

object CalamansiNativeSaveSync {
    private const val CONSOLE_ID = "3ds"
    private const val GUI_PORT = 18388
    private const val LISTEN_PORT = 22104

    // Exact match for Calamansi's 3ds/<hi>/<lo>/00000001 save directory (ignores Citra 00000001.metadata siblings).
    private val UNIT_REGEX = Regex("^([0-9a-fA-F]{8})/([0-9a-fA-F]{8})/00000001$")
    private val HEX16_REGEX = Regex("^[0-9a-fA-F]{16}$")

    @Volatile
    private var instance: SaveSync? = null

    @Volatile
    private var titleNamesCache: Map<String, String>? = null

    private val playingNow = AtomicBoolean(false)

    fun get(context: Context): SaveSync = instance ?: synchronized(this) {
        val app = context.applicationContext
        instance ?: SaveSync(
            context = app,
            appName = "Calamansi Native",
            guiPort = GUI_PORT,
            listenPort = LISTEN_PORT,
            consoles = listOf(threeDsConsole(app)),
            playing = { if (playingNow.get()) CONSOLE_ID else null },
            exitJob = CalamansiNativeSaveSyncJob::class.java,
        ).also { instance = it }
    }

    /** Called when MainActivity resumes: schedules periodic sync and surfaces any pending conflicts. */
    fun home(activity: Activity) {
        get(activity).syncAllInBackground(activity)
    }

    /** Called before starting a 3DS title: pulls newer saves from the PC hub, then runs [launch]. */
    fun beforeLaunch(activity: Activity, launch: () -> Unit) {
        get(activity).beforeLaunch(activity, CONSOLE_ID, launch)
    }

    /** Marks a 3DS game session active so background syncs never touch saves while Zakuro has them open. */
    fun gameStarted() {
        playingNow.set(true)
    }

    fun isPlaying(): Boolean = playingNow.get()

    /** Called when GameActivity finishes: releases the playing guard and schedules the upload job. */
    fun gameEnded(context: Context) {
        playingNow.set(false)
        get(context).afterExit(CONSOLE_ID)
    }

    private fun threeDsConsole(context: Context): SyncConsole {
        // Zakuro's FS service keeps ARCHIVE_SAVEDATA under <data_dir>/user/savedata/<TID_UPPER>/
        val saveDataRoot = File(File(File(context.filesDir, "data"), "user"), "savedata")
        return SyncConsole(
            id = CONSOLE_ID,
            label = "3DS",
            depth = 3,
            units = { remoteUnits ->
                val map = linkedMapOf<String, File>()
                // 1. All local Zakuro save directories: filesDir/data/savedata/<HI><LO> -> <hi>/<lo>/00000001
                saveDataRoot.listFiles().orEmpty()
                    .filter { it.isDirectory && HEX16_REGEX.matches(it.name) }
                    .forEach { dir ->
                        val lower = dir.name.lowercase(Locale.ROOT)
                        val unit = "${lower.substring(0, 8)}/${lower.substring(8, 16)}/00000001"
                        map[unit] = dir
                    }
                // 2. All remote Calamansi 3DS save units: <hi>/<lo>/00000001 -> filesDir/data/savedata/<HI><LO>
                for (rawUnit in remoteUnits) {
                    val m = UNIT_REGEX.matchEntire(rawUnit) ?: continue
                    val hi = m.groupValues[1]
                    val lo = m.groupValues[2]
                    val tidUpper = (hi + lo).uppercase(Locale.ROOT)
                    map.putIfAbsent(rawUnit, File(saveDataRoot, tidUpper))
                }
                map
            },
            name = { unit ->
                val m = UNIT_REGEX.matchEntire(unit)
                if (m != null) {
                    val tidUpper = (m.groupValues[1] + m.groupValues[2]).uppercase(Locale.ROOT)
                    lookupTitleName(tidUpper)
                } else {
                    null
                }
            },
        )
    }

    private fun lookupTitleName(tidUpper: String): String? {
        val cached = titleNamesCache ?: runCatching {
            val arr = JSONArray(NativeBridge.nativeGetSupportedTitlesJson())
            buildMap {
                for (i in 0 until arr.length()) {
                    val obj = arr.getJSONObject(i)
                    put(obj.getString("title_id_hex").uppercase(Locale.ROOT), obj.getString("name"))
                }
            }
        }.getOrNull()?.also { titleNamesCache = it }
        return cached?.get(tidUpper)
    }
}

/** Uploads 3DS saves after a game exits, retried by JobScheduler until the PC hub receives them. */
class CalamansiNativeSaveSyncJob : SaveSyncJob() {
    override fun saveSync(context: Context): SaveSync = CalamansiNativeSaveSync.get(context)
}
