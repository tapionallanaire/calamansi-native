package org.calamansi.native3ds

import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.widget.Toast
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.net.ConnectException
import java.net.SocketTimeoutException
import java.net.URL
import java.net.UnknownHostException
import java.nio.charset.StandardCharsets
import java.util.Locale
import java.util.zip.ZipFile
import java.util.zip.ZipInputStream
import javax.net.ssl.HttpsURLConnection

/**
 * On-demand GPU driver downloader & validator (`DriverFetch` / `DriverZip`).
 *
 * Lists `.zip` assets from public Adreno/Turnip GitHub releases only when tapped by the user,
 * validates `meta.json` + its referenced `.so` library inside the archive, saves the validated
 * package into `<filesDir>/gpu_drivers/`, and selects it immediately. Nothing is fetched in the
 * background and no driver binary is bundled in the APK.
 */
object GpuDriverDownloader {
    private const val MAX_ZIP_BYTES = 512L shl 20
    private const val MAX_META_BYTES = 64 * 1024
    private const val MAX_ENTRIES = 256
    private val uiHandler by lazy { Handler(Looper.getMainLooper()) }
    private val installLock = Any()

    data class DriverRepo(val repo: String, val label: String)

    data class ReleaseAsset(
        val repo: String,
        val tag: String,
        val name: String,
        val url: String,
        val sizeBytes: Long
    ) {
        fun label(): String =
            "$tag\n  $name  (${String.format(Locale.US, "%.1f MB", sizeBytes / 1048576.0)})"
    }

    data class InstalledDriver(
        val zipFile: File,
        val name: String,
        val version: String,
        val libraryName: String
    ) {
        fun label(): String = if (version.isBlank()) name else "$name ($version)"
    }

    val REPOS: List<DriverRepo> = listOf(
        DriverRepo("MrPurple666/purple-turnip", "Mr. Purple Turnip"),
        DriverRepo("K11MCH1/AdrenoToolsDrivers", "KIMCHI Turnip"),
        DriverRepo("whitebelyash/freedreno_turnip-CI", "whitebelyash Turnip CI"),
        DriverRepo("Weab-chan/freedreno_turnip-CI", "Weab-chan Freedreno CI"),
        DriverRepo("crueter/GameHub-8Elite-Drivers", "GameHub Adreno 8xx"),
        DriverRepo("StevenMXZ/Adreno-Tools-Drivers", "StevenMXZ Turnip and Qualcomm")
    )

    private class UserFailure(msg: String) : IOException(msg)

    fun driversDir(context: Context): File = File(context.filesDir, "gpu_drivers")

    private fun openHttps(urlStr: String, accept: String): HttpsURLConnection {
        val url = URL(urlStr)
        if (!url.protocol.equals("https", ignoreCase = true)) {
            throw UserFailure("Not an HTTPS link: $urlStr")
        }
        val conn = (url.openConnection() as HttpsURLConnection).apply {
            setRequestProperty("User-Agent", "CalamansiRS-driver-fetch")
            setRequestProperty("Accept", accept)
            connectTimeout = 15_000
            readTimeout = 30_000
            instanceFollowRedirects = true
        }
        val code = conn.responseCode
        if (code == 403 || code == 429) {
            conn.disconnect()
            throw UserFailure("GitHub rate limit reached; try again later")
        }
        if (code != 200) {
            conn.disconnect()
            throw UserFailure("GitHub returned HTTP $code")
        }
        return conn
    }

    private fun explain(t: Throwable): String = when (t) {
        is UnknownHostException, is ConnectException -> "No network (cannot reach GitHub)"
        is SocketTimeoutException -> "No network (GitHub timed out)"
        is UserFailure -> t.message ?: "Download failed"
        is JSONException -> "Could not parse GitHub response: ${t.message}"
        else -> t.message?.takeIf { it.isNotBlank() } ?: t.javaClass.simpleName
    }

