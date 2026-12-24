use super::{Pose, Target};
use crate::layout::planner::{Grid, STALLED, expired, refine_current};
use glam::Vec2;
use std::{cmp::Ordering, collections::HashSet, ops::ControlFlow, time::Instant};

fn order(a: Vec2, b: Vec2) -> Ordering {
    a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y))
}

/// Gives each slot one of `offers`: a file at one of them stays, the others keep
/// their order across the grid, and newcomers take what remains.
pub(super) fn matched(known: &[Option<Vec2>], offers: &[Vec2]) -> Box<[Vec2]> {
    let key = |p: Vec2| (p + 0.0).to_array().map(f32::to_bits);
    let offered: HashSet<_> = offers.iter().copied().map(key).collect();
    let stays = |slot: &Option<Vec2>| slot.filter(|&p| offered.contains(&key(p)));
    let taken: HashSet<_> = known.iter().filter_map(stays).map(key).collect();
    let mut free = offers.iter().copied().filter(|&p| !taken.contains(&key(p)));
    let mut movers: Vec<_> = (0..known.len())
        .filter(|&i| known[i].is_some() && stays(&known[i]).is_none())
        .collect();
    movers.sort_unstable_by(|&i, &j| {
        order(known[i].unwrap_or_default(), known[j].unwrap_or_default())
    });
    let mut near: Vec<_> = free.by_ref().take(movers.len()).collect();
    near.sort_unstable_by(|&a, &b| order(a, b));
    let mut result: Vec<_> = known.iter().map(stays).collect();
    for (id, slot) in movers.into_iter().zip(near) {
        result[id] = Some(slot);
    }
    let filled = result.into_iter().map(|slot| slot.or_else(|| free.next()));
    filled
        .map(|slot| slot.expect("an offer per slot"))
        .collect()
}

impl Pose {
    fn fit_grids(&self, grids: &[Grid], factor: f32) -> Self {
        let mut cells = self.cells.clone();
        for (cell, grid) in cells.iter_mut().zip(grids) {
            cell.point = grid.site * (factor * self.scale);
            let known: Vec<_> = cell.offsets.iter().copied().map(Some).collect();
            let offers: Vec<_> = (0..known.len()).map(|i| grid.offset(i)).collect();
            cell.offsets = matched(&known, &offers);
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

    /// The best refinement of this pose with larger glyphs on `target`.
    pub(super) fn polished(
        &self,
        target: Target,
        deadline: Option<Instant>,
    ) -> Option<Self> {
        let mut score = target.score(self);
        if self.cells.len() < 2 || score >= target.ceiling() {
            return None;
        }
        let mut children = vec![Vec::new(); self.cells.len()];
        for (i, cell) in self.cells.iter().enumerate() {
            if let Some(parent) = cell.parent {
                children[parent].push(i);
            }
        }
        let counts: Vec<_> = self.cells.iter().map(|cell| cell.offsets.len()).collect();
        let centre = self.center();
        let centres: Vec<_> = self
            .cells
            .iter()
            .map(|cell| (cell.point - centre) / self.scale)
            .collect();
        let size = target.size();
        let mut best = None;
        let mut stalled = 0;
        refine_current(
            &children,
            &counts,
            &centres,
            size.x / size.y,
            deadline,
            |grids, factor| {
                let end = self.fit_grids(grids, factor);
                let value = target.score(&end);
                if value > score && !expired(deadline) {
                    score = value;
                    best = Some(end);
                    stalled = 0;
                } else {
                    stalled += 1;
                }
                if stalled == STALLED {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            },
        );
        best
    }
}

#[cfg(test)]
#[test]
fn files_keep_the_places_a_new_grid_still_offers() {
    let at = |x: f32| Vec2::new(x, 0.0);
    let known = [
        Some(at(2.0)),
        None,
        Some(at(9.0)),
        Some(at(0.0)),
        Some(at(7.0)),
    ];
    let matched = matched(&known, &[0.0, 1.0, 2.0, 3.0, 4.0].map(at));
    assert_eq!(*matched, [2.0, 4.0, 3.0, 0.0, 1.0].map(at));
}
