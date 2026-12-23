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
import android.graphics.Rect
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
import androidx.activity.ComponentActivity
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.emulation.EmulatedGame
import org.calamansi.native3ds.emulation.EmulationAsks
import org.calamansi.native3ds.emulation.SharedSave
import org.calamansi.native3ds.ingame.ButtonRecording
import org.calamansi.native3ds.ingame.GameHost
import org.calamansi.native3ds.ingame.Hud
import org.calamansi.native3ds.ingame.MenuKeys
import org.calamansi.native3ds.ingame.Menus
import org.calamansi.native3ds.ingame.PlayTime
import org.calamansi.native3ds.ingame.nextLayout
import org.calamansi.native3ds.saves.SaveTransfer
import org.calamansi.native3ds.saves.SaveVault
import org.calamansi.native3ds.settings.LiveSettings
import org.calamansi.native3ds.settings.Row
import org.calamansi.native3ds.settings.Scope
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.settings.Way
import org.calamansi.native3ds.sync.CalamansiNativeSaveSync
import org.calamansi.native3ds.ui.Haptics
import org.calamansi.native3ds.ui.Icons
import org.calamansi.native3ds.ui.Motion
import org.calamansi.native3ds.ui.PadFocus
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Themes
import org.calamansi.native3ds.ui.Toasts
import org.calamansi.native3ds.ui.Ui
import org.json.JSONObject
import java.io.File
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference

/** A game that runs, natively or in emulation: its two screens, its input, and the menus and numbers over it (ingame). */
class GameActivity : ComponentActivity(), SensorEventListener, GameHost {

    companion object {
        private const val TAG = "CalamansiNative"
        private const val STOPPED_MESSAGE = "stopped_message"
        private const val STOPPED_REBUILD = "stopped_rebuild"
        private const val SENSOR_PERIOD_US = 10_000
        private const val TOUCH_NOTHING = -1 // nativeMapTouch: no bottom screen there
        private const val TOUCH_POPUP = -2 // nativeMapTouch: open or close the one-screen popup
        /** Frames after which the game counts as started (about 5 s): a crash before them is one of its start. */
        private const val STARTED_FRAMES = 300L
        private const val CLOSE_SECONDS = 15L
        private const val SAVE_PLAY_TIME_MS = 60_000L
        private const val HUD_MS = 1000L
        private const val CHIPS_DP = 48f
    }

    private val running = AtomicBoolean(false)
    private val paused = AtomicBoolean(false)
    private val backgroundPaused = AtomicBoolean(false)
    private val stateHeld = AtomicBoolean(false)
    private val gameThreadJobs = ConcurrentLinkedQueue<() -> Unit>()
    private val sessionStarted = AtomicBoolean(false)
    /** The start the game thread is asked for, with what becomes of the buttons; null when none is. */
    private val startRequest = AtomicReference<ButtonRecording.Mode?>(ButtonRecording.Mode.OFF)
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
    override var titleName = ""
        private set
    private var buildDir = ""
    override var saveRoot = ""
        private set
    @Volatile private var saveGuard: SaveVault.Guard? = null
    private var customDriver = ""
    private var resScale = 2
    private var antiAliasing = 0 // SettingsStore.pictureMode
    private var swapScreens = false
    private var halfResBottom = false
    private var screens = ScreenSettings.from(emptyMap())
    @Volatile private var allowBgPause = true
    @Volatile private var lastStatsObj: JSONObject? = null

    private var gameThread: Thread? = null
    private lateinit var root: FrameLayout
    private lateinit var hud: Hud
    override lateinit var menus: Menus
        private set
    private lateinit var recording: ButtonRecording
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
    private val capture by lazy { PhoneCapture(this, way) }
    private var asks: EmulationAsks? = null // in emulation only
    private var sensorManager: SensorManager? = null
    private val uiHandler = Handler(Looper.getMainLooper())
    private var hudTickCount = 0
    private lateinit var pace: PaceControls
    override lateinit var device: DeviceStatus
        private set

