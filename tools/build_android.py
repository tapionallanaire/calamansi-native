"""Build pure-Rust `libcalamansi_native.so` (arm64-v8a) and assemble `calamansi-native` APK."""
from pathlib import Path
import os
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parent.parent
NDK_BIN = Path(r"C:\Users\slash\AppData\Local\Android\Sdk\ndk\30.0.16248370\toolchains\llvm\prebuilt\windows-x86_64\bin")


def run(cmd, cwd, env=None):
    print("+", " ".join(str(c) for c in cmd), flush=True)
    res = subprocess.run(cmd, cwd=str(cwd), env=env)
    if res.returncode != 0:
        sys.exit(res.returncode)


def main():
    env = os.environ.copy()
    env["CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER"] = str(NDK_BIN / "aarch64-linux-android29-clang.cmd")
    env["CARGO_TARGET_AARCH64_LINUX_ANDROID_AR"] = str(NDK_BIN / "llvm-ar.exe")
    env["CC_aarch64_linux_android"] = str(NDK_BIN / "aarch64-linux-android29-clang.cmd")
    env["RUSTFLAGS"] = "-Dwarnings"

    # 1. Cross-compile pure-Rust `libcalamansi_native.so`
    run(
        ["cargo", "build", "--target", "aarch64-linux-android", "--release", "-p", "ctr-android"],
        cwd=ROOT,
        env=env,
    )

    so_src = ROOT / "target" / "aarch64-linux-android" / "release" / "libcalamansi_native.so"
    jni_dst = ROOT / "android" / "app" / "src" / "main" / "jniLibs" / "arm64-v8a"
    jni_dst.mkdir(parents=True, exist_ok=True)
    # Keep strictly 1 pure-Rust .so
    for f in jni_dst.glob("*.so"):
        f.unlink()
    shutil.copy2(so_src, jni_dst / "libcalamansi_native.so")
    print(f"Copied {so_src} ({so_src.stat().st_size / (1024 * 1024):.2f} MiB) -> {jni_dst}")

    # 2. Copy bundled per-title `vk_pipelines.keys` into APK assets
    games_src = ROOT / "games"
    assets_games = ROOT / "android" / "app" / "src" / "main" / "assets" / "games"
    for keys_file in games_src.glob("*/vk_pipelines.keys"):
        tid = keys_file.parent.name
        dst_dir = assets_games / tid
        dst_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(keys_file, dst_dir / "vk_pipelines.keys")
        print(f"Bundled {keys_file} -> {dst_dir / 'vk_pipelines.keys'}")

    # 3. Assemble Android debug APK
    gradle = ROOT / "android" / "gradlew.bat"
    run(["cmd", "/c", str(gradle), "assembleDebug"], cwd=ROOT / "android", env=env)
    apk = ROOT / "android" / "app" / "build" / "outputs" / "apk" / "debug" / "app-debug.apk"
    print(f"\nAPK ready: {apk} ({apk.stat().st_size / (1024 * 1024):.2f} MiB)")


if __name__ == "__main__":
    main()
