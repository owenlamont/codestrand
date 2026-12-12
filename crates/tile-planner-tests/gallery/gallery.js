// Draws planned scenarios and the liquid-swap proposal inside one function scope, because
// liquid_swap.js declares its helpers as globals.
(() => {
const NS = "http://www.w3.org/2000/svg";
const TICKS_PER_SECOND = 60;
const SLOW_FACTOR = 4;
const HOLD_SECONDS = 0.6;
const FILLS = ["#0b6f80", "#7a1f6e", "#7a5c00", "#3d6b14", "#4b3a8c", "#8a3a14"];
const HEADS = ["#3fe3ff", "#ff5ad8", "#ffc94a", "#9dff5a", "#a98bff", "#ff8a4a"];
const IDLE_FILL = "#2a2f3d";
const IDLE_HEAD = "#56607a";
const PROPOSED_FRAMES = 240;

const view = document.getElementById("view");
const timeline = document.getElementById("timeline");
const slider = document.getElementById("tick");
const status = document.getElementById("status");

const rect = ([x0, y0, x1, y1]) => ({ x0, y0, x1, y1 });
const name = (id) => String.fromCharCode(65 + id);

function element(parent, tag, attributes, text) {
  const node = document.createElementNS(NS, tag);
  for (const [key, value] of Object.entries(attributes)) node.setAttribute(key, value);
  if (text !== undefined) node.textContent = text;
  parent.appendChild(node);
  return node;
}

function box(parent, q, inset, attributes) {
  return element(parent, "rect", {
    x: q.x0 + inset, y: q.y0 + inset,
    width: Math.max(0, q.x1 - q.x0 - 2 * inset),
    height: Math.max(0, q.y1 - q.y0 - 2 * inset),
    ...attributes,
  });
}

// A small directory graph, as in the approved mock, when the head has room for it.
function graph(parent, q, colour, scale) {
  const size = Math.min(q.x1 - q.x0, q.y1 - q.y0 - 20 * scale) / 4;
  if (size < 4 * scale) return;
  const cx = (q.x0 + q.x1) / 2, cy = (q.y0 + q.y1) / 2 + 8 * scale;
  const points = [[0, -1], [-1, 0.6], [1, 0.6], [0, 0.2]].map(([x, y]) => [cx + x * size, cy + y * size]);
  for (const [x, y] of points.slice(1)) {
    element(parent, "line", { x1: points[0][0], y1: points[0][1], x2: x, y2: y, stroke: colour, "stroke-width": 1.5 * scale });
  }
  for (const [x, y] of points) element(parent, "circle", { cx: x, cy: y, r: Math.max(2 * scale, size / 5), fill: colour });
}

// A drawable frame: tiles with their quads and optional head box, plus gutter cells.
function draw(scene) {
  view.replaceChildren();
  view.setAttribute("viewBox", scene.viewBox.join(" "));
  const { tiles } = scene;
  // Strokes and text keep the mock's on-screen size, whose view was 640 units wide.
  const scale = scene.viewBox[2] / 640;
  for (const tile of tiles) {
    const fill = tile.active ? FILLS[tile.colour % FILLS.length] : IDLE_FILL;
    // Matches the renderer: grey by a fifth of the fade, gone when it ends.
    const group = element(view, "g", { opacity: 1 - tile.fade });
    // Quads of one tile carry no inner gutter, so the tile reads as one shape.
    for (const q of tile.quads) box(group, q, 0, { fill, filter: `grayscale(${Math.min(1, tile.fade * 5)})` });
    for (const q of tile.quads) {
      box(group, q, 0, { fill: "none", stroke: "#05060a", "stroke-width": 0.6 * scale, "stroke-dasharray": `${3 * scale} ${3 * scale}` });
    }
  }
  for (const tile of tiles) {
    if (!tile.head) continue;
    const colour = tile.active ? HEADS[tile.colour % HEADS.length] : IDLE_HEAD;
    const group = element(view, "g", { opacity: 1 - tile.fade });
    box(group, tile.head, 4 * scale, { fill: "none", stroke: colour, "stroke-width": 1.5 * scale, rx: 4 * scale });
    if (tile.head.y1 - tile.head.y0 > 24 * scale) {
      element(group, "text", {
        x: (tile.head.x0 + tile.head.x1) / 2, y: tile.head.y0 + 18 * scale,
        "text-anchor": "middle", fill: colour, "font-size": 13 * scale,
      }, tile.name);
      graph(group, tile.head, colour, scale);
    }
  }
  if (document.getElementById("cells").checked) {
    for (const q of scene.cells) box(view, q, 0, { fill: "none", stroke: "#ffffff", "stroke-opacity": 0.35, "stroke-width": 0.5 * scale });
  }
}

// Planned scenarios: exported by the tile planner's gallery test.
function plannedScene(scenario, index) {
  const frame = scenario.frames[index];
  const tick = scenario.first_tick + index;
  const active = new Set(activeMotions(scenario, tick).flatMap((motion) => motion.members));
  const fades = new Map(frame.fades);
  const tails = new Map();
  for (const [id, q] of frame.tails) tails.set(id, [...(tails.get(id) ?? []), rect(q)]);
  const ids = new Set([...frame.heads.map(([id]) => id), ...tails.keys()]);
  const heads = new Map(frame.heads.map(([id, q]) => [id, rect(q)]));
  const [x0, y0, x1, y1] = scenario.field;
  return {
    viewBox: [x0 - 8, y0 - 8, x1 - x0 + 16, y1 - y0 + 16],
    tiles: [...ids].sort((a, b) => a - b).map((id) => ({
      name: name(id),
      colour: id,
      active: active.has(id) || fades.has(id),
      fade: fades.get(id) ?? 0,
      head: heads.get(id) ?? null,
      quads: [...(heads.has(id) ? [heads.get(id)] : []), ...(tails.get(id) ?? [])],
    })),
    cells: [...frame.cells.map(([, q]) => rect(q)), ...frame.moving_cells.map(([q]) => rect(q))],
  };
}

function activeMotions(scenario, tick) {
  return scenario.motions.filter((motion) => motion.start <= tick && tick < motion.end);
}

// The phase a motion is in at `tick`, from its first path's phase spans.
function phase(motion, tick) {
  const spans = motion.detail.phase_ticks?.[0];
  if (!spans) return "";
  let elapsed = tick - motion.start;
  for (let index = 0; index < spans.length; index++) {
    if (elapsed < spans[index]) return ` phase ${index + 1}/${spans.length}`;
    elapsed -= spans[index];
  }
  return "";
}

function describe(motion, tick) {
  const names = motion.members.map(name).join("");
  const pairs = (motion.detail.swaps ?? []).map((pair) => pair.map(name).join("↔")).join(" ");
  const guest = motion.detail.transfer ?? null;
  const subject = pairs || (guest !== null ? `guest ${name(guest)}` : names);
  const ratios = motion.area_ratios.map((ratio) => ` area ${ratio.toFixed(1)}:1`).join("");
  return `${motion.primitive} ${subject}${ratios}${phase(motion, tick)}`;
}

function drawTimeline(scenario, index) {
  timeline.replaceChildren();
  const width = Number(timeline.getAttribute("width"));
  const length = Math.max(1, scenario.frames.length - 1);
  const x = (tick) => ((tick - scenario.first_tick) / length) * width;
  const rows = [];
  for (const motion of scenario.motions) {
    let row = rows.findIndex((end) => end <= motion.start);
    if (row < 0) row = rows.push(0) - 1;
    rows[row] = motion.end;
    const y = 4 + row * 14;
    const colour = motion.primitive === "resize" ? "#56607a" : "#3fe3ff";
    element(timeline, "rect", { x: x(motion.start), y, width: Math.max(1, x(motion.end) - x(motion.start)), height: 11, fill: colour, "fill-opacity": 0.35 });
    let edge = motion.start;
    for (const span of motion.detail.phase_ticks?.[0] ?? []) {
      edge += span;
      element(timeline, "line", { x1: x(edge), x2: x(edge), y1: y, y2: y + 11, stroke: colour });
    }
    if (x(motion.end) - x(motion.start) < 48) continue;
    element(timeline, "text", { x: x(motion.start) + 3, y: y + 9, fill: "#cfd6e6", "font-size": 9 }, motion.primitive);
  }
  element(timeline, "line", { x1: x(scenario.first_tick + index), x2: x(scenario.first_tick + index), y1: 0, y2: 64, stroke: "#ffffff" });
}

function showPlanned(scenario, index) {
  const tick = scenario.first_tick + index;
  draw(plannedScene(scenario, index));
  drawTimeline(scenario, index);
  const active = activeMotions(scenario, tick).map((motion) => describe(motion, tick));
  for (const [id, fade] of scenario.frames[index].fades) {
    if (fade < 1) active.push(`archive fade ${name(id)} ${Math.round(fade * 100)}%`);
  }
  status.textContent = `layout tick ${tick}   ${active.join("; ") || "settled"}`;
}

// The proposal: geometry copied from the approved liquid-swap mock, sampled at s in [0, 1].
function showProposed(index) {
  const s = index / (PROPOSED_FRAMES - 1);
  const regions = LiquidSwap.regions(s);
  const tiles = LiquidSwap.NEIGHBOURS.map((q) => ({ name: "", colour: 0, active: false, fade: 0, head: null, quads: [q] }));
  for (const [colour, id] of ["A", "B"].entries()) {
    tiles.push({ name: id, colour, active: true, fade: 0, head: LiquidSwap.head(id, s), quads: regions[id] });
  }
  draw({ viewBox: [-20, -20, 640, 560], tiles, cells: [] });
  timeline.replaceChildren();
  status.textContent = `s = ${s.toFixed(3)}   quads A ${regions.A.length}, B ${regions.B.length}`;
}

const PROPOSED = {
  slug: "liquid-seam-swap",
  title: "Liquid seam swap",
  summary: "Two staggered tiles trade places through a partly shared edge. Grey neighbours never move.",
};

let current = null;
let frames = 0;
function select(slug) {
  const scenario = SCENARIOS.find((candidate) => candidate.slug === slug);
  current = scenario ?? null;
  frames = scenario ? scenario.frames.length : PROPOSED_FRAMES;
  const entry = scenario ?? PROPOSED;
  document.getElementById("title").textContent = entry.title;
  document.getElementById("summary").textContent = entry.summary;
  const source = document.getElementById("source");
  source.className = scenario ? "note" : "note proposed";
  source.textContent = scenario
    ? `Source: ${scenario.source}. Each label below is confirmed by the planner's trace.`
    : "Proposed (not built): geometry copied from the approved mock, not planner output.";
  const shows = document.getElementById("shows");
  shows.replaceChildren(...(scenario ? scenario.shows : []).map((label) => {
    const chip = document.createElement("span");
    chip.textContent = label;
    return chip;
  }));
  for (const link of document.querySelectorAll("nav a")) {
    link.classList.toggle("current", link.dataset.slug === entry.slug);
  }
  slider.max = frames - 1;
  clock = 0;
  show(0);
}

function show(index) {
  slider.value = index;
  if (current) showPlanned(current, index);
  else showProposed(index);
}

function buildIndex() {
  const index = document.getElementById("index");
  const heading = (text) => {
    const node = document.createElement("h3");
    node.textContent = text;
    index.appendChild(node);
  };
  const link = (entry) => {
    const node = document.createElement("a");
    node.href = `#${entry.slug}`;
    node.dataset.slug = entry.slug;
    node.textContent = entry.title;
    index.appendChild(node);
  };
  heading("Planned (traced)");
  SCENARIOS.forEach(link);
  heading("Proposed (not built)");
  link(PROPOSED);
}

let playing = true, last = performance.now(), clock = 0;
document.getElementById("play").onclick = (event) => {
  playing = !playing;
  event.target.textContent = playing ? "Pause" : "Play";
};
document.getElementById("cells").onchange = () => show(Number(slider.value));
slider.oninput = () => {
  clock = Number(slider.value) / TICKS_PER_SECOND + HOLD_SECONDS;
  show(Number(slider.value));
};
window.onhashchange = () => select(location.hash.slice(1));

// Plays at 60 ticks a second, holding the first and last frames briefly.
function animate(now) {
  if (playing) {
    const rate = document.getElementById("slow").checked ? 1 / SLOW_FACTOR : 1;
    const period = (frames - 1) / TICKS_PER_SECOND + 2 * HOLD_SECONDS;
    clock = (clock + ((now - last) / 1000) * rate) % period;
    const index = Math.round(Math.min(frames - 1, Math.max(0, (clock - HOLD_SECONDS) * TICKS_PER_SECOND)));
    if (index !== Number(slider.value)) show(index);
  }
  last = now;
  requestAnimationFrame(animate);
}

buildIndex();
select(location.hash.slice(1) || SCENARIOS[0].slug);
requestAnimationFrame(animate);
})();
