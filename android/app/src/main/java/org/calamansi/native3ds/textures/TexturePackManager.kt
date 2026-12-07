package org.calamansi.native3ds.textures

import android.content.Context
import android.net.Uri
import android.provider.OpenableColumns
import org.apache.commons.compress.archivers.sevenz.SevenZFile
import org.apache.commons.compress.archivers.zip.ZipFile
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URI
import java.net.URLEncoder
import java.security.MessageDigest
import java.util.Locale

/**
 * Downloads, validates, extracts, enables/disables, and purges Citra/Azahar HD texture packs
 * directly into Zakuro's active texture folder: `<filesDir>/data/mods/<TID_UPPER>/textures/`.
 *
 * Supports `.zip` and `.7z` archives (including multi-part packs like ORAS Part-1.7z + Part-2.7z),
 * zip-slip sanitization, automatic `pack.json` / `tex1_*` root re-rooting, and live GameBanana apiv11 lookup.
 */
object TexturePackManager {
    private const val USER_AGENT = "CalamansiNative/0.2.0"
    private const val GB_BASE = "https://gamebanana.com/apiv11/"
    private const val META_FILE = ".calamansi_pack_meta.json"

    data class InstalledInfo(
        val titleId: String,
        val enabled: Boolean,
        val packName: String,
        val author: String,
        val pngCount: Int,
        val unsupportedCount: Int,
        val totalBytes: Long,
    )

    data class GbMod(
        val id: Long,
        val name: String,
        val author: String,
        val category: String,
        val gameName: String,
        val likes: Int,
        val hasFiles: Boolean,
    )

    data class GbFile(
        val id: Long,
        val name: String,
        val size: Long,
        val md5: String,
        val downloadUrl: String,
        val avResult: String,
    )

    class NotATexturePackException : IOException("Archive does not contain Citra/Azahar custom textures (pack.json or tex1_*.png).")
    class ChecksumMismatchException : IOException("Downloaded file MD5 checksum did not match.")

    // ---- Zakuro directory layout: <filesDir>/data/mods/<TID_UPPER>/textures ----

    fun activeDir(context: Context, titleIdHex: String): File =
        File(File(File(context.filesDir, "data"), "mods"), "${titleIdHex.uppercase(Locale.ROOT)}/textures")

    fun disabledDir(context: Context, titleIdHex: String): File =
        File(File(File(context.filesDir, "data"), "mods"), "${titleIdHex.uppercase(Locale.ROOT)}/textures.disabled")

    fun inspect(context: Context, titleIdHex: String): InstalledInfo? {
        val tid = titleIdHex.uppercase(Locale.ROOT)
        val act = activeDir(context, tid)
        val dis = disabledDir(context, tid)
        val (dir, enabled) = when {
            act.isDirectory -> act to true
            dis.isDirectory -> dis to false
            else -> return null
        }
        var pngs = 0
        var unsupported = 0
        var bytes = 0L
        dir.walkTopDown().forEach { f ->
            if (f.isFile && f.name != META_FILE) {
                bytes += f.length()
                val lower = f.name.lowercase(Locale.ROOT)
                when {
                    lower.endsWith(".png") -> pngs++
                    lower.endsWith(".dds") || lower.endsWith(".ktx") || lower.endsWith(".ktx2") -> unsupported++
                }
            }
        }
        if (pngs == 0 && unsupported == 0) return null
        val meta = runCatching { JSONObject(File(dir, META_FILE).readText()) }.getOrNull()
        val packJson = runCatching { JSONObject(File(dir, "pack.json").readText()) }.getOrNull()
        val name = meta?.optString("name")?.takeIf { it.isNotBlank() }
            ?: packJson?.optString("description")?.takeIf { it.isNotBlank() }
            ?: "Custom Texture Pack"
        val author = meta?.optString("author")?.takeIf { it.isNotBlank() }
            ?: packJson?.optString("author")?.takeIf { it.isNotBlank() }
            ?: ""
        return InstalledInfo(tid, enabled, name, author, pngs, unsupported, bytes)
    }

