"""Tests of the device tools without a device: python -m unittest discover -s tools/device -t tools"""

import contextlib
import io
import re
import shutil
import subprocess
import tempfile
import unittest
import zipfile
from pathlib import Path
from types import SimpleNamespace

from . import adb, census, profiling, rules, trace_summary

HERE = Path(__file__).parent
PACKAGE = adb.PACKAGE
LINE = (
    "[  40.123456] HW.GPU <Info> work_rules.rs:cal3ds_video::work_rules:191: Work rules, a frame: 131 draws, 2.0 fills, "
    "3.0 transfers and copies, of them left out {any}, 0.0, 1.0; 'unseen work' {unseen} draws 0.0 fills 1.0 transfers "
    "(120 ns a draw); 'right eye's run repeats' 7 draws 0.0 fills 0.0 transfers"
)


def scene(name="kiu", **changes):
    found = next(s for s in rules.read_table(rules.TABLE.read_text(encoding="utf-8")) if s.name == name)
    return rules.Scene(**(vars(found) | changes))


def header(magic, place, title):
    data = bytearray(288)
    data[0x100:0x104] = magic
    data[place : place + 8] = title.to_bytes(8, "little")
    return bytes(data)


class FakeDevice:
    """Answers as Android does, and keeps what it was told."""

    package = PACKAGE

    def __init__(self, log="", **answers):
        self.log, self.said, self.pids = log, [], iter(())
        self.answers = {
            "ls ": "Kid Icarus - Uprising (USA).3ds\nLegend of Zelda, The - A Link Between Worlds (USA).3ds",
            "settings get": "120000",
            "date": "1000",
            "stat ": "1010",
            "dumpsys power": "lastUserActivityTime=5",
            "dumpsys window": f"Display: mDisplayId=0 (organized)\n  mCurrentFocus=Window{{1 u0 {PACKAGE}/{PACKAGE}.GameActivity}}\n"
            "Display: mDisplayId=4\n  mCurrentFocus=null",
        } | answers

    def require_battery(self):
        pass

    def sh(self, command):
        self.said.append(command)
        answer = next((text for start, text in self.answers.items() if command.startswith(start)), "")
        return answer() if callable(answer) else answer

    def read(self, command):
        if command.startswith("head"):
            return header(b"NCSD", 0x108, 0x0004000000030100)
        answer = {"cat ": self.log, "logcat -d -v": "from logcat", "logcat -d -b": self.answers.get("crash", "")}
        return next((text.encode() for start, text in answer.items() if command.startswith(start)), b"picture")

    def set_prop(self, name, value):
        self.said.append(f"setprop {name} {value}")

    def pid(self):
        return next(self.pids, "42")


class Clock:
    def __init__(self):
        self.now = 0.0

    def sleep(self, seconds):
        self.now += seconds

    def monotonic(self):
        return self.now


