#!/usr/bin/env python3
"""Let KiCad judge Sigil: route KiCad boards and run KiCad's own DRC on the result.

For every board: copy it (the original is never touched), delete its tracks and vias, export a
DSN, route it with Sigil, import the SES, refill the zones, run `kicad-cli pcb drc`. Faults the
board has without any track do not count; only new ones are reported.

KiCad leaves text and graphics on copper layers out of the DSN; they are added as keep-outs.

Needs the Python that comes with KiCad. On macOS:

    K=/Applications/KiCad/KiCad.app/Contents
    $K/Frameworks/Python.framework/Versions/Current/bin/python3 scripts/kicad_check.py \
        --cli $K/MacOS/kicad-cli -o OUT BOARD.kicad_pcb ... [-- extra options for `sigil route`]

Sigil gets the copper-to-edge clearance, the zone clearance and the thermal gap of the board,
because a DSN does not carry them.

`--freerouting JAR --config FILE` routes the same DSN with Freerouting instead, so that KiCad can
judge both. FILE is as for `compare_freerouting.py`; `--limit` is its time limit in seconds.
"""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

# Of the tries, in pairs: few vias need a high cost, hard boards a low one.
VIA_COSTS = [30, 60, 120, 90]


def prepare(src, pcb, dsn):
    """Copy the board without copper tracks, export the DSN; returns the rules that a DSN
    does not carry, as options of `sigil route`."""
    import pcbnew

    for suffix in (".kicad_pcb", ".kicad_pro", ".kicad_dru"):
        if src.with_suffix(suffix).exists():
            shutil.copy(src.with_suffix(suffix), pcb.with_suffix(suffix))
    board = pcbnew.LoadBoard(str(pcb))
    for track in list(board.GetTracks()):
        board.Delete(track)
    board.Save(str(pcb))
    # KiCad exports rule areas that only keep pours out as if nothing were allowed there.
    no_pour = [
        z for z in board.Zones()
        if z.GetIsRuleArea() and z.GetDoNotAllowZoneFills()
        and not z.GetDoNotAllowTracks() and not z.GetDoNotAllowVias()
    ]  # fmt: skip
    areas = {}
    for z in no_pour:
        for layer in z.GetLayerSet().CuStack():
            name = board.GetLayerName(layer)
            areas.setdefault(name, pcbnew.SHAPE_POLY_SET()).BooleanAdd(z.Outline())
        board.Delete(z)
    if not pcbnew.ExportSpecctraDSN(board, str(dsn)):
        raise RuntimeError("DSN export failed")
    text = dsn.read_text()
    if "(unit um)" not in text:
        raise RuntimeError("DSN is not in um")
    if areas:
        text = cut_planes(text, areas)
    dsn.write_text(keep_off(text, copper_graphics(board)))
    zones = [z for z in board.Zones() if not z.GetIsRuleArea()]
    rules = {
        "--edge-clearance-mm": board.GetDesignSettings().m_CopperEdgeClearance,
        "--plane-clearance-mm": max((z.GetLocalClearance() or 0 for z in zones), default=0),
        "--thermal-gap-mm": max((z.GetThermalReliefGap() for z in zones), default=0),
    }
    return {k: v / 1e6 for k, v in rules.items() if v > 0}


def copper_graphics(board):
    """The text and shapes on copper layers that are no pads, tracks or zones, as polygons by
    layer name. KiCad leaves them out of a DSN, and tracks would cross them."""
    import pcbnew

    items = list(board.GetDrawings())
    for part in board.GetFootprints():
        items += [*part.GraphicalItems(), *part.GetFields()]
    rules = board.GetDesignSettings().m_NetSettings.GetDefaultNetclass()
    # Room for a track to a pad that is part of a shape, as in an antenna or a solder jumper.
    room = rules.GetClearance() + rules.GetTrackWidth()
    shapes = {}
    for item in items:
        if not item.IsOnCopperLayer() or not getattr(item, "IsVisible", lambda: True)():
            continue
        layer = item.GetLayer()
        shape = pcbnew.SHAPE_POLY_SET()
        item.TransformShapeToPolygon(shape, layer, 0, 5000, pcbnew.ERROR_OUTSIDE)
        shape.Simplify()
        for pad in board.GetPads():
            if pad.IsOnLayer(layer) and shape.Collide(pad.GetEffectiveShape(layer), 0):
                around = pcbnew.SHAPE_POLY_SET()
                pad.TransformShapeToPolygon(around, layer, room, 5000, pcbnew.ERROR_OUTSIDE)
                shape.BooleanSubtract(around)
        shapes.setdefault(board.GetLayerName(layer), pcbnew.SHAPE_POLY_SET()).BooleanAdd(shape)
    return shapes


