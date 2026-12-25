#!/usr/bin/env python3
"""Route the same third-party boards with Freerouting and Sigil and judge both alike: Sigil's DRC,
with faults at pads checked again against the real pad outlines (`exact_pads.py`).

    scripts/compare_freerouting.py DIR --jar freerouting-2.6.0.jar \
        --config freerouting-2.6.0.json -o OUT --budget 240

The boards are picked by size only, never by result: one per family, without copper of their
own. They come in a fixed random order, so that the first ones are a fair sample too. Both
routers get the same time limit and the same number of cores. As in `corpus.py`, holdout boards
show up in the totals only.

Every board is saved when it is done. `--budget` starts no new board after so many seconds; the
same command goes on where the last one stopped. `--report` only prints what is there.

Freerouting runs once, Sigil with every seed of `--seeds`; a board counts
with the mean of its seeds. Open connections of Freerouting are the lower of its own count and
ours, as ours can be too high on boards with planes.

`--config` is a complete Freerouting settings file of the same version (2.4 fails on a partial one).
Freerouting writes one at its first start; switch analytics and telemetry off in it.
"""

import argparse
import hashlib
import json
import os
import re
import statistics
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Lock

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
    return sorted((f for _, f in found.values()), key=lambda f: hashlib.sha256(f.stem.encode()).digest())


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
           f"-Duser.home={d}", "-jar", str(a.jar.resolve()), "-de", str(f.resolve()),
           "-do", str(ses), "-mt", "1", "-dct", "1", "-da", "-mp", str(a.passes)]  # fmt: skip
    env = dict(os.environ, XDG_CONFIG_HOME=str(d / "config"), XDG_DATA_HOME=str(d / "data"))
    t = time.time()
    with (d / "log").open("w") as log:
        try:
            subprocess.run(cmd, cwd=d, env=env, stdout=log, stderr=log, timeout=a.limit + 30)
        except subprocess.TimeoutExpired:
            pass
    return {"wall": round(time.time() - t, 1), "ses": str(ses) if ses.exists() else None} | read_log(d / "log")


def read_log(path):
    """What Freerouting says itself: seconds without the start of Java, seconds until its router
    was done (before the optimizer), open connections at the end."""
    log = path.read_text(errors="replace")
    number = lambda pattern: next((float(x) for x in reversed(re.findall(pattern, log))), None)  # noqa: E731
    return {
        "seconds": number(r"elapsed: ([\d.]+) seconds"),
        "routed_after": number(r"Auto-routing stage completed.*?completed in ([\d.]+) seconds"),
        "open": number(r"final score: [\d.]+ \((\d+) unrouted"),
        "limit": "TIMED_OUT" in log or "with timeout" in log,
    }


def sigil(f, ses, seed, a):
    cmd = [str(a.sigil), "bench", str(f), "--threads", str(CORES), "--time-limit", str(a.limit), "--seed", str(seed)]
    p = subprocess.run(cmd + (["--reference", ses] if ses else []), capture_output=True, text=True)
    if p.returncode:
        return {"error": (p.stderr.strip().splitlines() or ["?"])[-1][:200]}
    return json.loads(p.stdout)


def one(f, a):
    fr = freerouting(f, a)
    r = {"board": f.stem, "set": which_set(f.stem), "fr": fr}
    r["sigil"] = [sigil(f, fr["ses"], s, a) for s in range(a.seeds)]
    if fr["ses"]:
        r["approximated"] = approximated(f)
        # Sigil's own count stays as its DRC reports it: at worst too high.
        r["fr_faults"] = real_faults(a.sigil, f, fr["ses"])
    return r


def added(result, before, kind):
    return max(0, result[kind] - before[kind])


def compact(r):
    """The numbers of both routers for one board: (Sigil, Freerouting). Faults are clearance
    faults and shorts that the router added; errors by Sigil's own rules (edge, drills, ...) are
    kept apart, as a DSN does not tell Freerouting about them."""
    runs, fr = r["sigil"], r["fr"]
    mean = lambda get: statistics.mean(get(x) for x in runs)  # noqa: E731
    ref, before = runs[0]["reference"]["result"], runs[0]["input"]
    ours = {
        "open": mean(lambda x: x["result"]["unconnected"]),
        "faults": mean(lambda x: added(x["result"], x["input"], "drc_violations")),
        "own": mean(lambda x: added(x["result"], x["input"], "drc_errors")),
        "vias": mean(lambda x: x["result"]["vias"]),
        "mm": mean(lambda x: x["result"]["length_mm"]),
        "s": mean(lambda x: x["seconds"]["route"]),
        "limit": any(x["router"]["stopped"] for x in runs),
    }
    exact = r["fr_faults"]
    theirs = {
        "open": ref["unconnected"] if fr["open"] is None else min(fr["open"], ref["unconnected"]),
        "faults": exact[0] + exact[2],
        "own": added(ref, before, "drc_errors"),
        "vias": ref["vias"],
        "mm": ref["length_mm"],
        "s": fr["seconds"] or fr["wall"],
        "limit": fr["limit"] or fr["seconds"] is None,
    }
    return ours, theirs


