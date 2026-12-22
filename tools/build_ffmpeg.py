"""Build the FFmpeg libraries the HD movie import decodes with (`crates/hd-movies`), for arm64-v8a.

A minimal, LGPL-2.1-or-later, shared build from the unmodified source on ffmpeg.org: only the demuxers, decoders and
filters the import uses, no network, no programs. `tools/build_android.py` runs this and puts the libraries in the APK.

    python tools/build_ffmpeg.py [work folder]

On Windows it needs Git for Windows (bash) and the NDK, whose `make` it uses. The work folder's path must have no spaces.
"""
from pathlib import Path
import hashlib
import os
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import urllib.request

ROOT = Path(__file__).resolve().parent.parent
NDK = Path(r"C:\Users\slash\AppData\Local\Android\Sdk\ndk\30.0.16248370")
VERSION = "7.1.1"
URL = f"https://ffmpeg.org/releases/ffmpeg-{VERSION}.tar.xz"
SHA256 = "733984395e0dbbe5c046abda2dc49a5544e7e0e1e2366bba849222ae9e3a03b1"
LIBRARIES = ["avutil", "swscale", "avcodec", "avformat", "avfilter"]
LAYOUT = ROOT / "crates" / "hd-movies" / "src" / "ffmpeg" / "layout.rs"
TARGET = "aarch64-linux-android29"
OPTIONS = """
--target-os=android --arch=aarch64 --cpu=armv8-a --enable-cross-compile
--disable-everything --disable-programs --disable-doc --disable-network --disable-autodetect --disable-debug
--enable-shared --disable-static --enable-pic --disable-swresample --disable-postproc --disable-avdevice
--enable-demuxer=moflex,mov,matroska,mpegts,avi,flv,h264,hevc
--enable-decoder=mobiclip,h264,hevc,mpeg2video,vp9 --enable-parser=h264,hevc,mpegvideo,vp9
--enable-filter=bwdif,idet,crop,scale,format,buffer,buffersink,null
""".split()


def tool(name):
    """An NDK LLVM tool, with forward slashes, which configure's shell keeps."""
    bin_dir = NDK / "toolchains" / "llvm" / "prebuilt" / "windows-x86_64" / "bin"
    return (bin_dir / f"{name}.exe").as_posix()


def bash():
    """Git's bash: a plain `bash` on Windows may be WSL's."""
    git = shutil.which("git")
    folders = Path(git).resolve().parents if git else []
    found = next((f / "bin" / "bash.exe" for f in folders if (f / "bin" / "bash.exe").is_file()), None)
    if not found:
        sys.exit("ERROR: Git for Windows' bash is needed to configure FFmpeg")
    return str(found)


def source(work):
    archive = work / f"ffmpeg-{VERSION}.tar.xz"
    if not archive.is_file():
        print(f"Downloading {URL}", flush=True)
        part = archive.with_suffix(".part")
        with urllib.request.urlopen(URL) as response, open(part, "wb") as out:
            shutil.copyfileobj(response, out)
        part.replace(archive)
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    if digest != SHA256:
        archive.unlink()
        sys.exit(f"ERROR: {archive.name} has SHA-256 {digest}, expected {SHA256}")
    folder = work / f"ffmpeg-{VERSION}"
    shutil.rmtree(folder, ignore_errors=True)
    with tarfile.open(archive) as tar:
        tar.extractall(work, filter="data")
    return folder


def check_layout(include):
    """Stops the build when `layout.rs` does not say where this FFmpeg's fields are."""
    rows = re.findall(r"^pub const \w+: usize = (\d+); // (\w+)\.(\w+)$", LAYOUT.read_text("utf-8"), re.M)
    if not rows:
        sys.exit(f"ERROR: no fields found in {LAYOUT}")
    headers = ["libavformat/avformat.h", "libavcodec/avcodec.h", "libavfilter/avfilter.h", "libavutil/dict.h"]
    lines = ["#include <stddef.h>"] + [f"#include <{h}>" for h in headers]
    lines += [f'_Static_assert(offsetof({s}, {f}) == {at}, "{s}.{f}");' for at, s, f in rows]
    subprocess.run(
        [tool("clang"), f"--target={TARGET}", f"-I{include.as_posix()}", "-Wno-deprecated-declarations", "-fsyntax-only", "-xc", "-"],
        input="\n".join(lines) + "\n", text=True, check=True,
    )
    print(f"FFmpeg {VERSION}: {len(rows)} fields are where layout.rs says")


def build(work):
    """The built prefix: `lib/lib<name>.so` for LIBRARIES, and `LICENSE-FFMPEG.txt`."""
    if " " in str(work):
        sys.exit(f"ERROR: FFmpeg can't be configured in a folder with a space: {work}")
    prefix = work / "prefix"
    done = prefix / "LICENSE-FFMPEG.txt"
    if done.is_file() and " ".join(OPTIONS) in done.read_text("utf-8"):
        check_layout(prefix / "include")
        return prefix
    work.mkdir(parents=True, exist_ok=True)
    shutil.rmtree(prefix, ignore_errors=True)
    src = source(work)
    tmp = work / "tmp"
    tmp.mkdir(exist_ok=True)
    env = os.environ | {"TMPDIR": tmp.as_posix()}
    env["PATH"] = str(NDK / "prebuilt" / "windows-x86_64" / "bin") + os.pathsep + env["PATH"]
    target = f"--target={TARGET}"
    # the host compiler is only checked, never used to build anything run: the target's will do
    configure = [
        "./configure", f"--prefix={prefix.as_posix()}", *OPTIONS,
        f"--cc={tool('clang')}", f"--cxx={tool('clang++')}", f"--ld={tool('clang')}", f"--ar={tool('llvm-ar')}",
        f"--nm={tool('llvm-nm')}", f"--ranlib={tool('llvm-ranlib')}", f"--strip={tool('llvm-strip')}",
        f"--extra-cflags={target} -O2", f"--extra-ldflags={target} -Wl,-z,max-page-size=16384",
        f"--host-cc={tool('clang')}", f"--host-cflags={target}", f"--host-ldflags={target}",
    ]
    jobs = min(os.cpu_count() or 4, 8)
    for command in (configure, ["make", f"-j{jobs}"], ["make", "install"]):
        print("+", command[0], flush=True)
        subprocess.run([bash(), "-c", shlex.join(command)], cwd=src, env=env, check=True)
    for name in LIBRARIES:
        subprocess.run([tool("llvm-strip"), str(prefix / "lib" / f"lib{name}.so")], check=True)
    check_layout(prefix / "include")
    done.write_text(
        f"FFmpeg {VERSION} - https://ffmpeg.org\n"
        f"lib{', lib'.join(LIBRARIES)}, built unmodified from {URL}\n"
        f"(SHA-256 {SHA256})\n"
        f"by tools/build_ffmpeg.py of Calamansi Native, configured with:\n{' '.join(OPTIONS)}\n\n"
        "They are licensed under the GNU Lesser General Public License, version 2.1 or later, which follows. The app\n"
        "loads them at run time as separate shared libraries, and they can be replaced with other builds of FFmpeg 7.1.\n\n"
        + (src / "COPYING.LGPLv2.1").read_text("utf-8"),
        "utf-8", newline="\n",
    )
    shutil.rmtree(src)
    shutil.rmtree(tmp)
    return prefix


if __name__ == "__main__":
    folder = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(os.environ["TEMP"]) / "calamansi-ffmpeg"
    print(f"FFmpeg for Android in {build(folder.resolve())}")
