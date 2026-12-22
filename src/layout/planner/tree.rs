mod bands;
mod cells;
pub(super) use bands::Bands;
mod fan;
mod geometry;
mod minimise;
mod optimise;

use super::super::Dir;
use glam::{DVec2, Vec2};
use num_traits::ToPrimitive;
use std::{sync::Arc, time::Instant};

pub(in crate::layout) use geometry::edge_normal;
pub(in crate::layout) const MAX_SEARCH_SITES: usize = 192;
pub(in crate::layout) const MAX_SEARCH_FILES: usize = 8192;
const PITCH: f32 = 0.69;
const HALF: f32 = super::super::GLYPH_HALF;
const NODE: f32 = super::super::NODE_RADIUS;
pub(in crate::layout) const EDGE_MARGIN: f32 = 0.1 * PITCH;

#[derive(Clone, Copy, Debug)]
struct Slot {
    offset: Vec2,
    reach: f32,
    extent: Vec2,
}

pub(in crate::layout) fn expired(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|end| Instant::now() >= end)
}

#[derive(Clone, Debug, Default)]
pub(in crate::layout) struct Grid {
    pub(in crate::layout) site: Vec2,
    parent: Option<Vec2>,
    slots: Arc<[Slot]>,
    lanes: Option<bands::Lanes>,
}

impl Grid {
    fn new(site: DVec2, offsets: &[DVec2]) -> Self {
        let mut reach = NODE;
        let mut extent = Vec2::ZERO;
        let slots = offsets
            .iter()
            .map(|p| {
                let offset = p.as_vec2() * PITCH;
                reach = reach.max((offset.abs() + HALF).length());
                extent = extent.max(offset.abs());
                Slot {
                    offset,
                    reach,
                    extent,
                }
            })
            .collect();
        Self {
            site: site.as_vec2() * PITCH,
            parent: None,
            lanes: None,
            slots,
        }
    }

    pub(in crate::layout) fn offset(&self, slot: usize) -> Vec2 {
        if let Some(lanes) = self.lanes {
            return lanes.offset(slot);
        }
        self.slots
            .get(slot)
            .map_or_else(|| cells::lattice(slot).as_vec2() * PITCH, |s| s.offset)
    }

    pub(in crate::layout) fn candidates(
        &self,
        files: usize,
    ) -> impl Iterator<Item = Vec2> {
        let side = files.isqrt() + 3;
        let count = if self.lanes.is_some() {
            2 * side * (2 * side + 1)
        } else {
            4 * files + 16
        };
        (0..count).map(move |i| {
            self.lanes.map_or_else(
                || cells::lattice(i).as_vec2() * PITCH,
                |lanes| lanes.refit_offset(i, side),
            )
        })
    }

    pub(super) fn reach(&self, files: usize) -> f32 {
        if files == 0 {
            return NODE;
        }
        if let Some(lanes) = self.lanes {
            return lanes.extent(files).length();
        }
        self.slots.get(files - 1).map_or_else(
            || (Self::ring(files) + HALF) * std::f32::consts::SQRT_2,
            |s| s.reach,
        )
    }

    fn ring(files: usize) -> f32 {
        let side = geometry::count(((files - 1).isqrt() & !1) + 1)
            .to_f32()
            .expect("grid side");
        side * PITCH * 0.5
    }

    /// Half-size of a box holding the first `files` slot centres, in constant time.
    fn extent(&self, files: usize) -> Vec2 {
        if let Some(lanes) = self.lanes {
            return lanes.extent(files) - HALF;
        }
        self.slots.get(files - 1).map_or_else(
            || {
                let ring = Vec2::splat(Self::ring(files));
                self.slots.last().map_or(ring, |s| ring.max(s.extent))
            },
            |s| s.extent,
        )
    }

    fn support(&self, files: usize, normal: Vec2, margin: f32, exact: bool) -> f32 {
        let mut edge = NODE * normal.length();
        let corner = (HALF + margin) * normal.abs().element_sum();
        if !exact && files > 0 {
            return edge.max(self.extent(files).dot(normal.abs()) + corner);
        }
        for index in 0..files {
            edge = edge.max(self.offset(index).dot(normal) + corner);
        }
        edge
    }
}

