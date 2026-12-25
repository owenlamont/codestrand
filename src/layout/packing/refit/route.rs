//! Ways between two poses of the same directories and slots.
use super::{Instant, Pose, Vec2};
use crate::layout::planner::expired;
use num_traits::ToPrimitive;
use std::f32::consts::{PI, TAU};

/// How small files may go on the way, as shares of the size the ends imply.
const DIPS: [f32; 9] = [1.0, 0.8, 0.65, 0.5, 0.35, 0.25, 0.15, 0.07, 0.03];
/// Straight parts a turn is cut into.
const TURNS: [u16; 4] = [1, 2, 4, 8];

/// A certified way out of the current pose.
#[derive(Clone, Debug)]
pub(super) struct Route {
    /// The poses it passes, the first being the one it leaves and the last where it
    /// lands, each holding what is shown during the whole route.
    pub(super) stops: Vec<Pose>,
    pub(super) ticks: usize,
}

impl Route {
    /// The least file scale on the way as a share of the smaller one at its ends.
    pub(super) fn dip(&self) -> f32 {
        let scales = self.stops.iter().map(|stop| stop.scale);
        let ends = self.stops[0]
            .scale
            .min(self.stops[self.stops.len() - 1].scale);
        scales.fold(f32::INFINITY, f32::min) / ends
    }

    /// The route through `stops` when it fits `limit` ticks and the motion proof
    /// certifies each part of it.
    pub(super) fn through(
        stops: Vec<Pose>,
        limit: usize,
        deadline: Option<Instant>,
    ) -> Option<Self> {
        let pairs = || stops.windows(2).map(|pair| (&pair[0], &pair[1]));
        let ticks = pairs().map(|(from, to)| from.span(to)).sum();
        (ticks <= limit && pairs().all(|(from, to)| from.reaches(to, deadline)))
            .then_some(Self { stops, ticks })
    }
}

/// The mean of `sites` and their mean distance from it, never zero.
fn extent(sites: &[Vec2]) -> (Vec2, f32) {
    let count = sites.len().to_f32().expect("bounded sites");
    let middle = sites.iter().sum::<Vec2>() / count;
    let reach = sites.iter().map(|site| site.distance(middle)).sum::<f32>() / count;
    (middle, reach.max(f32::EPSILON))
}

impl Pose {
    /// This pose `factor` times the size about the mean of its sites.
    pub(super) fn about_middle(&self, factor: f32) -> Self {
        let sites: Vec<_> = self.cells.iter().map(|cell| cell.point).collect();
        let (middle, _) = extent(&sites);
        let mut cells = self.cells.clone();
        for cell in &mut cells {
            cell.point = middle + (cell.point - middle) * factor;
        }
        Self::new(cells, self.scale * factor)
    }

    /// These sites with files at `scale`.
    fn sized(&self, scale: f32) -> Self {
        Self::new(self.cells.clone(), scale)
    }

    /// The pose `share` of the way to `to` when each branch turns and stretches about
    /// its parent instead of cutting straight across, with files at `scale`.
    fn turned(&self, to: &Self, share: f32, scale: f32) -> Self {
        let mut cells = self.cells.clone();
        let mut turns = vec![0.0_f32; cells.len()];
        for i in 0..cells.len() {
            for (offset, &end) in cells[i].offsets.iter_mut().zip(&to.cells[i].offsets)
            {
                *offset = offset.lerp(end, share);
            }
            let Some(parent) = cells[i].parent else {
                cells[i].point = cells[i].point.lerp(to.cells[i].point, share);
                continue;
            };
            let stem = |pose: &Self| pose.cells[i].point - pose.cells[parent].point;
            let (from, end) = (stem(self), stem(to));
            // A branch turns the way its parent does, by the nearest angle to that.
            let turn = end.to_angle() - from.to_angle() - turns[parent];
            turns[i] = turns[parent] + (turn + PI).rem_euclid(TAU) - PI;
            let length = from.length().powf(1.0 - share) * end.length().powf(share);
            let angle = from.to_angle() + turns[i] * share;
            cells[i].point = cells[parent].point + Vec2::from_angle(angle) * length;
        }
        Self::new(cells, scale)
    }

    /// The file scale `share` of the way to `to`, by equal factors.
    pub(super) fn size(&self, to: &Self, share: f32) -> f32 {
        self.scale.powf(1.0 - share) * to.scale.powf(share)
    }

