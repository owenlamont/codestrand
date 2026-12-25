//! A way between two drawings of one tree that draws the branches in its way in along
//! their own edges, turns the rest and lets them out again.
use super::{HALF, NODE_RADIUS, Pose, route::Route};
use crate::layout::sweep::Edge;
use glam::DVec2;
use num_traits::ToPrimitive;
use std::f64::consts::{FRAC_PI_2, PI, TAU};

/// Straight parts the turn is cut into.
const PARTS: u16 = 24;
/// The share of the room beside a branch that what is drawn in there may take.
const SHARE: f64 = 0.35;
/// Times more branches are drawn in before giving up.
const ROUNDS: usize = 16;
/// How often a branch proven clear is halved, as in the motion proof.
const SPLITS: u8 = 4;

struct Branch {
    parent: usize,
    children: Vec<usize>,
    /// The angle to it from its parent's own stem, or from the root's first branch, and
    /// its length, in both drawings.
    turn: [f64; 2],
    length: [f64; 2],
    /// The narrowest angle to a branch beside it.
    gap: f64,
    /// How near anything it does not meet comes to it.
    clear: f64,
}

struct Tree {
    branches: Vec<Branch>,
    /// The heading of the root's first branch, and the root.
    first: [f64; 2],
    root: [DVec2; 2],
}

impl Tree {
    /// `None` when the drawings differ in the turning order of some branch.
    fn new(ends: [&Pose; 2]) -> Option<Self> {
        let sites = ends.map(|pose| -> Vec<_> {
            pose.cells
                .iter()
                .map(|cell| cell.point.as_dvec2())
                .collect()
        });
        let parent = |i: usize| ends[0].cells[i].parent;
        let mut branches: Vec<_> = (0..sites[0].len())
            .map(|i| Branch {
                parent: parent(i).unwrap_or(0),
                children: Vec::new(),
                turn: [0.0; 2],
                length: [0.0; 2],
                gap: TAU,
                clear: f64::INFINITY,
            })
            .collect();
        for i in 1..branches.len() {
            let parent = branches[i].parent;
            branches[parent].children.push(i);
        }
        let stem =
            |end: usize, i: usize| sites[end][i] - sites[end][parent(i).unwrap_or(0)];
        let first = *branches[0].children.first()?;
        for v in 0..branches.len() {
            let mut ring = branches[v].children.clone();
            for end in 0..2 {
                let axis = if v == 0 {
                    stem(end, first)
                } else {
                    -stem(end, v)
                };
                for &child in &ring {
                    let turn = axis.angle_to(stem(end, child)).rem_euclid(TAU);
                    branches[child].turn[end] = turn;
                    branches[child].length[end] = stem(end, child).length();
                }
            }
            let turn = |i: usize, end: usize| branches[i].turn[end];
            ring.sort_by(|&a, &b| turn(a, 0).total_cmp(&turn(b, 0)));
            if !ring.is_sorted_by(|&a, &b| turn(a, 1) < turn(b, 1)) {
                return None;
            }
            let ends = [0, 1].map(|end| {
                let turns = ring.iter().map(|&i| turn(i, end));
                let turns = std::iter::once(0.0).chain(turns);
                turns.chain(std::iter::once(TAU)).collect::<Vec<_>>()
            });
            let gaps: Vec<_> = (0..=ring.len())
                .map(|k| ends.iter().map(|t| t[k + 1] - t[k]).fold(TAU, f64::min))
                .collect();
            for (k, &i) in ring.iter().enumerate() {
                // The root's first branch also ends its last gap.
                let before = if v == 0 && k == 0 {
                    gaps[ring.len()]
                } else {
                    gaps[k]
                };
                branches[i].gap = before.min(gaps[k + 1]);
            }
        }
        let n = branches.len();
        let pairs = (1..n).flat_map(|i| (1..n).map(move |j| (i, j)));
        for (i, j) in pairs {
            let [p, q] = [i, j].map(|branch| branches[branch].parent);
            if j != i && j != p && q != i && q != p {
                for sites in &sites {
                    let near = apart([sites[p], sites[i]], [sites[q], sites[j]]);
                    branches[i].clear = branches[i].clear.min(near);
                }
            }
        }
        Some(Self {
            first: [0, 1].map(|end| stem(end, first).to_angle()),
            root: [sites[0][0], sites[1][0]],
            branches,
        })
    }

