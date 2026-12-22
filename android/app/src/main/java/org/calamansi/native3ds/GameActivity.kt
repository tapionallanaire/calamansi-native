package org.calamansi.native3ds

import android.app.AlertDialog
import android.app.Presentation
import android.content.ComponentName
import android.content.Context
import android.content.DialogInterface
import android.content.Intent
import android.content.ServiceConnection
import android.content.res.Configuration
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
import android.os.IBinder
import android.os.Looper
import android.os.SystemClock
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
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import org.calamansi.native3ds.saves.SaveTransfer
import org.calamansi.native3ds.saves.SaveVault
import org.calamansi.native3ds.settings.LiveSettings
import org.calamansi.native3ds.settings.Row
import org.calamansi.native3ds.settings.Scope
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.sync.CalamansiNativeSaveSync
import org.calamansi.native3ds.textures.TexturePackManager
import org.calamansi.native3ds.ui.RunningGame
import org.calamansi.native3ds.ui.Seams
import org.json.JSONObject
import java.io.File
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/**
 * Dual-screen native arm64 AOT + Vulkan 1.3 direct-swapchain + AAudio WSOLA game host
 * with Peanuts-caliber slide-in SidePanel overlay.
 */
class GameActivity : AppCompatActivity(), SensorEventListener, RunningGame {

    companion object {
        private const val TAG = "CalamansiNative"
        private const val START = 1
        private const val START_WITHOUT_SHADERS = 2
        private const val STOPPED_MESSAGE = "stopped_message"
        private const val STOPPED_REBUILD = "stopped_rebuild"
        private const val SENSOR_PERIOD_US = 10_000
        private const val TOUCH_NOTHING = -1 // nativeMapTouch: no bottom screen there
        private const val TOUCH_POPUP = -2 // nativeMapTouch: open or close the one-screen popup
        /** Frames after which the game counts as started (about 5 s): a crash before them is one of its start. */
        private const val STARTED_FRAMES = 300L
        private const val CLOSE_SECONDS = 15L
    }

    private val running = AtomicBoolean(false)
    private val paused = AtomicBoolean(false)
    private val backgroundPaused = AtomicBoolean(false)
    private val stateHeld = AtomicBoolean(false)
    private val gameThreadJobs = ConcurrentLinkedQueue<() -> Unit>()
    private val sessionStarted = AtomicBoolean(false)
    /** The start the game thread is asked for: 0, [START] or [START_WITHOUT_SHADERS]. */
    private val startRequest = AtomicInteger(START)
    /** Whether a game is loaded and has not ended. Written by the game thread. */
    @Volatile private var gameLive = false
    private var gameEnded = false
    private val runState = RunStateLog(TAG)
    private val topGeneration = SurfaceGeneration.next()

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
    private var antiAliasing = 0 // 0=Off, 1=FXAA, 2=FXAA High, 3=Sharp, 4=Pixels
    private var swapScreens = false
    private var halfResBottom = false
    private var screens = ScreenSettings.from(emptyMap())
    private var hudMode = 0 // 0=Full, 1=Compact, 2=Hidden, 3=Graph
    @Volatile private var allowBgPause = true
    @Volatile private var lastStatsObj: JSONObject? = null

    private var gameThread: Thread? = null
    private var hudView: TextView? = null
    private var hudColumn: LinearLayout? = null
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
    private var topView: SurfaceView? = null
    private val capture by lazy { PhoneCapture(this) }
    private var sensorManager: SensorManager? = null
    private val uiHandler = Handler(Looper.getMainLooper())
    private var hudTickCount = 0
    private var perfGraph: PerfGraphView? = null
    private var fastForwardView: TextView? = null
    private lateinit var pace: PaceControls
    private lateinit var deviceStatus: DeviceStatus
    private var recallMessagesShown = -1 // none looked at yet

    private val prefs get() = appPrefs(this)
    private var saveSyncStatus = ""
    @Volatile private var nativeStarted = false
    private val closed = CountDownLatch(1)
    private var launcherAlive: ServiceConnection? = null

    /** Android brought this window back after its process was gone: there is no game in it to go on with. */
    private var stale = false
    private var inputSettings = InputSettings()
    private val gameInput = GameInput { action, down -> appActions[action]?.invoke(down) }

