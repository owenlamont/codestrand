use glam::DVec2;
use num_traits::ToPrimitive;
use std::time::Instant;

pub(super) fn count(n: usize) -> f64 {
    f64::from(u32::try_from(n).expect("directory and file counts fit u32"))
}

/// The share of the way to any other directory that a directory's files may reach. One
/// half keeps every file corner nearest its own directory.
pub(super) const OWN_SHARE: f64 = 0.5;

/// `x` without its fraction, or nothing below zero.
fn whole(x: f64) -> usize {
    x.to_usize().unwrap_or(if x > 0.0 { usize::MAX } else { 0 })
}

/// The corners of the hull of `points`, which reach as far in every direction.
pub(super) fn hull(mut points: Vec<DVec2>) -> Vec<DVec2> {
    points.sort_unstable_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    points.dedup();
    if points.len() < 3 {
        return points;
    }
    let mut hull: Vec<DVec2> = Vec::new();
    for turn in [false, true] {
        let first = hull.len();
        let mut add = |p: DVec2| {
            while let [.., a, b] = hull[first..]
                && (b - a).perp_dot(p - a) <= 0.0
            {
                hull.pop();
            }
            hull.push(p);
        };
        if turn {
            points.iter().rev().copied().for_each(&mut add);
        } else {
            points.iter().copied().for_each(&mut add);
        }
        hull.pop();
    }
    hull
}

pub(super) struct Topology<'a> {
    pub(super) children: &'a [Vec<usize>],
    pub(super) parent: Vec<usize>,
    /// The neighbours of every directory in turn, its parent first.
    rings: Vec<usize>,
    /// Where each ring starts, and the last one ends.
    first: Vec<usize>,
}

impl<'a> Topology<'a> {
    pub(super) fn new(children: &'a [Vec<usize>]) -> Self {
        let mut parent = vec![0; children.len()];
        for (i, group) in children.iter().enumerate() {
            for &child in group {
                parent[child] = i;
            }
        }
        let mut rings = Vec::with_capacity(2 * children.len());
        let mut first = vec![0];
        for (i, group) in children.iter().enumerate() {
            rings.extend((i != 0).then_some(parent[i]));
            rings.extend_from_slice(group);
            first.push(rings.len());
        }
        Self {
            children,
            parent,
            rings,
            first,
        }
    }

    pub(super) fn edges(&self) -> impl Iterator<Item = (usize, usize)> {
        self.parent
            .iter()
            .copied()
            .enumerate()
            .skip(1)
            .map(|(b, a)| (a, b))
    }

    pub(super) fn neighbours(&self, i: usize) -> impl Iterator<Item = usize> {
        self.rings[self.first[i]..self.first[i + 1]].iter().copied()
    }

    /// Whether the branches at `i` stand in their turning order.
    fn turns(&self, i: usize, sites: &[DVec2]) -> bool {
        let mut ring = self.neighbours(i);
        let Some(first) = ring.next() else {
            return true;
        };
        let axis = sites[first] - sites[i];
        let mut previous = 0.0;
        ring.all(|neighbour| {
            let turn = turn(axis, sites[neighbour] - sites[i]);
            let follows = turn > previous;
            previous = turn;
            follows
        })
    }

    /// The children of each directory in the order they stand in round it.
    pub(super) fn turned(&self, sites: &[DVec2]) -> Vec<Vec<usize>> {
        let turned = |i: usize| {
            let mut ring = self.children[i].clone();
            let stem = if i == 0 {
                ring.first().copied()
            } else {
                Some(self.parent[i])
            };
            if let Some(stem) = stem {
                let axis = sites[stem] - sites[i];
                let turn = |j: usize| turn(axis, sites[j] - sites[i]);
                ring.sort_by(|&a, &b| turn(a).total_cmp(&turn(b)));
            }
            ring
        };
        (0..sites.len()).map(turned).collect()
    }

    /// The directories outwards from `root`, and the branches of each by where that puts
    /// them, their turning order kept.
    pub(super) fn rooted(&self, root: usize) -> (Vec<usize>, Vec<Vec<usize>>) {
        let mut queue = vec![root];
        let mut children = vec![Vec::new(); self.parent.len()];
        children[root].extend(self.neighbours(root));
        for index in 0..self.parent.len() {
            let parent = queue[index];
            for child in children[parent].clone() {
                let ring = &mut children[child];
                ring.extend(self.neighbours(child));
                let at = ring.iter().position(|&j| j == parent);
                ring.rotate_left(at.expect("a parent in the ring") + 1);
                ring.pop();
                queue.push(child);
            }
        }
        (queue, children)
    }

