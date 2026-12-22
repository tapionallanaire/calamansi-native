// SPDX-License-Identifier: GPL-2.0-or-later
// Save sync through Syncthing, 100% compatible with Calamansi's "calamansi-saves" shared folder.
// Runs its own embedded Syncthing (libsyncthing.so from Syncthing-Fork) on non-colliding ports so
// Calamansi Native, Calamansi, Duet Plus, and Peanuts Native can coexist on the same handheld.

package org.calamansi.native3ds.sync

import android.app.Activity
import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.ComponentName
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.database.sqlite.SQLiteDatabase
import android.database.sqlite.SQLiteOpenHelper
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import android.util.Log
import android.view.View
import android.widget.FrameLayout
import android.widget.Toast
import androidx.appcompat.app.AlertDialog
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import com.google.android.material.progressindicator.LinearProgressIndicator
import com.google.android.material.snackbar.Snackbar
import org.calamansi.native3ds.saves.SaveVault
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.text.DateFormat
import java.util.Date
import java.util.UUID
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/**
 * One console's saves. In the synced folder they are units [depth] levels below `<id>/`; [units] maps each unit this
 * device can hold (its own, plus the synced ones it has a place for) to its file or folder here.
 */
class SyncConsole(
    val id: String,
    val label: String,
    val depth: Int,
    val units: (synced: List<String>) -> Map<String, File>,
    /** The game's name for a unit, when this app knows it (shown in the conflict dialog). */
    val name: (unit: String) -> String? = { null },
    val links: UnitLinks = UnitLinks(),
)

/** One game's save that changed on both sides: [unit] names it, [units] are all its parts and where they are here. */
class Conflict(
    val console: SyncConsole,
    val unit: String,
    val units: Map<String, File>,
    remoteRoot: File,
) {
    class Details(files: Collection<File>) {
        var modified = 0L
            private set
        var bytes = 0L
            private set

        init {
            for (file in files) if (file.exists()) {
                file.walkTopDown().filter { it.isFile && !isSyncthingFile(it.name) }.forEach {
                    modified = maxOf(modified, it.lastModified())
                    bytes += it.length()
                }
            }
        }
    }

    val here = Details(units.values)
    val there = Details(units.keys.map { File(remoteRoot, it) })
}

