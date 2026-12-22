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
const HALF: f32 = 0.5 * crate::theme::GLYPH_WIDTH * super::super::GLYPH_SCALE;
const NODE: f32 = super::super::NODE_RADIUS;
pub(in crate::layout) const EDGE_MARGIN: f32 = 0.1 * PITCH;

#[derive(Clone, Copy, Debug)]
struct Slot {
    offset: Vec2,
    reach: f32,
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
        let slots = offsets
            .iter()
            .map(|p| {
                let offset = p.as_vec2() * PITCH;
                reach = reach.max((offset.abs() + HALF).length());
                Slot { offset, reach }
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
            || {
                let side = geometry::count(((files - 1).isqrt() & !1) + 1)
                    .to_f32()
                    .expect("grid side");
                (side * PITCH * 0.5 + HALF) * std::f32::consts::SQRT_2
            },
            |s| s.reach,
        )
    }

    fn support(&self, files: usize, normal: Vec2, margin: f32) -> f32 {
        let mut edge = NODE * normal.length();
        let corner = (HALF + margin) * normal.abs().element_sum();
        for index in 0..files {
            edge = edge.max(self.offset(index).dot(normal) + corner);
        }
        edge
    }
}

// The tree moves by translation and positive uniform scale. Both preserve branch
// order and noncrossing edges. Only occupied prefixes of live cells set the scale.
fn clearance<'a>(active: impl Iterator<Item = (&'a Grid, usize)>) -> f32 {
    let cells: Vec<_> = active.collect();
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
                scale = scale.max(2.0 * grid.support(files, normal, 0.0) / square);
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
                scale = scale.max(grid.support(files, to_edge, margin) / distance);
            }
        }
    }
    scale * 1.002
}

struct Preview<'a> {
    rows: &'a [Vec<f32>],
    start: usize,
    end: usize,
    counts: Vec<usize>,
}

impl<'a> Preview<'a> {
    fn new(rows: &'a [Vec<f32>], opening: usize, horizon: usize) -> Self {
        let start = rows
            .iter()
            .skip(1)
            .filter_map(|row| row.iter().position(|&x| x > 0.0))
            .min()
            .unwrap_or(0);
        let end = (start + horizon).min(rows[0].len() - 1);
        let initial = (start + opening).min(end);
        let counts = rows
            .iter()
            .map(|row| {
                row[initial]
                    .to_usize()
                    .expect("slot count")
                    .saturating_sub(1)
            })
            .collect();
        Self {
            rows,
            start,
            end,
            counts,
        }
    }

    // The same opening box can hide a worse fit after a deletion. Test each
    // different occupied prefix on both axes, since the tile can resize.
    fn preserves_fit(
        &self,
        first: &[Grid],
        next: &[Grid],
        deadline: Option<Instant>,
    ) -> bool {
        for sample in self.start..=self.end {
            if sample > self.start && !changed(self.rows, sample) {
                continue;
            }
            let counts: Vec<_> =
                self.rows.iter().map(|row| demand(row[sample])).collect();
            if deadline.is_some_and(|end| Instant::now() >= end)
                || counts.iter().flatten().sum::<usize>() > MAX_SEARCH_FILES
            {
                return false;
            }
            let size = |grids: &[Grid]| extent(grids, counts.iter().copied());
            if size(next) != size(first) {
                return false;
            }
        }
        true
    }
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
    // Measure the same rounded sites, clearance and occupied slots as playback.
    // A smaller box in pitch units gives a larger glyph at this aspect.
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

// Start the same optimiser from the visible tree. Each pass assigns slots
// around the previous sites, then adjusts the sites at that assignment.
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
        if deadline.is_some_and(|end| Instant::now() >= end) {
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
    preview: &Preview<'_>,
    deadline: Option<Instant>,
    target: f32,
) -> Option<Vec<Grid>> {
    let counts = &preview.counts;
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
    let mut best: Option<(Candidate, Vec<DVec2>, Vec<cells::Cell>)> = None;
    // Swapping a circular seed for a wider one can change which fans open.
    // Refine all accepted seeds against the tile's own bounding box.
    let landscape = 16.0 / 9.0;
    let opening = f64::from(target).min(landscape);
    let retry = if opening < landscape { landscape } else { 1.0 };
    for (ratio, seed) in [
        (opening, (1.0, 0.5)),
        (retry, (1.0, 0.5)),
        (opening, (1.34, 0.68)),
        (opening, (0.8, 0.22)),
    ] {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            break;
        }
        let seed_aspect = DVec2::new(ratio, 1.0);
        let Some(mut sites) =
            optimise::solve(tree, &radii, seed_aspect, seed, deadline)
        else {
            continue;
        };
        for _ in 0..8 {
            if deadline.is_some_and(|end| Instant::now() >= end) {
                break;
            }
            let Some((next, cells)) =
                optimise::refine(tree, counts, &sites, aspect, deadline)
            else {
                break;
            };
            if let Some(candidate) =
                Candidate::measure(tree, &next, &cells, counts, target)
                && best
                    .as_ref()
                    .is_none_or(|(old, _, _)| candidate.size < old.size)
            {
                best = Some((candidate, next.clone(), cells));
            }
            sites = next;
        }
        if best.is_some() {
            break;
        }
    }
    let result = best.map(|(primary, sites, cells)| {
        optimise::balance::settle(
            tree, preview, sites, &cells, target, primary, deadline,
        )
        .grids
    });
    if deadline.is_some_and(|end| Instant::now() >= end) {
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
        let preview = Preview::new(required, opening, horizon);
        let tree = geometry::Topology::new(children);
        let bands = Bands::new(&tree, &preview.counts, aspect.opening, deadline);
        if let Some(grids) = choose(&tree, &preview, deadline, aspect.rigid) {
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
                // With no pair of active nodes there is no separation to
                // optimise. Keep the last spacing for any outstanding fades.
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

// A delayed event or a cursor held back by the motion limit can see a different
// occupancy from the forecast. Reduce the common pitch until the sites catch up.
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
