"""Builds, records and samples the profiling build on a device (`tools/android-profiling` of azahar-rf). README.md says how
to read what comes out."""

import os
import re
import subprocess
import sys
import time
from pathlib import Path

from . import trace_summary
from .adb import ROOT, NotRun, find_ndk, output_folder

HERE = Path(__file__).parent
LIBRARY = "libcalamansi_native.so"
# Not the folder of `build_android.py`, which all worktrees share, and whose library has neither markers nor symbols.
TARGET_DIR = ROOT / "target/android-profile"
UNSTRIPPED = TARGET_DIR / "aarch64-linux-android/release"
LAUNCHER = "/data/local/tmp/agi_launch_producer"
COUNTER_PERIOD_NS = 1_000_000


def info(text):
    print(f"==> {text}", file=sys.stderr)


def warn(text):
    print(f"warning: {text}", file=sys.stderr)


def build_environment(environment):
    """For cargo: the release profile with symbols and frame pointers, which cost a few percent at most."""
    # `RUSTFLAGS` replaces those of `.cargo/config.toml`, so what is there has to be in it.
    config = (ROOT / ".cargo/config.toml").read_text(encoding="utf-8")
    flags = re.findall(r'"([^"]*)"', re.search(r"^rustflags = \[(.*)\]", config, re.M)[1])
    return environment | {
        "CARGO_TARGET_DIR": str(TARGET_DIR),
        "RUSTFLAGS": " ".join([*flags, "-C", "force-frame-pointers=yes"]),
        "CARGO_PROFILE_RELEASE_STRIP": "none",
        "CARGO_PROFILE_RELEASE_DEBUG": "line-tables-only",
    }


def profiling_command(command):
    """The command of `build_android.py` with trace markers and test switches in. A feature is only taken for a package
    that is named, and `profiling` is one of `cal3ds-common` for all crates."""
    if command[:2] == ["cargo", "build"]:
        return [*command, "-p", "cal3ds-common", "--features", "cal3ds-common/profiling"]
    return command


def install(device, build=True):
    """`device` is None to only build."""
    sys.path.insert(0, str(ROOT / "tools"))
    import build_android

    if build:
        run = build_android.run
        build_android.run = lambda command, cwd, env=None: run(profiling_command(command), cwd, env)
        os.environ.update(build_environment(dict(os.environ)))
        build_android.main()
    apk = ROOT / "android/app/build/outputs/apk/debug/app-debug.apk"
    if not apk.is_file():
        raise NotRun(f"no APK at {apk}")
    if not (UNSTRIPPED / LIBRARY).is_file():
        warn(f"no {LIBRARY} with symbols in {UNSTRIPPED}: samples will have no names, and the APK is another build")
    if device:
        info(f"Installing {device.package} from {apk}")
        # Over what is there, so that saves and settings stay. -t: builds for one ABI are marked as tests.
        result = device.run("install", "-r", "-t", apk, capture_output=False)
        if result.returncode:
            raise NotRun("adb install failed")


def trace(device, seconds=10, level=None, gpu=False, out=None):
    pid = device.pid()
    if level is not None and device.prop("debug.azahar.trace") != str(level):
        device.set_prop("debug.azahar.trace", level)
        if pid:
            raise NotRun(
                f"marker level changed to {level}, but {device.package} runs with the old one: start the app and the game "
                "again, then repeat this"
            )
    if gpu:
        # The driver's render stages are there for apps started from now on.
        if device.prop("debug.graphics.gpu.profiler.perfetto") != "1":
            device.set_prop("debug.graphics.gpu.profiler.perfetto", 1)
            if pid:
                warn("GPU render stages need the app to be started again")
        try:
            start_gpu_producer(device)
        except NotRun as error:
            warn(f"{error}; going on without GPU counters")
    if not pid:
        warn(f"{device.package} is not running: the trace has only the system until it starts")

    folder = output_folder("trace", out)
    device.write_info(folder)
    config = (HERE / "perfetto.pbtx").read_text(encoding="utf-8")
    config = config.replace("@DURATION_MS@", str(int(seconds * 1000))).replace("@PACKAGE@", device.package)
    if gpu:
        config += gpu_config(wanted_counters(device))
    (folder / "config.pbtx").write_text(config, encoding="utf-8", newline="\n")
    remote = f"/data/misc/perfetto-traces/backend-{int(time.time())}.perfetto-trace"
    info(f"Tracing for {seconds:g} s")
    result = device.run("shell", f"perfetto --txt -c - -o {remote}", input=config.encode())
    local = folder / "trace.perfetto-trace"
    pulled = device.pull(remote, local)
    device.sh(f"rm -f {remote}")
    if not pulled:
        raise NotRun(f"no trace came back: {result.stderr.decode(errors='replace').strip()[-500:]}")
    info(f"Trace: {local} (open at https://ui.perfetto.dev)")
    lines = []

    def say(text):
        print(text)
        lines.append(text)

    if trace_summary.summarize(local, device.package, say=say):
        (folder / "summary.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")