    /// Puts sites of `to` back where they are in the certified `from` until no edge
    /// crosses another, by the pairs in `near`, which hold for a move of up to its `skin`.
    pub(super) fn mended(
        &self,
        near: &Nearby,
        from: &[DVec2],
        to: &mut [DVec2],
    ) -> bool {
        let mut fresh = vec![true; to.len()];
        let mut held = Vec::new();
        for _ in 0..12 {
            for i in 0..to.len() {
                if (fresh[i] || self.neighbours(i).any(|j| fresh[j]))
                    && !self.turns(i, to)
                {
                    held.push(i);
                    held.extend(self.neighbours(i));
                }
            }
            for &(k, a, b) in &near.edges {
                if !(fresh[k] || fresh[a] || fresh[b]) {
                    continue;
                }
                let gap = from_edge_squared(to[k], to[a], to[b]);
                if gap >= (GAP + 2.0 * near.skin).powi(2) {
                    continue;
                }
                let gap = gap.sqrt();
                if gap < GAP && gap < 0.999 * from_edge(from[k], from[a], from[b]) {
                    held.extend([a, b, k]);
                }
                let crossed = |&other: &usize| !disjoint((a, b), (k, other), to);
                for other in self.neighbours(k).filter(crossed) {
                    held.extend([a, b, k, other]);
                }
            }
            if held.is_empty() {
                return true;
            }
            fresh.fill(false);
            for i in held.drain(..) {
                if to[i] != from[i] {
                    to[i] = from[i];
                    fresh[i] = true;
                }
            }
        }
        false
    }

    /// The least factor on `sites` that parts what stands round each of them: from the
    /// share of the way that others own, and from edges that are not its own by `margin`
    /// more. Nothing goes farther than `reaches`; `need` gives how far directory `i` goes
    /// along a normal, as a share of its length squared, to a site or else to an edge.
    pub(super) fn parting(
        &self,
        sites: &[DVec2],
        reaches: &[f64],
        margin: f64,
        need: impl Fn(usize, DVec2, bool) -> f64,
    ) -> f64 {
        let owned = |i: usize, j: usize| {
            let delta = sites[j] - sites[i];
            need(i, delta, false) / (OWN_SHARE * delta.length_squared())
        };
        let edges: Vec<_> = self.edges().collect();
        // What the tree's own edges ask for bounds how far to look for the rest.
        let mut scale = edges
            .iter()
            .map(|&(a, b)| owned(a, b).max(owned(b, a)))
            .fold(0.0, f64::max);
        if edges.is_empty() {
            return scale;
        }
        let points = Near::new(&sites.iter().map(|&p| (p, p)).collect::<Vec<_>>());
        let lines = edges.iter().map(|&(a, b)| (sites[a], sites[b]));
        let lines = Near::new(&lines.collect::<Vec<_>>());
        for (i, &at) in sites.iter().enumerate() {
            let far = |scale: f64| reaches[i] / (OWN_SHARE * scale);
            points.outwards(at, far(scale), |j| {
                if i != j && at.distance(sites[j]) < far(scale) {
                    scale = scale.max(owned(i, j));
                }
                far(scale)
            });
            let reach = reaches[i] + margin;
            lines.outwards(at, reach / scale, |e| {
                let (a, b) = edges[e];
                let normal =
                    (a != i && b != i).then(|| edge_normal(at, sites[a], sites[b]));
                if let Some(normal) = normal.flatten()
                    && normal.length() * scale < reach
                {
                    scale = scale.max(need(i, normal, true) / normal.length_squared());
                }
                reach / scale
            });
        }
        scale
    }

    /// Whether no edge meets another away from the directory they share, as far as can be
    /// told before `deadline`.
    pub(super) fn certified(&self, sites: &[DVec2], deadline: Option<Instant>) -> bool {
        let children = self.turned(sites);
        let tree = Topology::new(&children);
        // Branches of one directory in distinct directions cannot meet, so a busy one is
        // compared only with the edges of others.
        if !(0..sites.len()).all(|i| tree.turns(i, sites))
            || self.edges().any(|(a, b)| sites[a] == sites[b])
        {
            return false;
        }
        let mut edges: Vec<_> = self.edges().collect();
        edges.sort_unstable();
        let lines: Vec<_> = edges.iter().map(|&(a, b)| (sites[a], sites[b])).collect();
        let near = Near::new(&lines);
        (0..near.wide * near.tall).all(|square| {
            let mut rest = near.square(square);
            while let Some(&first) = rest.first() {
                if super::expired(deadline) {
                    return false;
                }
                let parent = edges[first as usize].0;
                let own = rest.partition_point(|&e| edges[e as usize].0 == parent);
                let (mine, others) = rest.split_at(own);
                let clear = |&e: &u32| {
                    let edge = edges[e as usize];
                    others
                        .iter()
                        .all(|&f| disjoint(edge, edges[f as usize], sites))
                };
                if !mine.iter().all(clear) {
                    return false;
                }
                rest = others;
            }
            true
        })
    }
}

