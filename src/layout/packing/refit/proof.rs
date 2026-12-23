use super::{HALF, Pose};
use crate::layout::sweep::{Edge, quadratic};
use glam::DVec2;

// A move whose best separating axis changes is certified in halves, to this depth.
const SPLITS: u8 = 4;
type Path = [DVec2; 2];
// Placement rounds positions in `f32`, so a certified glyph stays this much inside
// its cell.
const INSET: f64 = 1.0 + 1e-4;

fn split([a, b]: Path) -> [Path; 2] {
    let mid = a.midpoint(b);
    [[a, mid], [mid, b]]
}

fn difference(a: Path, b: Path) -> Path {
    [a[0] - b[0], a[1] - b[1]]
}

// A middle Bernstein coefficient may be negative between positive endpoints, where
// completing the square is the exact test.
fn positive([a, b, c]: [f64; 3]) -> bool {
    a > 0.0 && c > 0.0 && (b >= 0.0 || b * b < a * c)
}

/// A glyph's half width at each end of a move, between which it changes evenly.
type Halves = [f64; 2];

fn halve([from, to]: Halves) -> [Halves; 2] {
    let mid = from.midpoint(to);
    [[from, mid], [mid, to]]
}

fn support([a, b]: Path, [h, k]: Halves) -> [f64; 3] {
    // The chord bounds absolute support, which is convex, even where a component
    // changes sign, and the half width scales it evenly.
    let [from, to] = [a, b].map(|n| n.abs().element_sum());
    [h * from, (h * to).midpoint(k * from), k * to]
}

fn owned(axis: Path, offset: Path, half: Halves, depth: u8) -> bool {
    let lengths = quadratic(axis, axis, DVec2::dot);
    let projections = quadratic(axis, offset, DVec2::dot);
    let corners = support(axis, half.map(|h| h * INSET));
    if positive(std::array::from_fn(|i| {
        lengths[i] - 2.0 * (projections[i] + corners[i])
    })) {
        return true;
    }
    depth > 0
        && split(axis)
            .into_iter()
            .zip(split(offset))
            .zip(halve(half))
            .all(|((n, p), half)| owned(n, p, half, depth - 1))
}

fn clear(a: Path, b: Path, p: Path, half: Halves, depth: u8) -> bool {
    let lower = |i: usize| a[i].max(b[i]).cmplt(p[i] - half[i]);
    let upper = |i: usize| a[i].min(b[i]).cmpgt(p[i] + half[i]);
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
            .zip(halve(half))
            .all(|(((a, b), p), half)| clear(a, b, p, half, depth - 1))
}

fn shortest_squared([a, b]: Path) -> f64 {
    let d = b - a;
    if d == DVec2::ZERO {
        return a.length_squared();
    }
    let t = (-a.dot(d) / d.length_squared()).clamp(0.0, 1.0);
    (a + t * d).length_squared()
}

fn detours(p: glam::Vec2) -> impl Iterator<Item = glam::Vec2> {
    let inward = [0.96, 0.9, 0.8, 0.66, 0.5, 0.25, 0.0].map(|scale| p * scale);
    let radial = [0.04, 0.1, 0.2, 0.4, 0.7, 1.2, 2.0, 3.0, 4.0, 5.0, 7.0, 10.0]
        .into_iter()
        .flat_map(move |radius| {
            (0..16_u8).map(move |j| {
                let angle = f32::from(j) * std::f32::consts::PI / 8.0;
                p + glam::Vec2::from_angle(angle) * radius
            })
        });
    inward.into_iter().chain(radial)
}

impl Pose {
    pub(super) fn waypoint(
        &self,
        end: &Self,
        fraction: f32,
        deadline: Option<super::Instant>,
    ) -> Option<Self> {
        let mut cells = self.cells.clone();
        for (mid, goal) in cells.iter_mut().zip(&end.cells) {
            mid.point = mid.point.lerp(goal.point, fraction);
            for (offset, &to) in mid.offsets.iter_mut().zip(&goal.offsets) {
                *offset = offset.lerp(to, fraction);
            }
        }
        let scale = self.scale + (end.scale - self.scale) * fraction;
        let mut mid = Self::new(cells, scale);
        let first = self.paths(&mid);
        let second = mid.paths(end);
        for (i, cell) in self.cells.iter().enumerate() {
            if super::search::expired(deadline) {
                return None;
            }
            if cell.offsets.is_empty()
                || (self.cell_clear(&mid, &first, i) && mid.cell_clear(end, &second, i))
            {
                continue;
            }
            for (k, &from) in cell.offsets.iter().enumerate() {
                let to = end.cells[i].offsets[k];
                let allowed = |p| {
                    self.slot_clear(&first, i, [from, p], scale)
                        && mid.slot_clear(&second, i, [p, to], end.scale)
                };
                let p = mid.cells[i].offsets[k];
                if allowed(p) {
                    continue;
                }
                mid.cells[i].offsets[k] = detours(p)
                    .take_while(|_| !super::search::expired(deadline))
                    .find(|&q| allowed(q))?;
            }
        }
        let mid = Self::new(mid.cells, scale);
        (self.reaches(&mid, deadline) && mid.reaches(end, deadline)).then_some(mid)
    }

