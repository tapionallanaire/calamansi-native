"""Builds, signs and checks a release APK, and prints the release notes' SHA-256 line the in-app updater asks for.

  python tools/release_apk.py v0.3.0          assembleRelease, align, sign, check -> dist/calamansi-native-v0.3.0.apk
  python tools/release_apk.py --check X.apk   only the checks
  python tools/release_apk.py --self-test

Run tools/build_android.py first: it makes the native library, the bundled assets and the licence texts.
The tag must be v<versionName> of android/app/build.gradle.kts. Which key signs is the owner's choice, given by
  CALAMANSI_KEYSTORE, CALAMANSI_KEYSTORE_PASSWORD, CALAMANSI_KEY_ALIAS (optional),
  CALAMANSI_LINEAGE (optional: apksigner's lineage file after a key change),
  CALAMANSI_SIGNER_SHA256 (optional: the certificate the result must have).
Nothing is uploaded.
"""
import hashlib
import os
import re
import struct
import subprocess
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PACKAGE = "org.calamansi.native3ds"
PAGE = 16384

# ours, Save Sync's, FFmpeg's (tools/build_ffmpeg.py) and libadrenotools with its hooks
LIBS = {f"lib/arm64-v8a/lib{name}.so" for name in (
    "calamansi_native", "syncthing",
    "avcodec", "avfilter", "avformat", "avutil", "swscale",
    "adrenotools", "hook_impl", "main_hook", "file_redirect_hook", "gsl_alloc_hook",
)}
# Everything of ours an APK carries. A new asset is added here on purpose, so no key, dump or local file slips in.
ASSETS = {
    "assets/llvm-18.1.8-android.zip",
    "assets/android-sysroot.zip",
    "assets/licenses/THIRD_PARTY_LICENSES.txt",
    "assets/licenses/RUST-CRATES.txt",
    "assets/licenses/FFMPEG.txt",
}
REQUIRED = LIBS | ASSETS
NEVER = re.compile(r"\.(3ds|cci|cxi|cia|app|jks|keystore|p12|pem|sav)$|(^|/)(aes_keys|seeddb|boot9|boot11|prod\.keys)", re.I)


def content_problems(names):
    names = set(names)
    problems = [f"missing {n}" for n in sorted(REQUIRED - names)]
    for n in sorted(names):
        if NEVER.search(n):
            problems.append(f"must not ship: {n}")
        elif n.startswith("lib/") and n not in LIBS:
            problems.append(f"unknown library: {n}")
        elif n.startswith("assets/") and not n.endswith("/") and n not in ASSETS:
            # dexopt profiles are the Android build's own
            if not n.startswith("assets/dexopt/"):
                problems.append(f"asset not on the list: {n}")
    return problems


def elf_problem(data):
    """Why a 64-bit little-endian library would not load on a device with 16 KiB pages, or None."""
    if data[:6] != b"\x7fELF\x02\x01":
        return "not a 64-bit ELF file"
    offset, size, count = struct.unpack_from("<Q", data, 32)[0], *struct.unpack_from("<HH", data, 54)
    for i in range(count):
        kind, _, _, _, _, _, _, align = struct.unpack_from("<IIQQQQQQ", data, offset + i * size)
        if kind == 1 and align < PAGE:
            return f"a LOAD segment is aligned to {align}, not {PAGE}"
    return None


def gradle_version(text):
    code = re.search(r"versionCode\s*=\s*(\d+)", text)
    name = re.search(r'versionName\s*=\s*"([^"]+)"', text)
    if not code or not name:
        sys.exit("no versionCode or versionName in android/app/build.gradle.kts")
    return int(code[1]), name[1]


def build_tool(name):
    sdk = os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT") or sys.exit("set ANDROID_HOME")
    versions = sorted((Path(sdk) / "build-tools").iterdir(), key=lambda p: [int(x) for x in re.findall(r"\d+", p.name)])
    for candidate in (name, name + ".exe", name + ".bat"):
        if os.name == "nt" and candidate == name:
            continue
        if (versions[-1] / candidate).is_file():
            return str(versions[-1] / candidate)
    sys.exit(f"no {name} in {versions[-1]}")


def run(*cmd, **kwargs):
    done = subprocess.run([str(c) for c in cmd], capture_output=True, text=True, encoding="utf-8", errors="replace", **kwargs)
    if done.returncode != 0:
        sys.exit(f"{Path(str(cmd[0])).name} failed:\n{done.stdout[-4000:]}{done.stderr[-4000:]}")
    return done.stdout