/// The pairs of directories, larger first, and of directories and edges that could meet
/// before any site is `skin` slots from where it was.
pub(super) struct Nearby {
    at: Vec<DVec2>,
    skin: f64,
    pub(super) pairs: Vec<(usize, usize)>,
    pub(super) edges: Vec<(usize, usize, usize)>,
}

impl Nearby {
    pub(super) fn new(
        tree: &Topology<'_>,
        sites: &[DVec2],
        radii: &[f64],
        skin: f64,
    ) -> Self {
        let points: Vec<_> = sites.iter().map(|&p| (p, p)).collect();
        let edges: Vec<_> = tree.edges().collect();
        let lines: Vec<_> = edges.iter().map(|&(a, b)| (sites[a], sites[b])).collect();
        let (points, lines) = (Near::new(&points), Near::new(&lines));
        let mut near = Self {
            at: sites.to_vec(),
            skin,
            pairs: Vec::new(),
            edges: Vec::new(),
        };
        let mut seen = vec![usize::MAX; edges.len()];
        for (i, &p) in sites.iter().enumerate() {
            let reach = radii[i] / OWN_SHARE + 2.0 * skin;
            points.around(p, p, reach, |j| {
                if (radii[j], j) < (radii[i], i)
                    && p.distance_squared(sites[j]) < reach * reach
                {
                    near.pairs.push((i, j));
                }
            });
            let reach = radii[i].max(GAP + 2.0 * skin) + 2.0 * skin;
            lines.around(p, p, reach, |e| {
                let (a, b) = edges[e];
                if seen[e] != i
                    && a != i
                    && b != i
                    && from_edge_squared(p, sites[a], sites[b]) < reach * reach
                {
                    near.edges.push((i, a, b));
                }
                seen[e] = i;
            });
        }
        near.pairs.sort_unstable();
        near.pairs.dedup();
        near
    }

    pub(super) fn holds(&self, sites: &[DVec2]) -> bool {
        let mut ways = self
            .at
            .iter()
            .zip(sites)
            .map(|(a, b)| a.distance_squared(*b));
        ways.all(|way| way <= self.skin * self.skin)
    }
}

/// Which items lie in each square of a grid, for finding those near a place.
pub(super) struct Near {
    low: DVec2,
    size: f64,
    wide: usize,
    tall: usize,
    first: Vec<u32>,
    items: Vec<u32>,
}

impl Near {
    /// `shapes` are segments from one point to another, each taking the squares it passes.
    pub(super) fn new(shapes: &[(DVec2, DVec2)]) -> Self {
        let ends = || shapes.iter().flat_map(|&(a, b)| [a, b]);
        let low = ends().fold(DVec2::splat(f64::INFINITY), DVec2::min);
        let high = ends().fold(DVec2::splat(f64::NEG_INFINITY), DVec2::max);
        let span = (high - low).max(DVec2::splat(1e-9));
        let size = (span.element_product() / count(shapes.len()))
            .sqrt()
            .max(span.max_element() / 256.0);
        let mut near = Self {
            low,
            size,
            wide: whole(span.x / size) + 1,
            tall: whole(span.y / size) + 1,
            first: Vec::new(),
            items: Vec::new(),
        };
        let mut first = vec![0_u32; near.wide * near.tall + 1];
        for &(a, b) in shapes {
            near.squares(a, b, 0.0, |square| first[square + 1] += 1);
        }
        for k in 1..first.len() {
            first[k] += first[k - 1];
        }
        let mut items = vec![0; first[first.len() - 1] as usize];
        let mut next = first.clone();
        for (i, &(a, b)) in (0..).zip(shapes) {
            near.squares(a, b, 0.0, |square| {
                items[next[square] as usize] = i;
                next[square] += 1;
            });
        }
        near.first = first;
        near.items = items;
        near
    }

