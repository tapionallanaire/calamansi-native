#!/usr/bin/env python3
"""Compile engine/gpu/shaders to the checked-in .spv files with the NDK's glslc, and validate them.

Usage:
  python tools/build_shaders.py           # rebuild every .spv
  python tools/build_shaders.py --check   # fail when a checked-in .spv is not what its source gives

Uses NDK r27c's shader-tools under ANDROID_HOME, or the glslc and spirv-val in the folder GLSLC_DIR names.
"""
from __future__ import annotations

import os
import subprocess
import sys
import tempfile
from pathlib import Path

SHADERS = Path(__file__).resolve().parent.parent / "engine" / "gpu" / "shaders"
NDK = "27.3.13750724"

# output: source, then its defines
BUILDS = {
    "depth.comp.spv": ("depth.comp",),
    "overlay.frag.spv": ("overlay.frag",),
    "overlay.vert.spv": ("overlay.vert",),
    "present.frag.spv": ("present.frag",),
    "present.vert.spv": ("present.vert",),
    "present_panel.frag.spv": ("present.frag", "PANEL"),
    "present_stereo.frag.spv": ("present.frag", "STEREO"),
    "raster.frag.spv": ("raster.frag",),
    "raster.vert.spv": ("raster.vert",),
    "raster_depth.frag.spv": ("raster.frag", "WRITES_DEPTH"),
    "shade.vert.spv": ("shade.vert",),
    "spread.frag.spv": ("spread.frag",),
    "spread_depth.frag.spv": ("spread.frag", "OF_DEPTH"),
    "tone.comp.spv": ("tone.comp",),
    "transfer.comp.spv": ("transfer.comp",),
    "transfer.frag.spv": ("transfer.frag",),
    "transfer.vert.spv": ("transfer.vert",),
    "upright.comp.spv": ("upright.comp",),
    "upright_image.comp.spv": ("upright.comp", "TO_IMAGE"),
}


def tools() -> Path:
    if folder := os.environ.get("GLSLC_DIR"):
        return Path(folder)
    sdk = Path(os.environ.get("ANDROID_HOME") or Path(os.environ["LOCALAPPDATA"]) / "Android" / "Sdk")
    return next((sdk / "ndk" / NDK / "shader-tools").iterdir())


def main() -> int:
    check = "--check" in sys.argv[1:]
    bin_dir = tools()
    if missing := {p.name for p in SHADERS.glob("*.spv")} ^ BUILDS.keys():
        print(f"not in both BUILDS and {SHADERS}: {sorted(missing)}", file=sys.stderr)
        if check or missing - BUILDS.keys():
            return 1
    stale = []
    with tempfile.TemporaryDirectory() as folder:
        for name, (source, *defines) in BUILDS.items():
            made = Path(folder) / name
            # vulkan1.0 is SPIR-V 1.0, what every driver takes, see depth.comp
            subprocess.run([bin_dir / "glslc", "-O", "--target-env=vulkan1.0", *(f"-D{d}" for d in defines), SHADERS / source, "-o", made], check=True)
            subprocess.run([bin_dir / "spirv-val", "--target-env", "vulkan1.0", made], check=True)
            code, kept = made.read_bytes(), SHADERS / name
            if not kept.is_file() or kept.read_bytes() != code:
                stale.append(name)
                if not check:
                    kept.write_bytes(code)
    print(f"{len(BUILDS)} shaders valid, {'stale' if check else 'rewritten'}: {', '.join(stale) or 'none'}")
    return 1 if check and stale else 0


if __name__ == "__main__":
    sys.exit(main())
