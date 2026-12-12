// Copied from the approved liquid-swap mock: tile A flows from cell P right through the
// upper half of the shared edge while B flows from cell Q left through the lower half.
const P = { x0: 0, x1: 300, y0: 100, y1: 320 };
const Q = { x0: 300, x1: 600, y0: 180, y1: 440 };
const SEAM = 300, LANE_TOP = 180, LANE_MID = 250, LANE_BOT = 320, CHANNEL = 90;
const NEIGHBOURS = [
  { x0: 0, x1: 300, y0: 0, y1: 100 }, { x0: 0, x1: 300, y0: 320, y1: 520 },
  { x0: 300, x1: 600, y0: 0, y1: 180 }, { x0: 300, x1: 600, y0: 440, y1: 520 },
];

const clamp01 = (v) => Math.min(1, Math.max(0, v));
const lerp = (a, b, f) => a + (b - a) * f;
const phase = (s, a, b) => clamp01((s - a) / (b - a));
const r = (x0, y0, x1, y1) => ({ x0, y0, x1, y1 });
const nonEmpty = (q) => q.x1 - q.x0 > 1e-9 && q.y1 - q.y0 > 1e-9;

function regions(s) {
  // Both cells use the same pattern, mirrored: the incoming tile fills the lane on its
  // side of the shared edge, then grows beside a channel that keeps the outgoing tile
  // connected to its lane, then the channel narrows to nothing.
  const depth = LANE_BOT - LANE_MID; // 70
  const fill = depth * phase(s, 0, 0.32);
  const grow = phase(s, 0.32, 0.45);
  const w = CHANNEL * (1 - phase(s, 0.45, 1));
  let aLeft, bLeft, aRight, bRight;
  if (s <= 0.32) {
    aLeft = [r(P.x0, P.y0, P.x1, P.y1 - fill)];
    bLeft = [r(P.x0, P.y1 - fill, P.x1, P.y1)];
    aRight = [r(Q.x0, Q.y0, Q.x1, Q.y0 + fill)];
    bRight = [r(Q.x0, Q.y0 + fill, Q.x1, Q.y1)];
  } else if (s <= 0.45) {
    const ya = LANE_MID - (LANE_MID - P.y0) * grow;
    const yb = LANE_MID + (Q.y1 - LANE_MID) * grow;
    aLeft = [r(P.x0, P.y0, P.x1, ya), r(SEAM - CHANNEL, ya, SEAM, LANE_MID)];
    bLeft = [r(P.x0, LANE_MID, P.x1, P.y1), r(P.x0, ya, SEAM - CHANNEL, LANE_MID)];
    aRight = [r(Q.x0, Q.y0, Q.x1, LANE_MID), r(SEAM + CHANNEL, LANE_MID, Q.x1, yb)];
    bRight = [r(Q.x0, LANE_MID, SEAM + CHANNEL, yb), r(Q.x0, yb, Q.x1, Q.y1)];
  } else {
    aLeft = [r(SEAM - w, P.y0, SEAM, LANE_MID)];
    bLeft = [r(P.x0, LANE_MID, P.x1, P.y1), r(P.x0, P.y0, SEAM - w, LANE_MID)];
    aRight = [r(Q.x0, Q.y0, Q.x1, LANE_MID), r(SEAM + w, LANE_MID, Q.x1, Q.y1)];
    bRight = [r(Q.x0, LANE_MID, SEAM + w, Q.y1)];
  }
  return {
    A: [...aLeft, ...aRight].filter(nonEmpty),
    B: [...bLeft, ...bRight].filter(nonEmpty),
  };
}

// Head keyframes are [s, centreX, centreY, width], with one aspect ratio per head.
const ASPECT = { A: 240 / 170, B: 240 / 210 };
const HEAD_KEYS = {
  A: [[0, 150, 210, 240], [0.28, 255, 214, 73.5], [0.35, 300, 215, 73.5]],
  B: [[0, 450, 310, 230], [0.28, 345, 286, 64], [0.35, 300, 285, 64]],
};
const TARGET = { A: [450, 310, 240], B: [150, 210, 230] };
const M = 6; // head margin inside its colour
const CROSS = 0.35, SLID = 0.38, GROWN = 0.46;
const box = (tile, cx, cy, w) => { const h = w / ASPECT[tile]; return r(cx - w / 2, cy - h / 2, cx + w / 2, cy + h / 2); };
const lerpRect = (p, q, f) => r(lerp(p.x0, q.x0, f), lerp(p.y0, q.y0, f), lerp(p.x1, q.x1, f), lerp(p.y1, q.y1, f));
const ease = (f) => f * f * (3 - 2 * f);

function keyed(tile, s) {
  const keys = HEAD_KEYS[tile];
  let i = 0;
  while (i < keys.length - 2 && s > keys[i + 1][0]) i++;
  const [s0, ...a] = keys[i];
  const [s1, ...b] = keys[i + 1];
  const f = clamp01((s - s0) / (s1 - s0));
  const [cx, cy, w] = a.map((v, k) => lerp(v, b[k], f));
  return box(tile, cx, cy, w);
}

