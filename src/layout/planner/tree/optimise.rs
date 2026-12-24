use super::{
    cells::{self, Cell as Block},
    fan,
    geometry::{Topology, count},
    minimise::{Pose, minimise},
};
use glam::DVec2;
use std::{
    cell::{Cell, RefCell},
    f64::consts::TAU,
    time::Instant,
};

/// The farthest a site goes between two sets of a trail, as a share of the height.
const STRIDE: f64 = 0.04;

struct Turn {
    site: usize,
    from: usize,
    to: usize,
    first: DVec2,
    second: DVec2,
    span: f64,
}

impl Turn {
    fn penalty(&self, sites: &[DVec2], gradient: &mut [DVec2]) -> f64 {
        let first = sites[self.from] - sites[self.site];
        let second = sites[self.to] - sites[self.site];
        let angle =
            self.span + self.second.angle_to(second) - self.first.angle_to(first);
        let gap = (angle - 0.009).min(0.0);
        let torque = 32.0 * gap;
        let a = torque * first.perp() / (first.length_squared() + 1e-12);
        let b = torque * second.perp() / (second.length_squared() + 1e-12);
        gradient[self.from] -= a;
        gradient[self.to] += b;
        gradient[self.site] += a - b;
        torque * gap
    }
}

struct Cost<'a> {
    tree: &'a Topology<'a>,
    radii: &'a [f64],
    aspect: DVec2,
    turns: Vec<Turn>,
    cells: Option<&'a [Block]>,
}

impl<'a> Cost<'a> {
    fn new(
        tree: &'a Topology<'a>,
        radii: &'a [f64],
        aspect: DVec2,
        seed: &[DVec2],
    ) -> Self {
        let mut turns = Vec::new();
        for site in 0..seed.len() {
            let ring: Vec<_> = tree.neighbours(site).collect();
            if ring.len() < 3 {
                continue;
            }
            for (index, &from) in ring.iter().enumerate() {
                let to = ring[(index + 1) % ring.len()];
                let first = seed[from] - seed[site];
                let second = seed[to] - seed[site];
                let span = first.angle_to(second).rem_euclid(TAU);
                turns.push(Turn {
                    site,
                    from,
                    to,
                    first,
                    second,
                    span,
                });
            }
        }
        Self {
            tree,
            radii,
            aspect,
            turns,
            cells: None,
        }
    }