    /** What the app's own controls do; only actions listed here can be bound. Called with true on press, false on release. */
    private val appActions = mutableMapOf<AppAction, (Boolean) -> Unit>(
        AppAction.PANEL to { down: Boolean -> if (down) sidePanel?.open() },
        AppAction.PAUSE to { down: Boolean -> if (down) setPaused(!paused.get()) },
        AppAction.SWAP_SCREENS to { down: Boolean -> if (down) toggleScreens() },
        AppAction.QUICK_SAVE to { down: Boolean -> if (down) stateMenu?.quickSave() },
        AppAction.QUICK_LOAD to { down: Boolean -> if (down) stateMenu?.quickLoad() },
        AppAction.FAST_FORWARD to ::fastForwardKey,
        AppAction.FAST_FORWARD_DOWN to { down: Boolean -> if (down) { pace.slower(); showFastForward() } },
        AppAction.MOTION_GATE to { down: Boolean -> // GameInput acts on it; where it does nothing there it opens the touch screen
            if (down && inputSettings.stickMotion != InputSettings.STICK_MOTION_HELD && hasOneScreen()) toggleScreens()
        },
    )
    private val keyboard by lazy { GameKeyboard(this) }
    private var touchControls: TouchControls? = null
    private var touchEditor: TouchEditor? = null
    private var pauseButton: TextView? = null
    private var touchScreenButton: TextView? = null
    @Volatile private var topCursor: CursorView? = null
    @Volatile private var bottomCursor: CursorView? = null
    private var edgeSwipedAt = -600L
    private var touchFinger = -1 // the pointer that is on the bottom screen
    private var followingMotion = false
    private var pausedBeforeEditor = false

    private val hudUpdater = object : Runnable {
        override fun run() {
            if (!running.get()) return
            showTouchScreenButton()
            if (gameLive) {
                val json = NativeBridge.nativeGetStatsJson()
                try {
                    val obj = JSONObject(json)
                    lastStatsObj = obj
                    FrameGeneration.tell(this@GameActivity, obj)
                    val recalls = obj.optInt("recall_messages", 0)
                    val newRecall = recallMessagesShown in 0 until recalls
                    recallMessagesShown = recalls
                    if (newRecall) {
                        Toast.makeText(this@GameActivity, obj.optString("recall_message"), Toast.LENGTH_SHORT).show()
                    }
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
                    if (obj.optLong("frame_count") >= STARTED_FRAMES) GameSession.reached(this@GameActivity, GameSession.State.RUNNING)
                    val perf = String.format(
                        "PERF fps=%.1f frame_ms=%.2f emu_ms=%.2f pres_ms=%.2f scale=%dx dual=%b aot=%.2f%% vs=%d pipes=%d audio_behind=%.1fms audio_ratio=%.3f xruns=%d drop_ms=%d backend=%s speed=%.0f%% present_fps=%.1f",
                        fps, frameMs, emuMs, presMs, scale, dual, aotPct, vs, pipes,
                        audBehind, audRatio, audXruns, audDrop,
                        obj.optString("backend_label", ""), speed, obj.optDouble("present_fps", 0.0),
                    )
                    FlightLog.note(perf)
                    if (hudTickCount % 2 == 0) Log.i(TAG, perf)
                } catch (_: Exception) {
                }

                if (!backgroundPaused.get()) capture.poll()
            }
            uiHandler.postDelayed(this, 1000L)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState != null && !savedInstanceState.containsKey(STOPPED_MESSAGE)) {
            // starting its old game again would skip the save sync, and ask to switch when another one is being started
            stale = true
            return
        }
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        hideSystemBars()

        titleId = intent.getStringExtra("title_id") ?: ""
        Seams.displays.attach(this) // before the first look at a setting: it says whether the docked ones count
        FrameGeneration.configure(this, titleId)
        FrameGeneration.preferPanel(this, titleId, window, BottomDisplayHelper.displayOf(this), null)
        titleName = intent.getStringExtra("title_name") ?: titleId.ifBlank { "Calamansi Native" }
        buildDir = intent.getStringExtra("build_dir") ?: ""
        saveRoot = intent.getStringExtra("save_root") ?: ""
        customDriver = intent.getStringExtra("custom_driver") ?: ""
        readSettings()
        // a start that was asked to go another way than the settings say (MainActivity.handleAutomationIntent)
        resScale = intent.getIntExtra("res_scale", resScale).coerceIn(1, 4)
        swapScreens = intent.getBooleanExtra("swap_screens", swapScreens)
        saveSyncStatus = intent.getStringExtra("save_sync_status") ?: ""
        GameSession.begin(this, titleId, titleName, customDriver.isNotBlank())
        FlightLog.start(
            this,
            FlightLog.header(this, titleId, titleName, "${resScale}x aa=$antiAliasing swap=$swapScreens driver=${customDriver.substringAfterLast('/').ifBlank { "system" }}"),
        )
        FlightLog.watch(this)
        keepLauncherAlive()
        requestedOrientation = screens.requestedOrientation()
        NativeBridge.nativeSetScreens(screens.toJson())
        pace = PaceControls(prefs, titleId)
        deviceStatus = DeviceStatus(applicationContext)
        applyControls()

        val root = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
        }

