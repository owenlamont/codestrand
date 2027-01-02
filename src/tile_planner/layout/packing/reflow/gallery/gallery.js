(() => {
const NS = "http://www.w3.org/2000/svg";
const TICKS_PER_SECOND = 60;
const SLOW_FACTOR = 4;
const HOLD_SECONDS = 0.6;
const FILLS = ["#0b6f80", "#7a1f6e", "#7a5c00", "#3d6b14", "#4b3a8c", "#8a3a14"];
const HEADS = ["#3fe3ff", "#ff5ad8", "#ffc94a", "#9dff5a", "#a98bff", "#ff8a4a"];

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
    const fill = FILLS[tile.colour % FILLS.length];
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
    const colour = HEADS[tile.colour % HEADS.length];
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
  for (const tile of tiles) {
    if (!tile.casting || !tile.head) continue;
    box(view, tile.head, 1 * scale, { fill: "none", stroke: "#ffffff", "stroke-width": 3 * scale, "stroke-dasharray": `${6 * scale} ${4 * scale}` });
    element(view, "text", {
      x: (tile.head.x0 + tile.head.x1) / 2, y: tile.head.y1 - 8 * scale,
      "text-anchor": "middle", fill: "#ffffff", "font-size": 12 * scale,
    }, "rays landing");
  }
  if (document.getElementById("cells").checked) {
    for (const q of scene.cells) box(view, q, 0, { fill: "none", stroke: "#ffffff", "stroke-opacity": 0.35, "stroke-width": 0.5 * scale });
  }
}

// Planned scenarios: exported by the tile planner's gallery test.
function plannedScene(scenario, index) {
  const frame = scenario.frames[index];
  const fades = new Map(frame.fades);
  const tails = new Map();
  for (const [id, q] of frame.tails) tails.set(id, [...(tails.get(id) ?? []), rect(q)]);
  const ids = new Set([...frame.heads.map(([id]) => id), ...tails.keys()]);
  const heads = new Map(frame.heads.map(([id, q]) => [id, rect(q)]));
  const [x0, y0, x1, y1] = scenario.field;
  const casting = castingAt(scenario, scenario.first_tick + index);
  return {
    viewBox: [x0 - 8, y0 - 8, x1 - x0 + 16, y1 - y0 + 16],
    tiles: [...ids].sort((a, b) => a - b).map((id) => ({
      name: name(id),
      colour: id,
      fade: fades.get(id) ?? 0,
      casting: casting.has(id),
      head: heads.get(id) ?? null,
      quads: [...(heads.has(id) ? [heads.get(id)] : []), ...(tails.get(id) ?? [])],
    })),
    cells: [...frame.cells.map(([, q]) => rect(q)), ...frame.moving_cells.map(([q]) => rect(q))],
  };
}

// Repositories whose commit rays are still landing at `tick`.
function castingAt(scenario, tick) {
  const span = scenario.commit_ticks ?? 0;
  return new Set((scenario.commits ?? []).filter(([at]) => at <= tick && tick < at + span).map(([, id]) => id));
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

// The planner's lone move, such as a slide or a column open, names a transfer better.
function kind(motion) {
  return motion.detail.lone ?? motion.primitive;
}

// A motion's fixed duration, in layout ticks and in seconds.
function duration(motion) {
  const ticks = motion.end - motion.start;
  return `${ticks} ticks (${(ticks / TICKS_PER_SECOND).toFixed(2)} s)`;
}

function describe(motion, tick) {
  const names = motion.members.map(name).join("");
  const pairs = (motion.detail.swaps ?? []).map((pair) => pair.map(name).join("↔")).join(" ");
  const guest = motion.detail.transfer ?? null;
  const subject = pairs || (guest !== null ? `guest ${name(guest)}` : names);
  const ratios = motion.area_ratios.map((ratio) => ` area ${ratio.toFixed(1)}:1`).join("");
  return `${kind(motion)} ${subject}${ratios}${phase(motion, tick)}, ${duration(motion)}`;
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
    element(timeline, "text", { x: x(motion.start) + 3, y: y + 9, fill: "#cfd6e6", "font-size": 9 }, kind(motion));
  }
  for (const [at] of scenario.commits ?? []) {
    element(timeline, "line", { x1: x(at), x2: x(at), y1: 56, y2: 64, stroke: "#ffe53d" });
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
  for (const id of castingAt(scenario, tick)) active.push(`commit rays landing on ${name(id)}`);
  status.textContent = `layout tick ${tick}   ${active.join("; ") || "settled"}`;
}

let current = null;
let frames = 0;
function select(slug) {
  current = SCENARIOS.find((candidate) => candidate.slug === slug) ?? SCENARIOS[0];
  frames = current.frames.length;
  document.getElementById("title").textContent = current.title;
  document.getElementById("summary").textContent = current.summary;
  document.getElementById("durations").textContent = "Durations: " +
    current.motions.map((motion) => `${kind(motion)} ${duration(motion)}`).join("; ");
  document.getElementById("source").textContent =
    `Source: ${current.source}. Each label below is confirmed by the planner's trace.`;
  const shows = document.getElementById("shows");
  shows.replaceChildren(...current.shows.map((label) => {
    const chip = document.createElement("span");
    chip.textContent = label;
    return chip;
  }));
  for (const link of document.querySelectorAll("nav a")) {
    link.classList.toggle("current", link.dataset.slug === current.slug);
  }
  slider.max = frames - 1;
  clock = 0;
  show(0);
}

function show(index) {
  slider.value = index;
  showPlanned(current, index);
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
