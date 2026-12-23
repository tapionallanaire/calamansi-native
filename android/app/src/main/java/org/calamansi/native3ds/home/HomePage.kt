package org.calamansi.native3ds.home

import android.view.WindowInsets
import android.os.Build
import android.annotation.SuppressLint
import android.app.Activity
import android.content.Context
import android.graphics.Color
import android.os.SystemClock
import android.text.Editable
import android.text.InputType
import android.text.TextUtils
import android.text.TextWatcher
import android.view.Gravity
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import org.calamansi.native3ds.BottomDisplayHelper
import org.calamansi.native3ds.BuildJob
import org.calamansi.native3ds.BuildQueue
import org.calamansi.native3ds.GameSession
import org.calamansi.native3ds.R
import org.calamansi.native3ds.TileGrid
import org.calamansi.native3ds.settings.Control
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.ui.GameArt
import org.calamansi.native3ds.ui.Haptics
import org.calamansi.native3ds.ui.HomeBar
import org.calamansi.native3ds.ui.HomeShelf
import org.calamansi.native3ds.ui.HomeViews
import org.calamansi.native3ds.ui.Icons
import org.calamansi.native3ds.ui.Motion
import org.calamansi.native3ds.ui.PadFocus
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Themes
import org.calamansi.native3ds.ui.ThemeParts
import org.calamansi.native3ds.ui.Ui

/**
 * The start screen: the player's games, in five views and the tabs that hold a game. A plays or asks how to make a game
 * ready, Y opens its page, X the settings, L1 and R1 step through the tabs, B goes back one step.
 */
