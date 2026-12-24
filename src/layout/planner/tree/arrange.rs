//! Fresh arrangements of a tree that something already stands in.
use super::{
    Grid, PITCH, cells, choose, clearance, expired, fan,
    geometry::{Topology, count},
    optimise, refine_current,
};
use glam::{DVec2, Vec2};
use num_traits::ToPrimitive;
use rayon::prelude::*;
use std::{
    collections::HashMap, f64::consts::TAU, ops::ControlFlow, sync::Arc, time::Instant,
};

/// Directory sites and the file offsets around each, at a file scale of one.
#[derive(Clone, Debug)]
pub(in crate::layout) struct Arrangement {
    pub(in crate::layout) points: Vec<Vec2>,
    pub(in crate::layout) slots: Vec<Vec<Vec2>>,
    /// Sites passed on the way here from those held, no edge crossing another between
    /// them. Empty when the arrangement did not grow from those.
    pub(in crate::layout) trail: Trail,
}

/// A refinement that leaves more than this share of the size gains nothing.
const SETTLED: f32 = 0.98;
/// Refinements in a row that gain nothing before they end.
pub(in crate::layout) const STALLED: usize = 3;
/// Rounds of refinement that open the narrowest wedge a burst is seated in.
const ROUNDS: usize = 12;

pub(in crate::layout) type Trail = Vec<Arc<[Vec2]>>;

/// How many starts an arrangement is solved from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::layout) enum Effort {
    /// Those grown from what is held, whose trails lead there.
    Least,
    Usual,
    Most,
}

/// A tree, parents first, whose directories hold `counts` files.
pub(in crate::layout) struct Branches<'a> {
    pub(in crate::layout) children: &'a [Vec<usize>],
    pub(in crate::layout) counts: &'a [usize],
    pub(in crate::layout) aspect: f32,
    pub(in crate::layout) deadline: Option<Instant>,
    /// Whether something still needs a good seat, however late it is. The start from
    /// what is held then runs to its end, which is a fixed amount of work.
    pub(in crate::layout) owed: bool,
}

/// Sites every directory missing from `held` in the free wedge around its nearest held
/// ancestor, between the branches it stands between.
pub(in crate::layout) fn seated(
    children: &[Vec<usize>],
    held: &[Option<Vec2>],
) -> Vec<Vec2> {
    let tree = Topology::new(children);
    let mut sites: Vec<_> = held.iter().map(|p| p.map(Vec2::as_dvec2)).collect();
    let rows = Rows::new(children);
    for parent in 0..children.len() {
        let Some(at) = sites[parent] else { continue };
        for (child, stem, slice) in seat(&tree, &mut sites, parent) {
            if children[child].is_empty() {
                continue;
            }
            // The branch keeps to the outer half of its stem, no wider than its slice.
            let (wide, deep) = rows.size(children, child);
            let step = stem / (2.0 * count(deep));
            let across = 0.5 * stem.length() * (slice / 2.0).min(0.5).tan();
            let side = stem.normalize().perp() * (2.0 * across / count(wide));
            rows.place(
                children,
                child,
                |x, row| at + stem / 2.0 + step * row + side * x,
                &mut sites,
            );
        }
    }
    sites
        .into_iter()
        .map(|p| p.expect("a tree's directories hang together").as_vec2())
        .collect()
}

/// A tree in rows by depth, each subtree in columns of its own, so that no edge can
/// cross another however deep it is.
struct Rows {
    /// The columns each directory's subtree takes.
    leaves: Vec<usize>,
}

impl Rows {
    fn new(children: &[Vec<usize>]) -> Self {
        let mut leaves = vec![1; children.len()];
        for (i, children) in children.iter().enumerate().rev() {
            let below: usize = children.iter().map(|&child| leaves[child]).sum();
            leaves[i] = below.max(1);
        }
        Self { leaves }
    }

    /// The columns and the rows below `root` that its subtree takes.
    fn size(&self, children: &[Vec<usize>], root: usize) -> (usize, usize) {
        let mut row = vec![root];
        let mut deep = 0;
        loop {
            row = row.iter().flat_map(|&i| &children[i]).copied().collect();
            if row.is_empty() {
                return (self.leaves[root], deep);
            }
            deep += 1;
        }
    }

