// Minimal board viewer. Plain JS, no build step — a real UI framework is a ROADMAP item.
const invoke = window.__TAURI__?.core?.invoke;
const $ = (id) => document.getElementById(id);
const LAYER_COLORS = ["#e5484d", "#f5a524", "#3e9bff", "#30a46c", "#a463f2", "#e0e0e0"];
const STAGES = {
  negotiation: "Routing",
  salvage: "Connecting the rest",
  cleanup: "Cleaning up",
  pushing: "Removing vias",
};
let board = null;
let opened = null; // The board as it was opened, as JSON: every route starts from it.
const visibleLayers = new Set();
const visibleItems = { pads: true, vias: true, planes: true };
const view = { scale: 0, fitScale: 0, ox: 0, oy: 0, fitted: true };
let lastCanvasSize = { w: 0, h: 0 };
let rafId = 0;

function scheduleDraw() {
  if (!rafId) {
    rafId = requestAnimationFrame(() => {
      rafId = 0;
      draw();
    });
  }
}

function boardBox() {
  const o = board.outline;
  return {
    minX: o.min.x,
    minY: o.min.y,
    w: Math.max(o.max.x - o.min.x, 1),
    h: Math.max(o.max.y - o.min.y, 1),
  };
}

function canvasPixelSize() {
  const c = $("view");
  const dpr = window.devicePixelRatio || 1;
  return { w: Math.max(Math.round(c.clientWidth * dpr), 1), h: Math.max(Math.round(c.clientHeight * dpr), 1), dpr };
}

function computeFitScale(cw, ch) {
  const b = boardBox();
  return Math.min(cw / b.w, ch / b.h) * 0.92;
}

function updateZoomLabel() {
  if (!board || !view.fitScale) return;
  const pct = Math.round((view.scale / view.fitScale) * 100);
  $("zoom-fit").textContent = `${pct}%`;
}

function fitView() {
  if (!board) return;
  const { w: cw, h: ch } = canvasPixelSize();
  const b = boardBox();
  const s = computeFitScale(cw, ch);
  view.fitScale = s;
  view.scale = s;
  view.ox = (cw - b.w * s) / 2 - b.minX * s;
  view.oy = (ch - b.h * s) / 2 - b.minY * s;
  view.fitted = true;
  lastCanvasSize = { w: cw, h: ch };
  updateZoomLabel();
  scheduleDraw();
}

function zoomAt(sx, sy, factor) {
  if (!board || !view.fitScale) return;
  const minScale = view.fitScale * 0.25;
  const maxScale = view.fitScale * 100;
  const next = Math.min(maxScale, Math.max(minScale, view.scale * factor));
  const applied = next / view.scale;
  if (applied === 1) return;
  view.ox = sx - (sx - view.ox) * applied;
  view.oy = sy - (sy - view.oy) * applied;
  view.scale = next;
  view.fitted = false;
  updateZoomLabel();
  scheduleDraw();
}

function buildLayerPanel() {
  const layerList = $("layer-list");
  const itemList = $("item-list");
  layerList.replaceChildren();
  itemList.replaceChildren();
  visibleLayers.clear();

  for (const layer of board.layers || []) {
    visibleLayers.add(layer.id);
    const row = document.createElement("label");
    row.className = "layer-row";
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.checked = true;
    cb.dataset.layerId = String(layer.id);
    cb.addEventListener("change", () => {
      if (cb.checked) visibleLayers.add(layer.id);
      else visibleLayers.delete(layer.id);
      scheduleDraw();
    });
    const swatch = document.createElement("span");
    swatch.className = "swatch";
    swatch.style.background = LAYER_COLORS[layer.id % LAYER_COLORS.length];
    const name = document.createElement("span");
    name.className = "layer-name";
    name.textContent = layer.name;
    row.append(cb, swatch, name);
    if (layer.kind === "plane") {
      const tag = document.createElement("span");
      tag.className = "layer-tag";
      tag.textContent = "plane";
      row.append(tag);
    }
    layerList.append(row);
  }

  const extras = [
    ["pads", "Pads", "#c9a227"],
    ["vias", "Vias", "#d0d0d0"],
  ];
  if (board.planes?.length) extras.push(["planes", "Planes", "#6c8ebf"]);
  for (const [key, label, color] of extras) {
    visibleItems[key] = true;
    const row = document.createElement("label");
    row.className = "layer-row";
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.checked = true;
    cb.addEventListener("change", () => {
      visibleItems[key] = cb.checked;
      scheduleDraw();
    });
    const swatch = document.createElement("span");
    swatch.className = "swatch";
    swatch.style.background = color;
    const name = document.createElement("span");
    name.className = "layer-name";
    name.textContent = label;
    row.append(cb, swatch, name);
    itemList.append(row);
  }

  $("layers").hidden = false;
  $("zoom-bar").hidden = false;
}

