use super::{Cell, HALF, Instant, Layout, Pose, Target};
pub(super) use crate::layout::planner::expired;
use crate::layout::{NODE_RADIUS, planner::EDGE_MARGIN};
use glam::{DVec2, Vec2};
use std::{cell::OnceCell, cmp::Ordering};

#[derive(Clone, Copy)]
struct Plane {
    normal: DVec2,
    support: f64,
}

impl Plane {
    fn new(normal: DVec2, pad: DVec2) -> Self {
        Self {
            normal,
            support: normal.abs().dot(pad),
        }
    }
}

#[derive(Clone, Copy)]
struct Slot {
    offset: Vec2,
    pressure: f64,
}

pub(super) type Offsets = OnceCell<Vec<Vec2>>;

fn slot_count(cells: usize, files: usize) -> usize {
    // Covers the paired lattice of 4k²+2k sites at k = floor(sqrt(n)) + 3 and old
    // slots beyond the search box.
    7 * files + 127 * cells
}

pub(super) fn cache_bytes(cells: usize, files: usize) -> u128 {
    (cells * size_of::<Offsets>() + slot_count(cells, files) * size_of::<Vec2>())
        as u128
}

pub(super) fn working_bytes(cells: usize, files: usize) -> u128 {
    let slots = slot_count(cells, files) * size_of::<Slot>();
    let choices = files * (size_of::<usize>() + size_of::<bool>() + size_of::<Vec2>());
    let per_cell = size_of::<Vec<Slot>>()
        + 2 * size_of::<crate::layout::sweep::Edge>()
        + 3 * size_of::<DVec2>()
        + 2 * size_of::<Plane>();
    (slots + choices + per_cell * cells + 4 * size_of::<Plane>()) as u128
}

pub(super) fn warm_bytes(cells: usize, files: usize) -> u128 {
    // Ten gradient pairs and a turn per incident edge bound the optimiser's share.
    let slots = (4 * files + 16 * cells) * 8 * size_of::<DVec2>();
    let sites = 96 * cells * size_of::<DVec2>();
    (slots + sites) as u128
}

fn order(a: Vec2, b: Vec2) -> Ordering {
    a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y))
}

fn reuse(old: &[Vec2], mut choices: Vec<Slot>, limit: f64) -> Box<[Vec2]> {
    if old.is_empty() {
        return Box::default();
    }
    let mut result = old.to_vec();
    let mut ids: Vec<_> = (0..old.len()).collect();
    ids.sort_unstable_by(|&i, &j| order(old[i], old[j]));
    let mut retained = vec![false; old.len()];
    choices.retain(|candidate| {
        if candidate.pressure > limit {
            return false;
        }
        if let Ok(index) = ids.binary_search_by(|&i| order(old[i], candidate.offset)) {
            retained[ids[index]] = true;
            return false;
        }
        true
    });
    ids.retain(|&i| !retained[i]);
    if ids.len() < choices.len() {
        choices.select_nth_unstable_by(ids.len(), |a, b| {
            a.pressure.total_cmp(&b.pressure)
        });
        choices.truncate(ids.len());
    }
    choices.sort_unstable_by(|a, b| order(a.offset, b.offset));
    debug_assert_eq!(ids.len(), choices.len());
    for (id, slot) in ids.into_iter().zip(choices) {
        result[id] = slot.offset;
    }
    result.into()
}

impl Pose {
    fn spread(&self, target: Target, share: f64) -> Vec<DVec2> {
        let room = target.size().as_dvec2();
        let (low, high) = self.outline(target.pad);
        let extent = (high - low).as_dvec2();
        let factor = (extent / room).max_element();
        let center = low.midpoint(high).as_dvec2();
        let mut sites: Vec<_> = self
            .cells
            .iter()
            .map(|c| (c.point.as_dvec2() - center) / factor)
            .collect();
        let extra = room - extent / factor;
        let axis = usize::from(extra.y > extra.x);
        let mut ids: Vec<_> = (0..sites.len()).collect();
        ids.sort_unstable_by(|&i, &j| sites[i][axis].total_cmp(&sites[j][axis]));
        let mut lengths = vec![0.0; sites.len()];
        for (i, pair) in ids.windows(2).enumerate() {
            let gap = sites[pair[1]][axis] - sites[pair[0]][axis];
            lengths[i + 1] = lengths[i] + gap.powf(0.85);
        }
        let total = lengths[sites.len() - 1];
        if total > 0.0 {
            for (id, distance) in ids.into_iter().zip(lengths) {
                sites[id][axis] += extra[axis] * share * (distance / total - 0.5);
            }
        }
        sites
    }

