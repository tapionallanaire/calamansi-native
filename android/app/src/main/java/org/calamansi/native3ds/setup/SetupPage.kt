// After Peanuts Native (GPL-3.0-or-later), app/src/main/java/dev/peanuts/ui/SetupPage.java at 1cce6793b, with changes. See THIRD_PARTY_LICENSES.txt
package org.calamansi.native3ds.setup

import android.app.Activity
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import org.calamansi.native3ds.R
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.home.Folders
import org.calamansi.native3ds.home.GameFolders
import org.calamansi.native3ds.home.Keys
import org.calamansi.native3ds.home.Library
import org.calamansi.native3ds.home.Picks
import org.calamansi.native3ds.ui.Haptics
import org.calamansi.native3ds.ui.Icons
import org.calamansi.native3ds.ui.Motion
import org.calamansi.native3ds.ui.PadFocus
import org.calamansi.native3ds.ui.Themes
import org.calamansi.native3ds.ui.ThemeParts
import org.calamansi.native3ds.ui.Ui

/** Setup: one question at a time, a picture at the left or on top, the answer at the foot. B goes back one question. */
class SetupPage(private val act: Activity, private val frame: FrameLayout, from: Step, private val finished: () -> Unit) {
    private val access = !Picks.canRead(act)
    private var step = from
    private val steps get() = SetupSteps.of(access, Library.encrypted && !Keys.has(act) || step == Step.KEYS)

    private fun dp(v: Int) = Ui.dp(act, v.toFloat())

    private fun column() = LinearLayout(act).apply { orientation = LinearLayout.VERTICAL }

    /** What the page shows. The same again is not drawn again: that would take the focus from a pad and move the page. */
    private var drawn = ""

    private fun state(): String {
        val screen = act.resources.configuration
        return listOf(
            step, steps.size, Picks.canRead(act), Keys.has(act), GameFolders.list(act), Library.scanned, Library.games.size, Library.games.count { it.profile },
            screen.screenWidthDp, screen.screenHeightDp, screen.densityDpi,
        ).joinToString("|")
    }

