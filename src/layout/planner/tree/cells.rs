use super::geometry::{Topology, count, edge_normal, support};
use glam::DVec2;

pub(super) const HALF: f64 = 0.5 / 1.15;
const GUARD: f64 = 0.018;

// Each square ring starts and ends on the same side. The empty centre is the node.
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

pub(super) struct Cell {
    pub(super) slots: Vec<DVec2>,
    pub(super) low: DVec2,
    pub(super) high: DVec2,
    pub(super) radius: f64,
    files: usize,
}

impl Cell {
    fn from_slots(slots: Vec<DVec2>, files: usize) -> Self {
        let mut low = DVec2::splat(-0.22);
        let mut high = -low;
        let mut radius = high.length();

        for &slot in &slots[..files] {
            let extent = HALF + GUARD;
            low = low.min(slot - extent);
            high = high.max(slot + extent);
            radius = radius.max((slot.abs() + extent).length());
        }
        Self {
            slots,
            low,
            high,
            radius,
            files,
        }
    }

    pub(super) fn edge(&self, unit: DVec2) -> DVec2 {
        let mut best = unit.signum() * 0.22;
        let mut projection = best.dot(unit);
        let corner = unit.signum() * (HALF + GUARD);
        for &slot in &self.slots[..self.files] {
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

fn constraints<'a>(
    tree: &'a Topology<'_>,
    sites: &'a [DVec2],
    i: usize,
) -> impl Iterator<Item = DVec2> + 'a {
    let site = sites[i];
    let owners = sites.iter().enumerate().filter(move |&(j, _)| j != i).map(
        move |(_, &other)| {
            let delta = other - site;
            delta * (2.0 / delta.length_squared())
        },
    );
    let edges = tree.edges().filter_map(move |(a, b)| {
        if a == i || b == i {
            return None;
        }
        let normal = edge_normal(site, sites[a], sites[b])?;
        Some(normal / normal.length_squared())
    });
    owners.chain(edges)
}

pub(super) fn assign(
    tree: &Topology<'_>,
    sites: &[DVec2],
    counts: &[usize],
    extent: DVec2,
) -> Vec<Cell> {
    sites
        .iter()
        .enumerate()
        .map(|(i, &site)| {
            let n = counts[i];
            if n == 0 {
                return Cell::from_slots(Vec::new(), 0);
            }
            let normals: Vec<_> = constraints(tree, sites, i).collect();
            let mut choices: Vec<_> = (0..(4 * n + 16))
                .map(|index| {
                    let slot = lattice(index);
                    let bound = ((site + slot).abs() + HALF + GUARD) / extent;
                    let pressure = normals
                        .iter()
                        .map(|&normal| support(normal, slot, HALF + GUARD))
                        .fold(bound.max_element(), f64::max);
                    let score =
                        pressure.max(0.96) + 0.1 * slot.length_squared() / count(n);
                    (score, slot)
                })
                .collect();
            choices.sort_by(|a, b| a.0.total_cmp(&b.0));
            Cell::from_slots(choices.into_iter().map(|(_, point)| point).collect(), n)
        })
        .collect()
}

pub(super) fn bounds(sites: &[DVec2], cells: &[Cell]) -> (DVec2, DVec2) {
    sites.iter().zip(cells).fold(
        (DVec2::splat(f64::INFINITY), DVec2::splat(f64::NEG_INFINITY)),
        |(low, high), (&site, cell)| {
            (low.min(site + cell.low), high.max(site + cell.high))
        },
    )
}

pub(super) fn expansion(tree: &Topology<'_>, sites: &[DVec2], cells: &[Cell]) -> f64 {
    let mut scale = 0.0_f64;
    for (i, cell) in cells.iter().enumerate() {
        for normal in constraints(tree, sites, i) {
            scale = scale.max(cell.edge(normal).dot(normal));
        }
    }
    scale
}