class Rules(unittest.TestCase):
    def play(self, device, scenes, **options):
        said = []
        with tempfile.TemporaryDirectory() as folder:
            runner = rules.Runner(device, "/sdcard/roms/", folder, "/log.txt", clock=Clock(), **options)
            good = runner.run(scenes, said.append)
            files = sorted(path.name for path in Path(folder).rglob("*") if path.is_file())
        return good, "\n".join(said), files

    def test_table(self):
        scenes = rules.read_table(rules.TABLE.read_text(encoding="utf-8"))
        self.assertEqual(len(scenes), 23)
        self.assertEqual(len({s.name for s in scenes}), 23)
        self.assertEqual((scene().slot, scene().least, scene().presses), (1, 40, ()))
        self.assertEqual(scene("mh3u").presses, (("a", 5.0),) * 4 + (("a", 6.0),))
        # A rule that is called otherwise in the source would never be found in the log.
        source = "".join(path.read_text(encoding="utf-8") for path in (census.BACKEND / "cal3ds-video/src").rglob("*.rs"))
        for rule in {s.rule for s in scenes} - {"-"}:
            self.assertIn(f'"{rule}"', source)
        self.assertIn(f'"{rules.WORK_RULES}', source)
        self.assertIn(rules.WRONG_GUESS, source)

    def test_verdicts(self):
        log = lambda any=61, unseen=61: LINE.format(any=any, unseen=unseen) + "\n"
        verdict = rules.judge(scene(), log(unseen=9) + log() + "Work that was left out turned out to be needed: x\n")
        self.assertEqual((verdict.good, verdict.wrong_guesses), (True, 1))
        self.assertEqual(verdict.text, "as expected (46% by 'unseen work', expected >=40%)")
        # 52 of 131 is 39.7 %: rounded down, as the table was made.
        self.assertIn("52 of 131 draws (39%", rules.judge(scene(), log(unseen=52)).text)
        self.assertTrue(rules.judge(scene("mgs", least=5), log()).good)
        self.assertIn("none of 131 draws (0%", rules.judge(scene(rule="scene drawn twice"), log()).text)
        self.assertIn("NO 'Work rules' LINE", rules.judge(scene(), "").text)
        self.assertTrue(rules.judge(scene("lmdm"), log(any=0)).good)
        self.assertEqual(rules.judge(scene("lmdm"), log()).text, "NEW: 61 draws/frame left out, table says none")

    def test_crashes(self):
        for line in (
            "[   1.000000] Debug <Critical> gpu.rs:panic:12: index out of bounds",
            "[   1.000000] Render.Vulkan <Error> device.rs:cal3ds_vulkan::device:1: submit: ERROR_DEVICE_LOST",
            "[   1.000000] Debug_Emulated <Error> x.rs:y:1: Emulated program broke execution! Reason: PANIC",
            "Exception Type: Unmapped Read",
            "E Adreno: submit failed: VK_ERROR_DEVICE_LOST",
            "F libc : Fatal signal 11 (SIGSEGV)",
        ):
            text = rules.judge(scene(), f"{line}\n{LINE.format(any=61, unseen=61)}\n").text
            self.assertEqual(text, f"CRASH LINES IN THE LOG: {line}")
        for line in ("Kernel <Critical> a.rs:b:1: low memory", "Exception Type of a comment", "MIRROR_ERRORS",
                     "Render.Vulkan <Warning> a.rs:b:1: the driver gave no block (ERROR_OUT_OF_DEVICE_MEMORY)"):
            self.assertIsNone(rules.CRASH.search(line))

    def test_title_id(self):
        self.assertEqual(rules.title_id(header(b"NCCH", 0x118, 0x000400000011C400)), "000400000011C400")
        self.assertIsNone(rules.title_id(header(b"Z3DS", 0x108, 1)))
        self.assertIsNone(rules.title_id(b""))

    def test_a_run(self):
        device = FakeDevice(LINE.format(any=61, unseen=61))
        good, said, files = self.play(device, [scene()], extras=[("route", "it's")])
        self.assertTrue(good, said)
        self.assertIn("== 1 of 1 as expected", said)
        self.assertEqual(files, ["log.txt", "shot.png"])
        start = next(command for command in device.said if command.startswith("am start"))
        self.assertEqual(
            start,
            f"am start -n {PACKAGE}/{PACKAGE}.MainActivity --es 'action' 'play' --es 'title_id' '0004000000030100' --es 'dump_path' "
            "'/sdcard/roms/Kid Icarus - Uprising (USA).3ds' --es 'route' 'it'\\''s'",
        )
        loads = [command for command in device.said if "load_state" in command]
        self.assertEqual([command[-1] for command in loads], ["0", "1", "0"])
        self.assertEqual(device.said[-1], "settings put system screen_off_timeout 120000")

    def test_presses_need_the_game(self):
        zelda = scene("zelda", least=0, rule="unseen work")
        good, _, files = self.play(device := FakeDevice(LINE.format(any=0, unseen=61)), [zelda])
        self.assertTrue(good)
        self.assertEqual(device.said.count("input -d 0 keyevent KEYCODE_ENTER"), 7)
        self.assertEqual(len(files), 9)
        launcher = f"Display: mDisplayId=0\n mCurrentFocus={PACKAGE}/{PACKAGE}.MainActivity\nDisplay: mDisplayId=4\n mCurrentFocus={PACKAGE}/{PACKAGE}.GameActivity"
        device = FakeDevice("Fatal signal 6", **{"dumpsys window": launcher})
        good, said, _ = self.play(device, [zelda, scene()])
        self.assertFalse(good)
        self.assertIn("stopping\n   Fatal signal 6\n== 0 of 2 as expected before stopping", said)
        self.assertFalse(any("keyevent KEYCODE_ENTER" in command for command in device.said))

    def test_the_process_ends(self):
        device = FakeDevice(crash=f"Fatal signal 11, {PACKAGE}", **{"stat ": "999"})
        device.pids = iter(["42", "42", ""])
        good, said, _ = self.play(device, [scene()])
        self.assertFalse(good)
        self.assertIn("Fatal signal 11", said)
        self.assertIn(f"am force-stop {PACKAGE}", device.said)

    def test_an_old_log_is_not_read(self):
        device = FakeDevice(LINE.format(any=61, unseen=61), **{"stat ": "999"})
        self.assertIn("NO 'Work rules' LINE", self.play(device, [scene()])[1])

    def test_a_touch(self):
        times = iter(range(9))
        touched = lambda: FakeDevice(LINE.format(any=61, unseen=61), **{"dumpsys power": lambda: str(next(times))})
        good, said, _ = self.play(touched(), [scene()])
        self.assertTrue(good)
        self.assertIn("the device was touched", said)
        device = touched()
        with self.assertRaises(adb.NotRun):
            self.play(device, [scene()], stop_on_touch=True)
        self.assertEqual(sum("force-stop" in command for command in device.said), 1)
        self.assertEqual(device.said[-1], "settings put system screen_off_timeout 120000")

    def test_a_touch_between_two_games(self):
        times = iter("112")
        device = FakeDevice(LINE.format(any=61, unseen=61), **{"dumpsys power": lambda: next(times)})
        with self.assertRaises(adb.NotRun):
            self.play(device, [scene(), scene()], stop_on_touch=True)
        self.assertEqual(sum(command.startswith("am start") for command in device.said), 1)

    def test_a_build_with_its_own_id(self):
        own = "org.example.trial"
        window = f"Display: mDisplayId=0\n mCurrentFocus=Window{{1 u0 {own}/{PACKAGE}.GameActivity}}"
        device = FakeDevice(LINE.format(any=0, unseen=61), **{"dumpsys window": window})
        device.package = own
        self.assertTrue(self.play(device, [scene("zelda", least=0, rule="unseen work")])[0])
        self.assertTrue(any(command.startswith(f"am start -n {own}/{PACKAGE}.MainActivity ") for command in device.said))

    def test_status_of_a_test_program(self):
        """The command is run by a real shell, with a program that dies in the middle of a line."""
        shell = shutil.which("sh")
        if not shell:
            self.skipTest("no sh")
        said = []

        def sh(command):
            said.append(command)
            if "./tests" not in command:
                return ""
            command = re.sub(r"^.*timeout 300 \./tests", "sh -c 'printf half; exit 139' x", command)
            return subprocess.run([shell, "-c", command], capture_output=True, text=True).stdout.strip()

        device = SimpleNamespace(require_battery=lambda: None, push=lambda *_: True, sh=sh)
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(rules.run_tests(device, __file__, ["it's"]), 139)
        self.assertIn("./tests 'it'\\''s'", said[-1])

    def test_somebody_plays(self):
        device = FakeDevice(**{"dumpsys activity": f"* Hist  #0: ActivityRecord{{1 u0 {PACKAGE}/.GameActivity t1}}"})
        with self.assertRaises(adb.NotRun):
            self.play(device, [scene()])
        self.assertFalse(any("force-stop" in command for command in device.said))


