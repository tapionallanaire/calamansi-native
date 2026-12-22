#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Compiles the stand-in's fragment shader, fragment.glsl, into the packs beside it. Run it when the shader changes.

glslangValidator comes from PATH or from the GLSLANG environment variable. Needs the Python package `zstandard`.

There are 156 shaders of about 40 KiB that differ little, so they are not in `shaders/` with a file each: 6.5 MB would
be 0.9 MB compressed. A pack has the variants (`variant` in ../stand_in.rs) for one kind of device: how it gets at the
normal, and whether it cannot shade coarsely. Its content: a hash of the shader's text, the length of each variant in
words, and their SPIR-V.
"""
import os
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

import zstandard

HERE = Path(__file__).resolve().parent
VARIANTS = 26
BASES = {"quaternion": (0, 0), "tangents": (0, 1), "corners": (1, 0)}


def defines(variant):
    """See `variant` in ../stand_in.rs."""
    of = dict(TEX0_KIND=0, WRITES_DEPTH=2, SHADOW_TARGET=0, LIT=1, PROCTEX=0, OWN_PIXEL=0, BLEND_EMUL=0, CUSTOM_NORMAL=0)
    if variant < 12:
        shape = variant % 6
        of.update(TEX0_KIND=shape // 2, WRITES_DEPTH=shape % 2, LIT=int(variant < 6))
    elif variant < 15:
        of.update(TEX0_KIND=variant - 12, PROCTEX=1)
    elif variant == 15:
        of.update(LIT=0, PROCTEX=1)
    elif variant == 16:
        of.update(PROCTEX=1, CUSTOM_NORMAL=1)
    elif variant < 20:
        of.update(TEX0_KIND=variant - 17, WRITES_DEPTH=0, SHADOW_TARGET=1, PROCTEX=1)
    elif variant == 20:
        of.update(LIT=0, OWN_PIXEL=1)
    elif variant == 21:
        of.update(PROCTEX=1, OWN_PIXEL=1)
    elif variant == 22:
        of.update(LIT=0, BLEND_EMUL=1)
    else:
        of.update(TEX0_KIND=variant - 23, PROCTEX=1, BLEND_EMUL=1)
    return of


def fnv1a(data):
    value = 0xCBF29CE484222325
    for byte in data:
        value = (value ^ byte) * 0x100000001B3 % 2**64
    return value


def main():
    glslang = os.environ.get("GLSLANG", "glslangValidator")
    text = (HERE / "fragment.glsl").read_bytes().replace(b"\r", b"")
    settings = zstandard.ZstdCompressionParameters.from_level(22, write_content_size=True, write_checksum=True)
    for basis, (barycentric, tangents) in BASES.items():
        for fast in (0, 1):
            shaders = []
            for variant in range(VARIANTS):
                of = defines(variant) | dict(
                    BARYCENTRIC=barycentric, TANGENT_BASIS=tangents, FAST_STAND_IN=fast, REAL_BRANCHES=1, HALF=1)
                with tempfile.TemporaryDirectory() as folder:
                    out = Path(folder) / "out.spv"
                    command = [glslang, "-V", "-g0", "--target-env", "vulkan1.1", "-S", "frag", "-o", str(out)]
                    command += [f"-D{name}={value}" for name, value in of.items()]
                    result = subprocess.run([*command, str(HERE / "fragment.glsl")], capture_output=True, text=True)
                    if result.returncode:
                        print(basis, fast, variant, result.stdout, file=sys.stderr)
                        return 1
                    shaders.append(out.read_bytes())
            head = struct.pack(f"<Q{VARIANTS}I", fnv1a(text), *(len(shader) // 4 for shader in shaders))
            pack = zstandard.ZstdCompressor(compression_params=settings).compress(head + b"".join(shaders))
            (HERE / f"{basis}{'_fast' if fast else ''}.zst").write_bytes(pack)
    return 0


if __name__ == "__main__":
    assert fnv1a(b"a") == 0xAF63DC4C8601EC8C
    sys.exit(main())
