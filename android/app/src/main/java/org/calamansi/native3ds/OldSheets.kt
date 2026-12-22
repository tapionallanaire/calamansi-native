package org.calamansi.native3ds

import android.app.AlertDialog
import android.content.Intent
import android.graphics.Typeface
import android.net.Uri
import android.view.Gravity
import android.view.ViewGroup
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import org.calamansi.native3ds.content.ContentSheet
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.home.Folders
import org.calamansi.native3ds.home.Game
import org.calamansi.native3ds.home.GameStart
import org.calamansi.native3ds.home.Home
import org.calamansi.native3ds.home.Keys
import org.calamansi.native3ds.home.Library
import org.calamansi.native3ds.home.Picks
import org.calamansi.native3ds.movies.HdMovies
import org.calamansi.native3ds.movies.HdMoviesSheet
import org.calamansi.native3ds.saves.SaveSheet
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.sync.CalamansiNativeSaveSync
import org.calamansi.native3ds.textures.KnownTexturePacks
import org.calamansi.native3ds.textures.TexturePackManager
import org.calamansi.native3ds.textures.TexturePackSheet
import org.calamansi.native3ds.ui.Launcher
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.ThemePage
import org.calamansi.native3ds.ui.Today
import java.io.File
import java.util.Locale

/**
 * The sheets of the old start screen, for as long as a part that takes their place is missing (ui/Seams.kt). Once parts 2
 * and 4 are in, this file and [Launcher] go and [MainActivity] is an AppCompatActivity of its own.
 */
abstract class OldLauncher : AppCompatActivity(), Launcher {
    protected val prefs get() = appPrefs(this)
    protected val settings get() = SettingsStore.of(this)

    protected fun refresh() = Library.refresh(this)

    /** Every game the app knows, the player's or not. */
    private fun names() = Library.supported.associate { it.tid to it.name } + Library.games.associate { it.tid to it.name }

    /** The state of Save Sync is another one. */
    protected abstract fun syncChanged()

    private val consoleSheets = ConsoleSheets(
        this,
        dumps = { Library.games.filter { it.hasDump }.map { it.dumpPath } },
        onImported = { refresh() },
    )
    private val gameSheets = GameSheets(this)