# --- GPU counters: the producer of Android GPU Inspector (AGI) gives the driver's hardware counters to Perfetto as the data
# source gpu.counters. AGI's desktop app puts its launcher on the device, with an APK: open it once with the device
# connected, or record a system profile with it.


def has_counters(device):
    return re.search(r"^gpu\.counters", device.sh("perfetto --query 2>/dev/null"), re.M) is not None


def start_gpu_producer(device):
    if not has_counters(device):
        if device.sh(f"[ -x {LAUNCHER} ] && echo yes") != "yes":
            raise NotRun(f"{LAUNCHER} not found; set the device up once with the desktop app of AGI")
        info("Starting the GPU counter producer of AGI")
        device.sh(f"cd /data/local/tmp && (nohup {LAUNCHER} > agi_launch_producer.log 2>&1 &)")
        for _ in range(10):
            if has_counters(device):
                break
            time.sleep(0.5)
        else:
            print(device.sh("cat /data/local/tmp/agi_launch_producer.log"), file=sys.stderr)
            raise NotRun("the producer did not register gpu.counters (a GPU driver without support?)")
    info("gpu.counters is available")


def stop_gpu_producer(device):
    device.sh("pkill -f agi_launch_[p]roducer")


def varint(data, at):
    shift = result = 0
    while True:
        byte = data[at]
        at += 1
        result |= (byte & 0x7F) << shift
        if not byte & 0x80:
            return result, at
        shift += 7


def fields(data):
    """Number and value of each field of a protobuf message."""
    at = 0
    while at < len(data):
        key, at = varint(data, at)
        wire = key & 7
        if wire == 0:
            value, at = varint(data, at)
        elif wire in (1, 2, 5):
            size, at = varint(data, at) if wire == 2 else ({1: 8, 5: 4}[wire], at)
            value, at = data[at : at + size], at + size
        else:
            raise ValueError(f"wire type {wire}")
        yield key >> 3, value


def first(data, number):
    return next((value for found, value in fields(data) if found == number), None)


def read_counters(state):
    """Number, whether the driver picks it by itself, and name of each counter, from `perfetto --query-raw`:

    TracingServiceState.data_sources(2) -> ds_descriptor(1) -> name(1), gpu_counter_descriptor(5)
      GpuCounterDescriptor.specs(1) -> counter_id(1), name(2), select_by_default(9)"""
    for number, source in fields(state):
        described = first(source, 1) if number == 2 else None
        if described is not None and first(described, 1) == b"gpu.counters":
            specs = [spec for number, spec in fields(first(described, 5) or b"") if number == 1]
            # A counter with number 0 may leave it out.
            return [(first(spec, 1) or 0, bool(first(spec, 9)), (first(spec, 2) or b"").decode()) for spec in specs]
    return []


def list_counters(device):
    return read_counters(device.read("perfetto --query-raw"))


def wanted_counters(device):
    """The driver's own choice and a few that tell one bottleneck from another, or `CAL3DS_GPU_COUNTERS`."""
    if asked := os.environ.get("CAL3DS_GPU_COUNTERS"):
        return [int(number) for number in asked.replace(",", " ").split()]
    more = re.compile("Bus Busy|GPU Frequency|Texture Pipes Busy|Shaders Stalled")
    return [number for number, default, name in list_counters(device) if default or more.search(name)]