    /// Puts the subtree of `root` where `at` says, from the columns it stands right of
    /// the middle and the rows it stands below `root`.
    fn place(
        &self,
        children: &[Vec<usize>],
        root: usize,
        at: impl Fn(f64, f64) -> DVec2,
        sites: &mut [Option<DVec2>],
    ) {
        let middle = count(self.leaves[root]) / 2.0;
        let mut open = vec![(root, 0, 0)];
        while let Some((i, mut left, row)) = open.pop() {
            let x = count(left) + count(self.leaves[i]) / 2.0 - middle;
            sites[i] = Some(at(x, count(row)));
            for &child in &children[i] {
                open.push((child, left, row + 1));
                left += self.leaves[child];
            }
        }
    }
}

/// Shares the free wedges around `parent` evenly between its missing children. Returns
/// each of those with its stem and the angle left to it.
fn seat(
    tree: &Topology<'_>,
    sites: &mut [Option<DVec2>],
    parent: usize,
) -> Vec<(usize, DVec2, f64)> {
    let Some(at) = sites[parent] else {
        return Vec::new();
    };
    let ring: Vec<_> = tree.neighbours(parent).collect();
    if ring.iter().all(|&i| sites[i].is_some()) {
        return Vec::new();
    }
    let edges: Vec<_> = tree
        .edges()
        .filter_map(|(a, b)| Some(((a, sites[a]? - at), (b, sites[b]? - at))))
        .collect();
    let total: f64 = edges.iter().map(|(a, b)| a.1.distance(b.1)).sum();
    let typical = if edges.is_empty() {
        1.0
    } else {
        total / count(edges.len())
    };
    // Nearly half way to the nearest thing in a slice, as another may come from there.
    let reach = |turn: f64, slice: f64| {
        let distances = edges.iter().map(|&(a, b)| {
            // The slices keep clear of the edges that meet here.
            let ends = [a, b].map(|(i, p)| if i == parent { None } else { Some(p) });
            let first = ends[0].or(ends[1]).expect("an edge has two ends");
            distance_within([first, ends[1].unwrap_or(first)], turn, slice / 2.0)
        });
        0.45 * distances.fold(typical / 0.45, f64::min)
    };
    let n = ring.len();
    let known: Vec<_> = (0..n).filter(|&k| sites[ring[k]].is_some()).collect();
    let angle = |k: usize| (sites[ring[k]].expect("a known branch") - at).to_angle();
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
    let stems: Vec<_> = seats
        .into_iter()
        .map(|(i, turn, slice)| {
            let stem = DVec2::from_angle(turn) * reach(turn, slice);
            (i, stem, slice)
        })
        .collect();
    for &(i, stem, _) in &stems {
        sites[i] = Some(at + stem);
    }
    stems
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

/// The factor that would part `arrangement`'s files, at most one when they stand
/// clear.
pub(in crate::layout) fn crowding(
    children: &[Vec<usize>],
    arrangement: &Arrangement,
) -> f32 {
    let tree = Topology::new(children);
    let unit = f64::from(PITCH);
    let mut grids: Vec<_> = arrangement
        .points
        .iter()
        .zip(&arrangement.slots)
        .map(|(p, slots)| {
            let slots: Vec<_> = slots.iter().map(|o| o.as_dvec2() / unit).collect();
            Grid::new(p.as_dvec2() / unit, &slots)
        })
        .collect();
    for (a, b) in tree.edges() {
        grids[b].parent = Some(grids[a].site);
    }
    clearance(grids.iter().zip(arrangement.slots.iter().map(Vec::len)))
}

impl Branches<'_> {
    /// Arrangements of the tree. With directories `held` they keep near those: grown
    /// from them, and solved afresh at the rotation nearest them. None is mirrored, so branches keep their turning order.
    pub(in crate::layout) fn arrange(
        &self,
        held: Option<&[Option<Vec2>]>,
        effort: Effort,
    ) -> Vec<Arrangement> {
        if let &[files] = self.counts {
            return blocks(files, self.aspect).collect();
        }
        let topology = Topology::new(self.children);
        let room = DVec2::new(f64::from(self.aspect), 1.0);
        let Some(held) = held else {
            if let Some(found) = self.chosen(&topology) {
                return vec![found];
            }
            let mut found = self.sprouted(room);
            found.push(self.spread());
            return found;
        };
        let (survivors, middle) = survivors(held);
        let centred: Vec<_> = held
            .iter()
            .map(|p| p.map(|p| p - middle.as_vec2()))
            .collect();
        let radii: Vec<_> = self.counts.iter().map(|&n| super::radius(n)).collect();
        let (turns, shapes): (&[f64], &[_]) = match effort {
            Effort::Least => (&[], &[]),
            Effort::Usual => (&[0.0, 0.35, -0.35], &[(1.0, 0.5)]),
            Effort::Most => (
                &[0.0, 0.35, -0.35, 0.8, -0.8],
                &[(1.0, 0.5), (1.34, 0.68), (0.8, 0.22)],
            ),
        };
        let mut starts = [false, true].map(|gentle| Start::Grown { gentle }).to_vec();
        if effort > Effort::Least {
            starts.push(Start::Warm);
        }
        if effort == Effort::Most {
            starts.push(Start::Fresh);
        }
        for &(open, load) in shapes {
            let points = Arc::new(fan::seed(&topology, &radii, open, load));
            if !topology.certified(&points) {
                starts.push(Start::Sprouted);
                continue;
            }
            let nearest = nearest_turn(&points, held, &survivors, middle);
            starts.extend(turns.iter().map(|turn| Start::Fan {
                points: points.clone(),
                turn: nearest + turn,
            }));
        }
        let solved: Vec<Vec<Arrangement>> = starts
            .into_par_iter()
            .map(|start| match start {
                Start::Warm => {
                    let deadline = self.deadline.filter(|_| !self.owed);
                    let warm = Branches { deadline, ..*self };
                    let trail = warm.roomy(&centred);
                    let sites = trail[trail.len() - 1].to_vec();
                    warm.refined(sites, ROUNDS, trail)
                }
                Start::Grown { gentle } => self.grown(&centred, &radii, room, gentle),
                Start::Fresh => self.chosen(&topology).into_iter().collect(),
                Start::Sprouted => self.sprouted(room),
                Start::Fan { points, turn } => {
                    let spin = DVec2::from_angle(turn);
                    let seed = points.iter().map(|&p| spin.rotate(p)).collect();
                    optimise::solve_from(
                        &topology,
                        &radii,
                        room,
                        seed,
                        self.deadline,
                        false,
                        None,
                    )
                    .map_or_else(Vec::new, |sites| {
                        self.refined(spaced(&sites), 1, Trail::new())
                    })
                }
            })
            .collect();
        solved
            .into_iter()
            .flatten()
            .filter(|found| {
                let sites: Vec<_> = found.points.iter().map(|p| p.as_dvec2()).collect();
                topology.certified(&sites)
            })
            .collect()
    }

    /// `rounds` of refinement from `sites`, reached by `trail`, with every step along
    /// the way.
    pub(in crate::layout) fn refined(
        &self,
        mut sites: Vec<Vec2>,
        rounds: usize,
        mut trail: Trail,
    ) -> Vec<Arrangement> {
        let mut found: Vec<Arrangement> = Vec::new();
        let mut size = f32::INFINITY;
        let mut stalled = 0;
        for _ in 0..rounds {
            let before = found.len();
            refine_current(
                self.children,
                self.counts,
                &sites,
                self.aspect,
                self.deadline,
                |grids, factor| {
                    let next = Arrangement {
                        trail: trail.clone(),
                        ..self.arrangement(grids, factor)
                    };
                    if !trail.is_empty() {
                        trail.push(next.points.as_slice().into());
                    }
                    let (low, high) = bounds(&next.points);
                    let across =
                        ((high - low) / Vec2::new(self.aspect, 1.0)).max_element();
                    stalled = if across > SETTLED * size {
                        stalled + 1
                    } else {
                        0
                    };
                    size = size.min(across);
                    found.push(next);
                    if stalled == STALLED {
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    }
                },
            );
            if found.len() == before || stalled == STALLED || expired(self.deadline) {
                break;
            }
            let last = &found[found.len() - 1].points;
            let (low, high) = bounds(last);
            sites = last.iter().map(|p| p - low.midpoint(high)).collect();
        }
        found
    }

    /// The branches between the directories in `some`, by their places there.
    fn among(&self, some: &[usize]) -> Vec<Vec<usize>> {
        let place = |i: &usize| some.binary_search(i).ok();
        some.iter()
            .map(|&i| self.children[i].iter().filter_map(place).collect())
            .collect()
    }

    /// The way from `held` to where everything has a seat, one level of newcomers at a
    /// time, each first given the room of its whole branch.
    fn roomy(&self, held: &[Option<Vec2>]) -> Trail {
        let whole_tree = Topology::new(self.children);
        let unit = f64::from(PITCH);
        let room = DVec2::new(f64::from(self.aspect), 1.0);
        let mut sites: Vec<_> = held
            .iter()
            .map(|p| p.map(|p| p.as_dvec2() / unit))
            .collect();
        let mut whole: Vec<_> = self.counts.iter().map(|&n| super::radius(n)).collect();
        for (i, children) in self.children.iter().enumerate().rev() {
            let area: f64 = children.iter().map(|&child| whole[child].powi(2)).sum();
            whole[i] = whole[i].hypot(area.sqrt());
        }
        let step = |sites: &[Option<DVec2>]| {
            let step: Vec<_> = sites
                .iter()
                .map(|p| p.map(|p| (p * unit).as_vec2()))
                .collect();
            seated(self.children, &step).into()
        };
        let mut trail = vec![step(&sites)];
        while sites.iter().any(Option::is_none) {
            let hosts: Vec<_> =
                (0..sites.len()).filter(|&i| sites[i].is_some()).collect();
            for host in hosts {
                seat(&whole_tree, &mut sites, host);
            }
            let some: Vec<_> =
                (0..sites.len()).filter(|&i| sites[i].is_some()).collect();
            let children = self.among(&some);
            let tree = Topology::new(&children);
            for share in [0.1, 0.3, 1.0] {
                let files = |&i: &usize| {
                    let lacks =
                        self.children[i].iter().any(|&child| sites[child].is_none());
                    let files = super::files_within(whole[i]) * share;
                    let files = files.ceil().to_usize().filter(|_| lacks);
                    files.map_or(self.counts[i], |files| files.max(self.counts[i]))
                };
                let counts: Vec<_> = some.iter().map(files).collect();
                let from: Vec<_> = some.iter().filter_map(|&i| sites[i]).collect();
                let Some((next, _)) =
                    optimise::refine(&tree, &counts, &from, room, self.deadline)
                else {
                    break;
                };
                for (&i, &site) in some.iter().zip(&next) {
                    sites[i] = Some(site);
                }
                trail.push(step(&sites));
            }
        }
        trail
    }

    fn root(&self) -> Vec<Option<Vec2>> {
        let mut sites = vec![None; self.counts.len()];
        sites[0] = Some(Vec2::ZERO);
        sites
    }

    /// The tree grown from its root alone, for one whose fanned branches cross.
    fn sprouted(&self, room: DVec2) -> Vec<Arrangement> {
        let alone = self.root();
        let radii: Vec<_> = self.counts.iter().map(|&n| super::radius(n)).collect();
        let mut found = self.grown(&alone, &radii, room, false);
        for arrangement in &mut found {
            arrangement.trail.clear();
        }
        found
    }

    /// The tree in rows, which always stands clear, with no solve.
    fn spread(&self) -> Arrangement {
        let mut sites = vec![None; self.children.len()];
        let down = |x, row: f64| DVec2::new(x, -row);
        Rows::new(self.children).place(self.children, 0, down, &mut sites);
        let site = |site: Option<DVec2>| site.expect("one tree").as_vec2();
        let mut spread = Arrangement {
            points: sites.into_iter().map(site).collect(),
            slots: self.counts.iter().map(|&n| beside(&[], n)).collect(),
            trail: Trail::new(),
        };
        let factor = crowding(self.children, &spread);
        for point in &mut spread.points {
            *point *= factor;
        }
        spread
    }

    fn arrangement(&self, grids: &[Grid], factor: f32) -> Arrangement {
        let slots = |(grid, &count): (&Grid, &usize)| {
            (0..count).map(|slot| grid.offset(slot)).collect()
        };
        Arrangement {
            points: grids.iter().map(|grid| grid.site * factor).collect(),
            slots: grids.iter().zip(self.counts).map(slots).collect(),
            trail: Trail::new(),
        }
    }

    fn chosen(&self, topology: &Topology<'_>) -> Option<Arrangement> {
        let grids = choose(topology, self.counts, self.deadline, self.aspect)?;
        let factor = clearance(grids.iter().zip(self.counts.iter().copied()));
        Some(self.arrangement(&grids, factor))
    }

    /// The energy solve grown from `held`, which first makes room for the newcomers and
    /// then takes them in one level at a time.
    fn grown(
        &self,
        held: &[Option<Vec2>],
        radii: &[f64],
        room: DVec2,
        gentle: bool,
    ) -> Vec<Arrangement> {
        let whole_tree = Topology::new(self.children);
        let unit = f64::from(PITCH);
        let mut sites: Vec<_> = held
            .iter()
            .map(|p| p.map(|p| p.as_dvec2() / unit))
            .collect();
        let mut whole = radii.to_vec();
        for (i, children) in self.children.iter().enumerate().rev() {
            let area: f64 = children.iter().map(|&child| whole[child].powi(2)).sum();
            whole[i] = whole[i].hypot(area.sqrt());
        }
        let mut trail = Trail::new();
        loop {
            let some: Vec<_> =
                (0..sites.len()).filter(|&i| sites[i].is_some()).collect();
            let children = self.among(&some);
            // A directory takes the room of the branches it still lacks.
            let room_for = |&i: &usize| {
                let lacking = self.children[i].iter().filter(|&&c| sites[c].is_none());
                let area: f64 = lacking.map(|&child| whole[child].powi(2)).sum();
                radii[i].hypot(area.sqrt())
            };
            let mut way = Vec::new();
            let Some(solved) = optimise::solve_from(
                &Topology::new(&children),
                &some.iter().map(room_for).collect::<Vec<_>>(),
                room,
                some.iter().filter_map(|&i| sites[i]).collect(),
                self.deadline,
                gentle,
                Some(&mut way),
            ) else {
                return Vec::new();
            };
            for step in way {
                let mut passed = vec![None; sites.len()];
                for (&i, &site) in some.iter().zip(&step) {
                    passed[i] = Some((site * unit).as_vec2());
                }
                trail.push(seated(self.children, &passed).into());
            }
            for (&i, &site) in some.iter().zip(&solved) {
                sites[i] = Some(site);
            }
            if some.len() == sites.len() {
                let solved = spaced(&solved);
                trail.push(solved.as_slice().into());
                return self.refined(solved, 1, trail);
            }
            for host in some {
                seat(&whole_tree, &mut sites, host);
            }
        }
    }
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
            trail: Trail::new(),
        }
    };
    let ideal = (count(files) * f64::from(aspect)).sqrt();
    let ideal = ideal.to_usize().unwrap_or(1);
    let near = ideal.saturating_sub(1).max(1)..=ideal + 2;
    near.filter(move |&columns| columns <= files.max(1))
        .map(square)
}

