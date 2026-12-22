"""Checks backend/port_map.tsv, the map from the C++ backend of azahar-rf to backend/.

    python tools/check_port_map.py --source <azahar-rf checkout>   everything
    python tools/check_port_map.py --no-source                     without the list of C++ files
    python tools/check_port_map.py --done <unit> [<unit>...]       marks units done, then checks as --no-source
    python tools/check_port_map.py --left                          open todo!s per unit

Fails if a file of src/{common,core,video_core,audio_core,network,web_service,input_common} has no row, if a row
names a Rust file that is not there, or if a row or unit marked done still has a stub.
"""

import argparse
import collections
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MAP = ROOT / "backend/port_map.tsv"
FOLDERS = ("common", "core", "video_core", "audio_core", "network", "web_service", "input_common")
STUB = re.compile(r'(?:todo|unimplemented)!\((?:"([\w-]*)")?|NotImplementedError\("([\w-]+)"\)')


def read_rows():
    lines = MAP.read_text(encoding="utf-8").splitlines()
    rows = [line.split("\t") for line in lines if line and not line.startswith("#")]
    bad = [row for row in rows if len(row) != 5]
    if bad:
        sys.exit(f"port_map.tsv: not 5 columns: {bad[:3]}")
    return lines[0], rows


def code_of(path):
    """A Rust file and its folder of submodules (`source.rs` and `source/`)."""
    files = [path]
    if path.suffix == ".rs":
        files += sorted(path.with_suffix("").rglob("*.rs"))
    return files


def stubs(paths):
    counts = {p.relative_to(ROOT).as_posix(): len(STUB.findall(p.read_text(encoding="utf-8"))) for p in paths}
    return [f"{name} has {n} stubs" for name, n in counts.items() if n]


def stub_counts():
    left = collections.Counter()
    for path in [*(ROOT / "backend").rglob("*.rs"), *(ROOT / "tools").glob("*.py")]:
        if path != Path(__file__).resolve():
            for match in STUB.finditer(path.read_text(encoding="utf-8")):
                left[match[1] or match[2] or f"(no unit) {path.relative_to(ROOT).as_posix()}"] += 1
    return left


def check(rows, source):
    errors = []
    status_of = collections.defaultdict(set)
    for cpp, unit, rust, status, note in rows:
        if status not in ("todo", "done", "excluded"):
            errors.append(f"{cpp}: unknown status {status!r}")
        if status == "excluded":
            if not note or rust != "-":
                errors.append(f"{cpp}: an excluded file needs a reason and no Rust file")
            continue
        status_of[unit].add(status)
        if rust == "-":
            errors.append(f"{cpp}: no Rust file")
            continue
        paths = [ROOT / name for name in rust.split(" ")]
        missing = [name for name, path in zip(rust.split(" "), paths) if not path.is_file()]
        if missing:
            errors.append(f"{cpp}: missing {', '.join(missing)}")
        elif status == "done":
            errors += [f"{cpp} is done, but {stub}" for stub in stubs(file for path in paths for file in code_of(path))]

    left = stub_counts()
    for unit, found in status_of.items():
        if found == {"done"} and left[unit]:
            errors.append(f"unit {unit} is done, but {left[unit]} stubs name it")
    # Every stub names a unit, so that --left is complete.
    errors += [f"stub of an unknown unit: {unit} ({n})" for unit, n in left.items() if unit not in status_of]

    twice = [key for key, n in collections.Counter((row[0], row[1]) for row in rows).items() if n > 1]
    errors += [f"two rows: {cpp} {unit}" for cpp, unit in twice]
    if source:
        listed = subprocess.run(
            ["git", "-C", source, "ls-files", *(f"src/{folder}" for folder in FOLDERS)],
            capture_output=True, text=True, check=True,
        ).stdout.splitlines()
        if not listed:
            sys.exit(f"{source}: no C++ files")
        known = {row[0] for row in rows}
        errors += [f"not in the map: {name}" for name in listed if name not in known]
        print(f"{len(listed)} C++ files of {len(FOLDERS)} folders compared")
    return errors


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    what = parser.add_mutually_exclusive_group(required=True)
    what.add_argument("--source")
    what.add_argument("--no-source", action="store_true")
    what.add_argument("--done", nargs="+", metavar="UNIT")
    what.add_argument("--left", action="store_true")
    args = parser.parse_args()

    if args.left:
        for unit, count in stub_counts().most_common():
            print(f"{count:5} {unit}")
        return

    header, rows = read_rows()
    if args.done:
        unknown = set(args.done) - {row[1] for row in rows}
        if unknown:
            sys.exit(f"no such unit: {', '.join(sorted(unknown))}")
        rows = [row[:3] + ["done"] + row[4:] if row[1] in args.done and row[3] == "todo" else row for row in rows]
    errors = check(rows, args.source)
    for error in errors:
        print(error)
    if errors:
        sys.exit(f"{len(errors)} problems" + (", map not changed" if args.done else ""))
    if args.done:
        MAP.write_text("\n".join([header, *("\t".join(row) for row in rows)]) + "\n", encoding="utf-8", newline="\n")
    print(dict(collections.Counter(row[3] for row in rows)))


if __name__ == "__main__":
    main()