    /** How long this session was played, the part of it that is not on disk yet, and when it was last added to. */
    private var played = 0L
    private var unsavedPlay = 0L
    private var playedAt = 0L
    private var recallMessagesShown = -1 // none looked at yet

    private val prefs get() = appPrefs(this)
    @Volatile private var nativeStarted = false
    private val closed = CountDownLatch(1)
    private var launcherAlive: ServiceConnection? = null

    /** Android brought this window back after its process was gone: there is no game in it to go on with. */
    private var stale = false
    private var inputSettings = InputSettings()
    private val gameInput = GameInput { action, down -> appActions[action]?.invoke(down) }

    /** What the app's own controls do; only actions listed here can be bound. Called with true on press, false on release. */
    private val appActions = mutableMapOf<AppAction, (Boolean) -> Unit>(
        AppAction.MENU to { down: Boolean -> if (down) menus.button.down() else menus.button.up() },
        AppAction.PAUSE to { down: Boolean -> if (down) setPaused(!paused.get()) },
        AppAction.SWAP_SCREENS to { down: Boolean -> if (down) toggleScreens() },
        AppAction.QUICK_SAVE to { down: Boolean -> if (down) stateMenu?.quickSave() },
        AppAction.QUICK_LOAD to { down: Boolean -> if (down) stateMenu?.quickLoad() },
        AppAction.FAST_FORWARD to ::fastForwardKey,
        AppAction.FAST_FORWARD_DOWN to { down: Boolean -> if (down) { pace.slower(); showFastForward() } },
        AppAction.MOTION_GATE to { down: Boolean -> // GameInput acts on it; where it does nothing there it opens the touch screen
            if (down && inputSettings.stickMotion != InputSettings.STICK_MOTION_HELD && hasOneScreen()) toggleScreens()
        },
        AppAction.NEXT_LAYOUT to { down: Boolean -> if (down) showNextLayout() },
        AppAction.CLOSE_GAME to { down: Boolean -> if (down) stopGame() },
        AppAction.SWAP_STICK to { down: Boolean -> if (down) swapStickAndPad() },
    )
    private val keyboard by lazy { GameKeyboard(this) }
    private var touchControls: TouchControls? = null
    private var touchEditor: TouchEditor? = null

    /** The small buttons in a corner of the picture, each there while it is of use. */
    private lateinit var chips: LinearLayout
    private lateinit var pausedChip: TextView
    private lateinit var fastForwardChip: TextView
    private lateinit var touchScreenChip: TextView
    private lateinit var menuChip: View
    @Volatile private var topCursor: CursorView? = null
    @Volatile private var bottomCursor: CursorView? = null
    private var edgeSwipedAt = -600L
    private var touchFinger = -1 // the pointer that is on the bottom screen
    private var followingMotion = false
    private var shownLook: Any? = null
    private var pausedBeforeEditor = false

