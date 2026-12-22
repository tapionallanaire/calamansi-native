package org.calamansi.native3ds

import android.app.Activity
import android.app.AlertDialog
import android.os.Handler
import android.os.Looper
import android.text.InputFilter
import android.text.InputType
import android.view.ViewGroup
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.net.Inet4Address
import java.net.NetworkInterface
import java.security.SecureRandom

/**
 * Local wireless: a room on this device's network that other players join by its address, and Download
 * Play from a player in it. The room stays open when this closes, and through changes of game.
 */
class WirelessDialog(
    private val act: Activity,
    /** The folders the player's games are in, for their own copies of Download Play programs. */
    private val folders: List<File>,
    /** Starts a downloaded program, or null where a game already runs. */
    private val onStart: ((titleId: String, name: String, buildDir: File) -> Unit)?,
    private val onPrepare: ((titleId: String, name: String, path: String) -> Unit)? = null,
) {
    companion object {
        /** An address without a port means this one (zakuro_core::room::DEFAULT_PORT); a test build opens its rooms at another. */
        private const val DEFAULT_PORT = 24873

        /** This device's addresses on networks other players could be on. */
        fun addresses(): List<String> = try {
            NetworkInterface.getNetworkInterfaces().toList()
                .filter { it.isUp && !it.isLoopback && !it.name.startsWith("rmnet") }
                .flatMap { it.inetAddresses.toList() }
                .filter { it is Inet4Address && it.isSiteLocalAddress }
                .mapNotNull { it.hostAddress }
        } catch (_: java.net.SocketException) {
            emptyList()
        }
    }

    private val prefs get() = appPrefs(act)
    private val ui = Handler(Looper.getMainLooper())
    private val body = LinearLayout(act).apply {
        orientation = LinearLayout.VERTICAL
        val pad = CalamansiTheme.dp(act, 16)
        setPadding(pad, pad, pad, pad)
    }
    private lateinit var dialog: AlertDialog
    private var working = ""
    private var shown = ""
    private var children = JSONArray()

    private val poll = object : Runnable {
        override fun run() {
            // gone with its screen without being dismissed: it would take what the next one should show
            if (act.isFinishing || act.isDestroyed) return
            refresh()
            ui.postDelayed(this, 500L)
        }
    }

    fun show() {
        dialog = AlertDialog.Builder(act)
            .setTitle("Local Wireless")
            .setView(ScrollView(act).apply { addView(body) })
            .setPositiveButton("Close", null)
            .setOnDismissListener {
                ui.removeCallbacks(poll)
                // a program that arrives later would start out of nowhere
                NativeBridge.nativeDownloadPlayJoin(-1)
            }
            .show()
        setPlayer()
        poll.run()
    }

    /** What the player called themselves here, or else on the console. */
    private fun nickname() = SettingsStore.of(act).value("nickname") as String

    /** Tells the room who plays here, and looks through the folders for Download Play programs. */
    private fun setPlayer() {
        val nickname = nickname()
        val id = consoleId()
        val files = act.filesDir.path
        val places = folders.joinToString("\n") { it.path }
        WirelessRoom.worker.execute {
            NativeBridge.nativeWirelessPlayer(nickname, id, files, places)
            val found = JSONArray(NativeBridge.nativeDownloadPlayChildrenJson())
            ui.post {
                children = found
                shown = ""
            }
        }
    }

    /** This install's own number, which games in a room tell the players' consoles apart by. */
    private fun consoleId(): Long {
        val known = prefs.getLong("wireless_console_id", 0L)
        if (known != 0L) return known
        val random = SecureRandom()
        var made = 0L
        while (made == 0L) made = random.nextLong()
        prefs.edit().putLong("wireless_console_id", made).apply()
        return made
    }

    private fun refresh() {
        val json = NativeBridge.nativeWirelessStatusJson()
        val status = JSONObject(json)
        status.optString("message", "").takeIf { it.isNotEmpty() }?.let { Toast.makeText(act, it, Toast.LENGTH_LONG).show() }
        val start = status.optJSONObject("start")
        if (start != null && onStart != null) {
            dialog.dismiss()
            onStart.invoke(start.getString("title_id_hex"), start.getString("name"), File(start.getString("build_dir")))
            return
        }
        // built again only when something changed, or a controller's focus would jump each time
        val now = json + working
        if (now == shown) return
        shown = now
        val focused = body.findFocus()?.let(body::indexOfChild) ?: -1
        body.removeAllViews()
        when {
            working.isNotEmpty() -> note(working)
            status.optBoolean("in_room") -> room(status)
            else -> outside()
        }
        body.getChildAt(focused)?.requestFocus()
    }

    private fun outside() {
        note("Play local multiplayer with others on your network. One player opens a room and the others join it, best before the game starts: many games only look for wireless then.")
        header("You")
        row("Nickname", "What the others see", nickname()) {
            ask("Nickname", listOf(Field("Nickname", nickname(), length = 10))) { (name) ->
                SettingsStore.of(act).set(SettingsTable["nickname"], null, false, name.ifBlank { null })
                setPlayer()
            }
        }
        header("Room")
        row("Join a Room", "With the address on the host's screen", "JOIN") {
            val last = prefs.getString("wireless_address", "").orEmpty()
            ask("Join a Room", listOf(Field("192.168.0.10", last), Field("Password, if it has one", "", secret = true))) { (address, password) ->
                prefs.edit().putString("wireless_address", address).apply()
                work("Joining $address...") { NativeBridge.nativeWirelessJoin(address, password) }
            }
        }
        row("Open a Room", "On this device, for up to 16 players", "OPEN") {
            ask("Open a Room", listOf(Field("Room name", ""), Field("Password, or none", "", secret = true))) { (name, password) ->
                work("Opening the room...") { NativeBridge.nativeWirelessHost(name, BuildConfig.ROOM_PORT, password) }
            }
        }
        programs()
    }

    private fun room(status: JSONObject) {
        val port = status.optInt("port")
        header("Room")
        if (port != 0) {
            val at = addresses().joinToString(" or ") { if (port == DEFAULT_PORT) it else "$it:$port" }
            row(status.optString("room"), if (at.isEmpty()) "Connect this device to a network first" else "Others join with the address $at", "HOST")
        } else {
            row(status.optString("room"), "You joined this room", "IN")
        }
        val members = status.optJSONArray("members") ?: JSONArray()
        for (i in 0 until members.length()) {
            val member = members.getJSONObject(i)
            row(member.optString("nickname"), member.optString("game").ifEmpty { "Not in a game" })
        }
        row(if (port != 0) "Close the Room" else "Leave the Room", "", "LEAVE") {
            work("Leaving...") {
                NativeBridge.nativeWirelessLeave()
                ""
            }
        }
        if (onStart == null) return

        header("Download Play")
        val download = status.optString("download", "")
        if (download.isNotEmpty()) {
            val percent = if (status.isNull("percent")) null else "${status.optInt("percent")}%"
            row(download, "Select to leave", percent) { NativeBridge.nativeDownloadPlayJoin(-1) }
            return
        }
        val offers = status.optJSONArray("offers") ?: JSONArray()
        if (offers.length() == 0) note("No one in the room offers a game to download. A game offers one from its own Download Play menu.")
        for (i in 0 until offers.length()) {
            val offer = offers.getJSONObject(i)
            val blocked = offer.optString("blocked")
            val about = "From ${offer.optString("from")}, ${offer.optInt("guests")} of ${offer.optInt("most")} joined"
            if (blocked.isEmpty()) {
                row(offer.optString("title"), about, "JOIN") { NativeBridge.nativeDownloadPlayJoin(i) }
            } else {
                row(offer.optString("title"), "$about. $blocked")
            }
        }
        programs()
    }

    /** Downloaded programs run at once, but slowly until they are prepared like other games. */
    private fun programs() {
        val prepare = onPrepare ?: return
        if (children.length() == 0) return
        header("Download Play Programs")
        for (i in 0 until children.length()) {
            val child = children.getJSONObject(i)
            val name = child.getString("name")
            if (child.optBoolean("prepared")) {
                row(name, "Runs at full speed when a host offers it", "READY")
            } else {
                row(name, "Runs slowly until it is prepared", "PREPARE") {
                    dialog.dismiss()
                    prepare(child.getString("title_id_hex"), name, child.getString("path"))
                }
            }
        }
    }

    private fun work(doing: String, job: () -> String) {
        working = doing
        refresh()
        WirelessRoom.worker.execute {
            val error = job()
            ui.post {
                working = ""
                shown = ""
                if (error.isNotEmpty()) Toast.makeText(act, error, Toast.LENGTH_LONG).show()
                if (dialog.isShowing) refresh()
            }
        }
    }

    private fun row(title: String, subtitle: String, badge: String? = null, onClick: (() -> Unit)? = null) {
        body.addView(CalamansiTheme.settingRow(act, title, subtitle, badge, onClick))
    }

    private fun header(label: String) {
        body.addView(text(label.uppercase(), CalamansiTheme.LIME, 11f))
    }

    private fun note(words: String) {
        body.addView(text(words, CalamansiTheme.TEXT_SECONDARY, 13f))
    }

    private fun text(words: String, color: Int, size: Float) = TextView(act).apply {
        text = words
        setTextColor(color)
        textSize = size
        setPadding(0, CalamansiTheme.dp(act, 6), 0, CalamansiTheme.dp(act, 8))
    }

    private class Field(val hint: String, val value: String, val secret: Boolean = false, val length: Int = 64)

    private fun ask(title: String, fields: List<Field>, answer: (List<String>) -> Unit) {
        val inputs = fields.map { field ->
            EditText(act).apply {
                hint = field.hint
                setText(field.value)
                setSingleLine()
                inputType = InputType.TYPE_CLASS_TEXT or
                    (if (field.secret) InputType.TYPE_TEXT_VARIATION_PASSWORD else InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS)
                filters = arrayOf(InputFilter.LengthFilter(field.length))
                setTextColor(CalamansiTheme.TEXT_PRIMARY)
                setHintTextColor(CalamansiTheme.TEXT_MUTED)
            }
        }
        val column = LinearLayout(act).apply {
            orientation = LinearLayout.VERTICAL
            val pad = CalamansiTheme.dp(act, 16)
            setPadding(pad, pad, pad, 0)
            inputs.forEach { addView(it, ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT) }
        }
        AlertDialog.Builder(act)
            .setTitle(title)
            .setView(column)
            .setPositiveButton("OK") { _, _ -> answer(inputs.map { it.text.toString().trim() }) }
            .setNegativeButton("Cancel", null)
            .show()
    }
}