    /// The sites `share` of the way round, each branch `length` long.
    fn drawn(&self, share: f64, length: impl Fn(usize) -> f64) -> Vec<DVec2> {
        let mut sites =
            vec![self.root[0].lerp(self.root[1], share); self.branches.len()];
        let mut heading = vec![0.0; sites.len()];
        let swing = (self.first[1] - self.first[0] + PI).rem_euclid(TAU) - PI;
        for i in 1..sites.len() {
            let Branch { parent, turn, .. } = self.branches[i];
            let axis = if parent == 0 {
                self.first[0] + swing * share
            } else {
                heading[parent] + PI
            };
            heading[i] = axis + turn[0] + (turn[1] - turn[0]) * share;
            sites[i] = sites[parent] + DVec2::from_angle(heading[i]) * length(i);
        }
        sites
    }

    fn turned(&self, share: f64, length: &[Option<f64>]) -> Vec<DVec2> {
        self.drawn(share, |i| {
            let [from, to] = self.branches[i].length;
            length[i].unwrap_or(from.powf(1.0 - share) * to.powf(share))
        })
    }

    /// The room branch `i` leaves around directory `v`, or its length if they meet.
    fn beside(&self, sites: &[DVec2], v: usize, i: usize) -> f64 {
        let edge = [sites[self.branches[i].parent], sites[i]];
        if self.branches[i].parent == v || i == v {
            edge[0].distance(edge[1])
        } else {
            from_edge(sites[v], edge)
        }
    }

    /// How long each branch in `folded` is once drawn in.
    fn stubs(&self, folded: &[bool]) -> Vec<Option<f64>> {
        let n = self.branches.len();
        let mut room = vec![f64::INFINITY; n];
        let open: Vec<_> = (1..n).filter(|&i| !folded[i]).collect();
        for part in 0..=PARTS {
            let share = f64::from(part) / f64::from(PARTS);
            let sites = self.turned(share, &vec![None; n]);
            for v in (0..n).filter(|&v| v == 0 || !folded[v]) {
                let near = open.iter().map(|&i| self.beside(&sites, v, i));
                room[v] = near.map(|near| SHARE * near).fold(room[v], f64::min);
            }
        }
        let mut stubs = vec![None; n];
        for i in (1..n).filter(|&i| folded[i]) {
            let Branch {
                parent,
                length,
                gap,
                clear,
                ..
            } = self.branches[i];
            let stub = (room[parent] / 1.5).min(length[0]).min(length[1]);
            stubs[i] = Some(stub);
            room[i] = SHARE * (stub * gap.min(FRAC_PI_2).sin()).min(clear);
        }
        stubs
    }

    fn height(&self) -> Vec<usize> {
        let mut height = vec![0; self.branches.len()];
        for i in (1..height.len()).rev() {
            let parent = self.branches[i].parent;
            height[parent] = height[parent].max(height[i] + 1);
        }
        height
    }

    fn size(&self) -> Vec<usize> {
        let mut size = vec![1; self.branches.len()];
        for i in (1..size.len()).rev() {
            size[self.branches[i].parent] += size[i];
        }
        size
    }

    /// The branches that meet another between two of `stops`.
    fn meeting(&self, stops: &[Vec<DVec2>]) -> Vec<[usize; 2]> {
        let mut found = Vec::new();
        for pair in stops.windows(2) {
            let edges: Vec<_> = (1..self.branches.len())
                .map(|i| {
                    let ids = [self.branches[i].parent, i];
                    Edge {
                        ids,
                        from: ids.map(|j| pair[0][j]),
                        to: ids.map(|j| pair[1][j]),
                    }
                })
                .collect();
            let pairs = (0..edges.len()).flat_map(|a| (0..a).map(move |b| (a, b)));
            let meet = pairs.filter(|&(a, b)| !edges[a].separated(edges[b], SPLITS));
            found.extend(meet.map(|(a, b)| [a + 1, b + 1]));
        }
        found
    }