function setAllLayers(on) {
  if (!board) return;
  visibleLayers.clear();
  for (const cb of $("layer-list").querySelectorAll("input[type=checkbox]")) {
    cb.checked = on;
    if (on) visibleLayers.add(Number(cb.dataset.layerId));
  }
  scheduleDraw();
}

$("layers-all").addEventListener("click", () => setAllLayers(true));
$("layers-none").addEventListener("click", () => setAllLayers(false));
$("zoom-fit").addEventListener("click", fitView);
$("zoom-in").addEventListener("click", () => {
  const { w, h } = canvasPixelSize();
  zoomAt(w / 2, h / 2, 1.35);
});
$("zoom-out").addEventListener("click", () => {
  const { w, h } = canvasPixelSize();
  zoomAt(w / 2, h / 2, 1 / 1.35);
});

$("file").addEventListener("change", async (e) => {
  const f = e.target.files[0];
  if (!f) return;
  const text = await f.text();
  try {
    board = JSON.parse(invoke ? await invoke("import_board", { fileName: f.name, text }) : text);
  } catch (err) {
    $("status").textContent = `Error: ${err}`;
    return;
  }
  opened = JSON.stringify(board);
  $("route").disabled = !invoke;
  $("save").disabled = true;
  $("status").textContent = `${f.name}: ${board.layers.length} layers, ${board.nets.length} nets, ${board.pads.length} pads`;
  buildLayerPanel();
  fitView();
});

$("route").addEventListener("click", async () => {
  const start = performance.now();
  let update = null, stopping = false;
  const show = () => {
    const parts = [stopping ? "Stopping…" : update ? `${STAGES[update.stage] ?? update.stage}, pass ${update.pass + 1}` : "Starting…"];
    if (update) {
      if (update.attempts > 1) parts.unshift(`${update.completed}/${update.attempts} done`);
      if (update.open) parts.push(`${update.open} open`);
      if (update.conflicts) parts.push(`${update.conflicts} nets in conflict`);
      parts.push(`${update.vias} vias`);
      $("progress").value = update.total ? update.done / update.total : 0;
    }
    parts.push(`${Math.floor((performance.now() - start) / 1000)} s`);
    $("status").textContent = parts.join(" · ");
  };
  const onProgress = new window.__TAURI__.core.Channel();
  onProgress.onmessage = (u) => { update = u; if (timer) show(); };
  $("stop").onclick = () => {
    stopping = true;
    $("stop").disabled = true;
    show();
    invoke("stop_route");
  };
  const saveWas = $("save").disabled;
  setRouting(true);
  let timer = setInterval(show, 500);
  show();
  let message;
  try {
    const r = await invoke("route_board", {
      boardJson: opened,
      backend: $("backend").value,
      attempts: Number($("attempts").value),
      onProgress,
    });
    board = JSON.parse(r.boardJson);
    $("save").disabled = false;
    const bestOf = r.attempts > 1 ? ` · best of ${r.attempts}` : "";
    message = `${r.stopped ? "Stopped: " : ""}${r.routed}/${r.routed + r.failed} nets · ${r.tracks} tracks · ${r.vias} vias${bestOf} · ${r.backend.toUpperCase()} ${(r.millis / 1000).toFixed(1)} s`;
    scheduleDraw();
  } catch (err) {
    $("save").disabled = saveWas;
    message = `Error: ${err}`;
  } finally {
    clearInterval(timer);
    timer = null; // Updates that come late must not hide the result.
    setRouting(false);
  }
  $("status").textContent = message;
});

// One route at a time, and no other board while it runs.
function setRouting(on) {
  $("route").hidden = on;
  $("stop").hidden = !on;
  $("stop").disabled = false;
  $("progress").hidden = !on;
  $("progress").value = 0;
  $("file").disabled = on;
  $("backend").disabled = on;
  $("attempts").disabled = on;
  if (on) $("save").disabled = true;
}