// Centre path after the crossing, from the earlier version the motion was judged on;
// each head arrives when it first reaches full size: [s, centreX, centreY].
const PATH = {
  A: [[0.35, 300, 215], [0.45, 430, 215], [0.854, 450, 310]],
  B: [[0.35, 300, 285], [0.45, 170, 285], [0.823, 150, 210]],
};

function centre(tile, s) {
  const keys = PATH[tile];
  let i = 0;
  while (i < keys.length - 2 && s > keys[i + 1][0]) i++;
  const [s0, x0, y0] = keys[i];
  const [s1, x1, y1] = keys[i + 1];
  const f = clamp01((s - s0) / (s1 - s0));
  return [lerp(x0, x1, f), lerp(y0, y1, f)];
}

// Exact: split the box along every quad edge inside it; each cell's centre must lie in
// some quad.
const onColour = (quads, q) => {
  const xs = [q.x0, q.x1], ys = [q.y0, q.y1];
  for (const c of quads) {
    for (const x of [c.x0, c.x1]) if (x > q.x0 && x < q.x1) xs.push(x);
    for (const y of [c.y0, c.y1]) if (y > q.y0 && y < q.y1) ys.push(y);
  }
  xs.sort((a, b) => a - b); ys.sort((a, b) => a - b);
  for (let i = 0; i + 1 < xs.length; i++) {
    for (let j = 0; j + 1 < ys.length; j++) {
      if (xs[i + 1] - xs[i] < 1e-9 || ys[j + 1] - ys[j] < 1e-9) continue;
      const x = (xs[i] + xs[i + 1]) / 2, y = (ys[j] + ys[j + 1]) / 2;
      if (!quads.some((c) => x > c.x0 && x < c.x1 && y > c.y0 && y < c.y1)) return false;
    }
  }
  return true;
};

// The largest head of the tile's aspect, centred on the path, that stays M inside its
// own colour, never wider than the target.
function fit(tile, s) {
  const [cx, cy] = centre(tile, s);
  const quads = regions(s)[tile];
  let lo = 0, hi = TARGET[tile][2];
  if (onColour(quads, grownBy(box(tile, cx, cy, hi), M))) return box(tile, cx, cy, hi);
  for (let k = 0; k < 18; k++) {
    const mid = (lo + hi) / 2;
    if (onColour(quads, grownBy(box(tile, cx, cy, mid), M))) lo = mid; else hi = mid;
  }
  return box(tile, cx, cy, lo);
}

const grownBy = (q, m) => r(q.x0 - m, q.y0 - m, q.x1 + m, q.y1 + m);

// After the crossing a head takes the smallest fit over the rest of the move, so it never
// shrinks once it has crossed.
const GRID = 2000;
let widths = null;
function width(tile, s) {
  if (!widths) {
    widths = {};
    for (const t of ["A", "B"]) {
      const w = new Float64Array(GRID + 1);
      for (let k = GRID; k >= 0; k--) {
        const q = fit(t, Math.max(CROSS, k / GRID));
        w[k] = Math.min(q.x1 - q.x0, k < GRID ? w[k + 1] : Infinity);
      }
      widths[t] = w;
    }
  }
  const x = s * GRID, k = Math.min(GRID - 1, Math.floor(x));
  return lerp(widths[tile][k], widths[tile][k + 1], x - k);
}

function head(tile, s) {
  if (s <= CROSS) return keyed(tile, s);
  const [cx, cy] = centre(tile, s);
  return box(tile, cx, cy, width(tile, s));
}

const inside = (x, y, q) => x >= q.x0 - 1e-6 && x <= q.x1 + 1e-6 && y >= q.y0 - 1e-6 && y <= q.y1 + 1e-6;

// Every sample point of the swap union belongs to exactly one tile, and every head
// sample lies on its own tile's colour.
function check(steps = 400, grid = 2) {
  const problems = [];
  const union = [P, Q];
  for (let k = 0; k <= steps; k++) {
    const s = k / steps;
    const reg = regions(s);
    for (let x = grid / 2; x < 600; x += grid) {
      for (let y = grid / 2; y < 520; y += grid) {
        if (!union.some((q) => inside(x, y, q))) continue;
        const a = reg.A.filter((q) => inside(x, y, q)).length;
        const b = reg.B.filter((q) => inside(x, y, q)).length;
        if (a + b === 0) problems.push(`gap s=${s.toFixed(3)} at ${x},${y}`);
        const strictA = reg.A.some((q) => x > q.x0 && x < q.x1 && y > q.y0 && y < q.y1);
        const strictB = reg.B.some((q) => x > q.x0 && x < q.x1 && y > q.y0 && y < q.y1);
        if (strictA && strictB) problems.push(`overlap s=${s.toFixed(3)} at ${x},${y}`);
      }
    }
    for (const t of ["A", "B"]) {
      const h = head(t, s);
      for (let x = h.x0; x <= h.x1; x += grid) {
        for (let y = h.y0; y <= h.y1; y += grid) {
          if (!reg[t].some((q) => inside(x, y, q))) {
            problems.push(`head ${t} off colour s=${s.toFixed(3)} at ${x.toFixed(0)},${y.toFixed(0)}`);
            break;
          }
        }
      }
    }
  }
  return problems;
}

globalThis.LiquidSwap = { P, Q, NEIGHBOURS, regions, head, check };
