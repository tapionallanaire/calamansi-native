package org.calamansi.native3ds.emulation

import android.app.Application
import android.content.Context
import androidx.activity.ComponentActivity
import org.calamansi.native3ds.NativeBridge
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.home.Library
import org.calamansi.native3ds.home.LibraryBridge
import org.calamansi.native3ds.settings.Place
import org.calamansi.native3ds.settings.Scope
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.settings.Way
import org.calamansi.native3ds.settings.notInGame
import org.calamansi.native3ds.ui.EmulationPart
import org.calamansi.native3ds.ui.Route
import org.calamansi.native3ds.ui.RowAction
import org.calamansi.native3ds.ui.Toasts
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.ConcurrentHashMap

/** Why a game runs the way it does, as the game page says it. */
enum class Reason(val why: String) {
    /** No way to play it. The page offers another file. */
    ENCRYPTED("Its file is encrypted and can't be played. Use a decrypted copy."),
    CHOSEN("You chose emulation for this game."),
    CHOSEN_FOR_ALL("You chose emulation for all games."),
    NEVER_NATIVE("This game can't be played natively yet."),
    /** The page offers *Try native again*: [Emulation.tryNativeAgain]. */
    CRASHED("Native play stopped by itself last time."),
    /** A mod that changes code came on after the build. The page offers *Build again*, which takes it in. */
    MOD("The mod %s needs emulation."),
    /** The page offers *Rebuild*. */
    OUTDATED("The build is out of date."),
    /** The only copy is one that no build can be made from. */
    FORMAT("Native play needs a .3ds, .cci, .cxi or .cia file."),
    GOOD("Runs natively."),
    /** The page offers *Build for native play*, and *Play now with emulation* where that can be done. */
    NOT_BUILT("Not built yet."),
}

enum class Build { NONE, OUTDATED, GOOD }

class Decision(val way: Way, val reason: Reason, val why: String = reason.why)

/** What a game's way of playing depends on. [choice] and [choiceForAll] are the values of `game_route` and `route`. */
data class Facts(
    val canEmulate: Boolean,
    val canPlayNatively: Boolean,
    val choice: Int,
    val choiceForAll: Int,
    val crashed: Boolean,
    val build: Build,
    /** Every copy of it is encrypted, and no key helps. */
    val encrypted: Boolean = false,
    /** It has a file, and native play can be built from it. */
    val canBuild: Boolean = true,
    /** The mod that changes code and is not in the build, "" for none. */
    val codeMod: String = "",
)

/** The first that holds decides. [Way.NATIVE] without a good build leads to the build page, never to emulation in silence. */
fun decide(facts: Facts): Decision = with(facts) {
    val byBuild = when (build) {
        Build.GOOD -> Reason.GOOD
        Build.OUTDATED -> Reason.OUTDATED
        Build.NONE -> Reason.NOT_BUILT
    }
    when {
        encrypted -> Decision(Way.NATIVE, Reason.ENCRYPTED)
        !canPlayNatively -> Decision(if (canEmulate) Way.EMULATION else Way.NATIVE, Reason.NEVER_NATIVE)
        !canEmulate || choice == 1 -> Decision(Way.NATIVE, byBuild)
        choice == 2 -> Decision(Way.EMULATION, Reason.CHOSEN)
        choiceForAll == 2 -> Decision(Way.EMULATION, Reason.CHOSEN_FOR_ALL)
        build == Build.NONE && !canBuild -> Decision(Way.EMULATION, Reason.FORMAT)
        build == Build.NONE -> Decision(if (choiceForAll == 1) Way.EMULATION else Way.NATIVE, byBuild)
        build == Build.OUTDATED -> Decision(Way.EMULATION, byBuild)
        codeMod.isNotEmpty() -> Decision(Way.EMULATION, Reason.MOD, Reason.MOD.why.format(codeMod))
        crashed -> Decision(Way.EMULATION, Reason.CRASHED)
        else -> Decision(Way.NATIVE, byBuild)
    }
}

/** Native side: crates/ctr-android/src/emulation.rs. */
internal object EmulationBridge {
    init {
        System.loadLibrary("calamansi_native")
    }

    /** The names of [org.calamansi.native3ds.settings.Row.emulation] that work, as a JSON list. */
    external fun nativeEmulationFeatures(): String
}

/** Part 7 of the interface: how a game is run and why, and what emulation can do. */
object Emulation : EmulationPart {
    private const val CRASHED = "native_crashed_"

    private val works: Set<String> by lazy {
        try {
            JSONArray(EmulationBridge.nativeEmulationFeatures()).let { list -> (0 until list.length()).map(list::getString).toSet() }
        } catch (_: LinkageError) {
            emptySet() // a computer that runs the tests, without the app's library
        }
    }

    override fun features(): Set<String> = works

    override val ready: Set<String> get() = if (works.isEmpty()) emptySet() else setOf("route", "game_route")

