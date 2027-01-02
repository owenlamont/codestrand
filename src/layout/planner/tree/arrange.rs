//! Drawings of a tree, from nothing or from what something already stands in.
use super::{
    EDGE_MARGIN, HALF, NODE, PITCH, cells, expired,
    geometry::{Near, Nearby, OWN_SHARE, Topology, count, hull},
    optimise::{COARSE, FINE, Press, Random},
};
use glam::{DVec2, Vec2};
use num_traits::ToPrimitive;
use rayon::prelude::*;
use std::{
    cmp::Reverse,
    f64::consts::TAU,
    time::{Duration, Instant},
};

/// Directory sites and the file offsets around each, at a file scale of one.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::layout) struct Arrangement {
    pub(in crate::layout) points: Vec<Vec2>,
    pub(in crate::layout) slots: Vec<Vec<Vec2>>,
}

/// How long to look for a better drawing, beside the time limit.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Search {
    /// The starts at least tried.
    starts: usize,
    /// The starts tried at once, each from the best of those before.
    batch: usize,
    /// The batches without a gain after which it stops.
    idle: usize,
    /// The most starts tried.
    most: usize,
}

impl Search {
    pub(crate) const FULL: Self = Self {
        starts: usize::MAX,
        batch: 16,
        idle: 4,
        most: usize::MAX,
    };

    /// This search with its share of the work for all of playback: for a tree of `dirs`
    /// directories and `files` files that has `attention` seconds of the viewer's time.
    /// Work is counted in starts, so that it is the same on every machine.
    pub(in crate::layout) fn shared(
        self,
        attention: f64,
        dirs: usize,
        files: usize,
    ) -> Self {
        /// Drawing takes about this part of playback's length, however many repositories
        /// share it.
        const PART: f64 = 0.1;
        /// One start alone is often poor on a large tree.
        const LEAST: usize = 4;
        let starts = (PART * attention / Self::cost(dirs, files)).to_usize();
        Self {
            most: starts.unwrap_or(usize::MAX).max(LEAST),
            ..self
        }
    }

    /// The seconds that a start is held to take four threads, fitted to trees of over ten
    /// directories; one that takes less shortens the wait and buys no more starts. Only
    /// roots, which every machine rounds alike.
    fn cost(dirs: usize, files: usize) -> f64 {
        const COST: f64 = 0.000_44;
        let (dirs, files) = (count(dirs), count(files + 1));
        COST * dirs * dirs.sqrt() / files.sqrt().sqrt()
    }

    pub(in crate::layout) fn batch(self) -> usize {
        self.batch
    }
}

impl Default for Search {
    fn default() -> Self {
        if cfg!(test) {
            // Legal drawings are enough for most tests of playback.
            Self {
                starts: 3,
                batch: 3,
                idle: 1,
                most: usize::MAX,
            }
        } else {
            Self::FULL
        }
    }
}

/// A tree, parents first, whose directories hold `counts` files.
pub(in crate::layout) struct Branches<'a> {
    pub(in crate::layout) children: &'a [Vec<usize>],
    pub(in crate::layout) counts: &'a [usize],
    pub(in crate::layout) aspect: f32,
    pub(in crate::layout) deadline: Option<Instant>,
    /// The time for all that `deadline` ends, part of which other work may have taken.
    pub(in crate::layout) limit: Option<Duration>,
    pub(in crate::layout) search: Search,
}

/// Where a drawing starts from.
#[derive(Clone, Copy)]
enum Start {
    /// The row drawing, which stands clear however large the tree is.
    Rows,
    Held,
    Root,
    /// Grown outwards from this directory.
    Pivot(usize),
    /// One of the best drawings so far, shaken.
    Best(usize),
}

