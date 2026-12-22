package org.calamansi.native3ds.content

import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.content.Intent
import android.graphics.Typeface
import android.net.Uri
import android.text.format.Formatter
import android.util.Log
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import org.calamansi.native3ds.CalamansiTheme
import org.calamansi.native3ds.textures.PackMerge
import org.calamansi.native3ds.textures.TexturePackManager
import java.io.File
import java.io.IOException
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/** A game's update, DLC, mods and ROM hacks: what it has, adding to it, switching it off and taking it out. */
object ContentSheet {
    /** [key] as [GameKey] makes it. */
    class Game(val key: String, val name: String, val productCode: String, val dumpPath: String, val buildDir: File)

    private const val TAG = "CalamansiNative"
    private val io = Executors.newSingleThreadExecutor()

    /** The row that opens the sheet. What the game has is read off the main thread: an update's code is hashed for it. */
    fun row(activity: Activity, key: String, buildDir: File, open: () -> Unit): LinearLayout {
        val row = CalamansiTheme.settingRow(activity, "Update, DLC & Mods", "Checking…", "OPEN", open)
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
        return (if (has.isEmpty()) "None yet" else has.joinToString(" • ")) + if (status.rebuild) " • Rebuild needed" else ""
    }

    /** Runs [start] when the game can start with what it has, else says why not or offers the rebuild it needs. */
    fun beforeLaunch(activity: Activity, key: String, name: String, buildDir: File, rebuild: () -> Unit, start: () -> Unit) {
        val mods = GameKey.modsDir(activity, key)
        if (!mods.exists() && !GameKey.contentDir(activity, key).exists()) return start()
        work(activity, name, { cancelled, _ ->
            ModManager.repair(mods)
            // a texture pack left unfinished is no reason not to play
            runCatching { PackMerge.recover(TexturePackManager.activeDir(activity, key)) }.onFailure { Log.w(TAG, "texture pack of $key", it) }
            ContentBridge.status(activity, key, buildDir).takeIf { !cancelled.get() }
        }) { status ->
            when {
                status == null -> Unit
                status.error != null -> tell(activity, name, status.error)
                !status.rebuild -> start()
                else -> AlertDialog.Builder(activity)
                    .setTitle("Rebuild $name?")
                    .setMessage("Its update or a mod that changes its code was added, switched or removed since it was built. It has to be built again before it can start.")
                    .setPositiveButton("Rebuild") { _, _ -> rebuild() }
                    .setNegativeButton("Not now", null)
                    .show()
            }
        }
    }

    fun show(
        activity: Activity,
        game: Game,
        busy: () -> Boolean,
        pathOf: (Uri) -> String?,
        pick: ((Uri) -> Unit) -> Unit,
        onChanged: () -> Unit,
    ) = work(activity, game.name, { cancelled, _ ->
        val mods = GameKey.modsDir(activity, game.key)
        ModManager.repair(mods)
        (ContentBridge.status(activity, game.key, game.buildDir) to ModManager.list(mods)).takeIf { !cancelled.get() }
    }) { read -> if (read != null) show(activity, game, read.first, read.second, busy, pathOf, pick, onChanged) }

    private fun show(
        activity: Activity,
        game: Game,
        status: ContentBridge.Status,
        installed: List<ModManager.Mod>,
        busy: () -> Boolean,
        pathOf: (Uri) -> String?,
        pick: ((Uri) -> Unit) -> Unit,
        onChanged: () -> Unit,
    ) {
        val key = game.key
        val mods = GameKey.modsDir(activity, key)
        val list = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            background = CalamansiTheme.roundRect(activity, CalamansiTheme.SURFACE, CalamansiTheme.STROKE, 18, 1)
            val pad = CalamansiTheme.dp(activity, 16)
            setPadding(pad, pad, pad, pad)
        }
        val dialog = AlertDialog.Builder(activity).setView(ScrollView(activity).apply { addView(list) }).create()
        dialog.window?.setBackgroundDrawableResource(android.R.color.transparent)