def gpu_config(counters):
    ids = "".join(f"      counter_ids: {number}\n" for number in counters)
    return f"""
# GPU hardware counters (from the producer of AGI)
data_sources {{
  config {{
    name: "gpu.counters"
    gpu_counter_config {{
      counter_period_ns: {COUNTER_PERIOD_NS}
{ids}    }}
  }}
}}

# GPU render stages from the driver (needs debug.graphics.gpu.profiler.perfetto=1 before the app starts)
data_sources {{
  config {{
    name: "gpu.renderstages"
  }}
}}
"""


# --- CPU sampling


def sample(device, seconds=15, call_graph="fp", frequency=4000, record=None, out=None):
    """Writes perf.data, report.html (with flame graphs), threads.txt (CPU time per thread), symbols.txt (hottest functions
    per thread) and emu-thread.txt (call graph of the emulation thread).

    `record` says what is sampled in place of CPU time, as "-c 1000 -e branch-misses": a sample every thousand
    mispredicted branches, to see where they are. The period goes before the event it is for."""
    ndk = find_ndk()
    scripts = ndk / "simpleperf" if ndk else None
    if not scripts or not scripts.is_dir():
        raise NotRun("no NDK with simpleperf; set ANDROID_NDK_HOME")
    if not device.pid():
        raise NotRun(f"{device.package} is not running; start a game in it first")
    host = {"linux": "linux/x86_64/simpleperf", "darwin": "darwin/x86_64/simpleperf"}
    host = scripts / "bin" / host.get(sys.platform, "windows/x86_64/simpleperf.exe")
    symbols = (UNSTRIPPED / LIBRARY).is_file()
    if not symbols:
        warn("no library with symbols: make the build with `backend_device.py install`")
    folder = output_folder("samples", out)
    device.write_info(folder)
    # The scripts find the device by these.
    environment = os.environ | {"ANDROID_SERIAL": device.serial}
    environment["PATH"] = str(Path(device.adb).parent) + os.pathsep + environment["PATH"]

    def script(name, *args, **options):
        command = [sys.executable, scripts / name, *args, "--ndk_path", ndk]
        return subprocess.run(list(map(str, command)), cwd=folder, env=environment, **options).returncode == 0

    info(f"Recording {device.package} for {seconds:g} s -> {folder}")
    # cpu-clock counts time on a CPU in user space and in the kernel (calls of the driver, futexes).
    graph = "" if call_graph == "none" else f"--call-graph {call_graph}"
    options = f"{record or f'-e cpu-clock -f {frequency}'} {graph} --duration {seconds:g}"
    # -nb: with -lib this would push the library with its symbols to the device, which frame pointers do not need.
    if not script("app_profiler.py", "-p", device.package, "-r", options, "-nb", "-o", "perf.data"):
        raise NotRun(
            "recording failed. The first time after a start of the device, simpleperf turns profiling from the shell on "
            "(security.perf_harden=0), which can take a moment: try again"
        )
    info("Collecting symbols")
    # The sampled system libraries come from the device, ours from the build, by build ID.
    quiet = {"stdout": subprocess.DEVNULL, "stderr": subprocess.DEVNULL}
    libraries = ["-lib", UNSTRIPPED] if symbols else []
    if not script("binary_cache_builder.py", "-i", "perf.data", *libraries, **quiet):
        warn("binary_cache_builder.py failed")

    info("Writing reports")

    def report(name, *args):
        command = [host, "report", "-i", "perf.data", "--symfs", "binary_cache", *args]
        with open(folder / name, "wb") as file:
            subprocess.run(list(map(str, command)), cwd=folder, stdout=file, stderr=subprocess.DEVNULL)

    report("threads.txt", "--sort", "comm", "--percent-limit", "0.5")
    report("symbols.txt", "--sort", "comm,dso,symbol", "--percent-limit", "0.2")
    if graph:
        threads = ",".join(trace_summary.EMU_THREADS)
        columns = ["--children", "--sort", "symbol", "-g", "caller", "--percent-limit", "1"]
        report("emu-thread.txt", "--comms", threads, *columns)
    if not script("report_html.py", "-i", "perf.data", "-o", "report.html", "--no_browser", **quiet):
        warn("report_html.py failed")
    info("CPU time per thread:")
    text = (folder / "threads.txt").read_text(encoding="utf-8", errors="replace")
    print("\n".join(text[max(text.find("Overhead"), 0) :].splitlines()[:25]))
    info(f"Reports in {folder} (open report.html in a browser)")
