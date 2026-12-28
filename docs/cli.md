# Command line

Binaries for macOS, Windows and Linux are on the [releases page](https://github.com/solderdemon/Sigil/releases).

- They are not signed. On macOS, run `xattr -d com.apple.quarantine sigil` once after a download with the browser.
- The one for Windows has no GPU backend. That costs nothing today: the CPU is faster.

## Build from source

With [Rust](https://rustup.rs):

```bash
git clone https://github.com/solderdemon/Sigil.git
cd Sigil
cargo build --release -p sigil-cli      # → target/release/sigil
```

## Commands

| Command | What it does |
|---|---|
| `sigil route BOARD` | Routes a board and writes the result |
| `sigil drc BOARD` | Checks clearances on the real copper shapes, and connectivity |
| `sigil bench BOARD` | Routes a board and prints timings and quality as JSON |
| `sigil info BOARD` | Prints a summary of a board |
| `sigil intent BOARD` | Prints what each net is for, guessed from the names |
| `sigil gpu-info` | Shows which GPU would be used |

`sigil COMMAND --help` lists every option.

## Boards

| Input | `route` writes |
|---|---|
| `.kicad_pcb` (KiCad 6 to 10) | `BOARD.routed.kicad_pcb`: a copy of the board with the new tracks and vias |
| `.dsn` (Specctra, from KiCad or EasyEDA) | `BOARD.ses`, for **File → Import → Specctra Session** in KiCad |
| `.json` ([Sigil's own format](../crates/sigil-wasm/README.md)) | `BOARD.routed.json` |

`-o FILE` picks another name. Use the `.kicad_pcb` if you have it, with its `.kicad_pro` next to it: a DSN leaves rules out.

## Examples

```bash
# a KiCad board, with all rules of the board and its project
sigil route board.kicad_pcb -o routed.kicad_pcb

# a DSN, as for Freerouting
sigil route examples/boards/solderdemon/z80.dsn

# a DSN, with the rules that it leaves out taken from the KiCad board
sigil route board.dsn --kicad-board board.kicad_pcb

# only two nets (new after 0.2.1)
sigil route board.kicad_pcb --net SDA --net SCL

# ten tries with other net orders, the best one counts
sigil route board.kicad_pcb --attempts 10

# compare with the result of another router
sigil bench examples/boards/solderdemon/z80.dsn --reference examples/boards/solderdemon/z80.freerouting.ses

# check a session of any router
sigil drc examples/boards/solderdemon/z80.dsn --ses examples/boards/solderdemon/z80.freerouting.ses
```

## Options that matter most

| Option | Default | What it does |
|---|---|---|
| `--time-limit SECONDS` | none | Stops with what is routed by then |
| `-a`, `--attempts N` | 1 | Routes N times and keeps the best clean result |
| `--seed N` | 0 | Another order of the nets, so another result |
| `-t`, `--threads N` | all cores | Threads of one route. The result does not depend on it |
| `--cleanup-via-cost N` | 100 | Higher: fewer vias and longer tracks |
| `--pitch-mm MM` | from the rules | Grid pitch. Finer can help between small pins, and takes longer |
| `--edge-clearance-mm MM` | 0.3, or from the board | Copper to board edge, which a DSN does not say |
| `--plane-layer LAYER` | none | Treats a layer as a power or ground plane |
| `--intent auto` | off | Wider supplies, and differential pairs side by side, by the names of the nets (a prototype) |
| `-b`, `--backend` | `auto` | `cpu` or `gpu`. `auto` is the CPU today |

With a time limit the result depends on the speed of the computer. Without one, the same board, options and version always give the same copper.

## For programs

`sigil route --remote` prints progress and the new copper as JSON on stdout, one object per line; a line on stdin, or its end, stops the route. This is
what the KiCad plugin uses. `--pads FILE` routes only the connections that end at the listed pads.
See [ADR-0025](adr/0025-the-kicad-plugin.md) and [ADR-0026](adr/0026-routing-a-selection.md).