        val topSurface = SurfaceView(this).apply {
            holder.addCallback(object : SurfaceHolder.Callback {
                override fun surfaceCreated(holder: SurfaceHolder) {}
                override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                    FrameGeneration.preferPanel(this@GameActivity, titleId, window, BottomDisplayHelper.displayOf(this@GameActivity), holder.surface)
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
                if (sidePanel?.isOpen() != true) {
                    handleTouchEvent(0, v.width, v.height, ev)
                }
                true
            }
        }
        root.addView(topSurface)
        topView = topSurface
        topCursor = CursorView(this).also { root.addView(it) }
        stateMenu = StateMenu(this, topSurface, StateFiles(File(saveRoot), titleId), object : StateMenu.Host {
            override fun holdGame(held: Boolean) {
                if (!held) releaseGameInputs() // presses and touches made while it was held are not the game's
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
            override fun stateLoaded() = setPaused(false)
        })

        hudView = TextView(this).apply {
            text = "● Pre-warming ${resScale}x Vulkan shaders..."
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
            textSize = 11f
            typeface = Typeface.MONOSPACE
            background = CalamansiTheme.roundRect(this@GameActivity, CalamansiTheme.OVERLAY, CalamansiTheme.STROKE, 99, 1)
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
        this.hudColumn = hudColumn
        root.addView(hudColumn, FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        fastForwardView = TextView(this).apply {
            setTextColor(CalamansiTheme.LIME_BRIGHT)
            textSize = 18f
            typeface = Typeface.DEFAULT_BOLD
            background = CalamansiTheme.roundRect(this@GameActivity, CalamansiTheme.OVERLAY, CalamansiTheme.STROKE, 99, 1)
            setPadding(CalamansiTheme.dp(context, 12), CalamansiTheme.dp(context, 4), CalamansiTheme.dp(context, 12), CalamansiTheme.dp(context, 4))
            visibility = View.GONE
        }
        touchControls = TouchControls(this, gameInput, appActions.keys, ::placeHud).also { root.addView(it) }
        pauseButton = CalamansiTheme.pillButton(
            this, "Pause", CalamansiTheme.OVERLAY, CalamansiTheme.CITRUS_GOLD, CalamansiTheme.STROKE,
        ) { setPaused(!paused.get()) }.also { it.isFocusable = false } // the controller stays with the game
        touchScreenButton = CalamansiTheme.pillButton(
            this, "Touch", CalamansiTheme.OVERLAY, CalamansiTheme.TEXT_PRIMARY, CalamansiTheme.STROKE, 99,
        ) { toggleScreens() }.also {
            it.isFocusable = false
            it.contentDescription = "Show or hide the 3DS touch screen"
        }
        val corner = LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            addView(fastForwardView)
            addView(
                touchScreenButton,
                LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                    leftMargin = CalamansiTheme.dp(this@GameActivity, 8)
                },
            )
            addView(
                pauseButton,
                LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                    leftMargin = CalamansiTheme.dp(this@GameActivity, 8)
                },
            )
        }
        root.addView(
            corner,
            FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP or Gravity.END).apply {
                topMargin = CalamansiTheme.dp(this@GameActivity, 8)
                rightMargin = CalamansiTheme.dp(this@GameActivity, 10)
            },
        )
        showPauseButton()

        showTouchScreenButton()