        fun text(value: String, color: Int, size: Float, bold: Boolean = false) = list.addView(
            TextView(activity).apply {
                text = value
                setTextColor(color)
                textSize = size
                if (bold) typeface = Typeface.DEFAULT_BOLD
                setPadding(0, CalamansiTheme.dp(activity, 4), 0, CalamansiTheme.dp(activity, 6))
            },
        )
        fun section(value: String) = text(value, CalamansiTheme.LIME, 11f, bold = true)
        fun again() = show(activity, game, busy, pathOf, pick, onChanged)

        /** A row whose action waits for a running build of the game: it reads these files. */
        fun row(title: String, sub: String, badge: String?, action: () -> Unit) = list.addView(
            CalamansiTheme.settingRow(activity, title, sub, badge) {
                if (busy()) {
                    Toast.makeText(activity, "${game.name} is being built. Wait until it is done.", Toast.LENGTH_LONG).show()
                } else {
                    dialog.dismiss()
                    action()
                }
            },
        )

        fun <T> change(title: String, block: (AtomicBoolean, (String) -> Unit) -> T, done: (T) -> Unit = {}) =
            work(activity, title, block) {
                done(it)
                onChanged()
                again()
            }

        fun confirm(title: String, message: String, button: String, block: () -> Unit) = AlertDialog.Builder(activity)
            .setTitle(title)
            .setMessage(message)
            .setPositiveButton(button) { _, _ -> block() }
            .setNegativeButton("Cancel") { _, _ -> again() }
            .show()

        text("Update, DLC & Mods", CalamansiTheme.TEXT_PRIMARY, 18f, bold = true)
        text(game.name, CalamansiTheme.TEXT_SECONDARY, 12f)
        (status.error ?: "Rebuild the game to use what changed in its code.".takeIf { status.rebuild })?.let { text(it, CalamansiTheme.CITRUS_GOLD, 12.5f) }

        section("UPDATE & DLC")
        fun addContent() = pick { uri ->
            change("Adding to ${game.name}", { cancelled, say ->
                withFile(activity, uri, pathOf, GameKey.contentDir(activity, key), cancelled, say) { file, name ->
                    say("Checking $name…")
                    ContentBridge.add(activity, key, file, name)
                }
            })
        }
        val update = status.update
        if (update == null) {
            row("Game update", "Pick the update's .cia, dumped from your console", "ADD", ::addContent)
        } else {
            row("Update ${update.version}", update.name, "REMOVE") {
                confirm("Remove the update?", "Saves made with it may not load without it. Your file stays where it is.", "Remove") {
                    change("Removing the update", { _, _ -> ContentBridge.removeUpdate(activity, key) })
                }
            }
        }
        status.dlc.forEachIndexed { index, dlc ->
            row("DLC ${dlc.version}", dlc.name, "REMOVE") {
                confirm("Remove this DLC?", "Your file stays where it is.", "Remove") {
                    change("Removing the DLC", { _, _ -> ContentBridge.removeDlc(activity, key, index) })
                }
            }
        }
        row("Add DLC", "Pick a DLC .cia; a game can have several", "ADD", ::addContent)
        val keys = ContentBridge.keysFile(activity)
        row(
            "Console keys",
            "Encrypted .cia files are decrypted here with the aes_keys.txt of your own console. Decrypted ones need no keys.",
            if (keys.isFile) "ADDED" else "ADD",
        ) {
            pick { uri ->
                change("Reading the keys", { _, _ ->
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
                    keys.writeText(text)
                })
            }
        }

