// SPDX-License-Identifier: GPL-2.0-or-later
// Saves from outside: another 3DS emulator's save folder, or one loose save file into a slot the game already has.

package org.calamansi.native3ds.saves

import org.calamansi.native3ds.sync.copySave
import org.calamansi.native3ds.sync.hash
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.RandomAccessFile

/** A file or folder to import from: on the storage, or in a folder the player picked. [size] is negative when not known. */
class SaveNode(
    val name: String,
    val isDirectory: Boolean,
    val size: Long,
    val children: () -> List<SaveNode>,
    val open: () -> InputStream,
) {
    fun child(name: String, directory: Boolean = true) =
        children().firstOrNull { it.isDirectory == directory && it.name.equals(name, ignoreCase = true) }

    companion object {
        fun of(file: File): SaveNode = SaveNode(
            file.name,
            file.isDirectory,
            file.length(),
            { (file.listFiles() ?: throw IOException("Cannot read ${file.path}.")).map(::of) },
            { file.inputStream() },
        )
    }
}

/**
 * Azahar, Citra and Calamansi keep a game's save in title/<high>/<low>/data/00000001 with its format record beside it in
 * 00000001.metadata (byte for byte our ".format" file), and its extra data next to title, in extdata/<high>/<low>.
 */
object AzaharSaves {
    class Found(val where: String, val save: SaveNode, val metadata: SaveNode?, val extdata: SaveNode?)

    /** Azahar's user folder is up to six folders above title; one more for a folder it was copied into. */
    private const val SEARCH_DEPTH = 7

    /**
     * This game's saves below [root], which may be anything from the emulator's own folder (or one around it) down to
     * title. A data folder by itself doesn't say which game it belongs to, so it doesn't count.
     */
    fun find(root: SaveNode, title: String): List<Found> {
        val found = mutableListOf<Found>()
        val queue = ArrayDeque(listOf(Triple(root, root.name, 0)))
        var visited = 0
        while (queue.isNotEmpty()) {
            if (++visited > SaveBudget.MAX_ENTRIES) throw IOException("That folder is too big to search. Choose the sdmc folder in it.")
            val (node, where, depth) = queue.removeFirst()
            val isTitle = node.name.equals("title", ignoreCase = true)
            // Other apps' folders on the way may be closed to this one; the chosen folder itself has to open.
            val kids = try { node.children() } catch (e: IOException) { if (depth == 0) throw e else emptyList() }
            val folders = kids.filter { it.isDirectory }
            val titles = if (isTitle) node else folders.firstOrNull { it.name.equals("title", ignoreCase = true) }
            val data = titles?.child(title.take(8))?.child(title.drop(8))?.child("data")
            val save = data?.child("00000001")
            if (save != null && holdsBytes(save)) {
                val extdata = if (isTitle) null else folders.firstOrNull { it.name.equals("extdata", ignoreCase = true) }
                found += Found(where, save, data.child("00000001.metadata", directory = false), extdata)
            }
            if (isTitle || depth >= SEARCH_DEPTH) continue
            for (f in folders) if (f !== titles && !f.name.equals("extdata", ignoreCase = true)) queue += Triple(f, "$where/${f.name}", depth + 1)
        }
        return found
    }

    private fun holdsBytes(node: SaveNode, depth: Int = 0): Boolean = depth < SaveBudget.MAX_DEPTH &&
        node.children().any { if (it.isDirectory) holdsBytes(it, depth + 1) else it.size != 0L }

    /** Makes [found] this game's save. Returns a note when it has extra data that wasn't brought along. */
    fun import(vault: SaveVault, units: SaveUnits, found: Found): String? {
        var note: String? = null
        vault.replace(units) { into ->
            val budget = SaveBudget()
            copy(found.save, File(into, units.save), budget)
            found.metadata?.let { record(it, File(into, "${units.save}.format"), budget) }
            val id = units.extdata
            if (id != null) {
                val extra = found.extdata?.child(id.take(8))?.child(id.drop(8))
                val files = extra?.child("user")
                if (files != null && holdsBytes(files)) {
                    copy(files, File(into, units.extra!!), budget)
                    extra.child("metadata", directory = false)?.let { record(it, File(into, "${units.extra}.format"), budget) }
                }
            } else if (found.extdata != null && holdsBytes(found.extdata)) {
                note = "That emulator also keeps extra data (extdata), and this app couldn't tell from the game file which " +
                    "of it is this game's, so it wasn't imported. If other save slots look empty or old, they are in that data."
            }
        }
        return note
    }

    private fun copy(from: SaveNode, to: File, budget: SaveBudget, depth: Int = 0) {
        if (depth > SaveBudget.MAX_DEPTH) throw IOException("The folders in the saves are too deep.")
        SaveVault.makeDir(to)
        for (kid in from.children()) {
            SaveVault.checkName(kid.name)
            val target = File(to, kid.name)
            if (target.exists()) throw IOException("The chosen folder lists \"${kid.name}\" twice.")
            if (kid.isDirectory) {
                budget.entry()
                copy(kid, target, budget, depth + 1)
            } else {
                FileOutputStream(target).use { out -> kid.open().use { budget.copy(it, out, kid.name, kid.size) } }
            }
        }
    }

