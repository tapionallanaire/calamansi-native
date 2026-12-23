"""Unit `rf-delta-device-regression`: checks and measures the Rust 3DS backend on a handheld.

    python tools/backend_device.py rules [NAME...]     which work rules each game used, against the table of azahar-rf
    python tools/backend_device.py tests BINARY [...]  unit tests built for arm64, from the shell of the device
    python tools/backend_device.py install             builds the profiling build and installs it
    python tools/backend_device.py trace               Perfetto trace of a running game, with a summary
    python tools/backend_device.py sample              CPU samples of a running game (simpleperf)
    python tools/backend_device.py summary TRACE       the summary of a trace again. Needs no device
    python tools/backend_device.py gpu start|stop|list|config   hardware counters of the GPU
    python tools/backend_device.py census heuristics|thresholds|switches   from the sources. Needs no device

Ports tools/device, tools/android-profiling and the census scripts of azahar-rf; tools/device/README.md is the manual.
What needs a device wants its serial (ANDROID_SERIAL or --serial), and a device that nobody else holds. It ends with 2
where nothing was run.
"""

import argparse
import os
import sys

from device import adb, census, profiling, rules, trace_summary


def pair(text):
    name, found, value = text.partition("=")
    if not found:
        raise argparse.ArgumentTypeError("NAME=VALUE")
    return name, value


def arguments():
    whole = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    whole.add_argument("--serial", default=os.environ.get("ANDROID_SERIAL"), help="as `adb devices` names it")
    whole.add_argument("--package", default=adb.PACKAGE)
    commands = whole.add_subparsers(dest="command", required=True)

    one = commands.add_parser("rules", help="about 80 seconds a game")
    one.add_argument("names", nargs="*", metavar="NAME", help="of the table; without any, all of it")
    one.add_argument("--list", action="store_true", help="shows the table")
    one.add_argument("--roms", default=os.environ.get("ROM_DIR"), help="folder on the device with the games (ROM_DIR)")
    one.add_argument("--log", help="the app's log on the device; Android's is taken if this run did not write it")
    one.add_argument("--seconds", type=float, default=25, help="to run once the scene is there (default 25)")
    one.add_argument("--extra", type=pair, action="append", default=[], help="NAME=VALUE for the intent of the app")
    one.add_argument("--stop-on-touch", action="store_true", help="give the device up when somebody uses it")
    one.add_argument("-o", "--out", help="for logs and screenshots")

    one = commands.add_parser("tests")
    one.add_argument("binary")
    one.add_argument("--timeout", type=int, default=300)
    one.add_argument("args", nargs=argparse.REMAINDER, help="for the program, such as the name of a test")

    one = commands.add_parser("install")
    one.add_argument("--no-build", action="store_true")
    one.add_argument("--no-install", action="store_true")

    one = commands.add_parser("trace")
    one.add_argument("-d", "--seconds", type=float, default=10)
    one.add_argument("-l", "--level", type=int, choices=(0, 1, 2), help="markers: none, per frame, also per draw and call")
    one.add_argument("-g", "--gpu", action="store_true", help="also counters and render stages of the GPU")
    one.add_argument("-o", "--out")

    one = commands.add_parser("sample")
    one.add_argument("-d", "--seconds", type=float, default=15)
    one.add_argument("-c", "--call-graph", choices=("fp", "dwarf", "none"), default="fp")
    one.add_argument("-f", "--frequency", type=int, default=4000, help="samples a second and thread")
    one.add_argument("--record", help='what to sample instead of CPU time, as "-c 1000 -e branch-misses"')
    one.add_argument("-o", "--out")

    one = commands.add_parser("summary")
    one.add_argument("trace")
    one.add_argument("--shell", help="a local trace_processor_shell")

    one = commands.add_parser("gpu")
    one.add_argument("what", choices=("start", "stop", "list", "config"))

    one = commands.add_parser("census")
    one.add_argument("what", choices=("heuristics", "thresholds", "switches"))
    one.add_argument("--missing-only", action="store_true", help="thresholds without a comment")
    one.add_argument("--releases", default="", help="commits or tags for the switches, the newest last")
    one.add_argument("--tsv", action="store_true")
    return whole.parse_args()


def run_rules(args, device):
    scenes = rules.read_table(rules.TABLE.read_text(encoding="utf-8"))
    if unknown := set(args.names) - {scene.name for scene in scenes}:
        raise adb.NotRun(f"not in the table: {', '.join(sorted(unknown))}")
    if not args.roms:
        raise adb.NotRun("no folder with games: set ROM_DIR or give --roms")
    log = args.log or f"/sdcard/Android/data/{args.package}/files/log/azahar_log.txt"
    out = adb.output_folder("rules", args.out)
    runner = rules.Runner(device(), args.roms, out, log, args.seconds, args.extra, args.stop_on_touch)
    good = runner.run([scene for scene in scenes if not args.names or scene.name in args.names])
    print(f"Logs and screenshots: {out}")
    return 0 if good else 1


def main():
    # Names of games and threads may have letters that the console's own code page lacks.
    sys.stdout.reconfigure(errors="replace", line_buffering=True)
    args = arguments()
    device = lambda: adb.Device(args.serial, args.package)
    match args.command:
        case "rules" if args.list:
            print("".join(line for line in open(rules.TABLE, encoding="utf-8") if not line.startswith("#")), end="")
        case "rules":
            return run_rules(args, device)
        case "tests":
            return rules.run_tests(device(), args.binary, args.args, args.timeout)
        case "install":
            profiling.install(None if args.no_install else device(), not args.no_build)
        case "trace":
            profiling.trace(device(), args.seconds, args.level, args.gpu, args.out)
        case "sample":
            profiling.sample(device(), args.seconds, args.call_graph, args.frequency, args.record, args.out)
        case "summary":
            return 0 if trace_summary.summarize(args.trace, args.package, args.shell) else 2
        case "gpu" if args.what == "start":
            profiling.start_gpu_producer(device())
        case "gpu" if args.what == "stop":
            profiling.stop_gpu_producer(device())
        case "gpu" if args.what == "list":
            for number, default, name in profiling.list_counters(device()):
                print(f"{number}\t{'*' if default else ' '}\t{name}")
        case "gpu":
            print(profiling.gpu_config(profiling.wanted_counters(device())))
        case "census" if args.what == "heuristics":
            return census.heuristics()
        case "census" if args.what == "thresholds":
            return census.list_thresholds(args.missing_only)
        case "census":
            return census.switches(args.releases, args.tsv)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except adb.NotRun as reason:
        print(f"not run: {reason}", file=sys.stderr)
        sys.exit(2)
