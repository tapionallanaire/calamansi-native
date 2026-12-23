package org.calamansi.native3ds.emulation

import android.app.Activity
import android.content.Context
import org.calamansi.native3ds.DumpHeader
import org.calamansi.native3ds.GameSession
import org.calamansi.native3ds.Sizes
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.content.ModManager
import org.calamansi.native3ds.game.Working
import org.calamansi.native3ds.game.confirm
import org.calamansi.native3ds.game.tell
import org.calamansi.native3ds.game.working
import org.calamansi.native3ds.home.LibraryBridge
import org.calamansi.native3ds.home.Picks
import org.calamansi.native3ds.replaceFile
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.say
import org.calamansi.native3ds.textures.TexturePackManager
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.nio.file.Files

/**
 * What a game is played with, where the emulation looks for it: in its own folder ([LibraryBridge.userDir]). A .cia is
 * installed there, and so are the game's update and DLC; its mods and textures are linked. Native play reads the same
 * things from where the player's pages keep them, so this is done again whenever they changed.
 */
object EmulationFiles {
    private const val ROOM = 256L shl 20

    /** An update or DLC as `content.json` names it. */
    internal class Part(val titleId: String, val path: String) {
        /** Another file, or the same one written again, is another part. */
        fun mark() = File(path).let { "$titleId\t${it.length()}\t${it.lastModified()}\t$path" }
    }

    /** Before [key] starts in emulation from [file]: [start] gets the file to play, which is another one for a .cia. Main thread. */
    fun beforeLaunch(act: Activity, key: String, name: String, file: File, start: (File) -> Unit) {
        // it runs already, and this start only leads back to it
        if (GameSession.open(act)?.titleId.equals(key, ignoreCase = true)) return start(file)
        val packed = file.name.endsWith("cia", ignoreCase = true)
        val parts = parts(content(act, key))
        val due = parts.map { it.mark() } != installed(act, key)
        if (!packed && !due && !GameKey.modsDir(act, key).exists() && !loadDir(act, key, "mods").exists()) return start(file)
        fun go() = working(act, name, job = { state ->
            layMods(act, key)
            if (due) installParts(act, key, parts, state)
            if (packed) game(act, file, state) else file
        }, done = start)
        // asked only when there is no installed copy: the library names that one instead of the .cia
        if (!packed) return go()
        val free = LibraryBridge.userDir(act).apply { mkdirs() }.usableSpace
        if (free < file.length() + ROOM) {
            return tell(act, name, "It has to be installed before you play it with emulation. That takes ${Sizes.text(file.length())}, and ${Sizes.text(free)} are free.")
        }
        confirm(act, "Install $name?", "A .cia is installed once before you play it with emulation. That takes ${Sizes.text(file.length())}. Your file stays where it is.", "Install", ::go)
    }

    private fun compress(context: Context) = SettingsStore.of(context).on("compress_cia_installs")

    // ---- installed titles ----

    private fun game(act: Activity, file: File, state: Working): File {
        val id = LibraryBridge.read(act, file)?.titleId ?: throw IOException("That file holds no game.")
        LibraryBridge.program(act, id)?.let { return it }
        install(act, LibraryBridge.userDir(act), file, "Installing the game", state)
        return LibraryBridge.program(act, id) ?: throw IOException("The game was installed but can't be found.")
    }

    private fun content(context: Context, key: String): String =
        File(GameKey.contentDir(context, key), "content.json").let { if (it.isFile) it.readText() else "" }

    /** The update and then the DLC in [content], what `ctr_runtime::content` keeps. */
    internal fun parts(content: String): List<Part> {
        if (content.isEmpty()) return emptyList()
        val json = JSONObject(content)
        val dlc = json.optJSONArray("dlc")
        return (listOf(json.optJSONObject("update")) + (0 until (dlc?.length() ?: 0)).map { dlc!!.getJSONObject(it) }).filterNotNull()
            .map { Part("%016X".format(it.getLong("title_id")), it.getString("path")) }
    }

    private fun list(context: Context, key: String) = File(LibraryBridge.userDir(context, key), "content.txt")
    private fun installed(context: Context, key: String): List<String> = list(context, key).let { if (it.isFile) it.readLines() else emptyList() }

    /** Puts [parts] in the place of those installed before: two DLC files share a title ID, so all are done again. */
    private fun installParts(act: Activity, key: String, parts: List<Part>, state: Working) {
        val user = LibraryBridge.userDir(act, key)
        val list = list(act, key)
        val marks = parts.map { it.mark() }
        val old = installed(act, key).map { it.substringBefore('\t') }
        // first said to be unfinished, so that a start cut short does it again; what is installed stays named, to be taken off
        replaceFile(list, (old + parts.map { it.titleId }).distinct().joinToString("") { "$it\tunfinished\n" }.toByteArray())
        for (id in (old + parts.map { it.titleId }).distinct()) if (!LibraryBridge.uninstall(user, id)) throw IOException("The earlier update or DLC could not be removed.")
        for (part in parts) install(act, user, File(part.path), if (part.titleId.startsWith("0004000E")) "Installing the update" else "Installing DLC", state)
        replaceFile(list, marks.joinToString("") { "$it\n" }.toByteArray())
    }

