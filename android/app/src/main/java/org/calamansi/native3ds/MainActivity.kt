package org.calamansi.native3ds

import android.app.AlertDialog
import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.provider.Settings
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.Executors

/**
 * Peanuts-Native-style Build & Play launcher for standalone AOT-recompiled Nintendo 3DS titles.
 */
class MainActivity : AppCompatActivity() {

    private val bgExecutor = Executors.newSingleThreadExecutor()
    private lateinit var cardsContainer: LinearLayout
    private lateinit var driverStatusView: TextView
    private lateinit var storageBanner: LinearLayout

    private val prefs by lazy { getSharedPreferences("calamansi_native_prefs", Context.MODE_PRIVATE) }

    private var pickingForTitleId: String? = null
    private val openDocLauncher = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
        val tid = pickingForTitleId ?: return@registerForActivityResult
        if (uri != null) {
            val resolved = resolveUriToPath(uri)
            if (resolved != null) {
                prefs.edit().putString("dump_$tid", resolved).apply()
                refreshUi()
            } else {
                Toast.makeText(this, "Could not resolve file path; enter path manually.", Toast.LENGTH_LONG).show()
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.parseColor("#0E1016"))
            setPadding(dp(20), dp(16), dp(20), dp(16))
        }

        // Top Header Bar
        val header = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = dp(12) }
        }
        val titleCol = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        titleCol.addView(TextView(this).apply {
            text = "Calamansi Native"
            setTextColor(Color.WHITE)
            textSize = 22f
            typeface = Typeface.DEFAULT_BOLD
        })
        titleCol.addView(TextView(this).apply {
            text = "Static AOT ARMv6K -> AArch64 • Direct 3x Vulkan • Zero-Stutter Build & Play"
            setTextColor(Color.parseColor("#94A3B8"))
            textSize = 12f
        })
        driverStatusView = TextView(this).apply {
            setTextColor(Color.parseColor("#4DD0E1"))
            textSize = 11f
            setPadding(0, dp(2), 0, 0)
        }
        titleCol.addView(driverStatusView)
        header.addView(titleCol)

        header.addView(makeActionButton("GPU Driver", "#1E293B", "#4DD0E1") {
            showDriverDialog()
        })
        root.addView(header)

        // Storage permission banner (for direct access to /storage/*/Roms/n3ds/*.cci)
        storageBanner = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = roundRect("#2D1B18", "#FF7043", dp(10))
            setPadding(dp(12), dp(8), dp(12), dp(8))
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = dp(12) }
            addView(TextView(this@MainActivity).apply {
                text = "Grant All Files Access so Calamansi Native can read your .cci/.3ds dumps directly."
                setTextColor(Color.parseColor("#FFCCBC"))
                textSize = 12f
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
            })
            addView(makeActionButton("Grant", "#FF7043", "#FFFFFF") {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    startActivity(
                        Intent(
                            Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
                            Uri.parse("package:$packageName"),
                        )
                    )
                }
            })
        }
        root.addView(storageBanner)

        val scroll = ScrollView(this).apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                0,
                1f,
            )
        }
        cardsContainer = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
        }
        scroll.addView(cardsContainer)
        root.addView(scroll)

        setContentView(root)
        refreshUi()
    }

    override fun onResume() {
        super.onResume()
        refreshUi()
    }

    private fun hasStorageAccess(): Boolean {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            Environment.isExternalStorageManager()
        } else {
            true
        }
    }

    private fun buildDirFor(titleIdHex: String): File = File(File(filesDir, "builds"), titleIdHex)
    private fun saveRootDir(): File = File(filesDir, "saves")

    private fun activeDriverPath(): String = prefs.getString("custom_driver_path", "") ?: ""

    private fun readBundledKeys(titleIdHex: String): String {
        return try {
            assets.open("games/$titleIdHex/vk_pipelines.keys").bufferedReader().use { it.readText() }
        } catch (_: Exception) {
            ""
        }
    }

    private fun autoDiscoverDump(titleIdHex: String, nameHint: String): String? {
        val saved = prefs.getString("dump_$titleIdHex", null)
        if (!saved.isNullOrBlank() && File(saved).isFile) {
            return saved
        }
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
        val token = nameHint.split(" ", ":").firstOrNull { it.length >= 4 }?.lowercase() ?: ""
        for (dir in roots) {
            val files = dir.listFiles() ?: continue
            for (f in files) {
                val n = f.name.lowercase()
                if (f.isFile && (n.endsWith(".cci") || n.endsWith(".3ds") || n.endsWith(".cxi"))) {
                    if (token.isNotEmpty() && n.contains(token)) {
                        prefs.edit().putString("dump_$titleIdHex", f.absolutePath).apply()
                        return f.absolutePath
                    }
                }
            }
        }
        return null
    }

    private fun refreshUi() {
        storageBanner.visibility = if (hasStorageAccess()) View.GONE else View.VISIBLE
        val drv = activeDriverPath()
        driverStatusView.text = if (drv.isNotBlank() && File(drv).isFile) {
            "GPU Driver: ${File(drv).name}"
        } else {
            "GPU Driver: System Vulkan (Adreno)"
        }

        cardsContainer.removeAllViews()
        val arr = try {
            JSONArray(NativeBridge.nativeGetSupportedTitlesJson())
        } catch (_: Exception) {
            JSONArray()
        }
        for (i in 0 until arr.length()) {
            val obj = arr.getJSONObject(i)
            cardsContainer.addView(buildTitleCard(obj))
        }
    }

    private fun buildTitleCard(profile: JSONObject): View {
        val tid = profile.getString("title_id_hex")
        val name = profile.getString("name")
        val productCode = profile.getString("product_code")
        val statusLabel = profile.getString("status")
        val defaultScale = profile.optInt("default_res_scale", 3)
        val defaultSwap = profile.optBoolean("default_swap_screen", false)

        val buildDir = buildDirFor(tid)
        val manifestStr = NativeBridge.nativeGetBuildManifestJson(buildDir.absolutePath)
        val manifest = if (manifestStr.isNotBlank()) try { JSONObject(manifestStr) } catch (_: Exception) { null } else null
        val isBuilt = manifest != null && File(buildDir, "recomp.a64").isFile

        val dumpPath = autoDiscoverDump(tid, name)
            ?: manifest?.optString("dump_path", "")?.takeIf { it.isNotBlank() }
            ?: ""

        var resScale = prefs.getInt("scale_$tid", defaultScale).coerceIn(1, 4)
        var swapScreens = prefs.getBoolean("swap_$tid", defaultSwap)

        val card = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = roundRect("#161B26", if (isBuilt) "#2DD4BF" else "#334155", dp(14))
            setPadding(dp(16), dp(14), dp(16), dp(14))
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = dp(14) }
        }

        // Top Row: Title + Badge
        val topRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        val titleBlock = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        titleBlock.addView(TextView(this).apply {
            text = name
            setTextColor(Color.WHITE)
            textSize = 18f
            typeface = Typeface.DEFAULT_BOLD
        })
        titleBlock.addView(TextView(this).apply {
            text = "$productCode • $tid • $statusLabel"
            setTextColor(Color.parseColor("#94A3B8"))
            textSize = 12f
        })
        topRow.addView(titleBlock)

        topRow.addView(TextView(this).apply {
            text = if (isBuilt) "BUILT • READY" else "NOT BUILT"
            setTextColor(if (isBuilt) Color.parseColor("#042F2E") else Color.parseColor("#E2E8F0"))
            textSize = 11f
            typeface = Typeface.DEFAULT_BOLD
            background = roundRect(if (isBuilt) "#2DD4BF" else "#334155", null, dp(8))
            setPadding(dp(10), dp(4), dp(10), dp(4))
        })
        card.addView(topRow)

        // Dump path line
        card.addView(TextView(this).apply {
            text = if (dumpPath.isNotBlank()) "Dump: $dumpPath" else "Dump: Not selected (tap Pick Dump)"
            setTextColor(if (dumpPath.isNotBlank()) Color.parseColor("#CBD5E1") else Color.parseColor("#FCA5A5"))
            textSize = 11.5f
            setPadding(0, dp(8), 0, dp(4))
        })

        // Built telemetry line
        val telemetryView = TextView(this).apply {
            setTextColor(Color.parseColor("#4DD0E1"))
            textSize = 12f
            setPadding(0, dp(2), 0, dp(8))
            text = if (manifest != null) {
                val aot = manifest.optJSONObject("aot")
                val cov = aot?.optDouble("coverage_pct", 0.0) ?: 0.0
                val lifted = aot?.optInt("lifted_arm_insns", 0) ?: 0
                val vfp = aot?.optInt("lifted_vfp_insns", 0) ?: 0
                val a64Mb = (aot?.optLong("a64_bytes", 0L) ?: 0L) / (1024.0 * 1024.0)
                val pipes = manifest.optInt("vk_prewarmed_pipelines", 0)
                String.format(
                    "Native AOT %.1f%% (%d ARM32 + %d VFPv2 ops, %.1f MiB recomp.a64) • %d Vulkan pipelines pre-warmed",
                    cov, lifted, vfp, a64Mb, pipes
                )
            } else {
                "Build compiles ARMv6K + VFPv2 to native AArch64 & pre-warms 3x Vulkan pipelines once."
            }
        }
        card.addView(telemetryView)

        // Progress bar (shown while building)
        val progressBar = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            max = 100
            progress = 0
            visibility = View.GONE
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                dp(8),
            ).apply { bottomMargin = dp(4) }
        }
        val progressText = TextView(this).apply {
            setTextColor(Color.parseColor("#FDE68A"))
            textSize = 11.5f
            visibility = View.GONE
            setPadding(0, 0, 0, dp(8))
        }
        card.addView(progressBar)
        card.addView(progressText)

        // Options row: 1x / 2x / 3x / 4x + Swap Screens
        val optRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = dp(10) }
        }
        optRow.addView(TextView(this).apply {
            text = "Resolution:"
            setTextColor(Color.parseColor("#CBD5E1"))
            textSize = 12f
            setPadding(0, 0, dp(8), 0)
        })
        val scaleButtons = mutableListOf<Button>()
        lateinit var playBtn: Button
        for (s in 1..4) {
            val b = Button(this).apply {
                text = "${s}x"
                isAllCaps = false
                textSize = 12f
                minWidth = 0
                minimumWidth = dp(44)
                minHeight = 0
                minimumHeight = dp(32)
                setPadding(dp(10), dp(4), dp(10), dp(4))
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                ).apply { rightMargin = dp(6) }
            }
            scaleButtons.add(b)
            optRow.addView(b)
        }
        fun updateScalePills() {
            for (idx in 0 until scaleButtons.size) {
                val active = (idx + 1) == resScale
                scaleButtons[idx].background = roundRect(if (active) "#FF7043" else "#1E293B", null, dp(8))
                scaleButtons[idx].setTextColor(if (active) Color.WHITE else Color.parseColor("#CBD5E1"))
            }
            playBtn.text = "Play (${resScale}x)"
        }
        for (idx in scaleButtons.indices) {
            scaleButtons[idx].setOnClickListener {
                resScale = idx + 1
                prefs.edit().putInt("scale_$tid", resScale).apply()
                updateScalePills()
            }
        }

        val swapBtn = Button(this).apply {
            isAllCaps = false
            textSize = 12f
            minHeight = 0
            minimumHeight = dp(32)
            setPadding(dp(12), dp(4), dp(12), dp(4))
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { leftMargin = dp(8) }
        }
        fun updateSwapPill() {
            swapBtn.text = if (swapScreens) "Swap Screens: ON" else "Swap Screens: OFF"
            swapBtn.background = roundRect(if (swapScreens) "#0284C7" else "#1E293B", null, dp(8))
            swapBtn.setTextColor(Color.WHITE)
        }
        swapBtn.setOnClickListener {
            swapScreens = !swapScreens
            prefs.edit().putBoolean("swap_$tid", swapScreens).apply()
            updateSwapPill()
        }
        updateSwapPill()
        optRow.addView(swapBtn)
        card.addView(optRow)

        // Action Buttons Row: Pick Dump | Build / Rebuild | Play (3x)
        val btnRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }

        btnRow.addView(makeActionButton("Pick Dump", "#1E293B", "#E2E8F0") {
            showPickDumpDialog(tid, dumpPath)
        }.apply {
            (layoutParams as LinearLayout.LayoutParams).rightMargin = dp(8)
        })

        lateinit var buildBtn: Button
        buildBtn = makeActionButton(if (isBuilt) "Rebuild" else "Build", "#F59E0B", "#111827") {
            if (dumpPath.isBlank() || !File(dumpPath).isFile) {
                Toast.makeText(this, "Pick your decrypted .cci/.3ds dump first.", Toast.LENGTH_SHORT).show()
                showPickDumpDialog(tid, dumpPath)
                return@makeActionButton
            }
            buildBtn.isEnabled = false
            playBtn.isEnabled = false
            progressBar.visibility = View.VISIBLE
            progressText.visibility = View.VISIBLE
            progressBar.progress = 5
            progressText.text = "Starting native AOT build..."

            val drv = activeDriverPath()
            val bundledKeys = readBundledKeys(tid)
            bgExecutor.execute {
                val resJson = NativeBridge.nativeBuildTitle(
                    dumpPath,
                    buildDir.absolutePath,
                    drv,
                    bundledKeys,
                    object : BuildProgressCallback {
                        override fun onProgress(pct: Int, message: String) {
                            runOnUiThread {
                                progressBar.progress = pct.coerceIn(0, 100)
                                progressText.text = message
                            }
                        }
                    },
                )
                runOnUiThread {
                    val parsed = try { JSONObject(resJson) } catch (_: Exception) { null }
                    val err = parsed?.optString("error", "") ?: "Unknown build error"
                    if (err.isNotBlank()) {
                        Toast.makeText(this, "Build failed: $err", Toast.LENGTH_LONG).show()
                        buildBtn.isEnabled = true
                        progressText.text = "Error: $err"
                    } else {
                        Toast.makeText(this, "Native build ready! Tap Play (${resScale}x).", Toast.LENGTH_SHORT).show()
                        refreshUi()
                    }
                }
            }
        }.apply {
            (layoutParams as LinearLayout.LayoutParams).rightMargin = dp(8)
        }
        btnRow.addView(buildBtn)

        playBtn = makeActionButton("Play (${resScale}x)", if (isBuilt) "#10B981" else "#334155", "#FFFFFF") {
            val intent = Intent(this, GameActivity::class.java).apply {
                putExtra("title_id", tid)
                putExtra("title_name", name)
                putExtra("build_dir", buildDir.absolutePath)
                putExtra("save_root", saveRootDir().absolutePath)
                putExtra("custom_driver", activeDriverPath())
                putExtra("res_scale", resScale)
                putExtra("swap_screens", swapScreens)
                putExtra("bundled_keys", readBundledKeys(tid))
            }
            startActivity(intent)
        }.apply {
            isEnabled = isBuilt
            alpha = if (isBuilt) 1f else 0.45f
        }
        updateScalePills()
        btnRow.addView(playBtn)

        card.addView(btnRow)
        return card
    }

    private fun showPickDumpDialog(tid: String, currentPath: String) {
        val input = EditText(this).apply {
            setText(currentPath)
            hint = "/storage/.../Roms/n3ds/Castlevania....cci"
            setTextColor(Color.WHITE)
        }
        AlertDialog.Builder(this)
            .setTitle("Select Decrypted 3DS Dump (.cci / .3ds)")
            .setView(input)
            .setPositiveButton("Use Path") { _, _ ->
                val p = input.text.toString().trim()
                if (p.isNotEmpty() && File(p).isFile) {
                    prefs.edit().putString("dump_$tid", p).apply()
                    refreshUi()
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

    private fun showDriverDialog() {
        val installed = GpuDriverDownloader.listInstalled(this)
        val labels = mutableListOf("System Vulkan (Default)", "Download Turnip / Adreno Driver (GitHub)...")
        for (f in installed) {
            labels.add("Installed: ${f.name}")
        }
        AlertDialog.Builder(this)
            .setTitle("Vulkan GPU Driver")
            .setItems(labels.toTypedArray()) { _, which ->
                when (which) {
                    0 -> {
                        prefs.edit().putString("custom_driver_path", "").apply()
                        refreshUi()
                    }
                    1 -> {
                        GpuDriverDownloader.showDownloadDialog(this) { installed ->
                            prefs.edit().putString("custom_driver_path", installed.zipFile.absolutePath).apply()
                            refreshUi()
                        }
                    }
                    else -> {
                        val file = installed[which - 2]
                        prefs.edit().putString("custom_driver_path", file.absolutePath).apply()
                        refreshUi()
                    }
                }
            }
            .setNegativeButton("Close", null)
            .show()
    }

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

    private fun makeActionButton(label: String, bgHex: String, fgHex: String, onClick: () -> Unit): Button {
        return Button(this).apply {
            text = label
            isAllCaps = false
            textSize = 13f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(Color.parseColor(fgHex))
            background = roundRect(bgHex, null, dp(10))
            setPadding(dp(16), dp(8), dp(16), dp(8))
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            )
            setOnClickListener { onClick() }
        }
    }

    private fun roundRect(fillHex: String, strokeHex: String?, radiusPx: Int): GradientDrawable {
        return GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = radiusPx.toFloat()
            setColor(Color.parseColor(fillHex))
            if (strokeHex != null) {
                setStroke(dp(1), Color.parseColor(strokeHex))
            }
        }
    }

    private fun dp(v: Int): Int = (v * resources.displayMetrics.density).toInt()
}
