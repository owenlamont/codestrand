use super::{HALF, Pose};
use crate::layout::sweep::{Edge, quadratic};
use glam::DVec2;

// Retain a separating axis for the entire move. If the best axis changes,
// certify both halves separately. Exhausting the split budget rejects the move.
const SPLITS: u8 = 4;
type Path = [DVec2; 2];

fn split([a, b]: Path) -> [Path; 2] {
    let mid = a.midpoint(b);
    [[a, mid], [mid, b]]
}

fn difference(a: Path, b: Path) -> Path {
    [a[0] - b[0], a[1] - b[1]]
}

// A Bernstein polynomial with positive endpoints can have a negative middle
// coefficient. Completing the square gives the exact remaining test.
fn positive([a, b, c]: [f64; 3]) -> bool {
    a > 0.0 && c > 0.0 && (b >= 0.0 || b * b < a * c)
}

fn support([a, b]: Path, half: f64) -> [f64; 3] {
    // Absolute support is convex. Its chord bounds it even when a component
    // changes sign between samples. Taking the norm after averaging would not.
    let [from, to] = [a, b].map(|n| half * n.abs().element_sum());
    [from, from.midpoint(to), to]
}

fn owned(axis: Path, offset: Path, half: f64, depth: u8) -> bool {
    let lengths = quadratic(axis, axis, DVec2::dot);
    let projections = quadratic(axis, offset, DVec2::dot);
    let corners = support(axis, half);
    if positive(std::array::from_fn(|i| {
        lengths[i] - 2.0 * (projections[i] + corners[i])
    })) {
        return true;
    }
    depth > 0
        && split(axis)
            .into_iter()
            .zip(split(offset))
            .all(|(n, p)| owned(n, p, half, depth - 1))
}

fn clear(a: Path, b: Path, p: Path, half: f64, depth: u8) -> bool {
    let lower = |i: usize| a[i].max(b[i]).cmplt(p[i] - half);
    let upper = |i: usize| a[i].min(b[i]).cmpgt(p[i] + half);
    if ((lower(0) & lower(1)) | (upper(0) & upper(1))).any() {
        return true;
    }
    let edge = difference(b, a);
    let sides = quadratic(edge, difference(p, a), DVec2::perp_dot);
    let margins = support(edge, half);
    if [1.0, -1.0]
        .into_iter()
        .any(|sign| positive(std::array::from_fn(|i| sign * sides[i] - margins[i])))
    {
        return true;
    }
    depth > 0
        && split(a)
            .into_iter()
            .zip(split(b))
            .zip(split(p))
            .all(|((a, b), p)| clear(a, b, p, half, depth - 1))
}

fn shortest_squared([a, b]: Path) -> f64 {
    let d = b - a;
    if d == DVec2::ZERO {
        return a.length_squared();
    }
    let t = (-a.dot(d) / d.length_squared()).clamp(0.0, 1.0);
    (a + t * d).length_squared()
}

impl Pose {
    pub(super) fn reaches(
        &self,
        other: &Self,
        deadline: Option<super::Instant>,
    ) -> bool {
        let sites: Vec<_> = self
            .cells
            .iter()
            .zip(&other.cells)
            .map(|(a, b)| [a.point.as_dvec2(), b.point.as_dvec2()])
            .collect();
        let mut edges = Vec::new();
        for (i, cell) in self.cells.iter().enumerate() {
            if super::search::expired(deadline) {
                return false;
            }
            let Some(parent) = cell.parent else { continue };
            let ids = [parent, i];
            let edge = Edge {
                ids,
                from: ids.map(|j| sites[j][0]),
                to: ids.map(|j| sites[j][1]),
            };
            // This includes pairs with a common endpoint, so two incident rays
            // cannot coincide and exchange their cyclic order.
            if !edge.nondegenerate()
                || edges.iter().any(|&e| !edge.separated(e, SPLITS))
            {
                return false;
            }
            edges.push(edge);
        }

        self.cells.iter().enumerate().all(|(i, cell)| {
            cell.offsets.is_empty()
                || !super::search::expired(deadline)
                    && self.cell_clear(other, &sites, i)
        })
    }

    fn cell_clear(&self, other: &Self, sites: &[Path], i: usize) -> bool {
        let half = f64::from(HALF * self.scale);
        let cell = &self.cells[i];
        let points = || {
            cell.offsets
                .iter()
                .zip(&other.cells[i].offsets)
                .map(|(&p, &q)| {
                    [(p * self.scale).as_dvec2(), (q * self.scale).as_dvec2()]
                })
        };
        let reach = points()
            .flatten()
            .map(DVec2::length_squared)
            .fold(0.0, f64::max)
            .sqrt()
            + half * std::f64::consts::SQRT_2;
        for (j, rival) in self.cells.iter().enumerate() {
            if i == j {
                continue;
            }
            let axis = difference(sites[j], sites[i]);
            if shortest_squared(axis) <= (2.0 * reach).powi(2)
                && !points().all(|p| owned(axis, p, half, SPLITS))
            {
                return false;
            }
            let Some(parent) = rival.parent.filter(|&k| k != i) else {
                continue;
            };
            if clear(sites[j], sites[parent], sites[i], reach, 0) {
                continue;
            }
            for p in points() {
                let file = [sites[i][0] + p[0], sites[i][1] + p[1]];
                if !clear(sites[j], sites[parent], file, half, SPLITS) {
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rival_can_take_a_corner_between_legal_endpoints() {
        let axis = [DVec2::new(-1.0, 1.0), DVec2::new(1.0, 1.0)];
        let offset = [DVec2::new(0.0, 0.18); 2];
        for p in axis {
            assert!(owned([p; 2], offset, 0.3, SPLITS));
        }
        // The centre sample passes too. A top corner is beyond the
        // bisector when the rival is at (0.3, 1).
        assert!(owned([DVec2::Y; 2], offset, 0.3, SPLITS));
        assert!(!owned(axis, offset, 0.3, SPLITS));
    }

    #[test]
    fn a_foreign_edge_must_clear_the_square_throughout_a_slot_move() {
        let a = [DVec2::NEG_X; 2];
        let b = [DVec2::X; 2];
        let slot = [DVec2::NEG_Y, DVec2::Y];
        assert!(!clear(a, b, slot, 0.3, SPLITS));
        assert!(clear(a, b, slot.map(|p| p + 2.0 * DVec2::X), 0.3, SPLITS));
    }
}
