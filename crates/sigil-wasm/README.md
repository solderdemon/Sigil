# @sigil/sigil-wasm

WebAssembly build of the [Sigil](../../README.md) PCB autorouter. Routes on
the CPU by default; a WebGPU backend is available but slower today.

```js
import init, { version, gpuAvailable, routeJson } from "@sigil/sigil-wasm";

await init();
console.log(version(), await gpuAvailable());
const routedBoardJson = await routeJson(boardJson, JSON.stringify({ backend: "auto" }));
```

`routeJson(board, options?)` — `board` is Sigil JSON (see `examples/boards`), options:
`{ backend: "auto" | "cpu" | "gpu", pitchMm?: number, viaCost?: number }`.
`"auto"` (default) is the fastest backend, today the CPU; `"gpu"` rejects if WebGPU is not
usable. Both give the same routes. Routing runs on the calling thread: use a Web Worker.
Returns the board with `tracks` and `vias` filled in. Rejects with an `Error` on bad input.
Tracks and vias already on the board are kept and routed around; clear them to route from
scratch. Optional `keepouts`: `[{ outline: [{x, y}], holes?, grow?, layers?, tracks?, vias? }]`
(nm; no `layers` = all, `tracks` / `vias` default to `true` = not allowed there).

`dsnToJson(dsnText)` — Specctra DSN (what KiCad exports for Freerouting) → board JSON.
`boardToSes(boardJson)` — routed board → Specctra session text (KiCad: File → Import → Specctra Session).
`drcJson(boardJson)` — clearance + connectivity check on the real copper shapes:
`{ violations: [{ kinds, layer, nets, at, gap, required }], unconnected, incomplete_nets }`
(lengths in nm, `gap <= 0` = short).

Build: `scripts/build-wasm.sh` from the repo root.