// Uniform scale preserves branch order and noncrossing edges, so one factor can
// separate every occupied cell.
fn clearance<'a>(active: impl Iterator<Item = (&'a Grid, usize)>) -> f32 {
    let cells: Vec<_> = active.collect();
    // Past the search cap a box around each cell bounds the work per pair.
    let exact = cells.iter().map(|c| c.1).sum::<usize>() <= MAX_SEARCH_FILES;
    let mut scale = 0.0_f32;
    for (i, &(grid, files)) in cells.iter().enumerate() {
        let radius = grid.reach(files);
        let diameter = 2.0 * radius;
        for (j, &(other, _)) in cells.iter().enumerate() {
            if i == j {
                continue;
            }
            let normal = other.site - grid.site;
            let square = normal.length_squared();
            if square * scale * scale < diameter * diameter {
                scale =
                    scale.max(2.0 * grid.support(files, normal, 0.0, exact) / square);
            }
            let Some(parent) = other.parent.filter(|&p| p != grid.site) else {
                continue;
            };
            let edge = parent - other.site;
            let along = -normal.dot(edge);
            if along <= 0.0 || along >= edge.length_squared() {
                continue;
            }
            let to_edge = normal + edge * (along / edge.length_squared());
            let distance = to_edge.length_squared();
            let margin = EDGE_MARGIN;
            if distance * scale * scale
                < (radius + margin * std::f32::consts::SQRT_2).powi(2)
            {
                scale =
                    scale.max(grid.support(files, to_edge, margin, exact) / distance);
            }
        }
    }
    scale * 1.002
}

fn opening_counts(rows: &[Vec<f32>], opening: usize, horizon: usize) -> Vec<usize> {
    let start = rows
        .iter()
        .skip(1)
        .filter_map(|row| row.iter().position(|&x| x > 0.0))
        .min()
        .unwrap_or(0);
    let initial = (start + opening.min(horizon)).min(rows[0].len() - 1);
    rows.iter()
        .map(|row| demand(row[initial]).unwrap_or(0))
        .collect()
}

fn demand(value: f32) -> Option<usize> {
    value.to_usize()?.checked_sub(1)
}

fn changed(rows: &[Vec<f32>], sample: usize) -> bool {
    rows.iter()
        .any(|row| row[sample].to_bits() != row[sample - 1].to_bits())
}

fn extent(grids: &[Grid], counts: impl Iterator<Item = Option<usize>> + Clone) -> Vec2 {
    let active = grids
        .iter()
        .zip(counts)
        .filter_map(|(grid, n)| Some((grid, n?)));
    let scale = clearance(active.clone());
    let mut low = Vec2::splat(-NODE);
    let mut high = -low;
    for (grid, count) in active {
        let site = grid.site * scale;
        low = low.min(site - NODE);
        high = high.max(site + NODE);
        for i in 0..count {
            let point = site + grid.offset(i);
            low = low.min(point - HALF);
            high = high.max(point + HALF);
        }
    }
    high - low
}

struct Candidate {
    grids: Vec<Grid>,
    size: f32,
}

impl Candidate {
    fn measure(
        tree: &geometry::Topology<'_>,
        sites: &[DVec2],
        cells: &[cells::Cell],
        counts: &[usize],
        aspect: f32,
    ) -> Option<Self> {
        let mut grids: Vec<_> = sites
            .iter()
            .zip(cells)
            .map(|(&p, cell)| Grid::new(p - sites[0], &cell.slots))
            .collect();
        let rounded: Vec<_> = grids.iter().map(|g| g.site.as_dvec2()).collect();
        if !tree.certified(&rounded) {
            return None;
        }
        for (a, b) in tree.edges() {
            grids[b].parent = Some(grids[a].site);
        }
        let bounds = extent(&grids, counts.iter().copied().map(Some));
        let size = (bounds / Vec2::new(aspect, 1.0)).max_element();
        size.is_finite().then_some(Self { grids, size })
    }
}

