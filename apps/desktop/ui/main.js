// Minimal board viewer. Plain JS, no build step — a real UI framework is a ROADMAP item.
const invoke = window.__TAURI__?.core?.invoke;
const $ = (id) => document.getElementById(id);
const LAYER_COLORS = ["#e5484d", "#f5a524", "#3e9bff", "#30a46c", "#a463f2", "#e0e0e0"];
let board = null;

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
  $("route").disabled = !invoke;
  $("save").disabled = true;
  $("status").textContent = `${f.name}: ${board.layers.length} layers, ${board.nets.length} nets, ${board.pads.length} pads`;
  draw();
});

$("route").addEventListener("click", async () => {
  $("status").textContent = "Routing…";
  try {
    const r = await invoke("route_board", { boardJson: JSON.stringify(board), backend: $("backend").value });
    board = JSON.parse(r.boardJson);
    $("save").disabled = false;
    $("status").textContent = `${r.routed}/${r.routed + r.failed} nets · ${r.tracks} tracks · ${r.vias} vias · ${r.backend.toUpperCase()} ${r.millis} ms`;
    draw();
  } catch (err) {
    $("status").textContent = `Error: ${err}`;
  }
});

// Download the session file; import it in KiCad via File → Import → Specctra Session.
$("save").addEventListener("click", async () => {
  const ses = await invoke("export_ses", { boardJson: JSON.stringify(board) });
  const a = document.createElement("a");
  a.href = URL.createObjectURL(new Blob([ses], { type: "text/plain" }));
  a.download = `${(board.name || "board").replace(/\.dsn$/, "")}.ses`;
  a.click();
  URL.revokeObjectURL(a.href);
});

function draw() {
  const c = $("view"), ctx = c.getContext("2d");
  const dpr = window.devicePixelRatio || 1;
  c.width = c.clientWidth * dpr; c.height = c.clientHeight * dpr;
  ctx.clearRect(0, 0, c.width, c.height);
  if (!board) return;
  const o = board.outline, w = o.max.x - o.min.x, h = o.max.y - o.min.y;
  const s = Math.min(c.width / w, c.height / h) * 0.92;
  const ox = (c.width - w * s) / 2 - o.min.x * s, oy = (c.height - h * s) / 2 - o.min.y * s;
  const X = (v) => ox + v * s, Y = (v) => oy + v * s;

  ctx.strokeStyle = "#8a8f98"; ctx.lineWidth = dpr;
  ctx.strokeRect(X(o.min.x), Y(o.min.y), w * s, h * s);

  // Bottom layers first so F.Cu ends up on top.
  const tracks = [...(board.tracks || [])].sort((a, b) => b.layer - a.layer);
  ctx.lineCap = "round"; ctx.globalAlpha = 0.85;
  for (const t of tracks) {
    ctx.strokeStyle = LAYER_COLORS[t.layer % LAYER_COLORS.length];
    ctx.lineWidth = Math.max(t.width * s, dpr);
    ctx.beginPath(); ctx.moveTo(X(t.start.x), Y(t.start.y)); ctx.lineTo(X(t.end.x), Y(t.end.y)); ctx.stroke();
  }
  ctx.globalAlpha = 1;
  ctx.fillStyle = "#c9a227";
  for (const p of board.pads) {
    const sh = p.shape.rect ?? p.shape.round_rect ?? { w: p.shape.circle.d, h: p.shape.circle.d };
    ctx.fillRect(X(p.at.x - sh.w / 2), Y(p.at.y - sh.h / 2), sh.w * s, sh.h * s);
  }
  for (const v of board.vias || []) {
    ctx.fillStyle = "#d0d0d0"; ctx.beginPath(); ctx.arc(X(v.at.x), Y(v.at.y), (v.diameter / 2) * s, 0, 7); ctx.fill();
    ctx.fillStyle = "#10141a"; ctx.beginPath(); ctx.arc(X(v.at.x), Y(v.at.y), (v.drill / 2) * s, 0, 7); ctx.fill();
  }
}

window.addEventListener("resize", draw);
if (invoke) invoke("gpu_info").then((g) => ($("gpu").textContent = `GPU: ${g}`)).catch(() => ($("gpu").textContent = "GPU: unavailable"));
else $("status").textContent = "Open in the Sigil desktop app (Tauri) to route";
