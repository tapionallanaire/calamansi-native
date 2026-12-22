#!/usr/bin/env python3
"""Write every build's copy of the Pokemon games' native 60 fps and Start-to-skip overrides.

    python tools/pokemon_native60.py          write the generated files
    python tools/pokemon_native60.py --check  fail when one differs from what would be written

Four files under titles/ are written by hand, each at the addresses of the first build that uses it:

    Alpha Sapphire's cartridge-3/native60.c    Omega Ruby and Alpha Sapphire
    X's cartridge-0/native60.c                 X, Y and X/Y Legacy (the ORAS file at X's addresses and offsets)
    Ultra Sun's cartridge-0/native60.c         Sun, Moon, Ultra Sun and Ultra Moon
    Ultra Sun's cartridge-0/start_skip.c       the same four

The rest is those files at another build's addresses. Every address was found by comparing 32 words from it
with branch targets and pc-relative offsets masked; a comment says so where fewer matched and the bodies were
compared by hand. From 3comp (titles/LICENSE-3comp.txt): its make-variants.py and the three ports.py.
"""
import re
import sys
from pathlib import Path

TITLES = Path(__file__).resolve().parent.parent / "titles"

OMEGA_RUBY = "000400000011C400"
ALPHA_SAPPHIRE = "000400000011C500"
POKEMON_X = "0004000000055D00"
POKEMON_Y = "0004000000055E00"
X_LEGACY = "000400000E4C3100"
Y_LEGACY = "000400000E4C3200"
SUN = "0004000000164800"
MOON = "0004000000175E00"
ULTRA_SUN = "00040000001B5000"
ULTRA_MOON = "00040000001B5100"

# Omega Ruby's cartridge code is Alpha Sapphire's but for these four, 8 bytes later
OMEGA_RUBY_MOVED = {
    "0x004CFE50": "0x004CFE58",  # the 3x4 matrix copy
    "0x0049116C": "0x00491174",  # the camera aim
    "0x0048D878": "0x0048D880",  # the camera push
    "0x0054EA0C": "0x0054EA14",  # the animation evaluator
}

