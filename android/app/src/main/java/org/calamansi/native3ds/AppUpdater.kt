package org.calamansi.native3ds

import android.app.Activity
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageInfo
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import android.net.Uri
import android.provider.Settings
import android.util.Log
import android.widget.Toast
import androidx.core.content.ContextCompat
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.objects
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Toasts
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest
import java.util.Locale
import java.util.UUID
import java.util.concurrent.Executors

/**
 * Updates from this app's own GitHub releases, installed only when the player says yes. A release must carry
 * calamansi-native-v<version>.apk and give its SHA-256 in its notes (tools/release_apk.py writes both); the download must
 * match that, be this app, have a higher version code and be signed by the installed app's signer. A release that
 * matched its hash but can't update this app is remembered, so it is never downloaded or offered again.
 */
object AppUpdater {
    private const val TAG = "CalamansiNative"
    private const val REPO = "tapionallanaire/calamansi-native"
    private const val DOWNLOADS = "https://github.com/$REPO/releases/download/"
    private const val MAX_APK = 1L shl 30
    private const val DAY_MS = 24 * 60 * 60 * 1000L
    private const val REFUSED = "update_refused"
    private const val CHECKED = "update_checked_ms"
    const val AT_START = "update_check_at_start"
    private val SHA256 = Regex("sha-?256\\W{0,6}([0-9a-f]{64})", RegexOption.IGNORE_CASE)

    private val worker = Executors.newSingleThreadExecutor()

    data class Asset(val name: String, val url: String, val size: Long)
    data class Release(val tag: String, val notes: String, val apk: Asset, val sha256: String)

    /** The release's file, but one that can never update this app. */
    private class Refused(reason: String) : IOException(reason)

    // ---- the rules (UpdaterRulesTest) ----

    private val TEST_STAGE = Regex("-(alpha|beta|pre|rc)[.-]?(\\d{0,6})", RegexOption.IGNORE_CASE)

    /**
     * Whether [tag] ("v0.3.0") is a higher version than [current]; a tag without a version never is. A finished version
     * comes after its own test versions (v0.3.0-rc2). Any other word behind the numbers says nothing.
     */
    fun newer(tag: String, current: String): Boolean {
        fun numbers(v: String) = Regex("\\d+(?:\\.\\d+)*").find(v)?.value?.split(".")?.map { it.toIntOrNull() ?: return null }
        val a = numbers(tag) ?: return false
        val b = numbers(current) ?: return false
        for (i in 0 until maxOf(a.size, b.size)) {
            val x = a.getOrElse(i) { 0 }
            val y = b.getOrElse(i) { 0 }
            if (x != y) return x > y
        }
        // "s": after every name of a test stage
        fun stage(v: String) = TEST_STAGE.find(v)?.let { it.groupValues[1].lowercase(Locale.ROOT) to (it.groupValues[2].toIntOrNull() ?: 0) } ?: ("s" to 0)
        return compareValuesBy(stage(tag), stage(current), { it.first }, { it.second }) > 0
    }

    /** The highest version of a list of releases, test versions too. Drafts and releases without a version are none. */
    fun highest(releases: List<JSONObject>): JSONObject? = releases
        .filter { !it.optBoolean("draft") && newer(it.optString("tag_name"), "0") }
        .reduceOrNull { best, one -> if (newer(one.getString("tag_name"), best.getString("tag_name"))) one else best }

    /** The one SHA-256 the notes give; null for none. Two different ones are an error. */
    @Throws(IOException::class)
    fun notesSha256(notes: String): String? {
        val all = SHA256.findAll(notes).map { it.groupValues[1].lowercase(Locale.ROOT) }.toSet()
        if (all.size > 1) throw IOException("The release notes give two different SHA-256s")
        return all.firstOrNull()
    }

    /** The release's own APK. The debug build and any other file attached are not it. */
    @Throws(IOException::class)
    fun apkAsset(tag: String, assets: List<Asset>): Asset {
        val wanted = "calamansi-native-v${tag.removePrefix("v")}.apk"
        val apk = assets.firstOrNull { it.name == wanted } ?: throw IOException("$tag has no $wanted")
        if (!apk.url.startsWith(DOWNLOADS)) throw IOException("$wanted is not served from this app's releases")
        if (apk.size !in 1..MAX_APK) throw IOException("$wanted has no usable size")
        return apk
    }

    /** Why an APK can't update the installed app, or null. A key change needs the old signer in the new one's history. */
    fun archiveRefusal(
        installedPackage: String, installedCode: Long, installedSigners: Set<String>,
        pkg: String?, code: Long, signers: Set<String>,
    ): String? = when {
        pkg == null -> "the download is not an Android app"
        pkg != installedPackage -> "the download is another app ($pkg)"
        code <= installedCode -> "its version code $code is not newer than the installed $installedCode"
        !signers.containsAll(installedSigners) || installedSigners.isEmpty() -> "it is signed with another key than the installed app"
        else -> null
    }