    fn planes(
        &self,
        sites: &[DVec2],
        index: usize,
        target: Target,
    ) -> Option<Vec<Plane>> {
        let point = sites[index];
        let mut planes = Vec::with_capacity(4 + 2 * sites.len());
        for axis in [DVec2::X, DVec2::Y, DVec2::NEG_X, DVec2::NEG_Y] {
            let gap = 0.5 * axis.abs().dot(target.size().as_dvec2()) - axis.dot(point);
            if gap <= 0.0 {
                return None;
            }
            planes.push(Plane::new(axis / gap, target.pad.as_dvec2()));
        }
        for (j, &other) in sites.iter().enumerate() {
            if j == index {
                continue;
            }
            let delta = other - point;
            let normal = 2.0 * delta / delta.length_squared();
            planes.push(Plane::new(normal, DVec2::splat(f64::from(HALF))));
            if let Some(k) = self.cells[j].parent.filter(|&k| k != index)
                && let Some(normal) =
                    crate::layout::planner::edge_normal(point, other, sites[k])
            {
                planes.push(Plane::new(
                    normal / normal.length_squared(),
                    DVec2::splat(f64::from(HALF + EDGE_MARGIN)),
                ));
            }
        }
        Some(planes)
    }

    fn refill(&self, search: &Search<'_>, sites: &[DVec2]) -> Option<Self> {
        let base = search.base;
        let mut rows = Vec::with_capacity(sites.len());
        let mut needed = 0.0_f64;
        // Mixing in a previous warm solve's lattice could overlap settled files.
        for (i, cell) in base.cells.iter().enumerate() {
            let planes = self.planes(sites, i, search.target)?;
            for plane in &planes {
                needed = needed.max(plane.normal.length() * f64::from(NODE_RADIUS));
            }
            let slots = choices(search, i, cell, &planes, &mut needed)?;
            rows.push(slots);
        }
        if !needed.is_finite() || needed <= 0.0 {
            return None;
        }
        let factor = needed * 1.002 * f64::from(self.scale);
        let cells = self
            .cells
            .iter()
            .zip(sites)
            .zip(rows)
            .map(|((cell, p), row)| Cell {
                id: cell.id,
                slots: cell.slots.clone(),
                parent: cell.parent,
                point: (*p * factor).as_vec2(),
                offsets: reuse(&cell.offsets, row, needed),
            })
            .collect();
        Some(Self::new(cells, self.scale).centred_on(self))
    }
}

fn choices(
    search: &Search<'_>,
    index: usize,
    cell: &Cell,
    planes: &[Plane],
    needed: &mut f64,
) -> Option<Vec<Slot>> {
    let count = cell.offsets.len();
    let mut slots = Vec::new();
    if count > 0 {
        let cache = search.offsets.get(index);
        let cached = cache.and_then(Offsets::get);
        let lattice = search.layout.dir(cell.id).grid.candidates(count);
        slots.reserve_exact(cached.map_or(count + lattice.size_hint().0, Vec::len));
        let rank = |(slot, offset): (usize, Vec2)| {
            if slot.is_multiple_of(128) && expired(search.deadline) {
                return None;
            }
            let pressure = planes
                .iter()
                .map(|plane| offset.as_dvec2().dot(plane.normal) + plane.support)
                .fold(0.0, f64::max);
            slots.push(Slot { offset, pressure });
            Some(())
        };
        if let Some(offsets) = cached {
            offsets.iter().copied().enumerate().try_for_each(rank)?;
        } else {
            lattice
                .chain(cell.offsets.iter().copied())
                .enumerate()
                .try_for_each(rank)?;
            slots.sort_unstable_by(|a, b| order(a.offset, b.offset));
            slots.dedup_by(|a, b| a.offset == b.offset);
            if let Some(cache) = cache {
                cache.get_or_init(|| slots.iter().map(|s| s.offset).collect());
            }
        }
        let (_, last, _) = slots.select_nth_unstable_by(count - 1, |a, b| {
            a.pressure.total_cmp(&b.pressure)
        });
        *needed = needed.max(last.pressure);
    }

    Some(slots)
}

pub(super) struct Route {
    pub(super) via: Option<Pose>,
    pub(super) end: Pose,
}

impl Route {
    pub(super) fn poses<'a>(&'a self, from: &'a Pose) -> Vec<&'a Pose> {
        std::iter::once(from)
            .chain(&self.via)
            .chain(std::iter::once(&self.end))
            .collect()
    }
}

impl Pose {
    fn fit_grids(&self, grids: &[crate::layout::planner::Grid], factor: f32) -> Self {
        let mut cells = self.cells.clone();
        for (cell, grid) in cells.iter_mut().zip(grids) {
            cell.point = grid.site * (factor * self.scale);
            let slots = (0..cell.offsets.len())
                .map(|i| Slot {
                    offset: grid.offset(i),
                    pressure: 0.0,
                })
                .collect();
            cell.offsets = reuse(&cell.offsets, slots, 0.0);
        }
        Self::new(cells, self.scale).centred_on(self)
    }

    fn centred_on(mut self, other: &Self) -> Self {
        let shift = other.center() - self.center();
        for cell in &mut self.cells {
            cell.point += shift;
        }
        self.low += shift;
        self.high += shift;
        self
    }
}

