# /// script
# requires-python = "==3.13.*"
# dependencies = ["bpy==5.3.1", "numpy", "pillow==12.3.0"]
# [[tool.uv.index]]
# url = "https://download.blender.org/pypi/"
# ///
"""Renders the Pomelo theme's pictures: android/app/src/main/res/drawable-nodpi/pomelo_<piece>_<day|night>.webp.

Every piece is modelled here by code and rendered with Blender's Cycles (the bpy package, which uv fetches). Nothing is
drawn by hand and nothing comes from outside, so a run makes the same pictures again.

    uv run tools/pomelo_art.py                      all of it (about 4 minutes on a desktop GPU)
    uv run tools/pomelo_art.py half leaf            only some pieces' renders again (then --grade)
    uv run tools/pomelo_art.py --grade              only colours and sizes again, from the renders in target/pomelo-art

A piece is about 2 across round (0, 0), y is up; the camera looks down on it and closes in on what is there.
"""
import hashlib
import math
import pathlib
import random
import sys

import bpy
import numpy as np
from mathutils import Euler, Matrix, Vector
from PIL import Image

ROOT = pathlib.Path(__file__).resolve().parent.parent
WORK = ROOT / "target/pomelo-art"
RES = ROOT / "android/app/src/main/res/drawable-nodpi"
TAU = 2 * math.pi


# ---- Materials ----

def material(name, build, cache={}):
    """A node material made once per scene by build(nodes helper)"""
    key = (name, bpy.context.scene.name)
    if key not in cache or cache[key] not in list(bpy.data.materials):
        m = bpy.data.materials.new(name)
        m.use_nodes = True
        build(Nodes(m))
        cache[key] = m
    return cache[key]


class Nodes:
    def __init__(self, m):
        self.t = m.node_tree
        self.main = next(n for n in self.t.nodes if n.type == "BSDF_PRINCIPLED")
        self.out = next(n for n in self.t.nodes if n.type == "OUTPUT_MATERIAL")

    def add(self, kind, **values):
        """A node; its values set by socket name, a (node, socket) pair links"""
        n = self.t.nodes.new("ShaderNode" + kind)
        for k, v in values.items():
            if hasattr(n, k) and not isinstance(v, tuple | list):
                setattr(n, k, v)
            else:
                self.put(n, k, v)
        return n

    def put(self, n, socket, v):
        s = n.inputs[socket] if isinstance(socket, int) else next(i for i in n.inputs if i.name.replace(" ", "_") == socket.replace(" ", "_") and i.enabled)
        if isinstance(v, tuple) and isinstance(v[0], bpy.types.Node):
            self.t.links.new(v[0].outputs[v[1]], s)
        else:
            s.default_value = v if not isinstance(v, tuple) or len(v) != 3 or s.type != "RGBA" else (*v, 1)

    def set(self, **values):
        for k, v in values.items():
            self.put(self.main, k, v)

    def ramp(self, fac, *stops):
        n = self.add("ValToRGB", Factor=fac)
        e = n.color_ramp.elements
        while len(e) < len(stops):
            e.new(0.5)
        for el, (at, c) in zip(e, stops):
            el.position, el.color = at, (*c, 1) if len(c) == 3 else c
        return n

    def math(self, op, a, b=0.0):
        n = self.add("Math", operation=op)
        self.put(n, 0, a)
        self.put(n, 1, b)
        return n

    def mix(self, fac, a, b, blend="MIX"):
        n = self.add("MixRGB", blend_type=blend)
        for i, v in enumerate((fac, a, b)):
            self.put(n, i, v)
        return n


def rind(n):
    """Pale green into yellow, oil glands as lighter dots in small dimples, a waxy shine"""
    at = (n.add("TexCoord"), "Object")
    patches = n.add("TexNoise", Vector=at, Scale=1.6, Detail=3.0)
    height = n.add("SeparateXYZ", Vector=at)
    up = n.math("ADD", (n.math("MULTIPLY", (height, 1), 0.42), 0), (patches, 0))
    base = n.ramp((up, 0), (0.12, (0.72, 0.63, 0.12)), (0.5, (0.56, 0.62, 0.12)), (0.92, (0.26, 0.43, 0.07)))
    glands = n.add("TexVoronoi", Vector=at, Scale=44.0, Randomness=0.85)
    dots = n.ramp((glands, 0), (0.0, (1, 1, 1)), (0.34, (0, 0, 0)))
    n.set(Base_Color=(n.mix((n.math("MULTIPLY", (dots, 0), 0.42), 0), (base, 0), (0.78, 0.80, 0.34)), 0), Roughness=0.36, Subsurface_Weight=0.22,
          Subsurface_Radius=(0.10, 0.08, 0.02), Subsurface_Scale=0.6, Coat_Weight=0.35, Coat_Roughness=0.16, IOR=1.45)
    fine = n.add("TexNoise", Vector=at, Scale=9.0, Detail=5.0)
    bumps = n.math("ADD", (n.math("MULTIPLY", (dots, 0), -1.0), 0), (n.math("MULTIPLY", (fine, 0), 1.2), 0))
    n.set(Normal=(n.add("Bump", Strength=0.32, Distance=0.012, Height=(bumps, 0)), 0))


def cut(n):
    """The cut face; its colours are painted on the mesh (attribute colour), the pith soft and matt, the rest wet (attribute wet)"""
    c, wet = n.add("Attribute", attribute_name="colour"), n.add("Attribute", attribute_name="wet")
    at = (n.add("TexCoord"), "Object")
    sponge = n.add("TexNoise", Vector=at, Scale=42.0, Detail=6.0, Roughness=0.65)
    soft = n.ramp((sponge, 0), (0.3, (0.90, 0.88, 0.82)), (0.7, (1, 1, 1)))
    n.set(Base_Color=(n.mix(1.0, (c, 0), (soft, 0), "MULTIPLY"), 0), Subsurface_Weight=0.35, Subsurface_Radius=(0.08, 0.05, 0.03), Subsurface_Scale=0.5,
          Roughness=(n.ramp((wet, 2), (0, (0.62,) * 3), (1, (0.22,) * 3)), 0), Emission_Color=(c, 0), Emission_Strength=0.05)
    n.set(Normal=(n.add("Bump", Strength=0.35, Distance=0.01, Height=(sponge, 0)), 0))


def sac(n):
    """A juice sac: clear coral flesh under a wet skin, each a little different (attribute colour)"""
    c = n.add("Attribute", attribute_name="colour")
    n.set(Base_Color=(c, 0), Roughness=0.16, IOR=1.38, Transmission_Weight=0.42, Subsurface_Weight=0.55, Subsurface_Radius=(0.09, 0.028, 0.02),
          Subsurface_Scale=0.7, Coat_Weight=1.0, Coat_Roughness=0.04, Emission_Color=(c, 0), Emission_Strength=0.10)


