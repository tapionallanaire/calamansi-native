"""The C library headers and link stubs the on-device compiler builds title overrides against.

`assets/llvm-18.1.8-android.zip` holds the compiler and its own freestanding headers only, so an
override that includes <math.h>, <stdio.h>, <stdlib.h>, <string.h>, <time.h> or <dlfcn.h> needs
bionic's. This packs them from an installed NDK into `assets/android-sysroot.zip`, with the NDK's
notices, laid out as the NDK lays out its sysroot. Nothing of the NDK is kept in the repository.

Usage: python tools/android_sysroot.py <ndk>/toolchains/llvm/prebuilt/<host>/sysroot <out.zip>
"""
from pathlib import Path
import sys
import zipfile

# minSdk in android/app/build.gradle.kts; crates/ctr-runtime/src/toolchain.rs names the same level
API = 29
TRIPLE = "aarch64-linux-android"
# the C library's own header folders: no graphics, media or C++, which no title code uses
HEADER_DIRS = ["android", "arpa", "asm-generic", "bits", "linux", "net", "netinet", "sys", TRIPLE]
LIBRARIES = ["libc.so", "libdl.so", "libm.so"]
# fixed, so the same NDK always gives the same bytes and the app unpacks the zip only when it changed
STAMP = (1980, 1, 1, 0, 0, 0)


def entries(sysroot):
    include = sysroot / "usr" / "include"
    headers = sorted(include.glob("*.h"))
    for name in HEADER_DIRS:
        headers += sorted(p for p in (include / name).rglob("*") if p.is_file())
    libraries = [sysroot / "usr" / "lib" / TRIPLE / str(API) / name for name in LIBRARIES]
    return [sysroot / "NOTICE", *headers, *libraries]


def pack(sysroot, out):
    sysroot, out = Path(sysroot), Path(out)
    out.parent.mkdir(parents=True, exist_ok=True)
    partial = out.with_name(out.name + ".partial")
    with zipfile.ZipFile(partial, "w", zipfile.ZIP_DEFLATED) as archive:
        for path in entries(sysroot):
            info = zipfile.ZipInfo(path.relative_to(sysroot).as_posix(), STAMP)
            info.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(info, path.read_bytes())
    partial.replace(out)
    return out


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    made = pack(sys.argv[1], sys.argv[2])
    print(f"{made} ({made.stat().st_size / (1024 * 1024):.2f} MiB)")