ORAS_UPDATE_7 = {
    "as": {
        "0x0010E354": "0x0010E34C",  # Main loop, 32/32 and same loop fields.
        "0x0012AC18": "0x0012ADA8",  # Layout update return, 32/32 and preceding BL.
        "0x0014BB44": "0x0014BB7C",  # Layout draw return, 32/32 and preceding BL.
        "0x0014BF6C": "0x0014BFA4",  # Layout draw return, 28/32, preceding BL, body compared by hand.
        "0x0014BF90": "0x0014BFC8",  # Fade draw, 19/32, body and all three jump tables compared by hand.
        "0x0014D618": "0x0014D650",  # Layout animation, 32/32 and all four callers.
        "0x002E7FC0": "0x002E81AC",  # Particle move, 32/32.
        "0x002FD980": "0x002FDB6C",  # Node animation step, 32/32.
        "0x00305628": "0x00305824",  # Group animation, 32/32.
        "0x00371D10": "0x00371F9C",  # Battle layout update return, 32/32 and preceding BL.
        "0x0037797C": "0x00377C08",  # View-from-place entry, 32/32 and view vtable +0x48.
        "0x00377984": "0x00377C10",  # View matrices entry, 32/32.
        "0x0037AF1C": "0x0037B1A8",  # View update, 32/32.
        "0x3820F4": "0x382380",      # Animation slots tail destination in comment, 32/32.
        "0x0038D29C": "0x0038D528",  # Scene view, 32/32.
        "0x38D2EC": "0x38D578",      # Scene-view continuation in comment, 32/32.
        "0x00392734": "0x003929C0",  # Scene group, 32/32.
        "0x00393250": "0x003934DC",  # View position, 32/32 and view vtable +0x34.
        "0x003932A4": "0x00393530",  # View target, 31/32, body and pool compared by hand.
        "0x00397490": "0x0039771C",  # Model world transform, 32/32.
        "0x00397AD8": "0x00397D64",  # Model slots animation, 32/32.
        "0x00398CB4": "0x00398F40",  # Bone position, 32/32.
        "0x0039FAC0": "0x0039FD4C",  # Node frame setter, 29/32, body and table slot compared by hand.
        "0x003AE5F4": "0x003AE880",  # Animation step, 32/32 and same evaluator paths.
        "0x003BEA8C": "0x003BED84",  # First bone-copy return, 32/32 tied, same six mapped BLs.
        "0x003BED34": "0x003BF02C",  # Last bone-copy return, 32/32 and end of those six BLs.
        "0x0048D878": "0x0048DA7C",  # Camera push, 32/32.
        "0x0049116C": "0x00491370",  # Camera aim, 32/32.
        "0x004CFE50": "0x004D0054",  # Matrix copy, 32/32 and all six selected bone-copy BLs.
        "0x0054EA0C": "0x0054EC14",  # Short evaluator, 32/32 tied, mapped animation-step BL at 0x3AE8E4.
        "0x005DD8AC": "0x005DDA9C",  # View vtable, three mapped literal pools and mapped slots.
        "0x5DDFC4": "0x5DE1B4",      # Node-frame vtable slot in comment, contains the mapped setter.
    },
    "or": {
        "0x0010E354": "0x0010E34C",  # Main loop, 32/32 and same loop fields.
        "0x0012AC18": "0x0012ADA8",  # Layout update return, 32/32 and preceding BL.
        "0x0014BB44": "0x0014BB7C",  # Layout draw return, 32/32 and preceding BL.
        "0x0014BF6C": "0x0014BFA4",  # Layout draw return, 28/32, preceding BL, body compared by hand.
        "0x0014BF90": "0x0014BFC8",  # Fade draw, 19/32, all 39 jump-table words verified.
        "0x0014D618": "0x0014D650",  # Layout animation, 32/32 and all four callers.
        "0x002E7FC0": "0x002E81AC",  # Particle move, 32/32.
        "0x002FD980": "0x002FDB6C",  # Node animation step, 32/32.
        "0x00305628": "0x00305824",  # Group animation, 32/32.
        "0x00371D10": "0x00371F9C",  # Battle layout update return, 32/32 and preceding BL.
        "0x0037797C": "0x00377C08",  # View-from-place entry, 32/32 and view vtable +0x48.
        "0x00377984": "0x00377C10",  # View matrices entry, 32/32.
        "0x0037AF1C": "0x0037B1A8",  # View update, 32/32.
        "0x3820F4": "0x382380",      # Animation slots tail destination in comment, 32/32.
        "0x0038D29C": "0x0038D528",  # Scene view, 32/32.
        "0x38D2EC": "0x38D578",      # Scene-view continuation in comment, 32/32.
        "0x00392734": "0x003929C0",  # Scene group, 32/32.
        "0x00393250": "0x003934DC",  # View position, 32/32 and view vtable +0x34.
        "0x003932A4": "0x00393530",  # View target, 31/32, unchanged body and relocated pool.
        "0x00397490": "0x0039771C",  # Model world transform, 32/32.
        "0x00397AD8": "0x00397D64",  # Model slots animation, 32/32.
        "0x00398CB4": "0x00398F40",  # Bone position, 32/32.
        "0x0039FAC0": "0x0039FD4C",  # Node frame setter, 29/32, relocated jump table and verified vtable slot.
        "0x003AE5F4": "0x003AE880",  # Animation step, 32/32 and same evaluator paths.
        "0x003BEA8C": "0x003BED84",  # First bone-copy return, 32/32 tied, the first of six mapped BLs.
        "0x003BED34": "0x003BF02C",  # Last bone-copy return, 32/32 and the last of those six BLs.
        "0x0048D880": "0x0048DA84",  # Camera push, 32/32.
        "0x00491174": "0x00491378",  # Camera aim, 32/32.
        "0x004CFE58": "0x004D005C",  # Matrix copy, 32/32 and all six selected bone-copy BLs.
        "0x0054EA14": "0x0054EC1C",  # Short evaluator, 32/32 tied, mapped animation-step BL at 0x3AE8E4.
        "0x005DD8AC": "0x005DDA9C",  # View vtable, three mapped literal pools and mapped slots.
        "0x5DDFC4": "0x5DE1B4",      # Node-frame vtable slot in comment, contains the mapped setter.
    },
}

