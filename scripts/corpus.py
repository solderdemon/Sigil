#!/usr/bin/env python3
"""Run `sigil bench` over a directory of third-party boards and compare two versions.

The boards are split once and for all into two sets, by a hash of the board's family:

* dev      look at the boards, debug on them, tune on them;
* holdout  only totals are printed. Never tune on these: a change that helps dev but not
           holdout is fitted to the dev boards.

    scripts/corpus.py run DIR --sigil target/release/sigil -o new.jsonl
    scripts/corpus.py compare old.jsonl new.jsonl

DIR: e.g. `fixtures/` of the Freerouting repository (GPL, so not copied here).
Results do not depend on the number of threads; times do, so they are only a hint.
"""

import argparse
import hashlib
import json
import re
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

# Boards that were already looked at while Sigil was developed: always dev.
SEEN = re.compile(
    r"bm01|bm07|bm11|8088sbc|bug-design|tairakb|protein|ch376|smdbreakouts|box0|stancija|"
    r"green14|board-unrouted|board-routed|bga400|complex_hierarchy|processor\.z80|testpcb|testproject"
)
# Versions of one board must land in the same set.
FAMILY = [
    "mars-64", "tomu-fpga", "processor.z80", "cnh_functional", "freq_teiler", "ecc83",
    "interf_u", "dev-board", "corney", "smoothie", "rpi_splitter", "stackoverflow",
    "minimal", "polygon64", "split", "scoring", "plane-", "edge-pin", "oval-pad", "bga-",
    "issue1161", "kicad10-", "fanout", "zone-",
]  # fmt: skip
MAX_BYTES = 1_000_000
METRICS = [
    "nets_failed", "unconnected", "drc_violations", "drc_shorts", "drc_errors",
    "drc_warnings", "vias", "length_mm",
]  # fmt: skip


def family(name):
    name = name.lower()
    for f in FAMILY:
        if f in name:
            return f
    if m := re.search(r"dac2020_bm\d+", name):
        return m[0]
    return re.sub(r"^issue\d+-", "", name)


def which_set(name):
    if SEEN.search(name.lower()):
        return "dev"
    h = hashlib.sha256(family(name).encode()).digest()[0]
    return "holdout" if h % 2 else "dev"


def boards(root):
    seen = set()
    for f in sorted(Path(root).rglob("*.dsn")):
        data = f.read_bytes()
        digest = hashlib.sha256(data).digest()
        if len(data) <= MAX_BYTES and digest not in seen:
            seen.add(digest)
            yield f


def bench(f, a):
    cmd = [a.sigil, "bench", str(f), "--threads", str(a.threads), *a.extra]
    out = {"board": f.stem, "set": which_set(f.stem)}
    t = time.time()
    try:
        p = subprocess.run(cmd, capture_output=True, text=True, timeout=a.timeout)
    except subprocess.TimeoutExpired:
        return out | {"status": "timeout"}
    out["seconds"] = round(time.time() - t, 2)
    if p.returncode:
        lines = p.stderr.strip().splitlines() or ["?"]
        status = "panic" if "panicked" in p.stderr else "error"
        return out | {"status": status, "message": lines[-1][:200]}
    r = json.loads(p.stdout)
    m = {"nets": r["router"]["nets_routed"] + r["router"]["nets_failed"]}
    m["nets_failed"] = r["router"]["nets_failed"]
    m |= {k: r["result"][k] for k in METRICS[1:]}
    if before := r.get("input"):
        # Copper that came with the board keeps its faults; the router must add none.
        m["added"] = sum(max(0, m[k] - before[k]) for k in ("drc_violations", "drc_errors"))
    m["drc_by_kind"] = r["result"]["drc_by_kind"]
    m["issues_by_kind"] = r["result"]["issues_by_kind"]
    return out | {"status": "ok"} | m


def run(a):
    todo = [f for f in boards(a.dir) if a.set in ("all", which_set(f.stem))]
    with ThreadPoolExecutor(a.jobs) as pool:
        results = list(pool.map(lambda f: bench(f, a), todo))
    Path(a.output).write_text("".join(json.dumps(r) + "\n" for r in results))
    summary({r["board"]: r for r in results})


def clean(r):
    return not (r["unconnected"] or r["drc_violations"] or r["drc_errors"])


def totals(rows):
    ok = [r for r in rows if r["status"] == "ok"]
    t = {"boards": len(rows), "ok": len(ok), "clean": sum(map(clean, ok))}
    return t | {k: round(sum(r[k] for r in ok)) for k in ["nets", *METRICS]}


def summary(res):
    for s in ("dev", "holdout"):
        if rows := [r for r in res.values() if r["set"] == s]:
            print(f"{s:8}", "  ".join(f"{k}={v}" for k, v in totals(rows).items()))


def compare(a):
    old, new = (
        {r["board"]: r for r in map(json.loads, Path(p).read_text().splitlines())}
        for p in (a.old, a.new)
    )
    for s in ("dev", "holdout"):
        names = [b for b in old if b in new and old[b]["set"] == s]
        # Totals only over boards that both versions finished.
        both = [b for b in names if old[b]["status"] == new[b]["status"] == "ok"]
        if not names:
            continue
        x, y = (totals([r[b] for b in both]) for r in (old, new))
        print(f"== {s}: {len(names)} boards, {len(both)} finished by both")
        for k in x:
            if k not in ("boards", "ok"):
                print(f"   {k:15} {x[k]:>8} -> {y[k]:>8}  ({y[k] - x[k]:+})")
        worse = better = 0
        for b in names:
            o, n = old[b], new[b]
            if b not in both:
                if o["status"] != n["status"]:
                    print(f"   status changed: {o['status']} -> {n['status']}" + (f"  {b}" if s == "dev" else ""))
                continue
            key = lambda r: r["unconnected"] + r["drc_violations"] + r["drc_errors"]
            worse += key(n) > key(o)
            better += key(n) < key(o)
            diff = [f"{k} {o[k]}->{n[k]}" for k in METRICS[:6] if o[k] != n[k]]
            if s == "dev" and diff:
                print(f"     {b}: {', '.join(diff)}")
        print(f"   boards better / worse (unconnected + violations + errors): {better} / {worse}")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(required=True)
    r = sub.add_parser("run", help="extra arguments after -- go to `sigil bench`")
    r.add_argument("dir")
    r.add_argument("--sigil", default="target/release/sigil")
    r.add_argument("-o", "--output", required=True)
    r.add_argument("--set", choices=["dev", "holdout", "all"], default="all")
    r.add_argument("--jobs", type=int, default=5)
    r.add_argument("--threads", type=int, default=2)
    r.add_argument("--timeout", type=float, default=120)
    r.set_defaults(func=run)
    c = sub.add_parser("compare")
    c.add_argument("old")
    c.add_argument("new")
    c.set_defaults(func=compare)
    argv = sys.argv[1:]
    cut = argv.index("--") if "--" in argv else len(argv)
    a = p.parse_args(argv[:cut])
    a.extra = argv[cut + 1 :]
    a.func(a)


if __name__ == "__main__":
    main()