def leaf_material(n):
    """Dark and glossy above, veins and rib paler, light showing through"""
    uv = (n.add("TexCoord"), "UV")
    veins = n.add("TexImage", Vector=uv, image=vein_picture())
    at = (n.add("TexCoord"), "Object")
    net = n.add("TexVoronoi", Vector=at, Scale=30.0, feature="DISTANCE_TO_EDGE")
    cells = n.ramp((net, 0), (0.0, (1, 1, 1)), (0.10, (0, 0, 0)))
    tone = n.add("TexNoise", Vector=at, Scale=3.0, Detail=4.0)
    flesh = n.ramp((tone, 0), (0.3, (0.020, 0.100, 0.018)), (0.7, (0.055, 0.190, 0.026)))
    green = n.mix((n.math("MULTIPLY", (cells, 0), 0.16), 0), (flesh, 0), (0.20, 0.38, 0.08))
    green = n.mix((veins, 0), (green, 0), (0.34, 0.50, 0.14))
    n.set(Base_Color=(green, 0), Roughness=0.34, Coat_Weight=0.8, Coat_Roughness=0.10, IOR=1.45)
    high = n.math("SUBTRACT", (n.math("MULTIPLY", (veins, 0), -1.0), 0), (n.math("MULTIPLY", (cells, 0), 0.12), 0))
    bump = n.add("Bump", Strength=0.55, Distance=0.02, Height=(high, 0))
    n.set(Normal=(bump, 0))
    through = n.add("BsdfTranslucent", Color=(n.mix(0.55, (green, 0), (0.42, 0.62, 0.05)), 0), Normal=(bump, 0))
    both = n.add("MixShader", Factor=0.32)
    n.put(both, 1, (n.main, 0))
    n.put(both, 2, (through, 0))
    n.t.links.new(both.outputs[0], n.out.inputs[0])


def vein_picture():
    if "veins" in bpy.data.images:
        return bpy.data.images["veins"]
    h, w = 512, 1024
    u, v = np.meshgrid((np.arange(w) + 0.5) / w, np.abs((np.arange(h) + 0.5) / h * 2 - 1))
    rib = np.exp(-(v / (0.045 * (1.15 - u))) ** 2)
    along = (u - 0.30 * v ** 1.25 * (1.1 - 0.5 * u)) * 11 + 0.5   # side veins leave the rib and bend to the tip
    off = np.abs(along - np.round(along)) / 11
    side = np.exp(-(off / (0.0052 * (1.2 - v))) ** 2) * np.clip(1.15 - v, 0, 1) * (np.round(along) > 0)
    a = np.clip(np.maximum(rib, side * 0.62), 0, 1)
    img = bpy.data.images.new("veins", w, h, float_buffer=True, is_data=True)
    img.pixels.foreach_set(np.dstack([a, a, a, np.ones_like(a)]).astype(np.float32).ravel())
    return img


def flesh(name, colour, rough=0.45, sss=0.5, coat=0.0, radius=(0.10, 0.09, 0.06)):
    def build(n):
        grain = n.add("TexNoise", Vector=(n.add("TexCoord"), "Object"), Scale=14.0, Detail=5.0)
        n.set(Base_Color=colour, Roughness=rough, Subsurface_Weight=sss, Subsurface_Radius=radius, Subsurface_Scale=0.8, Coat_Weight=coat, Coat_Roughness=0.12)
        n.set(Normal=(n.add("Bump", Strength=0.12, Distance=0.01, Height=(grain, 0)), 0))
    return material(name, build)


def petal_material(n):
    """Thick cream wax, greener at its foot, fine lines along it"""
    uv = n.add("SeparateXYZ", Vector=(n.add("TexCoord"), "UV"))
    lines = n.add("TexWave", Vector=(n.add("Mapping", Vector=(n.add("TexCoord"), "UV"), Scale=(0.7, 16.0, 1.0)), 0), bands_direction="Y", Distortion=2.4, Detail=2.0)
    n.set(Base_Color=(n.ramp((uv, 0), (0.0, (0.60, 0.66, 0.30)), (0.22, (0.90, 0.86, 0.68)), (1.0, (0.95, 0.91, 0.80))), 0), Roughness=0.42, Subsurface_Weight=0.55,
          Subsurface_Radius=(0.10, 0.09, 0.06), Subsurface_Scale=0.8, Coat_Weight=0.22, Coat_Roughness=0.25)
    n.set(Normal=(n.add("Bump", Strength=0.10, Distance=0.012, Height=(lines, 0)), 0))


def clear_shadow(n, colour):
    """What light does behind clear things, without tracing caustics: it goes through, tinted"""
    both = n.add("MixShader", Factor=(n.add("LightPath"), "Is Shadow Ray"))
    n.put(both, 1, (n.main, 0))
    n.put(both, 2, (n.add("BsdfTransparent", Color=colour), 0))
    n.t.links.new(both.outputs[0], n.out.inputs[0])


def water(n):
    n.set(Base_Color=(1.0, 1.0, 1.0), Roughness=0.0, IOR=1.33, Transmission_Weight=1.0)
    clear_shadow(n, (0.93, 0.95, 0.93))


def juice(n):
    n.set(Base_Color=(1.0, 0.33, 0.27), Roughness=0.02, IOR=1.35, Transmission_Weight=0.8, Subsurface_Weight=0.5, Subsurface_Radius=(0.4, 0.1, 0.08), Coat_Weight=1.0, Coat_Roughness=0.02)
    clear_shadow(n, (0.9, 0.4, 0.35))


# ---- Shapes ----

def mesh(name, verts, faces, mat, parent=None, uv=None, attributes=()):
    m = bpy.data.meshes.new(name)
    m.from_pydata(np.asarray(verts).tolist(), [], np.asarray(faces).tolist())
    m.shade_smooth()
    if uv is not None:
        layer = m.uv_layers.new()
        at = np.empty(len(m.loops), dtype=np.int32)
        m.loops.foreach_get("vertex_index", at)
        layer.data.foreach_set("uv", np.asarray(uv, dtype=np.float32)[at].ravel())
    for key, values in attributes:
        values = np.asarray(values, dtype=np.float32)
        if values.ndim == 1:
            m.attributes.new(key, "FLOAT", "POINT").data.foreach_set("value", values)
        else:
            m.attributes.new(key, "FLOAT_COLOR", "POINT").data.foreach_set("color", np.c_[values, np.ones(len(values))].astype(np.float32).ravel())
    m.materials.append(mat)
    o = bpy.data.objects.new(name, m)
    bpy.context.collection.objects.link(o)
    o.parent = parent
    return o