    /// Whether a file joining cell `owner` at `offset` stays owned and clear of edges
    /// from `progress` along the move to `to`.
    pub(super) fn admits(
        &self,
        to: &Self,
        progress: f32,
        owner: usize,
        offset: glam::Vec2,
    ) -> bool {
        let eased = progress * progress * (3.0 - 2.0 * progress);
        let sites: Vec<Path> = self
            .cells
            .iter()
            .zip(&to.cells)
            .map(|(a, b)| [a.point.lerp(b.point, eased).as_dvec2(), b.point.as_dvec2()])
            .collect();
        self.slot_clear(&sites, owner, [offset; 2], to.scale)
    }

    fn paths(&self, other: &Self) -> Vec<Path> {
        self.cells
            .iter()
            .zip(&other.cells)
            .map(|(a, b)| [a.point.as_dvec2(), b.point.as_dvec2()])
            .collect()
    }

    /// `points` are offsets at this pose's scale and at the scale `after` the move.
    fn slot_clear(
        &self,
        sites: &[Path],
        owner: usize,
        points: [glam::Vec2; 2],
        after: f32,
    ) -> bool {
        let offsets =
            [points[0] * self.scale, points[1] * after].map(glam::Vec2::as_dvec2);
        let file = std::array::from_fn(|k| sites[owner][k] + offsets[k]);
        let half = [self.scale, after].map(|scale| f64::from(HALF * scale));
        self.cells.iter().enumerate().all(|(j, cell)| {
            j == owner
                || (owned(difference(sites[j], sites[owner]), offsets, half, SPLITS)
                    && cell.parent.is_none_or(|k| {
                        k == owner || clear(sites[j], sites[k], file, half, SPLITS)
                    }))
        })
    }