    /** Blocks. The bar follows the installation, and Cancel ends it. */
    private fun install(act: Activity, user: File, file: File, says: String, state: Working) {
        user.mkdirs()
        state.unlessStopped(Unit)
        val watch = Thread({
            try {
                while (true) {
                    Thread.sleep(200)
                    state.progress(LibraryBridge.installed(stop = state.cancelled) / 10, "$says…")
                }
            } catch (_: InterruptedException) {
                // it is through
            }
        }, "install progress")
        watch.start()
        val problem = try {
            LibraryBridge.install(user, file, compress(act))
        } finally {
            watch.interrupt()
            watch.join()
        }
        state.unlessStopped(Unit)
        if (problem != null) throw IOException("${file.name} was not installed. $problem")
    }

    /** For "Install system titles": keyboards, pop-ups and modules of the player's own console, for all games but ROM hacks. */
    internal fun installSystemTitle(act: Activity, changed: () -> Unit) = Picks.file(act) { uri ->
        val file = Picks.path(act, uri) ?: return@file say(act, "That file can't be used from where it is. Choose one on this device or its card.")
        val id = if (file.extension.equals("cia", ignoreCase = true)) DumpHeader.cia(file)?.titleId else null
        if (id == null || !isSystem(id)) return@file say(act, "That is no system title. Choose a .cia file made from your own console.")
        working(act, "Installing", job = { state -> install(act, LibraryBridge.userDir(act), file, "Installing ${file.name}", state) }) {
            say(act, "${file.name} is installed.")
            changed()
        }
    }

    /** What comes with the console has this bit in its title ID; games, updates and DLC don't. */
    internal fun isSystem(titleId: String) = titleId.startsWith("0004") && titleId.substring(4, 8).toInt(16) and 0x10 != 0

    // ---- mods ----

    private fun loadDir(context: Context, key: String, what: String) = File(LibraryBridge.userDir(context, key), "load/$what/${GameKey.programId(key)}")

    /**
     * Links the mods that are on. The folder of ours holds nothing but links and one patch.
     * ponytail: a mod with code.bps beside another's IPS patches loses its patch, as the emulation takes one kind.
     */
    private fun layMods(context: Context, key: String) {
        val mods = GameKey.modsDir(context, key)
        if (mods.exists()) ModManager.repair(mods)
        val to = loadDir(context, key, "mods")
        // never what a link leads to: delete() takes away the link alone, and leaves a folder that holds something
        for (old in to.listFiles().orEmpty()) if (!old.delete()) throw IOException("Cannot change ${old.path}")
        to.delete()   // without mods there is no folder, and nothing to do at the next start
        for (part in listOf("romfs", "romfs_ext", "code.bin", "code.bps", "exheader.bin")) File(mods, part).let { if (it.exists()) link(File(to, part), it) }
        val patches = listOf(File(mods, "code.ips")).filter { it.isFile } +
            File(mods, "ips").listFiles { f -> f.name.endsWith(".ips", ignoreCase = true) }.orEmpty().sortedBy { it.name.lowercase() }
        if (patches.isNotEmpty()) replaceFile(File(to, "code.ips"), joined(patches.map { it.name to it.readBytes() }))

        val textures = loadDir(context, key, "textures")
        if (Files.isSymbolicLink(textures.toPath())) textures.delete()
        val pack = TexturePackManager.activeDir(context, key)
        if (pack.exists() && !textures.exists()) link(textures, pack)
    }

    private fun link(at: File, to: File) {
        at.parentFile!!.mkdirs()
        Files.createSymbolicLink(at.toPath(), to.absoluteFile.toPath())
    }

    /** The IPS [patches] as one, which does what they do one after the other: native play takes many, the emulation one. */
    internal fun joined(patches: List<Pair<String, ByteArray>>): ByteArray {
        val out = ByteArrayOutputStream()
        out.write("PATCH".toByteArray())
        for ((name, patch) in patches) {
            fun byte(at: Int) = patch.getOrNull(at)?.toInt()?.and(0xFF) ?: throw IOException("The patch $name is damaged.")
            if ((0 until 5).any { byte(it) != "PATCH"[it].code }) throw IOException("$name is no IPS patch.")
            var at = 5
            while (at < patch.size && !(byte(at) == 'E'.code && byte(at + 1) == 'O'.code && byte(at + 2) == 'F'.code)) {
                val size = byte(at + 3) shl 8 or byte(at + 4)
                at += if (size == 0) 8 else 5 + size   // no size: a run of one byte
                byte(at - 1)
            }
            out.write(patch, 5, at - 5)
        }
        out.write("EOF".toByteArray())
        return out.toByteArray()
    }
}
