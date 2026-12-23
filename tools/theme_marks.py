#!/usr/bin/env python3
"""Draws the app's icon (ic_calamansi*.xml) and its mark for every theme (pn_icon_<theme>.xml), all in android/app/src/main/res/drawable.

The icon is a cut pomelo with its leaves; Pomelo's mark (calamansi, the theme's key) is the same fruit on a disc. The other themes' mark is a whole fruit
with its leaf, a cut slice in front of it, in each theme's own hand. Change them here and run the script, not in the files:

    python tools/theme_marks.py
"""
import math
import pathlib

OUT = pathlib.Path(__file__).resolve().parent.parent / "android/app/src/main/res/drawable"
K = 0.29                                       # the other marks' drawing is in 512 units, the mark in 108
X = lambda x: 54 + (x - 258) * K
Y = lambda y: 54 + (y - 254) * K
FRUIT, SLICE, R = (X(217), Y(233)), (X(302), Y(301)), 91 * K


def n(v):
    return f"{v:.2f}".rstrip("0").rstrip(".")


def circle(cx, cy, r):
    return f"M{n(cx - r)},{n(cy)} a{n(r)},{n(r)} 0 1,0 {n(2 * r)},0 a{n(r)},{n(r)} 0 1,0 {n(-2 * r)},0 Z"


def fruit_line(gap):
    """The whole fruit's outline where the slice, with a gap round it, does not cover it"""
    (ax, ay), (bx, by) = FRUIT, SLICE
    dist, r2 = math.hypot(bx - ax, by - ay), R + gap
    to, half = math.atan2(by - ay, bx - ax), math.acos((R * R + dist * dist - r2 * r2) / (2 * R * dist))
    p, q = [(ax + R * math.cos(to + s * half), ay + R * math.sin(to + s * half)) for s in (1, -1)]
    return f"M{n(p[0])},{n(p[1])} A{n(R)},{n(R)} 0 1,1 {n(q[0])},{n(q[1])}"


LEAF = (f"M{n(X(231))},{n(Y(150))} C{n(X(255))},{n(Y(104))} {n(X(316))},{n(Y(105))} {n(X(337))},{n(Y(127))} "
        f"C{n(X(320))},{n(Y(166))} {n(X(269))},{n(Y(181))} {n(X(231))},{n(Y(150))} Z")
RIB = f"M{n(X(243))},{n(Y(149))} C{n(X(273))},{n(Y(143))} {n(X(297))},{n(Y(130))} {n(X(318))},{n(Y(127))}"


def wedges(count=8, outer=68 * K, gap=0.075):
    cx, cy = SLICE
    out = []
    for i in range(count):
        a, b = 2 * math.pi * i / count + gap, 2 * math.pi * (i + 1) / count - gap
        m = (a + b) / 2
        p = lambda t, r: f"{n(cx + r * math.cos(t))},{n(cy + r * math.sin(t))}"
        out.append(f"M{p(m, 3.2)} L{p(a, outer)} A{n(outer)},{n(outer)} 0 0,1 {p(b, outer)} Z")
    return out


def linear(x1, y1, x2, y2, *stops):
    return ("linear", f'android:startX="{x1}" android:startY="{y1}" android:endX="{x2}" android:endY="{y2}"', stops)


def radial(x, y, r, *stops):
    return ("radial", f'android:centerX="{n(x)}" android:centerY="{n(y)}" android:gradientRadius="{n(r)}"', stops)


def paint(attr, value):
    """(attribute, child element) for a colour or a gradient"""
    if isinstance(value, str):
        return f' android:{attr}="{value}"', ""
    kind, place, stops = value
    items = "".join(f'<item android:offset="{o}" android:color="{c}" />' for o, c in stops)
    return "", f'<aapt:attr name="android:{attr}"><gradient android:type="{kind}" {place}>{items}</gradient></aapt:attr>'


def path(d, fill="#00000000", stroke=None, width=0.0, alpha=None):
    a, inner = paint("fillColor", fill)
    if stroke:
        s, more = paint("strokeColor", stroke)
        a += s + f' android:strokeWidth="{n(width)}" android:strokeLineCap="round" android:strokeLineJoin="round"'
        inner += more
        if alpha is not None:
            a += f' android:strokeAlpha="{alpha}"'
    elif alpha is not None:
        a += f' android:fillAlpha="{alpha}"'
    return f'    <path android:pathData="{d}"{a}' + (f">{inner}</path>\n" if inner else " />\n")


def clipped(*parts):
    return f'    <group>\n    <clip-path android:pathData="{circle(54, 54, 52.2)}" />\n' + "".join(parts) + "    </group>\n"


