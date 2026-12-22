package org.calamansi.native3ds.content

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.text.format.Formatter
import android.util.Log
import android.widget.LinearLayout
import android.widget.TextView
import org.calamansi.native3ds.CalamansiTheme
import org.calamansi.native3ds.GameSession
import org.calamansi.native3ds.game.Field
import org.calamansi.native3ds.game.RowSheet
import org.calamansi.native3ds.game.Working
import org.calamansi.native3ds.game.ask
import org.calamansi.native3ds.game.confirm
import org.calamansi.native3ds.game.tell
import org.calamansi.native3ds.game.toast
import org.calamansi.native3ds.game.working
import org.calamansi.native3ds.textures.PackMerge
import org.calamansi.native3ds.textures.TexturePackManager
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Ui
import java.io.File
import java.io.IOException
import java.util.concurrent.Executors

/** A game's update, DLC, mods and ROM hacks: what it has, adding to it, switching it off and taking it out. */
object ContentSheet {
    /** [key] as [GameKey] makes it. */
    class Game(val key: String, val name: String, val productCode: String, val dumpPath: String, val buildDir: File)

    enum class Part(val title: String) { ALL("Update, DLC and mods"), CONTENT("Updates and DLC"), MODS("Mods") }

    private const val TAG = "CalamansiNative"
    private val io = Executors.newSingleThreadExecutor()

    /** The row that opens the sheet. What the game has is read off the main thread: an update's code is hashed for it. */
    fun row(activity: Activity, key: String, buildDir: File, open: () -> Unit): LinearLayout {
        val row = CalamansiTheme.settingRow(activity, "Update, DLC and mods", "Checking…", "OPEN", open)
        val sub = (row.getChildAt(0) as LinearLayout).getChildAt(1) as TextView
        io.execute {
            val text = runCatching { summary(activity, key, buildDir) }.getOrElse {
                Log.w(TAG, "content of $key", it)
                "Its list can't be read"
            }
            activity.runOnUiThread { sub.text = text }
        }
        return row
    }

    private fun summary(context: Context, key: String, buildDir: File): String {
        val status = ContentBridge.status(context, key, buildDir)
        status.error?.let { return it }
        val mods = ModManager.list(GameKey.modsDir(context, key))
        val has = listOfNotNull(
            status.update?.let { "Update ${it.version}" },
            status.dlc.size.takeIf { it > 0 }?.let { "$it DLC" },
            mods.size.takeIf { it > 0 }?.let { "${mods.count(ModManager.Mod::enabled)} of $it mods on" },
        )
        return (if (has.isEmpty()) "None yet" else has.joinToString(", ")) + if (status.rebuild) ", build it again" else ""
    }

    /** Runs [start] when the game can start with what it has, else says why not or offers the build it needs. */
    fun beforeLaunch(activity: Activity, key: String, name: String, buildDir: File, rebuild: () -> Unit, start: () -> Unit) {
        val mods = GameKey.modsDir(activity, key)
        if (!mods.exists() && !GameKey.contentDir(activity, key).exists()) return start()
        working(activity, name, job = { state ->
            ModManager.repair(mods)
            // a texture pack left unfinished is no reason not to play
            runCatching { PackMerge.recover(TexturePackManager.activeDir(activity, key)) }.onFailure { Log.w(TAG, "texture pack of $key", it) }
            ContentBridge.status(activity, key, buildDir).takeIf { !state.cancelled }
        }) { status ->
            when {
                status == null -> Unit
                status.error != null -> tell(activity, name, status.error)
                !status.rebuild -> start()
                else -> Sheet(activity)
                    .setTitle("Build $name again?")
                    .setMessage("Its update or a mod that changes its code was added, switched or removed since it was built. It has to be built again before it can start.")
                    .setPositiveButton("Build again") { _, _ -> rebuild() }
                    .setNegativeButton("Not now", null)
                    .show()
            }
        }
    }

    private class Held(val status: ContentBridge.Status, val mods: List<ModManager.Mod>)