    fun refusal(tag: String, sha256: String, reason: String) = "$tag\n$sha256\n$reason"
    fun refusedBefore(stored: String, tag: String, sha256: String): String? =
        stored.split("\n", limit = 3).takeIf { it.size == 3 && it[0] == tag && it[1] == sha256 }?.get(2)

    // ---- checking ----

    /** At the launcher's start: once a day at most, and silent unless there is a newer release. */
    fun checkAtStart(activity: Activity) {
        if (BuildConfig.TEST_BUILD) return // a release is another app's
        val prefs = appPrefs(activity)
        val now = System.currentTimeMillis()
        if (!prefs.getBoolean(AT_START, true) || now - prefs.getLong(CHECKED, 0) in 0 until DAY_MS) return
        prefs.edit().putLong(CHECKED, now).apply()
        check(activity, quiet = true)
    }

    fun check(activity: Activity, quiet: Boolean = false) {
        val app = activity.applicationContext
        worker.execute {
            val result = runCatching { latest(app) }
            result.exceptionOrNull()?.let { Log.w(TAG, "Looking for an update", it) }
            onUi(activity) {
                val release = result.getOrNull()
                when {
                    release != null -> offer(activity, release)
                    quiet -> {}
                    result.isSuccess -> say(activity, "${BuildConfig.APP_NAME} ${installed(app).versionName} is up to date.")
                    else -> say(activity, "No update: ${result.exceptionOrNull()?.message}")
                }
            }
        }
    }

    /** The newest release when it is newer than this app. */
    private fun latest(app: Context): Release? {
        val (tag, notes, assets) = try {
            val tests = SettingsStore.of(app).number("update_channel") == 1
            // "latest" is the newest finished version: GitHub leaves drafts and test versions out
            val body = open("https://api.github.com/repos/$REPO/releases" + if (tests) "?per_page=20" else "/latest").run {
                try { inputStream.use { it.readBytes().decodeToString() } } finally { disconnect() }
            }
            val json = if (tests) highest(JSONArray(body).objects()) ?: return null else JSONObject(body)
            val list = json.getJSONArray("assets")
            Triple(json.getString("tag_name"), json.optString("body"), (0 until list.length()).map { list.getJSONObject(it) }.map {
                Asset(it.getString("name"), it.getString("browser_download_url"), it.optLong("size"))
            })
        } catch (e: JSONException) {
            throw IOException("GitHub's answer could not be read", e)
        }
        if (!newer(tag, installed(app).versionName.orEmpty())) return null
        val sha256 = notesSha256(notes) ?: throw IOException("$tag gives no SHA-256 to check it against")
        refusedBefore(appPrefs(app).getString(REFUSED, "").orEmpty(), tag, sha256)?.let { throw IOException("$tag can't update this app: $it") }
        return Release(tag, notes, apkAsset(tag, assets), sha256)
    }

    private fun offer(activity: Activity, release: Release) {
        Sheet(activity)
            .setTitle("${BuildConfig.APP_NAME} ${release.tag}")
            .setMessage("${release.notes.replace(SHA256, "").trim().take(4000)}\n\nDownload: ${Sizes.text(release.apk.size)}")
            .setPositiveButton("Update") { _, _ -> download(activity, release) }
            .setNegativeButton("Not now", null)
            .show()
    }

    // ---- downloading and installing ----