    /// The turning way to `to` in `parts`, its files `dip` times smaller between.
    fn stops(&self, to: &Self, parts: u16, dip: f32) -> Vec<Self> {
        let size = |share| self.size(to, share) * dip;
        let dips = dip < 1.0;
        let inner = (1..parts).map(|part| {
            let share = f32::from(part) / f32::from(parts);
            self.turned(to, share, size(share))
        });
        std::iter::once(self.clone())
            .chain(dips.then(|| self.sized(size(0.0))))
            .chain(inner)
            .chain(dips.then(|| to.sized(size(1.0))))
            .chain(std::iter::once(to.clone()))
            .collect()
    }

    /// The certified way to `to` within `limit` ticks that shrinks files least.
    pub(super) fn way(
        &self,
        to: &Self,
        limit: usize,
        deadline: Option<Instant>,
    ) -> Option<Route> {
        let through = |stops| Route::through(stops, limit, deadline);
        if let Some(route) = through(vec![self.clone(), to.clone()]) {
            return Some(route);
        }
        // A waypoint only ever lengthens the way.
        if self.span(to) <= limit {
            let middle = [0.5, 0.25, 0.75, 0.1, 0.9]
                .into_iter()
                .find_map(|share| self.waypoint(to, share, deadline));
            let route = middle.and_then(|middle| {
                let ticks = self.span(&middle) + middle.span(to);
                let stops = vec![self.clone(), middle, to.clone()];
                (ticks <= limit).then_some(Route { stops, ticks })
            });
            if route.is_some() {
                return route;
            }
        }
        // Smaller files pass wherever larger ones do, so the smallest rule out a turn.
        let [dips @ .., deepest] = DIPS;
        let last = TURNS.map(|parts| {
            Route::through(self.stops(to, parts, deepest), usize::MAX, deadline)
        });
        let mut turns: Vec<_> = TURNS.into_iter().zip(last).collect();
        turns.retain(|(_, route)| route.is_some());
        for dip in dips {
            for &(parts, _) in &turns {
                if (dip < 1.0 || parts > 1)
                    && !expired(deadline)
                    && let Some(route) = through(self.stops(to, parts, dip))
                {
                    return Some(route);
                }
            }
        }
        let routes = turns.into_iter().filter_map(|(_, route)| route);
        routes.into_iter().find(|route| route.ticks <= limit)
    }

    /// The way to `to` past the sites of `trail`, one set for each of its steps, for
    /// one that no turn of the whole tree reaches.
    pub(super) fn along(
        &self,
        to: &Self,
        trail: &[Vec<Vec2>],
        limit: usize,
        deadline: Option<Instant>,
    ) -> Option<Route> {
        let deepest =
            self.past(to, trail, DIPS[DIPS.len() - 1], usize::MAX, deadline)?;
        let mut dips = DIPS[..DIPS.len() - 1].iter();
        let found = dips.find_map(|&dip| self.past(to, trail, dip, limit, deadline));
        found.or_else(|| (deepest.ticks <= limit).then_some(deepest))
    }

    /// The way past as few steps of `trail` as the motion proof lets it, with files
    /// `dip` times smaller between.
    fn past(
        &self,
        to: &Self,
        trail: &[Vec<Vec2>],
        dip: f32,
        limit: usize,
        deadline: Option<Instant>,
    ) -> Option<Route> {
        let size = |share| self.size(to, share) * dip;
        let ends = [self, to].map(|pose| {
            let sites: Vec<_> = pose.cells.iter().map(|cell| cell.point).collect();
            extent(&sites)
        });
        let step = |index: usize| {
            if index == trail.len() {
                return to.sized(size(1.0));
            }
            let part = |n: usize| n.to_f32().expect("bounded steps");
            let share = part(index + 1) / part(trail.len() + 1);
            let sites = &trail[index];
            // Edges stay clear at any size of the whole, so it goes straight to the end's.
            let (middle, reach) = extent(sites);
            let spread = ends[0].1.powf(1.0 - share) * ends[1].1.powf(share) / reach;
            let centre = ends[0].0.lerp(ends[1].0, share);
            let mut cells = self.cells.clone();
            for ((cell, end), &site) in cells.iter_mut().zip(&to.cells).zip(sites) {
                cell.point = centre + (site - middle) * spread;
                for (offset, &end) in cell.offsets.iter_mut().zip(&end.offsets) {
                    *offset = offset.lerp(end, share);
                }
            }
            Self::new(cells, size(share))
        };
        let mut stops = vec![self.clone()];
        let mut ticks = 0;
        let mut add = |stops: &mut Vec<Self>, next: Self| {
            ticks += stops[stops.len() - 1].span(&next);
            stops.push(next);
            ticks <= limit
        };
        if dip < 1.0 {
            let small = self.sized(size(0.0));
            if !self.reaches(&small, deadline) || !add(&mut stops, small) {
                return None;
            }
        }
        let mut next = 0;
        while next <= trail.len() {
            let last = &stops[stops.len() - 1];
            // Halving the stretch ahead finds a long one that is clear, not the longest.
            let mut index = trail.len();
            let clear = loop {
                let pose = step(index);
                if last.reaches(&pose, deadline) {
                    break pose;
                }
                if index == next || expired(deadline) {
                    return None;
                }
                index = next + (index - next) / 2;
            };
            if !add(&mut stops, clear) {
                return None;
            }
            next = index + 1;
        }
        if dip < 1.0 {
            let last = &stops[stops.len() - 1];
            if !last.reaches(to, deadline) || !add(&mut stops, to.clone()) {
                return None;
            }
        }
        Some(Route { stops, ticks })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Cell, Slots};
    use super::*;