    override val actions: Map<String, RowAction> = mapOf(
        "reset_emulation" to RowAction { act, tid, changed ->
            reset(SettingsStore.of(act), tid)
            Toasts.makeText(act, if (tid == null) "Emulation settings are back to normal." else "This game uses the emulation settings for all games.", 1).show()
            changed()
        },
        "pp_shader_name" to RowAction(EffectsSheet::says, { act, _ -> LibraryBridge.effects(act) != null }) { act, tid, changed -> EffectsSheet.show(act, tid, changed) },
        "included_mods" to RowAction({ act, tid -> tid?.let { IncludedMods.says(act, it) } }, { act, tid -> tid != null && IncludedMods.of(act, tid).isNotEmpty() }) { act, tid, changed ->
            if (tid != null) IncludedMods.show(act, tid, changed)
        },
        "emulation_folders" to RowAction { act, _, _ -> EmulationProvider.open(act) },
        "system_titles" to RowAction(fits = { act, _ -> act is ComponentActivity && notInGame(act) }) { act, _, changed -> EmulationFiles.installSystemTitle(act, changed) },
    )

    /** Takes away what was set in the Emulation section: for one game, or with a null [tid] for all games. */
    internal fun reset(store: SettingsStore, tid: String?) {
        for (row in SettingsTable.rows) {
            val here = row.section == SettingsTable.EMULATION && row.place != Place.Nowhere
            if (here && row.scope != if (tid == null) Scope.GAME else Scope.APP) store.set(row, tid, false, null)
        }
    }

    // ---- which way ----

    override fun routeFor(tid: String): Route = look(tid).let { Route(it.way, it.why) }

    /** [routeFor] with the reason as a value, for what a page offers beside it. */
    fun look(tid: String): Decision {
        val context = app
        val store = SettingsStore.of(context)
        val game = Library.find(tid)   // null in the game's process, which plays the way it was told
        // an update that came or went leaves the build as useless as another version of the app does
        val build = build(context, tid).let { if (it == Build.GOOD && game?.changed == true && game.codeMod.isEmpty()) Build.OUTDATED else it }
        return decide(
            Facts(
                canEmulate = works.isNotEmpty() && game?.encrypted != true,
                canPlayNatively = canPlayNatively(tid),
                choice = store.number("game_route", tid),
                choiceForAll = store.number("route"),
                // a build made after the crash gets its chance
                crashed = appPrefs(context).getLong(CRASHED + tid, 0) > manifest(context, tid).lastModified(),
                build = build,
                encrypted = game?.locked == true,
                canBuild = game == null || game.dumpPath.isNotEmpty() || game.playPath.isEmpty(),
                codeMod = game?.codeMod.orEmpty(),
            ),
        )
    }

    /** False for a game whose page has no "Play this game with". */
    fun canPlayNatively(tid: String): Boolean = GameKey.programId(tid) in native

    /** The titles with a profile, but those whose profile sends them to emulation. */
    private val native: Set<String> by lazy { nativeTitles(NativeBridge.nativeGetSupportedTitlesJson()) }

    internal fun nativeTitles(json: String): Set<String> {
        val list = JSONArray(json)
        return (0 until list.length()).map(list::getJSONObject).filter { it.optString("route") != "emulation" }
            .map { GameKey.programId(it.getString("title_id_hex")) }.toSet()
    }

    /** For the page of a game that [Reason.CRASHED] sends to emulation. */
    fun tryNativeAgain(context: Context, tid: String) = appPrefs(context).edit().remove(CRASHED + tid).apply()

    /** Native play of [tid] crashed or hung. Not for one the system ended to free memory, or the player closed. */
    fun nativeCrashed(context: Context, tid: String) = appPrefs(context).edit().putLong(CRASHED + tid, System.currentTimeMillis()).apply()

    // ---- a game's build ----

    private class Known(val written: Long, val build: Build)

    private val builds = ConcurrentHashMap<String, Known>()

    private fun manifest(context: Context, tid: String) = File(context.filesDir, "builds/$tid/manifest.json")

    /** Read again only when the build was made anew: a list of games asks for each tile. */
    private fun build(context: Context, tid: String): Build {
        val file = manifest(context, tid)
        val written = file.lastModified()
        if (written == 0L) return Build.NONE
        return builds[tid]?.takeIf { it.written == written }?.build
            ?: read(NativeBridge.nativeGetBuildManifestJson(file.parent!!)).also { builds[tid] = Known(written, it) }
    }

    /** [manifest]: what `nativeGetBuildManifestJson` answers. */
    internal fun read(manifest: String): Build {
        val json = if (manifest.isEmpty()) return Build.NONE else JSONObject(manifest)
        return when {
            json.has("outdated") -> Build.OUTDATED
            File(json.optString("library_path")).isFile -> Build.GOOD
            else -> Build.NONE
        }
    }

    /**
     * The seam asks about a title ID alone, from any screen of either process, and Android has no public way to the
     * application without one.
     */
    private val app: Application by lazy {
        Class.forName("android.app.ActivityThread").getMethod("currentApplication").invoke(null) as Application
    }
}
