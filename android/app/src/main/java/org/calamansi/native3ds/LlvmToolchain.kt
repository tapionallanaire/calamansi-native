package org.calamansi.native3ds

import android.content.Context
import android.system.Os
import java.io.File
import java.io.FileOutputStream
import java.security.DigestInputStream
import java.security.MessageDigest
import java.util.zip.ZipInputStream

/**
 * Unpacks the bundled freestanding Android LLVM 18.1.8 multicall toolchain (`clang` + `ld.lld`)
 * and per-title override sources from APK assets into app-internal read-only files so on-device
 * AOT recompilation works cleanly under Android 11-15+ W^X / SELinux via `/system/bin/linker64`.
 */
object LlvmToolchain {

    private const val LLVM_ASSET = "llvm-18.1.8-android.zip"
    private const val LLVM_DIR = "llvm-18.1.8"
    private const val LLVM_SHA256 =
        "081ace64ec1d34f510e39cac291d2a42f6bfe98e775d0bff76002d3d3b876614"

    @Synchronized
    fun ensureLlvm(ctx: Context): File {
        val root = File(ctx.filesDir, LLVM_DIR)
        val llvmBin = File(root, "bin/llvm")
        val clangLink = File(root, "bin/clang")
        val lldLink = File(root, "bin/ld.lld")
        if (llvmBin.isFile && clangLink.exists() && lldLink.exists()) {
            return root
        }

        val tmp = File(ctx.filesDir, "$LLVM_DIR.part")
        tmp.deleteRecursively()
        tmp.mkdirs()

        val md = MessageDigest.getInstance("SHA-256")
        ctx.assets.open(LLVM_ASSET).use { raw ->
            DigestInputStream(raw, md).use { dig ->
                ZipInputStream(dig).use { zin ->
                    val buf = ByteArray(1 shl 16)
                    while (true) {
                        val entry = zin.nextEntry ?: break
                        val out = File(tmp, entry.name)
                        if (!out.canonicalPath.startsWith(tmp.canonicalPath)) {
                            throw SecurityException("Invalid zip entry: ${entry.name}")
                        }
                        if (entry.isDirectory) {
                            out.mkdirs()
                        } else {
                            out.parentFile?.mkdirs()
                            FileOutputStream(out).use { fout ->
                                while (true) {
                                    val n = zin.read(buf)
                                    if (n <= 0) break
                                    fout.write(buf, 0, n)
                                }
                            }
                            if (entry.name == "bin/llvm") {
                                out.setExecutable(true, false)
                            }
                            out.setReadOnly()
                        }
                        zin.closeEntry()
                    }
                    // Drain any trailing bytes so digest covers the whole asset
                    while (dig.read(buf) > 0) {
                        // no-op
                    }
                }
            }
        }

        val gotHex = md.digest().joinToString("") { "%02x".format(it) }
        if (!gotHex.equals(LLVM_SHA256, ignoreCase = true)) {
            tmp.deleteRecursively()
            throw IllegalStateException("LLVM toolchain SHA-256 mismatch: $gotHex")
        }

        val binDir = File(tmp, "bin")
        for (tool in listOf("clang", "ld.lld", "llvm-strip")) {
            val link = File(binDir, tool)
            if (link.exists()) link.delete()
            Os.symlink("llvm", link.absolutePath)
        }

        root.deleteRecursively()
        if (!tmp.renameTo(root)) {
            throw IllegalStateException("Failed to finalize LLVM toolchain directory")
        }
        return root
    }

    /** Copies bundled `assets/titles/<tid>/overrides/...` into `filesDir/titles/`. */
    @Synchronized
    fun ensureTitles(ctx: Context): File {
        val dst = File(ctx.filesDir, "titles")
        copyAssetTree(ctx, "titles", dst)
        return dst
    }

    private fun copyAssetTree(ctx: Context, assetPath: String, outDir: File) {
        val list = try {
            ctx.assets.list(assetPath)
        } catch (_: Exception) {
            null
        } ?: return
        if (list.isEmpty()) {
            outDir.parentFile?.mkdirs()
            ctx.assets.open(assetPath).use { input ->
                FileOutputStream(outDir).use { output ->
                    input.copyTo(output)
                }
            }
        } else {
            outDir.mkdirs()
            for (child in list) {
                copyAssetTree(ctx, "$assetPath/$child", File(outDir, child))
            }
        }
    }
}