    fn pose(cells: &[(Option<usize>, Vec2, &[Vec2])]) -> Pose {
        let cells = cells
            .iter()
            .enumerate()
            .map(|(id, &(parent, point, offsets))| Cell {
                id,
                parent,
                point,
                slots: Slots::default(),
                offsets: offsets.into(),
            });
        Pose::new(cells.collect(), 1.0)
    }

    #[test]
    fn a_branch_turns_about_a_parent_it_cannot_pass_through() {
        let one = [Vec2::ZERO];
        let from = pose(&[(None, Vec2::ZERO, &one), (Some(0), Vec2::X * 3.0, &one)]);
        let to = pose(&[(None, Vec2::ZERO, &one), (Some(0), Vec2::X * -3.0, &one)]);
        assert!(!from.reaches(&to, None));
        let route = from.way(&to, 2_000, None).expect("a way round");
        assert!(route.stops.iter().all(|stop| stop.scale >= 1.0));
        for pair in route.stops.windows(2) {
            assert!(pair[0].reaches(&pair[1], None));
            assert!(pair[1].cells[1].point.length() > 2.0);
        }
        assert!(
            from.way(&to, route.ticks - 1, None)
                .is_none_or(|other| { other.ticks < route.ticks })
        );
    }

    #[test]
    fn files_shrink_only_as_far_as_a_passing_branch_needs() {
        // A branch stands a side away from a square of files whose corners reach further.
        let square: Vec<_> = (-1_i8..=1)
            .flat_map(|x| (-1_i8..=1).map(move |y| (x, y)))
            .map(|(x, y)| Vec2::new(x.into(), y.into()) * 0.69)
            .collect();
        let side =
            |x: f32| pose(&[(None, Vec2::ZERO, &square), (Some(0), Vec2::X * x, &[])]);
        let route = side(2.2)
            .way(&side(-2.2), 4_000, None)
            .expect("a way round");
        let least = route.stops.iter().map(|stop| stop.scale);
        assert!((least.fold(1.0, f32::min) - 0.65).abs() < 1e-6);
        assert!((route.stops.last().unwrap().scale - 1.0).abs() < 1e-6);
    }

    #[test]
    fn a_trail_leads_the_long_way_round_a_branch_in_between() {
        let tree = |x: f32, y: f32| {
            let child = Vec2::new(x, y) * 6.0;
            pose(&[
                (None, Vec2::ZERO, &[]),
                (Some(0), child, &[Vec2::ZERO]),
                (Some(0), Vec2::Y * 9.0, &[Vec2::ZERO]),
            ])
        };
        let (from, to) = (tree(0.8, 0.6), tree(-0.8, 0.6));
        assert!(from.way(&to, 2_000, None).is_none());
        let trail = [(1.0, 0.0), (0.0, -1.0), (-1.0, 0.0)].map(|(x, y)| {
            let sites = tree(x, y).cells;
            sites.iter().map(|cell| cell.point).collect::<Vec<_>>()
        });
        let route = from.along(&to, &trail, 2_000, None).unwrap();
        assert!(route.stops.len() > 2);
        for pair in route.stops.windows(2) {
            assert!(pair[0].reaches(&pair[1], None));
        }
        assert!(from.along(&to, &trail, route.ticks - 1, None).is_none());
    }
}
