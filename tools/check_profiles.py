#!/usr/bin/env python3
"""Validate Calamansi Native's Peanuts-style switch registry and per-game profiles.

Usage:
  python tools/check_profiles.py                  # Run full validation
  python tools/check_profiles.py --gates          # Print baseline adoption matrix
  python tools/check_profiles.py --list-switches  # Print agent-readable switch table
"""
from __future__ import annotations

import argparse
import os
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SWITCHES_TSV = ROOT / "docs" / "env_switches.tsv"
SETTINGS_TSV = ROOT / "profiles" / "games" / "settings.tsv"
GAMES_DIR = ROOT / "profiles" / "games"

VALID_CLASSES = {"player", "switch", "path", "diagnostic", "test"}
VALID_GAME_KEYS = {
    "title_id",
    "product_code",
    "name",
    "region",
    "status",
    "baseline",
    "hold",
    "res_scale",
    "anti_aliasing",
    "swap_screens",
    "texture_packs",
    "new_3ds",
    "route",
    "env",
    "overrides",
    "search_tokens",
    "notes",
}
REQUIRED_GAME_KEYS = {"title_id", "product_code", "name", "region", "status", "baseline"}
IGNORED_ENV_VARS = {"CARGO_CFG_TARGET_ARCH", "CARGO_CFG_TARGET_ENV", "CARGO_CFG_TARGET_FAMILY", "CARGO_MANIFEST_DIR", "WINDIR", "OUT_DIR", "RUST_LOG"}


def check_lf(path: Path, errors: list[str]) -> str:
    raw = path.read_bytes()
    if b"\r\n" in raw:
        errors.append(f"{path.relative_to(ROOT)}: contains CRLF line endings (must be LF)")
    return raw.decode("utf-8")


def parse_switches(errors: list[str]) -> dict[str, dict]:
    text = check_lf(SWITCHES_TSV, errors)
    lines = text.splitlines()
    if not lines or lines[0] != "name\tclass\tepoch\told_default\tmeaning":
        errors.append("docs/env_switches.tsv: invalid header (expected name\\tclass\\tepoch\\told_default\\tmeaning)")
        return {}
    switches: dict[str, dict] = {}
    prev_name = ""
    seen_epochs: set[int] = set()
    for idx, line in enumerate(lines[1:], start=2):
        if not line.strip() or line.startswith("#"):
            continue
        parts = line.split("\t")
        if len(parts) != 5:
            errors.append(f"docs/env_switches.tsv:{idx}: expected 5 tab-separated columns, got {len(parts)}")
            continue
        name, cls, epoch_s, old_default, meaning = parts
        if name in switches:
            errors.append(f"docs/env_switches.tsv:{idx}: duplicate switch {name}")
        if prev_name and name < prev_name:
            errors.append(f"docs/env_switches.tsv:{idx}: switches must be sorted alphabetically ({name} after {prev_name})")
        prev_name = name
        if cls not in VALID_CLASSES:
            errors.append(f"docs/env_switches.tsv:{idx}: invalid class {cls!r}")
        epoch = 0
        if epoch_s:
            if not epoch_s.isdigit() or int(epoch_s) <= 0:
                errors.append(f"docs/env_switches.tsv:{idx}: epoch must be positive integer, got {epoch_s!r}")
            else:
                epoch = int(epoch_s)
                if not old_default:
                    errors.append(f"docs/env_switches.tsv:{idx}: gated switch {name} (epoch {epoch}) must specify old_default")
                if cls != "switch":
                    errors.append(f"docs/env_switches.tsv:{idx}: gated switch {name} must have class=switch")
                seen_epochs.add(epoch)
        elif old_default:
            errors.append(f"docs/env_switches.tsv:{idx}: {name} specifies old_default without epoch")
        if not meaning.strip():
            errors.append(f"docs/env_switches.tsv:{idx}: {name} has empty meaning")
        switches[name] = {
            "name": name,
            "class": cls,
            "epoch": epoch,
            "old_default": old_default,
            "meaning": meaning,
        }
    return switches


