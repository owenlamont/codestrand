//! Moves between two drawings of one tree: each directory travels alone, so that edges
//! may cross while files keep apart as far as timing and detours allow.
use super::{
    HALF, NODE_RADIUS, Pose, Room, Vec2,
    track::{self, around},
};
use crate::{layout::planner::expired, tile_planner::timing};
use num_traits::ToPrimitive;
use rayon::prelude::*;
use std::{collections::BTreeMap, ops::Range, time::Instant};

/// One directory's own part of a move.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Flight {
    /// The shares of the whole move between which it travels.
    pub(super) from: f32,
    pub(super) until: f32,
    /// Bends its path.
    pub(super) via: Vec2,
}

impl Flight {
    pub(super) fn local(&self, progress: f32) -> f32 {
        ((progress - self.from) / (self.until - self.from)).clamp(0.0, 1.0)
    }
}

pub(super) fn ease(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

pub(super) fn bend(a: Vec2, via: Vec2, b: Vec2, e: f32) -> Vec2 {
    a.lerp(via, e).lerp(via.lerp(b, e), e)
}

fn float(n: usize) -> f32 {
    n.to_f32().expect("a bounded count")
}

/// How finely a move is sampled for files that cover each other.
const FRAMES: usize = 96;
/// The same for edges that cross.
const MOMENTS: usize = 12;
/// The departures tried for each path, and how far paths bend, as shares of their
/// length.
const STARTS: u8 = 16;
const BENDS: [f32; 9] = [0.0, 0.2, -0.2, 0.45, -0.45, 0.8, -0.8, 1.3, -1.3];
/// What two edges that cross for a second cost, in seconds of a covered file.
const CROSSING: f32 = 0.3;
/// The most cells a [`Map`] has for each frame.
const CELLS: f32 = 150_000.0;

/// The most memory a move takes to plan, besides what grows with the tree.
pub(super) const SCRATCH: usize = 170_000 * FRAMES * size_of::<u16>();

/// `after` lands only once `first` has left its place.
#[derive(Clone, Copy)]
struct Rule {
    after: usize,
    first: usize,
    /// The share of `after`'s way at which it first touches where `first` stood.
    enter: f32,
    /// The share of `first`'s way by which it has left where `after` lands.
    leave: f32,
}

impl Rule {
    /// When the place is clear, as a share of the whole move.
    fn clear(&self, first: &Flight) -> f32 {
        first.from + self.leave * (first.until - first.from)
    }

    /// Whether it holds when directory `i` takes `flight` instead.
    fn holds(&self, flights: &[Flight], (i, flight): (usize, &Flight)) -> bool {
        let of = |j: usize| if i == j { flight } else { &flights[j] };
        of(self.after).until + 1e-4 >= self.clear(of(self.first))
    }
}

/// An order that obeys `rules`, after dropping one of each circle of them: the directory
/// with the fewest files there goes without waiting.
fn untangle(
    n: usize,
    rules: &mut Vec<Rule>,
    files: impl Fn(usize) -> usize,
) -> Vec<usize> {
    let mut waits = vec![Vec::new(); n];
    let mut frees = vec![Vec::new(); n];
    for rule in &*rules {
        waits[rule.after].push(rule.first);
        frees[rule.first].push(rule.after);
    }
    let mut pending: Vec<_> = waits.iter().map(Vec::len).collect();
    let mut ready: Vec<_> = (0..n).rev().filter(|&i| pending[i] == 0).collect();
    let (mut order, mut done) = (Vec::with_capacity(n), vec![false; n]);
    let mut left = 0;
    loop {
        while let Some(i) = ready.pop() {
            done[i] = true;
            order.push(i);
            for &after in frees[i].iter().filter(|&&after| waits[after].contains(&i)) {
                pending[after] -= 1;
                if pending[after] == 0 {
                    ready.push(after);
                }
            }
        }
        left += done[left..].iter().take_while(|&&done| done).count();
        if left == n {
            break;
        }
        // Everything left waits for something, so following that comes round.
        let mut way = vec![left];
        let mut step = vec![usize::MAX; n];
        step[left] = 0;
        let round = loop {
            let at = way[way.len() - 1];
            let next = waits[at].iter().copied().find(|&first| !done[first]);
            let next = next.expect("something it waits for");
            if step[next] != usize::MAX {
                break way.split_off(step[next]);
            }
            step[next] = way.len();
            way.push(next);
        };
        let least = (0..round.len()).min_by_key(|&k| files(round[k]));
        let least = least.expect("a circle");
        let (after, first) = (round[least], round[(least + 1) % round.len()]);
        waits[after].retain(|&other| other != first);
        pending[after] -= 1;
        if pending[after] == 0 {
            ready.push(after);
        }
    }
    rules.retain(|rule| waits[rule.after].contains(&rule.first));
    order
}

/// Every directory's place at a few moments of a move, to count crossing edges with.
struct Edges {
    parents: Vec<Option<usize>>,
    children: Vec<Vec<usize>>,
    /// By moment, then directory.
    points: Vec<Vec<Vec2>>,
}

fn crosses([a, b]: [Vec2; 2], [c, d]: [Vec2; 2]) -> bool {
    let side = |p: Vec2, q: Vec2, r: Vec2| (q - p).perp_dot(r - p);
    side(a, b, c) * side(a, b, d) < 0.0 && side(c, d, a) * side(c, d, b) < 0.0
}

impl Edges {
    /// How many edges the edge above directory `child` crosses at `moment` with
    /// directory `moved` at `at`.
    fn crossed(&self, moment: usize, child: usize, moved: usize, at: Vec2) -> usize {
        let Some(parent) = self.parents[child] else {
            return 0;
        };
        let points = &self.points[moment];
        let of = |j: usize| if j == moved { at } else { points[j] };
        let edge = [of(child), of(parent)];
        let (low, high) = (edge[0].min(edge[1]), edge[0].max(edge[1]));
        let hit = |(j, up): (usize, &Option<usize>)| {
            up.is_some_and(|up| {
                let apart = j != child && j != parent && up != child && up != parent;
                let other = [of(j), of(up)];
                apart
                    && other[0].max(other[1]).cmpge(low).all()
                    && other[0].min(other[1]).cmple(high).all()
                    && crosses(edge, other)
            })
        };
        self.parents.iter().enumerate().filter(|&x| hit(x)).count()
    }

    /// How many crossings the edges of directory `i` make over all moments with it at
    /// `path`, or none once time runs out.
    fn of(&self, i: usize, path: &[Vec2], deadline: Option<Instant>) -> usize {
        let mine = self.children[i].iter().copied().chain([i]);
        mine.take_while(|_| !expired(deadline))
            .map(|c| {
                let each = path.iter().enumerate();
                each.map(|(k, &at)| self.crossed(k, c, i, at))
                    .sum::<usize>()
            })
            .sum()
    }

    /// How many pairs cross over all moments.
    fn all(&self, deadline: Option<Instant>) -> usize {
        let edges = (0..self.parents.len()).into_par_iter();
        let each = edges.filter(|_| !expired(deadline)).map(|i| {
            let moments = self.points.iter().enumerate();
            moments
                .map(|(k, at)| self.crossed(k, i, i, at[i]))
                .sum::<usize>()
        });
        each.sum::<usize>() / 2
    }
}

/// The cells that the room of a move divides into.
#[derive(Clone, Copy)]
struct Map {
    low: Vec2,
    cell: f32,
    wide: usize,
    tall: usize,
}

impl Map {
    fn new((low, high): Room, glyph: f32) -> Self {
        let size = high - low;
        let cell = (glyph / 3.0).max((size.element_product() / CELLS).sqrt());
        let cells =
            |length: f32| (length / cell).to_usize().expect("bounded cells") + 1;
        Self {
            low,
            cell,
            wide: cells(size.x),
            tall: cells(size.y),
        }
    }

    fn cells(&self) -> usize {
        self.wide * self.tall
    }

    /// The cells under a file at `p`, a row at a time.
    fn rows(&self, p: Vec2, half: f32) -> impl Iterator<Item = Range<usize>> {
        let a = (p - half - self.low) / self.cell;
        let b = (p + half - self.low) / self.cell;
        let at = |v: f32| v.max(0.0).to_usize().unwrap_or(usize::MAX);
        let (x0, y0) = (at(a.x), at(a.y));
        // The last cell counts only where a file reaches well into it.
        let (x1, y1) = (at(b.x - 0.35).max(x0), at(b.y - 0.35).max(y0));
        let wide = self.wide;
        let (left, right) = (x0.min(wide), x1.saturating_add(1).min(wide));
        let rows = y0..=y1.min(self.tall - 1);
        rows.map(move |y| y * wide + left..y * wide + right)
    }

    /// Visits the cells under a file at `p`.
    fn visit(&self, p: Vec2, half: f32, f: impl FnMut(usize)) {
        self.rows(p, half).flatten().for_each(f);
    }
}

/// A move from one drawing to another that holds the same directories and files.
pub(super) struct Move<'a> {
    pub(super) from: &'a Pose,
    pub(super) to: &'a Pose,
    pub(super) pad: Vec2,
}

