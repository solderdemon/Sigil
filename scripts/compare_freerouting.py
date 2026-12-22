#!/usr/bin/env python3
"""Route the same third-party boards with Freerouting and Sigil and judge both alike: Sigil's DRC,
with faults at pads checked again against the real pad outlines (`exact_pads.py`).

    scripts/compare_freerouting.py DIR --jar freerouting-2.4.1.jar \
        --config freerouting-defaults.json -o OUT

The boards are picked by size only, never by result: one per family, without copper of their
own, sorted by number of pins, then every `--step`-th. Both routers get the same time limit and
the same number of cores, one router after the other so that they do not compete. As in
`corpus.py`, holdout boards show up in the totals only.

`--config` is a complete Freerouting settings file (2.4 fails on a partial one).
"""

import argparse
import json
import os
import re
import statistics
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from corpus import boards, family, which_set
from exact_pads import approximated, real_faults

CORES = 2


def pick(a):
    found = {}
    for f in boards(a.dir):
        text = f.read_text(errors="replace")
        nets = len(re.findall(r"\(net\s+\S+\s*\(pins", text))
        pins = sum(len(x.split()) for x in re.findall(r"\(pins\s+([^)]*)\)", text))
        wiring = text.split("(wiring")[1] if "(wiring" in text else ""
        if nets >= 20 and a.min_pins <= pins <= a.max_pins and not re.search(r"\((wire|via)\b", wiring):
            found.setdefault(family(f.stem), (pins, f))
    return [f for _, f in sorted(found.values())][a.offset :: a.step]


def freerouting(f, a):
    d = (a.output / re.sub(r"\W+", "_", f.stem)).resolve()
    settings = json.loads(a.config.read_text())
    settings["router"]["job_timeout"] = time.strftime("%H:%M:%S", time.gmtime(a.limit))
    for c in (d / "config/freerouting", d / "Library/Application Support/freerouting"):
        c.mkdir(parents=True, exist_ok=True)
        (c / "freerouting.json").write_text(json.dumps(settings))
    ses = d / "out.ses"
    ses.unlink(missing_ok=True)
    cmd = [a.java, "-Djava.awt.headless=true", f"-XX:ActiveProcessorCount={CORES}", "-Xmx4g",
           "-XX:+UseSerialGC", f"-Duser.home={d}", "-jar", str(a.jar.resolve()), "-de", str(f.resolve()),
           "-do", str(ses), "-mt", "1", "-dct", "1", "-da", "-mp", str(a.passes)]  # fmt: skip
    env = dict(os.environ, XDG_CONFIG_HOME=str(d / "config"), XDG_DATA_HOME=str(d / "data"))
    t = time.time()
    with (d / "log").open("w") as log:
        try:
            subprocess.run(cmd, cwd=d, env=env, stdout=log, stderr=log, timeout=a.limit + 30)
        except subprocess.TimeoutExpired:
            pass
    log = (d / "log").read_text(errors="replace")
    return {"seconds": round(time.time() - t, 1), "limit": "with timeout" in log, "ses": str(ses) if ses.exists() else None}


def sigil(f, ses, a):
    cmd = [str(a.sigil), "bench", str(f), "--threads", str(CORES), "--time-limit", str(a.limit)]
    p = subprocess.run(cmd + (["--reference", ses] if ses else []), capture_output=True, text=True)
    if p.returncode:
        return {"error": (p.stderr.strip().splitlines() or ["?"])[-1][:200]}
    return json.loads(p.stdout)


def judge(rows, a):
    """Check Freerouting's faults at pads again with the real pad outlines. Sigil's own count
    stays as its DRC reports it: at worst too high."""
    for r in rows:
        dsn = r["sigil"].get("board")
        if dsn and r["fr"]["ses"]:
            r["approximated"] = approximated(dsn)
            r["fr_faults"] = real_faults(a.sigil, dsn, r["fr"]["ses"])


def faults(r, before, exact):
    """Clearance faults and shorts that the router added. Errors by Sigil's own rules (edge,
    drills, ...) are kept apart: a DSN does not tell Freerouting about them."""
    clearance = exact[0] + exact[2] if exact else max(0, r["drc_violations"] - before["drc_violations"])
    return [clearance, max(0, r["drc_errors"] - before["drc_errors"])]