    pub(super) fn reaches(
        &self,
        other: &Self,
        deadline: Option<super::Instant>,
    ) -> bool {
        let sites = self.paths(other);
        let diameter =
            f64::from(2.0 * super::NODE_RADIUS * self.scale.max(other.scale));
        let mut edges = Vec::new();
        for (i, cell) in self.cells.iter().enumerate() {
            if super::search::expired(deadline) {
                return false;
            }
            // Ownership proofs cover files only, so sites need their own separation.
            if sites[..i].iter().any(|&rival| {
                shortest_squared(difference(sites[i], rival)) < diameter * diameter
            }) {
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

    /// Whether cell `new` stands clear among the cells `seated`: apart from every
    /// site, its edge crossing none, and each side's files owned and off the other's
    /// edge.
    pub(super) fn seats(&self, new: usize, seated: &[bool]) -> bool {
        let paths = self.paths(self);
        let sites = &paths;
        let half = [f64::from(HALF * self.scale); 2];
        let diameter = f64::from(2.0 * super::NODE_RADIUS * self.scale);
        let Some(parent) = self.cells[new].parent else {
            return false;
        };
        let edge = |ids: [usize; 2]| Edge {
            ids,
            from: ids.map(|j| sites[j][0]),
            to: ids.map(|j| sites[j][1]),
        };
        let stem = edge([parent, new]);
        let files = |i: usize| {
            self.cells[i].offsets.iter().map(move |&p| {
                let p = (p * self.scale).as_dvec2();
                ([p; 2], [sites[i][0] + p; 2])
            })
        };
        stem.nondegenerate()
            && self.cells.iter().enumerate().all(|(j, rival)| {
                if j == new || !seated[j] {
                    return true;
                }
                let axis = difference(sites[j], sites[new]);
                let back = difference(sites[new], sites[j]);
                shortest_squared(axis) >= diameter * diameter
                    && rival
                        .parent
                        .is_none_or(|k| stem.separated(edge([k, j]), SPLITS))
                    && files(new).all(|(offset, file)| {
                        owned(axis, offset, half, SPLITS)
                            && rival.parent.is_none_or(|k| {
                                k == new
                                    || clear(sites[j], sites[k], file, half, SPLITS)
                            })
                    })
                    && files(j).all(|(offset, file)| {
                        owned(back, offset, half, SPLITS)
                            && (parent == j
                                || clear(sites[new], sites[parent], file, half, SPLITS))
                    })
            })
    }

    /// Whether the seated branches around cell `around` turn in the same cyclic order
    /// as in `base`.
    pub(super) fn ordered(&self, base: &Self, around: usize, seated: &[bool]) -> bool {
        let mut fan: Vec<usize> = self.cells[around].parent.into_iter().collect();
        fan.extend(
            (0..self.cells.len())
                .filter(|&i| seated[i] && self.cells[i].parent == Some(around)),
        );
        let turn = |pose: &Self| {
            let mut fan = fan.clone();
            let angle = |i: usize| {
                let ray = pose.cells[i].point - pose.cells[around].point;
                ray.y.atan2(ray.x)
            };
            fan.sort_by(|&a, &b| angle(a).total_cmp(&angle(b)));
            let first = fan.iter().copied().min();
            let least = fan.iter().position(|&i| Some(i) == first);
            fan.rotate_left(least.unwrap_or(0));
            fan
        };
        turn(self) == turn(base)
    }

    fn cell_clear(&self, other: &Self, sites: &[Path], i: usize) -> bool {
        let half = [self.scale, other.scale].map(|scale| f64::from(HALF * scale));
        let cell = &self.cells[i];
        let points = || {
            cell.offsets
                .iter()
                .zip(&other.cells[i].offsets)
                .map(|(&p, &q)| {
                    [(p * self.scale).as_dvec2(), (q * other.scale).as_dvec2()]
                })
        };
        let reach = points()
            .flatten()
            .map(DVec2::length_squared)
            .fold(0.0, f64::max)
            .sqrt()
            + half[0].max(half[1]) * std::f64::consts::SQRT_2;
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
            if clear(sites[j], sites[parent], sites[i], [reach; 2], 0) {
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
    fn one_waypoint_dodges_a_moving_bisector() {
        use super::super::{Cell, Slots};
        use glam::Vec2;

        let pose = |x| {
            Pose::new(
                Box::new([
                    Cell {
                        id: 0,
                        parent: None,
                        point: Vec2::ZERO,
                        slots: Slots::default(),
                        offsets: Box::new([Vec2::new(0.0, 0.18)]),
                    },
                    Cell {
                        id: 1,
                        parent: Some(0),
                        point: Vec2::new(x, 1.0),
                        slots: Slots::default(),
                        offsets: Box::default(),
                    },
                ]),
                1.0,
            )
        };
        let start = pose(-1.0);
        let end = pose(1.0);
        assert!(!start.reaches(&end, None));
        let mid = start.waypoint(&end, 0.5, None).unwrap();
        assert!(mid.cells[0].offsets[0].y < 0.18);
        for endpoint in [&start, &end] {
            assert!(endpoint.reaches(&mid, None));
            assert!(mid.reaches(endpoint, None));
        }
    }

    #[test]
    fn a_rival_can_take_a_corner_between_legal_endpoints() {
        let axis = [DVec2::new(-1.0, 1.0), DVec2::new(1.0, 1.0)];
        let offset = [DVec2::new(0.0, 0.18); 2];
        for p in axis {
            assert!(owned([p; 2], offset, [0.3; 2], SPLITS));
        }
        assert!(owned([DVec2::Y; 2], offset, [0.3; 2], SPLITS));
        assert!(!owned(axis, offset, [0.3; 2], SPLITS));
    }

    #[test]
    fn a_corner_within_rounding_of_the_bisector_is_not_owned() {
        let rival = [DVec2::Y; 2];
        assert!(owned(rival, [DVec2::new(0.0, 0.19); 2], [0.3; 2], SPLITS));
        assert!(!owned(
            rival,
            [DVec2::new(0.0, 0.2 - 1e-9); 2],
            [0.3; 2],
            SPLITS
        ));
    }

    #[test]
    fn a_foreign_edge_must_clear_the_square_throughout_a_slot_move() {
        let a = [DVec2::NEG_X; 2];
        let b = [DVec2::X; 2];
        let slot = [DVec2::NEG_Y, DVec2::Y];
        assert!(!clear(a, b, slot, [0.3; 2], SPLITS));
        assert!(clear(
            a,
            b,
            slot.map(|p| p + 2.0 * DVec2::X),
            [0.3; 2],
            SPLITS
        ));
    }
}