        sidePanel = SidePanel(this, object : SidePanel.Host {
            override fun titleName(): String = titleName
            override fun titleId(): String = titleId
            override fun driverLabel(): String =
                if (customDriver.isNotBlank() && lastStatsObj?.optString("driver_warning", "").isNullOrBlank()) GpuDriverDownloader.labelOf(customDriver)
                else "System Vulkan 1.3 (Adreno)"
            override fun saveRoot(): String = saveRoot
            override fun isDualScreen(): Boolean = bottomPresentation != null
            override fun isBottomDimmed(): Boolean = bottomDimmed
            override fun setBottomDimmed(dimmed: Boolean) = this@GameActivity.setBottomDimmed(dimmed)
            override fun texturePackStatus(): String {
                val info = if (titleId.isNotBlank()) TexturePackManager.inspect(this@GameActivity, titleId) else null
                return when {
                    info != null && info.enabled -> "${info.pngCount} PNGs"
                    info != null -> "PAUSED"
                    else -> "OFF"
                }
            }
            override fun saveSyncStatus(): String = saveSyncStatus
            override fun stateRows(close: () -> Unit): List<View> = stateMenu?.rows(close).orEmpty()
            override fun isPaused(): Boolean = paused.get()
            override fun setPaused(p: Boolean) = this@GameActivity.setPaused(p)
            override fun currentResScale(): Int = resScale
            override fun setResScale(scale: Int) {
                resScale = scale.coerceIn(1, 4)
                keep("scale", resScale)
                NativeBridge.nativeSetResScale(resScale)
            }
            override fun isHalfResBottom(): Boolean = halfResBottom
            override fun setHalfResBottom(on: Boolean) {
                halfResBottom = on
                keep("half_bottom", on)
                NativeBridge.nativeSetHalfResBottom(on)
            }
            override fun currentAntiAliasing(): Int = antiAliasing
            override fun setAntiAliasing(mode: Int) {
                antiAliasing = mode.coerceIn(0, 4)
                if (titleId.isNotBlank()) settings.setPictureMode(titleId, docked, antiAliasing)
                NativeBridge.nativeSetAntiAliasing(antiAliasing)
            }
            override fun isSwapScreens(): Boolean = swapScreens
            override fun toggleScreens() = this@GameActivity.toggleScreens()
            override fun screens(): ScreenSettings = screens
            override fun setScreens(settings: ScreenSettings) {
                screens = settings
                if (titleId.isNotBlank()) this@GameActivity.settings.setScreens(titleId, docked, settings)
                NativeBridge.nativeSetScreens(settings.toJson())
                requestedOrientation = settings.requestedOrientation()
            }
            override fun currentHudMode(): Int = hudMode
            override fun setHudMode(mode: Int) {
                hudMode = mode.coerceIn(0, 3)
                keep("hud_mode", hudMode)
                showHud()
            }
            override fun pace(): PaceControls = pace
            override fun paceChanged() = showFastForward()
            override fun deviceStatus(): DeviceStatus = deviceStatus
            override fun readStats(): JSONObject? = lastStatsObj
            override fun releaseGameInputs() = this@GameActivity.releaseGameInputs()
            override fun controlsChanged() = this@GameActivity.controlsChanged()
            override fun restartGame(clearShaders: Boolean) = confirmRestart(clearShaders)
            override fun appActions(): Set<AppAction> = this@GameActivity.appActions.keys
            override fun recalibrateMotion() = centreMotion()
            override fun editTouchControls() = this@GameActivity.editTouchControls()
            override fun frameGenerationChanged() {
                FrameGeneration.configure(this@GameActivity, titleId)
                FrameGeneration.preferPanel(this@GameActivity, titleId, window, BottomDisplayHelper.displayOf(this@GameActivity), topSurface.holder.surface)
            }
            override fun exitGame() = stopGame()
        })
        root.addView(
            sidePanel,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
            ),
        )

        setContentView(root)

        sensorManager = getSystemService(Context.SENSOR_SERVICE) as? SensorManager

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
        if (stale) return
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
        if (stale) {
            finish() // to the launcher, unless onNewIntent, which comes first, has sent the player on
            return
        }
        backgroundPaused.set(false)
        runState.set("resumed", true)
        hideSystemBars()
        applyMotion()
        followMotionSensors(true)
    }

    /** Another window (a dialog, the system's) took the input: what was held is let go of there. */
    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (stale) return
        runState.set("focused", hasFocus)
        if (hasFocus) {
            hideSystemBars()
            gameInput.focusBack()
        } else {
            releaseGameInputs()
        }
    }

    override fun onPause() {
        if (stale) return super.onPause()
        backgroundPaused.set(true)
        runState.set("resumed", false)
        releaseGameInputs()
        followMotionSensors(false)
        capture.stop()
        if (isFinishing) endGame()
        super.onPause()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        stoppedMessage?.let {
            outState.putString(STOPPED_MESSAGE, it)
            outState.putBoolean(STOPPED_REBUILD, stoppedRebuild)
        }
        super.onSaveInstanceState(outState)
    }

    override fun onStop() {
        if (stale) return super.onStop()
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

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        hideSystemBars()
        applyMotion()
        sidePanel?.displaysChanged()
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
        PokemonOptions.apply(prefs, titleId) // after it, which replaces every switch an earlier game's player set
        try {
            nativeAnswer(OptionsBridge.nativeSetLaunchOptions(PlayerOptions.launchJson(prefs, titleId)))
        } catch (e: java.io.IOException) {
            Log.e(TAG, "Console settings not used: ${e.message}")
        }
        if (!running.get()) return false
        // the player's seat in a wireless room, which the launcher's process had until now
        intent.getStringExtra(WirelessRoom.EXTRA)?.let {
            intent.removeExtra(WirelessRoom.EXTRA)
            val problem = NativeBridge.nativeWirelessTakeOver(it)
            if (problem.isNotEmpty()) runOnUiThread { Toast.makeText(this, "You are not in the room: $problem", Toast.LENGTH_LONG).show() }
        }
        val startJson = NativeBridge.nativeStartSession(
            buildDir,
            saveRoot,
            customDriver,
            resScale,
            swapScreens,
        )
        val startObj = try { JSONObject(startJson) } catch (_: Exception) { null }
        val err = if (startObj == null) "The game could not start." else startObj.optString("error", "")
        if (startObj == null || err.isNotBlank()) {
            Log.e(TAG, "Session launch failed: $err")
            val rebuild = startObj?.optBoolean("rebuild", false) ?: false
            runOnUiThread { showStopped(err, rebuild) }
            return false
        }
        nativeStarted = true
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
        ShaderWarmup.hold(this, { running.get() && startRequest.get() == 0 }) { gameInput.step().buttons != 0 || touchPressed }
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
        keyboard.dismiss()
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
                GameSession.reached(this, GameSession.State.CLOSING) // the build waits for this process, see leaveFor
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
        setPaused(false)
        startRequest.set(kind)
        // none yet when this activity was made again with a stopped game's message
        if (gameThread == null) startNativeSessionAndLoop()
    }

    private fun startNativeSessionAndLoop() {
        // Explicit 8 MiB native stack so recomp_abi::stack_limit() (1 MiB below SP) never underflows ART's 1 MiB default stack
        gameThread = Thread(null, {
            android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_DISPLAY)

            var hints: PerformanceHints? = null
            var keyboardSerial = 0
            var stickMotion = false
            NativeBridge.nativeMotionSuspend(false)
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
                val pad = gameInput.step()
                if (pad.stickMotion != stickMotion) {
                    stickMotion = pad.stickMotion
                    NativeBridge.nativeMotionSuspend(stickMotion)
                }
                val finger = touchPressed || touchLatchFrames > 0
                if (touchLatchFrames > 0) {
                    touchLatchFrames--
                }
                val result = NativeBridge.nativeStepFrame(
                    pad.buttons,
                    pad.stickX,
                    pad.stickY,
                    pad.cstickX,
                    pad.cstickY,
                    finger || pad.tap,
                    if (finger) touchX else pad.cursorX,
                    if (finger) touchY else pad.cursorY,
                    if (stickMotion) pad.tiltX else tiltX,
                    if (stickMotion) pad.tiltY else tiltY,
                )
                handleTurn(result)
                showCursor(pad)
                val open = NativeBridge.nativeKeyboardSerial()
                if (open != keyboardSerial) {
                    keyboardSerial = open
                    uiHandler.post { keyboard.follow(open) }
                }
                val workNs = NativeBridge.nativePaceFrame()
                hints?.report(workNs)
            }
            hints?.close()
            closeSession()
        }, "CalamansiNativeLoop", 8L * 1024L * 1024L).apply { start() }
    }

    private fun setPaused(pause: Boolean) {
        if (!pause) {
            gameInput.dropTaps()
            touchLatchFrames = 0
        }
        paused.set(pause)
        runState.set("paused", pause)
        pauseButton?.text = if (pause) "Resume" else "Pause"
        bottomPresentation?.updateStripButtons(pause, swapScreens, bottomDimmed)
    }

    private fun setSwapScreens(swap: Boolean) {
        swapScreens = swap
        keep("swap", swap)
        NativeBridge.nativeSetSwapScreens(swap)
        bottomPresentation?.updateStripButtons(paused.get(), swap, bottomDimmed)
    }

    // ---- settings ----

    private val settings get() = SettingsStore.of(this)
    private val docked get() = settings.docked(titleId)

    private fun keep(id: String, value: Any) {
        val row = SettingsTable[id]
        if (titleId.isNotBlank() || row.scope == Scope.APP) settings.set(row, titleId, docked, value)
    }

    private fun readSettings() {
        val store = settings
        val docked = store.docked(titleId)
        resScale = store.nativeScale(titleId, docked)
        antiAliasing = store.pictureMode(titleId, docked)
        swapScreens = store.on("swap", titleId)
        halfResBottom = store.on("half_bottom", titleId)
        screens = store.screens(titleId, docked)
        hudMode = store.number("hud_mode")
        bottomDimmed = store.on("bottom_dim")
    }

    override fun settingChanged(row: Row?) {
        if (stale) return
        readSettings()
        LiveSettings.send(this, titleId, docked, row)
        if (row == null || row.group == "Speed") {
            pace.reload()
            showFastForward()
            FrameGeneration.preferPanel(this, titleId, window, BottomDisplayHelper.displayOf(this), topView?.holder?.surface)
        }
        if (row == null || row.section == SettingsTable.CONTROLS) controlsChanged()
        requestedOrientation = screens.requestedOrientation()
        showHud()
        bottomPresentation?.setDimmed(bottomDimmed)
        bottomPresentation?.updateStripButtons(paused.get(), swapScreens, bottomDimmed)
    }

    private fun controlsChanged() {
        applyControls()
        touchControls?.refresh()
        showPauseButton()
    }

    private fun showHud() {
        hudView?.visibility = if (hudMode == 2) View.GONE else View.VISIBLE
        perfGraph?.visibility = if (hudMode == 3) View.VISIBLE else View.GONE
    }

    private fun setBottomDimmed(dimmed: Boolean) {
        bottomDimmed = dimmed
        keep("bottom_dim", dimmed)
        bottomPresentation?.setDimmed(dimmed)
    }

    // ---- what the menus ask for (ui/Seams.kt) ----

    override fun titleId(): String = titleId
    override fun openPanel() { sidePanel?.open() }
    override fun togglePause() = setPaused(!paused.get())
    override fun restartGame() = confirmRestart(false)
    override fun stopGame() = askToLeave("Exit $titleName?", "Exit") { finish() }
    override fun editTouchButtons() = editTouchControls()

    override fun centreMotion() {
        NativeBridge.nativeMotionReset()
        Toast.makeText(this, "Hold the handheld still for a second", Toast.LENGTH_SHORT).show()
    }

    /** Whether the bottom screen comes over the top one here, which swapping opens and closes. */
    private fun hasOneScreen(): Boolean {
        val upright = resources.configuration.orientation == Configuration.ORIENTATION_PORTRAIT
        return bottomPresentation == null &&
            screens[if (upright) ScreenSettings.PORTRAIT_LAYOUT else ScreenSettings.LAYOUT] == "one_screen"
    }

    private fun showTouchScreenButton() {
        touchScreenButton?.visibility = if (hasOneScreen()) View.VISIBLE else View.GONE
    }

    /** Swaps the screens, or opens or closes the touch screen, also one the game brought by itself. */
    private fun toggleScreens() {
        if (hasOneScreen()) {
            // a touch held across the change would land elsewhere
            touchPressed = false
            touchLatchFrames = 0
            if (!swapScreens && NativeBridge.nativeDismissTouchScreen()) return
        }
        setSwapScreens(!swapScreens)
    }

    private fun releaseGameInputs() {
        pace.release()
        showFastForward()
        gameInput.releaseAll()
        touchControls?.release()
        touchPressed = false
        touchLatchFrames = 0
    }

    /** Takes the buttons, sticks and motion as the player set them, for this game or for all. */
    private fun applyControls() {
        inputSettings = InputSettings.load(prefs, titleId)
        gameInput.configure(Controls.load(prefs, titleId), inputSettings)
        applyMotion()
        if (!backgroundPaused.get()) followMotionSensors(true)
    }

    private fun applyMotion() {
        @Suppress("DEPRECATION")
        val rotation = windowManager.defaultDisplay.rotation
        val s = inputSettings
        NativeBridge.nativeMotionSettings(
            s.motion == InputSettings.MOTION_GYROSCOPE, rotation, s.gyroSensitivity, s.invertPitch, s.invertYaw, s.invertRoll,
        )
    }

    /** Reads the motion sensors while the game is in front and the player has not turned them off. */
    private fun followMotionSensors(inFront: Boolean) {
        val wanted = inFront && inputSettings.motion != InputSettings.MOTION_OFF
        if (wanted == followingMotion) return
        val sensors = sensorManager ?: return
        followingMotion = wanted
        sensors.unregisterListener(this)
        NativeBridge.nativeMotionReset()
        tiltX = 0f
        tiltY = 0f
        if (!wanted) return
        for (type in intArrayOf(Sensor.TYPE_ACCELEROMETER, Sensor.TYPE_GYROSCOPE)) {
            sensors.getDefaultSensor(type)?.let { sensors.registerListener(this, it, SENSOR_PERIOD_US) }
        }
    }

    /** Game thread: the right stick's cursor, over the bottom screen wherever it is drawn. */
    private fun showCursor(pad: GameInput.Frame) {
        val place = if (pad.cursor) NativeBridge.nativeBottomPlace() else null
        val cursors = arrayOf(topCursor, bottomCursor)
        for ((slot, view) in cursors.withIndex()) {
            if (place != null && place[0].toInt() == slot) view?.moveTo(place, pad.cursorX, pad.cursorY) else view?.hide()
        }
    }

    /** The metrics pill leaves its corner to the on-screen L and ZL while those show. */
    private fun placeHud(touchControlsShown: Boolean) {
        val hud = hudColumn ?: return
        hud.layoutParams = (hud.layoutParams as FrameLayout.LayoutParams).apply {
            gravity = Gravity.TOP or if (touchControlsShown) Gravity.CENTER_HORIZONTAL else Gravity.START
        }
    }

    private fun showPauseButton() {
        pauseButton?.visibility = if (prefs.getBoolean(ControlsTab.KEY_PAUSE_BUTTON, false)) View.VISIBLE else View.GONE
    }

    /** The on-screen controls' editor over the paused game. */
    private fun editTouchControls() {
        if (touchEditor != null) return
        sidePanel?.close()
        pausedBeforeEditor = paused.get()
        setPaused(true)
        touchControls?.editing = true
        touchEditor = TouchEditor(this, appActions.keys, ::closeTouchEditor).also {
            (sidePanel?.parent as ViewGroup).addView(it)
        }
    }

    private fun closeTouchEditor() {
        val editor = touchEditor ?: return
        touchEditor = null
        (editor.parent as? ViewGroup)?.removeView(editor)
        touchControls?.editing = false
        setPaused(pausedBeforeEditor)
    }

    /** A touch on the second display: an edge swipe opens the panel, the rest is the game's while it has the focus. */
    private fun bottomTouch(swipe: EdgeSwipe, view: View, ev: MotionEvent) {
        when (swipe.onTouch(ev.actionMasked, ev.x, ev.y, view.width)) {
            EdgeSwipe.Touch.HELD -> {
                if (ev.actionMasked != MotionEvent.ACTION_DOWN) return
                val x = ev.x
                val y = ev.y
                view.postDelayed({ if (swipe.stillThere()) gameTouch(view, MotionEvent.ACTION_DOWN, x, y) }, EdgeSwipe.HOLD_MS)
            }
            EdgeSwipe.Touch.TAP -> {
                gameTouch(view, MotionEvent.ACTION_DOWN, ev.x, ev.y)
                gameTouch(view, MotionEvent.ACTION_UP, ev.x, ev.y)
            }
            EdgeSwipe.Touch.GAME -> gameTouch(view, ev.actionMasked, ev.x, ev.y)
        }
    }

    private fun gameTouch(view: View, action: Int, x: Float, y: Float) {
        if (!hasWindowFocus()) {
            touchPressed = false
            return
        }
        val now = SystemClock.uptimeMillis()
        val event = MotionEvent.obtain(now, now, action, x, y, 0)
        handleTouchEvent(1, view.width, view.height, event)
        event.recycle()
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
                        sidePanel?.displaysChanged()
                    }
                }
            }

            override fun onDisplayChanged(displayId: Int) {
                runOnUiThread {
                    applyMotion() // a half turn changes nothing else than the rotation the sensors are read with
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
                val presentation = BottomScreenPresentation(this, secondary)
                // Android ends a Presentation whose display changed (its density, say): make another
                presentation.setOnDismissListener {
                    if (bottomPresentation === presentation) {
                        bottomPresentation = null
                        attachSecondaryDisplayIfPresent()
                        sidePanel?.displaysChanged()
                    }
                }
                presentation.show()
                bottomPresentation = presentation
                sidePanel?.displaysChanged()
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
        sidePanel?.displaysChanged()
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

    /** [slot] is the display's, 0 the top one. The bottom screen can be on either, or be only part of a view. */
    private fun handleTouchEvent(slot: Int, viewW: Int, viewH: Int, ev: MotionEvent) {
        val action = ev.actionMasked
        val dragging = action == MotionEvent.ACTION_MOVE
        when (action) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN, MotionEvent.ACTION_MOVE -> {
                // the first finger on the bottom screen is the 3DS's one, whatever others rest on the display
                if (if (dragging) !touchPressed else touchPressed && action == MotionEvent.ACTION_POINTER_DOWN) return
                val at = if (dragging) ev.findPointerIndex(touchFinger) else ev.actionIndex
                val hit = if (at < 0) TOUCH_NOTHING else NativeBridge.nativeMapTouch(slot, ev.getX(at), ev.getY(at), viewW, viewH, dragging)
                if (hit >= 0) {
                    touchX = hit and 0xFFFF
                    touchY = hit shr 16
                    if (!touchPressed) touchLatchFrames = 3
                    touchFinger = ev.getPointerId(at)
                    touchPressed = true
                } else if (dragging) {
                    touchPressed = false
                } else if (hit == TOUCH_POPUP && action == MotionEvent.ACTION_DOWN) {
                    toggleScreens()
                }
            }
            MotionEvent.ACTION_POINTER_UP -> if (ev.getPointerId(ev.actionIndex) == touchFinger) touchPressed = false
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> touchPressed = false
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
            val swipe = EdgeSwipe(resources.displayMetrics.density) {
                runOnUiThread {
                    edgeSwipedAt = SystemClock.uptimeMillis()
                    sidePanel?.toggle()
                }
            }
            val sv = SurfaceView(context).apply {
                isHapticFeedbackEnabled = true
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
                    bottomTouch(swipe, v, ev)
                    true
                }
            }
            val screen = FrameLayout(context).apply {
                addView(sv)
                bottomCursor = CursorView(context).also { addView(it) }
            }
            root.addView(screen, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))

            // Hairline divider
            root.addView(
                View(context).apply { setBackgroundColor(CalamansiTheme.STROKE_SOFT) },
                LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, CalamansiTheme.dp(context, 1).coerceAtLeast(1)),
            )

            // Unobtrusive Peanuts-caliber companion strip below the 3DS touch viewport
            val strip = LinearLayout(context).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                setBackgroundColor(CalamansiTheme.BG)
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
                runOnUiThread { toggleScreens() }
            }
            strip.addView(swapBtn)

            pauseBtn = stripPill(if (paused.get()) "Resume" else "Pause", CalamansiTheme.CITRUS_GOLD) {
                runOnUiThread { setPaused(!paused.get()) }
            }
            strip.addView(pauseBtn)

            dimBtn = stripPill(if (bottomDimmed) "Bright" else "Dim", CalamansiTheme.TEXT_SECONDARY) {
                runOnUiThread {
                    setBottomDimmed(!bottomDimmed)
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
                setBackgroundColor(CalamansiTheme.BG)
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

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        // the system may send Back for the swipe that just moved the panel as well
        if (event.keyCode == KeyEvent.KEYCODE_BACK && SystemClock.uptimeMillis() - edgeSwipedAt < 600L) return true
        if (touchEditor != null) {
            if (event.keyCode != KeyEvent.KEYCODE_BACK) return super.dispatchKeyEvent(event)
            if (event.action == KeyEvent.ACTION_UP) closeTouchEditor()
            return true
        }
        val sp = sidePanel
        if (sp != null && sp.isOpen()) {
            if (event.action == KeyEvent.ACTION_UP) gameInput.keyUp(event.keyCode)
            if (sp.handleKeyEvent(event)) return true
        }
        return super.dispatchKeyEvent(event)
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
        if (keyCode == KeyEvent.KEYCODE_BACK || keyCode == KeyEvent.KEYCODE_ESCAPE) {
            if ((event?.repeatCount ?: 0) == 0) sidePanel?.toggle()
            return true
        }
        if (touchEditor == null) {
            // an unbound button taken by nobody comes back from Android as Back or D-pad centre (3DS A)
            if (gameInput.keyDown(keyCode, event?.repeatCount ?: 0) || KeyEvent.isGamepadButton(keyCode)) return true
        }
        return super.onKeyDown(keyCode, event)
    }

    override fun onKeyUp(keyCode: Int, event: KeyEvent?): Boolean {
        if (gameInput.keyUp(keyCode) || (touchEditor == null && KeyEvent.isGamepadButton(keyCode))) return true
        return super.onKeyUp(keyCode, event)
    }

    override fun onGenericMotionEvent(event: MotionEvent?): Boolean {
        val sp = sidePanel
        val joystick = event != null && (event.source and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
        val live = sp?.isOpen() != true && touchEditor == null
        if (event != null && joystick) gameInput.axes(PadAxes(event), live)
        if (event != null && sp != null && sp.isOpen()) {
            if (sp.handleMotionEvent(event)) return true
        }
        if (joystick) return true
        return super.onGenericMotionEvent(event)
    }

    override fun onSensorChanged(event: SensorEvent?) {
        val (x, y, z) = event?.values ?: return
        val gyroscope = event.sensor.type == Sensor.TYPE_GYROSCOPE
        NativeBridge.nativeMotionSample(gyroscope, x, y, z, event.timestamp)
        if (!gyroscope) {
            // what a game without the gyroscope gets instead (CALAMANSI_DEVICE_MOTION, or a handheld that has none)
            tiltX = (y / 9.81f).coerceIn(-1f, 1f) * 0.5f
            tiltY = (x / 9.81f).coerceIn(-1f, 1f) * 0.5f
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

    /**
     * Has the game thread close the game, once. Asked for as soon as this activity is paused for good: Android may
     * destroy it much later, and the launcher waits for this process before it starts the next game.
     */
    private fun endGame() {
        if (gameEnded) return
        gameEnded = true
        running.set(false)
        GameSession.reached(this, GameSession.State.CLOSING)
        if (gameThread == null) Thread(::closeSession).start()
        try { bottomPresentation?.dismiss() } catch (_: RuntimeException) {}
        bottomPresentation = null
        watchClose()
    }

    override fun onDestroy() {
        if (stale) return super.onDestroy()
        followMotionSensors(false)
        keyboard.dismiss()
        uiHandler.removeCallbacksAndMessages(null)
        deviceStatus.close()
        Seams.displays.detach()
        stoppedDialog?.dismiss()
        endGame()
        displayListener?.let { l ->
            try { displayManager?.unregisterDisplayListener(l) } catch (_: RuntimeException) {}
        }
        displayListener = null
        launcherAlive?.let { unbindService(it) }
        launcherAlive = null
        super.onDestroy()
        uiHandler.post(::endProcess)
    }

    /** On the game's own thread, after its last frame: the runtime writes its saves and caches here, however long it takes. */
    private fun closeSession() {
        NativeBridge.nativeStopSession()
        saveGuard?.close()
        WirelessRoom.giveBack(applicationContext)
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

    /** The launcher's process builds a game or keeps a wireless room open, and Android would end it out of sight. */
    private fun keepLauncherAlive() {
        if (!intent.getBooleanExtra("keep_launcher", false)) return
        val connection = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName?, service: IBinder?) {}
            override fun onServiceDisconnected(name: ComponentName?) {}
        }
        bindService(Intent(this, KeepAlive::class.java), connection, Context.BIND_AUTO_CREATE or Context.BIND_IMPORTANT)
        launcherAlive = connection
    }

    /** Pauses the game while it asks; anything but [yes] goes back to it as it was. */
    private fun askToLeave(question: String, yes: String, leave: () -> Unit) {
        val wasPaused = paused.get()
        setPaused(true)
        AlertDialog.Builder(this)
            .setTitle(question)
            .setMessage("Progress since your last save in the game is lost.")
            .setPositiveButton(yes) { _, _ -> leave() }
            .setNegativeButton("Keep playing", null)
            .setOnDismissListener {
                if (isFinishing) return@setOnDismissListener // it stays paused: no frame after the player said to leave
                setPaused(wasPaused)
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
        // nothing is lost while no game runs: it stopped by itself, or is still loading
        if (!gameLive || intent.getBooleanExtra("no_prompt", false)) switch()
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