class Census(unittest.TestCase):
    def test_every_heuristic_is_there(self):
        self.assertEqual(list(census.unregistered()), [])
        for _, names, _, file, tests in census.HEURISTICS:
            text = (census.BACKEND / file).read_text(encoding="utf-8")
            for name in names.split("/"):
                self.assertRegex(text, rf"\b{name}\b")
            self.assertTrue(census.has_tests(census.BACKEND / tests, names.split("/")), names)
        for name in census.THRESHOLDS:
            self.assertTrue(census.module_files(name), name)

    def test_thresholds(self):
        text = (
            "/// How long\n/// it holds.\n#[allow(x)]\npub(crate) const HOLD: u32 = 4 * 60;\nconst N: [u8; 2] = [0; 2]; // none\n"
            "const fn f() {}\n    const LONG: u8 =\n 1;\n#[cfg(test)]\nmod tests {\n    const T: u8 = 1;\n}\n"
        )
        self.assertEqual(
            list(census.thresholds(text)), [(4, "HOLD", "4 * 60", "How long it holds."), (5, "N", "[0; 2]", "")]
        )

    def test_switches(self):
        found = census.parse_switches((census.ROOT / census.SWITCHES).read_text(encoding="utf-8"))
        self.assertIn(("NoDepthFirst", 4, 0x20000000), found)
        self.assertIn(("TranslationWithout", 4, 0x1F00), found)
        text = (census.ROOT / census.SWITCHES).read_text(encoding="utf-8")
        self.assertEqual(len(found), len(re.findall(r"^    [A-Z]\w+ = ", text, re.M)))
        self.assertTrue(census.uses(["NoDepthFirst"])["NoDepthFirst"])


