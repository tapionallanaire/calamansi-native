"""Runs the games of `rule_coverage.txt` on a device and checks what the work rules left out (`rule_coverage.sh` of
azahar-rf), and runs unit tests there (`run_tests.sh`)."""

import re
import time
from dataclasses import dataclass
from pathlib import Path

from .adb import PACKAGE, NotRun, quote

TABLE = Path(__file__).with_name("rule_coverage.txt")
# Enter and the pad are 3DS buttons whatever the user has mapped (`Controls.FIXED` of the app). Any other name is taken
# as Android's own, such as BUTTON_START.
KEYS = {"a": "ENTER", "up": "DPAD_UP", "down": "DPAD_DOWN", "left": "DPAD_LEFT", "right": "DPAD_RIGHT"}
WORK_RULES = "Work rules, a frame: "
WRONG_GUESS = "turned out to be needed"
# A native crash or one of Java, a panic of ours (as the hook in `cal3ds_common::logging` writes it), an error of Vulkan,
# and the two ways in which the game itself fails.
CRASH = re.compile(
    r"Fatal signal|FATAL EXCEPTION|<Critical> \S+:panic:\d+:|device has been lost"
    # Not in a warning: those tell of a refusal that the renderer has an answer to.
    r"|^(?!.*<Warning>).*\b(?:VK_)?ERROR_[A-Z]+_"
    r"|Emulated program broke execution|^Exception Type: ",
    re.M,
)


@dataclass(frozen=True)
class Scene:
    name: str
    word: str
    boot: float
    slot: int
    presses: tuple
    rule: str
    least: int
    what: str


def read_table(text):
    scenes = []
    for line in text.splitlines():
        if not line.strip() or line.startswith("#"):
            continue
        cells = [cell.strip() for cell in line.split("|", 7)]
        if len(cells) != 8:
            raise ValueError(f"not 8 columns: {line}")
        name, word, boot, slot, presses, rule, least, what = cells
        steps = [step.partition(":") for step in presses.split()]
        steps = tuple((key, float(wait)) for key, _, wait in steps)
        scenes.append(Scene(name, word, float(boot), int(slot), steps, rule, int(least), what))
    return scenes


@dataclass(frozen=True)
class Verdict:
    good: bool
    text: str
    line: str = ""
    wrong_guesses: int = 0


def judge(scene, log):
    """What a run's log says of the scene."""
    line = log[log.rfind(WORK_RULES) :].partition("\n")[0][len(WORK_RULES) :] if WORK_RULES in log else ""
    wrong = sum(WRONG_GUESS in text for text in log.splitlines())

    def verdict(good, text):
        return Verdict(good, text, line, wrong)

    if not line:
        return verdict(False, "NO 'Work rules' LINE IN THE LOG (another build than the profiling one, or native code ran)")
    if crash := CRASH.search(log):
        start = log.rfind("\n", 0, crash.start()) + 1
        return verdict(False, f"CRASH LINES IN THE LOG: {log[start:].partition(chr(10))[0][:200]}")
    if scene.rule == "-":
        left_out = re.search(r"of them left out (\d+),", line)
        if left_out and int(left_out[1]):
            return verdict(False, f"NEW: {left_out[1]} draws/frame left out, table says none")
        return verdict(True, "as expected")
    draws = re.match(r"(\d+) draws", line)
    got = re.search(rf"'{re.escape(scene.rule)}' (\d+) draws", line)
    # A rule that is not in the line left out nothing.
    share = int(got[1] if got else 0) * 100 // int(draws[1]) if draws and int(draws[1]) else None
    if share is None or share < scene.least:
        of = f"{got[1] if got else 'none'} of {draws[1] if draws else '?'} draws"
        percent = "?" if share is None else share
        return verdict(
            False, f"LESS THAN TABLE: '{scene.rule}' left out {of} ({percent}%, expected >={scene.least}%)"
        )
    return verdict(True, f"as expected ({share}% by '{scene.rule}', expected >={scene.least}%)")


