# SPDX-License-Identifier: GPL-3.0-or-later
"""Builds the 32-bit runner of native code execution and checks what it has to be.

usage: python backend/cal3ds-nce-runner/build_runner.py [OUTPUT]

OUTPUT is where it goes, for the app `<jniLibs>/arm64-v8a/libnce_runner.so`: among the arm64 libraries, which is where
an app may start a program from. The app has to extract its libraries at the installation (`useLegacyPackaging`). The
NDK is the one of ANDROID_NDK_HOME, or the newest that is installed.
"""

import os
import re
import shutil
import struct
import subprocess
import sys
from pathlib import Path

CRATE = Path(__file__).resolve().parent
TARGET = "armv7-linux-androideabi"
FLAGS = [
    # ARM code (r7 is the number of a system call), and no floating-point registers: they may be the program's
    "-Ctarget-feature=-thumb-mode,-neon,-vfp2",
    # It runs where it is linked to, above the emulated address space
    "-Crelocation-model=static",
    "-Ctarget-feature=+crt-static",
    "-Cpanic=abort",
    # (the check below reads the names)
    "-Cstrip=debuginfo",
]
# Only these may touch floating-point registers: anything else may run with the program's in them
FLOATING_POINT = {"nce_svc_entry", "nce_vfp_read", "nce_vfp_write", "nce_fpscr_read", "nce_fpscr_write"}


def ndk_bin():
    home = os.environ.get("ANDROID_NDK_HOME")
    if not home:
        sdk = os.environ.get("ANDROID_HOME") or Path(os.environ["LOCALAPPDATA"]) / "Android/Sdk"
        versions = (Path(sdk) / "ndk").iterdir()
        home = max(versions, key=lambda p: [int(n) for n in re.findall(r"\d+", p.name)])
    return next((Path(home) / "toolchains/llvm/prebuilt").iterdir()) / "bin"


def check(path, ndk):
    data = path.read_bytes()
    kind, machine, _, entry, headers = struct.unpack_from("<HHIII", data, 16)
    size, count = struct.unpack_from("<HH", data, 42)
    assert data[4] == 1 and machine == 40, "not a 32-bit ARM program"
    assert kind == 2, "not linked to a fixed address"
    assert entry & 3 == 0, "the entry is not ARM code"
    for i in range(count):
        segment, _, address = struct.unpack_from("<III", data, headers + i * size)
        assert segment not in (2, 3, 7), "needs a loader or keeps thread data"
        assert segment != 1 or address >= 0x70000000, "in the emulated address space"
    objdump = ndk / "llvm-objdump"
    text = subprocess.run(
        [objdump, "-d", "--no-show-raw-insn", "--mattr=+neon,+vfp3", path], capture_output=True, text=True, check=True
    ).stdout
    function, found = "", set()
    for line in text.splitlines():
        if name := re.match(r"[0-9a-f]+ <(.+)>:", line):
            function = name[1] if not name[1].startswith("$") else function
        elif re.search(r":\s+v[a-z]+[\w.]*\s", line):
            found.add(function)
    assert found == FLOATING_POINT, f"floating-point registers are used in {sorted(found ^ FLOATING_POINT)}"


def main():
    ndk = ndk_bin()
    clang = ndk / f"armv7a-linux-androideabi29-clang{'.cmd' if os.name == 'nt' else ''}"
    env = dict(os.environ, CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER=str(clang))
    # Those of the build of the app are for its own processor
    env.pop("RUSTFLAGS", None)
    root = CRATE.parent.parent
    subprocess.run(
        ["cargo", "rustc", "--release", "-p", CRATE.name, "--bin", CRATE.name, "--target", TARGET, "--", *FLAGS],
        cwd=root, env=env, check=True,
    )
    built = Path(env.get("CARGO_TARGET_DIR", root / "target")) / TARGET / "release" / CRATE.name
    check(built, ndk)
    if len(sys.argv) > 1:
        output = Path(sys.argv[1])
        output.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(built, output)
        built = output
    print(f"{built}: {built.stat().st_size} bytes")


if __name__ == "__main__":
    main()