    private val hudUpdater = object : Runnable {
        override fun run() {
            if (!running.get()) return
            showChips()
            countPlayTime()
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
                        Toasts.makeText(this@GameActivity, obj.optString("recall_message"), 0).show()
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

                    if (pace.deviceBar || hud.readsDevice || menus.isOpen) device.refresh()
                    // one display has no room below it for the device bar, so it goes with the numbers
                    val bar = if (pace.deviceBar) device.line() else null
                    hud.show(obj, device, bar.takeIf { bottomPresentation == null })
                    bottomPresentation?.showDeviceBar(bar)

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
            } else {
                hud.starting(stoppedMessage == null)
            }
            uiHandler.postDelayed(this, HUD_MS)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        Themes.apply(this) // ui.ThemeStart does this in the launcher's process only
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
        if (way == Way.EMULATION) FrameGeneration.emulationRate = 60f
        FrameGeneration.preferPanel(this, titleId, window, BottomDisplayHelper.displayOf(this), null)
        titleName = intent.getStringExtra("title_name") ?: titleId.ifBlank { "Game" }
        buildDir = intent.getStringExtra("build_dir") ?: ""
        saveRoot = intent.getStringExtra("save_root") ?: ""
        customDriver = intent.getStringExtra("custom_driver") ?: ""
        readSettings()
        // a start that was asked to go another way than the settings say (MainActivity.handleAutomationIntent)
        resScale = intent.getIntExtra("res_scale", resScale).coerceIn(1, 8)
        swapScreens = intent.getBooleanExtra("swap_screens", swapScreens)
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
        device = DeviceStatus(applicationContext)
        recording = ButtonRecording(File(saveRoot), GameKey.programId(titleId), way)
        applyControls()

        root = FrameLayout(this).apply {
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
            setOnTouchListener(ScreenTouch(0, resources.displayMetrics.density))
            addOnLayoutChangeListener { v, _, _, _, _, _, _, _, _ ->
                // Android's own back swipe leaves the edges to the menus, as far as it lets an app ask for them
                val edge = Ui.dp(this@GameActivity, EdgeSwipe.EDGE_DP.toFloat())
                v.systemGestureExclusionRects = listOf(Rect(0, 0, edge, v.height), Rect(v.width - edge, 0, v.width, v.height))
            }
        }
        root.addView(topSurface)
        topView = topSurface
        topCursor = CursorView(this).also { root.addView(it) }
        stateMenu = StateMenu(this, topSurface, moments(), object : StateMenu.Host {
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
            override fun stateLoaded() {
                recording.finish() // the runtime stopped it: the game is not the one from the start any more
                setPaused(false)
            }
        })

        hud = Hud(this)
        root.addView(hud, FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        chips = makeChips()
        root.addView(chips, FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, Ui.dp(this, CHIPS_DP)))
        touchControls = TouchControls(this, gameInput) { showChips() }.also { root.addView(it) }
        menus = Menus(this, this)
        shownLook = look(resources.configuration)
        root.addView(menus, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        showChips()
        setContentView(root)

        sensorManager = getSystemService(Context.SENSOR_SERVICE) as? SensorManager

        setupSecondaryDisplay()
        tellRates()
        // the game that stopped before Android made this activity again is not started behind its message
        savedInstanceState?.getString(STOPPED_MESSAGE)?.let {
            sessionStarted.set(true)
            showStopped(it, savedInstanceState.getBoolean(STOPPED_REBUILD))
        }
        running.set(true)
        uiHandler.postDelayed(hudUpdater, HUD_MS)
        if (way == Way.EMULATION) {
            asks = EmulationAsks(this, object : EmulationAsks.Host {
                override fun starting(says: String) {
                    if (!gameLive) hud.starting(stoppedMessage == null, says)
                }

                override fun rate(rate: Float) {
                    FrameGeneration.emulationRate = rate
                    preferPanel()
                }

                override fun recorded() {
                    if (recording.mode == ButtonRecording.Mode.RECORDING) sayRecorded() else recording.finish()
                    menus.refresh()
                }
            }).also { it.follow() }
        }
    }

    private fun preferPanel() = FrameGeneration.preferPanel(this, titleId, window, BottomDisplayHelper.displayOf(this), topView?.holder?.surface)

    private fun moments() = StateFiles.of(File(saveRoot), titleId, way)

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
        Haptics.refresh(this) // the launcher's process reads these for itself only
        Motion.refresh(this)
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
        savePlayTime()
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
        if (stale) return
        hideSystemBars()
        applyMotion()
        val look = look(newConfig)
        if (look != shownLook) {
            shownLook = look
            Themes.apply(this)
            menus.restyle()
        }
        displaysChanged()
    }

    /** The emulation times its pictures by what the displays do. */
    private fun tellRates() {
        if (way == Way.EMULATION) EmulatedGame.tellRates(BottomDisplayHelper.displayOf(this), bottomPresentation?.display)
    }

    /** What the menus' colours and sizes depend on. */
    private fun look(config: Configuration) = Triple(config.uiMode and Configuration.UI_MODE_NIGHT_MASK, config.densityDpi, config.fontScale)

