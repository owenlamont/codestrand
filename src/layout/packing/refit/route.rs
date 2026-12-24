//! Ways between two poses of the same directories and slots.
use super::{Instant, Pose, Vec2, search::expired, track::Route};
use std::f32::consts::{PI, TAU};

/// How small files may go on the way, as shares of the size the ends imply.
const DIPS: [f32; 7] = [1.0, 0.8, 0.65, 0.5, 0.35, 0.25, 0.15];
/// Straight parts a turn is cut into.
const TURNS: [u16; 4] = [1, 2, 4, 8];

impl Pose {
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

    /// The turning way to `to` in `parts`, its files `dip` times smaller between.
    fn stops(&self, to: &Self, parts: u16, dip: f32) -> Vec<Self> {
        let size = |share: f32| (self.scale + (to.scale - self.scale) * share) * dip;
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
        let fits = |route: &Route| route.ticks <= limit;
        let straight = Route::through(vec![self.clone(), to.clone()], deadline);
        if let Some(route) = straight.filter(fits) {
            return Some(route);
        }
        let middle = [0.5, 0.25, 0.75, 0.1, 0.9]
            .into_iter()
            .find_map(|share| self.waypoint(to, share, deadline));
        if let Some(middle) = middle {
            let ticks = self.span(&middle) + middle.span(to);
            let stops = vec![self.clone(), middle, to.clone()];
            if ticks <= limit {
                return Some(Route { stops, ticks });
            }
        }
        // Edges ignore the size of files, so a way they block fails at every size.
        let open = TURNS.map(|parts| {
            let mut bare = self.stops(to, parts, 0.01);
            bare.pop();
            Route::through(bare.split_off(1), deadline).is_some()
        });
        DIPS.into_iter()
            .flat_map(|dip| TURNS.into_iter().zip(open).map(move |turn| (dip, turn)))
            .filter(|&(dip, (parts, open))| open && (dip < 1.0 || parts > 1))
            .take_while(|_| !expired(deadline))
            .find_map(|(dip, (parts, _))| {
                Route::through(self.stops(to, parts, dip), deadline).filter(fits)
            })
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
}
