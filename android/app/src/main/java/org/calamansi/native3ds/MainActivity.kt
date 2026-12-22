package org.calamansi.native3ds

import android.content.Context
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.hardware.display.DisplayManager
import android.os.Bundle
import android.os.SystemClock
import android.util.Log
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.widget.FrameLayout
import androidx.activity.OnBackPressedCallback
import androidx.core.view.WindowCompat
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.home.GameStart
import org.calamansi.native3ds.home.Home
import org.calamansi.native3ds.home.HomePage
import org.calamansi.native3ds.home.Library
import org.calamansi.native3ds.home.Tab
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.setup.SetupPage
import org.calamansi.native3ds.setup.SetupSteps
import org.calamansi.native3ds.setup.Step
import org.calamansi.native3ds.sync.CalamansiNativeSaveSync
import org.calamansi.native3ds.textures.TexturePackSheet
import org.calamansi.native3ds.ui.Ambient
import org.calamansi.native3ds.ui.BackdropView
import org.calamansi.native3ds.ui.Haptics
import org.calamansi.native3ds.ui.Motion
import org.calamansi.native3ds.ui.PadFocus
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Themes
import org.calamansi.native3ds.ui.Toasts
import org.calamansi.native3ds.ui.Ui
import org.calamansi.native3ds.ui.UiPrefs
import java.io.File
import java.util.concurrent.Executors

/**
 * The app's window: Setup at the first start, then Home. It also shows the chosen game on the bottom screen, and starts
 * games and builds for other apps, for its own home screen icons and for adb.
 */
class MainActivity : OldLauncher() {
    private companion object {
        const val TAG = "CalamansiNative"
        const val TAB = "home_tab"
    }

    private val worker = Executors.newSingleThreadExecutor()
    private lateinit var backdrop: BackdropView
    private lateinit var frame: FrameLayout
    private lateinit var home: HomePage
    private var setup: SetupPage? = null

    /** What the views were made in: another theme, or dark for light, and they are made again. */
    private lateinit var look: String

    private var displayManager: DisplayManager? = null
    private var displayListener: DisplayManager.DisplayListener? = null
    private var launcherBottom: LauncherBottomPresentation? = null
    private var bottomAway = false
    private var greeted = false

    private val libraryListener = { if (setup == null) home.fill() else setup!!.show() }

    private val buildListener = object : BuildJob.Listener {
        private var building: String? = null

        override fun onBuildProgress(state: BuildJob.State) {
            building = state.tid
            showProgress()
        }

        override fun onBuildEnded(succeeded: Boolean) {
            BottomDisplayHelper.ScreensOffOverlay.hide()
            if (GameStart.stopped && !succeeded) BuildJob.dismiss()
            GameStart.stopped = false
            if (setup == null) { if (BuildJob.current?.failed == true) home.failed() else home.fill() }
            val built = building
            if (succeeded) Library.refresh(this@MainActivity) { if (built != null) home.celebrate(built) }
        }

        override fun onQueueChanged() { if (setup == null) home.fill() }
    }

    // keeps the elapsed time going between two progress reports
    private val buildClock = object : Runnable {
        override fun run() {
            showProgress()
            frame.postDelayed(this, 1000L)
        }
    }