    /** A display came or went, or the device was turned: other settings are of use. */
    private fun displaysChanged() {
        tellRates()
        showChips()
        menus.refresh()
    }

    private fun fastForwardKey(down: Boolean) {
        if (down) pace.press() else pace.release()
        showFastForward()
    }

    private fun showFastForward() {
        fastForwardChip.text = "Fast ${pace.fastForwardLevel}x"
        showChips()
    }

    private fun makeChips() = LinearLayout(this).apply {
        gravity = Gravity.CENTER_VERTICAL
        setPadding(Ui.dp(context, 6f), 0, Ui.dp(context, 6f), 0)
        val gap = Ui.dp(context, 4f)
        fun chip(view: View, says: String) = view.also {
            it.contentDescription = says
            it.isFocusable = false // the controller stays with the game
            addView(it, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { setMargins(gap, 0, gap, 0) })
        }
        fastForwardChip = Hud.pill(context, "") { stepFastForward() }.also { chip(it, "Fast forward") }
        touchScreenChip = Hud.pill(context, "Touch") { toggleScreens() }.also { chip(it, "Show or hide the 3DS touch screen") }
        pausedChip = Hud.pill(context, "Paused") { setPaused(false) }.also { chip(it, "Paused. Resume") }
        menuChip = chip(
            Ui.iconButton(context, R.drawable.pi_menu, "Menu", Ui.Kind.TONAL) { menus.openGameMenu() }.apply { setImageDrawable(Icons.get(context, "menu", Icons.Ink.NORMAL)) },
            "Menu",
        )
    }

    /** Shows the chips that are of use, and puts the numbers where chips and touch buttons leave room. */
    private fun showChips() {
        fun View.show(on: Boolean) { visibility = if (on) View.VISIBLE else View.GONE }
        val touch = touchControls?.visibility == View.VISIBLE
        val shown = mapOf(
            fastForwardChip to (pace.fastForwardLevel > 1),
            touchScreenChip to hasOneScreen(),
            pausedChip to paused.get(),
            menuChip to settings.on("pause_button"),
        )
        shown.forEach { (chip, on) -> chip.show(on) }
        // the touch buttons need the corner
        val at = Gravity.TOP or if (touch) Gravity.CENTER_HORIZONTAL else Gravity.RIGHT
        val place = chips.layoutParams as FrameLayout.LayoutParams
        if (place.gravity != at) chips.layoutParams = place.apply { gravity = at }
        hud.place(touch, chipsAt = at.takeIf { shown.containsValue(true) }, chipsHeight = place.height)
    }

    /** Counts the time since the last tick, unless the game stood still. */
    private fun countPlayTime() {
        val now = SystemClock.elapsedRealtime()
        val ran = gameLive && !paused.get() && !stateHeld.get() && !backgroundPaused.get()
        if (ran && playedAt != 0L) {
            // a tick that comes late, after a stop of the whole device, counts as one
            val time = (now - playedAt).coerceAtMost(2 * HUD_MS)
            played += time
            unsavedPlay += time
            if (unsavedPlay >= SAVE_PLAY_TIME_MS) savePlayTime()
        }
        playedAt = if (ran) now else 0L
    }

    private fun savePlayTime() {
        try {
            PlayTime.add(PlayTime.dir(this), titleId, unsavedPlay)
            unsavedPlay = 0L
        } catch (e: java.io.IOException) {
            Log.w(TAG, "The play time was not kept", e)
        }
    }