def group(parent=None, at=(0, 0, 0), turn=(0, 0, 0), size=1.0):
    """An empty that places what hangs on it. turn in degrees, about x, then y, then z"""
    o = bpy.data.objects.new("group", None)
    bpy.context.collection.objects.link(o)
    o.parent, o.location, o.rotation_euler, o.scale = parent, at, [math.radians(a) for a in turn], (size,) * 3
    return o


def sheet(nu, nv, wrap=False):
    """Faces of a grid of nu x nv points (wrap: v joins up)"""
    i, j = np.meshgrid(np.arange(nu - 1), np.arange(nv if wrap else nv - 1), indexing="ij")
    k = (j + 1) % nv
    return np.stack([i * nv + j, (i + 1) * nv + j, (i + 1) * nv + k, i * nv + k], -1).reshape(-1, 4)


def turned(name, profile, mat, parent=None, n=128, wobble=None):
    """A body turned about y: profile rows (radius, y)"""
    p = np.asarray(profile)
    a = np.arange(n) / n * TAU
    r, y = p[:, None, 0], p[:, None, 1]
    if wobble:
        r = r * (1 + wobble(a[None, :], y))
    v = np.stack([r * np.sin(a), np.broadcast_to(y, (len(p), n)), r * np.cos(a)], -1).reshape(-1, 3)
    return mesh(name, v, sheet(len(p), n, True), mat, parent)


def body(t):
    """A pomelo's outline, t from its top (0) to its bottom (1): (radius, y). Broad below, drawn in towards the stalk, dimpled at both ends"""
    a = t * math.pi
    y = math.cos(a)
    r = math.sin(a) ** 0.94 * (1 - 0.17 * max(0.0, y + 0.15) ** 1.3)
    return r, 0.98 * y * (1.06 if y > 0 else 0.93) - 0.10 * math.exp(-(r / 0.13) ** 2) * (1 if y > 0 else -0.45)


def fruit(parent, drops=0, seed=1, stalk=True, face_light=(0.3, 0.5, 0.8)):
    """A whole pomelo of radius 1 about its middle, its stalk up"""
    rnd = random.Random(seed)
    ph = rnd.random() * 6
    turned("fruit", [body(i / 120) for i in range(121)], material("rind", rind), parent, 192, lambda a, y: 0.012 * np.sin(3 * a + ph) + 0.010 * np.sin(5 * a + ph * 2) * (0.5 + y / 2))
    calyx(group(parent, (0, 0.945, 0)), 0.17, stalk)
    dew(parent, drops, rnd, lambda: surface_point(rnd, face_light), (0.018, 0.055))


def surface_point(rnd, toward):
    """A random point of a fruit's skin on the side of toward, with its normal"""
    d = Vector(toward).normalized()
    while True:
        t, a = rnd.uniform(0.12, 0.88), rnd.uniform(0, TAU)
        (r, y), (r2, y2) = body(t), body(t + 0.004)
        nrm = Vector((-(y2 - y) * math.sin(a), r2 - r, -(y2 - y) * math.cos(a))).normalized()
        if nrm.dot(d) > 0.25:
            return Vector((r * math.sin(a), y, r * math.cos(a))), nrm


def dew(parent, count, rnd, where, sizes):
    """Water beads lying on a surface: where() gives a point and its normal"""
    for _ in range(count):
        p, nrm = where()
        s = sizes[0] + (sizes[1] - sizes[0]) * rnd.random() ** 2.6
        o = turned("dew", [(math.sin(i / 14 * math.pi), math.cos(i / 14 * math.pi) * (0.62 if i < 7 else 0.2)) for i in range(15)], material("water", water), parent, 28)
        o.location, o.scale = p, (s, s, s * rnd.uniform(0.9, 1.15))
        o.rotation_euler = nrm.to_track_quat("Y", "Z").to_euler()


def calyx(parent, size, stalk=True):
    """The green star a fruit hangs from, with a short stalk"""
    n, rows = 80, 10
    v = []
    for i in range(rows):
        f = i / (rows - 1)
        for j in range(n):
            a = j / n * TAU
            r = size * f * (0.66 + 0.34 * abs(math.cos(a * 2.5)) ** 1.6)
            v.append((r * math.sin(a), size * (0.30 - 0.30 * f ** 1.5 + 0.10 * f * f), r * math.cos(a)))
    mesh("calyx", v, sheet(rows, n, True), flesh("calyx", (0.17, 0.27, 0.06), 0.5, 0.2), parent)
    if stalk:
        twig([(0, size * 0.2, 0), (0.01, size * 1.0, 0.01), (0.05, size * 1.7, 0.02)], size * 0.20, parent)


def twig(points, radius, parent=None, thin=1.0):
    """A woody stem through points; thin: its end's share of the radius"""
    c = bpy.data.curves.new("twig", "CURVE")
    c.dimensions, c.bevel_depth, c.bevel_resolution, c.resolution_u, c.use_fill_caps = "3D", radius, 6, 24, True
    s = c.splines.new("BEZIER")
    s.bezier_points.add(len(points) - 1)
    for i, (b, p) in enumerate(zip(s.bezier_points, points)):
        b.co, b.handle_left_type, b.handle_right_type = p, "AUTO", "AUTO"
        b.radius = 1 + (thin - 1) * i / (len(points) - 1)

    def bark(n):
        at = (n.add("TexCoord"), "Object")
        g = n.add("TexNoise", Vector=at, Scale=18.0, Detail=6.0)
        n.set(Base_Color=(n.ramp((g, 0), (0.3, (0.11, 0.17, 0.045)), (0.7, (0.27, 0.30, 0.11))), 0), Roughness=0.55, Coat_Weight=0.1)
        n.set(Normal=(n.add("Bump", Strength=0.4, Distance=0.01, Height=(g, 0)), 0))
    c.materials.append(material("bark", bark))
    o = bpy.data.objects.new("twig", c)
    bpy.context.collection.objects.link(o)
    o.parent = parent