def keep_off(text, shapes):
    """Add a keep-out to the DSN `text` (in um) for every outline in `shapes` (by layer)."""
    out = []
    for layer, polygons in shapes.items():
        for i in range(polygons.OutlineCount()):
            ring = polygons.Outline(i)
            points = [ring.CPoint(k) for k in range(ring.PointCount())]
            xy = " ".join(f"{q.x / 1000:g} {-q.y / 1000:g}" for q in points + points[:1])
            out.append(f'    (keepout "" (polygon "{layer}" 0 {xy}))\n')
    start = text.index("(structure")
    at = text.index("    (via ", start)
    return text[:at] + "".join(out) + text[at:]


def cut_planes(text, areas):
    """Give the planes in the DSN `text` (in um) a window where `areas` (by layer) overlap them."""
    import pcbnew

    def windows(m):
        layer = m["layer"].strip('"')
        if layer not in areas:
            return m[0]
        xy = [round(float(v) * 1000) for v in m["xy"].split()]
        plane = pcbnew.SHAPE_POLY_SET()
        plane.NewOutline()
        for x, y in zip(xy[::2], xy[1::2]):
            plane.Append(x, -y)
        plane.BooleanIntersection(areas[layer])
        plane.Fracture()
        out = m[0]
        for i in range(plane.OutlineCount()):
            ring = plane.Outline(i)
            points = [ring.CPoint(k) for k in range(ring.PointCount())]
            xy = " ".join(f"{q.x / 1000:g} {-q.y / 1000:g}" for q in points + points[:1])
            out += f" (window (polygon {m['layer']} 0 {xy}))"
        return out

    plane = r'(?<=\(plane )(?P<net>"[^"]*"|\S+) \(polygon (?P<layer>"[^"]*"|\S+) 0(?P<xy>[-\d.\s]+)\)'
    return re.sub(plane, windows, text)


def import_ses(pcb, ses, out):
    import pcbnew

    shutil.copy(pcb.with_suffix(".kicad_pro"), out.with_suffix(".kicad_pro"))
    if pcb.with_suffix(".kicad_dru").exists():
        shutil.copy(pcb.with_suffix(".kicad_dru"), out.with_suffix(".kicad_dru"))
    board = pcbnew.LoadBoard(str(pcb))
    if not pcbnew.ImportSpecctraSES(board, str(ses)):
        raise RuntimeError("SES import failed")
    board.Save(str(out))
    kinds = Counter(t.GetClass() for t in board.GetTracks())
    length = sum(t.GetLength() for t in board.GetTracks() if t.GetClass() != "PCB_VIA") / 1e6
    return kinds["PCB_VIA"], len(board.GetTracks()) - kinds["PCB_VIA"], round(length)


def drc(cli, pcb, report):
    subprocess.run(
        [cli, "pcb", "drc", "--format", "json", "--severity-all", "--refill-zones",
         "--save-board", "-o", str(report), str(pcb)],
        check=True, capture_output=True, text=True,
    )  # fmt: skip
    return json.loads(report.read_text())


def key(v):
    return v["type"], tuple(sorted(i["uuid"] for i in v["items"]))


