#!/usr/bin/env python3
"""Let KiCad judge Sigil: route KiCad boards and run KiCad's own DRC on the result.

For every board: copy it (the original is never touched), delete its tracks and vias, export a
DSN, route it with Sigil, import the SES, refill the zones, run `kicad-cli pcb drc`. Faults the
board has without any track do not count; only new ones are reported.

Needs the Python that comes with KiCad. On macOS:

    K=/Applications/KiCad/KiCad.app/Contents
    $K/Frameworks/Python.framework/Versions/Current/bin/python3 scripts/kicad_check.py \
        --cli $K/MacOS/kicad-cli -o OUT BOARD.kicad_pcb ... [-- extra options for `sigil route`]

Sigil gets the copper-to-edge clearance, the zone clearance and the thermal gap of the board,
because a DSN does not carry them.
"""

import argparse
import json
import shutil
import subprocess
import sys
import time
from collections import Counter
from pathlib import Path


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
    if not pcbnew.ExportSpecctraDSN(board, str(dsn)):
        raise RuntimeError("DSN export failed")
    zones = [z for z in board.Zones() if not z.GetIsRuleArea()]
    rules = {
        "--edge-clearance-mm": board.GetDesignSettings().m_CopperEdgeClearance,
        "--plane-clearance-mm": max((z.GetLocalClearance() or 0 for z in zones), default=0),
        "--thermal-gap-mm": max((z.GetThermalReliefGap() for z in zones), default=0),
    }
    return {k: v / 1e6 for k, v in rules.items() if v > 0}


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
    return kinds["PCB_VIA"], len(board.GetTracks()) - kinds["PCB_VIA"]


def drc(cli, pcb, report):
    subprocess.run(
        [cli, "pcb", "drc", "--format", "json", "--severity-all", "--refill-zones",
         "--save-board", "-o", str(report), str(pcb)],
        check=True, capture_output=True, text=True,
    )  # fmt: skip
    return json.loads(report.read_text())


def key(v):
    return v["type"], tuple(sorted(i["uuid"] for i in v["items"]))


def check(args, src, extra):
    work = args.out / src.stem
    work.mkdir(parents=True, exist_ok=True)
    bare, dsn, ses = work / "bare.kicad_pcb", work / "bare.dsn", work / "sigil.ses"
    routed = work / "routed.kicad_pcb"
    rules = prepare(src, bare, dsn)
    cmd = [args.sigil, "route", str(dsn), "-o", str(ses), *extra]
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
        [args.sigil, "drc", str(dsn), "--ses", str(ses)], capture_output=True, text=True
    )
    (work / "sigil-drc.log").write_text(own.stdout + own.stderr)
    vias, segments = import_ses(bare, ses, routed)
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
    args = p.parse_args(argv)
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
