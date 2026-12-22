#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Compiles backend/cal3ds-vulkan/src/shaders to SPIR-V. See the README there.

glslangValidator comes from PATH or from the GLSLANG environment variable.
"""
import os
import re
import subprocess
import sys
from pathlib import Path

SHADERS = Path(__file__).resolve().parent.parent / "backend/cal3ds-vulkan/src/shaders"


def variants(text):
    """[(name or None, [defines])] of a shader."""
    found = [line.split() for line in re.findall(r"^//@variant (.+)$", text, re.M)]
    return [(words[0], words[1:]) for words in found] or [(None, [])]


def main():
    glslang = os.environ.get("GLSLANG", "glslangValidator")
    failed = 0
    for source in sorted(p for p in SHADERS.iterdir() if p.suffix in (".vert", ".frag", ".comp")):
        for name, defines in variants(source.read_text(encoding="utf-8")):
            out = source.with_name(f"{source.name}.{name}.spv" if name else f"{source.name}.spv")
            command = [glslang, "-V", "--target-env", "vulkan1.1", *(f"-D{d}" for d in defines), "-o", str(out), str(source)]
            result = subprocess.run(command, capture_output=True, text=True)
            if result.returncode:
                failed += 1
                print(f"{source.name} {name or ''}\n{result.stdout}", file=sys.stderr)
    return 1 if failed else 0


if __name__ == "__main__":
    assert variants("//@variant a X Y=2\n//@variant b\nvoid main(){}") == [("a", ["X", "Y=2"]), ("b", [])]
    assert variants("void main(){}") == [(None, [])]
    sys.exit(main())