        section("MODS")
        for (mod in installed) {
            val size = Formatter.formatShortFileSize(activity, mod.bytes)
            row(mod.name, "${mod.files} files • $size${if (mod.changesCode) " • changes the game's code" else ""}", if (mod.enabled) "ON" else "OFF") {
                AlertDialog.Builder(activity)
                    .setTitle(mod.name)
                    .setItems(arrayOf(if (mod.enabled) "Switch off" else "Switch on", "Remove")) { _, which ->
                        if (which == 0) {
                            change("Changing the mods", { _, _ -> ModManager.setEnabled(mods, mod.name, !mod.enabled) })
                        } else {
                            confirm("Remove ${mod.name}?", "Its files are deleted from the app.", "Remove") {
                                change("Removing ${mod.name}", { _, _ -> ModManager.remove(mods, mod.name) })
                            }
                        }
                    }
                    .setNegativeButton("Cancel") { _, _ -> again() }
                    .show()
            }
        }
        fun import(file: File, name: String, cancelled: AtomicBoolean, say: (String) -> Unit): List<String> {
            say("Reading $name…")
            return ModManager.import(
                mods, file, name, GameKey.programId(key), game.productCode,
                romFiles = {
                    if (!File(game.dumpPath).isFile) throw IOException("This mod's files can be placed only by the game's own: pick the game's dump first.")
                    ContentBridge.romFiles(ContentBridge.gameFile(activity, key, File(game.dumpPath)))
                },
                cancelled = cancelled::get,
            ) { _, message -> say(message) }
        }
        fun notes(found: List<String>) {
            if (found.isNotEmpty()) Toast.makeText(activity, found.joinToString("\n"), Toast.LENGTH_LONG).show()
        }
        row("Import a mod", "A .zip or .7z with romfs, exefs or code patches, or a single file of the game's", "BROWSE") {
            pick { uri ->
                change("Importing the mod", { cancelled, say ->
                    withFile(activity, uri, pathOf, File(activity.cacheDir, "mods"), cancelled, say) { file, name -> import(file, name, cancelled, say) }
                }, ::notes)
            }
        }
        val gameId = ModSearch.gameId(key)
        if (gameId != null) {
            row("Search GameBanana", "Find a mod for the game and add it", "SEARCH") {
                searchMods(activity, game, gameId, "", 1, ::again) { mod ->
                    chooseFile(activity, mod, ::again) { offered ->
                        change("Adding ${mod.name}", { cancelled, say ->
                            val file = File(activity.cacheDir, "mods/${offered.id}.bin")
                            try {
                                TexturePackManager.downloadFile(offered.downloadUrl, file, offered.md5, cancelled::get) { _, message -> say(message) }
                                import(file, "${mod.name}.${offered.name.substringAfterLast('.')}", cancelled, say)
                            } finally {
                                file.delete()
                            }
                        }, ::notes)
                    }
                }
            }
        }

