use super::geometry::{Nearby, OWN_SHARE, count, edge_normal, hull, support};
use glam::DVec2;
use std::time::Instant;

const PITCH_IN_GLYPHS: f64 = 1.15;
pub(super) const HALF: f64 = 0.5 / PITCH_IN_GLYPHS;
const GUARD: f64 = 0.018;
/// Half the width of a directory's own node, in slots.
const NODE: f64 = 0.22;

pub(super) fn lattice(slot: usize) -> DVec2 {
    let inner = slot.isqrt() & !1;
    let side = inner + 1;
    let index = slot - inner * inner;
    let radius = count(side) * 0.5;
    let along = count(index % side) - radius;
    match index / side {
        0 => DVec2::new(along, -radius),
        1 => DVec2::new(radius, along),
        2 => DVec2::new(-along, radius),
        _ => DVec2::new(-radius, -along),
    }
}

/// Where a directory's files stand round its site.
pub(super) struct Cell {
    pub(super) slots: Vec<DVec2>,
    pub(super) low: DVec2,
    pub(super) high: DVec2,
    pub(super) radius: f64,
    hull: Vec<DVec2>,
}

impl Cell {
    fn new(slots: Vec<DVec2>) -> Self {
        let mut low = DVec2::splat(-NODE);
        let mut high = -low;
        let mut radius = high.length();
        for &slot in &slots {
            let extent = HALF + GUARD;
            low = low.min(slot - extent);
            high = high.max(slot + extent);
            radius = radius.max((slot.abs() + extent).length());
        }
        Self {
            hull: hull(slots.clone()),
            slots,
            low,
            high,
            radius,
        }
    }

    /// The files packed round the site, all inside the disc that stands in for them.
    pub(super) fn packed(files: usize) -> Self {
        let mut slots: Vec<_> = (0..2 * files + 9).map(lattice).collect();
        slots.sort_by(|a, b| a.length_squared().total_cmp(&b.length_squared()));
        slots.truncate(files);
        Self::new(slots)
    }

    /// The point that reaches farthest along `unit`.
    pub(super) fn edge(&self, unit: DVec2) -> DVec2 {
        let mut best = unit.signum() * NODE;
        let mut projection = best.dot(unit);
        let corner = unit.signum() * (HALF + GUARD);
        for &slot in &self.hull {
            let point = slot + corner;
            let distance = point.dot(unit);
            if distance > projection {
                best = point;
                projection = distance;
            }
        }
        best
    }
}

/// What presses on each directory's files, by the pairs in `near`: a file corner `c`
/// stands clear where `c.dot(normal) < 1` for them all.
pub(super) fn normals(near: &Nearby, sites: &[DVec2]) -> Vec<Vec<DVec2>> {
    let mut normals = vec![Vec::new(); sites.len()];
    for &(i, j) in &near.pairs {
        let delta = sites[j] - sites[i];
        let normal = delta / (OWN_SHARE * delta.length_squared());
        normals[i].push(normal);
        normals[j].push(-normal);
    }
    for &(k, a, b) in &near.edges {
        if let Some(normal) = edge_normal(sites[k], sites[a], sites[b]) {
            normals[k].push(normal / normal.length_squared());
        }
    }
    normals
}

/// The least-pressed places for each directory's files within its `reach`, if found by
/// the deadline.
pub(super) fn seat(
    normals: &[Vec<DVec2>],
    sites: &[DVec2],
    counts: &[usize],
    reach: &[f64],
    extent: DVec2,
    deadline: Option<Instant>,
) -> Option<Vec<Cell>> {
    let seat = |i: usize| {
        let n = counts[i];
        if n == 0 {
            return Some(Cell::new(Vec::new()));
        }
        let far = 1.5 * reach[i];
        let near = normals[i].iter().filter(|x| x.length() * far > 0.96);
        let near: Vec<_> = near.collect();
        let mut choices = Vec::new();
        for index in 0..4 * n + 16 {
            if index % 1024 == 0 && super::expired(deadline) {
                return None;
            }
            let slot = lattice(index);
            if (slot.abs() + HALF + GUARD).length() > reach[i] {
                continue;
            }
            let bound = ((sites[i] + slot).abs() + HALF + GUARD) / extent;
            let pressure = near
                .iter()
                .map(|&&normal| support(normal, slot, HALF + GUARD))
                .fold(bound.max_element(), f64::max);
            let score = pressure.max(0.96) + 0.1 * slot.length_squared() / count(n);
            choices.push((score, slot));
        }
        choices.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        choices.truncate(n);
        Some(Cell::new(
            choices.into_iter().map(|(_, slot)| slot).collect(),
        ))
    };
    (0..sites.len()).map(seat).collect()
}

/// The factor that parts `cells`, at least one.
pub(super) fn clearing(normals: &[Vec<DVec2>], cells: &[Cell]) -> f64 {
    let mut scale = 1.0_f64;
    for (cell, normals) in cells.iter().zip(normals) {
        for &normal in normals {
            if normal.length() * cell.radius > scale {
                scale = scale.max(cell.edge(normal).dot(normal));
            }
        }
    }
    scale
}

pub(super) fn bounds(sites: &[DVec2], cells: &[Cell]) -> (DVec2, DVec2) {
    sites.iter().zip(cells).fold(
        (DVec2::INFINITY, DVec2::NEG_INFINITY),
        |(low, high), (&site, cell)| {
            (low.min(site + cell.low), high.max(site + cell.high))
        },
    )
}
