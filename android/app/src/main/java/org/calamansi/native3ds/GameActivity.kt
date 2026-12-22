package org.calamansi.native3ds

import android.app.AlertDialog
import android.app.Presentation
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.graphics.Color
import android.graphics.Typeface
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.hardware.display.DisplayManager
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.text.InputFilter
import android.util.Log
import android.view.Display
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import org.calamansi.native3ds.sync.CalamansiNativeSaveSync
import org.calamansi.native3ds.textures.TexturePackManager
import org.json.JSONObject
import java.io.File
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/**
 * Dual-screen native arm64 AOT + Vulkan 1.3 direct-swapchain + AAudio WSOLA game host
 * with Peanuts-caliber slide-in SidePanel overlay.
 */
class GameActivity : AppCompatActivity(), SensorEventListener {

    companion object {
        private const val TAG = "CalamansiNative"
        private const val FRAME_NS = 16_713_680L // exact 3DS VBlank cadence (268111856 / 4481136 = 59.8312 Hz)
        /** Frames after which the game counts as started (about 5 s): a crash before them is one of its start. */
        private const val STARTED_FRAMES = 300L
        private const val CLOSE_SECONDS = 15L
    }

    private val running = AtomicBoolean(false)
    private val paused = AtomicBoolean(false)
    private val backgroundPaused = AtomicBoolean(false)
    private val sessionStarted = AtomicBoolean(false)
    private val keyboardShowing = AtomicBoolean(false)
    private val buttonsMask = AtomicInteger(0)
    private val latchedButtonsMask = AtomicInteger(0)
    private val latchedFramesLeft = AtomicInteger(0)

    @Volatile private var stickX = 0f
    @Volatile private var stickY = 0f
    @Volatile private var cstickX = 0f
    @Volatile private var cstickY = 0f
    @Volatile private var touchPressed = false
    @Volatile private var touchLatchFrames = 0
    @Volatile private var touchX = 0
    @Volatile private var touchY = 0
    @Volatile private var tiltX = 0f
    @Volatile private var tiltY = 0f

    private var titleId = ""
    private var titleName = "Calamansi Native"
    private var buildDir = ""
    private var saveRoot = ""
    private var customDriver = ""
    private var resScale = 2
    private var antiAliasing = 0 // 0=Off, 1=FXAA, 2=FXAA High, 3=Sharp
    private var swapScreens = false
    private var hudMode = 0 // 0=Full, 1=Compact, 2=Hidden
    @Volatile private var hybridFramePace = true
    @Volatile private var allowBgPause = true
    @Volatile private var lastStatsObj: JSONObject? = null

    private var gameThread: Thread? = null
    private var hudView: TextView? = null
    private var sidePanel: SidePanel? = null
    private var displayManager: DisplayManager? = null
    private var displayListener: DisplayManager.DisplayListener? = null
    private var bottomPresentation: BottomScreenPresentation? = null
    private var bottomAway = false
    private var bottomDimmed = false
    private var sensorManager: SensorManager? = null
    private val uiHandler = Handler(Looper.getMainLooper())
    private var hudTickCount = 0

    private val prefs get() = appPrefs(this)
    private var saveSyncStatus = ""
    @Volatile private var nativeStarted = false
    private val closed = CountDownLatch(1)
    private var buildAlive: ServiceConnection? = null

    /** Android brought this window back after its process was gone: there is no game in it to go on with. */
    private var stale = false
    private var keyMap: Map<Int, Int> = emptyMap()

