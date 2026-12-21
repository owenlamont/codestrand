use super::super::{Candidate, Preview};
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

// Freeze the primary fit. Try moving the whole tree together, then split
// rejected groups so one tight contact need not pin an unrelated branch.
// Each site belongs to one leaf of this bounded binary subdivision.
pub(in crate::layout::planner::tree) fn settle(
    tree: &Topology<'_>,
    preview: &Preview<'_>,
    mut sites: Vec<DVec2>,
    cells: &[Cell],
    target: f32,
    mut best: Candidate,
    deadline: Option<Instant>,
) -> Candidate {
    if deadline.is_some_and(|end| Instant::now() >= end) {
        return best;
    }
    let counts = &preview.counts;
    let preferences = Preferences::new(tree, counts);
    let aspect = DVec2::new(f64::from(target), 1.0);
    let (low, high) = cells::bounds(&sites, cells);
    let centre = (low + high) * 0.5;
    let mut pose = Pose {
        sites: sites.iter().map(|p| *p - centre).collect(),
        height: ((high - low) / aspect).max_element(),
    };
    let mut cost = Cost::new(tree, &[], aspect, &sites);
    cost.cells = Some(cells);
    let mut gradient = vec![DVec2::ZERO; sites.len()];
    let mut score = preferences.cost(&sites, &mut gradient, 1.0);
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
    for point in &mut pose.sites {
        *point += centre;
    }
    let mut trial = sites.clone();
    let mut pending = vec![(0, sites.len())];
    while let Some((a, b)) = pending.pop() {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            break;
        }
        trial[a..b].copy_from_slice(&pose.sites[a..b]);
        gradient.fill(DVec2::ZERO);
        let next = preferences.cost(&trial, &mut gradient, 1.0);
        if next < score
            && let Some(candidate) =
                Candidate::measure(tree, &trial, cells, counts, target)
            && candidate.size <= best.size
            && preview.preserves_fit(&best.grids, &candidate.grids, deadline)
        {
            best = candidate;
            score = next;
            sites[a..b].copy_from_slice(&trial[a..b]);
        } else {
            trial[a..b].copy_from_slice(&sites[a..b]);
            if b - a > 1 {
                let mid = a.midpoint(b);
                pending.push((mid, b));
                pending.push((a, mid));
            }
        }
    }
    best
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
