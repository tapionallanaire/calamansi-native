package org.calamansi.native3ds

import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Typeface
import android.view.Gravity
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import androidx.activity.ComponentActivity
import org.calamansi.native3ds.content.GameKey
import org.json.JSONObject

/**
 * Peanuts-caliber slide-in in-game overlay panel for Calamansi Native.
 * Slides from the right over the running 3DS title in five tabs:
 *   Performance | Display | Controls | General | Game
 * Full gamepad navigation: D-pad/left stick moves focus, L1/R1 switches tabs,
 * A (Nintendo B / Enter) activates, B (Nintendo A / Back) closes.
 */
class SidePanel(
    private val act: ComponentActivity,
    private val host: Host,
) : FrameLayout(act) {

    interface Host {
        fun titleName(): String
        fun titleId(): String
        fun driverLabel(): String
        fun saveRoot(): String
        fun isDualScreen(): Boolean
        fun isBottomDimmed(): Boolean
        fun setBottomDimmed(dimmed: Boolean)
        fun texturePackStatus(): String
        fun saveSyncStatus(): String
        fun stateRows(close: () -> Unit): List<View>
        fun isPaused(): Boolean
        fun setPaused(paused: Boolean)
        fun currentResScale(): Int
        fun setResScale(scale: Int)
        fun isHalfResBottom(): Boolean
        fun setHalfResBottom(on: Boolean)
        fun currentAntiAliasing(): Int // 0=Off, 1=FXAA, 2=FXAA High, 3=Sharp, 4=Pixels
        fun setAntiAliasing(mode: Int)
        fun isSwapScreens(): Boolean
        fun toggleScreens()
        fun screens(): ScreenSettings
        fun setScreens(settings: ScreenSettings)
        fun currentHudMode(): Int // 0=Full, 1=Compact, 2=Hidden, 3=Graph
        fun setHudMode(mode: Int)
        fun pace(): PaceControls
        fun paceChanged()
        fun deviceStatus(): DeviceStatus
        fun readStats(): JSONObject?
        fun releaseGameInputs()
        fun controlsChanged()
        fun restartGame(clearShaders: Boolean)
        fun appActions(): Set<AppAction>
        fun recalibrateMotion()
        fun editTouchControls()
        fun frameGenerationChanged()
        fun exitGame()
    }

    companion object {
        private const val DETECT_THOR = -1
        private val TAB_NAMES = arrayOf("Performance", "Display", "Controls", "General", "Game")
        private const val TAB_PERF = 0
        private const val TAB_DISPLAY = 1
        private const val TAB_CONTROLS = 2
        private const val TAB_GENERAL = 3
        private const val TAB_GAME = 4
    }

    private val sheet: LinearLayout
    private val tabBar: LinearLayout
    private val bodyBox: LinearLayout
    private val scroll: ScrollView
    private var open = false
    private var activeTab = TAB_PERF
    private var stickHeldDir = 0
    private val prefs get() = appPrefs(act)

    /** Waiting for a key: [DETECT_THOR] for the one-press auto-map, else the 3DS bit or [AppAction.target] to rebind. */
    private var capture: Int? = null

    /** A trigger just bound by its axis: its key, if it sends one too, is the same press. */
    private var boundByAxis: Int? = null

    // Live Performance readout views updated every 500ms while open
    private var fpsVal: TextView? = null
    private var frameVal: TextView? = null
    private var aotVal: TextView? = null
    private var audioVal: TextView? = null
    private var shaderVal: TextView? = null
    private var picturesVal: TextView? = null
    private var worstVal: TextView? = null
    private var deviceVal: TextView? = null

    private val liveTicker = object : Runnable {
        override fun run() {
            if (!open) return
            refreshLiveStats()
            postDelayed(this, 500L)
        }
    }

    init {
        val scrim = View(act).apply {
            setBackgroundColor(0x78000000)
            setOnClickListener { close() }
        }
        addView(scrim, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))

        val panelWidth = panelWidth(act.resources.displayMetrics.widthPixels)

        sheet = LinearLayout(act).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(CalamansiTheme.PANEL_BG)
            elevation = CalamansiTheme.dpF(act, 16f)
        }

        // Top Title + Close header
        val header = LinearLayout(act).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(CalamansiTheme.PANEL_TABS)
            setPadding(
                CalamansiTheme.dp(act, 16),
                CalamansiTheme.dp(act, 12),
                CalamansiTheme.dp(act, 12),
                CalamansiTheme.dp(act, 10),
            )
        }
        val titleCol = LinearLayout(act).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        titleCol.addView(TextView(act).apply {
            text = host.titleName()
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
            textSize = 15f
            typeface = Typeface.DEFAULT_BOLD
            maxLines = 1
        })
        titleCol.addView(TextView(act).apply {
            text = "Calamansi Native • L1/R1 switch tabs • B close"
            setTextColor(CalamansiTheme.TEXT_SECONDARY)
            textSize = 11f
        })
        header.addView(titleCol)
        header.addView(
            CalamansiTheme.pillButton(
                act,
                "✕",
                CalamansiTheme.SURFACE_ELEVATED,
                CalamansiTheme.TEXT_PRIMARY,
                CalamansiTheme.STROKE,
                10,
            ) { close() }
        )
        sheet.addView(header, LinearLayout.LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))

        tabBar = LinearLayout(act).apply {
            orientation = LinearLayout.HORIZONTAL
            setBackgroundColor(CalamansiTheme.PANEL_TABS)
            setPadding(
                CalamansiTheme.dp(act, 10),
                0,
                CalamansiTheme.dp(act, 10),
                CalamansiTheme.dp(act, 8),
            )
        }
        sheet.addView(tabBar, LinearLayout.LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))

        // Subtle divider
        sheet.addView(
            View(act).apply { setBackgroundColor(CalamansiTheme.STROKE) },
            LinearLayout.LayoutParams(LayoutParams.MATCH_PARENT, CalamansiTheme.dp(act, 1).coerceAtLeast(1)),
        )

        bodyBox = LinearLayout(act).apply {
            orientation = LinearLayout.VERTICAL
            val p = CalamansiTheme.dp(act, 16)
            setPadding(p, p, p, p)
        }
        scroll = ScrollView(act).apply {
            isFillViewport = true
            addView(bodyBox)
        }
        sheet.addView(scroll, LinearLayout.LayoutParams(LayoutParams.MATCH_PARENT, 0, 1f))

        addView(sheet, LayoutParams(panelWidth, LayoutParams.MATCH_PARENT, Gravity.END))
        visibility = GONE
    }

    private fun panelWidth(width: Int): Int = (width * 0.44f)
        .toInt()
        .coerceIn(CalamansiTheme.dp(act, 320), CalamansiTheme.dp(act, 460))
        .coerceAtMost(width)

    /** The window may have turned since the sheet was made. */
    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        sheet.layoutParams.width = panelWidth(MeasureSpec.getSize(widthMeasureSpec))
        super.onMeasure(widthMeasureSpec, heightMeasureSpec)
    }

    /** The rows depend on the displays and the way the device is held. */
    fun displaysChanged() {
        if (open && capture == null) rebuildKeepFocus()
    }

    fun isOpen(): Boolean = open

    fun toggle() {
        if (open) close() else open()
    }

    fun open() {
        if (open) return
        open = true
        host.releaseGameInputs()
        rebuild()
        visibility = VISIBLE
        val w = sheet.layoutParams.width.toFloat()
        sheet.translationX = w
        sheet.animate().translationX(0f).setDuration(180L).start()
        post { focusFirstControl() }
        removeCallbacks(liveTicker)
        post(liveTicker)
    }

    fun close() {
        if (!open) return
        open = false
        capture = null
        removeCallbacks(liveTicker)
        val w = sheet.layoutParams.width.toFloat()
        sheet.animate()
            .translationX(w)
            .setDuration(150L)
            .withEndAction { if (!open) visibility = GONE }
            .start()
    }

    fun handleKeyEvent(ev: KeyEvent): Boolean {
        if (!open) return false
        val code = ev.keyCode
        val back = code == KeyEvent.KEYCODE_BACK || code == KeyEvent.KEYCODE_ESCAPE
        val cap = capture
        if (cap != null) {
            // Act on a fresh press only: the release of the key that opened capture must not count.
            if (ev.action != KeyEvent.ACTION_DOWN || ev.repeatCount != 0) return true
            when {
                back -> {}
                cap == DETECT_THOR -> {
                    if (code != KeyEvent.KEYCODE_BUTTON_A && code != KeyEvent.KEYCODE_BUTTON_B) return true
                    // The RIGHT face button sends BUTTON_A in Nintendo mode, BUTTON_B in Xbox mode.
                    Controls.applyThor(prefs, host.titleId(), nintendo = code == KeyEvent.KEYCODE_BUTTON_A)
                }
                Controls.isFixed(code) -> return true
                else -> Controls.rebind(prefs, host.titleId(), cap, code)
            }
            captured()
            return true
        }
        if (code == boundByAxis) return true
        if (back) {
            if (ev.action == KeyEvent.ACTION_DOWN && ev.repeatCount == 0) close()
            return true
        }
        if (ev.action != KeyEvent.ACTION_DOWN) return true
        val direction = code in KeyEvent.KEYCODE_DPAD_UP..KeyEvent.KEYCODE_DPAD_RIGHT
        // Only the D-pad repeats: a button still held from before must not confirm or close again.
        if (ev.repeatCount != 0 && !direction) return true

        // Confirm and close follow the mapped 3DS A / 3DS B, so the panel works in either Thor mode.
        val map = Controls.load(prefs, host.titleId())
        val confirms = code == KeyEvent.KEYCODE_BUTTON_A && Controls.keyFor(map, 0) == null
        when (if (confirms) 0 else map[code]) {
            1, AppAction.PANEL.target -> {
                close()
                return true
            }
            0 -> {
                val cur = findFocus()
                if (cur != null && cur.isClickable) cur.performClick() else focusFirstControl()
                return true
            }
            10 -> {
                // 3DS X clears the focused binding, as a long press on it does
                findFocus()?.takeIf { it.isLongClickable }?.performLongClick()
                return true
            }
        }
        return when (code) {
            KeyEvent.KEYCODE_BUTTON_L1 -> {
                switchTab((activeTab + TAB_NAMES.size - 1) % TAB_NAMES.size)
                true
            }
            KeyEvent.KEYCODE_BUTTON_R1 -> {
                switchTab((activeTab + 1) % TAB_NAMES.size)
                true
            }
            KeyEvent.KEYCODE_DPAD_UP -> {
                moveFocus(View.FOCUS_UP)
                true
            }
            KeyEvent.KEYCODE_DPAD_DOWN -> {
                moveFocus(View.FOCUS_DOWN)
                true
            }
            KeyEvent.KEYCODE_DPAD_LEFT -> {
                moveFocus(View.FOCUS_LEFT)
                true
            }
            KeyEvent.KEYCODE_DPAD_RIGHT -> {
                moveFocus(View.FOCUS_RIGHT)
                true
            }
            else -> true
        }
    }

    fun handleMotionEvent(ev: MotionEvent): Boolean {
        if (!open) return false
        if (ev.action != MotionEvent.ACTION_MOVE) return true
        val trigger = PadAxes(ev).trigger()
        val cap = capture
        if (cap != null) {
            if (cap != DETECT_THOR && trigger != null) {
                Controls.rebind(prefs, host.titleId(), cap, trigger)
                boundByAxis = trigger
                captured()
            }
            return true
        }
        if (trigger == null) boundByAxis = null
        val hx = ev.getAxisValue(MotionEvent.AXIS_HAT_X)
        val hy = ev.getAxisValue(MotionEvent.AXIS_HAT_Y)
        val lx = ev.getAxisValue(MotionEvent.AXIS_X)
        val ly = ev.getAxisValue(MotionEvent.AXIS_Y)
        val dir = when {
            hy < -0.6f || ly < -0.65f -> View.FOCUS_UP
            hy > 0.6f || ly > 0.65f -> View.FOCUS_DOWN
            hx < -0.6f || lx < -0.65f -> View.FOCUS_LEFT
            hx > 0.6f || lx > 0.65f -> View.FOCUS_RIGHT
            else -> 0
        }
        if (dir != stickHeldDir) {
            stickHeldDir = dir
            if (dir != 0) moveFocus(dir)
        }
        return true
    }

    private fun captured() {
        capture = null
        host.controlsChanged()
        rebuildKeepFocus()
    }

    private fun moveFocus(direction: Int) {
        val cur = findFocus()
        val next = cur?.focusSearch(direction)
        if (next != null && isDescendant(next)) {
            next.requestFocus()
        } else {
            focusFirstControl()
        }
    }

    private fun isDescendant(v: View): Boolean {
        var p = v.parent
        while (p != null) {
            if (p === this) return true
            p = p.parent
        }
        return false
    }

    private fun focusFirstControl() {
        fun findFirst(vg: ViewGroup): View? {
            for (i in 0 until vg.childCount) {
                val c = vg.getChildAt(i)
                if (c.visibility == VISIBLE && c.isFocusable) return c
                if (c is ViewGroup) findFirst(c)?.let { return it }
            }
            return null
        }
        findFirst(bodyBox)?.requestFocus()
    }

    private fun switchTab(idx: Int) {
        activeTab = idx
        capture = null
        CalamansiTheme.tick(this)
        rebuild()
        post { focusFirstControl() }
    }

    private fun rebuild() {
        renderTabs()
        bodyBox.removeAllViews()
        fpsVal = null
        frameVal = null
        aotVal = null
        audioVal = null
        shaderVal = null
        picturesVal = null
        worstVal = null
        deviceVal = null

        when (activeTab) {
            TAB_PERF -> {
                buildPerfTab()
                buildNextStartRows()
            }
            TAB_DISPLAY -> buildDisplayTab()
            TAB_CONTROLS -> buildControlsTab()
            TAB_GENERAL -> buildGeneralTab()
            TAB_GAME -> buildGameTab()
        }
        refreshLiveStats()
    }

    private fun renderTabs() {
        tabBar.removeAllViews()
        for (i in TAB_NAMES.indices) {
            val selected = i == activeTab
            val tv = TextView(act).apply {
                text = TAB_NAMES[i]
                textSize = 11f
                maxLines = 1
                typeface = if (selected) Typeface.DEFAULT_BOLD else Typeface.DEFAULT
                gravity = Gravity.CENTER
                setTextColor(if (selected) CalamansiTheme.ON_LIME else CalamansiTheme.TEXT_SECONDARY)
                background = CalamansiTheme.roundRect(
                    act,
                    if (selected) CalamansiTheme.LIME else CalamansiTheme.SURFACE,
                    if (selected) CalamansiTheme.LIME_BRIGHT else CalamansiTheme.STROKE_SOFT,
                    10,
                    1,
                )
                setPadding(
                    CalamansiTheme.dp(act, 4),
                    CalamansiTheme.dp(act, 7),
                    CalamansiTheme.dp(act, 4),
                    CalamansiTheme.dp(act, 7),
                )
                val weight = if (i == TAB_PERF) 1.32f else 1f
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, weight).apply {
                    val m = CalamansiTheme.dp(act, 2)
                    setMargins(m, 0, m, 0)
                }
                setOnClickListener { switchTab(i) }
            }
            tabBar.addView(tv)
        }
    }

    private fun sectionHeader(label: String): TextView = TextView(act).apply {
        text = label.uppercase()
        setTextColor(CalamansiTheme.LIME)
        textSize = 11f
        typeface = Typeface.DEFAULT_BOLD
        letterSpacing = 0.08f
        setPadding(0, CalamansiTheme.dp(act, 6), 0, CalamansiTheme.dp(act, 8))
    }

    private fun metricCard(label: String, initialValue: String): Pair<LinearLayout, TextView> {
        val card = LinearLayout(act).apply {
            orientation = LinearLayout.VERTICAL
            background = CalamansiTheme.roundRect(act, CalamansiTheme.SURFACE_ELEVATED, CalamansiTheme.STROKE_SOFT, 12)
            setPadding(
                CalamansiTheme.dp(act, 12),
                CalamansiTheme.dp(act, 10),
                CalamansiTheme.dp(act, 12),
                CalamansiTheme.dp(act, 10),
            )
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
                val m = CalamansiTheme.dp(act, 4)
                setMargins(m, 0, m, CalamansiTheme.dp(act, 8))
            }
        }
        card.addView(TextView(act).apply {
            text = label
            setTextColor(CalamansiTheme.TEXT_SECONDARY)
            textSize = 10.5f
        })
        val valueView = TextView(act).apply {
            text = initialValue
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
            textSize = 15f
            typeface = Typeface.DEFAULT_BOLD
            setPadding(0, CalamansiTheme.dp(act, 2), 0, 0)
        }
        card.addView(valueView)
        return card to valueView
    }

    private fun buildPerfTab() {
        bodyBox.addView(sectionHeader("Live Telemetry"))

        val row1 = LinearLayout(act).apply { orientation = LinearLayout.HORIZONTAL }
        val (fpsC, fpsV) = metricCard("Game FPS", "--")
        val (frmC, frmV) = metricCard("Frame Time", "-- ms")
        fpsVal = fpsV
        frameVal = frmV
        row1.addView(fpsC)
        row1.addView(frmC)
        bodyBox.addView(row1)

        val row2 = LinearLayout(act).apply { orientation = LinearLayout.HORIZONTAL }
        val (aotC, aotV) = metricCard("AOT Native", "100.0%")
        val (shdC, shdV) = metricCard("Vulkan Shaders", "--")
        aotVal = aotV
        shaderVal = shdV
        row2.addView(aotC)
        row2.addView(shdC)
        bodyBox.addView(row2)

        val audRow = LinearLayout(act).apply { orientation = LinearLayout.HORIZONTAL }
        val (audC, audV) = metricCard("AAudio Sync (WSOLA)", "--")
        audioVal = audV
        audRow.addView(audC)
        bodyBox.addView(audRow)

        val picRow = LinearLayout(act).apply { orientation = LinearLayout.HORIZONTAL }
        val (picC, picV) = metricCard("Game / Distinct / Shown", "--")
        val (worstC, worstV) = metricCard("Worst Frame (p99)", "--")
        picturesVal = picV
        worstVal = worstV
        picRow.addView(picC)
        picRow.addView(worstC)
        bodyBox.addView(picRow)

        val devRow = LinearLayout(act).apply { orientation = LinearLayout.HORIZONTAL }
        val (devC, devV) = metricCard("Battery & Temperatures", "--")
        deviceVal = devV
        devRow.addView(devC)
        bodyBox.addView(devRow)

        bodyBox.addView(sectionHeader("Speed"))
        addPaceRows(
            bodyBox,
            act,
            host.pace(),
            rebuild = {
                host.paceChanged()
                rebuildKeepFocus()
            },
        )
        bodyBox.addView(sectionHeader("Sound"))
        SoundSettings.addRows(act, prefs, bodyBox) { rebuildKeepFocus() }

        bodyBox.addView(sectionHeader("Session Controls"))
        val pausedNow = host.isPaused()
        bodyBox.addView(
            CalamansiTheme.settingRow(
                act,
                if (pausedNow) "Resume Emulation" else "Pause Emulation",
                if (pausedNow) "Game thread is currently paused" else "Game stays live behind this panel",
                if (pausedNow) "PAUSED" else "LIVE",
            ) {
                host.setPaused(!host.isPaused())
                rebuild()
            }
        )

        val hudLabels = arrayOf("Full", "Compact", "Hidden", "Graph")
        val curHud = host.currentHudMode().coerceIn(0, 3)
        bodyBox.addView(
            CalamansiTheme.settingRow(
                act,
                "Performance HUD Overlay",
                "Cycle top-left live metrics pill",
                hudLabels[curHud],
            ) {
                host.setHudMode((curHud + 1) % 4)
                rebuild()
            }
        )

        val pokemonRows = PokemonOptions.rows(act, prefs, host.titleId(), host.readStats(), ::rebuildKeepFocus)
        if (pokemonRows.isNotEmpty()) {
            bodyBox.addView(sectionHeader("Pokemon"))
            pokemonRows.forEach(bodyBox::addView)
        }
    }

    private fun buildNextStartRows() {
        bodyBox.addView(sectionHeader("Next Start"))
        ShaderWarmup.addRows(act, prefs, host.titleId(), bodyBox)
    }

    private fun buildDisplayTab() {
        bodyBox.addView(sectionHeader("Vulkan Internal Resolution"))
        val curScale = host.currentResScale()
        val labels = arrayOf(
            "1× Native (400×240)" to "Lowest GPU load",
            "2× Crisp (800×480)" to "Recommended — locked 60 Hz on Adreno 740",
            "3× HD (1200×720)" to "Sharp 720p — lighter 3DS titles",
            "4× Ultra (1600×960)" to "Maximum clarity — heavy fragment load",
        )
        for (i in labels.indices) {
            val s = i + 1
            val active = s == curScale
            bodyBox.addView(
                CalamansiTheme.settingRow(
                    act,
                    labels[i].first,
                    labels[i].second,
                    if (active) "ACTIVE" else null,
                ) {
                    host.setResScale(s)
                    rebuild()
                }
            )
        }

        val halfBottom = host.isHalfResBottom()
        bodyBox.addView(
            CalamansiTheme.settingRow(
                act,
                "Half-Resolution Bottom Screen",
                "Lighter on the GPU at 2× and 4×, no change at 1× and 3×",
                if (halfBottom) "ON" else "OFF",
            ) {
                host.setHalfResBottom(!halfBottom)
                rebuild()
            }
        )

        bodyBox.addView(sectionHeader("Anti-Aliasing"))
        val curAa = host.currentAntiAliasing().coerceIn(0, 4)
        val aaOptions = arrayOf(
            "Off (Bilinear)" to "Native linear scaling with zero post-processing",
            "FXAA (Balanced)" to "Fast edge-directed anti-aliasing — smooths 3D jaggies",
            "FXAA High" to "Stronger sub-pixel edge search for ultra-smooth outlines",
            "Sharp-Bilinear" to "Crisp pixel-preserving edges for 2D/UI clarity",
            "Pixels" to "Every 3DS pixel a hard-edged square",
        )
        for (i in aaOptions.indices) {
            bodyBox.addView(
                CalamansiTheme.settingRow(
                    act,
                    aaOptions[i].first,
                    aaOptions[i].second,
                    if (i == curAa) "ACTIVE" else null,
                ) {
                    host.setAntiAliasing(i)
                    rebuild()
                },
            )
        }

        bodyBox.addView(sectionHeader("Frame Generation"))
        FrameGeneration.rows(act, host.titleId(), host::frameGenerationChanged, ::rebuildKeepFocus).forEach(bodyBox::addView)

        bodyBox.addView(sectionHeader("Screens"))
        val swapped = host.isSwapScreens()
        val upright = act.resources.configuration.orientation == Configuration.ORIENTATION_PORTRAIT
        val popup = !host.isDualScreen() && !upright && host.screens()[ScreenSettings.LAYOUT] == "one_screen"
        bodyBox.addView(
            CalamansiTheme.settingRow(
                act,
                if (popup) "Touch Screen" else "Swap Top & Bottom Screens",
                when {
                    host.isDualScreen() -> "Dual display active (AYN Thor external bottom screen)"
                    popup -> "Tap the top screen to open it and beside it to close it, or use the Touch button or L3. Most Pokemon games open it by themselves for menus"
                    else -> "Single display mode"
                },
                if (popup) (if (swapped) "OPEN" else "CLOSED") else if (swapped) "SWAPPED" else "NORMAL",
            ) {
                host.toggleScreens()
                rebuildKeepFocus()
            }
        )
        for ((option, offered) in ScreenSettings.rows(host.screens(), host.isDualScreen(), upright)) {
            bodyBox.addView(
                CalamansiTheme.settingRow(act, option.label, option.help, host.screens().name(option)) {
                    host.setScreens(host.screens().next(option, offered))
                    rebuildKeepFocus()
                },
            )
        }
        if (host.isDualScreen()) {
            val dimmed = host.isBottomDimmed()
            bodyBox.addView(
                CalamansiTheme.settingRow(
                    act,
                    "Bottom Screen OLED Dim",
                    "Lower Screen-2 brightness to minimum (syncs to system brightness when Off)",
                    if (dimmed) "DIMMED" else "AUTO",
                ) {
                    host.setBottomDimmed(!dimmed)
                    rebuild()
                }
            )
        }
        bodyBox.addView(sectionHeader("HD Texture Pack"))
        bodyBox.addView(
            CalamansiTheme.settingRow(
                act,
                "Active Pack",
                "Managed from the launcher Game Sheet (loaded at title start)",
                host.texturePackStatus(),
            ),
        )
    }

    private fun rebuildKeepFocus() {
        val i = findFocus()?.let { bodyBox.indexOfChild(it) } ?: -1
        rebuild()
        bodyBox.getChildAt(i)?.requestFocus() ?: post { focusFirstControl() }
    }

    private fun buildControlsTab() {
        val tab = ControlsTab(act, prefs, host, bodyBox, { bodyBox.addView(sectionHeader(it)) }, ::rebuildKeepFocus)
        tab.scope()
        bodyBox.addView(sectionHeader("AYN Thor"))
        val detecting = capture == DETECT_THOR
        bodyBox.addView(
            CalamansiTheme.settingRow(
                act,
                "Auto-map AYN Thor controls",
                if (detecting) "Press the RIGHT face button once • Back cancels"
                else "One press detects Nintendo or Xbox button mode and maps every button",
                if (detecting) "PRESS RIGHT" else Controls.layoutName(prefs, host.titleId())?.uppercase() ?: "XBOX (DEFAULT)",
            ) {
                capture = DETECT_THOR
                rebuildKeepFocus()
            },
        )

        bodyBox.addView(sectionHeader("Buttons"))
        val map = Controls.load(prefs, host.titleId())
        for ((label, bit) in Controls.BUTTONS) bindingRow("3DS $label", bit, map)
        tab.buttons()

        bodyBox.addView(sectionHeader("Shortcuts"))
        val actions = host.appActions()
        for (action in AppAction.entries) if (action in actions) bindingRow(action.label, action.target, map)

        tab.sticks()
        tab.motion()
        tab.touchControls()

        bodyBox.addView(sectionHeader("Fixed"))
        val mappings = listOf(
            "D-Pad" to "D-Pad = 3DS D-Pad",
            "Touchscreen" to "Bottom OLED = Direct 3DS Touch",
            "In-Game Side Panel" to "Back / Escape / Tap HUD Pill / Swipe in from a bottom-screen edge opens this panel",
        )
        for ((k, v) in mappings) {
            bodyBox.addView(CalamansiTheme.settingRow(act, k, v))
        }
    }

    private fun bindingRow(label: String, target: Int, map: Map<Int, Int>) {
        val waiting = capture == target
        val row = CalamansiTheme.settingRow(
            act,
            label,
            if (waiting) "Press a button to bind • Back cancels" else "Select, then press a button • X or a long press clears",
            if (waiting) "PRESS" else Controls.keyLabel(Controls.keyFor(map, target)),
        ) {
            capture = target
            rebuildKeepFocus()
        }
        row.setOnLongClickListener {
            CalamansiTheme.confirmHaptic(it)
            Controls.clear(prefs, host.titleId(), target)
            captured()
            true
        }
        bodyBox.addView(row)
    }

    private fun buildGeneralTab() {
        bodyBox.addView(sectionHeader("Save States"))
        host.stateRows(::close).forEach { bodyBox.addView(it) }

        bodyBox.addView(sectionHeader("Active Session"))
        bodyBox.addView(CalamansiTheme.settingRow(act, "Title", "${host.titleName()} (${host.titleId()})"))
        bodyBox.addView(CalamansiTheme.settingRow(act, "Vulkan Driver", host.driverLabel()))
        bodyBox.addView(CalamansiTheme.settingRow(act, "Save Directory", host.saveRoot()))
        bodyBox.addView(
            CalamansiTheme.settingRow(
                act,
                "Save Sync (Calamansi)",
                "Shared calamansi-saves/3ds folder • pushes automatically on exit",
                host.saveSyncStatus(),
            ),
        )

        bodyBox.addView(sectionHeader("Microphone, Camera & Wireless"))
        PhoneCapture.rows(act, ::rebuildKeepFocus).forEach(bodyBox::addView)
        bodyBox.addView(
            CalamansiTheme.settingRow(act, "Local Wireless", "Open, join or leave a room on your network", "OPEN") {
                WirelessDialog(act, emptyList(), onStart = null).show()
            },
        )

        bodyBox.addView(sectionHeader("Profile & Active Switches"))
        val stats = host.readStats()
        val bl = stats?.optInt("profile_baseline", 0) ?: 0
        val maxEp = stats?.optInt("max_epoch", 0) ?: 0
        val blStatus = if (bl >= maxEp && maxEp > 0) "CURRENT" else "GATED"
        bodyBox.addView(
            CalamansiTheme.settingRow(
                act,
                "Profile Baseline",
                "profiles/games/${host.titleId()}/game.tsv • Epoch $bl of $maxEp",
                blStatus,
            ),
        )
        val switches = stats?.optJSONArray("active_switches")
        if (switches != null && switches.length() > 0) {
            for (i in 0 until switches.length()) {
                val sw = switches.optJSONObject(i) ?: continue
                val key = sw.optString("key", "")
                val value = sw.optString("value", "")
                val src = sw.optString("source", "default").uppercase()
                val reason = sw.optString("reason", "")
                bodyBox.addView(
                    CalamansiTheme.settingRow(
                        act,
                        "$key=$value",
                        reason,
                        src,
                    ),
                )
            }
        }

        bodyBox.addView(sectionHeader("Restart"))
        bodyBox.addView(
            CalamansiTheme.settingRow(act, "Restart Game", "Starts the game again with the current settings") {
                host.restartGame(clearShaders = false)
            }
        )
        bodyBox.addView(
            CalamansiTheme.settingRow(
                act,
                "Clear Shader Cache & Restart",
                "Compiles this game's shaders again, for graphics that broke after a driver change",
            ) {
                host.restartGame(clearShaders = true)
            }
        )

        bodyBox.addView(sectionHeader("Report"))
        bodyBox.addView(
            CalamansiTheme.settingRow(act, "Save log", "Device, settings and the last minutes of this game to Download/CalamansiNative • no paths or names") {
                LogExport.saveInBackground(act, stats)
            },
        )
        bodyBox.addView(sectionHeader("Credits"))
        bodyBox.addView(CalamansiTheme.settingRow(act, "One-screen layout for Pokemon", NativeBridge.nativeOneScreenCredit()))

        bodyBox.addView(sectionHeader("Exit"))
        val exitBtn = CalamansiTheme.pillButton(
            act,
            "Exit to Calamansi Launcher",
            CalamansiTheme.CORAL_SOFT,
            CalamansiTheme.CORAL,
            CalamansiTheme.CORAL,
            12,
        ) {
            close()
            host.exitGame()
        }.apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = CalamansiTheme.dp(act, 6) }
        }
        bodyBox.addView(exitBtn)
    }

    /** The game's enhancements and cheats, which it takes from its next frame on. */
    private fun buildGameTab() {
        val tid = host.titleId()
        if (host.readStats() == null) {
            // a game that is starting holds the native side until it is up, and this would wait for it
            bodyBox.addView(CalamansiTheme.settingRow(act, "Not Available", "The game is still starting. Open this tab again once it runs."))
            return
        }
        try {
            val enhancements = Enhancement.list(OptionsBridge.nativeLiveEnhancements(null))
            enhancementRows(bodyBox, enhancements) { names ->
                OptionsBridge.nativeLiveEnhancements(names)
                prefs.edit().putString(PlayerOptions.enhancementsKey(tid), names).apply()
                rebuildKeepFocus()
            }
            fun ask(request: JSONObject) = nativeAnswer(OptionsBridge.nativeCheats(host.saveRoot(), GameKey.programId(tid), request.toString()))
            cheatRows(bodyBox, ask(JSONObject().put("do", "list")).getJSONArray("cheats").objects()) { name, on ->
                try {
                    ask(JSONObject().put("do", "set").put("name", name).put("on", on))
                } catch (e: java.io.IOException) {
                    Toast.makeText(act, e.message, Toast.LENGTH_LONG).show()
                }
                rebuildKeepFocus()
            }
        } catch (e: java.io.IOException) {
            bodyBox.addView(CalamansiTheme.settingRow(act, "Not Available", e.message ?: e.toString()))
        }
    }

    private fun refreshLiveStats() {
        val obj = host.readStats() ?: return
        val fps = obj.optDouble("fps", 0.0)
        val frameMs = obj.optDouble("frame_ms", 0.0)
        val emuMs = obj.optDouble("emu_ms", 0.0)
        val presMs = obj.optDouble("present_ms", 0.0)
        val aotPct = obj.optDouble("aot_ratio_pct", 0.0)
        val vs = obj.optInt("translated_shaders", 0)
        val pipes = obj.optInt("pipelines_cached", 0)
        val audio = obj.optJSONObject("audio")
        val audBehind = audio?.optDouble("behind_ms", 0.0) ?: 0.0
        val audRatio = audio?.optDouble("stretch_ratio", 1.0) ?: 1.0
        val audXruns = audio?.optInt("underruns", 0) ?: 0

        obj.optJSONObject("perf")?.let { perf ->
            picturesVal?.text = String.format(
                "%.0f / %.0f / %.0f",
                perf.optDouble("game_fps", 0.0), perf.optDouble("distinct_fps", 0.0), perf.optDouble("shown_fps", 0.0),
            )
            worstVal?.text = String.format(
                "%.1f ms (%.1f)", perf.optDouble("worst_ms", 0.0), perf.optJSONArray("frame_ms")?.optDouble(2, 0.0) ?: 0.0,
            )
        }
        val device = host.deviceStatus()
        deviceVal?.text = listOf(device.battery, device.temperatures).filter { it.isNotEmpty() }.joinToString(" • ").ifEmpty { "--" }
        fpsVal?.text = String.format("%.1f (%.0f%% speed)", fps, obj.optDouble("speed_pct", 0.0))
        frameVal?.text = String.format("%.1f ms (%.1f/%.1f)", frameMs, emuMs, presMs)
        aotVal?.text = String.format("%.1f%%", aotPct)
        shaderVal?.text = "$vs VS • $pipes pipes"
        audioVal?.text = String.format("%.0f ms buf • %.3fx • %d xruns", audBehind, audRatio, audXruns) +
            if (audio?.optBoolean("low_latency") == true) " • low latency" else ""
    }
}
