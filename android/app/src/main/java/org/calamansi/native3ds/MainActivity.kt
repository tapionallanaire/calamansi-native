package org.calamansi.native3ds

import android.app.ActivityOptions
import android.app.AlertDialog
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.hardware.display.DisplayManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.PowerManager
import android.os.SystemClock
import android.provider.Settings
import android.text.TextUtils
import android.util.Log
import android.view.Display
import android.view.Gravity
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import org.calamansi.native3ds.saves.SaveSheet
import org.calamansi.native3ds.content.ContentBridge
import org.calamansi.native3ds.content.ContentSheet
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.content.ModManager
import org.calamansi.native3ds.content.RomHacks
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.sync.CalamansiNativeSaveSync
import org.calamansi.native3ds.movies.HdMovies
import org.calamansi.native3ds.movies.HdMoviesSheet
import org.calamansi.native3ds.textures.KnownTexturePacks
import org.calamansi.native3ds.textures.TexturePackManager
import org.calamansi.native3ds.textures.TexturePackSheet
import org.calamansi.native3ds.ui.Launcher
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.Locale
import java.util.concurrent.Executors

/**
 * Calamansi Native Launcher: Peanuts-caliber handheld-first UI for statically
 * recompiled Nintendo 3DS titles (3dsrecomp v9 + CRO + GARC/BCH vertex shader
 * extraction + Zakuro v0.2.33 Dual-Screen Vulkan 1.3 + AAudio WSOLA).
 */
class MainActivity : AppCompatActivity(), Launcher {

    companion object {
        private const val TAG = "CalamansiNative"

        private const val FILTER_ALL = 0
        private const val FILTER_BUILDING = 1
        private const val FILTER_READY = 2
        private const val FILTER_ON_SD = 3
        private const val FILTER_POKEMON = 4
        private const val FILTER_CATALOG = 5
    }

    private data class TitleItem(
        val tid: String,
        val name: String,
        val productCode: String,
        val statusLabel: String,
        val baseline: Int,
        val maxEpoch: Int,
        val holds: List<String>,
        val envOverrides: List<Pair<String, String>>,
        val dumpPath: String,
        val isBuilt: Boolean,
        /** why a game that was built has to be built again before it starts, "" when it doesn't */
        val outdated: String,
        val libSizeMb: Double,
        val generatedFiles: Int,
        val vertexShaders: Int,
        val buildSecs: Double,
        val lastPlayedMs: Long,
        val notes: String,
    ) {
        val hasDump: Boolean get() = dumpPath.isNotBlank() && File(dumpPath).isFile
        val isPokemon: Boolean get() = name.contains("Pok", ignoreCase = true)
    }

    private val iconExecutor = Executors.newFixedThreadPool(2)

    private lateinit var bgView: CalamansiBackgroundView
    private lateinit var driverChip: TextView
    private lateinit var saveSyncChip: TextView
    private lateinit var screensOffChip: TextView
    private lateinit var deviceChip: TextView
    private lateinit var storageBanner: LinearLayout
    private lateinit var filterRow: LinearLayout
    private lateinit var tileGrid: TileGrid
    private lateinit var emptyNote: TextView

    // Peanuts-style bottom companion screen on secondary display (AYN Thor Screen-2)
    private var displayManager: DisplayManager? = null
    private var displayListener: DisplayManager.DisplayListener? = null
    private var launcherBottom: LauncherBottomPresentation? = null
    private var bottomAway = false

    // Live views inside the active-build SPAN banner (updated in-place without rebuilding grid)
    private var liveBuildBar: ProgressBar? = null
    private var liveBuildMsg: TextView? = null
    private var liveBuildPct: TextView? = null
    private var liveTileBadge: TextView? = null

    private var activeFilter = FILTER_ALL
    private var searchQuery = ""
    private val activeBuild: BuildJob.State? get() = BuildJob.current
    private val buildListener = object : BuildJob.Listener {
        override fun onBuildProgress(state: BuildJob.State) = showBuildProgress(state)

        override fun onBuildEnded(succeeded: Boolean) {
            BottomDisplayHelper.ScreensOffOverlay.hide()
            if (succeeded) refreshLibrary() else renderFiltersAndGrid()
        }

        override fun onQueueChanged() = renderFiltersAndGrid()
    }

    // Keeps the elapsed time going between two progress reports
    private val buildClock = object : Runnable {
        override fun run() {
            activeBuild?.takeIf { !it.failed }?.let { showBuildProgress(it) }
            bgView.postDelayed(this, 1000L)
        }
    }
    private var allItems: List<TitleItem> = emptyList()
    private var focusedTid: String? = null

    private val prefs get() = appPrefs(this)
    private val settings get() = SettingsStore.of(this)
    private val buildQueue get() = BuildQueue.get(this)

    private val openFrontendFolder = registerForActivityResult(ActivityResultContracts.OpenDocumentTree()) { tree ->
        if (tree != null) exportFrontendFiles(tree)
    }

    private val consoleSheets = ConsoleSheets(
        this,
        dumps = { allItems.filter { it.hasDump }.map { it.dumpPath } },
        onImported = { refreshLibrary() },
    )
    private val gameSheets = GameSheets(this)

