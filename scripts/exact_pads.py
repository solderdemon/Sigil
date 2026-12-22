"""Check the pad faults of `sigil drc` again with the pads' real outlines.

Until ADR-0020 Sigil replaced pads that are off-centre, turned by odd angles or irregular by a
rectangle around the pin that covers them, and in rare cases it still does. That is safe for
routing, but as a judge it reports faults that are none. The rectangle covers the real pad, so
every real fault is among the reported ones.
"""

import math
import re
import subprocess

MM = {"um": 1e-3, "mm": 1.0, "mil": 0.0254, "inch": 25.4, "cm": 10.0}
TOKEN = re.compile(r'"[^"]*"|[()]|[^\s()]+')


def parse(text):
    text = re.sub(r'\(string_quote\s+"\s*\)', "", text)
    stack = [[]]
    for t in TOKEN.findall(text):
        if t == "(":
            stack.append([])
        elif t == ")":
            x = stack.pop()
            stack[-1].append(x)
        else:
            stack[-1].append(t.strip('"'))
    return stack[0][0]


def kids(x, name):
    return [c for c in x if isinstance(c, list) and c and str(c[0]).lower() == name]


def kid(x, name):
    return (kids(x, name) or [[name]])[0]


def deep(x, name):
    for c in x:
        if isinstance(c, list) and c:
            if c[0] == name:
                yield c
            yield from deep(c, name)


def rot(p, deg):
    s, c = math.sin(math.radians(deg)), math.cos(math.radians(deg))
    return (p[0] * c - p[1] * s, p[0] * s + p[1] * c)


def pads(dsn):
    """Pin name -> [(layer, points in mm, radius around them)]."""
    unit = MM[(kid(dsn, "unit") + kid(dsn, "resolution")[1:] + ["um"])[1].lower()]
    layers = [l[1] for l in kids(kid(dsn, "structure"), "layer")]
    lib = kid(dsn, "library")
    stacks = {}
    for ps in kids(lib, "padstack"):
        shapes = []
        for sh in kids(ps, "shape"):
            g = sh[1]
            v = [float(n) for n in g[2:] if not isinstance(n, list)]
            if g[0] == "circle":
                pts, r = [tuple(v[1:3]) if len(v) >= 3 else (0, 0)], v[0] / 2
            elif g[0] == "rect":
                pts, r = [(v[0], v[1]), (v[2], v[1]), (v[2], v[3]), (v[0], v[3])], 0
            else:
                pts, r = list(zip(v[1::2], v[2::2])), v[0] / 2
            shapes.append((g[1], pts, r))
        stacks[ps[1]] = shapes
    images = {i[1]: i for i in kids(lib, "image")}
    out = {}
    for comp in kids(kid(dsn, "placement"), "component"):
        for pl in kids(comp, "place"):
            if len(pl) < 6 or comp[1] not in images:
                continue
            x, y, back, turn = float(pl[2]), float(pl[3]), pl[4] == "back", float(pl[5])
            flip = lambda p: (-p[0], p[1]) if back else p  # noqa: B023, E731
            for pin in kids(images[comp[1]], "pin"):
                own = float((kid(pin, "rotate") + [0])[1])
                name, px, py = [a for a in pin[2:] if not isinstance(a, list)][:3]
                at = rot(flip((float(px), float(py))), turn)
                for layer, pts, r in stacks.get(pin[1], []):
                    on = [layer] if layer in layers else layers
                    if back:
                        on = [layers[-1 - layers.index(l)] for l in on]
                    world = [rot(flip(rot(p, own)), turn) for p in pts]
                    world = [((q[0] + at[0] + x) * unit, (q[1] + at[1] + y) * unit) for q in world]
                    out.setdefault(f"{pl[1]}-{name}", []).extend((l, world, r * unit) for l in on)
    return out


def point_segment(p, a, b):
    dx, dy = b[0] - a[0], b[1] - a[1]
    n = dx * dx + dy * dy
    t = max(0, min(1, ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / n)) if n else 0
    return math.hypot(p[0] - a[0] - t * dx, p[1] - a[1] - t * dy)


def crosses(a, b, c, d):
    o = lambda p, q, r: (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])  # noqa: E731
    return o(a, b, c) * o(a, b, d) < 0 and o(c, d, a) * o(c, d, b) < 0


def inside(p, poly):
    odd = False
    for a, b in zip(poly, poly[1:] + poly[:1]):
        if (a[1] > p[1]) != (b[1] > p[1]) and p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0]:
            odd = not odd
    return odd


def distance(a, b, pts):
    if len(pts) > 2 and inside(a, pts):
        return 0.0
    edges = list(zip(pts, pts[1:] + pts[:1]))
    if any(crosses(a, b, c, d) for c, d in edges):
        return 0.0
    return min(min(point_segment(a, c, d), point_segment(b, c, d), point_segment(c, a, b)) for c, d in edges)