impl Move<'_> {
    /// Timed paths within `most` ticks that keep files of different directories apart as
    /// far as they can, and the ticks they take. `live` gives the ticks after departure
    /// between which each file shows. First comes what their overlaps cost. `None` when
    /// that is too soon for some directory.
    pub(super) fn planned(
        &self,
        live: &[Vec<[f32; 2]>],
        most: usize,
        deadline: Option<Instant>,
    ) -> Option<(f32, Vec<Flight>, usize)> {
        let longest = self.longest();
        let mut best: Option<(f32, Vec<Flight>, usize)> = None;
        // A second of the move weighs as much as one file covered for a second.
        let lasts = |ticks| float(ticks) * crate::model::tick_seconds();
        for factor in [1.25, 1.7, 2.5] {
            let ticks = (factor * float(longest)).ceil().to_usize();
            let ticks = ticks.expect("a bounded move").min(most);
            // Even with nothing covered, a longer move has to cost less than the best.
            let worse = best.as_ref().is_some_and(|best| {
                best.2 >= ticks || lasts(ticks) >= best.0 + lasts(best.2)
            });
            if ticks < longest || worse {
                break;
            }
            let (cover, flights) = self.over(ticks, live, deadline);
            let cost = cover + lasts(ticks);
            if best
                .as_ref()
                .is_none_or(|best| cost < best.0 + lasts(best.2))
            {
                best = Some((cover, flights, ticks));
            }
            if expired(deadline) {
                break;
            }
        }
        best
    }

    /// The room at each of `ticks` ticks, counting each directory, or file in one, from the
    /// tick at which it `arrives`, and easing towards it before.
    pub(super) fn rooms(
        &self,
        flights: &[Flight],
        ticks: usize,
        arrives: impl Fn(usize, Option<usize>) -> usize,
    ) -> Vec<Room> {
        let none = (Vec2::INFINITY, Vec2::NEG_INFINITY);
        // Between two boxes round its files, a directory's files stay in the box between.
        let mut boxes = BTreeMap::new();
        for i in 0..flights.len() {
            boxes.entry((arrives(i, None), i)).or_insert([none; 2]);
            for (k, (p, q)) in self.offsets(i).enumerate() {
                let key = (arrives(i, Some(k)), i);
                let [a, b] = boxes.entry(key).or_insert([none; 2]);
                *a = around(*a, (p, p));
                *b = around(*b, (q, q));
            }
        }
        let boxes: Vec<_> = boxes.into_iter().collect();
        let taken = |i: usize, [a, b]: [Room; 2], progress: f32| {
            let scale = self.scale(progress);
            let (radius, pad) = (Vec2::splat(NODE_RADIUS * scale), self.pad * scale);
            let (point, eased) = self.place(i, &flights[i], progress);
            let own = (point - radius, point + radius);
            if a == none {
                return own;
            }
            let (low, high) = track::between(a, b, eased);
            around(own, (point + low - pad, point + high + pad))
        };
        let room = |tick: usize| {
            let progress = timing::progress(tick, ticks);
            let mut room = none;
            for group in boxes.chunk_by(|a, b| a.0.0 == b.0.0) {
                let wait = group[0].0.0.saturating_sub(tick);
                if room != none && wait >= track::ramp() {
                    break;
                }
                let own = group.iter().map(|&((_, i), ends)| taken(i, ends, progress));
                let all = own.fold(room, around);
                room = if room == none || wait == 0 {
                    all
                } else {
                    let near = timing::progress(track::ramp() - wait, track::ramp());
                    track::between(room, all, ease(near))
                };
            }
            room
        };
        (0..=ticks).map(room).collect()
    }

    fn longest(&self) -> usize {
        let each = (0..self.from.cells.len()).map(|i| self.ticks(i, 0.0));
        each.max().unwrap_or(1)
    }

    fn ends(&self, i: usize) -> (Vec2, Vec2) {
        (self.from.cells[i].point, self.to.cells[i].point)
    }

    /// The ticks directory `i` takes on a path of this bend, with its files.
    fn ticks(&self, i: usize, bend: f32) -> usize {
        let (a, b) = (&self.from.cells[i], &self.to.cells[i]);
        // The control point's legs bound the speed along the bend.
        let leg = (0.25 + bend * bend).sqrt() * a.point.distance(b.point);
        let swing = a.swing(b, [self.from.scale, self.to.scale]);
        self.from.pace(self.to).ticks(2.0 * leg + swing)
    }

    /// How far the files of directory `i` stand from it, before and after.
    fn offsets(&self, i: usize) -> impl Iterator<Item = (Vec2, Vec2)> + '_ {
        let (a, b) = (&self.from.cells[i].offsets, &self.to.cells[i].offsets);
        let ends = a.iter().zip(b.iter());
        ends.map(|(&p, &q)| (p * self.from.scale, q * self.to.scale))
    }

    pub(super) fn scale(&self, progress: f32) -> f32 {
        self.from.scale + (self.to.scale - self.from.scale) * ease(progress)
    }

    fn via(&self, i: usize, bend: f32) -> Vec2 {
        let (a, b) = self.ends(i);
        a.midpoint(b) + (b - a).perp() * bend
    }

    /// Where directory `i` stands at `progress`, and how far its files have come.
    fn place(&self, i: usize, flight: &Flight, progress: f32) -> (Vec2, f32) {
        let eased = ease(flight.local(progress));
        let (a, b) = self.ends(i);
        (bend(a, flight.via, b, eased), eased)
    }

    /// Paths over `ticks` and what their overlaps cost, in seconds: without a bound where
    /// the time ran out before they were weighed.
    pub(super) fn over(
        &self,
        ticks: usize,
        live: &[Vec<[f32; 2]>],
        deadline: Option<Instant>,
    ) -> (f32, Vec<Flight>) {
        let mut trial = Trial::new(self, ticks, live, deadline);
        trial.improve();
        trial.follow_files();
        let cover: f32 = trial.costs.iter().sum();
        let crossed = trial.crossing(trial.edges.all(deadline));
        let cost = if expired(deadline) {
            f32::INFINITY
        } else {
            cover + crossed
        };
        (cost, trial.flights)
    }
}

