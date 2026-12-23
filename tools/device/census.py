"""Lists the heuristics of the backend, their thresholds and the test switches, from the sources (`heuristic_census.py`,
`threshold_census.py` and `switch_census.py` of azahar-rf)."""

import re
import subprocess
import time

from .adb import ROOT

BACKEND = ROOT / "backend"
MAP = BACKEND / "port_map.tsv"
SWITCHES = "backend/cal3ds-common/src/logging/experiments.rs"
DIAGNOSTIC = ("No", "Skip", "Dump", "Log", "Measure", "Verify")

VIDEO, PICA, VULKAN = "cal3ds-video/src", "cal3ds-pica/src", "cal3ds-vulkan/src"
POLICY_TESTS = f"{VIDEO}/policies/tests.rs"
# Domain, types, C++ file, Rust file, file with tests that name one of the types. The C++ emulator's list has 23 of them,
# and warns of ten more that are policies as well: here they are all in the list.
HEURISTICS = [
    ("Core/Timing", "ClockGovernor", "clock_governor_policy.h", "cal3ds-kernel/src/perf.rs", "cal3ds-kernel/src/perf.rs"),
    ("Core/Timing", "AutoFrameDelay", "auto_frame_delay_policy.h", "cal3ds-kernel/src/perf.rs", "cal3ds-kernel/src/perf.rs"),
    ("Core/RunAhead", "RunAheadPolicy", "run_ahead_policy.h", "cal3ds-core/src/run_ahead_policy.rs", "cal3ds-core/src/run_ahead_policy/tests.rs"),
    ("Core/Memory", "FollowPolicy", "guard_policy.h", "cal3ds-mem/src/gpu_guard/guard_policy.rs", "cal3ds-mem/src/gpu_guard/guard_policy.rs"),
    ("Audio", "OutputPacer", "output_pacer.cpp", "cal3ds-audio/src/output/pacer.rs", "cal3ds-audio/src/output/pacer_tests.rs"),
    ("PICA", "ListRepeat", "list_repeat_policy.h", f"{PICA}/list_repeat.rs", f"{PICA}/core/repeat/tests.rs"),
    ("PICA", "WideScreen", "wide_screen_policy.h", f"{PICA}/wide_screen.rs", f"{PICA}/wide_screen/tests.rs"),
    ("PICA", "CoverCache", "cover_cache.h", f"{PICA}/draw_facts/cover.rs", f"{PICA}/draw_facts/tests.rs"),
    ("PICA", "EdgeCoverage", "viewport_cover_policy.h", f"{PICA}/draw_facts/cover.rs", f"{PICA}/draw_facts/tests.rs"),
    ("PICA", "UsedOfLight", "texture_usage_policy.h", f"{PICA}/draw_facts/usage.rs", f"{PICA}/draw_facts/tests.rs"),
    ("PICA", "SubpixelCull", "subpixel_cull_policy.h", f"{PICA}/policies.rs", f"{PICA}/policies/tests.rs"),
    ("WorkRules", "TwinPass", "twin_pass_rule.h", f"{VIDEO}/eye_rules/twin_pass.rs", f"{VIDEO}/eye_rules/tests.rs"),
    ("WorkRules", "RepeatedEye", "repeated_eye_rule.h", f"{VIDEO}/eye_rules/repeated_eye.rs", f"{VIDEO}/eye_rules/tests.rs"),
    ("WorkRules", "RepeatedRun", "repeated_run_rule.h", f"{VIDEO}/eye_rules/repeated_run.rs", f"{VIDEO}/eye_rules/tests.rs"),
    ("WorkRules", "FrameLiveness", "frame_liveness.cpp", f"{VIDEO}/frame_liveness.rs", f"{VIDEO}/frame_liveness/tests.rs"),
    ("Liveness", "Solver", "frame_graph.h", f"{VIDEO}/liveness/solver.rs", f"{VIDEO}/liveness/solver/tests.rs"),
    ("Liveness", "Trust", "trust_policy.h", f"{VIDEO}/liveness/trust.rs", f"{VIDEO}/liveness/trust.rs"),
    ("Liveness", "ColumnUseTracker/DepthUseTracker", "column_use.h", f"{VIDEO}/liveness/column_use.rs", f"{VIDEO}/liveness/column_use.rs"),
    ("Liveness", "RunAheadSkip", "run_ahead_gpu_skip_policy.h", f"{VIDEO}/liveness/run_ahead.rs", f"{VIDEO}/liveness/run_ahead.rs"),
    ("VideoCore", "BlurTargets/TexelSteppedBuffers", "blur_target_policy.h", f"{VIDEO}/policies/small_buffers.rs", POLICY_TESTS),
    ("VideoCore", "ScreenScales", "scale_policy.h", f"{VIDEO}/policies/screen_scales.rs", POLICY_TESTS),
    ("VideoCore", "DownscaledTargets", "downscaled_target_policy.h", f"{VIDEO}/policies/downscaled.rs", POLICY_TESTS),
    ("VideoCore", "LateReadback", "late_readback_policy.h", f"{VIDEO}/policies/late_readback.rs", POLICY_TESTS),
    ("VideoCore", "RenderPacing", "pacing_policy.h", f"{VIDEO}/policies/render_pacing.rs", POLICY_TESTS),
    ("VideoCore", "LowLatencyPacing", "low_latency_pacing_policy.h", f"{VIDEO}/policies/low_latency.rs", POLICY_TESTS),
    ("VideoCore", "FrontBufferPacing", "front_buffer_pacing_policy.h", f"{VIDEO}/policies/front_buffer.rs", POLICY_TESTS),
    ("VideoCore", "DynamicResolution", "resolution_policy.h", f"{VIDEO}/policies/resolution.rs", POLICY_TESTS),
    ("Vulkan", "DepthFirstPolicy", "vk_depth_first_policy.h", f"{VULKAN}/depth_first/policy.rs", f"{VULKAN}/depth_first/policy.rs"),
    ("Vulkan", "DrawSites", "vk_draw_reuse_policy.h", f"{VULKAN}/rasterizer/draw.rs", f"{VULKAN}/rasterizer/draw.rs"),
    ("Vulkan", "DepthStorePolicy", "vk_render_pass_policy.h", f"{VULKAN}/render_pass/policy.rs", f"{VULKAN}/render_pass/tests.rs"),
    ("Vulkan", "PassSuspendPolicy", "vk_render_pass_policy.h", f"{VULKAN}/render_pass/policy.rs", f"{VULKAN}/render_pass/tests.rs"),
    ("Vulkan", "InPlaceData", "vk_in_place_policy.h", f"{VULKAN}/buffers/in_place.rs", f"{VULKAN}/buffers/in_place.rs"),
    ("Vulkan", "Budget", "vk_memory_budget_policy.h", f"{VULKAN}/device/budget.rs", f"{VULKAN}/device/budget.rs"),
    ("Vulkan", "StandIn", "vk_rasterizer_stand_in.cpp", f"{VULKAN}/stand_in.rs", f"{VULKAN}/stand_in/tests.rs"),
]

