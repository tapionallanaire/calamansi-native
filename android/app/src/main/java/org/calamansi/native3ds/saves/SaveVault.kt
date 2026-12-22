// SPDX-License-Identifier: GPL-2.0-or-later
// The one place that replaces in-game saves: a lock against everything else that has them open, a swap that survives
// being cut short, the saves from before the last restore (undo) and the backups made before a save editor writes.

package org.calamansi.native3ds.saves

import org.calamansi.native3ds.sync.backupSave
import org.calamansi.native3ds.sync.copySave
import org.calamansi.native3ds.sync.hash
import org.calamansi.native3ds.sync.recoverSave
import java.io.File
import java.io.IOException
import java.io.RandomAccessFile
import java.nio.channels.FileChannel
import java.nio.channels.OverlappingFileLockException
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.nio.file.StandardOpenOption

/**
 * What one game keeps, as paths below the engine's user folder: its save and, when the ID is known, its extra data
 * ([extdata], 16 hex digits), each a folder with a ".format" file beside it that says how the game formatted it.
 */
class SaveUnits(val title: String, val extdata: String?) {
    init {
        require(HEX16.matches(title)) { "Not a title ID: $title" }
        require(extdata == null || HEX16.matches(extdata)) { "Not an extra data ID: $extdata" }
    }

    val save = "savedata/$title"
    val extra = extdata?.let { "extdata/$it" }
    val paths = listOfNotNull(save, "$save.format", extra, extra?.let { "$it.format" })

    companion object {
        val HEX16 = Regex("^[0-9A-F]{16}$")
    }
}

/** Every method but [lock], [hasPrevious] and [backups] needs the caller to hold the lock. */
class SaveVault(filesDir: File, val user: File = File(filesDir, "data/user")) {
    private val root = File(filesDir, "save-vault")
    private val commit = File(root, "commit")

    private fun previous(title: String) = File(root, "titles/$title/previous")
    private fun backupDir(title: String) = File(root, "titles/$title/backups")

    class Guard internal constructor(private val channel: FileChannel, private val key: String) : AutoCloseable {
        private var open = true

        /** Closing twice is fine. */
        override fun close() {
            synchronized(HELD) {
                if (!open) return
                open = false
                // Closing the file drops its lock.
                try { channel.close() } finally { HELD.remove(key) }
            }
        }
    }

    /**
     * Takes the saves for this caller alone, waiting up to [waitMs], and finishes whatever was cut short before.
     * ponytail: one lock for every game, since games share extra data; a lock per archive if that ever gets in the way.
     */
    fun lock(waitMs: Long = 0): Guard {
        val until = System.nanoTime() + waitMs * 1_000_000
        while (true) {
            val guard = tryLock()
            if (guard != null) {
                try {
                    heal()
                    return guard
                } catch (e: Throwable) {
                    guard.close()
                    throw e
                }
            }
            if (System.nanoTime() >= until) throw IOException(IN_USE)
            Thread.sleep(50)
        }
    }

    private fun tryLock(): Guard? {
        makeDir(root)
        val file = File(root, "lock").canonicalFile
        // Closing any handle on a file drops every lock the process has on it, so a held one is never opened again.
        synchronized(HELD) {
            if (!HELD.add(file.path)) return null
            var channel: FileChannel? = null
            var locked = false
            try {
                channel = FileChannel.open(file.toPath(), StandardOpenOption.CREATE, StandardOpenOption.WRITE)
                locked = channel.tryLock() != null
                return if (locked) Guard(channel, file.path) else null
            } catch (_: OverlappingFileLockException) {
                return null
            } finally {
                if (!locked) {
                    channel?.close()
                    HELD.remove(file.path)
                }
            }
        }
    }

    private fun heal() {
        finishCommit()
        // Staging folders only ever hold copies.
        root.listFiles { f -> f.name.startsWith(STAGE) }.orEmpty().forEach { it.deleteRecursively() }
        for (dir in listOf("savedata", "extdata")) {
            File(user, dir).listFiles { f -> f.name.endsWith(".old") }.orEmpty()
                .forEach { recoverSave(File(it.path.removeSuffix(".old"))) }
        }
    }

    /** A new folder on the same storage as the saves. It is gone at the next lock if the caller doesn't delete it. */
    fun stage(): File {
        makeDir(root)
        return Files.createTempDirectory(root.toPath(), STAGE).toFile()
    }

    /**
     * Replaces the parts of a game's saves that [fill] makes below the folder it is handed (as [SaveUnits.paths]); parts
     * it doesn't make stay as they are. Nothing here changes until [fill] is done and what it made holds a save. The old
     * parts are kept for [undo]. Returns the replaced parts.
     */
    fun replace(units: SaveUnits, fill: (File) -> Unit): List<String> {
        val stage = stage()
        try {
            val fresh = File(stage, "new")
            makeDir(fresh)
            fill(fresh)
            if (hash(File(fresh, units.save)) == null) throw IOException("There are no save files in it.")
            val parts = units.paths.filter { File(fresh, it).exists() }
            commit(stage, units.title, parts)
            return parts
        } finally {
            stage.deleteRecursively()
        }
    }

    /** Whether the saves from before the last restore or import are still here. */
    fun hasPrevious(title: String): Boolean =
        File(previous(title), LIST).isFile && hash(File(previous(title), SaveUnits(title, null).save)) != null

