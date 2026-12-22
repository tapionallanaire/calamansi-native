package org.calamansi.native3ds

import java.io.File
import java.io.IOException
import java.nio.file.FileVisitResult
import java.nio.file.Files
import java.nio.file.LinkOption
import java.nio.file.Path
import java.nio.file.SimpleFileVisitor
import java.nio.file.attribute.BasicFileAttributes

/**
 * What the app's data holds that can be made or downloaded again: builds, texture packs and leftovers. Saves, save
 * states, sync folders and the player's own dumps are never listed, so nothing here can delete them.
 *
 * A texture pack's folder (files/data/mods/<title ID>) can live on a memory card: a symbolic link stands in its place,
 * so the runtime and TexturePackManager find it where they always do.
 */
class GameFiles(private val filesDir: File, private val cacheDir: File) {
    enum class Kind { BUILD, TEXTURES, LEFTOVERS }

    /** [path] is removed as a whole. [titleId] is null for leftovers of no title. */
    data class Entry(val kind: Kind, val titleId: String?, val path: File, val bytes: Long, val onCard: Boolean = false)

    private val builds = File(filesDir, "builds")
    private val mods = File(File(filesDir, "data"), "mods")
    private val moves = File(filesDir, "storage-moves")

    fun entries(): List<Entry> = buildList {
        for (dir in builds.listFiles().orEmpty().filter { it.isDirectory }) {
            if (LaunchLink.isTitleId(dir.name)) {
                val work = File(dir, ".work")
                val workBytes = if (work.exists()) size(work) else 0L
                if (workBytes > 0) add(Entry(Kind.LEFTOVERS, dir.name, work, workBytes))
                add(Entry(Kind.BUILD, dir.name, dir, size(dir) - workBytes))
            } else {
                add(Entry(Kind.LEFTOVERS, null, dir, size(dir)))
            }
        }
        for (dir in mods.listFiles().orEmpty().filter { LaunchLink.isTitleId(it.name) }) {
            val card = isLink(dir)
            val real = if (card) linkTarget(dir) else dir
            if (real.isDirectory) add(Entry(Kind.TEXTURES, dir.name, dir, size(real), card))
        }
        val parts = filesDir.listFiles().orEmpty().filter { it.name.endsWith(".part") }
        for (left in parts + listOf("texture-packs", "update").map { File(cacheDir, it) }) {
            if (left.exists()) add(Entry(Kind.LEFTOVERS, null, left, size(left)))
        }
    }.filter { it.bytes > 0 || it.kind != Kind.LEFTOVERS }.sortedByDescending { it.bytes }

    /** Removes an entry of [entries]; anything else is refused. */
    @Throws(IOException::class)
    fun remove(entry: Entry) {
        val parent = entry.path.parentFile
        val allowed = when (entry.kind) {
            Kind.BUILD -> parent == builds && LaunchLink.isTitleId(entry.path.name)
            Kind.TEXTURES -> parent == mods && LaunchLink.isTitleId(entry.path.name)
            Kind.LEFTOVERS -> (parent == builds && !LaunchLink.isTitleId(entry.path.name)) ||
                (parent?.parentFile == builds && entry.path.name == ".work") ||
                (parent == filesDir && entry.path.name.endsWith(".part")) ||
                (parent == cacheDir && entry.path.name in listOf("texture-packs", "update"))
        }
        if (!allowed) throw IOException("${entry.path.name} is not something this screen may delete")
        val target = if (isLink(entry.path)) linkTarget(entry.path) else null
        delete(entry.path)
        if (target != null) delete(target)
    }

    /** A game's build and its leftovers: not its textures, saves or dump. */
    @Throws(IOException::class)
    fun removeBuild(titleId: String) {
        if (!LaunchLink.isTitleId(titleId)) throw IOException("Not a title ID: $titleId")
        delete(File(builds, titleId))
        delete(File(File(cacheDir, "texture-packs"), titleId))
    }

    // ---- moving a texture folder to the card and back ----

    /**
     * Moves a title's textures to [card] (this app's folder there), or back when null. The files are copied and checked
     * first; only then is the switch noted and made, so a kill, a pulled card or a full disk at any moment leaves the
     * old folder or [recover] finishes the job.
     */
    @Throws(IOException::class)
    fun move(titleId: String, card: File?, cancelled: () -> Boolean = { false }, progress: (Long, Long) -> Unit = { _, _ -> }) {
        if (!LaunchLink.isTitleId(titleId)) throw IOException("Not a title ID: $titleId")
        val home = File(mods, titleId)
        if (isLink(home) == (card != null)) throw IOException("The textures are already there")
        val from = if (card == null) linkTarget(home) else home
        val to = if (card == null) home else File(File(card, "mods"), titleId)
        if (!from.isDirectory) throw IOException(if (card == null) "The memory card with these textures is not in the device" else "There are no textures to move")
        val bytes = size(from)
        to.parentFile!!.mkdirs()
        val free = to.parentFile!!.usableSpace
        if (free < bytes + margin(bytes)) {
            throw IOException("Moving needs ${Sizes.text(bytes + margin(bytes))} free; there are ${Sizes.text(free)}")
        }
        val part = File(to.path + ".part")
        try {
            delete(part)
            copy(from, part, bytes, cancelled, progress)
        } catch (e: IOException) {
            runCatching { delete(part) }
            throw e
        }
        replaceFile(File(moves, titleId), "${if (card == null) "home" else "card"}\n${from.path}\n${to.path}".toByteArray())
        finish(titleId)
    }