impl Branches<'_> {
    /// Drawings of the tree, largest files first. The search keeps shaking the best of
    /// them until time runs out or nothing improves, and what it finds does not depend
    /// on how many threads share the work.
    pub(in crate::layout) fn drawn(
        &self,
        held: Option<&[Option<Vec2>]>,
    ) -> Vec<Arrangement> {
        const KEPT: usize = 8;
        let Search {
            batch: size,
            idle: patience,
            most,
            ..
        } = self.search;
        let mut best = if let &[files] = self.counts {
            blocks(files, self.aspect).collect()
        } else {
            vec![self.rows()]
        };
        let sorted = |best: &mut Vec<Arrangement>| {
            best.sort_by(|a, b| self.across(a).total_cmp(&self.across(b)));
        };
        sorted(&mut best);
        if self.counts.len() == 1 {
            return best;
        }
        let tree = Topology::new(self.children);
        // What is found as the time runs out is worth a check that takes a little longer.
        let checked =
            |end: Option<Instant>| end.zip(self.limit).map(|(end, more)| end + more);
        let certified = |found: &Arrangement, deadline| {
            let sites: Vec<_> = found.points.iter().map(|p| p.as_dvec2()).collect();
            tree.certified(&sites, deadline)
        };
        let starts = self.starts(held.is_some());
        let mut finished = false;
        let mut idle = 0;
        let mut turn = 0;
        while idle < patience && turn < most && !expired(self.deadline) {
            let before = self.across(&best[0]);
            let end = (turn + size).min(most);
            let batch = (turn..end).into_par_iter().map(|turn| {
                let start = starts.get(turn).copied().unwrap_or(Start::Best(turn));
                let found = self.started(&tree, start, held, &best, turn);
                let finished = found.is_some()
                    && !matches!(start, Start::Rows)
                    && !expired(self.deadline);
                let found = found.unwrap_or_default().into_iter();
                let found =
                    found.filter(|found| certified(found, checked(self.deadline)));
                (finished, found.collect::<Vec<_>>())
            });
            let batch: Vec<_> = batch.collect();
            finished |= batch.iter().any(|(finished, _)| *finished);
            best.extend(batch.into_iter().flat_map(|(_, found)| found));
            sorted(&mut best);
            best.dedup_by_key(|found| self.across(found).to_bits());
            best.truncate(KEPT);
            turn = end;
            let gained = self.across(&best[0]) < 0.995 * before;
            idle = if gained || turn < starts.len() {
                0
            } else {
                idle + 1
            };
        }
        if !finished && self.affordable() {
            let late = Branches {
                deadline: self.limit.map(|limit| Instant::now() + limit),
                ..*self
            };
            let found = late.started(&tree, Start::Root, held, &best, 0);
            let found = found.unwrap_or_default().into_iter();
            best.extend(found.filter(|found| certified(found, checked(late.deadline))));
            sorted(&mut best);
        }
        best
    }

    /// Whether one more start is likely to finish within the limit.
    fn affordable(&self) -> bool {
        self.limit.is_some_and(|limit| {
            let files = self.counts.iter().sum();
            Search::cost(self.counts.len(), files) <= limit.as_secs_f64()
        })
    }

    fn starts(&self, held: bool) -> Vec<Start> {
        let mut starts = vec![Start::Rows];
        for _ in 0..4 {
            starts.extend(held.then_some(Start::Held));
            starts.extend([Start::Root, Start::Root]);
        }
        let mut busy: Vec<_> = (1..self.counts.len()).collect();
        busy.sort_by_key(|&i| Reverse(self.children[i].len()));
        for (i, &pivot) in busy.iter().take(4).enumerate() {
            starts.insert((2 * i + 2).min(starts.len()), Start::Pivot(pivot));
        }
        starts.truncate(self.search.starts);
        starts
    }

    /// What pressing one start together gives, or nothing where the time runs out first.
    fn started(
        &self,
        tree: &Topology<'_>,
        start: Start,
        held: Option<&[Option<Vec2>]>,
        best: &[Arrangement],
        turn: usize,
    ) -> Option<Vec<Arrangement>> {
        let mut random = Random(turn as u64);
        match start {
            Start::Rows => {
                let sites = slots(&self.rows().points);
                Some(self.turned(tree, sites, &mut random))
            }
            Start::Held => {
                let held = held.expect("a held drawing");
                let known = held.iter().flatten().map(|p| p.as_dvec2());
                let middle = known.clone().sum::<DVec2>() / count(known.count().max(1));
                let place = |p: &Option<Vec2>| {
                    p.map(|p| (p.as_dvec2() - middle) / f64::from(PITCH))
                };
                let sites = self.grow(held.iter().map(place).collect(), &mut random)?;
                Some(self.squeezed(sites, &mut random))
            }
            Start::Root => {
                let sites = self.grow(self.root(), &mut random)?;
                Some(self.squeezed(sites, &mut random))
            }
            Start::Pivot(pivot) => {
                let sites = self.grown_from(tree, pivot, &mut random)?;
                Some(self.squeezed(sites, &mut random))
            }
            Start::Best(turn) => {
                let from = &best[turn % best.len().min(4)].points;
                let far = [0.0, 1.0, 3.0][turn % 3];
                let sites = shaken(tree, &slots(from), far, &mut random);
                Some(self.turned(tree, sites, &mut random))
            }
        }
    }

    /// `sites` squeezed with the branches in the order those stand in.
    fn turned(
        &self,
        tree: &Topology<'_>,
        sites: Vec<DVec2>,
        random: &mut Random,
    ) -> Vec<Arrangement> {
        let children = tree.turned(&sites);
        let branches = Branches {
            children: &children,
            ..*self
        };
        branches.squeezed(sites, random)
    }

    fn radii(&self) -> Vec<f64> {
        self.counts.iter().map(|&n| super::radius(n)).collect()
    }

    fn room(&self) -> DVec2 {
        DVec2::new(f64::from(self.aspect), 1.0)
    }

    fn root(&self) -> Vec<Option<DVec2>> {
        let mut sites = vec![None; self.counts.len()];
        sites[0] = Some(DVec2::ZERO);
        sites
    }

    /// The tree grown from directory `pivot` outwards, its branches in their turning
    /// order.
    fn grown_from(
        &self,
        tree: &Topology<'_>,
        pivot: usize,
        random: &mut Random,
    ) -> Option<Vec<DVec2>> {
        let (order, children) = tree.rooted(pivot);
        let mut place = vec![0; order.len()];
        for (at, &i) in order.iter().enumerate() {
            place[i] = at;
        }
        let renamed = |&i: &usize| children[i].iter().map(|&c| place[c]).collect();
        let children: Vec<Vec<_>> = order.iter().map(renamed).collect();
        let counts: Vec<_> = order.iter().map(|&i| self.counts[i]).collect();
        let branches = Branches {
            children: &children,
            counts: &counts,
            ..*self
        };
        let sites = branches.grow(branches.root(), random)?;
        Some(place.into_iter().map(|at| sites[at]).collect())
    }

    /// `sites` once the directories missing there have taken seats, a level at a time,
    /// each with the room of its whole branch. `None` when the time runs out first.
    fn grow(
        &self,
        mut sites: Vec<Option<DVec2>>,
        random: &mut Random,
    ) -> Option<Vec<DVec2>> {
        let tree = Topology::new(self.children);
        let radii = self.radii();
        let mut whole = radii.clone();
        for (i, children) in self.children.iter().enumerate().rev() {
            let area: f64 = children.iter().map(|&child| whole[child].powi(2)).sum();
            whole[i] = whole[i].hypot(area.sqrt());
        }
        let mut squeezed = 0;
        while sites.iter().any(Option::is_none) {
            let some: Vec<_> =
                (0..sites.len()).filter(|&i| sites[i].is_some()).collect();
            // Small levels wait for the next, as each squeeze costs as much as the last.
            if 2 * some.len() >= 3 * squeezed {
                squeezed = some.len();
                let room_for = |&i: &usize| {
                    let lacking =
                        self.children[i].iter().filter(|&&c| sites[c].is_none());
                    let area: f64 = lacking.map(|&child| whole[child].powi(2)).sum();
                    radii[i].hypot(area.sqrt())
                };
                let radii: Vec<_> = some.iter().map(room_for).collect();
                let placed = some.iter().filter_map(|&i| sites[i]).collect();
                let children = self.among(&some);
                let press = Press {
                    tree: &Topology::new(&children),
                    radii: &radii,
                    aspect: self.room(),
                    deadline: self.deadline,
                };
                for (&i, site) in some.iter().zip(press.discs(placed, COARSE, random)) {
                    sites[i] = Some(site);
                }
            }
            let mut wedges = Wedges::new(&tree, &sites);
            for host in some {
                wedges.seat(&mut sites, host, self.deadline)?;
            }
        }
        sites.into_iter().collect()
    }

    /// The branches between the directories in `some`, by their places there.
    fn among(&self, some: &[usize]) -> Vec<Vec<usize>> {
        let place = |i: &usize| some.binary_search(i).ok();
        some.iter()
            .map(|&i| self.children[i].iter().filter_map(place).collect())
            .collect()
    }

    /// `sites` squeezed, best last.
    fn squeezed(&self, sites: Vec<DVec2>, random: &mut Random) -> Vec<Arrangement> {
        let press = Press {
            tree: &Topology::new(self.children),
            radii: &self.radii(),
            aspect: self.room(),
            deadline: self.deadline,
        };
        let sites = press.discs(sites, FINE, random);
        let mut found = Vec::new();
        press.files(sites, self.counts, random, |sites, cells| {
            let slots = cells.iter().map(|cell| spaced(&cell.slots)).collect();
            let (next, factor) = self.parted(spaced(sites), slots);
            found.push(next);
            factor
        });
        found
    }

    /// `points` spread by the least factor that parts the files round them, and that.
    fn parted(&self, points: Vec<Vec2>, slots: Vec<Vec<Vec2>>) -> (Arrangement, f64) {
        let mut found = Arrangement { points, slots };
        let factor = crowding(self.children, &found);
        for point in &mut found.points {
            *point *= factor;
        }
        (found, f64::from(factor))
    }

    fn across(&self, found: &Arrangement) -> f32 {
        let (mut low, mut high) = (Vec2::INFINITY, Vec2::NEG_INFINITY);
        for (&p, slots) in found.points.iter().zip(&found.slots) {
            for &at in slots.iter().chain([&Vec2::ZERO]) {
                low = low.min(p + at - HALF);
                high = high.max(p + at + HALF);
            }
        }
        ((high - low) / Vec2::new(self.aspect, 1.0)).max_element()
    }

    /// Each directory over the first of its children, which stand in a row with the
    /// widest branch last. A row hangs as far down as it is wide, so an edge falls at
    /// least as fast as it runs and passes clear of the children before its own.
    pub(in crate::layout) fn rows(&self) -> Arrangement {
        let slots: Vec<Vec<_>> = self
            .counts
            .iter()
            .map(|&n| spaced(&(0..n).map(cells::lattice).collect::<Vec<_>>()))
            .collect();
        let total: f64 = slots.iter().map(|slots| reach(slots)).sum();
        // Large coordinates round, by less than this.
        let spare = 2.0 * f64::from(EDGE_MARGIN) + 1e-5 * total;
        let clear: Vec<_> = slots
            .iter()
            .map(|slots| reach(slots) / OWN_SHARE + spare)
            .collect();
        // How far each branch reaches to the left and right of its directory.
        let (mut left, mut right) = (clear.clone(), clear.clone());
        let mut order = self.children.to_vec();
        for i in (0..order.len()).rev() {
            let row = &mut order[i];
            row.sort_by(|&a, &b| (left[a] + right[a]).total_cmp(&(left[b] + right[b])));
            let Some((&first, rest)) = row.split_first() else {
                continue;
            };
            let end = rest
                .iter()
                .fold(right[first], |x, &c| x + left[c] + right[c]);
            left[i] = left[i].max(left[first]);
            right[i] = right[i].max(end);
        }
        let mut points = vec![DVec2::ZERO; order.len()];
        for (i, row) in order.iter().enumerate() {
            let mut across = 0.0;
            for (k, &child) in row.iter().enumerate() {
                across += if k == 0 { 0.0 } else { left[child] };
                points[child].x = points[i].x + across;
                across += right[child];
            }
            let wide = row.last().map_or(0.0, |&last| across - right[last]);
            let deepest = row.iter().map(|&child| clear[child]).fold(0.0, f64::max);
            let drop = wide.max(clear[i] + deepest);
            for &child in row {
                points[child].y = points[i].y - drop;
            }
        }
        let points = points.iter().map(|p| p.as_vec2()).collect();
        self.parted(points, slots).0
    }
}

