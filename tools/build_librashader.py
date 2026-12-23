"""Build librashader, which runs RetroArch's shader presets for a game in emulation, for arm64-v8a.

Unmodified, from its source on crates.io, with the Vulkan part alone. `tools/build_android.py` runs this and puts the
library in the APK as `librashader.so`, where `backend/cal3ds-vulkan/src/shader_preset/librashader.rs` looks for it. The
app also works without it and then offers no presets.

    python tools/build_librashader.py [work folder]

It needs Rust with the target aarch64-linux-android, and the NDK.
"""
from pathlib import Path
import hashlib
import os
import shutil
import subprocess
import sys
import tarfile
import urllib.request

ROOT = Path(__file__).resolve().parent.parent
NDK_BIN = Path(r"C:\Users\slash\AppData\Local\Android\Sdk\ndk\30.0.16248370\toolchains\llvm\prebuilt\windows-x86_64\bin")
VERSION = "0.12.1"
URL = f"https://static.crates.io/crates/librashader-capi/librashader-capi-{VERSION}.crate"
SHA256 = "494e9376d58783548bedd52e832edf7153c0c33de8cbd20c2f95266432efd782"
TARGET = "aarch64-linux-android"
FEATURES = "runtime-vulkan,stable"


def source(work):
    with urllib.request.urlopen(urllib.request.Request(URL, headers={"User-Agent": "build script"})) as response:
        crate = response.read()
    digest = hashlib.sha256(crate).hexdigest()
    if digest != SHA256:
        sys.exit(f"ERROR: {URL} has SHA-256 {digest}, expected {SHA256}")
    archive = work / "librashader-capi.crate"
    archive.write_bytes(crate)
    folder = work / f"librashader-capi-{VERSION}"
    shutil.rmtree(folder, ignore_errors=True)
    with tarfile.open(archive) as tar:
        tar.extractall(work, filter="data")
    archive.unlink()
    # or cargo takes it for a part of the workspace that the work folder may be in
    with open(folder / "Cargo.toml", "a", encoding="utf-8", newline="\n") as manifest:
        manifest.write("\n[workspace]\n")
    return folder


def build(work):
    """The folder with `librashader.so` and `LICENSE-LIBRASHADER.txt`."""
    out = work / "out"
    done = out / "LICENSE-LIBRASHADER.txt"
    if done.is_file() and SHA256 in done.read_text("utf-8") and FEATURES in done.read_text("utf-8"):
        return out
    work.mkdir(parents=True, exist_ok=True)
    out.mkdir(exist_ok=True)
    folder = source(work)
    clang = str(NDK_BIN / f"{TARGET}29-clang.cmd")
    env = os.environ | {
        "CARGO_TARGET_DIR": str(work / "target"),
        "CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER": clang,
        "CC_aarch64_linux_android": clang,
        "CXX_aarch64_linux_android": str(NDK_BIN / f"{TARGET}29-clang++.cmd"),
        "AR_aarch64_linux_android": str(NDK_BIN / "llvm-ar.exe"),
        # its C++ goes into it, so no libc++_shared.so has to come along
        "CXXSTDLIB_aarch64_linux_android": "c++_static",
        "CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS": "-C strip=symbols -C link-arg=-lc++abi -C link-arg=-Wl,-z,max-page-size=16384",
    }
    command = ["cargo", "build", "--release", "--locked", "-j", env.get("CARGO_BUILD_JOBS", "6"), "--target", TARGET]
    subprocess.run([*command, "--no-default-features", "--features", FEATURES], cwd=folder, env=env, check=True)
    shutil.copy2(work / "target" / TARGET / "release" / "liblibrashader_capi.so", out / "librashader.so")
    done.write_text(
        f"librashader {VERSION} - https://github.com/SnowflakePowered/librashader\n"
        f"librashader.so, built unmodified from {URL}\n(SHA-256 {SHA256})\n"
        f"by tools/build_librashader.py with the features {FEATURES}.\n\n"
        "It is licensed under the Mozilla Public License 2.0 or the GNU General Public License, version 3; this app uses it\n"
        "under the latter, which is the app's own licence. The app loads it at run time as a separate shared library.\n\n"
        + (ROOT / "LICENSE").read_text("utf-8"),
        "utf-8", newline="\n",
    )
    return out


if __name__ == "__main__":
    folder = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(os.environ["TEMP"]) / "calamansi-librashader"
    print(f"librashader for Android in {build(folder.resolve())}")