def copper(ses, layers):
    """Net -> [(layer, a, b, half width)] in mm, vias as points on all layers."""
    routes = kid(ses, "routes")
    res = kid(routes, "resolution")
    unit = MM[res[1].lower()] / float(res[2])
    size = {}
    for ps in deep(routes, "padstack"):
        size[ps[1]] = max((float(c[2]) for c in deep(ps, "circle")), default=0) * unit
    out = {}
    for net in deep(routes, "net"):
        items = out.setdefault(net[1], [])
        for w in kids(net, "wire"):
            for p in kids(w, "path"):
                v = [float(n) * unit for n in p[2:] if not isinstance(n, list)]
                pts = list(zip(v[1::2], v[2::2]))
                items += [(p[1], a, b, v[0] / 2) for a, b in zip(pts, pts[1:])]
        for v in kids(net, "via"):
            at = (float(v[2]) * unit, float(v[3]) * unit)
            items += [(l, at, at, size.get(v[1], 0) / 2) for l in layers]
    return out


LINE = re.compile(r"^  (\S+)-(\S+) on (.+?) at \(.*?\) mm: (.+), gap (-?[\d.]+) mm < ([\d.]+) mm")


def real_faults(sigil, dsn_path, ses_path):
    """(faults without pads, reported faults with pads, real faults with pads: distinct pairs
    of a net and a pad that it comes too close to, shorts among them)."""
    text = subprocess.run([sigil, "drc", str(dsn_path), "--ses", str(ses_path), "--limit", "1000000"],
                          capture_output=True, text=True).stdout  # fmt: skip
    dsn, ses = (parse(open(p, errors="replace").read()) for p in (dsn_path, ses_path))
    layers = [l[1] for l in kids(kid(dsn, "structure"), "layer")]
    shapes, wires = pads(dsn), copper(ses, layers)
    pins = {n[1]: kid(n, "pins")[1:] for n in kids(kid(dsn, "network"), "net")}
    used = {p for ps in pins.values() for p in ps}
    pins["<no net>"] = [p for p in shapes if p not in used]
    other, reported, checked = 0, 0, {}
    for m in map(LINE.match, text.splitlines()):
        if not m:
            continue
        if "Pad" not in m[1] + m[2]:
            other += 1
            continue
        reported += 1
        parts = m[4].split(" / ")
        for i in range(1, len(parts)):
            a, b = " / ".join(parts[:i]), " / ".join(parts[i:])
            for net, foe in ((a, b), (b, a)):
                for pin in pins.get(foe, []):
                    for layer, pts, r in shapes.get(pin, []):
                        if layer != m[3]:
                            continue
                        for l, p, q, half in wires.get(net, []):
                            if l == layer:
                                gap = distance(p, q, pts) - r - half
                                if gap < float(m[6]) - 0.002:
                                    k = (net, pin)
                                    checked[k] = min(gap, checked.get(k, 9))
    return other, reported, len(checked), sum(g < 0 for g in checked.values())


def approximated(dsn_path):
    """Pads whose rectangle around the pin is over 10 % larger than the pad's own box or that
    are turned by odd angles: (number, all pads)."""
    dsn = parse(open(dsn_path, errors="replace").read())
    unit = 1
    n = total = 0
    images = {i[1]: i for i in kids(kid(dsn, "library"), "image")}
    stacks = {p[1]: p for p in kids(kid(dsn, "library"), "padstack")}
    for comp in kids(kid(dsn, "placement"), "component"):
        for pl in kids(comp, "place"):
            for pin in kids(images.get(comp[1], []), "pin"):
                total += 1
                turn = (float(pl[5]) if len(pl) > 5 else 0) + float((kid(pin, "rotate") + [0])[1])
                xs, ys, circle = [], [], True
                for sh in kids(stacks.get(pin[1], []), "shape"):
                    v = [float(x) * unit for x in sh[1][2:] if not isinstance(x, list)]
                    if sh[1][0] == "circle":
                        cx, cy = (v[1], v[2]) if len(v) >= 3 else (0, 0)
                        xs += [cx - v[0] / 2, cx + v[0] / 2]
                        ys += [cy - v[0] / 2, cy + v[0] / 2]
                        continue
                    circle = False
                    q = [(v[0], v[1]), (v[2], v[3])] if sh[1][0] == "rect" else list(zip(v[1::2], v[2::2]))
                    g = 0 if sh[1][0] == "rect" else v[0] / 2
                    xs += [p[0] - g for p in q] + [p[0] + g for p in q]
                    ys += [p[1] - g for p in q] + [p[1] + g for p in q]
                if xs:
                    own = (max(xs) - min(xs)) * (max(ys) - min(ys))
                    sym = 4 * max(map(abs, xs)) * max(map(abs, ys))
                    n += sym > 1.1 * own or (not circle and turn % 90 != 0)
    return n, total