    fun show() {
        // allowed in the system's settings meanwhile: the question is answered
        if (step == Step.ACCESS && Picks.canRead(act)) step = SetupSteps.move(steps, step, 1)
        appPrefs(act).edit().putString(SetupSteps.STEP_PREF, step.name).apply()
        val now = state()
        if (now == drawn) return
        val sameStep = drawn.startsWith("$step|")
        val stops = PadFocus.focusables(frame)
        val at = if (sameStep) stops.indexOf(frame.findFocus()) else -1
        drawn = now
        frame.removeAllViews()
        val page = Ui.page(act, frame, 860)
        val screen = act.resources.configuration
        val wide = screen.screenWidthDp >= 600
        val stage = stage(if (wide) minOf(236, screen.screenHeightDp - 120) else if (screen.screenHeightDp < 700) 130 else 190)
        val text = column()
        val foot = LinearLayout(act).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.END or Gravity.CENTER_VERTICAL
        }
        fill(text, foot)
        if (wide) {
            val row = Ui.row(act)
            row.addView(stage, LinearLayout.LayoutParams(dp(270), WRAP_CONTENT))
            val right = column()
            right.addView(text, Ui.fill())
            Ui.add(right, foot, 26)
            row.addView(right, Ui.weight().apply { marginStart = dp(18) })
            page.gravity = Gravity.CENTER_VERTICAL
            page.addView(row, Ui.fill())
        } else {
            page.addView(stage, Ui.fill())
            Ui.add(page, text, 22)
            page.addView(View(act), LinearLayout.LayoutParams(0, 0, 1f))
            Ui.add(page, foot, 26)
        }
        Haptics.watch(page)
        if (!sameStep) Motion.enterRows(text, 0)
        val first = foot.getChildAt(foot.childCount - 1)
        first.isFocusedByDefault = true   // also when the first button is pressed after a touch
        first.post {
            if (first.isInTouchMode || !first.isAttachedToWindow) return@post
            val same = PadFocus.focusables(frame).takeIf { it.size == stops.size }?.getOrNull(at)
            (same ?: first).requestFocus()
        }
    }

    private fun stage(sizeDp: Int) = FrameLayout(act).apply {
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
        val inside = if (step == Step.WELCOME || step == Step.DONE) Themes.badge(act, sizeDp / 2) else ImageView(act).apply {
            setImageDrawable(Icons.get(act, when (step) { Step.ACCESS -> "folder_build"; Step.FOLDERS -> "folder_games"; else -> "key" }, Icons.Ink.NORMAL))
        }
        val disc = FrameLayout(act)
        disc.background = ThemeParts.surface(act, ThemeParts.Part.CARD, Ui.col(act, R.color.pn_card), dp(sizeDp) / 2f, Ui.col(act, R.color.pn_card_stroke), dp(1))
        disc.addView(inside, FrameLayout.LayoutParams(dp(sizeDp / 2), dp(sizeDp / 2), Gravity.CENTER))
        addView(disc, FrameLayout.LayoutParams(dp(sizeDp), dp(sizeDp), Gravity.CENTER))
    }

    private fun fill(text: LinearLayout, foot: LinearLayout) {
        fun say(question: String, line: String) {
            if (step != Step.WELCOME && step != Step.DONE && steps.size > 3) text.addView(Ui.section(act, "Question ${steps.indexOf(step)} of ${steps.size - 2}").apply { setPadding(0, paddingTop, 0, paddingBottom) })
            text.addView(Ui.text(act, question, if (step == Step.WELCOME) 32f else 26f, R.color.pn_text, 800).apply { isAccessibilityHeading = true })
            Ui.add(text, Ui.text(act, line, 15f, R.color.pn_text_2, 400), 8)
        }
        fun button(says: String, kind: Ui.Kind, run: () -> Unit) =
            foot.addView(Ui.button(act, says, kind) { run() }, Ui.wrap().apply { marginStart = dp(8) })
        when (step) {
            Step.WELCOME -> {
                say("Welcome", "Play your own 3DS games on this device. ${if (steps.size > 3) "A few short questions" else "One short question"} first.")
                button("Skip", Ui.Kind.TONAL, ::finish)
                button("Start", Ui.Kind.PRIMARY) { go(1) }
            }
            Step.ACCESS -> {
                say("May the app read your games?", "Android opens a page with one switch. Turn it on and come back. The app looks only in the folders you choose.")
                button("Later", Ui.Kind.TONAL) { go(1) }
                button("Allow", Ui.Kind.PRIMARY) { Picks.askToRead(act) }
            }
            Step.FOLDERS -> {
                val folders = GameFolders.list(act)
                val found = if (!Library.scanned || !Picks.canRead(act)) "" else when (val n = Library.games.size) { 0 -> " No games found yet."; 1 -> " 1 game found."; else -> " $n games found." }
                say(
                    "Where are your games?",
                    if (folders.isEmpty()) "Choose the folder with your .3ds, .cci, .cxi or .cia files. Folders inside it count too."
                    else "The app looks here, and in the folders inside.$found",
                )
                if (folders.isNotEmpty()) {
                    val card = Ui.listCard(act)
                    for (folder in folders) {
                        val row = Ui.Setting(act, "", folder.name) { Folders.remove(act, folder, ::look) }
                        Icons.tile(row.tile, "folder_games")
                        card.addView(row.value(Folders.say(folder)).view)
                    }
                    Ui.add(text, card, 14)
                }
                if (folders.isEmpty()) button("Later", Ui.Kind.TONAL) { go(1) }
                button(if (folders.isEmpty()) "Choose a folder" else "Add a folder", if (folders.isEmpty()) Ui.Kind.PRIMARY else Ui.Kind.TONAL) { Folders.add(act, ::look) }
                if (folders.isNotEmpty()) button("Next", Ui.Kind.PRIMARY) { go(1) }
            }
            Step.KEYS -> {
                say("Add your console keys?", if (Keys.has(act)) "Your keys are added." else "Some of your games are encrypted. The aes_keys.txt of your own console lets the app read them. Your other games need no keys.")
                if (Keys.has(act)) button("Next", Ui.Kind.PRIMARY) { go(1) }
                else {
                    button("Later", Ui.Kind.TONAL) { go(1) }
                    button("Choose the file", Ui.Kind.PRIMARY) { Keys.add(act) { go(1) } }
                }
            }
            Step.DONE -> {
                val n = Library.games.size
                val ready = Library.games.count { it.profile }
                say(
                    if (n == 0) "You're set" else if (n == 1) "1 game found" else "$n games found",
                    when {
                        n == 0 -> "Your games show as soon as they are in a game folder. You can change the folders in Settings."
                        ready == 0 -> "This version of the app can't play them yet. Settings has a list of the games it supports."
                        else -> "Choose a game to build it. That is done once for each game. After that it starts at once."
                    },
                )
                button("Show my games", Ui.Kind.PRIMARY, ::finish)
            }
        }
    }

    /** The folders are other ones: what is in them counts for the questions that follow. */
    private fun look() {
        Library.refresh(act)
        show()
    }

    private fun go(by: Int) {
        step = SetupSteps.move(steps, step, by)
        show()
    }

    private fun finish() {
        appPrefs(act).edit().putBoolean(SetupSteps.DONE_PREF, true).remove(SetupSteps.STEP_PREF).apply()
        finished()
    }

    /** One question back; from the first one to Home when Setup was opened again. False when there is nothing before it. */
    fun back(): Boolean {
        if (step != Step.WELCOME) go(-1)
        else if (appPrefs(act).getBoolean(SetupSteps.DONE_PREF, false)) finish()
        else return false
        return true
    }

    fun key(event: KeyEvent): Boolean {
        if (event.action != KeyEvent.ACTION_DOWN || event.repeatCount != 0 || !PadFocus.isBack(event.keyCode)) return false
        if (!back()) Haptics.play(frame, Haptics.Word.EDGE)
        return true
    }
}
