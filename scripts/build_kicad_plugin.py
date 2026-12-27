#!/usr/bin/env python3
"""Pack the KiCad plugin for "Install from File…" in KiCad's plugin manager.

    build_kicad_plugin.py -o sigil-kicad-plugin.zip macos-arm64=target/release/sigil windows-x86_64=…/sigil.exe

Each argument is a system and the `sigil` for it. The version is that of the workspace.
"""

import argparse
import json
import re
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PLUGIN = ROOT / "plugins" / "kicad"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("binaries", nargs="+", metavar="SYSTEM=PATH")
    parser.add_argument("-o", "--output", type=Path, default=Path("sigil-kicad-plugin.zip"))
    parser.add_argument("--licenses", type=Path, help="file of third_party_licenses.py; needed to pass the package on")
    args = parser.parse_args()

    version = re.search(r'^version = "([\d.]+)"', (ROOT / "Cargo.toml").read_text(), re.M).group(1)
    metadata = json.loads((PLUGIN / "metadata.json").read_text().replace('"VERSION"', f'"{version}"'))
    binaries = dict(b.split("=", 1) for b in args.binaries)
    systems = {name.split("-")[0] for name in binaries}
    metadata["versions"][0]["platforms"] = sorted(systems)

    with zipfile.ZipFile(args.output, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("metadata.json", json.dumps(metadata, indent=2))
        for folder in ("plugins", "resources"):
            for path in sorted((PLUGIN / folder).iterdir()):
                if path.suffix in (".py", ".png"):
                    z.write(path, f"{folder}/{path.name}")
        for name, path in binaries.items():
            file = "sigil.exe" if name.startswith("windows") else "sigil"
            z.write(path, f"plugins/bin/{name}/{file}")
        for path in ("LICENSE-MIT", "LICENSE-APACHE"):
            z.write(ROOT / path, f"plugins/{path}")
        if args.licenses:
            z.write(args.licenses, "plugins/THIRD-PARTY-LICENSES.txt")
    print(f"{args.output}: Sigil {version} for {', '.join(binaries)}, {args.output.stat().st_size / 1e6:.1f} MB")


if __name__ == "__main__":
    main()