    fun setEnabled(context: Context, titleIdHex: String, enable: Boolean): Boolean {
        val tid = titleIdHex.uppercase(Locale.ROOT)
        val act = activeDir(context, tid)
        val dis = disabledDir(context, tid)
        return if (enable) {
            if (act.isDirectory) true else dis.isDirectory && dis.renameTo(act)
        } else {
            if (dis.isDirectory) true else act.isDirectory && act.renameTo(dis)
        }
    }

    fun purge(context: Context, titleIdHex: String): Boolean {
        val tid = titleIdHex.uppercase(Locale.ROOT)
        val a = activeDir(context, tid).deleteRecursively()
        val d = disabledDir(context, tid).deleteRecursively()
        return a || d
    }

    // ---- Pure archive rules (JVM-testable) ----

    private val packWords = Regex("texture|hd|4k|upscal|retex|font|ui", RegexOption.IGNORE_CASE)
    private val tidRegex = Regex("(00040000[0-9a-fA-F]{8})")

    /**
     * Extracts a 3DS base Title ID (00040000XXXXXXXX) from an archive's filename or entry folder paths.
     */
    fun detectTitleId(archiveName: String, entries: List<String>): String? {
        tidRegex.find(archiveName)?.let { return it.groupValues[1].uppercase(Locale.ROOT) }
        for (e in entries) {
            tidRegex.find(e)?.let { return it.groupValues[1].uppercase(Locale.ROOT) }
        }
        return null
    }

    /**
     * Scans common Android download & SD card directories for .zip / .7z texture pack archives.
     */
    fun findDownloadedArchives(): List<File> {
        val dirs = mutableListOf(
            File("/sdcard/Download"),
            File("/sdcard/Downloads"),
            File("/sdcard/Textures"),
            File("/sdcard/Roms/textures"),
        )
        File("/storage").listFiles()?.forEach { vol ->
            if (vol.isDirectory && vol.name != "self" && vol.name != "emulated") {
                dirs.add(File(vol, "Download"))
                dirs.add(File(vol, "Textures"))
                dirs.add(File(vol, "Roms/textures"))
                dirs.add(File(vol, "Roms/n3ds"))
            }
        }
        val found = linkedMapOf<String, File>()
        for (dir in dirs) {
            dir.listFiles()?.forEach { f ->
                val lower = f.name.lowercase(Locale.ROOT)
                if (f.isFile && (lower.endsWith(".zip") || lower.endsWith(".7z"))) {
                    found.putIfAbsent(f.absolutePath, f)
                }
            }
        }
        return found.values.sortedByDescending { it.lastModified() }.take(50)
    }

    fun rankMods(mods: List<GbMod>): List<GbMod> =
        mods.filter { it.hasFiles }
            .sortedWith(
                compareByDescending<GbMod> { packWords.containsMatchIn("${it.name} ${it.category}") }
                    .thenByDescending { it.likes },
            )

    fun offeredFiles(files: List<GbFile>): List<GbFile> =
        files.filter {
            val n = it.name.lowercase(Locale.ROOT)
            (n.endsWith(".zip") || n.endsWith(".7z")) && (it.avResult.isEmpty() || it.avResult.equals("clean", ignoreCase = true))
        }

    /** Finds the archive prefix containing pack.json or tex1_* textures (strips extra wrapper folders). */
    fun packRoot(entries: List<String>): String? {
        val files = entries.map { it.replace('\\', '/') }
            .filter { !it.endsWith("/") && "__MACOSX" !in it.split('/') }
        files.filter { it.substringAfterLast('/').equals("pack.json", ignoreCase = true) }
            .minByOrNull { it.count { c -> c == '/' } }
            ?.let { return parentOf(it) }
        val texDirs = files.filter {
            val base = it.substringAfterLast('/').lowercase(Locale.ROOT)
            base.startsWith("tex1_") && (base.endsWith(".png") || base.endsWith(".dds") || base.endsWith(".ktx"))
        }.map { parentOf(it).split('/').filter(String::isNotEmpty) }
        if (texDirs.isEmpty()) return null
        val common = texDirs.reduce { acc, dir ->
            acc.zip(dir).takeWhile { (a, b) -> a == b }.map { it.first }
        }
        return common.joinToString("") { "$it/" }
    }

