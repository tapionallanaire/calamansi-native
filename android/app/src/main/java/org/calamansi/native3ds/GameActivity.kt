package org.calamansi.native3ds

import android.app.AlertDialog
import android.app.Presentation
import android.content.Context
import android.content.DialogInterface
import android.content.Intent
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.ColorDrawable
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.hardware.display.DisplayManager
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.text.InputFilter
import android.util.Log
import android.view.Display
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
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
import org.calamansi.native3ds.saves.SaveTransfer
import org.calamansi.native3ds.saves.SaveVault
import org.calamansi.native3ds.sync.CalamansiNativeSaveSync
import org.calamansi.native3ds.textures.TexturePackManager
import org.json.JSONObject
import java.io.File
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/**
 * Dual-screen native arm64 AOT + Vulkan 1.3 direct-swapchain + AAudio WSOLA game host
 * with Peanuts-caliber slide-in SidePanel overlay.
 */
class GameActivity : AppCompatActivity(), SensorEventListener {

    companion object {
        private const val TAG = "CalamansiNative"
        private const val START = 1
        private const val START_WITHOUT_SHADERS = 2
        private const val STOPPED_MESSAGE = "stopped_message"
        private const val STOPPED_REBUILD = "stopped_rebuild"
    }

    private val running = AtomicBoolean(false)
    private val paused = AtomicBoolean(false)
    private val backgroundPaused = AtomicBoolean(false)
    private val stateHeld = AtomicBoolean(false)
    private val gameThreadJobs = ConcurrentLinkedQueue<() -> Unit>()
    private val sessionStarted = AtomicBoolean(false)
    private val keyboardShowing = AtomicBoolean(false)
    /** The start the game thread is asked for: 0, [START] or [START_WITHOUT_SHADERS]. */
    private val startRequest = AtomicInteger(START)
    /** Whether a game is loaded and has not ended. Written by the game thread. */
    @Volatile private var gameLive = false
    private var gameEnded = false
    private val runState = RunStateLog(TAG)
    private val topGeneration = SurfaceGeneration.next()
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
    @Volatile private var saveGuard: SaveVault.Guard? = null
    private var customDriver = ""
    private var resScale = 2
    private var antiAliasing = 0 // 0=Off, 1=FXAA, 2=FXAA High, 3=Sharp
    private var swapScreens = false
    private var halfResBottom = false
    private var hudMode = 0 // 0=Full, 1=Compact, 2=Hidden, 3=Graph
    @Volatile private var allowBgPause = true
    @Volatile private var lastStatsObj: JSONObject? = null

    private var gameThread: Thread? = null
    private var hudView: TextView? = null
    private var sidePanel: SidePanel? = null
    private var stateMenu: StateMenu? = null
    private var displayManager: DisplayManager? = null
    private var displayListener: DisplayManager.DisplayListener? = null
    private var bottomPresentation: BottomScreenPresentation? = null
    private var bottomAway = false
    private val bottomRetry = SecondScreenRetry()
    private var bottomRetryPending = false
    /** The display whose bottom screen failed last, and the state it was in: a change starts the tries over. */
    private var failedDisplay = -1
    private var failedDisplayState = Display.STATE_UNKNOWN
    private val retryBottom = Runnable {
        bottomRetryPending = false
        attachSecondaryDisplayIfPresent()
    }
    private var stoppedDialog: AlertDialog? = null
    private var stoppedMessage: String? = null
    private var stoppedRebuild = false
    private var bottomDimmed = false
    private var sensorManager: SensorManager? = null
    private val uiHandler = Handler(Looper.getMainLooper())
    private var hudTickCount = 0
    private var perfGraph: PerfGraphView? = null
    private var fastForwardView: TextView? = null
    private lateinit var pace: PaceControls
    private lateinit var deviceStatus: DeviceStatus
    private val thermalListener = PowerManager.OnThermalStatusChangedListener { Log.i(TAG, "THERMAL status $it") }

