package org.calamansi.native3ds

import org.calamansi.native3ds.content.GameKey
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
 * A texture pack's folder (`textures` in the game's mods folder, GameKey.modsDir) can live on a memory card: a symbolic
 * link stands in its place, so the runtime and TexturePackManager find it where they always do. The mods beside it stay:
 * they are laid out as links (ModManager), which a card can't hold.
 */
class GameFiles(private val filesDir: File, private val cacheDir: File) {
    /** CONTENT (updates, DLC, mods, a hack's files) is only shown: ContentSheet removes it, and knows what depends on it. */
    enum class Kind { BUILD, TEXTURES, CONTENT, DOWNLOAD_PLAY, LEFTOVERS }

    /** [path] is removed as a whole. [titleId] is null for leftovers of no title. */
    data class Entry(val kind: Kind, val titleId: String?, val path: File, val bytes: Long, val onCard: Boolean = false)

    private val builds = File(filesDir, "builds")
    private val data = File(filesDir, "data")
    private val hacks = File(filesDir, "hacks")
    private val downloadPlay = File(filesDir, "dlp")
    private val moves = File(filesDir, "storage-moves")

    private fun dataOf(key: String) = if (GameKey.isHack(key)) File(hacks, key) else data
    private fun modsOf(key: String) = File(dataOf(key), "mods/${GameKey.programId(key)}")

    /** The pack's folder, which TexturePackManager renames while the pack is switched off. */
    private fun textures(key: String): File {
        val off = File(modsOf(key), "textures.disabled")
        return if (off.exists() || isLink(off)) off else File(modsOf(key), "textures")
    }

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
        val games = listOf(File(data, "mods"), File(data, "content"), hacks).flatMap { it.list().orEmpty().toList() }
        for (key in games.filter(LaunchLink::isTitleId).toSortedSet()) {
            val dir = textures(key)
            val card = isLink(dir)
            val real = if (card) linkTarget(dir) else dir
            if (real.isDirectory) add(Entry(Kind.TEXTURES, key, dir, size(real), card))
            val content = File(dataOf(key), "content/${GameKey.programId(key)}")
            val bytes = size(content) + size(modsOf(key)) - if (card) 0 else size(dir)
            if (bytes > 0) add(Entry(Kind.CONTENT, key, content, bytes))
        }
        if (downloadPlay.exists()) add(Entry(Kind.DOWNLOAD_PLAY, null, downloadPlay, size(downloadPlay)))
        val parts = filesDir.listFiles().orEmpty().filter { it.name.endsWith(".part") }
        for (left in parts + cacheDir.listFiles().orEmpty().filter(::isDownload)) {
            if (left.exists()) add(Entry(Kind.LEFTOVERS, null, left, size(left)))
        }
    }.filter { it.bytes > 0 || it.kind != Kind.LEFTOVERS }.sortedByDescending { it.bytes }

    /** Removes an entry of [entries]; anything else is refused. */
    @Throws(IOException::class)
    fun remove(entry: Entry) {
        val parent = entry.path.parentFile
        val allowed = when (entry.kind) {
            Kind.BUILD -> parent == builds && LaunchLink.isTitleId(entry.path.name)
            Kind.TEXTURES -> LaunchLink.isTitleId(entry.titleId) && entry.path == textures(entry.titleId!!)
            Kind.CONTENT -> false
            Kind.DOWNLOAD_PLAY -> entry.path == downloadPlay
            Kind.LEFTOVERS -> (parent == builds && !LaunchLink.isTitleId(entry.path.name)) ||
                (parent?.parentFile == builds && entry.path.name == ".work") ||
                (parent == filesDir && entry.path.name.endsWith(".part")) ||
                (parent == cacheDir && isDownload(entry.path))
        }
        if (!allowed) throw IOException("${entry.path.name} is not something this screen may delete")
        val target = if (isLink(entry.path)) linkTarget(entry.path) else null
        delete(entry.path)
        if (target != null) delete(target)
    }

    /** What an import or a download unpacks from, in the cache: it is done with it when it ends. */
    private fun isDownload(f: File) = f.name in listOf("texture-packs", "update", "mods") || f.name.startsWith("driver-")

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
        val home = textures(titleId)
        if (isLink(home) == (card != null)) throw IOException("The textures are already there")
        val from = if (card == null) linkTarget(home) else home
        val to = if (card == null) home else File(card, "mods/$titleId/textures")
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
        val from = File(fromPath)
        val to = File(toPath)
        val home = if (way == "card") from else to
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