    /** Finishes every move that was past its copy. At the start of the app, before anything opens the textures. */
    fun recover() {
        var failed: Throwable? = null
        for (note in moves.listFiles().orEmpty()) {
            // one that can't be finished now keeps its note, and does not hold up the others
            if (LaunchLink.isTitleId(note.name)) runCatching { finish(note.name) }.onFailure { failed = failed ?: it } else note.delete()
        }
        failed?.let { throw it }
    }

    /** Each step can be done again, so this may run any number of times until the note is gone. */
    @Throws(IOException::class)
    private fun finish(titleId: String) {
        val note = File(moves, titleId)
        val (way, fromPath, toPath) = note.readText().split("\n").takeIf { it.size == 3 } ?: throw IOException("Unreadable move of $titleId")
        val home = File(mods, titleId)
        val from = File(fromPath)
        val to = File(toPath)
        val part = File(to.path + ".part")
        if (!part.isDirectory && !to.isDirectory) return // the card is out: again when it is back
        if (way == "card") {
            if (part.isDirectory) {
                delete(to)
                rename(part, to)
            }
            val old = File(home.path + ".old")
            if (!isLink(home)) {
                if (home.exists()) {
                    delete(old)
                    rename(home, old)
                }
                Files.createSymbolicLink(home.toPath(), to.toPath())
            }
            delete(old)
        } else {
            if (part.isDirectory) {
                if (isLink(home)) Files.delete(home.toPath())
                rename(part, home)
            }
            if (isLink(home)) throw IOException("The copy of $titleId is gone; its textures stay on the card")
            delete(from)
        }
        if (!note.delete()) throw IOException("Could not finish the move of $titleId")
    }

    private fun copy(from: File, to: File, total: Long, cancelled: () -> Boolean, progress: (Long, Long) -> Unit) {
        var done = 0L
        Files.walkFileTree(from.toPath(), object : SimpleFileVisitor<Path>() {
            override fun preVisitDirectory(dir: Path, attrs: BasicFileAttributes): FileVisitResult {
                Files.createDirectories(target(dir))
                return FileVisitResult.CONTINUE
            }

            override fun visitFile(file: Path, attrs: BasicFileAttributes): FileVisitResult {
                if (cancelled()) throw IOException("Cancelled")
                if (!attrs.isRegularFile) throw IOException("${file.fileName} is a link and can't be moved")
                val copy = target(file).toFile()
                file.toFile().inputStream().use { input ->
                    copy.outputStream().use { out ->
                        input.copyTo(out)
                        out.fd.sync()
                    }
                }
                if (copy.length() != attrs.size()) throw IOException("${file.fileName} was not copied in full")
                done += attrs.size()
                progress(done, total)
                return FileVisitResult.CONTINUE
            }

            private fun target(p: Path): Path = to.toPath().resolve(from.toPath().relativize(p).toString())
        })
        if (done != total) throw IOException("The textures changed while they were copied; try again")
    }

    companion object {
        /** Room left free beside a copy: small files take more on a card than their size. */
        fun margin(bytes: Long): Long = maxOf(256L shl 20, bytes / 20)

        fun isLink(f: File): Boolean = Files.isSymbolicLink(f.toPath())
        private fun linkTarget(f: File): File = Files.readSymbolicLink(f.toPath()).toFile()

        private fun rename(from: File, to: File) {
            if (!from.renameTo(to)) throw IOException("Could not move ${from.name} into place")
        }

        /** Bytes under [root], links not followed. */
        fun size(root: File): Long {
            var sum = 0L
            if (!Files.exists(root.toPath(), LinkOption.NOFOLLOW_LINKS)) return 0
            Files.walkFileTree(root.toPath(), object : SimpleFileVisitor<Path>() {
                override fun visitFile(file: Path, attrs: BasicFileAttributes): FileVisitResult {
                    if (attrs.isRegularFile) sum += attrs.size()
                    return FileVisitResult.CONTINUE
                }

                // a build or an import may be deleting its files meanwhile
                override fun visitFileFailed(file: Path, e: IOException): FileVisitResult = FileVisitResult.CONTINUE
                override fun postVisitDirectory(dir: Path, e: IOException?): FileVisitResult = FileVisitResult.CONTINUE
            })
            return sum
        }

        /** Deletes [root] and all under it. A link is deleted, never what it points to. */
        @Throws(IOException::class)
        fun delete(root: File) {
            if (!Files.exists(root.toPath(), LinkOption.NOFOLLOW_LINKS)) return
            Files.walkFileTree(root.toPath(), object : SimpleFileVisitor<Path>() {
                override fun visitFile(file: Path, attrs: BasicFileAttributes): FileVisitResult {
                    Files.delete(file)
                    return FileVisitResult.CONTINUE
                }

                override fun postVisitDirectory(dir: Path, e: IOException?): FileVisitResult {
                    if (e != null) throw e
                    Files.delete(dir)
                    return FileVisitResult.CONTINUE
                }
            })
        }
    }
}