    private fun safeFileBase(raw: String): String {
        val cleaned = raw
            .replace(Regex("[^A-Za-z0-9._-]+"), "_")
            .replace(Regex("^[._]+"), "")
        val trimmed = if (cleaned.length > 64) cleaned.substring(0, 64) else cleaned
        return trimmed.ifBlank { "custom_driver" }
    }

    /** Fetch `.zip` assets from a GitHub repository's releases (call off UI thread). */
    @Throws(IOException::class, JSONException::class)
    fun listAssets(repo: String): List<ReleaseAsset> {
        val conn = openHttps(
            "https://api.github.com/repos/$repo/releases?per_page=30",
            "application/vnd.github+json"
        )
        val body = try {
            conn.inputStream.use { String(it.readBytes(), StandardCharsets.UTF_8) }
        } finally {
            conn.disconnect()
        }
        val out = ArrayList<ReleaseAsset>()
        val releases = JSONArray(body)
        for (i in 0 until releases.length()) {
            val rel = releases.getJSONObject(i)
            if (rel.optBoolean("draft", false)) continue
            val tag = rel.optString("tag_name", rel.optString("name", "?"))
            val assets = rel.optJSONArray("assets") ?: continue
            for (j in 0 until assets.length()) {
                val a = assets.getJSONObject(j)
                val name = a.optString("name", "")
                val url = a.optString("browser_download_url", "")
                if (name.lowercase(Locale.ROOT).endsWith(".zip") && url.startsWith("https://")) {
                    out += ReleaseAsset(repo, tag, name, url, a.optLong("size", 0L))
                }
            }
        }
        return out
    }

    /**
     * Validate a driver `.zip` archive (contains `meta.json` + its `libraryName` `.so`)
     * and atomically move it into `<filesDir>/gpu_drivers/<safeName>.zip`.
     */
    @Throws(IOException::class)
    fun validateAndInstallZip(context: Context, tmpZip: File, fallbackName: String): InstalledDriver {
        synchronized(installLock) {
            val root = driversDir(context)
            if (!root.isDirectory && !root.mkdirs()) {
                throw UserFailure("Cannot create ${root.absolutePath}")
            }
            var metaJsonBytes: ByteArray? = null
            val foundNames = HashSet<String>()
            val headers = HashMap<String, ByteArray>()
            var entries = 0
            try {
                ZipInputStream(FileInputStream(tmpZip)).use { zis ->
                    val buf = ByteArray(1 shl 15)
                    while (true) {
                        val entry = zis.nextEntry ?: break
                        if (entry.isDirectory) continue
                        val flatName = File(entry.name.replace('\\', '/')).name
                        if (flatName.isEmpty() || flatName.startsWith(".")) continue
                        if (++entries > MAX_ENTRIES) {
                            throw UserFailure("More than $MAX_ENTRIES files: not a driver zip")
                        }
                        foundNames += flatName
                        if (flatName.endsWith(".so")) headers[flatName] = readHeader(zis)
                        if (flatName.equals("meta.json", ignoreCase = true)) {
                            val baos = java.io.ByteArrayOutputStream()
                            var total = 0
                            while (true) {
                                val r = zis.read(buf)
                                if (r <= 0) break
                                total += r
                                if (total > MAX_META_BYTES) {
                                    throw UserFailure("meta.json is too large")
                                }
                                baos.write(buf, 0, r)
                            }
                            metaJsonBytes = baos.toByteArray()
                        }
                    }
                }
            } catch (e: UserFailure) {
                throw e
            } catch (e: Exception) {
                throw UserFailure("Invalid or damaged driver zip (${e.message ?: e.javaClass.simpleName})")
            }

            val rawMeta = metaJsonBytes
                ?: throw UserFailure("No meta.json in zip: not an AdrenoTools driver package")
            val meta = try {
                JSONObject(String(rawMeta, StandardCharsets.UTF_8))
            } catch (e: JSONException) {
                throw UserFailure("Invalid meta.json in zip")
            }
            val libName = meta.optString("libraryName", "").trim()
            if (libName.isEmpty() || libName.contains("/") || libName.contains("\\") || !foundNames.contains(libName)) {
                throw UserFailure("meta.json library '${libName.ifEmpty { "(none)" }}' missing from zip")
            }
            if (!libName.matches(LIBRARY_NAME) || !isArm64Library(headers[libName] ?: ByteArray(0))) {
                throw UserFailure("'$libName' is not an arm64 driver library")
            }
            val minApi = meta.optInt("minApi", meta.optInt("minApiVersion", 0))
            if (minApi > Build.VERSION.SDK_INT) {
                throw UserFailure("This driver needs Android API $minApi, this device has ${Build.VERSION.SDK_INT}")
            }
            val drvName = meta.optString("name", "").trim().ifEmpty { fallbackName }
            val drvVer = meta.optString("driverVersion", "").trim()
            val fileBase = safeFileBase(fallbackName.ifBlank { drvName })
            val dst = File(root, "$fileBase.zip")
            val backup = File(root, ".replaced-$fileBase.zip")
            if (backup.exists()) backup.delete()
            if (dst.exists() && !dst.renameTo(backup)) {
                throw UserFailure("Cannot replace existing ${dst.name}")
            }
            val moved = tmpZip.renameTo(dst) || run {
                try {
                    FileInputStream(tmpZip).use { inp ->
                        FileOutputStream(dst).use { out ->
                            inp.copyTo(out, 65536)
                        }
                    }
                    true
                } catch (_: IOException) {
                    false
                }
            }
            if (!moved) {
                if (backup.exists()) backup.renameTo(dst)
                throw UserFailure("Cannot write ${dst.name}")
            }
            if (backup.exists()) backup.delete()
            return InstalledDriver(dst, drvName, drvVer, libName)
        }
    }