    private fun record(from: SaveNode, to: File, budget: SaveBudget) {
        FileOutputStream(to).use { out -> from.open().use { budget.copy(it, out, from.name, from.size) } }
        if (to.length() !in 1..4096) throw IOException("\"${from.name}\" has an unexpected size (${to.length()} bytes).")
    }

    /**
     * The first start of a game this app has no save for: takes the one from an emulator below [storage], if there is one.
     * Returns whether it did.
     */
    fun importFirst(vault: SaveVault, units: SaveUnits, storage: File): Boolean {
        val here = File(vault.user, units.save)
        // The format record is there once the game made a save here, also when the player has since cleared it.
        if (hash(here) != null || File(vault.user, "${units.save}.format").exists() || vault.hasPrevious(units.title)) return false
        val found = installed(storage, units.title).firstOrNull() ?: return false
        import(vault, units, found)
        return true
    }

    /** This game's saves in the emulators' usual folders. */
    fun installed(storage: File, title: String): List<Found> = listOf("citra-emu", "Azahar", "Calamansi").flatMap { name ->
        val profile = File(storage, "$name/$PROFILE")
        if (File(storage, "$name/${folderOf(title)}").isDirectory) {
            find(SaveNode.of(profile), title).map { Found(name, it.save, it.metadata, it.extdata) }
        } else {
            emptyList()
        }
    }

    private const val NO_ID = "00000000000000000000000000000000"
    private const val PROFILE = "sdmc/Nintendo 3DS/$NO_ID/$NO_ID"

    /** Where a game's save is in the emulators' own folder. */
    fun folderOf(title: String) = "$PROFILE/" + "title/${title.take(8)}/${title.drop(8)}/data/00000001".lowercase()
}

/** One save file from a dump, an editor or another emulator, put in place of one the game already made. */
object LooseSave {
    const val MAX_BYTES = 16L * 1024 * 1024

    /** The files of a game's save, as paths inside it: the only places a loose file may go. */
    fun slots(vault: SaveVault, units: SaveUnits): List<String> {
        val save = File(vault.user, units.save)
        return save.walkTopDown().filter { it.isFile }.map { it.relativeTo(save).invariantSeparatorsPath }.sorted().toList()
    }

    /** The slot [name] or the file's own header points to, or null. */
    fun suggest(slots: List<String>, name: String, file: File): String? {
        val bare = name.replace(Regex("(?i)\\.(bin|sav|dat)$"), "")
        return slots.firstOrNull { it.equals(name, true) || it.equals(bare, true) } ?: when (kind(file)) {
            Kind.FIRE_EMBLEM_GLOBAL -> slots.firstOrNull { it == "Global" }
            Kind.POKEMON -> slots.firstOrNull { it == "main" }
            Kind.OTHER -> null
        }
    }

    private enum class Kind { FIRE_EMBLEM_GLOBAL, POKEMON, OTHER }

    private fun kind(file: File): Kind = RandomAccessFile(file, "r").use { f ->
        when {
            f.length() >= 4 && String(ByteArray(4).also(f::readFully), Charsets.ISO_8859_1) == "PMOC" -> Kind.FIRE_EMBLEM_GLOBAL
            f.length() in POKEMON_SIZES -> Kind.POKEMON
            else -> Kind.OTHER
        }
    }

    /**
     * X/Y, Omega Ruby/Alpha Sapphire, Sun/Moon, Ultra Sun/Ultra Moon. The size is all there is to go by: some
     * saves in use lack the mark ("FEEB", 0x1F0 before the end) that others have.
     */
    private val POKEMON_SIZES = setOf(0x65600L, 0x76000L, 0x6BE00L, 0x6CC00L)

    /** Why [loose] can't be a save for the slot that holds [current], or null when it can. */
    fun refusal(loose: File, current: File, slot: String): String? {
        val size = loose.length()
        val old = current.length()
        val new = kind(loose)
        val was = kind(current)
        return when {
            size == 0L -> "The chosen save file is empty."
            (new == Kind.FIRE_EMBLEM_GLOBAL) != (was == Kind.FIRE_EMBLEM_GLOBAL) ->
                if (new == Kind.FIRE_EMBLEM_GLOBAL) "This is a Global file, not a chapter save, so it can't replace $slot."
                else "$slot is a Global file and this isn't one."
            // Each pair of Pokémon games has a size of its own.
            was == Kind.POKEMON && size != old ->
                "This isn't a save for this Pokémon game ($size bytes; $slot has $old)."
            size > maxOf(old * 8, 64L * 1024) ->
                "This file ($size bytes) is far larger than $slot ($old bytes), so it is probably not a save for this game."
            else -> null
        }
    }

    /** Replaces [slot] with [loose]; every other file of the save stays. */
    fun import(vault: SaveVault, units: SaveUnits, slot: String, loose: File) {
        if (slot !in slots(vault, units)) throw IOException("This game has no save file called $slot. Start the game and save once first.")
        val save = File(vault.user, units.save)
        refusal(loose, SaveVault.below(save, slot), slot)?.let { throw IOException(it) }
        vault.replace(units) { into ->
            val copy = File(into, units.save)
            copySave(save, copy)
            copySave(loose, SaveVault.below(copy, slot))
        }
    }
}