# Modules with thresholds, each with the files below it.
THRESHOLDS = [
    "cal3ds-kernel/src/perf.rs",
    "cal3ds-core/src/run_ahead_policy.rs",
    "cal3ds-mem/src/gpu_guard.rs",
    "cal3ds-audio/src/output/pacer.rs",
    f"{VIDEO}/work_rules.rs",
    f"{VIDEO}/eye_rules.rs",
    f"{VIDEO}/policies.rs",
    f"{VIDEO}/liveness.rs",
    f"{VIDEO}/frame_liveness.rs",
    f"{VIDEO}/gpu.rs",
    f"{PICA}/core.rs",
    f"{PICA}/policies.rs",
    f"{PICA}/list_repeat.rs",
    f"{PICA}/list_handover.rs",
    f"{PICA}/draw_facts.rs",
    f"{PICA}/wide_screen.rs",
    f"{PICA}/program_analysis.rs",
    f"{VULKAN}/depth_first.rs",
    f"{VULKAN}/render_pass.rs",
    f"{VULKAN}/buffers.rs",
    f"{VULKAN}/rasterizer.rs",
    f"{VULKAN}/device/budget.rs",
    f"{VULKAN}/stand_in.rs",
]

CONST = re.compile(r"^\s*(?:pub(?:\(\w+\))? )?const ([A-Z][A-Z0-9_]*): ([^=]+?) = (.+?);\s*(?://.*)?$")
TESTS = re.compile(r"^#\[cfg\(test\)\]\n(?:pub(?:\(\w+\))? )?mod \w+ \{", re.M)