def best_of(args, src, extra):
    """Route the board `--tries` times, each with another seed and via cost, and keep what KiCad
    finds best: fewest open connections, then fewest new errors, then fewest vias."""

    def one(i):
        more = ["--seed", str(i), "--via-cost", str(VIA_COSTS[i // 2 % len(VIA_COSTS)])]
        command = [sys.executable, __file__, str(src), "-o", str(args.out / f"try-{i}")]
        command += ["--sigil", args.sigil, "--cli", args.cli, "--timeout", str(args.timeout)]
        run = subprocess.run([*command, "--", *extra, *more], capture_output=True, text=True)
        lines = [line for line in run.stdout.splitlines() if line.startswith("{")]
        return json.loads(lines[-1]) | {"try": i} if lines else None

    with ThreadPoolExecutor(args.jobs) as pool:
        results = [r for r in pool.map(one, range(args.tries)) if r]
    if not results:
        raise RuntimeError("no try gave a result")
    best = min(results, key=lambda r: (r["unconnected"], sum(r["errors"].values()), r["vias"]))
    work = args.out / src.stem
    shutil.rmtree(work, ignore_errors=True)
    shutil.copytree(args.out / f"try-{best['try']}" / src.stem, work)
    return best | {"tries": [[r["unconnected"], sum(r["errors"].values()), r["vias"]] for r in results]}


def freerouting(args, dsn, ses, work):
    """Route `dsn` with Freerouting, in a home of its own and without analytics."""
    home = work.resolve() / "home"
    settings = json.loads(args.config.read_text())
    settings["router"]["job_timeout"] = time.strftime("%H:%M:%S", time.gmtime(args.limit))
    for c in (home / "config/freerouting", home / "Library/Application Support/freerouting"):
        c.mkdir(parents=True, exist_ok=True)
        (c / "freerouting.json").write_text(json.dumps(settings))
    cmd = [args.java, "-Djava.awt.headless=true", "-XX:ActiveProcessorCount=2", "-Xmx4g",
           f"-Duser.home={home}", "-jar", str(args.freerouting.resolve()), "-de", str(dsn.resolve()),
           "-do", str(ses.resolve()), "-mt", "1", "-dct", "1", "-da", "-mp", "9999"]  # fmt: skip
    env = dict(os.environ, XDG_CONFIG_HOME=str(home / "config"), XDG_DATA_HOME=str(home / "data"))
    with (work / "freerouting.log").open("w") as log:
        subprocess.run(cmd, cwd=home, env=env, stdout=log, stderr=log, timeout=args.limit + 60)
    if not ses.exists():
        raise RuntimeError("Freerouting wrote no SES")
    text = (work / "freerouting.log").read_text(errors="replace")
    elapsed = re.findall(r"elapsed: ([\d.]+) seconds", text)
    return float(elapsed[-1]) if elapsed else float(args.limit)


def sigil(args, dsn, ses, work, rules, extra):
    # The clearances of single pads and the room around holes, which a DSN does not carry.
    pads = ["--kicad-board", str(dsn.with_suffix(".kicad_pcb"))]
    cmd = [args.sigil, "route", str(dsn), "-o", str(ses), *pads, *extra]
    for option, value in rules.items():
        if option not in extra:
            cmd += [option, f"{value:g}"]
    start = time.monotonic()
    run = subprocess.run(cmd, capture_output=True, text=True, timeout=args.timeout)
    seconds = time.monotonic() - start
    (work / "sigil.log").write_text(" ".join(cmd) + "\n" + run.stdout + run.stderr)
    if not ses.exists():
        raise RuntimeError("Sigil wrote no SES: " + run.stderr.strip()[-300:])
    own = subprocess.run(
        [args.sigil, "drc", str(dsn), "--ses", str(ses), *pads], capture_output=True, text=True
    )
    (work / "sigil-drc.log").write_text(own.stdout + own.stderr)
    return seconds


def check(args, src, extra):
    if args.tries > 1:
        return best_of(args, src, extra)
    work = args.out / src.stem
    work.mkdir(parents=True, exist_ok=True)
    bare, dsn, ses = work / "bare.kicad_pcb", work / "bare.dsn", work / "out.ses"
    routed = work / "routed.kicad_pcb"
    rules = prepare(src, bare, dsn)
    ses.unlink(missing_ok=True)
    if args.freerouting:
        seconds = freerouting(args, dsn, ses, work)
    else:
        seconds = sigil(args, dsn, ses, work, rules, extra)
    vias, segments, length = import_ses(bare, ses, routed)
    before = drc(args.cli, bare, work / "bare.json")
    after = drc(args.cli, routed, work / "routed.json")
    old = {key(v) for v in before["violations"]}
    new = [v for v in after["violations"] if key(v) not in old]
    (work / "new.json").write_text(json.dumps(new, indent=1))
    return {
        "board": src.stem,
        "seconds": round(seconds, 1),
        "vias": vias,
        "segments": segments,
        "mm": length,
        "to_connect": len(before["unconnected_items"]),
        "unconnected": len(after["unconnected_items"]),
        "errors": Counter(v["type"] for v in new if v["severity"] == "error"),
        "warnings": Counter(v["type"] for v in new if v["severity"] != "error"),
    }


def main():
    argv, extra = sys.argv[1:], []
    if "--" in argv:
        cut = argv.index("--")
        argv, extra = argv[:cut], argv[cut + 1 :]
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    p.add_argument("boards", nargs="+", type=Path)
    p.add_argument("-o", "--out", type=Path, required=True)
    p.add_argument("--sigil", default="target/release/sigil")
    p.add_argument("--cli", default="kicad-cli")
    p.add_argument("--timeout", type=float, default=600)
    p.add_argument("--tries", type=int, default=1, help="route so many times, keep KiCad's best")
    p.add_argument("--jobs", type=int, default=4, help="tries at the same time")
    p.add_argument("--freerouting", type=Path, metavar="JAR", help="route with this instead of Sigil")
    p.add_argument("--config", type=Path, help="settings file for Freerouting")
    p.add_argument("--java", default="java")
    p.add_argument("--limit", type=int, default=120, help="time limit of Freerouting in seconds")
    args = p.parse_args(argv)
    if args.freerouting and not args.config:
        p.error("--freerouting needs --config")
    bad = False
    for src in args.boards:
        try:
            r = check(args, src, extra)
        except (RuntimeError, OSError, subprocess.SubprocessError) as e:
            print(f"{src.stem}: FAILED: {e}", flush=True)
            bad = True
            continue
        bad |= bool(r["unconnected"] or r["errors"])
        print(json.dumps(r), flush=True)
    sys.exit(bad)


if __name__ == "__main__":
    main()