/// `sites` stretched, and each moved up to `far` slots along each axis unless that
/// crosses edges.
fn shaken(
    tree: &Topology<'_>,
    sites: &[DVec2],
    far: f64,
    random: &mut Random,
) -> Vec<DVec2> {
    let low = sites.iter().copied().fold(DVec2::INFINITY, DVec2::min);
    let high = sites.iter().copied().fold(DVec2::NEG_INFINITY, DVec2::max);
    let middle = low.midpoint(high);
    let stretch = 1.0 + 0.35 * random.next();
    let stretch = DVec2::new(stretch, stretch.recip()) * 1.3;
    let from: Vec<_> = sites.iter().map(|&p| (p - middle) * stretch).collect();
    let mut to: Vec<_> = from.iter().map(|&p| p + random.point() * far).collect();
    let children = tree.turned(&from);
    let tree = Topology::new(&children);
    let near = Nearby::new(&tree, &from, &vec![0.0; from.len()], 1.5 * far);
    if tree.mended(&near, &from, &mut to) {
        to
    } else {
        from
    }
}

/// Finds seats for the directories that `sites` still lacks.
struct Wedges<'a> {
    tree: &'a Topology<'a>,
    edges: Vec<[(usize, DVec2); 2]>,
    /// The edges that were there at first.
    near: Near,
    settled: usize,
    /// The length of all edges.
    total: f64,
}

