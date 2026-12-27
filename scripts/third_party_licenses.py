#!/usr/bin/env python3
"""Collect the licences of all crates that are linked into the `sigil` binary, for all systems.

    third_party_licenses.py -o THIRD-PARTY-LICENSES.txt

MIT, BSD, ISC and Apache ask for their text to go along with a binary. It is taken from the sources of the
crates as cargo has them; a crate without such a file is listed with what its Cargo.toml says.
"""

import argparse
import json
import re
import subprocess
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FILES = re.compile(r"^(licen[cs]e|copying|copyright|notice|unlicense)", re.I)


def cargo(*args):
    return subprocess.run(["cargo", *args], cwd=ROOT, check=True, capture_output=True, encoding="utf-8").stdout


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("-o", "--output", type=Path, required=True)
    args = parser.parse_args()

    packages = {(p["name"], p["version"]): p for p in json.loads(cargo("metadata", "--format-version", "1", "--locked"))["packages"]}
    tree = cargo("tree", "--locked", "-p", "sigil-cli", "-e", "normal", "--target", "all", "--prefix", "none", "--format", "{p}")
    linked = sorted({tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()})

    crates, texts, without = [], defaultdict(list), []
    for name, version in linked:
        package = packages[name, version.lstrip("v")]
        if package["source"] is None:
            continue  # Sigil itself
        crate = f"{name} {version.lstrip('v')}"
        crates.append(f"{crate}: {package['license'] or 'see its files'}")
        files = sorted(f for f in Path(package["manifest_path"]).parent.iterdir() if f.is_file() and FILES.match(f.name))
        for file in files:
            texts[file.read_text(encoding="utf-8", errors="replace").strip()].append(crate)
        if not files:
            without.append(f"{crate}: {package['license']}, {package['repository'] or 'no repository'}, by {', '.join(package['authors']) or 'its authors'}")

    line = "\n" + "=" * 80 + "\n"
    out = [
        "Sigil contains code of these projects, under their own licences.\n\n" + "\n".join(crates)
        + "\n\nand the Rust standard library: MIT OR Apache-2.0, https://github.com/rust-lang/rust, by The Rust Project Contributors."
    ]
    if without:
        out.append("These come without a file of the licence. The texts of MIT and Apache-2.0 are among those below.\n\n" + "\n".join(without))
    out += [f"{', '.join(names)}\n\n{text}" for text, names in sorted(texts.items(), key=lambda t: t[1])]
    args.output.write_text(line.join(out) + "\n", encoding="utf-8")
    print(f"{args.output}: {len(crates)} crates, {len(texts)} texts, {len(without)} crates without one")


if __name__ == "__main__":
    main()