def leaf(parent, at=(0, 0, 0), turn=(0, 0, 0), size=1.0, seed=0, droop=0.18, fold=0.30, drops=0):
    """A broad pomelo leaf from its foot at (0, 0) along +x, 1 long, with the wings on its stalk that only pomelos have so wide"""
    rnd = random.Random(seed)
    g = group(parent, at, turn, size)
    ph, sway = rnd.random() * 6, rnd.uniform(-0.06, 0.06)

    def place(x, side, half):
        """x along the leaf, side -1..1 across it"""
        lift = fold * abs(side) ** 1.35 * half - droop * x * x + 0.020 * math.sin(x * 16 + ph + side) * side * side + 0.02 * math.sin(x * 5 + ph)
        return x, side * half + sway * x * x, lift

    def blade(x0, x1, width, shape, nu=160, nv=61):
        v, uv = [], []
        for i in range(nu):
            f = i / (nu - 1)
            half = width * shape(f) * (1 + 0.018 * math.sin(f * 17 + ph))
            for j in range(nv):
                s = j / (nv - 1) * 2 - 1
                v.append(place(x0 + (x1 - x0) * f, s, half))
                uv.append((f, s / 2 + 0.5))
        mesh("leaf", v, sheet(nu, nv), material("leaf", leaf_material), g, uv)
    start = 0.27
    blade(start, 1.0, 0.225, lambda f: (math.sin(math.pi * f ** 0.82) ** 0.72) * (1 - 0.16 * f) if 0 < f < 1 else 0)
    blade(0.07, start + 0.015, 0.066, lambda f: f ** 0.9 * min(1.0, (1 - f) / 0.22) ** 0.5 * 1.12 if 0 < f < 1 else 0, 60, 31)
    twig([(-0.01, 0, 0.0), place(start * 0.5, 0, 0), place(start, 0, 0), place(0.6, 0, 0), place(0.93, 0, 0)], 0.0085, g, 0.2)

    def where():
        x, s = rnd.uniform(start + 0.12, 0.85), rnd.uniform(-0.75, 0.75)
        half = 0.225 * math.sin(math.pi * ((x - start) / (1 - start)) ** 0.82) ** 0.72
        p, q, r = (Vector(place(a, b, half)) for a, b in ((x, s), (x + 0.01, s), (x, s + 0.02)))
        return p, (q - p).cross(r - p).normalized()
    dew(g, drops, rnd, where, (0.007, 0.022))


def petal(parent, turn=(0, 0, 0), at=(0, 0, 0), size=1.0, curl=1.0, seed=0, width=0.27):
    """A thick petal from its foot along +x, 1 long, its tip rolled back"""
    rnd = random.Random(seed)
    nu, nv, thick = 110, 41, 0.030
    ph, lean = rnd.random() * 6, rnd.uniform(-0.05, 0.05)
    v, uv = [], []
    for face in (1, -1):
        x = z = 0.0
        ahead = 0.75
        for i in range(nu):
            f = i / (nu - 1)
            half = width * (0.36 + 0.64 * math.sin(min(1.0, f / 0.62) * math.pi / 2) ** 1.6) * max(0.0, 1 - max(0.0, (f - 0.52) / 0.48) ** 2.3) ** 0.5 * min(1.0, (f + 0.004) / 0.05) ** 0.5
            for j in range(nv):
                s = j / (nv - 1) * 2 - 1
                edge = max(0.0, 1 - s ** 6) ** 0.5 * min(1, (1 - f) * 9) ** 0.5
                cup = 0.55 * half * s * s * (1 - 0.9 * f) - 0.02 * math.exp(-(s / 0.16) ** 2) * (1 - f)
                v.append((x, s * half + lean * f * f, z + cup + 0.012 * math.sin(7 * f + 3 * s + ph) + face * thick * 0.5 * edge))
                uv.append((f, s / 2 + 0.5))
            ahead -= curl * (0.5 + 2.2 * f) / nu
            x += math.cos(ahead) / nu
            z += math.sin(ahead) / nu
    f1 = sheet(nu, nv)
    mesh("petal", v, np.r_[f1, f1[:, ::-1] + nu * nv], material("petal", petal_material), group(parent, at, turn, size), uv)


def blossom(parent, seed=0, curl=1.35):
    """A blossom from above (+z), 1 in radius: five petals, a crown of stamens, the green style in it"""
    rnd = random.Random(seed)
    for i in range(5):
        a = i * 72 + rnd.uniform(-5, 5)
        petal(group(parent, (0, 0, 0.012 * (i % 2)), (0, 0, a)), (rnd.uniform(-7, 7), 0, 0), (0.05, 0, 0), 0.98, curl * rnd.uniform(0.85, 1.12), seed * 9 + i, 0.29)
    white, gold = flesh("filament", (0.88, 0.88, 0.70), 0.4, 0.4), flesh("anther", (0.88, 0.47, 0.045), 0.6, 0.2)
    n = 26
    for i in range(n):
        a, h, out = i / n * TAU + rnd.uniform(-0.06, 0.06), rnd.uniform(0.34, 0.44), rnd.uniform(0.17, 0.25)
        foot, tip = Vector((0.10 * math.cos(a), 0.10 * math.sin(a), 0.03)), Vector((out * math.cos(a), out * math.sin(a), h))
        rod(parent, foot, tip, 0.019, 0.008, white)
        o = turned("anther", [(math.sin(k / 10 * math.pi) * 0.022, math.cos(k / 10 * math.pi) * 0.052) for k in range(11)], gold, parent, 14)
        o.location, o.rotation_euler = tip, (rnd.uniform(0.6, 1.5), rnd.uniform(-0.5, 0.5), a + rnd.uniform(-0.8, 0.8))
    rod(parent, Vector((0, 0, 0)), Vector((0, 0, 0.40)), 0.05, 0.034, flesh("style", (0.52, 0.64, 0.20), 0.4, 0.4))
    top = turned("stigma", [(math.sin(k / 12 * math.pi) * 0.066, math.cos(k / 12 * math.pi) * 0.05) for k in range(13)], flesh("stigma", (0.80, 0.70, 0.16), 0.3, 0.4, 0.6), parent, 24)
    top.location, top.rotation_euler = (0, 0, 0.42), (math.pi / 2, 0, 0)


def rod(parent, a, b, r1, r2, mat):
    o = turned("rod", [(r1 + (r2 - r1) * i / 6, i / 6 * (b - a).length) for i in range(7)], mat, parent, 10)
    o.location, o.rotation_euler = a, (b - a).to_track_quat("Y", "Z").to_euler()


def bud(parent, size=1.0):
    """A closed bud along +y from its foot, about 1 long"""
    turned("bud", [(0.30 * math.sin(math.pi * min(1, (i / 40) ** 0.8)) ** 0.8 if 0 < i < 40 else 0, i / 40) for i in range(41)], material("petal", petal_material), group(parent, size=size), 60,
           lambda a, y: -0.05 * np.abs(np.cos(a * 2.5)) ** 8)
    calyx(group(parent, (0, 0.02, 0), (180, 0, 0), size), 0.2)


# ---- The cut face ----

PITH, WALL = 0.785, 0.026                 # the segments' outer edge, the gap between two segments
CORAL = np.array([[0.93, 0.21, 0.17], [0.96, 0.31, 0.24], [0.90, 0.15, 0.15], [0.97, 0.40, 0.31]])