    private val LIBRARY_NAME = Regex("[A-Za-z0-9._-]+\\.so")

    private fun readHeader(input: InputStream): ByteArray {
        val header = ByteArray(20)
        var got = 0
        while (got < header.size) {
            val r = input.read(header, got, header.size - got)
            if (r <= 0) break
            got += r
        }
        return header.copyOf(got)
    }

    /**
     * The library Vulkan loads for the driver at [path]: an installed package's own, unpacked with
     * the libraries it brings the first time and again when the package changes. A path that can't
     * give one comes back as it is, which the native side turns down with the reason.
     */
    fun libraryFor(context: Context, path: String): String {
        val zip = File(path)
        if (!path.endsWith(".zip", ignoreCase = true) || !zip.isFile) return path
        synchronized(installLock) {
            return try {
                unpack(zip, File(driversDir(context), ".unpacked/${zip.nameWithoutExtension}")) { meta ->
                    JSONObject(meta).getString("libraryName").trim()
                }.absolutePath
            } catch (e: Exception) {
                Log.w("CalamansiNative", "could not unpack the driver ${zip.name}: ${e.message}")
                path
            }
        }
    }

    /**
     * The driver library of the package [zip], which [libraryName] reads from its meta.json, in a
     * folder below [root] that is there whole or not at all.
     */
    @Throws(IOException::class, JSONException::class)
    internal fun unpack(zip: File, root: File, libraryName: (String) -> String): File = ZipFile(zip).use { pack ->
        val files = pack.entries().asSequence().filterNot { it.isDirectory }.associateBy { File(it.name).name }
        val meta = files.entries.firstOrNull { it.key.equals("meta.json", ignoreCase = true) }?.value
            ?: throw UserFailure("No meta.json in zip")
        if (meta.size > MAX_META_BYTES) throw UserFailure("meta.json is too large")
        val name = libraryName(String(pack.getInputStream(meta).use { it.readBytes() }, StandardCharsets.UTF_8))
        if (!name.matches(LIBRARY_NAME)) throw UserFailure("bad library name '$name'")
        if (name !in files) throw UserFailure("'$name' is missing from zip")
        val dir = File(root, "${zip.length()}-${zip.lastModified()}")
        if (!dir.isDirectory) {
            root.deleteRecursively()
            val partial = File(root, "partial")
            if (!partial.mkdirs()) throw UserFailure("Cannot create ${partial.absolutePath}")
            var left = MAX_ZIP_BYTES
            for ((library, entry) in files) {
                if (!library.matches(LIBRARY_NAME)) continue
                pack.getInputStream(entry).use { input ->
                    FileOutputStream(File(partial, library)).use { out ->
                        val buf = ByteArray(65536)
                        while (true) {
                            val r = input.read(buf)
                            if (r <= 0) break
                            left -= r
                            if (left < 0) throw UserFailure("The driver is too large")
                            out.write(buf, 0, r)
                        }
                    }
                }
            }
            if (!partial.renameTo(dir)) throw UserFailure("Cannot write ${dir.absolutePath}")
        }
        File(dir, name)
    }