    private fun showProgress() {
        val build = BuildJob.current?.takeIf { !it.failed } ?: return
        if (setup == null) home.progress()
        launcherBottom?.updateLiveBuildProgress(build.pct, build.status(SystemClock.elapsedRealtime()).substringAfterLast('\n'))
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        theme.applyStyle(R.style.Calamansi_PlainWidgets, true)
        super.onCreate(savedInstanceState)
        // a phone may be held upright; a handheld's own buttons say which way is up
        requestedOrientation = if (hasOwnButtons()) ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE else ActivityInfo.SCREEN_ORIENTATION_FULL_USER
        look = lookNow()
        Motion.refresh(this)
        Haptics.refresh(this)
        val root = FrameLayout(this)
        root.setBackgroundColor(Ui.col(this, R.color.pn_bg))
        backdrop = BackdropView(this)
        backdrop.stopWhenIdle()
        backdrop.setOnPop { Haptics.play(backdrop, Haptics.Word.TICK) }
        root.addView(backdrop, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        frame = FrameLayout(this)
        root.addView(frame, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        WindowCompat.setDecorFitsSystemWindows(window, false)
        setContentView(root)
        // AppCompat's own views round it keep clear of the bars, which left the edges in another colour after a change of theme
        generateSequence(root.parent) { it.parent }.filterIsInstance<View>().forEach { it.fitsSystemWindows = false }
        PadFocus.watch(window)

        home = HomePage(this, frame, { launcherBottom != null }, ::openSettings, { x, y -> backdrop.popAt(x, y) }, ::pushBottomSnapshot)
        savedInstanceState?.getString(TAB)?.let { home.tab = Tab.valueOf(it) }
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                if (setup?.back() ?: home.back()) return
                if (setup != null && prefs.getBoolean(SetupSteps.DONE_PREF, false)) return showHome()   // opened again from Settings
                isEnabled = false
                onBackPressedDispatcher.onBackPressed()
                isEnabled = true
            }
        })
        setupLauncherBottomDisplay()
        worker.execute {
            runCatching { GameFiles(filesDir, cacheDir).recover() }.onFailure { Log.e(TAG, "Finishing a move of textures", it) }
        }