    private val hudUpdater = object : Runnable {
        override fun run() {
            if (!running.get()) return
            if (sessionStarted.get()) {
                val json = NativeBridge.nativeGetStatsJson()
                try {
                    val obj = JSONObject(json)
                    lastStatsObj = obj
                    val fps = obj.optDouble("fps", 0.0)
                    val frameMs = obj.optDouble("frame_ms", 0.0)
                    val emuMs = obj.optDouble("emu_ms", 0.0)
                    val presMs = obj.optDouble("present_ms", 0.0)
                    val scale = obj.optInt("res_scale", resScale)
                    val aotPct = obj.optDouble("aot_ratio_pct", 0.0)
                    val vs = obj.optInt("translated_shaders", 0)
                    val pipes = obj.optInt("pipelines_cached", 0)
                    val dual = obj.optBoolean("dual_screen", false)
                    val audio = obj.optJSONObject("audio")
                    val audBehind = audio?.optDouble("behind_ms", 0.0) ?: 0.0
                    val audRatio = audio?.optDouble("stretch_ratio", 1.0) ?: 1.0
                    val audXruns = audio?.optInt("underruns", 0) ?: 0
                    val audDrop = audio?.optLong("dropped_ms", 0L) ?: 0L

                    hudView?.text = when (hudMode) {
                        1 -> String.format("● %.1f FPS • %dx Vk", fps, scale)
                        else -> String.format(
                            "● %.1f FPS (%.1fms) • %dx Vk • AOT %.1f%% • Aud %.0fms/%dxrun",
                            fps, frameMs, scale, aotPct, audBehind, audXruns,
                        )
                    }
                    bottomPresentation?.updateStripStats(
                        String.format("%.1f FPS • %dx Vk • AOT %.0f%%", fps, scale, aotPct),
                        paused.get(),
                        swapScreens,
                        bottomDimmed,
                    )

                    hudTickCount++
                    if (obj.optLong("frame_count") >= STARTED_FRAMES) GameSession.reached(this@GameActivity, GameSession.State.RUNNING)
                    val perf = String.format(
                                "PERF fps=%.1f frame_ms=%.2f emu_ms=%.2f pres_ms=%.2f scale=%dx dual=%b aot=%.2f%% vs=%d pipes=%d audio_behind=%.1fms audio_ratio=%.3f xruns=%d drop_ms=%d backend=%s",
                                fps, frameMs, emuMs, presMs, scale, dual, aotPct, vs, pipes,
                                audBehind, audRatio, audXruns, audDrop,
                                obj.optString("backend_label", ""),
                    )
                    FlightLog.note(perf)
                    if (hudTickCount % 2 == 0) Log.i(TAG, perf)
                } catch (_: Exception) {
                }

                // Poll for 3DS software keyboard (e.g. Pokemon Trainer Name entry)
                if (!keyboardShowing.get()) {
                    val kbJson = NativeBridge.nativeGetKeyboardPromptJson()
                    if (kbJson.isNotBlank()) {
                        showSoftwareKeyboardDialog(kbJson)
                    }
                }
            }
            uiHandler.postDelayed(this, 1000L)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState != null) {
            // starting its old game again would skip the save sync, and ask to switch when another one is being started
            stale = true
            return
        }
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        BottomDisplayHelper.preferSixtyHz(window, display)
        hideSystemBars()

        titleId = intent.getStringExtra("title_id") ?: ""
        titleName = intent.getStringExtra("title_name") ?: titleId.ifBlank { "Calamansi Native" }
        buildDir = intent.getStringExtra("build_dir") ?: ""
        saveRoot = intent.getStringExtra("save_root") ?: ""
        customDriver = intent.getStringExtra("custom_driver") ?: ""
        resScale = intent.getIntExtra("res_scale", 2).coerceIn(1, 4)
        antiAliasing = intent.getIntExtra("anti_aliasing", prefs.getInt("aa_$titleId", 0)).coerceIn(0, 3)
        swapScreens = intent.getBooleanExtra("swap_screens", false)
        saveSyncStatus = intent.getStringExtra("save_sync_status") ?: ""
        GameSession.begin(this, titleId, titleName, customDriver.isNotBlank())
        FlightLog.start(
            this,
            FlightLog.header(this, titleId, titleName, "${resScale}x aa=$antiAliasing swap=$swapScreens driver=${customDriver.substringAfterLast('/').ifBlank { "system" }}"),
        )
        FlightLog.watch(this)
        keepBuildAlive()
        hudMode = prefs.getInt("hud_mode", 0).coerceIn(0, 2)
        keyMap = Controls.load(prefs)

        val root = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
        }

