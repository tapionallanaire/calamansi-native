package org.calamansi.native3ds.game

import android.app.Activity
import android.graphics.BitmapFactory
import android.graphics.drawable.BitmapDrawable
import org.calamansi.native3ds.DumpHeader
import org.calamansi.native3ds.Enhancement
import org.calamansi.native3ds.OptionsBridge
import org.calamansi.native3ds.PlayerOptions
import org.calamansi.native3ds.StateFiles
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.nativeAnswer
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Ui
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.text.DateFormat
import java.util.Date

/** A game's changes that come with the app, all in one list. Of the frame rates one is on, or none. */
internal object EnhancementsSheet {
    fun show(act: Activity, tid: String, changed: () -> Unit) {
        val prefs = appPrefs(act)
        val key = PlayerOptions.enhancementsKey(tid)
        val dump = GameFacts.dump(act, tid)
        val data = GameKey.dataDir(act, tid).path
        val chosen = prefs.getString(key, null)
        // the game's file is opened for it
        working(act, "Enhancements", stops = false, { Enhancement.list(OptionsBridge.nativeEnhancementsInDump(dump, data, chosen)) }) { list ->
            if (list.isEmpty()) return@working tell(act, "Enhancements", "There are none for this version of the game.")
            var all = list
            RowSheet(act, "Enhancements") {
                fun choose(names: String) {
                    prefs.edit().putString(key, names).apply()
                    val on = names.lines()
                    all = all.map { it.copy(on = it.name in on) }
                    draw()
                    changed()
                }
                val (rates, others) = all.partition { it.rate }
                if (rates.isNotEmpty()) {
                    section("Frame rate")
                    row("frame", "Original", "The game's own frame rate", tag = "Used".takeIf { rates.none { it.on } }) { choose(Enhancement.chooseOwnRate(all)) }
                    for (rate in rates) row("fast_forward", rate.label, rate.summary, tag = "Used".takeIf { rate.on }) { choose(Enhancement.choose(all, rate.name, true)) }
                }
                if (others.isNotEmpty()) {
                    if (rates.isNotEmpty()) section("Changes")
                    for (one in others) switch("star", one.label, one.summary, one.on) { on -> choose(Enhancement.choose(all, one.name, on)) }
                }
                if (prefs.contains(key)) {
                    section("This game")
                    row("undo", "Use the tested choice", "What works best with this game, as it was tested") {
                        prefs.edit().remove(key).apply()
                        close()
                        changed()
                        show(act, tid, changed)
                    }
                }
                note("Used from the game's next start.")
            }.show()
        }
    }
}

/** A game's cheat codes: on, off, new, from a file and away. During the game too, which takes them from its next frame on. */
internal object CheatSheet {
    private const val MAX_BYTES = 16 shl 20

    fun show(act: Activity, tid: String) {
        fun ask(request: JSONObject): JSONObject =
            nativeAnswer(OptionsBridge.nativeCheats(GameKey.dataDir(act, tid).path, GameKey.programId(tid), request.toString()))

        fun attempt(request: JSONObject): JSONObject? = try {
            ask(request)
        } catch (e: IOException) {
            toast(act, e.message.orEmpty())
            null
        }

        RowSheet(act, "Cheats") {
            val list = attempt(JSONObject().put("do", "list"))?.getJSONArray("cheats")
            val cheats = (0 until (list?.length() ?: 0)).map { list!!.getJSONObject(it) }
            if (cheats.isEmpty()) note("No cheats yet. Add a code, or import a file with codes for this game.")
            for (cheat in cheats) {
                val name = cheat.getString("name")
                if (cheat.isNull("unsupported")) {
                    switch("terminal", name, cheat.getString("notes"), cheat.getBoolean("on")) { on ->
                        attempt(JSONObject().put("do", "set").put("name", name).put("on", on))
                        draw()
                    }
                } else {
                    row("terminal", name, "Can't run here: ${cheat.getString("unsupported")}")
                }
            }
            section("Your cheats")
            row("add", "Add a cheat", "Action Replay and Gateway codes") {
                val fields = listOf(Field("Name"), Field("Code", hint = "00100000 00000063", most = 1 shl 16, code = true))
                ask(act, "Add a cheat", null, "Add", fields) { (name, code) ->
                    try {
                        ask(JSONObject().put("do", "add").put("name", name).put("code", code))
                        draw()
                        null
                    } catch (e: IOException) {
                        e.message
                    }
                }
            }
            if (Picks.fits(act)) {
                row("folder", "Import a file", "A cheat file for this game, or a JSON list of cheats for many") {
                    Picks.file(act) { uri ->
                        working(act, "Reading the cheats", stops = false, {
                            val text = (act.contentResolver.openInputStream(uri) ?: throw IOException("Cannot open the chosen file.")).use { input ->
                                val text = ByteArrayOutputStream()
                                val part = ByteArray(1 shl 16)
                                while (true) {
                                    val n = input.read(part)
                                    if (n < 0) break
                                    text.write(part, 0, n)
                                    if (text.size() > MAX_BYTES) throw IOException("That file is too large for a list of cheats.")
                                }
                                text.toString("UTF-8")
                            }
                            ask(JSONObject().put("do", "import").put("text", text)).getString("said")
                        }) {
                            toast(act, it)
                            draw()
                        }
                    }
                }
            }
            val mine = cheats.filter { it.getBoolean("mine") }.map { it.getString("name") }
            if (mine.isNotEmpty()) {
                row("trash", "Remove a cheat", "One you added or imported from a cheat file") {
                    Sheet(act).setTitle("Remove a cheat").setItems(mine.toTypedArray()) { _, i ->
                        attempt(JSONObject().put("do", "remove").put("name", mine[i]))
                        draw()
                    }.setNegativeButton("Cancel", null).show()
                }
            }
        }.show()
    }
}

