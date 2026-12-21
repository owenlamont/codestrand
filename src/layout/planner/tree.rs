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

const MAX_SEARCH_SITES: usize = 192;
const MAX_SEARCH_FILES: usize = 8192;
const PITCH: f32 = 0.69;
const HALF: f32 = 0.5 * crate::theme::GLYPH_WIDTH * super::super::GLYPH_SCALE;
const NODE: f32 = super::super::NODE_RADIUS;

#[derive(Clone, Copy, Debug)]
struct Slot {
    offset: Vec2,
    reach: f32,
}

#[derive(Clone, Debug, Default)]
pub(in crate::layout) struct Grid {
    site: Vec2,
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
        let diameter = 2.0 * grid.reach(files);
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
            let margin = 0.1 * PITCH;
            if distance * scale * scale
                < (diameter * 0.5 + margin * std::f32::consts::SQRT_2).powi(2)
            {
                scale = scale.max(grid.support(files, to_edge, margin) / distance);
            }
        }
    }
    (scale * 1.002).max(0.001)
}

fn initial(required: &[Vec<f32>], preview: usize) -> Vec<usize> {
    let opening = required
        .iter()
        .skip(1)
        .filter_map(|row| row.iter().position(|&x| x > 0.0))
        .min()
        .unwrap_or(0);
    let end = (opening + preview).min(required[0].len() - 1);
    required
        .iter()
        .map(|row| row[end].to_usize().expect("slot count").saturating_sub(1))
        .collect()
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
        let scale = clearance(grids.iter().zip(counts.iter().copied()));
        let mut low = Vec2::splat(-NODE);
        let mut high = -low;
        for (grid, &count) in grids.iter().zip(counts) {
            let site = grid.site * scale;
            low = low.min(site - NODE);
            high = high.max(site + NODE);
            for i in 0..count {
                let point = site + grid.offset(i);
                low = low.min(point - HALF);
                high = high.max(point + HALF);
            }
        }
        let size = ((high - low) / Vec2::new(aspect, 1.0)).max_element();
        size.is_finite().then_some(Self { grids, size })
    }
}

fn choose(
    tree: &geometry::Topology<'_>,
    counts: &[usize],
    deadline: Option<Instant>,
    target: f32,
) -> Option<Vec<Grid>> {
    if counts.len() < 2
        || counts.len() > MAX_SEARCH_SITES
        || counts.iter().sum::<usize>() > MAX_SEARCH_FILES
    {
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
    for seed in [(1.0, 0.5), (1.34, 0.68), (0.8, 0.22)] {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            break;
        }
        let seed_aspect = DVec2::new(f64::from(target).min(16.0 / 9.0), 1.0);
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
        if let Some(proposal) =
            optimise::balance::propose(tree, counts, &sites, &cells, aspect, deadline)
            && let Some(secondary) =
                Candidate::measure(tree, &proposal, &cells, counts, target)
            && secondary.size <= primary.size
        {
            return secondary.grids;
        }
        primary.grids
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
        aspect: f32,
        preview: usize,
    ) -> Self {
        let counts = initial(required, preview);
        let tree = geometry::Topology::new(children);
        let bands = Bands::new(&tree, &counts, aspect, deadline);
        if let Some(grids) = choose(&tree, &counts, deadline, aspect) {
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
            if sample == 0
                || reserved
                    .iter()
                    .any(|row| row[sample].to_bits() != row[sample - 1].to_bits())
            {
                scale = clearance(self.grids.iter().zip(reserved).filter_map(
                    |(grid, row)| {
                        row[sample]
                            .to_usize()?
                            .checked_sub(1)
                            .map(|files| (grid, files))
                    },
                ));
            }
            scales.push(scale);
        }
        self.grids
            .iter()
            .map(|grid| scales.iter().map(|&s| grid.site * s).collect())
            .collect()
    }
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