def disc(fill, rim, width=1.6, behind=""):
    return path(circle(54, 54, 54 - width / 2), fill) + behind + path(circle(54, 54, 54 - width / 2), stroke=rim, width=width)


def lined(line, pulp, width=2.6, leaf=None, glow=None, rib=None, pulp2=None):
    """The mark as a line drawing: the fruit's and the slice's outline and the leaf in line, the pulp filled"""
    s = path(fruit_line(3.4), stroke=line, width=width)
    s += path(LEAF, fill=leaf or "#00000000", stroke=line, width=width * 0.8)
    if rib:
        s += path(RIB, stroke=rib, width=1.4)
    s += path(circle(*SLICE, R), stroke=line, width=width)
    if glow:
        s += path(circle(*SLICE, 11), stroke=glow, width=20, alpha=0.10) + path(circle(*SLICE, 12), stroke=glow, width=13, alpha=0.12)
    return s + "".join(path(w, pulp2 if pulp2 and i % 2 else pulp) for i, w in enumerate(wedges()))


def segment(i, count, inner, outer, gap, k):
    """One segment of a cut fruit of radius 1 / k round (54, 58.5), its corners left to a round stroke"""
    a, b, m = 2 * math.pi * i / count, 2 * math.pi * (i + 1) / count, 2 * math.pi * (i + 0.5) / count
    p = lambda t, r: f"{n(54 + k * r * math.cos(t))},{n(58.5 + k * r * math.sin(t))}"
    turn = math.asin(gap / outer)                 # the same gap all along a wall
    return f"M{p(m, inner)} L{p(a + turn, outer)} A{n(k * outer)},{n(k * outer)} 0 0,1 {p(b - turn, outer)} Z"


def leaf(turn, length, wide):
    """A leaf from the fruit's top (54, 32), turn degrees from straight up: its outline and its rib"""
    t = math.radians(turn)
    p = lambda along, side: f"{n(54 + along * math.sin(t) + side * math.cos(t))},{n(33 - along * math.cos(t) + side * math.sin(t))}"
    at = lambda f, w: p(length * f, wide * w)
    return (f"M{at(0, 0)} C{at(.18, .85)} {at(.62, 1.1)} {at(1, 0)} C{at(.62, -1.1)} {at(.18, -.85)} {at(0, 0)} Z", f"M{at(0.06, 0)} L{at(0.84, 0)}")


SEGMENTS = 9


def pomelo(k=27.0):
    """A cut pomelo, k its radius: two leaves, green rind, thick white pith, coral segments with their juice sacs"""
    s = ""
    for turn, length, lit, dark in ((-50, 21, "#FF6DB455", "#FF2F7D3C"), (48, 24, "#FF86C75F", "#FF3B8E43")):
        shape, rib = leaf(turn, length, length * 0.40)
        s += path(shape, linear(40, 12, 66, 36, (0, lit), (1, dark))) + path(rib, stroke="#FFC9EBA0", width=0.9, alpha=0.8)
    disc_ = lambda r, fill: path(circle(54, 58.5, k * r), fill)
    s += disc_(1, linear(36, 34, 72, 84, (0, "#FFC6E06A"), (0.55, "#FF8FC04A"), (1, "#FF4E9142"))) + disc_(0.925, "#FFE9F0B4") + disc_(0.89, radial(50, 54, 30, (0, "#FFFFFFFF"), (1, "#FFFFF6E6")))
    pulp = radial(54, 58.5, k * 0.76, (0, "#FFFFA79B"), (0.55, "#FFFF7E7A"), (1, "#FFEE4F62"))
    for i in range(SEGMENTS):
        s += path(segment(i, SEGMENTS, 0.20, 0.70, 0.075, k), pulp, stroke=pulp, width=k * 0.075)
    for i in range(SEGMENTS):
        m = 2 * math.pi * (i + 0.5) / SEGMENTS
        for side, a, b in ((-0.15, 0.50, 0.66), (0.0, 0.36, 0.52), (0.15, 0.47, 0.61)):
            t = m + side
            s += path(f"M{n(54 + k * a * math.cos(t))},{n(58.5 + k * a * math.sin(t))} L{n(54 + k * b * math.cos(t))},{n(58.5 + k * b * math.sin(t))}", stroke="#FFFFE3DC", width=k * 0.028, alpha=0.75)
    return s