    /// Visits the squares within `pad` of the segment, and maybe some beyond.
    fn squares(&self, a: DVec2, b: DVec2, pad: f64, mut visit: impl FnMut(usize)) {
        let pad = pad + 1e-6;
        let place = |x: f64, n: usize| whole(x / self.size).min(n - 1);
        let (a, b) = (a - self.low, b - self.low);
        let (a, b) = if a.y <= b.y { (a, b) } else { (b, a) };
        let (top, bottom) = (place(a.y - pad, self.tall), place(b.y + pad, self.tall));
        let flat = b.y - a.y < 1e-12;
        for row in top..=bottom {
            let at =
                |y: f64| a.x + (b.x - a.x) * ((y - a.y) / (b.y - a.y)).clamp(0.0, 1.0);
            // The first and last rows stand for all beyond them too.
            let p = if flat || row == 0 {
                a.x
            } else {
                at(count(row) * self.size - pad)
            };
            let q = if flat || row + 1 == self.tall {
                b.x
            } else {
                at(count(row + 1) * self.size + pad)
            };
            let (left, right) = (p.min(q) - pad, p.max(q) + pad);
            for column in place(left, self.wide)..=place(right, self.wide) {
                visit(row * self.wide + column);
            }
        }
    }

    fn square(&self, square: usize) -> &[u32] {
        &self.items[self.first[square] as usize..self.first[square + 1] as usize]
    }

    /// Visits the items from `p` outwards until it has seen all within what `visit` last
    /// gave, from `far` on; it may see an item again, and some beyond.
    pub(super) fn outwards(
        &self,
        p: DVec2,
        mut far: f64,
        mut visit: impl FnMut(usize) -> f64,
    ) {
        let mut seen = far.min(0.5 * self.size);
        loop {
            self.around(p, p, seen, |item| far = visit(item));
            if seen >= far {
                return;
            }
            seen *= 2.0;
        }
    }

    /// Visits the items within `pad` of the segment, maybe more than once, and others.
    pub(super) fn around(
        &self,
        a: DVec2,
        b: DVec2,
        pad: f64,
        mut visit: impl FnMut(usize),
    ) {
        self.squares(a, b, pad, |square| {
            for &item in self.square(square) {
                visit(item as usize);
            }
        });
    }
}

/// A number from 0 up to 4 that grows with the angle from `axis` round to `to`, without
/// the cost of the angle.
fn turn(axis: DVec2, to: DVec2) -> f64 {
    let (along, across) = (axis.dot(to), axis.perp_dot(to));
    let part = along / (along.abs() + across.abs());
    if across >= 0.0 {
        1.0 - part
    } else {
        3.0 + part
    }
}

/// How near, in slots, a relaxing site may come to an edge it is not on.
const GAP: f64 = 0.4;

fn from_edge(p: DVec2, a: DVec2, b: DVec2) -> f64 {
    from_edge_squared(p, a, b).sqrt()
}

fn from_edge_squared(p: DVec2, a: DVec2, b: DVec2) -> f64 {
    let along = b - a;
    let share = (p - a).dot(along) / along.length_squared().max(f64::MIN_POSITIVE);
    p.distance_squared(a + along * share.clamp(0.0, 1.0))
}

fn disjoint((a, b): (usize, usize), (i, j): (usize, usize), sites: &[DVec2]) -> bool {
    let (from, to) = (sites[a], sites[b]);
    if a == i || a == j || b == i || b == j {
        let common = if a == i || a == j { from } else { to };
        let first = from + to - 2.0 * common;
        let second = sites[i] + sites[j] - 2.0 * common;
        first.perp_dot(second).abs() > 1e-9 || first.dot(second) < 0.0
    } else {
        separate(from, to, sites[i], sites[j]) || separate(sites[i], sites[j], from, to)
    }
}

// A segment cannot cross a line when both endpoints are strictly on one side.
fn separate(a: DVec2, b: DVec2, c: DVec2, d: DVec2) -> bool {
    let side = |p: DVec2| (b - a).perp_dot(p - a);
    let first = side(c);
    let second = side(d);
    (first.min(second) > 1e-9 || first.max(second) < -1e-9)
        || a.max(b).cmplt(c.min(d)).any()
        || c.max(d).cmplt(a.min(b)).any()
}

// Endpoint cells protect slots that project beyond a segment, so only an interior
// projection adds a half-plane.
pub(super) fn edge_normal(site: DVec2, from: DVec2, to: DVec2) -> Option<DVec2> {
    let edge = to - from;
    let along = (site - from).dot(edge);
    if along <= 0.0 || along >= edge.length_squared() {
        return None;
    }
    Some(from - site + edge * (along / edge.length_squared()))
}