def segments(n, rnd):
    """The segments' middles and half angles: uneven, as they grow"""
    w = np.array([rnd.uniform(0.80, 1.2) for _ in range(n)])
    ends = np.r_[0, np.cumsum(w / w.sum() * TAU)]
    return [((a + b) / 2, (b - a) / 2) for a, b in zip(ends, ends[1:])]


def cut_face(parent, n=12, seed=1, edge=True):
    """A pomelo cut across, radius 1, facing +z: thin green rind, thick pith, segments full of juice sacs, a hollow heart"""
    rnd = random.Random(seed)
    segs = segments(n, rnd)
    na, nr = 1440, 260
    a = np.arange(na) / na * TAU
    r = np.r_[0.0005, np.linspace(0.02, 0.93, nr - 41), np.linspace(0.932, 1.0, 40)]
    A, R = np.meshgrid(a, r)
    inside = np.full_like(A, -1.0)        # how deep in a segment, in the face's units; below 0: outside
    for mid, half in segs:
        d = (A - mid + math.pi) % TAU - math.pi
        side = R * np.sin(np.clip(half - np.abs(d), -1.5, 1.5)) - WALL / 2
        rim = PITH + 0.012 * np.cos(d / half * math.pi / 2) - R
        foot = R - 0.115
        # round corners: a smooth least of the three
        k = 0.022
        inside = np.maximum(inside, -k * np.log(np.exp(-side / k) + np.exp(-rim / k) + np.exp(-foot / k)))
    depth = np.clip(inside / 0.020 + 0.35, 0, 1)
    depth = depth * depth * (3 - 2 * depth)
    heart = np.exp(-(R / (0.045 + 0.012 * np.cos(5 * A))) ** 4)
    bevel = np.clip((R - 0.972) / 0.028, 0, 1)
    z = -0.055 * depth - 0.05 * heart - 0.028 * bevel ** 2 + 0.004 * np.sin(A * 7) * np.exp(-((R - 0.87) / 0.05) ** 2)
    skin = np.clip((R - 0.945) / 0.014, 0, 1)[..., None]
    zest = np.clip((R - 0.972) / 0.02, 0, 1)[..., None]
    c = np.array([0.93, 0.90, 0.78]) * (1 - 0.0 * depth[..., None])
    blush = np.exp(-(np.clip(-inside, 0, 1) / 0.022))[..., None] * 0.5
    c = c * (1 - blush) + np.array([0.95, 0.66, 0.56]) * blush
    c = c * (1 - depth[..., None]) + np.array([0.90, 0.20, 0.16]) * depth[..., None]
    c = c * (1 - 0.35 * heart[..., None])
    c = c * (1 - skin) + (np.array([0.70, 0.74, 0.26]) * (1 - zest) + np.array([0.26, 0.42, 0.07]) * zest) * skin
    v = np.stack([R * np.cos(A), R * np.sin(A), z], -1).reshape(-1, 3)
    mesh("cut", v, sheet(len(r), na, True), material("cut", cut), parent, attributes=[("colour", c.reshape(-1, 3)), ("wet", np.maximum(depth, skin[..., 0] * 0.6).ravel())])
    if edge:
        turned("edge", [(1.0, 0.028), (1.004, 0.06), (0.99, 0.12)], material("rind", rind), group(parent, turn=(-90, 0, 0)), 192)
    spots = []
    for mid, half in segs:
        far = 0.165
        while far < PITH - 0.02:
            wide = 2 * (far * math.sin(half) - WALL / 2)
            across = max(1, round(wide / 0.050))
            for k in range(across):
                s = ((k + 0.5) / across * 2 - 1) if across > 1 else 0
                rr = far + rnd.uniform(-0.03, 0.03)
                ang = mid + s * (half - (WALL / 2 + 0.018) / max(rr, 0.1)) * rnd.uniform(0.93, 1.0)
                spots.append((rr, ang, mid, half))
            far += 0.062
    sacs = []
    for rr, ang, mid, half in spots:
        length = rnd.uniform(0.15, 0.225) * (0.72 + 0.4 * rr)
        fat = rnd.uniform(0.019, 0.027)
        head = min(rr + length / 2, PITH - 0.012)
        lean = (mid - ang) * 0.10 + rnd.uniform(-0.09, 0.09)
        sacs.append((Vector((head * math.cos(ang), head * math.sin(ang), rnd.uniform(-0.030, -0.006))), ang + math.pi + lean, rnd.uniform(-0.10, 0.10), length, fat))
    sac_mesh(parent, sacs, rnd)
    return segs


def sac_mesh(parent, sacs, rnd):
    """Juice sacs as one mesh: each (its fat end, its direction in the plane, its tilt, length, radius)"""
    nu, nv = 16, 12
    t = np.linspace(0, 1, nu)
    round_ = np.sqrt(np.clip(1 - ((t - 0.30) / 0.30) ** 2, 0, 1)) * (t < 0.30) + (t >= 0.30) * np.cos(np.clip((t - 0.30) / 0.70, 0, 1) * math.pi / 2) ** 0.85
    b = np.arange(nv) / nv * TAU
    unit = np.stack([np.repeat(t, nv), np.outer(round_, np.cos(b)).ravel(), np.outer(round_, np.sin(b)).ravel()], -1)
    face = sheet(nu, nv, True)
    vs, fs, cs = [], [], []
    for i, (head, way, tilt, length, fat) in enumerate(sacs):
        m = np.array(Matrix.Rotation(way, 3, "Z") @ Matrix.Rotation(tilt, 3, "Y"))
        bend = unit * [length, fat, fat]
        bend[:, 1] += rnd.uniform(-0.05, 0.05) * length * np.sin(unit[:, 0] * math.pi)
        vs.append(bend @ m.T + np.array(head))
        fs.append(face + i * len(unit))
        cs.append(np.repeat((CORAL[rnd.randrange(4)] * rnd.uniform(0.86, 1.06))[None], len(unit), 0))
    mesh("sacs", np.concatenate(vs), np.concatenate(fs), material("sac", sac), parent, attributes=[("colour", np.clip(np.concatenate(cs), 0, 1))])


# ---- The pieces ----

def slice_():
    cut_face(group(None, size=0.955, turn=(0, 0, 9)), 13, 4)