/// The paths of a move over a set time, while they are improved.
struct Trial<'a> {
    way: &'a Move<'a>,
    live: &'a [Vec<[f32; 2]>],
    deadline: Option<Instant>,
    total: f32,
    room: Room,
    map: Map,
    /// How many files take each cell of the map, by frame.
    taken: Vec<u16>,
    edges: Edges,
    rules: Vec<Rule>,
    /// The rules that name each directory.
    named: Vec<Vec<usize>>,
    flights: Vec<Flight>,
    costs: Vec<f32>,
}

fn share(frame: usize) -> f32 {
    float(frame) / float(FRAMES - 1)
}

impl<'a> Trial<'a> {
    fn new(
        way: &'a Move<'a>,
        ticks: usize,
        live: &'a [Vec<[f32; 2]>],
        deadline: Option<Instant>,
    ) -> Self {
        let n = way.from.cells.len();
        let [old, new] = [way.from, way.to].map(|pose| pose.outline(way.pad));
        let room = (old.0.min(new.0), old.1.max(new.1));
        let glyph = 2.0 * HALF * way.from.scale.max(way.to.scale);
        let map = Map::new(room, glyph);
        let parents: Vec<_> = way.from.cells.iter().map(|cell| cell.parent).collect();
        let mut children = vec![Vec::new(); n];
        for (i, parent) in parents.iter().enumerate() {
            if let Some(parent) = *parent {
                children[parent].push(i);
            }
        }
        let mut trial = Self {
            way,
            live,
            deadline,
            total: float(ticks),
            room,
            map,
            taken: vec![0; map.cells() * FRAMES],
            edges: Edges {
                parents,
                children,
                points: vec![vec![Vec2::ZERO; n]; MOMENTS],
            },
            rules: Vec::new(),
            named: vec![Vec::new(); n],
            flights: Vec::new(),
            costs: vec![f32::INFINITY; n],
        };
        trial.start();
        trial
    }

