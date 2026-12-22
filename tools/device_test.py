"""Settings and A/B measurements on a handheld over adb. Never taps the screen.

  list                              games built on the device
  get ID                            the settings that differ from the defaults
  set ID KEY=VALUE [KEY= ...]       change them for the next start; an empty value goes back to the default
  launch ID                         close the running game without asking and start this one
  exit                              close the running game
  latency [SAMPLES]                 SurfaceFlinger frame times of the running game
  ab ID KEY=VALUE [...] [--pairs N] [--warmup S] [--seconds S]
                                    alternates runs with the settings (on) and without them (off), then a table
  --self-test

KEYs are the runtime's switches (docs/env_switches.tsv), res_scale, anti_aliasing and swap_screens. ab measures what the
game shows on its own after the start (title screen or demo), --warmup seconds in, and puts the old settings back.
ADB names the adb binary, ANDROID_SERIAL the device, CALAMANSI_PACKAGE the app (org.calamansi.native3ds.test for a test build).
"""
import json
import os
import re
import shlex
import statistics
import subprocess
import sys
import time

CODE = "org.calamansi.native3ds"
PKG = os.environ.get("CALAMANSI_PACKAGE", CODE)
ADB = os.environ.get("ADB", "adb")
UNFINISHED = 2**63 - 1


def shell(command):
    done = subprocess.run([ADB, "shell", command], capture_output=True, text=True, encoding="utf-8", errors="replace")
    if done.returncode != 0:
        sys.exit(f"adb: {done.stderr.strip() or done.stdout.strip()}")
    return done.stdout.replace("\r", "")


def broadcast_result(output):
    """The receiver's JSON from `am broadcast`, or its error."""
    found = re.search(r'Broadcast completed: result=(-?\d+), data="(.*)"', output, re.S)
    if not found:
        raise ValueError(f"no answer from the app: {output.strip()}")
    data = json.loads(found[2])
    if found[1] != "0":
        raise ValueError(data.get("error", found[2]))
    return data


def ask(*extras):
    command = f"am broadcast -n {PKG}/{CODE}.DebugReceiver " + " ".join(shlex.quote(e) for e in extras)
    try:
        return broadcast_result(shell(command))
    except ValueError as e:
        sys.exit(f"error: {e}")


def changes(pairs):
    out = {}
    for pair in pairs:
        key, eq, value = pair.partition("=")
        if not eq or not re.fullmatch(r"[A-Za-z0-9_]+", key):
            sys.exit(f"expected KEY=VALUE, got {pair!r}")
        out[key] = value or None
    return out


def set_values(tid, values):
    return ask("--es", "title_id", tid, "--es", "set", json.dumps(values))


def leave():
    """Closes the running game without asking and waits until its process is gone."""
    if running():
        shell(f"am start -n {PKG}/{CODE}.MainActivity --es action exit")
        for _ in range(30):
            if not running():
                return
            time.sleep(1)
        sys.exit("the game did not close in 30 s")


def running():
    # a warmed-up or closed game leaves no window; the process alone may be an empty one
    # dumpsys leaves out the package where the class name repeats it
    return f"{PKG}/{'' if PKG == CODE else CODE}.GameActivity" in shell("dumpsys activity activities")


def launch(tid):
    leave()  # the same game would only come to the front, with its old settings
    # -T with a date would need the device's clock: a marker in the log says where this run begins
    marker = f"device_test {time.time_ns()}"
    shell(f"log -t CalamansiNative {shlex.quote(marker)}")
    shell(f"am start -n {PKG}/{CODE}.MainActivity --es action play --es title_id {tid} --ez no_prompt true")
    for _ in range(120):
        lines = log_after(marker)
        if any("SESSION_STARTED" in line for line in lines):
            return marker
        if failed := [line for line in lines if "Session launch failed" in line or "status=ERROR" in line]:
            sys.exit(failed[-1])
        time.sleep(1)
    sys.exit("the game did not start in 120 s")


def log_after(marker):
    lines = shell("logcat -d -s CalamansiNative:V").splitlines()
    starts = [i for i, line in enumerate(lines) if marker in line]
    return lines[starts[-1] + 1:] if starts else []


def perf_values(lines):
    """fps and frame_ms of every PERF line."""
    found = [re.search(r"PERF fps=([\d.]+) frame_ms=([\d.]+)", line) for line in lines]
    return [(float(m[1]), float(m[2])) for m in found if m]


def latency_stats(samples):
    """samples: outputs of `dumpsys SurfaceFlinger --latency`, rows of desired, actual and ready times in ns."""
    waits, gaps = [], 0
    for text in samples:
        before = 0
        for line in text.splitlines()[1:]:
            row = line.split()
            if len(row) != 3:
                continue
            _, shown, ready = map(int, row)
            if not (0 < shown < UNFINISHED and 0 < ready < UNFINISHED):
                continue
            waits.append((shown - ready) / 1e6)
            gaps += before > 0 and shown - before > 20e6
            before = shown
    if not waits:
        return {"frames": 0, "median_ms": None, "p90_ms": None, "gaps_over_20ms": 0}
    waits.sort()
    return {"frames": len(waits), "median_ms": round(statistics.median(waits), 2),
            "p90_ms": round(waits[int((len(waits) - 1) * 0.9)], 2), "gaps_over_20ms": gaps}