    /** Puts the saves from before the last restore or import back; the current ones take their place, so it can be undone too. */
    fun undo(title: String): List<String> {
        if (!hasPrevious(title)) throw IOException("There are no earlier saves to go back to.")
        val from = previous(title)
        val parts = readList(File(from, LIST)).second
        val stage = stage()
        try {
            // Copied, not moved: the new file times mark a change for the sync, and a failure costs nothing.
            for ((there, path) in parts) if (there) copySave(File(from, path), File(stage, "new/$path"))
            commit(stage, title, parts.map { it.second })
            return parts.map { it.second }
        } finally {
            stage.deleteRecursively()
        }
    }

    /**
     * [stage]/new becomes the live copy of [parts]; a part it lacks is removed. Renaming the stage to [commit] decides
     * it: before that nothing has changed, after it [finishCommit] goes on to the end, now or at the next [lock].
     */
    private fun commit(stage: File, title: String, parts: List<String>) {
        fun list(there: (String) -> Boolean) =
            "$title\n" + parts.joinToString("") { "${if (there(it)) '+' else '-'}$it\n" }
        makeDir(File(stage, "old"))
        File(stage, "old/$LIST").writeText(list { File(user, it).exists() })
        File(stage, LIST).writeText(list { File(stage, "new/$it").exists() })
        syncTree(stage)
        move(stage, commit)
        finishCommit()
    }

    private fun finishCommit() {
        if (!commit.exists()) return
        val (title, parts) = readList(File(commit, LIST))
        for ((there, path) in parts) {
            val live = File(user, path)
            val fresh = File(commit, "new/$path")
            // A part that is due and no longer staged is already in place.
            if (there && !fresh.exists()) continue
            if (live.exists()) {
                val old = File(commit, "old/$path")
                move(live, if (old.exists()) File("$old.later") else old)
            }
            if (there) move(fresh, live)
        }
        val old = File(commit, "old")
        if (old.exists()) {
            val previous = previous(title)
            if (previous.exists() && !previous.deleteRecursively()) throw IOException("Cannot clear $previous")
            move(old, previous)
        }
        // Renamed first, so a delete cut short can't leave a commit without its list.
        val done = File(root, "${STAGE}done-${System.nanoTime()}")
        move(commit, done)
        done.deleteRecursively()
    }

    private fun readList(file: File): Pair<String, List<Pair<Boolean, String>>> {
        val lines = file.readLines()
        val title = lines.firstOrNull().orEmpty()
        val parts = lines.drop(1).map { (it.first() == '+') to it.drop(1) }
        if (!SaveUnits.HEX16.matches(title) || parts.any { !PART.matches(it.second) }) throw IOException("Unreadable save list: $file")
        return title to parts
    }

    // ---- editors ----

    /** Copies a game's saves aside before an editor changes them, unless the newest copy is the same. Keeps the newest 3. */
    fun backup(units: SaveUnits) {
        val stage = stage()
        try {
            for (path in units.paths) File(user, path).let { if (it.exists()) copySave(it, File(stage, path)) }
            backupSave(stage, backupDir(units.title))
        } finally {
            stage.deleteRecursively()
        }
    }

    /** Newest first; each is named by its time in milliseconds. */
    fun backups(title: String): List<File> =
        backupDir(title).listFiles { f -> f.name.all(Char::isDigit) }.orEmpty().sortedByDescending { it.name.toLong() }

    /** Puts an edited copy of [live] in its place, in one step. False when there was nothing to change. */
    fun putEdited(edited: File, live: File): Boolean {
        if (hash(edited) == hash(live) && edited.length() == live.length()) return false
        if (edited.length() == 0L) throw IOException("The editor wrote nothing.")
        RandomAccessFile(edited, "rw").use { it.fd.sync() }
        Files.move(edited.toPath(), live.toPath(), StandardCopyOption.REPLACE_EXISTING, StandardCopyOption.ATOMIC_MOVE)
        syncDir(live.parentFile!!)
        return true
    }

    // ---- files ----

    private fun move(from: File, to: File) {
        makeDir(to.parentFile!!)
        Files.move(from.toPath(), to.toPath(), StandardCopyOption.ATOMIC_MOVE)
        syncDir(to.parentFile!!)
        syncDir(from.parentFile!!)
    }

    companion object {
        const val IN_USE = "Saves are in use. Exit the game, or close the save editor, then try again."
        private const val STAGE = "stage-"
        private const val LIST = "parts.txt"
        private val PART = Regex("^(savedata|extdata)/[0-9A-F]{16}(\\.format)?$")
        private val HELD = HashSet<String>()

        internal fun makeDir(dir: File) {
            if (!dir.isDirectory && !dir.mkdirs() && !dir.isDirectory) throw IOException("Cannot create $dir")
        }

        private fun syncTree(dir: File) {
            for (f in dir.walkBottomUp().onFail { _, e -> throw e }) {
                if (f.isDirectory) syncDir(f) else RandomAccessFile(f, "rw").use { it.fd.sync() }
            }
        }

        /** Renames reach the storage with their folder. Windows, where the tests run, can't open one. */
        private fun syncDir(dir: File) {
            if (File.separatorChar == '/') FileChannel.open(dir.toPath(), StandardOpenOption.READ).use { it.force(true) }
        }

        /**
         * The file or folder at [relative] below [root], which must stay inside it and pass no link.
         */
        fun below(root: File, relative: String): File {
            var file = root
            if (relative.isNotEmpty()) for (part in relative.split('/')) {
                checkName(part)
                file = File(file, part)
                if (Files.isSymbolicLink(file.toPath())) throw IOException("Links aren't allowed in saves")
            }
            return file
        }

        /** One part of a save path, from a ZIP, a picked folder or another app. */
        fun checkName(part: String) {
            if (part.isEmpty() || part == "." || part == ".." || part.any { it < ' ' || it == '/' || it == '\\' }) {
                throw IOException("Unsafe file name in the saves: \"$part\"")
            }
        }
    }
}