def field(number, value):
    """A field of a protobuf message."""
    encode = lambda n: bytes([n & 0x7F | 0x80]) + encode(n >> 7) if n > 0x7F else bytes([n])
    if isinstance(value, int):
        return encode(number << 3) + encode(value)
    return encode(number << 3 | 2) + encode(len(value)) + value


class Profiling(unittest.TestCase):
    def test_counters_of_the_gpu(self):
        spec = lambda number, name, default: field(1, field(1, number) + field(2, name) + field(9, default))
        counters = field(5, spec(300, b"Clocks / Second", 1) + field(2, b"block") + spec(7, b"% Bus Busy", 0))
        other = field(2, field(1, field(1, b"linux.ftrace")) + bytes([0x19]) + bytes(8) + bytes([0x25]) + bytes(4))
        state = field(1, 5) + other + field(2, field(1, field(1, b"gpu.counters") + counters))
        self.assertEqual(profiling.read_counters(state), [(300, True, "Clocks / Second"), (7, False, "% Bus Busy")])
        self.assertEqual(profiling.read_counters(other), [])
        device = SimpleNamespace(read=lambda _: state)
        self.assertIn("counter_ids: 300\n      counter_ids: 7\n    }", profiling.gpu_config(profiling.wanted_counters(device)))

    def test_the_build(self):
        environment = profiling.build_environment({"PATH": "x"})
        self.assertEqual(environment["RUSTFLAGS"], "--cfg aes_armv8 -C force-frame-pointers=yes")
        self.assertEqual(profiling.profiling_command(["cmd", "/c"]), ["cmd", "/c"])
        self.assertIn("cal3ds-common/profiling", profiling.profiling_command(["cargo", "build"]))
        # What is changed there has to exist.
        source = (census.ROOT / "tools/build_android.py").read_text(encoding="utf-8")
        self.assertRegex(source, r'(?s)def run\(cmd, cwd, env=None\).*\["cargo", "build"')

    def test_quoting(self):
        self.assertEqual(adb.quote("it's $HOME"), "'it'\\''s $HOME'")


