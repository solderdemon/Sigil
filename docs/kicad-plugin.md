# The KiCad plugin

A button in the PCB editor that routes the open connections of the board. Sigil runs on your computer; nothing is uploaded, and nothing else has to
be installed.

## Install

1. Download `sigil-kicad-plugin.zip` from the [releases page](https://github.com/solderdemon/Sigil/releases). Do not unpack it.
2. In KiCad's main window: **Plugin and Content Manager → Install from File…**, and pick the file.
3. Open a board in the PCB editor. The Sigil button is in the toolbar, and under **Tools → External Plugins → Route with Sigil**.

| System | State |
|---|---|
| KiCad 10 on macOS (Apple silicon) | Tested |
| macOS on Intel, Windows and Linux on x86-64 | In the package, not tried in KiCad yet |
| KiCad 8 and 9 | Should work, not tried yet |
| Windows and Linux on ARM | Not in the package |

If you try one that is not tested, please [say how it went](https://github.com/solderdemon/Sigil/issues).

## Before you route

- **Close the outline** on `Edge.Cuts`. Sigil does not start without one.
- **Set the rules** in Board Setup: clearances, net classes, track widths, vias and the distance to the board edge. Sigil takes them from the project.
- **Lay the critical tracks by hand**: differential pairs, antennas, switching supplies, whatever has to run in a certain way. Sigil leaves all tracks
  and vias alone that are there, and routes around them.
- **Draw the zones.** Sigil uses full zones on inner layers as planes and connects their nets with vias.

## Route

Press the button, choose after how many minutes to stop at the latest (two by default), and press **Route**. While it works you see how many
connections are open and how many vias there are.

- **Stop and keep** ends the route early and puts what is done on the board.
- **Cancel** leaves the board as it was.
- One **Undo** takes back the whole route.

At the end the zones are filled again. Then run the design rules checker, as with any router.

If connections stay open, more time can help, and so can more room: a narrower track or clearance, a smaller via, or parts further apart.

## Route a selection

> [!NOTE]
> New after 0.2.1. Until the next release, [build the plugin yourself](#build-the-package) to use it.

Select footprints, pads, groups or tracks before you press the button. Sigil then offers to route only the connections that end there.

Do this for what has to come first, not chip after chip: what is routed stays where it is, and the rest may not find a way that it would have found
for the whole board at once. New tracks can also cut through zones on the outer layers; the plugin says how many other connections are open because of
that.

## What it does not do

- Custom rules (`.kicad_dru`) are not read. The design rules checker does read them, so it shows where they are broken.
- Differential pairs are routed like any two nets, and there is no length matching.
- No blind or buried vias and no microvias.
- It does not move or remove tracks that are there.
- Very dense boards are not completed, see the [benchmarks](benchmarks.md).

## When something goes wrong

| Message | What to do |
|---|---|
| "The outline of the board on Edge.Cuts is missing or not closed." | The design rules checker shows where the gap is |
| "There is no Sigil for this computer yet" | The package has no binary for this system. [Build one](cli.md#build-from-source) and set `SIGIL_BIN` to its path |
| Anything else | [Open an issue](https://github.com/solderdemon/Sigil/issues/new/choose), with the board if you can share it |

## Build the package

```bash
cargo build --release -p sigil-cli
python3 scripts/build_kicad_plugin.py -o sigil-kicad-plugin.zip macos-arm64=target/release/sigil
```

Put the name of your system in place of `macos-arm64`: `macos-x86_64`, `windows-x86_64` or `linux-x86_64`. Then install the file as above.
How the plugin talks to the router is in [ADR-0025](adr/0025-the-kicad-plugin.md).