pub(in crate::layout) fn refine_current(
    children: &[Vec<usize>],
    counts: &[usize],
    centres: &[Vec2],
    aspect: f32,
    deadline: Option<Instant>,
    mut visit: impl FnMut(&[Grid], f32),
) {
    let tree = geometry::Topology::new(children);
    let room = DVec2::new(f64::from(aspect), 1.0);
    let mut sites: Vec<_> = centres
        .iter()
        .map(|p| p.as_dvec2() / f64::from(PITCH))
        .collect();
    for _ in 0..10 {
        if expired(deadline) {
            break;
        }
        let Some((next, cells)) =
            optimise::refine(&tree, counts, &sites, room, deadline)
        else {
            break;
        };
        if let Some(candidate) =
            Candidate::measure(&tree, &next, &cells, counts, aspect)
        {
            let factor = clearance(candidate.grids.iter().zip(counts.iter().copied()));
            visit(&candidate.grids, factor);
        }
        if next == sites {
            break;
        }
        sites = next;
    }
}

fn choose(
    tree: &geometry::Topology<'_>,
    counts: &[usize],
    deadline: Option<Instant>,
    target: f32,
) -> Option<Vec<Grid>> {
    if counts.len() < 2 {
        return None;
    }
    let files = counts.iter().sum::<usize>();
    if counts.len() > MAX_SEARCH_SITES || files > MAX_SEARCH_FILES {
        eprintln!(
            "directory planning limit sites={} files={files} baseline=true reason=search-size",
            counts.len()
        );
        return None;
    }
    let radii: Vec<_> = counts
        .iter()
        .map(|&n| {
            if n == 0 {
                0.72
            } else {
                0.56 * geometry::count(n).sqrt() + 0.77
            }
        })
        .collect();
    let aspect = DVec2::new(f64::from(target), 1.0);
    let mut best: Option<Candidate> = None;
    let landscape = 16.0 / 9.0;
    let opening = f64::from(target).min(landscape);
    let retry = if opening < landscape { landscape } else { 1.0 };
    for (ratio, seed) in [
        (opening, (1.0, 0.5)),
        (retry, (1.0, 0.5)),
        (opening, (1.34, 0.68)),
        (opening, (0.8, 0.22)),
    ] {
        if expired(deadline) {
            break;
        }
        let seed_aspect = DVec2::new(ratio, 1.0);
        let Some(mut sites) =
            optimise::solve(tree, &radii, seed_aspect, seed, deadline)
        else {
            continue;
        };
        for _ in 0..8 {
            if expired(deadline) {
                break;
            }
            let Some((next, cells)) =
                optimise::refine(tree, counts, &sites, aspect, deadline)
            else {
                break;
            };
            if let Some(candidate) =
                Candidate::measure(tree, &next, &cells, counts, target)
                && best.as_ref().is_none_or(|old| candidate.size < old.size)
            {
                best = Some(candidate);
            }
            sites = next;
        }
        if best.is_some() {
            break;
        }
    }
    let result = best.map(|primary| primary.grids);
    if expired(deadline) {
        eprintln!(
            "directory planning limit sites={} files={} baseline={}",
            counts.len(),
            counts.iter().sum::<usize>(),
            result.is_none()
        );
    }
    result
}

pub(super) struct Tree {
    grids: Vec<Grid>,
    pub(super) bands: Option<Arc<Bands>>,
}

impl Tree {
    pub(super) fn new(
        children: &[Vec<usize>],
        required: &[Vec<f32>],
        deadline: Option<Instant>,
        aspect: super::TileAspect,
        opening: usize,
        horizon: usize,
    ) -> Self {
        let counts = opening_counts(required, opening, horizon);
        let tree = geometry::Topology::new(children);
        let bands = Bands::new(&tree, &counts, aspect.opening, deadline);
        if let Some(grids) = choose(&tree, &counts, deadline, aspect.rigid) {
            Self { grids, bands: None }
        } else {
            Self {
                grids: vec![
                    Grid {
                        lanes: Some(bands.lanes),
                        ..Grid::default()
                    };
                    children.len()
                ],
                bands: Some(Arc::new(bands)),
            }
        }
    }

