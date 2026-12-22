package org.calamansi.native3ds

import android.content.Context
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import android.widget.Toast
import org.calamansi.native3ds.content.ContentBridge
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.content.ModManager
import org.json.JSONObject
import java.io.File
import java.util.Locale
import kotlin.concurrent.thread

/**
 * The one on-device build this process runs at a time. It belongs to the app, not to the launcher
 * screen that started it, so a launcher that Android made anew shows the build that is still going.
 */
object BuildJob {

    private const val TAG = "CalamansiNative"

    /** About what a build writes besides what it leaves: the C, its objects and the new library. */
    const val WORK_BYTES = 1L shl 30

    /** With less free than this after a build, its objects are not kept for the next one. */
    private const val KEEP_OBJECTS_ABOVE = 2L shl 30

    private const val QUEUE_WAIT_MS = 60_000L

    class State(val tid: String, val name: String, private val startedMs: Long) {
        @Volatile var pct: Int = 2
        @Volatile var message: String = "Getting ready"
        @Volatile var failed: Boolean = false

        /** The player stopped it: its end is nothing to tell about. */
        @Volatile var stopped: Boolean = false

        /** when the rest is expected to be done, 0 while there is nothing to tell it by */
        @Volatile var doneAtMs: Long = 0L

        /** What the build is doing, how long it has run and about how long it still takes. */
        fun status(nowMs: Long): String = if (failed) message else "$message\n${clock(nowMs - startedMs, doneAtMs - nowMs)}"
    }

    /** Called on the main thread. */
    interface Listener {
        fun onBuildProgress(state: State)
        fun onBuildEnded(succeeded: Boolean)

        /** The queue started a build after a wait, or stopped. */
        fun onQueueChanged() {}
    }

    /** The build that runs, or one that failed until it is dismissed. */
    @Volatile
    var current: State? = null
        private set

    /** The launcher on screen, which takes itself off when it goes. Main thread only. */
    var listener: Listener? = null

    private val main by lazy { Handler(Looper.getMainLooper()) }

    /** Starts a build unless one is running, and says whether it did. */
    @Synchronized
    fun start(context: Context, tid: String, name: String, dumpPath: String, buildDir: File): Boolean {
        if (current?.failed == false) return false
        val state = State(tid, name, SystemClock.elapsedRealtime())
        current = state
        val app = context.applicationContext
        thread(name = "aot-build") { run(app, state, dumpPath, buildDir) }
        return true
    }

    /** Stops the build that runs, for the player. */
    @Synchronized
    fun stop() {
        val running = current?.takeIf { !it.failed } ?: return
        running.stopped = true
        NativeBridge.nativeCancelBuild()
    }

    /** Takes a failed build off the launcher. */
    @Synchronized
    fun dismiss() {
        if (current?.failed == true) current = null
    }

    private fun run(app: Context, state: State, dumpPath: String, buildDir: File) {
        val tid = state.tid
        val wakeLock = (app.getSystemService(Context.POWER_SERVICE) as? PowerManager)
            ?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "calamansi:aot_build")
        wakeLock?.acquire(60 * 60 * 1000L)
        var done: JSONObject? = null
        val problem = try {
            removeLeftovers(buildDir.parentFile)
            spaceProblem(app.filesDir.usableSpace) ?: run {
                done = JSONObject(build(app, state, dumpPath, buildDir))
                done?.optString("error", "")?.takeIf { it.isNotBlank() }
            }
        } catch (e: Exception) {
            Log.e(TAG, "build of $tid", e)
            e.message ?: e.javaClass.simpleName
        } finally {
            if (wakeLock?.isHeld == true) wakeLock.release()
        }