    /** Sanitizes an entry path below [root], rejecting zip-slip (`..`), absolute paths, and `__MACOSX`. */
    fun relativeTarget(entry: String, root: String): String? {
        val path = entry.replace('\\', '/')
        if (path.endsWith("/") || path.startsWith("/") || !path.startsWith(root)) return null
        if ("__MACOSX" in path.split('/')) return null
        val rel = path.substring(root.length)
        val segs = rel.split('/')
        if (segs.any { it.isEmpty() || it == "." || it == ".." }) return null
        return rel
    }

    private fun parentOf(path: String): String =
        if ('/' in path) path.substringBeforeLast('/') + "/" else ""

    private fun escapeJson(s: String): String = buildString(s.length) {
        for (c in s) {
            when (c) {
                '\\' -> append("\\\\")
                '"' -> append("\\\"")
                '\n' -> append("\\n")
                '\r' -> append("\\r")
                '\t' -> append("\\t")
                else -> append(c)
            }
        }
    }

    private fun defaultMemoryLimitKb(): Int =
        (Runtime.getRuntime().maxMemory() / 1024L / 2L).coerceAtMost(Int.MAX_VALUE.toLong()).toInt()

    fun listArchiveEntries(archive: File): List<String> {
        val out = mutableListOf<String>()
        forEachArchiveEntry(archive, read = false) { name, _ -> out.add(name) }
        return out
    }

    fun forEachArchiveEntry(
        archive: File,
        read: Boolean = true,
        action: (name: String, input: InputStream) -> Unit,
    ) {
        if (archive.name.lowercase(Locale.ROOT).endsWith(".7z")) {
            SevenZFile.builder().setFile(archive).setMaxMemoryLimitKb(defaultMemoryLimitKb()).get().use { sz ->
                while (true) {
                    val entry = sz.nextEntry ?: break
                    if (entry.isDirectory) continue
                    if (read) {
                        sz.getInputStream(entry).use { action(entry.name, it) }
                    } else {
                        action(entry.name, InputStream.nullInputStream())
                    }
                }
            }
        } else {
            ZipFile.builder().setFile(archive).get().use { zip ->
                val en = zip.entries
                while (en.hasMoreElements()) {
                    val entry = en.nextElement()
                    if (entry.isDirectory) continue
                    if (read) {
                        zip.getInputStream(entry).use { action(entry.name, it) }
                    } else {
                        action(entry.name, InputStream.nullInputStream())
                    }
                }
            }
        }
    }

    /**
     * Installs one or more downloaded archives (e.g. single .zip/.7z or multi-part ORAS Part-1 + Part-2)
     * atomically into `<destDir>` (replaces any existing pack cleanly on success).
     */
    fun installArchivesToDir(
        archives: List<File>,
        destDir: File,
        packName: String,
        author: String,
        mergeIntoExisting: Boolean = false,
        cancelled: () -> Boolean = { false },
        onProgress: (Int, String) -> Unit = { _, _ -> },
    ): Int {
        if (archives.isEmpty()) throw NotATexturePackException()
        destDir.parentFile?.mkdirs()
        val staging = File(destDir.parentFile, ".${destDir.name}.staging")
        val old = File(destDir.parentFile, ".${destDir.name}.old")
        staging.deleteRecursively()
        old.deleteRecursively()
        staging.mkdirs()

        var extractedPngs = 0
        try {
            if (mergeIntoExisting && destDir.isDirectory) {
                onProgress(5, "Keeping existing pack files for merge…")
                destDir.walkTopDown().forEach { f ->
                    if (cancelled()) throw IOException("Cancelled")
                    if (f.isFile && f.name != META_FILE) {
                        val rel = f.relativeTo(destDir).path
                        val target = File(staging, rel)
                        target.parentFile?.mkdirs()
                        f.copyTo(target, overwrite = true)
                    }
                }
            }
            var totalFiles = 0
            val roots = archives.map { archive ->
                if (cancelled()) throw IOException("Cancelled")
                val names = listArchiveEntries(archive)
                val root = packRoot(names) ?: throw NotATexturePackException()
                totalFiles += names.count { relativeTarget(it, root) != null }
                root
            }
            var written = 0
            archives.forEachIndexed { idx, archive ->
                val root = roots[idx]
                forEachArchiveEntry(archive, read = true) { name, input ->
                    if (cancelled()) throw IOException("Cancelled")
                    val rel = relativeTarget(name, root) ?: return@forEachArchiveEntry
                    val outFile = File(staging, rel)
                    outFile.parentFile?.mkdirs()
                    outFile.outputStream().use { input.copyTo(it) }
                    written++
                    if (written % 16 == 0 || written == totalFiles) {
                        val pct = if (totalFiles > 0) (written * 100 / totalFiles).coerceIn(0, 100) else 50
                        onProgress(pct, "Extracting textures ($written/$totalFiles)…")
                    }
                }
            }
            extractedPngs = staging.walkTopDown().count { it.isFile && it.name.lowercase(Locale.ROOT).endsWith(".png") }
            val metaJson = buildString {
                append("{\n")
                append("  \"name\": \"").append(escapeJson(packName)).append("\",\n")
                append("  \"author\": \"").append(escapeJson(author)).append("\",\n")
                append("  \"png_count\": ").append(extractedPngs).append(",\n")
                append("  \"installed_at\": ").append(System.currentTimeMillis()).append("\n")
                append("}\n")
            }
            File(staging, META_FILE).writeText(metaJson)

            if (destDir.exists() && !destDir.renameTo(old)) {
                throw IOException("Cannot replace existing texture pack directory")
            }
            if (!staging.renameTo(destDir)) {
                old.renameTo(destDir)
                throw IOException("Cannot move extracted texture pack into place")
            }
            old.deleteRecursively()
            return extractedPngs
        } catch (t: Throwable) {
            staging.deleteRecursively()
            throw t
        }
    }