XY_UPDATE_5 = {
    # Per-refresh main loop, 32/32 masked words and unchanged loop fields.
    "0x0010E358": "0x0010E4F4",
    # Layout update return, 32/32; BL immediately before it targets 0x14E1A0.
    "0x0012A198": "0x0012A3E4",
    # First fade layout return, 32/32; BL immediately before it targets 0x14E1A0.
    "0x0014C3F0": "0x0014C6CC",
    # Second fade layout return, 28/32. Body compared by hand; the window
    # extends into the next function's relocated jump table.
    "0x0014C818": "0x0014CAF4",
    # Fade draw, 19/32. Body and all 39 jump-table entries compared by hand.
    "0x0014C83C": "0x0014CB18",
    # Layout animation step, 32/32; all four mapped call sites verified.
    "0x0014DEC4": "0x0014E1A0",
    # Particle movement and stream state, 32/32.
    "0x002D2B5C": "0x002D3C14",
    # Node animation step, 32/32.
    "0x002E84C4": "0x002E957C",
    # Scene-group animation step, 32/32.
    "0x002ECD20": "0x002EDDD8",
    # Battle layout update return, 32/32; BL immediately before it targets 0x14E1A0.
    "0x00359510": "0x0035A6B4",
    # Camera table entry that sets r1 and falls through, 32/32.
    "0x0035F7FC": "0x003609A0",
    # Camera view and projection matrix builder, 32/32.
    "0x0035F804": "0x003609A8",
    # Camera view update, 32/32.
    "0x00362D9C": "0x00363F40",
    # Slot animation callee, 32/32 and confirmed by the branch at 0x3813F4.
    "0x369F08": "0x36B0AC",
    # Scene-group camera pass, 32/32.
    "0x003757AC": "0x00376950",
    # Interior continuation of the scene-group camera pass, 32/32.
    "0x3757FC": "0x3769A0",
    # Scene-group model and skeleton pass, 32/32.
    "0x0037ACD0": "0x0037BE74",
    # Camera position setter, 32/32 and view vtable +0x34.
    "0x0037B7C8": "0x0037C96C",
    # Camera target setter, 30/32 and view vtable +0x38. Body compared by hand.
    "0x0037B81C": "0x0037C9C0",
    # Model world-matrix builder, 32/32.
    "0x0037FC7C": "0x00380E20",
    # Model slot step wrapper, 32/32.
    "0x00380244": "0x003813E8",
    # Bone matrix write, 32/32.
    "0x00381364": "0x00382508",
    # Assign a node animation frame, 29/32. Body and literal pool compared by hand.
    "0x003882B8": "0x0038945C",
    # Character animation step, 32/32.
    "0x0039664C": "0x003977D8",
    # First character bone-copy return, 32/32, following a call to 0x4A0144.
    "0x003A6D4C": "0x003A7FB0",
    # Last character bone-copy return, 32/32. All four calls in range checked.
    "0x003A6F24": "0x003A8188",
    # Publish the field camera to the renderer, 32/32.
    "0x0045DBC4": "0x0045F614",
    # Field camera aim, 32/32.
    "0x00460794": "0x004621E4",
    # 3x4 matrix copy, 32/32 and the character calls in the return range target it.
    "0x0049E6C0": "0x004A0144",
    # Short-animation evaluator, tied 32/32 with 0x51428C. The BL at
    # 0x39783C selects this entry; the >=256-frame branch calls 0x51428C.
    "0x0051153C": "0x00513E8C",
    # View vtable found by its mapped entries at offsets 0x34, 0x38 and 0x48.
    "0x00597BDC": "0x0059B064",
    # Node animation vtable entry found by its mapped function pointer.
    "0x598368": "0x59B7F0",
}