/// The share of the way to the nearest thing in a slice that a seat goes, as another may
/// come from there.
const HALF_WAY: f64 = 0.45;

impl<'a> Wedges<'a> {
    fn new(tree: &'a Topology<'a>, sites: &[Option<DVec2>]) -> Self {
        let edges: Vec<_> = tree
            .edges()
            .filter_map(|(a, b)| Some([(a, sites[a]?), (b, sites[b]?)]))
            .collect();
        let lines: Vec<_> = edges.iter().map(|[a, b]| (a.1, b.1)).collect();
        Self {
            tree,
            near: Near::new(&lines),
            settled: edges.len(),
            total: lines.iter().map(|(a, b)| a.distance(*b)).sum(),
            edges,
        }
    }

    /// Shares the free wedges round `parent` evenly between its missing children. `None`
    /// when the time runs out first.
    fn seat(
        &mut self,
        sites: &mut [Option<DVec2>],
        parent: usize,
        deadline: Option<Instant>,
    ) -> Option<()> {
        let at = sites[parent].expect("a seated parent");
        let ring: Vec<_> = self.tree.neighbours(parent).collect();
        if ring.iter().all(|&i| sites[i].is_some()) {
            return Some(());
        }
        let typical = if self.edges.is_empty() {
            1.0
        } else {
            self.total / count(self.edges.len())
        };
        // No farther than an edge usually goes.
        let far = typical / HALF_WAY;
        let mut around = Vec::new();
        if self.settled > 0 {
            self.near.around(at, at, far, |e| around.push(e));
        }
        around.sort_unstable();
        around.dedup();
        around.extend(self.settled..self.edges.len());
        let around: Vec<_> = around
            .into_iter()
            .map(|e| self.edges[e].map(|(i, p)| (i, p - at)))
            .filter(|[a, b]| a.1.length() - a.1.distance(b.1) < far)
            .collect();
        let reach = |turn: f64, slice: f64| {
            let distances = around.iter().map(|&[a, b]| {
                // The slices keep clear of the edges that meet here.
                let ends =
                    [a, b].map(|(i, p)| if i == parent { None } else { Some(p) });
                let first = ends[0].or(ends[1]).expect("an edge has two ends");
                distance_within([first, ends[1].unwrap_or(first)], turn, slice / 2.0)
            });
            HALF_WAY * distances.fold(far, f64::min)
        };
        let n = ring.len();
        let known: Vec<_> = (0..n).filter(|&k| sites[ring[k]].is_some()).collect();
        let angle =
            |k: usize| (sites[ring[k]].expect("a known branch") - at).to_angle();
        let mut seats = Vec::new();
        if known.is_empty() {
            let slice = TAU / count(n);
            seats.extend((0..n).map(|k| (ring[k], slice * count(k), slice)));
        }
        for (index, &k) in known.iter().enumerate() {
            let next = known[(index + 1) % known.len()];
            let missing = (next + n - k - 1) % n;
            let gap = (angle(next) - angle(k)).rem_euclid(TAU);
            let gap = if gap == 0.0 { TAU } else { gap };
            for m in 1..=missing {
                let slice = gap / count(missing + 1);
                seats.push((ring[(k + m) % n], angle(k) + slice * count(m), slice));
            }
        }
        let stems = seats.into_iter().map(|(i, turn, slice)| {
            let stem = || DVec2::from_angle(turn) * reach(turn, slice);
            (!expired(deadline)).then(|| (i, stem()))
        });
        for (i, stem) in stems.collect::<Option<Vec<_>>>()? {
            sites[i] = Some(at + stem);
            self.edges.push([(parent, at), (i, at + stem)]);
            self.total += stem.length();
        }
        Some(())
    }
}

