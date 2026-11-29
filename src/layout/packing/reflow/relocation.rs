use super::{Layout, Space, Tile, swap::Swap, timing, totals};
use crate::model::geometric_floor;

pub(super) const OVERSIZE_LIMIT: f32 = 3.0;

pub(super) struct Targets<'a> {
    pub(super) weights: &'a [f32],
    tiles: &'a [Option<Tile>],
    area: f32,
    files: f32,
}

impl<'a> Targets<'a> {
    pub(super) fn new(before: &'a Layout, weights: &'a [f32]) -> Self {
        let (area, files) = totals(&before.tiles, weights);
        Self {
            weights,
            tiles: &before.tiles,
            area,
            files,
        }
    }

    pub(super) fn area(&self, repo: usize) -> f32 {
        (self.area * self.weights[repo] / self.files)
            .max(geometric_floor::minimum_area_anywhere())
    }

    pub(super) fn area_limit(&self, repo: usize) -> f32 {
        let current = self.tiles[repo].map_or(0.0, Tile::area);
        current.max(OVERSIZE_LIMIT * self.area(repo))
    }

    pub(super) fn candidates(&self) -> Vec<usize> {
        let mut candidates = self
            .tiles
            .iter()
            .zip(self.weights)
            .enumerate()
            .filter_map(|(repo, (&tile, &files))| {
                let ratio = tile?.area() / self.area(repo);
                (files > 0.0 && ratio > OVERSIZE_LIMIT).then_some((repo, ratio))
            })
            .collect::<Vec<_>>();
        candidates.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        candidates.into_iter().map(|(repo, _)| repo).collect()
    }

    pub(super) fn settles(
        &self,
        to: &Layout,
        repository: usize,
        before_error: f32,
    ) -> bool {
        let Some(tile) = to.tiles[repository] else {
            return false;
        };
        tile.area() <= OVERSIZE_LIMIT * self.area(repository) + 1e-6
            && to.tiles.iter().zip(self.weights).enumerate().all(
                |(repo, (&tile, &files))| {
                    files <= 0.0
                        || tile.is_none_or(|tile| {
                            tile.area() <= self.area_limit(repo) + 1e-6
                        })
                },
            )
            && self.error(to) + 1e-6 < before_error
    }

    pub(super) fn excess(&self, layout: &Layout, mover: usize) -> f32 {
        layout
            .tiles
            .iter()
            .zip(self.weights)
            .enumerate()
            .filter_map(|(repo, (&tile, &files))| {
                let limit = if repo == mover {
                    OVERSIZE_LIMIT * self.area(repo)
                } else {
                    self.area_limit(repo)
                };
                (files > 0.0).then_some((tile?.area() - limit).max(0.0))
            })
            .sum()
    }

    pub(super) fn error(&self, layout: &Layout) -> f32 {
        layout
            .tiles
            .iter()
            .zip(self.weights)
            .enumerate()
            .filter_map(|(repo, (&tile, &files))| {
                (files > 0.0)
                    .then_some(((tile?.area() / self.area(repo) - 1.0).abs(), files))
            })
            .map(|(error, files)| error * files / self.files)
            .sum()
    }
}

pub(super) fn plan(
    from: &Layout,
    space: Space,
    weights: &[f32],
    start: usize,
    slot: impl Fn(&Layout, &[usize], usize) -> Option<(usize, usize)>,
    accepts_glyphs: impl Fn(&Layout) -> bool,
) -> Option<Vec<(usize, Swap)>> {
    let targets = Targets::new(from, weights);
    let before_error = targets.error(from);
    targets.candidates().into_iter().find_map(|repository| {
        shortest_path(from, space, &targets, repository, start, &slot, |to| {
            targets.settles(to, repository, before_error) && accepts_glyphs(to)
        })
    })
}

struct Step {
    previous: Option<usize>,
    start: usize,
    motion: Swap,
}