# Ultra Sun -> (Ultra Moon, Sun and Moon)
GEN7_ADDRESSES = {
    0x00328130: (0x00328130, 0x0031FF54),  # the application's loop body
    0x00400FA4: (0x00400FA8, 0x003EEC94),  # GameManager draw
    0x00401710: (0x00401714, 0x003EF408),  # GameManager vsync wait
    0x00400EF4: (0x00400EF8, 0x003EEBE4),  # GameManager swap
    0x004064BC: (0x004064C0, 0x003F3B28),  # GameSys::GameProc::PreDrawFunc (bx lr), the trampoline
    0x0032BADC: (0x0032BADC, 0x003235B8),  # SceneGraphManager::TraverseModelFast()
    0x0032BA34: (0x0032BA34, 0x00323510),  # SceneGraphManager::TraverseModelFast(DagNode*)
    0x0032BC20: (0x0032BC20, 0x003236FC),  # SceneGraphManager::TraverseModelFastFromChild(DagNode*)
    0x0032C630: (0x0032C630, 0x00323EA8),  # a node's world matrix
    0x004BFB44: (0x004BFB4C, 0x004A3818),  # BaseCamera::GetViewMatrix
    0x0033F098: (0x0033F098, 0x00336910),  # SceneRenderPath::SetCamera
    0x003D40BC: (0x003D40C0, 0x003C27AC),  # a screen fade's Update (FadeManager::Update's vtable call)
    0x00318E34: (0x00318E34, 0x003115D4),  # G2DUtil::SetVtxColorElementOfPicturePane
    0x002A9170: (0x002A9170, 0x002A79A8),  # nw::lyt::Picture::SetVtxColor
    0x00359438: (0x00359438, 0x00350CD8),  # gfl2::lyt::LytWk update
    0x002F0B8C: (0x002F0B8C, 0x002E9CCC),  # app::tool::MenuCursor::Update
    0x002F0B84: (0x002F0B84, 0x002E9CC4),  # NetAppLib::UI::NetAppMenuCursor::Update
    0x0000F1D0: (0x0000F1D0, 0x0000EC3C),  # SequencePlayer.cro: a sequence demo's camera update (an offset in the module)
}