    /** Downloads one or more direct URLs into cacheDir, verifies optional MD5, and installs into Zakuro's mods/<TID>/textures. */
    fun downloadAndInstall(
        context: Context,
        titleIdHex: String,
        urls: List<String>,
        packName: String,
        author: String,
        expectedMd5: String = "",
        cancelled: () -> Boolean = { false },
        onProgress: (Int, String) -> Unit,
    ): InstalledInfo {
        val tid = titleIdHex.uppercase(Locale.ROOT)
        val cacheFolder = File(context.cacheDir, "texture-packs/$tid").apply { mkdirs() }
        val downloaded = mutableListOf<File>()
        try {
            urls.forEachIndexed { idx, url ->
                if (cancelled()) throw IOException("Cancelled")
                val rawName = url.substringAfterLast('/').substringBefore('?').ifBlank { "pack_${idx + 1}.zip" }
                val dest = File(cacheFolder, rawName)
                val partLabel = if (urls.size > 1) " (${idx + 1}/${urls.size})" else ""
                downloadFile(
                    url = url,
                    dest = dest,
                    expectedMd5 = if (urls.size == 1) expectedMd5 else "",
                    cancelled = cancelled,
                ) { pct, msg ->
                    val scaled = ((idx * 100 + pct) / urls.size * 70 / 100).coerceIn(0, 70)
                    onProgress(scaled, "Downloading$partLabel: $msg")
                }
                downloaded.add(dest)
            }
            // Clear any disabled pack before replacing active
            disabledDir(context, tid).deleteRecursively()
            installArchivesToDir(
                archives = downloaded,
                destDir = activeDir(context, tid),
                packName = packName,
                author = author,
                cancelled = cancelled,
            ) { pct, msg ->
                onProgress((70 + pct * 30 / 100).coerceIn(70, 99), msg)
            }
            onProgress(100, "Installed!")
            return inspect(context, tid) ?: throw NotATexturePackException()
        } finally {
            downloaded.forEach { it.delete() }
        }
    }

    fun installLocalArchive(
        context: Context,
        titleIdHex: String,
        archive: File,
        packName: String = archive.nameWithoutExtension,
        author: String = "Local Import",
        mergeIntoExisting: Boolean = false,
        cancelled: () -> Boolean = { false },
        onProgress: (Int, String) -> Unit,
    ): InstalledInfo {
        val tid = titleIdHex.uppercase(Locale.ROOT)
        if (!mergeIntoExisting) {
            disabledDir(context, tid).deleteRecursively()
        } else if (!activeDir(context, tid).isDirectory && disabledDir(context, tid).isDirectory) {
            disabledDir(context, tid).renameTo(activeDir(context, tid))
        }
        installArchivesToDir(
            archives = listOf(archive),
            destDir = activeDir(context, tid),
            packName = packName,
            author = author,
            mergeIntoExisting = mergeIntoExisting,
            cancelled = cancelled,
            onProgress = onProgress,
        )
        return inspect(context, tid) ?: throw NotATexturePackException()
    }