def report(rows):
    bad = lambda x: x["open"] + x["faults"]  # noqa: E731
    for s in ("dev", "holdout", "all"):
        part = [r for r in rows if s in ("all", r["set"])]
        ok = [r for r in part if r["fr"]["ses"] and not any("error" in x for x in r["sigil"])]
        print(f"\n== {s}: {len(part)} boards, {len(ok)} with a result of both")
        if not ok:
            continue
        table = [(r, *compact(r)) for r in ok]
        if s == "dev":
            print(f"{'board':32} {'open S/F':>11} {'faults S/F':>11} {'own-rule S/F':>12} {'vias S/F':>11} {'mm S/F':>13} {'s S/F (* limit)':>16}")
            for r, x, y in table:
                star = lambda z: "*" if z["limit"] else ""  # noqa: E731
                print(f"{r['board'][:32]:32} {x['open']:>5.1f}/{y['open']:<5.0f} {x['faults']:>5.1f}/{y['faults']:<5.0f} {x['own']:>6.1f}/{y['own']:<5.0f} "
                      f"{x['vias']:>6.1f}/{y['vias']:<4} {x['mm']:>6.0f}/{y['mm']:<6.0f} {x['s']:>7.1f}{star(x)}/{y['s']:.0f}{star(y)}")
        for name, group in (("all", table), ("nobody at the limit", [t for t in table if not (t[1]["limit"] or t[2]["limit"])])):
            wins, loss = sum(bad(x) < bad(y) for _, x, y in group), sum(bad(x) > bad(y) for _, x, y in group)
            print(f"  open+faults, {name}: Sigil better {wins}, worse {loss}, equal {len(group) - wins - loss}; "
                  f"complete without faults {sum(bad(x) == 0 for _, x, _ in group)} / {sum(bad(y) == 0 for _, _, y in group)}")
        print(f"  own-rule errors {sum(x['own'] for _, x, _ in table):.1f} / {sum(y['own'] for *_, y in table)}; "
              f"at the time limit {sum(x['limit'] for _, x, _ in table)} / {sum(y['limit'] for *_, y in table)}")
        # Vias and length compare only where both did the whole job.
        both = [t for t in table if bad(t[1]) == bad(t[2]) == 0]
        if both:
            fewer, more = sum(x["vias"] < y["vias"] for _, x, y in both), sum(x["vias"] > y["vias"] for _, x, y in both)
            longer = [x["mm"] / y["mm"] for _, x, y in both]
            print(f"  both complete: {len(both)} boards; vias {sum(x['vias'] for _, x, _ in both):.0f} / {sum(y['vias'] for *_, y in both)} "
                  f"(fewer on {fewer}, more on {more}); length median {statistics.median(longer):.3f}, best {min(longer):.3f}, worst {max(longer):.3f}")
        speed = [y["s"] / max(x["s"], 0.01) for _, x, y in table]
        route = [r["fr"]["routed_after"] / max(x["s"], 0.01) for r, x, _ in table if r["fr"].get("routed_after")]
        print(f"  speed-up median {statistics.median(speed):.1f}x, slower on {sum(v < 1 for v in speed)}; "
              + (f"against Freerouting without its optimizer {statistics.median(route):.1f}x, slower on {sum(v < 1 for v in route)}" if route else ""))


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("dir")
    p.add_argument("--jar", type=Path)
    p.add_argument("--config", type=Path)
    p.add_argument("--java", default="java")
    p.add_argument("--sigil", type=Path, default=Path("target/release/sigil"))
    p.add_argument("-o", "--output", type=Path, required=True)
    p.add_argument("--limit", type=int, default=120, help="seconds per run")
    p.add_argument("--passes", type=int, default=9999, help="of Freerouting; it stops by itself when it gains nothing")
    p.add_argument("--seeds", type=int, default=2, help="runs of Sigil per board")
    p.add_argument("--jobs", type=int, default=2, help=f"boards at the same time, {CORES} cores each")
    p.add_argument("--budget", type=float, default=240, help="start no new board after so many seconds")
    p.add_argument("--min-pins", type=int, default=40)
    p.add_argument("--max-pins", type=int, default=1000)
    p.add_argument("--report", action="store_true", help="print the results in OUT, route nothing")
    a = p.parse_args()
    out = a.output / "results.jsonl"
    rows = [json.loads(line) for line in out.read_text().splitlines()] if out.exists() else []
    if a.report:
        return report(rows)
    if not (a.jar and a.config):
        p.error("--jar and --config are needed to route")
    a.output.mkdir(parents=True, exist_ok=True)
    done = {r["board"] for r in rows}
    picked = pick(a)
    todo = [f for f in picked if f.stem not in done]
    start, lock = time.time(), Lock()

    def work(f):
        if time.time() - start > a.budget:
            return
        r = one(f, a)
        with lock, out.open("a") as file:
            file.write(json.dumps(r) + "\n")
            rows.append(r)

    with ThreadPoolExecutor(a.jobs) as pool:
        list(pool.map(work, todo))
    print(f"{len(rows)} of {len(picked)} boards done, {time.time() - start:.0f} s")
    report(rows)


if __name__ == "__main__":
    main()
