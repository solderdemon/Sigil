#!/usr/bin/env python3
"""Generate examples/boards/demo-4layer.json: two rows of SMD pads with crossing nets."""
import json, random, sys

MM = 1_000_000
random.seed(7)
n = 16
layers = [{"id": i, "name": nm, "kind": "signal"} for i, nm in enumerate(["F.Cu", "In1.Cu", "In2.Cu", "B.Cu"])]
nets = [{"id": i + 1, "name": f"SIG{i}"} for i in range(n)]
perm = list(range(n)); random.shuffle(perm)
pads = []
for i in range(n):
    pad = lambda x, y, net: {"at": {"x": round(x * MM), "y": round(y * MM)}, "shape": {"rect": {"w": int(0.8 * MM), "h": int(1.2 * MM)}}, "layers": [0], "net": net}
    pads.append(pad(5 + i * 2.5, 6, i + 1))
    pads.append(pad(5 + perm[i] * 2.5, 34, i + 1))
board = {"outline": {"min": {"x": 0, "y": 0}, "max": {"x": 50 * MM, "y": 40 * MM}},
         "layers": layers, "nets": nets, "pads": pads,
         "rules": {"track_width": int(0.2 * MM), "clearance": int(0.2 * MM), "via_diameter": int(0.6 * MM), "via_drill": int(0.3 * MM)}}
json.dump(board, open(sys.argv[1], "w"), indent=1)