    fn cost(&self, pose: &Pose, gradient: &mut Pose, weight: f64) -> f64 {
        let sites = &pose.sites;
        let mut sum = 2.0 * weight * pose.height;
        gradient.height = weight;
        if let Some(cells) = self.cells {
            sum += self.cell_cost(cells, pose, gradient);
        } else {
            sum += self.disc_cost(pose, gradient);
        }
        let g = &mut gradient.sites;
        let pull = if self.cells.is_some() {
            0.0
        } else {
            weight * 0.06 / count(sites.len())
        };
        for (a, b) in self.tree.edges() {
            let delta = sites[b] - sites[a];
            let length = delta.length();
            sum += pull * length * length;
            g[a] -= pull * delta;
            g[b] += pull * delta;
            if let Some(cells) = self.cells {
                sum += segment_cost(sites, g, cells, a, b);
                continue;
            }
            // Circular seed envelopes give the first pass a cheap planar starting point.
            let middle = (sites[a] + sites[b]) * 0.5;
            let radius = 0.5 * length + 0.035;
            for (k, &point) in sites.iter().enumerate() {
                let v = point - middle;
                let distance = v.length_squared();
                if distance < radius * radius && k != a && k != b {
                    let d = distance.sqrt();
                    let error = d - radius;
                    let force = v * (error / (d + 1e-13));
                    let axial = delta * (error / (length + 1e-13));
                    g[k] += force;
                    g[a] += (axial - force) * 0.5;
                    g[b] -= (axial + force) * 0.5;
                    sum += error * error;
                }
            }
        }
        for turn in &self.turns {
            sum += turn.penalty(sites, g);
        }
        0.5 * sum
    }
    fn cell_cost(&self, cells: &[Block], pose: &Pose, gradient: &mut Pose) -> f64 {
        let sites = &pose.sites;
        let g = &mut gradient.sites;
        let bounds = self.aspect * pose.height * 0.5;
        let mut sum = 0.0;
        for (i, cell) in cells.iter().enumerate() {
            let low = (sites[i] + cell.low + bounds).min(DVec2::ZERO);
            let high = (sites[i] + cell.high - bounds).max(DVec2::ZERO);
            g[i] = low + high;
            gradient.height += 0.5 * (low - high).dot(self.aspect);
            sum += low.length_squared() + high.length_squared();
        }
        for (i, cell) in cells.iter().enumerate() {
            for (j, &other) in sites.iter().enumerate() {
                let delta = other - sites[i];
                if i == j || delta.length_squared() >= 4.0 * cell.radius * cell.radius {
                    continue;
                }
                let d = delta.length() + 1.0e-13;
                let unit = delta / d;
                let edge = cell.edge(unit);
                let projection = edge.dot(unit);
                let gap = (0.5 * d - projection).min(0.0);
                let force = gap * (0.5 * unit - (edge - unit * projection) / d);
                g[i] -= force;
                g[j] += force;
                sum += gap * gap;
            }
        }
        sum
    }
    fn disc_cost(&self, pose: &Pose, gradient: &mut Pose) -> f64 {
        let sites = &pose.sites;
        let g = &mut gradient.sites;
        let bounds = self.aspect * pose.height * 0.5;
        let mut sum = 0.0;
        for (i, &point) in sites.iter().enumerate() {
            let excess = (point.abs() + self.radii[i] - bounds).max(DVec2::ZERO);
            g[i] = excess * point.signum();
            gradient.height -= 0.5 * excess.dot(self.aspect);
            sum += excess.length_squared();
        }
        for (i, &point) in sites.iter().enumerate() {
            for (j, &other) in sites[..i].iter().enumerate() {
                let delta = point - other;
                let distance = delta.length_squared();
                let clearance = 2.0 * self.radii[i].max(self.radii[j]);
                if distance < clearance * clearance {
                    let d = distance.sqrt();
                    let error = d - clearance;
                    let force = delta * (error / (d + 1e-13));
                    g[i] += force;
                    g[j] -= force;
                    sum += error * error;
                }
            }
        }
        sum
    }
}

fn segment_cost(
    sites: &[DVec2],
    g: &mut [DVec2],
    cells: &[Block],
    a: usize,
    b: usize,
) -> f64 {
    let mut sum = 0.0;
    let delta = sites[b] - sites[a];
    let length = delta.length().max(1e-12);
    let unit = delta / length.max(1e-12);
    let normal = unit.perp();
    for (i, cell) in cells.iter().enumerate() {
        if i == a || i == b {
            continue;
        }
        let relative = sites[i] - sites[a];
        let along = relative.dot(unit);
        if along <= 0.0 || along >= length {
            continue;
        }
        let distance = relative.dot(normal);
        if distance.abs() >= cell.radius + 0.12 {
            continue;
        }
        let facing = normal * distance.signum();
        let point = relative + cell.edge(-facing);
        let gap = (point.dot(facing) - 0.12).min(0.0);
        let fraction = point.dot(unit) / length;
        let force = facing * gap;
        g[i] += force;
        g[a] -= (1.0 - fraction) * force;
        g[b] -= fraction * force;
        sum += gap * gap;
    }
    sum
}

pub(super) fn solve(
    tree: &Topology<'_>,
    radii: &[f64],
    aspect: DVec2,
    opening: (f64, f64),
    deadline: Option<Instant>,
) -> Option<Vec<DVec2>> {
    let seed = fan::seed(tree, radii, opening.0, opening.1);
    solve_from(tree, radii, aspect, seed, deadline, false, None)
}