    /** The name of the driver package a library came from, or the library's own. */
    fun labelOf(library: String): String {
        val file = File(library)
        val root = file.parentFile?.parentFile
        return if (root?.parentFile?.name == ".unpacked") root.name else file.name
    }

    /** Import a user-picked `.zip` `Uri` (off UI thread). */
    fun importFromUri(activity: Activity, uri: Uri, onInstalled: (InstalledDriver) -> Unit) {
        val last = uri.lastPathSegment?.replace(Regex(".*[/:]"), "") ?: "custom_driver.zip"
        val fallback = last.replace(Regex("(?i)(\\.adpkg)?\\.zip$"), "")
        val wait = showBusy(activity, "Installing $last...")
        Thread({
            var installed: InstalledDriver? = null
            var fail: String? = null
            val tmp = File.createTempFile("driver-import-", ".zip", activity.cacheDir)
            try {
                activity.contentResolver.openInputStream(uri).use { inp: InputStream? ->
                    if (inp == null) throw UserFailure("Cannot open selected file")
                    FileOutputStream(tmp).use { out ->
                        val buf = ByteArray(1 shl 16)
                        var total = 0L
                        while (true) {
                            val r = inp.read(buf)
                            if (r <= 0) break
                            total += r
                            if (total > MAX_ZIP_BYTES) throw UserFailure("Driver zip exceeds 512 MB limit")
                            out.write(buf, 0, r)
                        }
                    }
                }
                installed = validateAndInstallZip(activity, tmp, fallback)
            } catch (t: Throwable) {
                fail = explain(t)
            } finally {
                if (tmp.exists()) tmp.delete()
            }
            val got = installed
            val err = fail
            uiHandler.post {
                if (!activity.isFinishing && !activity.isDestroyed) {
                    runCatching { wait.dismiss() }
                    if (err != null || got == null) {
                        Toast.makeText(activity, "Driver not installed: ${err ?: "Unknown error"}", Toast.LENGTH_LONG).show()
                    } else {
                        Toast.makeText(activity, "Installed & selected ${got.label()}", Toast.LENGTH_LONG).show()
                        onInstalled(got)
                    }
                }
            }
        }, "calamansi-driver-import").start()
    }

    fun listInstalled(context: Context): List<File> {
        val root = File(context.filesDir, "gpu_drivers")
        return root.listFiles()
            ?.filter { it.isFile && (it.name.endsWith(".zip", ignoreCase = true) || it.name.endsWith(".so", ignoreCase = true)) }
            ?.sortedBy { it.name.lowercase() }
            ?: emptyList()
    }

