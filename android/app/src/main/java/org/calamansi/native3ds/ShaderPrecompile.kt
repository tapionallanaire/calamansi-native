package org.calamansi.native3ds

import android.app.Activity
import android.app.AlertDialog
import android.app.Service
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.Looper
import android.os.Message
import android.os.Messenger
import android.os.Process
import android.os.RemoteException
import android.os.SystemClock
import android.util.Log
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import android.widget.Toast
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.sync.CalamansiNativeSaveSync
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.util.concurrent.Executors
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/**
 * Makes a built game's shaders ahead of play (ctr_runtime::precompile), one game at a time, with
 * the driver and switches its session has. Each run is a [ShaderPrecompileService] process of its
 * own, so a graphics driver that crashes takes no part of the launcher with it.
 */
object ShaderPrecompile {
    private const val TAG = "CalamansiNative"
    internal const val MSG_RUN = 1
    internal const val MSG_CANCEL = 2
    internal const val MSG_PROGRESS = 3
    internal const val MSG_DONE = 4
    internal const val MSG_FAILED = 5
    internal const val TEXT = "text"
    internal const val POLL_MS = 250L
    private const val CONNECT_TIMEOUT_MS = 30_000L
    /** How long a stopped run gets to keep what it made before its process is let go. */
    private const val STOP_TIMEOUT_MS = 2_000L

    init {
        System.loadLibrary("calamansi_native")
    }

    private external fun nativeRun(
        buildDir: String,
        saveRoot: String,
        customDriver: String,
        systemBuild: String,
        switches: String,
    ): String
    private external fun nativeProgress(): IntArray?
    private external fun nativeCancel()

    data class Game(
        val name: String,
        val buildDir: String,
        val saveRoot: String,
        val customDriver: String,
        val switches: String,
    )

    /** What a precompile of the game needs, the same as its launch gets. */
    fun game(context: Context, tid: String, name: String): Game {
        val prefs = context.getSharedPreferences("calamansi_native_prefs", Context.MODE_PRIVATE)
        return Game(
            name = name,
            buildDir = File(context.filesDir, "builds/$tid").absolutePath,
            saveRoot = GameKey.dataDir(context, tid).absolutePath,
            customDriver = GpuDriverDownloader.libraryFor(context, prefs.getString("custom_driver_path", "") ?: ""),
            switches = ShaderWarmup.switches(prefs, tid),
        )
    }

    /** The process of a run ended without an answer. */
    private class Died : IOException(
        "The shader compiler stopped unexpectedly, which is usually the graphics driver. The game still runs as before.",
    )

    private val ui = Handler(Looper.getMainLooper())
    private val queue = Executors.newSingleThreadExecutor { Thread(it, "calamansi-shaders") }
    /** Goes up to stop every run asked for so far. */
    private val stops = AtomicInteger()

    /** Makes the games' shaders in the background, quietly unless the driver fails. */
    fun enqueue(context: Context, games: List<Game>) {
        val app = context.applicationContext
        val asked = stops.get()
        for (game in games) {
            queue.execute {
                // the game on screen needs the GPU and the cores; the next run of this one makes its shaders anyway
                if (stops.get() != asked || CalamansiNativeSaveSync.playing) return@execute
                try {
                    Log.i(TAG, "SHADERS ${game.name}: ${run(app, game, { stops.get() != asked }) { _, _ -> }}")
                } catch (e: IOException) {
                    Log.w(TAG, "SHADERS ${game.name}: ${e.message}")
                    if (e is Died) {
                        // the driver would do the same to the games behind this one
                        stops.compareAndSet(asked, asked + 1)
                        ui.post { Toast.makeText(app, e.message, Toast.LENGTH_LONG).show() }
                    }
                }
            }
        }
    }

    /** Stops every run, and calls [then] on the UI thread once none holds a game's cache. */
    fun stopThen(then: () -> Unit) {
        stops.incrementAndGet()
        queue.execute { ui.post(then) }
    }

    /** Makes one game's shaders with a progress dialog the player can stop. */
    fun show(activity: Activity, game: Game) {
        val asked = stops.get()
        val stopped = AtomicBoolean(false)
        val pad = CalamansiTheme.dp(activity, 20)
        val message = TextView(activity).apply { text = "Starting the graphics driver..." }
        val bar = ProgressBar(activity, null, android.R.attr.progressBarStyleHorizontal).apply {
            isIndeterminate = true
            progressDrawable = CalamansiTheme.makeHorizontalProgressDrawable(activity)
        }
        val dialog = AlertDialog.Builder(activity)
            .setTitle("Precompiling ${game.name}")
            .setView(
                LinearLayout(activity).apply {
                    orientation = LinearLayout.VERTICAL
                    setPadding(pad, pad / 2, pad, 0)
                    addView(message)
                    addView(bar)
                },
            )
            .setCancelable(false)
            .setNegativeButton("Stop") { _, _ -> stopped.set(true) }
            .create()
        dialog.show()
        val cancelled = { stopped.get() || stops.get() != asked }
        queue.execute {
            val said = try {
                run(activity.applicationContext, game, cancelled) { done, total ->
                    ui.post {
                        message.text = "$done of $total shaders"
                        bar.isIndeterminate = false
                        bar.max = total
                        bar.progress = done
                    }
                }
            } catch (e: IOException) {
                Log.w(TAG, "SHADERS ${game.name}: ${e.message}")
                if (cancelled()) "Stopped. The shaders made so far are kept." else e.message
            }
            ui.post {
                if (activity.isFinishing || activity.isDestroyed) return@post
                runCatching { dialog.dismiss() }
                Toast.makeText(activity, said, Toast.LENGTH_LONG).show()
            }
        }
    }