    /** Starts the game (again) on the game thread. False when it could not, which the player is told. */
    private fun launchGame(): Boolean {
        // Before the engine opens any save: hold them for this game, also over a restart, until endGame.
        if (saveGuard == null) {
            try {
                val (guard, note) = SaveTransfer.openForGame(applicationContext, titleId)
                saveGuard = guard
                for (say in listOfNotNull(note, SharedSave.beforeStart(applicationContext, titleId, way))) runOnUiThread { Toasts.makeText(this, say, 1).show() }
            } catch (e: Exception) {
                Log.e(TAG, "Cannot open saves", e)
                runOnUiThread { showStopped("The saves could not be opened. ${e.message}", false) }
                return false
            }
        }
        if (way == Way.NATIVE) {
            ShaderWarmup.apply(prefs, titleId)
            PokemonOptions.apply(prefs, titleId) // after it, which replaces every switch an earlier game's player set
        }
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
            if (problem.isNotEmpty()) runOnUiThread { Toasts.makeText(this, "You are not in the room: $problem", 1).show() }
        }
        val startJson = when (way) {
            Way.NATIVE -> NativeBridge.nativeStartSession(
                buildDir,
                saveRoot,
                customDriver,
                resScale,
                swapScreens,
            )
            Way.EMULATION -> EmulatedGame.start(
                this, titleId, titleName, intent.getStringExtra("dump_path").orEmpty(), saveRoot, customDriver, docked,
                scale = resScale.takeIf { intent.hasExtra("res_scale") }, swap = swapScreens,
                recording = recording.forStart,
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
        nativeStarted = true
        Log.i(TAG, "SESSION_STARTED $startJson")
        lastStatsObj = startObj
        pace.loadProfile(startObj)
        allowBgPause = startObj.optBoolean("bg_pause", true)
        if (way == Way.NATIVE) { // emulation got them with its start
            if (antiAliasing != 0) {
                NativeBridge.nativeSetAntiAliasing(antiAliasing)
            }
            NativeBridge.nativeSetHalfResBottom(halfResBottom)
            SoundSettings.apply(prefs)
        }
        val driverWarning = startObj.optString("driver_warning", "")
        if (driverWarning.isNotBlank()) {
            runOnUiThread { Toasts.makeText(this, "$driverWarning. Using the device's own driver.", 1).show() }
        }
        if (way == Way.NATIVE) ShaderWarmup.hold(this, { running.get() && startRequest.get() == null }) { gameInput.step().buttons != 0 || touchPressed }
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
            onRestart = { acknowledged(); restart() },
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
            onEmulate = {
                acknowledged()
                leaveFor(Intent().putExtra("title_id", titleId).putExtra("title_name", titleName).putExtra("way", Way.EMULATION.name))
            }.takeIf { way == Way.NATIVE && Seams.emulation.features().isNotEmpty() },
            onLeave = { acknowledged(); finish() },
        ).also { it.getButton(DialogInterface.BUTTON_POSITIVE)?.requestFocus() }
    }

    /** Starts the game anew, and records or plays back its buttons. */
    private fun restart(buttons: ButtonRecording.Mode = ButtonRecording.Mode.OFF) {
        menus.restarted()
        setPaused(false)
        startRequest.set(buttons)
        // none yet when this activity was made again with a stopped game's message
        if (gameThread == null) startNativeSessionAndLoop()
    }