    private fun download(activity: Activity, release: Release) {
        if (!activity.packageManager.canRequestPackageInstalls()) {
            say(activity, "Allow Calamansi Native to install updates, then check again.")
            activity.startActivity(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:${activity.packageName}")))
            return
        }
        val app = activity.applicationContext
        val dialog = Sheet(activity).setTitle("Updating").setMessage("Downloading ${release.tag}…").setCancelable(false).show()
        worker.execute {
            val error = runCatching {
                val apk = fetch(app, release) { percent -> onUi(activity) { Sheet.message(dialog, "Downloading ${release.tag}… $percent%") } }
                install(app, apk) { failure -> if (failure != null) app.mainExecutor.execute { say(app, "Not updated: $failure") } }
            }.exceptionOrNull()
            if (error != null) Log.w(TAG, "Updating to ${release.tag}", error)
            onUi(activity) {
                dialog.dismiss()
                if (error != null) say(activity, "${release.tag} was not installed: ${error.message}")
            }
        }
    }

    private fun fetch(app: Context, release: Release, progress: (Long) -> Unit): File {
        val folder = File(app.cacheDir, "update").apply { mkdirs() }
        folder.listFiles().orEmpty().forEach { it.delete() }
        val apk = File(folder, "update.apk")
        val digest = MessageDigest.getInstance("SHA-256")
        val connection = open(release.apk.url)
        try {
            connection.inputStream.use { input ->
                apk.outputStream().use { out ->
                    val buffer = ByteArray(1 shl 16)
                    var got = 0L
                    var shown = -1L
                    while (true) {
                        val n = input.read(buffer)
                        if (n < 0) break
                        got += n
                        if (got > release.apk.size) throw IOException("the download is larger than the release says")
                        out.write(buffer, 0, n)
                        digest.update(buffer, 0, n)
                        val percent = got * 100 / release.apk.size
                        if (percent != shown) progress(percent.also { shown = it })
                    }
                    if (got != release.apk.size) throw IOException("the download was cut short")
                }
            }
            if (digest.digest().joinToString("") { "%02x".format(it) } != release.sha256) throw IOException("the download doesn't match the release's SHA-256")
            val installed = installed(app)
            @Suppress("DEPRECATION") // null signing info for archives on some versions without the old flag
            val archive = app.packageManager.getPackageArchiveInfo(apk.path, PackageManager.GET_SIGNING_CERTIFICATES)
            archiveRefusal(
                app.packageName, installed.longVersionCode, signers(installed, history = false),
                archive?.packageName, archive?.longVersionCode ?: 0, archive?.let { signers(it, history = true) }.orEmpty(),
            )?.let { throw Refused(it) }
            return apk
        } catch (e: IOException) {
            apk.delete()
            if (e is Refused) appPrefs(app).edit().putString(REFUSED, refusal(release.tag, release.sha256, e.message!!)).commit()
            throw e
        } finally {
            connection.disconnect()
        }
    }

    private fun signers(info: PackageInfo, history: Boolean): Set<String> {
        val signing = info.signingInfo ?: return emptySet()
        val certificates = if (history && !signing.hasMultipleSigners()) signing.signingCertificateHistory else signing.apkContentsSigners
        return certificates.orEmpty().map { c ->
            MessageDigest.getInstance("SHA-256").digest(c.toByteArray()).joinToString("") { "%02x".format(it) }
        }.toSet()
    }

    private fun installed(app: Context): PackageInfo =
        app.packageManager.getPackageInfo(app.packageName, PackageManager.GET_SIGNING_CERTIFICATES)

    /** Hands the APK to Android's installer, which asks the player. [done] gets the reason when it wasn't installed. */
    private fun install(app: Context, apk: File, done: (String?) -> Unit) {
        val installer = app.packageManager.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL).apply { setAppPackageName(app.packageName) }
        val id = installer.createSession(params)
        // an action no other app can guess: Android before 13 ignores the not-exported flag
        val action = "${app.packageName}.UPDATE_RESULT.${UUID.randomUUID()}"
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, result: Intent) {
                val status = result.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)
                if (status == PackageInstaller.STATUS_PENDING_USER_ACTION) {
                    @Suppress("DEPRECATION")
                    val confirm = result.getParcelableExtra<Intent>(Intent.EXTRA_INTENT)
                    if (confirm != null) {
                        app.startActivity(confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                        return
                    }
                }
                app.unregisterReceiver(this)
                apk.delete()
                done(if (status == PackageInstaller.STATUS_SUCCESS) null else result.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE) ?: "status $status")
            }
        }
        ContextCompat.registerReceiver(app, receiver, IntentFilter(action), ContextCompat.RECEIVER_NOT_EXPORTED)
        try {
            installer.openSession(id).use { session ->
                session.openWrite("update.apk", 0, apk.length()).use { out ->
                    apk.inputStream().use { it.copyTo(out) }
                    session.fsync(out)
                }
                val intent = Intent(action).setPackage(app.packageName)
                session.commit(PendingIntent.getBroadcast(app, id, intent, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE).intentSender)
            }
        } catch (e: Exception) {
            app.unregisterReceiver(receiver)
            runCatching { installer.abandonSession(id) }
            throw if (e is IOException) e else IOException(e.message, e)
        }
    }

    private fun open(url: String): HttpURLConnection {
        val connection = URL(url).openConnection() as HttpURLConnection
        connection.connectTimeout = 15_000
        connection.readTimeout = 30_000
        connection.setRequestProperty("User-Agent", "CalamansiNative")
        val code = connection.responseCode
        if (code == 200) return connection
        connection.disconnect()
        throw IOException(
            when (code) {
                404 -> "there is no public release yet"
                403, 429 -> "GitHub is limiting this network, try again later"
                else -> "GitHub answered $code"
            },
        )
    }

    private fun onUi(activity: Activity, block: () -> Unit) =
        activity.runOnUiThread { if (!activity.isFinishing && !activity.isDestroyed) block() }

    private fun say(context: Context, text: String) = Toasts.makeText(context, text, Toast.LENGTH_LONG).show()
}