def half():
    """Half a fruit lying back, its cut face up to us, leaves behind it, dew on its skin"""
    leaf(None, (-0.30, 0.10, -0.62), (14, -8, 128), 0.88, 5, 0.10, drops=8)
    leaf(None, (-0.05, 0.16, -0.70), (-14, -10, 84), 0.84, 9, 0.12, drops=5)
    leaf(None, (0.16, 0.12, -0.60), (-16, -10, 40), 0.92, 6, 0.14, drops=8)
    g = group(None, (0.0, -0.13, 0.0), (-38, 14, -8), 0.80)
    cut_face(g, 12, 11, False)
    shell = group(g, (0, 0, -0.026), (90, 0, 0))
    turned("shell", [(1.0, 0.0), (1.006, -0.03)] + [(body(0.5 + i / 160)[0] * 1.006, body(0.5 + i / 160)[1] * 1.0 - 0.04) for i in range(1, 80)], material("rind", rind), shell, 192)


def whole():
    """A whole fruit with leaves at its stalk"""
    top = (0.078, 0.572, 0.36)
    leaf(None, top, (26, -10, 8), 0.86, 1, 0.30, drops=10)
    leaf(None, top, (-30, -14, 166), 0.84, 2, 0.26, drops=8)
    leaf(None, (0.078, 0.572, 0.34), (18, -4, 74), 0.50, 3, 0.2, drops=2)
    fruit(group(None, (0, -0.21, 0), (24, 0, -5), 0.72), 34, 2)


def segment():
    """One segment out of its skin: a crescent of juice sacs, their fat ends along its back"""
    rnd = random.Random(8)
    g = group(None, (0, -0.60, -0.1), (-20, 8, 10), 1.12)
    sacs = []
    for layer in range(7):
        z = -0.06 + layer * 0.040
        bulge = math.cos((layer - 1.5) / 5.5 * 1.35)
        for ring in range(8):
            f = ring / 7
            across = int(16 + 24 * f)
            for k in range(across):
                s = (k + 0.5) / across * 2 - 1
                ang = math.pi / 2 + s * 1.12
                thick = (1 - abs(s) ** 2.4) * bulge
                rr = 0.66 - 0.05 * s * s + (f - 0.35) * 0.46 * max(0.1, thick) + rnd.uniform(-0.02, 0.02)
                sacs.append((Vector((rr * math.cos(ang) * 1.05, rr * math.sin(ang), z * (0.35 + 0.65 * thick) + rnd.uniform(-0.012, 0.012))), ang + math.pi + s * 0.30 + rnd.uniform(-0.12, 0.12),
                             rnd.uniform(-0.05, 0.12), rnd.uniform(0.15, 0.23) * (0.55 + 0.45 * thick), rnd.uniform(0.022, 0.031)))
    sac_mesh(g, sacs, rnd)


def blossom_():
    blossom(group(None, (0, 0, -0.1), (-20, 12, 8), 0.94), 3)


def petal_():
    petal(None, (24, 0, 0), (-0.86, -0.02, -0.2), 1.95, 0.95, 5, 0.25)


def leaf_():
    leaf(None, (-0.93, -0.05, 0.1), (16, 0, 2), 1.88, 7, 0.10, 0.34, drops=16)


def drop():
    """A drop of juice for the burst"""
    turned("drop", [(0.80 * math.sin(i / 48 * math.pi), 0.92 * math.cos(i / 48 * math.pi) * (1.12 if i < 24 else 0.88)) for i in range(49)], material("juice", juice), group(None, turn=(24, 0, 12)), 96)


def bough():
    """A branch across the picture with two hanging fruit, clusters of leaves and two blossoms"""
    twig([(-0.98, 0.60, -0.1), (-0.5, 0.70, 0.0), (0.05, 0.62, 0.02), (0.55, 0.44, 0.0), (0.90, 0.20, -0.05)], 0.026, None, 0.4)
    for at, turn, size, seed, droop in (
        ((-0.80, 0.65, -0.10), (18, 6, 200), 0.40, 1, 0.2), ((-0.66, 0.68, 0.06), (24, 4, -100), 0.60, 2, 0.3), ((-0.40, 0.69, -0.30), (-16, 8, 196), 0.62, 3, 0.2), ((-0.44, 0.69, -0.12), (20, 4, 40), 0.36, 21, 0.2),
        ((-0.06, 0.64, 0.12), (26, 2, 14), 0.58, 4, 0.3), ((-0.04, 0.63, -0.50), (14, 10, -78), 0.66, 5, 0.2), ((0.02, 0.63, 0.02), (-18, 4, 138), 0.38, 22, 0.2), ((0.34, 0.53, -0.35), (-20, 6, -40), 0.66, 6, 0.25),
        ((0.50, 0.47, 0.14), (22, 0, -112), 0.62, 7, 0.35), ((0.52, 0.45, 0.02), (-14, 4, 62), 0.44, 23, 0.2), ((0.72, 0.34, 0.06), (18, 0, 6), 0.30, 8, 0.2), ((0.84, 0.25, 0.0), (22, 6, -76), 0.60, 9, 0.35), ((-0.90, 0.63, 0.05), (22, 2, -84), 0.50, 10, 0.3),
    ):
        leaf(None, at, turn, size, seed, droop, drops=5)
    twig([(-0.36, 0.69, 0.0), (-0.42, 0.58, 0.06), (-0.415, 0.38, 0.12)], 0.015)
    twig([(0.18, 0.59, 0.0), (0.255, 0.42, -0.10), (0.25, 0.15, -0.12)], 0.015)
    fruit(group(None, (-0.38, -0.04, 0.05), (16, 0, 5), 0.425), 20, 5, False)
    fruit(group(None, (0.28, -0.20, -0.20), (14, 30, 5), 0.395), 16, 6, False)
    blossom(group(None, (0.62, 0.32, 0.40), (-24, 18, 10), 0.22), 1)
    blossom(group(None, (-0.10, 0.66, 0.36), (-10, -22, 40), 0.19), 2)


def sprig():
    """A flowering tip: broad leaves, two open blossoms and three buds"""
    twig([(-0.94, -0.66, -0.1), (-0.45, -0.42, 0.0), (-0.02, -0.05, 0.02), (0.30, 0.42, 0.0)], 0.028, None, 0.5)
    for at, turn, size, seed, droop in (
        ((-0.66, -0.53, -0.05), (20, 4, 112), 0.86, 11, 0.2), ((-0.50, -0.44, 0.04), (22, 6, -28), 0.92, 12, 0.3), ((-0.16, -0.18, -0.08), (-20, 6, 150), 0.90, 13, 0.25), ((-0.10, -0.12, -0.3), (16, 4, -62), 0.80, 17, 0.25),
        ((0.04, 0.02, 0.06), (22, 2, 2), 0.98, 14, 0.3), ((0.28, 0.38, 0.0), (18, 8, 52), 0.72, 15, 0.2), ((0.20, 0.26, -0.10), (-14, 10, 112), 0.78, 16, 0.2),
    ):
        leaf(None, at, turn, size, seed, droop, drops=7)
    blossom(group(None, (-0.06, 0.04, 0.44), (-22, 10, 0), 0.43), 7)
    blossom(group(None, (0.42, 0.44, 0.34), (-30, 34, 30), 0.34), 8)
    for (x, y, z), a, s in (((0.10, -0.34, 0.28), -24, 0.23), ((0.30, -0.24, 0.26), -52, 0.19), ((-0.40, 0.24, 0.30), 48, 0.20)):
        twig([(-0.05, -0.08, 0.14), ((x - 0.05) / 2, (y - 0.08) / 2, 0.24), (x, y, z)], 0.012)
        bud(group(None, (x, y, z), (18, 0, a)), s)


