//! The liquid seam swap: two tiles that share part of a column seam trade places as two
//! liquids flowing past each other, without first aligning their rows.
//!
//! In seam-local coordinates the left cell `P` holds tile A and the right cell `Q` holds
//! tile B, and `y` runs so that `Q` starts where the shared edge starts and `P` ends where
//! it ends. A crosses through the first lane of the shared edge, B through the second:
//!
//! 1. Fill: each incoming tile fills its lane on its own side of the shared edge.
//! 2. Cross: regions hold while each head slides through its lane into the other cell.
//! 3. Retreat: what is left of each outgoing tile retreats sideways to the seam while
//!    the incoming tile fills in behind it from the cell's far side.
//!
//! Each tile stays one connected piece of at most three rectangles: an L of two when
//! its cells span exactly the shared edge.
//!
//! A head narrowing into the other cell keeps its start aspect at the lane's height,
//! straddling the seam until the retreating colour forces it to narrow; any other head
//! crosses at its final aspect straight to its final glass's centre. Each then grows into
//! its glass as far as its own colour and the edge-speed cap allow, never shrinking once
//! grown, and finishes translating and scaling on the same tick.

use glam::DVec2;

use super::{Layout, Space, Tile, swap::Rect};

const EPSILON: f64 = 1e-6;
/// Pixels a head may overhang its colour: tile geometry is stored as `f32`.
const TOLERANCE: f64 = 1e-3;
/// Candidate head advances tried per tick; each must stay on colour.
const HEAD_PROBES: u32 = 8;
/// Bisection steps that place a narrowing head against its colour's retreating edge.
const SQUEEZE_STEPS: u32 = 40;
/// The heads keep the last 1/`ARRIVAL_SHARE` of the move, after the regions settle,
/// to land on their glass.
const ARRIVAL_SHARE: usize = 8;

/// An axis-aligned rectangle in seam-local pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Quad {
    pub(super) x0: f64,
    pub(super) y0: f64,
    pub(super) x1: f64,
    pub(super) y1: f64,
}

impl Quad {
    pub(super) fn width(self) -> f64 {
        self.x1 - self.x0
    }

    pub(super) fn height(self) -> f64 {
        self.y1 - self.y0
    }

    pub(super) fn present(self) -> bool {
        self.width() > EPSILON && self.height() > EPSILON
    }

    pub(super) fn grown(self, by: f64) -> Self {
        Self {
            x0: self.x0 - by,
            y0: self.y0 - by,
            x1: self.x1 + by,
            y1: self.y1 + by,
        }
    }

    fn centre(self) -> DVec2 {
        DVec2::new(self.x0 + self.x1, self.y0 + self.y1) * 0.5
    }

    pub(super) fn lerp(self, to: Self, t: f64) -> Self {
        let mix = |a: f64, b: f64| a + (b - a) * t;
        Self {
            x0: mix(self.x0, to.x0),
            y0: mix(self.y0, to.y0),
            x1: mix(self.x1, to.x1),
            y1: mix(self.y1, to.y1),
        }
    }

    pub(super) fn travel(self, to: Self) -> f64 {
        [
            self.x0 - to.x0,
            self.y0 - to.y0,
            self.x1 - to.x1,
            self.y1 - to.y1,
        ]
        .into_iter()
        .fold(0.0, |most, delta| most.max(delta.abs()))
    }

    /// A box of `width` and `aspect` centred on `centre`.
    fn sized(centre: DVec2, width: f64, aspect: f64) -> Self {
        let half = DVec2::new(width, width / aspect) * 0.5;
        Self {
            x0: centre.x - half.x,
            y0: centre.y - half.y,
            x1: centre.x + half.x,
            y1: centre.y + half.y,
        }
    }

    /// The parts of `self` outside `hole`.
    pub(super) fn minus(self, hole: Self) -> Vec<Self> {
        let cut = Self {
            x0: hole.x0.max(self.x0),
            y0: hole.y0.max(self.y0),
            x1: hole.x1.min(self.x1),
            y1: hole.y1.min(self.y1),
        };
        if !cut.present() {
            return vec![self];
        }
        [
            Self { y1: cut.y0, ..self },
            Self { y0: cut.y1, ..self },
            Self {
                x0: self.x0,
                x1: cut.x0,
                ..cut
            },
            Self {
                x0: cut.x1,
                x1: self.x1,
                ..cut
            },
        ]
        .into_iter()
        .filter(|quad| quad.present())
        .collect()
    }
}

/// Whether the union of `quads` covers `target`, ignoring gaps no wider than
/// [`TOLERANCE`], by splitting `target` along every quad edge inside it.
#[cfg(test)]
fn covered(target: Quad, quads: &[Quad]) -> bool {
    let mut xs = vec![target.x0, target.x1];
    let mut ys = vec![target.y0, target.y1];
    for quad in quads {
        xs.extend(
            [quad.x0, quad.x1]
                .into_iter()
                .filter(|&x| x > target.x0 && x < target.x1),
        );
        ys.extend(
            [quad.y0, quad.y1]
                .into_iter()
                .filter(|&y| y > target.y0 && y < target.y1),
        );
    }
    xs.sort_by(f64::total_cmp);
    ys.sort_by(f64::total_cmp);
    xs.windows(2).filter(|x| x[1] - x[0] > TOLERANCE).all(|x| {
        ys.windows(2).filter(|y| y[1] - y[0] > TOLERANCE).all(|y| {
            let point = DVec2::new(x[0] + x[1], y[0] + y[1]) * 0.5;
            quads.iter().any(|quad| {
                point.x > quad.x0 - EPSILON
                    && point.x < quad.x1 + EPSILON
                    && point.y > quad.y0 - EPSILON
                    && point.y < quad.y1 + EPSILON
            })
        })
    })
}

/// Whether the pairwise disjoint `quads` cover `target`, comparing areas so no gap is
/// too thin to count.
fn inside(target: Quad, quads: &[Quad]) -> bool {
    let area = target.width().max(0.0) * target.height().max(0.0);
    let inside: f64 = quads
        .iter()
        .map(|quad| {
            (target.x1.min(quad.x1) - target.x0.max(quad.x0)).max(0.0)
                * (target.y1.min(quad.y1) - target.y0.max(quad.y0)).max(0.0)
        })
        .sum();
    inside >= area * (1.0 - 1e-9)
}

/// Whether the pairwise disjoint `quads` cover `target` once it is inset by
/// [`TOLERANCE`].
fn fills(target: Quad, quads: &[Quad]) -> bool {
    inside(target.grown(-TOLERANCE), quads)
}

