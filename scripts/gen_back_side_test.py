"""Make a board with flipped, rotated footprints, its DSN, and the pads as KiCad places them:
the files in crates/sigil-io/tests/data. Run with KiCad's Python (see kicad_check.py):
gen_back_side_test.py OUT_DIR"""
import sys, pcbnew as p
from pathlib import Path
out = Path(sys.argv[1]); mm = p.FromMM; V = lambda x, y: p.VECTOR2I(mm(x), mm(y))
b = p.CreateEmptyBoard()
b.SetCopperLayerCount(4)
pts = [(0, 0), (90, 0), (90, 60), (0, 60)]
for a, c in zip(pts, pts[1:] + pts[:1]):
    s = p.PCB_SHAPE(b, p.SHAPE_T_SEGMENT); s.SetStart(V(*a)); s.SetEnd(V(*c)); s.SetLayer(p.Edge_Cuts); s.SetWidth(mm(.1)); b.Add(s)
nets = []
for i in range(4):
    n = p.NETINFO_ITEM(b, f"N{i+1}"); b.Add(n); nets.append(n)
# Asymmetric on purpose: a wrong mirror axis or turn moves every pad.
PADS = [("1", -3, -2, 1.6, .6, 0), ("2", 3, -2, .6, 1.6, 0), ("3", 4, 1, 1.8, .5, 90), ("4", -1, 3, 1.7, 1.7, None)]
i = 0
for back in (False, True):
    for angle in (0, 90, 180, 270, 45, 30):
        fp = p.FOOTPRINT(b); fp.SetReference(f"{'B' if back else 'F'}{angle}")
        fp.SetFPID(p.LIB_ID("t", f"fp{i}"))
        for num, x, y, w, h, rot in PADS:
            d = p.PAD(fp); d.SetNumber(num)
            if rot is None:
                d.SetAttribute(p.PAD_ATTRIB_PTH); d.SetShape(p.PAD_SHAPE_CIRCLE); d.SetDrillSize(p.VECTOR2I(mm(1), mm(1))); d.SetLayerSet(p.PAD.PTHMask())
            else:
                d.SetAttribute(p.PAD_ATTRIB_SMD); d.SetShape(p.PAD_SHAPE_RECT); d.SetLayerSet(p.PAD.SMDMask())
            d.SetSize(p.VECTOR2I(mm(w), mm(h))); fp.Add(d)
            d.SetFPRelativePosition(V(x, y))
            if rot: d.SetFPRelativeOrientation(p.EDA_ANGLE(rot, p.DEGREES_T))
            d.SetNet(nets[int(num) - 1])
        b.Add(fp); fp.SetPosition(V(8 + 14 * (i % 6), 15 + 28 * (i // 6)))
        if back: fp.Flip(fp.GetPosition(), p.FLIP_DIRECTION_LEFT_RIGHT)
        fp.SetOrientationDegrees(angle)
        i += 1
b.Save(str(out / "back-side.kicad_pcb"))
assert p.ExportSpecctraDSN(b, str(out / "back-side.dsn"))
with open(out / "back-side.pads.txt", "w") as f:
    f.write("# pad x_nm y_nm width_nm height_nm layers (bounding box, as placed by KiCad)\n")
    for fp in b.GetFootprints():
        for d in fp.Pads():
            r = d.GetBoundingBox(); c = d.GetPosition()
            ls = "all" if d.GetAttribute() == p.PAD_ATTRIB_PTH else b.GetLayerName(p.B_Cu if d.IsOnLayer(p.B_Cu) else p.F_Cu)
            f.write(f"{fp.GetReference()}-{d.GetNumber()} {c.x} {c.y} {r.GetWidth()} {r.GetHeight()} {ls}\n")