def shade(k=27.0):
    """The icon in one colour: rind and segments, the pith left out"""
    s = path(circle(54, 58.5, k * 0.955), stroke="#FF000000", width=k * 0.09)
    s += "".join(path(leaf(turn, length, length * 0.40)[0], "#FF000000") for turn, length in ((-50, 21), (48, 24)))
    return s + "".join(path(segment(i, SEGMENTS, 0.20, 0.70, 0.075, k), "#FF000000", stroke="#FF000000", width=k * 0.06) for i in range(SEGMENTS))


def stars(*at):
    return "".join(path(circle(x, y, r), "#FFF0F6FF", alpha=0.75) for x, y, r in at)


def rings():
    grow = lambda s: path(circle(54, 56, s), stroke="#FF55646C", width=1.1)
    return clipped(*(grow(s) for s in (41, 47.5, 54.5, 62)))


MARKS = {
    "calamansi": ("the launcher icon's cut pomelo on a deep green disc", lambda:
        disc(radial(54, 24, 92, (0, "#FF2F6B45"), (1, "#FF10301E")), "#FFA9D46A") + scaled(1.24, 51, pomelo())),
    "black": ("a light line on black, the pulp lit lime, a fine rim", lambda:
        disc(radial(54, 26, 86, (0, "#FF1C211C"), (1, "#FF050605")), "#FF4C584C") + lined("#FFF3F7F0", "#FFA3E635", glow="#FFA3E635")),
    "aurora": ("a line from green to violet on the night sky, bands of light behind it", lambda:
        disc(linear(54, 0, 54, 108, (0, "#FF12303B"), (1, "#FF060F15")), linear(20, 0, 88, 108, (0, "#FF74E0AE"), (1, "#FFB9A4FF")), behind=clipped(
            path("M-4,40 C24,20 44,44 64,28 S94,18 112,26", stroke="#FF2BD49A", width=14, alpha=0.2),
            path("M-4,84 C30,70 52,92 74,80 S96,76 112,80", stroke="#FF8C70EE", width=10, alpha=0.2)) + stars((20, 26, .9), (88, 24, 1), (16, 74, .7), (92, 88, .6))) +
        lined(linear(30, 14, 80, 96, (0, "#FF74E0AE"), (1, "#FFB9A4FF")), linear(46, 46, 86, 88, (0, "#FF9FF0CB"), (1, "#FFC9B8FF")), glow="#FF9FD8D8")),
    "contours": ("the mark on a map, its lines round it, the pulp in trail orange", lambda:
        disc(linear(54, 0, 54, 108, (0, "#FF1D272C"), (1, "#FF12191D")), "#FF55646C", behind=rings()) + lined("#FFC9D6DA", "#FFFF9F5A", width=2.2, glow="#FFFF9F5A")),
    "horizon": ("a silhouette against the sunset, the slice lit from inside", lambda:
        disc(linear(54, 0, 54, 108, (0, "#FF2A1740"), (0.5, "#FF8A3A5C"), (0.72, "#FFF09A5A"), (1, "#FF2A1631")), "#FFFFB36B", behind=clipped(
            path(circle(54, 66, 34), radial(54, 66, 34, (0, "#CCFFD9A0"), (1, "#00FFB36B"))),
            path("M0,76 C16,70 28,74 40,72 S70,67 84,71 S102,74 108,72 L108,108 L0,108 Z", "#FF2A1631"),
            path("M0,90 C22,84 40,90 60,86 S92,84 108,88 L108,108 L0,108 Z", "#FF1A0D22")) + stars((26, 18, .9), (84, 16, 1), (92, 36, .7))) +
        path(circle(*FRUIT, R), "#FF1A0D22") + path(LEAF, "#FF1A0D22") + path(fruit_line(1.6), stroke="#FFFFB36B", width=1.6) + path(LEAF, stroke="#FFFFB36B", width=1.4) +
        path(circle(*SLICE, R), "#FF1A0D22", stroke="#FFFFB36B", width=1.8) + "".join(path(w, c) for w, c in zip(wedges(), ("#FFFFD9A0", "#FFFFC27A") * 4))),
    "paper": ("an ink drawing on white, the pulp in ink blue", lambda:
        disc("#FFFFFFFF", "#FF1E2226", 2.8) + lined("#FF1E2226", "#FF2D5BA8", width=2.6)),
    "mono": ("greys only, a white line and white pulp on a dark disc", lambda:
        disc(linear(54, 0, 54, 108, (0, "#FF2A2A2A"), (1, "#FF101010")), "#FF6A6A6A") + lined("#FFF2F2F2", "#FFF2F2F2", pulp2="#FFBDBDBD")),
    "frost": ("frosted fruit on an icy disc, the pulp in deep ice blue", lambda:
        disc(linear(20, 0, 88, 108, (0, "#FFF4FAFF"), (0.55, "#FFCFE2F2"), (1, "#FFB9CDEB")), "#FF8DB4D6", behind=path(circle(36, 28, 20), "#FFFFFFFF", alpha=0.55) + path(circle(80, 84, 16), "#FFD6D0F2", alpha=0.5)) +
        path(circle(*FRUIT, R), "#80FFFFFF") + path(circle(*SLICE, R), "#A6FFFFFF") + lined("#FF6E9CC4", "#FF2C6CAA", width=2.2, leaf="#80FFFFFF")),
    "iridescent": ("a line from lilac to cyan on a night disc whose rim runs through the sheen's colours", lambda:
        disc(radial(40, 26, 92, (0, "#FF2C2640"), (1, "#FF0F0D18")), linear(10, 0, 98, 108, (0, "#FFF0A8E8"), (0.35, "#FFB9A4FF"), (0.7, "#FF8FE3E0"), (1, "#FFC6F0A8")), 2.4) +
        lined(linear(26, 14, 86, 96, (0, "#FFF0A8E8"), (0.5, "#FFB9A4FF"), (1, "#FF8FE3E0")), linear(44, 46, 88, 90, (0, "#FFF6C8F0"), (0.5, "#FFC9BBFF"), (1, "#FFA6EDEA")))),
    "glass": ("fruit of clear glass over pools of blue and magenta light, the pulp sky blue", lambda:
        disc(linear(54, 0, 54, 108, (0, "#FF131A3A"), (1, "#FF070914")), "#FF3A4A80", behind=clipped(
            path(circle(34, 38, 30), radial(34, 38, 30, (0, "#CC2F6BFF"), (1, "#002F6BFF"))), path(circle(78, 78, 28), radial(78, 78, 28, (0, "#B3FF4FA3"), (1, "#00FF4FA3"))))) +
        path(circle(*FRUIT, R), "#26FFFFFF") + path(circle(*SLICE, R), "#33FFFFFF") +
        lined(linear(54, 10, 54, 96, (0, "#FFFFFFFF"), (1, "#80FFFFFF")), "#FF8FC8FF", width=2, leaf="#33FFFFFF")),
    "gameart": ("a dark fruit on a cream disc, the pulp in the app's lime", lambda:
        path(circle(54, 54, 54), "#FFF7F2EA") + path(circle(*FRUIT, R), "#FF191714") + path(LEAF, "#FF191714") +
        path(circle(*SLICE, R + 2.6), "#FFF7F2EA") + path(circle(*SLICE, R), "#FF191714") + "".join(path(w, "#FFA3E635") for w in wedges())),
    "custom": ("the disc in Custom's accent, the fruit in its ground, the pulp in its text colour, read from the theme", lambda:
        path(circle(54, 54, 54), "?attr/pnAccent") + path(circle(*FRUIT, R), "?attr/pnBg") + path(LEAF, "?attr/pnBg") +
        path(circle(*SLICE, R + 2.6), "?attr/pnAccent") + path(circle(*SLICE, R), "?attr/pnBg") + "".join(path(w, "?attr/pnText") for w in wedges())),
}