def title_id(head):
    """From the header of a dump, which is readable in encrypted ones too, as `DumpHeader.kt` does."""
    place = {b"NCSD": 0x108, b"NCCH": 0x118}.get(head[0x100:0x104])
    return f"{int.from_bytes(head[place : place + 8], 'little'):016X}" if place and len(head) >= 0x120 else None


def focused_on_main_display(dump, activity):
    """`dumpsys window displays`: whether `activity` has the focus of display 0. Another display has a focus of its own."""
    for part in re.split(r"(?=Display: mDisplayId=)", dump):
        if re.match(r"Display: mDisplayId=0\b", part):
            return any("mCurrentFocus=" in line and activity in line for line in part.splitlines())
    return False


class Ended(Exception):
    """The game ended or lost the screen."""


class Touched(Exception):
    """Somebody else uses the device."""


class Runner:
    def __init__(self, device, roms, out, log_file, run_seconds=25, extras=(), stop_on_touch=False, clock=time):
        self.device, self.roms, self.out, self.log_file = device, roms.rstrip("/"), Path(out), log_file
        self.run_seconds, self.extras, self.stop_on_touch, self.clock = run_seconds, extras, stop_on_touch, clock
        self.pid = ""
        # When the device was last touched, as far as this run has looked.
        self.mark = None

    def run(self, scenes, say=print):
        """Plays the scenes one after the other. Whether all were as expected."""
        device = self.device
        device.require_battery()
        # The run ends the app at will, which would cost a player what is not saved.
        if "GameActivity" in device.sh(f"dumpsys activity activities | grep 'Hist .*{device.package}'"):
            raise NotRun("a game is open in the app: somebody plays, or an earlier run was broken off. Leave it first")
        names = device.sh(f"ls {quote(self.roms)}").splitlines()
        timeout = device.sh("settings get system screen_off_timeout")
        good = 0
        stopped, touched = "", False
        try:
            device.sh("input keyevent KEYCODE_WAKEUP; wm dismiss-keyguard")
            device.sh("settings put system screen_off_timeout 1800000")
            for scene in scenes:
                if self.stop_on_touch and self.mark is not None and self.mark != self.last_touch():
                    raise Touched
                rom = next((name for name in names if scene.word.lower() in name.lower()), None)
                if not rom:
                    say(f"== {scene.name}: NO ROM matching '{scene.word}' in {self.roms}")
                    continue
                title = title_id(device.read(f"head -c 288 {quote(f'{self.roms}/{rom}')}"))
                if not title:
                    say(f"== {scene.name}: NO TITLE ID in {rom}: neither a card image nor a CXI")
                    continue
                try:
                    verdict, note = self.play(scene, rom, title)
                except Ended as ended:
                    say(f"== {scene.name}: THE GAME ENDED OR LOST THE SCREEN, stopping{ended}")
                    stopped = " before stopping"
                    break
                good += verdict.good
                say(f"== {scene.name}: {verdict.text} | wrong guesses {verdict.wrong_guesses}{note}")
                if verdict.line:
                    say(f"   {verdict.line[:300]}")
            self.end_app()
        except Touched:
            say(f"== {scene.name}: device was touched, stopping (game left as is)")
            stopped, touched = " before stopping", True
        except BaseException:
            self.end_app()
            raise
        finally:
            self.reset_switches()
            if timeout.isdigit():
                device.sh(f"settings put system screen_off_timeout {timeout}")
        say(f"== {good} of {len(scenes)} as expected{stopped}")
        if touched:
            raise NotRun("somebody uses the device")
        return good == len(scenes)

    def play(self, scene, rom, title):
        """The verdict, and what else is to be known of the run."""
        device, folder, sleep = self.device, self.out / scene.name, self.clock.sleep
        folder.mkdir(parents=True, exist_ok=True)
        self.end_app()
        self.reset_switches()
        sleep(0.5)
        since, self.pid = device.sh("date +%s"), ""
        extras = {"action": "play", "title_id": title, "dump_path": f"{self.roms}/{rom}"} | dict(self.extras)
        words = " ".join(f"--es {quote(name)} {quote(value)}" for name, value in extras.items())
        # A build with an application ID of its own still has the classes of the package they were written in.
        device.sh(f"am start -n {device.package}/{PACKAGE}.MainActivity {words}")
        note = ""
        try:
            sleep(scene.boot)
            self.check_alive()
            if scene.slot:
                device.set_prop("debug.azahar.load_state", scene.slot)
                sleep(5)
            for number, (key, wait) in enumerate(scene.presses, 1):
                # So that it can be seen afterwards what each press met.
                self.screenshot(folder / f"press-{number}.png")
                focus = f"{device.package}/{PACKAGE}.GameActivity"
                if not focused_on_main_display(device.sh("dumpsys window displays"), focus):
                    raise Ended
                device.sh(f"input -d 0 keyevent KEYCODE_{KEYS.get(key, key)}")
                sleep(wait)
            self.mark, end = self.last_touch(), self.clock.monotonic() + self.run_seconds
            while self.clock.monotonic() < end:
                sleep(3)
                self.check_alive()
            self.screenshot(folder / "shot.png")
            if self.mark != self.last_touch():
                if self.stop_on_touch:
                    raise Touched
                # The scene may be another one then. The screenshot tells.
                note = " | the device was touched during the run"
        except Ended:
            self.end_app()
            crash = [line for line in self.collect_log(folder, since).splitlines() if CRASH.search(line)]
            raise Ended("".join(f"\n   {line[:200]}" for line in crash[:2])) from None
        self.end_app()
        return judge(scene, self.collect_log(folder, since)), note

    def check_alive(self):
        pid = self.device.pid()
        if not pid:
            raise Ended
        self.pid = pid

    def last_touch(self):
        return self.device.sh("dumpsys power | grep -m1 -o 'lastUserActivityTime=[0-9]*'")

    def screenshot(self, path):
        path.write_bytes(self.device.read("screencap -p"))

    def collect_log(self, folder, since):
        """The app's own log if this run wrote it, else what Android has of the process, and Android's log of crashes."""
        device = self.device
        texts = []
        written = device.sh(f"stat -c %Y {quote(self.log_file)}")
        if written.isdigit() and int(written) >= int(since):
            texts.append(device.read(f"cat {quote(self.log_file)}"))
        elif self.pid:
            texts.append(device.read(f"logcat -d -v raw --pid={self.pid}"))
        crash = device.read(f"logcat -d -b crash -T {since}.000")
        if device.package.encode() in crash:
            texts.append(crash)
        log = b"\n".join(texts).decode(errors="replace").replace("\r", "")
        (folder / "log.txt").write_text(log, encoding="utf-8", newline="\n")
        return log

    def end_app(self):
        self.device.sh(f"am force-stop {self.device.package}")

    def reset_switches(self):
        self.device.set_prop("debug.azahar.experiment", 0)
        # A slot only loads when the value changes.
        self.device.set_prop("debug.azahar.load_state", 0)


def run_tests(device, binary, args, timeout=300):
    """Runs a test program (`cargo test --no-run --target aarch64-linux-android`) from the shell of the device. Touches no
    app and no game. Returns its exit status, 2 where it did not run."""
    binary = Path(binary)
    if not binary.is_file():
        raise NotRun(f"no such file: {binary}")
    device.require_battery()
    folder = "/data/local/tmp/cal3ds-tests"
    device.sh(f"mkdir -p {folder}")
    if not device.push(binary, f"{folder}/tests"):
        raise NotRun("the test program could not be copied to the device")
    words = " ".join(map(quote, args))
    out = device.sh(
        f"chmod 755 {folder}/tests; cd {folder} && HOME={folder} TMPDIR={folder} timeout {timeout} ./tests {words}; "
        # On a line of its own, also where the program died in the middle of one.
        'printf "\\ntests exit %d\\n" $?'
    )
    print("\n".join(out.splitlines()[-25:]))
    status = re.findall(r"^tests exit (\d+)$", out, re.M)
    return int(status[-1]) if status else 2