PIECES = {"bough": bough, "sprig": sprig, "slice": slice_, "half": half, "whole": whole, "segment": segment, "blossom": blossom_, "petal": petal_, "leaf": leaf_, "drop": drop}

# What the app gets: name: (the piece, its side in pixels, its blur as a share of the side, how strongly it stands out). A side is the largest place in
# CalamansiGrove.kt times 4, a phone with a 4K screen; the far ones are out of focus and need few pixels
PICTURES = {
    "bough": ("bough", 1440, 0, 1), "sprig": ("sprig", 1080, 0, 1), "half": ("half", 904, 0, 1), "slice": ("slice", 600, 0, 1), "whole": ("whole", 560, 0, 1), "segment": ("segment", 336, 0, 1),
    "blossom": ("blossom", 384, 0, 1), "petal": ("petal", 128, 0, 1), "leaf": ("leaf", 448, 0, 1), "drop": ("drop", 64, 0, 1),
    "far_whole": ("whole", 224, 0.030, 0.5), "far_slice": ("half", 224, 0.026, 0.5), "far_leaves": ("sprig", 256, 0.026, 0.42),
}


# ---- Light, camera, render ----

def stage(draft, px):
    bpy.ops.wm.read_factory_settings(use_empty=True)
    s = bpy.context.scene
    s.render.engine = "CYCLES"
    prefs = bpy.context.preferences.addons["cycles"].preferences
    for kind in ("OPTIX", "CUDA", "HIP", "METAL", "ONEAPI"):
        try:
            prefs.compute_device_type = kind
        except TypeError:
            continue
        prefs.get_devices()
        if any(d.type == kind for d in prefs.devices):
            for d in prefs.devices:
                d.use = d.type == kind
            s.cycles.device = "GPU"
            break
    s.cycles.samples, s.cycles.use_denoising, s.cycles.seed = 64 if draft else 512, True, 1
    s.cycles.denoiser = "OPENIMAGEDENOISE"
    s.cycles.max_bounces, s.cycles.transmission_bounces, s.cycles.transparent_max_bounces = 12, 10, 8
    s.cycles.caustics_refractive = s.cycles.caustics_reflective = False
    s.render.film_transparent = True
    s.render.resolution_x = s.render.resolution_y = px
    s.render.image_settings.file_format, s.render.image_settings.color_depth = "OPEN_EXR", "32"
    s.view_settings.view_transform = "Raw"
    cam = bpy.data.cameras.new("camera")
    cam.type, cam.ortho_scale = "ORTHO", 2.0
    o = bpy.data.objects.new("camera", cam)
    o.location = (0, 0, 10)
    s.collection.objects.link(o)
    s.camera = o
    world = bpy.data.worlds.new("sky")
    s.world = world
    world.use_nodes = True
    t = world.node_tree
    bg = next(n for n in t.nodes if n.type == "BACKGROUND")
    co, sep, ramp = (t.nodes.new("ShaderNode" + k) for k in ("TexCoord", "SeparateXYZ", "ValToRGB"))
    t.links.new(co.outputs["Generated"], sep.inputs[0])
    t.links.new(sep.outputs[1], ramp.inputs[0])   # darker below, a pale sky above
    ramp.color_ramp.elements[0].color, ramp.color_ramp.elements[1].color = (0.16, 0.20, 0.13, 1), (0.92, 0.98, 1.0, 1)
    t.links.new(ramp.outputs[0], bg.inputs[0])
    bg.inputs[1].default_value = 0.42
    for at, size, power, colour in (((3.2, 4.2, 5.0), 1.6, 330, (1.0, 0.95, 0.86)), ((-4.0, 1.0, 3.5), 2.6, 60, (0.86, 0.95, 1.0)), ((-2.2, 2.6, -4.0), 2.5, 260, (1.0, 0.98, 0.80)), ((3.5, -2.0, -3.0), 2.0, 110, (1.0, 0.90, 0.80))):
        l = bpy.data.lights.new("light", "AREA")
        l.shape, l.size, l.energy, l.color = "DISK", size, power, colour
        o = bpy.data.objects.new("light", l)
        o.location = at
        o.rotation_euler = (-Vector(at)).to_track_quat("-Z", "Y").to_euler()
        s.collection.objects.link(o)


