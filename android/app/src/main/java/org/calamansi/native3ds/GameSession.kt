package org.calamansi.native3ds

import android.content.Context
import android.os.Process
import android.util.Log
import java.io.File
import java.io.IOException
import java.io.RandomAccessFile
import java.nio.channels.FileLock
import java.nio.file.Files
import java.nio.file.StandardCopyOption

/**
 * The running game as every process of the app sees it. The game runs in a process of its own (":game"), so what the
 * launcher must know about it is in two files under files/flight:
 *  - game.lock, a file lock the game's process holds while it plays. Android frees it however that process ends.
 *  - session, a note of which game runs, taken away when it closes. One left without the lock is a game that crashed,
 *    hung or was killed ([takeEnded]); ExitReports says which.
 */
object GameSession {
    private const val TAG = "CalamansiNative"

    /** RUNNING: past its start, it kept drawing for some seconds. CLOSING: its window is gone, its saves being written. */
    enum class State { STARTING, RUNNING, CLOSING }

    data class Note(
        val titleId: String,
        val name: String,
        val pid: Int,
        val startedMs: Long,
        val customDriver: Boolean,
        val state: State,
    ) {
        fun encode(): String =
            listOf(titleId, name.replace(Regex("[\\t\\r\\n]"), " "), pid, startedMs, customDriver, state).joinToString("\t")

        companion object {
            fun decode(text: String): Note? {
                val f = text.split("\t")
                if (f.size != 6 || !LaunchLink.isTitleId(f[0])) return null
                val state = State.entries.firstOrNull { it.name == f[5] } ?: return null
                return Note(f[0], f[1], f[2].toIntOrNull() ?: return null, f[3].toLongOrNull() ?: return null, f[4] == "true", state)
            }
        }
    }

    private var held: FileLock? = null
    private var current: Note? = null

    fun folder(context: Context): File = File(context.filesDir, "flight").apply { mkdirs() }
    fun ring(context: Context): File = File(folder(context), "game.ring")
    fun endedRing(context: Context): File = File(folder(context), "ended.ring")
    private fun note(context: Context) = File(folder(context), "session")
    private fun endedNote(context: Context) = File(folder(context), "ended")
    private fun lockFile(context: Context) = File(folder(context), "game.lock")

    /** Whether a game runs, in this process or the other. When that can't be told, one does: its saves stay untouched. */
    @Synchronized
    fun playing(context: Context): Boolean {
        if (held != null) return true
        return try {
            RandomAccessFile(lockFile(context), "rw").use { it.channel.tryLock() == null }
        } catch (e: IOException) {
            Log.w(TAG, "Asking whether a game runs", e)
            true
        }
    }

    /** The game process starts [titleId]: before the runtime opens its saves. Sets aside what an earlier game left. */
    @Synchronized
    fun begin(context: Context, titleId: String, name: String, customDriver: Boolean) {
        if (held == null) held = RandomAccessFile(lockFile(context), "rw").channel.lock()
        setAside(folder(context))
        write(context, Note(titleId, name, Process.myPid(), System.currentTimeMillis(), customDriver, State.STARTING))
    }

    @Synchronized
    fun reached(context: Context, state: State) {
        current?.takeIf { it.state < state }?.let { write(context, it.copy(state = state)) }
    }

    /**
     * The game closed as it should, its saves written. The lock stays until its process ends, which GameActivity does
     * right after: a new game must not be started into the process that is about to go.
     */
    @Synchronized
    fun end(context: Context) {
        current = null
        note(context).delete()
    }

    /** The game with a window the player can go back to; null when none runs or it is closing. */
    fun open(context: Context): Note? {
        if (!playing(context)) return null
        val text = runCatching { note(context).readText() }.getOrNull() ?: return null
        return Note.decode(text)?.takeIf { it.state != State.CLOSING }
    }

    private fun write(context: Context, new: Note) {
        if (!LaunchLink.isTitleId(new.titleId)) return
        current = new
        try {
            replaceFile(note(context), new.encode().toByteArray())
        } catch (e: IOException) {
            Log.w(TAG, "Noting the running game", e) // a full disk costs the report of a crash, not the game
        }
    }

    /** The game that ended without closing, once: its note, with its flight log at [endedRing]. Null when none did. */
    @Synchronized
    fun takeEnded(context: Context): Note? {
        if (held != null) return null
        RandomAccessFile(lockFile(context), "rw").use { file ->
            // under the lock, so a game starting right now can't have its fresh note taken for one left behind
            if (file.channel.tryLock() == null) return null
            setAside(folder(context))
            val ended = endedNote(context)
            val text = if (ended.isFile) ended.readText() else return null
            ended.delete()
            return Note.decode(text)
        }
    }

    /** Moves a left-over note and its log out of the next game's way. A newer one takes the place of one never read. */
    internal fun setAside(folder: File) {
        val left = File(folder, "session")
        if (!left.isFile) return
        val ended = File(folder, "ended")
        ended.delete()
        File(folder, "ended.ring").delete()
        File(folder, "game.ring").renameTo(File(folder, "ended.ring"))
        if (!left.renameTo(ended)) left.delete()
    }
}

/** Writes [bytes] beside [target], flushed to the storage, then puts them in its place: a crash leaves the old or the new. */
@Throws(IOException::class)
fun replaceFile(target: File, bytes: ByteArray) {
    target.parentFile?.mkdirs()
    val part = File(target.path + ".part")
    part.outputStream().use {
        it.write(bytes)
        it.fd.sync()
    }
    Files.move(part.toPath(), target.toPath(), StandardCopyOption.ATOMIC_MOVE)
}