        val topSurface = SurfaceView(this).apply {
            holder.addCallback(object : SurfaceHolder.Callback {
                override fun surfaceCreated(holder: SurfaceHolder) {}
                override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                    BottomDisplayHelper.voteThreeDsFrameRate(holder.surface)
                    if (sessionStarted.compareAndSet(false, true)) {
                        startNativeSessionAndLoop(holder.surface, width, height)
                    } else {
                        NativeBridge.nativeSetSurface(0, holder.surface, width, height)
                    }
                }
                override fun surfaceDestroyed(holder: SurfaceHolder) {
                    if (sessionStarted.get()) {
                        NativeBridge.nativeSetSurface(0, null, 0, 0)
                    }
                }
            })
            setOnTouchListener { v, ev ->
                if (bottomPresentation == null && sidePanel?.isOpen() != true) {
                    handleTouchEvent(v.width, v.height, ev)
                }
                true
            }
        }
        root.addView(topSurface)

        hudView = TextView(this).apply {
            text = "● Pre-warming ${resScale}x Vulkan shaders..."
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
            textSize = 11f
            typeface = Typeface.MONOSPACE
            background = CalamansiTheme.roundRect(this@GameActivity, 0xA80A120D.toInt(), CalamansiTheme.STROKE, 99, 1)
            setPadding(
                CalamansiTheme.dp(this@GameActivity, 12),
                CalamansiTheme.dp(this@GameActivity, 4),
                CalamansiTheme.dp(this@GameActivity, 12),
                CalamansiTheme.dp(this@GameActivity, 4),
            )
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.START,
            ).apply {
                topMargin = CalamansiTheme.dp(this@GameActivity, 8)
                leftMargin = CalamansiTheme.dp(this@GameActivity, 10)
            }
            visibility = if (hudMode == 2) View.GONE else View.VISIBLE
            setOnClickListener { sidePanel?.toggle() }
        }
        root.addView(hudView)

        sidePanel = SidePanel(this, object : SidePanel.Host {
            override fun titleName(): String = titleName
            override fun titleId(): String = titleId
            override fun driverLabel(): String =
                if (customDriver.isNotBlank() && File(customDriver).isFile) File(customDriver).name
                else "System Vulkan 1.3 (Adreno)"
            override fun saveRoot(): String = saveRoot
            override fun isDualScreen(): Boolean = bottomPresentation != null
            override fun isBottomDimmed(): Boolean = bottomDimmed
            override fun setBottomDimmed(dimmed: Boolean) {
                bottomDimmed = dimmed
                bottomPresentation?.setDimmed(dimmed)
            }
            override fun texturePackStatus(): String {
                val info = if (titleId.isNotBlank()) TexturePackManager.inspect(this@GameActivity, titleId) else null
                return when {
                    info != null && info.enabled -> "${info.pngCount} PNGs"
                    info != null -> "PAUSED"
                    else -> "OFF"
                }
            }
            override fun saveSyncStatus(): String = saveSyncStatus
            override fun isPaused(): Boolean = paused.get()
            override fun setPaused(p: Boolean) {
                paused.set(p)
                bottomPresentation?.updateStripButtons(paused.get(), swapScreens, bottomDimmed)
            }
            override fun currentResScale(): Int = resScale
            override fun setResScale(scale: Int) {
                resScale = scale.coerceIn(1, 4)
                if (titleId.isNotBlank()) prefs.edit().putInt("scale_$titleId", resScale).apply()
                NativeBridge.nativeSetResScale(resScale)
            }
            override fun currentAntiAliasing(): Int = antiAliasing
            override fun setAntiAliasing(mode: Int) {
                antiAliasing = mode.coerceIn(0, 3)
                if (titleId.isNotBlank()) prefs.edit().putInt("aa_$titleId", antiAliasing).apply()
                NativeBridge.nativeSetAntiAliasing(antiAliasing)
            }
            override fun isSwapScreens(): Boolean = swapScreens
            override fun setSwapScreens(swap: Boolean) {
                swapScreens = swap
                if (titleId.isNotBlank()) prefs.edit().putBoolean("swap_$titleId", swapScreens).apply()
                NativeBridge.nativeSetSwapScreens(swapScreens)
                bottomPresentation?.updateStripButtons(paused.get(), swapScreens, bottomDimmed)
            }
            override fun currentHudMode(): Int = hudMode
            override fun setHudMode(mode: Int) {
                hudMode = mode.coerceIn(0, 2)
                prefs.edit().putInt("hud_mode", hudMode).apply()
                hudView?.visibility = if (hudMode == 2) View.GONE else View.VISIBLE
            }
            override fun readStats(): JSONObject? = lastStatsObj
            override fun releaseGameInputs() {
                buttonsMask.set(0)
                latchedButtonsMask.set(0)
                stickX = 0f
                stickY = 0f
                cstickX = 0f
                cstickY = 0f
                touchPressed = false
            }
            override fun controlsChanged() {
                keyMap = Controls.load(prefs)
            }
            override fun exitGame() {
                askToLeave("Exit $titleName?", "Exit") { finish() }
            }
        })
        root.addView(
            sidePanel,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
            ),
        )

        setContentView(root)

        // Motion sensors (accelerometer -> 3DS tilt)
        sensorManager = getSystemService(Context.SENSOR_SERVICE) as? SensorManager
        sensorManager?.getDefaultSensor(Sensor.TYPE_ACCELEROMETER)?.let { accel ->
            sensorManager?.registerListener(this, accel, SensorManager.SENSOR_DELAY_GAME)
        }

        setupSecondaryDisplay()
        running.set(true)
        uiHandler.postDelayed(hudUpdater, 1000L)
    }

    override fun onStart() {
        super.onStart()
        if (bottomAway) {
            bottomAway = false
            val p = bottomPresentation
            if (p != null) {
                try {
                    p.show()
                } catch (_: RuntimeException) {
                    bottomPresentation = null
                    attachSecondaryDisplayIfPresent()
                }
            } else {
                attachSecondaryDisplayIfPresent()
            }
        }
    }

    override fun onResume() {
        super.onResume()
        if (stale) {
            finish() // to the launcher, unless onNewIntent, which comes first, has sent the player on
            return
        }
        backgroundPaused.set(false)
        hideSystemBars()
    }

    override fun onPause() {
        backgroundPaused.set(true)
        touchPressed = false
        super.onPause()
    }

    override fun onStop() {
        bottomAway = true
        touchPressed = false
        try {
            bottomPresentation?.hide()
        } catch (_: RuntimeException) {
        }
        super.onStop()
    }

    private fun startNativeSessionAndLoop(surface: Surface, width: Int, height: Int) {
        // Explicit 8 MiB native stack so recomp_abi::stack_limit() (1 MiB below SP) never underflows ART's 1 MiB default stack
        val play = Runnable {
            android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_DISPLAY)
            val startJson = NativeBridge.nativeStartSession(
                buildDir,
                saveRoot,
                customDriver,
                resScale,
                swapScreens,
                surface,
                width,
                height,
            )
            val startObj = try { JSONObject(startJson) } catch (_: Exception) { null }
            val err = startObj?.optString("error", "") ?: ""
            if (err.isNotBlank()) {
                Log.e(TAG, "Session launch failed: $err")
                runOnUiThread {
                    Toast.makeText(this, "Launch failed: $err", Toast.LENGTH_LONG).show()
                    finish()
                }
                return@Runnable
            }
            nativeStarted = true
            Log.i(TAG, "SESSION_STARTED $startJson")
            if (startObj != null) {
                lastStatsObj = startObj
                hybridFramePace = startObj.optString("frame_pace", "hybrid") == "hybrid"
                allowBgPause = startObj.optBoolean("bg_pause", true)
            }
            if (antiAliasing != 0) {
                NativeBridge.nativeSetAntiAliasing(antiAliasing)
            }

            // Lock-step 59.8312 Hz (60 FPS) 3DS VBlank pacing gated by CALAMANSI_FRAME_PACE
            // (epoch 2: hybrid sleep+yield with catch-up clamp; baseline < 2 keeps legacy sleep).
            var nextFrameNs = System.nanoTime()
            while (running.get()) {
                if (paused.get() || (allowBgPause && backgroundPaused.get())) {
                    try { Thread.sleep(16) } catch (_: InterruptedException) {}
                    nextFrameNs = System.nanoTime()
                    continue
                }
                val effectiveButtons = buttonsMask.get() or latchedButtonsMask.get()
                if (latchedFramesLeft.get() > 0 && latchedFramesLeft.decrementAndGet() == 0) {
                    latchedButtonsMask.set(0)
                }
                val effectiveTouch = touchPressed || touchLatchFrames > 0
                if (touchLatchFrames > 0) {
                    touchLatchFrames--
                }
                NativeBridge.nativeStepFrame(
                    effectiveButtons,
                    stickX,
                    stickY,
                    cstickX,
                    cstickY,
                    effectiveTouch,
                    touchX,
                    touchY,
                    tiltX,
                    tiltY,
                )
                nextFrameNs += FRAME_NS
                var now = System.nanoTime()
                val sleepNs = nextFrameNs - now
                if (hybridFramePace) {
                    if (sleepNs > 2_000_000L) {
                        val coarseNs = sleepNs - 1_500_000L
                        try {
                            Thread.sleep(coarseNs / 1_000_000L, (coarseNs % 1_000_000L).toInt())
                        } catch (_: InterruptedException) {}
                        now = System.nanoTime()
                    }
                    while (now < nextFrameNs && running.get()) {
                        Thread.yield()
                        now = System.nanoTime()
                    }
                    // Never fast-forward burst above 60 FPS after a loading screen or background resume
                    if (now - nextFrameNs > FRAME_NS) {
                        nextFrameNs = now
                    }
                } else {
                    if (sleepNs > 1_000_000L) {
                        try {
                            Thread.sleep(sleepNs / 1_000_000L, (sleepNs % 1_000_000L).toInt())
                        } catch (_: InterruptedException) {}
                    } else if (sleepNs < -FRAME_NS * 2) {
                        nextFrameNs = now
                    }
                }
            }
        }
        gameThread = Thread(null, { play.run(); closeSession() }, "CalamansiNativeLoop", 8L * 1024L * 1024L).apply { start() }
    }

    private fun showSoftwareKeyboardDialog(kbJson: String) {
        keyboardShowing.set(true)
        val obj = try { JSONObject(kbJson) } catch (_: Exception) {
            keyboardShowing.set(false)
            return
        }
        val hint = obj.optString("hint", "Enter text")
        val initial = obj.optString("text", "").ifBlank { "Cal" }
        val maxLen = obj.optInt("max_length", 12).coerceAtLeast(1)
        val btnsArr = obj.optJSONArray("buttons")
        val confirmIdx = if (btnsArr != null && btnsArr.length() > 0) btnsArr.length() - 1 else 0

        val edit = EditText(this).apply {
            setText(initial)
            this.hint = hint
            filters = arrayOf(InputFilter.LengthFilter(maxLen))
        }
        AlertDialog.Builder(this)
            .setTitle(hint.ifBlank { "3DS Keyboard" })
            .setView(edit)
            .setCancelable(false)
            .setPositiveButton("OK") { _, _ ->
                val text = edit.text.toString().ifBlank { "Cal" }
                NativeBridge.nativeAnswerKeyboard(text, confirmIdx)
                keyboardShowing.set(false)
            }
            .show()
    }

    private fun setupSecondaryDisplay() {
        val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager ?: return
        displayManager = dm
        val listener = object : DisplayManager.DisplayListener {
            override fun onDisplayAdded(displayId: Int) {
                runOnUiThread { attachSecondaryDisplayIfPresent() }
            }

            override fun onDisplayRemoved(displayId: Int) {
                runOnUiThread {
                    if (bottomPresentation?.display?.displayId == displayId) {
                        try {
                            bottomPresentation?.dismiss()
                        } catch (_: RuntimeException) {
                        }
                        bottomPresentation = null
                        attachSecondaryDisplayIfPresent()
                    }
                }
            }

            override fun onDisplayChanged(displayId: Int) {}
        }
        displayListener = listener
        dm.registerDisplayListener(listener, null)
        attachSecondaryDisplayIfPresent()
    }

    private fun attachSecondaryDisplayIfPresent() {
        if (bottomPresentation != null || bottomAway || isFinishing || isDestroyed) return
        val dm = displayManager ?: (getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager) ?: return
        val secondary = BottomDisplayHelper.secondDisplay(this, dm)
        if (secondary != null) {
            try {
                bottomPresentation = BottomScreenPresentation(this, secondary).apply { show() }
                Log.i(TAG, "Attached secondary display id=${secondary.displayId} \"${secondary.name}\"")
            } catch (e: Exception) {
                Log.w(TAG, "Secondary presentation attach failed: ${e.message}")
            }
        }
    }

    private fun handleTouchEvent(viewW: Int, viewH: Int, ev: MotionEvent) {
        when (ev.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_MOVE -> {
                if (viewW > 0 && viewH > 0) {
                    val dstAspect = viewW.toFloat() / viewH.toFloat()
                    val srcAspect = 320f / 240f
                    val (rx0, ry0, rw, rh) = if (dstAspect > srcAspect) {
                        val w = viewH * srcAspect
                        arrayOf((viewW - w) * 0.5f, 0f, w, viewH.toFloat())
                    } else {
                        val h = viewW / srcAspect
                        arrayOf(0f, (viewH - h) * 0.5f, viewW.toFloat(), h)
                    }
                    val nx = ((ev.x - rx0) / rw).coerceIn(0f, 1f)
                    val ny = ((ev.y - ry0) / rh).coerceIn(0f, 1f)
                    touchX = (nx * 319f).toInt().coerceIn(0, 319)
                    touchY = (ny * 239f).toInt().coerceIn(0, 239)
                    touchPressed = true
                    touchLatchFrames = 3
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                touchPressed = false
            }
        }
    }

    private inner class BottomScreenPresentation(ctx: Context, display: Display) : Presentation(ctx, display) {
        private var brightnessFollower: BottomDisplayHelper.BrightnessFollower? = null
        private var stripStats: TextView? = null
        private var pauseBtn: TextView? = null
        private var swapBtn: TextView? = null
        private var dimBtn: TextView? = null

        override fun onCreate(savedInstanceState: Bundle?) {
            super.onCreate(savedInstanceState)
            window?.addFlags(
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                    or WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON,
            )
            window?.let { BottomDisplayHelper.preferSixtyHz(it, display) }
            brightnessFollower = BottomDisplayHelper.BrightnessFollower(context, window).also {
                it.setDimmed(bottomDimmed)
                it.attach()
            }

            val root = LinearLayout(context).apply {
                orientation = LinearLayout.VERTICAL
                setBackgroundColor(Color.BLACK)
            }

            // Full-width 4:3 3DS touchscreen surface (occupies all remaining height above the 42dp companion dock;
            // on Thor Screen-2 1240x1080, 1080 - ~92px = 988px > 930px so 4:3 renders at 100% full 1240x930!)
            val sv = SurfaceView(context).apply {
                isHapticFeedbackEnabled = true
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    0,
                    1f,
                )
                holder.addCallback(object : SurfaceHolder.Callback {
                    override fun surfaceCreated(holder: SurfaceHolder) {}
                    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                        BottomDisplayHelper.voteThreeDsFrameRate(holder.surface)
                        NativeBridge.nativeSetSurface(1, holder.surface, width, height)
                    }
                    override fun surfaceDestroyed(holder: SurfaceHolder) {
                        NativeBridge.nativeSetSurface(1, null, 0, 0)
                    }
                })
                setOnTouchListener { v, ev ->
                    if (ev.actionMasked == MotionEvent.ACTION_DOWN) {
                        v.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
                    }
                    handleTouchEvent(v.width, v.height, ev)
                    true
                }
            }
            root.addView(sv)

            // Hairline divider
            root.addView(
                View(context).apply { setBackgroundColor(CalamansiTheme.STROKE_SOFT) },
                LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, CalamansiTheme.dp(context, 1).coerceAtLeast(1)),
            )

            // Unobtrusive Peanuts-caliber companion strip below the 3DS touch viewport
            val strip = LinearLayout(context).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                setBackgroundColor(0xFF080F0A.toInt())
                setPadding(
                    CalamansiTheme.dp(context, 12),
                    CalamansiTheme.dp(context, 5),
                    CalamansiTheme.dp(context, 12),
                    CalamansiTheme.dp(context, 5),
                )
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                )
            }

            stripStats = TextView(context).apply {
                text = String.format("%s • %dx Vk", titleName.take(22), resScale)
                setTextColor(CalamansiTheme.TEXT_SECONDARY)
                textSize = 11f
                typeface = Typeface.MONOSPACE
                maxLines = 1
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
            }
            strip.addView(stripStats)

            fun stripPill(label: String, fg: Int, onClick: () -> Unit): TextView = TextView(context).apply {
                text = label
                setTextColor(fg)
                textSize = 11f
                typeface = Typeface.DEFAULT_BOLD
                gravity = Gravity.CENTER
                isClickable = true
                background = CalamansiTheme.roundRect(context, CalamansiTheme.SURFACE_ELEVATED, CalamansiTheme.STROKE, 10, 1)
                setPadding(
                    CalamansiTheme.dp(context, 11),
                    CalamansiTheme.dp(context, 5),
                    CalamansiTheme.dp(context, 11),
                    CalamansiTheme.dp(context, 5),
                )
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                ).apply { leftMargin = CalamansiTheme.dp(context, 6) }
                setOnClickListener {
                    CalamansiTheme.tick(it)
                    onClick()
                }
            }

            strip.addView(
                stripPill("Panel", CalamansiTheme.LIME_BRIGHT) {
                    runOnUiThread { sidePanel?.toggle() }
                },
            )

            swapBtn = stripPill(if (swapScreens) "Swapped" else "Swap", CalamansiTheme.SKY) {
                runOnUiThread {
                    swapScreens = !swapScreens
                    if (titleId.isNotBlank()) prefs.edit().putBoolean("swap_$titleId", swapScreens).apply()
                    NativeBridge.nativeSetSwapScreens(swapScreens)
                    updateStripButtons(paused.get(), swapScreens, bottomDimmed)
                }
            }
            strip.addView(swapBtn)

            pauseBtn = stripPill(if (paused.get()) "Resume" else "Pause", CalamansiTheme.CITRUS_GOLD) {
                runOnUiThread {
                    paused.set(!paused.get())
                    updateStripButtons(paused.get(), swapScreens, bottomDimmed)
                }
            }
            strip.addView(pauseBtn)

            dimBtn = stripPill(if (bottomDimmed) "Bright" else "Dim", CalamansiTheme.TEXT_SECONDARY) {
                runOnUiThread {
                    bottomDimmed = !bottomDimmed
                    setDimmed(bottomDimmed)
                    updateStripButtons(paused.get(), swapScreens, bottomDimmed)
                }
            }
            strip.addView(dimBtn)

            root.addView(strip)
            setContentView(root)
        }

        override fun onStart() {
            super.onStart()
            brightnessFollower?.attach()
        }

        override fun onStop() {
            brightnessFollower?.detach()
            super.onStop()
        }

        fun setDimmed(dim: Boolean) {
            brightnessFollower?.setDimmed(dim)
        }

        fun updateStripStats(stats: String, isPaused: Boolean, isSwapped: Boolean, isDimmed: Boolean) {
            stripStats?.text = stats
            updateStripButtons(isPaused, isSwapped, isDimmed)
        }

        fun updateStripButtons(isPaused: Boolean, isSwapped: Boolean, isDimmed: Boolean) {
            pauseBtn?.text = if (isPaused) "Resume" else "Pause"
            swapBtn?.text = if (isSwapped) "Swapped" else "Swap"
            dimBtn?.text = if (isDimmed) "Bright" else "Dim"
        }
    }

    private fun mapKeyToBit(keyCode: Int): Int? = keyMap[keyCode]

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val sp = sidePanel
        if (sp != null && sp.isOpen()) {
            if (sp.handleKeyEvent(event)) return true
        }
        return super.dispatchKeyEvent(event)
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
        if (keyCode == KeyEvent.KEYCODE_BACK || keyCode == KeyEvent.KEYCODE_ESCAPE) {
            sidePanel?.toggle()
            return true
        }
        val bit = mapKeyToBit(keyCode)
        if (bit != null) {
            val flag = 1 shl bit
            buttonsMask.set(buttonsMask.get() or flag)
            latchedButtonsMask.set(latchedButtonsMask.get() or flag)
            latchedFramesLeft.set(3)
            return true
        }
        return super.onKeyDown(keyCode, event)
    }

    override fun onKeyUp(keyCode: Int, event: KeyEvent?): Boolean {
        val bit = mapKeyToBit(keyCode)
        if (bit != null) {
            buttonsMask.set(buttonsMask.get() and (1 shl bit).inv())
            return true
        }
        return super.onKeyUp(keyCode, event)
    }

    override fun onGenericMotionEvent(event: MotionEvent?): Boolean {
        val sp = sidePanel
        if (event != null && sp != null && sp.isOpen()) {
            if (sp.handleMotionEvent(event)) return true
        }
        if (event != null && (event.source and InputDevice.SOURCE_JOYSTICK) != 0) {
            val lx = event.getAxisValue(MotionEvent.AXIS_X)
            val ly = -event.getAxisValue(MotionEvent.AXIS_Y) // 3DS +Y is UP
            stickX = if (kotlin.math.abs(lx) > 0.12f) lx else 0f
            stickY = if (kotlin.math.abs(ly) > 0.12f) ly else 0f
            val rx = event.getAxisValue(MotionEvent.AXIS_Z)
            val ry = -event.getAxisValue(MotionEvent.AXIS_RZ)
            cstickX = if (kotlin.math.abs(rx) > 0.12f) rx else 0f
            cstickY = if (kotlin.math.abs(ry) > 0.12f) ry else 0f

            val hx = event.getAxisValue(MotionEvent.AXIS_HAT_X)
            val hy = event.getAxisValue(MotionEvent.AXIS_HAT_Y)
            var m = buttonsMask.get() and ((1 shl 4) or (1 shl 5) or (1 shl 6) or (1 shl 7)).inv()
            if (hx > 0.5f) m = m or (1 shl 4)
            if (hx < -0.5f) m = m or (1 shl 5)
            if (hy < -0.5f) m = m or (1 shl 6)
            if (hy > 0.5f) m = m or (1 shl 7)
            buttonsMask.set(m)
            return true
        }
        return super.onGenericMotionEvent(event)
    }

    override fun onSensorChanged(event: SensorEvent?) {
        if (event?.sensor?.type == Sensor.TYPE_ACCELEROMETER) {
            tiltX = (event.values[1] / 9.81f).coerceIn(-1f, 1f) * 0.5f
            tiltY = (event.values[0] / 9.81f).coerceIn(-1f, 1f) * 0.5f
        }
    }

    override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) {}

    private fun hideSystemBars() {
        @Suppress("DEPRECATION")
        window.decorView.systemUiVisibility = (
            View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                or View.SYSTEM_UI_FLAG_FULLSCREEN
                or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                or View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                or View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                or View.SYSTEM_UI_FLAG_LAYOUT_STABLE
            )
    }

    /** From here on the launcher waits for this game instead of handing it the next one (GameSession.open). */
    override fun finish() {
        GameSession.reached(this, GameSession.State.CLOSING)
        super.finish()
    }

    override fun onDestroy() {
        if (stale) return super.onDestroy()
        sensorManager?.unregisterListener(this)
        uiHandler.removeCallbacks(hudUpdater)
        running.set(false)
        GameSession.reached(this, GameSession.State.CLOSING)
        if (gameThread == null) Thread(::closeSession).start()
        try { bottomPresentation?.dismiss() } catch (_: RuntimeException) {}
        bottomPresentation = null
        displayListener?.let { l ->
            try { displayManager?.unregisterDisplayListener(l) } catch (_: RuntimeException) {}
        }
        displayListener = null
        buildAlive?.let { unbindService(it) }
        buildAlive = null
        watchClose()
        super.onDestroy()
        uiHandler.post(::endProcess)
    }

    /** On the game's own thread, after its last frame: the runtime writes its saves and caches here, however long it takes. */
    private fun closeSession() {
        NativeBridge.nativeStopSession()
        FlightLog.note("session closed")
        FlightLog.stop()
        GameSession.end(applicationContext)
        CalamansiNativeSaveSync.gameEnded(applicationContext)
        closed.countDown()
        uiHandler.post(::endProcess)
    }

    /** Each game gets a fresh process: the runtime's switches and a custom GPU driver are read once per process. */
    private fun endProcess() {
        if (isDestroyed && closed.count == 0L) android.os.Process.killProcess(android.os.Process.myPid())
    }

    /** Ends a process whose game doesn't close. One that had started keeps its note, so the launcher reports the hang. */
    private fun watchClose() {
        val app = applicationContext
        Thread({
            if (closed.await(3L, TimeUnit.SECONDS)) return@Thread
            // asked only now: a start that was under way may have opened the saves meanwhile, and then closes like any game
            if (nativeStarted && closed.await(CLOSE_SECONDS - 3L, TimeUnit.SECONDS)) return@Thread
            if (nativeStarted) FlightLog.note("the game did not close in $CLOSE_SECONDS s") else GameSession.end(app)
            android.os.Process.killProcess(android.os.Process.myPid())
        }, "close watchdog").apply { isDaemon = true }.start()
    }

    private fun keepBuildAlive() {
        if (!intent.getBooleanExtra("building", false)) return
        val connection = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName?, service: IBinder?) {}
            override fun onServiceDisconnected(name: ComponentName?) {}
        }
        bindService(Intent(this, BuildKeepAlive::class.java), connection, Context.BIND_AUTO_CREATE or Context.BIND_IMPORTANT)
        buildAlive = connection
    }

    /** Pauses the game while it asks; anything but [yes] goes back to it as it was. */
    private fun askToLeave(question: String, yes: String, leave: () -> Unit) {
        val wasPaused = paused.getAndSet(true)
        AlertDialog.Builder(this)
            .setTitle(question)
            .setMessage("Progress since your last save in the game is lost.")
            .setPositiveButton(yes) { _, _ -> leave() }
            .setNegativeButton("Keep playing", null)
            .setOnDismissListener {
                if (isFinishing) return@setOnDismissListener // it stays paused: no frame after the player said to leave
                paused.set(wasPaused)
                hideSystemBars()
            }
            .show()
            .getButton(AlertDialog.BUTTON_NEGATIVE).requestFocus()
    }

    /** The launcher sends the running game here: to go on, to exit, or to make way for another title. */
    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        if (isFinishing) return
        if (intent.getBooleanExtra("exit", false)) return finish()
        val next = intent.getStringExtra("title_id") ?: return
        if (stale) return leaveFor(intent)
        if (next.equals(titleId, ignoreCase = true)) return
        val switch = { leaveFor(intent) }
        if (intent.getBooleanExtra("no_prompt", false)) switch()
        else askToLeave("Close $titleName and start ${intent.getStringExtra("title_name") ?: next}?", "Switch", switch)
    }

    /** The launcher starts the game of [next], once this one has written its saves and its process is gone. */
    private fun leaveFor(next: Intent) {
        // closing before the launcher is asked: it would take this game for one still open and send the request back here
        GameSession.reached(this, GameSession.State.CLOSING)
        startActivity(
            Intent(this, MainActivity::class.java).putExtras(next).putExtra("action", "play")
                .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP),
        )
        finish()
    }
}