    /// Crossing-free sites on the way from one drawing to the other, with as few branches
    /// drawn in as that takes.
    fn way(&self) -> Option<Vec<Vec<DVec2>>> {
        let size = self.size();
        let mut folded = vec![false; self.branches.len()];
        for _ in 0..ROUNDS {
            let stops = self.stops(&folded);
            let meeting = self.meeting(&stops);
            if meeting.is_empty() {
                return Some(stops);
            }
            let before = folded.clone();
            for pair in meeting {
                if pair.iter().any(|&i| folded[i] && !before[i]) {
                    continue;
                }
                let open = pair.into_iter().filter(|&i| !before[i]);
                let smaller = open.min_by_key(|&i| size[i]);
                // Two that are drawn in already need what holds one of them drawn in.
                let mut pick = smaller.unwrap_or(pair[0].max(pair[1]));
                while before[pick] {
                    pick = self.branches[pick].parent;
                }
                folded[pick] = pick != 0;
            }
            for i in 1..folded.len() {
                folded[i] |= folded[self.branches[i].parent];
            }
            if folded == before {
                break;
            }
        }
        None
    }

    fn stops(&self, folded: &[bool]) -> Vec<Vec<DVec2>> {
        let stubs = self.stubs(folded);
        let height = self.height();
        let levels = (1..height.len())
            .filter(|&i| folded[i])
            .map(|i| height[i] + 1)
            .max();
        let levels = levels.unwrap_or(0);
        let drawn_in = |end: usize, level: usize| {
            self.drawn(if end == 0 { 0.0 } else { 1.0 }, |i| {
                let drawn = stubs[i].filter(|_| height[i] < level);
                drawn.unwrap_or(self.branches[i].length[end])
            })
        };
        let mut stops: Vec<_> = (0..=levels).map(|level| drawn_in(0, level)).collect();
        stops.extend(
            (1..PARTS)
                .map(|part| self.turned(f64::from(part) / f64::from(PARTS), &stubs)),
        );
        stops.extend((0..=levels).rev().map(|level| drawn_in(1, level)));
        stops
    }
}

fn from_edge(p: DVec2, [a, b]: [DVec2; 2]) -> f64 {
    let along = b - a;
    let share = (p - a).dot(along) / along.length_squared().max(f64::MIN_POSITIVE);
    p.distance(a + along * share.clamp(0.0, 1.0))
}

/// The distance between two edges that do not cross.
fn apart(a: [DVec2; 2], b: [DVec2; 2]) -> f64 {
    let ends = a
        .map(|p| from_edge(p, b))
        .into_iter()
        .chain(b.map(|p| from_edge(p, a)));
    ends.fold(f64::INFINITY, f64::min)
}