def check(apk):
    with zipfile.ZipFile(apk) as z:
        problems = content_problems(z.namelist())
        for lib in sorted(LIBS & set(z.namelist())):
            if why := elf_problem(z.read(lib)):
                problems.append(f"{lib}: {why}")
    code, name = gradle_version((ROOT / "android/app/build.gradle.kts").read_text(encoding="utf-8"))
    badging = run(build_tool("aapt2"), "dump", "badging", apk).splitlines()[0]
    if f"name='{PACKAGE}' versionCode='{code}' versionName='{name}'" not in badging:
        problems.append(f"the APK is {badging}, the source says {PACKAGE} {name} ({code})")
    aligned = subprocess.run([build_tool("zipalign"), "-c", "-P", "16", "4", str(apk)], capture_output=True)
    if aligned.returncode != 0:
        problems.append("not aligned for 16 KiB pages (zipalign -c -P 16 4)")
    certificates = run(build_tool("apksigner"), "verify", "--print-certs", apk)
    signers = re.findall(r"certificate SHA-256 digest: ([0-9a-f]{64})", certificates)
    if "CN=Android Debug" in certificates:
        problems.append("signed with a debug key")
    expected = os.environ.get("CALAMANSI_SIGNER_SHA256", "").replace(":", "").lower()
    if expected and expected not in signers:
        problems.append(f"signed by {signers}, expected {expected}")
    if problems:
        sys.exit(f"{apk} is not ready for release:\n  " + "\n  ".join(problems))
    print(f"{apk}: contents, version, alignment and signature are good\nsigner {' '.join(signers)}")


def release(tag):
    _, name = gradle_version((ROOT / "android/app/build.gradle.kts").read_text(encoding="utf-8"))
    if tag != f"v{name}":
        sys.exit(f"the tag must be v{name}, the versionName in build.gradle.kts; got {tag}")
    for needed in ("CALAMANSI_KEYSTORE", "CALAMANSI_KEYSTORE_PASSWORD"):
        if not os.environ.get(needed):
            sys.exit(f"set {needed}")
    gradle = ROOT / "android" / ("gradlew.bat" if os.name == "nt" else "gradlew")
    run(gradle, ":app:assembleRelease", "--no-daemon", cwd=ROOT / "android")
    unsigned = ROOT / "android/app/build/outputs/apk/release/app-release-unsigned.apk"
    out = ROOT / "dist" / f"calamansi-native-{tag}.apk"
    out.parent.mkdir(exist_ok=True)
    aligned = out.with_suffix(".aligned")
    run(build_tool("zipalign"), "-P", "16", "-f", "4", unsigned, aligned)
    sign = [build_tool("apksigner"), "sign", "--ks", os.environ["CALAMANSI_KEYSTORE"], "--ks-pass", "env:CALAMANSI_KEYSTORE_PASSWORD"]
    if alias := os.environ.get("CALAMANSI_KEY_ALIAS"):
        sign += ["--ks-key-alias", alias]
    if lineage := os.environ.get("CALAMANSI_LINEAGE"):
        # v3 from Android 9 on, below our minimum: older schemes can't carry the history
        sign += ["--lineage", lineage, "--rotation-min-sdk-version", "28", "--v1-signing-enabled", "false", "--v2-signing-enabled", "false"]
    run(*sign, "--out", out, aligned)
    aligned.unlink()
    check(out)
    with out.open("rb") as f:
        print(f"\nRelease notes line (the updater needs it):\nSHA-256: {hashlib.file_digest(f, 'sha256').hexdigest()}")


def self_test():
    good = REQUIRED | {"classes.dex", "assets/dexopt/baseline.prof"}
    assert content_problems(good) == []
    assert content_problems(good - {"assets/licenses/RUST-CRATES.txt"}) == ["missing assets/licenses/RUST-CRATES.txt"]
    for bad in ("assets/aes_keys.txt", "assets/game.3ds", "assets/titles/x/notes.txt", "lib/arm64-v8a/libother.so", "res/raw/release.jks"):
        assert len(content_problems(good | {bad})) == 1, bad

    def elf(align):
        head = bytearray(64)
        head[:6] = b"\x7fELF\x02\x01"
        struct.pack_into("<Q", head, 32, 64)
        struct.pack_into("<HH", head, 54, 56, 1)
        return bytes(head) + struct.pack("<IIQQQQQQ", 1, 5, 0, 0, 0, 0, 0, align)

    assert elf_problem(elf(PAGE)) is None
    assert elf_problem(elf(4096)) and elf_problem(b"MZ")
    assert gradle_version('versionCode = 7\nversionName = "1.2"') == (7, "1.2")
    print("ok")


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        self_test()
    elif len(sys.argv) == 3 and sys.argv[1] == "--check":
        check(Path(sys.argv[2]))
    elif len(sys.argv) == 2 and sys.argv[1].startswith("v"):
        release(sys.argv[1])
    else:
        sys.exit(__doc__)