def scaled(by, middle, inside):
    """inside, larger, its (54, middle) put on the picture's middle"""
    return f'    <group android:pivotX="54" android:pivotY="{n(middle)}" android:scaleX="{by}" android:scaleY="{by}" android:translateY="{n(54 - middle)}">\n{inside}    </group>\n'


ICONS = {   # the drawing fills a circle of 66 of the adaptive icon's 108 units: what every launcher's shape leaves
    "ic_calamansi_launcher": ("The launcher icon: a cut pomelo", lambda: scaled(0.86, 51, pomelo())),
    "ic_calamansi_monochrome": ("The launcher icon in the system's colour", lambda: scaled(0.86, 51, shade())),
}


def write(name, what, body):
    (OUT / f"{name}.xml").write_text(
        '<?xml version="1.0" encoding="utf-8"?>\n'
        f"<!-- {what}. Written by tools/theme_marks.py -->\n"
        '<vector xmlns:android="http://schemas.android.com/apk/res/android" xmlns:aapt="http://schemas.android.com/aapt" '
        'android:width="108dp" android:height="108dp" android:viewportWidth="108" android:viewportHeight="108">\n'
        f"{body}</vector>\n", encoding="utf-8", newline="\n")
    print(name)


if __name__ == "__main__":
    for name, (what, draw) in MARKS.items():
        write(f"pn_icon_{name}", f"The app's mark in {name} (Themes.badge): {what}", draw())
    for name, (what, draw) in ICONS.items():
        write(name, what, draw())