    private var pickingTextureForTitleId: String? = null
    private var pickingTextureMerge: Boolean = false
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
                TexturePackSheet.installUriWithProgress(
            activity = this,
            uri = uri,
            directPath = Picks.path(this, uri)?.path,
            titleIdHex = tid,
            mergeIntoExisting = merge,
            knownTitles = names().toList(),
            onChanged = { refresh() },
        )
    }

    private var pickingMovieForTitleId: String? = null
    private val openMovieVideoLauncher = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
        val item = Library.games.firstOrNull { it.tid == pickingMovieForTitleId }
        if (uri == null || item == null) return@registerForActivityResult
        if (!HdMovies.start(this, item.tid, item.dumpPath, uri) { if (!isDestroyed) refresh() }) {
            Toast.makeText(this, "Another HD movie import is running.", Toast.LENGTH_LONG).show()
        }
        openHdMoviesSheet(item)
    }

    private fun openHdMoviesSheet(item: Game) {
        HdMoviesSheet.show(this, item.tid, item.name, item.hasDump) {
            pickingMovieForTitleId = item.tid
            openMovieVideoLauncher.launch(arrayOf("video/*", "application/octet-stream"))
        }
    }

    /** Everything that has no page of its own yet. */
    private fun showToolsMenu() {
        val atStart = prefs.getBoolean(AppUpdater.AT_START, true)
        val rows = listOf<Pair<String, () -> Unit>>(
            "Console settings" to consoleSheets::showConsole,
            "Theme" to { startActivity(Intent(this, ThemePage::class.java)) },
            "Game folders" to { Folders.show(this) {} },
            "Look for games again" to { Home.rescan(this) },
            "GPU driver" to ::pickDriver,
            "Save Sync" to ::showSaveSync,
            "Local wireless" to ::showWireless,
            "Bring in a texture pack" to { pickTextures(null, false) },
            "Storage" to ::showStorage,
            "Console keys" to { Keys.ask(this) {} },
            "Launch files for other launchers" to ::writeFrontendFiles,
            "Setup" to { Seams.home.openSetup(this) },
            "Save log" to { LogExport.saveInBackground(this, null) },
            "Check for an update" to { AppUpdater.check(this) },
            "Look for updates at start: ${if (atStart) "on" else "off"}" to { prefs.edit().putBoolean(AppUpdater.AT_START, !atStart).apply() },
            "Credits and licences" to ::showCredits,
        )
        Sheet(this).setTitle("Settings")
            .setItems(rows.map { it.first }.toTypedArray<CharSequence>()) { _, which -> rows[which].second() }
            .setNegativeButton("Close", null)
            .show()
    }

    /** Settings: the pages of part 2 once they are there. */
    protected fun openSettings() = if (Seams.settings === Today.Settings) showToolsMenu() else Seams.settings.open(this)

    private fun pickTextures(tid: String?, merge: Boolean) {
        pickingTextureForTitleId = tid
        pickingTextureMerge = merge
        openTextureArchiveLauncher.launch(arrayOf("application/zip", "application/x-7z-compressed", "application/octet-stream", "*/*"))
    }

    override fun showStorage() =
        StorageSheet(this, names(), { BuildJob.current?.failed == false }, ::refresh).show()

    override fun showCredits() {
        val licences = runCatching { assets.open("licenses/THIRD_PARTY_LICENSES.txt").bufferedReader().use { it.readText() } }
            .getOrDefault("This build has no licence texts.")
        AlertDialog.Builder(this).setTitle("Credits and licences")
            .setMessage("One-screen layout for Pokemon: ${NativeBridge.nativeOneScreenCredit()}\n\n$licences")
            .setPositiveButton("Close", null)
            .show()
    }

    private fun openContentSheet(item: Game) {
        ContentSheet.show(
            activity = this,
            game = ContentSheet.Game(item.tid, item.name, item.productCode, item.dumpPath, Library.buildDir(this, item.tid)),
            busy = { BuildJob.current?.let { it.tid == item.tid && !it.failed } == true },
            pathOf = { Picks.path(this, it)?.path },
            pick = { picked ->
                onContentPicked = picked
                openContentLauncher.launch(arrayOf("*/*"))
            },
            onChanged = { refresh() },
        )
    }

    private fun showWirelessDialog() {
        val folders = Library.games.mapNotNull { File(it.dumpPath).parentFile?.takeIf { _ -> it.hasDump } }.distinct()
        WirelessDialog(
            this,
            folders,
            onStart = { tid, name, dir -> GameStart.play(this, tid, name, dir) },
            onPrepare = { tid, name, path -> GameStart.build(this, tid, name, path) },
        ).show()
    }

    protected fun openTexturePackSheet(tid: String, name: String) {
        TexturePackSheet.show(
            activity = this,
            titleIdHex = tid,
            titleName = name,
            onImportLocalRequested = { merge ->
                pickTextures(tid, merge)
            },
            onChanged = {
                refresh()
            },
        )
    }

    /** Another driver has no use for the shaders the last one made. */
    private fun precompileBuiltGames() {
        ShaderPrecompile.stopThen {
            ShaderPrecompile.enqueue(this, Library.games.filter { it.isBuilt }.map { ShaderPrecompile.game(this, it.tid, it.name) })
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
                        refresh()
                        precompileBuiltGames()
                    }
                    1 -> {
                        GpuDriverDownloader.showDownloadDialog(this) { installedDriver ->
                            prefs.edit().putString("custom_driver_path", installedDriver.zipFile.absolutePath).apply()
                            refresh()
                            precompileBuiltGames()
                        }
                    }
                    else -> {
                        val file = installed[which - 2]
                        prefs.edit().putString("custom_driver_path", file.absolutePath).apply()
                        refresh()
                        precompileBuiltGames()
                    }
                }
            }
            .setNegativeButton("Close", null)
            .show()
    }

    private fun withItem(tid: String, run: (Game) -> Unit) { Library.find(tid)?.let(run) }

    override fun rescan() = refresh()
    override fun play(tid: String) = Seams.home.play(this, tid)
    override fun build(tid: String) = Seams.home.build(this, tid)
    override fun showGame(tid: String) = withItem(tid, ::showGameSheet)
    override fun showConsole() = if (Seams.settings === Today.Settings) showToolsMenu() else consoleSheets.showConsole()
    override fun showGameOptions(tid: String) = withItem(tid) { gameSheets.showGame(tid, it.name, if (it.hasDump) it.dumpPath else "", Library.buildDir(this, tid)) }
    override fun showCheats(tid: String) = withItem(tid) { gameSheets.showCheats(tid, it.name) }
    override fun pickDump(tid: String) = GameStart.askDump(this, tid) {}
    override fun pickDriver() = showDriverDialog()
    override fun showSaveSync() = CalamansiNativeSaveSync.get(this).showSettings(this) { syncChanged() }
    override fun showWireless() = showWirelessDialog()
    override fun writeFrontendFiles() { Seams.action("frontend_files")?.run?.invoke(this, null) {} }
    override fun showContent(tid: String) = withItem(tid, ::openContentSheet)
    override fun showTextures(tid: String) = withItem(tid) { openTexturePackSheet(tid, it.name) }
    override fun hasMovies(tid: String) = HdMovies.supports(tid)
    override fun showMovies(tid: String) = withItem(tid, ::openHdMoviesSheet)
    override fun showSaves(tid: String) = withItem(tid) { saveSheet.show(tid, it.name) }
    override fun precompile(tid: String) = withItem(tid) { ShaderPrecompile.show(this, ShaderPrecompile.game(this, tid, it.name)) }
    override fun clearShaders(tid: String) = gameSheets.clearShaders(Library.buildDir(this, tid)) {}
    override fun removeBuild(tid: String) = Home.removeBuild(this, tid) {}
    override fun isBuilt(tid: String) = Library.find(tid)?.isBuilt == true
    override fun pin(tid: String) = withItem(tid) { Toast.makeText(this, FrontendFiles.pin(this, tid, it.name), Toast.LENGTH_LONG).show() }

    /**
     * Peanuts-caliber Per-Game Detail Sheet:
     * SMDH icon, ROM source, AOT build telemetry, resolution scale pills (1x-4x),
     * dual-screen swap switch, and Play / Build / Rebuild actions.
     */
    private fun showGameSheet(item: Game) {
        var resScale = settings.nativeScale(item.tid)
        var antiAliasing = settings.pictureMode(item.tid)
        var swapScreens = settings.on("swap", item.tid)
        val dumpPath = item.dumpPath

        val container = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = CalamansiTheme.roundRect(this@OldLauncher, CalamansiTheme.SURFACE, CalamansiTheme.STROKE, 18, 1)
            val px = CalamansiTheme.dp(this@OldLauncher, 16)
            val py = CalamansiTheme.dp(this@OldLauncher, 14)
            setPadding(px, py, px, py)
        }

        // Header with SMDH icon + title + metadata
        val header = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = CalamansiTheme.dp(this@OldLauncher, 10) }
        }
        val iconBmp = SmdhIconExtractor.getCached(this, item.tid)
        if (iconBmp != null) {
            header.addView(ImageView(this).apply {
                setImageBitmap(iconBmp)
                val sz = CalamansiTheme.dp(this@OldLauncher, 48)
                layoutParams = LinearLayout.LayoutParams(sz, sz).apply {
                    rightMargin = CalamansiTheme.dp(this@OldLauncher, 12)
                }
                background = CalamansiTheme.roundRect(this@OldLauncher, CalamansiTheme.SURFACE_ELEVATED, CalamansiTheme.STROKE, 12)
                setPadding(CalamansiTheme.dp(this@OldLauncher, 3), CalamansiTheme.dp(this@OldLauncher, 3), CalamansiTheme.dp(this@OldLauncher, 3), CalamansiTheme.dp(this@OldLauncher, 3))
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
            text = "${item.productCode} • ${item.tid}"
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
                pickDump(item.tid)
            },
        )

        // Native AOT build telemetry row
        val buildSubtitle = if (item.isBuilt) {
            String.format(
                Locale.US,
                "%.1f MiB native arm64 .so (%d C units) • %d vertex shaders extracted in %.1fs",
                item.libBytes / 1048576.0, item.generatedFiles, item.vertexShaders, item.buildSecs,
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
            setPadding(0, CalamansiTheme.dp(this@OldLauncher, 6), 0, CalamansiTheme.dp(this@OldLauncher, 6))
        })
        val scaleRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = CalamansiTheme.dp(this@OldLauncher, 10) }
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
                    CalamansiTheme.dp(this@OldLauncher, 8),
                    CalamansiTheme.dp(this@OldLauncher, 8),
                    CalamansiTheme.dp(this@OldLauncher, 8),
                    CalamansiTheme.dp(this@OldLauncher, 8),
                )
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
                    val m = CalamansiTheme.dp(this@OldLauncher, 3)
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
            setPadding(0, CalamansiTheme.dp(this@OldLauncher, 4), 0, CalamansiTheme.dp(this@OldLauncher, 6))
        })
        val aaRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = CalamansiTheme.dp(this@OldLauncher, 10) }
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
                    CalamansiTheme.dp(this@OldLauncher, 6),
                    CalamansiTheme.dp(this@OldLauncher, 8),
                    CalamansiTheme.dp(this@OldLauncher, 6),
                    CalamansiTheme.dp(this@OldLauncher, 8),
                )
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
                    val m = CalamansiTheme.dp(this@OldLauncher, 3)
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
            ContentSheet.row(this, item.tid, Library.buildDir(this, item.tid)) {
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
        AwakeningExtras.row(this, item.tid, dumpPath, Library.buildDir(this, item.tid), GameKey.dataDir(this, item.tid))?.let(container::addView)
        // HD movies from the player's own video (crates/hd-movies -> data/mods/<TID>/movies)
        if (HdMovies.supports(item.tid)) {
            container.addView(
                CalamansiTheme.settingRow(this, "HD Movies", "The game's anime movies in HD, from your own video", HdMoviesSheet.badge(this, item.tid)) {
                    dialog.dismiss()
                    openHdMoviesSheet(item)
                },
            )
        }

        container.addView(
            CalamansiTheme.settingRow(this, "Reset this game's settings", "Back to the tested settings; saves and files stay", "RESET") {
                SettingsTransfer.resetGame(prefs, item.tid)
                refreshShaderRows()
                resScale = settings.nativeScale(item.tid)
                antiAliasing = settings.pictureMode(item.tid)
                swapScreens = settings.on("swap", item.tid)
                refreshScalePills()
                refreshAaPills()
                swapBadge.text = if (swapScreens) "SWAPPED" else "NORMAL"
                refresh()
                Toast.makeText(this, "${item.name} is back to its tested settings.", Toast.LENGTH_SHORT).show()
            },
        )

        if (item.isBuilt) {
            container.addView(
                CalamansiTheme.settingRow(this, "Home screen icon", "Starts ${item.name} straight from the home screen", "ADD") {
                    Toast.makeText(this, FrontendFiles.pin(this, item.tid, item.name), Toast.LENGTH_LONG).show()
                },
            )
            container.addView(
                CalamansiTheme.settingRow(this, "Remove build", "Frees ${"%.0f".format(Locale.US, item.libBytes / 1048576.0)} MiB or more; saves, textures and your dump stay", "REMOVE") {
                    dialog.dismiss()
                    Home.removeBuild(this, item.tid) {}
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
            ).apply { topMargin = CalamansiTheme.dp(this@OldLauncher, 10) }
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
                ).apply { rightMargin = CalamansiTheme.dp(this@OldLauncher, 8) }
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
                pickDump(item.tid)
            } else {
                dialog.dismiss()
                GameStart.build(this, item)
            }
        }.apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { rightMargin = CalamansiTheme.dp(this@OldLauncher, 8) }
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
                GameStart.play(this, item)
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
}