GEN7_UPDATE_2 = {
    "us": {
        "0x002A9170": "0x002A9290",  # Picture::SetVtxColor; 32/32, color store at +0xA8.
        "0x002F0B84": "0x002F0E9C",  # NetAppMenuCursor::Update; 32/32.
        "0x002F0B8C": "0x002F0EA4",  # MenuCursor::Update; 32/32, tail call to LytWk.
        "0x00318E34": "0x00319394",  # SetVtxColorElementOfPicturePane; 32/32.
        "0x00328130": "0x0032889C",  # Application's frame loop; 32/32.
        "0x0032BA34": "0x0032C1A0",  # TraverseModelFast(DagNode*); 32/32.
        "0x0032BADC": "0x0032C248",  # TraverseModelFast(); 30/32, only the two relocated pool words differ after masking.
        "0x0032BC20": "0x0032C38C",  # TraverseModelFastFromChild(); 31/32, only the visitor pool word differs.
        "0x0032C630": "0x0032CD9C",  # TransformNode world calculation; 32/32.
        "0x0033F098": "0x0033F804",  # SceneRenderPath::SetCamera; 32/32.
        "0x00359438": "0x0035A318",  # LytWk::Update; 32/32.
        "0x003D40BC": "0x003D5544",  # Fade update; 32/32.
        "0x00400EF4": "0x0040251C",  # GameManager buffer swap; 32/32.
        "0x00400FA4": "0x004025CC",  # GameManager draw; 32/32.
        "0x00401710": "0x00402D38",  # GameManager vsync wait; 32/32.
        "0x004064BC": "0x00407AE4",  # PreDrawFunc trampoline; single BX LR; 31/32 includes adjacent functions.
        "0x004BFB44": "0x004C1834",  # BaseCamera::GetViewMatrix; 32/32.
        "0x0000F1D0": "0x0000F1DC",  # SequencePlayer camera in the update CRO; 32/32.
    },
    "um": {
        "0x002A9170": "0x002A9290",  # Picture::SetVtxColor; 32/32.
        "0x002F0B84": "0x002F0E9C",  # NetAppMenuCursor::Update; 32/32.
        "0x002F0B8C": "0x002F0EA4",  # MenuCursor::Update; 32/32.
        "0x00318E34": "0x00319394",  # SetVtxColorElementOfPicturePane; 32/32.
        "0x00328130": "0x0032889C",  # Application's frame loop; 32/32.
        "0x0032BA34": "0x0032C1A0",  # TraverseModelFast(DagNode*); 32/32.
        "0x0032BADC": "0x0032C248",  # TraverseModelFast(); 30/32, compared body and both relocated literals.
        "0x0032BC20": "0x0032C38C",  # TraverseModelFastFromChild(); 31/32, compared body and relocated visitor literal.
        "0x0032C630": "0x0032CD9C",  # TransformNode world calculation; 32/32.
        "0x0033F098": "0x0033F804",  # SceneRenderPath::SetCamera; 32/32.
        "0x00359438": "0x0035A318",  # LytWk::Update; 32/32.
        "0x003D40C0": "0x003D5548",  # Fade update; 32/32.
        "0x00400EF8": "0x00402520",  # GameManager buffer swap; 32/32.
        "0x00400FA8": "0x004025D0",  # GameManager draw; 32/32.
        "0x00401714": "0x00402D3C",  # GameManager vsync wait; 32/32.
        "0x004064C0": "0x00407AE8",  # PreDrawFunc trampoline; single BX LR; 31/32 including later functions.
        "0x004BFB4C": "0x004C1834",  # BaseCamera::GetViewMatrix; 32/32.
        "0x0000F1D0": "0x0000F1DC",  # SequencePlayer camera in the update CRO; 32/32.
    },
    "sm": {
        "0x002A79A8": "0x002A7AC8",  # Picture::SetVtxColor; both titles 32/32.
        "0x002E9CC4": "0x002E9FC4",  # NetAppMenuCursor::Update; both 32/32.
        "0x002E9CCC": "0x002E9FCC",  # MenuCursor::Update; both 32/32.
        "0x003115D4": "0x00311B14",  # SetVtxColorElementOfPicturePane; both 32/32.
        "0x0031FF54": "0x0032069C",  # Application's frame loop; both 32/32.
        "0x00323510": "0x00323C58",  # TraverseModelFast(DagNode*); both 32/32.
        "0x003235B8": "0x00323D00",  # TraverseModelFast(); both 30/32, compared body and relocated literals.
        "0x003236FC": "0x00323E44",  # TraverseModelFastFromChild(); both 31/32, compared body and visitor literal.
        "0x00323EA8": "0x003245F0",  # TransformNode world calculation; both 32/32.
        "0x00336910": "0x00337058",  # SceneRenderPath::SetCamera; both 32/32.
        "0x00350CD8": "0x00351B94",  # LytWk::Update; both 32/32.
        "0x003C27AC": "0x003C3C00",  # Fade update; both 32/32.
        "0x003EEBE4": "0x003F01A0",  # GameManager buffer swap; both 32/32.
        "0x003EEC94": "0x003F0250",  # GameManager draw; both 32/32.
        "0x003EF408": "0x003F09C4",  # GameManager vsync wait; both 32/32.
        "0x003F3B28": "0x003F50E4",  # PreDrawFunc trampoline; both 31/32, the named function is one BX LR.
        "0x004A3818": "0x004A55E0",  # BaseCamera::GetViewMatrix; both 32/32.
        "0x0000EC3C": "0x0000EC44",  # SequencePlayer camera in both update CROs; 32/32.
    },
}

START_SKIP_UPDATE_2 = {
    "us": {
        "0x006A5518": "0x006A7558",  # UI manager singleton from GetUiDeviceManager's literal at 0x104A4C.
        "0x5E40": "0x5D90",  # SequencePlayer virtual update in update CRO; 32/32 and the same vtable slot.
    },
    "um": {
        "0x006A5518": "0x006A7558",  # UI manager singleton from the GetUiDeviceManager export's literal at 0x104A4C.
        "0x5E40": "0x5D90",  # SequencePlayer virtual update in update CRO; 32/32.
    },
    "sm": {
        "0x00673BE0": "0x00675C30",  # The named GetUiDeviceManager at 0x104A40 in both reads its literal at 0x104A4C.
        "0x59D8": "0x5928",  # SequencePlayer virtual update in both update CROs; 32/32.
    },
}

# Ultra Sun -> Sun and Moon
START_SKIP_SUN_MOON = {
    "0x006A5518": "0x00673BE0",  # the UI device manager
    "0x47C": "0x478",  # the player's fields
    "0x60C": "0x5E8",
    "0x624": "0x600",
    "0x5E40": "0x59D8",  # SequencePlayer virtual update
}