// The closest corner to a competing site maximises the projection onto the bisector normal.
pub(super) fn support(delta: DVec2, offset: DVec2, half: f64) -> f64 {
    delta.dot(offset) + half * delta.abs().element_sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grid_finds_every_edge_near_a_place() {
        let mut random = crate::layout::planner::tree::optimise::Random(3);
        let mut point = || random.point() * 20.0;
        let mut lines: Vec<_> = (0..200).map(|_| (point(), point())).collect();
        lines.extend([(DVec2::ZERO, DVec2::X * 9.0), (DVec2::ZERO, DVec2::Y * 9.0)]);
        let near = Near::new(&lines);
        for k in 0..200 {
            let (p, pad) = (point() * 1.2, count(k) * 0.03);
            let mut found = vec![false; lines.len()];
            near.around(p, p, pad, |e| found[e] = true);
            for (&(a, b), found) in lines.iter().zip(found) {
                assert!(found || from_edge(p, a, b) > pad, "{a} {b} near {p}");
            }
        }
    }

    #[test]
    fn turns_grow_with_the_angle_they_stand_for() {
        let mut random = crate::layout::planner::tree::optimise::Random(5);
        let mut point = || random.point() * 20.0;
        for _ in 0..200 {
            let (axis, a, b) = (point(), point(), point());
            let angle = |p| axis.angle_to(p).rem_euclid(std::f64::consts::TAU);
            assert_eq!(turn(axis, a) < turn(axis, b), angle(a) < angle(b));
        }
        let quarters = [DVec2::X, DVec2::Y, -DVec2::X, -DVec2::Y];
        assert_eq!(quarters.map(|p| turn(DVec2::X, p)), [0.0, 1.0, 2.0, 3.0]);
    }

    #[test]
    fn square_centre_can_pass_while_a_corner_changes_owner() {
        let delta = DVec2::new(2.0, 1.0);
        let offset = DVec2::X;
        let boundary = 0.5 * delta.length_squared();
        assert!(support(delta, offset, 0.0) < boundary);
        assert!(support(delta, offset, 0.25) > boundary);
    }

    #[test]
    fn an_edge_can_pass_through_an_unoccupied_part_of_a_foreign_cell() {
        let tree = [vec![1, 2], vec![], vec![]];
        let topology = Topology::new(&tree);
        let sites = [DVec2::ZERO, DVec2::X * 4.0, DVec2::ONE];
        assert!(topology.certified(&sites, None));
        assert!(!topology.certified(&sites, Some(Instant::now())));
        let normal = edge_normal(sites[2], sites[0], sites[1]).unwrap();
        assert!(support(normal, DVec2::ZERO, 0.3) < normal.length_squared());
        assert!(support(normal, -DVec2::Y * 0.8, 0.3) > normal.length_squared());
    }

    #[test]
    fn disjoint_endpoints_do_not_prevent_a_crossing() {
        let tree = [vec![1], vec![2], vec![3], vec![]];
        let topology = Topology::new(&tree);
        assert!(
            !topology.certified(&[DVec2::ZERO, DVec2::ONE, DVec2::X, DVec2::Y], None)
        );
    }

    #[test]
    fn a_step_that_would_cross_edges_holds_back_only_those() {
        let children = [vec![1, 2], vec![3], vec![], vec![]];
        let tree = Topology::new(&children);
        let from = [(0.0, 0.0), (2.0, 0.0), (0.0, 2.0), (2.0, 1.0)].map(DVec2::from);
        assert!(tree.certified(&from, None));
        let near = Nearby::new(&tree, &from, &[0.0; 4], 4.0);
        let mut to = from;
        to[3] = DVec2::new(-1.0, 1.0);
        assert!(!tree.certified(&to, None));
        assert!(tree.mended(&near, &from, &mut to));
        assert_eq!(to, from);

        let mut to = from.map(|p| p * 1.5);
        assert!(tree.mended(&near, &from, &mut to));
        assert_eq!(to, from.map(|p| p * 1.5));
    }

    #[test]
    fn branches_may_not_change_places_on_the_way_but_a_drawing_may_have_any_order() {
        let children = [vec![1, 2, 3], vec![], vec![], vec![]];
        let tree = Topology::new(&children);
        let from = [DVec2::ZERO, DVec2::X, DVec2::Y, -DVec2::X];
        let mut to = from;
        to.swap(1, 2);
        assert!(tree.certified(&to, None));
        let near = Nearby::new(&tree, &from, &[0.0; 4], 4.0);
        assert!(tree.mended(&near, &from, &mut to));
        assert_eq!(to, from);
    }
}