def parse_game_tsv(path: Path, switches: dict[str, dict], max_epoch: int, errors: list[str]) -> dict:
    text = check_lf(path, errors)
    rel = path.relative_to(ROOT)
    data: dict = {
        "holds": [],
        "env": [],
        "overrides": [],
        "search_tokens": [],
        "baseline": 0,
        "res_scale": 2,
        "anti_aliasing": 0,
        "swap_screens": False,
        "texture_packs": True,
        "notes": "",
    }
    seen_keys: set[str] = set()
    for idx, line in enumerate(text.splitlines(), start=1):
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        parts = line.split("\t", 1)
        if len(parts) != 2:
            errors.append(f"{rel}:{idx}: expected key<TAB>value")
            continue
        key, val = parts[0].strip(), parts[1].strip()
        if key not in VALID_GAME_KEYS:
            errors.append(f"{rel}:{idx}: unknown key {key!r}")
            continue
        seen_keys.add(key)
        if key == "hold":
            sw = switches.get(val)
            if not sw or sw["epoch"] == 0:
                errors.append(f"{rel}:{idx}: hold {val!r} does not reference a gated switch in docs/env_switches.tsv")
            data["holds"].append(val)
        elif key == "env":
            if "=" not in val:
                errors.append(f"{rel}:{idx}: env row must be KEY=VALUE, got {val!r}")
            else:
                ek, ev = val.split("=", 1)
                if ek not in switches:
                    errors.append(f"{rel}:{idx}: env switch {ek!r} is not listed in docs/env_switches.tsv")
                data["env"].append((ek, ev))
        elif key == "baseline":
            if not val.isdigit():
                errors.append(f"{rel}:{idx}: baseline must be integer, got {val!r}")
            else:
                bl = int(val)
                if bl > max_epoch:
                    errors.append(f"{rel}:{idx}: baseline {bl} exceeds current max epoch {max_epoch}")
                data["baseline"] = bl
        elif key == "res_scale":
            if not val.isdigit() or not (1 <= int(val) <= 4):
                errors.append(f"{rel}:{idx}: res_scale must be 1..4, got {val!r}")
            else:
                data["res_scale"] = int(val)
        elif key == "anti_aliasing":
            if not val.isdigit() or not (0 <= int(val) <= 4):
                errors.append(f"{rel}:{idx}: anti_aliasing must be 0..4, got {val!r}")
            else:
                data["anti_aliasing"] = int(val)
        elif key in ("swap_screens", "texture_packs", "new_3ds"):
            if val not in ("0", "1"):
                errors.append(f"{rel}:{idx}: {key} must be 0 or 1, got {val!r}")
            else:
                data[key] = val == "1"
        elif key == "route":
            if val not in ("native", "emulation"):
                errors.append(f"{rel}:{idx}: route must be native or emulation, got {val!r}")
        elif key == "overrides":
            data["overrides"] = [x for x in val.split() if x]
        elif key == "search_tokens":
            data["search_tokens"] = [x for x in val.split() if x]
        else:
            data[key] = val

    for req in REQUIRED_GAME_KEYS:
        if req not in seen_keys:
            errors.append(f"{rel}: missing required key {req!r}")
    if data.get("title_id") and data["title_id"] != path.parent.name:
        errors.append(f"{rel}: title_id {data['title_id']!r} != directory name {path.parent.name!r}")
    return data


def check_settings_tsv(switches: dict[str, dict], errors: list[str]) -> None:
    if not SETTINGS_TSV.is_file():
        errors.append("profiles/games/settings.tsv: missing")
        return
    text = check_lf(SETTINGS_TSV, errors)
    for idx, line in enumerate(text.splitlines(), start=1):
        if not line.strip() or line.startswith("#"):
            continue
        parts = line.split("\t")
        if len(parts) < 7:
            errors.append(f"profiles/games/settings.tsv:{idx}: expected at least 7 tab columns, got {len(parts)}")
            continue
        var = parts[0]
        sw = switches.get(var)
        if not sw:
            errors.append(f"profiles/games/settings.tsv:{idx}: {var} missing from docs/env_switches.tsv")
        elif sw["class"] != "player":
            errors.append(f"profiles/games/settings.tsv:{idx}: {var} must have class=player in docs/env_switches.tsv")