    /// Straight paths, each leaving late enough that whoever stands where it lands has
    /// left.
    fn start(&mut self) {
        let n = self.edges.parents.len();
        let mut rules = self.waits();
        let files = |i: usize| self.way.from.cells[i].offsets.len();
        let order = untangle(n, &mut rules, files);
        for (k, rule) in rules.iter().enumerate() {
            self.named[rule.after].push(k);
            self.named[rule.first].push(k);
        }
        self.flights = (0..n)
            .map(|i| Flight {
                from: 0.0,
                until: (float(self.way.ticks(i, 0.0)) / self.total).min(1.0),
                via: self.way.via(i, 0.0),
            })
            .collect();
        for i in order {
            let length = self.flights[i].until;
            let waits = self.named[i].iter().map(|&k| &rules[k]);
            let from = waits
                .filter(|rule| rule.after == i)
                .map(|rule| rule.clear(&self.flights[rule.first]) - rule.enter * length)
                .fold(0.0, f32::max)
                // Nobody waits past the end of the move.
                .min(1.0 - length);
            self.flights[i].from = from;
            self.flights[i].until = from + length;
        }
        let kept = |rule: &Rule| {
            rule.holds(&self.flights, (rule.after, &self.flights[rule.after]))
        };
        rules.retain(kept);
        self.named = vec![Vec::new(); n];
        for (k, rule) in rules.iter().enumerate() {
            self.named[rule.after].push(k);
            self.named[rule.first].push(k);
        }
        self.rules = rules;
        for i in 0..n {
            if expired(self.deadline) {
                return;
            }
            self.mark(i, true);
            self.pass(i);
        }
    }