class SaveSync(
    private val context: Context,
    private val appName: String,
    private val guiPort: Int,
    private val listenPort: Int,
    val consoles: List<SyncConsole>,
    /** The console whose game is running now, if any; its saves are never touched mid-game. */
    private val playing: () -> String? = { null },
    /** This app's [SaveSyncJob] subclass (declared in its manifest), which uploads a game's saves when it ends. */
    private val exitJob: Class<out SaveSyncJob>? = null,
) {
    private val prefs = context.getSharedPreferences("save_sync", Context.MODE_PRIVATE)
    private val home = File(context.filesDir, "syncthing")
    private val synced = File(context.filesDir, "save-sync")
    private val backups = File(context.filesDir, "save-sync-backups")
    private val binary = File(context.applicationInfo.nativeLibraryDir, "libsyncthing.so")
    private val db = Db(context)
    private val apiKey: String = prefs.getString("api_key", null)
        ?: UUID.randomUUID().toString().also { prefs.edit().putString("api_key", it).apply() }

    val available: Boolean get() = binary.exists()

    /** Device ID of the hub (the PC), once the user has picked it. */
    val hub: String? get() = prefs.getString("hub", null)
    val hubName: String get() = prefs.getString("hub_name", null)?.takeIf { it.isNotEmpty() } ?: "your PC"
    val deviceName: String get() = "$appName (${Build.MODEL})"

    /** Concise status string for launcher header pill, bottom companion screen, and SidePanel. */
    fun statusBadgeText(): String {
        if (!available) return "Sync: N/A"
        val h = hub ?: return "Save Sync: Off"
        val choices = synchronized(pending) { pending.size }
        if (choices > 0) return "Sync: $choices Conflict${if (choices == 1) "" else "s"}"
        val shortName = prefs.getString("hub_name", null)?.takeIf { it.isNotBlank() }?.take(14) ?: h.take(7)
        return "Sync: $shortName"
    }

    fun pendingConflictCount(): Int = synchronized(pending) { pending.size }

    // ---- Syncthing process and REST API ----

    private fun api(method: String, path: String, body: Any? = null, timeoutMs: Int = 5000): String {
        val c = URL("http://127.0.0.1:$guiPort$path").openConnection() as HttpURLConnection
        c.requestMethod = method
        c.connectTimeout = timeoutMs
        c.readTimeout = timeoutMs
        c.setRequestProperty("X-API-Key", apiKey)
        if (body != null) {
            c.doOutput = true
            c.setRequestProperty("Content-Type", "application/json")
            c.outputStream.use { it.write(body.toString().toByteArray()) }
        }
        try {
            if (c.responseCode !in 200..299) error("$method $path: HTTP ${c.responseCode}")
            return c.inputStream.bufferedReader().use { it.readText() }
        } finally {
            c.disconnect()
        }
    }

    private fun running(): Boolean = runCatching { api("GET", "/rest/system/ping", timeoutMs = 1000) }.isSuccess

    /** Starts Syncthing if it isn't running and waits for its API. Blocking; call off the main thread. */
    @Synchronized
    fun start(): Boolean {
        if (running()) return true
        if (!available) return false
        home.mkdirs()
        ProcessBuilder(
            binary.path,
            "serve",
            "--no-browser",
            "--no-restart",
            "--gui-address=127.0.0.1:$guiPort",
            "--gui-apikey=$apiKey",
        ).apply {
            environment().putAll(
                mapOf(
                    "HOME" to home.path,
                    "STHOMEDIR" to home.path,
                    "STNOUPGRADE" to "1",
                    "SQLITE_TMPDIR" to context.cacheDir.path,
                ),
            )
            redirectErrorStream(true)
            redirectOutput(File(home, "syncthing.log"))
        }.start()
        repeat(60) {
            if (running()) {
                configureOnce()
                return true
            }
            Thread.sleep(500)
        }
        Log.w(TAG, "Syncthing did not start, see ${home.path}/syncthing.log")
        return false
    }

    /** GET, change, PUT: HttpURLConnection can't send PATCH on every Android version. */
    private fun change(path: String, edit: JSONObject.() -> Unit) =
        api("PUT", path, JSONObject(api("GET", path)).apply(edit))

    private fun configureOnce() {
        if (prefs.getBoolean("configured", false)) return
        change("/rest/config/options") {
            put(
                "listenAddresses",
                JSONArray(listOf("tcp://:$listenPort", "quic://:$listenPort", "dynamic+https://relays.syncthing.net/endpoint")),
            )
            put("urAccepted", -1)
        }
        runCatching { api("DELETE", "/rest/config/folders/default") }
        change("/rest/config/devices/${myId()}") { put("name", deviceName) }
        prefs.edit().putBoolean("configured", true).apply()
    }

    fun myId(): String = JSONObject(api("GET", "/rest/system/status")).getString("myID")

    /** Devices on the local network, and devices that already asked to connect (the PC adding this one first). */
    fun nearby(): List<Pair<String, String>> {
        val me = myId()
        val found = linkedMapOf<String, String>()
        val pendingDevices = JSONObject(api("GET", "/rest/cluster/pending/devices"))
        for (id in pendingDevices.keys()) {
            found[id] = pendingDevices.getJSONObject(id).optString("name").ifEmpty { id.take(7) }
        }
        val seen = JSONObject(api("GET", "/rest/system/discovery"))
        val own = ownAddresses()
        for (id in seen.keys()) {
            val addresses = seen.getJSONObject(id).optJSONArray("addresses")
            val hosts = (0 until (addresses?.length() ?: 0)).map {
                addresses!!.getString(it).substringAfter("://").substringBeforeLast(':')
                    .removePrefix("[").removeSuffix("]").substringBefore('%')
            }
            // Another save-sync app on this same handheld (Calamansi / Duet Plus / Peanuts Native) is not a PC.
            if (hosts.any { it in own }) continue
            val host = hosts.firstOrNull { it.matches(Regex("""\d+\.\d+\.\d+\.\d+""")) } ?: hosts.firstOrNull().orEmpty()
            found.putIfAbsent(id, "Syncthing at $host")
        }
        found.remove(me)
        return found.toList()
    }

    private fun ownAddresses(): Set<String> = runCatching {
        java.net.NetworkInterface.getNetworkInterfaces().toList()
            .flatMap { it.inetAddresses.toList() }
            .mapNotNull { it.hostAddress?.substringBefore('%') }
            .toSet()
    }.getOrDefault(emptySet())

    /** The PC's own device name, once it has connected. */
    fun refreshHubName() {
        val id = hub ?: return
        runCatching { JSONObject(api("GET", "/rest/config/devices/$id")).optString("name") }.getOrNull()
            ?.takeIf { it.isNotEmpty() }?.let { prefs.edit().putString("hub_name", it).apply() }
    }

    /** Adds the hub and offers it the shared "calamansi-saves" folder (restricted to `3ds/` via .stignore). */
    fun connect(id: String, name: String) {
        api(
            "PUT",
            "/rest/config/devices/$id",
            JSONObject().put("deviceID", id).put("name", name).put("addresses", JSONArray(listOf("dynamic"))),
        )
        File(synced, ".stfolder").mkdirs()
        api(
            "PUT",
            "/rest/config/folders/$FOLDER",
            JSONObject()
                .put("id", FOLDER)
                .put("label", "Calamansi saves")
                .put("path", synced.path)
                .put("type", "sendreceive")
                .put("fsWatcherEnabled", true)
                .put("devices", JSONArray().put(JSONObject().put("deviceID", id))),
        )
        // Only this app's consoles (`!/3ds` + `*`): never touches Switch/GC/Wii/NDS/GBA saves in calamansi-saves.
        api(
            "POST",
            "/rest/db/ignores?folder=$FOLDER",
            JSONObject().put("ignore", JSONArray(consoles.map { "!/${it.id}" } + "*")),
        )
        prefs.edit().putString("hub", id).putString("hub_name", name).apply()
    }

    fun disconnect() {
        val id = hub ?: return
        context.getSystemService(JobScheduler::class.java)?.cancel(PERIODIC_JOB_ID)
        runCatching {
            api("DELETE", "/rest/config/folders/$FOLDER")
            api("DELETE", "/rest/config/devices/$id")
        }
        prefs.edit().remove("hub").remove("hub_name").apply()
    }

    fun hubOnline(): Boolean = hub?.let { id ->
        runCatching {
            JSONObject(api("GET", "/rest/system/connections")).getJSONObject("connections")
                .optJSONObject(id)?.optBoolean("connected") == true
        }.getOrDefault(false)
    } ?: false

    /** Whether the hub has added the saves folder. */
    fun folderAccepted(): Boolean = runCatching {
        JSONObject(api("GET", "/rest/db/completion?folder=$FOLDER&device=$hub")).optString("remoteState") == "valid"
    }.getOrDefault(false)

    /**
     * Rescans the synced folder and waits until it is connected to the hub and has nothing left to download.
     */
    fun waitInSync(timeoutMs: Long, skip: () -> Boolean = { false }): Boolean {
        rescan()
        val begin = System.currentTimeMillis()
        val end = begin + timeoutMs
        var quiet = 0
        while (System.currentTimeMillis() < end && !skip()) {
            val online = hubOnline()
            if (!online && System.currentTimeMillis() - begin > 3000) return false
            val idle = online && runCatching {
                val s = JSONObject(api("GET", "/rest/db/status?folder=$FOLDER"))
                s.optString("state") == "idle" && s.optLong("needTotalItems") == 0L
            }.getOrDefault(false)
            quiet = if (idle) quiet + 1 else 0
            if (quiet >= 2) return true
            Thread.sleep(700)
        }
        return false
    }

    // ---- reconciliation ----

    fun reconcile(console: SyncConsole): List<Conflict> {
        if (playing() == console.id) return emptyList()
        val remoteRoot = File(synced, console.id)
        // Held against a game, a restore or a save editor that has the saves open.
        return SaveVault(context.filesDir).lock(LOCK_WAIT_MS).use {
            val units = console.units(listUnits(remoteRoot, console.depth))
            val (conflicts, pushed) =
                reconcileUnits(units, remoteRoot, File(backups, console.id), db.of(console.id), console.links) {
                    Log.i(TAG, "${console.id} $it")
                }
            if (pushed) rescan()
            conflicts.map { group ->
                Conflict(console, group, units.filterKeys { console.links.group(it) == group }, remoteRoot)
            }
        }
    }

    /**
     * [files] were restored or imported, under the save lock. That counts as a change made here even when they are what
     * was synced last: without this, a newer save in the synced folder would replace them without asking.
     */
    fun replacedHere(consoleId: String, files: Collection<File>) {
        val console = consoles.first { it.id == consoleId }
        val state = db.of(consoleId)
        for ((unit, file) in console.units(listUnits(File(synced, consoleId), console.depth))) {
            if (file in files && state.base(unit) != null && hash(file) == state.base(unit)) db.forgetBase(consoleId, unit)
        }
    }

    @Synchronized
    fun resolve(c: Conflict, keepLocal: Boolean) {
        val id = c.console.id
        SaveVault(context.filesDir).lock(LOCK_WAIT_MS).use {
            resolveGroup(c.units, File(synced, id), File(backups, id), keepLocal, db.of(id), c.console.links)
        }
        forget(c)
        if (keepLocal) rescan()
    }

    private fun rescan() = runCatching { api("POST", "/rest/db/scan?folder=$FOLDER") }

    /**
     * Start, wait for the hub, reconcile. Null when the hub couldn't be reached (or [skip] said so).
     */
    @Synchronized
    fun sync(consoles: List<SyncConsole>, timeoutMs: Long, skip: () -> Boolean = { false }): List<Conflict>? {
        if (hub == null || skip()) return null
        val online = runCatching { start() && waitInSync(timeoutMs, skip) }
            .onFailure { Log.w(TAG, "Waiting for save sync", it) }.getOrDefault(false)
        if (!online || skip()) return null
        return consoles.flatMap { reconcile(it) }.also(::remember)
    }

    // ---- UI ----

    /** Syncs [consoleId]'s saves, asks about conflicts, then runs [launch]. Always launches, like Steam. */
    fun beforeLaunch(activity: Activity, consoleId: String, launch: () -> Unit) {
        val console = consoles.find { it.id == consoleId }
        if (hub == null || console == null || !available) return launch()
        val skipped = AtomicBoolean()
        val finished = AtomicBoolean()
        val dialog = progress(activity, "Syncing saves", "Checking $hubName for newer ${console.label} saves…")
            .setNegativeButton("Play now") { _, _ -> skipped.set(true) }.create()
        main.postDelayed({ if (!finished.get() && !activity.isFinishing) dialog.show() }, 1500)
        worker.execute {
            val began = System.currentTimeMillis()
            val conflicts = runCatching { sync(listOf(console), 10_000) { skipped.get() } }
                .onFailure { Log.w(TAG, "sync before launch", it) }.getOrNull()
            Log.i(
                TAG,
                "before launch ${console.id}: " + (conflicts?.let { "${it.size} conflicts" } ?: "hub unreachable") +
                    ", ${System.currentTimeMillis() - began} ms${if (skipped.get()) ", skipped" else ""}",
            )
            main.post {
                finished.set(true)
                if (dialog.isShowing) dialog.dismiss()
                if (activity.isFinishing || activity.isDestroyed) return@post
                if (skipped.get()) return@post launch()
                if (conflicts == null) {
                    Toast.makeText(activity, "Couldn't reach $hubName. Playing with this device's saves.", Toast.LENGTH_LONG).show()
                }
                askConflicts(activity, conflicts.orEmpty(), launch)
            }
        }
    }

    /** Uploads saves after a game exits via JobScheduler so background retries survive app exit. */
    fun afterExit(consoleId: String) {
        val index = consoles.indexOfFirst { it.id == consoleId }
        if (index < 0 || hub == null || !available) return
        val job = exitJob ?: return worker.execute { runCatching { upload(consoleId) } }
        val info = JobInfo.Builder(EXIT_JOB_ID + index, ComponentName(context, job))
            .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
            .setBackoffCriteria(30_000, JobInfo.BACKOFF_POLICY_EXPONENTIAL)
            .setExtras(PersistableBundle().apply { putString("console", consoleId) })
            .apply { if (Build.VERSION.SDK_INT >= 31) setExpedited(true) }
            .build()
        context.getSystemService(JobScheduler::class.java)?.schedule(info)
    }

    fun upload(consoleId: String): Boolean {
        val which = if (consoleId == EVERY) consoles else consoles.filter { it.id == consoleId }
        if (which.isEmpty() || hub == null || !available) return true
        if (playing() == consoleId) return false // its saves are open again: nothing was uploaded, so the job must come back
        sync(which, 15_000) ?: return false
        return waitUploaded(120_000)
    }

    fun schedulePeriodic() {
        val job = exitJob ?: return
        if (hub == null || !available) return
        val scheduler = context.getSystemService(JobScheduler::class.java) ?: return
        if (scheduler.getPendingJob(PERIODIC_JOB_ID) != null) return
        scheduler.schedule(
            JobInfo.Builder(PERIODIC_JOB_ID, ComponentName(context, job))
                .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
                .setPeriodic(15 * 60_000L)
                .setExtras(PersistableBundle().apply { putString("console", EVERY) })
                .build(),
        )
    }

    private fun waitUploaded(timeoutMs: Long): Boolean {
        val end = System.currentTimeMillis() + timeoutMs
        while (System.currentTimeMillis() < end) {
            val c = runCatching { JSONObject(api("GET", "/rest/db/completion?folder=$FOLDER&device=$hub")) }.getOrNull()
            if (c != null && c.optDouble("completion") >= 100.0 && c.optLong("needItems") == 0L) return true
            Thread.sleep(1000)
        }
        return false
    }

    fun syncAllInBackground(activity: Activity? = null) {
        if (hub == null || !available) return
        schedulePeriodic()
        val now = System.currentTimeMillis()
        if (now - lastAll >= 5 * 60_000) {
            lastAll = now
            worker.execute { runCatching { sync(consoles, 10_000) }.onFailure { Log.w(TAG, "sync all", it) } }
        }
        if (activity != null) worker.execute { main.post { askPending(activity) } }
    }

    private fun askPending(activity: Activity) {
        if (asking || activity.isFinishing || activity.isDestroyed) return
        val conflicts = synchronized(pending) { pending.values.toList() }
        if (conflicts.isEmpty()) return
        asking = true
        askConflicts(activity, conflicts) { asking = false }
    }

    private fun askConflicts(activity: Activity, conflicts: List<Conflict>, then: () -> Unit) {
        val c = conflicts.firstOrNull() ?: return then()
        val next = { askConflicts(activity, conflicts.drop(1), then) }
        val fmt = DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT)
        fun side(name: String, data: Conflict.Details, other: Conflict.Details): String {
            val date = if (data.modified > 0) fmt.format(Date(data.modified)) else "Date unknown"
            val size = if (data.bytes < 1024 * 1024) "${(data.bytes + 1023) / 1024} KB" else "%.1f MB".format(data.bytes / 1048576.0)
            return "$name${if (data.modified > other.modified) " (newer)" else ""}\n$date · $size"
        }
        val game = c.console.name(c.unit) ?: "${c.console.label} ${c.unit}"
        val left = if (conflicts.size > 1) " (${conflicts.size} to choose)" else ""
        MaterialAlertDialogBuilder(activity)
            .setTitle("Which save do you want to keep?$left")
            .setMessage(
                "$game changed on this device and on $hubName since they last matched.\n\n" +
                    side("This device", c.here, c.there) + "\n\n" +
                    side("Synced save", c.there, c.here) + "\n\n" +
                    "The save you replace is kept as a backup.",
            )
            .setCancelable(false)
            .setPositiveButton("Use synced save") { _, _ -> resolveThen(activity, c, false, next) }
            .setNegativeButton("Use this device's") { _, _ -> resolveThen(activity, c, true, next) }
            .setNeutralButton("Decide later") { _, _ -> forget(c); next() }
            .show()
    }

    private fun resolveThen(activity: Activity, c: Conflict, keepLocal: Boolean, then: () -> Unit) {
        worker.execute {
            val error = runCatching { resolve(c, keepLocal) }.exceptionOrNull()
            main.post {
                if (activity.isDestroyed || activity.isFinishing) return@post
                if (error != null) note(activity, "Couldn't copy the save: ${error.message}")
                then()
            }
        }
    }

    /** The settings entry: connect to the hub, or show sync state and its next action. */
    fun showSettings(activity: Activity, onChanged: (() -> Unit)? = null) {
        if (!available) {
            MaterialAlertDialogBuilder(activity)
                .setTitle("Save sync")
                .setMessage("Save sync isn't included in this build (no Syncthing binary for this CPU).")
                .setPositiveButton(android.R.string.ok, null)
                .show()
            return
        }
        if (hub == null) askConnect(activity, onChanged) else showStatus(activity, onChanged)
    }

    private fun askConnect(activity: Activity, onChanged: (() -> Unit)?) {
        MaterialAlertDialogBuilder(activity)
            .setTitle("Connect to Syncthing?")
            .setMessage(
                "Your 3DS saves sync with Syncthing on your PC over Wi-Fi (shared \"Calamansi saves\" folder, " +
                    "100% compatible with Calamansi), before and after every game. $appName finds the PC; you approve this device there once.",
            )
            .setPositiveButton("Connect") { _, _ ->
                if (Build.VERSION.SDK_INT >= 37) {
                    activity.requestPermissions(arrayOf("android.permission.ACCESS_LOCAL_NETWORK"), 0)
                }
                scan(activity, onChanged)
            }
            .setNeutralButton("Set up your PC") { _, _ -> openHubGuide(activity) }
            .setNegativeButton("Not now", null)
            .show()
    }

    private fun openHubGuide(activity: Activity) {
        runCatching { activity.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(HUB_GUIDE))) }
            .onFailure { note(activity, "Open $HUB_GUIDE on your PC to set it up.") }
    }

    private fun scan(activity: Activity, onChanged: (() -> Unit)?) {
        val dialog = progress(activity, "Looking for your PC", "Searching your Wi-Fi network…")
            .setNegativeButton(android.R.string.cancel, null)
            .show()
        worker.execute {
            val wifi = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
            val lock = wifi.createMulticastLock("calamansi-native-save-sync").apply { acquire() }
            var me: String? = null
            var found = emptyList<Pair<String, String>>()
            try {
                if (start()) {
                    me = myId()
                    for (second in 0 until 15) {
                        if (!dialog.isShowing) return@execute
                        found = runCatching { nearby() }.getOrDefault(found)
                        if (found.isNotEmpty() && second >= 2) break
                        Thread.sleep(1000)
                    }
                }
            } finally {
                if (lock.isHeld) lock.release()
            }
            main.post {
                if (!dialog.isShowing) return@post
                dialog.dismiss()
                if (me == null) {
                    MaterialAlertDialogBuilder(activity)
                        .setTitle("Save sync couldn't start")
                        .setMessage("Syncthing didn't start on this device. Try again, or restart $appName.")
                        .setPositiveButton("Try again") { _, _ -> scan(activity, onChanged) }
                        .setNegativeButton(android.R.string.cancel, null)
                        .show()
                    return@post
                }
                pick(activity, me!!, found, onChanged)
            }
        }
    }

    private fun pick(activity: Activity, me: String, found: List<Pair<String, String>>, onChanged: (() -> Unit)?) {
        val b = MaterialAlertDialogBuilder(activity)
        when {
            found.isEmpty() -> b.setTitle("No PC found")
                .setMessage(
                    "Check that Syncthing is running on your PC and that both are on the same Wi-Fi. Or add this " +
                        "device on the PC (Add Remote Device) with its ID:\n\n$me",
                )
                .setPositiveButton("Search again") { _, _ -> scan(activity, onChanged) }
                .setNeutralButton("Set up your PC") { _, _ -> openHubGuide(activity) }
            found.size == 1 -> b.setTitle("Connect to this PC?")
                .setMessage("${found[0].second}\n\nYou'll approve $deviceName on the PC next.")
                .setPositiveButton("Connect") { _, _ -> choose(activity, found[0], onChanged) }
                .setNeutralButton("Search again") { _, _ -> scan(activity, onChanged) }
            else -> b.setTitle("Choose your PC")
                .setItems(found.map { it.second }.toTypedArray()) { _, i -> choose(activity, found[i], onChanged) }
                .setNeutralButton("Search again") { _, _ -> scan(activity, onChanged) }
        }
        b.setNegativeButton(android.R.string.cancel, null).show()
    }

    private fun choose(activity: Activity, device: Pair<String, String>, onChanged: (() -> Unit)?) {
        val (id, label) = device
        worker.execute {
            val error = runCatching {
                connect(id, label.takeUnless { it.startsWith("Syncthing at ") }.orEmpty())
            }.exceptionOrNull()
            main.post {
                if (error != null) {
                    note(activity, "Couldn't add the PC: ${error.message}")
                } else {
                    onChanged?.invoke()
                    waitAccept(activity, onChanged)
                }
            }
        }
    }

    private fun waitAccept(activity: Activity, onChanged: (() -> Unit)?) {
        val ask = "On your PC, open Syncthing (http://127.0.0.1:8384) and click Add device for \"$deviceName\"."
        val dialog = progress(activity, "Approve on your PC", ask)
            .setNegativeButton("Later", null)
            .show()
        worker.execute {
            repeat(300) {
                if (!dialog.isShowing) return@execute
                val online = hubOnline()
                if (online) refreshHubName()
                if (online && folderAccepted()) {
                    main.post { dialog.setTitle("Connected to $hubName"); dialog.setMessage("Comparing 3DS saves…") }
                    val conflicts = runCatching { sync(consoles, 20_000) }.getOrNull()
                    main.post {
                        dialog.dismiss()
                        onChanged?.invoke()
                        note(activity, "Connected to $hubName. 3DS saves sync before and after every game.")
                        askConflicts(activity, conflicts.orEmpty()) { onChanged?.invoke() }
                    }
                    return@execute
                }
                main.post {
                    dialog.setMessage(
                        if (!online) ask else "Approved. If your PC also asks about the \"Calamansi saves\" folder, click Add.",
                    )
                }
                Thread.sleep(2000)
            }
        }
    }

    private fun showStatus(activity: Activity, onChanged: (() -> Unit)?) {
        val dialog = MaterialAlertDialogBuilder(activity)
            .setTitle("Save sync")
            .setMessage("Checking $hubName…")
            .setPositiveButton("Sync now", null)
            .setNeutralButton("Disconnect") { _, _ ->
                MaterialAlertDialogBuilder(activity)
                    .setTitle("Stop syncing with $hubName?")
                    .setMessage("Saves stay on this device and on the PC. You can connect again later.")
                    .setPositiveButton("Disconnect") { _, _ ->
                        worker.execute {
                            disconnect()
                            main.post {
                                onChanged?.invoke()
                                note(activity, "Save sync is off.")
                            }
                        }
                    }
                    .setNegativeButton(android.R.string.cancel, null)
                    .show()
            }
            .setNegativeButton("Close", null)
            .show()
        val primary = dialog.getButton(AlertDialog.BUTTON_POSITIVE)
        fun refresh(): Unit = worker.execute {
            val online = start() && hubOnline()
            if (online) refreshHubName()
            val waiting = online && !folderAccepted()
            val choices = synchronized(pending) { pending.size }
            val rows = db.perConsole()
            val text = buildString {
                append(
                    when {
                        !online -> "$hubName is offline. Saves sync when it's back."
                        waiting -> "Connected. On $hubName, add the \"Calamansi saves\" folder this device offers."
                        else -> "Connected to $hubName."
                    },
                )
                rows.values.maxOfOrNull { it.last }?.takeIf { it > 0 }?.let {
                    append("\nLast synced ${DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT).format(Date(it))}.")
                }
                append("\n\n")
                if (rows.isEmpty()) append("No 3DS saves synced yet.")
                for (c in consoles) {
                    val r = rows[c.id] ?: continue
                    append("${c.label}: ${r.synced} ${if (r.synced == 1) "save" else "saves"}")
                    if (r.conflicts > 0) append(", ${r.conflicts} to choose")
                    append('\n')
                }
                append("\nFolder: $FOLDER/3ds (shared with Calamansi)")
                append("\nThis device: $deviceName")
            }
            main.post {
                if (!dialog.isShowing) return@post
                dialog.setMessage(text.trimEnd())
                primary.text = if (choices > 0) "Choose saves ($choices)" else "Sync now"
                onChanged?.invoke()
            }
        }
        refresh()
        primary.setOnClickListener {
            if (synchronized(pending) { pending.isNotEmpty() }) {
                askConflicts(activity, synchronized(pending) { pending.values.toList() }) { refresh() }
                return@setOnClickListener
            }
            dialog.setMessage("Syncing…")
            worker.execute {
                val result = runCatching { sync(consoles, 15_000) }
                val conflicts = result.getOrNull()
                main.post {
                    if (!dialog.isShowing) return@post
                    if (result.isFailure) note(activity, "Save sync failed: ${result.exceptionOrNull()?.localizedMessage}")
                    else if (conflicts == null) note(activity, "Couldn't reach $hubName.")
                    else if (conflicts.isEmpty()) note(activity, "3DS saves are in sync.")
                    askConflicts(activity, conflicts.orEmpty()) { refresh() }
                }
            }
        }
    }

    private fun progress(activity: Activity, title: String, message: String): MaterialAlertDialogBuilder {
        val pad = (24 * activity.resources.displayMetrics.density).toInt()
        val bar = LinearProgressIndicator(activity).apply { isIndeterminate = true }
        val box = FrameLayout(activity).apply { setPadding(pad, pad / 3, pad, 0); addView(bar) }
        return MaterialAlertDialogBuilder(activity).setTitle(title).setMessage(message).setView(box).setCancelable(false)
    }

    private fun note(activity: Activity, text: String) {
        val root = activity.findViewById<View>(android.R.id.content) ?: return
        Snackbar.make(root, text, Snackbar.LENGTH_LONG).show()
    }

    // ---- SQLite: one row per save, the hash both sides agreed on at the last sync plus cached hashes ----

    private class Db(context: Context) : SQLiteOpenHelper(context, "save_sync.db", null, 2) {
        override fun onCreate(db: SQLiteDatabase) = db.execSQL(
            "CREATE TABLE saves(console TEXT NOT NULL, unit TEXT NOT NULL, base TEXT, state TEXT, synced_at INTEGER," +
                " local_stamp TEXT, local_hash TEXT, remote_stamp TEXT, remote_hash TEXT, PRIMARY KEY(console, unit))",
        )

        override fun onUpgrade(db: SQLiteDatabase, old: Int, new: Int) {
            if (old < 2) {
                // v2 moved 3DS savedata root to data/user/savedata/<TID>; re-reconcile cleanly against calamansi-saves.
                db.execSQL("DELETE FROM saves")
            }
        }

        private fun ensure(console: String, unit: String) = writableDatabase.insertWithOnConflict(
            "saves",
            null,
            ContentValues().apply { put("console", console); put("unit", unit) },
            SQLiteDatabase.CONFLICT_IGNORE,
        )

        private fun update(console: String, unit: String, values: ContentValues) {
            ensure(console, unit)
            writableDatabase.update("saves", values, "console=? AND unit=?", arrayOf(console, unit))
        }

        private fun get(console: String, unit: String, column: String): String? =
            readableDatabase.rawQuery("SELECT $column FROM saves WHERE console=? AND unit=?", arrayOf(console, unit))
                .use { if (it.moveToFirst()) it.getString(0) else null }

        fun base(console: String, unit: String): String? = get(console, unit, "base")

        fun hash(console: String, unit: String, side: String, file: File): String? {
            val s = stamp(file) ?: return null
            if (get(console, unit, "${side}_stamp") == s) return get(console, unit, "${side}_hash")
            val h = hash(file)
            update(console, unit, ContentValues().apply { put("${side}_stamp", s); put("${side}_hash", h) })
            return h
        }

        fun synced(console: String, unit: String, hash: String, state: String) = update(
            console,
            unit,
            ContentValues().apply { put("base", hash); put("state", state); put("synced_at", System.currentTimeMillis()) },
        )

        fun forgetBase(console: String, unit: String) =
            update(console, unit, ContentValues().apply { putNull("base") })

        fun state(console: String, unit: String, state: String) =
            update(console, unit, ContentValues().apply { put("state", state) })

        fun of(console: String) = object : SyncState {
            override fun hash(unit: String, side: String, file: File) = hash(console, unit, side, file)
            override fun base(unit: String) = base(console, unit)
            override fun synced(unit: String, hash: String, state: String) = synced(console, unit, hash, state)
            override fun conflict(unit: String) = state(console, unit, "conflict")
        }

        class Counts(val synced: Int, val conflicts: Int, val last: Long)

        fun perConsole(): Map<String, Counts> = readableDatabase.rawQuery(
            "SELECT console, SUM(state != 'conflict'), SUM(state = 'conflict'), MAX(synced_at) FROM saves" +
                " WHERE state IS NOT NULL GROUP BY console",
            null,
        ).use { c ->
            generateSequence { if (c.moveToNext()) c else null }
                .associate { it.getString(0) to Counts(it.getInt(1), it.getInt(2), if (it.isNull(3)) 0 else it.getLong(3)) }
        }
    }

    private var lastAll = 0L
    private val pending = linkedMapOf<String, Conflict>()
    private var asking = false

    private fun remember(conflicts: List<Conflict>) = synchronized(pending) {
        for (c in conflicts) pending["${c.console.id}/${c.unit}"] = c
    }

    private fun forget(c: Conflict) = synchronized(pending) { pending.remove("${c.console.id}/${c.unit}") }

    companion object {
        private const val TAG = "SaveSync"
        private const val HUB_GUIDE = "https://github.com/tapionallanaire/save-sync-hub"
        const val FOLDER = "calamansi-saves"
        private const val LOCK_WAIT_MS = 5_000L
        private const val EXIT_JOB_ID = 0x5a5e0100
        private const val PERIODIC_JOB_ID = 0x5a5e01ff
        const val EVERY = "*"
        private val worker = Executors.newSingleThreadExecutor()
        private val main = Handler(Looper.getMainLooper())
    }
}

/**
 * Uploads 3DS saves after a game ends (retried by JobScheduler until the PC has them) and runs the periodic sync.
 */
abstract class SaveSyncJob : JobService() {
    abstract fun saveSync(context: Context): SaveSync

    override fun onStartJob(params: JobParameters): Boolean {
        val console = params.extras.getString("console") ?: return false
        Thread {
            val done = runCatching { saveSync(applicationContext).upload(console) }
                .onFailure { Log.w("SaveSync", "exit upload $console", it) }.getOrDefault(false)
            val what = if (console == SaveSync.EVERY) "periodic sync" else "exit upload $console"
            Log.i("SaveSync", "$what: ${if (done) "on the PC" else "not yet, will retry"}")
            jobFinished(params, !done)
        }.start()
        return true
    }

    override fun onStopJob(params: JobParameters): Boolean = true
}