// Download the session file; import it in KiCad via File → Import → Specctra Session.
$("save").addEventListener("click", async () => {
  const ses = await invoke("export_ses", { boardJson: JSON.stringify(board) });
  const a = document.createElement("a");
  a.href = URL.createObjectURL(new Blob([ses], { type: "text/plain" }));
  a.download = `${(board.name || "board").replace(/\.dsn$/, "")}.ses`;
  a.click();
  URL.revokeObjectURL(a.href);
});

function drawPoly(ctx, pts, X, Y) {
  if (!pts.length) return;
  ctx.moveTo(X(pts[0].x), Y(pts[0].y));
  for (let i = 1; i < pts.length; i++) ctx.lineTo(X(pts[i].x), Y(pts[i].y));
  ctx.closePath();
}

function draw() {
  const c = $("view"), ctx = c.getContext("2d");
  const { w: cw, h: ch, dpr } = canvasPixelSize();
  if (c.width !== cw || c.height !== ch) {
    c.width = cw;
    c.height = ch;
  }
  ctx.clearRect(0, 0, c.width, c.height);
  if (!board) return;
  if (!view.scale) {
    fitView();
    return;
  }

  const s = view.scale, ox = view.ox, oy = view.oy;
  const X = (v) => ox + v * s, Y = (v) => oy + v * s;

  // Copper planes (bottom to top), lightly tinted so tracks and pads stay clear.
  if (visibleItems.planes && board.planes?.length) {
    const planes = [...board.planes].sort((a, b) => b.layer - a.layer);
    ctx.globalAlpha = 0.14;
    for (const pl of planes) {
      if (!visibleLayers.has(pl.layer) || !pl.outline?.length) continue;
      ctx.fillStyle = LAYER_COLORS[pl.layer % LAYER_COLORS.length];
      ctx.beginPath();
      drawPoly(ctx, pl.outline, X, Y);
      for (const hole of pl.holes || []) drawPoly(ctx, hole, X, Y);
      ctx.fill("evenodd");
    }
    ctx.globalAlpha = 1;
  }

  // Board outline (polygon if present, else bounding box).
  ctx.strokeStyle = "#8a8f98";
  ctx.lineWidth = dpr;
  if (board.boundary?.length >= 3) {
    ctx.beginPath();
    drawPoly(ctx, board.boundary, X, Y);
    for (const b of board.extra_boundaries || []) {
      if (b.length >= 3) drawPoly(ctx, b, X, Y);
    }
    ctx.stroke();
  } else {
    const o = board.outline;
    ctx.strokeRect(X(o.min.x), Y(o.min.y), (o.max.x - o.min.x) * s, (o.max.y - o.min.y) * s);
  }

  // Bottom layers first so F.Cu ends up on top.
  const tracks = [...(board.tracks || [])].sort((a, b) => b.layer - a.layer);
  ctx.lineCap = "round";
  ctx.globalAlpha = 0.85;
  for (const t of tracks) {
    if (!visibleLayers.has(t.layer)) continue;
    ctx.strokeStyle = LAYER_COLORS[t.layer % LAYER_COLORS.length];
    ctx.lineWidth = Math.max(t.width * s, dpr);
    ctx.beginPath();
    ctx.moveTo(X(t.start.x), Y(t.start.y));
    ctx.lineTo(X(t.end.x), Y(t.end.y));
    ctx.stroke();
  }
  ctx.globalAlpha = 1;

  if (visibleItems.pads) {
    ctx.fillStyle = "#c9a227";
    for (const p of board.pads) {
      if (p.layers?.length && !p.layers.some((l) => visibleLayers.has(l))) continue;
      if (p.shape.circle) {
        ctx.beginPath();
        ctx.arc(X(p.at.x), Y(p.at.y), (p.shape.circle.d / 2) * s, 0, Math.PI * 2);
        ctx.fill();
      } else if (p.shape.round_rect) {
        const { w, h, r } = p.shape.round_rect;
        if (ctx.roundRect) {
          ctx.beginPath();
          ctx.roundRect(X(p.at.x - w / 2), Y(p.at.y - h / 2), w * s, h * s, r * s);
          ctx.fill();
        } else {
          ctx.fillRect(X(p.at.x - w / 2), Y(p.at.y - h / 2), w * s, h * s);
        }
      } else if (p.shape.rect) {
        const { w, h } = p.shape.rect;
        ctx.fillRect(X(p.at.x - w / 2), Y(p.at.y - h / 2), w * s, h * s);
      } else if (p.shape.polygon) {
        const { points, grow } = p.shape.polygon;
        ctx.beginPath();
        points.forEach((q, i) => {
          const [x, y] = [X(p.at.x + q.x), Y(p.at.y + q.y)];
          if (i) ctx.lineTo(x, y);
          else ctx.moveTo(x, y);
        });
        ctx.closePath();
        ctx.fill();
        if (grow) {
          // Round corners: the outline drawn as thick as the pad grows on both sides.
          ctx.strokeStyle = ctx.fillStyle;
          ctx.lineWidth = 2 * grow * s;
          ctx.lineJoin = "round";
          ctx.stroke();
        }
      }
    }
  }

  if (visibleItems.vias) {
    for (const v of board.vias || []) {
      ctx.fillStyle = "#d0d0d0";
      ctx.beginPath();
      ctx.arc(X(v.at.x), Y(v.at.y), (v.diameter / 2) * s, 0, Math.PI * 2);
      ctx.fill();
      ctx.fillStyle = "#10141a";
      ctx.beginPath();
      ctx.arc(X(v.at.x), Y(v.at.y), (v.drill / 2) * s, 0, Math.PI * 2);
      ctx.fill();
    }
  }
}