        val toast: String?
        if (problem != null) {
            Log.e(TAG, "BUILD_RESULT tid=$tid status=ERROR msg=$problem")
            if (state.stopped) {
                current = null
                toast = null
            } else {
                state.message = problem
                state.failed = true
                toast = "${state.name} could not be built."
            }
        } else {
            val secs = done?.optDouble("build_secs", 0.0) ?: 0.0
            val vs = done?.optInt("vertex_shaders_extracted", 0) ?: 0
            Log.i(TAG, "BUILD_RESULT tid=$tid status=OK secs=%.1f files=%d vs=%d".format(Locale.US, secs, done?.optInt("generated_files", 0) ?: 0, vs))
            if (app.filesDir.usableSpace < KEEP_OBJECTS_ABOVE) File(buildDir, "code-cache").deleteRecursively()
            current = null
            ShaderPrecompile.enqueue(app, listOf(ShaderPrecompile.game(app, tid, state.name)))
            toast = "${state.name} is ready."
        }
        main.post {
            if (toast != null) Toast.makeText(app, toast, Toast.LENGTH_LONG).show()
            BuildQueue.get(app).ended(tid, problem == null)
            startNextQueued(app)
            listener?.onBuildEnded(problem == null)
        }
    }

    private var queueWait: Runnable? = null

    /** Starts the next game of [BuildQueue], or looks again in a minute when the device or a game is in its way. Main thread. */
    fun startNextQueued(context: Context) {
        val app = context.applicationContext
        val queue = BuildQueue.get(app)
        queueWait?.let(main::removeCallbacks)
        queueWait = null
        if (current?.failed == false) return
        val next = queue.next() ?: return
        val wait = if (GameSession.playing(app)) "a game is running" else BuildQueue.waitReason(app)
        val noSpace = spaceProblem(app.filesDir.usableSpace)
        when {
            wait != null -> {
                Log.i(TAG, "BUILD_QUEUE waiting: $wait")
                queueWait = Runnable { startNextQueued(app) }.also { main.postDelayed(it, QUEUE_WAIT_MS) }
            }
            noSpace != null -> {
                queue.stop()
                Toast.makeText(app, "The queue stopped: $noSpace.", Toast.LENGTH_LONG).show()
            }
            else -> start(app, next.titleId, next.name, next.dump, File(app.filesDir, "builds/${next.titleId}"))
        }
        listener?.onQueueChanged()
    }

    private fun build(app: Context, state: State, dumpPath: String, buildDir: File): String {
        val llvmDir = LlvmToolchain.ensureLlvm(app)
        val sysrootDir = LlvmToolchain.ensureSysroot(app)
        val jobs = try {
            JSONObject(NativeBridge.nativeJudgeDeviceJson()).optInt("jobs", 4).coerceIn(1, 6)
        } catch (_: Exception) {
            4
        }
        ModManager.repair(GameKey.modsDir(app, state.tid))
        // a .cia still encrypted is decrypted with the player's keys, once
        val dump = ContentBridge.gameFile(app, state.tid, File(dumpPath)).absolutePath
        if (dump != dumpPath) {
            appPrefs(app).edit().putString("dump_${state.tid}", dump).apply()
        }
        check(!state.stopped) { "stopped" }   // while the tools were unpacked: the native build forgets a stop from before its start
        Log.i(TAG, "BUILD_START tid=${state.tid} dump=$dump jobs=$jobs")
        return NativeBridge.nativeBuildTitle(
            dump,
            buildDir.absolutePath,
            GameKey.programId(state.tid),
            GameKey.dataDir(app, state.tid).absolutePath,
            llvmDir.absolutePath,
            sysrootDir.absolutePath,
            jobs,
            object : BuildProgressCallback {
                override fun onProgress(pct: Int, message: String, secondsLeft: Int) {
                    Log.i(TAG, "BUILD_PROGRESS tid=${state.tid} pct=$pct msg=$message")
                    state.pct = pct.coerceIn(0, 100)
                    state.message = message
                    state.doneAtMs = if (secondsLeft >= 0) SystemClock.elapsedRealtime() + secondsLeft * 1000L else 0L
                    main.post { listener?.onBuildProgress(state) }
                }
            },
        )
    }

    /**
     * Removes what builds that Android ended left in their work folders (builder.rs WORK_DIR), any game's: up to
     * a gigabyte each, which would otherwise count against the space the next one needs. Objects are kept elsewhere.
     */
    fun removeLeftovers(builds: File?) {
        builds?.listFiles()?.forEach { File(it, ".work").deleteRecursively() }
    }

    /** Why a build doesn't fit, or null when it does. */
    fun spaceProblem(freeBytes: Long): String? =
        if (freeBytes >= WORK_BYTES) {
            null
        } else {
            "building needs about %.1f GB free on internal storage, and there is %.1f GB".format(Locale.US, WORK_BYTES / 1e9, freeBytes / 1e9)
        }

    /** "3:12 so far, about 4 min left"; leftMs is 0 or less when it can't be told. */
    fun clock(elapsedMs: Long, leftMs: Long): String {
        val seconds = elapsedMs / 1000
        val soFar = "%d:%02d so far".format(Locale.US, seconds / 60, seconds % 60)
        return when {
            leftMs <= 0 -> soFar
            leftMs < 60_000 -> "$soFar, less than a minute left"
            else -> "$soFar, about ${(leftMs + 30_000) / 60_000} min left"
        }
    }
}