    /**
     * Stages a SAF content URI into cacheDir on a background thread (with progress + Cancel),
     * or returns the direct File immediately if [directFile] is readable on disk.
     */
    fun copyUriToCache(
        context: Context,
        uri: Uri,
        cancelled: () -> Boolean = { false },
        onProgress: (Int, String) -> Unit,
    ): Pair<File, String> {
        var displayName = "imported_pack.zip"
        var totalBytes = -1L
        context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
            if (c.moveToFirst()) {
                c.getString(0)?.takeIf { it.isNotBlank() }?.let { displayName = it }
                if (!c.isNull(1)) totalBytes = c.getLong(1)
            }
        }
        val safeName = displayName.replace(Regex("[^a-zA-Z0-9._-]"), "_")
        val tmp = File(context.cacheDir, "texture-packs/import_${System.currentTimeMillis()}_$safeName")
        tmp.parentFile?.mkdirs()
        try {
            val stream = context.contentResolver.openInputStream(uri) ?: throw IOException("Cannot open selected file")
            stream.use { input ->
                tmp.outputStream().use { output ->
                    val buf = ByteArray(64 * 1024)
                    var done = 0L
                    var lastReport = 0L
                    while (true) {
                        if (cancelled()) throw IOException("Cancelled")
                        val n = input.read(buf)
                        if (n < 0) break
                        output.write(buf, 0, n)
                        done += n
                        val now = System.currentTimeMillis()
                        if (now - lastReport >= 250L) {
                            lastReport = now
                            val mb = done / (1024.0 * 1024.0)
                            val pct = if (totalBytes > 0) ((done * 100L) / totalBytes).toInt().coerceIn(0, 100) else 0
                            val msg = if (totalBytes > 0) {
                                String.format(Locale.US, "Reading %s (%.1f / %.1f MB)", displayName, mb, totalBytes / (1024.0 * 1024.0))
                            } else {
                                String.format(Locale.US, "Reading %s (%.1f MB)", displayName, mb)
                            }
                            onProgress(pct, msg)
                        }
                    }
                }
            }
            return tmp to displayName
        } catch (t: Throwable) {
            tmp.delete()
            throw t
        }
    }

    // ---- HTTP & GameBanana apiv11 client ----

    private fun openConnection(url: String): HttpURLConnection {
        var curUrl = url
        repeat(8) {
            val conn = (URI(curUrl).toURL().openConnection() as HttpURLConnection).apply {
                instanceFollowRedirects = false
                setRequestProperty("User-Agent", USER_AGENT)
                connectTimeout = 15_000
                readTimeout = 45_000
            }
            val code = conn.responseCode
            if (code in 301..303 || code == 307 || code == 308) {
                val loc = conn.getHeaderField("Location") ?: throw IOException("Redirect without Location")
                conn.disconnect()
                curUrl = URI(curUrl).resolve(loc).toString()
            } else {
                return conn
            }
        }
        throw IOException("Too many HTTP redirects")
    }

    private fun httpGet(url: String): String {
        val conn = openConnection(url)
        try {
            if (conn.responseCode != HttpURLConnection.HTTP_OK) {
                throw IOException("HTTP ${conn.responseCode}")
            }
            return conn.inputStream.bufferedReader().use { it.readText() }
        } finally {
            conn.disconnect()
        }
    }

    private fun downloadFile(
        url: String,
        dest: File,
        expectedMd5: String,
        cancelled: () -> Boolean,
        onProgress: (Int, String) -> Unit,
    ) {
        dest.parentFile?.mkdirs()
        val conn = openConnection(url)
        val md5 = MessageDigest.getInstance("MD5")
        try {
            if (conn.responseCode != HttpURLConnection.HTTP_OK) {
                throw IOException("HTTP ${conn.responseCode}")
            }
            val total = conn.contentLengthLong
            var done = 0L
            var lastReport = 0L
            conn.inputStream.use { input ->
                dest.outputStream().use { output ->
                    val buf = ByteArray(64 * 1024)
                    while (true) {
                        if (cancelled()) throw IOException("Cancelled")
                        val n = input.read(buf)
                        if (n < 0) break
                        output.write(buf, 0, n)
                        md5.update(buf, 0, n)
                        done += n
                        val now = System.currentTimeMillis()
                        if (now - lastReport >= 350L) {
                            lastReport = now
                            val mb = done / (1024.0 * 1024.0)
                            val pct = if (total > 0) ((done * 100L) / total).toInt().coerceIn(0, 100) else 0
                            val msg = if (total > 0) {
                                String.format(Locale.US, "%.1f / %.1f MB (%d%%)", mb, total / (1024.0 * 1024.0), pct)
                            } else {
                                String.format(Locale.US, "%.1f MB", mb)
                            }
                            onProgress(pct, msg)
                        }
                    }
                }
            }
        } finally {
            conn.disconnect()
        }
        if (expectedMd5.isNotBlank()) {
            val actual = md5.digest().joinToString("") { "%02x".format(it) }
            if (!expectedMd5.equals(actual, ignoreCase = true)) {
                dest.delete()
                throw ChecksumMismatchException()
            }
        }
    }

    fun fetchGameBananaFiles(modId: Long): Pair<List<GbFile>, List<Pair<String, String>>> {
        val json = JSONObject(httpGet("${GB_BASE}Mod/$modId/ProfilePage"))
        val filesArr = json.optJSONArray("_aFiles")
        val files = mutableListOf<GbFile>()
        if (filesArr != null) {
            for (i in 0 until filesArr.length()) {
                val obj = filesArr.optJSONObject(i) ?: continue
                files.add(
                    GbFile(
                        id = obj.optLong("_idRow"),
                        name = obj.optString("_sFile"),
                        size = obj.optLong("_nFilesize"),
                        md5 = obj.optString("_sMd5Checksum"),
                        downloadUrl = obj.optString("_sDownloadUrl"),
                        avResult = obj.optString("_sAvResult"),
                    ),
                )
            }
        }
        val altArr = json.optJSONArray("_aAlternateFileSources")
        val alts = mutableListOf<Pair<String, String>>()
        if (altArr != null) {
            for (i in 0 until altArr.length()) {
                val obj = altArr.optJSONObject(i) ?: continue
                val u = obj.optString("url")
                if (u.startsWith("http")) {
                    alts.add(obj.optString("description").ifBlank { u } to u)
                }
            }
        }
        return offeredFiles(files) to alts
    }

    fun searchGameBananaMods(titleIdHex: String, query: String): List<GbMod> {
        val pinnedGameId = KnownTexturePacks.gbGameIdFor(titleIdHex)
        val games: List<Pair<Long, String>> = if (pinnedGameId != null && query.isBlank()) {
            listOf(pinnedGameId to "")
        } else {
            val q = URLEncoder.encode(query, "UTF-8")
            val root = JSONObject(httpGet("${GB_BASE}Util/Search/Results?_sModelName=Game&_sSearchString=$q"))
            val recs = root.optJSONArray("_aRecords") ?: return emptyList()
            buildList {
                for (i in 0 until minOf(3, recs.length())) {
                    val obj = recs.optJSONObject(i) ?: continue
                    add(obj.optLong("_idRow") to obj.optString("_sName"))
                }
            }
        }
        val mods = mutableListOf<GbMod>()
        for ((gid, gname) in games) {
            val root = JSONObject(httpGet("${GB_BASE}Mod/Index?_nPerpage=50&_aFilters%5BGeneric_Game%5D=$gid"))
            val recs = root.optJSONArray("_aRecords") ?: continue
            for (i in 0 until recs.length()) {
                val obj = recs.optJSONObject(i) ?: continue
                mods.add(
                    GbMod(
                        id = obj.optLong("_idRow"),
                        name = obj.optString("_sName"),
                        author = obj.optJSONObject("_aSubmitter")?.optString("_sName").orEmpty(),
                        category = obj.optJSONObject("_aRootCategory")?.optString("_sName").orEmpty(),
                        gameName = gname,
                        likes = obj.optInt("_nLikeCount"),
                        hasFiles = obj.optBoolean("_bHasFiles", false),
                    ),
                )
            }
        }
        return rankMods(mods)
    }
}