class HomePage(
    private val act: Activity,
    private val frame: FrameLayout,
    /** Whether the bottom screen shows the chosen game. */
    private val twoScreens: () -> Boolean,
    private val openSettings: () -> Unit,
    /** A finger on the background. */
    private val touched: (Float, Float) -> Unit,
    /** Another game is the chosen one, or it has something new to show. */
    private val changed: () -> Unit,
) {
    var tab = Tab.ALL
    var focused: String? = null
        private set
    private var find = ""
    private var finding = false

    private lateinit var content: LinearLayout
    private lateinit var findRow: LinearLayout
    private lateinit var field: EditText
    private lateinit var top: LinearLayout
    private lateinit var body: LinearLayout
    private lateinit var nameBar: TextView
    private lateinit var findItem: HomeBar.Item
    private lateinit var sortItem: HomeBar.Item
    private lateinit var viewItem: HomeBar.Item
    private lateinit var buildAllItem: HomeBar.Item
    private var focusFirst = true

    /** The game the page chose itself, until all games are known. */
    private var startsOn: String? = null

    // what a build changes while it runs
    private var buildLine: TextView? = null
    private var buildBar: ProgressBar? = null
    private var buildMark: TextView? = null

    private val store get() = SettingsStore.of(act)
    private val view get() = HomeViews.of(store.value("home_view") as String)
    private val queue get() = BuildQueue.get(act)
    private val build get() = BuildJob.current
    private val screen get() = act.resources.configuration
    private val docked get() = HomeViews.dock(screen.screenWidthDp, screen.screenHeightDp, screen.smallestScreenWidthDp)
    private val contentDp get() = minOf(MAX_WIDTH, screen.screenWidthDp - if (screen.screenWidthDp < 360) 32 else 40)

    /** The chosen game: the one with the focus, else the first shown. */
    val game: Game? get() = focused?.let(Library::find) ?: shown().firstOrNull()

    private fun dp(v: Int) = Ui.dp(act, v.toFloat())

    // ---- the page ----

    /** Makes the page for the window's size and shape. */
    @SuppressLint("ClickableViewAccessibility") // the background's fruit is only for fun
    fun show() {
        val typing = finding && ::field.isInitialized && field.hasFocus()
        frame.removeAllViews()
        content = Ui.page(act, frame, MAX_WIDTH)
        (content.parent as ScrollView).run {
            clipChildren = false
            setOnTouchListener { _, e ->
                if (e.action == MotionEvent.ACTION_DOWN) touched(e.rawX, e.rawY)
                false
            }
        }
        content.clipChildren = false
        content.clipToPadding = false
        val bar = bar()
        content.addView(Ui.header(act, Themes.badge(act, 44), act.applicationInfo.loadLabel(act.packageManager), if (docked) null else bar))
        findRow = findRow()
        Ui.add(content, findRow, 8)
        top = column()
        content.addView(top, Ui.fill())
        body = column()
        body.clipChildren = false
        Ui.add(content, body, 12)
        if (docked) {
            content.setPadding(0, 0, 0, dp(HomeBar.CELL + 2 * HomeBar.EDGE + 12))
            atBottom(bar)
        }
        nameBar = Ui.pill(Ui.text(act, "", 15f, R.color.pn_text, 700)).apply {
            isSingleLine = true
            ellipsize = TextUtils.TruncateAt.END
            maxWidth = dp(contentDp - 24)
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO   // TalkBack reads the cover
            visibility = View.GONE
        }
        atBottom(nameBar, if (docked) HomeBar.CELL + 2 * HomeBar.EDGE + 12 else 0)
        focusFirst = !typing
        if (typing) {
            field.setSelection(field.length())
            field.requestFocus()
        }
        fill()
    }

    private fun column() = LinearLayout(act).apply { orientation = LinearLayout.VERTICAL }

    private fun atBottom(v: View, aboveDp: Int = 0) {
        frame.addView(v, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL).apply { bottomMargin = dp(12 + aboveDp) })
        ViewCompat.setOnApplyWindowInsetsListener(v) { _, insets ->
            v.translationY = -insets.getInsets(WindowInsetsCompat.Type.systemBars()).bottom.toFloat()
            insets
        }
    }

    private fun bar() = HomeBar(act).also { bar ->
        bar.keys = Haptics.KEYS
        fun item(icon: String, name: String, run: () -> Unit) =
            HomeBar.item(act, picture(icon), name, name) { run() }.also(bar::addView)
        findItem = item("search", "Find") { if (finding) endFind() else startFind() }
        sortItem = item("sort", "Sort", ::askSort)
        viewItem = item(HomeViews.ICONS[view], "View", ::askView)
        buildAllItem = item("build", "Build all") { GameStart.askBuildAll(act) }
        item("settings", "Settings", openSettings)
    }

    private fun picture(icon: String) = ImageView(act).apply {
        scaleType = ImageView.ScaleType.CENTER
        setImageDrawable(Icons.get(act, icon, Icons.Ink.NORMAL))
    }

    // ---- find, sort, view ----

    private fun findRow() = Ui.row(act).apply {
        field = EditText(act).apply {
            setText(find)
            hint = "Name of a game"
            contentDescription = "Find a game"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            imeOptions = EditorInfo.IME_ACTION_SEARCH or EditorInfo.IME_FLAG_NO_EXTRACT_UI
            isSingleLine = true
            textSize = 16f
            setTextColor(Ui.col(act, R.color.pn_text))
            setHintTextColor(Ui.col(act, R.color.pn_text_2))
            background = ThemeParts.surface(act, ThemeParts.Part.FIELD, Ui.col(act, R.color.pn_card), dp(14).toFloat(), Ui.col(act, R.color.pn_card_stroke), dp(1))
            setPadding(dp(14), dp(10), dp(14), dp(10))
            addTextChangedListener(object : TextWatcher {
                override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
                override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {}
                override fun afterTextChanged(s: Editable) {
                    if (find == s.toString()) return
                    find = s.toString()
                    fill()
                }
            })
            setOnEditorActionListener { _, _, _ -> keyboard(false); focusBody(); true }
        }
        addView(field, Ui.weight())
        addView(Ui.iconButton(act, R.drawable.ic_close, "Clear and close Find", Ui.Kind.TONAL) { endFind() }, LinearLayout.LayoutParams(dp(44), dp(44)).apply { marginStart = dp(8) })
        visibility = if (finding) View.VISIBLE else View.GONE
    }

    private fun startFind() {
        finding = true
        findRow.visibility = View.VISIBLE
        field.requestFocus()
        keyboard(true)
    }

    private fun endFind() {
        keyboard(false)
        finding = false
        findRow.visibility = View.GONE
        field.setText("")
        focusBody()
    }

    private fun keyboard(on: Boolean) {
        val keys = act.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
        if (on) field.post { keys.showSoftInput(field, 0) } else keys.hideSoftInputFromWindow(field.windowToken, 0)
    }

    private fun askSort() = choose("home_sort")

    private fun askView() = choose("home_view")

    private fun choose(id: String) {
        val row = SettingsTable[id]
        val values = (row.control as Control.Choice).options()
        Sheet(act).setTitle(row.name)
            .setSingleChoiceItems(values.map { it.name }.toTypedArray<CharSequence>(), values.indexOfFirst { it.value == store.value(row) }) { d, i ->
                d.dismiss()
                store.set(row, null, false, values[i].value)
                fill()
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    // ---- what is on it ----

    private fun shelf(): Shelf {
        val now = build?.takeIf { !it.failed }?.tid
        val waiting = if (queue.running) queue.items().map { it.titleId } else emptyList()
        return Shelf(Library.games, (waiting + listOfNotNull(now)).toSet(), now, Library.games.filter(GameStart::emulated).mapTo(HashSet()) { it.tid })
    }

    private fun shown(): List<Game> = shelf().shown(tab, store.value("home_sort") as String, if (finding) find else "")

    /** Draws the games and what is above them again. */
    fun fill() {
        val shelf = shelf()
        tab = shelf.tab(tab)
        val games = shown()
        val hadFocus = body.hasFocus()
        val tabHadFocus = top.hasFocus()
        val view = view

        val several = Library.games.size > 1
        findItem.visibility = if (several || finding) View.VISIBLE else View.GONE
        sortItem.visibility = if (several) View.VISIBLE else View.GONE
        viewItem.visibility = if (Library.games.isNotEmpty()) View.VISIBLE else View.GONE
        viewItem.content(picture(HomeViews.ICONS[view]))
        val rest = queue.items().isNotEmpty()
        buildAllItem.visibility = if (!queue.running && (rest || GameStart.toBuild().size > 1)) View.VISIBLE else View.GONE

        top.removeAllViews()
        buildLine = null
        buildBar = null
        buildMark = null
        if (!Picks.canRead(act)) Ui.add(top, accessCard(), 12)
        buildCard()?.let { Ui.add(top, it, 12) }
        if (shelf.tabs.isNotEmpty()) {
            val names = shelf.tabs.map { (t, n) -> "${name(t)} $n" }.toTypedArray()
            Ui.add(top, Ui.tabs(act, names, shelf.tabs.indexOfFirst { it.first == tab }) { go(shelf.tabs[it].first) }, 8)
        }

        body.removeAllViews()
        nameBar.visibility = View.GONE
        if (games.none { it.tid == focused } || startsOn != null && focused == startsOn) {
            focused = games.firstOrNull()?.tid
            // the folders are still read: another game may come first, and the page starts on that one if the player hasn't moved
            startsOn = focused.takeIf { !Library.scanned }
        }
        when {
            games.isEmpty() -> body.addView(nothing())
            HomeViews.shelf(view) -> strip(games, view == HomeViews.CAROUSEL)
            else -> body.addView(grid(games, view), Ui.fill())
        }
        Haptics.watch(top)
        startCell()?.isFocusedByDefault = true   // where a pad starts after a touch
        if (hadFocus || focusFirst && !field.hasFocus()) {
            focusFirst = true   // until it has it: the games may be drawn again before that
            focusBody()
        } else if (tabHadFocus) PadFocus.first(PadFocus.focusables(top))?.requestFocus()
        changed()
    }

    private fun name(tab: Tab) = when (tab) {
        Tab.ALL -> "All"
        Tab.BUILDING -> "Building"
        Tab.READY -> "Ready"
        Tab.NOT_BUILT -> "Not built"
        Tab.EMULATION -> if (GameStart.emulationWorks) "Emulation" else "Not supported yet"
    }

    private fun go(to: Tab) {
        if (to == tab) return
        tab = to
        focused = null
        fill()
        focusBody()
        Motion.fadeIn(body)
    }

    private fun startCell() = focused?.let { body.findViewWithTag<View>(it) }
        ?: ArrayList<View>().also { body.addFocusables(it, View.FOCUS_FORWARD, View.FOCUSABLES_ALL) }.firstOrNull()   // ALL: after a touch the plain call finds none

    private fun focusBody() {
        val cell = startCell()
        cell?.post {
            if (!cell.isAttachedToWindow) return@post
            focusFirst = Library.games.isEmpty() && !Library.scanned
            if (!cell.isInTouchMode) cell.requestFocus()
        }
    }

    // ---- one game ----

    private fun words(game: Game): String {
        val now = build?.takeIf { it.tid == game.tid && !it.failed }
        return when {
            now != null -> "Building, ${now.pct}%"
            queue.running && queue.items().any { it.titleId == game.tid } -> "Waits to be built"
            game.locked -> "Encrypted"
            GameStart.emulated(game) -> "Emulation"
            !GameStart.playable(game) -> "Not supported yet"
            game.isBuilt -> "Ready"
            game.outdated.isNotEmpty() -> "Update needed"
            game.hasDump -> "Not built"
            else -> "File missing"
        }
    }

    /** The mark on a cover; a ready game and one that only waits for its build have none. */
    private fun mark(game: Game): String? = when (val words = words(game)) {
        "Ready", "Not built" -> null
        else -> if (words.startsWith("Building")) "${build?.pct}%" else words
    }

    private fun played(game: Game) = HomeViews.played(game.lastPlayedMs, System.currentTimeMillis())

    private fun cover(game: Game, sizeDp: Int, marked: Boolean): FrameLayout = object : FrameLayout(act) {
        override fun onMeasure(w: Int, h: Int) = super.onMeasure(w, MeasureSpec.makeMeasureSpec(MeasureSpec.getSize(w), MeasureSpec.EXACTLY))
    }.apply {
        val tile = Ui.tile(act, game.name, sizeDp)
        addView(tile, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        Library.picture(act, game) { picture, now -> if (now) Ui.tileIcon(tile, picture) else if (!act.isDestroyed) Motion.cover(tile, picture) }
        if (!GameStart.playable(game)) tile.alpha = 0.45f
        val says = if (marked) mark(game) else null
        if (says != null) {
            val mark = Ui.text(act, says, 12f, R.color.pn_on_primary, 700).apply {
                isSingleLine = true
                ellipsize = TextUtils.TruncateAt.END
                background = Ui.round(Ui.col(act, R.color.pn_primary), dp(99).toFloat(), 0, 0)
                setPadding(dp(8), dp(3), dp(8), dp(3))
            }
            addView(mark, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.BOTTOM or Gravity.START).apply { setMargins(dp(6), dp(6), dp(6), dp(6)) })
            if (says.endsWith("%")) buildMark = mark
        }
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
    }

    private fun choose(game: Game) {
        focused = game.tid
        GameArt.focus(game.tid)
        changed()
    }

    private fun describe(game: Game) = "${game.name}, ${words(game)}, ${played(game)}"

    /** Makes a cell a stop of its own: A or a tap opens the game, a long press its page. */
    private fun <V : View> stop(cell: V, game: Game, grows: View): V = cell.apply {
        tag = game.tid
        isFocusable = true
        isClickable = true
        contentDescription = describe(game)
        setOnClickListener {
            Haptics.play(it, Haptics.Word.CLICK)
            choose(game)
            GameStart.open(act, game)
        }
        setOnLongClickListener {
            choose(game)
            Seams.game.open(act, game.tid)
            true
        }
        ViewCompat.replaceAccessibilityAction(this, androidx.core.view.accessibility.AccessibilityNodeInfoCompat.AccessibilityActionCompat.ACTION_LONG_CLICK, "Open the game's page", null)
        setOnKeyListener(Haptics.KEYS)
        setOnFocusChangeListener { v, has ->
            Motion.focus(grows, has, false)
            if (has && !v.isInTouchMode) {
                choose(game)
                if (view == HomeViews.COVERS && !twoScreens()) nameBar.apply {
                    text = "${game.name}  ·  ${words(game)}"
                    visibility = View.VISIBLE
                }
            } else if (!has) nameBar.visibility = View.GONE
        }
    }

    // ---- the views ----

    private fun grid(games: List<Game>, view: Int): View {
        val columns = HomeViews.columns(view, contentDp)
        val gap = if (view == HomeViews.COVERS) 8 else 12
        val each = (contentDp - (columns - 1) * gap) / columns
        val grid = TileGrid(act, columns, gap)
        for (game in games) grid.addView(
            when (view) {
                HomeViews.COMPACT -> line(game)
                HomeViews.COVERS -> cover(game, each, marked = true).let { c ->
                    c.importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_YES
                    for (i in 0 until c.childCount) c.getChildAt(i).importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
                    stop(c, game, c)
                }
                else -> tile(game, each)
            },
        )
        return grid
    }

    private fun tile(game: Game, sizeDp: Int) = column().let { cell ->
        val cover = cover(game, sizeDp - 12, marked = true)
        cell.setPadding(dp(6), dp(6), dp(6), dp(8))
        cell.clipChildren = false
        cell.background = ThemeParts.pressable(act, ThemeParts.Part.ROW, Color.TRANSPARENT, dp(18).toFloat(), 0, 0)
        cell.addView(cover, Ui.fill())
        Ui.add(cell, Ui.text(act, game.name, 14f, if (GameStart.playable(game)) R.color.pn_text else R.color.pn_text_2, 700).apply {
            maxLines = 2
            setPadding(dp(4), 0, dp(4), 0)   // the focus frame runs along the edge
            ellipsize = TextUtils.TruncateAt.END
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }, 8)
        stop(cell, game, cover)
    }

    private fun line(game: Game) = Ui.row(act).let { cell ->
        cell.setPadding(dp(10), dp(8), dp(12), dp(8))
        cell.background = ThemeParts.pressable(act, ThemeParts.Part.CARD, Ui.col(act, R.color.pn_card), dp(16).toFloat(), Ui.col(act, R.color.pn_card_stroke), dp(1))
        val cover = cover(game, 48, marked = false)
        cell.addView(cover, LinearLayout.LayoutParams(dp(48), dp(48)))
        val text = column()
        text.addView(Ui.text(act, game.name, 15f, R.color.pn_text, 700).apply { isSingleLine = true; ellipsize = TextUtils.TruncateAt.END })
        val says = Ui.small(act, words(game) + if (game.lastPlayedMs > 0) "  ·  ${played(game)}" else "").apply { isSingleLine = true; ellipsize = TextUtils.TruncateAt.END }
        text.addView(says)
        for (i in 0 until text.childCount) text.getChildAt(i).importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        cell.addView(text, Ui.weight().apply { marginStart = dp(12) })
        stop(cell, game, cover)
    }

    /** Row and Carousel: a strip of covers, and under it the chosen game. */
    private fun strip(games: List<Game>, carousel: Boolean) {
        val facts = column()
        fun facts(i: Int) {
            val game = games[i]
            facts.removeAllViews()
            facts.gravity = if (carousel) Gravity.CENTER_HORIZONTAL else Gravity.START
            facts.addView(Ui.text(act, game.name, 18f, R.color.pn_text, 700).apply { isSingleLine = true; ellipsize = TextUtils.TruncateAt.END }, Ui.wrap())
            facts.addView(Ui.small(act, "${words(game)}  ·  ${played(game)}"), Ui.wrap())
            if (!twoScreens()) {
                val does = when {
                    game.isBuilt || GameStart.emulated(game) -> "Play" to R.drawable.ic_play
                    !GameStart.playable(game) -> null
                    game.hasDump -> "Build" to R.drawable.ic_build
                    else -> "Choose the file" to R.drawable.ic_add
                }
                val buttons = Ui.row(act)
                if (does != null) buttons.addView(Ui.button(act, does.first, Ui.Kind.PRIMARY) { GameStart.open(act, game) }, Ui.wrap().apply { marginEnd = dp(8) })
                buttons.addView(Ui.button(act, "Game page", Ui.Kind.TONAL) { Seams.game.open(act, game.tid) }, Ui.wrap())
                Ui.add(facts, buttons, 8, Ui.wrap())
                Haptics.watch(buttons)
            }
        }
        val upright = screen.screenHeightDp > screen.screenWidthDp
        val view = if (carousel) HomeViews.CAROUSEL else HomeViews.ROW
        // from Android 15 on the height counts the navigation bar too
        val bar = if (Build.VERSION.SDK_INT < 35) 0 else act.windowManager.currentWindowMetrics.windowInsets.getInsets(WindowInsets.Type.navigationBars()).bottom
        val big = HomeViews.bigCover(view, contentDp, screen.screenHeightDp - (bar / act.resources.displayMetrics.density).toInt(), upright, if (twoScreens()) 62 else 116)
        val strip = HomeShelf(act, carousel, object : HomeShelf.Listener {
            override fun chosen(index: Int, byUser: Boolean) {
                facts(index)
                choose(games[index])
            }
            override fun tap(index: Int) = GameStart.open(act, games[index])
            override fun hold(index: Int) = Seams.game.open(act, games[index].tid)
            override fun describe(index: Int) = describe(games[index])
        })
        val at = HomeViews.indexOf(games.map { it.tid }, focused)
        strip.set(games.map { cover(it, big, marked = true) }, at, dp(big), dp(HomeViews.smallCover(view, big)), dp(14))
        facts(at)
        Ui.add(body, strip, 0)
        Ui.add(body, facts, 14)
    }

    // ---- cards ----

    private fun card(title: String, text: String, vararg buttons: View) = Ui.card(act).apply {
        addView(Ui.heading(act, title))
        Ui.add(this, Ui.body(act, text), 6)
        val row = if (screen.screenWidthDp < 600 && buttons.size > 1) column() else Ui.row(act)
        for (b in buttons) if (row.orientation == LinearLayout.VERTICAL) Ui.add(row, b, 8) else row.addView(b, Ui.wrap().apply { marginEnd = dp(8) })
        if (buttons.isNotEmpty()) Ui.add(this, row, 14)
    }

    private fun accessCard() = card(
        "Let the app read your games",
        "Android asks you to allow access to files. Without it the app can't see your games or play them.",
        Ui.button(act, "Allow", Ui.Kind.PRIMARY) { Picks.askToRead(act) },
    )

    private fun nothing(): View = when {
        finding && find.isNotBlank() -> card("No game found", "None of your games has \"$find\" in its name.", Ui.button(act, "Clear", Ui.Kind.PRIMARY) { endFind() })
        !Library.scanned -> Ui.status(act, "Looking for your games", R.color.pn_text_2)
        !Picks.canRead(act) -> Ui.small(act, "Your games show here once the app may read files.")
        else -> card(
            "No games yet",
            "Put your own 3DS games in one of the game folders. ${if (GameStart.emulationWorks) "The app reads .3ds, .cci, .cxi, .app, .cia, .3dsx and .elf files, and the compressed ones." else "The app reads .3ds, .cci, .cxi and .cia files."}",
            Ui.button(act, "Game folders", Ui.Kind.PRIMARY) { Folders.show(act) {} },
            Ui.button(act, "Look again", Ui.Kind.TONAL) { Home.rescan(act) },
            Ui.button(act, "Supported games", Ui.Kind.QUIET) { Folders.showSupported(act) },
        )
    }

    private fun buildCard(): View? {
        val now = build
        val waiting = if (queue.running) queue.items().filter { it.titleId != now?.tid } else emptyList()
        if (now == null && waiting.isEmpty()) return null
        if (now != null && now.failed) {
            val game = Library.find(now.tid)
            return card(
                "${now.name} could not be built",
                "Try again. If it stops again, save a log in Settings and send it to us.",
                Ui.button(act, "Try again", Ui.Kind.PRIMARY) {
                    BuildJob.dismiss()
                    if (game != null) GameStart.build(act, game) else fill()
                },
                Ui.button(act, "Close", Ui.Kind.QUIET) {
                    BuildJob.dismiss()
                    fill()
                },
            ).also { Ui.add(it, Ui.details(act, now.message), 8) }
        }
        val after = when (waiting.size) {
            0 -> null
            1 -> "Then ${waiting[0].name}"
            else -> "Then ${waiting.size} more"
        }
        val stop = Ui.button(act, "Stop", Ui.Kind.DANGER) { if (now == null) GameStart.stop(act) else GameStart.askStop(act) }
        if (now == null) {
            val why = if (GameSession.playing(act)) "a game is open" else BuildQueue.waitReason(act)
            return card("${waiting[0].name} waits to be built", if (why == null) "It starts in a moment." else "It starts by itself later: $why.", stop)
        }
        return Ui.card(act).apply {
            addView(Ui.heading(act, "Building ${now.name}"))
            buildLine = Ui.small(act, line(now)).also { Ui.add(this, it, 4) }
            buildBar = Ui.progress(act).also {
                it.max = 100
                it.contentDescription = "Build progress"
                Motion.progress(it, now.pct, true)
                Ui.add(this, it, 10)
            }
            if (after != null) Ui.add(this, Ui.small(act, after), 6)
            val buttons = Ui.row(act)
            buttons.addView(Ui.button(act, "Screens off", Ui.Kind.TONAL) { BottomDisplayHelper.ScreensOffOverlay.show(act) }, Ui.wrap().apply { marginEnd = dp(8) })
            if (waiting.isNotEmpty()) buttons.addView(Ui.button(act, "Stop after this", Ui.Kind.SOFT) { queue.stop(); fill() }, Ui.wrap().apply { marginEnd = dp(8) })
            buttons.addView(stop, Ui.wrap())
            Ui.add(this, buttons, 12)
        }
    }

    /** "34%, 3:12 so far, about 4 min left". The steps' own names are for the log. */
    private fun line(now: BuildJob.State) = "${now.pct}%, ${now.status(SystemClock.elapsedRealtime()).substringAfterLast('\n')}"

    /** The build went on: only what shows it changes. */
    fun progress() {
        val now = build?.takeIf { !it.failed } ?: return
        buildLine?.text = line(now)
        buildBar?.let { Motion.progress(it, now.pct, false) }
        buildMark?.text = "${now.pct}%"
    }

    /** A build failed: what happened and what to do is in view, and a pad is on it. */
    fun failed() {
        fill()
        top.post {
            (content.parent as ScrollView).scrollTo(0, 0)
            if (!top.isInTouchMode) PadFocus.focusables(top).firstOrNull()?.requestFocus()
        }
    }

    /** A build ended well: its cover shows it. */
    fun celebrate(tid: String) { body.findViewWithTag<View>(tid)?.let(Motion::pop) }

    // ---- keys ----

    /** One step back; false on the first tab with nothing to clear. */
    fun back(): Boolean = when {
        finding -> { endFind(); true }
        tab != Tab.ALL -> { go(Tab.ALL); true }
        else -> false
    }

    fun key(event: KeyEvent): Boolean {
        if (event.action != KeyEvent.ACTION_DOWN || event.repeatCount != 0) return false
        val step = PadFocus.tabStep(event.keyCode)
        when {
            step != 0 -> {
                val to = shelf().step(tab, step)
                Haptics.play(frame, if (to == tab) Haptics.Word.EDGE else Haptics.Word.CLICK)
                go(to)
            }
            event.keyCode == KeyEvent.KEYCODE_BUTTON_X || event.keyCode == KeyEvent.KEYCODE_MENU -> openSettings()
            event.keyCode == KeyEvent.KEYCODE_BUTTON_Y -> game?.let { Seams.game.open(act, it.tid) }
            // unhandled it would become Android's Back and close the app
            PadFocus.isBack(event.keyCode) -> if (!back()) Haptics.play(frame, Haptics.Word.EDGE)
            else -> return false
        }
        return true
    }

    private companion object {
        const val MAX_WIDTH = 1100
    }
}
