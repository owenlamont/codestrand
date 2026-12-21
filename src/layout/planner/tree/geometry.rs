use glam::DVec2;

pub(super) fn count(n: usize) -> f64 {
    f64::from(u32::try_from(n).expect("directory and file counts fit u32"))
}

pub(super) struct Topology<'a> {
    pub(super) children: &'a [Vec<usize>],
    pub(super) parent: Vec<usize>,
}

impl<'a> Topology<'a> {
    pub(super) fn new(children: &'a [Vec<usize>]) -> Self {
        let mut parent = vec![0; children.len()];
        for (i, group) in children.iter().enumerate() {
            for &child in group {
                parent[child] = i;
            }
        }
        Self { children, parent }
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
        (i != 0)
            .then_some(self.parent[i])
            .into_iter()
            .chain(self.children[i].iter().copied())
    }

    fn ordered(&self, sites: &[DVec2]) -> bool {
        (0..sites.len()).all(|i| {
            let mut ring = self.neighbours(i);
            let Some(first) = ring.next() else {
                return true;
            };
            let axis = sites[first] - sites[i];
            let mut previous = 0.0;
            ring.all(|neighbour| {
                let turn = axis
                    .angle_to(sites[neighbour] - sites[i])
                    .rem_euclid(std::f64::consts::TAU);
                let follows = turn > previous;
                previous = turn;
                follows
            })
        })
    }

    pub(super) fn certified(&self, sites: &[DVec2]) -> bool {
        self.ordered(sites)
            && self.edges().all(|(a, b)| {
                let (from, to) = (sites[a], sites[b]);
                from.distance_squared(to) > 0.0
                    && self
                        .edges()
                        .take(b - 1)
                        .all(|(i, j)| disjoint((a, b), (i, j), sites))
            })
    }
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

// Endpoint cells already protect slots whose site projects beyond a segment.
// For an interior projection, its perpendicular defines an extra half-plane.
pub(in crate::layout) fn edge_normal(
    site: DVec2,
    from: DVec2,
    to: DVec2,
) -> Option<DVec2> {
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
        assert!(topology.certified(&sites));
        let normal = edge_normal(sites[2], sites[0], sites[1]).unwrap();
        assert!(support(normal, DVec2::ZERO, 0.3) < normal.length_squared());
        assert!(support(normal, -DVec2::Y * 0.8, 0.3) > normal.length_squared());
    }

    #[test]
    fn disjoint_endpoints_do_not_prevent_a_crossing() {
        let tree = [vec![1], vec![2], vec![3], vec![]];
        let topology = Topology::new(&tree);
        assert!(!topology.certified(&[DVec2::ZERO, DVec2::ONE, DVec2::X, DVec2::Y]));
    }

    #[test]
    fn exchanging_two_branches_changes_the_order_even_without_a_crossing() {
        let tree = [vec![1, 2, 3], vec![], vec![], vec![]];
        let topology = Topology::new(&tree);
        let mut sites = [DVec2::ZERO, DVec2::X, DVec2::Y, -DVec2::X];
        assert!(topology.certified(&sites));
        sites.swap(1, 2);
        assert!(!topology.certified(&sites));
    }
}