/** Which file is the game. */
internal object DumpSheet {
    private val KINDS = setOf("3ds", "cci", "cxi", "cia", "app")

    fun show(act: Activity, tid: String, changed: () -> Unit) {
        val prefs = appPrefs(act)
        working(act, "Looking for copies", stops = false, { copies(prefs.all, GameKey.programId(tid)) }) { copies ->
            fun use(path: String): String? {
                val file = File(path)
                if (!file.isFile) return "There is no file at $path."
                val holds = DumpHeader.titleId(file)
                val other = holds?.takeIf { it != GameKey.programId(tid) }?.let(GameFacts::known)
                if (other != null) return "That file is $other."
                prefs.edit().putString("dump_$tid", path).apply()
                Seams.home.rescan(act)
                changed()
                return null
            }
            RowSheet(act, "Dump to use") {
                val now = GameFacts.dump(act, tid)
                fun choose(path: String) = use(path)?.let { toast(act, it) } ?: draw()
                val all = (listOf(now).filter { it.isNotEmpty() } + copies).distinct()
                if (all.isEmpty()) note("The game's file was not found. Choose it on your storage: .3ds, .cci, .cxi or .cia.")
                for (path in all) {
                    val file = File(path)
                    row("cartridge", file.name, file.parent, tag = "Used".takeIf { path == now }) { choose(path) }
                }
                section("Another file")
                if (Picks.fits(act)) {
                    row("folder", "Choose a file", ".3ds, .cci, .cxi or .cia") {
                        Picks.file(act) { uri ->
                            val path = Picks.pathOf(uri)
                            if (path == null) toast(act, "Only files on this device or its memory card can be used.") else choose(path)
                        }
                    }
                }
                row("terminal", "Type where it is", "For a file the picker can't reach") {
                    ask(act, "Type where it is", null, "Use", listOf(Field("Path", now, "/storage/…/Game.3ds", most = 4096))) { (path) -> use(path).also { if (it == null) draw() } }
                }
            }.show()
        }
    }

    /** Files with this game in the folders the player's games are in. */
    fun copies(prefs: Map<String, *>, programId: String): List<String> =
        prefs.filterKeys { it.startsWith("dump_") }.values.mapNotNull { (it as? String)?.let(::File)?.parentFile }.distinct()
            .flatMap { it.listFiles().orEmpty().toList() }
            .filter { it.isFile && it.extension.lowercase() in KINDS && DumpHeader.titleId(it) == programId }
            .map { it.path }.sorted()
}

/** The exact moments saved in a game. They are loaded from the game's own menu. */
internal object MomentsSheet {
    fun show(act: Activity, tid: String, changed: () -> Unit) {
        val files = StateFiles(GameKey.dataDir(act, tid), tid)
        RowSheet(act, "Saved moments") {
            val slots = GameHolds.moments(act, tid)
            note(if (slots.isEmpty()) "There are none." else "Load one from the menu of the running game. Each works only in the way of playing it was made in.")
            for (slot in slots) {
                val entry = files.slot(slot)
                val name = if (slot == StateFiles.QUICK) "Quick save" else "Moment $slot"
                val at = DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT).format(Date(entry.state.lastModified()))
                val row = row("history", name, at, "Select to delete it") {
                    Ui.confirmDanger(act, "Delete this moment?", "$name from $at is gone for good. The game's own save stays.", "Delete") {
                        if (!files.delete(slot)) toast(act, "It could not be deleted.")
                        draw()
                        changed()
                    }
                }
                // the picture of the game in place of the row's drawing; small, so it is read small
                val picture = BitmapFactory.decodeFile(entry.picture.path, BitmapFactory.Options().apply { inSampleSize = 4 })
                if (picture != null) {
                    row.tile.foreground = null
                    row.tile.background = BitmapDrawable(act.resources, picture)
                    row.tile.layoutParams = row.tile.layoutParams.apply { width = Ui.dp(act, 80f); height = Ui.dp(act, 48f) }
                }
            }
        }.show()
    }
}