fn shortest_path(
    from: &Layout,
    space: Space,
    targets: &Targets<'_>,
    repository: usize,
    start: usize,
    slot: impl Fn(&Layout, &[usize], usize) -> Option<(usize, usize)>,
    goal: impl Fn(&Layout) -> bool,
) -> Option<Vec<(usize, Swap)>> {
    let mut visited = vec![false; from.gutters.len()];
    visited[repository] = true;
    let mut steps: Vec<Step> = Vec::new();
    let mut previous = None;
    loop {
        let (layout, start) = previous.map_or_else(
            || (from.clone(), start),
            |index: usize| {
                let step = &steps[index];
                let next = step.start + step.motion.duration() + timing::reflow_ticks();
                (step.motion.settled(), next)
            },
        );
        let pairs = visited.iter().enumerate().filter_map(|(other, &seen)| {
            if seen || !Swap::adjacent(&layout, repository, other) {
                return None;
            }
            let pair = [repository, other];
            let (start, budget) = slot(&layout, &pair, start)?;
            let motion = Swap::reverse(&layout, space, pair, targets.weights, budget)?;
            Some((other, start, motion))
        });
        let candidates: Vec<_> = pairs
            .chain(super::swap::band::candidates(
                &layout, space, targets, repository, start, &slot,
            ))
            .collect();
        // There is at most one visit per original tile position.
        for (other, start, motion) in candidates {
            if visited[other] {
                continue;
            }
            visited[other] = true;
            let reaches_goal = goal(&motion.settled());
            steps.push(Step {
                previous,
                start,
                motion,
            });
            if reaches_goal {
                let mut path = Vec::new();
                let mut cursor = Some(steps.len() - 1);
                let mut steps = steps.into_iter().map(Some).collect::<Vec<_>>();
                while let Some(index) = cursor {
                    let step = steps[index]
                        .take()
                        .expect("a path visits each position once");
                    path.push((step.start, step.motion));
                    cursor = step.previous;
                }
                path.reverse();
                #[cfg(test)]
                {
                    let displaced = path
                        .iter()
                        .flat_map(|(_, motion)| motion.displaced())
                        .filter(|&repo| repo != repository)
                        .collect::<std::collections::BTreeSet<_>>();
                    path[0].1.path_summary = Some([path.len(), displaced.len()]);
                }
                return Some(path);
            }
        }
        let next = previous.map_or(0, |index| index + 1);
        if next >= steps.len() {
            return None;
        }
        previous = Some(next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::framing;
    use bevy::math::Vec2;

    #[test]
    fn a_relocation_can_cross_an_oversized_slot_to_reach_a_better_size() {
        let pixels = framing::VIEWPORT * 0.5;
        let tile = |bottom, top| Tile {
            low: Vec2::new(-70.0, bottom) / pixels,
            high: Vec2::new(70.0, top) / pixels,
        };
        let field = tile(-150.0, 150.0);
        let gutter = 4.0;
        let border = Vec2::splat(gutter) / framing::VIEWPORT;
        let glass = Tile {
            low: field.low + border,
            high: field.high - border,
        };
        let cells = [tile(-150.0, -50.0), tile(-50.0, 50.0), tile(50.0, 150.0)];
        let from = Layout {
            gutters: cells.map(Some).into(),
            tiles: cells
                .map(|cell| {
                    Some(super::super::lifecycle::glass_in_cell(
                        cell, field, glass, border,
                    ))
                })
                .into(),
        };
        let weights = [10.0, 10.0, 100.0];
        let space = Space::new(gutter, 1.0);
        let targets = Targets::new(&from, &weights);
        let error = targets.error(&from);
        let first =
            Swap::reverse(&from, space, [0, 1], &weights, 480).expect("first reversal");
        let second = Swap::reverse(&first.settled(), space, [0, 2], &weights, 480)
            .expect("second reversal");
        assert!(!targets.settles(&first.settled(), 0, error));
        assert!(targets.settles(&second.settled(), 0, error));
        let moves = shortest_path(
            &from,
            space,
            &targets,
            0,
            1,
            |_, _, start| Some((start, 480)),
            |to| targets.settles(to, 0, error),
        )
        .expect("reachable size two positions away");

        assert_eq!(moves.len(), 2);
        let [(first_start, first), (second_start, second)] = moves.as_slice() else {
            unreachable!();
        };
        assert!(first.repositories().contains(&1));
        assert!(second.repositories().contains(&2));
        assert_eq!(first.path_summary, Some([2, 2]));
        assert_eq!(
            *second_start,
            first_start + first.duration() + timing::reflow_ticks()
        );
        let targets = Targets::new(&from, &weights);
        assert!(targets.settles(&second.settled(), 0, targets.error(&from)));
    }
}