// Zoom (wheel / trackpad pinch) and drag pan on the canvas.
const canvas = $("view");
let drag = null;

canvas.addEventListener("wheel", (e) => {
  if (!board) return;
  e.preventDefault();
  const rect = canvas.getBoundingClientRect();
  const dpr = window.devicePixelRatio || 1;
  const sx = (e.clientX - rect.left) * dpr;
  const sy = (e.clientY - rect.top) * dpr;
  // Normalize line/page wheel deltas so mice and trackpads feel consistent.
  const dy = e.deltaMode === 1 ? e.deltaY * 16 : e.deltaMode === 2 ? e.deltaY * 240 : e.deltaY;
  zoomAt(sx, sy, Math.exp(-dy * 0.002));
}, { passive: false });

canvas.addEventListener("pointerdown", (e) => {
  if (!board || (e.button !== 0 && e.button !== 1)) return;
  drag = { id: e.pointerId, x: e.clientX, y: e.clientY, ox: view.ox, oy: view.oy };
  canvas.setPointerCapture(e.pointerId);
  canvas.classList.add("panning");
});

canvas.addEventListener("pointermove", (e) => {
  if (!drag || e.pointerId !== drag.id) return;
  const dpr = window.devicePixelRatio || 1;
  view.ox = drag.ox + (e.clientX - drag.x) * dpr;
  view.oy = drag.oy + (e.clientY - drag.y) * dpr;
  view.fitted = false;
  scheduleDraw();
});

function endDrag(e) {
  if (!drag || e.pointerId !== drag.id) return;
  drag = null;
  canvas.classList.remove("panning");
}
canvas.addEventListener("pointerup", endDrag);
canvas.addEventListener("pointercancel", endDrag);
canvas.addEventListener("dblclick", fitView);

window.addEventListener("keydown", (e) => {
  if (!board || e.metaKey || e.ctrlKey || e.altKey) return;
  const tag = e.target?.tagName;
  if (tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA") return;
  if (e.key === "f" || e.key === "F" || e.key === "0") {
    fitView();
  } else if (e.key === "+" || e.key === "=") {
    const { w, h } = canvasPixelSize();
    zoomAt(w / 2, h / 2, 1.35);
  } else if (e.key === "-" || e.key === "_") {
    const { w, h } = canvasPixelSize();
    zoomAt(w / 2, h / 2, 1 / 1.35);
  }
});

window.addEventListener("resize", () => {
  if (!board) return;
  if (view.fitted) {
    fitView();
    return;
  }
  const { w: cw, h: ch } = canvasPixelSize();
  // Keep the world point at the canvas center anchored across resizes.
  if (lastCanvasSize.w && lastCanvasSize.h) {
    view.ox += (cw - lastCanvasSize.w) / 2;
    view.oy += (ch - lastCanvasSize.h) / 2;
  }
  view.fitScale = computeFitScale(cw, ch);
  lastCanvasSize = { w: cw, h: ch };
  updateZoomLabel();
  scheduleDraw();
});

if (invoke) invoke("gpu_info").then((g) => ($("gpu").textContent = `GPU: ${g}`)).catch(() => ($("gpu").textContent = "GPU: unavailable"));
else $("status").textContent = "Open in the Sigil desktop app (Tauri) to route";