def fit():
    """The camera on the middle of what was made, its square just round it"""
    bpy.context.view_layer.update()
    low, high = np.full(2, 9.0), np.full(2, -9.0)
    seen = bpy.context.evaluated_depsgraph_get()
    for o in bpy.context.scene.objects:
        if o.type in ("MESH", "CURVE"):
            m = o.evaluated_get(seen).to_mesh()
            v = np.empty(len(m.vertices) * 3, dtype=np.float32)
            m.vertices.foreach_get("co", v)
            at = (np.c_[v.reshape(-1, 3), np.ones(len(v) // 3)] @ np.array(o.matrix_world).T)[:, :2]
            low, high = np.minimum(low, at.min(0)), np.maximum(high, at.max(0))
    cam = bpy.context.scene.camera
    cam.location[:2] = (low + high) / 2
    cam.data.ortho_scale = (high - low).max() * 1.012


def render(name, draft):
    px = 512 if draft else 1440
    stage(draft, px)
    PIECES[name]()
    fit()
    out = WORK / f"{name}{'-draft' if draft else ''}.exr"
    bpy.context.scene.render.filepath = str(out)
    bpy.ops.render.render(write_still=True)


def linear(name, draft):
    """A render as linear colour times alpha, top row first"""
    img = bpy.data.images.load(str(WORK / f"{name}{'-draft' if draft else ''}.exr"))
    a = np.empty(img.size[0] * img.size[1] * 4, dtype=np.float32)
    img.pixels.foreach_get(a)
    a = a.reshape(img.size[1], img.size[0], 4)[::-1].copy()
    bpy.data.images.remove(img)
    return a


def srgb(x):
    x = np.clip(x, 0, 1)
    return np.where(x <= 0.0031308, x * 12.92, 1.055 * x ** (1 / 2.4) - 0.055)


def luminance(c):
    return c @ np.array([0.2126, 0.7152, 0.0722])


# Text lies on these pictures. At night nothing in them is brighter than TOP, by day nothing is darker than FLOOR (relative luminance): the quiet text keeps
# 4.5 : 1 on any of it. ThemesTest reads what came out from LIMITS and checks it with the theme's colours
TOP, FLOOR = 0.112, 0.40
NIGHT_GROUND, DAY_GROUND = np.array([0.0052, 0.0110, 0.0075]), np.array([0.93, 0.93, 0.84])   # what a faint picture fades into, linear
LIMITS = ROOT / "android/app/src/test/resources/pomelo_art.tsv"


def spread(a, r):
    """a (one channel) blurred by a Gaussian of r pixels"""
    fy, fx = np.fft.fftfreq(a.shape[0])[:, None], np.fft.rfftfreq(a.shape[1])
    return np.fft.irfft2(np.fft.rfft2(a) * np.exp(-2 * (math.pi * r) ** 2 * (fx * fx + fy * fy)), a.shape)


def graded(a, night, strength):
    """A render in the theme's light, moonlit or in full sun: the hue kept, the wide light and shade fitted into the limits, the fine relief on it kept stronger"""
    alpha = np.clip(a[..., 3:], 0, 1)
    c = a[..., :3] / np.clip(a[..., 3:], 1e-4, None) * 1.35
    y = np.clip(luminance(c), 1e-4, None)
    shown = np.clip(y * (1 + y / 6) / (1 + y) / 0.72, 1e-3, 1)          # highlights roll off
    log, w, r = np.log(shown), alpha[..., 0], a.shape[0] * 0.012
    wide = spread(log * w, r) / np.clip(spread(w, r), 1e-3, None)
    fine = np.clip(log - wide, -1.2, 1.2)
    base = np.exp(np.minimum(wide, 0))
    if night:
        c = c * np.array([0.88, 1.0, 1.16])                             # moonlight: the whites cool, the yellow greens lose their brown
        c[..., 0] *= 1 - 0.24 * np.clip((c[..., 1] - c[..., 2]) / np.clip(c[..., 1], 1e-4, None), 0, 1) * (c[..., 1] > c[..., 0] * 0.92)
        want = TOP * 0.86 * base ** 0.62 * np.exp(0.85 * fine)
        knee = 0.7 * TOP
        want = np.where(want > knee, knee + (0.94 * TOP - knee) * (1 - np.exp(-(want - knee) / (0.94 * TOP - knee))), want)
    else:
        want = FLOOR * (0.97 / FLOOR) ** (np.minimum(base * 1.22, 1) ** 1.45) * np.exp(0.42 * fine)
        low, high = FLOOR + 0.015, 0.98
        want = low + (high - low) * np.clip((np.log1p(np.exp((want - low) / 0.035)) * 0.035) / (high - low), 0, 1)   # a soft floor
    want = want[..., None]
    warm = np.clip((c[..., :1] - c[..., 1:2]) / np.clip(c.max(-1, keepdims=True), 1e-4, None), 0, 1)
    grey = y[..., None]
    c = np.clip(grey + (c - grey) * ((1.0 if night else 0.84) + 0.30 * warm), 0, None)
    c = c / np.clip(luminance(c)[..., None], 1e-5, None) * want
    over = c.max(-1, keepdims=True)                                    # out of the screen's colours: toward grey of the same luminance
    c = want + (c - want) * np.where(over > 1, (1 - want) / np.clip(over - want, 1e-5, None), 1)
    ground = NIGHT_GROUND if night else DAY_GROUND
    return np.dstack([srgb(ground + (c - ground) * strength), alpha])


def lens(a, r):
    """Out of focus: every point a soft-edged disc of radius r pixels"""
    n = a.shape[0]
    y, x = np.mgrid[:n, :n]
    d = np.hypot(np.minimum(x, n - x), np.minimum(y, n - y))
    disc = np.clip((r - d) / (0.35 * r) + 0.5, 0, 1)
    f = np.fft.rfft2(disc / disc.sum())
    return np.clip(np.dstack([np.fft.irfft2(np.fft.rfft2(a[..., i]) * f, (n, n)) for i in range(4)]), 0, None).astype(np.float32)


def scaled(a, px):
    """Smaller, each channel by itself in linear light, the colour weighed by its alpha"""
    return np.dstack([np.asarray(Image.fromarray(a[..., i]).resize((px, px), Image.Resampling.HAMMING)) for i in range(4)])


def picture(name, draft):
    """One picture for the app, by night and by day; returns its lines for LIMITS"""
    piece, px, blur, strength = PICTURES[name]
    a = linear(piece, draft)
    a[..., :3] = np.minimum(a[..., :3], 6)
    if blur:
        n = a.shape[0]
        pad = round(n * 0.06)
        a = lens(np.pad(a, ((pad, pad), (pad, pad), (0, 0))), blur * n)
    a = scaled(a, px)
    lines = []
    for night in (True, False):
        mode = "night" if night else "day"
        out = (WORK if draft else RES) / f"pomelo_{name}_{mode}.webp"
        img = Image.fromarray((graded(a, night, strength) * 255 + 0.5).astype(np.uint8), "RGBA")
        img.save(out, quality=94, alpha_quality=96, method=6)
        back = np.asarray(Image.open(out).convert("RGBA")).astype(np.float32) / 255   # what the app will see, the packing's errors with it
        seen = back[back[..., 3] > 0.06][:, :3]
        y = luminance(np.where(seen <= 0.04045, seen / 12.92, ((seen + 0.055) / 1.055) ** 2.4))
        lines.append(f"{out.name}\t{y.min():.4f}\t{y.max():.4f}\t{hashlib.sha256(out.read_bytes()).hexdigest()}")
        print(lines[-1], out.stat().st_size)
    return lines


if __name__ == "__main__":
    for folder in (WORK, RES, LIMITS.parent):
        folder.mkdir(parents=True, exist_ok=True)
    draft = "--draft" in sys.argv
    names = [a for a in sys.argv[1:] if not a.startswith("--")] or list(PIECES)
    if "--grade" not in sys.argv:
        for name in names:
            render(name, draft)
    lines = [line for name in PICTURES for line in picture(name, draft)] if draft or len(names) == len(PIECES) or "--grade" in sys.argv else []
    if lines and not draft:
        LIMITS.write_text("# picture, its darkest and brightest luminance, its SHA-256; written by tools/pomelo_art.py\n" + "\n".join(lines) + "\n", "utf-8", newline="\n")
