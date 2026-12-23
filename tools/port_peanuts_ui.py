#!/usr/bin/env python3
"""Writes the interface files we take from Peanuts Native, renamed for this app, from one of its commits.

    python tools/port_peanuts_ui.py <peanuts-native checkout> <commit> <out folder>

The output has android/app/src/main's layout. It is what our copies were made from, before our own edits, so to take a later
Peanuts update, write the commit we have (UPSTREAM below) and the new one to two folders and apply the difference between them:

    git diff --no-index <out-old> <out-new>
"""
import pathlib
import re
import subprocess
import sys

UPSTREAM = "1cce6793b857232a407ad42a255848a185fd175f"
SRC = "app/src/main/java/dev/peanuts"
RES = "app/src/main/res"
PKG = "org.calamansi.native3ds.ui"

JAVA = ["ui/" + n for n in """PUi Sheet Toasts Motion Slide Spring FocusGlide FocusFrame GlassSwitch Glass Themes ThemeStart ThemeParts
    Backdrop BackgroundFlow Ambient CustomTheme ThemePage ThemeRing StartView Shade Icons Strip Feel Haptics Sounds UiTones Presses
    GameArt HomeShelf HomeViews HomeBar""".split()] + ["app/Ui", "app/PadFocus", "app/PeanutBackgroundView"]
TESTS = ["SpringJvmTest", "AmbientJvmTest", "UiTonesJvmTest", "PressesJvmTest"]
VALUES = ["values/peanuts_" + n for n in ("classic_colors", "icons", "motion", "parts", "theme", "themes")] + [
    "values-night/peanuts_" + n for n in ("classic_colors", "parts", "theme")]
OPENED = ("Ui", "PadFocus", "Haptics", "Motion", "BackgroundFlow", "GameArt", "HomeShelf", "HomeViews")
# Left out: what only serves Switch features, the peanut itself, the limited Winter theme, and the launch animation of Peanuts' own Home
DROP_RES = re.compile(r"peanut(?!s_)|winter|pi_(peanuts|mii|amiibo|companion|kit|nextendo)|lift|ic_launcher|ic_wiki|/pad_|/pil_|/pis_|/pn_icon_")

WORDS = [
    (r"dev\.peanuts\.app\.R\b", "org.calamansi.native3ds.R"),
    (r"dev\.peanuts\.(?:ui|app|theme)\b", PKG),
    (r"PeanutBackgroundView", "BackdropView"),
    (r"(?:dev\.peanuts\.)?PeanutsPrefs", "UiPrefs"),
    (r"\bCLASSIC\b", "CALAMANSI"),
    (r'"classic"', '"calamansi"'),
    (r"Colors\.Classic\b", "Colors.Calamansi"),
    (r"pn_classic_", "pn_calamansi_"),
    (r"ON_BANANA", "ON_PRIMARY"),
    (r"pnIconKernel", "pnIconAccent"),
    (r"ic_peanut(_happy)?\b", "pn_icon_calamansi"),
    (r"peanuts_", "calamansi_"),
    (r"peanuts-", "calamansi-"),
    (r"Banana's", "upstream's"),
    (r"\bBanana\b", "upstream"),
    (r"Peanuts(?=[A-Z.])", "Calamansi"),   # names in code
    (r"\bPeanuts\b", "Pomelo"),            # words on screen
    (r"\bClassic\b", "Pomelo"),
]


def rename(text):
    for old, new in WORDS:
        text = re.sub(old, new, text)
    return text


def header(path, commit, xml):
    s = f"From Peanuts Native (GPL-3.0-or-later), {path} at {commit[:9]}, with changes. See THIRD_PARTY_LICENSES.txt"
    return f"<!-- {s} -->\n" if xml else f"// {s}\n"


def main(repo, commit, out):
    def git(*a):
        return subprocess.run(["git", "-C", repo, *a], check=True, capture_output=True).stdout.decode("utf-8")

    out = pathlib.Path(out)

    def write(rel, text):
        p = out / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text.replace("\r\n", "\n"), encoding="utf-8", newline="\n")

    def java(path, folder):
        t = rename(git("show", f"{commit}:{path}"))
        t = re.sub(r"^package .*;", f"package {PKG};", t, flags=re.M)
        t = re.sub(rf"^import {re.escape(PKG)}\.\w+;\n|^import UiPrefs;\n", "", t, flags=re.M)
        t = t.replace(PKG + ".", "")   # one package now
        if re.search(r"(?<![\w.])R\.\w", t) and "import org.calamansi.native3ds.R;" not in t:
            t = re.sub(r"^(package .*;\n)", r"\1\nimport org.calamansi.native3ds.R;", t, flags=re.M)
        if pathlib.PurePosixPath(path).stem in OPENED:   # package-private there, used from other packages here
            t = re.sub(r"^((?:    ){1,2})(?=static (?!\{)|final (?!.* = ))", r"\1public ", t, flags=re.M)
            # the methods and constructors of nested classes (Ui.Setting)
            t = re.sub(r"^        (?=(?:void|boolean|int|[A-Z]\w*) \w+\([^;]*\{|[A-Z]\w*\([^;]*\) \{)", "        public ", t, flags=re.M)
            t = re.sub(r"^final class", "public final class", t, flags=re.M)
            t = re.sub(r"^    enum", "    public enum", t, flags=re.M)
        name = pathlib.PurePosixPath(rename(path)).name
        write(f"{folder}/{PKG.replace('.', '/')}/{name}", header(path, commit, False) + t)

    for j in JAVA:
        java(f"{SRC}/{j}.java", "java")
    for j in TESTS:
        java(f"app/src/jvmtest/java/dev/peanuts/ui/{j}.java", "../test/java")

    names = [n for n in git("ls-tree", "-r", "--name-only", commit, RES).splitlines()]
    for n in names:
        rel = n[len(RES) + 1:]
        folder, base = rel.split("/", 1)
        keep = rel[:-4] in VALUES if folder.startswith("values") else (
            folder in ("anim", "interpolator") or folder.startswith("color") or folder == "drawable")
        if not keep or DROP_RES.search(rel):
            continue
        t = rename(git("show", f"{commit}:{n}"))
        first, rest = t.split("\n", 1) if t.startswith("<?xml") else ('<?xml version="1.0" encoding="utf-8"?>', t)
        rest = re.sub(r"<!-- Calamansi icon, written by scripts/icons\.py\..*?-->\n", "", rest)   # their script
        write("res/" + rename(rel).replace("calamansi_classic", "calamansi"), first + "\n" + header(n, commit, True) + rest)


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    main(*sys.argv[1:])