def is_test(path):
    return any(part.startswith("tests") or part.endswith("_tests.rs") for part in path.relative_to(BACKEND).parts)


def module_files(name):
    """A module and those below it, without tests."""
    path = BACKEND / name
    files = [path, *sorted(path.with_suffix("").rglob("*.rs"))]
    return [file for file in files if file.is_file() and not is_test(file)]


def without_tests(text):
    found = TESTS.search(text)
    return text[: found.start()] if found else text


def thresholds(text):
    """Line, name, value and the comment above of each named constant with a value on the same line."""
    lines = without_tests(text).splitlines()
    for index, line in enumerate(lines):
        if not (found := CONST.match(line)):
            continue
        comment = []
        above = index - 1
        while above >= 0 and lines[above].lstrip().startswith(("//", "#[")):
            if not lines[above].lstrip().startswith("#["):
                comment.insert(0, lines[above].strip().lstrip("/").strip())
            above -= 1
        yield index + 1, found[1], found[3].strip(), " ".join(comment)


def has_tests(path, types):
    """Whether the tests in a file name one of the types, or a function or module that is called like it."""
    if not path.is_file():
        return False
    text = path.read_text(encoding="utf-8")
    if not is_test(path):
        text = text[len(without_tests(text)) :]
    names = types + [re.sub(r"(?<!^)(?=[A-Z])", "_", name).lower() for name in types]
    return "#[test]" in text and any(re.search(rf"\b{name}\b", text) for name in names)


def unregistered():
    """What the list above lacks: policies of the C++, work rules of ours, and files of ours named as policies."""
    known = {source for _, _, source, _, _ in HEURISTICS}
    rows = (line.split("\t")[0] for line in MAP.read_text(encoding="utf-8").splitlines() if not line.startswith("#"))
    for source in rows:
        name = source.rsplit("/")[-1]
        if source.endswith(".h") and ("policy" in name or name.endswith("_rule.h")) and name not in known:
            yield source
    types = {name for _, names, *_ in HEURISTICS for name in names.split("/")}
    files = {file for *_, file, _ in HEURISTICS} | {f"{PICA}/list_repeat/policy.rs"}
    for path in sorted(BACKEND.rglob("*.rs")):
        if is_test(path):
            continue
        name = path.relative_to(BACKEND).as_posix()
        text = without_tests(path.read_text(encoding="utf-8"))
        for rule in re.findall(r"^impl WorkRule for (\w+)", text, re.M):
            # The rule of `frame_liveness` is a private wrapper.
            if rule not in types and name not in files:
                yield f"{name}: {rule}"
        named = "policy" in path.name or path.parent.name == "policies"
        if named and name not in files:
            yield name


def heuristics():
    problems = []
    print("| Domain | Heuristic | File | Commented thresholds | Tests |\n|---|---|---|---:|---|")
    tested = 0
    for domain, names, _, file, tests in HEURISTICS:
        path = BACKEND / file
        types = names.split("/")
        text = path.read_text(encoding="utf-8") if path.is_file() else ""
        # A module without a type of that name still has its functions.
        problems += [f"{file} does not name {name}" for name in types if not re.search(rf"\b{name}\b", text)]
        found = list(thresholds(text))
        share = f"{sum(bool(comment) for *_, comment in found)}/{len(found)}" if found else "-"
        good = has_tests(BACKEND / tests, types)
        tested += good
        print(f"| {domain} | `{names}` | `{file}` | {share} | {tests if good else '(none)'} |")
    problems += [f"not in the list: {name}" for name in unregistered()]
    print(f"\nTotal heuristics: {len(HEURISTICS)} ({tested} with unit tests)")
    for problem in problems:
        print(f"WARNING: {problem}")
    return 1 if problems else 0


