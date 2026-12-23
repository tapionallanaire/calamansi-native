package org.calamansi.native3ds.emulation

import android.app.Activity
import org.calamansi.native3ds.BottomDisplayHelper
import org.calamansi.native3ds.game.RowSheet
import org.calamansi.native3ds.game.confirm
import org.calamansi.native3ds.game.working
import org.calamansi.native3ds.home.LibraryBridge
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.ui.Sheet
import org.json.JSONArray
import java.io.IOException
import java.util.concurrent.ConcurrentHashMap

/**
 * "Screen effect": one of RetroArch's shader presets, which are downloaded once for all games. The row keeps the preset's
 * path in their folder, "" for none.
 */
internal object EffectsSheet {
    private const val PACK = "RetroArch's collection has effects that look like old televisions, handhelds and more. It is a download of about 55 MB."
    private val row get() = SettingsTable["pp_shader_name"]

    fun says(act: Activity, tid: String?): String = (SettingsStore.of(act).value(row, tid) as String).ifEmpty { null }?.let(::name) ?: "None"

    /** "crt/shaders/crt-royale.slangp" is "crt-royale" to a player. */
    internal fun name(preset: String) = preset.substringAfterLast('/').removeSuffix(".slangp")

    /** By the kind that the pack sorts them in, both in its order, those of no kind last. */
    internal fun kinds(presets: List<String>): Map<String, List<String>> = presets.sortedBy { '/' !in it }.groupBy { it.substringBefore('/', "Others") }

    fun show(act: Activity, tid: String?, changed: () -> Unit) {
        val store = SettingsStore.of(act)
        fun choose(preset: String?) {
            store.set(row, tid, false, preset)
            changed()
        }
        val presets = LibraryBridge.effects(act).orEmpty()
        val now = store.value(row, tid) as String
        RowSheet(act, row.name) {
            fun used(it: Boolean) = "Used".takeIf { _ -> it }
            if (tid != null) {
                val above = (store.value(row) as String).let { if (it.isEmpty()) "None" else name(it) }
                row("settings", "Same as Settings", above, tag = used(!store.isSet(row, tid, false))) { choose(null); close() }
            }
            row("close", "None", "The picture as it is.", tag = used(now.isEmpty() && (tid == null || store.isSet(row, tid, false)))) { choose(""); close() }
            if (presets.isEmpty()) {
                note("There are no effects here yet.")
                row("download", "Get effects", PACK) { close(); download(act) { show(act, tid, changed) } }
                return@RowSheet
            }
            section("Effects")
            for ((kind, some) in kinds(presets)) row("crt", kind, if (some.size == 1) "1 effect" else "${some.size} effects", tag = used(now in some)) {
                Sheet(act).setTitle(kind).setSingleChoiceItems(some.map(::name).toTypedArray(), some.indexOf(now)) { dialog, which ->
                    dialog.dismiss()
                    choose(some[which])
                    close()
                }.setNegativeButton("Cancel", null).show()
            }
            note("An effect with many steps can make a game slow.")
        }.show()
    }

    private fun download(act: Activity, done: () -> Unit) = confirm(act, "Download the effects?", PACK, "Download") {
        working(act, "Screen effects", job = { state ->
            LibraryBridge.following({ state.progress(it / 10, "Getting the effects…") }, { state.cancelled }) {
                LibraryBridge.downloadEffects(act)?.let { throw IOException("The effects could not be downloaded: $it") }
            }
        }) { done() }
    }
}

/** "Included mods": the changes for emulation that come with the app. The row keeps the names of those that are on, joined by "+". */
internal object IncludedMods {
    /** [rate]: gives a frame rate, of which one can be on. [clashes] are the [id]s of those that can't be on with it. */
    class Mod(val id: String, val name: String, val about: String, val credit: String, val version: String, val rate: Boolean, val clashes: Set<String>, val refresh: Int)

    private val row get() = SettingsTable["included_mods"]
    private val known = ConcurrentHashMap<String, List<Mod>>()

    /** They come with the app, so they are looked up once for each game. */
    fun of(act: Activity, tid: String): List<Mod> = known.getOrPut(tid) { read(LibraryBridge.includedMods(act, tid)) }

    internal fun read(json: String): List<Mod> = JSONArray(json).let { list ->
        (0 until list.length()).map(list::getJSONObject).map { mod ->
            val clashes = mod.getJSONArray("clashes").let { ids -> (0 until ids.length()).map(ids::getString).toSet() }
            Mod(mod.getString("id"), mod.getString("name"), mod.getString("about"), mod.getString("credit"), mod.getString("version"), mod.getBoolean("rate"), clashes, mod.getInt("refresh"))
        }
    }

    private fun on(act: Activity, tid: String) = (SettingsStore.of(act).value(row, tid) as String).split('+').filter { it.isNotEmpty() }

    fun says(act: Activity, tid: String): String = on(act, tid).let { on -> of(act, tid).filter { it.id in on }.joinToString(", ") { it.name } }.ifEmpty { "None" }

    /** What is on after [mod] was turned on or off: what can't be on with it goes. The frame rate comes first, as the emulation has it. */
    internal fun choose(mods: List<Mod>, on: Collection<String>, mod: Mod, turnOn: Boolean): String {
        val now = if (turnOn) on.filter { it !in mod.clashes } + mod.id else on - mod.id
        return mods.filter { it.id in now }.sortedBy { !it.rate }.joinToString("+") { it.id }
    }

    fun show(act: Activity, tid: String, changed: () -> Unit) {
        val mods = of(act, tid)
        val most = BottomDisplayHelper.displayOf(act)?.supportedModes?.maxOf { it.refreshRate } ?: 60f
        RowSheet(act, row.name) {
            val on = on(act, tid)
            fun set(value: String) {
                SettingsStore.of(act).set(row, tid, false, value)
                changed()
                draw()
            }
            fun about(mod: Mod) = listOfNotNull(
                mod.about,
                "For version ${mod.version}.".takeIf { mod.version.isNotEmpty() },
                "This screen shows only every other of its pictures.".takeIf { mod.refresh > 1 && most < 119f },
                mod.credit.ifEmpty { null },
            ).joinToString(" ")
            val (rates, others) = mods.partition { it.rate }
            if (rates.isNotEmpty()) {
                section("Frame rate")
                row("frame", "Original", "The game's own frame rate.", tag = "Used".takeIf { rates.none { it.id in on } }) {
                    set(others.filter { it.id in on }.joinToString("+") { it.id })
                }
                for (one in rates) row("fast_forward", one.name, about(one), tag = "Used".takeIf { one.id in on }) { set(choose(mods, on, one, true)) }
            }
            if (others.isNotEmpty()) {
                section("Changes")
                for (one in others) switch("star", one.name, about(one), one.id in on) { set(choose(mods, on, one, it)) }
            }
            note("Used from the game's next start. A mod that doesn't fit your version of the game stays off, and the game says so.")
        }.show()
    }
}