        // a new start, not Android bringing the app back after its process was gone: that must not start a game again
        val asked = savedInstanceState == null && intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY == 0 && asksForSomething(intent)
        val first = SetupSteps.wanted(prefs.all, File(filesDir, "builds").list()?.isNotEmpty() == true)
        if (!first) prefs.edit().putBoolean(SetupSteps.DONE_PREF, true).apply()
        if (first && !asked) openSetupAt(Step.entries.firstOrNull { it.name == prefs.getString(SetupSteps.STEP_PREF, null) } ?: Step.WELCOME) else showHome()
        if (asked) handleIntent(intent)
    }

    /** Whether the pad is part of the device, as on a handheld. */
    private fun hasOwnButtons() = InputDevice.getDeviceIds().asSequence().mapNotNull(InputDevice::getDevice).any {
        !it.isVirtual && !it.isExternal && it.supportsSource(InputDevice.SOURCE_GAMEPAD) && it.hasKeys(KeyEvent.KEYCODE_BUTTON_A)[0]
    }

    private fun lookNow() = listOf(
        Themes.current(this), UiPrefs.glassPanels(this), getSharedPreferences("calamansi_custom", Context.MODE_PRIVATE).all.hashCode(),
        resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK,
    ).joinToString("|")

    private fun showHome() {
        setup = null
        home.show()
        if (greeted) return
        greeted = true
        warnWithoutVulkan13()
        AppUpdater.checkAtStart(this)
    }

    /** Setup from its first question ([org.calamansi.native3ds.ui.HomePages.openSetup]). */
    fun showSetup() = openSetupAt(Step.WELCOME)

    private fun openSetupAt(step: Step) {
        setup = SetupPage(this, frame, step, ::showHome).also { it.show() }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        if (lookNow() != look) return recreate()
        setup?.show() ?: home.show()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putString(TAB, home.tab.name)
    }

    override fun onStart() {
        super.onStart()
        if (bottomAway) {
            bottomAway = false
            val b = launcherBottom
            if (b != null) {
                try {
                    b.show()
                } catch (_: RuntimeException) {
                    launcherBottom = null
                    attachLauncherBottomIfPresent()
                }
            } else {
                attachLauncherBottomIfPresent()
            }
            pushBottomSnapshot()
        }
    }

    override fun onNewIntent(intent: Intent?) {
        super.onNewIntent(intent)
        if (intent != null) handleIntent(intent)
    }

    override fun onResume() {
        super.onResume()
        if (lookNow() != look) return recreate()
        Motion.refresh(this)
        Haptics.refresh(this)
        backdrop.setRunning(true)
        BuildJob.listener = buildListener
        Library.listeners += libraryListener
        frame.post(buildClock)
        CalamansiNativeSaveSync.home(this)
        WirelessRoom.takeBack(this)
        // the file access may have been given and a build may have ended meanwhile: shown now, and again once the folders were read
        libraryListener()
        Library.refresh(this)
        ExitReports.check(this, ::offerSystemDriver)
    }

    override fun onPause() {
        backdrop.setRunning(false)
        frame.removeCallbacks(buildClock)
        Library.listeners -= libraryListener
        super.onPause()
    }

    override fun onStop() {
        bottomAway = true
        try {
            launcherBottom?.hide()
        } catch (_: RuntimeException) {
        }
        super.onStop()
    }

    override fun onDestroy() {
        if (BuildJob.listener === buildListener) BuildJob.listener = null
        BottomDisplayHelper.ScreensOffOverlay.hide()
        try {
            launcherBottom?.dismiss()
        } catch (_: RuntimeException) {
        }
        launcherBottom = null
        displayListener?.let { l ->
            try {
                displayManager?.unregisterDisplayListener(l)
            } catch (_: RuntimeException) {
            }
        }
        displayListener = null
        worker.shutdown()
        super.onDestroy()
    }

    // ---- keys and touch ----

    private val keyPresses = KeyPresses()

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus) keyPresses.clear()
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        // a button still held from the game or a dialog does nothing here until it is pressed again
        if (!keyPresses.accepts(event.action, event.keyCode, event.repeatCount)) return true
        Ambient.poke(SystemClock.uptimeMillis())
        return (setup?.key(event) ?: home.key(event)) || super.dispatchKeyEvent(event)
    }

    override fun dispatchTouchEvent(event: MotionEvent): Boolean {
        Ambient.poke(SystemClock.uptimeMillis())
        return super.dispatchTouchEvent(event)
    }

    // ---- what other apps and adb ask for ----

    private fun asksForSomething(intent: Intent) = intent.action == Intent.ACTION_VIEW || intent.hasExtra("action")

    private fun handleIntent(intent: Intent) {
        if (!asksForSomething(intent)) return
        if (intent.action != Intent.ACTION_VIEW) return Library.whenKnown { if (!isDestroyed) handleAutomationIntent(intent) }
        // reads the document, which its app may take a while to hand over
        worker.execute {
            val tid = runCatching { LaunchLink.titleId(this, intent) }
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                val id = tid.getOrNull() ?: return@runOnUiThread Toasts.makeText(this, tid.exceptionOrNull()?.message ?: "That is no game of this app.", 1).show()
                Library.whenKnown {
                    if (Library.find(id) != null) openLink(id) else Library.refresh(this) { openLink(id) }
                }
            }
        }
    }

    private fun openLink(tid: String) {
        if (isFinishing || isDestroyed) return
        val game = Library.find(tid)
        when {
            game == null -> Toasts.makeText(this, "This game is not in your game folders.", 1).show()
            game.isBuilt || !GameStart.playable(game) -> GameStart.open(this, game)
            else -> Seams.home.play(this, tid)
        }
    }

    /**
     * For adb and other tools:
     *   --es action build --es title_id 000400000011C400 [--es dump_path /storage/.../game.3ds]
     *   --es action play  --es title_id 000400000011C400 [--ei res_scale 2] [--ez swap_screens true] [--ez no_prompt true]
     *   --es action exit, save_sync, setup, textures or import_textures (--es archive_path)
     * no_prompt: closes another running game without asking.
     */
    private fun handleAutomationIntent(intent: Intent) {
        val action = intent.getStringExtra("action")?.lowercase() ?: return
        when (action) {
            "save_sync" -> return showSaveSync()
            "setup" -> return showSetup()
            "exit" -> {
                if (GameSession.open(this) != null) startActivity(Intent(this, GameActivity::class.java).putExtra("exit", true))
                return
            }
        }
        val tid = intent.getStringExtra("title_id")?.let(GameKey::normalize) ?: return
        if (!GameKey.isKey(tid) || !Library.isSupported(tid)) {
            Log.e(TAG, "AUTOMATION action=$action status=ERROR msg=title_id is not a supported game's")
            return
        }
        val dump = intent.getStringExtra("dump_path")?.takeIf { File(it).isFile }
        if (dump != null) {
            prefs.edit().putString("dump_$tid", dump).apply()
            Library.refresh(this)
        }
        val name = intent.getStringExtra("title_name") ?: Library.find(tid)?.name ?: Library.supported.firstOrNull { it.tid == GameKey.programId(tid) }?.name ?: tid
        when (action) {
            "textures" -> openTexturePackSheet(tid, name)
            "import_textures" -> (intent.getStringExtra("archive_path") ?: intent.getStringExtra("zip_path"))?.let(::File)?.takeIf { it.isFile }?.let {
                TexturePackSheet.installLocalFileWithProgress(this, tid, it) { refresh() }
            }
            "build" -> buildFor(tid, name, dump ?: Library.find(tid)?.takeIf { it.hasDump }?.dumpPath)
            // only what is asked for: the rest is what the player set, which the game reads itself
            "play" -> GameStart.play(
                this, tid, name, Library.buildDir(this, tid), noPrompt = intent.getBooleanExtra("no_prompt", false),
                scale = intent.getIntExtra("res_scale", 0).takeIf { intent.hasExtra("res_scale") }?.coerceIn(1, 4),
                swap = intent.getBooleanExtra("swap_screens", false).takeIf { intent.hasExtra("swap_screens") },
            )
        }
    }

    private fun buildFor(tid: String, name: String, dump: String?) {
        if (dump == null && !Library.scanned) return Library.refresh(this) { buildFor(tid, name, Library.find(tid)?.takeIf { it.hasDump }?.dumpPath) }
        if (dump == null) {
            Log.e(TAG, "BUILD_RESULT tid=$tid status=ERROR msg=No dump found")
            return
        }
        // the game that asked for its own build is still writing its caches there
        if (GameSession.open(this) == null) GameStart.afterGameClosed(this) { GameStart.build(this, tid, name, dump) }
        else GameStart.build(this, tid, name, dump)
    }

    // ---- what the player should know ----

    private fun usesOwnDriver() = prefs.getString("custom_driver_path", "").orEmpty().isNotBlank()

    /** A game that crashed or hung while it started: the device's own driver when another was in use. */
    private fun offerSystemDriver(failed: ExitReports.FailedStart) {
        val report = failed.report?.let { "\n\nA report is in $it." }.orEmpty()
        val sheet = Sheet(this).setTitle("${failed.note.name} stopped while it was starting").setNegativeButton("Close", null)
            .setNeutralButton("Game page") { _, _ -> Seams.game.open(this, failed.note.titleId) }
        if (failed.note.customDriver && usesOwnDriver()) {
            sheet.setMessage("It used the GPU driver ${File(prefs.getString("custom_driver_path", "").orEmpty()).name}. The device's own driver may work.$report")
                .setPositiveButton("Use the device's driver") { _, _ ->
                    prefs.edit().putString("custom_driver_path", "").apply()
                    refresh()
                }
        } else {
            sheet.setMessage("Another GPU driver may help, or building the game again.$report")
                .setPositiveButton("GPU drivers") { _, _ -> Seams.settings.openDriver(this) }
        }
        sheet.show()
    }

    /** The renderer needs Vulkan 1.3; without it every game would stop at its start with less to go on. */
    private fun warnWithoutVulkan13() {
        if (packageManager.hasSystemFeature(PackageManager.FEATURE_VULKAN_HARDWARE_VERSION, 0x403000) || usesOwnDriver()) return
        Sheet(this).setTitle("This device's GPU driver is too old")
            .setMessage("Games need a newer one (Vulkan 1.3). On a device with an Adreno GPU, a Turnip driver can help.")
            .setPositiveButton("GPU drivers") { _, _ -> Seams.settings.openDriver(this) }
            .setNegativeButton("Close", null)
            .show()
    }

    override fun syncChanged() = pushBottomSnapshot()

    // ---- the bottom screen ----

    private fun setupLauncherBottomDisplay() {
        val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager ?: return
        displayManager = dm
        val listener = object : DisplayManager.DisplayListener {
            override fun onDisplayAdded(displayId: Int) {
                runOnUiThread { attachLauncherBottomIfPresent() }
            }

            override fun onDisplayRemoved(displayId: Int) {
                runOnUiThread {
                    if (launcherBottom?.display?.displayId == displayId) {
                        try {
                            launcherBottom?.dismiss()
                        } catch (_: RuntimeException) {
                        }
                        launcherBottom = null
                        attachLauncherBottomIfPresent()
                    }
                }
            }

            override fun onDisplayChanged(displayId: Int) {}
        }
        displayListener = listener
        dm.registerDisplayListener(listener, null)
        attachLauncherBottomIfPresent()
    }

    private fun attachLauncherBottomIfPresent() {
        if (launcherBottom != null || bottomAway || isFinishing || isDestroyed) return
        val dm = displayManager ?: return
        val secondary = BottomDisplayHelper.secondDisplay(this, dm) ?: return
        try {
            val p = LauncherBottomPresentation(this, secondary, bottomHost)
            p.show()
            launcherBottom = p
            Log.i(TAG, "Launcher bottom companion attached to display ${secondary.displayId} \"${secondary.name}\"")
            pushBottomSnapshot()
        } catch (e: RuntimeException) {
            Log.w(TAG, "Launcher bottom companion failed: ${e.message}")
            launcherBottom = null
        }
    }

    private val bottomHost = object : LauncherBottomPresentation.Host {
        override fun onBottomPlay(tid: String) { Library.find(tid)?.takeIf { it.isBuilt }?.let { GameStart.play(this@MainActivity, it) } }
        override fun onBottomBuild(tid: String) { Library.find(tid)?.let { GameStart.build(this@MainActivity, it) } }

        override fun onBottomCancelBuild() {
            if (BuildJob.current?.failed == true) {
                BuildJob.dismiss()
                home.fill()
            } else GameStart.stop(this@MainActivity)
        }

        override fun onBottomDetails(tid: String) = Seams.game.open(this@MainActivity, tid)
        override fun onBottomTextures(tid: String) = showTextures(tid)

        override fun onBottomScaleChanged(tid: String, scale: Int) {
            settings.set(SettingsTable["scale"], tid, false, scale.coerceIn(1, 4))
            pushBottomSnapshot()
        }

        override fun onBottomSwapToggled(tid: String) {
            settings.set(SettingsTable["swap"], tid, false, !settings.on("swap", tid))
            pushBottomSnapshot()
        }

        override fun onBottomSaveSync() = showSaveSync()
        override fun onBottomScreensOff() = BottomDisplayHelper.ScreensOffOverlay.show(this@MainActivity)
        override fun onBottomRescan() = Home.rescan(this@MainActivity)
    }

    private fun pushBottomSnapshot() {
        val bottom = launcherBottom ?: return
        val game = home.game ?: return
        val sync = CalamansiNativeSaveSync.get(this)
        val build = BuildJob.current
        val driver = File(prefs.getString("custom_driver_path", "").orEmpty())
        bottom.update(
            LauncherBottomPresentation.Snapshot(
                tid = game.tid,
                name = game.name,
                productCode = game.productCode,
                statusLabel = if (game.hackOf.isNotEmpty()) "ROM hack of ${game.hackOf}" else if (game.profile) "Supported" else "Not supported yet",
                isBuilt = game.isBuilt,
                outdated = game.outdated,
                hasDump = game.hasDump,
                dumpFileName = if (game.hasDump) File(game.dumpPath).name else "",
                libSizeMb = game.libBytes / 1048576.0,
                generatedFiles = game.generatedFiles,
                vertexShaders = game.vertexShaders,
                buildSecs = game.buildSecs,
                resScale = settings.nativeScale(game.tid),
                swapScreens = settings.on("swap", game.tid),
                icon = SmdhIconExtractor.getCached(this, game.tid),
                activeBuildName = build?.name,
                activeBuildTid = build?.tid,
                activeBuildPct = build?.pct ?: 0,
                activeBuildMsg = build?.let { if (it.failed) "Could not be built" else it.status(SystemClock.elapsedRealtime()).substringAfterLast('\n') }.orEmpty(),
                activeBuildFailed = build?.failed ?: false,
                readyCount = Library.games.count { it.isBuilt },
                onSdCount = Library.games.count { it.hasDump },
                totalCount = Library.games.size,
                saveSyncText = sync.statusBadgeText(),
                saveSyncConnected = sync.hub != null,
                driverLabel = if (driver.isFile) driver.name.take(18) else "The device's own",
            ),
        )
    }
}
