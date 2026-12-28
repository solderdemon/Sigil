# @sigil/sigil-wasm

WebAssembly build of the [Sigil](../../README.md) PCB autorouter, for web pages. Routes on the CPU by default; a WebGPU backend is
available but slower today.

## Build

The package is not on npm yet. Build it from the root of the repository, with [wasm-pack](https://rustwasm.github.io/wasm-pack/) installed:

```bash
scripts/build-wasm.sh      # → crates/sigil-wasm/pkg
```

## Use

```js
import init, { version, gpuAvailable, routeJson } from "@sigil/sigil-wasm";

await init();
console.log(version(), await gpuAvailable());
const routedBoardJson = await routeJson(boardJson, JSON.stringify({ backend: "auto" }));
```

## `routeJson(board, options?, onProgress?)`

`board` is Sigil JSON (see `examples/boards`), options (all optional):
`{ backend: "auto" | "cpu" | "gpu", pitchMm, viaCost, pushPasses, seed, attempts, timeLimitMs }`.
`"auto"` (default) is the fastest backend, today the CPU; `"gpu"` rejects if WebGPU is not
usable. Both give the same routes. Routing runs on the calling thread: use a Web Worker.
Returns the board with `tracks` and `vias` filled in. Rejects with an `Error` on bad input.
Tracks and vias already on the board are kept and routed around; clear them to route from
scratch. Optional `keepouts`: `[{ outline: [{x, y}], holes?, grow?, layers?, tracks?, vias? }]`
(nm; no `layers` = all, `tracks` / `vias` default to `true` = not allowed there).

`onProgress(json)` is called often with `{ attempt, attempts, stage, pass, done, total, open, conflicts, vias }`. Return `false` to
end the route with what is there by then: without faults, but maybe incomplete. As routing blocks its thread, a worker
cannot receive a message meanwhile: to cancel from outside, read a flag in a `SharedArrayBuffer` there, or use `timeLimitMs`.

## Other functions

- `dsnToJson(dsnText)`: Specctra DSN (what KiCad exports for Freerouting) → board JSON.
- `boardToSes(boardJson)`: routed board → Specctra session text (KiCad: File → Import → Specctra Session).
- `drcJson(boardJson)`: clearance + connectivity check on the real copper shapes:
  `{ violations: [{ kinds, layer, nets, at, gap, required }], unconnected, incomplete_nets }`
  (lengths in nm, `gap <= 0` = short).

The package has TypeScript types for all of these.