    private var pickingForTitleId: String? = null
    private var pickingTextureForTitleId: String? = null
    private var pickingTextureMerge: Boolean = false
    private val openDocLauncher = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
        val tid = pickingForTitleId ?: return@registerForActivityResult
        if (uri != null) {
            val resolved = resolveUriToPath(uri)
            if (resolved != null) {
                prefs.edit().putString("dump_$tid", resolved).apply()
                refreshLibrary()
            } else {
                Toast.makeText(this, "Could not resolve file path; enter path manually.", Toast.LENGTH_LONG).show()
            }
        }
    }

    private val saveSheet = SaveSheet(this)

    private var onContentPicked: ((Uri) -> Unit)? = null
    private val openContentLauncher = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
        if (uri != null) onContentPicked?.invoke(uri)
        onContentPicked = null
    }

    private val openTextureArchiveLauncher = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
        if (uri == null) return@registerForActivityResult
        val tid = pickingTextureForTitleId
        val merge = pickingTextureMerge
        val known = allItems.map { it.tid to it.name }
        TexturePackSheet.installUriWithProgress(
            activity = this,
            uri = uri,
            directPath = resolveUriToPath(uri),
            titleIdHex = tid,
            mergeIntoExisting = merge,
            knownTitles = known,
            onChanged = { refreshLibrary() },
        )
    }

    private var pickingMovieForTitleId: String? = null
    private val openMovieVideoLauncher = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
        val item = allItems.firstOrNull { it.tid == pickingMovieForTitleId }
        if (uri == null || item == null) return@registerForActivityResult
        if (!HdMovies.start(this, item.tid, item.dumpPath, uri) { if (!isDestroyed) refreshLibrary() }) {
            Toast.makeText(this, "Another HD movie import is running.", Toast.LENGTH_LONG).show()
        }
        openHdMoviesSheet(item)
    }

    private fun openHdMoviesSheet(item: TitleItem) {
        HdMoviesSheet.show(this, item.tid, item.name, item.hasDump) {
            pickingMovieForTitleId = item.tid
            openMovieVideoLauncher.launch(arrayOf("video/*", "application/octet-stream"))
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        val root = FrameLayout(this).apply {
            setBackgroundColor(CalamansiTheme.BG)
        }

        // Layer 1: Drifting Calamansi grove background (tappable to pop!)
        bgView = CalamansiBackgroundView(this).apply {
            onPop = { CalamansiTheme.tick(this) }
        }
        root.addView(
            bgView,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            ),
        )

        // Layer 2: Main launcher chrome + TileGrid
        val content = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            val px = CalamansiTheme.dp(this@MainActivity, 18)
            val py = CalamansiTheme.dp(this@MainActivity, 12)
            setPadding(px, py, px, py)
        }

        content.addView(buildHeaderBar())
        storageBanner = buildStorageBanner()
        content.addView(storageBanner)

        // Filter & Find strip
        val filterScroll = HorizontalScrollView(this).apply {
            isHorizontalScrollBarEnabled = false
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = CalamansiTheme.dp(this@MainActivity, 10) }
        }
        filterRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        filterScroll.addView(filterRow)
        content.addView(filterScroll)

        // Scrollable cover grid
        val scroll = ScrollView(this).apply {
            isVerticalScrollBarEnabled = true
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                0,
                1f,
            )
            setOnTouchListener { _, ev ->
                if (ev.action == MotionEvent.ACTION_DOWN) {
                    bgView.popAt(ev.rawX, ev.rawY)
                }
                false
            }
        }
        val gridWrap = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, CalamansiTheme.dp(this@MainActivity, 2), 0, CalamansiTheme.dp(this@MainActivity, 24))
        }
        tileGrid = TileGrid(this, minTileDp = 152, gapDp = 12)
        gridWrap.addView(
            tileGrid,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ),
        )
        emptyNote = TextView(this).apply {
            setTextColor(CalamansiTheme.TEXT_SECONDARY)
            textSize = 14f
            gravity = Gravity.CENTER
            setPadding(0, CalamansiTheme.dp(this@MainActivity, 32), 0, CalamansiTheme.dp(this@MainActivity, 32))
            visibility = View.GONE
        }
        gridWrap.addView(emptyNote)
        scroll.addView(gridWrap)
        content.addView(scroll)

        root.addView(
            content,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            ),
        )

        setContentView(root)
        setupLauncherBottomDisplay()
        iconExecutor.execute {
            runCatching { GameFiles(filesDir, cacheDir).recover() }.onFailure { Log.e(TAG, "Finishing a move of textures", it) }
        }
        refreshLibrary()
        warnWithoutVulkan13()
        AppUpdater.checkAtStart(this)
        // a new start, not Android bringing the launcher back after its process was gone: that must not start a game again
        if (savedInstanceState == null && intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY == 0) handleIntent(intent)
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
        bgView.setRunning(true)
        BuildJob.listener = buildListener
        bgView.post(buildClock)
        CalamansiNativeSaveSync.home(this)
        WirelessRoom.takeBack(this)
        refreshLibrary()
        ExitReports.check(this, ::offerSystemDriver)
    }

    override fun onPause() {
        bgView.setRunning(false)
        bgView.removeCallbacks(buildClock)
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
        super.onDestroy()
    }

    private val keyPresses = KeyPresses()

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus) keyPresses.clear()
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        // a button still held from the game or a dialog does nothing here until it is pressed again
        if (!keyPresses.accepts(event.action, event.keyCode, event.repeatCount)) return true
        if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0) {
            when (event.keyCode) {
                KeyEvent.KEYCODE_BUTTON_L1 -> {
                    cycleFilter(-1)
                    return true
                }
                KeyEvent.KEYCODE_BUTTON_R1 -> {
                    cycleFilter(1)
                    return true
                }
                KeyEvent.KEYCODE_BUTTON_Y -> { // Handheld X / Menu -> open focused game's detail sheet
                    val tid = focusedTid
                    val item = allItems.firstOrNull { it.tid == tid }
                    if (item != null) {
                        showGameSheet(item)
                        return true
                    }
                }
            }
        }
        return super.dispatchKeyEvent(event)
    }

    private fun cycleFilter(delta: Int) {
        val filters = availableFilters()
        val idx = filters.indexOf(activeFilter).coerceAtLeast(0)
        activeFilter = filters[(idx + delta + filters.size) % filters.size]
        CalamansiTheme.tick(filterRow)
        renderFiltersAndGrid()
    }

    private fun availableFilters(): List<Int> {
        val list = mutableListOf(FILTER_ALL)
        if (activeBuild != null) list.add(FILTER_BUILDING)
        list.add(FILTER_READY)
        list.add(FILTER_ON_SD)
        list.add(FILTER_POKEMON)
        list.add(FILTER_CATALOG)
        return list
    }

    private fun buildHeaderBar(): LinearLayout {
        val bar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = CalamansiTheme.dp(this@MainActivity, 10) }
        }

        // Official Calamansi citrus icon
        val emblem = ImageView(this).apply {
            setImageResource(R.drawable.ic_calamansi)
            scaleType = ImageView.ScaleType.FIT_CENTER
            val sz = CalamansiTheme.dp(this@MainActivity, 44)
            layoutParams = LinearLayout.LayoutParams(sz, sz).apply {
                rightMargin = CalamansiTheme.dp(this@MainActivity, 10)
            }
        }
        bar.addView(emblem)

        val titleCol = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        titleCol.addView(TextView(this).apply {
            text = "Calamansi Native"
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
            textSize = 20f
            typeface = Typeface.DEFAULT_BOLD
        })
        titleCol.addView(TextView(this).apply {
            text = "3DS AOT Recompilation • Dual-Screen Vulkan 1.3 • L1/R1 Filters • Y Details"
            setTextColor(CalamansiTheme.TEXT_SECONDARY)
            textSize = 11.5f
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
        })
        bar.addView(titleCol)

        deviceChip = CalamansiTheme.badge(
            this,
            "LLVM 18.1.8",
            CalamansiTheme.EMERALD_SOFT,
            CalamansiTheme.LIME_BRIGHT,
            CalamansiTheme.STROKE,
        ).apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { rightMargin = CalamansiTheme.dp(this@MainActivity, 8) }
        }
        bar.addView(deviceChip)

        driverChip = CalamansiTheme.pillButton(
            this,
            "Vulkan Driver",
            CalamansiTheme.SURFACE_ELEVATED,
            CalamansiTheme.SKY,
            CalamansiTheme.STROKE,
            12,
        ) {
            showDriverDialog()
        }.apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { rightMargin = CalamansiTheme.dp(this@MainActivity, 8) }
        }
        bar.addView(driverChip)

        saveSyncChip = CalamansiTheme.pillButton(
            this,
            "Save Sync: Off",
            CalamansiTheme.SURFACE_ELEVATED,
            CalamansiTheme.LIME_BRIGHT,
            CalamansiTheme.STROKE,
            12,
        ) {
            showSaveSync()
        }.apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { rightMargin = CalamansiTheme.dp(this@MainActivity, 8) }
        }
        bar.addView(saveSyncChip)

        screensOffChip = CalamansiTheme.pillButton(
            this,
            "Screens Off",
            CalamansiTheme.SURFACE_ELEVATED,
            CalamansiTheme.CITRUS_GOLD,
            CalamansiTheme.STROKE,
            12,
        ) {
            BottomDisplayHelper.ScreensOffOverlay.show(this)
        }.apply {
            visibility = View.GONE
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { rightMargin = CalamansiTheme.dp(this@MainActivity, 8) }
        }
        bar.addView(screensOffChip)

        bar.addView(
            CalamansiTheme.pillButton(
                this,
                "Rescan",
                CalamansiTheme.SURFACE_ELEVATED,
                CalamansiTheme.TEXT_PRIMARY,
                CalamansiTheme.STROKE,
                12,
            ) {
                refreshLibrary()
                Toast.makeText(this, "Library rescanned (${allItems.count { it.hasDump }} dumps on SD)", Toast.LENGTH_SHORT).show()
            },
        )
        return bar
    }

    private fun buildStorageBanner(): LinearLayout {
        return LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = CalamansiTheme.roundRect(
                this@MainActivity,
                CalamansiTheme.CORAL_SOFT,
                CalamansiTheme.CORAL,
                12,
                1,
            )
            setPadding(
                CalamansiTheme.dp(this@MainActivity, 14),
                CalamansiTheme.dp(this@MainActivity, 9),
                CalamansiTheme.dp(this@MainActivity, 14),
                CalamansiTheme.dp(this@MainActivity, 9),
            )
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = CalamansiTheme.dp(this@MainActivity, 10) }

            addView(TextView(this@MainActivity).apply {
                text = "Grant All Files Access so Calamansi Native can scan your 3DS dumps and icons directly."
                setTextColor(CalamansiTheme.TEXT_PRIMARY)
                textSize = 12f
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
            })
            addView(
                CalamansiTheme.pillButton(
                    this@MainActivity,
                    "Grant Access",
                    CalamansiTheme.CORAL,
                    CalamansiTheme.ON_CORAL,
                    null,
                    10,
                ) {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        startActivity(
                            Intent(
                                Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
                                Uri.parse("package:$packageName"),
                            ),
                        )
                    }
                },
            )
        }
    }

    /**
     * Preserved 100% automation Intent API:
     *   --es action build --es title_id 000400000011C400 [--es dump_path /storage/.../game.3ds]
     *   --es action play  --es title_id 000400000011C400 [--ei res_scale 2] [--ez no_prompt true]
     *   --es action exit
     * no_prompt: closes another running game without asking.
     */
    private fun handleAutomationIntent(intent: Intent?) {
        val action = intent?.getStringExtra("action") ?: return
        if (action.equals("save_sync", ignoreCase = true)) {
            showSaveSync()
            return
        }
        if (action.equals("exit", ignoreCase = true)) {
            if (GameSession.open(this) != null) startActivity(Intent(this, GameActivity::class.java).putExtra("exit", true))
            return
        }
        val tid = intent.getStringExtra("title_id")?.let(GameKey::normalize) ?: return
        if (!GameKey.isKey(tid) || GameKey.programId(tid) !in knownTids) {
            Log.e(TAG, "AUTOMATION action=$action status=ERROR msg=title_id is not a supported game's")
            return
        }
        val explicitDump = intent.getStringExtra("dump_path")
        if (!explicitDump.isNullOrBlank() && File(explicitDump).isFile) {
            prefs.edit().putString("dump_$tid", explicitDump).apply()
        }
        when (action.lowercase()) {
            "textures" -> {
                val item = allItems.firstOrNull { it.tid.equals(tid, ignoreCase = true) }
                openTexturePackSheet(tid, item?.name ?: tid)
            }
            "import_textures" -> {
                val archivePath = intent.getStringExtra("archive_path") ?: intent.getStringExtra("zip_path")
                if (!archivePath.isNullOrBlank() && File(archivePath).isFile) {
                    TexturePackSheet.installLocalFileWithProgress(this, tid, File(archivePath)) { refreshLibrary() }
                }
            }
            "build" -> {
                val dump = explicitDump ?: findDumpForTitle(tid)
                if (dump.isNullOrBlank()) {
                    Log.e(TAG, "BUILD_RESULT tid=$tid status=ERROR msg=No dump found")
                    return
                }
                val name = allItems.firstOrNull { it.tid.equals(tid, ignoreCase = true) }?.name ?: tid
                // the game that asked for its own build is still writing its caches there
                if (GameSession.open(this) == null) afterGameClosed { startBuildForTitle(tid, name, dump) }
                else startBuildForTitle(tid, name, dump)
            }
            "play" -> {
                val buildDir = buildDirFor(tid)
                val item = allItems.firstOrNull { it.tid.equals(tid, ignoreCase = true) }
                // only what is asked for: the rest is what the player set, which the game reads itself
                val scale = intent.getIntExtra("res_scale", 0).takeIf { intent.hasExtra("res_scale") }?.coerceIn(1, 4)
                val swap = intent.getBooleanExtra("swap_screens", false).takeIf { intent.hasExtra("swap_screens") }
                val name = intent.getStringExtra("title_name") ?: item?.name ?: tid
                launchTitle(tid, name, buildDir, noPrompt = intent.getBooleanExtra("no_prompt", false), scale, swap)
            }
        }
    }

    private fun handleIntent(intent: Intent) {
        if (intent.action != Intent.ACTION_VIEW) return handleAutomationIntent(intent)
        // reads the document, which its app may take a while to hand over
        iconExecutor.execute {
            val tid = runCatching { LaunchLink.titleId(this, intent) }
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                val item = allItems.firstOrNull { it.tid == tid.getOrNull() }
                when {
                    tid.isFailure -> Toast.makeText(this, tid.exceptionOrNull()?.message, Toast.LENGTH_LONG).show()
                    item == null -> Toast.makeText(this, "Calamansi Native doesn't have the game ${tid.getOrNull()}.", Toast.LENGTH_LONG).show()
                    item.isBuilt -> playItem(item)
                    else -> showGameSheet(item)
                }
            }
        }
    }

    private fun playItem(item: TitleItem) = launchTitle(item.tid, item.name, buildDirFor(item.tid))

    /** A game that crashed or hung while it started: its page, and the system driver when a custom one was in use. */
    private fun offerSystemDriver(failed: ExitReports.FailedStart) {
        allItems.firstOrNull { it.tid == failed.note.titleId }?.let { showGameSheet(it) }
        val dialog = AlertDialog.Builder(this)
            .setTitle("${failed.note.name} stopped while it was starting")
            .setNegativeButton("Close", null)
        val report = failed.report?.let { "A report is in $it. " }.orEmpty()
        if (failed.note.customDriver && activeDriverPath().isNotBlank()) {
            dialog.setMessage("${report}It used the GPU driver ${File(activeDriverPath()).name}. The system's own driver may work.")
                .setPositiveButton("Use the system driver") { _, _ ->
                    prefs.edit().putString("custom_driver_path", "").apply()
                    refreshLibrary()
                }
        } else {
            dialog.setMessage("${report}Another GPU driver or a rebuild of the game may help.")
                .setPositiveButton("GPU drivers") { _, _ -> showDriverDialog() }
        }
        dialog.show()
    }

    /** The renderer needs Vulkan 1.3; without it every game would stop at its start with less to go on. */
    private fun warnWithoutVulkan13() {
        if (packageManager.hasSystemFeature(PackageManager.FEATURE_VULKAN_HARDWARE_VERSION, 0x403000) || activeDriverPath().isNotBlank()) return
        AlertDialog.Builder(this)
            .setTitle("This device's GPU driver is too old")
            .setMessage("Games need Vulkan 1.3, which the system's driver doesn't have. On an Adreno GPU a Turnip driver can add it.")
            .setPositiveButton("GPU drivers") { _, _ -> showDriverDialog() }
            .setNegativeButton("Close", null)
            .show()
    }

    // ---- build queue (BuildQueue) ----

    private fun queueable() = allItems.filter { it.hasDump && !it.isBuilt }.map { BuildQueue.Item(it.tid, it.name, it.dumpPath) }

    private fun runQueue() {
        buildQueue.run()
        BuildJob.startNextQueued(this)
        renderFiltersAndGrid()
    }

    private fun askQueue(waiting: List<BuildQueue.Item>, found: List<BuildQueue.Item>) {
        val all = (waiting + found).distinctBy { it.titleId }
        AlertDialog.Builder(this)
            .setTitle("Build ${all.size} games, one after another?")
            .setMessage(
                all.joinToString("\n") { it.name } + "\n\nThis can take hours. Keep the device charging and the app open. " +
                    "It waits while the device is hot, the battery is low or you play, and goes on where it stopped if it is closed.",
            )
            .setPositiveButton("Start") { _, _ ->
                buildQueue.add(all)
                runQueue()
            }
            .setNegativeButton("Cancel", null)
            .apply {
                if (waiting.isNotEmpty()) setNeutralButton("Clear queue") { _, _ ->
                    waiting.forEach { buildQueue.remove(it.titleId) }
                    renderFiltersAndGrid()
                }
            }
            .show()
    }

    // ---- storage, logs, updates, launch files ----

    private fun showToolsMenu() {
        val atStart = prefs.getBoolean(AppUpdater.AT_START, true)
        val rows = listOf<Pair<String, () -> Unit>>(
            "Console settings…" to consoleSheets::showConsole,
            "Local wireless…" to ::showWirelessDialog,
            "Storage: sizes, delete, memory card" to ::showStorage,
            "Launch files for a frontend…" to { openFrontendFolder.launch(null) },
            "Save log" to { LogExport.saveInBackground(this, null) },
            "Check for an update" to { AppUpdater.check(this) },
            "Credits and licences" to ::showCredits,
            "Look for updates at start: ${if (atStart) "on" else "off"}" to { prefs.edit().putBoolean(AppUpdater.AT_START, !atStart).apply() },
        )
        AlertDialog.Builder(this).setTitle("Tools")
            .setItems(rows.map { it.first }.toTypedArray()) { _, which -> rows[which].second() }
            .setNegativeButton("Close", null)
            .show()
    }

    override fun showStorage() =
        StorageSheet(this, allItems.associate { it.tid to it.name }, { activeBuild?.failed == false }, ::refreshLibrary).show()

    override fun showCredits() {
        val licences = runCatching { assets.open("licenses/THIRD_PARTY_LICENSES.txt").bufferedReader().use { it.readText() } }
            .getOrDefault("This build has no licence texts.")
        AlertDialog.Builder(this).setTitle("Credits and licences")
            .setMessage("One-screen layout for Pokemon: ${NativeBridge.nativeOneScreenCredit()}\n\n$licences")
            .setPositiveButton("Close", null)
            .show()
    }

    private fun exportFrontendFiles(tree: Uri) {
        val built = allItems.filter { it.isBuilt }.associate { it.tid to it.name }
        if (built.isEmpty()) {
            Toast.makeText(this, "Build a game first.", Toast.LENGTH_LONG).show()
            return
        }
        iconExecutor.execute {
            val said = runCatching {
                FrontendFiles.export(applicationContext, tree, built)
                "${built.size} launch files written. README.txt there says how to use them."
            }.getOrElse {
                Log.w(TAG, "Writing launch files", it)
                "The launch files were not written: ${it.message}"
            }
            runOnUiThread { Toast.makeText(this, said, Toast.LENGTH_LONG).show() }
        }
    }

    private fun askRemoveBuild(item: TitleItem) {
        AlertDialog.Builder(this)
            .setTitle("Remove the build of ${item.name}?")
            .setMessage("Its saves, textures and your dump stay. To play it again, build it from your dump.")
            .setPositiveButton("Remove") { _, _ ->
                if (activeBuild?.failed == false || GameSession.playing(this)) {
                    Toast.makeText(this, "Close the game and let the build finish first.", Toast.LENGTH_LONG).show()
                    return@setPositiveButton
                }
                iconExecutor.execute {
                    val error = runCatching { GameFiles(filesDir, cacheDir).removeBuild(item.tid) }.exceptionOrNull()
                    runOnUiThread {
                        Toast.makeText(this, error?.message ?: "Removed the build of ${item.name}.", Toast.LENGTH_LONG).show()
                        refreshLibrary()
                    }
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun findDumpForTitle(tid: String): String? {
        allItems.firstOrNull { it.tid.equals(tid, ignoreCase = true) && it.hasDump }?.let {
            return it.dumpPath
        }
        val arr = try {
            JSONArray(NativeBridge.nativeGetSupportedTitlesJson())
        } catch (_: Exception) {
            return null
        }
        for (i in 0 until arr.length()) {
            val obj = arr.getJSONObject(i)
            if (obj.getString("title_id_hex").equals(tid, ignoreCase = true)) {
                return autoDiscoverDump(tid, obj)
            }
        }
        return prefs.getString("dump_$tid", null)
    }

    private fun hasStorageAccess(): Boolean =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) Environment.isExternalStorageManager() else true

    private fun buildDirFor(titleIdHex: String): File = File(File(filesDir, "builds"), titleIdHex)
    private fun saveRootDir(tid: String): File = GameKey.dataDir(this, tid)
    private fun activeDriverPath(): String = prefs.getString("custom_driver_path", "") ?: ""

    /** Title IDs of every supported profile, to tell "another supported game" from a region variant. */
    private val knownTids: Set<String> by lazy {
        val arr = try { JSONArray(NativeBridge.nativeGetSupportedTitlesJson()) } catch (_: Exception) { JSONArray() }
        (0 until arr.length()).map { arr.getJSONObject(it).getString("title_id_hex").uppercase(Locale.ROOT) }.toSet()
    }
    private val dumpTidCache = HashMap<String, String?>()

    /** True when [path]'s header names a different supported game (e.g. Omega Ruby matched by "pokemon y"). */
    private fun isOtherKnownGame(path: String, titleIdHex: String): Boolean {
        val tid = dumpTidCache.getOrPut(path) { DumpHeader.titleId(File(path)) } ?: return false
        return !tid.equals(titleIdHex, ignoreCase = true) && tid in knownTids
    }

    private fun autoDiscoverDump(titleIdHex: String, profile: JSONObject): String? {
        val saved = prefs.getString("dump_$titleIdHex", null)
        if (!saved.isNullOrBlank() && File(saved).isFile) {
            if (!isOtherKnownGame(saved, titleIdHex)) return saved
            prefs.edit().remove("dump_$titleIdHex").apply()
        }
        val tokens = mutableListOf<String>()
        val tokArr = profile.optJSONArray("search_tokens")
        if (tokArr != null) {
            for (i in 0 until tokArr.length()) {
                tokens.add(tokArr.getString(i).lowercase(Locale.ROOT))
            }
        }
        if (tokens.isEmpty()) return null

        val roots = mutableListOf<File>()
        File("/storage").listFiles()?.forEach { vol ->
            if (vol.isDirectory && vol.name != "self" && vol.name != "emulated") {
                roots.add(File(vol, "Roms/n3ds"))
                roots.add(File(vol, "Roms/3ds"))
                roots.add(File(vol, "ROMs/3DS"))
            }
        }
        roots.add(File("/sdcard/Roms/n3ds"))
        roots.add(File("/sdcard/Roms/3ds"))
        for (dir in roots) {
            val files = dir.listFiles() ?: continue
            for (f in files) {
                val n = f.name.lowercase(Locale.ROOT)
                if (f.isFile && (n.endsWith(".cci") || n.endsWith(".3ds") || n.endsWith(".cxi") || n.endsWith(".cia") && DumpHeader.cia(f)?.isGame == true)) {
                    if (tokens.all { n.contains(it) } && !isOtherKnownGame(f.absolutePath, titleIdHex)) {
                        prefs.edit().putString("dump_$titleIdHex", f.absolutePath).apply()
                        return f.absolutePath
                    }
                }
            }
        }
        return null
    }

    private fun refreshLibrary() {
        storageBanner.visibility = if (hasStorageAccess()) View.GONE else View.VISIBLE
        val drv = activeDriverPath()
        driverChip.text = if (drv.isNotBlank() && File(drv).isFile) {
            "GPU: ${File(drv).name.take(18)}"
        } else {
            "GPU: System Vk 1.3"
        }
        try {
            val j = JSONObject(NativeBridge.nativeJudgeDeviceJson())
            deviceChip.text = "${j.optString("tier", "fine").uppercase()} • ${j.optInt("jobs", 4)} Jobs"
        } catch (_: Exception) {
            deviceChip.text = "LLVM 18.1.8"
        }
        refreshSaveSyncChip()

        val items = mutableListOf<TitleItem>()
        val arr = try {
            JSONArray(NativeBridge.nativeGetSupportedTitlesJson())
        } catch (_: Exception) {
            JSONArray()
        }
        for (i in 0 until arr.length()) {
            val obj = arr.getJSONObject(i)
            val tid = obj.getString("title_id_hex").uppercase(Locale.ROOT)
            val buildDir = buildDirFor(tid)
            val manifestStr = NativeBridge.nativeGetBuildManifestJson(buildDir.absolutePath)
            val manifest = if (manifestStr.isNotBlank()) try { JSONObject(manifestStr) } catch (_: Exception) { null } else null
            val libPath = manifest?.optString("library_path", "") ?: ""
            val libFile = if (libPath.isNotBlank()) File(libPath) else null
            val isBuilt = manifest != null && libFile != null && libFile.isFile
            val dump = autoDiscoverDump(tid, obj)
                ?: manifest?.optString("dump_path", "")?.takeIf { it.isNotBlank() }
                ?: ""

            val holdsList = mutableListOf<String>()
            val holdsArr = obj.optJSONArray("holds")
            if (holdsArr != null) {
                for (h in 0 until holdsArr.length()) {
                    val v = holdsArr.optString(h, "")
                    if (v.isNotBlank()) holdsList.add(v)
                }
            }
            val envList = mutableListOf<Pair<String, String>>()
            val envArr = obj.optJSONArray("env_overrides")
            if (envArr != null) {
                for (e in 0 until envArr.length()) {
                    val pair = envArr.optJSONArray(e)
                    if (pair != null && pair.length() >= 2) {
                        envList.add(pair.optString(0) to pair.optString(1))
                    }
                }
            }

            items.add(
                TitleItem(
                    tid = tid,
                    name = obj.getString("name"),
                    productCode = obj.optString("product_code", ""),
                    statusLabel = obj.optString("status", "Supported"),
                    baseline = obj.optInt("baseline", 0),
                    maxEpoch = obj.optInt("max_epoch", 0),
                    holds = holdsList,
                    envOverrides = envList,
                    dumpPath = dump,
                    isBuilt = isBuilt,
                    outdated = manifest?.optString("outdated", "") ?: "",
                    libSizeMb = if (isBuilt && libFile != null) libFile.length() / (1024.0 * 1024.0) else 0.0,
                    generatedFiles = manifest?.optInt("generated_files", 0) ?: 0,
                    vertexShaders = manifest?.optInt("vertex_shaders_extracted", 0) ?: 0,
                    buildSecs = manifest?.optDouble("build_secs", 0.0) ?: 0.0,
                    lastPlayedMs = prefs.getLong("last_played_$tid", 0L),
                    notes = obj.optString("notes", ""),
                ),
            )
        }

        // ROM hacks: the original's profile, with a build, saves and settings of their own
        for (key in RomHacks.installed(this)) {
            val base = items.firstOrNull { it.tid == GameKey.programId(key) } ?: continue
            val manifest = runCatching { JSONObject(NativeBridge.nativeGetBuildManifestJson(buildDirFor(key).absolutePath)) }.getOrNull()
            val lib = File(manifest?.optString("library_path").orEmpty())
            items += base.copy(
                tid = key,
                name = RomHacks.name(this, key),
                statusLabel = "ROM hack of ${base.name}",
                dumpPath = prefs.getString("dump_$key", null)?.takeIf { File(it).isFile } ?: base.dumpPath,
                isBuilt = lib.isFile,
                outdated = manifest?.optString("outdated", "") ?: "",
                libSizeMb = lib.length() / (1024.0 * 1024.0),
                generatedFiles = manifest?.optInt("generated_files", 0) ?: 0,
                vertexShaders = manifest?.optInt("vertex_shaders_extracted", 0) ?: 0,
                buildSecs = manifest?.optDouble("build_secs", 0.0) ?: 0.0,
                lastPlayedMs = prefs.getLong("last_played_$key", 0L),
            )
        }

        // Peanuts-style ordering: Building -> Ready (most recently played first) -> On SD A-Z -> Catalog A-Z
        val buildingTid = activeBuild?.tid
        allItems = items.sortedWith(
            compareBy<TitleItem>(
                {
                    when {
                        it.tid == buildingTid -> 0
                        it.isBuilt -> 1
                        it.hasDump -> 2
                        else -> 3
                    }
                },
                { if (it.isBuilt) -it.lastPlayedMs else 0L },
                { it.name.lowercase(Locale.ROOT) },
            ),
        )
        renderFiltersAndGrid()
    }

    private fun renderFiltersAndGrid() {
        val readyCount = allItems.count { it.isBuilt }
        val onSdCount = allItems.count { it.hasDump }
        val pokeCount = allItems.count { it.isPokemon }
        val catalogCount = allItems.count { !it.isBuilt && !it.hasDump }

        if (activeFilter == FILTER_BUILDING && activeBuild == null) {
            activeFilter = FILTER_ALL
        }

        filterRow.removeAllViews()
        fun addChip(id: Int, label: String) {
            val chip = CalamansiTheme.filterChip(this, label, activeFilter == id) {
                activeFilter = id
                renderFiltersAndGrid()
            }.apply {
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                ).apply { rightMargin = CalamansiTheme.dp(this@MainActivity, 8) }
            }
            filterRow.addView(chip)
        }

        addChip(FILTER_ALL, "All (${allItems.size})")
        if (activeBuild != null) addChip(FILTER_BUILDING, "Building (1)")
        addChip(FILTER_READY, "Ready ($readyCount)")
        addChip(FILTER_ON_SD, "On SD ($onSdCount)")
        addChip(FILTER_POKEMON, "Pokémon ($pokeCount)")
        if (catalogCount > 0) addChip(FILTER_CATALOG, "Catalog ($catalogCount)")

        val findLabel = if (searchQuery.isBlank()) "Find…" else "Find: \"$searchQuery\" ✕"
        val findChip = CalamansiTheme.filterChip(this, findLabel, searchQuery.isNotBlank()) {
            if (searchQuery.isNotBlank()) {
                searchQuery = ""
                renderFiltersAndGrid()
            } else {
                showSearchDialog()
            }
        }.apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { rightMargin = CalamansiTheme.dp(this@MainActivity, 8) }
        }
        filterRow.addView(findChip)

        val importZipChip = CalamansiTheme.filterChip(this, "Import .zip/.7z…", false) {
            pickingTextureForTitleId = null // Auto-detect 3DS Title ID from archive or let user choose
            pickingTextureMerge = false
            openTextureArchiveLauncher.launch(arrayOf("application/zip", "application/x-7z-compressed", "application/octet-stream", "*/*"))
        }
        filterRow.addView(importZipChip)

        fun addAction(label: String, action: () -> Unit) = filterRow.addView(
            CalamansiTheme.filterChip(this, label, false, action).apply {
                layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT)
                    .apply { leftMargin = CalamansiTheme.dp(this@MainActivity, 8) }
            },
        )
        val waiting = buildQueue.items()
        val found = queueable()
        if (buildQueue.running) addAction("Stop queue (${waiting.size})") {
            buildQueue.stop()
            Toast.makeText(this, "The queue stops after the game being built.", Toast.LENGTH_SHORT).show()
            renderFiltersAndGrid()
        } else if (waiting.isNotEmpty()) addAction("Resume queue (${waiting.size})") { askQueue(waiting, emptyList()) }
        else if (found.size > 1) addAction("Build all (${found.size})") { askQueue(emptyList(), found) }
        addAction("Tools…", ::showToolsMenu)

        val filtered = allItems.filter { item ->
            val matchFilter = when (activeFilter) {
                FILTER_BUILDING -> item.tid == activeBuild?.tid
                FILTER_READY -> item.isBuilt
                FILTER_ON_SD -> item.hasDump
                FILTER_POKEMON -> item.isPokemon
                FILTER_CATALOG -> !item.isBuilt && !item.hasDump
                else -> true
            }
            val matchSearch = searchQuery.isBlank() ||
                item.name.contains(searchQuery, ignoreCase = true) ||
                item.tid.contains(searchQuery, ignoreCase = true) ||
                item.productCode.contains(searchQuery, ignoreCase = true)
            matchFilter && matchSearch
        }

        tileGrid.removeAllViews()
        liveBuildBar = null
        liveBuildMsg = null
        liveBuildPct = null
        liveTileBadge = null

        activeBuild?.let { b ->
            tileGrid.addView(buildActiveBuildSpanCard(b))
        }

        if (filtered.isEmpty()) {
            emptyNote.visibility = View.VISIBLE
            emptyNote.text = if (searchQuery.isNotBlank()) {
                "No titles match \"$searchQuery\"."
            } else {
                "No titles in this filter yet. Tap any game on SD to build it on-device."
            }
        } else {
            emptyNote.visibility = View.GONE
            if (focusedTid == null || filtered.none { it.tid == focusedTid }) {
                focusedTid = filtered.first().tid
            }
            for (item in filtered) {
                tileGrid.addView(buildGameTile(item))
            }
        }
        screensOffChip.visibility = if (activeBuild != null && activeBuild?.failed == false) View.VISIBLE else View.GONE
        pushBottomSnapshot()
    }

    private fun buildActiveBuildSpanCard(b: BuildJob.State): View {
        val card = LinearLayout(this).apply {
            tag = TileGrid.SPAN
            orientation = LinearLayout.VERTICAL
            background = CalamansiTheme.roundRect(
                this@MainActivity,
                CalamansiTheme.SURFACE_ELEVATED,
                if (b.failed) CalamansiTheme.CORAL else CalamansiTheme.LIME,
                16,
                2,
            )
            val p = CalamansiTheme.dp(this@MainActivity, 14)
            setPadding(p, p, p, p)
        }

        val topRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        val titleBlock = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        titleBlock.addView(TextView(this).apply {
            text = if (b.failed) "Build Failed: ${b.name}" else "Building ${b.name}"
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
            textSize = 15.5f
            typeface = Typeface.DEFAULT_BOLD
        })
        val msgView = TextView(this).apply {
            text = b.status(SystemClock.elapsedRealtime())
            setTextColor(if (b.failed) CalamansiTheme.CORAL else CalamansiTheme.TEXT_SECONDARY)
            textSize = 12f
            maxLines = 3
        }
        liveBuildMsg = msgView
        titleBlock.addView(msgView)
        topRow.addView(titleBlock)

        val pctView = CalamansiTheme.badge(
            this,
            "${b.pct}%",
            CalamansiTheme.CITRUS_GOLD_SOFT,
            CalamansiTheme.CITRUS_GOLD,
            CalamansiTheme.CITRUS_GOLD,
        ).apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { rightMargin = CalamansiTheme.dp(this@MainActivity, 10) }
        }
        liveBuildPct = pctView
        topRow.addView(pctView)

        topRow.addView(
            CalamansiTheme.pillButton(
                this,
                if (b.failed) "Dismiss" else "Cancel",
                CalamansiTheme.CORAL_SOFT,
                CalamansiTheme.CORAL,
                CalamansiTheme.CORAL,
                10,
            ) {
                if (b.failed) {
                    BuildJob.dismiss()
                    renderFiltersAndGrid()
                } else {
                    buildQueue.stop()
                    NativeBridge.nativeCancelBuild()
                    Toast.makeText(this, "Cancelling active build...", Toast.LENGTH_SHORT).show()
                }
            },
        )
        card.addView(topRow)

        val bar = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            max = 100
            progress = b.pct
            progressDrawable = CalamansiTheme.makeHorizontalProgressDrawable(this@MainActivity)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                CalamansiTheme.dp(this@MainActivity, 8),
            ).apply { topMargin = CalamansiTheme.dp(this@MainActivity, 10) }
        }
        liveBuildBar = bar
        card.addView(bar)
        return card
    }

    private fun buildGameTile(item: TitleItem): View {
        val isBuilding = activeBuild?.tid == item.tid && activeBuild?.failed == false
        val stroke = when {
            isBuilding -> CalamansiTheme.CITRUS_GOLD
            item.isBuilt -> CalamansiTheme.EMERALD
            item.hasDump -> CalamansiTheme.STROKE
            else -> CalamansiTheme.STROKE_SOFT
        }

        val tile = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            isClickable = true
            isFocusable = true
            background = CalamansiTheme.focusableSurface(
                this@MainActivity,
                CalamansiTheme.SURFACE,
                stroke,
                CalamansiTheme.LIME,
                16,
            )
            clipToOutline = true
            setPadding(
                CalamansiTheme.dp(this@MainActivity, 10),
                CalamansiTheme.dp(this@MainActivity, 10),
                CalamansiTheme.dp(this@MainActivity, 10),
                CalamansiTheme.dp(this@MainActivity, 10),
            )
        }

        // Top artwork square with real 3DS SMDH icon + floating status badge
        val artFrame = FrameLayout(this).apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                0,
                1f,
            )
            background = CalamansiTheme.roundRect(
                this@MainActivity,
                CalamansiTheme.SURFACE_ELEVATED,
                CalamansiTheme.STROKE_SOFT,
                12,
                1,
            )
        }

        val monogram = TextView(this).apply {
            text = item.name.split(" ").filter { it.isNotBlank() }.take(2)
                .joinToString("") { it.first().uppercase() }
            textSize = 26f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(if (item.hasDump) CalamansiTheme.LIME_BRIGHT else CalamansiTheme.TEXT_MUTED)
            gravity = Gravity.CENTER
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
        }
        artFrame.addView(monogram)

        val iconView = ImageView(this).apply {
            scaleType = ImageView.ScaleType.FIT_CENTER
            val pad = CalamansiTheme.dp(this@MainActivity, 8)
            setPadding(pad, pad, pad, pad)
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
        }
        artFrame.addView(iconView)

        // Load cached SMDH icon immediately, or extract asynchronously from the 3DS ROM
        val cachedBmp = SmdhIconExtractor.getCached(this, item.tid)
        if (cachedBmp != null) {
            iconView.setImageBitmap(cachedBmp)
            monogram.visibility = View.GONE
        } else if (item.hasDump) {
            iconExecutor.execute {
                val bmp = SmdhIconExtractor.extractOrLoad(this, item.tid, item.dumpPath)
                if (bmp != null) {
                    runOnUiThread {
                        iconView.alpha = 0f
                        iconView.setImageBitmap(bmp)
                        monogram.visibility = View.GONE
                        iconView.animate().alpha(1f).setDuration(180L).start()
                        if (focusedTid == item.tid) pushBottomSnapshot()
                    }
                }
            }
        }

        // Top-right floating status chip
        val (badgeLabel, badgeBg, badgeFg) = when {
            isBuilding -> Triple("${activeBuild?.pct ?: 0}%", CalamansiTheme.CITRUS_GOLD, CalamansiTheme.ON_GOLD)
            item.isBuilt -> Triple("READY", CalamansiTheme.EMERALD, CalamansiTheme.ON_EMERALD)
            item.outdated.isNotBlank() -> Triple("REBUILD", CalamansiTheme.CORAL_SOFT, CalamansiTheme.CORAL)
            item.hasDump -> Triple("ON SD", CalamansiTheme.CITRUS_GOLD_SOFT, CalamansiTheme.CITRUS_GOLD)
            else -> Triple("NO DUMP", CalamansiTheme.SURFACE_PRESSED, CalamansiTheme.TEXT_MUTED)
        }
        val statusBadge = CalamansiTheme.badge(this, badgeLabel, badgeBg, badgeFg).apply {
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.END,
            ).apply {
                val m = CalamansiTheme.dp(this@MainActivity, 6)
                setMargins(m, m, m, m)
            }
        }
        if (isBuilding) liveTileBadge = statusBadge
        artFrame.addView(statusBadge)

        // Bottom-right quick settings gear badge on Ready tiles (tap to open GameSheet)
        if (item.isBuilt) {
            val gearBtn = TextView(this).apply {
                text = "⚙"
                textSize = 13f
                setTextColor(CalamansiTheme.TEXT_PRIMARY)
                gravity = Gravity.CENTER
                background = CalamansiTheme.roundRect(this@MainActivity, CalamansiTheme.OVERLAY, CalamansiTheme.STROKE, 99, 1)
                val sz = CalamansiTheme.dp(this@MainActivity, 28)
                layoutParams = FrameLayout.LayoutParams(sz, sz, Gravity.BOTTOM or Gravity.END).apply {
                    val m = CalamansiTheme.dp(this@MainActivity, 6)
                    setMargins(m, m, m, m)
                }
                setOnClickListener {
                    CalamansiTheme.tick(it)
                    showGameSheet(item)
                }
            }
            artFrame.addView(gearBtn)
        }

        tile.addView(artFrame)

        // Game title (2 lines crisp)
        tile.addView(TextView(this).apply {
            text = item.name
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
            textSize = 13f
            typeface = Typeface.DEFAULT_BOLD
            maxLines = 2
            ellipsize = TextUtils.TruncateAt.END
            setPadding(0, CalamansiTheme.dp(this@MainActivity, 8), 0, CalamansiTheme.dp(this@MainActivity, 2))
        })

        // Compact metadata subtitle
        val scale = settings.nativeScale(item.tid)
        val hasActiveTex = TexturePackManager.activeDir(this, item.tid).isDirectory
        val hdTag = if (hasActiveTex) " • HD" else ""
        val sub = when {
            item.isBuilt -> String.format(Locale.US, "%dx Vk • %.0f MiB • %d VS%s", scale, item.libSizeMb, item.vertexShaders, hdTag)
            item.outdated.isNotBlank() -> "Tap to see why it needs a rebuild"
            item.hasDump -> "${item.productCode} • Tap to Build$hdTag"
            else -> "${item.productCode} • Pick Dump$hdTag"
        }
        tile.addView(TextView(this).apply {
            text = sub
            setTextColor(if (item.isBuilt) CalamansiTheme.LIME_BRIGHT else CalamansiTheme.TEXT_SECONDARY)
            textSize = 11f
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
        })

        CalamansiTheme.attachFocusMotion(tile, 1.035f)
        val prevFocus = tile.onFocusChangeListener
        tile.setOnFocusChangeListener { v, hasFocus ->
            if (hasFocus) {
                focusedTid = item.tid
                pushBottomSnapshot()
            }
            prevFocus?.onFocusChange(v, hasFocus)
        }

        tile.setOnClickListener {
            CalamansiTheme.confirmHaptic(it)
            if (item.isBuilt) {
                playItem(item)
            } else {
                showGameSheet(item)
            }
        }
        tile.setOnLongClickListener {
            CalamansiTheme.tick(it)
            showGameSheet(item)
            true
        }
        return tile
    }

    /**
     * Peanuts-caliber Per-Game Detail Sheet:
     * SMDH icon, ROM source, AOT build telemetry, resolution scale pills (1x-4x),
     * dual-screen swap switch, and Play / Build / Rebuild actions.
     */
    private fun showGameSheet(item: TitleItem) {
        var resScale = settings.nativeScale(item.tid)
        var antiAliasing = settings.pictureMode(item.tid)
        var swapScreens = settings.on("swap", item.tid)
        val dumpPath = item.dumpPath

        val container = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = CalamansiTheme.roundRect(this@MainActivity, CalamansiTheme.SURFACE, CalamansiTheme.STROKE, 18, 1)
            val px = CalamansiTheme.dp(this@MainActivity, 16)
            val py = CalamansiTheme.dp(this@MainActivity, 14)
            setPadding(px, py, px, py)
        }

        // Header with SMDH icon + title + metadata
        val header = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = CalamansiTheme.dp(this@MainActivity, 10) }
        }
        val iconBmp = SmdhIconExtractor.getCached(this, item.tid)
        if (iconBmp != null) {
            header.addView(ImageView(this).apply {
                setImageBitmap(iconBmp)
                val sz = CalamansiTheme.dp(this@MainActivity, 48)
                layoutParams = LinearLayout.LayoutParams(sz, sz).apply {
                    rightMargin = CalamansiTheme.dp(this@MainActivity, 12)
                }
                background = CalamansiTheme.roundRect(this@MainActivity, CalamansiTheme.SURFACE_ELEVATED, CalamansiTheme.STROKE, 12)
                setPadding(CalamansiTheme.dp(this@MainActivity, 3), CalamansiTheme.dp(this@MainActivity, 3), CalamansiTheme.dp(this@MainActivity, 3), CalamansiTheme.dp(this@MainActivity, 3))
            })
        }
        val titleCol = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        titleCol.addView(TextView(this).apply {
            text = item.name
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
            textSize = 17f
            typeface = Typeface.DEFAULT_BOLD
        })
        titleCol.addView(TextView(this).apply {
            text = "${item.productCode} • ${item.tid} • ${item.statusLabel}"
            setTextColor(CalamansiTheme.TEXT_SECONDARY)
            textSize = 11.5f
        })
        header.addView(titleCol)
        container.addView(header)

        val scrollWrap = ScrollView(this).apply {
            isFillViewport = false
            addView(container)
        }
        val dialog = AlertDialog.Builder(this).setView(scrollWrap).create()
        dialog.window?.setBackgroundDrawableResource(android.R.color.transparent)

        // ROM dump row
        val dumpSummary = if (item.hasDump) File(dumpPath).name else "Not found — tap to select .cci / .3ds"
        container.addView(
            CalamansiTheme.settingRow(
                this,
                "3DS ROM Dump",
                dumpSummary,
                if (item.hasDump) "FOUND" else "PICK",
            ) {
                dialog.dismiss()
                showPickDumpDialog(item.tid, dumpPath)
            },
        )

        // Native AOT build telemetry row
        val buildSubtitle = if (item.isBuilt) {
            String.format(
                Locale.US,
                "%.1f MiB native arm64 .so (%d C units) • %d vertex shaders extracted in %.1fs",
                item.libSizeMb, item.generatedFiles, item.vertexShaders, item.buildSecs,
            )
        } else if (item.outdated.isNotBlank()) {
            item.outdated.replaceFirstChar { it.uppercase() }
        } else {
            "Compiles ARM11 + CRO modules to native arm64 .so and extracts GARC/BCH vertex shaders on-device."
        }
        container.addView(
            CalamansiTheme.settingRow(
                this,
                "Native AOT Build",
                buildSubtitle,
                if (item.isBuilt) "READY" else if (item.outdated.isNotBlank()) "REBUILD" else "NOT BUILT",
            ),
        )

        // Resolution scale pills
        container.addView(TextView(this).apply {
            text = "VULKAN INTERNAL RESOLUTION"
            setTextColor(CalamansiTheme.LIME)
            textSize = 11f
            typeface = Typeface.DEFAULT_BOLD
            letterSpacing = 0.08f
            setPadding(0, CalamansiTheme.dp(this@MainActivity, 6), 0, CalamansiTheme.dp(this@MainActivity, 6))
        })
        val scaleRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = CalamansiTheme.dp(this@MainActivity, 10) }
        }
        val scaleViews = mutableListOf<TextView>()
        lateinit var playBtn: TextView
        fun refreshScalePills() {
            for (idx in scaleViews.indices) {
                val active = (idx + 1) == resScale
                scaleViews[idx].background = CalamansiTheme.roundRect(
                    this,
                    if (active) CalamansiTheme.LIME else CalamansiTheme.SURFACE_ELEVATED,
                    if (active) CalamansiTheme.LIME_BRIGHT else CalamansiTheme.STROKE,
                    10,
                    1,
                )
                scaleViews[idx].setTextColor(if (active) CalamansiTheme.ON_LIME else CalamansiTheme.TEXT_PRIMARY)
            }
            playBtn.text = "Play (${resScale}×)"
        }
        val scaleLabels = arrayOf("1×", "2× Rec", "3× HD", "4× Ultra")
        for (i in scaleLabels.indices) {
            val tv = TextView(this).apply {
                text = scaleLabels[i]
                textSize = 12.5f
                typeface = Typeface.DEFAULT_BOLD
                gravity = Gravity.CENTER
                isClickable = true
                isFocusable = true
                setPadding(
                    CalamansiTheme.dp(this@MainActivity, 8),
                    CalamansiTheme.dp(this@MainActivity, 8),
                    CalamansiTheme.dp(this@MainActivity, 8),
                    CalamansiTheme.dp(this@MainActivity, 8),
                )
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
                    val m = CalamansiTheme.dp(this@MainActivity, 3)
                    setMargins(m, 0, m, 0)
                }
                setOnClickListener {
                    CalamansiTheme.tick(it)
                    resScale = i + 1
                    settings.set(SettingsTable["scale"], item.tid, false, resScale)
                    refreshScalePills()
                }
            }
            scaleViews.add(tv)
            scaleRow.addView(tv)
        }
        container.addView(scaleRow)

        // Anti-Aliasing pills (live Vulkan presentation FXAA)
        container.addView(TextView(this).apply {
            text = "ANTI-ALIASING (VULKAN POST-PASS)"
            setTextColor(CalamansiTheme.LIME)
            textSize = 11f
            typeface = Typeface.DEFAULT_BOLD
            letterSpacing = 0.08f
            setPadding(0, CalamansiTheme.dp(this@MainActivity, 4), 0, CalamansiTheme.dp(this@MainActivity, 6))
        })
        val aaRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = CalamansiTheme.dp(this@MainActivity, 10) }
        }
        val aaLabels = arrayOf("Off", "FXAA", "FXAA High", "Sharp", "Pixels")
        val aaViews = mutableListOf<TextView>()
        fun refreshAaPills() {
            for (idx in aaViews.indices) {
                val active = idx == antiAliasing
                aaViews[idx].background = CalamansiTheme.roundRect(
                    this,
                    if (active) CalamansiTheme.SKY else CalamansiTheme.SURFACE_ELEVATED,
                    if (active) CalamansiTheme.SKY else CalamansiTheme.STROKE,
                    10,
                    1,
                )
                aaViews[idx].setTextColor(if (active) CalamansiTheme.ON_LIME else CalamansiTheme.TEXT_PRIMARY)
            }
        }
        for (i in aaLabels.indices) {
            val tv = TextView(this).apply {
                text = aaLabels[i]
                textSize = 12f
                typeface = Typeface.DEFAULT_BOLD
                gravity = Gravity.CENTER
                isClickable = true
                isFocusable = true
                setPadding(
                    CalamansiTheme.dp(this@MainActivity, 6),
                    CalamansiTheme.dp(this@MainActivity, 8),
                    CalamansiTheme.dp(this@MainActivity, 6),
                    CalamansiTheme.dp(this@MainActivity, 8),
                )
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
                    val m = CalamansiTheme.dp(this@MainActivity, 3)
                    setMargins(m, 0, m, 0)
                }
                setOnClickListener {
                    CalamansiTheme.tick(it)
                    antiAliasing = i
                    settings.setPictureMode(item.tid, false, antiAliasing)
                    refreshAaPills()
                }
            }
            aaViews.add(tv)
            aaRow.addView(tv)
        }
        refreshAaPills()
        container.addView(aaRow)

        // Swap screens row
        lateinit var swapBadge: TextView
        val swapRow = CalamansiTheme.settingRow(
            this,
            "Swap Top & Bottom Screens",
            "Useful for touch-heavy titles or single-screen layouts",
            if (swapScreens) "SWAPPED" else "NORMAL",
        ) {
            swapScreens = !swapScreens
            settings.set(SettingsTable["swap"], item.tid, false, swapScreens)
            swapBadge.text = if (swapScreens) "SWAPPED" else "NORMAL"
        }
        swapBadge = swapRow.getChildAt(swapRow.childCount - 1) as TextView
        container.addView(swapRow)

        // HD Texture Packs row (known catalog + GameBanana + local .zip/.7z -> Zakuro data/mods/<TID>/textures)
        val texInfo = TexturePackManager.inspect(this, item.tid)
        val knownCount = KnownTexturePacks.packsFor(item.tid).size
        val texSub = when {
            texInfo != null && texInfo.enabled -> "${texInfo.packName} (${texInfo.pngCount} PNGs active)"
            texInfo != null -> "${texInfo.packName} (${texInfo.pngCount} PNGs, paused)"
            knownCount > 0 -> "$knownCount known HD texture pack${if (knownCount == 1) "" else "s"} ready to install"
            else -> "Search GameBanana or import a Citra/Azahar .zip/.7z pack"
        }
        val texBadge = when {
            texInfo != null && texInfo.enabled -> "ACTIVE"
            texInfo != null -> "PAUSED"
            knownCount > 0 -> "$knownCount KNOWN"
            else -> "BROWSE"
        }
        container.addView(
            CalamansiTheme.settingRow(this, "HD Texture Packs", texSub, texBadge) {
                dialog.dismiss()
                openTexturePackSheet(item.tid, item.name)
            },
        )

        container.addView(
            CalamansiTheme.settingRow(this, "Game Options", "16:9 and other enhancements, cheats, console model, language, shader cache", "OPEN") {
                dialog.dismiss()
                showGameOptions(item.tid)
            },
        )

        container.addView(
            CalamansiTheme.settingRow(this, "Saves", "Export, restore, or import from Azahar, Citra or a save file", "MANAGE") {
                dialog.dismiss()
                saveSheet.show(item.tid, item.name)
            },
        )

        container.addView(
            ContentSheet.row(this, item.tid, buildDirFor(item.tid)) {
                dialog.dismiss()
                openContentSheet(item)
            },
        )
        // Shaders made ahead of play, and the switches for the next start
        if (item.isBuilt) {
            container.addView(
                CalamansiTheme.settingRow(
                    this,
                    "Precompile Shaders",
                    "Makes the shaders of earlier play for the current graphics driver",
                    "RUN",
                ) {
                    dialog.dismiss()
                    ShaderPrecompile.show(this, ShaderPrecompile.game(this, item.tid, item.name))
                },
            )
        }
        val refreshShaderRows = ShaderWarmup.addRows(this, prefs, item.tid, container)
        AwakeningExtras.row(this, item.tid, dumpPath, buildDirFor(item.tid), saveRootDir(item.tid))?.let(container::addView)
        // HD movies from the player's own video (crates/hd-movies -> data/mods/<TID>/movies)
        if (HdMovies.supports(item.tid)) {
            container.addView(
                CalamansiTheme.settingRow(this, "HD Movies", "The game's anime movies in HD, from your own video", HdMoviesSheet.badge(this, item.tid)) {
                    dialog.dismiss()
                    openHdMoviesSheet(item)
                },
            )
        }

        // Peanuts-style Profile & Baseline Gate summary + Reset to Tested Defaults
        val holdsNote = if (item.holds.isEmpty()) "" else " • Holds: ${item.holds.joinToString(", ")}"
        val envNote = if (item.envOverrides.isEmpty()) "" else " • Env: ${item.envOverrides.joinToString(" ") { "${it.first}=${it.second}" }}"
        val profileSub = if (item.baseline >= item.maxEpoch && item.maxEpoch > 0) {
            "Epoch ${item.baseline}/${item.maxEpoch} (tested current defaults)$holdsNote$envNote • Tap to reset choices"
        } else {
            "Epoch ${item.baseline}/${item.maxEpoch} (gated safe defaults until verified)$holdsNote$envNote • Tap to reset choices"
        }
        val profileBadge = if (item.baseline >= item.maxEpoch && item.maxEpoch > 0) "v${item.baseline}/${item.maxEpoch}" else "GATED v${item.baseline}"
        container.addView(
            CalamansiTheme.settingRow(this, "Game Profile & Tested Defaults", profileSub, profileBadge) {
                SettingsTransfer.resetGame(prefs, item.tid)
                refreshShaderRows()
                resScale = settings.nativeScale(item.tid)
                antiAliasing = settings.pictureMode(item.tid)
                swapScreens = settings.on("swap", item.tid)
                refreshScalePills()
                refreshAaPills()
                swapBadge.text = if (swapScreens) "SWAPPED" else "NORMAL"
                renderFiltersAndGrid()
                Toast.makeText(this, "Reset ${item.name} to tested profile defaults.", Toast.LENGTH_SHORT).show()
            },
        )

        if (item.isBuilt) {
            container.addView(
                CalamansiTheme.settingRow(this, "Home screen icon", "Starts ${item.name} straight from the home screen", "ADD") {
                    Toast.makeText(this, FrontendFiles.pin(this, item.tid, item.name), Toast.LENGTH_LONG).show()
                },
            )
            container.addView(
                CalamansiTheme.settingRow(this, "Remove build", "Frees ${"%.0f".format(Locale.US, item.libSizeMb)} MiB or more; saves, textures and your dump stay", "REMOVE") {
                    dialog.dismiss()
                    askRemoveBuild(item)
                },
            )
        }

        // Footer buttons
        val footer = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.END
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = CalamansiTheme.dp(this@MainActivity, 10) }
        }

        footer.addView(
            CalamansiTheme.pillButton(
                this,
                "Close",
                CalamansiTheme.SURFACE_ELEVATED,
                CalamansiTheme.TEXT_SECONDARY,
                CalamansiTheme.STROKE,
                12,
            ) { dialog.dismiss() }.apply {
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                ).apply { rightMargin = CalamansiTheme.dp(this@MainActivity, 8) }
            },
        )

        val buildBtn = CalamansiTheme.pillButton(
            this,
            if (item.isBuilt || item.outdated.isNotBlank()) "Rebuild" else "Build Now",
            CalamansiTheme.CITRUS_GOLD,
            CalamansiTheme.ON_GOLD,
            null,
            12,
        ) {
            if (!item.hasDump) {
                dialog.dismiss()
                Toast.makeText(this, "Pick your .cci / .3ds / .cia dump first.", Toast.LENGTH_SHORT).show()
                showPickDumpDialog(item.tid, dumpPath)
            } else {
                dialog.dismiss()
                startBuildForTitle(item.tid, item.name, dumpPath)
            }
        }.apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { rightMargin = CalamansiTheme.dp(this@MainActivity, 8) }
        }
        footer.addView(buildBtn)

        playBtn = CalamansiTheme.pillButton(
            this,
            "Play (${resScale}×)",
            if (item.isBuilt) CalamansiTheme.EMERALD else CalamansiTheme.SURFACE_PRESSED,
            if (item.isBuilt) CalamansiTheme.ON_EMERALD else CalamansiTheme.TEXT_MUTED,
            null,
            12,
        ) {
            if (item.isBuilt) {
                dialog.dismiss()
                playItem(item)
            }
        }.apply {
            isEnabled = item.isBuilt
            alpha = if (item.isBuilt) 1f else 0.5f
        }
        footer.addView(playBtn)
        refreshScalePills()

        container.addView(footer)
        dialog.show()
    }

    private fun startBuildForTitle(tid: String, name: String, dumpPath: String) {
        if (!BuildJob.start(this, tid, name, dumpPath, buildDirFor(tid))) {
            buildQueue.add(listOf(BuildQueue.Item(tid, name, dumpPath)))
            if (!buildQueue.running) buildQueue.run()
            Toast.makeText(this, "$name is built after ${activeBuild?.name}.", Toast.LENGTH_SHORT).show()
        }
        renderFiltersAndGrid()
    }

    private fun showBuildProgress(state: BuildJob.State) {
        val status = state.status(SystemClock.elapsedRealtime())
        liveBuildBar?.progress = state.pct
        liveBuildMsg?.text = status
        liveBuildPct?.text = "${state.pct}%"
        liveTileBadge?.text = "${state.pct}%"
        launcherBottom?.updateLiveBuildProgress(state.pct, status)
    }

    private fun openContentSheet(item: TitleItem) {
        ContentSheet.show(
            activity = this,
            game = ContentSheet.Game(item.tid, item.name, item.productCode, item.dumpPath, buildDirFor(item.tid)),
            busy = { activeBuild?.let { it.tid == item.tid && !it.failed } == true },
            pathOf = ::resolveUriToPath,
            pick = { picked ->
                onContentPicked = picked
                openContentLauncher.launch(arrayOf("*/*"))
            },
            onChanged = { refreshLibrary() },
        )
    }

    /** [resScale] and [swapScreens] only for a start that is to go another way than the settings say. */
    private fun launchTitle(tid: String, name: String, buildDir: File, noPrompt: Boolean = false, resScale: Int? = null, swapScreens: Boolean? = null) {
        ContentSheet.beforeLaunch(this, tid, name, buildDir, rebuild = {
            allItems.firstOrNull { it.tid == tid }?.let { startBuildForTitle(tid, name, it.dumpPath) }
        }) { startTitle(tid, name, buildDir, noPrompt, resScale, swapScreens) }
    }

    private fun startTitle(tid: String, name: String, buildDir: File, noPrompt: Boolean, resScale: Int?, swapScreens: Boolean?) {
        fun start(room: String = "") {
            HdMovies.recover(this, tid)
            // written now, not later: the game's process reads the same file
            prefs.edit().putLong("last_played_$tid", System.currentTimeMillis()).commit()
            val intent = Intent(this, GameActivity::class.java).apply {
                putExtra("title_id", tid)
                putExtra("title_name", name)
                putExtra("build_dir", buildDir.absolutePath)
                putExtra("save_root", saveRootDir(tid).absolutePath)
                putExtra("custom_driver", GpuDriverDownloader.libraryFor(this@MainActivity, activeDriverPath()))
                if (resScale != null) putExtra("res_scale", resScale)
                if (swapScreens != null) putExtra("swap_screens", swapScreens)
                putExtra("save_sync_status", CalamansiNativeSaveSync.get(this@MainActivity).statusBadgeText())
                putExtra("keep_launcher", activeBuild?.failed == false || HdMovies.importing != null || room.isNotEmpty())
                if (room.isNotEmpty()) putExtra(WirelessRoom.EXTRA, room)
                putExtra("no_prompt", noPrompt)
            }
            // the game belongs on the main screen, also when the launcher was opened on the second one
            val main = ActivityOptions.makeBasic().setLaunchDisplayId(Display.DEFAULT_DISPLAY).toBundle()
            try {
                startActivity(intent, main)
            } catch (e: SecurityException) {
                Log.w(TAG, "Can't choose the game's screen", e)
                startActivity(intent)
            }
        }
        // a running game keeps its saves: it is asked first, and starts this one through the launcher (GameActivity)
        if (GameSession.open(this) != null) return start()
        afterGameClosed {
            GameWarmup.start(this)
            CalamansiNativeSaveSync.beforeLaunch(this) {
                // a precompile still running holds the game's shader cache
                ShaderPrecompile.stopThen { start(WirelessRoom.lend()) }
            }
        }
    }

    /** Runs [then] once a game that is closing has written its saves and its process is gone; at once when none is. */
    private fun afterGameClosed(then: () -> Unit) {
        if (!GameSession.playing(this)) return then()
        Thread({
            val until = SystemClock.elapsedRealtime() + 20_000 // GameActivity ends a game that hangs after 15 s
            while (GameSession.playing(this) && SystemClock.elapsedRealtime() < until) Thread.sleep(100)
            Thread.sleep(200) // Android notices the end of the process a moment after its lock is free
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (GameSession.playing(this)) Toast.makeText(this, "The last game is still closing. Try again in a moment.", Toast.LENGTH_LONG).show()
                else then()
            }
        }, "wait for game").start()
    }

    private fun showWirelessDialog() {
        val folders = allItems.mapNotNull { File(it.dumpPath).parentFile?.takeIf { _ -> it.hasDump } }.distinct()
        WirelessDialog(
            this,
            folders,
            onStart = { tid, name, dir -> launchTitle(tid, name, dir) },
            onPrepare = { tid, name, path -> startBuildForTitle(tid, name, path) },
        ).show()
    }

    private fun openTexturePackSheet(tid: String, name: String) {
        TexturePackSheet.show(
            activity = this,
            titleIdHex = tid,
            titleName = name,
            onImportLocalRequested = { merge ->
                pickingTextureForTitleId = tid
                pickingTextureMerge = merge
                openTextureArchiveLauncher.launch(arrayOf("application/zip", "application/x-7z-compressed", "application/octet-stream", "*/*"))
            },
            onChanged = {
                refreshLibrary()
            },
        )
    }

    private fun refreshSaveSyncChip() {
        val sync = CalamansiNativeSaveSync.get(this)
        saveSyncChip.text = sync.statusBadgeText()
        val fg = when {
            sync.pendingConflictCount() > 0 -> CalamansiTheme.CITRUS_GOLD
            sync.hub != null -> CalamansiTheme.LIME_BRIGHT
            else -> CalamansiTheme.TEXT_SECONDARY
        }
        saveSyncChip.setTextColor(fg)
    }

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
            val p = LauncherBottomPresentation(
                this,
                secondary,
                object : LauncherBottomPresentation.Host {
                    override fun onBottomPlay(tid: String) {
                        val item = allItems.firstOrNull { it.tid == tid } ?: return
                        if (!item.isBuilt) return
                        playItem(item)
                    }

                    override fun onBottomBuild(tid: String) {
                        val item = allItems.firstOrNull { it.tid == tid } ?: return
                        if (item.hasDump) {
                            startBuildForTitle(item.tid, item.name, item.dumpPath)
                        } else {
                            showPickDumpDialog(item.tid, item.dumpPath)
                        }
                    }

                    override fun onBottomCancelBuild() {
                        val b = activeBuild ?: return
                        if (b.failed) {
                            BuildJob.dismiss()
                            renderFiltersAndGrid()
                        } else {
                            buildQueue.stop()
                            NativeBridge.nativeCancelBuild()
                            Toast.makeText(this@MainActivity, "Cancelling active build...", Toast.LENGTH_SHORT).show()
                        }
                    }

                    override fun onBottomDetails(tid: String) {
                        allItems.firstOrNull { it.tid == tid }?.let { showGameSheet(it) }
                    }

                    override fun onBottomTextures(tid: String) {
                        val item = allItems.firstOrNull { it.tid == tid } ?: return
                        openTexturePackSheet(item.tid, item.name)
                    }

                    override fun onBottomScaleChanged(tid: String, scale: Int) {
                        settings.set(SettingsTable["scale"], tid, false, scale.coerceIn(1, 4))
                        renderFiltersAndGrid()
                    }

                    override fun onBottomSwapToggled(tid: String) {
                        settings.set(SettingsTable["swap"], tid, false, !settings.on("swap", tid))
                        pushBottomSnapshot()
                    }

                    override fun onBottomSaveSync() {
                        showSaveSync()
                    }

                    override fun onBottomScreensOff() {
                        BottomDisplayHelper.ScreensOffOverlay.show(this@MainActivity)
                    }

                    override fun onBottomRescan() {
                        refreshLibrary()
                        Toast.makeText(
                            this@MainActivity,
                            "Library rescanned (${allItems.count { it.hasDump }} dumps on SD)",
                            Toast.LENGTH_SHORT,
                        ).show()
                    }
                },
            )
            p.show()
            launcherBottom = p
            Log.i(TAG, "Launcher bottom companion attached to display ${secondary.displayId} \"${secondary.name}\"")
            pushBottomSnapshot()
        } catch (e: RuntimeException) {
            Log.w(TAG, "Launcher bottom companion failed: ${e.message}")
            launcherBottom = null
        }
    }

    private fun pushBottomSnapshot() {
        val bottom = launcherBottom ?: return
        val item = allItems.firstOrNull { it.tid == focusedTid }
            ?: allItems.firstOrNull { it.isBuilt }
            ?: allItems.firstOrNull()
            ?: return
        val sync = CalamansiNativeSaveSync.get(this)
        val b = activeBuild
        val scale = settings.nativeScale(item.tid)
        val swap = settings.on("swap", item.tid)
        val drv = activeDriverPath()
        val drvLabel = if (drv.isNotBlank() && File(drv).isFile) File(drv).name.take(18) else "System Vk 1.3"
        bottom.update(
            LauncherBottomPresentation.Snapshot(
                tid = item.tid,
                name = item.name,
                productCode = item.productCode,
                statusLabel = item.statusLabel,
                isBuilt = item.isBuilt,
                outdated = item.outdated,
                hasDump = item.hasDump,
                dumpFileName = if (item.hasDump) File(item.dumpPath).name else "",
                libSizeMb = item.libSizeMb,
                generatedFiles = item.generatedFiles,
                vertexShaders = item.vertexShaders,
                buildSecs = item.buildSecs,
                resScale = scale,
                swapScreens = swap,
                icon = SmdhIconExtractor.getCached(this, item.tid),
                activeBuildName = b?.name,
                activeBuildTid = b?.tid,
                activeBuildPct = b?.pct ?: 0,
                activeBuildMsg = b?.status(SystemClock.elapsedRealtime()) ?: "",
                activeBuildFailed = b?.failed ?: false,
                readyCount = allItems.count { it.isBuilt },
                onSdCount = allItems.count { it.hasDump },
                totalCount = allItems.size,
                saveSyncText = sync.statusBadgeText(),
                saveSyncConnected = sync.hub != null,
                driverLabel = drvLabel,
            ),
        )
    }

    private fun showSearchDialog() {
        val input = EditText(this).apply {
            setText(searchQuery)
            hint = "Title name, product code, or Title ID..."
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
            setHintTextColor(CalamansiTheme.TEXT_MUTED)
        }
        AlertDialog.Builder(this)
            .setTitle("Find 3DS Title")
            .setView(input)
            .setPositiveButton("Filter") { _, _ ->
                searchQuery = input.text.toString().trim()
                renderFiltersAndGrid()
            }
            .setNeutralButton("Clear") { _, _ ->
                searchQuery = ""
                renderFiltersAndGrid()
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun showPickDumpDialog(tid: String, currentPath: String) {
        val input = EditText(this).apply {
            setText(currentPath)
            hint = "/storage/.../Roms/n3ds/Game.3ds"
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
        }
        AlertDialog.Builder(this)
            .setTitle("Select 3DS Dump (.cci / .3ds / .cxi / .cia)")
            .setView(input)
            .setPositiveButton("Use Path") { _, _ ->
                val p = input.text.toString().trim()
                if (p.isNotEmpty() && File(p).isFile) {
                    prefs.edit().putString("dump_$tid", p).apply()
                    refreshLibrary()
                } else {
                    Toast.makeText(this, "File not found: $p", Toast.LENGTH_LONG).show()
                }
            }
            .setNeutralButton("Browse File") { _, _ ->
                pickingForTitleId = tid
                openDocLauncher.launch(arrayOf("*/*"))
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    /** Another driver has no use for the shaders the last one made. */
    private fun precompileBuiltGames() {
        ShaderPrecompile.stopThen {
            ShaderPrecompile.enqueue(this, allItems.filter { it.isBuilt }.map { ShaderPrecompile.game(this, it.tid, it.name) })
        }
    }

    private fun showDriverDialog() {
        val installed = GpuDriverDownloader.listInstalled(this)
        val labels = mutableListOf("System Vulkan 1.3 (Adreno Default)", "Download Turnip / Adreno Driver (GitHub)...")
        for (f in installed) labels.add("Installed: ${f.name}")
        AlertDialog.Builder(this)
            .setTitle("Vulkan GPU Driver")
            .setItems(labels.toTypedArray()) { _, which ->
                when (which) {
                    0 -> {
                        prefs.edit().putString("custom_driver_path", "").apply()
                        refreshLibrary()
                        precompileBuiltGames()
                    }
                    1 -> {
                        GpuDriverDownloader.showDownloadDialog(this) { installedDriver ->
                            prefs.edit().putString("custom_driver_path", installedDriver.zipFile.absolutePath).apply()
                            refreshLibrary()
                            precompileBuiltGames()
                        }
                    }
                    else -> {
                        val file = installed[which - 2]
                        prefs.edit().putString("custom_driver_path", file.absolutePath).apply()
                        refreshLibrary()
                        precompileBuiltGames()
                    }
                }
            }
            .setNegativeButton("Close", null)
            .show()
    }

    // ---- the old sheets, for the pages that take their place (ui/Seams.kt) ----

    private fun withItem(tid: String, run: (TitleItem) -> Unit) { allItems.firstOrNull { it.tid == tid }?.let(run) }

    override fun rescan() = refreshLibrary()
    override fun play(tid: String) = withItem(tid) { if (it.isBuilt) playItem(it) else showGameSheet(it) }
    override fun build(tid: String) = withItem(tid) {
        if (it.hasDump) startBuildForTitle(tid, it.name, it.dumpPath) else showPickDumpDialog(tid, it.dumpPath)
    }
    override fun showGame(tid: String) = withItem(tid, ::showGameSheet)
    override fun showConsole() = consoleSheets.showConsole()
    override fun showGameOptions(tid: String) = withItem(tid) { gameSheets.showGame(tid, it.name, if (it.hasDump) it.dumpPath else "", buildDirFor(tid)) }
    override fun showCheats(tid: String) = withItem(tid) { gameSheets.showCheats(tid, it.name) }
    override fun pickDump(tid: String) = withItem(tid) { showPickDumpDialog(tid, it.dumpPath) }
    override fun pickDriver() = showDriverDialog()
    override fun showSaveSync() = CalamansiNativeSaveSync.get(this).showSettings(this) {
        refreshSaveSyncChip()
        pushBottomSnapshot()
    }
    override fun showWireless() = showWirelessDialog()
    override fun writeFrontendFiles() = openFrontendFolder.launch(null)
    override fun showContent(tid: String) = withItem(tid, ::openContentSheet)
    override fun showTextures(tid: String) = withItem(tid) { openTexturePackSheet(tid, it.name) }
    override fun hasMovies(tid: String) = HdMovies.supports(tid)
    override fun showMovies(tid: String) = withItem(tid, ::openHdMoviesSheet)
    override fun showSaves(tid: String) = withItem(tid) { saveSheet.show(tid, it.name) }
    override fun precompile(tid: String) = withItem(tid) { ShaderPrecompile.show(this, ShaderPrecompile.game(this, tid, it.name)) }
    override fun clearShaders(tid: String) = gameSheets.clearShaders(buildDirFor(tid)) {}
    override fun removeBuild(tid: String) = withItem(tid, ::askRemoveBuild)
    override fun isBuilt(tid: String) = allItems.any { it.tid == tid && it.isBuilt }
    override fun pin(tid: String) = withItem(tid) { Toast.makeText(this, FrontendFiles.pin(this, tid, it.name), Toast.LENGTH_LONG).show() }

    private fun resolveUriToPath(uri: Uri): String? {
        if (uri.scheme == "file") return uri.path
        val docId = try {
            android.provider.DocumentsContract.getDocumentId(uri)
        } catch (_: Exception) {
            return null
        }
        val parts = docId.split(":")
        if (parts.size == 2) {
            val vol = parts[0]
            val rel = parts[1]
            val candidate = if (vol.equals("primary", ignoreCase = true)) {
                "/storage/emulated/0/$rel"
            } else {
                "/storage/$vol/$rel"
            }
            if (File(candidate).isFile) return candidate
        }
        return null
    }
}
