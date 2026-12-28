#!/usr/bin/env python3
"""Draw the chart in the README from the table in docs/benchmarks.md.

    scripts/results_chart.py        # writes assets/results-chart.svg

One picture for light and dark pages, on its own background: GitHub does not reliably pick a dark version.
"""

import re
from html import escape
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
THEME = {"page": "#0d1117", "ink": "#efefef", "quiet": "#9c9c9c", "grid": "#262c36", "axis": "#474747", "colors": ("#338ced", "#e76624")}
WIDTH, LEFT, RIGHT, TOP = 860, 232, 60, 88
ROW, BAR = 30, 9
PAD = 20


def boards():
    for line in (ROOT / "docs" / "benchmarks.md").read_text(encoding="utf-8").splitlines():
        cells = [c.strip() for c in line.strip("|").split("|")]
        if len(cells) == 7 and re.fullmatch(r"\d+ / \d+", cells[2]):
            total = int(cells[1])
            yield cells[0], [100 * int(n) / total for n in cells[2].split(" / ")]


def bar(x, y, w, color):
    """Square at the baseline, round at the end."""
    r = min(4, w / 2, BAR / 2)
    return (
        f'<path fill="{color}" d="M{x} {y}h{w - r:.1f}a{r:.1f} {r:.1f} 0 0 1 {r:.1f} {r:.1f}v{BAR - 2 * r:.1f}'
        f'a{r:.1f} {r:.1f} 0 0 1 -{r:.1f} {r:.1f}h-{w - r:.1f}z"/>'
    )


def percent(v):
    return "0" if v == 0 else f"{v:.1f} %" if v < 10 else f"{v:.0f} %"


def chart(rows, theme):
    height = TOP + ROW * len(rows) + 30
    scale = (WIDTH - LEFT - RIGHT) / 40
    bottom = TOP + ROW * len(rows)
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{-PAD} {-PAD} {WIDTH + 2 * PAD} {height + 2 * PAD}" role="img" '
        'font-family="system-ui, -apple-system, Segoe UI, Helvetica, Arial, sans-serif" font-size="13">',
        "<title>Connections left open after two minutes, in percent, Sigil and Freerouting on 16 boards</title>",
        f'<rect x="{0.5 - PAD}" y="{0.5 - PAD}" width="{WIDTH + 2 * PAD - 1}" height="{height + 2 * PAD - 1}" rx="8" '
        f'fill="{theme["page"]}" stroke="{theme["axis"]}"/>',
        f'<text x="0" y="20" font-size="17" font-weight="600" fill="{theme["ink"]}">Connections left open after two minutes</text>',
        f'<text x="0" y="41" fill="{theme["quiet"]}">Share of all connections of the board, counted by KiCad. Less is better, 0 is a complete board.</text>',
    ]
    for x, name, color in ((0, "Sigil 0.2.1", theme["colors"][0]), (104, "Freerouting 2.6.0", theme["colors"][1])):
        out.append(f'<rect x="{x}" y="58" width="11" height="11" rx="3" fill="{color}"/>')
        out.append(f'<text x="{x + 17}" y="68" fill="{theme["ink"]}">{name}</text>')
    for tick in range(0, 41, 10):
        x = LEFT + tick * scale
        out.append(f'<path stroke="{theme["grid" if tick else "axis"]}" d="M{x:.1f} {TOP}V{bottom}"/>')
        out.append(f'<text x="{x:.1f}" y="{bottom + 19}" text-anchor="middle" font-size="12" fill="{theme["quiet"]}">{tick} %</text>')
    for i, (name, values) in enumerate(rows):
        y = TOP + ROW * i + (ROW - 2 * BAR - 2) / 2
        out.append(f'<text x="{LEFT - 12}" y="{y + BAR + 5.5}" text-anchor="end" fill="{theme["ink"]}">{escape(name)}</text>')
        for k, v in enumerate(values):
            top = y + k * (BAR + 2)
            if v:
                out.append(bar(LEFT, top, max(v * scale, 2), theme["colors"][k]))
            out.append(f'<text x="{LEFT + v * scale + 6:.1f}" y="{top + 8.3}" font-size="10.5" fill="{theme["quiet"]}">{percent(v)}</text>')
    return "\n".join([*out, "</svg>", ""])


def main():
    rows = sorted(boards(), key=lambda b: -b[1][1])
    (ROOT / "assets" / "results-chart.svg").write_text(chart(rows, THEME), encoding="utf-8")


if __name__ == "__main__":
    main()
