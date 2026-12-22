package org.calamansi.native3ds.textures

import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.nio.file.Files
import java.util.Locale
import java.util.concurrent.locks.ReentrantLock

/**
 * Puts an unpacked pack in place, over the old one or added to it, by moving files, so that a kill at any point leaves a
 * whole pack: the next [recover] finishes an addition that had begun and brings back a pack that was being replaced.
 *
 * Beside the pack `textures`: `.textures.staging` holds what comes in, `.textures.old` what it replaces, and
 * `.textures.adding` says which files an addition moves. It is there only between "all is unpacked" and "all is moved".
 */
object PackMerge {
    /** Held by an install; [recover] leaves the folders of one that is running alone. */
    val lock = ReentrantLock()

    /** The runtime's own rule (`name_hash` in engine/gpu/src/pack.rs): it takes one picture for a hash, whatever follows. */
    private val hashed = Regex("tex1_\\d+x\\d+_(?:0[xX])?([0-9a-fA-F]+)_\\d.*")

    /** The pack's own folder, also when it is on a memory card and a link stands for it (GameFiles): files are moved beside it. */
    private fun real(pack: File): File = if (Files.isSymbolicLink(pack.toPath())) Files.readSymbolicLink(pack.toPath()).toFile() else pack

    fun staging(folder: File) = real(folder).let { pack -> File(pack.parentFile, ".${pack.name}.staging") }
    private fun old(folder: File) = real(folder).let { pack -> File(pack.parentFile, ".${pack.name}.old") }
    private fun journal(folder: File) = real(folder).let { pack -> File(pack.parentFile, ".${pack.name}.adding") }

    /** What a file replaces: the game's texture its name gives the hash of, wherever it lies, or else its path. */
    fun key(path: String): String {
        val name = path.substringAfterLast('/')
        val hash = hashed.matchEntire(name)?.groupValues?.get(1)?.trimStart('0')?.takeIf { it.length <= 16 }
        // no path has a colon first
        return (if (hash != null) ":$hash" else path).lowercase(Locale.ROOT)
    }

    private fun files(dir: File): List<String> =
        dir.walkTopDown().filter { it.isFile }.map { it.relativeTo(dir).path.replace('\\', '/') }.toList()

    /** Whether an install was cut short, or is still running. */
    fun unfinished(pack: File) = journal(pack).exists() || staging(pack).exists() || old(pack).exists()

    /** Drops what an install left, along with the pack it was for. */
    fun forget(pack: File) = listOf(journal(pack), staging(pack), old(pack)).forEach { it.deleteRecursively() }

    /** Finishes or undoes what a kill cut short. */
    fun recover(folder: File) {
        if (!lock.tryLock()) return
        val pack = real(folder)
        try {
            if (journal(pack).isFile) finish(pack)
            if (!pack.exists() && old(pack).isDirectory) old(pack).renameTo(pack)
            staging(pack).deleteRecursively()
            if (pack.exists()) old(pack).deleteRecursively()
        } finally {
            lock.unlock()
        }
    }

    /** Puts the staged pack in the place of the old one. */
    fun replace(folder: File) {
        val pack = real(folder)
        old(pack).deleteRecursively()
        if (pack.exists() && !pack.renameTo(old(pack))) throw IOException("Cannot replace existing texture pack directory")
        if (!staging(pack).renameTo(pack)) {
            old(pack).renameTo(pack)
            throw IOException("Cannot move extracted texture pack into place")
        }
        old(pack).deleteRecursively()
    }

    /**
     * Adds the staged files to the pack. When some are for textures the pack has already, [overwrite] is asked with how
     * many: true replaces the pack's, false keeps them, null gives up with nothing changed.
     */
    fun add(pack: File, metaFile: String, overwrite: (Int) -> Boolean?) {
        val coming = files(staging(pack))
        val has = files(pack).groupBy(::key)
        fun settings(path: String) = path == metaFile || path.equals("pack.json", ignoreCase = true)
        val clashes = coming.count { !settings(it) && key(it) in has }
        val replace = if (clashes == 0) true else overwrite(clashes) ?: throw IOException("Cancelled")
        val moving = coming.filter { replace || it == metaFile || key(it) !in has }
        val displaced = moving.flatMap { has[key(it)].orEmpty() }.distinct()
        if ((displaced + moving).any { '\n' in it }) throw IOException("The texture pack holds a file whose name can't be used")
        val lines = displaced.map { "-$it" } + moving.map { "+$it" } + "end"
        old(pack).deleteRecursively()
        val partial = File(journal(pack).path + ".partial")
        FileOutputStream(partial).use {
            it.write(lines.joinToString("\n").toByteArray())
            it.fd.sync()
        }
        if (!partial.renameTo(journal(pack))) throw IOException("Cannot write beside the texture pack")
        finish(pack)
        staging(pack).deleteRecursively()
        old(pack).deleteRecursively()
    }

    /** Every step is skipped when it was done before. */
    private fun finish(folder: File) {
        val pack = real(folder)
        val steps = journal(pack).readText().split('\n')
        if (steps.lastOrNull() != "end") throw IOException("The list of textures being added is damaged")
        for (step in steps.dropLast(1)) {
            // names already in the pack may be ones an archive's are refused for now
            val path = step.drop(1)
            if (path.split('/').any { it.isEmpty() || it == "." || it == ".." }) throw IOException("The list of textures being added is damaged")
            val (from, to) = if (step[0] == '-') File(pack, path) to File(old(pack), path) else File(staging(pack), path) to File(pack, path)
            if (step[0] == '-' && to.exists() || !from.exists()) continue
            to.parentFile?.mkdirs()
            if (!from.renameTo(to)) throw IOException("Cannot move $path into the texture pack")
        }
        journal(pack).delete()
    }
}