/// `more` slots on the lattice that `held` stands on, each clear of its files.
pub(in crate::layout) fn beside(held: &[Vec2], more: usize) -> Vec<Vec2> {
    let unit = f64::from(PITCH);
    let settled: Vec<_> = held.iter().map(|o| o.as_dvec2() / unit).collect();
    let phase = settled
        .first()
        .map_or(DVec2::ZERO, |p| ((p - p.floor()) * 1024.0).round() / 1024.0);
    let key = |p: DVec2| (p.x.floor().to_i32(), p.y.floor().to_i32());
    let mut taken = HashMap::<_, Vec<DVec2>>::new();
    for &p in &settled {
        taken.entry(key(p)).or_default().push(p);
    }
    let clear = |p: DVec2| {
        let around = (-1_i8..=1).flat_map(|x| (-1_i8..=1).map(move |y| (x, y)));
        around
            .map(|(x, y)| key(p + DVec2::new(x.into(), y.into())))
            .filter_map(|near| taken.get(&near))
            .flatten()
            .all(|q| (p - q).abs().max_element() >= 0.999)
    };
    (0..)
        .map(|k| cells::lattice(k) + phase)
        .filter(|&p| clear(p))
        .take(more)
        .map(|p| p.as_vec2() * PITCH)
        .collect()
}