/// The points of the region whose `by`-square stays inside it: the glass of a tile whose
/// pairwise disjoint cells are `quads`, as disjoint rectangles merged into horizontal runs.
pub(super) fn eroded(quads: &[Quad], by: f64) -> Vec<Quad> {
    if by <= EPSILON {
        return quads.to_vec();
    }
    let mut xs: Vec<_> = quads
        .iter()
        .flat_map(|quad| [quad.x0 + by, quad.x1 - by])
        .collect();
    let mut ys: Vec<_> = quads
        .iter()
        .flat_map(|quad| [quad.y0 + by, quad.y1 - by])
        .collect();
    for values in [&mut xs, &mut ys] {
        values.sort_by(f64::total_cmp);
        values.dedup_by(|a, b| (*a - *b).abs() < EPSILON);
    }
    let mut runs: Vec<Quad> = Vec::new();
    for y in ys.windows(2) {
        let mut row: Vec<Quad> = Vec::new();
        for x in xs.windows(2) {
            let cell = Quad {
                x0: x[0],
                y0: y[0],
                x1: x[1],
                y1: y[1],
            };
            let square = Quad::sized(cell.centre(), 0.0, 1.0).grown(by);
            if !cell.present() || !inside(square, quads) {
                continue;
            }
            match row.last_mut() {
                Some(last) if (last.x1 - cell.x0).abs() < EPSILON => last.x1 = cell.x1,
                _ => row.push(cell),
            }
        }
        for run in row {
            match runs.iter_mut().find(|above| {
                (above.y1 - run.y0).abs() < EPSILON
                    && (above.x0 - run.x0).abs() < EPSILON
                    && (above.x1 - run.x1).abs() < EPSILON
            }) {
                Some(above) => above.y1 = run.y1,
                None => runs.push(run),
            }
        }
    }
    runs
}

/// A crossed head's way to its final glass: to `level`, then growing into the glass.
/// A narrowing head only narrows to `level` as its colour forces it. Lengths are edge
/// travel in pixels.
struct Path {
    crossed: Quad,
    level: Quad,
    end: Quad,
    length: f64,
}

impl Path {
    fn new(crossed: Quad, level: Quad, end: Quad) -> Self {
        Self {
            crossed,
            level,
            end,
            length: crossed.travel(level) + level.travel(end),
        }
    }

    /// Edge travel to `level`, which a head covers only as its colour forces.
    fn squeeze(&self) -> f64 {
        self.crossed.travel(self.level)
    }

    /// The head `along` pixels of edge travel from the crossing.
    fn at(&self, along: f64) -> Quad {
        let slide = self.crossed.travel(self.level);
        if along <= slide {
            let t = if slide > EPSILON { along / slide } else { 1.0 };
            return self.crossed.lerp(self.level, t);
        }
        let grow = self.length - slide;
        let t = if grow > EPSILON {
            ((along - slide) / grow).min(1.0)
        } else {
            1.0
        };
        self.level.lerp(self.end, t)
    }
}

/// Where a liquid that also carries the share resize after it lands: each seam-local
/// line it is drawn against eases from its start to its end at the shared resize speed,
/// and the whole drawing is stretched along with them.
#[derive(Clone, Debug)]
struct Carry {
    /// A's and B's start cells, in world units.
    from: [Tile; 2],
    /// The final cells on the same sides: B's, then A's.
    to: [Tile; 2],
    /// The farthest any edge moves on each axis over the whole move, in world units.
    reach: glam::Vec2,
}

/// A piecewise-linear stretch of seam-local `x` and `y`, as start and stretched lines.
struct Warp {
    x: [(f64, f64); 3],
    y: [(f64, f64); 5],
}

impl Warp {
    fn line(value: f64, lines: &[(f64, f64)]) -> f64 {
        let segment = lines
            .windows(2)
            .find(|pair| value <= pair[1].0 && pair[1].0 - pair[0].0 > EPSILON)
            .or_else(|| {
                lines
                    .windows(2)
                    .rev()
                    .find(|pair| pair[1].0 - pair[0].0 > EPSILON)
            });
        let Some([(a, a1), (b, b1)]) = segment.map(|pair| [pair[0], pair[1]]) else {
            return value;
        };
        a1 + (value - a) * (b1 - a1) / (b - a)
    }

