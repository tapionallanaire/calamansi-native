package org.calamansi.native3ds.textures

import android.content.Context
import android.net.Uri
import android.provider.OpenableColumns
import org.apache.commons.compress.MemoryLimitException
import org.apache.commons.compress.PasswordRequiredException
import org.apache.commons.compress.archivers.sevenz.SevenZFile
import org.apache.commons.compress.archivers.zip.ZipFile
import org.apache.commons.compress.utils.MultiReadOnlySeekableByteChannel
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.files.Archives
import org.json.JSONObject
import java.io.ByteArrayInputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.RandomAccessFile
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
    internal const val GB_BASE = "https://gamebanana.com/apiv11/"
    private const val META_FILE = ".calamansi_pack_meta.json"

    data class InstalledInfo(
        val titleId: String,
        val enabled: Boolean,
        val packName: String,
        val author: String,
        val pngCount: Int,
        val unsupportedCount: Int,
        val totalBytes: Long,
        val isExternal: Boolean = false,
        val externalPath: String = "",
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
        File(GameKey.modsDir(context, titleIdHex), "textures")

    fun disabledDir(context: Context, titleIdHex: String): File =
        File(GameKey.modsDir(context, titleIdHex), "textures.disabled")

    fun externalDisabledMarker(context: Context, titleIdHex: String): File =
        File(GameKey.modsDir(context, titleIdHex), ".external_textures_disabled")

    private val externalTextureRoots = listOf(
        "/sdcard/citra-emu/load/textures",
        "/sdcard/azahar-emu/load/textures",
        "/sdcard/azahar/load/textures",
    )

    fun findExternalPackDir(titleIdHex: String): File? {
        val upper = GameKey.programId(titleIdHex)
        val lower = upper.lowercase(Locale.ROOT)
        for (root in externalTextureRoots) {
            for (name in listOf(upper, lower)) {
                val candidate = File(root, name)
                if (candidate.isDirectory && candidate.list()?.isNotEmpty() == true) {
                    return candidate
                }
            }
        }
        return null
    }

    fun inspect(context: Context, titleIdHex: String): InstalledInfo? {
        val tid = GameKey.normalize(titleIdHex)
        val act = activeDir(context, tid)
        val dis = disabledDir(context, tid)
        val (dir, enabled, isExternal) = when {
            act.isDirectory -> Triple(act, true, false)
            dis.isDirectory -> Triple(dis, false, false)
            else -> {
                val ext = findExternalPackDir(tid) ?: return null
                Triple(ext, !externalDisabledMarker(context, tid).isFile, true)
            }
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
        val defaultName = if (isExternal) "Shared Citra/Azahar Pack" else "Custom Texture Pack"
        val name = meta?.optString("name")?.takeIf { it.isNotBlank() }
            ?: packJson?.optString("description")?.takeIf { it.isNotBlank() }
            ?: defaultName
        val author = meta?.optString("author")?.takeIf { it.isNotBlank() }
            ?: packJson?.optString("author")?.takeIf { it.isNotBlank() }
            ?: if (isExternal) dir.parentFile?.parentFile?.parentFile?.name.orEmpty() else ""
        return InstalledInfo(
            titleId = tid,
            enabled = enabled,
            packName = name,
            author = author,
            pngCount = pngs,
            unsupportedCount = unsupported,
            totalBytes = bytes,
            isExternal = isExternal,
            externalPath = if (isExternal) dir.absolutePath else "",
        )
    }

    fun setEnabled(context: Context, titleIdHex: String, enable: Boolean): Boolean {
        val tid = GameKey.normalize(titleIdHex)
        val act = activeDir(context, tid)
        val dis = disabledDir(context, tid)
        if (act.isDirectory || dis.isDirectory) {
            return if (enable) {
                if (act.isDirectory) true else dis.isDirectory && dis.renameTo(act)
            } else {
                if (dis.isDirectory) true else act.isDirectory && act.renameTo(dis)
            }
        }
        val ext = findExternalPackDir(tid) ?: return false
        val marker = externalDisabledMarker(context, tid)
        return if (enable) {
            !marker.exists() || marker.delete()
        } else {
            marker.parentFile?.mkdirs()
            runCatching { marker.writeText("disabled:${ext.absolutePath}\n"); true }.getOrDefault(false)
        }
    }

    fun purge(context: Context, titleIdHex: String): Boolean {
        val tid = GameKey.normalize(titleIdHex)
        val a = activeDir(context, tid).deleteRecursively()
        val d = disabledDir(context, tid).deleteRecursively()
        PackMerge.forget(activeDir(context, tid))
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
                if (f.isFile && (lower.endsWith(".zip") || lower.endsWith(".7z") || lower.endsWith(".7z.001"))) {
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
            (n.endsWith(".zip") || n.endsWith(".7z") || n.endsWith(".7z.001")) &&
                (it.avResult.isEmpty() || it.avResult.equals("clean", ignoreCase = true))
        }

    /**
     * Finds the archive prefix containing pack.json or tex1_* textures (strips extra wrapper folders).
     * When [preferredTitleId] is provided and the archive contains entries for multiple games
     * (e.g. ORAS or USUM combo packs), scopes the root search to that game's Title ID folder.
     */
    fun packRoot(entries: List<String>, preferredTitleId: String? = null): String? {
        val allFiles = entries.map { it.replace('\\', '/') }
            .filter { !it.endsWith("/") && "__MACOSX" !in it.split('/') }
        val tidUpper = preferredTitleId?.trim()?.uppercase(Locale.ROOT)?.takeIf { it.length == 16 }
        val scopedFiles = if (tidUpper != null) {
            val matching = allFiles.filter { path ->
                path.split('/').any { seg -> seg.equals(tidUpper, ignoreCase = true) }
            }
            if (matching.isNotEmpty()) matching else allFiles
        } else {
            allFiles
        }
        return findRootIn(scopedFiles) ?: if (scopedFiles !== allFiles) findRootIn(allFiles) else null
    }

    private fun findRootIn(files: List<String>): String? {
        files.filter { it.substringAfterLast('/').equals("pack.json", ignoreCase = true) }
            .minByOrNull { it.count { c -> c == '/' } }
            ?.let { return parentOf(it) }
        val texDirs = files.filter {
            val base = it.substringAfterLast('/').lowercase(Locale.ROOT)
            base.startsWith("tex1_") && (base.endsWith(".png") || base.endsWith(".dds") || base.endsWith(".ktx") || base.endsWith(".ktx2"))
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
        if (!rel.split('/').all(Archives::ownName)) return null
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

    private val SEVEN_Z_MAGIC = byteArrayOf(0x37, 0x7A, 0xBC.toByte(), 0xAF.toByte(), 0x27, 0x1C)
    private val ZIP_MAGIC_PREFIX = byteArrayOf(0x50, 0x4B)

    enum class ArchiveFormat { SEVEN_Z, ZIP }

    /**
     * Detects archive format from magic header bytes first (`37 7A BC AF 27 1C` for 7z, `50 4B` for zip),
     * falling back to filename extension so extension-less downloads (e.g. GameBanana `/dl/<id>`) work.
     */
    fun detectArchiveFormat(archive: File): ArchiveFormat {
        val header = ByteArray(6)
        val n = runCatching {
            RandomAccessFile(archive, "r").use { raf -> raf.read(header) }
        }.getOrDefault(0)
        if (n >= 6 && SEVEN_Z_MAGIC.indices.all { header[it] == SEVEN_Z_MAGIC[it] }) {
            return ArchiveFormat.SEVEN_Z
        }
        if (n >= 2 && header[0] == ZIP_MAGIC_PREFIX[0] && header[1] == ZIP_MAGIC_PREFIX[1]) {
            return ArchiveFormat.ZIP
        }
        val lower = archive.name.lowercase(Locale.ROOT)
        return if (lower.endsWith(".7z") || Regex("\\.7z\\.\\d{3}$").containsMatchIn(lower)) {
            ArchiveFormat.SEVEN_Z
        } else {
            ArchiveFormat.ZIP
        }
    }

    /**
     * Resolves sibling split volumes when given a multi-volume 7z first part (`*.7z.001` -> `.001`, `.002`, ...).
     */
    fun resolveSevenZVolumes(archive: File): List<File> {
        val m = Regex("^(.+\\.7z)\\.001$", RegexOption.IGNORE_CASE).matchEntire(archive.name)
            ?: return listOf(archive)
        val prefix = m.groupValues[1]
        val parent = archive.parentFile ?: return listOf(archive)
        val volumes = mutableListOf(archive)
        var part = 2
        while (part <= 999) {
            val next = File(parent, String.format(Locale.ROOT, "%s.%03d", prefix, part))
            if (!next.isFile) break
            volumes.add(next)
            part++
        }
        return volumes
    }

    private fun defaultMemoryLimitKb(): Int {
        val threeQuartersKb = (Runtime.getRuntime().maxMemory() / 1024L) * 3L / 4L
        return threeQuartersKb.coerceIn(131_072L, Int.MAX_VALUE.toLong()).toInt()
    }

    internal fun openSevenZ(archive: File): SevenZFile {
        val volumes = resolveSevenZVolumes(archive)
        val builder = SevenZFile.builder().setMaxMemoryLimitKb(defaultMemoryLimitKb())
        return try {
            if (volumes.size > 1) {
                val channel = MultiReadOnlySeekableByteChannel.forFiles(*volumes.toTypedArray())
                builder.setSeekableByteChannel(channel).get()
            } else {
                builder.setFile(archive).get()
            }
        } catch (e: PasswordRequiredException) {
            throw IOException("This .7z texture pack is password-protected and cannot be extracted.", e)
        } catch (e: MemoryLimitException) {
            val needMb = (e.memoryNeededInKb + 1023) / 1024
            val limitMb = (e.memoryLimitInKb + 1023) / 1024
            throw IOException("This .7z archive requires ~$needMb MB RAM to decompress (device limit $limitMb MB).", e)
        }
    }

    fun listArchiveEntries(archive: File): List<String> {
        val out = mutableListOf<String>()
        when (detectArchiveFormat(archive)) {
            ArchiveFormat.SEVEN_Z -> {
                openSevenZ(archive).use { sz ->
                    for (entry in sz.entries) {
                        if (!entry.isDirectory && !entry.name.isNullOrEmpty()) {
                            out.add(entry.name)
                        }
                    }
                }
            }
            ArchiveFormat.ZIP -> {
                ZipFile.builder().setFile(archive).get().use { zip ->
                    val en = zip.entries
                    while (en.hasMoreElements()) {
                        val entry = en.nextElement()
                        if (!entry.isDirectory) {
                            out.add(entry.name)
                        }
                    }
                }
            }
        }
        return out
    }

    fun forEachArchiveEntry(
        archive: File,
        read: Boolean = true,
        action: (name: String, input: InputStream) -> Unit,
    ) {
        val emptyStream = { ByteArrayInputStream(ByteArray(0)) }
        when (detectArchiveFormat(archive)) {
            ArchiveFormat.SEVEN_Z -> {
                try {
                    openSevenZ(archive).use { sz ->
                        if (!read) {
                            for (entry in sz.entries) {
                                if (!entry.isDirectory && !entry.name.isNullOrEmpty()) {
                                    action(entry.name, emptyStream())
                                }
                            }
                            return
                        }
                        while (true) {
                            val entry = sz.nextEntry ?: break
                            if (entry.isDirectory || entry.name.isNullOrEmpty()) continue
                            // Stream directly from the sequential solid-block cursor so LZMA2 blocks decode once.
                            val entryStream = object : InputStream() {
                                override fun read(): Int = sz.read()
                                override fun read(b: ByteArray, off: Int, len: Int): Int = sz.read(b, off, len)
                            }
                            action(entry.name, entryStream)
                        }
                    }
                } catch (e: PasswordRequiredException) {
                    throw IOException("This .7z texture pack is password-protected and cannot be extracted.", e)
                } catch (e: MemoryLimitException) {
                    val needMb = (e.memoryNeededInKb + 1023) / 1024
                    val limitMb = (e.memoryLimitInKb + 1023) / 1024
                    throw IOException("This .7z archive requires ~$needMb MB RAM to decompress (device limit $limitMb MB).", e)
                }
            }
            ArchiveFormat.ZIP -> {
                ZipFile.builder().setFile(archive).get().use { zip ->
                    val en = zip.entries
                    while (en.hasMoreElements()) {
                        val entry = en.nextElement()
                        if (entry.isDirectory) continue
                        if (read) {
                            zip.getInputStream(entry).use { action(entry.name, it) }
                        } else {
                            action(entry.name, emptyStream())
                        }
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
        preferredTitleId: String? = null,
        overwrite: (clashes: Int) -> Boolean? = { true },
        cancelled: () -> Boolean = { false },
        onProgress: (Int, String) -> Unit = { _, _ -> },
    ): Int {
        if (archives.isEmpty()) throw NotATexturePackException()
        destDir.parentFile?.mkdirs()
        PackMerge.recover(destDir)
        if (!PackMerge.lock.tryLock()) throw IOException("Another texture pack is being installed")
        val staging = PackMerge.staging(destDir)
        val scratch = File(destDir.parentFile, ".${destDir.name}.unpack")
        try {
            staging.deleteRecursively()
            scratch.deleteRecursively()
            staging.mkdirs()
            val budget = Archives.Budget.of(staging)
            onProgress(2, "Inspecting the archive…")
            val parts = archives.flatMapIndexed { idx, archive ->
                val found = Archives.parts(archive, File(scratch, "$idx"), budget, cancelled)
                    .mapNotNull { part -> packRoot(part.names(), preferredTitleId)?.let { part to it } }
                found.ifEmpty { throw NotATexturePackException() }
            }
            val totalFiles = parts.sumOf { (part, root) -> part.names().count { relativeTarget(it, root) != null } }
            var written = 0
            var writtenBytes = 0L
            var lastProgressMs = 0L
            for ((part, root) in parts) {
                part.read { name, input ->
                    if (cancelled()) throw IOException("Cancelled")
                    val rel = relativeTarget(name, root) ?: return@read
                    val outFile = File(staging, rel)
                    // an archive's own files come before those of an archive inside it
                    if (part.nested && outFile.exists()) return@read
                    outFile.parentFile?.mkdirs()
                    writtenBytes += Archives.copy(input, outFile, budget, cancelled)
                    written++
                    val now = System.currentTimeMillis()
                    if (written == totalFiles || now - lastProgressMs >= 180L) {
                        lastProgressMs = now
                        val pct = if (totalFiles > 0) (written * 100 / totalFiles).coerceIn(0, 100) else 50
                        val mb = writtenBytes / (1024.0 * 1024.0)
                        onProgress(pct, String.format(Locale.US, "Extracting (%d/%d • %.1f MB)…", written, totalFiles, mb))
                    }
                }
            }
            scratch.deleteRecursively()
            fun meta(pngs: Int) = buildString {
                append("{\n")
                append("  \"name\": \"").append(escapeJson(packName)).append("\",\n")
                append("  \"author\": \"").append(escapeJson(author)).append("\",\n")
                append("  \"png_count\": ").append(pngs).append(",\n")
                append("  \"installed_at\": ").append(System.currentTimeMillis()).append("\n")
                append("}\n")
            }
            File(staging, META_FILE).writeText(meta(countPngs(staging)))
            if (mergeIntoExisting && destDir.isDirectory) {
                onProgress(99, "Adding to the pack…")
                PackMerge.add(destDir, META_FILE, overwrite)
                val pngs = countPngs(destDir)
                File(destDir, META_FILE).writeText(meta(pngs))
                return pngs
            }
            PackMerge.replace(destDir)
            return countPngs(destDir)
        } finally {
            scratch.deleteRecursively()
            // once files are being moved, what is left of them is finished by recover
            PackMerge.lock.unlock()
            PackMerge.recover(destDir)
        }
    }

    private fun countPngs(dir: File): Int =
        dir.walkTopDown().count { it.isFile && it.name.endsWith(".png", ignoreCase = true) }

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
        val tid = GameKey.normalize(titleIdHex)
        val cacheFolder = File(context.cacheDir, "texture-packs/$tid").apply { mkdirs() }
        val downloaded = mutableListOf<File>()
        try {
            urls.forEachIndexed { idx, url ->
                if (cancelled()) throw IOException("Cancelled")
                val rawName = url.substringAfterLast('/').substringBefore('?')
                    .replace(Regex("[^a-zA-Z0-9._-]"), "_")
                    .ifBlank { "pack_${idx + 1}.bin" }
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
            installArchivesToDir(
                archives = downloaded,
                destDir = activeDir(context, tid),
                packName = packName,
                author = author,
                preferredTitleId = GameKey.programId(tid),
                cancelled = cancelled,
            ) { pct, msg ->
                onProgress((70 + pct * 30 / 100).coerceIn(70, 99), msg)
            }
            // the paused pack it replaces, kept until the new one is in place
            disabledDir(context, tid).deleteRecursively()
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
        overwrite: (clashes: Int) -> Boolean? = { true },
        cancelled: () -> Boolean = { false },
        onProgress: (Int, String) -> Unit,
    ): InstalledInfo {
        val tid = GameKey.normalize(titleIdHex)
        if (mergeIntoExisting && !activeDir(context, tid).isDirectory && disabledDir(context, tid).isDirectory) {
            disabledDir(context, tid).renameTo(activeDir(context, tid))
        }
        installArchivesToDir(
            archives = listOf(archive),
            destDir = activeDir(context, tid),
            packName = packName,
            author = author,
            mergeIntoExisting = mergeIntoExisting,
            preferredTitleId = GameKey.programId(tid),
            overwrite = overwrite,
            cancelled = cancelled,
            onProgress = onProgress,
        )
        if (!mergeIntoExisting) disabledDir(context, tid).deleteRecursively()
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

    private const val MAX_REPLY = 4 shl 20

    /** InputStream.readNBytes, which Android has from 13 on. */
    private fun InputStream.readNBytesUpTo(limit: Int): ByteArray {
        val out = java.io.ByteArrayOutputStream()
        val buf = ByteArray(64 * 1024)
        while (out.size() < limit) {
            val n = read(buf, 0, minOf(buf.size, limit - out.size()))
            if (n < 0) break
            out.write(buf, 0, n)
        }
        return out.toByteArray()
    }

    internal fun httpGet(url: String): String {
        val conn = openConnection(url)
        try {
            if (conn.responseCode != HttpURLConnection.HTTP_OK) {
                throw IOException("HTTP ${conn.responseCode}")
            }
            val body = conn.inputStream.use { it.readNBytesUpTo(MAX_REPLY + 1) }
            if (body.size > MAX_REPLY) throw IOException("GameBanana's answer is too large")
            return String(body, Charsets.UTF_8)
        } finally {
            conn.disconnect()
        }
    }

    internal fun downloadFile(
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
            val budget = Archives.Budget.of(dest.parentFile ?: dest)
            if (total > 0) budget.expect(total)
            var done = 0L
            var lastReport = 0L
            conn.inputStream.use { input ->
                dest.outputStream().use { output ->
                    val buf = ByteArray(64 * 1024)
                    while (true) {
                        if (cancelled()) throw IOException("Cancelled")
                        val n = input.read(buf)
                        if (n < 0) break
                        budget.bytes(n.toLong())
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
                if (!obj.optString("_sDownloadUrl").startsWith("https://gamebanana.com/")) continue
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