    fun show(
        activity: Activity,
        game: Game,
        busy: () -> Boolean,
        pathOf: (Uri) -> String?,
        pick: ((Uri) -> Unit) -> Unit,
        onChanged: () -> Unit,
        part: Part = Part.ALL,
    ) {
        val key = game.key
        val mods = GameKey.modsDir(activity, key)
        fun read(): Held {
            ModManager.repair(mods)
            return Held(ContentBridge.status(activity, key, game.buildDir), ModManager.list(mods))
        }
        working(activity, part.title, job = { state -> read().takeIf { !state.cancelled } }) { first ->
            if (first != null) Open(activity, game, first, ::read, busy, pathOf, pick, onChanged, part).show()
        }
    }

    /** The sheet and what it does. */
    private class Open(
        val activity: Activity,
        val game: Game,
        var held: Held,
        val read: () -> Held,
        val busy: () -> Boolean,
        val pathOf: (Uri) -> String?,
        val pick: ((Uri) -> Unit) -> Unit,
        val onChanged: () -> Unit,
        val part: Part,
    ) {
        val key = game.key
        val mods = GameKey.modsDir(activity, key)
        val sheet = RowSheet(activity, part.title) { fill() }

        fun show() { sheet.show() }

        /** For what must wait for a running build of the game: it reads these files. */
        fun free(action: () -> Unit) {
            if (busy()) {
                toast(activity, "${game.name} is being built. Wait until it is done.")
                sheet.draw() // a switch goes back
            } else {
                action()
            }
        }

        fun <T> change(title: String, job: (Working) -> T, done: (T) -> Unit = {}) {
            // what there is now is read either way: a job that failed or was stopped may have done a part
            working(activity, title, job = { state -> Triple(runCatching { job(state) }, state, read()) }) { (result, state, now) ->
                held = now
                sheet.draw()
                onChanged()
                result.onSuccess(done).onFailure {
                    Log.w(TAG, title, it)
                    if (!state.cancelled) tell(activity, "That didn't work", it.message ?: it.toString())
                }
            }
        }

        fun RowSheet.fill() {
            val status = held.status
            (status.error ?: "Build the game again to use what changed in its code.".takeIf { status.rebuild })?.let(::warn)
            if (part != Part.MODS) content(status)
            if (part != Part.CONTENT) {
                modRows()
                hacks()
            }
        }

        fun RowSheet.content(status: ContentBridge.Status) {
            fun add() = pick { uri ->
                change("Adding to ${game.name}", { state ->
                    withFile(uri, GameKey.contentDir(activity, key), state) { file, name ->
                        state.say("Checking $name…")
                        ContentBridge.add(activity, key, file, name)
                    }
                })
            }
            section("Update")
            val update = status.update
            if (update == null) {
                row("add", "Add an update", "The update's .cia, dumped from your console") { free(::add) }
            } else {
                row("update", "Update ${update.version}", update.name, "Select to remove it") {
                    free {
                        confirm(activity, "Remove the update?", "Saves made with it may not load without it. Your file stays where it is.", "Remove") {
                            change("Removing the update", { ContentBridge.removeUpdate(activity, key) })
                        }
                    }
                }
            }
            section("DLC")
            status.dlc.forEachIndexed { index, dlc ->
                row("dlc", "DLC ${dlc.version}", dlc.name, "Select to remove it") {
                    free {
                        confirm(activity, "Remove this DLC?", "Your file stays where it is.", "Remove") {
                            change("Removing the DLC", { ContentBridge.removeDlc(activity, key, index) })
                        }
                    }
                }
            }
            row("add", "Add DLC", "A .cia with DLC. A game can have several.") { free(::add) }
            section("Encrypted files")
            val keys = ContentBridge.keysFile(activity)
            row(
                "key",
                "Console keys",
                if (keys.isFile) "Added" else "Not added",
                "Encrypted .cia files are opened here with the aes_keys.txt of your own console. Decrypted ones need no keys.",
            ) {
                free { pick { uri -> change("Reading the keys", { keys.writeText(readKeys(uri)) }) } }
            }
        }

        fun readKeys(uri: Uri): String {
            val text = activity.contentResolver.openInputStream(uri)?.use { input ->
                val head = ByteArray(256 * 1024)
                var size = 0
                while (size < head.size) {
                    val n = input.read(head, size, head.size - size)
                    if (n < 0) break
                    size += n
                }
                String(head, 0, size, Charsets.UTF_8)
            }.orEmpty()
            if (!Regex("(?im)^\\s*(slot0x[0-9a-f]{2}keyx|generator|common\\d)\\s*=\\s*[0-9a-f]{32}\\s*$").containsMatchIn(text)) {
                throw IOException("That file is not an aes_keys.txt.")
            }
            return text
        }

        fun RowSheet.modRows() {
            section(if (part == Part.ALL) "Mods" else "Your mods")
            for (mod in held.mods) {
                val size = Formatter.formatShortFileSize(activity, mod.bytes)
                switch("mods", mod.name, "${mod.files} files, $size${if (mod.changesCode) ", changes the game's code" else ""}", mod.enabled) { on ->
                    free { change("Changing the mods", { ModManager.setEnabled(mods, mod.name, on) }) }
                }
            }
            fun notes(found: List<String>) { if (found.isNotEmpty()) tell(activity, "Added", found.joinToString("\n")) }
            row("add", "Add a mod", "A .zip or .7z with romfs, exefs or code patches, or a single file of the game's") {
                free {
                    pick { uri ->
                        change("Adding the mod", { state ->
                            withFile(uri, File(activity.cacheDir, "mods"), state) { file, name -> import(file, name, state) }
                        }, ::notes)
                    }
                }
            }
            val gameId = ModSearch.gameId(key)
            if (gameId != null) {
                row("search", "Find mods", "Looks on GameBanana") {
                    free {
                        search(gameId, "", 1) { mod ->
                            chooseFile(mod) { offered ->
                                change("Adding ${mod.name}", { state ->
                                    val file = File(activity.cacheDir, "mods/${offered.id}.bin")
                                    try {
                                        TexturePackManager.downloadFile(offered.downloadUrl, file, offered.md5, state::cancelled, state::progress)
                                        import(file, "${mod.name}.${offered.name.substringAfterLast('.')}", state)
                                    } finally {
                                        file.delete()
                                    }
                                }, ::notes)
                            }
                        }
                    }
                }
            }
            if (held.mods.isNotEmpty()) {
                row("trash", "Remove a mod", "Deletes its files from the app") {
                    val names = held.mods.map { it.name }
                    free {
                        Sheet(activity).setTitle("Remove a mod").setItems(names.toTypedArray()) { _, i ->
                            confirm(activity, "Remove ${names[i]}?", "Its files are deleted from the app.", "Remove") {
                                change("Removing ${names[i]}", { ModManager.remove(mods, names[i]) })
                            }
                        }.setNegativeButton("Cancel", null).show()
                    }
                }
            }
        }

        fun import(file: File, name: String, state: Working): List<String> {
            state.say("Reading $name…")
            return ModManager.import(
                mods, file, name, GameKey.programId(key), game.productCode,
                romFiles = {
                    if (!File(game.dumpPath).isFile) throw IOException("This mod's files can be placed only by the game's own: choose the game's file first.")
                    ContentBridge.romFiles(ContentBridge.gameFile(activity, key, File(game.dumpPath)))
                },
                cancelled = state::cancelled,
                onProgress = state::progress,
            )
        }

        fun RowSheet.hacks() {
            section("ROM hacks")
            if (GameKey.isHack(key)) {
                note("A game of its own, made from the original's file. Its saves are kept apart and are not part of Save Sync.")
                row("trash", "Remove ${game.name}", "Deletes its files, its saves and its build") {
                    free {
                        // it would write its saves again, or lose them halfway
                        if (GameSession.playing(activity)) return@free toast(activity, "Close the running game first.")
                        Ui.confirmDanger(activity, "Remove ${game.name}?", "Its saves are deleted too. The original game stays.", "Remove") {
                            working(activity, "Removing ${game.name}", stops = false, { RomHacks.remove(activity, key) }) {
                                close()
                                onChanged()
                            }
                        }
                    }
                }
                return
            }
            val setUp = RomHacks.installed(activity)
            fun added(newKey: String, name: String) {
                onChanged()
                close()
                val hack = Game(newKey, name, game.productCode, game.dumpPath, File(activity.filesDir, "builds/$newKey"))
                show(activity, hack, { false }, pathOf, pick, onChanged)
            }
            for (hack in RomHacks.knownFor(key)) {
                if ("${hack.baseId}-${hack.key}" in setUp) continue
                val needs = if (hack.needsUpdate > 0) "Needs the game's update and the hack's files" else "Needs the hack's files"
                row("addons", hack.name, "$needs. Plays beside the original.") {
                    free { working(activity, "Setting up ${hack.name}", stops = false, { RomHacks.add(activity, hack) }) { added(it, hack.name) } }
                }
            }
            row("add", "Add a ROM hack", "Plays beside the original, with its own saves and settings") {
                free {
                    ask(activity, "New ROM hack of ${game.name}", null, "Set up", listOf(Field("Name", hint = "Name of the ROM hack"))) { (name) ->
                        if (name.isEmpty()) return@ask "Give it a name."
                        working(activity, "Setting up $name", stops = false, { RomHacks.add(activity, key, name) }) { added(it, name) }
                        null
                    }
                }
            }
        }

        fun search(gameId: Long, query: String, page: Int, chosen: (TexturePackManager.GbMod) -> Unit) {
            working(activity, "Searching GameBanana", job = { it.unlessStopped(ModSearch.search(gameId, query, page)) }) { found ->
                val labels = found.map { "${it.name}\n${listOf(it.author, it.category).filter(String::isNotBlank).joinToString(", ")}" }
                val more = if (found.isEmpty()) emptyList() else listOf("More")
                Sheet(activity)
                    .setTitle(if (found.isEmpty()) "No mods found" else "Mods for ${game.name}")
                    .setItems((labels + more).toTypedArray()) { _, which -> if (which < found.size) chosen(found[which]) else search(gameId, query, page + 1, chosen) }
                    .setPositiveButton("Search") { _, _ ->
                        ask(activity, "Search GameBanana", null, "Search", listOf(Field("Words", query))) { (words) -> search(gameId, words, 1, chosen); null }
                    }
                    .setNegativeButton("Close", null)
                    .show()
            }
        }

        fun chooseFile(mod: TexturePackManager.GbMod, chosen: (TexturePackManager.GbFile) -> Unit) {
            working(activity, mod.name, job = { it.unlessStopped(TexturePackManager.fetchGameBananaFiles(mod.id).first) }) { files ->
                val dialog = Sheet(activity).setTitle(mod.name)
                    .setNeutralButton("Its page") { _, _ ->
                        runCatching { activity.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse("https://gamebanana.com/mods/${mod.id}"))) }
                    }
                    .setNegativeButton("Cancel", null)
                if (files.isEmpty()) {
                    dialog.setMessage("It has no .zip or .7z to download here.")
                } else {
                    dialog.setItems(files.map { "${it.name} (${Formatter.formatShortFileSize(activity, it.size)})" }.toTypedArray()) { _, which -> chosen(files[which]) }
                }
                dialog.show()
            }
        }

        fun <T> withFile(uri: Uri, copyTo: File, state: Working, use: (File, String) -> T): T {
            pathOf(uri)?.let(::File)?.takeIf { it.isFile && it.canRead() }?.let { return use(it, it.name) }
            val (copy, name) = TexturePackManager.copyUriToCache(activity, uri, state::cancelled, state::progress)
            copyTo.mkdirs()
            val file = File(copyTo, "incoming.${name.substringAfterLast('.', "bin").filter(Char::isLetterOrDigit)}")
            try {
                file.delete()
                if (!copy.renameTo(file)) throw IOException("Cannot keep $name")
                return use(file, name)
            } finally {
                copy.delete()
                file.delete()
            }
        }
    }
}
