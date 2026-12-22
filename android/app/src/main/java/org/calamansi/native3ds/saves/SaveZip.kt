// SPDX-License-Identifier: GPL-2.0-or-later
// A game's in-game saves as a ZIP: save-manifest.txt and a user folder, the layout 3comp exports too.

package org.calamansi.native3ds.saves

import org.apache.commons.compress.archivers.zip.ZipArchiveEntry
import org.apache.commons.compress.archivers.zip.ZipFile
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.util.zip.CRC32
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream

/** Limits on what a restore or import may bring, over all its files. */
internal class SaveBudget(private var bytes: Long = MAX_BYTES, private var entries: Int = MAX_ENTRIES) {
    /** Copies all of [input], which must be [size] bytes long when that is known (not negative). */
    fun copy(input: InputStream, out: OutputStream, name: String, size: Long, crc: CRC32? = null) {
        entry()
        val buffer = ByteArray(64 * 1024)
        var count = 0L
        while (true) {
            val n = input.read(buffer)
            if (n < 0) break
            count += n
            bytes -= n
            if (bytes < 0) throw IOException("The saves are too large.")
            crc?.update(buffer, 0, n)
            out.write(buffer, 0, n)
        }
        // A cloud folder can end a file early without an error.
        if (size >= 0 && count != size) throw IOException("\"$name\" was cut short or changed while it was read ($count of $size bytes).")
    }

    fun entry() {
        if (--entries < 0) throw IOException("There are too many files in the saves.")
    }

    companion object {
        const val MAX_ENTRIES = 10_000
        const val MAX_BYTES = 1024L * 1024 * 1024
        const val MAX_DEPTH = 32
    }
}

object SaveZip {
    private const val MANIFEST = "save-manifest.txt"

    private fun manifest(title: String) = "zakuro-save-archive=1\ntitle=$title\n"

    /** Writes the parts of [units] that exist below [user]. The caller holds the save lock. */
    fun export(user: File, units: SaveUnits, out: OutputStream) {
        val parts = units.paths.map { File(user, it) }.filter { it.exists() }
        if (parts.none { p -> p.name == units.title && p.walkTopDown().any { it.isFile && it.length() > 0 } }) {
            throw IOException("This game has no saves yet.")
        }
        ZipOutputStream(out).use { zip ->
            zip.putNextEntry(ZipEntry(MANIFEST))
            zip.write(manifest(units.title).toByteArray())
            zip.closeEntry()
            val budget = SaveBudget()
            for (file in parts.asSequence().flatMap { p -> p.walkTopDown().onFail { _, e -> throw e } }) {
                val name = "user/" + file.relativeTo(user).invariantSeparatorsPath
                SaveVault.below(user, name.removePrefix("user/")) // refuses links
                zip.putNextEntry(ZipEntry(if (file.isDirectory) "$name/" else name))
                if (file.isFile) file.inputStream().use { budget.copy(it, zip, file.name, file.length()) } else budget.entry()
                zip.closeEntry()
            }
        }
    }

    /**
     * Unpacks the parts of [units] into [into], checked against the ZIP's own sizes and checksums. A ZIP someone unpacked
     * and packed again is fine: backslashes, one folder around everything, macOS's extra files. Returns whether it holds
     * extra data this left out, because [units] doesn't know the game's ID for it.
     */
    fun unpack(archive: File, units: SaveUnits, into: File): Boolean {
        val zip = try {
            ZipFile.builder().setFile(archive).get()
        } catch (e: IOException) {
            throw IOException("This isn't a save backup ZIP, or it is damaged.", e)
        }
        return zip.use { unpack(it, units, into) }
    }

    private fun unpack(zip: ZipFile, units: SaveUnits, into: File): Boolean {
        val entries = zip.entries.asSequence().take(SaveBudget.MAX_ENTRIES + 1)
            .map { it.name.replace('\\', '/') to it }
            .filterNot { (name, _) ->
                val base = name.trimEnd('/').substringAfterLast('/')
                name.startsWith("__MACOSX/") || base == ".DS_Store" || base.startsWith("._")
            }.toList()
        if (entries.size > SaveBudget.MAX_ENTRIES) throw IOException("There are too many files in the ZIP.")
        val wrapper = if (entries.any { it.first == MANIFEST }) "" else entries.map { it.first }
            .singleOrNull { it.endsWith("/$MANIFEST") && it.count { c -> c == '/' } == 1 }?.removeSuffix(MANIFEST)
            ?: throw IOException("This ZIP has no $MANIFEST. Start from a ZIP made with Export.")
        val budget = SaveBudget()
        val seen = HashSet<String>()
        var titled = false
        var leftOut = false
        for ((raw, entry) in entries) {
            if (!raw.startsWith(wrapper) || raw == wrapper) continue
            val name = raw.removePrefix(wrapper)
            val path = name.removeSuffix("/")
            val parts = path.split('/')
            if (parts.size > SaveBudget.MAX_DEPTH) throw IOException("The folders in the ZIP are too deep.")
            parts.forEach(SaveVault::checkName)
            if (entry.isUnixSymlink) throw IOException("Links aren't allowed in saves")
            if (!seen.add(path)) throw IOException("\"$path\" is in the ZIP twice.")
            if (name == MANIFEST) {
                val text = ByteArrayOutputStream()
                if (entry.size > 128) throw IOException("Unreadable $MANIFEST.")
                read(zip, entry, text, budget)
                if (text.toString("UTF-8").replace("\r", "") != manifest(units.title)) {
                    throw IOException("This backup belongs to a different game.")
                }
                titled = true
                continue
            }
            val part = parts.drop(1).take(2).joinToString("/")
            if (parts[0] != "user" || part !in units.paths) {
                if (units.extdata == null && parts[0] == "user" && Regex("^extdata/[0-9A-F]{16}$").matches(part)) leftOut = true
                continue
            }
            val folder = name.endsWith("/")
            // A format record is a file and an archive is a folder, never the other way round.
            val fits = if (part.endsWith(".format")) parts.size == 3 && !folder else parts.size > 3 || folder
            if (!fits) throw IOException("\"$path\" doesn't belong in a save backup.")
            val target = File(into, path.removePrefix("user/"))
            if (folder) {
                budget.entry()
                SaveVault.makeDir(target)
            } else {
                SaveVault.makeDir(target.parentFile!!)
                FileOutputStream(target).use { read(zip, entry, it, budget) }
            }
        }
        if (!titled) throw IOException("This ZIP has no $MANIFEST.")
        return leftOut
    }

    private fun read(zip: ZipFile, entry: ZipArchiveEntry, out: OutputStream, budget: SaveBudget) {
        if (!zip.canReadEntryData(entry)) throw IOException("\"${entry.name}\" is encrypted or packed in a way this app can't read.")
        val crc = CRC32()
        zip.getInputStream(entry).use { budget.copy(it, out, entry.name, entry.size, crc) }
        if (crc.value != entry.crc) throw IOException("\"${entry.name}\" is damaged in the ZIP.")
    }
}