    pub(super) fn install(&self, dirs: &mut [Dir]) {
        for (dir, grid) in dirs.iter_mut().zip(&self.grids) {
            dir.grid = grid.clone();
        }
    }

    pub(super) fn pack(
        &self,
        reserved: &[Vec<f32>],
        report: impl Fn(usize, usize),
    ) -> Vec<Vec<Vec2>> {
        if let Some(bands) = &self.bands {
            return bands.pack(reserved, report);
        }
        let length = reserved[0].len();
        let mut scales = Vec::with_capacity(length);
        let mut scale = 1.0;
        for sample in 0..length {
            report(sample, length);
            if sample == 0 || changed(reserved, sample) {
                let required = clearance(
                    self.grids
                        .iter()
                        .zip(reserved)
                        .filter_map(|(grid, row)| Some((grid, demand(row[sample])?))),
                );
                // Without a pair of active nodes, keep the last spacing for
                // outstanding fades.
                if required > 0.0 {
                    scale = required;
                }
            }
            scales.push(scale);
        }
        self.grids
            .iter()
            .map(|grid| scales.iter().map(|&s| grid.site * s).collect())
            .collect()
    }
}

#[cfg(test)]
#[test]
fn an_early_prune_keeps_separation_until_the_last_fade() {
    let root = Grid::new(DVec2::ZERO, &[]);
    let branch = Grid::new(DVec2::X, &[DVec2::splat(-0.5)]);
    let tree = Tree {
        grids: vec![root, branch],
        bands: None,
    };
    let samples = tree.pack(&[vec![1.0; 2], vec![2.0, 0.0]], |_, _| {});
    assert_eq!(samples[1][0], samples[1][1]);
    assert!(samples[1][1].x > 2.0 * HALF);
}

#[cfg(test)]
#[test]
fn clearance_past_the_file_cap_is_bounded_and_no_tighter_than_the_exact_scale() {
    let slots: Vec<_> = (0..64).rev().map(cells::lattice).collect();
    let mut grids = [DVec2::ZERO, DVec2::new(3.0, 1.0), DVec2::new(1.0, 4.0)]
        .map(|site| Grid::new(site, &slots));
    grids[2].parent = Some(grids[0].site);
    for files in [1, 7, 64, 500] {
        for (i, grid) in grids.iter().enumerate() {
            let normal = grids[(i + 1) % 3].site - grid.site;
            assert!(
                grid.support(files, normal, EDGE_MARGIN, false)
                    >= grid.support(files, normal, EDGE_MARGIN, true)
            );
        }
    }
    let huge = usize::try_from(u32::MAX).expect("64-bit count");
    assert!(clearance(grids.iter().map(|grid| (grid, huge))).is_finite());
}

pub(super) fn fit(dirs: &mut [Dir], needed: &mut f32) -> f32 {
    let mut changed = false;
    for dir in dirs.iter_mut() {
        let occupied = dir.live.then(|| dir.slots.len().max(dir.shifting));
        changed |= dir.occupied != occupied;
        dir.occupied = occupied;
    }
    if changed {
        *needed = clearance(
            dirs.iter()
                .filter_map(|dir| Some((&dir.grid, dir.occupied?))),
        );
    }
    let root = &dirs[0];
    let mut span = 0.0;
    let mut scale = 1.0;
    for dir in &dirs[1..] {
        let distance = dir.grid.site.distance_squared(root.grid.site);
        if distance > span {
            span = distance;
            scale = dir.position.distance_squared(root.position) / distance;
        }
    }
    if span > 0.0 {
        (scale.sqrt() / needed.max(0.001)).min(1.0)
    } else {
        1.0
    }
}