    /** Show the repository picker dialog -> release asset list -> download & install. */
    fun showDownloadDialog(activity: Activity, onInstalled: (InstalledDriver) -> Unit) {
        val labels = REPOS.map { "${it.label}\n  github.com/${it.repo}" }.toTypedArray()
        AlertDialog.Builder(activity)
            .setTitle("Download GPU Driver (GitHub Releases)")
            .setItems(labels) { _, which ->
                showRepoReleases(activity, REPOS[which], onInstalled)
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun showRepoReleases(
        activity: Activity,
        repo: DriverRepo,
        onInstalled: (InstalledDriver) -> Unit
    ) {
        val wait = showBusy(activity, "Reading releases from ${repo.repo}...")
        Thread({
            var assets: List<ReleaseAsset>? = null
            var fail: String? = null
            try {
                assets = listAssets(repo.repo)
            } catch (t: Throwable) {
                fail = explain(t)
            }
            val got = assets
            val err = fail
            uiHandler.post {
                if (activity.isFinishing || activity.isDestroyed) return@post
                runCatching { wait.dismiss() }
                if (err != null) {
                    Toast.makeText(activity, "${repo.label}: $err", Toast.LENGTH_LONG).show()
                    return@post
                }
                if (got.isNullOrEmpty()) {
                    Toast.makeText(activity, "${repo.label}: no .zip assets found in releases", Toast.LENGTH_LONG).show()
                    return@post
                }
                val labels = got.map { it.label() }.toTypedArray()
                AlertDialog.Builder(activity)
                    .setTitle("${repo.label} (${got.size} drivers)")
                    .setItems(labels) { _, which ->
                        downloadAndInstall(activity, got[which], onInstalled)
                    }
                    .setNegativeButton("Back") { _, _ -> showDownloadDialog(activity, onInstalled) }
                    .show()
            }
        }, "calamansi-driver-list").start()
    }

    private fun downloadAndInstall(
        activity: Activity,
        asset: ReleaseAsset,
        onInstalled: (InstalledDriver) -> Unit
    ) {
        val wait = showBusy(activity, "Downloading ${asset.name}...")
        Thread({
            var installed: InstalledDriver? = null
            var fail: String? = null
            val tmp = File.createTempFile("driver-dl-", ".zip", activity.cacheDir)
            try {
                if (asset.sizeBytes > MAX_ZIP_BYTES) {
                    throw UserFailure("Zip is larger than 512 MB: not a driver package")
                }
                val conn = openHttps(asset.url, "application/octet-stream")
                try {
                    conn.inputStream.use { inp ->
                        FileOutputStream(tmp).use { out ->
                            val buf = ByteArray(1 shl 16)
                            var total = 0L
                            while (true) {
                                val r = inp.read(buf)
                                if (r <= 0) break
                                total += r
                                if (total > MAX_ZIP_BYTES) {
                                    throw UserFailure("Download exceeds 512 MB limit")
                                }
                                out.write(buf, 0, r)
                            }
                        }
                    }
                } finally {
                    conn.disconnect()
                }
                val fallback = asset.name.replace(Regex("(?i)(\\.adpkg)?\\.zip$"), "")
                installed = validateAndInstallZip(activity, tmp, fallback)
            } catch (t: Throwable) {
                fail = explain(t)
            } finally {
                if (tmp.exists()) tmp.delete()
            }
            val got = installed
            val err = fail
            uiHandler.post {
                if (activity.isFinishing || activity.isDestroyed) return@post
                runCatching { wait.dismiss() }
                if (err != null || got == null) {
                    Toast.makeText(activity, "Driver not installed: ${err ?: "Unknown error"}", Toast.LENGTH_LONG).show()
                    return@post
                }
                Toast.makeText(activity, "Installed & selected ${got.label()}", Toast.LENGTH_LONG).show()
                onInstalled(got)
            }
        }, "calamansi-driver-dl").start()
    }

    private fun showBusy(activity: Activity, msg: String): AlertDialog =
        AlertDialog.Builder(activity)
            .setMessage(msg)
            .setCancelable(false)
            .create()
            .also { it.show() }
}

/** Whether a file starting with these bytes is an ELF shared library for arm64. */
internal fun isArm64Library(header: ByteArray): Boolean {
    fun half(at: Int) = (header[at].toInt() and 0xff) or ((header[at + 1].toInt() and 0xff) shl 8)
    val magic = byteArrayOf(0x7f, 0x45, 0x4c, 0x46, 2, 1)
    return header.size >= 20 && header.copyOf(6).contentEquals(magic) && half(16) == 3 && half(18) == 183
}
