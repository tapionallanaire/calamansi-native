package org.calamansi.native3ds.content

import org.calamansi.native3ds.files.Archives
import java.io.File
import java.io.IOException
import java.nio.file.Files
import java.util.Locale

/**
 * A game's mods, each in a folder of its own that can be switched off: `<mods folder>/.layers/<name>`, with a file
 * `<name>.off` beside it when it is. The engine reads one mod from the mods folder itself, so what is switched on is
 * laid together there, as links, whenever that changes. Later names win where two mods have the same file.
 */
object ModManager {
    data class Mod(val name: String, val enabled: Boolean, val files: Int, val bytes: Long, val changesCode: Boolean)

    private val parts = listOf("romfs", "romfs_ext", "ips", "exefs", "code.bin", "code.ips", "code.bps", "exheader.bin")
    private val whole = setOf("code.bin", "code.bps", "exheader.bin")

    private fun layers(mods: File) = File(mods, ".layers")
    private fun off(mods: File, name: String) = File(layers(mods), "$name.off")

    /** There while the mods folder is being laid; found later, it is laid again. */
    private fun unfinished(mods: File) = File(mods, ".laying")

    /** The files the game's extras put in the mods folder (ctr_runtime::awakening), by their paths in it. */
    private fun listedExtras(mods: File): List<String> = File(mods, "extras").listFiles { f -> f.name.endsWith(".files") }.orEmpty()
        .flatMap { it.readLines() }.map { it.substringAfter('\t') }.filter { it.split('/').all(Archives::safeName) }

    private fun extras(mods: File): Map<String, String> =
        listedExtras(mods).filter { File(mods, it).isFile }.associateBy { it.lowercase(Locale.ROOT) }

    private fun names(mods: File): List<String> = layers(mods).listFiles { f -> f.isDirectory && !f.name.startsWith(".") }
        .orEmpty().map { it.name }.sortedBy { it.lowercase(Locale.ROOT) }

    private fun files(dir: File) = dir.walkTopDown().filter { it.isFile }.map { it.relativeTo(dir).path.replace('\\', '/') to it }

    fun list(mods: File): List<Mod> = names(mods).map { name ->
        val files = files(File(layers(mods), name)).toList()
        Mod(name, !off(mods, name).exists(), files.size, files.sumOf { it.second.length() }, files.any { changesCode(it.first) })
    }

    private fun changesCode(path: String): Boolean {
        val lower = path.lowercase(Locale.ROOT)
        return !lower.startsWith("romfs") || listOf(".cro", ".crs", ".cro.ips", ".cro.bps", "cro.sarc").any(lower::endsWith)
    }

    @Synchronized
    fun setEnabled(mods: File, name: String, on: Boolean) {
        val mark = off(mods, name)
        unfinished(mods).writeText("")
        if (on) mark.delete() else mark.writeText("")
        try {
            lay(mods)
        } catch (e: IOException) {
            if (on) {
                mark.writeText("")
                lay(mods)
            }
            throw e
        }
    }

    @Synchronized
    fun remove(mods: File, name: String) {
        require(name in names(mods))
        off(mods, name).writeText("")
        lay(mods)
        File(layers(mods), name).deleteRecursively()
        off(mods, name).delete()
    }

    /** Finishes a change a kill cut short. */
    @Synchronized
    fun repair(mods: File) {
        clearStaging(mods)
        while (unfinished(mods).exists()) {
            try {
                lay(mods)
            } catch (e: IOException) {
                // cut short with two that can't be on together: the last goes off, as when it had been let finish
                val last = names(mods).lastOrNull { !off(mods, it).exists() } ?: throw e
                off(mods, last).writeText("")
            }
        }
    }

    /** Drops what an import left, after bringing back a mod it was replacing. */
    private fun clearStaging(mods: File) {
        val staging = File(layers(mods), ".staging")
        staging.listFiles { f -> f.name.startsWith(".") && f.name.endsWith(".old") }.orEmpty().forEach {
            val was = File(layers(mods), it.name.removePrefix(".").removeSuffix(".old"))
            if (!was.exists()) it.renameTo(was)
        }
        staging.deleteRecursively()
    }

    /** Lays the mods switched on together. Two that replace the whole code can't be: neither would be the mod it was. */
    private fun lay(mods: File) {
        val chosen = LinkedHashMap<String, Pair<String, File>>()
        val taken = HashMap<String, String>()
        // counted over the mods that patch the code, so that switching any other leaves the build as it is
        var number = 0
        for (layer in names(mods).filter { !off(mods, it).exists() }) {
            var patches = false
            for ((path, file) in files(File(layers(mods), layer))) {
                val lower = path.lowercase(Locale.ROOT)
                if (lower in whole) {
                    taken.put(lower, layer)?.let { throw IOException("“$it” and “$layer” both replace the game's $lower. Switch one of them off.") }
                }
                // every mod's patches apply, in the order of the mods
                val patch = lower == "code.ips" || lower.startsWith("ips/")
                patches = patches || patch
                val to = if (patch) "ips/%03d-%s-%s".format(Locale.ROOT, number, layer, path.substringAfterLast('/')) else path
                chosen[to.lowercase(Locale.ROOT)] = to to file
            }
            if (patches) number++
        }
        val extras = extras(mods)
        chosen.entries.firstOrNull { it.key in extras }?.let {
            throw IOException("One of the game's extras replaces ${it.value.first} too. Switch that extra off first.")
        }
        mods.mkdirs()
        unfinished(mods).writeText("")
        val kept = extras.values.map { File(mods, it) }.toSet()
        for (part in parts) File(mods, part).let { if (it.exists() && !deleteLinks(it, kept)) throw IOException("Cannot change ${it.path}") }
        val folders = HashMap<String, File>()
        for ((to, file) in chosen.values) {
            // one spelling of a folder two mods write differently
            var dir = mods
            var at = ""
            for (segment in to.split('/').dropLast(1)) {
                at += "/" + segment.lowercase(Locale.ROOT)
                val parent = dir
                dir = folders.getOrPut(at) { File(parent, segment).also { it.mkdirs() } }
            }
            val link = File(dir, to.substringAfterLast('/')).toPath()
            try {
                Files.createSymbolicLink(link, file.absoluteFile.toPath())
            } catch (_: Exception) {
                Files.copy(file.toPath(), link)
            }
        }
        unfinished(mods).delete()
    }