impl Search<'_> {
    /// The best warm solve of the current pose that `accept` can route and land.
    pub(super) fn quiet(
        &self,
        mut score: f32,
        travel: usize,
        mut accept: impl FnMut(&Route) -> bool,
    ) -> Option<Route> {
        if score >= self.target.ceiling() {
            return None;
        }
        let base = self.current;
        let mut children = vec![Vec::new(); base.cells.len()];
        let mut counts = Vec::with_capacity(base.cells.len());
        let mut centres = Vec::with_capacity(base.cells.len());
        for (i, c) in base.cells.iter().enumerate() {
            if let Some(parent) = c.parent {
                children[parent].push(i);
            }
            counts.push(c.offsets.len());
            centres.push((c.point - base.center()) / base.scale);
        }
        let size = self.target.size();
        let mut best = None;
        crate::layout::planner::refine_current(
            &children,
            &counts,
            &centres,
            size.x / size.y,
            self.deadline,
            |grids, factor| {
                if expired(self.deadline) {
                    return;
                }
                let end = base.fit_grids(grids, factor);
                let value = self.target.score(&end);
                if value <= score || base.duration(&end) > travel {
                    return;
                }
                let via = if base.reaches(&end, self.deadline) {
                    None
                } else {
                    let Some(mid) =
                        detour(base, &end, self.target, travel, self.deadline)
                    else {
                        return;
                    };
                    Some(mid)
                };
                let route = Route { via, end };
                if accept(&route) && !expired(self.deadline) {
                    score = value;
                    best = Some(route);
                }
            },
        );
        best
    }
}

/// One certified waypoint between two poses that a direct move cannot join.
pub(super) fn detour(
    from: &Pose,
    end: &Pose,
    target: Target,
    travel: usize,
    deadline: Option<Instant>,
) -> Option<Pose> {
    // A waypoint outside both outlines would shrink every glyph on the tile.
    let floor = target.glyph(from).min(target.glyph(end));
    // Try the midpoint first, then favour one side of the path at a time.
    for fraction in [
        0.5, 0.35, 0.65, 0.25, 0.75, 0.15, 0.85, 0.1, 0.9, 0.05, 0.95,
    ] {
        if expired(deadline) {
            break;
        }
        if let Some(mid) = from.waypoint(end, fraction, deadline)
            && target.glyph(&mid) >= floor
            && from.duration(&mid) + mid.duration(end) <= travel
        {
            return Some(mid);
        }
    }
    None
}

pub(super) struct Search<'a> {
    pub(super) layout: &'a Layout,
    pub(super) offsets: &'a [Offsets],
    pub(super) base: &'a Pose,
    pub(super) current: &'a Pose,
    pub(super) target: Target,
    pub(super) deadline: Option<Instant>,
}

impl Search<'_> {
    /// The best direct candidate that `accept` can land.
    pub(super) fn improve(
        &self,
        mut accept: impl FnMut(&Pose) -> bool,
    ) -> Option<Pose> {
        let mut best = None;
        let mut score = self.target.score(self.current);
        if self.target.score(self.base) > score
            && self.current.reaches(self.base, self.deadline)
            && accept(self.base)
        {
            score = self.target.score(self.base);
            best = Some(self.base.clone());
        }
        let ceiling = self.target.ceiling();
        for fraction in [0.75, 0.0, 1.0, 0.35, 0.9, 0.55] {
            if score >= ceiling || expired(self.deadline) {
                break;
            }
            let sites = self.base.spread(self.target, fraction);
            let Some(candidate) = self.current.refill(self, &sites) else {
                continue;
            };
            let next = self.target.score(&candidate);
            if next > score
                && self.current.reaches(&candidate, self.deadline)
                && accept(&candidate)
                && !expired(self.deadline)
            {
                best = Some(candidate);
                score = next;
            }
        }
        best
    }
}

#[cfg(test)]
#[test]
fn a_detour_never_needs_a_smaller_scale_than_both_endpoints() {
    use super::{Slots, Tile};
    use crate::model::framing::VIEWPORT;

    let cell = |id: usize, point, offsets| Cell {
        id,
        parent: id.checked_sub(1),
        point,
        slots: Slots::default(),
        offsets,
    };
    let pose = |branch, leaf| {
        Pose::new(
            Box::new([
                cell(0, Vec2::ZERO, Box::new([Vec2::new(-1.0, 0.625)])),
                cell(1, branch, Box::default()),
                cell(2, leaf, Box::default()),
            ]),
            1.0,
        )
    };
    let start = pose(Vec2::new(0.5, 0.0), Vec2::new(2.5, 3.0));
    let end = pose(Vec2::new(0.0, 2.5), Vec2::new(2.0, -2.0));
    let size = Vec2::new(200.0, 800.0);
    let tile = Tile {
        low: -size / VIEWPORT,
        high: size / VIEWPORT,
    };
    let geometry = crate::theme::Theme::neon().geometry();
    let target = Target::new(tile, false, geometry, geometry.file_max.y);
    let floor = target.score(&start).min(target.score(&end));
    let outward = start.waypoint(&end, 0.5, None).unwrap();
    assert!(target.score(&outward) < floor);
    let mid = detour(&start, &end, target, usize::MAX, None).unwrap();
    assert!(target.score(&mid) >= floor);
}
