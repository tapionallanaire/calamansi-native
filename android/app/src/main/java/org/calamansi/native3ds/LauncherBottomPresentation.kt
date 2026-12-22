package org.calamansi.native3ds

import android.app.Presentation
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Typeface
import android.os.Bundle
import android.text.TextUtils
import android.view.Display
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import java.util.Locale

/**
 * Peanuts-Native-style companion Presentation for AYN Thor's bottom OLED ("Screen-2") while
 * browsing the Calamansi Native launcher on the top screen.
 *
 * Non-focusable (FLAG_NOT_FOCUSABLE) so bottom-screen taps never steal gamepad focus from Screen-1,
 * system-brightness synced via BottomDisplayHelper.BrightnessFollower, and cleanly hidden on onStop().
 */
class LauncherBottomPresentation(
    outer: Context,
    display: Display,
    private val host: Host,
) : Presentation(outer, display) {

    data class Snapshot(
        val tid: String,
        val name: String,
        val productCode: String,
        val statusLabel: String,
        val isBuilt: Boolean,
        val outdated: String,
        val hasDump: Boolean,
        val dumpFileName: String,
        val libSizeMb: Double,
        val generatedFiles: Int,
        val vertexShaders: Int,
        val buildSecs: Double,
        val resScale: Int,
        val swapScreens: Boolean,
        val icon: Bitmap?,
        val activeBuildName: String?,
        val activeBuildTid: String?,
        val activeBuildPct: Int,
        val activeBuildMsg: String,
        val activeBuildFailed: Boolean,
        val readyCount: Int,
        val onSdCount: Int,
        val totalCount: Int,
        val saveSyncText: String,
        val saveSyncConnected: Boolean,
        val driverLabel: String,
    )

    interface Host {
        fun onBottomPlay(tid: String)
        fun onBottomBuild(tid: String)
        fun onBottomCancelBuild()
        fun onBottomDetails(tid: String)
        fun onBottomTextures(tid: String)
        fun onBottomScaleChanged(tid: String, scale: Int)
        fun onBottomSwapToggled(tid: String)
        fun onBottomSaveSync()
        fun onBottomScreensOff()
        fun onBottomRescan()
    }

    private var brightnessFollower: BottomDisplayHelper.BrightnessFollower? = null
    private var bgView: CalamansiBackgroundView? = null
    private var syncPill: TextView? = null
    private var statsPill: TextView? = null
    private var heroIcon: ImageView? = null
    private var heroMonogram: TextView? = null
    private var heroTitle: TextView? = null
    private var heroMeta: TextView? = null
    private var heroBadge: TextView? = null
    private var heroDetails: TextView? = null

    private var buildBox: LinearLayout? = null
    private var buildTitle: TextView? = null
    private var buildMsg: TextView? = null
    private var buildPct: TextView? = null
    private var buildBar: ProgressBar? = null
    private var buildCancelBtn: TextView? = null

    private var controlsBox: LinearLayout? = null
    private val scalePills = mutableListOf<TextView>()
    private var swapToggleBtn: TextView? = null

    private var primaryActionBtn: TextView? = null
    private var detailsActionBtn: TextView? = null
    private var screensOffBtn: TextView? = null

    private var latest: Snapshot? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        org.calamansi.native3ds.ui.Themes.apply(context)
        window?.addFlags(
            WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON
                or WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE,
        )
        brightnessFollower = BottomDisplayHelper.BrightnessFollower(context, window).also { it.attach() }

        val root = FrameLayout(context).apply {
            setBackgroundColor(CalamansiTheme.BG)
        }

        // Drifting calamansi grove background (tappable to pop citrus!)
        bgView = CalamansiBackgroundView(context).apply {
            onPop = { CalamansiTheme.tick(this) }
        }
        root.addView(
            bgView,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            ),
        )

        val outerCol = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            val px = CalamansiTheme.dp(context, 18)
            val py = CalamansiTheme.dp(context, 14)
            setPadding(px, py, px, py)
            setOnTouchListener { _, ev ->
                if (ev.action == MotionEvent.ACTION_DOWN) bgView?.popAt(ev.rawX, ev.rawY)
                false
            }
        }

        // Top companion status strip
        val topStrip = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = CalamansiTheme.dp(context, 12) }
        }

        val brandCol = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        brandCol.addView(TextView(context).apply {
            text = "CALAMANSI COMPANION"
            setTextColor(CalamansiTheme.LIME_BRIGHT)
            textSize = 11.5f
            typeface = Typeface.DEFAULT_BOLD
            letterSpacing = 0.08f
        })
        statsPill = TextView(context).apply {
            text = "Dual-Screen OLED • Touch Controls"
            setTextColor(CalamansiTheme.TEXT_SECONDARY)
            textSize = 11f
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
        }
        brandCol.addView(statsPill)
        topStrip.addView(brandCol)

        syncPill = CalamansiTheme.pillButton(
            context,
            "Save Sync: Off",
            CalamansiTheme.SURFACE_ELEVATED,
            CalamansiTheme.SKY,
            CalamansiTheme.STROKE,
            12,
        ) {
            host.onBottomSaveSync()
        }.apply {
            textSize = 11.5f
            setPadding(
                CalamansiTheme.dp(context, 12),
                CalamansiTheme.dp(context, 7),
                CalamansiTheme.dp(context, 12),
                CalamansiTheme.dp(context, 7),
            )
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { rightMargin = CalamansiTheme.dp(context, 8) }
        }
        topStrip.addView(syncPill)

        screensOffBtn = CalamansiTheme.pillButton(
            context,
            "Screens Off",
            CalamansiTheme.SURFACE_ELEVATED,
            CalamansiTheme.TEXT_PRIMARY,
            CalamansiTheme.STROKE,
            12,
        ) {
            host.onBottomScreensOff()
        }.apply {
            textSize = 11.5f
            setPadding(
                CalamansiTheme.dp(context, 12),
                CalamansiTheme.dp(context, 7),
                CalamansiTheme.dp(context, 12),
                CalamansiTheme.dp(context, 7),
            )
        }
        topStrip.addView(screensOffBtn)
        outerCol.addView(topStrip)

        // Middle scrollable hero & build/settings area
        val scroll = ScrollView(context).apply {
            isFillViewport = true
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                0,
                1f,
            )
        }
        val body = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
        }

        // Active build progress banner (shown only while compiling)
        val bBox = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            background = CalamansiTheme.roundRect(
                context,
                CalamansiTheme.SURFACE_ELEVATED,
                CalamansiTheme.LIME,
                16,
                2,
            )
            val p = CalamansiTheme.dp(context, 14)
            setPadding(p, p, p, p)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = CalamansiTheme.dp(context, 12) }
            visibility = View.GONE
        }
        val bHead = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        val bTextCol = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        buildTitle = TextView(context).apply {
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
            textSize = 14.5f
            typeface = Typeface.DEFAULT_BOLD
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
        }
        buildMsg = TextView(context).apply {
            setTextColor(CalamansiTheme.TEXT_SECONDARY)
            textSize = 11.5f
            maxLines = 3
            ellipsize = TextUtils.TruncateAt.END
        }
        bTextCol.addView(buildTitle)
        bTextCol.addView(buildMsg)
        bHead.addView(bTextCol)

        buildPct = CalamansiTheme.badge(
            context,
            "0%",
            CalamansiTheme.CITRUS_GOLD_SOFT,
            CalamansiTheme.CITRUS_GOLD,
            CalamansiTheme.CITRUS_GOLD,
        ).apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { rightMargin = CalamansiTheme.dp(context, 8) }
        }
        bHead.addView(buildPct)

        buildCancelBtn = CalamansiTheme.pillButton(
            context,
            "Cancel",
            CalamansiTheme.CORAL_SOFT,
            CalamansiTheme.CORAL,
            CalamansiTheme.CORAL,
            10,
        ) {
            host.onBottomCancelBuild()
        }.apply {
            textSize = 11.5f
            setPadding(
                CalamansiTheme.dp(context, 10),
                CalamansiTheme.dp(context, 6),
                CalamansiTheme.dp(context, 10),
                CalamansiTheme.dp(context, 6),
            )
        }
        bHead.addView(buildCancelBtn)
        bBox.addView(bHead)

        buildBar = ProgressBar(context, null, android.R.attr.progressBarStyleHorizontal).apply {
            max = 100
            progress = 0
            progressDrawable = CalamansiTheme.makeHorizontalProgressDrawable(context)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                CalamansiTheme.dp(context, 8),
            ).apply { topMargin = CalamansiTheme.dp(context, 10) }
        }
        bBox.addView(buildBar)
        buildBox = bBox
        body.addView(bBox)

        // Hero Focused-Game Card
        val heroCard = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            background = CalamansiTheme.roundRect(
                context,
                CalamansiTheme.SURFACE,
                CalamansiTheme.STROKE,
                18,
                1,
            )
            val p = CalamansiTheme.dp(context, 16)
            setPadding(p, p, p, p)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = CalamansiTheme.dp(context, 12) }
        }

        val heroTop = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }

        val artSize = CalamansiTheme.dp(context, 86)
        val artFrame = FrameLayout(context).apply {
            background = CalamansiTheme.roundRect(
                context,
                CalamansiTheme.SURFACE_ELEVATED,
                CalamansiTheme.STROKE,
                16,
                1,
            )
            layoutParams = LinearLayout.LayoutParams(artSize, artSize).apply {
                rightMargin = CalamansiTheme.dp(context, 14)
            }
        }
        heroMonogram = TextView(context).apply {
            text = "3DS"
            textSize = 24f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(CalamansiTheme.LIME_BRIGHT)
            gravity = Gravity.CENTER
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
        }
        artFrame.addView(heroMonogram)
        heroIcon = ImageView(context).apply {
            scaleType = ImageView.ScaleType.FIT_CENTER
            val pad = CalamansiTheme.dp(context, 6)
            setPadding(pad, pad, pad, pad)
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
        }
        artFrame.addView(heroIcon)
        heroTop.addView(artFrame)

        val heroText = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        val titleRow = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        heroTitle = TextView(context).apply {
            text = "Select a 3DS Title"
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
            textSize = 18f
            typeface = Typeface.DEFAULT_BOLD
            maxLines = 2
            ellipsize = TextUtils.TruncateAt.END
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
                rightMargin = CalamansiTheme.dp(context, 8)
            }
        }
        titleRow.addView(heroTitle)
        heroBadge = CalamansiTheme.badge(
            context,
            "READY",
            CalamansiTheme.EMERALD,
            CalamansiTheme.ON_EMERALD,
        )
        titleRow.addView(heroBadge)
        heroText.addView(titleRow)

        heroMeta = TextView(context).apply {
            text = "Use D-Pad on Top Screen or tap quick controls below"
            setTextColor(CalamansiTheme.TEXT_SECONDARY)
            textSize = 12f
            setPadding(0, CalamansiTheme.dp(context, 4), 0, 0)
        }
        heroText.addView(heroMeta)

        heroDetails = TextView(context).apply {
            text = ""
            setTextColor(CalamansiTheme.LIME_BRIGHT)
            textSize = 12f
            setPadding(0, CalamansiTheme.dp(context, 6), 0, 0)
        }
        heroText.addView(heroDetails)
        heroTop.addView(heroText)
        heroCard.addView(heroTop)

        // Quick Resolution + Swap controls inside the Hero Card
        val ctrlBox = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, CalamansiTheme.dp(context, 14), 0, 0)
        }
        ctrlBox.addView(TextView(context).apply {
            text = "QUICK RESOLUTION & DUAL-SCREEN"
            setTextColor(CalamansiTheme.LIME)
            textSize = 10.5f
            typeface = Typeface.DEFAULT_BOLD
            letterSpacing = 0.08f
            setPadding(0, 0, 0, CalamansiTheme.dp(context, 6))
        })

        val ctrlRow = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        scalePills.clear()
        val labels = arrayOf("1×", "2×", "3×", "4×")
        for (i in labels.indices) {
            val scale = i + 1
            val pill = TextView(context).apply {
                text = labels[i]
                textSize = 12.5f
                typeface = Typeface.DEFAULT_BOLD
                gravity = Gravity.CENTER
                isClickable = true
                setPadding(
                    CalamansiTheme.dp(context, 6),
                    CalamansiTheme.dp(context, 9),
                    CalamansiTheme.dp(context, 6),
                    CalamansiTheme.dp(context, 9),
                )
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
                    rightMargin = CalamansiTheme.dp(context, 6)
                }
                setOnClickListener {
                    CalamansiTheme.tick(it)
                    latest?.let { snap -> host.onBottomScaleChanged(snap.tid, scale) }
                }
            }
            scalePills.add(pill)
            ctrlRow.addView(pill)
        }

        swapToggleBtn = TextView(context).apply {
            text = "Swap: Off"
            textSize = 12f
            typeface = Typeface.DEFAULT_BOLD
            gravity = Gravity.CENTER
            isClickable = true
            setPadding(
                CalamansiTheme.dp(context, 12),
                CalamansiTheme.dp(context, 9),
                CalamansiTheme.dp(context, 12),
                CalamansiTheme.dp(context, 9),
            )
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            )
            setOnClickListener {
                CalamansiTheme.tick(it)
                latest?.let { snap -> host.onBottomSwapToggled(snap.tid) }
            }
        }
        ctrlRow.addView(swapToggleBtn)
        ctrlBox.addView(ctrlRow)
        controlsBox = ctrlBox
        heroCard.addView(ctrlBox)
        body.addView(heroCard)

        scroll.addView(body)
        outerCol.addView(scroll)

        // Bottom thumb-friendly Quick-Action Dock
        val dock = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = CalamansiTheme.dp(context, 8) }
        }

        primaryActionBtn = CalamansiTheme.pillButton(
            context,
            "Play (2×)",
            CalamansiTheme.EMERALD,
            CalamansiTheme.ON_EMERALD,
            null,
            14,
        ) {
            val snap = latest ?: return@pillButton
            if (snap.isBuilt) host.onBottomPlay(snap.tid) else host.onBottomBuild(snap.tid)
        }.apply {
            textSize = 14f
            setPadding(
                CalamansiTheme.dp(context, 16),
                CalamansiTheme.dp(context, 12),
                CalamansiTheme.dp(context, 16),
                CalamansiTheme.dp(context, 12),
            )
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1.5f).apply {
                rightMargin = CalamansiTheme.dp(context, 8)
            }
        }
        dock.addView(primaryActionBtn)

        detailsActionBtn = CalamansiTheme.pillButton(
            context,
            "Details",
            CalamansiTheme.SURFACE_ELEVATED,
            CalamansiTheme.TEXT_PRIMARY,
            CalamansiTheme.STROKE,
            14,
        ) {
            latest?.let { host.onBottomDetails(it.tid) }
        }.apply {
            textSize = 13f
            setPadding(
                CalamansiTheme.dp(context, 14),
                CalamansiTheme.dp(context, 12),
                CalamansiTheme.dp(context, 14),
                CalamansiTheme.dp(context, 12),
            )
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
                rightMargin = CalamansiTheme.dp(context, 8)
            }
        }
        dock.addView(detailsActionBtn)

        dock.addView(
            CalamansiTheme.pillButton(
                context,
                "Textures",
                CalamansiTheme.SURFACE_ELEVATED,
                CalamansiTheme.LIME_BRIGHT,
                CalamansiTheme.STROKE,
                14,
            ) {
                latest?.let { host.onBottomTextures(it.tid) }
            }.apply {
                textSize = 13f
                setPadding(
                    CalamansiTheme.dp(context, 12),
                    CalamansiTheme.dp(context, 12),
                    CalamansiTheme.dp(context, 12),
                    CalamansiTheme.dp(context, 12),
                )
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
                    rightMargin = CalamansiTheme.dp(context, 8)
                }
            },
        )

        dock.addView(
            CalamansiTheme.pillButton(
                context,
                "Rescan",
                CalamansiTheme.SURFACE_ELEVATED,
                CalamansiTheme.TEXT_SECONDARY,
                CalamansiTheme.STROKE,
                14,
            ) {
                host.onBottomRescan()
            }.apply {
                textSize = 13f
                setPadding(
                    CalamansiTheme.dp(context, 12),
                    CalamansiTheme.dp(context, 12),
                    CalamansiTheme.dp(context, 12),
                    CalamansiTheme.dp(context, 12),
                )
            },
        )
        outerCol.addView(dock)

        root.addView(
            outerCol,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            ),
        )
        setContentView(root)
        latest?.let { render(it) }
    }

    override fun onStart() {
        super.onStart()
        bgView?.setRunning(true)
        brightnessFollower?.attach()
    }

    override fun onStop() {
        bgView?.setRunning(false)
        brightnessFollower?.detach()
        super.onStop()
    }

    fun update(snapshot: Snapshot) {
        latest = snapshot
        if (heroTitle != null) render(snapshot)
    }

    fun updateLiveBuildProgress(pct: Int, message: String) {
        buildBar?.progress = pct.coerceIn(0, 100)
        buildPct?.text = "${pct.coerceIn(0, 100)}%"
        buildMsg?.text = message
    }

    private fun render(s: Snapshot) {
        statsPill?.text = "${s.readyCount} Ready • ${s.onSdCount} On SD • ${s.driverLabel}"

        syncPill?.apply {
            text = s.saveSyncText
            val fg = if (s.saveSyncConnected) CalamansiTheme.LIME_BRIGHT else CalamansiTheme.SKY
            setTextColor(fg)
        }

        // Active build card
        val hasBuild = s.activeBuildName != null
        buildBox?.visibility = if (hasBuild) View.VISIBLE else View.GONE
        if (hasBuild) {
            buildTitle?.text = if (s.activeBuildFailed) "Build Failed: ${s.activeBuildName}" else "Building ${s.activeBuildName}"
            buildMsg?.text = s.activeBuildMsg
            buildMsg?.setTextColor(if (s.activeBuildFailed) CalamansiTheme.CORAL else CalamansiTheme.TEXT_SECONDARY)
            buildPct?.text = "${s.activeBuildPct}%"
            buildBar?.progress = s.activeBuildPct
            buildCancelBtn?.text = if (s.activeBuildFailed) "Dismiss" else "Cancel"
        }

        // Hero title card
        heroTitle?.text = s.name
        heroMeta?.text = "${s.productCode.ifBlank { "3DS" }} • ${s.tid} • ${s.statusLabel}"
        if (s.icon != null) {
            heroIcon?.setImageBitmap(s.icon)
            heroIcon?.visibility = View.VISIBLE
            heroMonogram?.visibility = View.GONE
        } else {
            heroIcon?.visibility = View.GONE
            heroMonogram?.visibility = View.VISIBLE
            heroMonogram?.text = s.name.split(" ").filter { it.isNotBlank() }.take(2)
                .joinToString("") { it.first().uppercase() }.ifBlank { "3DS" }
        }

        val isThisBuilding = s.activeBuildTid == s.tid && !s.activeBuildFailed
        val (badgeText, badgeBg, badgeFg) = when {
            isThisBuilding -> Triple("${s.activeBuildPct}%", CalamansiTheme.CITRUS_GOLD, CalamansiTheme.ON_GOLD)
            s.isBuilt -> Triple("READY", CalamansiTheme.EMERALD, CalamansiTheme.ON_EMERALD)
            s.outdated.isNotBlank() -> Triple("REBUILD", CalamansiTheme.CORAL_SOFT, CalamansiTheme.CORAL)
            s.hasDump -> Triple("ON SD", CalamansiTheme.CITRUS_GOLD_SOFT, CalamansiTheme.CITRUS_GOLD)
            else -> Triple("NO DUMP", CalamansiTheme.SURFACE_PRESSED, CalamansiTheme.TEXT_MUTED)
        }
        heroBadge?.apply {
            text = badgeText
            setTextColor(badgeFg)
            background = CalamansiTheme.roundRect(context, badgeBg, null, 99, 1)
        }

        heroDetails?.text = when {
            s.isBuilt -> String.format(
                Locale.US,
                "%.1f MiB native arm64 .so • %d C units • %d VS • built in %.0fs",
                s.libSizeMb, s.generatedFiles, s.vertexShaders, s.buildSecs,
            )
            s.outdated.isNotBlank() -> s.outdated.replaceFirstChar { it.uppercase() }
            s.hasDump -> "ROM ready: ${s.dumpFileName}"
            else -> "Select a decrypted .cci / .3ds dump to build natively on-device"
        }
        heroDetails?.setTextColor(if (s.isBuilt) CalamansiTheme.LIME_BRIGHT else CalamansiTheme.TEXT_SECONDARY)

        for (i in scalePills.indices) {
            val active = (i + 1) == s.resScale
            scalePills[i].background = CalamansiTheme.roundRect(
                context,
                if (active) CalamansiTheme.LIME else CalamansiTheme.SURFACE_ELEVATED,
                if (active) CalamansiTheme.LIME_BRIGHT else CalamansiTheme.STROKE,
                10,
                1,
            )
            scalePills[i].setTextColor(if (active) CalamansiTheme.ON_LIME else CalamansiTheme.TEXT_PRIMARY)
        }

        swapToggleBtn?.apply {
            text = if (s.swapScreens) "Swap: On" else "Swap: Off"
            background = CalamansiTheme.roundRect(
                context,
                if (s.swapScreens) CalamansiTheme.SKY_SOFT else CalamansiTheme.SURFACE_ELEVATED,
                if (s.swapScreens) CalamansiTheme.SKY else CalamansiTheme.STROKE,
                10,
                1,
            )
            setTextColor(if (s.swapScreens) CalamansiTheme.SKY else CalamansiTheme.TEXT_PRIMARY)
        }

        primaryActionBtn?.apply {
            when {
                s.isBuilt -> {
                    text = "Play (${s.resScale}×)"
                    setTextColor(CalamansiTheme.ON_EMERALD)
                    background = CalamansiTheme.roundRect(context, CalamansiTheme.EMERALD, null, 14, 1)
                    isEnabled = true
                    alpha = 1f
                }
                s.hasDump -> {
                    text = if (s.outdated.isNotBlank()) "Rebuild On-Device" else "Build On-Device"
                    setTextColor(CalamansiTheme.ON_GOLD)
                    background = CalamansiTheme.roundRect(context, CalamansiTheme.CITRUS_GOLD, null, 14, 1)
                    isEnabled = true
                    alpha = 1f
                }
                else -> {
                    text = "Pick Dump"
                    setTextColor(CalamansiTheme.TEXT_PRIMARY)
                    background = CalamansiTheme.roundRect(context, CalamansiTheme.SURFACE_ELEVATED, CalamansiTheme.STROKE, 14, 1)
                    isEnabled = true
                    alpha = 0.85f
                }
            }
        }
    }
}
