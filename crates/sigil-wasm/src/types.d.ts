/** All lengths and positions are whole nanometres. */
export interface Point { x: number; y: number; }

export interface Layer { id: number; name: string; kind: "signal" | "plane"; }

export interface Net {
  id: number;
  name: string;
  /** Default: the one in `rules`. */
  track_width?: number;
  clearance?: number;
  via?: { diameter: number; drill: number };
}

export type PadShape =
  | { rect: { w: number; h: number } }
  | { circle: { d: number } }
  | { round_rect: { w: number; h: number; r: number } }
  /** Off-centre, turned or irregular: `points` relative to `at`, a closed polygon, grown by
   *  `grow` with round corners. Two points are an oval, one is a disc. */
  | { polygon: { points: Point[]; grow: number } };

export interface Pad {
  name?: string;
  at: Point;
  shape: PadShape;
  layers: number[];
  net: number | null;
  /** Diameter (nm) of the hole of a through-hole pad, if known (`.kicad_pcb`, not DSN). */
  drill?: number;
  /** Room (nm) that the pad asks for itself; between two things the largest one counts. */
  clearance?: number;
}

export interface Track { start: Point; end: Point; width: number; layer: number; net: number; }

export interface Via {
  at: Point;
  diameter: number;
  drill: number;
  from: number;
  to: number;
  net: number;
}

export interface Keepout {
  outline: Point[];
  holes?: Point[][];
  grow?: number;
  /** Empty or missing = all layers. */
  layers?: number[];
  /** Default `true` = not allowed there. */
  tracks?: boolean;
  vias?: boolean;
  /** A hole in the board: copper keeps the edge clearance from it. */
  cutout?: boolean;
  /** A drilled hole without copper: `hole_clearance` counts, and at least this (nm; 0 = nothing of its own). */
  hole?: number;
}

/** An area filled with copper of a net (a zone). */
export interface Plane { net: number; layer: number; outline: Point[]; holes?: Point[][]; }

export interface DesignRules {
  track_width: number;
  clearance: number;
  via_diameter: number;
  via_drill: number;
  edge_clearance?: number;
  hole_to_hole?: number;
  /** Copper to the holes of other nets (nm); 0 = unknown, not checked. */
  hole_clearance?: number;
  min_annular_ring?: number;
  plane_clearance?: number;
  thermal_gap?: number;
}

/** Sigil JSON: what `dsnToJson` and `routeJson` return and the other functions take. */
export interface Board {
  name?: string;
  outline: { min: Point; max: Point };
  /** Exact board edge; missing = `outline`. */
  boundary?: Point[];
  layers: Layer[];
  nets: Net[];
  pads: Pad[];
  keepouts?: Keepout[];
  planes?: Plane[];
  tracks?: Track[];
  vias?: Via[];
  rules?: DesignRules;
  /** Set for boards from EasyEDA: keep it, `boardToSes` needs it. Vias by name in the design. */
  easyeda?: { vias: Record<string, { diameter: number; drill: number }> };
}

/** Second argument of `routeJson`, as JSON. */
export interface RouteOptions {
  /** Default `"auto"`: the fastest, today the CPU. */
  backend?: "auto" | "cpu" | "gpu";
  /** Default: from the design rules, finer where that does not reach all pins. */
  pitchMm?: number;
  /** Price of a via, in grid cells of track. */
  viaCost?: number;
  /** Passes that push other nets aside for fewer vias; default 30, `4` is fast. */
  pushPasses?: number;
  /** Variation of the net order. */
  seed?: number;
  /** Route this many times, one after another, and keep the best. Default 1. */
  attempts?: number;
  /** End the route after this time with what is there by then. */
  timeLimitMs?: number;
}

/** Argument of the `on_progress` callback of `routeJson`, as JSON. */
export interface RouteProgress {
  /** From 0. */
  attempt: number;
  attempts: number;
  stage: "negotiation" | "salvage" | "cleanup" | "pushing";
  /** Iteration or pass within the stage, from 0. */
  pass: number;
  /** Nets or moves of this pass that are done, and all of them. */
  done: number;
  total: number;
  /** Connections without a path so far. */
  open: number;
  conflicts: number;
  vias: number;
}

/** What `drcJson` returns, as JSON. */
export interface DrcReport {
  violations: {
    kinds: ["track" | "via" | "pad", "track" | "via" | "pad"];
    layer: number;
    nets: [number | null, number | null];
    at: Point;
    /** `<= 0` is a short. */
    gap: number;
    required: number;
  }[];
  /** Missing connections. */
  unconnected: number;
  incomplete_nets: number[];
  issues: {
    kind:
      | "edge_clearance" | "hole_spacing" | "keepout" | "annular_ring" | "dangling_track"
      | "weak_connection" | "useless_via" | "acute_angle" | "starved_thermal"
      | "via_in_pad" | "pad_entry";
    layer: number | null;
    net: number | null;
    at: Point;
    measured: number;
    required: number;
  }[];
}
