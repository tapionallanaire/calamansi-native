"""Writes the license texts of the Rust crates linked into libcalamansi_native.so, for the APK's assets/licenses.

Usage: python -I rust_licenses.py <repo> <output file>
Ported from 3comp's rust-licenses.py (MIT).

The crates are ctr-android's normal dependencies for aarch64-linux-android, as Cargo.lock resolves them, minus
proc-macro crates (they run at build time and aren't in the library) and the workspace's own crates (their
licenses are in THIRD_PARTY_LICENSES.txt). Identical license files are written once.
"""
import hashlib
import json
import pathlib
import subprocess
import sys

ROOT_CRATE = "ctr-android"
TARGET = "aarch64-linux-android"
LICENSE_PREFIXES = ("license", "licence", "copying", "notice", "copyright", "unlicense")


def metadata(repo):
    out = subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked", "--offline",
                          "--filter-platform", TARGET], cwd=repo, capture_output=True, text=True, encoding="utf-8")
    if out.returncode != 0:
        sys.exit("cargo metadata failed in %s:\n%s" % (repo, out.stderr))
    return json.loads(out.stdout)


def linked_packages(meta):
    """The packages the root crate's library links: normal dependencies, transitively, without proc macros."""
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    roots = [p["id"] for p in meta["packages"] if p["name"] == ROOT_CRATE and p["id"] in meta["workspace_members"]]
    if len(roots) != 1:
        sys.exit("expected one workspace crate named %s, found %d" % (ROOT_CRATE, len(roots)))
    seen, todo = set(), list(roots)
    while todo:
        pid = todo.pop()
        if pid in seen:
            continue
        seen.add(pid)
        for dep in nodes[pid]["deps"]:
            if any(kind["kind"] is None for kind in dep["dep_kinds"]):
                todo.append(dep["pkg"])
    members = set(meta["workspace_members"])
    linked = []
    for pid in seen:
        package = packages[pid]
        if pid in members or any("proc-macro" in t["kind"] for t in package["targets"]):
            continue
        linked.append(package)
    return sorted(linked, key=lambda p: (p["name"], p["version"]))


def license_files(package):
    folder = pathlib.Path(package["manifest_path"]).parent
    files = {f for f in folder.iterdir() if f.is_file() and f.name.lower().startswith(LICENSE_PREFIXES)}
    if package.get("license_file"):
        named = folder / package["license_file"]
        if not named.is_file():
            sys.exit("%s %s names license file %s, which is missing" % (package["name"], package["version"], named))
        files.add(named)
    return sorted(files, key=lambda f: f.name)


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    repo, output = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
    written = {}  # text hash -> "<crate> <version> <file>" where it was first written
    parts = ["Rust crates linked into lib/arm64-v8a/libcalamansi_native.so, with their license texts.\n"
             "A text that several crates share is written once; the later crates point to it.\n"]
    for package in linked_packages(metadata(repo)):
        label = "%s %s" % (package["name"], package["version"])
        files = license_files(package)
        if not package.get("license") and not files:
            sys.exit("%s has neither a license expression nor a license file" % label)
        parts.append("\n=== %s ===\nLicense: %s\nSource: %s\n" % (
            label, package.get("license") or "see the file below", package.get("repository") or "crates.io"))
        if not files:
            parts.append("(The crate ships no license file.)\n")
        for f in files:
            text = f.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").strip() + "\n"
            key = hashlib.sha256(text.encode("utf-8")).hexdigest()
            if key in written:
                parts.append("--- %s: same text as %s ---\n" % (f.name, written[key]))
            else:
                written[key] = "%s %s" % (label, f.name)
                parts.append("--- %s ---\n%s" % (f.name, text))
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text("".join(parts), encoding="utf-8", newline="\n")


if __name__ == "__main__":
    main()