/// Relaxes a certified arrangement of the sites towards the smallest box of `aspect`.
/// A `gentle` solve keeps the spacing it starts with instead of pressing it together
/// first. With a `trail` no step may cross two edges, and the way there is added to that.
pub(super) fn solve_from(
    tree: &Topology<'_>,
    radii: &[f64],
    aspect: DVec2,
    mut sites: Vec<DVec2>,
    deadline: Option<Instant>,
    gentle: bool,
    trail: Option<&mut Vec<Vec<DVec2>>>,
) -> Option<Vec<DVec2>> {
    let cost = Cost::new(tree, radii, aspect, &sites);
    let low = sites.iter().copied().reduce(DVec2::min)?;
    let high = sites.iter().copied().reduce(DVec2::max)?;
    let across = ((high - low) / aspect).max_element().max(1.0);
    let stages = [(0.5, 110), (8.0, 130), (200.0, 155), (5000.0, 180)];
    let (height, stages) = if gentle {
        (across, &stages[2..])
    } else {
        let area = radii.iter().map(|x| x * x).sum::<f64>();
        (3.9 * (area / aspect.element_product()).sqrt(), &stages[..])
    };
    let scale = height / across;
    for site in &mut sites {
        *site = (*site - (high + low) * 0.5) * scale;
    }
    let mut pose = Pose { sites, height };
    let trail = trail.map(|trail| {
        trail.push(pose.sites.clone());
        RefCell::new(trail)
    });
    for &(penalty, iterations) in stages {
        let lowest = Cell::new(f64::INFINITY);
        let mend = |from: &Pose, to: &mut Pose| {
            trail.is_none() || tree.mended(&from.sites, &mut to.sites)
        };
        minimise(&mut pose, iterations, deadline, mend, |p, g| {
            let value = cost.cost(p, g, 1.0 / penalty);
            if let Some(trail) = &trail
                && value < lowest.get()
            {
                lowest.set(value);
                let mut trail = trail.borrow_mut();
                let last = &trail[trail.len() - 1];
                let moved = last.iter().zip(&p.sites).map(|(a, b)| a.distance(*b));
                if moved.fold(0.0, f64::max) > STRIDE * height {
                    trail.push(p.sites.clone());
                }
            }
            value
        });
        if super::expired(deadline) {
            break;
        }
    }
    tree.certified(&pose.sites).then_some(pose.sites)
}

pub(super) fn refine(
    tree: &Topology<'_>,
    counts: &[usize],
    sites: &[DVec2],
    aspect: DVec2,
    deadline: Option<Instant>,
) -> Option<(Vec<DVec2>, Vec<Block>)> {
    let height = sites
        .iter()
        .zip(counts)
        .map(|(&p, &n)| {
            ((p.abs() + 0.55 * count(n).sqrt() + 0.5) / aspect).max_element()
        })
        .fold(0.0, f64::max)
        * 2.0;
    let cells = cells::assign(tree, sites, counts, aspect * height * 0.5);
    let mut cost = Cost::new(tree, &[], aspect, sites);
    cost.cells = Some(&cells);
    let mut pose = Pose {
        sites: sites.to_vec(),
        height,
    };
    for (penalty, iterations) in [(2.0, 160), (40.0, 180), (800.0, 230), (30000.0, 255)]
    {
        minimise(
            &mut pose,
            iterations,
            deadline,
            |_, _| true,
            |p, g| cost.cost(p, g, 1.0 / penalty),
        );
        if super::expired(deadline) {
            break;
        }
    }
    let mut best = None;
    let mut size = f64::INFINITY;
    for mix in [1.0, 0.75, 0.5, 0.25, 0.0] {
        let mut trial: Vec<_> = sites
            .iter()
            .zip(&pose.sites)
            .map(|(&a, &b)| a.lerp(b, mix))
            .collect();
        if !tree.certified(&trial) {
            continue;
        }
        let scale = cells::expansion(tree, &trial, &cells);
        for p in &mut trial {
            *p *= scale;
        }
        let (low, high) = cells::bounds(&trial, &cells);
        let needed = ((high - low) / aspect).max_element();
        if needed < size {
            best = Some(trial);
            size = needed;
        }
        if mix >= 1.0 && scale < 1.001 {
            break;
        }
    }
    Some((best?, cells))
}