def check_code_env_vars(switches: dict[str, dict], errors: list[str]) -> None:
    # switch(..) is raster/gles/pn.rs's, which reads the variable it is given
    pat = re.compile(r'(?:env::var(?:_os)?|\bswitch)\("([A-Z0-9_]+)"')
    for root_dir in (ROOT / "crates", ROOT / "engine", ROOT / "backend"):
        if not root_dir.is_dir():
            continue
        for rs in root_dir.rglob("*.rs"):
            if "target" in rs.parts:
                continue
            text = rs.read_text(encoding="utf-8", errors="ignore")
            for m in pat.finditer(text):
                var = m.group(1)
                if var in IGNORED_ENV_VARS:
                    continue
                if var not in switches:
                    errors.append(f"{rs.relative_to(ROOT)}: undocumented env var {var!r} (add to docs/env_switches.tsv)")


def print_gates_matrix(switches: dict[str, dict], games: list[dict], max_epoch: int) -> None:
    gates = sorted([s for s in switches.values() if s["epoch"] > 0], key=lambda s: s["epoch"])
    print(f"Calamansi Native Gate Adoption Matrix (current max epoch = {max_epoch}, {len(games)} profiles)\n")
    print(f"{'Epoch':<6} {'Switch':<26} {'OldDefault':<12} {'Adopted':<10} {'Gated(bl<e)':<13} {'Held':<6} {'Status'}")
    print("-" * 88)
    for g in gates:
        ep = g["epoch"]
        name = g["name"]
        adopted = sum(1 for gm in games if gm["baseline"] >= ep and name not in gm["holds"])
        gated = sum(1 for gm in games if gm["baseline"] < ep)
        held = sum(1 for gm in games if gm["baseline"] >= ep and name in gm["holds"])
        status = "READY TO RETIRE" if gated == 0 and held == 0 else "ACTIVE"
        print(f"{ep:<6} {name:<26} {g['old_default']:<12} {adopted:<10} {gated:<13} {held:<6} {status}")
    print("\nProfiles by baseline:")
    by_bl: dict[int, list[str]] = {}
    for gm in games:
        by_bl.setdefault(gm["baseline"], []).append(f"{gm['title_id']} ({gm['name']})")
    for bl in sorted(by_bl.keys(), reverse=True):
        print(f"  baseline {bl}: {len(by_bl[bl])} titles")
        for item in by_bl[bl][:8]:
            print(f"    - {item}")
        if len(by_bl[bl]) > 8:
            print(f"    ... and {len(by_bl[bl]) - 8} more")


def print_switch_table(switches: dict[str, dict]) -> None:
    print(f"{'Switch':<28} {'Class':<12} {'Epoch':<6} {'OldDefault':<11} Meaning")
    print("-" * 110)
    for s in switches.values():
        ep = str(s["epoch"]) if s["epoch"] else "-"
        od = s["old_default"] or "-"
        meaning = s["meaning"]
        if len(meaning) > 58:
            meaning = meaning[:55] + "..."
        print(f"{s['name']:<28} {s['class']:<12} {ep:<6} {od:<11} {meaning}")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--gates", action="store_true", help="Print per-game baseline gate adoption matrix")
    ap.add_argument("--list-switches", action="store_true", help="Print agent-readable switch table")
    args = ap.parse_args()

    errors: list[str] = []
    switches = parse_switches(errors)
    max_epoch = max((s["epoch"] for s in switches.values()), default=0)

    check_settings_tsv(switches, errors)
    check_code_env_vars(switches, errors)

    games: list[dict] = []
    if GAMES_DIR.is_dir():
        for tsv in sorted(GAMES_DIR.glob("*/game.tsv")):
            games.append(parse_game_tsv(tsv, switches, max_epoch, errors))
    else:
        errors.append("profiles/games/: directory missing")

    if args.list_switches:
        print_switch_table(switches)
    if args.gates:
        print_gates_matrix(switches, games, max_epoch)

    if errors:
        print(f"\nFAILED ({len(errors)} error(s)):", file=sys.stderr)
        for e in errors:
            print(f"  - {e}", file=sys.stderr)
        return 1

    print(f"\nOK: {len(switches)} switches (max epoch {max_epoch}), {len(games)} game profiles validated.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
