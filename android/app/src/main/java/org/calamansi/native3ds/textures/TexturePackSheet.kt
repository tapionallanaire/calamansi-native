package org.calamansi.native3ds.textures

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.graphics.Color
import android.graphics.Typeface
import android.net.Uri
import android.text.TextUtils
import android.text.format.Formatter
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import org.calamansi.native3ds.CalamansiTheme
import java.io.File
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Peanuts-caliber per-game HD Texture Pack picker & installer for Calamansi Native.
 *
 * Shows:
 *  1. Currently installed pack status (PNG count, disk usage, instant Enable/Disable, Purge)
 *  2. Curated Known HD Texture Packs for this 3DS Title ID (1-tap download & install into
 *     Zakuro's `data/mods/<TID>/textures/`, or open external Drive/MediaFire page)
 *  3. Live GameBanana search (pinned to the title's verified GameBanana Game ID)
 *  4. Local `.zip` / `.7z` archive import
 */
object TexturePackSheet {
    private val io = Executors.newSingleThreadExecutor()

    fun show(
        activity: Activity,
        titleIdHex: String,
        titleName: String,
        onImportLocalRequested: (mergeIntoExisting: Boolean) -> Unit,
        onChanged: () -> Unit,
        recovered: Boolean = false,
    ) {
        val pack = TexturePackManager.activeDir(activity, titleIdHex)
        if (!recovered && PackMerge.unfinished(pack)) {
            // may have a whole pack to move or delete
            val wait = showSimpleWait(activity, "HD Texture Packs", "Finishing the last install…")
            io.execute {
                val failed = runCatching { PackMerge.recover(pack) }.exceptionOrNull()
                activity.runOnUiThread {
                    if (activity.isFinishing || activity.isDestroyed) return@runOnUiThread
                    if (wait.isShowing) wait.dismiss()
                    if (failed != null) Toast.makeText(activity, "The last install could not be finished: ${failed.message}", Toast.LENGTH_LONG).show()
                    show(activity, titleIdHex, titleName, onImportLocalRequested, onChanged, recovered = true)
                }
            }
            return
        }
        val installed = TexturePackManager.inspect(activity, titleIdHex)
        val known = KnownTexturePacks.packsFor(titleIdHex)

        val container = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            background = CalamansiTheme.roundRect(activity, CalamansiTheme.SURFACE, CalamansiTheme.STROKE, 18, 1)
            val px = CalamansiTheme.dp(activity, 16)
            val py = CalamansiTheme.dp(activity, 14)
            setPadding(px, py, px, py)
        }

        val scroll = ScrollView(activity).apply { addView(container) }
        val dialog = AlertDialog.Builder(activity).setView(scroll).create()
        dialog.window?.setBackgroundDrawableResource(android.R.color.transparent)

        // Header
        container.addView(TextView(activity).apply {
            text = "HD Texture Packs"
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
            textSize = 18f
            typeface = Typeface.DEFAULT_BOLD
        })
        container.addView(TextView(activity).apply {
            text = "$titleName • $titleIdHex • Loads directly into Vulkan PICA200 (PNG packs)"
            setTextColor(CalamansiTheme.TEXT_SECONDARY)
            textSize = 11.5f
            setPadding(0, CalamansiTheme.dp(activity, 2), 0, CalamansiTheme.dp(activity, 12))
        })

        // Section 1: Installed pack card
        if (installed != null) {
            val sizeStr = Formatter.formatShortFileSize(activity, installed.totalBytes)
            val warn = if (installed.unsupportedCount > 0) " • ${installed.unsupportedCount} DDS/KTX skipped" else ""
            val sub = "${installed.pngCount} PNGs • $sizeStr$warn" +
                if (installed.author.isNotBlank()) " • by ${installed.author}" else ""

            val card = LinearLayout(activity).apply {
                orientation = LinearLayout.VERTICAL
                background = CalamansiTheme.roundRect(
                    activity,
                    if (installed.enabled) CalamansiTheme.EMERALD_SOFT else CalamansiTheme.SURFACE_ELEVATED,
                    if (installed.enabled) CalamansiTheme.EMERALD else CalamansiTheme.STROKE,
                    14,
                    1,
                )
                val p = CalamansiTheme.dp(activity, 12)
                setPadding(p, p, p, p)
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                ).apply { bottomMargin = CalamansiTheme.dp(activity, 12) }
            }
            card.addView(TextView(activity).apply {
                text = if (installed.enabled) "INSTALLED & ACTIVE: ${installed.packName}" else "INSTALLED (PAUSED): ${installed.packName}"
                setTextColor(if (installed.enabled) CalamansiTheme.LIME_BRIGHT else CalamansiTheme.TEXT_PRIMARY)
                textSize = 13f
                typeface = Typeface.DEFAULT_BOLD
            })
            card.addView(TextView(activity).apply {
                text = sub
                setTextColor(CalamansiTheme.TEXT_SECONDARY)
                textSize = 11.5f
                setPadding(0, CalamansiTheme.dp(activity, 3), 0, CalamansiTheme.dp(activity, 8))
            })
            val btnRow = LinearLayout(activity).apply { orientation = LinearLayout.HORIZONTAL }
            btnRow.addView(
                CalamansiTheme.pillButton(
                    activity,
                    if (installed.enabled) "Disable" else "Enable",
                    CalamansiTheme.SURFACE_ELEVATED,
                    CalamansiTheme.TEXT_PRIMARY,
                    CalamansiTheme.STROKE,
                    10,
                ) {
                    TexturePackManager.setEnabled(activity, titleIdHex, !installed.enabled)
                    dialog.dismiss()
                    onChanged()
                    show(activity, titleIdHex, titleName, onImportLocalRequested, onChanged)
                }.apply {
                    layoutParams = LinearLayout.LayoutParams(
                        ViewGroup.LayoutParams.WRAP_CONTENT,
                        ViewGroup.LayoutParams.WRAP_CONTENT,
                    ).apply { rightMargin = CalamansiTheme.dp(activity, 8) }
                },
            )
            btnRow.addView(
                CalamansiTheme.pillButton(
                    activity,
                    "Merge .zip / .7z",
                    CalamansiTheme.SURFACE_ELEVATED,
                    CalamansiTheme.SKY,
                    CalamansiTheme.STROKE,
                    10,
                ) {
                    dialog.dismiss()
                    onImportLocalRequested(true)
                }.apply {
                    layoutParams = LinearLayout.LayoutParams(
                        ViewGroup.LayoutParams.WRAP_CONTENT,
                        ViewGroup.LayoutParams.WRAP_CONTENT,
                    ).apply { rightMargin = CalamansiTheme.dp(activity, 8) }
                },
            )
            if (!installed.isExternal) {
                btnRow.addView(
                    CalamansiTheme.pillButton(
                        activity,
                        "Purge Pack",
                        CalamansiTheme.CORAL_SOFT,
                        CalamansiTheme.CORAL,
                        CalamansiTheme.CORAL,
                        10,
                    ) {
                        TexturePackManager.purge(activity, titleIdHex)
                        Toast.makeText(activity, "Removed HD texture pack.", Toast.LENGTH_SHORT).show()
                        dialog.dismiss()
                        onChanged()
                    },
                )
            }
            card.addView(btnRow)
            container.addView(card)
        }

        // Section 2: Known Curated Packs for this title
        container.addView(sectionLabel(activity, "KNOWN TEXTURE PACKS (${known.size})"))
        if (known.isEmpty()) {
            container.addView(TextView(activity).apply {
                text = "No curated pack entry pinned for $titleIdHex yet. Use GameBanana Search or Import Local Archive below."
                setTextColor(CalamansiTheme.TEXT_SECONDARY)
                textSize = 12f
                setPadding(0, 0, 0, CalamansiTheme.dp(activity, 10))
            })
        } else {
            for (pack in known) {
                val badge = when (pack.source) {
                    KnownTexturePacks.SourceKind.DIRECT_ARCHIVE -> "INSTALL • ${pack.sizeLabel}"
                    KnownTexturePacks.SourceKind.GAMEBANANA_MOD -> "GB • ${pack.sizeLabel}"
                    KnownTexturePacks.SourceKind.BROWSER_LINK -> "WEB LINK"
                }
                val subtitle = buildString {
                    append("by ${pack.author}")
                    if (pack.version.isNotBlank()) append(" • ${pack.version}")
                    if (pack.notes.isNotBlank()) append("\n${pack.notes}")
                }
                container.addView(
                    CalamansiTheme.settingRow(activity, pack.name, subtitle, badge) {
                        dialog.dismiss()
                        handleKnownPackClick(activity, titleIdHex, titleName, pack, onChanged)
                    },
                )
            }
        }

        // Section 3: Import from ZIP / 7z & Live GameBanana Search
        container.addView(sectionLabel(activity, "IMPORT FROM .ZIP / .7Z"))
        container.addView(
            CalamansiTheme.settingRow(
                activity,
                "Browse Storage (.zip / .7z)",
                "Pick any Citra/Azahar texture pack zip or 7z from internal storage or SD",
                "BROWSE",
            ) {
                dialog.dismiss()
                onImportLocalRequested(false)
            },
        )
        container.addView(
            CalamansiTheme.settingRow(
                activity,
                "Pick from Downloads / SD Card",
                "Quick-import .zip / .7z archives found in Downloads or Textures folders",
                "SCAN",
            ) {
                dialog.dismiss()
                showDownloadedArchivesPicker(activity, titleIdHex, titleName, mergeIntoExisting = false, onChanged = onChanged)
            },
        )

        container.addView(sectionLabel(activity, "LIVE SEARCH"))
        val gbId = KnownTexturePacks.gbGameIdFor(titleIdHex)
        container.addView(
            CalamansiTheme.settingRow(
                activity,
                "Search GameBanana Live",
                if (gbId != null) "Browse all texture mods on GameBanana game #$gbId" else "Search GameBanana apiv11 by game name",
                "SEARCH",
            ) {
                dialog.dismiss()
                showGameBananaSearch(activity, titleIdHex, titleName, onChanged)
            },
        )

        val footer = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.END
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = CalamansiTheme.dp(activity, 8) }
        }
        footer.addView(
            CalamansiTheme.pillButton(
                activity,
                "Close",
                CalamansiTheme.SURFACE_ELEVATED,
                CalamansiTheme.TEXT_SECONDARY,
                CalamansiTheme.STROKE,
                12,
            ) { dialog.dismiss() },
        )
        container.addView(footer)
        dialog.show()
    }

    private fun sectionLabel(activity: Activity, text: String): TextView = TextView(activity).apply {
        this.text = text
        setTextColor(CalamansiTheme.LIME)
        textSize = 11f
        typeface = Typeface.DEFAULT_BOLD
        letterSpacing = 0.08f
        setPadding(0, CalamansiTheme.dp(activity, 6), 0, CalamansiTheme.dp(activity, 6))
    }

    private fun handleKnownPackClick(
        activity: Activity,
        titleIdHex: String,
        titleName: String,
        pack: KnownTexturePacks.PackEntry,
        onChanged: () -> Unit,
    ) {
        when (pack.source) {
            KnownTexturePacks.SourceKind.BROWSER_LINK -> {
                openBrowser(activity, pack.pageUrl)
                Toast.makeText(
                    activity,
                    "Download the PNG .zip/.7z in your browser, then tap Import Local Pack.",
                    Toast.LENGTH_LONG,
                ).show()
            }
            KnownTexturePacks.SourceKind.DIRECT_ARCHIVE -> {
                confirmAndInstall(
                    activity = activity,
                    titleIdHex = titleIdHex,
                    packName = pack.name,
                    author = pack.author,
                    sizeLabel = pack.sizeLabel,
                    approxBytes = pack.approxBytes,
                    urls = pack.urls,
                    expectedMd5 = "",
                    onChanged = onChanged,
                )
            }
            KnownTexturePacks.SourceKind.GAMEBANANA_MOD -> {
                val modId = pack.gbModId ?: return
                resolveGameBananaMod(activity, titleIdHex, modId, pack.name, pack.author, pack.pageUrl, onChanged)
            }
        }
    }

    private fun showGameBananaSearch(
        activity: Activity,
        titleIdHex: String,
        titleName: String,
        onChanged: () -> Unit,
    ) {
        val gbId = KnownTexturePacks.gbGameIdFor(titleIdHex)
        if (gbId != null) {
            runGameBananaSearch(activity, titleIdHex, "", titleName, onChanged)
            return
        }
        val input = EditText(activity).apply {
            setText(titleName)
            hint = "Game name on GameBanana..."
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
        }
        AlertDialog.Builder(activity)
            .setTitle("Search GameBanana")
            .setView(input)
            .setPositiveButton("Search") { _, _ ->
                runGameBananaSearch(activity, titleIdHex, input.text.toString().trim(), titleName, onChanged)
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun runGameBananaSearch(
        activity: Activity,
        titleIdHex: String,
        query: String,
        titleName: String,
        onChanged: () -> Unit,
    ) {
        val progress = showSimpleWait(activity, "Searching GameBanana", "Fetching texture packs for $titleName…")
        io.execute {
            val res = runCatching { TexturePackManager.searchGameBananaMods(titleIdHex, query) }
            activity.runOnUiThread {
                if (!progress.isShowing) return@runOnUiThread
                progress.dismiss()
                val mods = res.getOrElse { e ->
                    Toast.makeText(activity, "GameBanana error: ${e.message}", Toast.LENGTH_LONG).show()
                    return@runOnUiThread
                }
                if (mods.isEmpty()) {
                    Toast.makeText(activity, "No texture packs found on GameBanana.", Toast.LENGTH_LONG).show()
                    return@runOnUiThread
                }
                val labels = mods.take(25).map { m ->
                    val meta = listOf(m.author, m.category).filter { it.isNotBlank() }.joinToString(" • ")
                    if (meta.isBlank()) m.name else "${m.name}\n$meta"
                }.toTypedArray()
                AlertDialog.Builder(activity)
                    .setTitle("GameBanana Packs ($titleName)")
                    .setItems(labels) { _, which ->
                        val mod = mods[which]
                        resolveGameBananaMod(
                            activity,
                            titleIdHex,
                            mod.id,
                            mod.name,
                            mod.author,
                            "https://gamebanana.com/mods/${mod.id}",
                            onChanged,
                        )
                    }
                    .setNegativeButton("Close", null)
                    .show()
            }
        }
    }

    private fun resolveGameBananaMod(
        activity: Activity,
        titleIdHex: String,
        modId: Long,
        packName: String,
        author: String,
        fallbackPageUrl: String,
        onChanged: () -> Unit,
    ) {
        val wait = showSimpleWait(activity, packName, "Checking files on GameBanana…")
        io.execute {
            val res = runCatching { TexturePackManager.fetchGameBananaFiles(modId) }
            activity.runOnUiThread {
                if (!wait.isShowing) return@runOnUiThread
                wait.dismiss()
                val (files, alts) = res.getOrElse { e ->
                    Toast.makeText(activity, "Could not fetch mod files: ${e.message}", Toast.LENGTH_LONG).show()
                    return@runOnUiThread
                }
                when {
                    files.size == 1 -> {
                        val f = files[0]
                        confirmAndInstall(
                            activity,
                            titleIdHex,
                            packName,
                            author,
                            Formatter.formatShortFileSize(activity, f.size),
                            f.size,
                            listOf(f.downloadUrl),
                            f.md5,
                            onChanged,
                        )
                    }
                    files.size > 1 -> {
                        val labels = files.map { "${it.name} (${Formatter.formatShortFileSize(activity, it.size)})" }.toTypedArray()
                        AlertDialog.Builder(activity)
                            .setTitle(packName)
                            .setItems(labels) { _, which ->
                                val f = files[which]
                                confirmAndInstall(
                                    activity,
                                    titleIdHex,
                                    packName,
                                    author,
                                    Formatter.formatShortFileSize(activity, f.size),
                                    f.size,
                                    listOf(f.downloadUrl),
                                    f.md5,
                                    onChanged,
                                )
                            }
                            .setNegativeButton("Cancel", null)
                            .show()
                    }
                    alts.isNotEmpty() -> {
                        val labels = alts.map { it.first }.toTypedArray()
                        AlertDialog.Builder(activity)
                            .setTitle("$packName (External Link)")
                            .setItems(labels) { _, which -> openBrowser(activity, alts[which].second) }
                            .setNegativeButton("Close", null)
                            .show()
                    }
                    else -> {
                        Toast.makeText(activity, "No direct .zip/.7z archive; opening mod page.", Toast.LENGTH_LONG).show()
                        openBrowser(activity, fallbackPageUrl)
                    }
                }
            }
        }
    }

    private fun confirmAndInstall(
        activity: Activity,
        titleIdHex: String,
        packName: String,
        author: String,
        sizeLabel: String,
        approxBytes: Long,
        urls: List<String>,
        expectedMd5: String,
        onChanged: () -> Unit,
    ) {
        val freeBytes = activity.filesDir.usableSpace
        if (approxBytes > 0 && freeBytes < approxBytes * 2) {
            Toast.makeText(
                activity,
                "Not enough free space (need ~${Formatter.formatShortFileSize(activity, approxBytes * 2)}, have ${Formatter.formatShortFileSize(activity, freeBytes)}).",
                Toast.LENGTH_LONG,
            ).show()
            return
        }
        AlertDialog.Builder(activity)
            .setTitle("Install HD Texture Pack?")
            .setMessage(
                "$packName\nby $author\nDownload size: $sizeLabel\n\n" +
                    "Installs directly into Zakuro's active texture folder for $titleIdHex.",
            )
            .setPositiveButton("Download & Install") { _, _ ->
                runDownloadInstall(activity, titleIdHex, packName, author, urls, expectedMd5, onChanged)
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun runDownloadInstall(
        activity: Activity,
        titleIdHex: String,
        packName: String,
        author: String,
        urls: List<String>,
        expectedMd5: String,
        onChanged: () -> Unit,
    ) {
        val cancelled = AtomicBoolean(false)
        val box = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            val p = CalamansiTheme.dp(activity, 20)
            setPadding(p, p, p, p)
        }
        val statusTv = TextView(activity).apply {
            text = "Connecting…"
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
            textSize = 13f
            maxLines = 2
            ellipsize = TextUtils.TruncateAt.END
        }
        val bar = ProgressBar(activity, null, android.R.attr.progressBarStyleHorizontal).apply {
            max = 100
            progress = 0
            progressDrawable = CalamansiTheme.makeHorizontalProgressDrawable(activity)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                CalamansiTheme.dp(activity, 8),
            ).apply { topMargin = CalamansiTheme.dp(activity, 12) }
        }
        box.addView(statusTv)
        box.addView(bar)

        val dlg = AlertDialog.Builder(activity)
            .setTitle("Installing $packName")
            .setView(box)
            .setCancelable(false)
            .setNegativeButton("Cancel") { _, _ -> cancelled.set(true) }
            .show()

        io.execute {
            val res = runCatching {
                TexturePackManager.downloadAndInstall(
                    context = activity,
                    titleIdHex = titleIdHex,
                    urls = urls,
                    packName = packName,
                    author = author,
                    expectedMd5 = expectedMd5,
                    cancelled = { cancelled.get() },
                ) { pct, msg ->
                    activity.runOnUiThread {
                        if (dlg.isShowing) {
                            bar.progress = pct
                            statusTv.text = msg
                        }
                    }
                }
            }
            activity.runOnUiThread {
                if (dlg.isShowing) dlg.dismiss()
                res.onSuccess { info ->
                    val extra = if (info.pngCount == 0 && info.unsupportedCount > 0) {
                        " (Note: archive contains DDS/KTX; Zakuro loads PNG textures.)"
                    } else {
                        ""
                    }
                    Toast.makeText(
                        activity,
                        "Installed ${info.packName}: ${info.pngCount} PNG textures ready!$extra",
                        Toast.LENGTH_LONG,
                    ).show()
                    onChanged()
                }.onFailure { err ->
                    if (!cancelled.get()) {
                        Toast.makeText(activity, "Texture pack install failed: ${err.message}", Toast.LENGTH_LONG).show()
                    }
                }
            }
        }
    }

    private fun showDownloadedArchivesPicker(
        activity: Activity,
        titleIdHex: String,
        titleName: String,
        mergeIntoExisting: Boolean,
        onChanged: () -> Unit,
    ) {
        val archives = TexturePackManager.findDownloadedArchives()
        if (archives.isEmpty()) {
            Toast.makeText(
                activity,
                "No .zip / .7z files found in Downloads or Textures folders. Use Browse Storage instead.",
                Toast.LENGTH_LONG,
            ).show()
            return
        }
        val labels = archives.map { f ->
            "${f.name} (${Formatter.formatShortFileSize(activity, f.length())})\n${f.parentFile?.name ?: ""}"
        }.toTypedArray()
        AlertDialog.Builder(activity)
            .setTitle("Import .zip / .7z for $titleName")
            .setItems(labels) { _, which ->
                installLocalFileWithProgress(
                    activity = activity,
                    titleIdHex = titleIdHex,
                    file = archives[which],
                    mergeIntoExisting = mergeIntoExisting,
                    onChanged = onChanged,
                )
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    /**
     * Imports a .zip/.7z from a SAF Uri completely off the main thread (copies to cache with live progress if needed,
     * auto-detects 3DS Title ID when [titleIdHex] is null, and installs into Zakuro's data/mods/<TID>/textures).
     */
    fun installUriWithProgress(
        activity: Activity,
        uri: Uri,
        directPath: String?,
        titleIdHex: String?,
        mergeIntoExisting: Boolean,
        knownTitles: List<Pair<String, String>>,
        onChanged: () -> Unit,
    ) {
        val direct = directPath?.let { File(it) }?.takeIf { it.isFile }
        if (direct != null && !titleIdHex.isNullOrBlank()) {
            installLocalFileWithProgress(
                activity = activity,
                titleIdHex = titleIdHex,
                file = direct,
                mergeIntoExisting = mergeIntoExisting,
                onChanged = onChanged,
            )
            return
        }

        val cancelled = AtomicBoolean(false)
        val box = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            val p = CalamansiTheme.dp(activity, 20)
            setPadding(p, p, p, p)
        }
        val statusTv = TextView(activity).apply {
            text = if (direct != null) "Inspecting ${direct.name}…" else "Reading selected archive…"
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
            textSize = 13f
        }
        val bar = ProgressBar(activity, null, android.R.attr.progressBarStyleHorizontal).apply {
            max = 100
            progress = 0
            progressDrawable = CalamansiTheme.makeHorizontalProgressDrawable(activity)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                CalamansiTheme.dp(activity, 8),
            ).apply { topMargin = CalamansiTheme.dp(activity, 12) }
        }
        box.addView(statusTv)
        box.addView(bar)

        val dlg = AlertDialog.Builder(activity)
            .setTitle("Importing Texture Pack (.zip / .7z)")
            .setView(box)
            .setCancelable(false)
            .setNegativeButton("Cancel") { _, _ -> cancelled.set(true) }
            .show()

        io.execute {
            var tempToDelete: File? = null
            try {
                val (archiveFile, displayName) = if (direct != null) {
                    direct to direct.name
                } else {
                    TexturePackManager.copyUriToCache(
                        context = activity,
                        uri = uri,
                        cancelled = { cancelled.get() },
                    ) { pct, msg ->
                        activity.runOnUiThread {
                            if (dlg.isShowing) {
                                bar.progress = (pct * 45 / 100).coerceIn(0, 45)
                                statusTv.text = msg
                            }
                        }
                    }.also { tempToDelete = it.first }
                }

                // Resolve target Title ID (explicit, or auto-detected from filename / archive paths)
                val entries = TexturePackManager.listArchiveEntries(archiveFile)
                val targetTid = titleIdHex?.takeIf { it.isNotBlank() }
                    ?: TexturePackManager.detectTitleId(displayName, entries)

                if (targetTid == null) {
                    // Ask user which game in the library this ZIP belongs to (keeping staged file until chosen!)
                    val staged = archiveFile
                    val deleteAfter = tempToDelete != null
                    tempToDelete = null
                    activity.runOnUiThread {
                        if (dlg.isShowing) dlg.dismiss()
                        if (knownTitles.isEmpty()) {
                            if (deleteAfter) staged.delete()
                            Toast.makeText(activity, "Could not detect 3DS Title ID in $displayName.", Toast.LENGTH_LONG).show()
                            return@runOnUiThread
                        }
                        val labels = knownTitles.map { "${it.second} (${it.first})" }.toTypedArray()
                        AlertDialog.Builder(activity)
                            .setTitle("Which game is $displayName for?")
                            .setItems(labels) { _, which ->
                                val chosenTid = knownTitles[which].first
                                installLocalFileWithProgress(
                                    activity = activity,
                                    titleIdHex = chosenTid,
                                    file = staged,
                                    displayName = displayName.substringBeforeLast('.'),
                                    mergeIntoExisting = mergeIntoExisting,
                                    deleteFileAfter = deleteAfter,
                                    onChanged = onChanged,
                                )
                            }
                            .setOnCancelListener { if (deleteAfter) staged.delete() }
                            .setNegativeButton("Cancel") { _, _ -> if (deleteAfter) staged.delete() }
                            .show()
                    }
                    return@execute
                }

                val info = TexturePackManager.installLocalArchive(
                    context = activity,
                    titleIdHex = targetTid,
                    archive = archiveFile,
                    packName = displayName.substringBeforeLast('.'),
                    author = "Local Import",
                    mergeIntoExisting = mergeIntoExisting,
                    overwrite = { askOverwrite(activity, it, cancelled) },
                    cancelled = { cancelled.get() },
                ) { pct, msg ->
                    activity.runOnUiThread {
                        if (dlg.isShowing) {
                            bar.progress = (45 + pct * 55 / 100).coerceIn(45, 100)
                            statusTv.text = msg
                        }
                    }
                }
                activity.runOnUiThread {
                    if (dlg.isShowing) dlg.dismiss()
                    val matchedName = knownTitles.firstOrNull { it.first.equals(targetTid, ignoreCase = true) }?.second ?: targetTid
                    Toast.makeText(
                        activity,
                        "Imported ${info.pngCount} PNG textures for $matchedName!",
                        Toast.LENGTH_LONG,
                    ).show()
                    onChanged()
                }
            } catch (t: Throwable) {
                activity.runOnUiThread {
                    if (dlg.isShowing) dlg.dismiss()
                    if (!cancelled.get()) {
                        Toast.makeText(activity, "Texture archive import failed: ${t.message}", Toast.LENGTH_LONG).show()
                    }
                }
            } finally {
                tempToDelete?.delete()
            }
        }
    }

    fun installLocalFileWithProgress(
        activity: Activity,
        titleIdHex: String,
        file: File,
        mergeIntoExisting: Boolean = false,
        displayName: String = file.nameWithoutExtension,
        deleteFileAfter: Boolean = false,
        onChanged: () -> Unit,
    ) {
        val cancelled = AtomicBoolean(false)
        val box = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            val p = CalamansiTheme.dp(activity, 20)
            setPadding(p, p, p, p)
        }
        val statusTv = TextView(activity).apply {
            text = "Inspecting ${file.name}…"
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
            textSize = 13f
        }
        val bar = ProgressBar(activity, null, android.R.attr.progressBarStyleHorizontal).apply {
            max = 100
            progress = 0
            progressDrawable = CalamansiTheme.makeHorizontalProgressDrawable(activity)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                CalamansiTheme.dp(activity, 8),
            ).apply { topMargin = CalamansiTheme.dp(activity, 12) }
        }
        box.addView(statusTv)
        box.addView(bar)

        val dlg = AlertDialog.Builder(activity)
            .setTitle(if (mergeIntoExisting) "Merging ${file.name}" else "Importing ${file.name}")
            .setView(box)
            .setCancelable(false)
            .setNegativeButton("Cancel") { _, _ -> cancelled.set(true) }
            .show()

        io.execute {
            val res = runCatching {
                TexturePackManager.installLocalArchive(
                    context = activity,
                    titleIdHex = titleIdHex,
                    archive = file,
                    packName = displayName,
                    author = "Local Import",
                    mergeIntoExisting = mergeIntoExisting,
                    overwrite = { askOverwrite(activity, it, cancelled) },
                    cancelled = { cancelled.get() },
                ) { pct, msg ->
                    activity.runOnUiThread {
                        if (dlg.isShowing) {
                            bar.progress = pct
                            statusTv.text = msg
                        }
                    }
                }
            }
            if (deleteFileAfter) file.delete()
            activity.runOnUiThread {
                if (dlg.isShowing) dlg.dismiss()
                res.onSuccess { info ->
                    val verb = if (mergeIntoExisting) "Merged" else "Imported"
                    Toast.makeText(activity, "$verb ${info.pngCount} PNG textures!", Toast.LENGTH_LONG).show()
                    onChanged()
                }.onFailure { err ->
                    if (!cancelled.get()) {
                        Toast.makeText(activity, "Import failed: ${err.message}", Toast.LENGTH_LONG).show()
                    }
                }
            }
        }
    }

    /** Asks, from the installing thread, what to do with textures the pack has already; null when dismissed. */
    private fun askOverwrite(activity: Activity, clashes: Int, cancelled: AtomicBoolean): Boolean? {
        val answered = CountDownLatch(1)
        var answer: Boolean? = null
        activity.runOnUiThread {
            if (activity.isFinishing || activity.isDestroyed) return@runOnUiThread answered.countDown()
            AlertDialog.Builder(activity)
                .setTitle("Textures already in the pack")
                .setMessage("$clashes of the new textures are for ones the installed pack has already. Use the new ones, or keep the pack's?")
                .setPositiveButton("Overwrite") { _, _ -> answer = true }
                .setNegativeButton("Skip those") { _, _ -> answer = false }
                .setNeutralButton("Cancel", null)
                .setOnDismissListener { answered.countDown() }
                .show()
        }
        // a window that goes with its activity says nothing of it
        while (!answered.await(1, TimeUnit.SECONDS)) if (activity.isDestroyed) break
        if (answer == null) cancelled.set(true)
        return answer
    }

    private fun showSimpleWait(activity: Activity, title: String, msg: String): AlertDialog {
        return AlertDialog.Builder(activity)
            .setTitle(title)
            .setMessage(msg)
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun openBrowser(activity: Activity, url: String) {
        if (url.isBlank()) return
        runCatching {
            activity.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)))
        }.onFailure {
            Toast.makeText(activity, "Open $url in your browser.", Toast.LENGTH_LONG).show()
        }
    }
}