/// How far from the origin `segment` comes within `half` a slice either side of `turn`.
fn distance_within([a, b]: [DVec2; 2], turn: f64, half: f64) -> f64 {
    let along = b - a;
    let nearest = if a == b {
        a
    } else {
        a + along * (-a.dot(along) / along.length_squared()).clamp(0.0, 1.0)
    };
    let inside = |p: DVec2| DVec2::from_angle(turn).angle_to(p).abs() <= half;
    let sides = [turn - half, turn + half].map(|side| {
        let side = DVec2::from_angle(side);
        let share = -side.perp_dot(a) / side.perp_dot(along);
        let point = a + along * share;
        ((0.0..=1.0).contains(&share) && side.dot(point) > 0.0).then_some(point)
    });
    let ends = [nearest, a, b].map(|p| inside(p).then_some(p));
    let points = ends.into_iter().chain(sides).flatten();
    points.map(DVec2::length).fold(f64::INFINITY, f64::min)
}

/// How far a directory with files at `slots` reaches.
fn reach(slots: &[Vec2]) -> f64 {
    let far = slots.iter().map(|o| (o.abs() + HALF).length());
    f64::from(far.fold(NODE, f32::max))
}

/// The least factor that parts `arrangement`'s files, below one where there is room to
/// spare: those of each directory from every other directory's share of the way between
/// them, and from edges that are not its own.
fn crowding(children: &[Vec<usize>], arrangement: &Arrangement) -> f32 {
    let tree = Topology::new(children);
    let sites: Vec<_> = arrangement.points.iter().map(|p| p.as_dvec2()).collect();
    let reaches: Vec<_> = arrangement.slots.iter().map(|s| reach(s)).collect();
    let hulls: Vec<_> = arrangement
        .slots
        .iter()
        .map(|slots| hull(slots.iter().map(|o| o.as_dvec2()).collect()))
        .collect();
    let support = |i: usize, normal: DVec2, margin: f32| {
        let corner = f64::from(HALF + margin) * normal.abs().element_sum();
        let node = f64::from(NODE) * normal.length();
        let files = hulls[i].iter().map(|slot| slot.dot(normal) + corner);
        files.fold(node, f64::max)
    };
    let need = |i: usize, normal: DVec2, edge: bool| {
        support(i, normal, if edge { EDGE_MARGIN } else { 0.0 })
    };
    let margin = f64::from(EDGE_MARGIN) * std::f64::consts::SQRT_2;
    let scale = tree.parting(&sites, &reaches, margin, need);
    if children.len() == 1 {
        return 1.0;
    }
    // Rounding to the drawing's own precision takes less than this.
    (scale * 1.002).to_f32().expect("a finite factor")
}