def latency(count):
    layers = [line.strip() for line in shell("dumpsys SurfaceFlinger --list").splitlines() if f"{PKG}/{CODE}.GameActivity" in line]
    layer = next((name for name in layers if "BLAST" in name), None) or next(iter(layers), None)
    if not layer:
        sys.exit("the game has no layer on screen")
    layer = re.sub(r"^RequestedLayerState\{(.*?) parentId=.*$", r"\1", layer)
    samples = []
    for i in range(count):
        if i:
            time.sleep(2)
        samples.append(shell(f"dumpsys SurfaceFlinger --latency {shlex.quote(layer)}"))
    return latency_stats(samples)


def table(rows):
    """rows: (name, side, {column: number or None}). The runs, then each side's median."""
    columns = list(rows[0][2])
    lines = [["run", "side", *columns]]
    lines += [[name, side, *(show(values[c]) for c in columns)] for name, side, values in rows]
    for side in ("on", "off"):
        picked = [values for _, s, values in rows if s == side]
        medians = []
        for c in columns:
            known = [v[c] for v in picked if v[c] is not None]
            medians.append(show(round(statistics.median(known), 2)) if known else "-")
        lines.append(["median", side, *medians])
    widths = [max(len(line[i]) for line in lines) for i in range(len(lines[0]))]
    return "\n".join("  ".join(cell.rjust(w) for cell, w in zip(line, widths)) for line in lines)


def show(value):
    return "-" if value is None else str(value)


def ab(tid, on, pairs, warmup, seconds):
    before = ask("--es", "title_id", tid)
    old = {key: before.get(key) for key in on}
    rows = []
    try:
        for n in range(pairs):
            # the order turns each pair, so heat does not always fall on the same side
            for side in (("on", "off") if n % 2 == 0 else ("off", "on")):
                set_values(tid, on if side == "on" else dict.fromkeys(on))
                launch(tid)
                time.sleep(warmup)
                marker = f"device_test measure {time.time_ns()}"
                shell(f"log -t CalamansiNative {shlex.quote(marker)}")
                time.sleep(seconds)
                perf = perf_values(log_after(marker))
                shown = latency(3)
                rows.append((f"{side}{n + 1}", side, {
                    "fps": round(statistics.mean(p[0] for p in perf), 2) if perf else None,
                    "frame_ms": round(statistics.mean(p[1] for p in perf), 2) if perf else None, **shown,
                }))
                print(rows[-1], flush=True)
    finally:
        set_values(tid, old)
        leave()
    print(table(rows))


def self_test():
    assert broadcast_result('Broadcasting: Intent {}\nBroadcast completed: result=0, data="{"A":"1"}"\n') == {"A": "1"}
    for bad in ("nothing", 'Broadcast completed: result=1, data="{"error":"no"}"'):
        try:
            broadcast_result(bad)
            raise AssertionError(bad)
        except ValueError:
            pass
    assert changes(["A=1=2", "B="]) == {"A": "1=2", "B": None}
    ms = 1_000_000
    sample = f"16666666\n0 {100 * ms} {98 * ms}\n0 {116 * ms} {112 * ms}\n0 {150 * ms} {144 * ms}\n0 {UNFINISHED} {UNFINISHED}\n0 0 0\n"
    assert latency_stats([sample, sample]) == {"frames": 6, "median_ms": 4.0, "p90_ms": 6.0, "gaps_over_20ms": 2}
    assert latency_stats(["16666666\n"])["frames"] == 0
    assert perf_values(["x PERF fps=59.8 frame_ms=8.10 emu_ms=7", "PERF"]) == [(59.8, 8.1)]
    text = table([("on1", "on", {"fps": 60}), ("off1", "off", {"fps": None}), ("on2", "on", {"fps": 50})]).splitlines()
    assert text[-2].split() == ["median", "on", "55.0"] and text[-1].split() == ["median", "off", "-"], text
    print("ok")


def main(args):
    def option(name, default):
        if name not in args:
            return default
        at = args.index(name)
        value = int(args[at + 1])
        del args[at:at + 2]
        return value

    if args == ["--self-test"]:
        return self_test()
    pairs, warmup, seconds = option("--pairs", 2), option("--warmup", 30), option("--seconds", 60)
    if len(args) > 1 and args[0] in ("get", "set", "launch", "ab") and not re.fullmatch(r"[0-9A-Fa-f]{16}", args[1]):
        sys.exit(f"not a title ID: {args[1]}")
    match args:
        case ["list"]:
            print(json.dumps(ask("--ez", "list", "true"), indent=2, ensure_ascii=False))
        case ["get", tid]:
            print(json.dumps(ask("--es", "title_id", tid), indent=2))
        case ["set", tid, first, *rest]:
            print(json.dumps(set_values(tid, changes([first, *rest])), indent=2))
        case ["launch", tid]:
            launch(tid)
        case ["exit"]:
            leave()
        case ["latency"] | ["latency", _]:
            print(latency(int(args[1]) if len(args) > 1 else 5))
        case ["ab", tid, first, *rest]:
            ab(tid, changes([first, *rest]), pairs, warmup, seconds)
        case _:
            sys.exit(__doc__)


if __name__ == "__main__":
    main(sys.argv[1:])
