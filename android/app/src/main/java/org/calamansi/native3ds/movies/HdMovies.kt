package org.calamansi.native3ds.movies

import android.content.Context
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.util.Log
import org.calamansi.native3ds.GameSession
import org.calamansi.native3ds.content.GameKey
import java.io.File
import java.io.IOException
import kotlin.concurrent.thread

/**
 * HD movies made from the player's own video of a game's anime movies: the native side (crates/hd-movies) finds each
 * of the game's movies in it and encodes the HD pictures the game then draws in place of its own. The video is read
 * where it is, through the picker's descriptor. One import runs at a time, on a thread of its own that outlives the
 * activity that started it.
 */
object HdMovies {
    private const val TAG = "CalamansiHdMovies"

    /** What the largest known game's clips take (about 0.6 GB at 10 Mbps), with room to spare. */
    private const val NEEDED_BYTES = 1200L shl 20

    init {
        System.loadLibrary("calamansi_native")
    }

    @JvmStatic private external fun nativeImport(rom: String, video: Int, out: String): String
    @JvmStatic private external fun nativeStatus(): String
    @JvmStatic private external fun nativeSetCancel(stop: Boolean)
    @JvmStatic private external fun nativeUnavailable(): String
    @JvmStatic private external fun nativeSupports(titleId: String): Boolean

    /** The title an import is running for, and how the last one ended and for which title. Main thread. */
    var importing: String? = null
        private set
    private var ended: Pair<String, String>? = null

    fun resultOf(titleIdHex: String): String? = ended?.takeIf { it.first == titleIdHex }?.second

    fun supports(titleIdHex: String): Boolean = nativeSupports(titleIdHex)

    /** Why this build can't import, null when it can. */
    fun unavailable(): String? = nativeUnavailable().ifEmpty { null }

    /** What the running import is doing. */
    fun status(): String = nativeStatus()

    fun cancel() = nativeSetCancel(true)

    fun folders(context: Context, titleIdHex: String): MovieFolders =
        MovieFolders(GameKey.modsDir(context, titleIdHex))

    /**
     * Finishes or undoes a replacement the app was killed in, and puts in movies whose import ended during a game,
     * before the game looks for its movies. Main thread of the launcher, whose process the imports run in.
     */
    fun recover(context: Context, titleIdHex: String) {
        if (GameSession.playing(context)) return
        val folders = folders(context, titleIdHex)
        // while an import runs for the title the staged movies are its own to finish
        runCatching { if (importing == titleIdHex) folders.recover() else folders.settle() }
            .onFailure { Log.w(TAG, "HD movies of $titleIdHex", it) }
    }

    /** Starts an import, many minutes long; false when one is running already. `onDone` is called on the main thread. */
    fun start(context: Context, titleIdHex: String, dumpPath: String, video: Uri, onDone: () -> Unit): Boolean {
        if (importing != null) return false
        val app = context.applicationContext
        importing = titleIdHex
        ended = null
        nativeSetCancel(false)
        thread(name = "hd-movies") {
            val result = try {
                "HD movies imported. ${import(app, titleIdHex, dumpPath, video)} They show the next time the game starts."
            } catch (e: Exception) {
                Log.w(TAG, "HD movies of $titleIdHex", e)
                "HD movies were not imported: ${e.message}"
            }
            Handler(Looper.getMainLooper()).post {
                importing = null
                ended = titleIdHex to result
                onDone()
            }
        }
        return true
    }

    private fun import(context: Context, titleIdHex: String, dumpPath: String, video: Uri): String {
        val folders = folders(context, titleIdHex)
        val staging = folders.staging
        var keepStaged = false
        val wakeLock = (context.getSystemService(Context.POWER_SERVICE) as PowerManager)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "calamansi:hd_movies")
        wakeLock.acquire(3 * 60 * 60 * 1000L)
        try {
            staging.deleteRecursively()
            if (!staging.mkdirs()) throw IOException("Could not make a folder for the HD movies.")
            if (staging.usableSpace < NEEDED_BYTES) {
                throw IOException("Not enough free space. Free at least ${NEEDED_BYTES shr 20} MB of internal storage.")
            }
            val descriptor = context.contentResolver.openFileDescriptor(video, "r") ?: throw IOException("The video can't be opened.")
            val answer = descriptor.use { nativeImport(dumpPath, it.fd, staging.path) }
            if (!answer.startsWith("ok:")) throw IOException(answer.substringAfter(':'))
            // a game opens each of its movies as it is played, so none are replaced under it: recover puts them in
            keepStaged = GameSession.playing(context)
            if (!keepStaged) folders.replace()
            return answer.substringAfter(':')
        } finally {
            if (!keepStaged) staging.deleteRecursively()
            wakeLock.release()
        }
    }
}