    /// The directories that land where another stands, as far as time allows.
    fn waits(&self) -> Vec<Rule> {
        let (from, to) = (self.way.from, self.way.to);
        let mut owner = vec![usize::MAX; self.map.cells()];
        for (i, cell) in from.cells.iter().enumerate() {
            for (f, &p) in cell.offsets.iter().enumerate() {
                if self.live[i][f][0] <= 0.0 {
                    let at = cell.point + p * from.scale;
                    self.map.visit(at, HALF * from.scale, |c| owner[c] = i);
                }
            }
        }
        let mut lands = vec![Vec::new(); self.map.cells()];
        for (i, cell) in to.cells.iter().enumerate() {
            for &q in &cell.offsets {
                let at = cell.point + q * to.scale;
                self.map.visit(at, HALF * to.scale, |c| lands[c].push(i));
            }
        }
        let mut pairs = Vec::new();
        for (lands, &owner) in lands.iter_mut().zip(&owner) {
            lands.dedup();
            pairs.extend(lands.iter().map(|&i| (i, owner)));
        }
        pairs.retain(|&(i, owner)| owner != usize::MAX && owner != i);
        pairs.sort_unstable();
        pairs.dedup();
        let rule = |(after, first): (usize, usize)| {
            (!expired(self.deadline)).then(|| Rule {
                after,
                first,
                enter: self.touching(after, false, |c| owner[c] == first),
                leave: self.touching(first, true, |c| lands[c].contains(&after)),
            })
        };
        pairs.into_par_iter().filter_map(rule).collect()
    }

    /// The share of `i`'s own way at which its files first or last touch what `here`
    /// tells.
    fn touching(&self, i: usize, last: bool, here: impl Fn(usize) -> bool) -> f32 {
        const PARTS: u8 = 24;
        let path = Flight {
            from: 0.0,
            until: 1.0,
            via: self.way.via(i, 0.0),
        };
        let touches = |&part: &u8| {
            let part = f32::from(part) / f32::from(PARTS);
            let (point, eased) = self.way.place(i, &path, part);
            let scale = self.way.scale(part);
            self.way.offsets(i).any(|(p, q)| {
                let mut met = false;
                let at = point + p.lerp(q, eased);
                self.map.visit(at, HALF * scale, |c| met |= here(c));
                met
            })
        };
        let found = if last {
            (0..=PARTS).rev().find(touches)
        } else {
            (0..=PARTS).find(touches)
        };
        f32::from(found.unwrap_or(if last { 0 } else { PARTS })) / f32::from(PARTS)
    }

    fn seen(&self, i: usize, f: usize, frame: usize) -> bool {
        let at = share(frame) * self.total;
        let [from, until] = self.live[i][f];
        from <= at && at < until
    }