    /** Deletes a laid folder but for the files in [kept]: the links, never what they lead to. */
    private fun deleteLinks(file: File, kept: Set<File>): Boolean {
        if (file in kept) return true
        val inside = if (Files.isSymbolicLink(file.toPath())) null else file.listFiles()
        if (inside.orEmpty().count { !deleteLinks(it, kept) } > 0) return false
        return file.delete() || !file.list().isNullOrEmpty()
    }

    /** A mod put in the folder by hand, before mods were kept apart, becomes one of them. */
    private fun adopt(mods: File) {
        // renamed at the end, so that one cut short goes on where it was
        val dir = File(mods, ".adopting")
        if (layers(mods).exists() && !dir.exists()) return
        val extras = extras(mods)
        val found = parts.map { File(mods, it) }.filter { part ->
            part.walkTopDown().any { it.isFile && it.relativeTo(mods).path.replace('\\', '/').lowercase(Locale.ROOT) !in extras }
        }
        if (found.isEmpty() && !dir.exists()) return
        dir.mkdirs()
        for (part in found) {
            if (part.name == "exefs") {
                part.listFiles().orEmpty().forEach { it.renameTo(File(dir, it.name)) }
                part.delete()
            } else if (!part.renameTo(File(dir, part.name))) {
                throw IOException("Cannot move ${part.path}")
            }
        }
        // read again from here: what a kill left behind is no longer in place to be listed above
        for (path in listedExtras(mods)) {
            val moved = File(dir, path)
            if (!moved.isFile) continue
            val home = File(mods, path)
            home.parentFile?.mkdirs()
            if (!moved.renameTo(home)) throw IOException("Cannot move ${moved.path}")
        }
        layers(mods).mkdirs()
        unfinished(mods).writeText("")
        if (!dir.renameTo(File(layers(mods), "Earlier mod"))) throw IOException("Cannot move ${dir.path}")
        lay(mods)
    }

    /** Adds the mod in [file], an archive or a file alone, and gives what the player should know about it. */
    @Synchronized
    fun import(
        mods: File,
        file: File,
        fileName: String,
        programId: String,
        productCode: String,
        romFiles: () -> List<String>,
        cancelled: () -> Boolean = { false },
        onProgress: (Int, String) -> Unit = { _, _ -> },
    ): List<String> {
        adopt(mods)
        val staging = File(layers(mods), ".staging")
        val scratch = File(staging, ".unpack")
        clearStaging(mods)
        staging.mkdirs()
        try {
            val budget = Archives.Budget.of(staging)
            val modName = fileName.substringBeforeLast('.')
            val parts = if (Archives.isArchive(file)) Archives.parts(file, scratch, budget, cancelled) else null
            val names = parts?.flatMap { it.names() } ?: listOf(fileName)
            val plan = ModLayout.plan(modName, names, programId, productCode, romFiles)
            val targets = HashMap<String, File>()
            val layerNames = LinkedHashMap<String, Boolean>()
            for (layer in plan.layers) {
                val name = generateSequence(1) { it + 1 }.map { if (it == 1) folderName(layer.name) else "${folderName(layer.name)} $it" }.first { it !in layerNames }
                layerNames[name] = layer.choice
                for ((from, to) in layer.files) {
                    if (!to.split('/').all(Archives::safeName)) throw IOException("The mod holds a file whose name can't be used: $from")
                    targets[from] = File(staging, "$name/$to")
                }
            }
            var done = 0
            fun write(from: String, input: java.io.InputStream) {
                val to = targets[from] ?: return
                to.parentFile?.mkdirs()
                Archives.copy(input, to, budget, cancelled)
                done++
                if (done % 50 == 0 || done == targets.size) onProgress(done * 100 / targets.size, "Adding files ($done/${targets.size})…")
            }
            if (parts == null) file.inputStream().use { write(fileName, it) } else parts.forEach { it.read(::write) }
            if (done < targets.size) throw IOException("The archive is damaged: ${targets.size - done} of its files are missing.")

            val notes = plan.notes.toMutableList()
            unfinished(mods).writeText("")
            for ((name, choice) in layerNames) {
                val was = File(layers(mods), name)
                // an import of the same name is a newer version of it
                val switchedOff = choice || off(mods, name).exists()
                if (was.exists()) {
                    if (!was.renameTo(File(staging, ".$name.old"))) throw IOException("Cannot replace the mod “$name”")
                }
                if (switchedOff) off(mods, name).writeText("") else off(mods, name).delete()
                if (!File(staging, name).renameTo(was)) throw IOException("Cannot move the mod “$name” into place")
            }
            try {
                lay(mods)
            } catch (e: IOException) {
                layerNames.keys.forEach { off(mods, it).writeText("") }
                lay(mods)
                notes += "It came in switched off. ${e.message}"
            }
            return notes
        } finally {
            clearStaging(mods)
        }
    }

    private fun folderName(name: String): String =
        name.map { if (it < ' ' || it in "\\/:*?\"<>|") '_' else it }.joinToString("").trim('.', ' ').take(60).trimEnd('.', ' ').ifEmpty { "Mod" }
}
