# ADR-0010: Copper planes

Date: 2026-12-15 · Status: accepted

## Context
`(plane …)` in a DSN (KiCad writes every copper zone this way) was dropped. On a board with
power layers the router drew signal tracks across the planes and joined GND pad by pad with
tracks, and the DRC could not say whether a plane connects anything.

## Decision
- `Board::planes` (`sigil_core::Plane`): net, layer, outline, holes. `LayerKind::Plane`
  (DSN `(type power)`, or CLI `--plane-layer NAME`) closes a layer to tracks. It is done with
  `dir_extra = u32::MAX`, which the cost model already allows: vias pass, no shader changes.
- **The DRC computes the real fill** (`sigil_core::Fill`): the outline minus clearance to
  foreign copper, keep-outs and the edge, for a 0.25 mm pen, sampled every 0.1 mm and split into
  connected parts. Pads join a part through thermal spokes, vias directly. A neck may be
  missed, never invented. One spoke only = new warning `starved_thermal`.
- A DSN does not carry zone settings, so KiCad's defaults are assumed: 0.5 mm clearance and
  thermal gap (`DesignRules::plane_clearance`, `thermal_gap`; CLI `--plane-clearance-mm`).
  Where zones of different nets overlap, the smaller one is taken to be on top.
- **Routing**: a net with a fill on a plane layer grows no tree. Each pad that is not on the
  main part is searched on its own, to the nearest of (a legal via site over the plane,
  copper of the net already connected), at a lower via cost (`plane_via_cost` 10).
- Vias of other nets cut planes, so after the negotiation and after the clean-up the fill is
  computed again and nets with pads cut off are rerouted (`Router::settle_planes`), kept only
  if it helps. Vias that would take a thermal spoke cost extra (`via_at_spoke_cost`).
- A via in a small SMD pad of its own net costs extra on every board (`via_in_pad_cost`):
  otherwise the cheapest way into a plane is through the pad, which drains its solder.
- **Pours on signal layers connect nothing for the router**: tracks may cut them anywhere. Their
  nets are routed with tracks, as before; the DRC does count their fill.

Typed `(clearance … (type smd_smd))` needs nothing: it is about pad-to-pad gaps, which are
placement, not routing.

## Consequences
- Boards without planes and SMD pads (z80, m68k) route byte-identically.
- Checked against KiCad 10 (import SES, refill zones, DRC) on m68k with GND and +5V planes
  added: with the real zone settings passed in, the unconnected counts were equal in all three
  runs; with the defaults they agree to within 1–2 in most, and Sigil's is sometimes higher.
- Inner layers marked `signal` that hold a full zone are still routed through unless
  `--plane-layer` says otherwise.
- Zones with a tighter clearance than 0.5 mm connect better than assumed: a few vias too many.