    /// Adds the files of directory `i` to the map, or takes them off it.
    fn mark(&mut self, i: usize, add: bool) {
        let change = if add { 1 } else { -1 };
        for frame in 0..FRAMES {
            if expired(self.deadline) {
                return;
            }
            let (point, eased) = self.way.place(i, &self.flights[i], share(frame));
            let scale = self.way.scale(share(frame));
            for (f, (p, q)) in self.way.offsets(i).enumerate() {
                if !self.seen(i, f, frame) {
                    continue;
                }
                let at = point + p.lerp(q, eased);
                let taken = &mut self.taken[frame * self.map.cells()..];
                self.map.visit(at, HALF * scale, |cell| {
                    taken[cell] = taken[cell].saturating_add_signed(change);
                });
            }
        }
    }

    /// The seconds for which others cover files of directory `i` on `flight`, each
    /// further second of one stretch weighing more. Without a bound past `cap`.
    fn cover(&self, i: usize, flight: &Flight, cap: f32) -> f32 {
        let step = self.total / float(FRAMES - 1) * crate::model::tick_seconds();
        let files: Vec<_> = self.way.offsets(i).zip(&self.live[i]).collect();
        // Whether each file is covered in each frame so far, the latest in the lowest bit.
        let mut covered = vec![0_u128; files.len()];
        // The frames files are covered for, and those of the same stretch before each.
        let (mut met, mut before) = (0, 0);
        // Each frame has its own part of the map, so all files look there in turn.
        for (frame, taken) in self.taken.chunks_exact(self.map.cells()).enumerate() {
            let cost = step * float(met) + 2.0 * step * step * float(before);
            // The sum below rounds otherwise, so only a clear excess ends the count.
            if cost > 1.001 * cap || frame % 16 == 15 && expired(self.deadline) {
                return f32::INFINITY;
            }
            let at = share(frame) * self.total;
            let (point, eased) = self.way.place(i, flight, share(frame));
            let half = HALF * self.way.scale(share(frame));
            for (((p, q), [from, until]), covered) in files.iter().zip(&mut covered) {
                let mut under = self.map.rows(point + p.lerp(*q, eased), half);
                let here = *from <= at
                    && at < *until
                    && under.any(|cells| taken[cells].iter().any(|&files| files > 0));
                if here {
                    met += 1;
                    before += covered.trailing_ones() as usize;
                }
                *covered = (*covered << 1) | u128::from(here);
            }
        }
        let mut cost = 0.0;
        for covered in covered.into_iter().filter(|&covered| covered > 0) {
            let mut run = 0.0;
            for frame in (0..FRAMES).rev() {
                if (covered >> frame) & 1 == 1 {
                    cost += step * (1.0 + 2.0 * run);
                    run += step;
                } else {
                    run = 0.0;
                }
            }
        }
        cost
    }

    fn path(&self, i: usize, flight: &Flight) -> [Vec2; MOMENTS] {
        std::array::from_fn(|k| {
            let progress = (float(k) + 0.5) / float(MOMENTS);
            self.way.place(i, flight, progress).0
        })
    }

    /// Records where directory `i` passes.
    fn pass(&mut self, i: usize) {
        let path = self.path(i, &self.flights[i]);
        for (points, at) in self.edges.points.iter_mut().zip(path) {
            points[i] = at;
        }
    }

    /// What `count` crossings seen over all moments cost, in seconds.
    fn crossing(&self, count: usize) -> f32 {
        let moment = self.total * crate::model::tick_seconds() / float(MOMENTS);
        CROSSING * float(count) * moment
    }

    fn tangled(&self, i: usize, flight: &Flight) -> f32 {
        self.crossing(self.edges.of(i, &self.path(i, flight), self.deadline))
    }

    /// The paths directory `i` may take.
    fn options(&self, i: usize) -> Vec<(f32, Flight)> {
        let mut found = Vec::new();
        let (a, b) = self.way.ends(i);
        let still = self.way.offsets(i).all(|(p, q)| p == q);
        for bend in BENDS {
            let via = self.way.via(i, bend);
            let length = float(self.way.ticks(i, bend)) / self.total;
            if bend != 0.0 && (length > 1.0 || a == b || !self.inside(i, via)) {
                continue;
            }
            let length = length.min(1.0);
            for start in 0..STARTS {
                let from = (1.0 - length) * f32::from(start) / f32::from(STARTS - 1);
                let until = from + length;
                found.push((bend.abs(), Flight { from, until, via }));
                if length > 0.999 || a == b && still {
                    break;
                }
            }
        }
        found
    }