impl Pose {
    /// The certified way to `to` within `limit` ticks for a tree that nothing more
    /// direct lets out, however small its files get.
    pub(super) fn folded(&self, to: &Self, limit: usize) -> Option<Route> {
        let tree = Tree::new([self, to])?;
        let sites = tree.way()?;
        let n = self.cells.len();
        let radius: Vec<_> = (0..n)
            .map(|i| {
                let offsets = self.cells[i].offsets.iter().chain(&to.cells[i].offsets);
                let reach = offsets.map(|o| f64::from(o.length())).fold(0.0, f64::max);
                (reach + f64::from(HALF) * 1.5).max(f64::from(NODE_RADIUS) * 2.0)
            })
            .collect();
        // The largest files that stand clear at each stop.
        let pairs = || {
            let pairs = (0..n).flat_map(|i| (1..n).map(move |j| (i, j)));
            pairs.filter(|(i, j)| i != j)
        };
        let clear = |stop: &Vec<DVec2>| {
            let scales = pairs().map(|(i, j)| {
                let beside = 0.8 * tree.beside(stop, i, j);
                beside.min(0.45 * stop[i].distance(stop[j])) / radius[i]
            });
            scales.fold(f64::INFINITY, f64::min)
        };
        let scales: Vec<_> = sites.iter().map(clear).collect();
        let count = (sites.len() - 1).to_f32()?;
        let mut passed = vec![self.clone()];
        for (k, stop) in sites.iter().enumerate() {
            let share = k.to_f32()? / count;
            let near = &scales[k.saturating_sub(1)..(k + 2).min(scales.len())];
            let size = near
                .iter()
                .copied()
                .fold(f64::INFINITY, f64::min)
                .to_f32()?;
            let mut cells = self.cells.clone();
            for ((cell, end), site) in cells.iter_mut().zip(&to.cells).zip(stop) {
                cell.point = site.as_vec2();
                for (offset, &end) in cell.offsets.iter_mut().zip(&end.offsets) {
                    *offset = offset.lerp(end, share);
                }
            }
            passed.push(Self::new(
                cells,
                size.min(self.size(to, share).max(self.scale)),
            ));
        }
        passed.push(to.clone());
        let route = self.shortened(&passed);
        route.filter(|route| route.ticks <= limit)
    }

    /// The way through as few of `stops` as the motion proof lets it.
    fn shortened(&self, stops: &[Self]) -> Option<Route> {
        let mut way = vec![self.clone()];
        let mut at = 0;
        while at + 1 < stops.len() {
            let mut next = stops.len() - 1;
            while !stops[at].reaches(&stops[next], None) {
                if next == at + 1 {
                    return None;
                }
                next = at + (next - at).div_ceil(2).min(next - at - 1);
            }
            way.push(stops[next].clone());
            at = next;
        }
        let ticks = way.windows(2).map(|pair| pair[0].span(&pair[1])).sum();
        Some(Route { stops: way, ticks })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Cell, Slots};
    use super::*;
    use glam::Vec2;

    fn drawing(sites: [(f32, f32); 4]) -> Pose {
        let parents = [None, Some(0), Some(1), Some(0)];
        let cells = sites.into_iter().zip(parents).enumerate();
        let cells = cells.map(|(id, ((x, y), parent))| Cell {
            id,
            parent,
            point: Vec2::new(x, y),
            slots: Slots::default(),
            offsets: Box::new([Vec2::ZERO]),
        });
        Pose::new(cells.collect(), 1.0)
    }

    #[test]
    fn a_branch_that_reaches_round_another_is_drawn_in_to_pass_it() {
        let round = drawing([(0.0, 0.0), (8.0, 0.0), (-8.0, 12.0), (0.0, 4.0)]);
        let short = drawing([(0.0, 0.0), (8.0, 0.0), (4.0, 4.0), (0.0, 12.0)]);
        assert!(round.way(&short, usize::MAX, None).is_none());
        for (from, to) in [(&round, &short), (&short, &round)] {
            let route = from.folded(to, usize::MAX).unwrap();
            let legs = || route.stops.windows(2);
            assert!(legs().all(|pair| pair[0].reaches(&pair[1], None)));
            assert_eq!(route.ticks, legs().map(|p| p[0].span(&p[1])).sum::<usize>());
            assert!(from.folded(to, route.ticks - 1).is_none());
        }
    }

    #[test]
    fn branches_in_another_order_have_no_way() {
        let star = |sites| {
            let mut pose = drawing(sites);
            pose.cells[2].parent = Some(0);
            pose
        };
        let one = star([(0.0, 0.0), (8.0, 0.0), (0.0, 8.0), (-8.0, 0.0)]);
        let other = star([(0.0, 0.0), (8.0, 0.0), (-8.0, 0.0), (0.0, 8.0)]);
        assert!(one.folded(&other, usize::MAX).is_none());
    }
}