    /** Blocking. One sentence for the player; an IOException with one when it fails or stops. */
    @Throws(IOException::class)
    private fun run(app: Context, game: Game, cancelled: () -> Boolean, progress: (Int, Int) -> Unit): String {
        val answers = LinkedBlockingQueue<Message>()
        val connected = LinkedBlockingQueue<IBinder>()
        val replies = HandlerThread("calamansi-shaders-replies").apply { start() }
        val replyTo = Messenger(Handler(replies.looper) { answers.add(Message.obtain(it)) })
        val died = Message.obtain(null, MSG_FAILED)
        var binder: IBinder? = null
        val link = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) { connected.add(binder) }
            override fun onServiceDisconnected(name: ComponentName) { answers.add(died) }
            override fun onBindingDied(name: ComponentName) { answers.add(died) }
        }
        try {
            if (!app.bindService(Intent(app, ShaderPrecompileService::class.java), link, Context.BIND_AUTO_CREATE)) {
                throw IOException("The shader compiler could not start.")
            }
            val deadline = SystemClock.elapsedRealtime() + CONNECT_TIMEOUT_MS
            while (binder == null) {
                if (cancelled()) throw IOException("Stopped.")
                if (SystemClock.elapsedRealtime() > deadline) throw IOException("The shader compiler did not start.")
                binder = connected.poll(POLL_MS, TimeUnit.MILLISECONDS)
            }
            val worker = Messenger(binder)
            worker.send(
                Message.obtain(null, MSG_RUN).apply {
                    data = pack(game)
                    this.replyTo = replyTo
                },
            )
            var stopBy = Long.MAX_VALUE
            while (true) {
                if (stopBy == Long.MAX_VALUE && cancelled()) {
                    worker.send(Message.obtain(null, MSG_CANCEL))
                    stopBy = SystemClock.elapsedRealtime() + STOP_TIMEOUT_MS
                }
                if (SystemClock.elapsedRealtime() > stopBy) throw IOException("Stopped.")
                val answer = answers.poll(POLL_MS, TimeUnit.MILLISECONDS) ?: continue
                when {
                    answer === died -> throw Died()
                    answer.what == MSG_PROGRESS -> if (answer.arg2 > 0) progress(answer.arg1, answer.arg2)
                    answer.what == MSG_DONE -> return answer.data.getString(TEXT, "")
                    else -> throw IOException(answer.data.getString(TEXT, ""))
                }
            }
        } catch (e: RemoteException) {
            throw Died()
        } finally {
            // the process ends with its last binding, and the driver and the cache's lock with it
            app.unbindService(link)
            replies.quit()
            awaitEnd(binder ?: connected.poll())
        }
    }

    /** The next run bound before this one's process is gone would get the dying process. */
    private fun awaitEnd(worker: IBinder?) {
        val deadline = SystemClock.elapsedRealtime() + STOP_TIMEOUT_MS
        while (worker != null && worker.pingBinder() && SystemClock.elapsedRealtime() < deadline) {
            Thread.sleep(20)
        }
        Thread.sleep(200) // for the system to take note of it too
    }

    private fun pack(game: Game) = Bundle().apply {
        putString("name", game.name)
        putString("build_dir", game.buildDir)
        putString("save_root", game.saveRoot)
        putString("custom_driver", game.customDriver)
        putString("switches", game.switches)
    }

    /** In the service's process: the run itself, then its answer. */
    internal fun work(request: Bundle, caller: Messenger) {
        val finished = AtomicBoolean(false)
        val reporter = Thread({
            while (!finished.get()) {
                nativeProgress()?.let { reply(caller, MSG_PROGRESS, it[0], it[1], null) }
                Thread.sleep(POLL_MS)
            }
        }, "calamansi-shaders-progress").apply { start() }
        fun get(key: String) = request.getString(key, "")
        val out = JSONObject(
            nativeRun(get("build_dir"), get("save_root"), get("custom_driver"), Build.FINGERPRINT, get("switches")),
        )
        finished.set(true)
        reporter.join()
        val error = out.optString("error", "")
        if (error.isEmpty()) {
            reply(caller, MSG_DONE, 0, 0, out.optString("message", ""))
        } else {
            reply(caller, MSG_FAILED, 0, 0, error)
        }
    }

    internal fun cancelWork() = nativeCancel()

    private fun reply(caller: Messenger, what: Int, arg1: Int, arg2: Int, text: String?) {
        val message = Message.obtain(null, what, arg1, arg2)
        if (text != null) message.data = Bundle().apply { putString(TEXT, text) }
        try {
            caller.send(message)
        } catch (_: RemoteException) {
            // the launcher went away and nobody is left to tell
        }
    }
}

/** One precompile in the `:shaders` process, which ends with it so the next loads its driver afresh. */
class ShaderPrecompileService : Service() {
    private var running = false

    override fun onBind(intent: Intent?): IBinder = Messenger(
        Handler(Looper.getMainLooper()) { message ->
            if (message.what == ShaderPrecompile.MSG_CANCEL) {
                ShaderPrecompile.cancelWork()
            } else if (message.what == ShaderPrecompile.MSG_RUN && !running) {
                running = true
                val request = message.data
                val caller = message.replyTo
                Thread({ ShaderPrecompile.work(request, caller) }, "calamansi-shaders-run").start()
            }
            true
        },
    ).binder

    override fun onDestroy() {
        super.onDestroy()
        Process.killProcess(Process.myPid())
    }
}