def report(rows):
    for s in ("dev", "holdout", "all"):
        part = [r for r in rows if s in ("all", r["set"])]
        ok = [r for r in part if "error" not in r["sigil"] and r["fr"]["ses"]]
        print(f"\n== {s}: {len(part)} boards, {len(ok)} with a result of both")
        if not ok:
            continue
        table = []
        for r in ok:
            b = r["sigil"]
            x, y = b["result"], b["reference"]["result"]
            table.append((r, x, y, faults(x, b["input"], None), faults(y, b["input"], r.get("fr_faults")), b["seconds"]["route"], b["router"]["stopped"]))
        if s == "dev":
            print(f"{'board':36} {'open S/F':>10} {'faults S/F':>10} {'own-rule S/F':>12} {'vias S/F':>10} {'mm S/F':>13} {'s S/F':>12}")
            for r, x, y, fx, fy, t, stop in table:
                print(f"{r['board'][:36]:36} {x['unconnected']:>4}/{y['unconnected']:<5} {fx[0]:>4}/{fy[0]:<5} {fx[1]:>5}/{fy[1]:<6} "
                      f"{x['vias']:>4}/{y['vias']:<5} {x['length_mm']:>6.0f}/{y['length_mm']:<6.0f} "
                      f"{t:>5.1f}{'*' if stop else ''}/{r['fr']['seconds']:.0f}{'*' if r['fr']['limit'] else ''}")
        bad = lambda x, fx: (x["unconnected"], fx[0])  # noqa: E731
        wins = sum(sum(bad(x, fx)) < sum(bad(y, fy)) for _, x, y, fx, fy, *_ in table)
        loss = sum(sum(bad(x, fx)) > sum(bad(y, fy)) for _, x, y, fx, fy, *_ in table)
        print(f"open+faults: Sigil better {wins}, worse {loss}, equal {len(table) - wins - loss}")
        for name, i in (("Sigil", 1), ("Freerouting", 2)):
            print(f"  {name:12} open {sum(t[i]['unconnected'] for t in table):>4}  faults {sum(t[i + 2][0] for t in table):>4}  "
                  f"own-rule errors {sum(t[i + 2][1] for t in table):>4}  complete and no faults {sum(sum(bad(t[i], t[i + 2])) == 0 for t in table)}")
        # Vias and length compare only where both did the whole job.
        both = [t for t in table if sum(bad(t[1], t[3])) == sum(bad(t[2], t[4])) == 0]
        if both:
            v = [sum(t[i]["vias"] for t in both) for i in (1, 2)]
            m = [t[1]["length_mm"] / t[2]["length_mm"] for t in both]
            fewer = sum(t[1]["vias"] < t[2]["vias"] for t in both)
            more = sum(t[1]["vias"] > t[2]["vias"] for t in both)
            sp = [t[0]["fr"]["seconds"] / max(t[5], 0.01) for t in both]
            print(f"  both complete: {len(both)} boards; vias {v[0]} / {v[1]} (Sigil fewer on {fewer}, more on {more}); "
                  f"length ratio median {statistics.median(m):.3f}, worst {max(m):.3f}; speed-up median {statistics.median(sp):.1f}x")
        rough = [t for t in table if t[0].get("approximated", (0,))[0]]
        print(f"  boards with pads that Sigil only covers with a rectangle: {len(rough)}")
        print(f"  hit the time limit: Sigil {sum(t[6] for t in table)}, Freerouting {sum(t[0]['fr']['limit'] for t in table)}")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("dir")
    p.add_argument("--jar", type=Path, required=True)
    p.add_argument("--config", type=Path, required=True)
    p.add_argument("--java", default="java")
    p.add_argument("--sigil", type=Path, default=Path("target/release/sigil"))
    p.add_argument("-o", "--output", type=Path, required=True)
    p.add_argument("--limit", type=int, default=120, help="seconds per board and router")
    p.add_argument("--passes", type=int, default=40)
    p.add_argument("--jobs", type=int, default=4)
    p.add_argument("--min-pins", type=int, default=40)
    p.add_argument("--max-pins", type=int, default=1000)
    p.add_argument("--step", type=int, default=2)
    p.add_argument("--offset", type=int, default=0)
    p.add_argument("--report", action="store_true", help="judge the results in OUT again, route nothing")
    p.add_argument("--list", action="store_true", help="only print how many boards are picked")
    a = p.parse_args()
    if a.report:
        rows = [json.loads(line) for line in (a.output / "results.jsonl").read_text().splitlines()]
        judge(rows, a)
        return report(rows)
    todo = pick(a)
    print(f"{len(todo)} boards", flush=True)
    if a.list:
        return
    a.output.mkdir(parents=True, exist_ok=True)
    with ThreadPoolExecutor(a.jobs) as pool:
        fr = list(pool.map(lambda f: freerouting(f, a), todo))
        print("Freerouting done", flush=True)
        si = list(pool.map(lambda x: sigil(x[0], x[1]["ses"], a), zip(todo, fr)))
    rows = [{"board": f.stem, "set": which_set(f.stem), "fr": r, "sigil": s} for f, r, s in zip(todo, fr, si)]
    (a.output / "results.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows))
    judge(rows, a)
    report(rows)


if __name__ == "__main__":
    main()