    /** Game thread. A recording that can't be made or read doesn't keep the game from starting. */
    private fun launch(buttons: ButtonRecording.Mode): Boolean = try {
        recording.start(buttons, ::launchGame)
    } catch (e: java.io.IOException) {
        Log.w(TAG, "No recording", e)
        runOnUiThread { Toasts.makeText(this, "The buttons could not be recorded or played: ${e.message}", 1).show() }
        launchGame()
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
                val start = startRequest.getAndSet(null)
                if (start != null) {
                    setGameLive(false)
                    val launched = launch(start)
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
        runOnUiThread { displaysChanged() }
    }

    private fun setSwapScreens(swap: Boolean) {
        swapScreens = swap
        keep("swap", swap)
        NativeBridge.nativeSetSwapScreens(swap)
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
        bottomDimmed = store.on("bottom_dim")
    }

    override fun settingChanged(row: Row?) {
        if (stale) return
        readSettings()
        LiveSettings.send(this, titleId, docked, way, row)
        if (row == null || row.group == "Speed") {
            pace.reload()
            showFastForward()
            preferPanel()
        }
        if (row == null || row.section == SettingsTable.CONTROLS) {
            applyControls()
            touchControls?.refresh()
        }
        requestedOrientation = screens.requestedOrientation()
        hud.configure()
        showChips()
        bottomPresentation?.setDimmed(bottomDimmed)
    }

    // ---- what the menus ask for (ui/Seams.kt) ----

    override fun titleId(): String = titleId
    override fun togglePause() = setPaused(!paused.get())
    override fun restartGame() = ask("Restart the game?", "Restart") { restart() }
    override fun stopGame() = ask("Stop the game?", "Stop") { finish() }
    override fun leaveGame() = finish()
    override val way by lazy { if (intent.getStringExtra("way") == Way.EMULATION.name) Way.EMULATION else Way.NATIVE }
    override fun stats(): JSONObject? = lastStatsObj.takeIf { gameLive }
    override fun paused() = paused.get()
    override fun sessionTime() = played
    override fun twoDisplays() = bottomPresentation != null
    override fun fastForward() = pace.fastForwardLevel
    override fun stepFastForward() {
        pace.step()
        showFastForward()
    }
    override fun quickSave() { stateMenu?.quickSave() }
    override fun quickLoad() { stateMenu?.quickLoad() }
    override fun openMoments() {
        menus.close()
        stateMenu?.open()
    }
    override fun releaseInputs() = releaseGameInputs()

    override fun recordingState(): String? = when {
        recording.mode == ButtonRecording.Mode.RECORDING -> "Recording"
        recording.playing(lastStatsObj?.optLong("frame_count") ?: 0L) -> "Playing"
        else -> null
    }

    private fun sayRecorded() = Toasts.makeText(this, if (recording.finish()) "Recording saved" else "The recording could not be saved", 0).show()

    /** Both begin at the game's start, so both ask for one. */
    override fun openRecording() {
        val sheet = Sheet(this).setTitle("Record buttons").setNegativeButton("Cancel", null)
        when (recordingState()) {
            "Recording" -> sheet.setMessage("Everything you press is recorded since the game started.").setPositiveButton("Stop recording") { _, _ ->
                sayRecorded()
                menus.refresh()
            }
            "Playing" -> sheet.setMessage("The recording plays, and your own buttons do nothing until it ends. Stopping it starts the game again.")
                .setPositiveButton("Stop and restart") { _, _ -> restart() }
            else -> {
                sheet.setMessage(
                    "Records everything you press, from the start of the game, and plays it back. A recording fits only the save you had when you made it. " +
                        "Both start the game again, and unsaved progress is lost.",
                )
                // the button a pad starts on doesn't replace a recording
                if (recording.saved.isFile) {
                    sheet.setPositiveButton("Play the recording") { _, _ -> restart(ButtonRecording.Mode.PLAYING) }
                        .setNeutralButton("Record anew") { _, _ -> restart(ButtonRecording.Mode.RECORDING) }
                } else {
                    sheet.setPositiveButton("Start recording") { _, _ -> restart(ButtonRecording.Mode.RECORDING) }
                }
            }
        }
        showSafely(sheet)
    }

    /** A question over the game, with the safe answer picked for a controller. */
    private fun showSafely(question: Sheet) {
        val dialog = question.show()
        dialog.window?.let(PadFocus::watch)
        dialog.getButton(AlertDialog.BUTTON_NEGATIVE).requestFocusFromTouch()
    }

    /** The next of the layouts the player picked for this shortcut. */
    private fun showNextLayout() {
        if (twoDisplays()) return Toasts.makeText(this, "Each 3DS screen has its own display here", 0).show()
        val upright = resources.configuration.orientation == Configuration.ORIENTATION_PORTRAIT
        val row = SettingsTable[if (upright) "portrait_layout" else "layout"]
        val next = nextLayout(row.options.filter { it.picked }.map { it.value }, settings.value("layout_cycle") as Set<*>, settings.value(row, titleId, docked)) ?: return
        keep(row.id, next)
        settingChanged(row)
        menus.refresh()
        Toasts.makeText(this, row.say(next), 0).show()
    }

    private fun swapStickAndPad() {
        val row = SettingsTable["left_dpad"]
        val on = !settings.on(row.id, titleId)
        keep(row.id, on)
        settingChanged(row)
        Toasts.makeText(this, if (on) "The left stick is the D-pad" else "The left stick is the Circle Pad", 0).show()
    }

    override fun centreMotion() {
        NativeBridge.nativeMotionReset()
        Toasts.makeText(this, "Hold the device still for a second", 0).show()
    }

    /** Whether the bottom screen comes over the top one here, which swapping opens and closes. */
    private fun hasOneScreen(): Boolean {
        val upright = resources.configuration.orientation == Configuration.ORIENTATION_PORTRAIT
        return bottomPresentation == null &&
            screens[if (upright) ScreenSettings.PORTRAIT_LAYOUT else ScreenSettings.LAYOUT] == "one_screen"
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
        menus.button.drop() // a menu button that is let go of this way opens nothing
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

    /** The on-screen controls' editor over the paused game. */
    override fun editTouchButtons() {
        if (touchEditor != null) return
        menus.close()
        releaseGameInputs()
        pausedBeforeEditor = paused.get()
        setPaused(true)
        touchControls?.editing = true
        showOverlay(false)
        touchEditor = TouchEditor(this, ::closeTouchEditor).also {
            root.addView(it)
            if (menus.byPad) it.post { it.requestFocusFromTouch() }
        }
    }

    /** The controller in the editor, with the buttons the game knows as A and B. */
    private fun editorKey(event: KeyEvent): Boolean {
        val fresh = event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0
        when (MenuKeys.of(Controls.load(prefs, titleId), event.keyCode)) {
            KeyEvent.KEYCODE_BACK, KeyEvent.KEYCODE_ESCAPE -> if (fresh) closeTouchEditor()
            KeyEvent.KEYCODE_DPAD_CENTER, KeyEvent.KEYCODE_ENTER -> if (fresh) currentFocus?.performClick()
            KeyEvent.KEYCODE_BUTTON_X, KeyEvent.KEYCODE_BUTTON_L1, KeyEvent.KEYCODE_BUTTON_R1, null -> {}
            else -> return window.superDispatchKeyEvent(event) // the D-pad moves the focus
        }
        return true
    }

    /** The numbers and chips, which only stand in the way while the touch buttons are placed. */
    private fun showOverlay(on: Boolean) = listOf(hud, chips).forEach { it.alpha = if (on) 1f else 0f }

    private fun closeTouchEditor() {
        val editor = touchEditor ?: return
        touchEditor = null
        (editor.parent as? ViewGroup)?.removeView(editor)
        touchControls?.editing = false
        showOverlay(true)
        setPaused(pausedBeforeEditor)
    }

    /** The touches on a display ([slot], 0 the top one): a swipe in from an edge opens a menu, the rest is the game's. */
    private inner class ScreenTouch(private val slot: Int, density: Float) : View.OnTouchListener {
        /** The game knows of the finger that is down. */
        private var sent = false
        private val swipe = EdgeSwipe(density) { fromLeft ->
            edgeSwipedAt = SystemClock.uptimeMillis()
            when {
                menus.isOpen -> menus.close()
                fromLeft -> menus.openGameMenu()
                else -> menus.openQuickMenu()
            }
        }

        override fun onTouch(view: View, ev: MotionEvent): Boolean {
            val action = ev.actionMasked
            if (action == MotionEvent.ACTION_DOWN) {
                sent = false
                menus.byPad = false
                if (slot == 1) view.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
            }
            when (swipe.onTouch(action, ev.x, ev.y, view.width)) {
                EdgeSwipe.Touch.HELD -> if (action == MotionEvent.ACTION_DOWN) {
                    val x = ev.x
                    val y = ev.y
                    view.postDelayed({ if (swipe.stillThere()) press(view, x, y) }, EdgeSwipe.HOLD_MS)
                }
                EdgeSwipe.Touch.TAP -> {
                    press(view, ev.x, ev.y)
                    game(view, ev)
                }
                EdgeSwipe.Touch.GAME -> {
                    // held back until now, and it turned out to be a drag of the game's
                    if (!sent && action == MotionEvent.ACTION_MOVE) press(view, ev.x, ev.y)
                    if (action == MotionEvent.ACTION_DOWN) sent = true
                    game(view, ev)
                }
            }
            return true
        }

        private fun press(view: View, x: Float, y: Float) {
            sent = true
            val now = SystemClock.uptimeMillis()
            val down = MotionEvent.obtain(now, now, MotionEvent.ACTION_DOWN, x, y, 0)
            game(view, down)
            down.recycle()
        }

        private fun game(view: View, ev: MotionEvent) {
            // the second display has no window of its own that could take the touches from the game
            if (slot == 1 && !hasWindowFocus()) touchPressed = false else handleTouchEvent(slot, view.width, view.height, ev)
        }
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
                        displaysChanged()
                    }
                }
            }