        section("ROM HACKS")
        if (GameKey.isHack(key)) {
            text("A game of its own, made from the original's file. Its saves are kept apart and are not part of Save Sync.", CalamansiTheme.TEXT_SECONDARY, 12f)
            row("Remove ${game.name}", "Deletes its files, its saves and its build", "REMOVE") {
                confirm("Remove ${game.name}?", "Its saves are deleted too. The original game stays.", "Remove") {
                    work(activity, "Removing ${game.name}", { _, _ -> RomHacks.remove(activity, key) }) { onChanged() }
                }
            }
        } else {
            val setUp = RomHacks.installed(activity)
            fun added(newKey: String, name: String) {
                onChanged()
                val hack = Game(newKey, name, game.productCode, game.dumpPath, File(activity.filesDir, "builds/$newKey"))
                show(activity, hack, { false }, pathOf, pick, onChanged)
            }
            for (hack in RomHacks.knownFor(key)) {
                if ("${hack.baseId}-${hack.key}" in setUp) continue
                val needs = if (hack.needsUpdate > 0) "Needs the game's update and the hack's files" else "Needs the hack's files"
                row(hack.name, "$needs; plays beside the original", "SET UP") {
                    work(activity, "Setting up ${hack.name}", { _, _ -> RomHacks.add(activity, hack) }) { added(it, hack.name) }
                }
            }
            row("Another ROM hack", "Plays beside the original, with its own saves and settings", "SET UP") {
                val input = EditText(activity).apply {
                    hint = "Name of the ROM hack"
                    setTextColor(CalamansiTheme.TEXT_PRIMARY)
                }
                AlertDialog.Builder(activity).setTitle("New ROM hack of ${game.name}").setView(input)
                    .setPositiveButton("Set Up") { _, _ ->
                        val name = input.text.toString().trim()
                        work(activity, "Setting up $name", { _, _ -> RomHacks.add(activity, key, name) }) { added(it, name) }
                    }
                    .setNegativeButton("Cancel") { _, _ -> again() }
                    .show()
            }
        }
        list.addView(
            CalamansiTheme.pillButton(activity, "Close", CalamansiTheme.SURFACE_ELEVATED, CalamansiTheme.TEXT_SECONDARY, CalamansiTheme.STROKE, 12) { dialog.dismiss() },
        )
        dialog.show()
    }

    private fun searchMods(
        activity: Activity,
        game: Game,
        gameId: Long,
        query: String,
        page: Int,
        back: () -> Unit,
        chosen: (TexturePackManager.GbMod) -> Unit,
    ) {
        work(activity, "Searching GameBanana", { _, _ -> ModSearch.search(gameId, query, page) }) { mods ->
            fun next(query: String, page: Int) = searchMods(activity, game, gameId, query, page, back, chosen)
            val labels = mods.map { "${it.name}\n${listOf(it.author, it.category).filter(String::isNotBlank).joinToString(" • ")}" }
            val more = if (mods.isEmpty()) emptyList() else listOf("More…")
            AlertDialog.Builder(activity)
                .setTitle(if (mods.isEmpty()) "No mods found" else "Mods for ${game.name}")
                .setItems((labels + more).toTypedArray()) { _, which -> if (which < mods.size) chosen(mods[which]) else next(query, page + 1) }
                .setPositiveButton("Search…") { _, _ ->
                    val input = EditText(activity).apply {
                        setText(query)
                        setTextColor(CalamansiTheme.TEXT_PRIMARY)
                    }
                    AlertDialog.Builder(activity).setTitle("Search GameBanana").setView(input)
                        .setPositiveButton("Search") { _, _ -> next(input.text.toString(), 1) }
                        .setNegativeButton("Cancel") { _, _ -> back() }
                        .show()
                }
                .setNegativeButton("Close") { _, _ -> back() }
                .show()
        }
    }

    private fun chooseFile(activity: Activity, mod: TexturePackManager.GbMod, back: () -> Unit, chosen: (TexturePackManager.GbFile) -> Unit) {
        work(activity, mod.name, { _, _ -> TexturePackManager.fetchGameBananaFiles(mod.id).first }) { files ->
            val dialog = AlertDialog.Builder(activity).setTitle(mod.name)
                .setNeutralButton("Mod page") { _, _ ->
                    runCatching { activity.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse("https://gamebanana.com/mods/${mod.id}"))) }
                }
                .setNegativeButton("Cancel") { _, _ -> back() }
            if (files.isEmpty()) {
                dialog.setMessage("It has no .zip or .7z to download here.")
            } else {
                dialog.setItems(files.map { "${it.name} (${Formatter.formatShortFileSize(activity, it.size)})" }.toTypedArray()) { _, which -> chosen(files[which]) }
            }
            dialog.show()
        }
    }

    private fun <T> withFile(
        activity: Activity,
        uri: Uri,
        pathOf: (Uri) -> String?,
        copyTo: File,
        cancelled: AtomicBoolean,
        say: (String) -> Unit,
        use: (File, String) -> T,
    ): T {
        pathOf(uri)?.let(::File)?.takeIf { it.isFile && it.canRead() }?.let { return use(it, it.name) }
        val (copy, name) = TexturePackManager.copyUriToCache(activity, uri, cancelled::get) { _, message -> say(message) }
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

    /** Runs [block] off the main thread behind a dialog that shows what it says, then [done] or why it failed. */
    private fun <T> work(activity: Activity, title: String, block: (cancelled: AtomicBoolean, say: (String) -> Unit) -> T, done: (T) -> Unit) {
        val cancelled = AtomicBoolean(false)
        val dialog = AlertDialog.Builder(activity).setTitle(title).setMessage("Please wait…").setCancelable(false)
            .setNegativeButton("Cancel") { _, _ -> cancelled.set(true) }
            .show()
        io.execute {
            val result = runCatching {
                block(cancelled) { message -> activity.runOnUiThread { if (dialog.isShowing) dialog.setMessage(message) } }
            }
            activity.runOnUiThread {
                if (activity.isFinishing || activity.isDestroyed) return@runOnUiThread
                if (dialog.isShowing) dialog.dismiss()
                result.onSuccess(done).onFailure {
                    Log.w(TAG, title, it)
                    if (!cancelled.get()) tell(activity, title, it.message ?: it.toString())
                }
            }
        }
    }

    private fun tell(activity: Activity, title: String, message: String) {
        AlertDialog.Builder(activity).setTitle(title).setMessage(message).setPositiveButton("OK", null).show()
    }
}
