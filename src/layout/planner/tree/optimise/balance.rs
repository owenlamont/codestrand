use super::{Cell, Cost, DVec2, Instant, Pose, TAU, Topology, cells, count, minimise};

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

struct Preferences<'a> {
    tree: &'a Topology<'a>,
    area: Vec<f64>,
}

impl<'a> Preferences<'a> {
    fn new(tree: &'a Topology<'a>, counts: &[usize]) -> Self {
        let mut area: Vec<_> =
            counts.iter().map(|&files| count(files.max(1))).collect();
        for child in (1..area.len()).rev() {
            area[tree.parent[child]] += area[child];
        }
        Self { tree, area }
    }

    // A subtree's squared radius grows with its area. The same extra unit of
    // edge length costs more for a small leaf than for a large branch.
    fn cost(&self, sites: &[DVec2], gradient: &mut [DVec2], weight: f64) -> f64 {
        let mut sum = 0.0;
        for (i, children) in self.tree.children.iter().enumerate() {
            for (k, &j) in children.iter().enumerate() {
                let delta = sites[j] - sites[i];
                let pull = 1.0 / self.area[j];
                sum += pull * delta.length_squared();
                gradient[i] -= weight * pull * delta;
                gradient[j] += weight * pull * delta;
                if children.len() > 1 {
                    let next = children[(k + 1) % children.len()];
                    let (error, a, b) = spacing(
                        sites[i],
                        sites[j],
                        sites[next],
                        TAU / count(children.len()),
                    );
                    sum += 12.0 * error;
                    gradient[j] += 12.0 * weight * a;
                    gradient[next] += 12.0 * weight * b;
                    gradient[i] -= 12.0 * weight * (a + b);
                }
            }
        }
        weight * sum * 0.5
    }
}

// Freeze the primary objective. The caller checks the final rounded positions
// with the playback clearance calculation before accepting this proposal.
pub(in crate::layout::planner::tree) fn propose(
    tree: &Topology<'_>,
    counts: &[usize],
    sites: &[DVec2],
    cells: &[Cell],
    aspect: DVec2,
    deadline: Option<Instant>,
) -> Option<Vec<DVec2>> {
    if deadline.is_some_and(|end| Instant::now() >= end) {
        return None;
    }
    let preferences = Preferences::new(tree, counts);
    let (low, high) = cells::bounds(sites, cells);
    let centre = (low + high) * 0.5;
    let mut pose = Pose {
        sites: sites.iter().map(|p| *p - centre).collect(),
        height: ((high - low) / aspect).max_element(),
    };
    let mut cost = Cost::new(tree, &[], aspect, sites);
    cost.cells = Some(cells);
    let mut gradient = vec![DVec2::ZERO; sites.len()];
    let before = preferences.cost(sites, &mut gradient, 1.0);
    for weight in [0.02, 0.001, 0.00001] {
        minimise(&mut pose, 160, deadline, |pose, gradient| {
            let hard = cost.cost(pose, gradient, 0.0);
            gradient.height = 0.0;
            hard + preferences.cost(
                &pose.sites,
                &mut gradient.sites,
                weight / count(sites.len()),
            )
        });
    }
    let after = preferences.cost(&pose.sites, &mut gradient, 1.0);
    (after < before && tree.certified(&pose.sites)).then_some(pose.sites)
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
