use super::{Cell, HALF, Instant, NODE_RADIUS, Pose, Vec2, search::expired};
use glam::DVec2;
use std::f64::consts::TAU;

fn count(n: usize) -> f64 {
    f64::from(u32::try_from(n).expect("bounded refit"))
}

// Keep the cyclic gaps between siblings, including the gap across the parent,
// close to a full turn divided equally among the children. The normalised
// deviations let a crowded fan and a sparse one use the same objective.
fn spacing(origin: DVec2, a: DVec2, b: DVec2, step: f64) -> (f64, DVec2, DVec2) {
    let u = a - origin;
    let v = b - origin;
    let deviation = u.angle_to(v).rem_euclid(TAU) / step - 1.0;
    let torque = deviation / step;
    let force = |ray: DVec2| torque * ray.perp() / ray.length_squared().max(1e-12);
    (deviation * deviation, -force(u), force(v))
}

struct Preferences {
    children: Vec<Vec<usize>>,
    area: Vec<f64>,
}

impl Preferences {
    fn new(cells: &[Cell]) -> Self {
        let mut children = vec![Vec::new(); cells.len()];
        let mut area: Vec<_> = cells
            .iter()
            .map(|c| count(c.offsets.len().max(1)))
            .collect();
        for (i, cell) in cells.iter().enumerate() {
            if let Some(parent) = cell.parent {
                children[parent].push(i);
            }
        }
        for (i, cell) in cells.iter().enumerate().rev() {
            if let Some(parent) = cell.parent {
                area[parent] += area[i];
            }
        }
        Self { children, area }
    }

    // A subtree's squared radius grows with its area. The same extra unit of
    // edge length costs more for a small leaf than for a large branch.
    fn cost(&self, sites: &[DVec2], gradient: &mut [DVec2]) -> f64 {
        let mut sum = 0.0;
        for (i, children) in self.children.iter().enumerate() {
            for (k, &j) in children.iter().enumerate() {
                let delta = sites[j] - sites[i];
                let pull = 1.0 / self.area[j];
                sum += pull * delta.length_squared();
                gradient[i] -= pull * delta;
                gradient[j] += pull * delta;
                if children.len() > 1 {
                    let next = children[(k + 1) % children.len()];
                    let (error, a, b) = spacing(
                        sites[i],
                        sites[j],
                        sites[next],
                        TAU / count(children.len()),
                    );
                    sum += 12.0 * error;
                    gradient[j] += 12.0 * a;
                    gradient[next] += 12.0 * b;
                    gradient[i] -= 12.0 * (a + b);
                }
            }
        }
        sum * 0.5
    }
}

// Do not move a point that sets the size of the pose or its padded box.
// Other points may move only inside those exact same bounds.
fn pinned(cell: &Cell, pose: &Pose, pad: Vec2, bounds: (Vec2, Vec2)) -> bool {
    let (low, high) = bounds;
    let radius = NODE_RADIUS * pose.scale;
    if (cell.point - radius).cmple(pose.low).any()
        || (cell.point + radius).cmpge(pose.high).any()
    {
        return true;
    }
    cell.offsets.iter().any(|offset| {
        let p = cell.point + *offset * pose.scale;
        let half = HALF * pose.scale;
        (p - half).cmple(pose.low).any()
            || (p + half).cmpge(pose.high).any()
            || (p - pad * pose.scale).cmple(low).any()
            || (p + pad * pose.scale).cmpge(high).any()
    })
}

impl Pose {
    // Take a downhill step only after all primary moves have been chosen.
    // Slots move with their site. The caller checks travel and both swept legs.
    pub(super) fn balanced(
        &self,
        pad: Vec2,
        deadline: Option<Instant>,
        mut allowed: impl FnMut(&Self) -> bool,
    ) -> Option<Self> {
        let prefs = Preferences::new(&self.cells);
        let bounds = self.outline(pad);
        let unit = f64::from(self.scale);
        let sites: Vec<_> = self
            .cells
            .iter()
            .map(|c| c.point.as_dvec2() / unit)
            .collect();
        let mut gradient = vec![DVec2::ZERO; sites.len()];
        let score = prefs.cost(&sites, &mut gradient);
        for (g, cell) in gradient.iter_mut().zip(&self.cells) {
            if pinned(cell, self, pad, bounds) {
                *g = DVec2::ZERO;
            } else {
                *g = g.clamp_length_max(1.0);
            }
        }
        let mut trial = sites.clone();
        let mut scratch = vec![DVec2::ZERO; sites.len()];
        let mut step = self.scale;
        for _ in 0..12 {
            if expired(deadline) {
                break;
            }
            let mut cells = self.cells.clone();
            for ((cell, p), g) in cells.iter_mut().zip(&mut trial).zip(&gradient) {
                cell.point -= g.as_vec2() * step;
                *p = cell.point.as_dvec2() / unit;
            }
            if trial == sites {
                break;
            }
            step *= 0.5;
            scratch.fill(DVec2::ZERO);
            if prefs.cost(&trial, &mut scratch) >= score {
                continue;
            }
            let next = Self::new(cells, self.scale);
            if self.low == next.low
                && self.high == next.high
                && next.outline(pad) == bounds
                && allowed(&next)
                && !expired(deadline)
            {
                return Some(next);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opening_a_bunched_pair_improves_spacing() {
        let a = DVec2::X;
        let error = |b| spacing(DVec2::ZERO, a, b, TAU / 4.0).0;
        assert!(error(DVec2::Y) < error(DVec2::ONE));
    }
}
