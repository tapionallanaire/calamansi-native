package org.calamansi.native3ds

import android.app.Activity
import android.os.Handler
import android.os.Looper
import org.calamansi.native3ds.game.Field
import org.calamansi.native3ds.game.RowSheet
import org.calamansi.native3ds.game.ask
import org.calamansi.native3ds.game.toast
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
        /** An address without a port means this one (room::DEFAULT_PORT); a test build opens its rooms at another. */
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
    private lateinit var sheet: RowSheet
    private var working = ""
    private var shown = ""
    private var children = JSONArray()
    private var status = JSONObject()

    private val poll = object : Runnable {
        override fun run() {
            // gone with its screen without being dismissed: it would take what the next one should show
            if (act.isFinishing || act.isDestroyed) return
            refresh()
            ui.postDelayed(this, 500L)
        }
    }

    fun show() {
        sheet = RowSheet(act, "Local play") { fill() }
        sheet.closed = {
            ui.removeCallbacks(poll)
            // a program that arrives later would start out of nowhere
            NativeBridge.nativeDownloadPlayJoin(-1)
        }
        sheet.show()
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
        status = JSONObject(json)
        status.optString("message", "").takeIf { it.isNotEmpty() }?.let { toast(act, it) }
        val start = status.optJSONObject("start")
        if (start != null && onStart != null) {
            sheet.close()
            onStart.invoke(start.getString("title_id_hex"), start.getString("name"), File(start.getString("build_dir")))
            return
        }
        // drawn again only when something changed, or a screen reader would start over each time
        val now = json + working
        if (now == shown) return
        shown = now
        sheet.draw()
    }

    private fun RowSheet.fill() {
        when {
            working.isNotEmpty() -> note(working)
            status.optBoolean("in_room") -> room()
            else -> outside()
        }
    }

    private fun RowSheet.outside() {
        note("Play local multiplayer with others on your network. One player opens a room and the others join it, best before the game starts: many games only look for other players then.")
        section("You")
        row("user", "Nickname", nickname(), "What the others see") {
            ask(act, "Nickname", "The name other players see.", "OK", listOf(Field("Nickname", nickname(), most = PlayerOptions.MAX_NAME_LENGTH))) { (name) ->
                SettingsStore.of(act).set(SettingsTable["nickname"], null, false, name.ifBlank { null })
                setPlayer()
                null
            }
        }
        section("Rooms")
        row("link", "Join a room", "With the address on the host's screen") {
            val last = prefs.getString("wireless_address", "").orEmpty()
            ask(act, "Join a room", null, "Join", listOf(Field("Address", last, "192.168.0.10"), Field("Password", hint = "Only if the room has one", secret = true))) { (address, password) ->
                prefs.edit().putString("wireless_address", address).apply()
                work("Joining $address…") { NativeBridge.nativeWirelessJoin(address, password) }
                null
            }
        }
        row("add", "Open a room", "On this device, for up to 16 players") {
            ask(act, "Open a room", null, "Open", listOf(Field("Room name"), Field("Password", hint = "Leave empty for none", secret = true))) { (name, password) ->
                work("Opening the room…") { NativeBridge.nativeWirelessHost(name, BuildConfig.ROOM_PORT, password) }
                null
            }
        }
        programs()
    }

    private fun RowSheet.room() {
        val port = status.optInt("port")
        section("Room")
        if (port != 0) {
            val at = addresses().joinToString(" or ") { if (port == DEFAULT_PORT) it else "$it:$port" }
            row("users", status.optString("room"), if (at.isEmpty()) "Connect this device to a network first" else "Others join with the address $at", tag = "Yours")
        } else {
            row("users", status.optString("room"), "You joined this room")
        }
        row("unlink", if (port != 0) "Close the room" else "Leave the room", if (port != 0) "The others lose the connection" else null) {
            work("Leaving…") {
                NativeBridge.nativeWirelessLeave()
                ""
            }
        }
        section("Players")
        val members = status.optJSONArray("members") ?: JSONArray()
        for (i in 0 until members.length()) {
            val member = members.getJSONObject(i)
            row("user", member.optString("nickname"), member.optString("game").ifEmpty { "Not in a game" })
        }
        if (onStart == null) return

        section("Download Play")
        val download = status.optString("download", "")
        if (download.isNotEmpty()) {
            row("download", download, if (status.isNull("percent")) "Joined" else "${status.optInt("percent")} %", "Select to leave") { NativeBridge.nativeDownloadPlayJoin(-1) }
            return
        }
        val offers = status.optJSONArray("offers") ?: JSONArray()
        if (offers.length() == 0) note("No one in the room offers a game to download. A game offers one from its own Download Play menu.")
        for (i in 0 until offers.length()) {
            val offer = offers.getJSONObject(i)
            val blocked = offer.optString("blocked").ifEmpty { null }
            val about = "From ${offer.optString("from")}, ${offer.optInt("guests")} of ${offer.optInt("most")} joined"
            row("download", offer.optString("title"), about, blocked, run = if (blocked == null) ({ NativeBridge.nativeDownloadPlayJoin(i) }) else null)
        }
        programs()
    }

    /** Downloaded programs run at once, but slowly until they are built like other games. */
    private fun RowSheet.programs() {
        val prepare = onPrepare ?: return
        if (children.length() == 0) return
        section("Download Play programs")
        for (i in 0 until children.length()) {
            val child = children.getJSONObject(i)
            val name = child.getString("name")
            if (child.optBoolean("prepared")) {
                row("check", name, "Runs at full speed when a host offers it")
            } else {
                row("build", name, "Runs slowly until it is built. Select to build it.") {
                    close()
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
                if (act.isFinishing || act.isDestroyed) return@post
                if (error.isNotEmpty()) toast(act, error)
                if (sheet.showing) refresh()
            }
        }
    }
}
