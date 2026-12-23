"""Access to one Android device over adb (`common.sh` of azahar-rf)."""

import os
import re
import shutil
import subprocess
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PACKAGE = "org.calamansi.native3ds"
MIN_BATTERY = 15


class NotRun(Exception):
    """Nothing was tested, for this reason. The program ends with 2, which is neither right nor wrong."""


def quote(text):
    """`text` as one word for the shell of the device."""
    return "'" + str(text).replace("'", "'\\''") + "'"


def find_sdk():
    for name in ("ANDROID_HOME", "ANDROID_SDK_ROOT"):
        if os.environ.get(name):
            return Path(os.environ[name])
    local = ROOT / "android/local.properties"
    if local.is_file():
        found = re.findall(r"^sdk\.dir=(.*)$", local.read_text(encoding="utf-8"), re.M)
        if found:
            # The file escapes the colon and the backslashes of a Windows path.
            return Path(re.sub(r"\\(.)", r"\1", found[-1]))
    usual = Path(os.environ.get("LOCALAPPDATA", "")) / "Android/Sdk"
    return usual if usual.is_dir() else None


def find_ndk():
    """An NDK with simpleperf. Any will do, so the newest."""
    if os.environ.get("ANDROID_NDK_HOME"):
        return Path(os.environ["ANDROID_NDK_HOME"])
    sdk = find_sdk()
    found = list(sdk.glob("ndk/*/simpleperf/app_profiler.py")) if sdk else []
    version = lambda path: [int(part) for part in re.findall(r"\d+", path.parents[1].name)]
    return max(found, key=version).parents[1] if found else None


def find_adb():
    found = os.environ.get("ADB") or shutil.which("adb")
    if not found and (sdk := find_sdk()):
        found = shutil.which("adb", path=str(sdk / "platform-tools"))
    if not found:
        raise NotRun("adb not found; put it on PATH or set ADB or ANDROID_HOME")
    return found


class Device:
    """The device is always named: with no serial, adb takes whatever device happens to be connected."""

    def __init__(self, serial, package=PACKAGE):
        if not serial:
            raise NotRun("no device named: set ANDROID_SERIAL or give --serial")
        self.adb, self.serial, self.package = find_adb(), serial, package
        state = self.run("get-state").stdout.decode(errors="replace").strip()
        if state != "device":
            raise NotRun(f"device '{serial}' is not reachable (state: {state or 'none'})")

    def run(self, *args, **options):
        options = {"capture_output": True} | options
        if "input" not in options:
            # Or adb takes what the caller was to read.
            options["stdin"] = subprocess.DEVNULL
        return subprocess.run([self.adb, "-s", self.serial, *map(str, args)], **options)

    def sh(self, command):
        """Output of a command, both streams, without the line ends of Windows that some versions of adb make."""
        out = self.run("shell", command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, capture_output=False)
        return out.stdout.decode(errors="replace").replace("\r", "").strip()

    def read(self, command):
        """Output of a command as it is. exec-out mixes the error stream in, so that one is left out."""
        return self.run("exec-out", f"{command} 2>/dev/null").stdout

    def pull(self, remote, local):
        return self.run("pull", remote, local).returncode == 0

    def push(self, local, remote):
        return self.run("push", local, remote).returncode == 0

    def prop(self, name):
        return self.sh(f"getprop {name}")

    def set_prop(self, name, value):
        self.sh(f"setprop {name} {quote(value)}")

    def pid(self):
        return next(iter(self.sh(f"pidof {self.package}").split()), "")

    def require_battery(self):
        level = re.search(r"^ *level: *(\d+)$", self.sh("dumpsys battery"), re.M)
        if not level:
            raise NotRun("battery level not known")
        if int(level[1]) < MIN_BATTERY:
            raise NotRun(f"battery at {level[1]}% (<{MIN_BATTERY}%)")

    def write_info(self, folder):
        """What commonly explains why two runs differ in speed: clocks, heat, battery."""
        cores = """for c in /sys/devices/system/cpu/cpu[0-9]*; do
            f=$c/cpufreq/scaling
            echo "${c##*/}: $(cat ${f}_cur_freq)/$(cat ${f}_max_freq) $(cat ${f}_governor)"
        done 2>/dev/null"""
        gpu = "cd /sys/class/kgsl/kgsl-3d0 2>/dev/null && cat gpu_model gpuclk max_gpuclk 2>/dev/null"
        version = re.search(r"versionName=(.*)", self.sh(f"dumpsys package {self.package}"))
        heat = re.search(r"^Thermal Status: (.*)", self.sh("dumpsys thermalservice"), re.M)
        battery = re.findall(r"(?:level|temperature|AC powered|USB powered): \S+", self.sh("dumpsys battery"))
        names = ("ro.product.model", "ro.soc.model", "ro.build.fingerprint", "debug.azahar.trace")
        lines = [
            f"date: {time.strftime('%Y-%m-%dT%H:%M:%S%z')}",
            f"package: {self.package} ({version[1] if version else 'not installed'})",
            *(f"{name}: {self.prop(name)}" for name in names),
            f"thermal status: {heat[1] if heat else ''}",
            f"battery: {' '.join(battery)}",
            "--- cpufreq (cur/max kHz, governor)",
            self.sh(cores),
            "--- gpu",
            self.sh(gpu),
        ]
        (folder / "device-info.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")


def output_folder(kind, asked=None):
    folder = Path(asked) if asked else ROOT / "target/device" / f"{kind}-{time.strftime('%Y%m%d-%H%M%S')}"
    folder.mkdir(parents=True, exist_ok=True)
    return folder.resolve()