# Text of ftrace, which trace_processor reads as well.
TRACE = f"""# tracer: nop
#
  <idle>-0     (-----) [007] .... 0.900000: sched_switch: prev_comm=swapper prev_pid=0 prev_prio=120 prev_state=R ==> next_comm={PACKAGE} next_pid=100 next_prio=120
  {PACKAGE}-100   (  100) [007] .... 0.950000: sched_switch: prev_comm={PACKAGE} prev_pid=100 prev_prio=120 prev_state=S ==> next_comm=CalamansiNative next_pid=101 next_prio=120
  CalamansiNative-101   (  100) [007] .... 1.000000: tracing_mark_write: S|100|EmuFrame|1
  CalamansiNative-101   (  100) [007] .... 1.000000: tracing_mark_write: C|100|azahar.game_frame|10
  CalamansiNative-101   (  100) [007] .... 1.000000: tracing_mark_write: B|100|GPU::CommandList
  CalamansiNative-101   (  100) [007] .... 1.004000: tracing_mark_write: E|100
  CalamansiNative-101   (  100) [007] .... 1.010000: tracing_mark_write: F|100|EmuFrame|1
  CalamansiNative-101   (  100) [007] .... 1.010000: tracing_mark_write: C|100|azahar.draws_hw|100
  CalamansiNative-101   (  100) [007] .... 1.020000: tracing_mark_write: S|100|EmuFrame|2
  CalamansiNative-101   (  100) [007] .... 1.040000: tracing_mark_write: F|100|EmuFrame|2
  CalamansiNative-101   (  100) [007] .... 1.040000: tracing_mark_write: C|100|azahar.draws_hw|300
  <idle>-0     (-----) [007] .... 1.050000: cpu_frequency: state=2000000 cpu_id=7
  CalamansiNative-101   (  100) [007] .... 1.050000: sched_switch: prev_comm=CalamansiNative prev_pid=101 prev_prio=120 prev_state=S ==> next_comm=swapper next_pid=0 next_prio=120
  CalamansiNative-101   (  100) [007] .... 1.500000: tracing_mark_write: C|100|azahar.game_frame|25
"""


class Trace(unittest.TestCase):
    def test_summary(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "trace.zip"
            # That text has no names of processes. They come as Perfetto has them: Trace.packet(1), with timestamp(8) and
            # process_tree(2) of processes(1) with pid(1), ppid(2) and cmdline(3).
            process = field(1, 100) + field(2, 1) + field(3, PACKAGE.encode())
            names = field(1, field(8, 900_000_000) + field(2, field(1, process)))
            with zipfile.ZipFile(path, "w") as file:
                file.writestr("names.pftrace", names)
                file.writestr("events.txt", TRACE)
            said = []
            if not trace_summary.summarize(path, PACKAGE, say=said.append):
                self.skipTest(said[-1])
        text = "\n".join(said)
        for expected in (
            f"Process: {PACKAGE} (pid 100)",
            "Emulated VBlank periods: 2 ",
            "mean 15.00  p50 15.00  p90 19.00  p99 19.90  max 20.00",
            "exceeded the 16.72 ms budget: 1 (50.0%)",
            "Guest (game) frame rate: 30.0 fps",
            "100.0%      100.0 ms  running",
            "      4.0       1     4.00  CalamansiNative / GPU::CommandList",
            "    200.0      300       400  azahar.draws_hw",
            "cpu7: mean  2000 MHz",
        ):
            self.assertIn(expected, text)

    def test_names_are_those_of_the_backend(self):
        sources = "".join(
            path.read_text(encoding="utf-8") for path in census.BACKEND.rglob("*.rs") if not census.is_test(path)
        )
        self.assertIn(f'trace_async_begin("{trace_summary.FRAME_SLICE}"', sources)
        manual = (HERE / "README.md").read_text(encoding="utf-8")
        tables = manual[manual.index("### Markers") : manual.index("## CPU profiles")]
        rows = "\n".join(line.split("|")[1] for line in tables.splitlines() if line.startswith("|"))
        names = re.findall(r"`([^`]+)`", rows)
        self.assertGreater(len(names), 40)
        for name in names:
            self.assertRegex(sources, rf'"(azahar\.)?{re.escape(name)}"')
        # The switches that the manual names.
        switches = {name for name, *_ in census.parse_switches((census.ROOT / census.SWITCHES).read_text(encoding="utf-8"))}
        for name in re.findall(r"`([A-Z][A-Za-z]+)`\s\(\d", manual):
            self.assertIn(name, switches)

    def test_values(self):
        self.assertEqual(trace_summary.format_value("GPU Frequency", 680e6), "680 MHz")
        self.assertEqual(trace_summary.format_value("cpufreq", 2_000_000), "2000 MHz")
        self.assertEqual(trace_summary.format_value("gpu_temp", 45_500), "45.5 C")
        self.assertEqual(trace_summary.percentile([], 50), 0.0)


if __name__ == "__main__":
    unittest.main()