    fn quad(&self, quad: Quad) -> Quad {
        Quad {
            x0: Self::line(quad.x0, &self.x),
            y0: Self::line(quad.y0, &self.y),
            x1: Self::line(quad.x1, &self.x),
            y1: Self::line(quad.y1, &self.y),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Liquid {
    /// A in the left cell, then B in the right.
    pub(super) pair: [usize; 2],
    /// Whether seam-local `y` runs against world `y`.
    flip: bool,
    padding: f64,
    /// The edge travel a head may make in one tick without jumping.
    cap: f64,
    left: Quad,
    right: Quad,
    /// Where the first lane of the shared edge meets the second.
    lane: f64,
    /// Ticks of the fill, cross and retreat phases.
    pub(super) spans: [usize; 3],
    /// Ticks of the whole move, from the fixed duration table.
    ticks: usize,
    /// Both heads on every tick, until both arrive.
    heads: Vec<[Quad; 2]>,
    space: Space,
    carry: Option<Carry>,
}

impl Liquid {
    /// The swap of `pair`'s cells in `from`, or `None` when the tiles share no column
    /// seam whose ends each belong to one of them, or the shared edge cannot pass both
    /// heads at their floors.
    pub(super) fn plan(
        from: &Layout,
        pair: [usize; 2],
        space: Space,
        ticks: usize,
    ) -> Option<Self> {
        let [mut a, mut b] = pair;
        let mut left = Rect::from_tile(from.gutters[a]?);
        let mut right = Rect::from_tile(from.gutters[b]?);
        if (left.high.x - right.low.x).abs() > EPSILON {
            std::mem::swap(&mut a, &mut b);
            std::mem::swap(&mut left, &mut right);
        }
        if (left.high.x - right.low.x).abs() > EPSILON {
            return None;
        }
        [true, false].into_iter().find_map(|flip| {
            let local = |rect: Rect| to_local(rect, flip);
            let (p, q) = (local(left), local(right));
            let start = p.y0.max(q.y0);
            let end = p.y1.min(q.y1);
            let staggered =
                (q.y0 - start).abs() < EPSILON && (p.y1 - end).abs() < EPSILON;
            (staggered && end - start > EPSILON)
                .then(|| Self::build(from, [a, b], flip, [p, q], space, ticks, None))
                .flatten()
        })
    }

    fn build(
        from: &Layout,
        pair: [usize; 2],
        flip: bool,
        [p, q]: [Quad; 2],
        space: Space,
        ticks: usize,
        cap: Option<f64>,
    ) -> Option<Self> {
        let padding = f64::from(space.gap) * 0.5;
        let glass = |id: usize| Some(to_local(Rect::from_tile(from.tiles[id]?), flip));
        let starts = [glass(pair[0])?, glass(pair[1])?];
        let ends = [starts[1], starts[0]];
        let aspects = ends.map(|end| end.width() / end.height());
        let floors = pair.map(|id| from.minimum_head(id).as_dvec2());
        let (seam, first, last) = (p.x1, q.y0, p.y1);
        // Each head crosses into the other cell, whose glass bounds it, at least as wide as
        // its final aspect needs.
        let rooms = [q.width() - 2.0 * padding, p.width() - 2.0 * padding];
        let needs: [f64; 2] =
            std::array::from_fn(|k| floors[k].y.max(floors[k].x / aspects[k]));
        if (0..2).any(|k| needs[k] * aspects[k] > rooms[k] + EPSILON) {
            return None;
        }
        let lowest = first + needs[0] + 2.0 * padding;
        let highest = last - needs[1] - 2.0 * padding;
        if lowest > highest + TOLERANCE {
            return None;
        }
        let lane = f64::midpoint(first, last)
            .max(lowest)
            .min(highest.max(lowest));
        let heights = [
            (lane - first - 2.0 * padding).min(rooms[0] / aspects[0]),
            (last - lane - 2.0 * padding).min(rooms[1] / aspects[1]),
        ];
        let bands = [
            (first + padding, lane - padding),
            (lane + padding, last - padding),
        ];
        let lanes: [[Quad; 3]; 2] = std::array::from_fn(|k| {
            let far = if k == 0 {
                q.x1 - padding
            } else {
                p.x0 + padding
            };
            lane_path(k, starts[k], ends[k], bands[k], heights[k], far)
        });
        let mut liquid = Self {
            pair,
            flip,
            padding,
            // Glass is stored as `f32`, so a step at the cap could round past it.
            cap: cap.unwrap_or(f64::from(space.motion.speed.jump_px()) - TOLERANCE),
            space,
            left: p,
            right: q,
            lane,
            spans: [0; 3],
            ticks,
            heads: Vec::new(),
            carry: None,
        };
        let travels = [
            (last - lane)
                .max(lane - first)
                .max(starts[0].travel(lanes[0][0]))
                .max(starts[1].travel(lanes[1][0])),
            lanes[0][0]
                .travel(lanes[0][1])
                .max(lanes[1][0].travel(lanes[1][1])),
            (seam - p.x0).max(q.x1 - seam),
        ];
        let regions = ticks - ticks / ARRIVAL_SHARE;
        #[expect(clippy::cast_possible_truncation, reason = "edge travel fits f32")]
        let weights = travels.map(|travel| travel as f32);
        liquid.spans = super::super::timing::split(regions, weights);
        let [fill, cross, ..] = liquid.spans;
        for tick in 0..=fill + cross {
            liquid.heads.push(std::array::from_fn(|k| {
                if tick <= fill {
                    starts[k].lerp(lanes[k][0], progress(tick, fill))
                } else {
                    lanes[k][0].lerp(lanes[k][1], progress(tick - fill, cross))
                }
            }));
        }
        let paths =
            std::array::from_fn(|k| Path::new(lanes[k][1], lanes[k][2], ends[k]));
        liquid.arrive(&paths, ticks)?;
        Some(liquid)
    }

    /// Moves each crossed head along its path to its final glass as far as its colour
    /// and the edge cap allow, one tick at a time, and never slower than spreading what
    /// is left of each path evenly over the ticks left before tick `ticks`. Both ends of each path clear the head's floor and
    /// its size moves monotonically between them.
    fn arrive(&mut self, paths: &[Path; 2], ticks: usize) -> Option<()> {
        let mut progress = [0.0_f64; 2];
        let mut tick = self.heads.len();
        let settled = self.spans.iter().sum::<usize>();
        while (0..2).any(|k| progress[k] < paths[k].length) {
            if tick > ticks {
                return None;
            }
            let left = f64::from(u32::try_from(ticks + 1 - tick).ok()?);
            let regions = self.regions(tick);
            for k in 0..2 {
                // Once the regions settle nothing forces a squeeze any further.
                progress[k] = if progress[k] < paths[k].squeeze() && tick < settled {
                    self.squeeze(&paths[k], progress[k], &regions[k])?
                } else {
                    let stride = ((paths[k].length - progress[k]) / left).max(self.cap);
                    self.advance(&paths[k], progress[k], stride, &regions[k])?
                };
            }
            self.heads
                .push(std::array::from_fn(|k| paths[k].at(progress[k])));
            tick += 1;
        }
        Some(())
    }

    /// The nearest point along `path`'s squeeze, at most the cap past `at`, whose head
    /// stays on `colour`; `None` when even the cap's reach is off it.
    fn squeeze(&self, path: &Path, at: f64, colour: &[Quad]) -> Option<f64> {
        let on_colour = |at: f64| fills(path.at(at).grown(self.padding), colour);
        let mut high = (at + self.cap).min(path.squeeze());
        if !on_colour(high) {
            return None;
        }
        let mut low = at;
        if on_colour(low) {
            return Some(low);
        }
        // Each narrower head lies inside the wider one, so the colour bounds one cut.
        for _ in 0..SQUEEZE_STEPS {
            let mid = f64::midpoint(low, high);
            if on_colour(mid) {
                high = mid;
            } else {
                low = mid;
            }
        }
        // A narrower head stays on colour, so a margin keeps the cut clear of rounding.
        Some((high + TOLERANCE).min(path.squeeze()))
    }

    /// The furthest point along `path`, at most `step` past `at`, whose head stays on
    /// `colour`, probing the way there; `None` when the head at `at` itself is off it.
    fn advance(&self, path: &Path, at: f64, step: f64, colour: &[Quad]) -> Option<f64> {
        let on_colour = |at: f64| fills(path.at(at).grown(self.padding), colour);
        let reach = |probe: u32| {
            (at + step * f64::from(probe) / f64::from(HEAD_PROBES)).min(path.length)
        };
        if on_colour(reach(HEAD_PROBES)) {
            return Some(reach(HEAD_PROBES));
        }
        match (1..HEAD_PROBES)
            .map(reach)
            .take_while(|&next| on_colour(next))
            .last()
        {
            Some(reached) => Some(reached),
            None => on_colour(at).then_some(at),
        }
    }

    pub(super) fn duration(&self) -> usize {
        self.ticks
    }

    /// How far this liquid has carried the share resize after it on `tick`, on each axis;
    /// `None` when it lands in its own cells.
    pub(super) fn drift_at(&self, tick: usize) -> Option<glam::Vec2> {
        self.carry.as_ref()?;
        #[expect(clippy::cast_precision_loss, reason = "tick counts are small")]
        let fraction = (tick.min(self.ticks) as f32) / (self.ticks.max(1) as f32);
        Some(super::swap::smoothstep(glam::Vec2::splat(fraction)))
    }

    fn warp(&self, tick: usize) -> Option<Warp> {
        let carry = self.carry.as_ref()?;
        let drift = self.drift_at(tick)? * carry.reach;
        let [p, q] = std::array::from_fn(|k| {
            let cell = super::swap::eased(carry.from[k], carry.to[k], drift);
            to_local(Rect::from_tile(cell), self.flip)
        });
        let (left, right) = (self.left, self.right);
        let share = (self.lane - right.y0) / (left.y1 - right.y0);
        Some(Warp {
            x: [(left.x0, p.x0), (left.x1, p.x1), (right.x1, q.x1)],
            y: [
                (left.y0, p.y0),
                (right.y0, q.y0),
                (self.lane, q.y0 + share * (p.y1 - q.y0)),
                (left.y1, p.y1),
                (right.y1, q.y1),
            ],
        })
    }

    /// This liquid, planned from `from`, carrying on into `target`, a share resize of
    /// its own end, with every edge moving at most `reach` on each axis; `None` when the
    /// cells in `target` no longer meet as this liquid's do, or a head would drop below
    /// its floor or jump.
    pub(super) fn retargeted(
        &self,
        from: &Layout,
        target: &Layout,
        reach: glam::Vec2,
    ) -> Option<Self> {
        let [a, b] = self.pair;
        let cells =
            [self.left, self.right].map(|quad| from_local(quad, self.flip).tile());
        let to = [target.gutters[b]?, target.gutters[a]?];
        let [p, q] = to.map(|cell| to_local(Rect::from_tile(cell), self.flip));
        let (left, right) = (self.left, self.right);
        let starts = [left.y0, right.y0, left.y1, right.y1];
        let ends = [p.y0, q.y0, p.y1, q.y1];
        let ordered = starts.windows(2).zip(ends.windows(2)).all(|(start, end)| {
            let tied = start[1] - start[0] < EPSILON;
            end[1] - end[0] > -TOLERANCE && (!tied || end[1] - end[0] < TOLERANCE)
        });
        if !ordered || (p.x1 - q.x0).abs() > TOLERANCE || q.y0 >= p.y1 {
            return None;
        }
        let carry = Carry {
            from: cells,
            to,
            reach,
        };
        // The stretch magnifies each head step and the carried resize adds to it, so the
        // heads are replanned under a cap that leaves room for both.
        let mut probe = self.clone();
        probe.carry = Some(carry.clone());
        let warp = probe.warp(self.ticks)?;
        let stretch = warp
            .x
            .windows(2)
            .chain(warp.y.windows(2))
            .filter(|pair| pair[1].0 - pair[0].0 > EPSILON)
            .map(|pair| (pair[1].1 - pair[0].1) / (pair[1].0 - pair[0].0))
            .fold(1.0_f64, f64::max);
        let pixels =
            (reach * crate::tile_planner::model::framing::VIEWPORT * 0.5).max_element();
        #[expect(clippy::cast_precision_loss, reason = "tick counts are small")]
        let drift = 1.5 * f64::from(pixels) / self.ticks as f64;
        let cap = (self.cap - drift) / stretch;
        if cap <= EPSILON {
            return None;
        }
        let mut carried = Self::build(
            from,
            self.pair,
            self.flip,
            [left, right],
            self.space,
            self.ticks,
            Some(cap),
        )?;
        carried.cap = self.cap;
        carried.carry = Some(carry);
        let floors = self.pair.map(|id| target.minimum_head(id).as_dvec2());
        let heads: Vec<[Quad; 2]> = (0..=self.ticks)
            .map(|tick| {
                std::array::from_fn(|k| {
                    if tick == 0 {
                        self.heads[0][k]
                    } else {
                        carried.head(tick, k)
                    }
                })
            })
            .collect();
        let squeezed = heads[1..self.ticks].iter().any(|pair| {
            pair.iter().zip(&floors).any(|(head, floor)| {
                head.width() < floor.x - TOLERANCE
                    || head.height() < floor.y - TOLERANCE
            })
        });
        let jumps = heads.windows(2).any(|ticks| {
            ticks[0].iter().zip(&ticks[1]).any(|(before, after)| {
                [
                    after.x0 - before.x0,
                    after.y0 - before.y0,
                    after.x1 - before.x1,
                    after.y1 - before.y1,
                ]
                .iter()
                .any(|delta| delta.abs() > self.cap)
            })
        });
        if squeezed || jumps {
            return None;
        }
        for (k, id) in [(0, a), (1, b)] {
            let tile = carried.world(carried.head(self.ticks, k));
            let want = target.tiles[id]?;
            if (tile.low - want.low).abs().max_element() > 1e-5
                || (tile.high - want.high).abs().max_element() > 1e-5
            {
                return None;
            }
        }
        Some(carried)
    }

    pub(super) fn heap_bytes(&self) -> u128 {
        super::buffer_bytes(&self.heads)
    }

    /// Each tile's cells on `tick`: A's, then B's.
    fn regions(&self, tick: usize) -> [Vec<Quad>; 2] {
        let (p, q, seam, lane) = (self.left, self.right, self.left.x1, self.lane);
        let quad = |x0, y0, x1, y1| Quad { x0, y0, x1, y1 };
        let [fill, cross, retreat] = self.spans;
        let (a, b) = if tick <= fill + cross {
            let f = progress(tick, fill);
            let cut_p = p.y1 - f * (p.y1 - lane);
            let cut_q = q.y0 + f * (lane - q.y0);
            (
                vec![quad(p.x0, p.y0, seam, cut_p), quad(seam, q.y0, q.x1, cut_q)],
                vec![quad(p.x0, cut_p, seam, p.y1), quad(seam, cut_q, q.x1, q.y1)],
            )
        } else {
            let r = progress(tick - fill - cross, retreat);
            let (behind_a, behind_b) =
                (p.x0 + r * (seam - p.x0), q.x1 - r * (q.x1 - seam));
            (
                vec![
                    quad(behind_a, p.y0, seam, lane),
                    quad(seam, q.y0, q.x1, lane),
                    quad(behind_b, lane, q.x1, q.y1),
                ],
                vec![
                    quad(p.x0, p.y0, behind_a, lane),
                    quad(p.x0, lane, seam, p.y1),
                    quad(seam, lane, behind_b, q.y1),
                ],
            )
        };
        let warp = self.warp(tick);
        [a, b].map(|quads| {
            quads
                .into_iter()
                .filter(|quad| quad.present())
                .map(|quad| warp.as_ref().map_or(quad, |warp| warp.quad(quad)))
                .collect()
        })
    }

    fn head(&self, tick: usize, k: usize) -> Quad {
        let head = self.heads[tick.min(self.heads.len() - 1)][k];
        match self.warp(tick) {
            Some(warp) => warp.quad(head.grown(self.padding)).grown(-self.padding),
            None => head,
        }
    }

    fn world(&self, quad: Quad) -> Tile {
        from_local(quad, self.flip).tile()
    }

    /// Writes both tiles' heads and head cells into `frame`.
    pub(super) fn apply(&self, frame: &mut Layout, tick: usize) {
        for (k, &id) in self.pair.iter().enumerate() {
            let head = self.head(tick, k);
            frame.tiles[id] = Some(self.world(head));
            frame.gutters[id] = Some(self.world(head.grown(self.padding)));
        }
    }

    /// Each tile's glass outside its head, with no gutter between pieces of one tile and
    /// no piece that rounds to nothing.
    pub(super) fn trails(&self, tick: usize) -> Vec<(usize, Tile)> {
        if tick == 0 || tick >= self.duration() {
            return Vec::new();
        }
        let regions = self.regions(tick);
        (0..2)
            .flat_map(|k| {
                let head = self.head(tick, k);
                eroded(&regions[k], self.padding)
                    .into_iter()
                    .flat_map(move |glass| glass.minus(head))
                    .map(move |tail| (self.pair[k], self.world(tail)))
                    .filter(|(_, tail)| tail.high.cmpgt(tail.low).all())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// Every cell of both tiles, for gutter cover.
    #[cfg(test)]
    pub(super) fn gutter_cells(&self, tick: usize) -> Vec<(Tile, glam::Vec2)> {
        if tick == 0 || tick >= self.duration() {
            return Vec::new();
        }
        #[expect(clippy::cast_possible_truncation, reason = "a gutter fits f32")]
        let gap = (2.0 * self.padding) as f32;
        let padding =
            glam::Vec2::splat(gap) / crate::tile_planner::model::framing::VIEWPORT;
        self.regions(tick)
            .into_iter()
            .flatten()
            .map(|quad| (self.world(quad), padding))
            .collect()
    }
}

/// Head `k`'s way through its lane at `height`: where it ends the fill, where it ends the
/// crossing, and where a narrowing head ends its squeeze before growing into `end`.
///
/// A head narrowing into the other cell keeps its start aspect at the lane's height and
/// slides until its leading edge meets the other cell's `far` side, so its content keeps
/// the largest scale the lane allows. Any other head keeps its own glass's width and
/// crosses at its final aspect to its final glass's centre.
fn lane_path(
    k: usize,
    start: Quad,
    end: Quad,
    (low, high): (f64, f64),
    height: f64,
    far: f64,
) -> [Quad; 3] {
    let box_at = |centre: f64, size: DVec2| {
        let half = size * 0.5;
        let y = start
            .centre()
            .y
            .clamp(low + half.y, (high - half.y).max(low + half.y));
        Quad {
            x0: centre - half.x,
            y0: y - half.y,
            x1: centre + half.x,
            y1: y + half.y,
        }
    };
    // Clipped to its final glass, whose edges are stored as `f32`.
    let within = |head: Quad| Quad {
        x0: head.x0.max(end.x0),
        x1: head.x1.min(end.x1),
        ..head
    };
    let aspect = |quad: Quad| quad.width() / quad.height();
    if aspect(start) > aspect(end) + EPSILON {
        let lane = (high - low).min(start.height());
        let size = DVec2::new(lane * aspect(start), lane);
        let own = box_at(start.centre().x, size);
        let centre = if k == 0 {
            end.centre().x.min(far - size.x * 0.5)
        } else {
            end.centre().x.max(far + size.x * 0.5)
        };
        let crossed = box_at(centre, size);
        return [own, crossed, within(crossed)];
    }
    let own = Quad {
        y0: start.y0.max(low),
        y1: start.y1.min(high),
        ..start
    };
    let crossed = within(box_at(
        end.centre().x,
        DVec2::new(height * aspect(end), height),
    ));
    [own, crossed, crossed]
}

fn progress(elapsed: usize, span: usize) -> f64 {
    f64::from(super::super::timing::progress(elapsed, span))
}

fn to_local(rect: Rect, flip: bool) -> Quad {
    let sign = if flip { -1.0 } else { 1.0 };
    let (a, b) = (rect.low.y * sign, rect.high.y * sign);
    Quad {
        x0: rect.low.x,
        y0: a.min(b),
        x1: rect.high.x,
        y1: a.max(b),
    }
}

fn from_local(quad: Quad, flip: bool) -> Rect {
    let sign = if flip { -1.0 } else { 1.0 };
    let (a, b) = (quad.y0 * sign, quad.y1 * sign);
    Rect {
        low: DVec2::new(quad.x0, a.min(b)),
        high: DVec2::new(quad.x1, a.max(b)),
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::super::{
        construct::{Builder, Motion},
        sequence::Sequence,
        swap::Swap,
    };
    use super::*;

    const GAP: f32 = 4.0;

    /// Design units across and up the field; `layout` stretches them onto it.
    const DESIGN: DVec2 = DVec2::new(600.0, 400.0);

    fn field() -> Rect {
        Builder::new(Layout::default(), space()).field
    }

    /// Pixels per design unit along the seam.
    fn scale() -> DVec2 {
        let field = field();
        (field.high - field.low) / DESIGN
    }

    /// A layout of design cells `[x0, y0, x1, y1]`, y up, stretched onto the field, each
    /// tile's glass inset by half the gutter.
    fn layout(cells: &[[f64; 4]]) -> Layout {
        layout_with(GAP, cells)
    }

    /// [`layout`] with a `gap` px gutter.
    fn layout_with(gap: f32, cells: &[[f64; 4]]) -> Layout {
        let (low, scale) = (field().low, scale());
        let rect = |r: [f64; 4], inset: f64| {
            Rect {
                low: low + DVec2::new(r[0], r[1]) * scale + inset,
                high: low + DVec2::new(r[2], r[3]) * scale - inset,
            }
            .tile()
        };
        Layout {
            gutters: cells.iter().map(|&cell| Some(rect(cell, 0.0))).collect(),
            tiles: cells
                .iter()
                .map(|&cell| Some(rect(cell, f64::from(gap) * 0.5)))
                .collect(),
            ..Layout::default()
        }
    }

    fn space() -> Space {
        Space::new(GAP, 1.0)
    }

    fn area(quad: Quad) -> f64 {
        quad.width() * quad.height()
    }

    fn overlap(a: Quad, b: Quad) -> f64 {
        let w = a.x1.min(b.x1) - a.x0.max(b.x0);
        let h = a.y1.min(b.y1) - a.y0.max(b.y0);
        w.max(0.0) * h.max(0.0)
    }

    /// Whether `a` and `b` share an edge segment, to within `gap` across it.
    fn touching(a: Quad, b: Quad, gap: f64) -> bool {
        let along_x = a.x1.min(b.x1) - a.x0.max(b.x0);
        let along_y = a.y1.min(b.y1) - a.y0.max(b.y0);
        (along_x > EPSILON && along_y.abs() < gap)
            || (along_y > EPSILON && along_x.abs() < gap)
    }

    /// Whether `quads` form one piece, joined by edges matching to within `gap`.
    fn connected(quads: &[Quad], gap: f64) -> bool {
        let mut reached = vec![false; quads.len()];
        let mut stack = vec![0];
        while let Some(index) = stack.pop() {
            if std::mem::replace(&mut reached[index], true) {
                continue;
            }
            stack.extend(
                (0..quads.len())
                    .filter(|&other| touching(quads[index], quads[other], gap)),
            );
        }
        reached.into_iter().all(|reached| reached)
    }

    /// The single liquid of a one-pair landing swap.
    fn liquid(swap: &Swap) -> &Liquid {
        let [liquid] = swap.liquids() else {
            panic!("the pair swaps as a liquid");
        };
        liquid
    }

    /// Asserts that on `tick` the two tiles partition the pair's cells, each tile is one
    /// connected region of at most three rectangles, and each head sits on its own colour
    /// above its floor.
    fn check_regions(from: &Layout, liquid: &Liquid, tick: usize) {
        let (p, q) = (liquid.left, liquid.right);
        let regions = liquid.regions(tick);
        let all: Vec<_> = regions.iter().flatten().copied().collect();
        let total: f64 = all.iter().map(|&quad| area(quad)).sum();
        assert!((total - area(p) - area(q)).abs() < 1e-3, "cover at {tick}");
        for (index, &quad) in all.iter().enumerate() {
            assert!(covered(quad, &[p, q]), "outside the pair at {tick}");
            assert!(
                all[..index]
                    .iter()
                    .all(|&other| overlap(quad, other) < 1e-6),
                "overlap at {tick}"
            );
        }
        for (k, quads) in regions.iter().enumerate() {
            assert!(
                quads.len() <= 3 && connected(quads, EPSILON),
                "tile {k} at {tick}"
            );
            let head = liquid.head(tick, k);
            assert!(
                covered(head.grown(liquid.padding), quads),
                "head {k} at {tick}"
            );
            let floor = from.minimum_head(liquid.pair[k]).as_dvec2();
            let size = DVec2::new(head.width(), head.height());
            assert!(size.cmpge(floor - 0.001).all(), "floor {k} at {tick}");
        }
    }

    /// Asserts that each tile gains only ground within one step of its own region or of
    /// the pair's outer boundary, so every cut moves at most one step a tick.
    fn check_cuts(liquid: &Liquid, tick: usize, step: f64) {
        let (p, q) = (liquid.left, liquid.right);
        let frame = Quad {
            x0: p.x0.min(q.x0),
            y0: p.y0.min(q.y0),
            x1: p.x1.max(q.x1),
            y1: p.y1.max(q.y1),
        }
        .grown(2.0 * step);
        let outside: Vec<_> = frame
            .minus(p)
            .into_iter()
            .flat_map(|quad| quad.minus(q))
            .collect();
        let (before, after) = (liquid.regions(tick - 1), liquid.regions(tick));
        for k in 0..2 {
            let reach: Vec<_> = before[k]
                .iter()
                .chain(&outside)
                .map(|quad| quad.grown(step + 1e-6))
                .collect();
            assert!(
                after[k].iter().all(|&quad| covered(quad, &reach)),
                "edge speed {k} at {tick}"
            );
        }
    }

    /// Asserts that head `k` steps within the cap towards the other cell, never shrinks
    /// once it has grown, and after crossing changes aspect only towards its final glass's.
    fn check_head_step(liquid: &Liquid, k: usize, tick: usize, step: f64) {
        let (old, new) = (liquid.head(tick - 1, k), liquid.head(tick, k));
        assert!(old.travel(new) <= step + 1e-3, "head step {k} at {tick}");
        let toward = if k == 0 { 1.0 } else { -1.0 };
        let advance = (new.centre().x - old.centre().x) * toward;
        assert!(advance >= -1e-6, "head {k} backtracks at {tick}");
        let growth = |tick: usize| {
            let (old, new) = (liquid.head(tick - 1, k), liquid.head(tick, k));
            DVec2::new(new.width() - old.width(), new.height() - old.height())
        };
        if (1..tick).any(|earlier| growth(earlier).max_element() > 1e-6) {
            assert!(
                growth(tick).min_element() >= -1e-6,
                "head {k} shrinks at {tick}"
            );
        }
        if tick <= liquid.spans[0] + liquid.spans[1] {
            return;
        }
        let aspect = |quad: Quad| quad.width() / quad.height();
        let end = aspect(liquid.head(liquid.duration(), k));
        assert!(
            (aspect(new) - end).abs() <= (aspect(old) - end).abs() + 1e-6,
            "head {k} distorts"
        );
    }

    /// Asserts that each tile's head and tails on `tick` form one connected piece of glass.
    fn check_glass(swap: &Swap, liquid: &Liquid, tick: usize) {
        let (frame, tails) = (swap.sample(tick), swap.trails(tick));
        for &id in &liquid.pair {
            let parts: Vec<_> = std::iter::once(frame.tiles[id].unwrap())
                .chain(tails.iter().filter(|tail| tail.0 == id).map(|tail| tail.1))
                .map(|tile| to_local(Rect::from_tile(tile), liquid.flip))
                .collect();
            // Glass is stored as `f32`, so pieces of one tile meet only to within that.
            assert!(connected(&parts, TOLERANCE), "glass {id} splits at {tick}");
        }
    }

    /// Asserts the geometry rules of a liquid swap on every tick, then the scheduled
    /// sequence's own audit of cover, overlap, floors and continuity.
    fn certify(from: &Layout, swap: &Swap) {
        let liquid = liquid(swap);
        let speed = space().motion.speed;
        assert_eq!(
            swap.duration(),
            speed.ticks(crate::tile_planner::timing::Move::LiquidSwap)
        );
        let step = f64::from(speed.jump_px());
        let crossed = liquid.spans[0] + liquid.spans[1];
        check_regions(from, liquid, 0);
        for tick in 1..=liquid.duration() {
            check_regions(from, liquid, tick);
            check_cuts(liquid, tick, step);
            check_head_step(liquid, 0, tick, step);
            check_head_step(liquid, 1, tick, step);
            check_glass(swap, liquid, tick);
        }
        // A head that grows after crossing stops growing on the tick it stops moving.
        for k in 0..2 {
            let last = liquid.head(liquid.duration(), k);
            let first_tick = |done: &dyn Fn(Quad) -> bool| {
                (crossed..=liquid.duration()).find(|&tick| done(liquid.head(tick, k)))
            };
            let size = |head: Quad| DVec2::new(head.width(), head.height());
            let full = size(last);
            if size(liquid.head(crossed, k)).cmplt(full - 1e-6).any() {
                assert_eq!(
                    first_tick(&|head| size(head).distance(full) < 1e-6),
                    first_tick(&|head| head.centre().distance(last.centre()) < 1e-6),
                    "head {k} stops translating and scaling apart"
                );
            }
        }
        let landed = swap.sample(swap.duration());
        for (k, &id) in liquid.pair.iter().enumerate() {
            let other = liquid.pair[1 - k];
            assert_eq!(landed.gutters[id], from.gutters[other]);
            let last = liquid.world(liquid.head(swap.duration(), k));
            let size = (last.high - last.low)
                - (landed.tiles[id].unwrap().high - landed.tiles[id].unwrap().low);
            assert!(
                size.abs().max_element() < 1e-5,
                "head {k} lands on its glass"
            );
        }
        for tick in 0..=swap.duration() {
            let frame = swap.sample(tick);
            for id in (0..from.tiles.len()).filter(|id| !liquid.pair.contains(id)) {
                assert_eq!(frame.gutters[id], from.gutters[id], "neighbour {id} moved");
            }
        }
        Sequence::new(
            from.clone(),
            swap.target().clone(),
            vec![Motion::Exchange(Box::new(
                Swap::landing(from, &[liquid.pair], space()).unwrap(),
            ))],
        )
        .audit(space());
    }

    fn landed(from: &Layout, pair: [usize; 2]) -> Swap {
        Swap::landing(from, &[pair], space()).expect("an eligible liquid swap")
    }

    /// The approved mock's cells, y up and squeezed into the design field: P and Q share
    /// 140 of the seam's 400 units.
    fn mock() -> Layout {
        let y = |mock: f64| 400.0 * (1.0 - mock / 520.0);
        layout(&[
            [0.0, y(320.0), 300.0, y(100.0)],
            [300.0, y(440.0), 600.0, y(180.0)],
            [0.0, y(100.0), 300.0, 400.0],
            [0.0, 0.0, 300.0, y(320.0)],
            [300.0, y(180.0), 600.0, 400.0],
            [300.0, 0.0, 600.0, y(440.0)],
        ])
    }

    #[test]
    fn the_approved_mock_pair_flows_past_each_other() {
        let from = mock();
        let swap = landed(&from, [0, 1]);
        certify(&from, &swap);
        assert!(liquid(&swap).flip, "A takes the upper lane, as in the mock");
    }

    /// Two bottom tiles, the left `shared` pixels tall and the right half the field,
    /// so they share `shared` pixels of the seam, each under a neighbour.
    fn staggered(shared: f64) -> Layout {
        let top = shared / scale().y;
        let mut layout = layout(&[
            [0.0, 0.0, 300.0, top],
            [300.0, 0.0, 600.0, 200.0],
            [0.0, top, 300.0, 400.0],
            [300.0, 200.0, 600.0, 400.0],
        ]);
        Builder::columns(&mut layout, &[vec![2, 0], vec![1, 3]]);
        layout
    }

    #[test]
    fn a_narrow_tile_crosses_as_tall_as_its_lane_into_a_wide_cell() {
        let mut from = layout(&[
            [0.0, 0.0, 480.0, 220.0],
            [480.0, 0.0, 600.0, 300.0],
            [0.0, 220.0, 480.0, 400.0],
            [480.0, 300.0, 600.0, 400.0],
        ]);
        Builder::columns(&mut from, &[vec![2, 0], vec![1, 3]]);
        let swap = landed(&from, [0, 1]);
        certify(&from, &swap);
        // Its own cell would cap a head at the wide cell's aspect well below the lane.
        let liquid = liquid(&swap);
        let k = usize::from(liquid.pair[1] == 1);
        let own = if k == 0 { liquid.left } else { liquid.right };
        let end = liquid.head(liquid.duration(), k);
        let capped = (own.width() - 2.0 * liquid.padding) * end.height() / end.width();
        let crossing = liquid.spans[0] + liquid.spans[1];
        assert!(liquid.head(crossing, k).height() > 1.5 * capped);
    }

    #[test]
    fn a_staggered_pair_at_the_threshold_swaps_as_a_liquid() {
        // Two 16 px heads, each inside 2 px of glass inset on both sides of its lane.
        let from = staggered(40.0);
        certify(&from, &landed(&from, [0, 1]));
    }

    #[test]
    fn a_narrow_pair_at_the_widest_gutter_swaps_as_a_liquid() {
        // Each remnant retreats whole to the seam, so no sliver of glass erodes away.
        let gap = 20.0;
        let mut from = layout_with(
            gap,
            &[
                [0.0, 0.0, 30.0, 82.0],
                [30.0, 0.0, 90.0, 200.0],
                [0.0, 82.0, 30.0, 400.0],
                [30.0, 200.0, 90.0, 400.0],
                [90.0, 0.0, 600.0, 400.0],
            ],
        );
        Builder::columns(&mut from, &[vec![2, 0], vec![1, 3], vec![4]]);
        let space = Space::new(gap, 1.0);
        assert!(from.heads_fit());
        let swap = Swap::landing(&from, &[[0, 1]], space).unwrap();
        let liquid = liquid(&swap);
        for tick in 0..=liquid.duration() {
            check_regions(&from, liquid, tick);
            check_glass(&swap, liquid, tick);
        }
        Sequence::new(
            from.clone(),
            swap.target().clone(),
            vec![Motion::Exchange(Box::new(
                Swap::landing(&from, &[[0, 1]], space).unwrap(),
            ))],
        )
        .audit(space);
    }

    #[test]
    fn a_hairline_gutter_keeps_the_tiles_apart() {
        // Erosion by a quarter of a thousandth of a pixel still keeps each tile's glass
        // inside its own cells.
        let gap = 0.0005;
        let mut from = layout_with(
            gap,
            &[
                [0.0, 0.0, 300.0, 120.0],
                [300.0, 0.0, 600.0, 200.0],
                [0.0, 120.0, 300.0, 400.0],
                [300.0, 200.0, 600.0, 400.0],
            ],
        );
        Builder::columns(&mut from, &[vec![2, 0], vec![1, 3]]);
        let space = Space::new(gap, 1.0);
        let swap = Swap::landing(&from, &[[0, 1]], space).unwrap();
        assert_eq!(swap.liquids().len(), 1);
        Sequence::new(
            from.clone(),
            swap.target().clone(),
            vec![Motion::Exchange(Box::new(swap))],
        )
        .audit(space);
    }

    #[test]
    fn below_the_threshold_the_rows_align_and_roll() {
        let from = staggered(39.0);
        assert!(Liquid::plan(&from, [0, 1], space(), 80).is_none());
        assert!(Swap::landing(&from, &[[0, 1]], space()).is_none());
        let mut builder = Builder::new(from.clone(), space());
        builder.roll(0, 1);
        let kinds: Vec<_> = builder
            .moves
            .iter()
            .map(|motion| matches!(motion, Motion::Exchange(_)))
            .collect();
        assert_eq!(kinds, [false, true, false], "align, roll, settle");
        Sequence::new(from, builder.current, builder.moves).audit(space());
    }

    #[test]
    fn a_full_height_pair_swaps_as_a_liquid() {
        let from = layout(&[[0.0, 0.0, 300.0, 400.0], [300.0, 0.0, 600.0, 400.0]]);
        let swap = landed(&from, [0, 1]);
        certify(&from, &swap);
        // Aligned cells leave each tile an L: one band per lane, no step between.
        let liquid = liquid(&swap);
        for tick in 0..=liquid.duration() {
            for quads in liquid.regions(tick) {
                let mut bands: Vec<_> = quads.iter().map(|q| (q.y0, q.y1)).collect();
                bands.dedup_by(|a, b| {
                    (a.0 - b.0).abs() < EPSILON && (a.1 - b.1).abs() < EPSILON
                });
                assert!(bands.len() <= 2, "a step at {tick}");
            }
        }
    }

    #[test]
    fn a_tile_beside_a_singleton_swaps_with_it_in_one_move() {
        let mut from = layout(&[
            [0.0, 200.0, 300.0, 400.0],
            [0.0, 0.0, 300.0, 200.0],
            [300.0, 0.0, 600.0, 400.0],
        ]);
        Builder::columns(&mut from, &[vec![0, 1], vec![2]]);
        let mut builder = Builder::new(from.clone(), space());
        builder.roll(0, 2);
        let [Motion::Exchange(swap)] = builder.moves.as_slice() else {
            panic!("one liquid swap, no transfers");
        };
        certify(&from, swap);
    }

    #[test]
    fn a_six_to_one_pair_swaps_as_a_liquid() {
        let from = layout(&[
            [0.0, 0.0, 300.0, 400.0],
            [300.0, 0.0, 600.0, 400.0 / 6.0],
            [300.0, 400.0 / 6.0, 600.0, 400.0],
        ]);
        let swap = landed(&from, [0, 1]);
        let area = |id: usize| from.gutters[id].unwrap().area();
        assert!((area(0) / area(1) - 6.0).abs() < 1e-4);
        certify(&from, &swap);
    }

    #[test]
    fn nested_rows_fall_back() {
        // The right tile is shorter than the left at both ends of the shared edge.
        let from = layout(&[
            [0.0, 0.0, 300.0, 400.0],
            [300.0, 100.0, 600.0, 300.0],
            [300.0, 0.0, 600.0, 100.0],
            [300.0, 300.0, 600.0, 400.0],
        ]);
        assert!(Liquid::plan(&from, [0, 1], space(), 80).is_none());
    }

    #[test]
    fn a_within_column_swap_lands_on_the_other_cell() {
        let from = layout(&[[0.0, 0.0, 600.0, 60.0], [0.0, 60.0, 600.0, 400.0]]);
        let swap = landed(&from, [0, 1]);
        assert!(swap.liquids().is_empty());
        let landed = swap.sample(swap.duration());
        assert_eq!(landed.gutters[0], from.gutters[1]);
        assert_eq!(landed.gutters[1], from.gutters[0]);
        // Once the lanes have passed, each head's height moves straight to its final one.
        let lanes = (0..swap.duration())
            .find(|&tick| swap.rolling_phase(tick) == Some(2))
            .unwrap();
        for id in 0..2 {
            let heights: Vec<_> = (lanes..=swap.duration())
                .map(|tick| swap.sample(tick).tiles[id].unwrap().pixels().y)
                .collect();
            let end = *heights.last().unwrap();
            assert!(
                heights
                    .windows(2)
                    .all(|pair| (pair[1] - end).abs() <= (pair[0] - end).abs() + 1e-3),
                "{id}: {heights:?}"
            );
        }
        Sequence::new(
            from.clone(),
            swap.target().clone(),
            vec![Motion::Exchange(Box::new(swap))],
        )
        .audit(space());
    }

    proptest! {
        #![proptest_config({
            let config = crate::tile_planner::property_config(32);
            // Roughly two in three random pairs are ineligible.
            proptest::test_runner::Config { max_global_rejects: 4 * config.cases, ..config }
        })]
        /// Any staggered pair whose shared edge passes both heads swaps as a liquid
        /// that keeps every rule on every tick.
        #[test]
        fn eligible_staggered_pairs_keep_every_rule(
            seam in 40u16..560,
            mut cuts in prop::array::uniform4(0u16..=400),
            flip in any::<bool>(),
        ) {
            // P spans the lower two cuts' outer pair, Q the upper: P below, Q above,
            // sharing the middle stretch, with either end possibly flush.
            cuts.sort_unstable();
            let [low, first, last, high] = cuts.map(f64::from);
            let seam = f64::from(seam);
            prop_assume!((last - first) * scale().y >= 40.0 && last > low && high > first);
            let mut cells = vec![[0.0, low, seam, last], [seam, first, 600.0, high]];
            for (x0, x1, y0, y1) in [
                (0.0, seam, 0.0, low),
                (0.0, seam, last, 400.0),
                (seam, 600.0, 0.0, first),
                (seam, 600.0, high, 400.0),
            ] {
                if y1 > y0 {
                    cells.push([x0, y0, x1, y1]);
                }
            }
            if flip {
                for cell in &mut cells {
                    *cell = [cell[0], 400.0 - cell[3], cell[2], 400.0 - cell[1]];
                }
            }
            let from = layout(&cells);
            prop_assume!(from.heads_fit());
            // Each head crosses at its final aspect and at least 16 px on both sides, so
            // its lane must be tall enough and the narrower cell wide enough for it.
            let aspect = |id: usize| {
                let size = from.tiles[id].unwrap().pixels();
                f64::from(size.x) / f64::from(size.y)
            };
            let needs = [aspect(1), aspect(0)].map(|aspect| 16.0_f64.max(16.0 / aspect));
            let room = seam.min(600.0 - seam) * scale().x - f64::from(GAP);
            prop_assume!(needs[0] * aspect(1) <= room && needs[1] * aspect(0) <= room);
            prop_assume!(
                (last - first) * scale().y >= needs[0] + needs[1] + 2.0 * f64::from(GAP)
            );
            let swap = Swap::landing(&from, &[[0, 1]], space());
            prop_assert!(swap.is_some(), "{cells:?}");
            certify(&from, &swap.unwrap());
        }
    }
}