    // A path stays in the hull of its ends and control point.
    fn inside(&self, i: usize, via: Vec2) -> bool {
        let (low, high) = self.room;
        [self.way.from, self.way.to].iter().all(|pose| {
            let half = self.way.pad * pose.scale;
            let ends = pose.cells[i].offsets.iter().map(|&o| via + o * pose.scale);
            ends.chain([via])
                .all(|at| (at - half).cmpge(low).all() && (at + half).cmple(high).all())
        })
    }

    /// Gives one directory after another its best path among the others', worst first.
    fn improve(&mut self) {
        const PASSES: usize = 6;
        let n = self.flights.len();
        let mut order: Vec<_> = (0..n)
            .filter(|&i| !self.way.from.cells[i].offsets.is_empty())
            .collect();
        // The better paths found so far, and how many when each directory last found none.
        let (mut gains, mut settled) = (0, vec![None; n]);
        for pass in 0..PASSES {
            order.sort_by(|&a, &b| self.costs[b].total_cmp(&self.costs[a]));
            let mut changed = false;
            for &i in &order {
                if expired(self.deadline) {
                    return;
                }
                if settled[i] == Some(gains) {
                    continue;
                }
                self.mark(i, false);
                if let Some(better) = self.better(i) {
                    self.flights[i] = better;
                    self.pass(i);
                    changed = true;
                    gains += 1;
                } else {
                    settled[i] = Some(gains);
                }
                self.mark(i, true);
            }
            if !changed && pass > 0 {
                return;
            }
            for i in 0..n {
                if expired(self.deadline) {
                    return;
                }
                self.mark(i, false);
                self.costs[i] = self.cover(i, &self.flights[i], f32::INFINITY);
                self.mark(i, true);
            }
            if !changed {
                return;
            }
        }
    }

    /// A path for directory `i` that costs less than its own, if there is one.
    fn better(&self, i: usize) -> Option<Flight> {
        // Crossings only decide between the paths that cover least.
        const WEIGHED: usize = 16;
        /// The least gain worth another path, in seconds.
        const GAIN: f32 = 1e-3;
        let old = &self.flights[i];
        let now = self.cover(i, old, f32::INFINITY) + self.tangled(i, old);
        if now <= GAIN {
            return None;
        }
        let allowed = |flight: &Flight| {
            let mut mine = self.named[i].iter().map(|&k| &self.rules[k]);
            mine.all(|rule| rule.holds(&self.flights, (i, flight)))
        };
        let mut found: Vec<_> = self
            .options(i)
            .into_par_iter()
            .filter(|(_, flight)| allowed(flight))
            .map(|(bend, flight)| (self.cover(i, &flight, now) + 0.02 * bend, flight))
            .collect();
        found.sort_by(|a, b| a.0.total_cmp(&b.0));
        found.truncate(WEIGHED);
        let found: Vec<_> = found
            .into_par_iter()
            .map(|(cost, flight)| (cost + self.tangled(i, &flight), flight))
            .collect();
        let best = found.into_iter().min_by(|a, b| a.0.total_cmp(&b.0))?;
        (best.0 < now - GAIN && !expired(self.deadline)).then_some(best.1)
    }

    /// Sends each directory without files along with the first below it that has some.
    fn follow_files(&mut self) {
        let empty = |i: usize| self.way.from.cells[i].offsets.is_empty();
        for i in (0..self.flights.len()).filter(|&i| empty(i)) {
            let below = self.edges.children[i].iter().find(|&&j| !empty(j));
            if let Some(&j) = below {
                let length = self.flights[i].until - self.flights[i].from;
                let from = self.flights[j].from.min(1.0 - length);
                self.flights[i].from = from;
                self.flights[i].until = from + length;
            }
        }
    }
}

/// Every directory of `from` straight to its place in `to`, all at once.
#[cfg(test)]
pub(super) fn straight(from: &Pose, to: &Pose) -> Vec<Flight> {
    let ways = from.cells.iter().zip(&to.cells).map(|(a, b)| Flight {
        from: 0.0,
        until: 1.0,
        via: a.point.midpoint(b.point),
    });
    ways.collect()
}