/// The grids of `files` nearest a room `aspect` times as wide as tall.
fn blocks(files: usize, aspect: f32) -> impl Iterator<Item = Arrangement> {
    let square = move |columns: usize| {
        let rows = files.div_ceil(columns);
        let half = |n: usize| (count(n) - 1.0) / 2.0;
        let middle = DVec2::new(half(columns), half(rows));
        let slot = move |k: usize| {
            let site = DVec2::new(count(k % columns), count(k / columns));
            (site - middle).as_vec2() * PITCH
        };
        Arrangement {
            points: vec![Vec2::ZERO],
            slots: vec![(0..files).map(slot).collect()],
        }
    };
    let ideal = (count(files) * f64::from(aspect)).sqrt();
    let ideal = ideal.to_usize().unwrap_or(1);
    let near = ideal.saturating_sub(1).max(1)..=ideal + 2;
    near.filter(move |&columns| columns <= files.max(1))
        .map(square)
}

fn spaced(sites: &[DVec2]) -> Vec<Vec2> {
    sites.iter().map(|p| p.as_vec2() * PITCH).collect()
}

fn slots(points: &[Vec2]) -> Vec<DVec2> {
    let unit = f64::from(PITCH);
    points.iter().map(|p| p.as_dvec2() / unit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The children of each directory, from the parents of all but the first.
    fn tree(parents: impl IntoIterator<Item = usize>) -> Vec<Vec<usize>> {
        let mut children = vec![Vec::new()];
        for (i, parent) in parents.into_iter().enumerate() {
            children[parent].push(i + 1);
            children.push(Vec::new());
        }
        children
    }

    fn branches<'a>(children: &'a [Vec<usize>], counts: &'a [usize]) -> Branches<'a> {
        Branches {
            children,
            counts,
            aspect: 1.6,
            deadline: None,
            limit: None,
            search: Search::FULL,
        }
    }

    fn assert_legal(children: &[Vec<usize>], found: &Arrangement) {
        let sites: Vec<_> = found.points.iter().map(|p| p.as_dvec2()).collect();
        assert!(Topology::new(children).certified(&sites, None));
        let crowding = crowding(children, found);
        assert!(crowding <= 1.004, "files overlap by {crowding}");
    }

    #[test]
    fn rows_part_every_file_of_any_shape_of_tree() {
        let shapes: [(Vec<usize>, usize); 5] = [
            (Vec::new(), 1_000),
            ((0..500).collect(), 1),
            (vec![0; 500], 1),
            ((0..500).map(|i| i / 3).collect(), 7),
            ((0..500).map(|i| i / 2 * 2).collect(), 0),
        ];
        for (parents, files) in shapes {
            let children = tree(parents);
            let counts: Vec<_> = (0..children.len())
                .map(|i| if i % 9 == 0 { 9 * files } else { files })
                .collect();
            assert_legal(&children, &branches(&children, &counts).rows());
        }
    }

    #[test]
    fn more_drawings_share_the_same_work() {
        let starts = |attention| Search::FULL.shared(attention, 20, 100).most;
        let alone = starts(600.0);
        for drawings in [2, 30, 1_000] {
            let each = starts(600.0 / count(drawings));
            assert!(each >= 4 && drawings * each <= alone + 4 * drawings);
        }
        assert!(Search::FULL.shared(600.0, 500, 100).most < alone);
    }

    #[test]
    fn a_drawing_beats_its_rows_and_keeps_every_file_clear() {
        let children = tree((0..30).map(|i| i / 3));
        let counts: Vec<_> = (0..31).map(|i| i * 7 % 23).collect();
        let branches = branches(&children, &counts);
        let found = branches.drawn(None);
        assert!(2.0 * branches.across(&found[0]) < branches.across(&branches.rows()));
        for found in &found {
            assert_legal(&children, found);
            assert_eq!(found.slots.iter().map(Vec::len).collect::<Vec<_>>(), counts);
        }
        // A new directory leaves the rest where a drawing can start from.
        let mut held: Vec<_> = found[0].points.iter().copied().map(Some).collect();
        held[17] = None;
        for found in branches.drawn(Some(&held)) {
            assert_legal(&children, &found);
        }
    }

    #[test]
    fn a_drawing_cut_short_is_still_far_better_than_its_rows() {
        let children = tree((0..60).map(|i| i / 3));
        let counts: Vec<_> = (0..61).map(|i| i * 7 % 23).collect();
        for left in [0, 1, 3, 10, 30].map(Duration::from_millis) {
            let branches = Branches {
                deadline: Some(Instant::now() + left),
                limit: Some(Duration::from_secs(5)),
                ..branches(&children, &counts)
            };
            let found = &branches.drawn(None)[0];
            assert_legal(&children, found);
            let rows = branches.across(&branches.rows());
            assert!(3.0 * branches.across(found) < rows, "after {left:?}");
        }
    }

    #[test]
    fn a_hostile_tree_is_drawn_legally_soon_after_its_time() {
        const MANY: usize = 10_000;
        let shapes: [(Vec<usize>, usize); 7] = [
            (Vec::new(), 100_000),
            (vec![0], 500_000),
            ((0..MANY).collect(), 1),
            (vec![0; MANY], 1),
            ((0..MANY).map(|i| i / 100).collect(), 3),
            ((0..MANY).map(|i| i / 2 * 2).collect(), 2),
            ((0..MANY).map(|i| i / 3).collect(), 1),
        ];
        for (parents, files) in shapes {
            let children = tree(parents);
            let counts = vec![files; children.len()];
            for limit in [0, 200].map(Duration::from_millis) {
                let started = Instant::now();
                let branches = Branches {
                    deadline: Some(started + limit),
                    limit: Some(limit),
                    ..branches(&children, &counts)
                };
                let found = branches.drawn(None);
                // Far more than it takes, but less than work that grows with pairs.
                assert!(started.elapsed() < limit + Duration::from_secs(10));
                assert_legal(&children, &found[0]);
            }
        }
    }

    #[test]
    fn seating_the_children_of_one_directory_ends_with_the_time() {
        let children = tree([0, 0, 0]);
        let topology = Topology::new(&children);
        let mut sites = vec![Some(DVec2::ZERO), Some(DVec2::X), None, None];
        let mut wedges = Wedges::new(&topology, &sites);
        assert!(wedges.seat(&mut sites, 0, Some(Instant::now())).is_none());
        assert!(wedges.seat(&mut sites, 0, None).is_some());
        assert!(sites.iter().all(Option::is_some));
    }

    #[test]
    fn a_drawing_is_the_same_on_any_number_of_threads() {
        let children = tree((0..30).map(|i| i / 3));
        let counts: Vec<_> = (0..31).map(|i| i * 7 % 23).collect();
        let branches = Branches {
            search: Search {
                starts: 24,
                batch: 8,
                idle: 1,
                most: 29,
            },
            ..branches(&children, &counts)
        };
        let drawn = |threads: usize| {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(threads);
            pool.build().unwrap().install(|| branches.drawn(None))
        };
        let alone = drawn(1);
        // No count of threads stands for every core.
        for threads in [4, 0] {
            assert!(alone == drawn(threads), "{threads} threads differ");
        }
    }
}