def moved(text, addresses, what):
    """text with every address replaced at once, so none is replaced twice."""
    pattern = re.compile(r"(?<![0-9A-Za-z_])(?:" + "|".join(map(re.escape, addresses)) + r")(?![0-9A-Fa-f])")
    missing = addresses.keys() - set(pattern.findall(text))
    if missing:
        raise SystemExit(f"{what}: the source no longer uses {', '.join(sorted(missing))}")
    return pattern.sub(lambda match: addresses[match[0]], text)


def gen7(index):
    return {f"0x{at:08X}": f"0x{to[index]:08X}" for at, to in GEN7_ADDRESSES.items()}


def path(title, build, name):
    return TITLES / title / "overrides" / build / name


def generated():
    """(path, text) of every generated file."""
    def read(title, build, name):
        source = path(title, build, name)
        return source.read_text(encoding="utf-8"), f"titles/{source.relative_to(TITLES).as_posix()}"

    def files(titles, build, name, text, source, what):
        header = f"/* {what}: written by tools/pokemon_native60.py from {source}, which is the one to edit. */\n"
        return [(path(title, build, name), header + text) for title in titles]

    out = []
    name = "native60.c"
    sapphire, source = read(ALPHA_SAPPHIRE, "cartridge-3", name)
    ruby = moved(sapphire, OMEGA_RUBY_MOVED, "Omega Ruby")
    out += files([OMEGA_RUBY], "cartridge-3", name, ruby, source, "Omega Ruby USA, remaster version 3")
    out += files([OMEGA_RUBY], "update-7", name, moved(ruby, ORAS_UPDATE_7["or"], "Omega Ruby 1.4"), source, "Omega Ruby USA 1.4")
    out += files([ALPHA_SAPPHIRE], "update-7", name, moved(sapphire, ORAS_UPDATE_7["as"], "Alpha Sapphire 1.4"), source, "Alpha Sapphire USA 1.4")

    x, source = read(POKEMON_X, "cartridge-0", name)
    out += files([POKEMON_Y], "cartridge-0", name, x, source, "Y USA, the same addresses as X")
    updated = moved(x, XY_UPDATE_5, "X and Y 1.5")
    out += files([POKEMON_X, POKEMON_Y], "update-5", name, updated, source, "X and Y USA 1.5")
    # Legacy is X and Y 1.5's code in place, 0.16 % of its words changed and none within 1 KB of an address here
    out += files([X_LEGACY, Y_LEGACY], "cartridge-5", name, updated, source, "X and Y Legacy, built on X and Y 1.5")

    skip = "start_skip.c"
    ultra, source = read(ULTRA_SUN, "cartridge-0", name)
    ultra_skip, skip_source = read(ULTRA_SUN, "cartridge-0", skip)
    for titles, build, what, text, skip_text in [
        ([ULTRA_SUN], "us", "Ultra Sun", ultra, ultra_skip),
        ([ULTRA_MOON], "um", "Ultra Moon", moved(ultra, gen7(0), "Ultra Moon"), ultra_skip),
        ([SUN, MOON], "sm", "Sun and Moon", moved(ultra, gen7(1), "Sun and Moon"), moved(ultra_skip, START_SKIP_SUN_MOON, "Sun and Moon")),
    ]:
        if build != "us":
            out += files(titles, "cartridge-0", name, text, source, f"{what} USA")
            out += files(titles, "cartridge-0", skip, skip_text, skip_source, f"{what} USA")
        what += " 1.2"
        out += files(titles, "update-2", name, moved(text, GEN7_UPDATE_2[build], what), source, what)
        out += files(titles, "update-2", skip, moved(skip_text, START_SKIP_UPDATE_2[build], what), skip_source, what)
    return out


def main():
    stale = [at for at, text in generated() if not at.is_file() or at.read_text(encoding="utf-8") != text]
    if "--check" in sys.argv[1:]:
        for at in stale:
            print(f"stale: {at.relative_to(TITLES)}", file=sys.stderr)
        return 1 if stale else 0
    for at, text in generated():
        at.parent.mkdir(parents=True, exist_ok=True)
        at.write_text(text, encoding="utf-8", newline="\n")
    print(f"wrote {len(stale)} files")
    return 0


if __name__ == "__main__":
    sys.exit(main())
