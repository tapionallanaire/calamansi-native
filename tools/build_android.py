"""Build pure-Rust `libcalamansi_native.so` (arm64-v8a) and assemble `calamansi-native` APK.

  --test    an APK that installs beside the app, as org.calamansi.native3ds.test
"""
from pathlib import Path
import os
import shutil
import subprocess
import sys

import android_sysroot
import build_ffmpeg
import build_librashader

ROOT = Path(__file__).resolve().parent.parent
NDK_BIN = Path(r"C:\Users\slash\AppData\Local\Android\Sdk\ndk\30.0.16248370\toolchains\llvm\prebuilt\windows-x86_64\bin")
DEFAULT_TARGET_DIR = Path(os.environ.get("TEMP", r"C:\Users\slash\AppData\Local\Temp")) / "calamansi-native-target"


def run(cmd, cwd, env=None):
    print("+", " ".join(str(c) for c in cmd), flush=True)
    res = subprocess.run(cmd, cwd=str(cwd), env=env)
    if res.returncode != 0:
        sys.exit(res.returncode)


def main():
    if sys.argv[1:] not in ([], ["--test"]):
        sys.exit(__doc__)
    env = os.environ.copy()
    env.setdefault("ANDROID_HOME", r"C:\Users\slash\AppData\Local\Android\Sdk")
    env.setdefault("ANDROID_SDK_ROOT", env["ANDROID_HOME"])
    target_dir = Path(env.get("CARGO_TARGET_DIR", str(DEFAULT_TARGET_DIR)))
    env["CARGO_TARGET_DIR"] = str(target_dir)
    env["CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER"] = str(NDK_BIN / "aarch64-linux-android29-clang.cmd")
    env["CARGO_TARGET_AARCH64_LINUX_ANDROID_AR"] = str(NDK_BIN / "llvm-ar.exe")
    env["CC_aarch64_linux_android"] = str(NDK_BIN / "aarch64-linux-android29-clang.cmd")

    # 1. Cross-compile pure-Rust `libcalamansi_native.so`
    run(
        ["cargo", "build", "-j", env.get("CARGO_BUILD_JOBS", "6"), "--target", "aarch64-linux-android", "--release", "-p", "ctr-android"],
        cwd=ROOT,
        env=env,
    )

    so_src = target_dir / "aarch64-linux-android" / "release" / "libcalamansi_native.so"
    jni_dst = ROOT / "android" / "app" / "src" / "main" / "jniLibs" / "arm64-v8a"
    jni_dst.mkdir(parents=True, exist_ok=True)
    for f in jni_dst.glob("*.so"):
        f.unlink()
    shutil.copy2(so_src, jni_dst / "libcalamansi_native.so")
    print(f"Copied {so_src} ({so_src.stat().st_size / (1024 * 1024):.2f} MiB) -> {jni_dst}")

    # The 3DS backend starts this program for native execution.
    runner = ROOT / "backend" / "cal3ds-nce-runner" / "build_runner.py"
    run([sys.executable, str(runner), str(jni_dst / "libnce_runner.so")], cwd=ROOT, env=env)

    # FFmpeg for the HD movie import, as its own replaceable libraries (LGPL-2.1-or-later), with its licence
    ffmpeg = build_ffmpeg.build(target_dir.parent / "calamansi-ffmpeg")
    for name in build_ffmpeg.LIBRARIES:
        shutil.copy2(ffmpeg / "lib" / f"lib{name}.so", jni_dst / f"lib{name}.so")

    # librashader for the screen effects of a game in emulation (MPL-2.0 or GPL-3.0), as a library of its own too
    librashader = build_librashader.build(target_dir / "librashader")
    shutil.copy2(librashader / "librashader.so", jni_dst / "librashader.so")

    # 2. The C library headers and stubs title overrides compile against. The overrides themselves are in the .so
    assets = ROOT / "android" / "app" / "src" / "main" / "assets"
    shutil.rmtree(assets / "titles", ignore_errors=True)
    sysroot = android_sysroot.pack(NDK_BIN.parent / "sysroot", assets / "android-sysroot.zip")
    print(f"Bundled C library headers: {sysroot} ({sysroot.stat().st_size / (1024 * 1024):.2f} MiB)")

    # Licence texts travel with the APK
    licenses = ROOT / "android" / "app" / "src" / "main" / "assets" / "licenses"
    licenses.mkdir(parents=True, exist_ok=True)
    shutil.copy2(ffmpeg / "LICENSE-FFMPEG.txt", licenses / "FFMPEG.txt")
    shutil.copy2(librashader / "LICENSE-LIBRASHADER.txt", licenses / "LIBRASHADER.txt")
    shutil.copy2(ROOT / "THIRD_PARTY_LICENSES.txt", licenses)
    run([sys.executable, "-I", ROOT / "tools" / "rust_licenses.py", ROOT, licenses / "RUST-CRATES.txt"], cwd=ROOT, env=env)

    # 3. Verify Android LLVM 18.1.8 bundle is present in assets
    llvm_zip = assets / "llvm-18.1.8-android.zip"
    if not llvm_zip.is_file():
        print(f"ERROR: missing {llvm_zip}", file=sys.stderr)
        sys.exit(1)
    print(f"Bundled LLVM toolchain: {llvm_zip} ({llvm_zip.stat().st_size / (1024 * 1024):.2f} MiB)")

    # 4. Assemble Android debug APK
    gradle = ROOT / "android" / "gradlew.bat"
    run(["cmd", "/c", str(gradle), "assembleDebug", *(["-Pcalamansi.test"] if "--test" in sys.argv else [])], cwd=ROOT / "android", env=env)
    apk = ROOT / "android" / "app" / "build" / "outputs" / "apk" / "debug" / "app-debug.apk"
    print(f"\nAPK ready: {apk} ({apk.stat().st_size / (1024 * 1024):.2f} MiB)")


if __name__ == "__main__":
    main()