    private val prefs by lazy { getSharedPreferences("calamansi_native_prefs", Context.MODE_PRIVATE) }
    private var keyMap: Map<Int, Int> = emptyMap()

    private val hudUpdater = object : Runnable {
        override fun run() {
            if (!running.get()) return
            if (gameLive) {
                val json = NativeBridge.nativeGetStatsJson()
                try {
                    val obj = JSONObject(json)
                    lastStatsObj = obj
                    val fps = obj.optDouble("fps", 0.0)
                    val speed = obj.optDouble("speed_pct", 0.0)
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

                    if (pace.deviceBar || hudMode == 3 || sidePanel?.isOpen() == true) deviceStatus.refresh()
                    // one screen has no strip for the device bar, so it goes here even when the numbers are hidden
                    val barHere = pace.deviceBar && bottomPresentation == null
                    hudView?.visibility = if (hudMode == 2 && !barHere) View.GONE else View.VISIBLE
                    if (hudMode != 2 || barHere) {
                        val numbers = when (hudMode) {
                            2 -> null
                            1 -> String.format("● %.1f FPS (%.0f%%) • %dx Vk", fps, speed, scale)
                            else -> String.format(
                                "● %.1f FPS (%.0f%%, %.1fms) • %dx Vk • AOT %.1f%% • Aud %.0fms/%dxrun",
                                fps, speed, frameMs, scale, aotPct, audBehind, audXruns,
                            )
                        }
                        val perf = obj.optJSONObject("perf")
                        hudView?.text = listOfNotNull(
                            numbers,
                            if (hudMode == 3 && perf != null) PerfGraphView.detail(perf, deviceStatus) else null,
                            if (barHere) deviceStatus.line() else null,
                        ).joinToString("\n")
                    }
                    bottomPresentation?.showDeviceBar(if (pace.deviceBar) deviceStatus.line() else null)
                    bottomPresentation?.updateStripStats(
                        String.format("%.1f FPS • %dx Vk • AOT %.0f%%", fps, scale, aotPct),
                        paused.get(),
                        swapScreens,
                        bottomDimmed,
                    )

                    hudTickCount++
                    if (hudTickCount % 2 == 0) {
                        Log.i(
                            TAG,
                            String.format(
                                "PERF fps=%.1f frame_ms=%.2f emu_ms=%.2f pres_ms=%.2f scale=%dx dual=%b aot=%.2f%% vs=%d pipes=%d audio_behind=%.1fms audio_ratio=%.3f xruns=%d drop_ms=%d backend=%s speed=%.0f%% present_fps=%.1f",
                                fps, frameMs, emuMs, presMs, scale, dual, aotPct, vs, pipes,
                                audBehind, audRatio, audXruns, audDrop,
                                obj.optString("backend_label", ""), speed, obj.optDouble("present_fps", 0.0),
                            ),
                        )
                    }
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
        CalamansiNativeSaveSync.gameStarted()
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
        halfResBottom = prefs.getBoolean("half_bottom_$titleId", false)
        hudMode = prefs.getInt("hud_mode", 0).coerceIn(0, 3)
        pace = PaceControls(prefs, titleId)
        deviceStatus = DeviceStatus(applicationContext)
        getSystemService(PowerManager::class.java)?.addThermalStatusListener(mainExecutor, thermalListener)
        keyMap = Controls.load(prefs)

        val root = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
        }

        val topSurface = SurfaceView(this).apply {
            holder.addCallback(object : SurfaceHolder.Callback {
                override fun surfaceCreated(holder: SurfaceHolder) {}
                override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                    BottomDisplayHelper.voteThreeDsFrameRate(holder.surface)
                    runState.set("surface", true)
                    NativeBridge.nativeSetSurface(0, topGeneration, holder.surface, width, height)
                    if (sessionStarted.compareAndSet(false, true)) {
                        startNativeSessionAndLoop()
                    }
                }
                override fun surfaceDestroyed(holder: SurfaceHolder) {
                    runState.set("surface", false)
                    NativeBridge.nativeSetSurface(0, topGeneration, null, 0, 0)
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
        stateMenu = StateMenu(this, topSurface, StateFiles(File(saveRoot), titleId), object : StateMenu.Host {
            override fun holdGame(held: Boolean) {
                if (!held) releaseInputs() // presses and touches made while it was held are not the game's
                stateHeld.set(held)
            }
            override fun onGameThread(job: () -> Unit) {
                gameThreadJobs.add(job)
            }
            override fun beforeLoad() {
                // A save made in the game after this replaces the one there is, which may be newer than the state.
                try {
                    SaveTransfer.backup(applicationContext, titleId)
                } catch (e: Exception) {
                    Log.w(TAG, "The in-game save was not copied before loading a state", e)
                }
            }
            override fun stateLoaded() {
                paused.set(false)
                runState.set("paused", false)
                bottomPresentation?.updateStripButtons(paused.get(), swapScreens, bottomDimmed)
            }
        })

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
            visibility = if (hudMode == 2) View.GONE else View.VISIBLE
            setOnClickListener { sidePanel?.toggle() }
        }
        val hudColumn = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(CalamansiTheme.dp(context, 10), CalamansiTheme.dp(context, 8), 0, 0)
        }
        hudColumn.addView(hudView, ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT)
        perfGraph = PerfGraphView(this).apply { visibility = if (hudMode == 3) View.VISIBLE else View.GONE }
        hudColumn.addView(
            perfGraph,
            LinearLayout.LayoutParams(CalamansiTheme.dp(this, 180), CalamansiTheme.dp(this, 40)).apply {
                topMargin = CalamansiTheme.dp(this@GameActivity, 4)
            },
        )
        root.addView(hudColumn, FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        fastForwardView = TextView(this).apply {
            setTextColor(CalamansiTheme.LIME_BRIGHT)
            textSize = 18f
            typeface = Typeface.DEFAULT_BOLD
            background = CalamansiTheme.roundRect(this@GameActivity, 0xA80A120D.toInt(), CalamansiTheme.STROKE, 99, 1)
            setPadding(CalamansiTheme.dp(context, 12), CalamansiTheme.dp(context, 4), CalamansiTheme.dp(context, 12), CalamansiTheme.dp(context, 4))
            visibility = View.GONE
        }
        root.addView(
            fastForwardView,
            FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP or Gravity.END).apply {
                topMargin = CalamansiTheme.dp(this@GameActivity, 8)
                rightMargin = CalamansiTheme.dp(this@GameActivity, 10)
            },
        )

        sidePanel = SidePanel(this, object : SidePanel.Host {
            override fun titleName(): String = titleName
            override fun titleId(): String = titleId
            override fun driverLabel(): String =
                if (customDriver.isNotBlank() && lastStatsObj?.optString("driver_warning", "").isNullOrBlank()) GpuDriverDownloader.labelOf(customDriver)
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
            override fun saveSyncStatus(): String = CalamansiNativeSaveSync.get(this@GameActivity).statusBadgeText()
            override fun stateRows(close: () -> Unit): List<View> = stateMenu?.rows(close).orEmpty()
            override fun isPaused(): Boolean = paused.get()
            override fun setPaused(p: Boolean) {
                paused.set(p)
                runState.set("paused", p)
                bottomPresentation?.updateStripButtons(paused.get(), swapScreens, bottomDimmed)
            }
            override fun currentResScale(): Int = resScale
            override fun setResScale(scale: Int) {
                resScale = scale.coerceIn(1, 4)
                if (titleId.isNotBlank()) prefs.edit().putInt("scale_$titleId", resScale).apply()
                NativeBridge.nativeSetResScale(resScale)
            }
            override fun isHalfResBottom(): Boolean = halfResBottom
            override fun setHalfResBottom(on: Boolean) {
                halfResBottom = on
                if (titleId.isNotBlank()) prefs.edit().putBoolean("half_bottom_$titleId", on).apply()
                NativeBridge.nativeSetHalfResBottom(on)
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
                hudMode = mode.coerceIn(0, 3)
                prefs.edit().putInt("hud_mode", hudMode).apply()
                hudView?.visibility = if (hudMode == 2) View.GONE else View.VISIBLE
                perfGraph?.visibility = if (hudMode == 3) View.VISIBLE else View.GONE
            }
            override fun pace(): PaceControls = pace
            override fun paceChanged() = showFastForward()
            override fun deviceStatus(): DeviceStatus = deviceStatus
            override fun readStats(): JSONObject? = lastStatsObj
            override fun releaseGameInputs() = releaseInputs()
            override fun controlsChanged() {
                keyMap = Controls.load(prefs)
            }
            override fun restartGame(clearShaders: Boolean) = confirmRestart(clearShaders)
            override fun exitGame() {
                finish()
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
        // the game that stopped before Android made this activity again is not started behind its message
        savedInstanceState?.getString(STOPPED_MESSAGE)?.let {
            sessionStarted.set(true)
            showStopped(it, savedInstanceState.getBoolean(STOPPED_REBUILD))
        }
        running.set(true)
        uiHandler.postDelayed(hudUpdater, 1000L)
    }

    override fun onStart() {
        super.onStart()
        resetBottomRetry()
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
        backgroundPaused.set(false)
        runState.set("resumed", true)
        hideSystemBars()
    }

    override fun onPause() {
        backgroundPaused.set(true)
        runState.set("resumed", false)
        touchPressed = false
        pace.release()
        showFastForward()
        if (isFinishing) endGame()
        super.onPause()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        runState.set("focused", hasFocus)
    }

    override fun onSaveInstanceState(outState: Bundle) {
        stoppedMessage?.let {
            outState.putString(STOPPED_MESSAGE, it)
            outState.putBoolean(STOPPED_REBUILD, stoppedRebuild)
        }
        super.onSaveInstanceState(outState)
    }

    override fun onStop() {
        bottomAway = true
        resetBottomRetry()
        touchPressed = false
        try {
            bottomPresentation?.hide()
        } catch (_: RuntimeException) {
        }
        // Android may end the app from here on without another word; what the game saved is on disk already
        if (sessionStarted.get()) Thread({ NativeBridge.nativeSaveCaches() }, "CalamansiSaveCaches").start()
        super.onStop()
    }

    private fun releaseInputs() {
        pace.release()
        showFastForward()
        buttonsMask.set(0)
        latchedButtonsMask.set(0)
        stickX = 0f
        stickY = 0f
        cstickX = 0f
        cstickY = 0f
        touchPressed = false
        touchLatchFrames = 0
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        Log.i(TAG, "MEMORY trim level $level")
    }

    private fun fastForwardKey(down: Boolean) {
        if (down) pace.press() else pace.release()
        showFastForward()
    }

    private fun showFastForward() {
        val level = pace.fastForwardLevel
        fastForwardView?.text = "» $level×"
        fastForwardView?.visibility = if (level > 1) View.VISIBLE else View.GONE
        bottomPresentation?.showFastForward(level)
    }

    /** Starts the game (again) on the game thread. False when it could not, which the player is told. */
    private fun launchGame(clearShaders: Boolean): Boolean {
        // Before the engine opens any save: hold them for this game, also over a restart, until endGame.
        if (saveGuard == null) {
            try {
                val (guard, note) = SaveTransfer.openForGame(applicationContext, titleId)
                saveGuard = guard
                if (note != null) runOnUiThread { Toast.makeText(this, note, Toast.LENGTH_LONG).show() }
            } catch (e: Exception) {
                Log.e(TAG, "Cannot open saves", e)
                runOnUiThread { showStopped("The saves could not be opened. ${e.message}", false) }
                return false
            }
        }
        if (clearShaders) NativeBridge.nativeClearShaderCache(buildDir)
        ShaderWarmup.apply(prefs, titleId)
        try {
            nativeAnswer(OptionsBridge.nativeSetLaunchOptions(PlayerOptions.launchJson(prefs, titleId)))
        } catch (e: java.io.IOException) {
            Log.e(TAG, "Console settings not used: ${e.message}")
        }
        // One step with endGame's stop: a game must never start after its hold on the saves is gone.
        val startJson = synchronized(running) {
            if (!running.get()) {
                saveGuard?.close()
                return false
            }
            NativeBridge.nativeStartSession(
                buildDir,
                saveRoot,
                customDriver,
                resScale,
                swapScreens,
            )
        }
        val startObj = try { JSONObject(startJson) } catch (_: Exception) { null }
        val err = if (startObj == null) "The game could not start." else startObj.optString("error", "")
        if (startObj == null || err.isNotBlank()) {
            Log.e(TAG, "Session launch failed: $err")
            val rebuild = startObj?.optBoolean("rebuild", false) ?: false
            runOnUiThread { showStopped(err, rebuild) }
            return false
        }
        Log.i(TAG, "SESSION_STARTED $startJson")
        lastStatsObj = startObj
        pace.loadProfile(startObj)
        allowBgPause = startObj.optBoolean("bg_pause", true)
        if (antiAliasing != 0) {
            NativeBridge.nativeSetAntiAliasing(antiAliasing)
        }
        NativeBridge.nativeSetHalfResBottom(halfResBottom)
        SoundSettings.apply(prefs)
        val driverWarning = startObj.optString("driver_warning", "")
        if (driverWarning.isNotBlank()) {
            runOnUiThread { Toast.makeText(this, "$driverWarning. Using the system's driver.", Toast.LENGTH_LONG).show() }
        }
        ShaderWarmup.hold(this, { running.get() && startRequest.get() == 0 }) { buttonsMask.get() != 0 || touchPressed }
        return true
    }

    /** What a turn of the game returned, see [NativeBridge.nativeIdle]. Game thread. */
    private fun handleTurn(result: Int) {
        if (result == 0) return
        if (result > 0) {
            runOnUiThread { bottomScreenFailed(result) }
            return
        }
        setGameLive(false)
        val message = NativeBridge.nativeTakeEndedMessage()
        runOnUiThread { showStopped(message, false) }
    }

    private fun setGameLive(live: Boolean) {
        gameLive = live
        runState.set("game", live)
    }

    /** Tells the player why the game stopped and leads back to the library, or starts it again. */
    private fun showStopped(message: String, canRebuild: Boolean) {
        if (isFinishing || isDestroyed || stoppedDialog != null) return
        stoppedMessage = message
        stoppedRebuild = canRebuild
        fun acknowledged() {
            stoppedDialog = null
            stoppedMessage = null
        }
        stoppedDialog = gameStoppedDialog(
            this,
            message,
            canRebuild,
            onRestart = { acknowledged(); restart(START) },
            onRebuild = {
                acknowledged()
                startActivity(
                    Intent(this, MainActivity::class.java)
                        .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
                        .putExtra("action", "build")
                        .putExtra("title_id", titleId),
                )
                finish()
            },
            onLeave = { acknowledged(); finish() },
        ).also { it.getButton(DialogInterface.BUTTON_POSITIVE)?.requestFocus() }
    }

    private fun confirmRestart(clearShaders: Boolean) {
        AlertDialog.Builder(this)
            .setTitle(if (clearShaders) "Clear the shader cache and restart?" else "Restart the game?")
            .setMessage(
                if (clearShaders) "Progress since your last save is lost, and scenes can stutter until their shaders are compiled again."
                else "Progress since your last save is lost.",
            )
            .setPositiveButton("Restart") { _, _ ->
                sidePanel?.close()
                restart(if (clearShaders) START_WITHOUT_SHADERS else START)
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun restart(kind: Int) {
        paused.set(false)
        runState.set("paused", false)
        bottomPresentation?.updateStripButtons(false, swapScreens, bottomDimmed)
        startRequest.set(kind)
        // none yet when this activity was made again with a stopped game's message
        if (gameThread == null) startNativeSessionAndLoop()
    }

    private fun startNativeSessionAndLoop() {
        // Explicit 8 MiB native stack so recomp_abi::stack_limit() (1 MiB below SP) never underflows ART's 1 MiB default stack
        gameThread = Thread(null, {
            android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_DISPLAY)

            var hints: PerformanceHints? = null
            // The runtime paces the frames (crates/ctr-runtime/src/performance.rs)
            while (running.get()) {
                val start = startRequest.getAndSet(0)
                if (start != 0) {
                    setGameLive(false)
                    val launched = launchGame(clearShaders = start == START_WITHOUT_SHADERS)
                    hints?.close()
                    hints = if (launched) {
                        PerformanceHints.start(this, NativeBridge.nativeHintThreads(), PaceControls.frameNs(pace.speedLimit))
                    } else {
                        null
                    }
                    setGameLive(launched)
                }
                gameThreadJobs.poll()?.invoke()
                if (!gameLive || paused.get() || stateHeld.get() || (allowBgPause && backgroundPaused.get())) {
                    // a paused game still takes new surfaces and settings, and shows its picture on them
                    if (gameLive) handleTurn(NativeBridge.nativeIdle())
                    try { Thread.sleep(16) } catch (_: InterruptedException) {}
                    continue
                }
                pace.applyChanges()?.let { hints?.setFrameTime(it) }
                val effectiveButtons = buttonsMask.get() or latchedButtonsMask.get()
                if (latchedFramesLeft.get() > 0 && latchedFramesLeft.decrementAndGet() == 0) {
                    latchedButtonsMask.set(0)
                }
                val effectiveTouch = touchPressed || touchLatchFrames > 0
                if (touchLatchFrames > 0) {
                    touchLatchFrames--
                }
                val result = NativeBridge.nativeStepFrame(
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
                handleTurn(result)
                val workNs = NativeBridge.nativePaceFrame()
                hints?.report(workNs)
            }
            hints?.close()
        }, "CalamansiNativeLoop", 8L * 1024L * 1024L).apply { start() }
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
                runOnUiThread {
                    resetBottomRetry()
                    attachSecondaryDisplayIfPresent()
                }
            }

            override fun onDisplayRemoved(displayId: Int) {
                runOnUiThread {
                    resetBottomRetry()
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

            override fun onDisplayChanged(displayId: Int) {
                runOnUiThread {
                    // changes come often, only the failed display turning on or off is worth new tries
                    val state = dm.getDisplay(displayId)?.state
                    if (displayId == failedDisplay && state != null && state != failedDisplayState) {
                        failedDisplayState = state
                        resetBottomRetry()
                        attachSecondaryDisplayIfPresent()
                    }
                }
            }
        }
        displayListener = listener
        dm.registerDisplayListener(listener, null)
        attachSecondaryDisplayIfPresent()
    }

    private fun attachSecondaryDisplayIfPresent() {
        if (bottomPresentation != null || bottomAway || isFinishing || isDestroyed) return
        if (bottomRetryPending || bottomRetry.givenUp()) return
        val dm = displayManager ?: (getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager) ?: return
        val secondary = BottomDisplayHelper.secondDisplay(this, dm)
        if (secondary != null) {
            try {
                bottomPresentation = BottomScreenPresentation(this, secondary).apply { show() }
                Log.i(TAG, "Attached secondary display id=${secondary.displayId} \"${secondary.name}\"")
            } catch (e: Exception) {
                retryBottomLater(secondary, "could not be shown: ${e.message}")
            }
        }
    }

    /** The native side gave up on the bottom surface of this generation. */
    private fun bottomScreenFailed(generation: Int) {
        val failed = bottomPresentation?.takeIf { it.generation == generation } ?: return
        try {
            failed.dismiss()
        } catch (_: RuntimeException) {
        }
        bottomPresentation = null
        retryBottomLater(failed.display, "lost its surface")
    }

    private fun retryBottomLater(display: Display, why: String) {
        failedDisplay = display.displayId
        failedDisplayState = display.state
        val delay = bottomRetry.failed()
        val next = if (delay < 0) "no more tries until the game is on screen again or a display changes" else "next try in $delay ms"
        Log.w(TAG, "Bottom screen on display $failedDisplay $why; $next")
        if (delay >= 0 && !bottomAway) {
            bottomRetryPending = true
            uiHandler.postDelayed(retryBottom, delay)
        }
    }

    private fun resetBottomRetry() {
        bottomRetry.reset()
        bottomRetryPending = false
        uiHandler.removeCallbacks(retryBottom)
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
        val generation = SurfaceGeneration.next()
        private var brightnessFollower: BottomDisplayHelper.BrightnessFollower? = null
        private var stripStats: TextView? = null
        private var pauseBtn: TextView? = null
        private var swapBtn: TextView? = null
        private var dimBtn: TextView? = null
        private var fastForwardBtn: TextView? = null
        private var deviceBar: TextView? = null

        override fun onCreate(savedInstanceState: Bundle?) {
            super.onCreate(savedInstanceState)
            window?.addFlags(
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                    or WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON,
            )
            // the theme's own background would flash before the first picture
            window?.setBackgroundDrawable(ColorDrawable(Color.BLACK))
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
                        NativeBridge.nativeSetSurface(1, generation, holder.surface, width, height)
                    }
                    override fun surfaceDestroyed(holder: SurfaceHolder) {
                        NativeBridge.nativeSetSurface(1, generation, null, 0, 0)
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
                    runState.set("paused", paused.get())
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

            fastForwardBtn = stripPill("»", CalamansiTheme.LIME_BRIGHT) {
                runOnUiThread {
                    // held keys work through the button; a tap here starts and stops fast forward in both modes
                    if (pace.fastForwardHold && pace.fastForwardLevel > 1) pace.release() else pace.press()
                    showFastForward()
                }
            }
            strip.addView(fastForwardBtn)

            root.addView(strip)
            deviceBar = TextView(context).apply {
                setTextColor(CalamansiTheme.TEXT_SECONDARY)
                setBackgroundColor(0xFF080F0A.toInt())
                textSize = 10f
                typeface = Typeface.MONOSPACE
                maxLines = 1
                gravity = Gravity.CENTER
                visibility = View.GONE
            }
            root.addView(deviceBar, ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)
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

        fun showFastForward(level: Int) {
            fastForwardBtn?.text = if (level > 1) "» $level×" else "»"
        }

        /** The device bar's text, or null to leave the bar out. */
        fun showDeviceBar(text: String?) {
            deviceBar?.text = text
            deviceBar?.visibility = if (text != null) View.VISIBLE else View.GONE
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
        if (keyCode == pace.fastForwardKey) {
            if (event?.repeatCount == 0) fastForwardKey(down = true)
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
        if (keyCode == pace.fastForwardKey) {
            fastForwardKey(down = false)
            return true
        }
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

    /**
     * Closes the game, once. Done as soon as this activity is paused for good: Android may destroy it only after the
     * next game's activity has started, and would then close that game and let save sync at its open saves.
     */
    private fun endGame() {
        if (gameEnded) return
        gameEnded = true
        running.set(false)
        try { gameThread?.join(2000) } catch (_: InterruptedException) {}
        try { bottomPresentation?.dismiss() } catch (_: RuntimeException) {}
        bottomPresentation = null
        synchronized(running) {
            NativeBridge.nativeStopSession()
            saveGuard?.close()
        }
        CalamansiNativeSaveSync.gameEnded(applicationContext)
    }

    override fun onDestroy() {
        sensorManager?.unregisterListener(this)
        uiHandler.removeCallbacks(hudUpdater)
        uiHandler.removeCallbacks(retryBottom)
        getSystemService(PowerManager::class.java)?.removeThermalStatusListener(thermalListener)
        deviceStatus.close()
        stoppedDialog?.dismiss()
        endGame()
        displayListener?.let { l ->
            try { displayManager?.unregisterDisplayListener(l) } catch (_: RuntimeException) {}
        }
        displayListener = null
        super.onDestroy()
    }
}