def list_thresholds(missing_only=False):
    total = commented = 0
    for file in dict.fromkeys(file for name in THRESHOLDS for file in module_files(name)):
        for line, name, value, comment in thresholds(file.read_text(encoding="utf-8")):
            total += 1
            commented += bool(comment)
            if not (missing_only and comment):
                note = comment[:90] + ("..." if len(comment) > 90 else "")
                print(f"{file.relative_to(BACKEND).as_posix()}:{line:4d}  {name:<28s} = {value:<18s}  {note}".rstrip())
    print(f"\nTotal named thresholds: {total} ({commented} with a comment of their own, {total - commented} without)")
    return 0


def git(*args):
    return subprocess.run(["git", *args], cwd=ROOT, capture_output=True).stdout.decode("utf-8", "replace")


def parse_switches(text):
    """Name, number of the property, bits."""
    found = re.findall(r"^    (\w+) = (\d+), (0x[0-9A-Fa-f]+);", text, re.M)
    return [(name, int(word), int(bits, 16)) for name, word, bits in found]


def committed():
    """Name -> commit and time of the line that declares it in HEAD."""
    result, commit, when = {}, None, 0
    for line in git("blame", "--line-porcelain", "HEAD", "--", SWITCHES).split("\n"):
        if head := re.match(r"([0-9a-f]{40}) \d+ \d+", line):
            commit = head[1]
        elif line.startswith("committer-time "):
            when = int(line.split()[1])
        elif line.startswith("\t"):
            result.update((name, (commit, when)) for name, *_ in parse_switches(line[1:]))
    return result


def uses(names):
    """Name -> files whose code mentions it."""
    result = {name: [] for name in names}
    pattern = re.compile(r"\b(" + "|".join(map(re.escape, names)) + r")\b")
    for path in sorted(BACKEND.rglob("*.rs")):
        if path == ROOT / SWITCHES or is_test(path):
            continue
        code = re.sub(r"//.*", "", without_tests(path.read_text(encoding="utf-8")))
        for name in set(pattern.findall(code)):
            result[name].append(path)
    return result


def kind(name):
    if name.startswith("Legacy"):
        return "old path"
    return "diagnostic" if name.startswith(DIAGNOSTIC) else "other"


def switches(releases="", tsv=False):
    """For every switch: its property and bit, when its line was committed, how many of the releases have it, and where
    the code asks for it. A `Legacy...` switch keeps an old path alive beside the one that is the default. The table is
    what decides which of them can go, with their old paths. The last two tags stand in for releases not given."""
    releases = [name for name in releases.split(",") if name]
    releases = releases or git("tag", "--merged", "HEAD", "--sort=creatordate").split()[-2:]
    found = parse_switches((ROOT / SWITCHES).read_text(encoding="utf-8"))
    declared, used = committed(), uses([name for name, *_ in found])
    has = lambda commit, release: not subprocess.run(
        ["git", "merge-base", "--is-ancestor", commit, release], cwd=ROOT, capture_output=True
    ).returncode
    rows = []
    for name, word, bits in found:
        commit, when = declared.get(name, (None, 0))
        files = used[name]
        row = {
            "property": "experiment" + (str(word) if word > 1 else ""),
            "value": bits,
            "name": name,
            "kind": kind(name),
            "added": time.strftime("%Y-%m-%d", time.gmtime(when)) if commit else "uncommitted",
        }
        if releases:
            row["releases"] = sum(has(commit, release) for release in releases) if commit else 0
        row["sites"] = len(files)
        row["files"] = ", ".join(path.name for path in files[:4]) + (" ..." if len(files) > 4 else "")
        rows.append(row)
    if tsv:
        print("\t".join(rows[0]))
        for row in rows:
            print("\t".join(map(str, row.values())))
        return 0
    print("| " + " | ".join(rows[0]) + " |\n|" + "---|" * len(rows[0]))
    for row in rows:
        print("| " + " | ".join(map(str, row.values())) + " |")
    print(f"\n{len(rows)} switches in {len({row['property'] for row in rows})} properties")
    for what in ("old path", "diagnostic", "other"):
        print(f"  {what}: {sum(row['kind'] == what for row in rows)}")
    unused = [row["name"] for row in rows if not row["sites"]]
    print(f"  asked for nowhere: {len(unused)} {' '.join(unused)}")
    if releases:
        ripe = sum(row["kind"] == "old path" and row["releases"] == len(releases) for row in rows)
        print(f"  old-path switches carried by all of {', '.join(releases)}: {ripe}")
    return 0
