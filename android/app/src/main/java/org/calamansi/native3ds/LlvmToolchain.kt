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
 * and the C library headers it builds against from APK assets into app-internal read-only files so on-device
 * AOT recompilation works cleanly under Android 11-15+ W^X / SELinux via `/system/bin/linker64`.
 */
object LlvmToolchain {

    private const val LLVM_ASSET = "llvm-18.1.8-android.zip"
    private const val LLVM_DIR = "llvm-18.1.8"
    private const val LLVM_SHA256 =
        "081ace64ec1d34f510e39cac291d2a42f6bfe98e775d0bff76002d3d3b876614"

    private const val SYSROOT_ASSET = "android-sysroot.zip"
    private const val SYSROOT_DIR = "android-sysroot"

    /** Read by crates/ctr-runtime/src/toolchain.rs too. */
    private const val SYSROOT_STAMP = ".stamp"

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
        val gotHex = unpack(ctx, LLVM_ASSET, tmp)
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

    /**
     * The C library headers and link stubs title overrides compile against (tools/android_sysroot.py),
     * unpacked again whenever an app update brings others.
     */
    @Synchronized
    fun ensureSysroot(ctx: Context): File {
        val root = File(ctx.filesDir, SYSROOT_DIR)
        val stamp = File(root, SYSROOT_STAMP)
        val bundled = ctx.assets.open(SYSROOT_ASSET).use { input ->
            val md = MessageDigest.getInstance("SHA-256")
            val buf = ByteArray(1 shl 16)
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                md.update(buf, 0, n)
            }
            hex(md.digest())
        }
        if (stamp.isFile && stamp.readText() == bundled) return root

        val tmp = File(ctx.filesDir, "$SYSROOT_DIR.part")
        unpack(ctx, SYSROOT_ASSET, tmp)
        File(tmp, SYSROOT_STAMP).writeText(bundled)
        root.deleteRecursively()
        // the overrides an older app copied out, now part of the native library
        File(ctx.filesDir, "titles").deleteRecursively()
        check(tmp.renameTo(root)) { "Failed to finalize the C library headers" }
        return root
    }

    /** Unpacks a bundled zip into a fresh [dir], read-only, and gives the zip's SHA-256. */
    private fun unpack(ctx: Context, asset: String, dir: File): String {
        dir.deleteRecursively()
        dir.mkdirs()
        val root = dir.canonicalPath + File.separator
        val md = MessageDigest.getInstance("SHA-256")
        ctx.assets.open(asset).use { raw ->
            DigestInputStream(raw, md).use { dig ->
                ZipInputStream(dig).use { zin ->
                    while (true) {
                        val entry = zin.nextEntry ?: break
                        val out = File(dir, entry.name)
                        if (!(out.canonicalPath + File.separator).startsWith(root)) {
                            throw SecurityException("Invalid zip entry: ${entry.name}")
                        }
                        if (entry.isDirectory) {
                            out.mkdirs()
                        } else {
                            out.parentFile?.mkdirs()
                            FileOutputStream(out).use { zin.copyTo(it) }
                            if (entry.name == "bin/llvm") {
                                out.setExecutable(true, false)
                            }
                            out.setReadOnly()
                        }
                        zin.closeEntry()
                    }
                    // Drain any trailing bytes so digest covers the whole asset
                    val buf = ByteArray(1 shl 16)
                    while (dig.read(buf) > 0) {
                        // no-op
                    }
                }
            }
        }
        return hex(md.digest())
    }

    private fun hex(bytes: ByteArray): String = bytes.joinToString("") { "%02x".format(it) }
}