#[derive(Clone)]
enum Start {
    Warm,
    Grown { gentle: bool },
    Fresh,
    Sprouted,
    Fan { points: Arc<Vec<DVec2>>, turn: f64 },
}

fn bounds(points: &[Vec2]) -> (Vec2, Vec2) {
    let low = points.iter().copied().fold(Vec2::INFINITY, Vec2::min);
    let high = points.iter().copied().fold(Vec2::NEG_INFINITY, Vec2::max);
    (low, high)
}

fn spaced(sites: &[DVec2]) -> Vec<Vec2> {
    sites.iter().map(|p| p.as_vec2() * PITCH).collect()
}

/// The directories `held` places, and their centre.
fn survivors(held: &[Option<Vec2>]) -> (Vec<usize>, DVec2) {
    let survivors: Vec<_> = (0..held.len()).filter(|&i| held[i].is_some()).collect();
    let sum: DVec2 = held.iter().flatten().map(|p| p.as_dvec2()).sum();
    let middle = sum / count(survivors.len().max(1));
    (survivors, middle)
}

/// The turn that brings `points` nearest the held directories, by least squares.
fn nearest_turn(
    points: &[DVec2],
    held: &[Option<Vec2>],
    survivors: &[usize],
    middle: DVec2,
) -> f64 {
    let centre = survivors.iter().map(|&i| points[i]).sum::<DVec2>()
        / count(survivors.len().max(1));
    let (mut dot, mut cross) = (0.0, 0.0);
    for &i in survivors {
        let from = points[i] - centre;
        let to = held[i].expect("a survivor").as_dvec2() - middle;
        dot += from.dot(to);
        cross += from.perp_dot(to);
    }
    cross.atan2(dot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    const CHILDREN: [&[usize]; 5] = [&[1, 2, 3], &[4], &[], &[], &[]];

    fn children() -> Vec<Vec<usize>> {
        CHILDREN.map(<[usize]>::to_vec).into()
    }

    #[test]
    fn newcomers_take_the_wedge_between_their_neighbours() {
        let held = [
            Some(Vec2::ZERO),
            Some(Vec2::X * 4.0),
            None,
            Some(Vec2::Y * -4.0),
            None,
        ];
        let sites = seated(&children(), &held);
        let tree = children();
        let certified: Vec<_> = sites.iter().map(|p| p.as_dvec2()).collect();
        assert!(Topology::new(&tree).certified(&certified));
        assert_eq!(sites[1], Vec2::X * 4.0);
    }

    #[test]
    fn a_tree_of_any_depth_spreads_without_crossing_or_collapsing() {
        let chain = |i: usize| if i < 99 { vec![i + 1] } else { Vec::new() };
        let mut children: Vec<_> = (0..100).map(chain).collect();
        children[0].push(100);
        children[50].push(101);
        children.extend([vec![], vec![]]);
        let tree = Branches {
            children: &children,
            counts: &[3; 102],
            aspect: 1.0,
            deadline: None,
            owed: false,
        };
        let spread = tree.spread();
        let sites: Vec<_> = spread.points.iter().map(|p| p.as_dvec2()).collect();
        assert!(Topology::new(&children).certified(&sites));
        assert!(crowding(&children, &spread) <= 1.004);
    }

    #[test]
    fn a_tree_opens_legally_with_no_time_to_solve_it() {
        let children = children();
        let tree = Branches {
            children: &children,
            counts: &[1, 9, 4, 16, 2],
            aspect: 2.0,
            deadline: Some(Instant::now()),
            owed: false,
        };
        let found = tree.arrange(None, Effort::Usual);
        let sites: Vec<_> = found[0].points.iter().map(|p| p.as_dvec2()).collect();
        assert!(Topology::new(&children).certified(&sites));
        assert!(crowding(&children, &found[0]) <= 1.003);
    }

    #[test]
    fn a_branch_born_between_packed_ones_gets_its_room_with_no_time_left() {
        // Eight directories around the root, then a ninth with ten of its own.
        let mut children = vec![Vec::new(); 20];
        children[0] = (1..=9).collect();
        children[9] = (10..20).collect();
        let counts = [&[1][..], &[9; 19]].concat();
        let solve = |held: Option<&[Option<Vec2>]>, deadline| {
            let tree = Branches {
                children: &children,
                counts: &counts,
                aspect: 1.5,
                deadline,
                owed: held.is_some(),
            };
            let size = |found: Arrangement| {
                let (low, high) = bounds(&found.points);
                ((high - low) / Vec2::new(1.5, 1.0)).max_element()
            };
            let found = tree.arrange(held, Effort::Usual).into_iter().map(size);
            found.fold(f32::INFINITY, f32::min)
        };
        let ring = |i: u8| Vec2::from_angle(f32::from(i) * PI / 4.5) * 4.5 * PITCH;
        let held: Vec<_> = (0..20)
            .map(|i| (i < 9).then(|| if i == 0 { Vec2::ZERO } else { ring(i) }))
            .collect();
        let late = solve(Some(&held), Some(Instant::now()));
        assert!(late < 1.5 * solve(None, None), "{late}");
    }

    #[test]
    fn a_burst_grows_from_the_held_tree_and_no_edge_crosses_on_the_way() {
        let children = [
            vec![1, 2, 3],
            vec![4, 5],
            vec![],
            vec![],
            vec![6, 7],
            vec![],
        ];
        let children = [&children[..], &[vec![], vec![]]].concat();
        let tree = Branches {
            children: &children,
            counts: &[1, 9, 4, 16, 2, 5, 3, 3],
            aspect: 2.0,
            deadline: None,
            owed: false,
        };
        let mut held = vec![None; children.len()];
        held[0] = Some(Vec2::ZERO);
        held[1] = Some(Vec2::X * 3.0);
        held[2] = Some(Vec2::new(-2.0, 2.5));
        held[3] = Some(Vec2::new(-2.0, -2.5));
        let topology = Topology::new(&children);
        let found = tree.arrange(Some(&held), Effort::Least);
        assert!(!found.is_empty());
        for arrangement in &found {
            assert!(crowding(&children, arrangement) <= 1.004);
            assert!(arrangement.trail.len() > 1);
            for sites in &arrangement.trail {
                let sites: Vec<_> = sites.iter().map(|p| p.as_dvec2()).collect();
                assert!(topology.certified(&sites));
            }
        }
    }

    #[test]
    fn a_step_that_would_cross_edges_holds_back_only_those() {
        let children = [vec![1, 2], vec![3], vec![], vec![]];
        let tree = Topology::new(&children);
        let from = [(0.0, 0.0), (2.0, 0.0), (0.0, 2.0), (2.0, 1.0)].map(DVec2::from);
        assert!(tree.certified(&from));
        let mut to = from;
        to[3] = DVec2::new(-1.0, 1.0);
        assert!(!tree.certified(&to));
        assert!(tree.mended(&from, &mut to));
        assert_eq!(to, from);

        let mut to = from.map(|p| p * 1.5);
        assert!(tree.mended(&from, &mut to));
        assert_eq!(to, from.map(|p| p * 1.5));
    }

    #[test]
    fn a_tree_solved_afresh_keeps_its_turning_order_near_the_held_one() {
        let children = children();
        let tree = Branches {
            children: &children,
            counts: &[1, 9, 4, 16, 2],
            aspect: 2.0,
            deadline: None,
            owed: false,
        };
        let opening = tree.arrange(None, Effort::Usual).pop().expect("an opening");
        let spin = Vec2::from_angle(2.0);
        let held: Vec<_> = opening
            .points
            .iter()
            .map(|&p| Some(spin.rotate(p)))
            .collect();
        let topology = Topology::new(&children);
        let found = tree.arrange(Some(&held), Effort::Usual);
        assert!(found.len() > 3);
        for arrangement in &found {
            let sites: Vec<_> =
                arrangement.points.iter().map(|p| p.as_dvec2()).collect();
            assert!(topology.certified(&sites));
            assert!(crowding(&children, arrangement) <= 1.004);
        }
    }
}
