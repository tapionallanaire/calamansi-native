// SPDX-License-Identifier: GPL-2.0-or-later
// Calamansi Native's SaveSync wiring: maps Zakuro's filesDir/data/savedata/<HI><LO>
// 1-to-1 with Calamansi's calamansi-saves/3ds/<hi>/<lo>/00000001 save tree.

package org.calamansi.native3ds.sync

import android.app.Activity
import android.content.Context
import org.calamansi.native3ds.NativeBridge
import org.calamansi.native3ds.saves.SaveTransfer
import org.json.JSONArray
import java.io.File
import java.util.Locale
import java.util.concurrent.atomic.AtomicBoolean

object CalamansiNativeSaveSync {
    private const val CONSOLE_ID = "3ds"
    private const val GUI_PORT = 18388
    private const val LISTEN_PORT = 22104

    // Calamansi's 3ds/<hi>/<lo>/00000001 save directory. Its 00000001.metadata sibling travels with it (threeDsLinks).
    private val UNIT_REGEX = Regex("^([0-9a-fA-F]{8})/([0-9a-fA-F]{8})/00000001$")
    // Extra data, laid out as in Azahar's own extdata folder: the files in user/, the format record in metadata.
    private val EXTDATA_REGEX = Regex("^extdata/([0-9a-fA-F]{8})/([0-9a-fA-F]{8})(/user)?$")
    private val HEX16_REGEX = Regex("^[0-9a-fA-F]{16}$")

    @Volatile
    private var instance: SaveSync? = null

    @Volatile
    private var titleNamesCache: Map<String, String>? = null

    private val playingNow = AtomicBoolean(false)

    /** Whether a 3DS game is open in this process. */
    val playing: Boolean get() = playingNow.get()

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

    /** Called when GameActivity finishes: releases the playing guard and schedules the upload job. */
    fun gameEnded(context: Context) {
        playingNow.set(false)
        get(context).afterExit(CONSOLE_ID)
    }

    private fun threeDsConsole(context: Context): SyncConsole {
        // Zakuro's FS service keeps ARCHIVE_SAVEDATA under <data_dir>/user/savedata/<TID_UPPER>/
        val user = File(File(context.filesDir, "data"), "user")
        return SyncConsole(
            id = CONSOLE_ID,
            label = "3DS",
            depth = 3,
            units = { remoteUnits ->
                threeDsUnits(user, remoteUnits).also { units ->
                    // Reads each game's extra data ID while its file is at hand, so the two are one group from the first sync.
                    units.values.filter { it.parentFile?.name == "savedata" }.forEach { SaveTransfer.units(context, it.name) }
                }
            },
            links = threeDsLinks(user) { SaveTransfer.knownExtdata(context) },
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

    /** Each save and extra data archive on either side, by its path in the synced folder, and where it is here. */
    internal fun threeDsUnits(user: File, remoteUnits: List<String>): Map<String, File> = linkedMapOf<String, File>().apply {
        fun add(dir: String, there: Map<String, String>, unit: (String) -> String) {
            val root = File(user, dir)
            // A folder that is only there as its .old copy still counts: reconciling puts it back.
            val here = root.listFiles().orEmpty().filter { it.isDirectory }.map { it.name.removeSuffix(".old").uppercase(Locale.ROOT) }
                .filter { HEX16_REGEX.matches(it) }
            // The synced folder's own spelling wins, so one save is never two units.
            for (id in here + (there.keys - here.toSet())) put(there[id] ?: unit(id), File(root, id))
        }
        fun ids(regex: Regex, suffix: String) = remoteUnits.mapNotNull { raw ->
            regex.matchEntire(raw)?.let { m -> (m.groupValues[1] + m.groupValues[2]).uppercase(Locale.ROOT) to raw + suffix }
        }.toMap()
        add("savedata", ids(UNIT_REGEX, "")) { id -> "${id.take(8)}/${id.drop(8)}/00000001".lowercase(Locale.ROOT) }
        add("extdata", ids(EXTDATA_REGEX, "/user")) { id -> "extdata/${id.take(8)}/${id.drop(8)}/user" }
    }

    /** [extdata] gives the extra data ID each known title uses, by title ID. */
    internal fun threeDsLinks(user: File, extdata: () -> Map<String, String>) = UnitLinks(
        group = { unit ->
            val id = EXTDATA_REGEX.matchEntire(unit)?.let { (it.groupValues[1] + it.groupValues[2]).uppercase(Locale.ROOT) }
            // Versions of a game can share extra data: it goes with the first one that has a save here.
            val owners = if (id == null) emptyList() else extdata().filterValues { it == id }.keys.sorted()
            val owner = owners.firstOrNull { File(user, "savedata/$it").isDirectory } ?: owners.firstOrNull()
            owner?.let { "${it.take(8)}/${it.drop(8)}/00000001".lowercase(Locale.ROOT) } ?: unit.takeIf { id != null }
                ?: unit.lowercase(Locale.ROOT)
        },
        record = { unit ->
            val save = UNIT_REGEX.matchEntire(unit)
            val extra = EXTDATA_REGEX.matchEntire(unit)
            when {
                save != null -> "$unit.metadata" to
                    File(user, "savedata/${(save.groupValues[1] + save.groupValues[2]).uppercase(Locale.ROOT)}.format")
                extra != null -> unit.removeSuffix("user") + "metadata" to
                    File(user, "extdata/${(extra.groupValues[1] + extra.groupValues[2]).uppercase(Locale.ROOT)}.format")
                else -> null
            }
        },
    )

    /** After a restore or import of [files] (save folders below data/user): see [SaveSync.replacedHere]. */
    fun savesReplaced(context: Context, files: Collection<File>) = get(context).run {
        replacedHere(CONSOLE_ID, files)
        afterExit(CONSOLE_ID)
    }

    internal fun lookupTitleName(tidUpper: String): String? {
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