            override fun onDisplayChanged(displayId: Int) {
                runOnUiThread {
                    tellRates()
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
                        displaysChanged()
                    }
                }
                presentation.show()
                bottomPresentation = presentation
                displaysChanged()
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
        displaysChanged()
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
                setOnTouchListener(ScreenTouch(1, resources.displayMetrics.density))
            }
            val screen = FrameLayout(context).apply {
                addView(sv)
                bottomCursor = CursorView(context).also { addView(it) }
            }
            root.addView(screen, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))

            deviceBar = TextView(context).apply {
                setTextColor(Color.LTGRAY)
                textSize = 12f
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

        /** The device bar's text, or null to leave the bar out. */
        fun showDeviceBar(text: String?) {
            deviceBar?.text = text
            deviceBar?.visibility = if (text != null) View.VISIBLE else View.GONE
        }
    }

    override fun dispatchTouchEvent(ev: MotionEvent): Boolean {
        if (!stale && ev.actionMasked == MotionEvent.ACTION_DOWN) menus.byPad = false
        return super.dispatchTouchEvent(ev)
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (stale) return super.dispatchKeyEvent(event)
        // the system may send Back for the swipe that just moved a menu as well
        if (event.keyCode == KeyEvent.KEYCODE_BACK && SystemClock.uptimeMillis() - edgeSwipedAt < 600L) return true
        val open = menus.isOpen
        if (event.action == KeyEvent.ACTION_UP && (open || touchEditor != null)) gameInput.keyUp(event.keyCode)
        if (touchEditor != null) return editorKey(event)
        // what an open menu leaves is for Android to move the focus with, never for the game
        return menus.key(event) || !open && super.dispatchKeyEvent(event)
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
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

    override fun onGenericMotionEvent(event: MotionEvent): Boolean {
        val joystick = event.source and InputDevice.SOURCE_JOYSTICK == InputDevice.SOURCE_JOYSTICK
        if (stale || !joystick) return super.onGenericMotionEvent(event)
        val live = !menus.isOpen && touchEditor == null
        gameInput.axes(PadAxes(event), live)
        return live // from what is left to it Android makes the D-pad presses that move the focus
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
        asks?.stop()
        uiHandler.removeCallbacksAndMessages(null)
        device.close()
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
        recording.finish()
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
    private fun ask(question: String, yes: String, run: () -> Unit) {
        val wasPaused = paused.get()
        var agreed = false
        setPaused(true)
        showSafely(
            Sheet(this).setTitle(question)
                .setMessage("Unsaved progress is lost.")
                .setPositiveButton(yes) { _, _ -> agreed = true; run() }
                .setNegativeButton("Keep playing", null)
                .setOnDismissListener {
                    if (agreed) return@setOnDismissListener // a game that was left stays paused: no frame after the player said so
                    setPaused(wasPaused)
                    hideSystemBars()
                },
        )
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
        else ask("Stop $titleName and start ${intent.getStringExtra("title_name") ?: next}?", "Switch", switch)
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
